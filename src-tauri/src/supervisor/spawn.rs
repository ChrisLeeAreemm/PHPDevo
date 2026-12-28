//! 受监督进程创建：CreateProcessW(CREATE_SUSPENDED) → AssignJob → ResumeThread。
//! 顺序不可颠倒：若先运行再入 Job，孙进程可能逃逸。

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, TRUE};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_ALWAYS, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, ResumeThread, TerminateProcess, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOW,
};

use super::job::JobHandle;
use crate::error::AppError;

#[derive(Clone, Debug)]
pub struct SpawnSpec {
    /// 绝对路径
    pub exe: PathBuf,
    /// 已按参数边界拆分，不含 exe 本身
    pub args: Vec<OsString>,
    /// 绝对路径
    pub cwd: PathBuf,
    /// 覆盖项（其余继承当前进程环境）
    pub env: Vec<(String, String)>,
    /// 追加写日志文件；None = NUL
    pub stdout: Option<PathBuf>,
    pub stderr: Option<PathBuf>,
    /// php-cgi-spawner 的第一个参数需整体加引号
    pub force_quote_first: bool,
}

pub struct Spawned {
    pub pid: u32,
    pub process: OwnedHandle,
    pub job: JobHandle,
}

/// 使用管道捕获 stdout/stderr 的受监督进程（Composer 用）。
pub struct SpawnedPiped {
    pub pid: u32,
    pub process: OwnedHandle,
    pub job: JobHandle,
    pub stdout: OwnedHandle,
    pub stderr: OwnedHandle,
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// MSVCRT 命令行规则：含空白/引号时加引号；引号前的反斜杠加倍。
pub fn quote_arg(a: &OsStr, force: bool) -> String {
    let s = a.to_string_lossy();
    if !force && !s.is_empty() && !s.contains([' ', '\t', '"']) {
        return s.into_owned();
    }
    let mut out = String::from("\"");
    let mut bs = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => bs += 1,
            '"' => {
                out.push_str(&"\\".repeat(bs * 2 + 1));
                out.push('"');
                bs = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(bs));
                bs = 0;
                out.push(ch);
            }
        }
    }
    out.push_str(&"\\".repeat(bs * 2));
    out.push('"');
    out
}

pub fn build_command_line(spec: &SpawnSpec) -> Vec<u16> {
    let mut parts = vec![quote_arg(spec.exe.as_os_str(), true)];
    for (i, a) in spec.args.iter().enumerate() {
        parts.push(quote_arg(a, spec.force_quote_first && i == 0));
    }
    wide(OsStr::new(&parts.join(" ")))
}

/// 环境块：继承 + 覆盖，按名不区分大小写排序，UTF-16，"K=V\0...\0\0"。
/// 过滤 MSYS/Cygwin 的 `BASH_FUNC_*` 伪变量；超过 Windows 32767 字符上限时优先丢弃体积大的非关键变量。
pub fn build_env_block(overrides: &[(String, String)]) -> Vec<u16> {
    const ENV_BLOCK_LIMIT: usize = 32767 - 2;
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            !k.is_empty()
                && !k.contains('=')
                && !k.contains('\0')
                && !k.starts_with("BASH_FUNC_")
                && k != "BASH_EXECUTION_STRING"
        })
        .collect();
    for (k, v) in overrides {
        env.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
        env.push((k.clone(), v.clone()));
    }
    env.sort_by_key(|a| a.0.to_lowercase());

    let units = |k: &str, v: &str| k.encode_utf16().count() + 1 + v.encode_utf16().count() + 1;
    let essential = |k: &str| {
        let l = k.to_ascii_lowercase();
        matches!(
            l.as_str(),
            "systemroot"
                | "windir"
                | "path"
                | "temp"
                | "tmp"
                | "userprofile"
                | "appdata"
                | "localappdata"
                | "programdata"
                | "programfiles"
                | "programfiles(x86)"
                | "comspec"
                | "pathext"
                | "systemdrive"
                | "homedrive"
                | "homepath"
                | "username"
                | "computername"
                | "os"
        ) || overrides.iter().any(|(ok, _)| ok.eq_ignore_ascii_case(k))
    };
    let mut total: usize = env.iter().map(|(k, v)| units(k, v)).sum();
    if total > ENV_BLOCK_LIMIT {
        let mut candidates: Vec<(usize, usize)> = env
            .iter()
            .enumerate()
            .filter(|(_, (k, _))| !essential(k))
            .map(|(i, (k, v))| (i, units(k, v)))
            .collect();
        candidates.sort_by_key(|c| std::cmp::Reverse(c.1));
        let mut drop_idx = std::collections::HashSet::new();
        for (i, u) in candidates {
            if total <= ENV_BLOCK_LIMIT {
                break;
            }
            drop_idx.insert(i);
            total -= u;
        }
        env = env
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !drop_idx.contains(i))
            .map(|(_, e)| e)
            .collect();
    }

    // Windows 环境块格式："KEY=VALUE\0KEY2=VALUE2\0\0"（每个变量是一个完整字符串）
    let mut block = Vec::with_capacity(total + 1);
    for (k, v) in env {
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

fn inheritable_sa() -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: TRUE,
    }
}

