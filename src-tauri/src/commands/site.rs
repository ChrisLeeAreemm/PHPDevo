//! site_* / php_* 命令：站点 CRUD、多版本切换、扩展开关。

use std::path::{Component, Path, PathBuf};

use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::config::render::{to_slashes, SiteTlsCtx};
use crate::constants::{DEFAULT_SITE_ID, PHPMYADMIN_SITE_ID, PHP_VERSIONS};
use crate::error::AppError;
use crate::models::{Notice, PhpIniDiff, PhpVersion, SiteDeleteOptions, SiteDeleteReport};
use crate::sites::{self, AddressMode, Site, SiteInput, SiteKind, SitePatch};
use crate::state::AppState;
use crate::supervisor::ProcId;

#[tauri::command(rename_all = "snake_case")]
pub async fn site_list(app: AppHandle) -> Result<Vec<Site>, AppError> {
    let state = app.state::<AppState>();
    let list = state.sites.read().list().to_vec();
    Ok(list)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_get(app: AppHandle, id: String) -> Result<Site, AppError> {
    let state = app.state::<AppState>();
    let site = state
        .sites
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;
    Ok(site)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_create(app: AppHandle, input: SiteInput) -> Result<Site, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Site)?;
        create_site_internal(app, state, input)
    })
    .await
}

/// 站点创建完整内部流程（落盘 → 渲染引擎 → 确保 PHP 池 → 重载引擎 → 自动同步 hosts）。
/// 供 `site_create` 与 B6 脚手架登记复用，保证两条路径行为一致。
pub(crate) fn create_site_internal(
    app: &AppHandle,
    state: &AppState,
    input: SiteInput,
) -> Result<Site, AppError> {
    let site = sites::build_from_input(state, input)?;
    sites::validate(&site, state)?;
    {
        let mut store = state.sites.write();
        store.insert(site.clone());
        store.save(&state.paths.sites_path())?;
    }
    let engine = state.settings.read().engine;
    if let Err(e) = crate::services::render_engine(state, engine) {
        // 渲染失败时回滚已落盘的站点记录，避免调用方（脚手架）报失败但站点已占用 id
        let mut store = state.sites.write();
        store.remove(&site.id);
        let _ = store.save(&state.paths.sites_path());
        return Err(e);
    }
    // PHP 站点：确保对应版本池运行（引擎运行中或将要运行时）
    if site.kind == SiteKind::Php && site.enabled {
        if let Some(v) = &site.php_version {
            if state.is_runtime_installed("php-cgi-spawner") {
                let _ = crate::services::php_fcgi::ensure(state, v, app);
            }
        }
    }
    // 站点记录已落盘、引擎配置已渲染成功：重载失败不应让调用方（site_create / B6 脚手架）判定登记失败，
    // 否则会出现「报部分成功但站点已占用标识」的死局；降级为提示，后续重载配置 / 重启引擎会加载新站点。
    if let Err(e) = crate::commands::reload_engine_if_running(app, state) {
        tracing::warn!(
            "站点 {} 已创建，但重载 Web 引擎失败：{}",
            site.id,
            e.message()
        );
        let _ = app.emit(
            "app://notice",
            Notice {
                level: "warn".to_string(),
                title: "站点已创建，但 Web 引擎重载失败".to_string(),
                message: format!(
                    "{}。请到「概览」点击「重载配置」或重启 Web 引擎使新站点生效。",
                    e.message()
                ),
                action: None,
            },
        );
    }
    if site.kind.is_web() && site.enabled {
        crate::commands::hosts::maybe_auto_sync(app, state);
    }
    Ok(site)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_update(app: AppHandle, id: String, patch: SitePatch) -> Result<Site, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Site)?;
        let current = state
            .sites
            .read()
            .get(&id)
            .cloned()
            .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;
        let old_php = current.php_version.clone();
        let updated = sites::apply_patch(state, &current, patch)?;
        sites::validate(&updated, state)?;
        {
            let mut store = state.sites.write();
            store.update(updated.clone());
            store.save(&state.paths.sites_path())?;
        }
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        if updated.kind == SiteKind::Php && updated.enabled {
            if let Some(v) = &updated.php_version {
                if state.is_runtime_installed("php-cgi-spawner") && state.is_php_installed(v) {
                    let _ = crate::services::php_fcgi::ensure(state, v, app);
                }
            }
        }
        if old_php != updated.php_version {
            crate::services::php_fcgi::stop_unused(state);
        }
        crate::commands::reload_engine_if_running(app, state)?;
        crate::commands::hosts::maybe_auto_sync(app, state);
        Ok(updated)
    })
    .await
}

