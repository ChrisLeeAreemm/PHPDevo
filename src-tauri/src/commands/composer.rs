//! composer_run / composer_run_in_dir / composer_target_info / composer_install 命令。

use tauri::AppHandle;

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::{ComposerResult, ComposerTargetInfo, InstallTicket};

#[tauri::command(rename_all = "snake_case")]
pub async fn composer_run(
    app: AppHandle,
    site_id: String,
    args: Vec<String>,
) -> Result<ComposerResult, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Composer)?;
        crate::services::composer::run(state, app, &site_id, args)
    })
    .await
}

/// 目录模式（当前目录执行）：不依赖已选站点，在任意目录运行 Composer。
#[tauri::command(rename_all = "snake_case")]
pub async fn composer_run_in_dir(
    app: AppHandle,
    dir: String,
    args: Vec<String>,
) -> Result<ComposerResult, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Composer)?;
        crate::services::composer::run_in_dir(state, app, &dir, args)
    })
    .await
}

/// 探测 Composer 目标信息（只读，不占操作闸门）。
#[tauri::command(rename_all = "snake_case")]
pub async fn composer_target_info(
    app: AppHandle,
    site_id: Option<String>,
    dir: Option<String>,
) -> Result<ComposerTargetInfo, AppError> {
    blocking(&app, move |_app, state| {
        crate::services::composer::target_info(state, site_id.as_deref(), dir.as_deref())
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn composer_install(app: AppHandle) -> Result<InstallTicket, AppError> {
    crate::commands::runtime::runtime_install(app, "composer".to_string(), None).await
}
