//! 服务模式：NSSM 包装 nginx、`httpd -k install` 注册 Apache、`mysqld --install` 注册 MySQL / MariaDB。
//! 服务安装/卸载/启停均经 elevated helper（白名单任务）执行；状态查询为只读 Win32 API。
//! 注册为系统服务的进程由 Windows 服务管理器按「自动」启动类型开机自启，退出 PHPDevo 后仍继续运行。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::constants::SYSTEM_SERVICE_NAMES;
use crate::engine::EngineKind;
use crate::error::AppError;
use crate::models::SystemService;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceKind {
    Nginx,
    Apache,
    Mysql,
    MariaDb,
}

fn service_entry(kind: &str) -> Result<(ServiceKind, &'static str), AppError> {
    match kind {
        "nginx" => Ok((ServiceKind::Nginx, SYSTEM_SERVICE_NAMES[0].1)),
        "apache" => Ok((ServiceKind::Apache, SYSTEM_SERVICE_NAMES[1].1)),
        "mysql" => Ok((ServiceKind::Mysql, SYSTEM_SERVICE_NAMES[2].1)),
        "mariadb" => Ok((ServiceKind::MariaDb, SYSTEM_SERVICE_NAMES[3].1)),
        other => Err(AppError::runtime(format!("未知的服务类型：{other}"))),
    }
}

/// 只读查询服务状态：`(installed, state)`。
pub fn query_service(name: &str) -> (bool, String) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
        SERVICE_CONTINUE_PENDING, SERVICE_PAUSED, SERVICE_PAUSE_PENDING, SERVICE_QUERY_STATUS,
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOPPED,
        SERVICE_STOP_PENDING,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else {
            return (false, "UNKNOWN".to_string());
        };
        let svc = OpenServiceW(scm, PCWSTR(wide.as_ptr()), SERVICE_QUERY_STATUS);
        let result = match svc {
            Ok(svc) => {
                let mut status = SERVICE_STATUS::default();
                let ok = QueryServiceStatus(svc, &mut status).is_ok();
                let _ = CloseServiceHandle(svc);
                if !ok {
                    (true, "UNKNOWN".to_string())
                } else {
                    let s = match status.dwCurrentState {
                        SERVICE_RUNNING => "RUNNING",
                        SERVICE_STOPPED => "STOPPED",
                        SERVICE_START_PENDING => "START_PENDING",
                        SERVICE_STOP_PENDING => "STOP_PENDING",
                        SERVICE_CONTINUE_PENDING => "CONTINUE_PENDING",
                        SERVICE_PAUSE_PENDING => "PAUSE_PENDING",
                        SERVICE_PAUSED => "PAUSED",
                        _ => "UNKNOWN",
                    };
                    (true, s.to_string())
                }
            }
            Err(_) => (false, "NOT_INSTALLED".to_string()),
        };
        let _ = CloseServiceHandle(scm);
        result
    }
}

pub fn status_all() -> Vec<SystemService> {
    SYSTEM_SERVICE_NAMES
        .iter()
        .map(|(kind, name)| {
            let (installed, state) = query_service(name);
            SystemService {
                name: name.to_string(),
                kind: kind.to_string(),
                installed,
                state,
            }
        })
        .collect()
}

/// 判断某 Web 引擎的系统服务是否已安装。
pub fn is_installed(kind: EngineKind) -> bool {
    query_service(kind.service_name()).0
}

/// 按服务类型 id（nginx / apache / mysql / mariadb）判断系统服务是否已安装。
pub fn is_installed_by_kind(kind: &str) -> bool {
    match service_entry(kind) {
        Ok((_, name)) => query_service(name).0,
        Err(_) => false,
    }
}

/// 按服务类型 id 查询 `(installed, state)`。
pub fn query_by_kind(kind: &str) -> (bool, String) {
    match service_entry(kind) {
        Ok((_, name)) => query_service(name),
        Err(_) => (false, "NOT_INSTALLED".to_string()),
    }
}

