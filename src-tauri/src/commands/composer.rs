//! composer_run / composer_install 命令。

use tauri::AppHandle;

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::{ComposerResult, InstallTicket};

#[tauri::command(rename_all = "snake_case")]
pub async fn composer_run(
    app: AppHandle,
    site_id: String,
    args: Vec<String>,
) -> Result<ComposerResult, AppError> {
    blocking(&app, move |app, state| {
        crate::services::composer::run(state, app, &site_id, args)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn composer_install(app: AppHandle) -> Result<InstallTicket, AppError> {
    crate::commands::runtime::runtime_install(app, "composer".to_string(), None).await
}