/// 打开可继承的 std 句柄。SECURITY_ATTRIBUTES.bInheritHandle 必须为 TRUE。
fn open_std_handles(spec: &SpawnSpec) -> Result<(HANDLE, HANDLE, HANDLE), AppError> {
    let sa = inheritable_sa();
    let open = |p: &Path, access: u32, disposition| -> Result<HANDLE, AppError> {
        let w = wide(p.as_os_str());
        unsafe {
            CreateFileW(
                PCWSTR(w.as_ptr()),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&sa),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| AppError::win32("CreateFileW", e.code().0 as u32))
        }
    };
    if let Some(p) = spec.stdout.as_deref() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if let Some(p) = spec.stderr.as_deref() {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let nul = Path::new(r"NUL");
    let h_in = open(nul, GENERIC_READ.0, OPEN_EXISTING)?;
    let h_out = match open(
        spec.stdout.as_deref().unwrap_or(nul),
        FILE_APPEND_DATA.0,
        OPEN_ALWAYS,
    ) {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                let _ = CloseHandle(h_in);
            }
            return Err(e);
        }
    };
    let h_err = match open(
        spec.stderr.as_deref().unwrap_or(nul),
        FILE_APPEND_DATA.0,
        OPEN_ALWAYS,
    ) {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                let _ = CloseHandle(h_in);
                let _ = CloseHandle(h_out);
            }
            return Err(e);
        }
    };
    Ok((h_in, h_out, h_err))
}

fn create_suspended(
    spec: &SpawnSpec,
    h_in: HANDLE,
    h_out: HANDLE,
    h_err: HANDLE,
) -> Result<(PROCESS_INFORMATION, JobHandle), AppError> {
    let exe_w = wide(spec.exe.as_os_str());
    let cwd_w = wide(spec.cwd.as_os_str());
    let mut cmd = build_command_line(spec); // CreateProcessW 可能原地改写 → 必须可变
    let env = build_env_block(&spec.env);

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: h_in,
        hStdOutput: h_out,
        hStdError: h_err,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let flags =
        CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;

    unsafe {
        CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            flags,
            Some(env.as_ptr() as *const _),
            PCWSTR(cwd_w.as_ptr()),
            &si,
            &mut pi,
        )
        .map_err(|e| AppError::win32("CreateProcessW", e.code().0 as u32))?;

        // 关键顺序：入 Job 失败则绝不 Resume，直接终止并报错
        let job = match JobHandle::create_kill_on_close() {
            Ok(j) => j,
            Err(e) => {
                let _ = TerminateProcess(pi.hProcess, 1);
                let _ = CloseHandle(pi.hProcess);
                let _ = CloseHandle(pi.hThread);
                return Err(AppError::win32("CreateJobObjectW", e.code().0 as u32));
            }
        };
        if let Err(e) = job.assign(pi.hProcess) {
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
            return Err(AppError::win32(
                "AssignProcessToJobObject",
                e.code().0 as u32,
            ));
        }
        ResumeThread(pi.hThread);
        let _ = CloseHandle(pi.hThread);
        Ok((pi, job))
    }
}

