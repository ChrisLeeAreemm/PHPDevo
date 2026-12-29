//! MySQL / MariaDB 共用实现：my.ini 渲染、首次初始化、优雅停止、root 密码设置、建库（9.4 / 9.5）。

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::config::render::{render_my_ini, to_slashes};
use crate::error::AppError;
use crate::ports::RequiredPort;
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;

use super::{
    db_admin_args, db_admin_env, display_cmd, mariadb_admin_exe, mariadb_client_exe, write_config,
    DbEngine, PostStart, ServiceSpec, StopStrategy,
};

pub fn port_of(state: &AppState, engine: DbEngine) -> u16 {
    let s = state.settings.read();
    match engine {
        DbEngine::Mysql => s.mysql_port,
        DbEngine::MariaDb => s.mariadb_port,
    }
}

pub fn runtime_dir(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    paths.runtime.join(engine.name())
}

/// 默认数据目录（示例 / 测试用；按版本区分，见 `data_dir_for`）。
pub fn data_dir(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    match engine {
        DbEngine::Mysql => paths.mysql_data_dir("8.4"),
        DbEngine::MariaDb => paths.mariadb_data_dir(),
    }
}

/// 当前生效的数据目录：MySQL 5.7 与 8.4 分开存放，避免切换版本时数据不兼容。
pub fn data_dir_for(state: &AppState, engine: DbEngine) -> std::path::PathBuf {
    match engine {
        DbEngine::Mysql => state.mysql_data_dir(),
        DbEngine::MariaDb => state.paths.mariadb_data_dir(),
    }
}

/// 数据目录末级名称（写入 my.ini 的 datadir）。
fn data_leaf(state: &AppState, engine: DbEngine) -> &'static str {
    match engine {
        DbEngine::Mysql => {
            if state.active_mysql_variant() == "5.7" {
                "mysql-5.7"
            } else {
                "mysql-8.4"
            }
        }
        DbEngine::MariaDb => "mariadb-11.8",
    }
}

/// 仅重新生成 my.ini（不初始化数据目录）。
pub fn write_ini_only(state: &AppState, engine: DbEngine) -> Result<(), AppError> {
    let paths = &state.paths;
    let name = engine.name();
    let port = port_of(state, engine);
    let native_auth = engine == DbEngine::Mysql && state.active_mysql_variant() != "5.7";
    let ini_text = render_my_ini(name, data_leaf(state, engine), paths, port, native_auth)?;
    write_config(state, &ini_path(paths, engine), &ini_text)
}

pub fn ini_path(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    match engine {
        DbEngine::Mysql => paths.mysql_ini(),
        DbEngine::MariaDb => paths.mariadb_ini(),
    }
}

fn server_exe(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    match engine {
        DbEngine::Mysql => paths.mysql_bin("mysqld.exe"),
        DbEngine::MariaDb => paths.mariadb_bin("mysqld.exe"),
    }
}

fn client_exe(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    match engine {
        DbEngine::Mysql => paths.mysql_bin("mysql.exe"),
        DbEngine::MariaDb => mariadb_client_exe(paths),
    }
}

fn admin_exe(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    match engine {
        DbEngine::Mysql => paths.mysql_bin("mysqladmin.exe"),
        DbEngine::MariaDb => mariadb_admin_exe(paths),
    }
}

pub fn is_initialized(datadir: &Path) -> bool {
    datadir.join("mysql").is_dir()
}

