//! migrate_* 命令：扫描已有集成环境（phpStudy / XAMPP / Wamp / Laragon / 宝塔 等），
//! 导入站点（含根目录修正、伪静态识别、PHP 版本回退）与数据库（旧库 mysqldump → PHPDevo MySQL）。

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

use crate::commands::blocking;
use crate::error::AppError;
use crate::migrate::DetectedEnv;
use crate::sites::{self, AddressMode, Site, SiteInput, SiteKind};
use crate::state::AppState;
use crate::supervisor::ProcId;

#[derive(Clone, Debug, Deserialize)]
pub struct MigrateSiteInput {
    pub name: String,
    pub root: String,
    #[serde(default)]
    pub domains: Vec<String>,
    pub port: Option<u16>,
    pub php_version: Option<String>,
    #[serde(default)]
    pub rewrite_preset: Option<String>,
    #[serde(default)]
    pub rewrite_custom: Option<String>,
    #[serde(default)]
    pub https: Option<bool>,
    /// php | static
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateSkip {
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateSitesReport {
    pub created: Vec<Site>,
    pub skipped: Vec<MigrateSkip>,
    pub need_install: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MigrateDbInput {
    pub client_exe: String,
    pub dump_exe: String,
    pub port: u16,
    #[serde(default = "default_user")]
    pub user: String,
    #[serde(default)]
    pub password: String,
    pub databases: Vec<String>,
    /// mysql | mariadb
    pub target: String,
    #[serde(default)]
    pub overwrite: bool,
}

fn default_user() -> String {
    "root".to_string()
}

#[derive(Clone, Debug, Serialize)]
pub struct DbImportItem {
    pub name: String,
    /// imported | skipped | failed
    pub status: String,
    pub message: String,
}

/// 数据库迁移进度（`migrate://db-progress` 事件）：
/// stage = preparing | exporting | importing | imported | skipped | failed
#[derive(Clone, Debug, Serialize)]
pub struct MigrateDbProgress {
    /// 当前库序号（1-based；preparing 阶段为 0）
    pub index: usize,
    pub total: usize,
    pub db: String,
    pub stage: String,
    pub message: String,
    /// 目标数据库实际端口（端口冲突时可能为临时端口）
    pub port: u16,
    /// 已传输字节数（流式迁移进度）
    pub bytes_done: u64,
    /// 预计总字节数（0 表示未知）
    pub bytes_total: u64,
    /// 最近瞬时速率（字节/秒）
    pub rate_bps: u64,
}

/// 取消标记：`migrate_cancel` 置位后，正在进行的流式迁移在下一个检查点中止并回滚当前库。
static MIGRATE_CANCEL: AtomicBool = AtomicBool::new(false);

/// 取消迁移（正在迁移的数据库会中止并清理未完成的半成品库，其余库标记为跳过）。
#[tauri::command(rename_all = "snake_case")]
pub fn migrate_cancel() -> Result<(), AppError> {
    MIGRATE_CANCEL.store(true, Ordering::SeqCst);
    Ok(())
}

fn is_cancelled() -> bool {
    MIGRATE_CANCEL.load(Ordering::SeqCst)
}

const CANCEL_MSG: &str = "已取消迁移";

/// 正在导入的库与导入客户端 PID（`state/migrate-active.json`）：
/// 异常退出后下次启动据此终止遗留客户端并删除未完成的半成品库。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ActiveImport {
    engine: String,
    port: u16,
    db: String,
    #[serde(default)]
    client_pid: Option<u32>,
    #[serde(default)]
    dump_pid: Option<u32>,
}

/// 传给 `stream_migrate_db` 的活跃迁移记录上下文（异常退出后启动清理用）。
pub struct ActiveImportCtx<'a> {
    pub path: &'a Path,
    pub engine: &'a str,
    pub db: &'a str,
    pub port: u16,
}

fn emit_db_progress(
    app: &AppHandle,
    index: usize,
    total: usize,
    db: &str,
    stage: &str,
    message: String,
    port: u16,
) {
    emit_db_transfer(app, index, total, db, stage, message, port, 0, 0, 0);
}

#[allow(clippy::too_many_arguments)]
fn emit_db_transfer(
    app: &AppHandle,
    index: usize,
    total: usize,
    db: &str,
    stage: &str,
    message: String,
    port: u16,
    bytes_done: u64,
    bytes_total: u64,
    rate_bps: u64,
) {
    let _ = app.emit(
        "migrate://db-progress",
        MigrateDbProgress {
            index,
            total,
            db: db.to_string(),
            stage: stage.to_string(),
            message,
            port,
            bytes_done,
            bytes_total,
            rate_bps,
        },
    );
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateDbReport {
    pub target: String,
    pub started: bool,
    pub results: Vec<DbImportItem>,
    /// 端口冲突等说明（例如改用临时端口导入完成后的提示）
    pub note: Option<String>,
}

fn skip(name: &str, reason: impl Into<String>) -> MigrateSkip {
    MigrateSkip {
        name: name.to_string(),
        reason: reason.into(),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn migrate_scan(
    app: AppHandle,
    extra_roots: Option<Vec<String>>,
) -> Result<Vec<DetectedEnv>, AppError> {
    blocking(&app, move |_app, state| {
        let existing = state.sites.read().list().to_vec();
        let mut envs = crate::migrate::scan(&extra_roots.unwrap_or_default());
        crate::migrate::fill_conflicts(&mut envs, &existing);
        Ok(envs)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn migrate_probe_db(
    app: AppHandle,
    client_exe: String,
    port: u16,
    user: Option<String>,
    password: Option<String>,
) -> Result<Vec<String>, AppError> {
    blocking(&app, move |_app, _state| {
        let exe = PathBuf::from(client_exe.trim());
        if !exe.is_file() {
            return Err(AppError::runtime(format!(
                "找不到数据库客户端：{}",
                exe.display()
            )));
        }
        crate::migrate::probe_databases(
            &exe,
            port,
            user.as_deref().unwrap_or("root"),
            password.as_deref().unwrap_or(""),
        )
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn migrate_import_sites(
    app: AppHandle,
    sites: Vec<MigrateSiteInput>,
) -> Result<MigrateSitesReport, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Migrate)?;
        import_sites(app, state, sites)
    })
    .await
}

fn import_sites(
    app: &AppHandle,
    state: &AppState,
    inputs: Vec<MigrateSiteInput>,
) -> Result<MigrateSitesReport, AppError> {
    let installed = state.installed_php_versions();
    let mut created: Vec<Site> = Vec::new();
    let mut skipped: Vec<MigrateSkip> = Vec::new();
    let mut need_install: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut php_used: Vec<String> = Vec::new();

    for input in inputs {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            skipped.push(skip("", "站点名称为空"));
            continue;
        }
        let root = PathBuf::from(input.root.trim());
        if !root.is_dir() {
            skipped.push(skip(&name, format!("根目录不存在：{}", root.display())));
            continue;
        }
        let domains: Vec<String> = input
            .domains
            .iter()
            .map(|d| d.trim().to_lowercase())
            .filter(|d| sites::is_valid_host(d))
            .collect();
        let id_base = sites::slugify(&name);
        {
            let store = state.sites.read();
            let conflict = store.list().iter().any(|s| {
                s.id == id_base
                    || s.hosts
                        .iter()
                        .any(|h| domains.iter().any(|d| d.eq_ignore_ascii_case(h)))
            });
            if conflict {
                skipped.push(skip(&name, "已存在同名站点或相同域名，已跳过"));
                continue;
            }
        }

        let is_static = input.kind.as_deref() == Some("static");
        let mut php_version: Option<String> = None;
        if !is_static {
            let want = input
                .php_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let chosen = match &want {
                Some(w) if installed.contains(w) => Some(w.clone()),
                _ => installed.last().cloned(),
            };
            let Some(v) = chosen else {
                let need = format!(
                    "php:{}",
                    want.clone().unwrap_or_else(|| ">=8.1".to_string())
                );
                if !need_install.contains(&need) {
                    need_install.push(need);
                }
                skipped.push(skip(
                    &name,
                    format!(
                        "需要先安装 PHP {}（可在「运行时 → PHP」安装后重试）",
                        want.unwrap_or_else(|| "8.x".to_string())
                    ),
                ));
                continue;
            };
            if let Some(w) = &want {
                if w != &v {
                    warnings.push(format!(
                        "{name}：原环境 PHP {w} 未安装，已改用已安装的 PHP {v}"
                    ));
                }
            }
            if !php_used.contains(&v) {
                php_used.push(v.clone());
            }
            php_version = Some(v);
        }

        // 非 80/443 的监听端口按端口模式迁移；否则走域名模式
        let port_mode =
            input.port.map(|p| p != 80 && p != 443).unwrap_or(false) && !domains.is_empty();
        let (address_mode, listen_port, hosts) = if port_mode {
            (AddressMode::Port, input.port, vec![])
        } else {
            (AddressMode::Hosts, None, domains.clone())
        };
        let https = input.https.unwrap_or(false);
        let rewrite = sites::normalize_rewrite_preset(input.rewrite_preset.as_deref());
        let site_input = SiteInput {
            id: None,
            name: name.clone(),
            group: None,
            root: Some(root.to_string_lossy().to_string()),
            hosts: Some(hosts),
            kind: if is_static {
                SiteKind::Static
            } else {
                SiteKind::Php
            },
            php_version,
            address_mode: Some(address_mode),
            listen_port,
            enabled: Some(true),
            https_enabled: Some(https),
            force_https: Some(https && address_mode == AddressMode::Hosts),
            rewrite_preset: Some(rewrite),
            rewrite_custom: input.rewrite_custom.filter(|s| !s.trim().is_empty()),
            error_log: Some(true),
            access_log: Some(true),
            log_daily: None,
            page_cache: None,
            gzip: None,
            autoindex: None,
        };
        let built = sites::build_from_input(state, site_input)
            .and_then(|s| {
                sites::validate(&s, state)?;
                Ok(s)
            })
            .map_err(|e| e.message().to_string());
        match built {
            Ok(site) => {
                {
                    let mut store = state.sites.write();
                    store.insert(site.clone());
                    if let Err(e) = store.save(&state.paths.sites_path()) {
                        skipped.push(skip(&name, format!("保存站点失败：{}", e.message())));
                        continue;
                    }
                }
                created.push(site);
            }
            Err(msg) => skipped.push(skip(&name, msg)),
        }
    }

    if !created.is_empty() {
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        for v in &php_used {
            if state.is_runtime_installed("php-cgi-spawner") {
                let _ = crate::services::php_fcgi::ensure(state, v, app);
            }
        }
        crate::commands::reload_engine_if_running(app, state)?;
        crate::commands::hosts::maybe_auto_sync(app, state);
    }

    Ok(MigrateSitesReport {
        created,
        skipped,
        need_install,
        warnings,
    })
}

// ---------------------------------------------------------------- 数据库导入

#[tauri::command(rename_all = "snake_case")]
pub async fn migrate_import_databases(
    app: AppHandle,
    input: MigrateDbInput,
) -> Result<MigrateDbReport, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Migrate)?;
        import_databases(app, state, input)
    })
    .await
}

/// 迁移结束（成功、失败或取消）时清理本次迁移的所有临时文件与目录：
/// `state/migrate-*`、`cache/migrate/` 目录、错误日志等，避免失败后留下残留。
struct MigrationCleanup<'a> {
    paths: &'a crate::state::Paths,
    engine: &'static str,
}

