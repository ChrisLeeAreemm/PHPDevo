//! 命令行 PHP 版本切换、全局命令（系统 PATH 优先）与终端打开命令。

use tauri::{AppHandle, Manager};

use crate::commands::blocking;
use crate::constants::PHP_VERSION_KEYS;
use crate::error::AppError;
use crate::models::CliPhpStatus;
use crate::state::AppState;

/// 把当前版本的运行时目录与 bin 同步进/移出系统（HKLM）PATH：
/// 已提权时直接写入，否则走 `--elevated` helper。
fn sync_machine_path(state: &AppState, enabled: bool) -> Result<(), AppError> {
    let bin = state.paths.bin_dir();
    let active = crate::cli::active_php_dir(state);
    let req = serde_json::json!({
        "bin": bin.to_string_lossy(),
        "php_dir": active.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "enabled": enabled,
    });
    crate::elevated::run_privileged(&state.app_exe, "cli-path-sync", &req)?;
    Ok(())
}

/// 开启全局 php 命令：优先写入系统 PATH 最前（运行时目录 + bin），失败时降级写入用户 PATH。
/// 返回是否成功写入系统 PATH。
fn enable_global_path(state: &AppState) -> Result<bool, AppError> {
    let bin = state.paths.bin_dir();
    let active = crate::cli::active_php_dir(state);
    match sync_machine_path(state, true) {
        Ok(()) => {
            let _ = crate::cli::set_user_php_path(&bin, None, false);
            Ok(true)
        }
        Err(e) => {
            tracing::warn!("写入系统 PATH 失败，降级为用户 PATH：{e}");
            crate::cli::set_user_php_path(&bin, active.as_deref(), true)?;
            Ok(false)
        }
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn cli_php_status(app: AppHandle) -> Result<CliPhpStatus, AppError> {
    let st = app.state::<AppState>();
    // 每次读取状态时自检：已开启全局命令则自动确保运行时目录与 bin 位于系统 PATH 最前
    crate::cli::self_heal_path(&st);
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
        // 选择版本即直接生效：尚未开启全局命令则自动开启；已开启则自检并切换到新版本运行时目录
        let bin = state.paths.bin_dir();
        if crate::cli::path_enabled(&bin) {
            crate::cli::self_heal_path(state);
        } else {
            let _ = enable_global_path(state);
        }
        Ok(crate::cli::status(state))
    })
    .await
}

/// 开启/关闭全局 php 命令。
/// 开启：优先把运行时目录与 bin 放到系统 PATH 最前（覆盖系统里已有的旧 PHP）；
/// 失败时降级写入用户 PATH，由 status 里的 shadowed_by 告知前端仍未生效。
/// 关闭：同时从用户 PATH 与系统 PATH 移除全部托管条目。
#[tauri::command(rename_all = "snake_case")]
pub async fn cli_php_path_set(app: AppHandle, enabled: bool) -> Result<CliPhpStatus, AppError> {
    blocking(&app, move |_app, state| {
        let bin = state.paths.bin_dir();
        if enabled {
            crate::cli::write_shims(state)?;
            enable_global_path(state)?;
        } else {
            crate::cli::set_user_php_path(&bin, None, false)?;
            if crate::cli::path_has_managed_entry(&crate::cli::read_machine_path(), &bin) {
                sync_machine_path(state, false)?;
            }
            crate::cli::write_shims(state)?;
        }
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