/// 校验待删除的代码目录：绝对路径、存在且为目录、至少两级目录、非受保护目录及其上级。
pub(crate) fn validate_delete_dir_path(
    root: &Path,
    protected: &[PathBuf],
) -> Result<PathBuf, AppError> {
    if !root.is_absolute() {
        return Err(AppError::runtime(format!(
            "代码目录必须是绝对路径：{}",
            root.display()
        )));
    }
    if !root.exists() {
        return Err(AppError::runtime(format!(
            "代码目录不存在：{}",
            root.display()
        )));
    }
    if !root.is_dir() {
        return Err(AppError::runtime(format!(
            "代码目录不是文件夹：{}",
            root.display()
        )));
    }
    let canonical = dunce::canonicalize(root)
        .map_err(|e| AppError::runtime(format!("无法解析代码目录 {}：{e}", root.display())))?;
    let depth = canonical
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if depth < 2 {
        return Err(AppError::runtime(format!(
            "为安全起见，拒绝删除磁盘根目录或一级目录：{}",
            canonical.display()
        )));
    }
    for p in protected {
        let p_c = dunce::canonicalize(p).unwrap_or_else(|_| p.clone());
        if canonical == p_c || p_c.starts_with(&canonical) {
            return Err(AppError::runtime(format!(
                "为安全起见，拒绝删除受保护目录或其上级目录：{}",
                canonical.display()
            )));
        }
    }
    Ok(canonical)
}

fn validate_delete_site_root(state: &AppState, root: &Path) -> Result<PathBuf, AppError> {
    let mut protected = vec![
        state.paths.root.clone(),
        state.paths.data.clone(),
        state.paths.runtime.clone(),
        state.paths.servers.clone(),
        state.paths.config.clone(),
        state.paths.logs.clone(),
        state.paths.state.clone(),
        state.paths.cache.clone(),
    ];
    for key in [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "USERPROFILE",
    ] {
        if let Some(v) = std::env::var_os(key) {
            protected.push(PathBuf::from(v));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            protected.push(dir.to_path_buf());
        }
    }
    validate_delete_dir_path(root, &protected)
}

