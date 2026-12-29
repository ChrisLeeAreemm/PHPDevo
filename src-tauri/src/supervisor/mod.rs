//! 进程监督：start / stop / restart / status / stop_all（6.3 / 6.4 / 8.3）。

pub mod job;
pub mod monitor;
pub mod spawn;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use windows::Win32::System::Console::{
    AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT,
};

use crate::engine::EngineKind;
use crate::error::AppError;
use crate::models::{Notice, ServiceStatus};
use crate::services::{self, PostStart, StopStrategy};
use crate::state::{AppState, Paths};

use monitor::{ProcEntry, ProcState};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcId {
    /// 当前引擎（由 settings.engine 决定是 nginx 还是 apache）
    Engine,
    /// PHP FastCGI 池，如 "8.3"
    PhpFcg(String),
    Mysql,
    MariaDb,
    Redis,
    /// 站点 id（Webman）
    Cli(String),
    /// 一次性 Composer 进程（站点 id）
    Composer(String),
}

/// 日志/展示用 id：engine / php_fcg.8.3 / mysql / mariadb / redis / cli.<site> / composer.<site>
pub fn proc_log_id(id: &ProcId) -> String {
    match id {
        ProcId::Engine => "engine".to_string(),
        ProcId::PhpFcg(v) => format!("php_fcg.{v}"),
        ProcId::Mysql => "mysql".to_string(),
        ProcId::MariaDb => "mariadb".to_string(),
        ProcId::Redis => "redis".to_string(),
        ProcId::Cli(s) => format!("cli.{s}"),
        ProcId::Composer(s) => format!("composer.{s}"),
    }
}

pub fn log_paths(paths: &Paths, id: &ProcId) -> (PathBuf, PathBuf) {
    let base = proc_log_id(id);
    (
        paths.logs.join(format!("{base}.stdout.log")),
        paths.logs.join(format!("{base}.stderr.log")),
    )
}

pub fn proc_label(id: &ProcId, state: &AppState) -> String {
    match id {
        ProcId::Engine => format!("{}（Web 引擎）", state.settings.read().engine.label()),
        ProcId::PhpFcg(v) => format!("PHP {v} FastCGI"),
        ProcId::Mysql => "MySQL".to_string(),
        ProcId::MariaDb => "MariaDB".to_string(),
        ProcId::Redis => "Redis".to_string(),
        ProcId::Cli(s) => {
            let name = state.sites.read().get(s).map(|x| x.name.clone());
            match name {
                Some(n) => format!("{n}（CLI）"),
                None => format!("CLI {s}"),
            }
        }
        ProcId::Composer(s) => format!("Composer（{s}）"),
    }
}

/// 数据库对应的系统服务类型 id（MySQL / MariaDB 可选服务模式）。
fn db_service_kind(id: &ProcId) -> Option<&'static str> {
    match id {
        ProcId::Mysql => Some("mysql"),
        ProcId::MariaDb => Some("mariadb"),
        _ => None,
    }
}

/// 未受监督进程托管时，查询对应系统服务是否正在运行（服务模式）。
fn service_running_state(id: &ProcId, state: &AppState) -> Option<String> {
    let kind = match id {
        ProcId::Engine => state.settings.read().engine.runtime_id(),
        ProcId::Mysql => "mysql",
        ProcId::MariaDb => "mariadb",
        _ => return None,
    };
    let (installed, st) = services::system_service::query_by_kind(kind);
    if !installed {
        return None;
    }
    Some(if st == "RUNNING" {
        "running".to_string()
    } else {
        "stopped".to_string()
    })
}

/// 是否正在运行（受监督进程或服务模式下的 Windows 系统服务）。
pub fn is_running_any(state: &AppState, id: &ProcId) -> bool {
    if state.is_running(id) {
        return true;
    }
    service_running_state(id, state).as_deref() == Some("running")
}

