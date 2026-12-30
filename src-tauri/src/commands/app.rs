//! app_* / settings_* / 全局启停命令。

use regex::Regex;
use std::path::PathBuf;

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::constants::{APP_DISPLAY_NAME, PHP_VERSIONS, PHP_VERSION_KEYS};
use crate::error::AppError;
use crate::models::{
    AppInfo, Notice, PathsInfo, PrereqReport, RecoveryReport, ServiceStatus, SystemResources,
};
use crate::state::{AppState, Settings, SettingsPatch};
use crate::supervisor::ProcId;

#[tauri::command(rename_all = "snake_case")]
pub async fn app_get_info(app: AppHandle) -> Result<AppInfo, AppError> {
    let state = app.state::<AppState>();
    let settings = state.settings.read().clone();
    let info = AppInfo {
        name: APP_DISPLAY_NAME.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        exe: state.app_exe.to_string_lossy().to_string(),
        paths: PathsInfo::from(&state.paths),
        mode: state.mode.label().to_string(),
        os_build: crate::platform::windows_build(),
        vcredist: crate::platform::vcredist_installed(),
        wsl2: crate::platform::wsl2_available(),
        elevated: crate::platform::is_elevated(),
        settings,
    };
    Ok(info)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn app_open_dir(app: AppHandle, which: String) -> Result<(), AppError> {
    let state = app.state::<AppState>();
    let path = match which.as_str() {
        "root" => state.paths.root.clone(),
        "logs" => state.paths.logs.clone(),
        "www" => state.paths.data.join("www"),
        "config" => state.paths.config.clone(),
        "state" => state.paths.state.clone(),
        other => return Err(AppError::runtime(format!("未知目录：{other}"))),
    };
    std::fs::create_dir_all(&path).map_err(|e| AppError::io(&path, e))?;
    crate::platform::open_directory(&path)
}

/// 允许打开的外部链接：仅项目 GitHub 仓库及其子路径（避免任意 URL 被打开）。
fn is_allowed_external_url(u: &str) -> bool {
    const REPO_URL: &str = "https://github.com/ChrisLeeAreemm/PHPDevo";
    u == REPO_URL || u.starts_with("https://github.com/ChrisLeeAreemm/PHPDevo/")
}

/// 在默认浏览器中打开项目 GitHub 地址。
#[tauri::command(rename_all = "snake_case")]
pub async fn app_open_url(url: String) -> Result<(), AppError> {
    let u = url.trim();
    if !is_allowed_external_url(u) {
        return Err(AppError::runtime("不允许打开该地址"));
    }
    crate::platform::shell_open(u)
}

/// 清理下载缓存（`cache/downloads` 下的安装包文件）；存在进行中的下载（.part）时拒绝。
#[tauri::command(rename_all = "snake_case")]
pub async fn app_clear_cache(app: AppHandle) -> Result<u64, AppError> {
    // 全局独占闸门（配置/环境变更）：清空下载缓存期间阻止其它并发变更操作（只清 cache/downloads）
    let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
    let state = app.state::<AppState>();
    let dir = state.paths.cache.join("downloads");
    if !dir.is_dir() {
        return Ok(0);
    }
    let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(&dir)
        .map_err(|e| AppError::io(&dir, e))?
        .flatten()
        .collect();
    if entries.iter().any(|e| {
        e.path()
            .extension()
            .map(|x| x.eq_ignore_ascii_case("part"))
            .unwrap_or(false)
    }) {
        return Err(AppError::runtime("有下载任务正在进行，请稍后再清理"));
    }
    let mut freed = 0u64;
    for e in entries {
        let p = e.path();
        let meta = match std::fs::metadata(&p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_file() && std::fs::remove_file(&p).is_ok() {
            freed += meta.len();
        }
    }
    Ok(freed)
}

/// 缓存占用信息（供设置页「存储与缓存」显示）：下载缓存目录、文件数与总字节数。
#[derive(Clone, Debug, serde::Serialize)]
pub struct StorageInfo {
    pub cache_dir: String,
    pub download_bytes: u64,
    pub download_files: usize,
}

/// 统计目录内所有文件的总大小。
fn dir_files_size(dir: &std::path::Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut count = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for e in rd.flatten() {
        let p = e.path();
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.is_file() {
                bytes += meta.len();
                count += 1;
            }
        }
    }
    (bytes, count)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn app_storage_info(app: AppHandle) -> Result<StorageInfo, AppError> {
    let state = app.state::<AppState>();
    let dir = state.paths.cache.join("downloads");
    let (download_bytes, download_files) = dir_files_size(&dir);
    Ok(StorageInfo {
        cache_dir: dir.to_string_lossy().to_string(),
        download_bytes,
        download_files,
    })
}

/// 在文件资源管理器中显示指定路径（仅允许数据目录、日志目录或任一站点根目录内的路径）。
#[tauri::command(rename_all = "snake_case")]
pub async fn app_reveal_path(app: AppHandle, path: String) -> Result<(), AppError> {
    let st = app.state::<AppState>();
    let state: &AppState = st.inner();
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(AppError::runtime(format!("路径不存在：{path}")));
    }
    let canon = dunce::canonicalize(&p).map_err(|e| AppError::io(&p, e))?;
    let mut allowed: Vec<PathBuf> = Vec::new();
    if let Ok(r) = dunce::canonicalize(&state.paths.root) {
        allowed.push(r);
    }
    for root in crate::logs::allowed_log_roots(state) {
        if let Ok(r) = dunce::canonicalize(&root) {
            allowed.push(r);
        }
    }
    for s in state.sites.read().list() {
        if let Ok(r) = dunce::canonicalize(&s.root) {
            allowed.push(r);
        }
    }
    if !allowed.iter().any(|r| canon.starts_with(r)) {
        return Err(AppError::runtime(
            "拒绝访问：仅允许打开数据目录、日志目录或站点根目录内的路径",
        ));
    }
    crate::platform::reveal_in_explorer(&canon)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn prereq_check() -> Result<PrereqReport, AppError> {
    let os_build = crate::platform::windows_build();
    let os_ok = cfg!(target_arch = "x86_64") && os_build >= 17763;
    let vcredist_version = crate::platform::vcredist_installed();
    Ok(PrereqReport {
        os_ok,
        vcredist_ok: vcredist_version.is_some(),
        vcredist_version,
        os_build,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn recovery_check(app: AppHandle) -> Result<Option<RecoveryReport>, AppError> {
    let state = app.state::<AppState>();
    let report = state.recovery.lock().clone();
    Ok(report)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn settings_get(app: AppHandle) -> Result<Settings, AppError> {
    let state = app.state::<AppState>();
    let s = state.settings.read().clone();
    Ok(s)
}

pub(crate) fn validate_settings(next: &Settings) -> Result<(), AppError> {
    if !PHP_VERSION_KEYS.contains(&next.default_php.as_str()) {
        return Err(AppError::runtime(
            "默认 PHP 版本无效（可选 5.6 / 7.0–7.4 / 8.1–8.6）",
        ));
    }
    let ports = [
        ("引擎 HTTP", next.engine_http_port),
        ("引擎 HTTPS", next.engine_https_port),
        ("MySQL", next.mysql_port),
        ("MariaDB", next.mariadb_port),
        ("Redis", next.redis_port),
    ];
    for (name, port) in ports {
        if port == 0 {
            return Err(AppError::runtime(format!("{name} 端口无效")));
        }
        if PHP_VERSIONS.iter().any(|(_, p)| *p == port) {
            return Err(AppError::runtime(format!(
                "{name} 端口 {port} 与 PHP FastCGI 端口（9056 / 9070–9074 / 9081–9086）冲突"
            )));
        }
    }
    for i in 0..ports.len() {
        for j in (i + 1)..ports.len() {
            if ports[i].1 == ports[j].1 {
                return Err(AppError::runtime(format!(
                    "端口冲突：{} 与 {} 均为 {}",
                    ports[i].0, ports[j].0, ports[i].1
                )));
            }
        }
    }
    let re = Regex::new(r"^(\d{1,2})\+(\d{1,2})$").unwrap();
    let Some(caps) = re.captures(&next.php_fcgi_children) else {
        return Err(AppError::runtime(
            "php-cgi 子进程数格式应为 N+M（例如 4+16）",
        ));
    };
    let n: u32 = caps[1].parse().unwrap_or(0);
    let m: u32 = caps[2].parse().unwrap_or(0);
    if n == 0 || n + m > 64 {
        return Err(AppError::runtime(
            "php-cgi 子进程数需满足 N>=1 且 N+M<=64（php-cgi-spawner 永久进程上限 64）",
        ));
    }
    let pwd_re = Regex::new(r"^[A-Za-z0-9_@.-]{1,64}$").unwrap();
    if !pwd_re.is_match(&next.db_root_password) {
        return Err(AppError::runtime(
            "数据库 root 密码只允许字母、数字与 _ @ . -，长度 1-64",
        ));
    }
    let key_re = Regex::new(r"^[A-Za-z0-9_.]{1,64}$").unwrap();
    for k in next.php_ini_overrides.keys() {
        if !key_re.is_match(k) {
            return Err(AppError::runtime(format!("php.ini 覆盖键非法：{k}")));
        }
    }
    if !next.cli_php_version.is_empty()
        && !PHP_VERSION_KEYS.contains(&next.cli_php_version.as_str())
    {
        return Err(AppError::runtime("命令行 PHP 版本无效"));
    }
    let src_key_re = Regex::new(r"^[a-z0-9][a-z0-9._-]*:[A-Za-z0-9._-]+$").unwrap();
    for (k, v) in &next.download_sources {
        if !src_key_re.is_match(k) {
            return Err(AppError::runtime(format!("下载源标识无效：{k}")));
        }
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        if !v.starts_with("https://")
            || v.len() > 2048
            || v.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(AppError::runtime(format!(
                "下载源地址必须以 https:// 开头且不含空格（{k}）"
            )));
        }
    }
    let mirror = next.composer_mirror.trim().to_lowercase();
    if !crate::scaffold::catalog::MIRROR_IDS.contains(&mirror.as_str()) {
        return Err(AppError::runtime(
            "Composer 镜像源无效（可选 auto / aliyun / tencent / official）",
        ));
    }
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn settings_update(app: AppHandle, patch: SettingsPatch) -> Result<Settings, AppError> {
    blocking(&app, move |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
        let old = state.settings.read().clone();
        let mut next = old.clone();
        if let Some(v) = patch.default_php {
            next.default_php = v;
        }
        if let Some(v) = patch.engine {
            next.engine = v;
        }
        if let Some(v) = patch.engine_http_port {
            next.engine_http_port = v;
        }
        if let Some(v) = patch.engine_https_port {
            next.engine_https_port = v;
        }
        if let Some(v) = patch.mysql_port {
            next.mysql_port = v;
        }
        if let Some(v) = patch.mariadb_port {
            next.mariadb_port = v;
        }
        if let Some(v) = patch.redis_port {
            next.redis_port = v;
        }
        if let Some(v) = patch.auto_start {
            next.auto_start = v;
        }
        if let Some(v) = patch.hosts_auto_sync {
            next.hosts_auto_sync = v;
        }
        if let Some(v) = patch.close_to_tray {
            next.close_to_tray = v;
        }
        if let Some(v) = patch.php_fcgi_children {
            next.php_fcgi_children = v.trim().to_string();
        }
        if let Some(v) = patch.php_ini_overrides {
            next.php_ini_overrides = v;
        }
        if let Some(v) = patch.db_root_password {
            next.db_root_password = v;
        }
        if let Some(v) = patch.cli_php_version {
            next.cli_php_version = if v.eq_ignore_ascii_case("auto") {
                String::new()
            } else {
                v.trim().to_string()
            };
        }
        if let Some(v) = patch.download_sources {
            next.download_sources = v
                .into_iter()
                .filter_map(|(k, u)| {
                    let u = u.trim().to_string();
                    if u.is_empty() {
                        None
                    } else {
                        Some((k, u))
                    }
                })
                .collect();
        }
        if let Some(v) = patch.composer_mirror {
            next.composer_mirror = v.trim().to_lowercase();
        }
        validate_settings(&next)?;
        if !next.cli_php_version.is_empty() && !state.is_php_installed(&next.cli_php_version) {
            return Err(AppError::runtime("所选命令行 PHP 版本尚未安装"));
        }

        // 持久化
        crate::state::atomic_write_json(&state.paths.settings_path(), &next)?;
        *state.settings.write() = next.clone();

        // 端口/默认 PHP 变化后的联动
        if old.engine_http_port != next.engine_http_port {
            crate::sites::sync_listen_ports(state)?;
        }
        crate::services::render_engine(state, next.engine)?;
        crate::services::php_fcgi::write_all_installed_inis(state)?;
        crate::services::composer::ensure_bat(state)?;
        crate::services::phpmyadmin::write_config_if_installed(state)?;
        crate::cli::write_shims(state)?;
        crate::cli::self_heal_path(state);
        Ok(next)
    })
    .await
}

/// 全局启动（6.4）：数据库/缓存（若开启自启）→ 被启用站点引用的 PHP 池 → Web 引擎 → CLI 项目（若开启自启）。
#[tauri::command(rename_all = "snake_case")]
pub async fn services_start_all(app: AppHandle) -> Result<Vec<ServiceStatus>, AppError> {
    blocking(&app, |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        let auto = state.settings.read().auto_start.clone();
        let mut errors: Vec<String> = Vec::new();
        let try_start = |id: ProcId, errors: &mut Vec<String>| {
            if let Err(e) = crate::supervisor::start(state, &id, app) {
                errors.push(format!(
                    "{}：{}",
                    crate::supervisor::proc_log_id(&id),
                    e.message()
                ));
            }
        };
        // 只启动已安装的数据库/缓存，未安装的不提示失败
        if auto.mysql && state.is_runtime_installed("mysql") {
            try_start(ProcId::Mysql, &mut errors);
        }
        if auto.mariadb && state.is_runtime_installed("mariadb") {
            try_start(ProcId::MariaDb, &mut errors);
        }
        if auto.redis && state.is_runtime_installed("redis") {
            try_start(ProcId::Redis, &mut errors);
        }
        // PHP 池 + Web 引擎（启动引擎时内部会先确保被引用池运行）
        try_start(ProcId::Engine, &mut errors);
        if auto.cli_projects {
            let cli_ids: Vec<String> = state
                .sites
                .read()
                .list()
                .iter()
                .filter(|s| s.kind.is_cli() && s.enabled)
                .map(|s| s.id.clone())
                .collect();
            for sid in cli_ids {
                try_start(ProcId::Cli(sid), &mut errors);
            }
        }
        for msg in &errors {
            let _ = app.emit(
                "app://notice",
                Notice {
                    level: "error".to_string(),
                    title: "启动失败".to_string(),
                    message: msg.clone(),
                    action: None,
                },
            );
        }
        Ok(crate::supervisor::status(state))
    })
    .await
}

/// 全局停止（6.4）：CLI 项目 → Web 引擎 → PHP 池 → Redis → 数据库。
#[tauri::command(rename_all = "snake_case")]
pub async fn services_stop_all(app: AppHandle) -> Result<Vec<ServiceStatus>, AppError> {
    blocking(&app, |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        crate::supervisor::stop_all(state, Some(app));
        Ok(crate::supervisor::status(state))
    })
    .await
}

/// 以管理员身份静默安装 VC++ 运行库（安装包须已下载到 <ROOT>/runtime/vcredist）。
#[tauri::command(rename_all = "snake_case")]
pub async fn vcredist_install(app: AppHandle) -> Result<crate::models::ActionResult, AppError> {
    blocking(&app, |_app, state| {
        let exe = state.paths.vcredist_exe();
        if !exe.is_file() {
            return Err(AppError::runtime(
                "VC++ 运行库安装包未下载：请先在「运行时」下载 vcredist",
            ));
        }
        let req = json!({
            "exe": exe.to_string_lossy(),
            "root": state.paths.root.to_string_lossy(),
        });
        let v = crate::elevated::run_privileged(&state.app_exe, "vcredist-install", &req)?;
        let ok = v["ok"].as_bool().unwrap_or(false);
        let code = v["code"].as_i64().unwrap_or(-1);
        Ok(crate::models::ActionResult {
            ok,
            message: if ok {
                "VC++ 运行库安装完成（若提示需要重启，请重启后再启动 PHP / MySQL）".to_string()
            } else {
                format!("VC++ 运行库安装返回退出码 {code}")
            },
        })
    })
    .await
}

static VCREDIST_SETUP_BUSY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct BusyFlagGuard;

impl Drop for BusyFlagGuard {
    fn drop(&mut self) {
        VCREDIST_SETUP_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// 根据安装器退出码与注册表检测结果生成 VC++ 安装结果（纯函数，便于单测）。
fn vcredist_setup_result(
    ok: bool,
    code: i64,
    detected: Option<String>,
) -> crate::models::ActionResult {
    // 0 = 成功；3010 = 成功但需重启；1638 = 已安装更高版本
    let success = detected.is_some() || (ok && matches!(code, 1638 | 3010));
    if !success {
        let message = if ok && code == 0 {
            "VC++ 运行库安装程序已结束，但未检测到运行库；请重启电脑后重试".to_string()
        } else {
            format!("VC++ 运行库安装失败（安装器退出码 {code}）")
        };
        return crate::models::ActionResult { ok: false, message };
    }
    let message = if code == 3010 {
        "VC++ 运行库安装完成，需要重启电脑后生效".to_string()
    } else if let Some(v) = detected {
        format!("VC++ 运行库安装完成（版本 {v}）")
    } else {
        "VC++ 运行库安装完成".to_string()
    };
    crate::models::ActionResult { ok: true, message }
}

/// 下载（若尚未下载）并静默安装 VC++ 运行库：一次点击完成「下载 → 安装」。
/// 下载阶段复用 downloader（发送 verify / download / extract 进度事件）；安装阶段发送
/// phase = install（安装器本身无百分比，前端据此显示不确定进度动画与已用时）。
#[tauri::command(rename_all = "snake_case")]
pub async fn vcredist_setup(app: AppHandle) -> Result<crate::models::ActionResult, AppError> {
    use std::sync::atomic::Ordering;
    if VCREDIST_SETUP_BUSY.swap(true, Ordering::SeqCst) {
        return Err(AppError::runtime("VC++ 运行库正在下载/安装中，请稍候"));
    }
    let _guard = BusyFlagGuard;
    // 已安装则直接返回，避免重复静默安装
    if let Some(v) = crate::platform::vcredist_installed() {
        return Ok(crate::models::ActionResult {
            ok: true,
            message: format!("已检测到 VC++ 运行库 {v}，无需重复安装"),
        });
    }
    let need_download = {
        let state = app.state::<AppState>();
        !state.paths.vcredist_exe().is_file()
    };
    if need_download {
        crate::downloader::install(&app, "vcredist", None).await?;
    }
    // 安装阶段：安装器 /install /quiet /norestart 运行期间无百分比，前端显示不确定进度 + 计时
    crate::downloader::emit_progress(&app, "vcredist", 0, None, "install");
    let app2 = app.clone();
    let v = tauri::async_runtime::spawn_blocking(move || {
        let state = app2.state::<AppState>();
        let exe = state.paths.vcredist_exe();
        if !exe.is_file() {
            return Err(AppError::runtime("VC++ 运行库安装包缺失，请重试"));
        }
        let req = json!({
            "exe": exe.to_string_lossy(),
            "root": state.paths.root.to_string_lossy(),
        });
        crate::elevated::run_privileged(&state.app_exe, "vcredist-install", &req)
    })
    .await
    .map_err(|e| AppError::runtime(format!("后台任务失败：{e}")))??;
    let ok = v["ok"].as_bool().unwrap_or(false);
    let code = v["code"].as_i64().unwrap_or(-1);
    let detected = crate::platform::vcredist_installed();
    Ok(vcredist_setup_result(ok, code, detected))
}

/// 是否已开启「开机自动启动 PHPDevo」。
#[tauri::command(rename_all = "snake_case")]
pub async fn app_autostart_get() -> Result<bool, AppError> {
    Ok(crate::platform::autostart_enabled())
}

/// 开启 / 关闭「开机自动启动 PHPDevo」（登录后以最高权限最小化到托盘启动）。
#[tauri::command(rename_all = "snake_case")]
pub async fn app_autostart_set(app: AppHandle, enabled: bool) -> Result<bool, AppError> {
    let state = app.state::<AppState>();
    let exe = state.app_exe.clone();
    tauri::async_runtime::spawn_blocking(move || crate::platform::autostart_set(enabled, &exe))
        .await
        .map_err(|e| AppError::runtime(format!("设置开机自启失败：{e}")))??;
    Ok(crate::platform::autostart_enabled())
}

/// 便捷调试：返回当前设置 JSON（前端设置页直接使用 settings_get）。
#[allow(dead_code)]
pub async fn settings_json(app: AppHandle) -> Result<serde_json::Value, AppError> {
    let s = settings_get(app).await?;
    Ok(json!(s))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn system_resources() -> Result<SystemResources, AppError> {
    tauri::async_runtime::spawn_blocking(crate::sysres::collect)
        .await
        .map_err(|e| AppError::runtime(format!("读取系统资源失败：{e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_url_allowlist_only_accepts_project_repo() {
        assert!(is_allowed_external_url(
            "https://github.com/ChrisLeeAreemm/PHPDevo"
        ));
        assert!(is_allowed_external_url(
            "https://github.com/ChrisLeeAreemm/PHPDevo/releases"
        ));
        assert!(!is_allowed_external_url("https://evil.example.com/"));
        assert!(!is_allowed_external_url(
            "https://github.com/ChrisLeeAreemm/PHPDevo-Private"
        ));
        assert!(!is_allowed_external_url(
            "file:///C:/Windows/System32/calc.exe"
        ));
    }

    #[test]
    fn vcredist_setup_result_handles_codes_and_registry_detection() {
        let ok = vcredist_setup_result(true, 0, Some("14.44.35211.0".into()));
        assert!(ok.ok);
        assert!(ok.message.contains("14.44.35211.0"));

        let reboot = vcredist_setup_result(true, 3010, Some("14.44.35211.0".into()));
        assert!(reboot.ok);
        assert!(reboot.message.contains("重启"));

        // 安装器退出码 0 但注册表检测不到：提示重启后重试，不误报成功
        let missing = vcredist_setup_result(true, 0, None);
        assert!(!missing.ok);
        assert!(missing.message.contains("未检测到"));

        let failed = vcredist_setup_result(false, 1603, None);
        assert!(!failed.ok);
        assert!(failed.message.contains("1603"));

        let already_newer = vcredist_setup_result(true, 1638, None);
        assert!(already_newer.ok);
    }

    #[test]
    fn download_source_validation_requires_https() {
        let mut s = Settings::default();
        s.download_sources.insert(
            "nginx:1.30.3".to_string(),
            "https://mirror.example.com/nginx.zip".to_string(),
        );
        assert!(validate_settings(&s).is_ok());
        s.download_sources.insert(
            "nginx:1.30.3".to_string(),
            "http://insecure.example.com/nginx.zip".to_string(),
        );
        assert!(validate_settings(&s).is_err());
        let mut s2 = Settings::default();
        s2.download_sources
            .insert("bad key".to_string(), "https://x.example.com/a".to_string());
        assert!(validate_settings(&s2).is_err());
        let mut s3 = Settings::default();
        s3.download_sources.insert(
            "php:8.3".to_string(),
            "https://mirror.example.com/a b.zip".to_string(),
        );
        assert!(validate_settings(&s3).is_err());
    }

    #[test]
    fn composer_mirror_setting_defaults_and_whitelist() {
        // 默认 auto；旧 settings JSON（无该字段）反序列化回落 auto
        assert_eq!(Settings::default().composer_mirror, "auto");
        let old = r#"{"default_php":"8.3","engine":"nginx","engine_http_port":80,"engine_https_port":443,"mysql_port":3306,"mariadb_port":3307,"redis_port":6379,"hosts_auto_sync":true,"php_fcgi_children":"4+16","php_ini_overrides":{},"php_extensions":{},"db_root_password":"root"}"#;
        let parsed: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.composer_mirror, "auto");
        // 白名单
        for ok in ["auto", "aliyun", "tencent", "official"] {
            let s = Settings {
                composer_mirror: ok.to_string(),
                ..Default::default()
            };
            assert!(validate_settings(&s).is_ok(), "应接受 {ok}");
        }
        let bad = Settings {
            composer_mirror: "evil".to_string(),
            ..Default::default()
        };
        assert!(validate_settings(&bad).is_err());
    }
}
