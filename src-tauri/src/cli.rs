//! 命令行 PHP：按所选版本生成 `bin/php.cmd` / `php.bat` / `php` 转发脚本，
//! 并支持把 `bin` 目录加入（或移出）当前用户 PATH（用户显式操作才修改，不动系统 PATH）。

use std::path::Path;
use std::process::Command;

use winreg::enums::{RegType, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

use crate::error::AppError;
use crate::models::CliPhpStatus;
use crate::state::AppState;

#[link(name = "user32")]
extern "system" {
    fn SendMessageTimeoutW(
        hwnd: *mut core::ffi::c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
        flags: u32,
        timeout: u32,
        result: *mut usize,
    ) -> isize;
}

pub fn effective_version(selected: &str, installed: &[String]) -> Option<String> {
    if !selected.is_empty() && installed.iter().any(|v| v == selected) {
        return Some(selected.to_string());
    }
    installed.last().cloned()
}

fn write_file_if_changed(path: &Path, content: &str) -> Result<(), AppError> {
    if let Ok(old) = std::fs::read_to_string(path) {
        if old == content {
            return Ok(());
        }
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| AppError::io(p, e))?;
    }
    std::fs::write(path, content).map_err(|e| AppError::io(path, e))
}

/// 生成命令行转发脚本：始终指向当前选中的 PHP 版本（未安装 PHP 时移除脚本）。
pub fn write_shims(state: &AppState) -> Result<Option<String>, AppError> {
    let settings = state.settings.read().clone();
    let installed = state.installed_php_versions();
    let eff = effective_version(&settings.cli_php_version, &installed);
    let bin = state.paths.bin_dir();
    let shim_cmd = bin.join("php.cmd");
    let shim_bat = bin.join("php.bat");
    let shim_sh = bin.join("php");
    match eff.clone() {
        Some(v) if state.paths.php_exe(&v).is_file() => {
            let exe = state.paths.php_exe(&v);
            write_file_if_changed(
                &shim_cmd,
                &format!("@echo off\r\n\"{}\" %*\r\n", exe.display()),
            )?;
            write_file_if_changed(
                &shim_bat,
                &format!("@echo off\r\n\"{}\" %*\r\n", exe.display()),
            )?;
            let exe_unix = exe.to_string_lossy().replace('\\', "/");
            write_file_if_changed(
                &shim_sh,
                &format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", exe_unix),
            )?;
        }
        _ => {
            for p in [&shim_cmd, &shim_bat, &shim_sh] {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    // 已开启全局命令时确保 bin 位于 PATH 最前（旧版本曾追加到末尾，会被系统里已有的旧 PHP 抢先命中）
    let bin = state.paths.bin_dir();
    if path_enabled(&bin) {
        let target = normalize_entry(&bin.to_string_lossy());
        let first = read_user_path();
        let first_is_bin = first.split(';').next().map(normalize_entry) == Some(target);
        if !first_is_bin {
            let _ = set_user_path_enabled(&bin, true);
        }
    }
    Ok(eff)
}

fn normalize_entry(s: &str) -> String {
    s.trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

pub fn path_contains_entry(current: &str, bin: &Path) -> bool {
    let target = normalize_entry(&bin.to_string_lossy());
    current.split(';').any(|e| normalize_entry(e) == target)
}

pub fn add_path_entry(current: &str, bin: &Path) -> String {
    let entry = bin.to_string_lossy().to_string();
    let target = normalize_entry(&entry);
    let rest: Vec<&str> = current
        .split(';')
        .filter(|e| !e.trim().is_empty() && normalize_entry(e) != target)
        .collect();
    if rest.is_empty() {
        entry
    } else {
        // 放到最前面：否则用户环境里原有的旧 php.exe 会先被命中
        format!("{entry};{}", rest.join(";"))
    }
}

pub fn remove_path_entry(current: &str, bin: &Path) -> String {
    let target = normalize_entry(&bin.to_string_lossy());
    current
        .split(';')
        .filter(|e| !e.trim().is_empty() && normalize_entry(e) != target)
        .collect::<Vec<_>>()
        .join(";")
}

fn decode_reg_string(rv: &winreg::RegValue) -> String {
    let mut u16s: Vec<u16> = rv
        .bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    while u16s.last() == Some(&0) {
        u16s.pop();
    }
    String::from_utf16_lossy(&u16s)
}

fn encode_reg_string(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(|u| u.to_le_bytes())
        .collect()
}

fn read_user_path_raw() -> Result<Option<winreg::RegValue>, AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let env = hkcu
        .open_subkey_with_flags("Environment", KEY_READ)
        .map_err(|e| AppError::runtime(format!("读取用户环境变量失败：{e}")))?;
    Ok(env.get_raw_value("Path").ok())
}

pub fn read_user_path() -> String {
    read_user_path_raw()
        .ok()
        .flatten()
        .map(|rv| decode_reg_string(&rv))
        .unwrap_or_default()
}

fn broadcast_env_change() {
    let wide: Vec<u16> = "Environment\0".encode_utf16().collect();
    let mut result: usize = 0;
    unsafe {
        // HWND_BROADCAST = 0xFFFF, WM_SETTINGCHANGE = 0x001A, SMTO_ABORTIFHUNG = 0x0002
        SendMessageTimeoutW(
            0xFFFFusize as *mut core::ffi::c_void,
            0x001A,
            0,
            wide.as_ptr() as isize,
            0x0002,
            500,
            &mut result,
        );
    }
}

/// 将 `bin` 目录加入或移出当前用户 PATH（只改 HKCU\Environment，不修改系统 PATH）。
pub fn set_user_path_enabled(bin: &Path, enabled: bool) -> Result<bool, AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let env = hkcu
        .open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
        .map_err(|e| AppError::runtime(format!("打开用户环境变量失败：{e}")))?;
    let raw = env.get_raw_value("Path").ok();
    let (current, vtype) = match &raw {
        Some(rv) => (decode_reg_string(rv), rv.vtype.clone()),
        None => (String::new(), RegType::REG_EXPAND_SZ),
    };
    let next = if enabled {
        add_path_entry(&current, bin)
    } else {
        remove_path_entry(&current, bin)
    };
    if raw.is_none() || next != current {
        let value = winreg::RegValue {
            bytes: encode_reg_string(&next),
            vtype,
        };
        env.set_raw_value("Path", &value)
            .map_err(|e| AppError::runtime(format!("写入用户环境变量失败：{e}")))?;
        broadcast_env_change();
    }
    Ok(path_contains_entry(&next, bin))
}

pub fn path_enabled(bin: &Path) -> bool {
    path_contains_entry(&read_user_path(), bin)
}

pub fn status(state: &AppState) -> CliPhpStatus {
    let settings = state.settings.read().clone();
    let installed = state.installed_php_versions();
    let effective = effective_version(&settings.cli_php_version, &installed);
    let bin = state.paths.bin_dir();
    let shim_ready = effective
        .as_ref()
        .map(|v| state.paths.php_exe(v).is_file() && bin.join("php.cmd").is_file())
        .unwrap_or(false);
    let effective_display = effective.as_ref().and_then(|v| {
        let out = crate::platform::run_capture(
            &state.paths.php_exe(v),
            &[
                std::ffi::OsString::from("-r"),
                std::ffi::OsString::from("echo PHP_VERSION;"),
            ],
            std::time::Duration::from_secs(5),
        )
        .ok()?;
        let s = crate::platform::output_text(&out).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    });
    CliPhpStatus {
        selected: settings.cli_php_version.clone(),
        effective,
        effective_display,
        installed,
        bin_dir: bin.to_string_lossy().to_string(),
        shim_ready,
        path_enabled: path_enabled(&bin),
    }
}

pub fn open_terminal(state: &AppState, shell: &str) -> Result<(), AppError> {
    write_shims(state)?;
    let bin = state.paths.bin_dir();
    let bin_s = bin.to_string_lossy().to_string();
    // 直接把 bin 放到子进程 PATH 最前面，确保覆盖用户环境里已配置的其它 PHP
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let mut new_path = std::ffi::OsString::from(&bin_s);
    if !old_path.is_empty() {
        new_path.push(";");
        new_path.push(old_path);
    }
    if shell == "cmd" {
        Command::new("cmd.exe")
            .arg("/K")
            .env("PATH", &new_path)
            .spawn()
            .map_err(|e| AppError::runtime(format!("打开命令提示符失败：{e}")))?;
    } else {
        Command::new("powershell.exe")
            .args(["-NoLogo", "-NoExit"])
            .env("PATH", &new_path)
            .spawn()
            .map_err(|e| AppError::runtime(format!("打开终端失败：{e}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn effective_version_prefers_selected_when_installed() {
        let inst = vec!["7.3".to_string(), "8.3".to_string()];
        assert_eq!(effective_version("7.3", &inst).as_deref(), Some("7.3"));
        assert_eq!(effective_version("", &inst).as_deref(), Some("8.3"));
        assert_eq!(effective_version("8.1", &inst).as_deref(), Some("8.3"));
        assert_eq!(effective_version("", &[]), None);
    }

    #[test]
    fn write_shims_generates_forwarders_for_selected_version() {
        let tmp = std::env::temp_dir().join("phpdevo-cli-shim-test");
        let _ = std::fs::remove_dir_all(&tmp);
        let paths = crate::state::Paths::from_root(tmp.clone());
        let state = AppState::init(
            paths.clone(),
            crate::state::DataRootMode::Portable,
            tmp.join("phpdevo.exe"),
            include_str!("../../runtime-manifest.json"),
        )
        .unwrap();
        let exe = paths.php_exe("8.3");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"dummy").unwrap();
        {
            let mut inst = state.installed.write();
            inst.entry("php".into()).or_default().insert(
                "8.3".into(),
                crate::state::InstalledRecord {
                    version: "8.3.38".into(),
                    sha256: "0".repeat(64),
                    installed_at: "2026-12-24 00:00:00".into(),
                    path: exe.to_string_lossy().to_string(),
                },
            );
        }
        let eff = write_shims(&state).unwrap();
        assert_eq!(eff.as_deref(), Some("8.3"));
        let cmd = std::fs::read_to_string(paths.bin_dir().join("php.cmd")).unwrap();
        assert!(cmd.contains("8.3") && cmd.contains("php.exe"));
        assert!(paths.bin_dir().join("php.bat").is_file());
        assert!(paths.bin_dir().join("php").is_file());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn user_path_add_and_remove_roundtrip() {
        let bin = PathBuf::from(r"D:\PHPDevo\bin");
        let orig = r"C:\Windows;C:\Tools";
        let added = add_path_entry(orig, &bin);
        assert!(
            added.to_ascii_lowercase().starts_with(r"d:\phpdevo\bin;"),
            "bin 必须位于 PATH 最前面以覆盖旧 PHP"
        );
        assert!(path_contains_entry(&added, &bin));
        let again = add_path_entry(&added, &bin);
        assert_eq!(again, added, "重复添加应保持不变");
        let removed = remove_path_entry(&added, &bin);
        assert_eq!(removed, orig);
        assert!(!path_contains_entry(&removed, &bin));
    }
}