/// 首次启动前的数据目录初始化（`--initialize-insecure` / `mariadb-install-db`）。
pub fn prepare(state: &AppState, engine: DbEngine) -> Result<(), AppError> {
    let paths = &state.paths;
    let name = engine.name();
    let rt = runtime_dir(paths, engine);
    let datadir = data_dir_for(state, engine);

    for d in [datadir.clone(), paths.logs.join(name), paths.state.clone()] {
        std::fs::create_dir_all(&d).map_err(|e| AppError::io(&d, e))?;
    }
    write_ini_only(state, engine)?;

    if is_initialized(&datadir) {
        return Ok(());
    }
    // 清理可能半初始化的残留目录
    let _ = std::fs::remove_dir_all(&datadir);
    std::fs::create_dir_all(&datadir).map_err(|e| AppError::io(&datadir, e))?;

    let out = match engine {
        DbEngine::Mysql => {
            let exe = paths.mysql_bin("mysqld.exe");
            if !exe.is_file() {
                return Err(AppError::runtime(
                    "MySQL 未安装，请先在「运行时」安装 mysql",
                ));
            }
            let args = vec![
                OsString::from("--no-defaults"),
                OsString::from("--initialize-insecure"),
                OsString::from(format!("--basedir={}/", to_slashes(&rt))),
                OsString::from(format!("--datadir={}/", to_slashes(&datadir))),
                OsString::from("--console"),
            ];
            crate::platform::run_capture(&exe, &args, Duration::from_secs(240))?
        }
        DbEngine::MariaDb => {
            let exe = paths.mariadb_bin("mariadb-install-db.exe");
            if !exe.is_file() {
                return Err(AppError::runtime(
                    "MariaDB 未安装，请先在「运行时」安装 mariadb",
                ));
            }
            // 实测（MariaDB 11.8.10 Windows）：mariadb-install-db.exe 即 mysql_install_db.exe，
            // 仅支持 --datadir / --password / --port / --config 等参数，不支持 --basedir。
            let pwd = state.settings.read().db_root_password.clone();
            let args = vec![
                OsString::from(format!("--datadir={}", datadir.display())),
                OsString::from(format!("--password={pwd}")),
            ];
            crate::platform::run_capture(&exe, &args, Duration::from_secs(240))?
        }
    };
    if !out.status.success() {
        let text = crate::platform::output_text(&out);
        return Err(AppError::runtime(format!(
            "{} 数据目录初始化失败（退出码 {:?}）：{}",
            engine.label(),
            out.status.code(),
            tail_text(&text, 1200)
        )));
    }
    Ok(())
}

fn tail_text(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut start = s.len() - max;
        while !s.is_char_boundary(start) {
            start += 1;
        }
        format!("…{}", &s[start..])
    }
}

pub fn spec(state: &AppState, engine: DbEngine) -> Result<ServiceSpec, AppError> {
    let paths = &state.paths;
    let exe = server_exe(paths, engine);
    if !exe.is_file() {
        return Err(AppError::runtime(format!(
            "{} 未安装，请先在「运行时」安装 {}",
            engine.label(),
            engine.name()
        )));
    }
    prepare(state, engine)?;
    let ini = ini_path(paths, engine);
    let port = port_of(state, engine);
    let password = state.settings.read().db_root_password.clone();
    let id = engine.proc_id();
    let (stdout, stderr) = crate::supervisor::log_paths(paths, &id);
    let args = vec![
        OsString::from(format!("--defaults-file={}", ini.display())),
        OsString::from("--console"),
    ];
    let stop = StopStrategy::DbShutdown {
        exe: admin_exe(paths, engine),
        args: db_admin_args(port, "shutdown"),
        env: db_admin_env(&password),
    };
    let cwd = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
    Ok(ServiceSpec {
        display: display_cmd(&exe, &args),
        spawn: SpawnSpec {
            exe,
            args,
            cwd,
            env: vec![],
            stdout: Some(stdout),
            stderr: Some(stderr),
            force_quote_first: false,
        },
        stop,
        stop_timeout: Duration::from_secs(15),
        post_start: PostStart::DbSetRootPassword(engine),
        required_ports: vec![RequiredPort {
            component: engine.name().to_string(),
            port,
        }],
    })
}

fn password_flag_path(paths: &crate::state::Paths, engine: DbEngine) -> std::path::PathBuf {
    paths
        .state
        .join(format!("{}-root-password-set.flag", engine.name()))
}