/// 准备数据目录骨架（4.2）。
pub fn ensure_dirs(paths: &Paths) -> Result<(), AppError> {
    let dirs = [
        paths.runtime.clone(),
        paths
            .servers
            .join("nginx")
            .join("conf")
            .join("conf.d")
            .join("php"),
        paths
            .servers
            .join("nginx")
            .join("conf")
            .join("conf.d")
            .join("sites"),
        paths.servers.join("nginx").join("logs"),
        paths.servers.join("nginx").join("temp").join("client_body"),
        paths.servers.join("nginx").join("temp").join("proxy"),
        paths.servers.join("nginx").join("temp").join("fastcgi"),
        paths.servers.join("nginx").join("temp").join("uwsgi"),
        paths.servers.join("nginx").join("temp").join("scgi"),
        paths.config.join("nginx").join("conf.d").join("php"),
        paths.config.join("nginx").join("conf.d").join("sites"),
        paths.config.join("apache").join("conf").join("extra"),
        paths.config.join("php"),
        paths.config.join("mysql"),
        paths.config.join("mariadb"),
        paths.config.join("redis"),
        paths.config.join("composer"),
        paths.data.join("www").join("default"),
        // 数据库/缓存数据目录（mysql-8.4 / mysql-5.7 / mariadb-11.8 / redis-8.12）不预创建：
        // 由各服务 prepare/ensure 按需创建，避免升级时先建出空目录而挡住旧目录迁移。
        paths.data.join("php-session"),
        paths.data.join("php-tmp"),
        paths.data.join("composer").join("cache"),
        paths.data.join("tools").join("composer"),
        paths.logs.join("mysql"),
        paths.logs.join("mariadb"),
        paths.logs.join("redis"),
        paths.cache.join("downloads"),
        paths.state.join("hosts-backup"),
        paths.apache_logs(),
    ];
    for d in dirs {
        std::fs::create_dir_all(&d).map_err(|e| AppError::io(&d, e))?;
    }
    Ok(())
}

pub fn emit_status(app: &AppHandle, s: &ServiceStatus) {
    let _ = app.emit("service://status", s.clone());
}

fn emit_plain(app: Option<&AppHandle>, id: &ProcId, state: &AppState, st: &str) {
    if let Some(app) = app {
        let s = ServiceStatus {
            id: id.clone(),
            state: st.to_string(),
            pid: state.running_pid(id),
            exit_code: None,
            started_at: None,
            log_id: proc_log_id(id),
            label: proc_label(id, state),
        };
        emit_status(app, &s);
    }
}

fn running_status(entry: &ProcEntry, state: &AppState) -> ServiceStatus {
    ServiceStatus {
        id: entry.id.clone(),
        state: entry.state_str().to_string(),
        pid: Some(entry.pid),
        exit_code: None,
        started_at: Some(monitor::format_system_time(entry.started_at)),
        log_id: proc_log_id(&entry.id),
        label: proc_label(&entry.id, state),
    }
}

