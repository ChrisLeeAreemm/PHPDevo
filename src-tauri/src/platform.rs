//! 平台工具：OS 版本、VC++ 运行库检测、是否提权、WSL2 探测、短命令执行、Shell 打开。

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use crate::error::AppError;

/// CREATE_NO_WINDOW：短命令不弹控制台窗口。
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn windows_build() -> u32 {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
    else {
        return 0;
    };
    let s: String = key.get_value("CurrentBuildNumber").unwrap_or_default();
    s.trim().parse::<u32>().unwrap_or(0)
}

pub fn vcredist_installed() -> Option<String> {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64")
        .ok()?;
    let installed: u32 = key.get_value("Installed").unwrap_or(0);
    if installed != 1 {
        return None;
    }
    let version: String = key.get_value("Version").unwrap_or_default();
    if version.is_empty() {
        Some("unknown".to_string())
    } else {
        Some(version)
    }
}

pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

pub fn wsl2_available() -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    Path::new(&root).join("System32").join("wsl.exe").is_file()
}

/// 短命令执行（nginx -t / -s、mysqladmin、redis-cli、ipconfig 等会自行退出的命令）。
pub fn run_short_os(exe: &Path, args: &[OsString]) -> std::io::Result<Output> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    cmd.output()
}

pub fn run_short(exe: &Path, args: &[&str]) -> std::io::Result<Output> {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    run_short_os(exe, &os_args)
}

/// 以文件名（PATH 中的系统工具，如 ipconfig / sc）执行短命令。
pub fn run_short_name(name: &str, args: &[&str]) -> std::io::Result<Output> {
    run_short(Path::new(name), args)
}

/// 带超时的短命令执行；超时则终止进程并返回错误。
pub fn run_capture(exe: &Path, args: &[OsString], timeout: Duration) -> Result<Output, AppError> {
    run_capture_with_env(exe, args, &[], timeout)
}

/// 带显式环境变量覆盖的进程捕获（如 MySQL 客户端用 `MYSQL_PWD` 传密码，避免出现在命令行参数中）。
pub fn run_capture_with_env(
    exe: &Path,
    args: &[OsString],
    envs: &[(String, String)],
    timeout: Duration,
) -> Result<Output, AppError> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| AppError::io(exe, e))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(AppError::runtime(format!(
                        "命令执行超时：{}",
                        exe.display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(AppError::io(exe, e)),
        }
    }
    child.wait_with_output().map_err(|e| AppError::io(exe, e))
}

/// 合并 stdout + stderr 为可读文本。
pub fn output_text(out: &Output) -> String {
    let mut s = String::new();
    if !out.stdout.is_empty() {
        s.push_str(&String::from_utf8_lossy(&out.stdout));
    }
    if !out.stderr.is_empty() {
        if !s.is_empty() && !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    s.trim().to_string()
}

pub fn move_file_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let w = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let s = w(src);
    let d = w(dst);
    // MoveFileExW 返回 HRESULT_FROM_WIN32(code)，统一归一化为 Win32 错误码（5 / 32 …）
    unsafe {
        MoveFileExW(
            PCWSTR(s.as_ptr()),
            PCWSTR(d.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| {
        let raw = e.code().0 as u32;
        let code = if raw & 0xFFFF_0000 == 0x8007_0000 {
            raw & 0xFFFF
        } else {
            raw
        };
        std::io::Error::from_raw_os_error(code as i32)
    })
}

/// 用系统默认程序打开文件/目录/URL（ShellExecuteW "open"）。
pub fn shell_open(target: &str) -> Result<(), AppError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let h = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW 返回值 > 32 表示成功，否则为错误码（如 5 = SE_ERR_ACCESSDENIED）
    let code = h.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(AppError::runtime(format!(
            "无法打开：{target}（ShellExecute 错误码 {code}）"
        )))
    }
}

/// 资源管理器可执行文件绝对路径（SystemRoot\explorer.exe，避免依赖 PATH 解析）。
fn explorer_exe() -> std::path::PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let p = Path::new(&root).join("explorer.exe");
    if p.is_file() {
        p
    } else {
        Path::new("C:\\Windows\\explorer.exe").to_path_buf()
    }
}

/// 给 explorer 参数加引号：路径以反斜杠结尾会转义闭合引号，先去掉多余尾反斜杠；
/// 盘符根目录（C:\）本身不含空格，不加引号。
fn quote_explorer_path(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    let trimmed = raw.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        return format!("{trimmed}\\");
    }
    let clean = if trimmed.is_empty() {
        raw.as_str()
    } else {
        trimmed
    };
    format!("\"{clean}\"")
}

/// explorer 参数：文件 → `/select,"路径"`；目录 → `"路径"`。
fn explorer_args(path: &Path, select: bool) -> String {
    if select {
        format!("/select,{}", quote_explorer_path(path))
    } else {
        quote_explorer_path(path)
    }
}

