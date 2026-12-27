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
    use std::os::windows::process::CommandExt;
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| AppError::io(exe, e))?;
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
    unsafe {
        MoveFileExW(
            PCWSTR(s.as_ptr()),
            PCWSTR(d.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
    }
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
    // ShellExecuteW 返回值 > 32 表示成功
    if h.0 as isize > 32 {
        Ok(())
    } else {
        Err(AppError::runtime(format!("无法打开：{target}")))
    }
}

/// 在文件资源管理器中显示：文件 → 选中该文件；目录 → 打开目录。
pub fn reveal_in_explorer(path: &Path) -> Result<(), AppError> {
    if !path.exists() {
        return Err(AppError::runtime(format!("路径不存在：{}", path.display())));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer.exe");
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        if path.is_dir() {
            cmd.arg(path);
        } else {
            cmd.raw_arg(format!("/select,\"{}\"", path.display()));
        }
        cmd.spawn()
            .map_err(|e| AppError::runtime(format!("无法打开资源管理器：{e}")))?;
        Ok(())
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
fn system32_exe(name: &str) -> std::path::PathBuf {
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
}
