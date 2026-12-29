//! hosts_status / hosts_sync / hosts_open_editor 命令。

use tauri::{AppHandle, Emitter};

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::{HostsStatus, HostsSyncResult, Notice};

#[tauri::command(rename_all = "snake_case")]
pub async fn hosts_status(app: AppHandle) -> Result<HostsStatus, AppError> {
    blocking(&app, |_app, state| crate::hosts::hosts_status(state)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn hosts_sync(app: AppHandle) -> Result<HostsSyncResult, AppError> {
    blocking(&app, |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
        crate::hosts::sync_via_elevated(state)
    })
    .await
}

/// 以管理员身份打开 hosts 文件编辑（程序默认管理员启动，子进程 notepad 继承管理员令牌，保存 hosts 不会拒绝访问）。
#[tauri::command(rename_all = "snake_case")]
pub async fn hosts_open_editor() -> Result<crate::models::ActionResult, AppError> {
    let path = crate::hosts::hosts_file_path();
    if !path.is_file() {
        return Err(AppError::runtime(format!(
            "未找到 hosts 文件：{}",
            path.display()
        )));
    }
    let notepad = crate::platform::system32_exe("notepad.exe");
    std::process::Command::new(&notepad)
        .arg(&path)
        .spawn()
        .map_err(|e| AppError::io(&path, e))?;
    let message = if crate::platform::is_elevated() {
        format!("已用管理员权限打开 hosts：{}", path.display())
    } else {
        format!(
            "已打开 hosts（当前未以管理员身份运行，保存可能被拒绝）：{}",
            path.display()
        )
    };
    Ok(crate::models::ActionResult { ok: true, message })
}

/// 站点变更后的自动同步（仅当设置开启 hosts_auto_sync）；失败只发提示不阻断主流程。
pub fn maybe_auto_sync(app: &AppHandle, state: &crate::state::AppState) {
    if !state.settings.read().hosts_auto_sync {
        return;
    }
    if let Err(e) = crate::hosts::sync_via_elevated(state) {
        let msg = if e.code() == "elevated.cancelled" {
            "hosts 未更新。可稍后在「设置 → hosts」点击「同步到 hosts」，或以管理员身份打开 hosts 文件手动编辑。".to_string()
        } else {
            e.message()
        };
        let _ = app.emit(
            "app://notice",
            Notice {
                level: "warn".to_string(),
                title: "hosts 自动同步失败".to_string(),
                message: msg,
                action: Some("open-hosts".to_string()),
            },
        );
    }
}