pub fn spawn_supervised(spec: &SpawnSpec) -> Result<Spawned, AppError> {
    if !spec.exe.is_absolute() || !spec.cwd.is_absolute() {
        return Err(AppError::runtime(format!(
            "受监督进程必须使用绝对路径：exe={} cwd={}",
            spec.exe.display(),
            spec.cwd.display()
        )));
    }
    let (h_in, h_out, h_err) = open_std_handles(spec)?;
    let (pi, job) = match create_suspended(spec, h_in, h_out, h_err) {
        Ok(v) => v,
        Err(e) => {
            unsafe {
                let _ = CloseHandle(h_in);
                let _ = CloseHandle(h_out);
                let _ = CloseHandle(h_err);
            }
            return Err(e);
        }
    };
    unsafe {
        let _ = CloseHandle(h_in);
        let _ = CloseHandle(h_out);
        let _ = CloseHandle(h_err);
    }
    Ok(Spawned {
        pid: pi.dwProcessId,
        process: unsafe { OwnedHandle::from_raw_handle(pi.hProcess.0) },
        job,
    })
}

/// 启动受监督进程并通过匿名管道捕获 stdout/stderr（Composer 实时输出）。
pub fn spawn_piped(spec: &SpawnSpec) -> Result<SpawnedPiped, AppError> {
    if !spec.exe.is_absolute() || !spec.cwd.is_absolute() {
        return Err(AppError::runtime("受监督进程必须使用绝对路径"));
    }
    let sa = inheritable_sa();
    let mut out_r = HANDLE::default();
    let mut out_w = HANDLE::default();
    let mut err_r = HANDLE::default();
    let mut err_w = HANDLE::default();
    let h_in: HANDLE;
    let close_all = |handles: &[HANDLE]| {
        for h in handles {
            if !h.0.is_null() {
                unsafe {
                    let _ = CloseHandle(*h);
                }
            }
        }
    };
    unsafe {
        if let Err(e) = CreatePipe(&mut out_r, &mut out_w, Some(&sa), 0) {
            return Err(AppError::win32("CreatePipe", e.code().0 as u32));
        }
        if let Err(e) = CreatePipe(&mut err_r, &mut err_w, Some(&sa), 0) {
            close_all(&[out_r, out_w]);
            return Err(AppError::win32("CreatePipe", e.code().0 as u32));
        }
        let w = wide(Path::new(r"NUL").as_os_str());
        match CreateFileW(
            PCWSTR(w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(&sa),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            Ok(h) => h_in = h,
            Err(e) => {
                close_all(&[out_r, out_w, err_r, err_w]);
                return Err(AppError::win32("CreateFileW", e.code().0 as u32));
            }
        }
    }
    let res = create_suspended(spec, h_in, out_w, err_w);
    unsafe {
        // 父进程关闭输入句柄与管道写端，读端才能在子进程退出后看到 EOF
        let _ = CloseHandle(h_in);
        let _ = CloseHandle(out_w);
        let _ = CloseHandle(err_w);
    }
    match res {
        Ok((pi, job)) => Ok(SpawnedPiped {
            pid: pi.dwProcessId,
            process: unsafe { OwnedHandle::from_raw_handle(pi.hProcess.0) },
            job,
            stdout: unsafe { OwnedHandle::from_raw_handle(out_r.0) },
            stderr: unsafe { OwnedHandle::from_raw_handle(err_r.0) },
        }),
        Err(e) => {
            close_all(&[out_r, err_r]);
            Err(e)
        }
    }
}

pub fn is_running(process: &OwnedHandle) -> bool {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;
    unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), 0) != WAIT_OBJECT_0 }
}

