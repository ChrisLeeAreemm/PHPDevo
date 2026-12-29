//! ssl_* 命令：本地根 CA 状态查询、安装信任、取消信任。

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::Notice;
use crate::state::AppState;

#[derive(Clone, Debug, Serialize)]
pub struct CaStatus {
    /// 根 CA 文件是否已生成（首次启用 HTTPS 或安装信任时自动生成）
    pub exists: bool,
    /// 根 CA 是否已安装到系统受信任根存储
    pub trusted: bool,
    /// 根证书文件路径（DER）
    pub cert_path: String,
    /// 根证书 SHA-1 指纹
    pub thumbprint: String,
    /// 当前启用 HTTPS 的站点数
    pub https_sites: usize,
}

fn build_status(state: &AppState) -> CaStatus {
    let exists = crate::ssl::ca_exists(state);
    let thumbprint = crate::ssl::ca_thumbprint(state).unwrap_or_default();
    let trusted = exists && crate::platform::cert_in_root_store(&thumbprint);
    let https_sites = state
        .sites
        .read()
        .list()
        .iter()
        .filter(|s| s.https_enabled && s.kind.is_web())
        .count();
    CaStatus {
        exists,
        trusted,
        cert_path: crate::ssl::ca_cert_path(state)
            .to_string_lossy()
            .to_string(),
        thumbprint,
        https_sites,
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ssl_ca_status(app: AppHandle) -> Result<CaStatus, AppError> {
    let st = app.state::<AppState>();
    Ok(build_status(&st))
}

/// 生成（如需要）本地根 CA 并安装到受信任根存储，同时为全部 HTTPS 站点重签证书。
#[tauri::command(rename_all = "snake_case")]
pub async fn ssl_ca_trust(app: AppHandle) -> Result<CaStatus, AppError> {
    blocking(&app, |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
        let (cer_path, thumbprint) = crate::ssl::ensure_ca(state)?;
        crate::platform::add_cert_to_root_store(&cer_path, &thumbprint)?;
        // 旧版自签证书 / CA 变更后重新签发全部 HTTPS 站点证书
        let errors = crate::ssl::reconcile_https_sites(state);
        for msg in errors {
            let _ = app.emit(
                "app://notice",
                Notice {
                    level: "warn".to_string(),
                    title: "HTTPS 证书".to_string(),
                    message: msg,
                    action: None,
                },
            );
        }
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
        crate::commands::reload_engine_if_running(app, state)?;
        Ok(build_status(state))
    })
    .await
}

/// 从系统受信任根存储移除本地根 CA（站点证书保留，浏览器会重新提示证书无效）。
#[tauri::command(rename_all = "snake_case")]
pub async fn ssl_ca_untrust(app: AppHandle) -> Result<CaStatus, AppError> {
    blocking(&app, |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
        let thumbprint = crate::ssl::ca_thumbprint(state).unwrap_or_default();
        if !thumbprint.is_empty() {
            crate::platform::remove_cert_from_root_store(&thumbprint)?;
        }
        Ok(build_status(state))
    })
    .await
}