/// 传给 CreateProcess 的完整命令行（程序名 + 参数）。
fn build_explorer_cmdline(exe: &Path, path: &Path, select: bool) -> String {
    format!(
        "{} {}",
        quote_explorer_path(exe),
        explorer_args(path, select)
    )
}

/// 以当前登录用户（shell / explorer.exe 所在进程）的令牌启动 explorer：
/// 提权进程直接 CreateProcess explorer.exe 在部分 Windows 10 环境 / 不同账户提权场景会返回
/// ERROR_ACCESS_DENIED(5)，复用 shell 的中等完整性令牌可让窗口归属已登录用户并避免被拒。
fn spawn_explorer_as_shell_user(path: &Path, select: bool) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ALL_ACCESS, TOKEN_DUPLICATE,
        TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithTokenW, OpenProcess, OpenProcessToken, CREATE_NO_WINDOW,
        LOGON_WITH_PROFILE, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    unsafe {
        let shell = GetShellWindow();
        if shell.0.is_null() {
            return Err("未找到资源管理器外壳窗口".to_string());
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        if pid == 0 {
            return Err("无法获取资源管理器进程号".to_string());
        }
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|e| format!("无法打开资源管理器进程：{e}"))?;
        let mut token = windows::Win32::Foundation::HANDLE::default();
        let tok_res = OpenProcessToken(proc, TOKEN_DUPLICATE | TOKEN_QUERY, &mut token);
        let _ = CloseHandle(proc);
        tok_res.map_err(|e| format!("无法读取资源管理器令牌：{e}"))?;

        let mut dup = windows::Win32::Foundation::HANDLE::default();
        let dup_res = DuplicateTokenEx(
            token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup,
        );
        let _ = CloseHandle(token);
        dup_res.map_err(|e| format!("无法复制资源管理器令牌：{e}"))?;

        let exe = explorer_exe();
        let exe_w: Vec<u16> = exe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut cmd_w: Vec<u16> = build_explorer_cmdline(&exe, path, select)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let res = CreateProcessWithTokenW(
            dup,
            LOGON_WITH_PROFILE,
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(dup);
        match res {
            Ok(()) => {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
                Ok(())
            }
            Err(e) => Err(format!("以登录用户令牌启动资源管理器失败：{e}")),
        }
    }
}

/// 通过 ShellExecuteW 让外壳启动 explorer.exe。
fn shell_execute_explorer(path: &Path, select: bool) -> Result<(), String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let exe = explorer_exe();
    let exe_w: Vec<u16> = exe
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let params = explorer_args(path, select);
    let par_w: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();
    let h = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(par_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = h.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecute 启动 explorer 失败（错误码 {code}）"))
    }
}

/// 直接 CreateProcess 启动 explorer.exe（绝对路径）。
fn spawn_explorer_direct(path: &Path, select: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(explorer_exe());
    cmd.creation_flags(CREATE_NO_WINDOW);
    if select {
        cmd.raw_arg(explorer_args(path, true));
    } else {
        cmd.arg(path);
    }
    cmd.spawn().map(|_| ()).map_err(|e| format!("{e}"))
}

/// 打开目录（分层回退，供「打开目录」按钮使用）。
pub fn open_directory(path: &Path) -> Result<(), AppError> {
    if !path.is_dir() {
        return Err(AppError::runtime(format!("目录不存在：{}", path.display())));
    }
    let mut errs: Vec<String> = Vec::new();
    match shell_open(&path.to_string_lossy()) {
        Ok(()) => return Ok(()),
        Err(e) => errs.push(e.message()),
    }
    match spawn_explorer_as_shell_user(path, false) {
        Ok(()) => return Ok(()),
        Err(e) => errs.push(e),
    }
    match shell_execute_explorer(path, false) {
        Ok(()) => return Ok(()),
        Err(e) => errs.push(e),
    }
    match spawn_explorer_direct(path, false) {
        Ok(()) => return Ok(()),
        Err(e) => errs.push(e),
    }
    Err(AppError::runtime(format!(
        "无法打开目录：{}（{}）",
        path.display(),
        errs.join("；")
    )))
}

