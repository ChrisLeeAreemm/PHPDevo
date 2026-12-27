//! site_* / php_* 命令：站点 CRUD、多版本切换、扩展开关。

use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::config::render::{to_slashes, SiteTlsCtx};
use crate::constants::{DEFAULT_SITE_ID, PHPMYADMIN_SITE_ID, PHP_VERSIONS};
use crate::error::AppError;
use crate::models::{PhpIniDiff, PhpVersion};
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
        let site = sites::build_from_input(state, input)?;
        sites::validate(&site, state)?;
        {
            let mut store = state.sites.write();
            store.insert(site.clone());
            store.save(&state.paths.sites_path())?;
        }
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        // PHP 站点：确保对应版本池运行（引擎运行中或将要运行时）
        if site.kind == SiteKind::Php && site.enabled {
            if let Some(v) = &site.php_version {
                if state.is_runtime_installed("php-cgi-spawner") {
                    let _ = crate::services::php_fcgi::ensure(state, v, app);
                }
            }
        }
        crate::commands::reload_engine_if_running(app, state)?;
        if site.kind.is_web() && site.enabled {
            crate::commands::hosts::maybe_auto_sync(app, state);
        }
        Ok(site)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn site_update(app: AppHandle, id: String, patch: SitePatch) -> Result<Site, AppError> {
    blocking(&app, move |app, state| {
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

#[tauri::command(rename_all = "snake_case")]
pub async fn site_delete(app: AppHandle, id: String) -> Result<(), AppError> {
    blocking(&app, move |app, state| {
        if id == PHPMYADMIN_SITE_ID {
            return Err(AppError::runtime("内置站点 phpMyAdmin 不可删除"));
        }
        let site = state
            .sites
            .read()
            .get(&id)
            .cloned()
            .ok_or_else(|| AppError::runtime(format!("站点不存在：{id}")))?;
        // 停止关联 CLI 进程
        if site.kind.is_cli() {
            let _ = crate::supervisor::stop(state, &ProcId::Cli(id.clone()), None, Some(app));
        }
        {
            let mut store = state.sites.write();
            store.remove(&id);
            store.save(&state.paths.sites_path())?;
        }
        crate::ssl::remove_site_cert(state, &id);
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        crate::services::php_fcgi::stop_unused(state);
        crate::commands::reload_engine_if_running(app, state)?;
        crate::commands::hosts::maybe_auto_sync(app, state);
        // 不删除用户代码目录
        Ok(())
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