/// 启动受监督服务（幂等：已在运行直接返回）。
pub fn start(state: &AppState, id: &ProcId, app: &AppHandle) -> Result<ServiceStatus, AppError> {
    // 1) 幂等：已在运行
    {
        let procs = state.procs.lock();
        if let Some(e) = procs.get(id) {
            if matches!(e.state, ProcState::Running | ProcState::Starting) {
                return Ok(running_status(e, state));
            }
        }
    }
    // 清理已退出的残留登记
    {
        let mut procs = state.procs.lock();
        if procs
            .get(id)
            .map(|e| matches!(e.state, ProcState::Exited(_)))
            .unwrap_or(false)
        {
            procs.remove(id);
        }
    }

    // 2) 服务模式（仅 Engine）：由 SCM 管理，经 elevated helper 启停
    if matches!(id, ProcId::Engine) {
        let kind = state.settings.read().engine;
        if services::system_service::is_installed(kind) {
            // 服务模式下 Web 引擎由 Windows 服务托管，但各 PHP FastCGI 池仍由本程序启动：
            // 一键启动 / 启动引擎前先确保所有被启用站点引用的 PHP 版本池已启动。
            services::render_engine(state, kind)?;
            services::php_fcgi::ensure_referenced(state, app)?;
            let req = serde_json::json!({
                "kind": kind.runtime_id(),
                "root": state.paths.root.to_string_lossy(),
            });
            crate::elevated::run_privileged(&state.app_exe, "service-start", &req)?;
            let (_, svc_state) = services::system_service::query_service(kind.service_name());
            let status = ServiceStatus {
                id: id.clone(),
                state: if svc_state == "RUNNING" {
                    "running".into()
                } else {
                    "stopped".into()
                },
                pid: None,
                exit_code: None,
                started_at: None,
                log_id: proc_log_id(id),
                label: proc_label(id, state),
            };
            emit_status(app, &status);
            return Ok(status);
        }
    }

    // 2.1) 服务模式（MySQL / MariaDB）：由 SCM 管理，经 elevated helper 启动
    if let Some(svc_kind) = db_service_kind(id) {
        if services::system_service::is_installed_by_kind(svc_kind) {
            let req = serde_json::json!({
                "kind": svc_kind,
                "root": state.paths.root.to_string_lossy(),
            });
            crate::elevated::run_privileged(&state.app_exe, "service-start", &req)?;
            if svc_kind == "mysql" {
                services::mysql::ensure_native_root_auth_best_effort(
                    state,
                    services::DbEngine::Mysql,
                );
            }
            let (_, svc_state) = services::system_service::query_by_kind(svc_kind);
            let status = ServiceStatus {
                id: id.clone(),
                state: if svc_state == "RUNNING" {
                    "running".into()
                } else {
                    "stopped".into()
                },
                pid: None,
                exit_code: None,
                started_at: None,
                log_id: proc_log_id(id),
                label: proc_label(id, state),
            };
            emit_status(app, &status);
            return Ok(status);
        }
    }

    // 3) 引擎：先占槽位（互斥约束与端口无关）
    let mut acquired_engine: Option<EngineKind> = None;
    if matches!(id, ProcId::Engine) {
        let kind = state.settings.read().engine;
        state.engine.acquire(kind)?;
        acquired_engine = Some(kind);
    }

    let result = (|| -> Result<ServiceStatus, AppError> {
        // 4) 引擎启动前：渲染配置 + 为启用站点的 PHP 版本启动 FastCGI 池
        if matches!(id, ProcId::Engine) {
            let kind = state.settings.read().engine;
            services::render_engine(state, kind)?;
            services::php_fcgi::ensure_referenced(state, app)?;
        }
        // 4.5) PHP FastCGI 池：php-cgi-spawner 缺失时自动安装（默认随 PHP 安装/启动）
        if matches!(id, ProcId::PhpFcg(_)) {
            services::php_fcgi::ensure_spawner(app)?;
        }
        // 5) 生成 ServiceSpec（内部完成目录准备/配置渲染/初始化）
        let spec = services::spec(state, id)?;
        // 6) 端口冲突拦截：被占用（无论是否本程序管理）都阻止启动
        if let Some(d) = crate::ports::diagnose(state, &spec.required_ports)
            .into_iter()
            .next()
        {
            return Err(AppError::Port(d));
        }
        // 7) 创建受监督进程（SUSPENDED → Job → Resume）
        let spawned = spawn::spawn_supervised(&spec.spawn)?;
        let pid = spawned.pid;
        let job = Arc::new(spawned.job);
        let monitor_proc = spawned
            .process
            .try_clone()
            .map_err(|e| AppError::runtime(format!("克隆进程句柄失败：{e}")))?;
        let entry = ProcEntry {
            id: id.clone(),
            pid,
            process: spawned.process,
            job: job.clone(),
            started_at: SystemTime::now(),
            spec_display: spec.display.clone(),
            state: ProcState::Running,
            stop: spec.stop.clone(),
            stop_timeout: spec.stop_timeout,
        };
        state.procs.lock().insert(id.clone(), entry);
        crate::state::update_recovery(state);

        let status = ServiceStatus {
            id: id.clone(),
            state: "running".to_string(),
            pid: Some(pid),
            exit_code: None,
            started_at: Some(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
            log_id: proc_log_id(id),
            label: proc_label(id, state),
        };
        emit_status(app, &status);
        monitor::spawn_monitor(app.clone(), id.clone(), monitor_proc, job.clone(), pid);

        // 8) 启动后钩子（如数据库首次启动设置 root 密码）
        match spec.post_start {
            PostStart::None => {}
            PostStart::DbSetRootPassword(engine) => {
                if let Err(e) = services::mysql::ensure_root_password(state, engine) {
                    let _ = app.emit(
                        "app://notice",
                        Notice {
                            level: "warn".to_string(),
                            title: format!("{} 初始化", engine.label()),
                            message: e.message(),
                            action: None,
                        },
                    );
                }
            }
        }
        Ok(status)
    })();

    if result.is_err() {
        if let Some(kind) = acquired_engine {
            state.engine.release(kind);
        }
    }
    result
}

/// 向目标进程的控制台发送 Ctrl+Break（依赖 CREATE_NEW_PROCESS_GROUP）。
///
/// 目标进程以 `CREATE_NEW_PROCESS_GROUP` 创建，进程组 ID 即其 PID。
/// 必须发给 `pid` 而不是 `0`：`0` 会广播到共享该控制台的全部进程——包括 Attach 后的
/// 本进程自身，默认处理器会直接结束 PHPDevo（静默退出、Job 清掉全部子进程）。
fn graceful_console_break(pid: u32) -> bool {
    unsafe {
        if AttachConsole(pid).is_ok() {
            let ok = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid).is_ok();
            let _ = FreeConsole();
            ok
        } else {
            false
        }
    }
}

