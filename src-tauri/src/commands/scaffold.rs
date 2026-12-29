//! scaffold_* 命令：框架目录、预检、创建（阻塞长任务 + 事件）、取消、任务快照。

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::ActionResult;
use crate::ops::{self, OpKind};
use crate::scaffold::catalog::framework_specs;
use crate::scaffold::{self, ScaffoldOutput, ScaffoldProgress, ScaffoldTaskSnapshot};
use crate::state::AppState;

#[tauri::command(rename_all = "snake_case")]
pub async fn scaffold_catalog() -> Result<Vec<scaffold::catalog::FrameworkSpec>, AppError> {
    Ok(framework_specs())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn scaffold_preflight(
    app: AppHandle,
    request: scaffold::ScaffoldRequest,
) -> Result<scaffold::ScaffoldPreflight, AppError> {
    blocking(&app, move |_app, state| {
        Ok(scaffold::preflight(state, &request))
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn scaffold_create(
    app: AppHandle,
    request: scaffold::ScaffoldRequest,
) -> Result<scaffold::ScaffoldReport, AppError> {
    blocking(&app, move |app, state| {
        // 全局独占操作闸门：跨模块互斥（备份/恢复、迁移、Composer、服务启停等）。
        // - 拿到闸门：本任务全程持有，阻塞任务结束时守卫 Drop 自动释放；
        // - 闸门已被「创建项目」自身占用：说明是同类重复提交，不持有第二个守卫，继续走 execute，
        //   由 service 的 ACTIVE 锁返回既有的 `ScaffoldReport{ok:false, message:"已有项目创建任务正在进行中，请稍候"}`；
        // - 被其它模块占用：直接返回冲突错误（跨模块互斥）。
        let _op = match ops::try_acquire(OpKind::Scaffold) {
            Ok(guard) => Some(guard),
            Err(e) => {
                if ops::busy() == Some(OpKind::Scaffold) {
                    None
                } else {
                    return Err(e);
                }
            }
        };
        let app_p = app.clone();
        let progress: Arc<dyn Fn(ScaffoldProgress) + Send + Sync> = Arc::new(move |p| {
            let _ = app_p.emit("scaffold://progress", p);
        });
        let app_o = app.clone();
        let output: Arc<dyn Fn(ScaffoldOutput) + Send + Sync> = Arc::new(move |o| {
            let _ = app_o.emit("scaffold://output", o);
        });
        let ops = scaffold::RealOps { state, app };
        let report =
            scaffold::service::execute(state, &ops, &request, Some(progress), Some(output));
        Ok(report)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn scaffold_cancel(app: AppHandle, task_id: String) -> Result<ActionResult, AppError> {
    let _state = app.state::<AppState>();
    let message = scaffold::service::request_cancel(&task_id)?;
    Ok(ActionResult { ok: true, message })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn scaffold_task() -> Result<Option<ScaffoldTaskSnapshot>, AppError> {
    Ok(scaffold::service::snapshot())
}