impl Drop for MigrationCleanup<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.paths.state.join("migrate-active.json"));
        let _ = std::fs::remove_file(
            self.paths
                .state
                .join(format!("migrate-{}.ini", self.engine)),
        );
        let _ = std::fs::remove_file(
            self.paths
                .state
                .join(format!("migrate-{}.pid", self.engine)),
        );
        if let Ok(rd) = std::fs::read_dir(&self.paths.state) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("migrate-dump-") || name.starts_with("migrate-import-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let _ = std::fs::remove_dir_all(self.paths.cache.join("migrate"));
        let _ = std::fs::remove_file(
            self.paths
                .logs
                .join(self.engine)
                .join("migrate-temp.stderr.log"),
        );
    }
}

fn import_databases(
    app: &AppHandle,
    state: &AppState,
    input: MigrateDbInput,
) -> Result<MigrateDbReport, AppError> {
    MIGRATE_CANCEL.store(false, Ordering::SeqCst);
    let target_mariadb = input.target == "mariadb";
    if target_mariadb {
        if !state.is_runtime_installed("mariadb") {
            return Err(AppError::runtime(
                "MariaDB 未安装：请先在「运行时 → 数据库」安装 MariaDB",
            ));
        }
    } else if !state.is_runtime_installed("mysql") {
        return Err(AppError::runtime(
            "MySQL 未安装：请先在「运行时 → 数据库」安装 MySQL",
        ));
    }
    let paths = &state.paths;
    let settings = state.settings.read().clone();
    let proc_id = if target_mariadb {
        ProcId::MariaDb
    } else {
        ProcId::Mysql
    };
    let target_port = if target_mariadb {
        settings.mariadb_port
    } else {
        settings.mysql_port
    };
    let target_client = if target_mariadb {
        crate::services::mariadb_client_exe(paths)
    } else {
        paths.mysql_bin("mysql.exe")
    };
    let target_dump = if target_mariadb {
        paths.mariadb_bin("mariadb-dump.exe")
    } else {
        paths.mysql_bin("mysqldump.exe")
    };
    if !target_client.is_file() {
        return Err(AppError::runtime(format!(
            "找不到目标数据库客户端：{}",
            target_client.display()
        )));
    }
    let root_pwd = settings.db_root_password.clone();

    let engine = if target_mariadb {
        crate::services::DbEngine::MariaDb
    } else {
        crate::services::DbEngine::Mysql
    };
    let label = if target_mariadb { "MariaDB" } else { "MySQL" };
    // 声明在最前：函数任意路径返回（含 ? 提前返回、失败、取消）都会在 Drop 时清理临时文件目录
    let _cleanup = MigrationCleanup {
        paths,
        engine: engine.name(),
    };
    let mut started = false;
    let mut active_port = target_port;
    let mut note: Option<String> = None;
    let mut temp_instance: Option<TempMysqlInstance> = None;
    // 服务模式：目标库已注册为 Windows 系统服务时，直接启停服务，不再用临时实例（避免两个进程共用数据目录）
    let svc_kind = match proc_id {
        ProcId::Mysql => Some("mysql"),
        ProcId::MariaDb => Some("mariadb"),
        _ => None,
    };
    let svc_installed = svc_kind
        .map(crate::services::system_service::is_installed_by_kind)
        .unwrap_or(false);
    if !state.is_running(&proc_id) && !svc_installed {
        match crate::supervisor::start(state, &proc_id, app) {
            Ok(_) => started = true,
            Err(start_err) => {
                // 正式端口被占用（常见：旧环境 MySQL 仍在 3306 运行）→ 用临时端口启动目标库完成导入
                match start_temp_instance(state, engine, &root_pwd) {
                    Ok(t) => {
                        active_port = t.port;
                        note = Some(format!(
                            "目标 {} 的端口 {} 当前被占用（例如旧环境 MySQL / 已安装服务仍在运行），已临时在端口 {} 启动并完成导入；停止占用 {} 的服务后启动 PHPDevo {}，导入的数据即可在正式端口访问。",
                            label, target_port, t.port, target_port, label
                        ));
                        temp_instance = Some(t);
                    }
                    Err(temp_err) => {
                        return Err(AppError::runtime(format!(
                            "{} 启动失败：{}；改用临时端口导入也失败：{}",
                            label,
                            start_err.message(),
                            temp_err.message()
                        )));
                    }
                }
            }
        }
    } else if svc_installed && !crate::supervisor::is_running_any(state, &proc_id) {
        crate::supervisor::start(state, &proc_id, app).map_err(|e| {
            AppError::runtime(format!(
                "{} 系统服务启动失败：{}（请确认端口 {} 未被占用，例如旧环境数据库已停止）",
                label,
                e.message(),
                target_port
            ))
        })?;
        started = true;
    }
    let mut ready = false;
    for _ in 0..90 {
        if mysql_ping(&target_client, active_port, "root", &root_pwd) {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !ready {
        return Err(AppError::runtime(format!(
            "目标数据库（127.0.0.1:{active_port}）未能就绪，请查看「日志」中数据库错误日志"
        )));
    }

    let src_client = PathBuf::from(input.client_exe.trim());
    if !src_client.is_file() {
        return Err(AppError::runtime(format!(
            "找不到源数据库客户端：{}",
            input.client_exe
        )));
    }
    let dump_exe = {
        let p = PathBuf::from(input.dump_exe.trim());
        if p.is_file() {
            p
        } else if target_dump.is_file() {
            target_dump
        } else {
            return Err(AppError::runtime(
                "找不到 mysqldump.exe（源环境与 PHPDevo 均未提供）",
            ));
        }
    };
    let gtid_off = mysqldump_supports_gtid_off(&dump_exe);

    // 大库导入临时放宽目标库刷盘/日志参数（仅本次迁移期间；结束时恢复默认值）
    let tuning = TuneTarget::new(&target_client, active_port, &root_pwd);

    let mut results: Vec<DbImportItem> = Vec::new();
    let databases: Vec<String> = input
        .databases
        .iter()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .collect();
    let total = databases.len();
    emit_db_progress(
        app,
        0,
        total,
        "",
        "preparing",
        format!("目标 {label} 已就绪（127.0.0.1:{active_port}），开始迁移 {total} 个数据库"),
        active_port,
    );
    let mut seq = 0usize;
    let mut cancelled_rest = false;
    for name in &databases {
        seq += 1;
        if cancelled_rest || is_cancelled() {
            cancelled_rest = true;
            results.push(DbImportItem {
                name: name.clone(),
                status: "skipped".into(),
                message: CANCEL_MSG.into(),
            });
            emit_db_progress(
                app,
                seq,
                total,
                name,
                "skipped",
                CANCEL_MSG.to_string(),
                active_port,
            );
            continue;
        }
        if !valid_db_name(name) {
            results.push(DbImportItem {
                name: name.clone(),
                status: "failed".into(),
                message: "数据库名包含非法字符".into(),
            });
            emit_db_progress(
                app,
                seq,
                total,
                name,
                "failed",
                "数据库名包含非法字符".to_string(),
                active_port,
            );
            continue;
        }
        let exists = target_db_exists(&target_client, active_port, "root", &root_pwd, name);
        if exists && !input.overwrite {
            results.push(DbImportItem {
                name: name.clone(),
                status: "skipped".into(),
                message: "目标库已存在（未勾选覆盖）".into(),
            });
            emit_db_progress(
                app,
                seq,
                total,
                name,
                "skipped",
                "目标库已存在（未勾选覆盖）".to_string(),
                active_port,
            );
            continue;
        }
        if exists && input.overwrite {
            let _ = run_mysql(
                &target_client,
                active_port,
                "root",
                &root_pwd,
                &format!("DROP DATABASE IF EXISTS `{name}`"),
            );
        }
        let create_sql = format!(
            "CREATE DATABASE IF NOT EXISTS `{name}` CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci"
        );
        let created = run_mysql(&target_client, active_port, "root", &root_pwd, &create_sql)
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !created {
            let message = format!("迁移失败：无法在目标数据库创建 `{name}`");
            results.push(DbImportItem {
                name: name.clone(),
                status: "failed".into(),
                message: message.clone(),
            });
            emit_db_progress(app, seq, total, name, "failed", message, active_port);
            continue;
        }

        emit_db_transfer(
            app,
            seq,
            total,
            name,
            "transferring",
            format!("正在迁移 {name}"),
            active_port,
            0,
            0,
            0,
        );

        // mysqldump 导出到 stdout → 直接写入目标 mysql 客户端 stdin（不落地 SQL 文件），
        // 同时包一层事务/校验关闭开关，避免逐条提交与二进制日志带来的大量磁盘同步。
        let mut dump_args: Vec<OsString> = vec![
            OsString::from("-h127.0.0.1"),
            OsString::from(format!("-P{}", input.port)),
            OsString::from(format!("-u{}", input.user)),
        ];
        if !input.password.is_empty() {
            dump_args.push(OsString::from(format!("-p{}", input.password)));
        }
        dump_args.extend([
            OsString::from("--default-character-set=utf8mb4"),
            OsString::from("--single-transaction"),
            OsString::from("--quick"),
            OsString::from("--routines"),
            OsString::from("--triggers"),
            OsString::from("--events"),
            OsString::from("--skip-lock-tables"),
            OsString::from("--max_allowed_packet=256M"),
        ]);
        let mut gtid_active = gtid_off;
        if gtid_active {
            dump_args.push(OsString::from("--set-gtid-purged=OFF"));
        }
        dump_args.push(OsString::from(name));

        let mut client_args: Vec<OsString> = vec![
            OsString::from("-h127.0.0.1"),
            OsString::from(format!("-P{active_port}")),
            OsString::from("-uroot"),
        ];
        if !root_pwd.is_empty() {
            client_args.push(OsString::from(format!("-p{root_pwd}")));
        }
        client_args.extend([
            OsString::from("--default-character-set=utf8mb4"),
            OsString::from("--max_allowed_packet=256M"),
            // 位置参数：导入目标库（等价 USE `db`）
            OsString::from(name),
        ]);

        let active_file = paths.state.join("migrate-active.json");
        let active_ctx = ActiveImportCtx {
            path: &active_file,
            engine: engine.name(),
            db: name,
            port: active_port,
        };
        let mut attempt = 0usize;
        let outcome = loop {
            attempt += 1;
            let r = stream_migrate_db(
                &dump_exe,
                &dump_args,
                &target_client,
                &client_args,
                Some(&active_ctx),
                &mut |bytes, total_bytes, rate| {
                    emit_db_transfer(
                        app,
                        seq,
                        total,
                        name,
                        "transferring",
                        format!("正在迁移 {name}"),
                        active_port,
                        bytes,
                        total_bytes,
                        rate,
                    );
                },
            );
            // 某些旧版 mysqldump 不识别 --set-gtid-purged：去掉该参数重试一次
            if let Err(ref e) = r {
                if gtid_active && attempt == 1 && e.contains("set-gtid-purged") && !is_cancelled() {
                    dump_args.retain(|a| a != "--set-gtid-purged=OFF");
                    gtid_active = false;
                    let _ = run_mysql(
                        &target_client,
                        active_port,
                        "root",
                        &root_pwd,
                        &format!("DROP DATABASE IF EXISTS `{name}`"),
                    );
                    let _ = run_mysql(&target_client, active_port, "root", &root_pwd, &create_sql);
                    continue;
                }
            }
            break r;
        };
        let _ = std::fs::remove_file(&active_file);
        let _ = std::fs::remove_file(paths.state.join(format!("migrate-{}.pid", engine.name())));

        match outcome {
            Ok(_bytes) => {
                results.push(DbImportItem {
                    name: name.clone(),
                    status: "imported".into(),
                    message: "已导入".into(),
                });
                emit_db_progress(
                    app,
                    seq,
                    total,
                    name,
                    "imported",
                    format!("{name} 已导入"),
                    active_port,
                );
            }
            Err(msg) => {
                // 失败或取消：清理未完成的半成品库，避免留下不完整数据
                let _ = run_mysql(
                    &target_client,
                    active_port,
                    "root",
                    &root_pwd,
                    &format!("DROP DATABASE IF EXISTS `{name}`"),
                );
                if msg == CANCEL_MSG {
                    cancelled_rest = true;
                    results.push(DbImportItem {
                        name: name.clone(),
                        status: "skipped".into(),
                        message: CANCEL_MSG.into(),
                    });
                    emit_db_progress(
                        app,
                        seq,
                        total,
                        name,
                        "skipped",
                        CANCEL_MSG.to_string(),
                        active_port,
                    );
                } else {
                    let message = format!("迁移失败：{}", truncate(&msg, 500));
                    results.push(DbImportItem {
                        name: name.clone(),
                        status: "failed".into(),
                        message: message.clone(),
                    });
                    emit_db_progress(app, seq, total, name, "failed", message, active_port);
                }
            }
        }
    }

    drop(tuning);
    // 临时实例在函数结束时由 Drop 关闭（先优雅 shutdown 再兜底 kill）
    drop(temp_instance);
    Ok(MigrateDbReport {
        target: input.target,
        started,
        results,
        note,
    })
}

/// 迁移期间临时放宽目标库刷盘与二进制日志（仅影响本次迁移），Drop 时恢复默认。
struct TuneTarget<'a> {
    client: &'a Path,
    port: u16,
    password: &'a str,
}

impl<'a> TuneTarget<'a> {
    fn new(client: &'a Path, port: u16, password: &'a str) -> Self {
        let _ = run_mysql(
            client,
            port,
            "root",
            password,
            "SET GLOBAL innodb_flush_log_at_trx_commit = 2; SET GLOBAL sync_binlog = 0",
        );
        Self {
            client,
            port,
            password,
        }
    }
}

impl Drop for TuneTarget<'_> {
    fn drop(&mut self) {
        let _ = run_mysql(
            self.client,
            self.port,
            "root",
            self.password,
            "SET GLOBAL innodb_flush_log_at_trx_commit = 1; SET GLOBAL sync_binlog = 1",
        );
    }
}