/// 在文件资源管理器中显示：文件 → 选中该文件；目录 → 打开目录。
/// 分层回退：外壳 API（SHOpenFolderAndSelectItems）→ shell 令牌启动 explorer → ShellExecuteW → 直接 spawn。
pub fn reveal_in_explorer(path: &Path) -> Result<(), AppError> {
    if !path.exists() {
        return Err(AppError::runtime(format!("路径不存在：{}", path.display())));
    }
    #[cfg(windows)]
    {
        if path.is_dir() {
            return open_directory(path);
        }
        let mut errs: Vec<String> = Vec::new();
        // 1) 外壳 API：交给已运行的资源管理器定位并选中文件（不直接 spawn explorer.exe）
        match tauri_plugin_opener::reveal_item_in_dir(path) {
            Ok(()) => return Ok(()),
            Err(e) => errs.push(format!("外壳定位失败：{e}")),
        }
        // 2) 以 shell 用户令牌启动 explorer /select
        match spawn_explorer_as_shell_user(path, true) {
            Ok(()) => return Ok(()),
            Err(e) => errs.push(e),
        }
        // 3) ShellExecuteW 启动 explorer /select
        match shell_execute_explorer(path, true) {
            Ok(()) => return Ok(()),
            Err(e) => errs.push(e),
        }
        // 4) 直接 CreateProcess explorer.exe /select
        match spawn_explorer_direct(path, true) {
            Ok(()) => return Ok(()),
            Err(e) => errs.push(format!("直接启动资源管理器失败：{e}")),
        }
        Err(AppError::runtime(format!(
            "无法打开资源管理器：{}（{}）",
            path.display(),
            errs.join("；")
        )))
    }
    #[cfg(not(windows))]
    {
        crate::platform::shell_open(&path.to_string_lossy())
    }
}

/// 原生错误弹窗（数据根目录非法等启动前致命错误用）。
pub fn show_error_box(title: &str, text: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
    };
    let wt: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let wx: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wx.as_ptr()),
            PCWSTR(wt.as_ptr()),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

/// 系统目录下的系统工具完整路径（不依赖 PATH）。
pub(crate) fn system32_exe(name: &str) -> std::path::PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    Path::new(&root).join("System32").join(name)
}

/// 应用开机自动启动使用的任务计划名称。
pub const AUTOSTART_TASK_NAME: &str = "PHPDevo";

/// 构造 `schtasks /Create` 参数（纯函数，便于测试）。
pub fn autostart_create_args(exe: &Path) -> Vec<String> {
    vec![
        "/Create".to_string(),
        "/TN".to_string(),
        AUTOSTART_TASK_NAME.to_string(),
        "/TR".to_string(),
        format!("\"{}\" --minimized", exe.display()),
        "/SC".to_string(),
        "ONLOGON".to_string(),
        "/RL".to_string(),
        "HIGHEST".to_string(),
        "/F".to_string(),
    ]
}

/// 是否已创建开机自启任务。
pub fn autostart_enabled() -> bool {
    run_short(
        &system32_exe("schtasks.exe"),
        &["/Query", "/TN", AUTOSTART_TASK_NAME],
    )
    .map(|o| o.status.success())
    .unwrap_or(false)
}

/// 创建或删除开机自启任务（登录时以最高权限启动并最小化到托盘，不触发 UAC）。
pub fn autostart_set(enabled: bool, exe: &Path) -> Result<(), AppError> {
    let tool = system32_exe("schtasks.exe");
    if enabled {
        let args = autostart_create_args(exe);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_short(&tool, &arg_refs)
            .map_err(|e| AppError::runtime(format!("无法设置开机自启：{e}")))?;
        if !out.status.success() || !autostart_enabled() {
            return Err(AppError::runtime(format!(
                "设置开机自启失败（退出码 {}），请确认程序以管理员身份运行",
                out.status.code().unwrap_or(-1)
            )));
        }
        return Ok(());
    }
    let _ = run_short(&tool, &["/Delete", "/TN", AUTOSTART_TASK_NAME, "/F"]);
    if autostart_enabled() {
        return Err(AppError::runtime(
            "关闭开机自启失败，请确认程序以管理员身份运行",
        ));
    }
    Ok(())
}

fn certutil_exe() -> std::path::PathBuf {
    system32_exe("certutil.exe")
}

/// 证书是否在当前用户的受信任根存储中（本机存储或当前用户存储均可）。
pub fn cert_in_root_store(thumbprint: &str) -> bool {
    let t = thumbprint.trim().to_uppercase();
    if t.is_empty() {
        return false;
    }
    let tool = certutil_exe();
    for user in [false, true] {
        let mut args: Vec<&str> = Vec::new();
        if user {
            args.push("-user");
        }
        args.extend_from_slice(&["-store", "Root", &t]);
        if let Ok(out) = run_short(&tool, &args) {
            let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
            if text.contains(&t.to_lowercase()) {
                return true;
            }
        }
    }
    false
}

/// 将 DER 证书加入受信任根存储：已提权写本机存储（所有用户生效），否则写当前用户存储。
pub fn add_cert_to_root_store(cert_der: &Path, thumbprint: &str) -> Result<(), AppError> {
    let tool = certutil_exe();
    let cert = cert_der.to_string_lossy().to_string();
    let out = if is_elevated() {
        run_short(&tool, &["-addstore", "-f", "Root", &cert])
    } else {
        run_short(&tool, &["-user", "-addstore", "-f", "Root", &cert])
    }
    .map_err(|e| AppError::runtime(format!("无法安装根证书：{e}")))?;
    if !out.status.success() && !cert_in_root_store(thumbprint) {
        return Err(AppError::runtime(format!(
            "安装根证书失败（退出码 {}）",
            out.status.code().unwrap_or(-1)
        )));
    }
    Ok(())
}

