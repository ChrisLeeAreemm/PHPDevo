//! service_* / engine_* / service_mode_* / db_create_database 命令。

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::engine::EngineKind;
use crate::error::AppError;
use crate::models::{ReloadReport, ServiceStatus, ServiceTaskResult, SystemService};
use crate::state::AppState;
use crate::supervisor::ProcId;

#[tauri::command(rename_all = "snake_case")]
pub async fn service_list(app: AppHandle) -> Result<Vec<ServiceStatus>, AppError> {
    let state = app.state::<AppState>();
    Ok(crate::supervisor::status(&state))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn service_start(app: AppHandle, id: ProcId) -> Result<ServiceStatus, AppError> {
    blocking(&app, move |app, state| {
        // 全局独占闸门：守卫随阻塞任务结束（成功/失败/panic）释放
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        crate::supervisor::start(state, &id, app)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn service_stop(app: AppHandle, id: ProcId) -> Result<ServiceStatus, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        crate::supervisor::stop(state, &id, None, Some(app))?;
        Ok(crate::supervisor::status(state)
            .into_iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| ServiceStatus {
                id: id.clone(),
                state: "stopped".to_string(),
                pid: None,
                exit_code: None,
                started_at: None,
                log_id: crate::supervisor::proc_log_id(&id),
                label: crate::supervisor::proc_label(&id, state),
            }))
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn service_restart(app: AppHandle, id: ProcId) -> Result<ServiceStatus, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        crate::supervisor::restart(state, &id, app)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn engine_get(app: AppHandle) -> Result<EngineKind, AppError> {
    let state = app.state::<AppState>();
    let kind = state.settings.read().engine;
    Ok(kind)
}

/// 回滚引擎切换：释放新槽位 → 恢复旧引擎设置 → 重渲染旧引擎 vhost → 若此前运行中则重启旧引擎。
fn rollback_engine(
    state: &AppState,
    app: &AppHandle,
    old_kind: EngineKind,
    was_running: bool,
) -> Result<(), AppError> {
    if let Some(k) = state.engine.current() {
        state.engine.release(k);
    }
    {
        let next = {
            let mut s = state.settings.write();
            s.engine = old_kind;
            s.clone()
        };
        crate::state::atomic_write_json(&state.paths.settings_path(), &next)?;
    }
    crate::services::render_engine(state, old_kind)?;
    if was_running {
        state.engine.acquire(old_kind)?;
        if let Err(e) = crate::supervisor::start(state, &ProcId::Engine, app) {
            state.engine.release(old_kind);
            return Err(e);
        }
    }
    Ok(())
}

/// 引擎切换（8.11）：校验目标引擎已安装 → 预渲染新引擎 vhost → 停止旧引擎 → 占槽 → 启动 → emit engine://changed。
/// 任一步失败都回滚到旧引擎（设置、槽位、vhost、此前运行中的旧引擎进程），保证界面与后端状态一致。
#[tauri::command(rename_all = "snake_case")]
pub async fn engine_set(app: AppHandle, kind: EngineKind) -> Result<EngineKind, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        let cur_kind = state.settings.read().engine;

        // 服务模式约束：当前引擎的系统服务已安装时禁止切换（同一引擎只允许一种模式）
        if cur_kind != kind && crate::services::system_service::is_installed(cur_kind) {
            return Err(AppError::runtime(format!(
                "{} 系统服务已安装：请先在「设置 → 服务模式」中卸载系统服务，再切换引擎",
                cur_kind.label()
            )));
        }

        // 幂等：已是该引擎且运行中
        if cur_kind == kind && state.is_running(&ProcId::Engine) {
            return Ok(kind);
        }

        // 前置校验：目标引擎未安装时直接失败，不停止/不修改当前引擎（否则设置会被改写而界面上仍是旧引擎）
        let target_exe = match kind {
            EngineKind::Nginx => state.paths.nginx_exe(),
            EngineKind::Apache => state.paths.apache_exe(),
        };
        if !target_exe.is_file() {
            return Err(AppError::runtime(format!(
                "{} 未安装，请先在「运行时」安装",
                kind.label()
            )));
        }

        // 预渲染目标引擎 vhost（两套引擎配置目录相互独立，不影响正在运行的旧引擎）；失败直接返回
        crate::services::render_engine(state, kind)?;

        // 停止旧引擎（Job 进程）
        let was_running = state.is_running(&ProcId::Engine);
        if was_running {
            crate::supervisor::stop(state, &ProcId::Engine, None, Some(app))?;
        }
        if let Some(k) = state.engine.current() {
            state.engine.release(k);
        }

        let apply = |state: &AppState| -> Result<(), AppError> {
            // 更新设置并持久化
            {
                let next = {
                    let mut s = state.settings.write();
                    s.engine = kind;
                    s.clone()
                };
                crate::state::atomic_write_json(&state.paths.settings_path(), &next)?;
            }
            // 占槽 + 启动（start 内部会再次 acquire 并做端口/依赖检查）
            state.engine.acquire(kind)?;
            if let Err(e) = crate::supervisor::start(state, &ProcId::Engine, app) {
                state.engine.release(kind);
                return Err(e);
            }
            Ok(())
        };

        match apply(state) {
            Ok(()) => {
                let _ = app.emit("engine://changed", kind);
                Ok(kind)
            }
            Err(e) => {
                // 回滚，避免出现「设置已是新引擎 / 界面仍是旧引擎 / 进程全无」的不一致状态
                if let Err(rb) = rollback_engine(state, app, cur_kind, was_running) {
                    let _ = app.emit(
                        "app://notice",
                        crate::models::Notice {
                            level: "warn".to_string(),
                            title: "引擎切换回滚失败".to_string(),
                            message: format!(
                                "切换到 {} 失败：{}；恢复到 {} 也失败：{}",
                                kind.label(),
                                e.message(),
                                cur_kind.label(),
                                rb.message()
                            ),
                            action: None,
                        },
                    );
                }
                Err(e)
            }
        }
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn engine_reload(app: AppHandle) -> Result<ReloadReport, AppError> {
    blocking(&app, |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        let kind = state.settings.read().engine;
        let service_installed = crate::services::system_service::is_installed(kind);
        let running = state.is_running(&ProcId::Engine);

        if !running && !service_installed {
            return Ok(ReloadReport {
                checked: false,
                ok: false,
                output: "引擎未运行，无需重载".to_string(),
            });
        }

        match kind {
            EngineKind::Nginx => {
                if service_installed {
                    // 服务模式：校验配置后重启服务
                    let (ok, out) = crate::services::nginx::test_config(state);
                    if !ok {
                        return Ok(ReloadReport {
                            checked: false,
                            ok: false,
                            output: out,
                        });
                    }
                    let req =
                        json!({ "kind": "nginx", "root": state.paths.root.to_string_lossy() });
                    let _ = crate::elevated::run_privileged(&state.app_exe, "service-stop", &req);
                    match crate::elevated::run_privileged(&state.app_exe, "service-start", &req) {
                        Ok(_) => Ok(ReloadReport {
                            checked: true,
                            ok: true,
                            output: out,
                        }),
                        Err(e) => Ok(ReloadReport {
                            checked: true,
                            ok: false,
                            output: format!("{out}\n{}", e.message()),
                        }),
                    }
                } else {
                    Ok(crate::services::nginx::reload(state))
                }
            }
            EngineKind::Apache => {
                let (ok, out) = crate::services::apache::test_config(state);
                if !ok {
                    return Ok(ReloadReport {
                        checked: false,
                        ok: false,
                        output: out,
                    });
                }
                if service_installed {
                    let req =
                        json!({ "kind": "apache", "root": state.paths.root.to_string_lossy() });
                    let _ = crate::elevated::run_privileged(&state.app_exe, "service-stop", &req);
                    match crate::elevated::run_privileged(&state.app_exe, "service-start", &req) {
                        Ok(_) => Ok(ReloadReport {
                            checked: true,
                            ok: true,
                            output: out,
                        }),
                        Err(e) => Ok(ReloadReport {
                            checked: true,
                            ok: false,
                            output: format!("{out}\n{}", e.message()),
                        }),
                    }
                } else {
                    // Apache 非服务模式不支持热重载 = 重启进程
                    match crate::supervisor::restart(state, &ProcId::Engine, app) {
                        Ok(_) => Ok(ReloadReport {
                            checked: true,
                            ok: true,
                            output: format!("{out}\nApache 已重启"),
                        }),
                        Err(e) => Ok(ReloadReport {
                            checked: true,
                            ok: false,
                            output: format!("{out}\n{}", e.message()),
                        }),
                    }
                }
            }
        }
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn service_mode_install(
    app: AppHandle,
    kind: String,
) -> Result<ServiceTaskResult, AppError> {
    blocking(&app, move |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        let engine_kind = EngineKind::parse(&kind);
        if let Some(ek) = engine_kind {
            if state.settings.read().engine == ek && state.is_running(&ProcId::Engine) {
                return Err(AppError::runtime(format!(
                    "请先停止当前 {} 引擎进程，再安装为系统服务（同一引擎只允许一种模式）",
                    ek.label()
                )));
            }
            // 确保按该引擎渲染配置
            crate::services::render_engine(state, ek)?;
        } else {
            let db = match kind.as_str() {
                "mysql" => crate::services::DbEngine::Mysql,
                "mariadb" => crate::services::DbEngine::MariaDb,
                other => return Err(AppError::runtime(format!("未知的服务类型：{other}"))),
            };
            let pid = db.proc_id();
            if state.is_running(&pid) {
                return Err(AppError::runtime(format!(
                    "请先在概览或运行时页停止 {} 进程，再安装为系统服务（同一数据库只允许一种运行模式）",
                    db.label()
                )));
            }
            if !state.is_runtime_installed(db.name()) {
                return Err(AppError::runtime(format!(
                    "{} 未安装，请先在「运行时 → 数据库」安装",
                    db.label()
                )));
            }
            // 写入最新 my.ini（端口等设置），服务启动时按该配置运行
            crate::services::mysql::write_ini_only(state, db)?;
        }
        let req = json!({ "kind": kind, "root": state.paths.root.to_string_lossy() });
        let v = crate::elevated::run_privileged(&state.app_exe, "service-install", &req)?;
        Ok(ServiceTaskResult {
            ok: v["ok"].as_bool().unwrap_or(false),
            message: v["message"].as_str().unwrap_or("").to_string(),
            output: v["output"].as_str().unwrap_or("").to_string(),
        })
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn service_mode_uninstall(
    app: AppHandle,
    kind: String,
) -> Result<ServiceTaskResult, AppError> {
    blocking(&app, move |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Service)?;
        let req = json!({ "kind": kind, "root": state.paths.root.to_string_lossy() });
        let v = crate::elevated::run_privileged(&state.app_exe, "service-uninstall", &req)?;
        Ok(ServiceTaskResult {
            ok: v["ok"].as_bool().unwrap_or(false),
            message: v["message"].as_str().unwrap_or("").to_string(),
            output: v["output"].as_str().unwrap_or("").to_string(),
        })
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn service_mode_status() -> Result<Vec<SystemService>, AppError> {
    Ok(crate::services::system_service::status_all())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn db_create_database(
    app: AppHandle,
    engine: String,
    name: String,
) -> Result<(), AppError> {
    blocking(&app, move |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Database)?;
        let db = match engine.as_str() {
            "mysql" => crate::services::DbEngine::Mysql,
            "mariadb" => crate::services::DbEngine::MariaDb,
            other => return Err(AppError::runtime(format!("未知数据库引擎：{other}"))),
        };
        crate::services::mysql::create_database(state, db, &name)
    })
    .await
}
