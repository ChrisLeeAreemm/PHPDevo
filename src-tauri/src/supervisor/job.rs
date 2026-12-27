//! Win32 Job Object 封装：每个受监督进程树一个 Job（KILL_ON_JOB_CLOSE）。

use windows::core::Result as WinResult;
use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

/// 包裹 HANDLE 以便跨线程持有（HANDLE 本身 !Send/!Sync）。
pub struct JobHandle(HANDLE);
unsafe impl Send for JobHandle {}
unsafe impl Sync for JobHandle {}

impl JobHandle {
    /// 创建带 KILL_ON_JOB_CLOSE 的 Job：最后一个句柄关闭时终止其中全部进程。
    pub fn create_kill_on_close() -> WinResult<Self> {
        unsafe {
            let job = CreateJobObjectW(None, windows::core::PCWSTR::null())?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Err(e) = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) {
                let _ = CloseHandle(job);
                return Err(e);
            }
            Ok(JobHandle(job))
        }
    }

    /// 进程必须在 CREATE_SUSPENDED 状态下、ResumeThread 之前调用。
    pub fn assign(&self, process: HANDLE) -> WinResult<()> {
        unsafe { AssignProcessToJobObject(self.0, process) }
    }

    /// 终止该 Job 内全部进程（含所有子孙进程）。
    pub fn terminate_all(&self, exit_code: u32) -> WinResult<()> {
        unsafe { TerminateJobObject(self.0, exit_code) }
    }

    /// 判断某进程是否在本 Job 内（端口诊断用，能识别 nginx worker / php-cgi 等孙进程）。
    pub fn contains(&self, process: HANDLE) -> bool {
        let mut r = BOOL(0);
        unsafe { IsProcessInJob(process, Some(self.0), &mut r).is_ok() && r.as_bool() }
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        // 关闭即触发 KILL_ON_JOB_CLOSE
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