/// 临时端口的数据库实例：导入结束（或出错 / Drop）时通过 mysqladmin shutdown 关闭再兜底终止。
/// 进程放在 KILL_ON_JOB_CLOSE 的 Job 中：即使 PHPDevo 异常退出，Windows 也会随即结束临时实例，
/// 不会残留占用数据目录（否则正式启动 MySQL 会报 ibdata1 must be writable）。
struct TempMysqlInstance {
    port: u16,
    spawned: crate::supervisor::spawn::Spawned,
    admin_exe: PathBuf,
    root_password: String,
    ini_path: PathBuf,
    pid_path: PathBuf,
    active_path: PathBuf,
}

fn handle_exited(h: HANDLE) -> bool {
    matches!(unsafe { WaitForSingleObject(h, 0) }, WAIT_OBJECT_0)
}

fn process_exited(process: &std::os::windows::io::OwnedHandle) -> bool {
    handle_exited(HANDLE(process.as_raw_handle()))
}

impl Drop for TempMysqlInstance {
    fn drop(&mut self) {
        let mut args: Vec<OsString> = vec![
            OsString::from("-h127.0.0.1"),
            OsString::from(format!("-P{}", self.port)),
            OsString::from("-uroot"),
        ];
        if !self.root_password.is_empty() {
            args.push(OsString::from(format!("-p{}", self.root_password)));
        }
        args.push(OsString::from("shutdown"));
        let _ = crate::platform::run_capture(&self.admin_exe, &args, Duration::from_secs(15));
        for _ in 0..40 {
            if process_exited(&self.spawned.process) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if !process_exited(&self.spawned.process) {
            let _ = self.spawned.job.terminate_all(0);
            for _ in 0..20 {
                if process_exited(&self.spawned.process) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // spawned 在 Drop 返回后释放：Job 句柄关闭时 KILL_ON_JOB_CLOSE 再兜底一次
        let _ = std::fs::remove_file(&self.ini_path);
        let _ = std::fs::remove_file(&self.pid_path);
        let _ = std::fs::remove_file(&self.active_path);
    }
}

fn free_temp_port() -> Option<u16> {
    (23306u16..=23400).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok())
}

/// 把正式 my.ini 改写为临时实例配置：所有 `port=`（[mysqld]/[client]）改临时端口，
/// `pid-file` 改到独立的 `state/migrate-<engine>.pid`（不能沿用正式实例的 `state/mysql.pid`）。
fn patch_temp_ini(ini: &str, port: u16, pid_path: &str) -> String {
    let re_port = regex::Regex::new(r"(?m)^(\s*port\s*=\s*)\d+").unwrap();
    let out = re_port
        .replace_all(ini, |c: &regex::Captures| format!("{}{}", &c[1], port))
        .to_string();
    let re_pid = regex::Regex::new(r"(?m)^(\s*pid-file\s*=\s*).*$").unwrap();
    let pid_line = format!("${{1}}\"{pid_path}\"");
    if re_pid.is_match(&out) {
        re_pid.replace_all(&out, pid_line.as_str()).to_string()
    } else {
        format!("{}\npid-file=\"{pid_path}\"\n", out.trim_end())
    }
}

fn parse_ini_port(ini: &str) -> Option<u16> {
    let re = regex::Regex::new(r"(?m)^\s*port\s*=\s*(\d+)").unwrap();
    re.captures(ini)?.get(1)?.as_str().parse().ok()
}

/// 在空闲临时端口启动目标数据库实例（复用正式数据目录与配置），用于正式端口被旧环境占用时完成导入。
fn start_temp_instance(
    state: &AppState,
    engine: crate::services::DbEngine,
    root_pwd: &str,
) -> Result<TempMysqlInstance, AppError> {
    let paths = &state.paths;
    // 确保数据目录已初始化 + 正式 my.ini 为最新
    crate::services::mysql::prepare(state, engine)?;
    let (exe, ini, admin_exe, client) = db_tools(paths, engine);
    if !exe.is_file() {
        return Err(AppError::runtime(format!(
            "找不到数据库服务端：{}",
            exe.display()
        )));
    }
    let ini_text = std::fs::read_to_string(&ini).map_err(|e| AppError::io(&ini, e))?;
    let port = free_temp_port()
        .ok_or_else(|| AppError::runtime("找不到可用的临时数据库端口（23306–23400）"))?;
    let pid_path = paths.state.join(format!("migrate-{}.pid", engine.name()));
    let tmp_text = patch_temp_ini(
        &ini_text,
        port,
        &pid_path.to_string_lossy().replace('\\', "/"),
    );
    let tmp_ini = paths.state.join(format!("migrate-{}.ini", engine.name()));
    std::fs::write(&tmp_ini, tmp_text).map_err(|e| AppError::io(&tmp_ini, e))?;
    let _ = std::fs::remove_file(&pid_path);
    let log_dir = paths.logs.join(engine.name());
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("migrate-temp.stderr.log");
    let _ = std::fs::write(&log_path, "");
    let spec = crate::supervisor::spawn::SpawnSpec {
        exe: exe.clone(),
        args: vec![
            OsString::from(format!("--defaults-file={}", tmp_ini.display())),
            OsString::from("--console"),
        ],
        cwd: exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| paths.root.clone()),
        env: vec![],
        stdout: None,
        stderr: Some(log_path.clone()),
        force_quote_first: false,
    };
    let spawned = crate::supervisor::spawn::spawn_supervised(&spec).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_ini);
        AppError::runtime(format!(
            "{} 临时端口实例启动失败：{}",
            engine.label(),
            e.message()
        ))
    })?;
    let inst = TempMysqlInstance {
        port,
        spawned,
        admin_exe,
        root_password: root_pwd.to_string(),
        ini_path: tmp_ini,
        pid_path,
        active_path: paths.state.join("migrate-active.json"),
    };
    for _ in 0..120 {
        if process_exited(&inst.spawned.process) {
            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            return Err(AppError::runtime(format!(
                "{} 临时端口启动失败（进程提前退出）：{}",
                engine.label(),
                truncate(&tail, 500)
            )));
        }
        if mysql_ping(&client, port, "root", root_pwd) {
            return Ok(inst);
        }
        // 首次初始化的数据目录 root 无密码：按设置项设置 root 密码（与正式启动 ensure_root_password 等价）
        if mysql_ping(&client, port, "root", "") {
            let esc = root_pwd.replace('\'', "''");
            let sql =
                format!("ALTER USER 'root'@'localhost' IDENTIFIED BY '{esc}'; FLUSH PRIVILEGES;");
            if run_mysql(&client, port, "root", "", &sql)
                .map(|o| o.status.success())
                .unwrap_or(false)
                && mysql_ping(&client, port, "root", root_pwd)
            {
                return Ok(inst);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(AppError::runtime(format!(
        "{} 临时端口 {} 启动超时，详见 {}",
        engine.label(),
        port,
        log_path.display()
    )))
}

/// 数据库工具路径（服务端、客户端、管理客户端）。
fn db_tools(
    paths: &crate::state::Paths,
    engine: crate::services::DbEngine,
) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    match engine {
        crate::services::DbEngine::Mysql => (
            paths.mysql_bin("mysqld.exe"),
            paths.mysql_ini(),
            paths.mysql_bin("mysqladmin.exe"),
            paths.mysql_bin("mysql.exe"),
        ),
        crate::services::DbEngine::MariaDb => (
            paths.mariadb_bin("mysqld.exe"),
            paths.mariadb_ini(),
            crate::services::mariadb_admin_exe(paths),
            crate::services::mariadb_client_exe(paths),
        ),
    }
}

fn process_image(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// 仅终止本安装目录 `runtime/` 下指定文件名的数据库进程（防止 PID 复用误杀其它程序）。
fn kill_owned_db_pid(paths: &crate::state::Paths, pid: u32, names: &[&str]) -> bool {
    if pid == 0 || pid == 4 || pid == std::process::id() {
        return false;
    }
    let Some(img) = process_image(pid) else {
        return false;
    };
    let norm = img.replace('\\', "/").to_lowercase();
    let rt = paths
        .runtime
        .to_string_lossy()
        .replace('\\', "/")
        .to_lowercase();
    if !norm.starts_with(&rt) {
        return false;
    }
    let base = Path::new(&norm)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if !names.iter().any(|n| n.eq_ignore_ascii_case(&base)) {
        return false;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(h, 1).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

fn pid_listening_on(port: u16) -> Option<u32> {
    let list = crate::ports::list_listeners(&[]).ok()?;
    list.into_iter()
        .find(|p| p.port == port && p.state.eq_ignore_ascii_case("LISTEN"))
        .map(|p| p.owner.pid)
}

fn wait_port_free(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pid_listening_on(port).is_none() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// 启动清理（需在 supervisor 启动受监督服务之前调用）：处理上次异常退出遗留的数据库迁移临时实例。
///
/// 正常结束时会由 `TempMysqlInstance::Drop` 关闭；若应用在导入过程中被关闭 / 崩溃，
/// 旧版会留下占用数据目录的 mysqld 与导入客户端（导致正式 MySQL 报 `ibdata1 must be writable`）。
/// 这里依次：终止遗留导入客户端 → 删除未完成的目标库 → 优雅关闭临时实例（失败则强制终止）→ 清理临时文件。
pub fn cleanup_stale_migration(paths: &crate::state::Paths, settings: &crate::state::Settings) {
    let active_file = paths.state.join("migrate-active.json");
    let active: Option<ActiveImport> = std::fs::read_to_string(&active_file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let mut had_stale = active_file.is_file();
    let ini_pairs = [
        ("mysql", "migrate-mysql.ini"),
        ("mariadb", "migrate-mariadb.ini"),
    ];
    for (engine_id, ini_name) in ini_pairs {
        let ini = paths.state.join(ini_name);
        if !ini.is_file() {
            continue;
        }
        had_stale = true;
        let engine = if engine_id == "mariadb" {
            crate::services::DbEngine::MariaDb
        } else {
            crate::services::DbEngine::Mysql
        };
        let (_server, _ini, admin, client) = db_tools(paths, engine);
        let text = std::fs::read_to_string(&ini).unwrap_or_default();
        let port = parse_ini_port(&text).unwrap_or(0);
        let pwd = settings.db_root_password.clone();
        if port > 0 {
            if let Some(a) = active
                .as_ref()
                .filter(|a| a.engine == engine_id && a.port == port)
            {
                // 1) 终止遗留导入客户端与导出进程：连接断开后服务端回滚未完成事务、释放元数据锁
                if let Some(pid) = a.dump_pid {
                    let _ = kill_owned_db_pid(paths, pid, &["mysqldump.exe", "mariadb-dump.exe"]);
                }
                if let Some(pid) = a.client_pid {
                    if kill_owned_db_pid(paths, pid, &["mysql.exe", "mariadb.exe"]) {
                        std::thread::sleep(Duration::from_millis(600));
                    }
                }
                // 2) 删除未完成导入的半成品库（下次迁移会完整重新导入；已完成的库不受影响）
                if valid_db_name(&a.db) && client.is_file() {
                    let _ = run_mysql(
                        &client,
                        port,
                        "root",
                        &pwd,
                        &format!("DROP DATABASE IF EXISTS `{}`", a.db),
                    );
                }
            }
            // 3) 关闭临时端口实例
            if admin.is_file() {
                let mut args: Vec<OsString> = vec![
                    OsString::from("-h127.0.0.1"),
                    OsString::from(format!("-P{port}")),
                    OsString::from("-uroot"),
                ];
                if !pwd.is_empty() {
                    args.push(OsString::from(format!("-p{pwd}")));
                }
                args.push(OsString::from("shutdown"));
                let _ = crate::platform::run_capture(&admin, &args, Duration::from_secs(20));
            }
            // 4) 等待端口释放；仍占用则按监听 PID 强制终止（仅限本安装目录 runtime 下的 mysqld / mariadbd）
            if !wait_port_free(port, Duration::from_secs(8)) {
                if let Some(pid) = pid_listening_on(port) {
                    if kill_owned_db_pid(paths, pid, &["mysqld.exe", "mariadbd.exe"]) {
                        let _ = wait_port_free(port, Duration::from_secs(4));
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&ini);
        let _ = std::fs::remove_file(paths.state.join(format!("migrate-{engine_id}.pid")));
    }
    if had_stale {
        let _ = std::fs::remove_file(&active_file);
        let _ = std::fs::remove_file(paths.state.join("migrate-mysql.pid"));
        let _ = std::fs::remove_file(paths.state.join("migrate-mariadb.pid"));
        // 清理遗留的迁移临时目录（旧版导入 SQL 可能达数 GB）与临时错误文件
        let _ = std::fs::remove_dir_all(paths.cache.join("migrate"));
        for eng in ["mysql", "mariadb"] {
            let _ = std::fs::remove_file(paths.logs.join(eng).join("migrate-temp.stderr.log"));
        }
        if let Ok(rd) = std::fs::read_dir(&paths.state) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("migrate-dump-") || name.starts_with("migrate-import-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.trim().replace(['\r', '\n'], " ");
    if s.chars().count() <= max {
        s
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

fn valid_db_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$' | '.'))
}

fn mysql_args(port: u16, user: &str, password: &str, sql: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from(format!("-u{user}")),
    ];
    if !password.is_empty() {
        args.push(OsString::from(format!("-p{password}")));
    }
    args.extend([
        OsString::from("-N"),
        OsString::from("-B"),
        OsString::from("-e"),
        OsString::from(sql),
    ]);
    args
}

fn run_mysql(
    client: &Path,
    port: u16,
    user: &str,
    password: &str,
    sql: &str,
) -> Result<Output, AppError> {
    crate::platform::run_capture(
        client,
        &mysql_args(port, user, password, sql),
        Duration::from_secs(30),
    )
}

fn mysql_ping(client: &Path, port: u16, user: &str, password: &str) -> bool {
    run_mysql(client, port, user, password, "SELECT 1")
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn target_db_exists(client: &Path, port: u16, user: &str, password: &str, db: &str) -> bool {
    let sql =
        format!("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME='{db}'");
    run_mysql(client, port, user, password, &sql)
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false)
}

/// 判断 mysqldump 是否支持 `--set-gtid-purged`（MySQL 5.6+ 支持；MariaDB 与更老版本不支持）。
fn mysqldump_supports_gtid_off(dump_exe: &Path) -> bool {
    let Ok(o) = crate::platform::run_capture(
        dump_exe,
        &[OsString::from("--version")],
        Duration::from_secs(3),
    ) else {
        return false;
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    if text.to_lowercase().contains("mariadb") {
        return false;
    }
    let re = regex::Regex::new(r"Ver\s+(\d+)\.(\d+)").unwrap();
    match re.captures(&text) {
        Some(c) => {
            let major: u32 = c[1].parse().unwrap_or(0);
            let minor: u32 = c[2].parse().unwrap_or(0);
            major > 5 || (major == 5 && minor >= 6)
        }
        None => false,
    }
}

const STREAM_HEADER: &str =
    "SET autocommit=0;\nSET unique_checks=0;\nSET foreign_key_checks=0;\nSET sql_log_bin=0;\n";
const STREAM_FOOTER: &str = "\nCOMMIT;\nSET autocommit=1;\n";

fn read_text_trim(path: &Path) -> String {
    std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).trim().to_string())
        .unwrap_or_default()
}

fn write_active_file(
    ctx: &ActiveImportCtx,
    port: u16,
    client_pid: Option<u32>,
    dump_pid: Option<u32>,
) {
    let data = ActiveImport {
        engine: ctx.engine.to_string(),
        port,
        db: ctx.db.to_string(),
        client_pid,
        dump_pid,
    };
    if let Ok(json) = serde_json::to_string(&data) {
        let tmp = ctx.path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, ctx.path);
        }
    }
}

/// 流式迁移单个数据库：mysqldump 输出经管道直接写入目标 mysql 客户端，不落地 SQL 文件。
///
/// 性能与可靠性要点：
/// - 不写临时 SQL 文件：大库迁移省去一次写盘 + 一次读盘（4GB 库约省 8GB 磁盘 IO）；
/// - 导入会话包在单个事务里（`SET autocommit=0` … `COMMIT`），结束时一次性提交；
///   同时关闭唯一性检查 / 外键检查 / 二进制日志（`sql_log_bin=0`）；
/// - 不再设置 30 分钟总超时（大库在慢盘上本来就可能更久）；改为「15 分钟无任何字节进展」才判定卡死；
/// - 导出与导入任一端失败都会立即终止另一端，并由调用方删除未完成的半成品库；
/// - 支持取消（`migrate_cancel`）：中止两端进程并回滚当前库。
pub fn stream_migrate_db(
    dump_exe: &Path,
    dump_args: &[OsString],
    client: &Path,
    client_args: &[OsString],
    active: Option<&ActiveImportCtx>,
    on_progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<u64, String> {
    use std::os::windows::process::CommandExt;
    let dir = active
        .and_then(|a| a.path.parent().map(Path::to_path_buf))
        .unwrap_or_else(std::env::temp_dir);
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    let dump_err_path = dir.join(format!("migrate-dump-{stamp}.err"));
    let imp_err_path = dir.join(format!("migrate-import-{stamp}.err"));
    let _ = std::fs::remove_file(&dump_err_path);
    let _ = std::fs::remove_file(&imp_err_path);
    let dump_err =
        std::fs::File::create(&dump_err_path).map_err(|e| format!("无法创建导出日志：{e}"))?;
    let imp_err =
        std::fs::File::create(&imp_err_path).map_err(|e| format!("无法创建导入日志：{e}"))?;
    let mut dump = Command::new(dump_exe)
        .args(dump_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(dump_err))
        .creation_flags(crate::platform::CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("无法启动导出程序：{e}"))?;
    let mut imp = match Command::new(client)
        .args(client_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(imp_err))
        .creation_flags(crate::platform::CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = dump.kill();
            let _ = dump.wait();
            return Err(format!("无法启动导入客户端：{e}"));
        }
    };
    if let Some(ctx) = active {
        write_active_file(ctx, ctx.port, Some(imp.id()), Some(dump.id()));
    }
    let (Some(mut dump_out), Some(mut imp_in)) = (dump.stdout.take(), imp.stdin.take()) else {
        let _ = dump.kill();
        let _ = imp.kill();
        return Err("无法建立数据传输通道".into());
    };
    if let Err(e) = imp_in.write_all(STREAM_HEADER.as_bytes()) {
        let _ = dump.kill();
        let _ = imp.kill();
        let _ = std::fs::remove_file(&dump_err_path);
        let _ = std::fs::remove_file(&imp_err_path);
        return Err(format!("写入目标数据库失败：{e}"));
    }

    let bytes = Arc::new(AtomicU64::new(0));
    let counter = bytes.clone();
    let (pump_tx, pump_rx) = mpsc::channel::<Result<u64, String>>();
    let (eof_tx, eof_rx) = mpsc::channel::<()>();
    let (footer_tx, footer_rx) = mpsc::channel::<bool>();
    std::thread::spawn(move || {
        let res = (|| -> Result<u64, String> {
            let mut buf = vec![0u8; 1 << 20];
            loop {
                if is_cancelled() {
                    return Err(CANCEL_MSG.to_string());
                }
                let n = match dump_out.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        if is_cancelled() {
                            return Err(CANCEL_MSG.to_string());
                        }
                        return Err(format!("读取导出数据失败：{e}"));
                    }
                };
                imp_in
                    .write_all(&buf[..n])
                    .map_err(|e| format!("写入目标数据库失败：{e}"))?;
                counter.fetch_add(n as u64, Ordering::Relaxed);
            }
            let _ = eof_tx.send(());
            // 只有导出程序正常结束才提交；否则直接关闭连接让服务端回滚
            let commit = footer_rx
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or(false);
            if !commit {
                return Err("导出未正常结束，已回滚本次导入".to_string());
            }
            imp_in
                .write_all(STREAM_FOOTER.as_bytes())
                .map_err(|e| format!("提交目标数据库失败：{e}"))?;
            imp_in
                .flush()
                .map_err(|e| format!("提交目标数据库失败：{e}"))?;
            Ok(counter.load(Ordering::Relaxed))
        })();
        let _ = pump_tx.send(res);
        // dump_out / imp_in 在此释放：关闭管道，通知两端退出
    });

    let mut dump_exit: Option<std::process::ExitStatus> = None;
    let mut imp_exit: Option<std::process::ExitStatus> = None;
    let mut pump_result: Option<Result<u64, String>> = None;
    let mut footer_tx = Some(footer_tx);
    let mut last_count = 0u64;
    let mut last_change = Instant::now();
    let mut last_emit = Instant::now();
    let mut emitted = 0u64;
    let mut eof_seen: Option<Instant> = None;
    let mut footer_decided = false;
    let mut cancel_since: Option<Instant> = None;
    let mut stalled = false;
    let mut done_since: Option<Instant> = None;

    loop {
        if pump_result.is_none() {
            match pump_rx.try_recv() {
                Ok(r) => pump_result = Some(r),
                Err(mpsc::TryRecvError::Disconnected) => {
                    pump_result = Some(Err("数据传输通道意外关闭".into()))
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if dump_exit.is_none() {
            if let Ok(Some(st)) = dump.try_wait() {
                dump_exit = Some(st);
            }
        }
        if imp_exit.is_none() {
            if let Ok(Some(st)) = imp.try_wait() {
                imp_exit = Some(st);
            }
        }
        let cur = bytes.load(Ordering::Relaxed);
        if cur > last_count {
            last_count = cur;
            last_change = Instant::now();
        }
        if pump_result.is_none() && eof_rx.try_recv().is_ok() {
            eof_seen = Some(Instant::now());
        }
        // 导出结束：确认 mysqldump 成功后再让导入端提交
        if let Some(started) = eof_seen {
            if !footer_decided {
                if let Some(st) = dump_exit {
                    footer_decided = true;
                    let allow = st.success() && !is_cancelled();
                    if let Some(tx) = footer_tx.take() {
                        let _ = tx.send(allow);
                    }
                } else if started.elapsed() > Duration::from_secs(20) {
                    let _ = dump.kill();
                }
            }
        }
        if is_cancelled() {
            let since = *cancel_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(250) {
                let _ = dump.kill();
                let _ = imp.kill();
            }
        }
        // 导入端提前失败：结束导出端，避免长时间等待
        if let Some(st) = imp_exit {
            if !st.success() {
                let _ = dump.kill();
            }
        }
        if pump_result.is_none() && last_emit.elapsed() >= Duration::from_millis(400) {
            let secs = last_emit.elapsed().as_secs_f64().max(0.001);
            let rate = ((cur.saturating_sub(emitted)) as f64 / secs) as u64;
            on_progress(cur, 0, rate);
            last_emit = Instant::now();
            emitted = cur;
        }
        if !is_cancelled()
            && pump_result.is_none()
            && last_change.elapsed() > Duration::from_secs(900)
        {
            stalled = true;
            let _ = dump.kill();
            let _ = imp.kill();
        }
        if pump_result.is_some() {
            if dump_exit.is_some() && imp_exit.is_some() {
                break;
            }
            let since = *done_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(10) {
                let _ = dump.kill();
                let _ = imp.kill();
            }
            if since.elapsed() > Duration::from_secs(20) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    // 防止线程仍阻塞在管道读写上：管道两端已关闭，线程会自行退出
    let _ = footer_tx.take();
    if pump_result.is_none() {
        pump_result = match pump_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(r) => Some(r),
            Err(_) => Some(Err("迁移进程未正常结束".into())),
        };
    }
    let dump_text = clean_mysql_stderr(&read_text_trim(&dump_err_path));
    let imp_text = clean_mysql_stderr(&read_text_trim(&imp_err_path));
    let _ = std::fs::remove_file(&dump_err_path);
    let _ = std::fs::remove_file(&imp_err_path);
    let dump_code = dump_exit.and_then(|s| s.code());
    let imp_code = imp_exit.and_then(|s| s.code());
    let pump_err = match &pump_result {
        Some(Err(e)) => Some(e.clone()),
        _ => None,
    };
    let all_ok = matches!((&dump_exit, &imp_exit, &pump_result), (Some(d), Some(i), Some(Ok(_))) if d.success() && i.success());
    if all_ok {
        return Ok(bytes.load(Ordering::Relaxed));
    }
    if is_cancelled() {
        return Err(CANCEL_MSG.to_string());
    }
    if stalled {
        return Err(
            "迁移长时间无进展（超过 15 分钟），已中止；请检查旧数据库或磁盘状态后重试".into(),
        );
    }
    let imp_ok = imp_exit.map(|s| s.success()).unwrap_or(false);
    let dump_ok = dump_exit.map(|s| s.success()).unwrap_or(false);
    if !imp_ok {
        let detail = if !imp_text.is_empty() {
            imp_text
        } else if let Some(e) = pump_err {
            e
        } else {
            format!("导入客户端退出码 {:?}", imp_code)
        };
        return Err(format!("导入失败：{detail}"));
    }
    if !dump_ok {
        let detail = if !dump_text.is_empty() {
            dump_text
        } else {
            format!("导出程序退出码 {:?}", dump_code)
        };
        return Err(format!("导出失败：{detail}"));
    }
    if let Some(e) = pump_err {
        return Err(e);
    }
    Err(format!(
        "迁移未正常完成（导入退出码 {:?}，导出退出码 {:?}）",
        imp_code, dump_code
    ))
}

/// 过滤 mysql 命令行密码的常规告警（Using a password on the command line interface can be insecure），
/// 只保留真正的错误信息。
fn clean_mysql_stderr(raw: &str) -> String {
    raw.lines()
        .filter(|l| !l.contains("Using a password on the command line interface can be insecure"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_mysql_stderr_drops_password_warning() {
        let raw = "mysql: [Warning] Using a password on the command line interface can be insecure.\r\nERROR 1046 (3D000) at line 22: No database selected\r\n";
        assert_eq!(
            clean_mysql_stderr(raw),
            "ERROR 1046 (3D000) at line 22: No database selected"
        );
        // 仅告警时返回空串（由调用方回退为退出码提示）
        assert!(clean_mysql_stderr(
            "mysql: [Warning] Using a password on the command line interface can be insecure.\n"
        )
        .is_empty());
    }

    #[test]
    fn patch_temp_ini_rewrites_ports_and_pid_file_only() {
        let ini = "[mysqld]\nbasedir=\"D:/PHPDevo/runtime/mysql/\"\ndatadir=\"D:/PHPDevo/data/mysql-8.4/\"\nport=3306\nbind-address=127.0.0.1\nlog-error=\"D:/PHPDevo/logs/mysql/error.log\"\npid-file=\"D:/PHPDevo/state/mysql.pid\"\n[client]\nport=3306\ndefault-character-set=utf8mb4\n";
        let out = patch_temp_ini(ini, 23306, "D:/PHPDevo/state/migrate-mysql.pid");
        // [mysqld] 与 [client] 的 port 都改临时端口
        assert_eq!(out.matches("port=23306").count(), 2);
        assert!(!out.contains("port=3306"));
        // pid-file 指向独立文件，不占用正式实例的 mysql.pid
        assert!(out.contains("pid-file=\"D:/PHPDevo/state/migrate-mysql.pid\""));
        assert!(!out.contains("state/mysql.pid"));
        // 数据目录与基于目录保持不变
        assert!(out.contains("datadir=\"D:/PHPDevo/data/mysql-8.4/\""));
        assert!(out.contains("basedir=\"D:/PHPDevo/runtime/mysql/\""));
        assert_eq!(parse_ini_port(&out), Some(23306));
        // 没有 pid-file 行时自动追加
        let out2 = patch_temp_ini("[mysqld]\nport=3306\n", 23307, "C:/x/migrate.pid");
        assert!(out2.contains("port=23307"));
        assert!(out2.contains("pid-file=\"C:/x/migrate.pid\""));
    }

    #[test]
    fn valid_db_name_rules() {
        assert!(valid_db_name("devo_2026"));
        assert!(valid_db_name("my-db.v2"));
        assert!(!valid_db_name(""));
        assert!(!valid_db_name("bad name"));
        assert!(!valid_db_name("x`; DROP DATABASE y"));
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn migration_cleanup_guard_removes_all_residue() {
        let root = std::env::temp_dir().join("phpdevo-mig-cleanup-test");
        let _ = std::fs::remove_dir_all(&root);
        let paths = crate::state::Paths {
            runtime: root.join("runtime"),
            servers: root.join("servers"),
            config: root.join("config"),
            data: root.join("data"),
            logs: root.join("logs"),
            cache: root.join("cache"),
            state: root.join("state"),
            root: root.clone(),
        };
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(paths.cache.join("migrate")).unwrap();
        std::fs::create_dir_all(paths.logs.join("mysql")).unwrap();
        std::fs::write(paths.state.join("migrate-active.json"), "{}").unwrap();
        std::fs::write(paths.state.join("migrate-mysql.ini"), "x").unwrap();
        std::fs::write(paths.state.join("migrate-mysql.pid"), "1").unwrap();
        std::fs::write(paths.state.join("migrate-dump-1.err"), "x").unwrap();
        std::fs::write(paths.state.join("migrate-import-1.err"), "x").unwrap();
        std::fs::write(paths.cache.join("migrate").join("big.sql"), "x").unwrap();
        std::fs::write(
            paths.logs.join("mysql").join("migrate-temp.stderr.log"),
            "x",
        )
        .unwrap();
        assert!(paths.cache.join("migrate").is_dir());
        {
            let _guard = MigrationCleanup {
                paths: &paths,
                engine: "mysql",
            };
        }
        assert!(!paths.state.join("migrate-active.json").exists());
        assert!(!paths.state.join("migrate-mysql.ini").exists());
        assert!(!paths.state.join("migrate-mysql.pid").exists());
        assert!(!paths.state.join("migrate-dump-1.err").exists());
        assert!(!paths.state.join("migrate-import-1.err").exists());
        assert!(!paths.cache.join("migrate").exists());
        assert!(!paths
            .logs
            .join("mysql")
            .join("migrate-temp.stderr.log")
            .exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
