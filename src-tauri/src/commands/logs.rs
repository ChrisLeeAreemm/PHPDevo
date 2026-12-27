//! log_list / log_tail / log_clear 命令。

use std::path::Path;

use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::LogFile;

const MAX_TAIL_BYTES: u32 = 4 * 1024 * 1024;

#[tauri::command(rename_all = "snake_case")]
pub async fn log_list(app: AppHandle) -> Result<Vec<LogFile>, AppError> {
    let state = app.state::<crate::state::AppState>();
    Ok(crate::logs::list_log_files(&state))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn log_tail(app: AppHandle, path: String, max_bytes: u32) -> Result<String, AppError> {
    blocking(&app, move |_app, state| {
        let canon = crate::logs::validate_log_path(state, Path::new(&path))?;
        let n = max_bytes.clamp(1, MAX_TAIL_BYTES);
        crate::logs::tail(&canon, n)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn log_clear(app: AppHandle, path: String) -> Result<(), AppError> {
    blocking(&app, move |_app, state| {
        let canon = crate::logs::validate_log_path(state, Path::new(&path))?;
        crate::logs::clear(&canon)
    })
    .await
}