// ---------------------------------------------------------------------------
// 提权 helper 内执行（请求字段均按 <ROOT> 前缀校验）
// ---------------------------------------------------------------------------

struct Paths {
    root: PathBuf,
    nginx_exe: PathBuf,
    nginx_prefix: PathBuf,
    httpd_exe: PathBuf,
    httpd_conf: PathBuf,
    mysql_exe: PathBuf,
    mysql_ini: PathBuf,
    mariadb_exe: PathBuf,
    mariadb_ini: PathBuf,
    nssm_exe: PathBuf,
    logs_dir: PathBuf,
}

impl Paths {
    fn from_request(req: &Value) -> Result<Self, AppError> {
        let root = req["root"]
            .as_str()
            .ok_or_else(|| AppError::runtime("missing root"))?;
        let root_c = dunce::canonicalize(root).map_err(|e| AppError::io(root, e))?;
        Ok(Paths {
            nginx_exe: root_c.join("runtime").join("nginx").join("nginx.exe"),
            nginx_prefix: root_c.join("servers").join("nginx"),
            httpd_exe: root_c
                .join("runtime")
                .join("apache")
                .join("bin")
                .join("httpd.exe"),
            httpd_conf: root_c.join("config").join("apache").join("httpd.conf"),
            mysql_exe: root_c
                .join("runtime")
                .join("mysql")
                .join("bin")
                .join("mysqld.exe"),
            mysql_ini: root_c.join("config").join("mysql").join("my.ini"),
            mariadb_exe: root_c
                .join("runtime")
                .join("mariadb")
                .join("bin")
                .join("mysqld.exe"),
            mariadb_ini: root_c.join("config").join("mariadb").join("my.ini"),
            nssm_exe: root_c
                .join("runtime")
                .join("nssm")
                .join("win64")
                .join("nssm.exe"),
            logs_dir: root_c.join("logs"),
            root: root_c,
        })
    }

    fn ensure_within(&self, p: &Path) -> Result<(), AppError> {
        let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
        let r = self
            .root
            .to_string_lossy()
            .to_lowercase()
            .replace('/', "\\");
        let r = r.trim_end_matches('\\').to_string();
        if s == r || s.starts_with(&format!("{r}\\")) {
            Ok(())
        } else {
            Err(AppError::runtime(format!(
                "路径不在数据目录内，已拒绝：{}",
                p.display()
            )))
        }
    }
}

fn run(exe: &Path, args: &[String], timeout_secs: u64) -> Result<(bool, String), AppError> {
    if !exe.is_file() {
        return Err(AppError::runtime(format!(
            "可执行文件不存在：{}",
            exe.display()
        )));
    }
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let out = crate::platform::run_capture(exe, &os_args, Duration::from_secs(timeout_secs))?;
    Ok((out.status.success(), crate::platform::output_text(&out)))
}

fn step(exe: &Path, args: &[String], log: &mut Vec<String>) -> Result<(), AppError> {
    let (ok, text) = run(exe, args, 90)?;
    log.push(format!("> {} {}\n{}", exe.display(), args.join(" "), text));
    if !ok {
        return Err(AppError::runtime(format!(
            "命令失败（{}）：{}",
            exe.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            text
        )));
    }
    Ok(())
}