/// 首次启动后把 root 密码设置为设置项（开发环境固定 root/root，可改）。
pub fn ensure_root_password(state: &AppState, engine: DbEngine) -> Result<(), AppError> {
    let paths = &state.paths;
    let flag = password_flag_path(paths, engine);
    if flag.is_file() {
        return ensure_native_root_auth(state, engine);
    }
    let port = port_of(state, engine);
    let password = state.settings.read().db_root_password.clone();
    let admin = admin_exe(paths, engine);
    let client = client_exe(paths, engine);

    // 1) 等待服务就绪（ping）
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut ready = false;
    while Instant::now() < deadline {
        let args = vec![
            OsString::from("-h127.0.0.1"),
            OsString::from(format!("-P{port}")),
            OsString::from("-uroot"),
            OsString::from("ping"),
        ];
        if let Ok(out) = crate::platform::run_capture(&admin, &args, Duration::from_secs(5)) {
            let text = crate::platform::output_text(&out).to_lowercase();
            if out.status.success() || text.contains("alive") {
                ready = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !ready {
        return Err(AppError::runtime(format!(
            "{} 启动超时：60 秒内未就绪",
            engine.label()
        )));
    }

    // 2) 设置密码（首次无密码）
    let sql =
        format!("ALTER USER 'root'@'localhost' IDENTIFIED BY '{password}'; FLUSH PRIVILEGES;");
    let args = vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from("-uroot"),
        OsString::from("-e"),
        OsString::from(sql),
    ];
    let out = crate::platform::run_capture(&client, &args, Duration::from_secs(20))?;
    if out.status.success() {
        let _ = std::fs::write(&flag, "1");
        let _ = ensure_native_root_auth(state, engine);
        return Ok(());
    }
    // 3) 可能密码已设置过（flag 丢失）：用密码 ping 验证
    let ping_args = vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from("-uroot"),
        OsString::from(format!("-p{password}")),
        OsString::from("ping"),
    ];
    if let Ok(out2) = crate::platform::run_capture(&admin, &ping_args, Duration::from_secs(5)) {
        let text = crate::platform::output_text(&out2).to_lowercase();
        if text.contains("alive") {
            let _ = std::fs::write(&flag, "1");
            let _ = ensure_native_root_auth(state, engine);
            return Ok(());
        }
    }
    Err(AppError::runtime(format!(
        "{} root 密码初始化失败：{}",
        engine.label(),
        tail_text(&crate::platform::output_text(&out), 600)
    )))
}

/// 把 MySQL 8.4 的 root 账号从 `caching_sha2_password` 切换为 `mysql_native_password`：
/// PHP 5.6–7.3 的 mysqlnd 不认识 caching_sha2，旧项目登录会报 `SQLSTATE[HY000] [2054]`。
/// 只在首次成功切换后写入 `state/mysql-native-auth.flag`；5.7 / MariaDB 默认即 native，无需处理。
pub fn ensure_native_root_auth(state: &AppState, engine: DbEngine) -> Result<(), AppError> {
    if engine != DbEngine::Mysql || state.active_mysql_variant() == "5.7" {
        return Ok(());
    }
    let paths = &state.paths;
    let flag = paths.state.join("mysql-native-auth.flag");
    if flag.is_file() {
        return Ok(());
    }
    let port = port_of(state, engine);
    let password = state.settings.read().db_root_password.clone();
    let client = client_exe(paths, engine);
    let mut hosts: Vec<String> = Vec::new();
    // 服务刚启动时可能尚未就绪：最多等待约 20 秒
    for attempt in 0..40 {
        let list_args = vec![
            OsString::from("-h127.0.0.1"),
            OsString::from(format!("-P{port}")),
            OsString::from("-uroot"),
            OsString::from(format!("-p{password}")),
            OsString::from("-N"),
            OsString::from("-B"),
            OsString::from("-e"),
            OsString::from("SELECT host FROM mysql.user WHERE user='root'"),
        ];
        let err_text =
            match crate::platform::run_capture(&client, &list_args, Duration::from_secs(15)) {
                Ok(out) if out.status.success() => {
                    hosts = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect();
                    break;
                }
                Ok(out) => tail_text(&crate::platform::output_text(&out), 300),
                Err(e) => e.message(),
            };
        if attempt == 39 {
            return Err(AppError::runtime(format!(
                "读取 MySQL 账号失败：{err_text}"
            )));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if hosts.is_empty() {
        return Ok(());
    }
    let esc_pwd = password.replace('\'', "''");
    let mut sql = String::new();
    for host in &hosts {
        let esc_host = host.replace('\'', "''");
        sql.push_str(&format!(
            "ALTER USER 'root'@'{esc_host}' IDENTIFIED WITH mysql_native_password BY '{esc_pwd}'; "
        ));
    }
    sql.push_str("FLUSH PRIVILEGES;");
    let args = vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from("-uroot"),
        OsString::from(format!("-p{password}")),
        OsString::from("-e"),
        OsString::from(sql),
    ];
    let out = crate::platform::run_capture(&client, &args, Duration::from_secs(20))?;
    if !out.status.success() {
        return Err(AppError::runtime(format!(
            "切换 MySQL root 认证方式失败：{}",
            tail_text(&crate::platform::output_text(&out), 400)
        )));
    }
    let _ = std::fs::write(&flag, "1");
    Ok(())
}

/// 服务模式下启动 MySQL 后调用（失败只记日志，不阻塞启动）。
pub fn ensure_native_root_auth_best_effort(state: &AppState, engine: DbEngine) {
    if let Err(e) = ensure_native_root_auth(state, engine) {
        tracing::warn!("MySQL 认证兼容处理失败：{}", e.message());
    }
}

/// 建库 SQL 的客户端参数（密码不进入命令行，改由 `MYSQL_PWD` 环境变量传入）。
fn create_database_args(port: u16, name: &str) -> Vec<OsString> {
    let sql = format!(
        "CREATE DATABASE IF NOT EXISTS `{name}` CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci;"
    );
    vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from("-uroot"),
        OsString::from("-e"),
        OsString::from(sql),
    ]
}

/// 创建数据库：名称严格校验 `^[A-Za-z0-9_]{1,64}$`，参数数组传递（无 shell）；
/// root 密码通过 `MYSQL_PWD` 环境变量传递，不出现在进程命令行中。
pub fn create_database(state: &AppState, engine: DbEngine, name: &str) -> Result<(), AppError> {
    let re = regex::Regex::new(r"^[A-Za-z0-9_]{1,64}$").unwrap();
    if !re.is_match(name) {
        return Err(AppError::runtime(
            "数据库名称只允许字母、数字、下划线，长度 1-64",
        ));
    }
    // 受管进程（Job 模式）与 Windows 服务模式均可建库：统一走 db_is_running 判定
    if !db_is_running(state, engine) {
        return Err(AppError::runtime(format!(
            "{} 未运行，请先启动服务",
            engine.label()
        )));
    }
    let paths = &state.paths;
    let port = port_of(state, engine);
    let password = state.settings.read().db_root_password.clone();
    let client = client_exe(paths, engine);
    let args = create_database_args(port, name);
    let out = crate::platform::run_capture_with_env(
        &client,
        &args,
        &[("MYSQL_PWD".to_string(), password)],
        Duration::from_secs(20),
    )?;
    if !out.status.success() {
        return Err(AppError::runtime(format!(
            "创建数据库失败：{}",
            tail_text(&crate::platform::output_text(&out), 600)
        )));
    }
    Ok(())
}

/// 数据库是否处于运行态：受管进程表（Job 模式）或 Windows 服务模式（`QueryServiceStatus`）均可识别。
pub fn db_is_running(state: &AppState, engine: DbEngine) -> bool {
    if state.is_running(&engine.proc_id()) {
        return true;
    }
    crate::services::system_service::query_by_kind(engine.name()).1 == "RUNNING"
}

/// 密码经 `MYSQL_PWD` 传入，不进命令行参数。
pub fn wait_db_ready(
    state: &AppState,
    engine: DbEngine,
    timeout: Duration,
) -> Result<(), AppError> {
    let paths = &state.paths;
    let port = port_of(state, engine);
    let password = state.settings.read().db_root_password.clone();
    let admin = match engine {
        DbEngine::Mysql => paths.mysql_bin("mysqladmin.exe"),
        DbEngine::MariaDb => mariadb_admin_exe(paths),
    };
    let args = vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from("-uroot"),
        OsString::from("ping"),
    ];
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        if !db_is_running(state, engine) {
            last = "数据库进程未运行".to_string();
        } else {
            match crate::platform::run_capture_with_env(
                &admin,
                &args,
                &[("MYSQL_PWD".to_string(), password.clone())],
                Duration::from_secs(4),
            ) {
                Ok(out) if out.status.success() => return Ok(()),
                Ok(out) => last = tail_text(&crate::platform::output_text(&out), 200),
                Err(e) => last = e.message(),
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(AppError::runtime(format!(
        "{} 在 {} 秒内未就绪：{}",
        engine.label(),
        timeout.as_secs(),
        if last.is_empty() {
            "等待超时".into()
        } else {
            last
        }
    )))
}

#[cfg(test)]
mod create_database_tests {
    use super::*;

    #[test]
    fn create_database_args_never_contain_password() {
        let args = create_database_args(3306, "demo_db");
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(joined.iter().any(|a| a == "-P3306"));
        assert!(joined.iter().any(|a| a == "-uroot"));
        assert!(joined
            .iter()
            .any(|a| a.contains("CREATE DATABASE IF NOT EXISTS `demo_db`")));
        assert!(
            !joined.iter().any(|a| a.starts_with("-p")),
            "密码不应出现在命令行: {joined:?}"
        );
    }
}
