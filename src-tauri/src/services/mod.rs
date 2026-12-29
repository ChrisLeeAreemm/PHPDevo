//! 各服务规格（ServiceSpec）：只产出启动规格与停止策略，不直接操作进程。

pub mod apache;
pub mod composer;
pub mod mariadb;
pub mod mysql;
pub mod nginx;
pub mod php_fcgi;
pub mod phpmyadmin;
pub mod redis;
pub mod system_service;
pub mod workerman;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::engine::EngineKind;
use crate::error::AppError;
use crate::ports::RequiredPort;
use crate::sites::{AddressMode, Site, SiteKind};
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;
use crate::supervisor::ProcId;

/// 停止策略（8.3）。
#[derive(Clone, Debug)]
pub enum StopStrategy {
    /// nginx: `<nginx.exe> -p <prefix> -s quit`（优雅）；超时则 Job 终止
    NginxQuit {
        exe: PathBuf,
        prefix: String,
    },
    /// 数据库: `<mysqladmin.exe> -h127.0.0.1 -P<port> -uroot shutdown`；
    /// root 密码经 `env`（`MYSQL_PWD`）传入，不出现在命令行中。
    DbShutdown {
        exe: PathBuf,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    /// redis: `<redis-cli.exe> -p <port> shutdown nosave`
    RedisShutdown {
        exe: PathBuf,
        port: u16,
    },
    /// CLI 常驻 / Apache 非服务：向目标控制台发 CTRL_BREAK_EVENT，再 Job 终止
    ConsoleBreak,
    Kill,
}

/// 启动后钩子。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostStart {
    None,
    DbSetRootPassword(DbEngine),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbEngine {
    Mysql,
    MariaDb,
}

impl DbEngine {
    pub fn name(self) -> &'static str {
        match self {
            DbEngine::Mysql => "mysql",
            DbEngine::MariaDb => "mariadb",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            DbEngine::Mysql => "MySQL",
            DbEngine::MariaDb => "MariaDB",
        }
    }
    pub fn proc_id(self) -> ProcId {
        match self {
            DbEngine::Mysql => ProcId::Mysql,
            DbEngine::MariaDb => ProcId::MariaDb,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServiceSpec {
    pub spawn: SpawnSpec,
    pub stop: StopStrategy,
    pub stop_timeout: Duration,
    pub display: String,
    pub post_start: PostStart,
    pub required_ports: Vec<RequiredPort>,
}

/// 路径转字符串并保证以反斜杠结尾（nginx `-p` / NSSM AppParameters 用）。
pub fn with_trailing_sep(p: &Path) -> String {
    let s = p.display().to_string();
    if s.ends_with('\\') || s.ends_with('/') {
        s
    } else {
        format!("{s}\\")
    }
}

pub fn display_cmd(exe: &Path, args: &[OsString]) -> String {
    let mut s = format!("\"{}\"", exe.display());
    for a in args {
        let t = a.to_string_lossy();
        if t.contains(' ') || t.is_empty() {
            s.push_str(&format!(" \"{t}\""));
        } else {
            s.push_str(&format!(" {t}"));
        }
    }
    s
}

/// 启用的 Web 站点（php / static），默认站点排最前，保证其成为默认 server。
pub fn ordered_web_sites(state: &AppState) -> Vec<Site> {
    let store = state.sites.read();
    let mut v: Vec<Site> = store
        .list()
        .iter()
        .filter(|s| s.enabled && s.kind.is_web())
        .cloned()
        .collect();
    v.sort_by(|a, b| {
        let ka = if a.id == crate::constants::DEFAULT_SITE_ID {
            0
        } else {
            1
        };
        let kb = if b.id == crate::constants::DEFAULT_SITE_ID {
            0
        } else {
            1
        };
        ka.cmp(&kb)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    v
}

/// 当前启用的 Web 服务所需端口（引擎 HTTP + HTTPS + 端口模式站点端口）。
pub fn web_required_ports(state: &AppState) -> Vec<RequiredPort> {
    let settings = state.settings.read().clone();
    let mut out = vec![RequiredPort {
        component: "engine".into(),
        port: settings.engine_http_port,
    }];
    for s in ordered_web_sites(state) {
        if s.https_enabled {
            if s.address_mode == AddressMode::Hosts {
                let port = settings.engine_https_port;
                if !out.iter().any(|p| p.component == "https" && p.port == port) {
                    out.push(RequiredPort {
                        component: "https".into(),
                        port,
                    });
                }
            } else if !out.iter().any(|p| p.port == s.listen_port) {
                out.push(RequiredPort {
                    component: format!("site:{}", s.id),
                    port: s.listen_port,
                });
            }
        } else if s.address_mode == AddressMode::Port && s.listen_port != settings.engine_http_port
        {
            out.push(RequiredPort {
                component: format!("site:{}", s.id),
                port: s.listen_port,
            });
        }
    }
    out
}

/// 生成服务启动规格（内部完成配置渲染/目录准备/前置检查）。
pub fn spec(state: &AppState, id: &ProcId) -> Result<ServiceSpec, AppError> {
    match id {
        ProcId::Engine => {
            let kind = state.settings.read().engine;
            match kind {
                EngineKind::Nginx => nginx::spec(state),
                EngineKind::Apache => apache::spec(state),
            }
        }
        ProcId::PhpFcg(v) => php_fcgi::spec(state, v),
        ProcId::Mysql => mysql::spec(state, DbEngine::Mysql),
        ProcId::MariaDb => mysql::spec(state, DbEngine::MariaDb),
        ProcId::Redis => redis::spec(state),
        ProcId::Cli(site_id) => {
            let site = state
                .sites
                .read()
                .get(site_id)
                .cloned()
                .ok_or_else(|| AppError::runtime(format!("站点不存在：{site_id}")))?;
            match site.kind {
                SiteKind::Webman => workerman::spec(state, &site),
                _ => Err(AppError::runtime(format!("站点 {site_id} 不是 CLI 项目"))),
            }
        }
        ProcId::Composer(_) => Err(AppError::runtime(
            "Composer 进程由 composer_run 以管道方式启动",
        )),
    }
}

/// 停止策略（不需要运行时可执行文件存在即可构造，停止时更稳健）。
pub fn stop_strategy(state: &AppState, id: &ProcId) -> Result<StopStrategy, AppError> {
    let paths = &state.paths;
    let settings = state.settings.read().clone();
    match id {
        ProcId::Engine => {
            let kind = state.settings.read().engine;
            match kind {
                EngineKind::Nginx => Ok(StopStrategy::NginxQuit {
                    exe: paths.nginx_exe(),
                    prefix: with_trailing_sep(&paths.nginx_prefix()),
                }),
                EngineKind::Apache => Ok(StopStrategy::ConsoleBreak),
            }
        }
        ProcId::PhpFcg(_) => Ok(StopStrategy::Kill),
        ProcId::Mysql => Ok(StopStrategy::DbShutdown {
            exe: paths.mysql_bin("mysqladmin.exe"),
            args: db_admin_args(settings.mysql_port, "shutdown"),
            env: db_admin_env(&settings.db_root_password),
        }),
        ProcId::MariaDb => Ok(StopStrategy::DbShutdown {
            exe: mariadb_admin_exe(paths),
            args: db_admin_args(settings.mariadb_port, "shutdown"),
            env: db_admin_env(&settings.db_root_password),
        }),
        ProcId::Redis => Ok(StopStrategy::RedisShutdown {
            exe: paths.redis_bin("redis-cli.exe"),
            port: settings.redis_port,
        }),
        ProcId::Cli(_) => Ok(StopStrategy::ConsoleBreak),
        ProcId::Composer(_) => Ok(StopStrategy::Kill),
    }
}

/// 数据库管理客户端（mysqladmin / mariadb-admin）参数：密码不进入命令行，
/// 改由 `db_admin_env` 生成的环境变量（`MYSQL_PWD`）传入，避免被进程列表/审计日志看到。
pub fn db_admin_args(port: u16, cmd: &str) -> Vec<String> {
    vec![
        "-h127.0.0.1".to_string(),
        format!("-P{port}"),
        "-uroot".to_string(),
        cmd.to_string(),
    ]
}

/// 数据库管理客户端的环境变量：密码非空时返回 `MYSQL_PWD`，空密码不设置（保持无密码登录行为）。
pub fn db_admin_env(password: &str) -> Vec<(String, String)> {
    if password.is_empty() {
        Vec::new()
    } else {
        vec![("MYSQL_PWD".to_string(), password.to_string())]
    }
}

pub fn mariadb_admin_exe(paths: &crate::state::Paths) -> PathBuf {
    let a = paths.mariadb_bin("mariadb-admin.exe");
    if a.is_file() {
        a
    } else {
        paths.mariadb_bin("mysqladmin.exe")
    }
}

pub fn mariadb_client_exe(paths: &crate::state::Paths) -> PathBuf {
    let a = paths.mariadb_bin("mariadb.exe");
    if a.is_file() {
        a
    } else {
        paths.mariadb_bin("mysql.exe")
    }
}

/// 渲染当前引擎的全部配置（Nginx 或 Apache）。
pub fn render_engine(state: &AppState, kind: EngineKind) -> Result<(), AppError> {
    match kind {
        EngineKind::Nginx => nginx::render_all(state),
        EngineKind::Apache => apache::render_all(state),
    }
}

/// 写入自动生成的配置：若用户已在「配置」中手工保存并锁定该文件，则跳过覆盖。
pub fn write_config(state: &AppState, path: &Path, content: &str) -> Result<(), AppError> {
    if state.is_config_customized(path) {
        return Ok(());
    }
    write_if_changed(path, content)
}

/// 写入文本（内容未变化时跳过，避免无谓刷新 mtime）。
fn write_if_changed(path: &Path, content: &str) -> Result<(), AppError> {
    if let Ok(old) = std::fs::read_to_string(path) {
        if old == content {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    std::fs::write(path, content).map_err(|e| AppError::io(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_admin_args_never_contain_password() {
        let args = db_admin_args(3306, "shutdown");
        assert!(args.iter().any(|a| a == "-h127.0.0.1"));
        assert!(args.iter().any(|a| a == "-P3306"));
        assert!(args.iter().any(|a| a == "-uroot"));
        assert_eq!(args.last().map(String::as_str), Some("shutdown"));
        assert!(
            !args.iter().any(|a| a.starts_with("-p")),
            "密码不应出现在命令行: {args:?}"
        );
        // 不允许任何参数携带 root 密码（仅允许 -uroot 用户参数）
        assert!(args.iter().all(|a| !a.contains("root") || a == "-uroot"));
    }

    #[test]
    fn db_admin_env_passes_password_via_mysql_pwd() {
        assert_eq!(
            db_admin_env("root"),
            vec![("MYSQL_PWD".to_string(), "root".to_string())]
        );
        assert!(db_admin_env("").is_empty());
    }
}