fn wait_service_state(name: &str, wanted: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let (installed, state) = query_service(name);
        if !installed || state == wanted {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn wait_service_gone(name: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !query_service(name).0 {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn raw_win_code(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

/// 通过 Windows 服务控制管理器启动服务（不依赖外部命令）。返回原始 Win32 错误码。
fn win_start_service(name: &str) -> Result<(), u32> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, StartServiceW, SC_MANAGER_CONNECT,
        SERVICE_START,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .map_err(|e| raw_win_code(&e))?;
        let svc = match OpenServiceW(scm, PCWSTR(wide.as_ptr()), SERVICE_START) {
            Ok(s) => s,
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(raw_win_code(&e));
            }
        };
        let r = StartServiceW(svc, None);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        r.map_err(|e| raw_win_code(&e))
    }
}

/// 通过 Windows 服务控制管理器停止服务（不依赖外部命令）。返回原始 Win32 错误码。
fn win_stop_service(name: &str) -> Result<(), u32> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Services::{
        CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
        SERVICE_CONTROL_STOP, SERVICE_STATUS, SERVICE_STOP,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .map_err(|e| raw_win_code(&e))?;
        let svc = match OpenServiceW(scm, PCWSTR(wide.as_ptr()), SERVICE_STOP) {
            Ok(s) => s,
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(raw_win_code(&e));
            }
        };
        let mut status = SERVICE_STATUS::default();
        let r = ControlService(svc, SERVICE_CONTROL_STOP, &mut status);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        r.map_err(|e| raw_win_code(&e))
    }
}

/// 停止服务并等待进入 STOPPED（幂等；失败不致命）。
fn stop_service_quiet(name: &str) {
    let (installed, state) = query_service(name);
    if !installed || state == "STOPPED" || state == "NOT_INSTALLED" {
        return;
    }
    // 1062 ERROR_SERVICE_NOT_ACTIVE / 1060 ERROR_SERVICE_DOES_NOT_EXIST 视为已停止
    let _ = win_stop_service(name);
    wait_service_state(name, "STOPPED", Duration::from_secs(25));
}