/// 进程退出码（仅在进程已退出时有意义）。
pub fn exit_code_of(process: &OwnedHandle) -> Option<u32> {
    use windows::Win32::System::Threading::GetExitCodeProcess;
    let mut code = 0u32;
    let ok = unsafe { GetExitCodeProcess(HANDLE(process.as_raw_handle()), &mut code) }.is_ok();
    if ok {
        Some(code)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sleep_spec(secs: u32) -> SpawnSpec {
        SpawnSpec {
            exe: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            args: vec![
                OsString::from("-NoProfile"),
                OsString::from("-Command"),
                OsString::from(format!("Start-Sleep {secs}")),
            ],
            cwd: std::env::temp_dir(),
            env: vec![],
            stdout: None,
            stderr: None,
            force_quote_first: false,
        }
    }

    #[test]
    fn env_block_within_limit_and_valid() {
        let b = build_env_block(&[("PHP_FCGI_MAX_REQUESTS".to_string(), "1000".to_string())]);
        let text = String::from_utf16_lossy(&b);
        let entries: Vec<&str> = text.split('\0').filter(|x| !x.is_empty()).collect();
        println!("env block units={} entries={}", b.len(), entries.len());
        for e in &entries {
            if e.len() > 500 {
                println!("BIG: {}...", &e[..80]);
            }
        }
        assert!(b.len() <= 32767, "block too large: {}", b.len());
        assert!(entries.contains(&"PHP_FCGI_MAX_REQUESTS=1000"));
        // 实际用该环境块创建进程
        let spec = sleep_spec(30);
        match spawn_supervised(&spec) {
            Ok(sp) => {
                let _ = sp.job.terminate_all(0);
            }
            Err(e) => panic!("spawn with real env failed: {e:?}"),
        }
    }

    #[test]
    fn quote_arg_rules() {
        assert_eq!(quote_arg(OsStr::new("abc"), false), "abc");
        assert_eq!(quote_arg(OsStr::new("a b"), false), "\"a b\"");
        assert_eq!(quote_arg(OsStr::new(r#"a"b"#), false), r#""a\"b""#);
        assert_eq!(quote_arg(OsStr::new(r"C:\x y\"), true), r#""C:\x y\\""#);
        assert_eq!(quote_arg(OsStr::new("abc"), true), "\"abc\"");
    }

    #[test]
    fn spawn_sleep_then_terminate() {
        let sp = spawn_supervised(&sleep_spec(600)).expect("spawn powershell");
        assert!(sp.pid > 0);
        assert!(is_running(&sp.process));
        sp.job.terminate_all(0).expect("terminate job");
        // 等待进程对象 signaled
        let mut exited = false;
        for _ in 0..50 {
            if !is_running(&sp.process) {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(exited, "process should be terminated by job");
    }

    #[test]
    fn job_terminate_kills_child_tree() {
        // 启动 powershell 后再派生一个子进程，Job 终止后子进程也应消失。
        // 子进程用 ping.exe（启动快），避免 CI 冷启动嵌套 PowerShell 超过等待窗口导致偶发失败。
        let spec = SpawnSpec {
            exe: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            args: vec![
                OsString::from("-NoProfile"),
                OsString::from("-Command"),
                OsString::from("$p = Start-Process -FilePath ping.exe -ArgumentList '-n','600','127.0.0.1' -PassThru -WindowStyle Hidden; Write-Output $p.Id; Start-Sleep 600"),
            ],
            cwd: std::env::temp_dir(),
            env: vec![],
            stdout: Some(std::env::temp_dir().join("phpdevo-test-job.stdout.log")),
            stderr: None,
            force_quote_first: false,
        };
        let _ = std::fs::remove_file(std::env::temp_dir().join("phpdevo-test-job.stdout.log"));
        let sp = spawn_supervised(&spec).expect("spawn");
        // 等子进程 pid 输出（最多 15 秒，CI 冷启动 PowerShell 较慢）
        let mut child_pid = 0u32;
        for _ in 0..150 {
            if let Ok(text) =
                std::fs::read_to_string(std::env::temp_dir().join("phpdevo-test-job.stdout.log"))
            {
                if let Some(first) = text.lines().next() {
                    if let Ok(p) = first.trim().parse::<u32>() {
                        child_pid = p;
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(child_pid > 0, "child pid not captured");
        sp.job.terminate_all(0).expect("terminate");
        std::thread::sleep(Duration::from_millis(600));
        // OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, .., pid) 应失败（ERROR_INVALID_PARAMETER）
        let res = unsafe {
            windows::Win32::System::Threading::OpenProcess(
                windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                child_pid,
            )
        };
        if let Ok(h) = res {
            unsafe {
                let _ = CloseHandle(h);
            }
            panic!("child process {child_pid} still alive after job termination");
        }
    }
}
