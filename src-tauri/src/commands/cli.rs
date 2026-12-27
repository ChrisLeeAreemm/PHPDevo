//! 命令行 PHP 版本切换、全局命令（用户 PATH）与终端打开命令。

use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::constants::PHP_VERSION_KEYS;
use crate::error::AppError;
use crate::models::CliPhpStatus;
use crate::state::AppState;

#[tauri::command(rename_all = "snake_case")]
pub async fn cli_php_status(app: AppHandle) -> Result<CliPhpStatus, AppError> {
    let st = app.state::<AppState>();
    Ok(crate::cli::status(&st))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn cli_php_set(app: AppHandle, version: String) -> Result<CliPhpStatus, AppError> {
    blocking(&app, move |_app, state| {
        let v = version.trim();
        let next = if v.is_empty() || v.eq_ignore_ascii_case("auto") {
            String::new()
        } else {
            if !PHP_VERSION_KEYS.contains(&v) {
                return Err(AppError::runtime(format!("不支持的 PHP 版本：{v}")));
            }
            if !state.is_php_installed(v) {
                return Err(AppError::runtime(format!(
                    "PHP {v} 未安装，请先安装后再选择"
                )));
            }
            v.to_string()
        };
        {
            let next_settings = {
                let mut s = state.settings.write();
                s.cli_php_version = next.clone();
                s.clone()
            };
            crate::state::atomic_write_json(&state.paths.settings_path(), &next_settings)?;
        }
        crate::cli::write_shims(state)?;
        Ok(crate::cli::status(state))
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn cli_php_path_set(app: AppHandle, enabled: bool) -> Result<CliPhpStatus, AppError> {
    blocking(&app, move |_app, state| {
        crate::cli::write_shims(state)?;
        let bin = state.paths.bin_dir();
        crate::cli::set_user_path_enabled(&bin, enabled)?;
        Ok(crate::cli::status(state))
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn cli_open_terminal(app: AppHandle, shell: String) -> Result<(), AppError> {
    blocking(&app, move |_app, state| {
        crate::cli::open_terminal(state, &shell)
    })
    .await
}