/// 删除站点 / CLI 项目：可选删除配置、代码目录（代码目录默认保留）。
pub(crate) fn delete_site_internal(
    app: &AppHandle,
    state: &AppState,
    id: &str,
    options: SiteDeleteOptions,
) -> Result<SiteDeleteReport, AppError> {
    if id == PHPMYADMIN_SITE_ID {
        return Err(AppError::runtime("内置站点 phpMyAdmin 不可删除"));
    }
    if id == DEFAULT_SITE_ID {
        return Err(AppError::runtime("内置默认站点不可删除"));
    }
    if !options.delete_config && !options.delete_dir {
        return Err(AppError::runtime("请至少选择一项要删除的内容"));
    }
    let site = state
        .sites
        .read()
        .get(id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;

    // 先完成校验，避免删除后才发现目标无效
    let dir_target = if options.delete_dir {
        Some(validate_delete_site_root(state, &site.root)?)
    } else {
        None
    };

    // 涉及清理时先停止关联 CLI 进程，避免占用文件
    if site.kind.is_cli() {
        let _ = crate::supervisor::stop(state, &ProcId::Cli(site.id.clone()), None, Some(app));
    }

    let mut dir_deleted = false;
    if let Some(dir) = &dir_target {
        crate::scaffold::writers::remove_dir_all_retry(dir).map_err(|e| {
            AppError::runtime(format!(
                "删除代码目录失败：{}（未删除站点配置）",
                e.message()
            ))
        })?;
        dir_deleted = true;
    }

    if options.delete_config {
        {
            let mut store = state.sites.write();
            store.remove(id);
            store.save(&state.paths.sites_path())?;
        }
        crate::ssl::remove_site_cert(state, id);
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        crate::services::php_fcgi::stop_unused(state);
        crate::commands::reload_engine_if_running(app, state)?;
        crate::commands::hosts::maybe_auto_sync(app, state);
    }

    Ok(SiteDeleteReport {
        config_deleted: options.delete_config,
        dir_deleted,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_delete(app: AppHandle, id: String) -> Result<(), AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Site)?;
        delete_site_internal(
            &app,
            state,
            &id,
            SiteDeleteOptions {
                delete_config: true,
                delete_dir: false,
            },
        )?;
        Ok(())
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_delete_with_options(
    app: AppHandle,
    id: String,
    options: SiteDeleteOptions,
) -> Result<SiteDeleteReport, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Site)?;
        delete_site_internal(&app, state, &id, options)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_open_url(app: AppHandle, id: String) -> Result<(), AppError> {
    let state = app.state::<AppState>();
    let site = state
        .sites
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;
    let https_port = state.settings.read().engine_https_port;
    let url = sites::site_url_with_https_port(&site, https_port);
    crate::platform::shell_open(&url)
}

/// 伪静态预设模板内容（当前引擎语法，供站点编辑页填入可编辑文本框；custom 返回起始模板）。
#[tauri::command(rename_all = "snake_case")]
pub async fn rewrite_template(
    app: AppHandle,
    preset: String,
    engine: Option<crate::engine::EngineKind>,
) -> Result<String, AppError> {
    use crate::engine::EngineKind;
    let p = preset.trim();
    if !crate::sites::REWRITE_PRESETS.contains(&p) {
        return Err(AppError::runtime(format!("不支持的伪静态预设：{p}")));
    }
    if p == "none" {
        return Ok(String::new());
    }
    let kind = {
        let st = app.state::<AppState>();
        let s: &AppState = st.inner();
        engine.unwrap_or(s.settings.read().engine)
    };
    Ok(match kind {
        EngineKind::Nginx => crate::config::render::nginx_rewrite_template(p, true),
        EngineKind::Apache => crate::config::render::apache_rewrite_template(p, true),
    })
}

/// 站点当前引擎的配置文件视图（Nginx 为单站点 conf，Apache 为 httpd-vhosts.conf 中该站点的块）。
#[derive(Debug, serde::Serialize)]
pub struct SiteConfigView {
    pub engine: String,
    pub path: String,
    pub content: String,
    pub exists: bool,
}

/// 为启用 HTTPS 的站点准备渲染上下文（按需自动生成自签证书）。
fn site_tls_ctx(state: &AppState, site: &Site) -> Result<Option<SiteTlsCtx>, AppError> {
    if !site.https_enabled || !site.kind.is_web() {
        return Ok(None);
    }
    let settings = state.settings.read().clone();
    let certs = crate::ssl::ensure_site_cert(state, &site.id, &site.hosts)?;
    Ok(Some(SiteTlsCtx {
        https_port: if site.address_mode == AddressMode::Hosts {
            settings.engine_https_port
        } else {
            site.listen_port
        },
        http_port: if site.address_mode == AddressMode::Hosts {
            Some(settings.engine_http_port)
        } else {
            None
        },
        cert: to_slashes(&certs.cert),
        key: to_slashes(&certs.key),
    }))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_get_config(app: AppHandle, id: String) -> Result<SiteConfigView, AppError> {
    let st = app.state::<AppState>();
    let state: &AppState = st.inner();
    let site = state
        .sites
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;
    let engine = state.settings.read().engine;
    let tls = site_tls_ctx(state, &site)?;
    match engine {
        crate::engine::EngineKind::Nginx => {
            let path = state
                .paths
                .nginx_config_dir()
                .join("conf.d")
                .join("sites")
                .join(format!("{}.conf", site.id));
            let exists = path.is_file();
            let content = if exists {
                std::fs::read_to_string(&path).unwrap_or_default()
            } else if site.enabled && site.kind.is_web() {
                crate::config::render::render_site_nginx_tls(&site, tls.as_ref())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            Ok(SiteConfigView {
                engine: "nginx".to_string(),
                path: path.to_string_lossy().to_string(),
                content,
                exists,
            })
        }
        crate::engine::EngineKind::Apache => {
            let path = state.paths.apache_vhosts();
            let whole = std::fs::read_to_string(&path).unwrap_or_default();
            let block = crate::services::apache::extract_site_block(&whole, &site.id);
            let (content, exists) = match block {
                Some(c) => (c, true),
                None if site.enabled && site.kind.is_web() => (
                    crate::config::render::render_site_apache_tls(
                        &site,
                        &state.paths.apache_logs(),
                        tls.as_ref(),
                    )
                    .unwrap_or_default(),
                    false,
                ),
                None => (String::new(), false),
            };
            Ok(SiteConfigView {
                engine: "apache".to_string(),
                path: path.to_string_lossy().to_string(),
                content,
                exists,
            })
        }
    }
}

/// 站点日志列表（Nginx / Apache 日志目录下该站点的 access / error 日志）。
#[tauri::command(rename_all = "snake_case")]
pub async fn site_logs(
    app: AppHandle,
    id: String,
) -> Result<Vec<crate::models::LogFile>, AppError> {
    let st = app.state::<AppState>();
    let state: &AppState = st.inner();
    let site = state
        .sites
        .read()
        .get(&id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;
    Ok(crate::logs::site_log_files(state, &site.id))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn php_list_versions(app: AppHandle) -> Result<Vec<PhpVersion>, AppError> {
    let state = app.state::<AppState>();
    let settings = state.settings.read().clone();
    let out = PHP_VERSIONS
        .iter()
        .map(|(v, port)| PhpVersion {
            version: v.to_string(),
            installed: state.is_php_installed(v),
            port: *port,
            running: state.is_running(&ProcId::PhpFcg(v.to_string())),
            extensions: settings.php_extensions.get(*v).cloned().unwrap_or_default(),
            ini_path: state.paths.php_ini(v).to_string_lossy().to_string(),
        })
        .collect();
    Ok(out)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn php_set_site_version(
    app: AppHandle,
    site_id: String,
    version: String,
) -> Result<Site, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Site)?;
        let current = state
            .sites
            .read()
            .get(&site_id)
            .cloned()
            .ok_or_else(|| AppError::runtime(format!("站点不存在：{site_id}")))?;
        if current.kind != SiteKind::Php {
            return Err(AppError::runtime("只有 PHP 站点可以切换 PHP 版本"));
        }
        if !PHP_VERSIONS.iter().any(|(v, _)| *v == version) {
            return Err(AppError::runtime(format!("不支持的 PHP 版本：{version}")));
        }
        if !state.is_php_installed(&version) {
            return Err(AppError::runtime(format!(
                "PHP {version} 未安装，请先在「运行时」安装"
            )));
        }
        if current.php_version.as_deref() == Some(version.as_str()) {
            return Ok(current);
        }
        let mut updated = current.clone();
        updated.php_version = Some(version.clone());
        updated.updated_at = sites::now_string();
        sites::validate(&updated, state)?;
        {
            let mut store = state.sites.write();
            store.update(updated.clone());
            store.save(&state.paths.sites_path())?;
        }
        // 切换到未运行的版本时先启动对应池
        if updated.enabled && state.is_runtime_installed("php-cgi-spawner") {
            crate::services::php_fcgi::ensure(state, &version, app)?;
        }
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        crate::commands::reload_engine_if_running(app, state)?;
        // 旧版本不再被引用时停止
        crate::services::php_fcgi::stop_unused(state);
        Ok(updated)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn php_toggle_extension(
    app: AppHandle,
    version: String,
    ext: String,
    enable: bool,
) -> Result<PhpIniDiff, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::PhpExt)?;
        crate::commands::php::toggle_extension_impl(app, state, &version, &ext, enable)
    })
    .await
}

#[allow(dead_code)]
pub fn default_site_ids() -> [&'static str; 1] {
    [DEFAULT_SITE_ID]
}

#[allow(dead_code)]
pub fn root_is_dir(p: &str) -> bool {
    PathBuf::from(p).is_dir()
}

#[cfg(test)]
mod delete_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_base(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!(
            "phpdevo-site-del-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn delete_options_default_to_config_only() {
        let opts: SiteDeleteOptions = serde_json::from_str("{}").unwrap();
        assert!(opts.delete_config);
        assert!(!opts.delete_dir);

        let opts: SiteDeleteOptions =
            serde_json::from_str(r#"{"delete_config":false,"delete_dir":true}"#).unwrap();
        assert!(!opts.delete_config);
        assert!(opts.delete_dir);
    }

    #[test]
    fn validate_delete_dir_guards_protected_and_shallow_paths() {
        let base = temp_base("guard");
        let proj = base.join("proj");
        std::fs::create_dir_all(proj.join("public")).unwrap();
        std::fs::write(proj.join("index.php"), b"<?php").unwrap();
        let protected = vec![base.clone()];

        let ok = validate_delete_dir_path(&proj, &protected).unwrap();
        assert_eq!(ok, dunce::canonicalize(&proj).unwrap());

        // 受保护目录本身
        let e = validate_delete_dir_path(&base, &protected).unwrap_err();
        assert!(e.message().contains("受保护"), "{}", e.message());
        // 受保护目录的上级（会连带删除受保护目录）
        let parent = base.parent().unwrap().to_path_buf();
        let e = validate_delete_dir_path(&parent, &protected).unwrap_err();
        assert!(e.message().contains("受保护"), "{}", e.message());
        // 普通文件 / 不存在 / 相对路径
        assert!(validate_delete_dir_path(&proj.join("index.php"), &protected).is_err());
        assert!(validate_delete_dir_path(&base.join("missing"), &protected).is_err());
        assert!(validate_delete_dir_path(Path::new("relative/dir"), &protected).is_err());
        // 磁盘根目录 / 一级目录
        let drive_root = Path::new(r"C:\");
        if drive_root.is_dir() {
            let e = validate_delete_dir_path(drive_root, &[]).unwrap_err();
            assert!(e.message().contains("根目录或一级目录"), "{}", e.message());
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