fn wait_exit(process: &std::os::windows::io::OwnedHandle, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !spawn::is_running(process) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !spawn::is_running(process)
}

/// 停止受监督服务（幂等）：优雅命令 → 轮询退出 → Job 终止兜底（8.3）。
pub fn stop(
    state: &AppState,
    id: &ProcId,
    timeout_override: Option<Duration>,
    app: Option<&AppHandle>,
) -> Result<(), AppError> {
    // 服务模式引擎 / 数据库：经 elevated helper 停止 SCM 服务
    if matches!(id, ProcId::Engine) && !state.is_running(id) {
        let kind = state.settings.read().engine;
        if services::system_service::is_installed(kind) {
            let req = serde_json::json!({
                "kind": kind.runtime_id(),
                "root": state.paths.root.to_string_lossy(),
            });
            let _ = crate::elevated::run_privileged(&state.app_exe, "service-stop", &req);
            emit_plain(app, id, state, "stopped");
            return Ok(());
        }
    }
    if let Some(svc_kind) = db_service_kind(id) {
        if !state.is_running(id) && services::system_service::is_installed_by_kind(svc_kind) {
            let req = serde_json::json!({
                "kind": svc_kind,
                "root": state.paths.root.to_string_lossy(),
            });
            let _ = crate::elevated::run_privileged(&state.app_exe, "service-stop", &req);
            emit_plain(app, id, state, "stopped");
            return Ok(());
        }
    }

    let snap = {
        let mut procs = state.procs.lock();
        match procs.get_mut(id) {
            Some(e) => {
                e.state = ProcState::Stopping;
                Some((
                    e.pid,
                    e.process.try_clone().ok(),
                    e.job.clone(),
                    e.stop.clone(),
                    e.stop_timeout,
                ))
            }
            None => None,
        }
    };
    let Some((pid, proc_handle, job, strategy, default_timeout)) = snap else {
        // 幂等：未运行
        if matches!(id, ProcId::Engine) {
            if let Some(kind) = state.engine.current() {
                state.engine.release(kind);
            }
        }
        emit_plain(app, id, state, "stopped");
        return Ok(());
    };
    let timeout = timeout_override.unwrap_or(default_timeout);
    emit_plain(app, id, state, "stopping");

    // 1) 优雅阶段（失败不致命）
    let graceful_ok = match &strategy {
        StopStrategy::NginxQuit { exe, prefix } => {
            match crate::platform::run_short(exe, &["-p", prefix, "-s", "quit"]) {
                Ok(o) => o.status.success(),
                Err(_) => false,
            }
        }
        StopStrategy::DbShutdown { exe, args, env } => {
            let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
            match crate::platform::run_capture_with_env(exe, &os_args, env, Duration::from_secs(20))
            {
                Ok(o) => o.status.success(),
                Err(_) => false,
            }
        }
        StopStrategy::RedisShutdown { exe, port } => {
            match crate::platform::run_short(exe, &["-p", &port.to_string(), "shutdown", "nosave"])
            {
                Ok(o) => o.status.success(),
                Err(_) => false,
            }
        }
        StopStrategy::ConsoleBreak => graceful_console_break(pid),
        StopStrategy::Kill => false,
    };

    // 2) 等待主进程退出（优雅命令失败时只做短暂等待，避免退出流程被长时间阻塞）
    if let Some(h) = &proc_handle {
        if graceful_ok {
            let _ = wait_exit(h, timeout);
        } else {
            let _ = wait_exit(h, Duration::from_millis(800));
        }
    }

    // 3) 兜底：Job 级终止（覆盖全部子孙进程）
    let _ = job.terminate_all(0);
    if let Some(h) = &proc_handle {
        let _ = wait_exit(h, Duration::from_secs(3));
    }

    // 4) 移除登记（仅当 pid 一致，避免误删新实例）
    {
        let mut procs = state.procs.lock();
        if procs.get(id).map(|e| e.pid == pid).unwrap_or(false) {
            procs.remove(id);
        }
    }
    if matches!(id, ProcId::Engine) {
        if let Some(kind) = state.engine.current() {
            state.engine.release(kind);
        }
        // 引擎停止后：不再被任何启用站点引用的 PHP 池自动停止
        services::php_fcgi::stop_unused(state);
    }
    crate::state::update_recovery(state);
    emit_plain(app, id, state, "stopped");
    Ok(())
}