/// 从受信任根存储移除证书（本机存储与当前用户存储都尝试移除）。
pub fn remove_cert_from_root_store(thumbprint: &str) -> Result<(), AppError> {
    let tool = certutil_exe();
    let t = thumbprint.trim().to_uppercase();
    let _ = run_short(&tool, &["-delstore", "Root", &t]);
    let _ = run_short(&tool, &["-user", "-delstore", "Root", &t]);
    if cert_in_root_store(&t) {
        return Err(AppError::runtime(
            "取消信任失败，请确认程序以管理员身份运行",
        ));
    }
    Ok(())
}

/// 提权任务：安装 VC++ 运行库（路径必须位于 <ROOT> 内）。
pub fn install_vcredist(req: &serde_json::Value) -> Result<serde_json::Value, AppError> {
    let exe = Path::new(
        req["exe"]
            .as_str()
            .ok_or_else(|| AppError::runtime("missing exe"))?,
    );
    let root = Path::new(
        req["root"]
            .as_str()
            .ok_or_else(|| AppError::runtime("missing root"))?,
    );
    let root_c = dunce::canonicalize(root).map_err(|e| AppError::io(root, e))?;
    let exe_c = dunce::canonicalize(exe).map_err(|e| AppError::io(exe, e))?;
    if !exe_c.starts_with(&root_c) {
        return Err(AppError::runtime("vcredist exe rejected"));
    }
    let out = run_capture(
        &exe_c,
        &[
            OsString::from("/install"),
            OsString::from("/quiet"),
            OsString::from("/norestart"),
        ],
        Duration::from_secs(600),
    )?;
    let code = out.status.code().unwrap_or(-1);
    // 0 = 成功，3010 = 成功需重启，1638 = 已安装更高版本
    let ok = code == 0 || code == 3010 || code == 1638;
    Ok(serde_json::json!({ "ok": ok, "code": code }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_short_captures_output() {
        let out = run_short_name("cmd", &["/C", "echo", "hello"]).expect("run cmd");
        let text = output_text(&out);
        assert!(text.contains("hello"), "output: {text}");
    }

    #[test]
    fn os_info_readable() {
        let b = windows_build();
        assert!(b > 0, "windows build should be readable from registry");
        let _ = vcredist_installed();
        let _ = is_elevated();
        let _ = wsl2_available();
    }

    #[test]
    fn autostart_task_arguments_use_logon_highest_privileges() {
        let args = autostart_create_args(Path::new("D:/PHPDevo/phpdevo.exe"));
        assert_eq!(args[0], "/Create");
        let tr = args.iter().position(|a| a == "/TR").expect("/TR");
        assert!(args[tr + 1].starts_with('"'));
        assert!(args[tr + 1].ends_with("\" --minimized"));
        assert!(args[tr + 1].contains("phpdevo.exe"));
        let sc = args.iter().position(|a| a == "/SC").expect("/SC");
        assert_eq!(args[sc + 1], "ONLOGON");
        let rl = args.iter().position(|a| a == "/RL").expect("/RL");
        assert_eq!(args[rl + 1], "HIGHEST");
        assert!(args.contains(&"/F".to_string()));
        assert!(args.contains(&AUTOSTART_TASK_NAME.to_string()));
    }

    #[test]
    fn explorer_quoting_handles_spaces_and_trailing_backslash() {
        let file = Path::new(r"D:\my sites\a b.txt");
        assert_eq!(
            explorer_args(file, true),
            r#"/select,"D:\my sites\a b.txt""#
        );
        let dir = Path::new(r"D:\my sites\");
        assert_eq!(explorer_args(dir, false), r#""D:\my sites""#);
        // 盘符根目录不加引号，避免末尾反斜杠转义闭合引号
        assert_eq!(explorer_args(Path::new(r"C:\"), false), r"C:\");
        assert_eq!(explorer_args(Path::new(r"C:\"), true), r"/select,C:\");
    }

    #[test]
    fn explorer_cmdline_includes_program_path() {
        let exe = Path::new(r"C:\Windows\explorer.exe");
        assert_eq!(
            build_explorer_cmdline(exe, Path::new(r"D:\data\www\a.txt"), true),
            r#""C:\Windows\explorer.exe" /select,"D:\data\www\a.txt""#
        );
        assert_eq!(
            build_explorer_cmdline(exe, Path::new(r"D:\data\www"), false),
            r#""C:\Windows\explorer.exe" "D:\data\www""#
        );
    }
}
