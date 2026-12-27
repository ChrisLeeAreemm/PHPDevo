//! 进程退出监控线程：WaitForSingleObject → 读取退出码 → 清理 Job 残留 → 移除登记 → 发出事件。

use std::os::windows::io::OwnedHandle;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tauri::{AppHandle, Emitter, Manager};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};

use crate::models::ServiceStatus;
use crate::services::StopStrategy;
use crate::state::AppState;
use crate::supervisor::job::JobHandle;
use crate::supervisor::ProcId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcState {
    Starting,
    Running,
    Stopping,
    Exited(u32),
}

/// 运行中/最近退出的受监督进程登记项。`job` 为 `Arc<JobHandle>`：存活期间绝不 drop。
pub struct ProcEntry {
    pub id: ProcId,
    pub pid: u32,
    pub process: OwnedHandle,
    pub job: Arc<JobHandle>,
    pub started_at: SystemTime,
    pub spec_display: String,
    pub state: ProcState,
    pub stop: StopStrategy,
    pub stop_timeout: Duration,
}

impl ProcEntry {
    pub fn state_str(&self) -> &'static str {
        match self.state {
            ProcState::Starting => "starting",
            ProcState::Running => "running",
            ProcState::Stopping => "stopping",
            ProcState::Exited(_) => "exited",
        }
    }
}

pub fn format_system_time(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 启动退出监控线程。
pub fn spawn_monitor(
    app: AppHandle,
    id: ProcId,
    process: OwnedHandle,
    job: Arc<JobHandle>,
    pid: u32,
) {
    std::thread::Builder::new()
        .name(format!("phpdevo-monitor-{pid}"))
        .spawn(move || {
            let h = HANDLE(process.as_raw_handle());
            unsafe {
                WaitForSingleObject(h, INFINITE);
            }
            let mut code = 0u32;
            unsafe {
                let _ = GetExitCodeProcess(h, &mut code);
            }
            // 清理可能残留的孙进程（php-cgi-spawner 的 php-cgi、nginx worker 等）
            let _ = job.terminate_all(0);

            let state = app.state::<AppState>();
            // 仅当登记仍是本进程时处理；若 entry 处于 Stopping，说明是主动停止（不是意外退出）
            let outcome = {
                let mut procs = state.procs.lock();
                match procs.get(&id) {
                    Some(e) if e.pid == pid => {
                        let intentional = matches!(e.state, ProcState::Stopping);
                        procs.remove(&id);
                        Some(intentional)
                    }
                    _ => None,
                }
            };
            if let Some(intentional) = outcome {
                crate::state::update_recovery(&state);
                let log_id = crate::supervisor::proc_log_id(&id);
                let label = crate::supervisor::proc_label(&id, &state);
                let _ = app.emit(
                    "service://status",
                    ServiceStatus {
                        id,
                        state: if intentional {
                            "stopped".to_string()
                        } else {
                            "exited".to_string()
                        },
                        pid: if intentional { None } else { Some(pid) },
                        exit_code: if intentional { None } else { Some(code) },
                        started_at: None,
                        log_id,
                        label,
                    },
                );
            }
        })
        .ok();
}

use std::os::windows::io::AsRawHandle;