pub fn restart(state: &AppState, id: &ProcId, app: &AppHandle) -> Result<ServiceStatus, AppError> {
    stop(state, id, None, Some(app))?;
    start(state, id, app)
}

/// 当前服务列表（运行中 + 未运行的可管理服务）。
pub fn status(state: &AppState) -> Vec<ServiceStatus> {
    let mut out: Vec<ServiceStatus> = Vec::new();
    let mut ids: Vec<ProcId> = vec![
        ProcId::Engine,
        ProcId::Mysql,
        ProcId::MariaDb,
        ProcId::Redis,
    ];
    for v in state.installed_php_versions() {
        ids.push(ProcId::PhpFcg(v));
    }
    let cli_sites: Vec<String> = state
        .sites
        .read()
        .list()
        .iter()
        .filter(|s| s.kind.is_cli())
        .map(|s| s.id.clone())
        .collect();
    for s in cli_sites {
        ids.push(ProcId::Cli(s));
    }

    for id in ids {
        let label = proc_label(&id, state);
        let log_id = proc_log_id(&id);
        let procs = state.procs.lock();
        match procs.get(&id) {
            Some(e) => out.push(ServiceStatus {
                id: id.clone(),
                state: e.state_str().to_string(),
                pid: Some(e.pid),
                exit_code: match e.state {
                    ProcState::Exited(c) => Some(c),
                    _ => None,
                },
                started_at: Some(monitor::format_system_time(e.started_at)),
                log_id,
                label,
            }),
            None => out.push(ServiceStatus {
                id: id.clone(),
                state: service_running_state(&id, state).unwrap_or_else(|| "stopped".to_string()),
                pid: None,
                exit_code: None,
                started_at: None,
                log_id,
                label,
            }),
        }
    }
    out
}

/// 应用退出钩子：按 6.4 顺序优雅停止，Job 兜底，清空登记。
pub fn stop_all(state: &AppState, app: Option<&AppHandle>) {
    let mut ids: Vec<ProcId> = state.procs.lock().keys().cloned().collect();
    let order = |id: &ProcId| -> u8 {
        match id {
            ProcId::Cli(_) | ProcId::Composer(_) => 0,
            ProcId::Engine => 1,
            ProcId::PhpFcg(_) => 2,
            ProcId::Redis => 3,
            ProcId::Mysql | ProcId::MariaDb => 4,
        }
    };
    ids.sort_by_key(order);
    for id in ids {
        let timeout = match id {
            ProcId::Mysql | ProcId::MariaDb => Duration::from_secs(15),
            ProcId::Cli(_) => Duration::from_secs(3),
            ProcId::Composer(_) => Duration::from_secs(2),
            _ => Duration::from_secs(5),
        };
        let _ = stop(state, &id, Some(timeout), app);
    }
    // 兜底：清空剩余 Job（drop 即 KILL_ON_JOB_CLOSE）
    let remaining: Vec<Arc<job::JobHandle>> = {
        let mut procs = state.procs.lock();
        let v = procs.values().map(|e| e.job.clone()).collect();
        procs.clear();
        v
    };
    for j in remaining {
        let _ = j.terminate_all(0);
    }
    if let Some(kind) = state.engine.current() {
        state.engine.release(kind);
    }
    let _ = std::fs::remove_file(state.paths.recovery_path());
}

/// 仅测试/诊断用：把运行中的进程显示名列表返回。
#[allow(dead_code)]
pub fn running_ids(state: &AppState) -> Vec<String> {
    let map: HashMap<ProcId, ()> = state.procs.lock().keys().map(|k| (k.clone(), ())).collect();
    map.keys().map(proc_log_id).collect()
}