/// 停止并卸载已存在的同名服务（幂等；用于重新安装前清理）。
fn remove_existing(name: &str, _log: &mut Vec<String>) -> Result<(), AppError> {
    if !query_service(name).0 {
        return Ok(());
    }
    stop_service_quiet(name);
    Ok(())
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// 执行会自行注册/删除服务的 httpd 命令（`-k install` / `-k uninstall`）。
/// Apache 的 `-k install` 在配置校验通过后会尝试启动服务并可能一直不退出（曾导致 90 秒超时误报失败）；
/// 这里以「服务是否已创建/删除」为准，命令完成后再等片刻即结束进程并读取输出。
fn run_httpd_service_cmd(
    exe: &Path,
    args: &[String],
    name: &str,
    expect_installed: bool,
    log: &mut Vec<String>,
) -> Result<(), AppError> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    if !exe.is_file() {
        return Err(AppError::runtime(format!(
            "可执行文件不存在：{}",
            exe.display()
        )));
    }
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(crate::platform::CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| AppError::io(exe, e))?;
    let started = Instant::now();
    let mut done_at: Option<Instant> = None;
    let mut status = None;
    loop {
        let ok = query_service(name).0 == expect_installed;
        if ok && done_at.is_none() {
            done_at = Some(Instant::now());
        }
        if !ok {
            done_at = None;
        }
        if status.is_none() {
            if let Ok(Some(st)) = child.try_wait() {
                status = Some(st);
            }
        }
        // 目标状态已达成：进程自行退出，或再等 2 秒仍不退出则结束它
        if let Some(t) = done_at {
            if status.is_some() || t.elapsed() > Duration::from_secs(2) {
                if status.is_none() {
                    let _ = child.kill();
                }
                break;
            }
        }
        // 进程已退出但目标状态未达成：再等 3 秒确认（服务注册可能稍有延迟）
        if status.is_some() && done_at.is_none() && started.elapsed() > Duration::from_secs(3) {
            break;
        }
        if started.elapsed() > Duration::from_secs(60) && done_at.is_none() {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().map_err(|e| AppError::io(exe, e))?;
    let text = crate::platform::output_text(&out);
    log.push(format!("> {} {}\n{}", exe.display(), args.join(" "), text));
    if query_service(name).0 == expect_installed {
        return Ok(());
    }
    Err(AppError::runtime(format!(
        "命令失败（{}）：{}",
        exe.file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        text
    )))
}

/// 提权任务 `service-install`。
pub fn install(req: &Value) -> Result<Value, AppError> {
    let kind = req["kind"]
        .as_str()
        .ok_or_else(|| AppError::runtime("missing kind"))?;
    let (svc, name) = service_entry(kind)?;
    let p = Paths::from_request(req)?;
    let mut log = Vec::new();
    match svc {
        ServiceKind::Nginx => {
            p.ensure_within(&p.nginx_exe)?;
            p.ensure_within(&p.nginx_prefix)?;
            p.ensure_within(&p.nssm_exe)?;
            p.ensure_within(&p.logs_dir)?;
            if !p.nginx_exe.is_file() {
                return Err(AppError::runtime("Nginx 未安装，无法注册服务"));
            }
            if !p.nssm_exe.is_file() {
                return Err(AppError::runtime("NSSM 未安装，请先安装 nssm 运行时"));
            }
            // 已存在则先停再移除，避免 nssm install 在已有服务上弹出 GUI
            if query_service(name).0 {
                let _ = run(&p.nssm_exe, &["stop".into(), name.into()], 30);
                wait_service_state(name, "STOPPED", Duration::from_secs(15));
                let _ = run(
                    &p.nssm_exe,
                    &["remove".into(), name.into(), "confirm".into()],
                    30,
                );
                wait_service_gone(name, Duration::from_secs(10));
            }
            // 注意：AppParameters 里 `-p` 路径不能带结尾反斜杠——`"...\"` 会把闭合引号转义，
            // nginx 会把后续参数也当成 prefix，导致启动即退出（NSSM 反复重启后服务被暂停）。
            let prefix_arg = slashes(&p.nginx_prefix);
            step(
                &p.nssm_exe,
                &[
                    "install".into(),
                    name.into(),
                    p.nginx_exe.display().to_string(),
                ],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &[
                    "set".into(),
                    name.into(),
                    "AppDirectory".into(),
                    p.nginx_prefix.display().to_string(),
                ],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &[
                    "set".into(),
                    name.into(),
                    "AppParameters".into(),
                    format!("-p \"{prefix_arg}\" -c conf/nginx.conf"),
                ],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &[
                    "set".into(),
                    name.into(),
                    "AppStdout".into(),
                    p.logs_dir.join("nginx.out.log").display().to_string(),
                ],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &[
                    "set".into(),
                    name.into(),
                    "AppStderr".into(),
                    p.logs_dir.join("nginx.err.log").display().to_string(),
                ],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &["set".into(), name.into(), "AppNoConsole".into(), "1".into()],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &[
                    "set".into(),
                    name.into(),
                    "Start".into(),
                    "SERVICE_AUTO_START".into(),
                ],
                &mut log,
            )?;
            step(
                &p.nssm_exe,
                &[
                    "set".into(),
                    name.into(),
                    "AppStopMethodConsole".into(),
                    "1500".into(),
                ],
                &mut log,
            )?;
        }
        ServiceKind::Apache => {
            p.ensure_within(&p.httpd_exe)?;
            p.ensure_within(&p.httpd_conf)?;
            if !p.httpd_exe.is_file() {
                return Err(AppError::runtime("Apache 未安装，无法注册服务"));
            }
            // 先校验配置：配置错误时直接给出可读原因，而不是让 `-k install` 报测试失败
            let conf_arg = p.httpd_conf.display().to_string();
            let (test_ok, test_out) = run(
                &p.httpd_exe,
                &["-f".into(), conf_arg.clone(), "-t".into()],
                30,
            )?;
            log.push(format!("> httpd -t\n{test_out}"));
            if !test_ok {
                return Err(AppError::runtime(format!(
                    "Apache 配置校验未通过，请先修正后再安装服务：\n{}",
                    test_out.trim()
                )));
            }
            if query_service(name).0 {
                remove_existing(name, &mut log)?;
                let _ = run(
                    &p.httpd_exe,
                    &[
                        "-f".into(),
                        conf_arg.clone(),
                        "-k".into(),
                        "uninstall".into(),
                        "-n".into(),
                        name.into(),
                    ],
                    30,
                );
                wait_service_gone(name, Duration::from_secs(10));
            }
            run_httpd_service_cmd(
                &p.httpd_exe,
                &[
                    "-f".into(),
                    conf_arg,
                    "-k".into(),
                    "install".into(),
                    "-n".into(),
                    name.into(),
                ],
                name,
                true,
                &mut log,
            )?;
        }
        ServiceKind::Mysql | ServiceKind::MariaDb => {
            let (exe, ini, label) = if svc == ServiceKind::Mysql {
                (&p.mysql_exe, &p.mysql_ini, "MySQL")
            } else {
                (&p.mariadb_exe, &p.mariadb_ini, "MariaDB")
            };
            p.ensure_within(exe)?;
            p.ensure_within(ini)?;
            if !exe.is_file() {
                return Err(AppError::runtime(format!("{label} 未安装，无法注册服务")));
            }
            if !ini.is_file() {
                return Err(AppError::runtime(format!(
                    "{label} 配置文件不存在：{}",
                    ini.display()
                )));
            }
            if query_service(name).0 {
                remove_existing(name, &mut log)?;
                let _ = run(exe, &["--remove".into(), name.into()], 45);
                wait_service_gone(name, Duration::from_secs(10));
            }
            let defaults = format!("--defaults-file={}", slashes(ini));
            // 注意顺序：`--install` 必须在 `--defaults-file` 之前，否则 mysqld 按服务端启动解析报 unknown option '--install'
            step(exe, &["--install".into(), name.into(), defaults], &mut log)?;
            if !query_service(name).0 {
                return Err(AppError::runtime(format!(
                    "{label} 服务安装命令已执行，但系统中未找到服务 {name}"
                )));
            }
        }
    }
    Ok(json!({
        "ok": true,
        "message": format!("服务 {name} 安装完成（已设为开机自启，退出 PHPDevo 不会停止该服务）"),
        "output": log.join("\n"),
    }))
}

/// 提权任务 `service-uninstall`。
pub fn uninstall(req: &Value) -> Result<Value, AppError> {
    let kind = req["kind"]
        .as_str()
        .ok_or_else(|| AppError::runtime("missing kind"))?;
    let (svc, name) = service_entry(kind)?;
    let p = Paths::from_request(req)?;
    let mut log = Vec::new();
    if !query_service(name).0 {
        return Err(AppError::runtime(format!("服务 {name} 未安装")));
    }
    remove_existing(name, &mut log)?;
    match svc {
        ServiceKind::Nginx => {
            p.ensure_within(&p.nssm_exe)?;
            if !p.nssm_exe.is_file() {
                return Err(AppError::runtime("NSSM 不存在，无法卸载服务"));
            }
            step(
                &p.nssm_exe,
                &["remove".into(), name.into(), "confirm".into()],
                &mut log,
            )?;
        }
        ServiceKind::Apache => {
            p.ensure_within(&p.httpd_exe)?;
            p.ensure_within(&p.httpd_conf)?;
            run_httpd_service_cmd(
                &p.httpd_exe,
                &[
                    "-f".into(),
                    p.httpd_conf.display().to_string(),
                    "-k".into(),
                    "uninstall".into(),
                    "-n".into(),
                    name.into(),
                ],
                name,
                false,
                &mut log,
            )?;
        }
        ServiceKind::Mysql | ServiceKind::MariaDb => {
            let (exe, label) = if svc == ServiceKind::Mysql {
                (&p.mysql_exe, "MySQL")
            } else {
                (&p.mariadb_exe, "MariaDB")
            };
            p.ensure_within(exe)?;
            if !exe.is_file() {
                return Err(AppError::runtime(format!(
                    "{label} 程序不存在，无法卸载服务"
                )));
            }
            step(exe, &["--remove".into(), name.into()], &mut log)?;
        }
    }
    if !wait_service_gone(name, Duration::from_secs(10)) {
        return Err(AppError::runtime(format!(
            "服务 {name} 卸载命令已执行，但系统仍报告服务存在，请稍后刷新状态"
        )));
    }
    Ok(json!({
        "ok": true,
        "message": format!("服务 {name} 已卸载"),
        "output": log.join("\n"),
    }))
}

/// 提权任务 `service-start` / `service-stop`。
pub fn start_stop(req: &Value, start: bool) -> Result<Value, AppError> {
    let kind = req["kind"]
        .as_str()
        .ok_or_else(|| AppError::runtime("missing kind"))?;
    let (svc, name) = service_entry(kind)?;
    let _p = Paths::from_request(req)?;
    let (installed, state) = query_service(name);
    if !installed {
        return Err(AppError::runtime(format!("服务 {name} 未安装")));
    }
    // 幂等：已运行 / 已停止
    if start && state == "RUNNING" {
        return Ok(json!({ "ok": true, "message": format!("服务 {name} 已在运行"), "output": "" }));
    }
    if !start && (state == "STOPPED" || state == "NOT_INSTALLED") {
        return Ok(json!({ "ok": true, "message": format!("服务 {name} 已停止"), "output": "" }));
    }
    let action = if start { "启动" } else { "停止" };
    if start && state == "PAUSED" {
        // NSSM 在应用反复启动失败时会暂停服务（节流）；先停止复位节流状态再启动
        let _ = win_stop_service(name);
        wait_service_state(name, "STOPPED", Duration::from_secs(20));
    }
    let res = if start {
        win_start_service(name)
    } else {
        win_stop_service(name)
    };
    match res {
        Ok(()) => {}
        // 1056 已运行 / 1062 未运行 / 1060 不存在：幂等
        Err(1056) | Err(1062) | Err(1060) => {}
        Err(code) => {
            return Err(AppError::runtime(format!(
                "服务{action}失败（{name}，错误码 {code}）"
            )));
        }
    }
    let wanted = if start { "RUNNING" } else { "STOPPED" };
    if !wait_service_state(name, wanted, Duration::from_secs(30)) {
        let (_, now) = query_service(name);
        return Err(AppError::runtime(format!(
            "服务 {name} 未能进入{}状态（当前：{}）。{}",
            if start { "运行" } else { "停止" },
            now,
            if svc == ServiceKind::Nginx && start {
                "请查看日志 logs/nginx.err.log 排查启动失败原因"
            } else {
                ""
            }
        )));
    }
    Ok(json!({
        "ok": true,
        "message": format!("服务 {name} 已{}", if start { "启动" } else { "停止" }),
        "output": "",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_entries_cover_engines_and_databases() {
        for (kind, name) in SYSTEM_SERVICE_NAMES {
            let (svc, resolved) = service_entry(kind).unwrap();
            assert_eq!(resolved, name);
            assert!(matches!(
                svc,
                ServiceKind::Nginx
                    | ServiceKind::Apache
                    | ServiceKind::Mysql
                    | ServiceKind::MariaDb
            ));
        }
        assert_eq!(EngineKind::Nginx.service_name(), SYSTEM_SERVICE_NAMES[0].1);
        assert_eq!(EngineKind::Apache.service_name(), SYSTEM_SERVICE_NAMES[1].1);
        assert!(service_entry("redis").is_err());
    }

    #[test]
    fn slashes_never_adds_trailing_separator() {
        // NSSM AppParameters 的 -p 路径不能以反斜杠结尾，否则会转义闭合引号导致 nginx 启动即退出
        let p = Path::new(r"D:/PHPDevo/servers/nginx");
        let s = slashes(p);
        assert_eq!(s, "D:/PHPDevo/servers/nginx");
        assert!(!s.ends_with('/'));
    }
}
