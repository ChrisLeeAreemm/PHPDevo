//! Tauri IPC 命令实现（第 7 章）。命令只做参数校验 + 调用 + 事件，阻塞工作放入 spawn_blocking。

pub mod app;
pub mod backup;
pub mod cli;
pub mod composer;
pub mod hosts;
pub mod logs;
pub mod migrate;
pub mod php;
pub mod ports;
pub mod project;
pub mod runtime;
pub mod scaffold;
pub mod service;
pub mod site;
pub mod ssl;

use tauri::{AppHandle, Manager};

use crate::error::AppError;
use crate::state::AppState;

/// 在阻塞线程池中执行闭包，并注入 `&AppHandle` / `&AppState`。
pub async fn blocking<T, F>(app: &AppHandle, f: F) -> Result<T, AppError>
where
    T: Send + 'static,
    F: FnOnce(&AppHandle, &AppState) -> Result<T, AppError> + Send + 'static,
{
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let st = app.state::<AppState>();
        f(&app, &st)
    })
    .await
    .map_err(|e| AppError::runtime(format!("后台任务失败：{e}")))?
}

/// 引擎运行中时让配置生效：Nginx → `-t` + `-s reload`；Apache（非服务模式）→ 重启进程。
pub fn reload_engine_if_running(app: &AppHandle, state: &AppState) -> Result<(), AppError> {
    if !state.is_running(&crate::supervisor::ProcId::Engine) {
        // 引擎未运行（或为服务模式）时不处理：配置在下次启动/重载时生效
        return Ok(());
    }
    let kind = state.settings.read().engine;
    match kind {
        crate::engine::EngineKind::Nginx => {
            let rep = crate::services::nginx::reload(state);
            if !rep.ok {
                return Err(AppError::runtime(format!("Nginx 重载失败：{}", rep.output)));
            }
            Ok(())
        }
        crate::engine::EngineKind::Apache => {
            crate::supervisor::restart(state, &crate::supervisor::ProcId::Engine, app)?;
            Ok(())
        }
    }
}
