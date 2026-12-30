//! 命令行 PHP：按所选版本生成 `bin/php.cmd` / `php.bat` / `php` 转发脚本，
//! 并把**当前版本的运行时目录**（含真实 `php.exe`）放到**系统** PATH 最前、`bin` 紧随其后。
//! 直接命中真实 exe 可兼容 Node `child_process.spawn`（IDE / 语言服务不允许直接 spawn
//! `.bat`/`.cmd`，会抛 EINVAL）；`bin` 仅作兼容回退。关闭时同时从系统/用户 PATH 移除全部托管条目。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};
use winreg::enums::{RegType, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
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
    Ok(eff)
}

/// 系统（HKLM）环境变量注册表子键。
const MACHINE_ENV_SUBKEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

fn normalize_entry(s: &str) -> String {
    s.trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

/// `bin` 所在根目录下的 `runtime/php`（所有 PHP 版本运行时目录的父目录）。
fn runtime_php_root(bin: &Path) -> PathBuf {
    bin.parent()
        .map(|r| r.join("runtime").join("php"))
        .unwrap_or_else(|| PathBuf::from("runtime").join("php"))
}

/// 条目是否位于 `prefix` 目录下（含其自身，大小写与斜杠不敏感）。
fn entry_under(e: &str, prefix: &str) -> bool {
    let n = normalize_entry(e).replace('/', "\\");
    let p = normalize_entry(prefix).replace('/', "\\");
    n == p || n.starts_with(&format!("{p}\\"))
}

/// PATH 中是否已存在 PHPDevo 管理的条目（`bin` 或 `runtime/php/<ver>`）。
pub fn path_has_managed_entry(current: &str, bin: &Path) -> bool {
    let bin_s = normalize_entry(&bin.to_string_lossy()).replace('/', "\\");
    let root_s = runtime_php_root(bin).to_string_lossy().to_string();
    current.split(';').any(|e| {
        let t = e.trim();
        !t.is_empty() && (normalize_entry(t).replace('/', "\\") == bin_s || entry_under(t, &root_s))
    })
}

/// 计算应用全局 php 命令后的 PATH：
/// - 启用：最前依次为当前版本的运行时目录（真实 `php.exe` 所在目录）与 `bin`，
///   并清理其它版本的旧运行时目录条目；
/// - 关闭：移除 `bin` 与所有 `runtime/php/<ver>` 条目。
pub fn apply_php_path_entries(
    current: &str,
    bin: &Path,
    active_php_dir: Option<&Path>,
    enabled: bool,
) -> String {
    let bin_s = normalize_entry(&bin.to_string_lossy()).replace('/', "\\");
    let root_s = runtime_php_root(bin).to_string_lossy().to_string();
    let rest: Vec<&str> = current
        .split(';')
        .filter(|e| {
            let t = e.trim();
            if t.is_empty() {
                return false;
            }
            normalize_entry(t).replace('/', "\\") != bin_s && !entry_under(t, &root_s)
        })
        .collect();
    if !enabled {
        return rest.join(";");
    }
    let mut front: Vec<String> = Vec::new();
    if let Some(dir) = active_php_dir {
        front.push(dir.to_string_lossy().to_string());
    }
    front.push(bin.to_string_lossy().to_string());
    if rest.is_empty() {
        front.join(";")
    } else {
        format!("{};{}", front.join(";"), rest.join(";"))
    }
}

/// 展开 `%VAR%`（不认识的变量原样保留），用于读取注册表里的原始 PATH。
pub fn expand_env_vars(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(rel) = chars[i + 1..].iter().position(|c| *c == '%') {
                let name: String = chars[i + 1..i + 1 + rel].iter().collect();
                if !name.is_empty() && !name.contains('%') {
                    if let Ok(v) = std::env::var(&name) {
                        out.push_str(&v);
                        i += rel + 2;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 进程实际生效的 PATH 搜索顺序：系统 PATH 在前、用户 PATH 在后。
pub fn effective_path_entries(machine_raw: &str, user_raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in [machine_raw, user_raw] {
        let expanded = expand_env_vars(raw);
        for e in expanded.split(';') {
            let t = e.trim().trim_matches('"').trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
        }
    }
    out
}

fn pathext_list() -> Vec<String> {
    std::env::var("PATHEXT")
        .ok()
        .map(|s| {
            s.split(';')
                .map(|e| e.trim().to_ascii_lowercase())
                .filter(|e| e.starts_with('.') && e.len() > 1)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            vec![
                ".com".to_string(),
                ".exe".to_string(),
                ".bat".to_string(),
                ".cmd".to_string(),
            ]
        })
}

/// 模拟 cmd/PowerShell 的命令查找：按目录顺序查找，目录内按 PATHEXT 顺序匹配 `php<ext>`。
pub fn find_php_in_paths(dirs: &[String], exts: &[String]) -> Option<PathBuf> {
    for dir in dirs {
        let d = Path::new(dir);
        for ext in exts {
            let cand = d.join(format!("php{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn resolve_external_php_with(machine_raw: &str, user_raw: &str) -> Option<PathBuf> {
    let dirs = effective_path_entries(machine_raw, user_raw);
    find_php_in_paths(&dirs, &pathext_list())
}

/// 按当前注册表中的系统 + 用户 PATH 解析终端里 `php` 实际会命中的文件。
pub fn resolve_external_php() -> Option<PathBuf> {
    resolve_external_php_with(&read_machine_path(), &read_user_path())
}

/// 命中的 `php` 是否就是 PHPDevo 在 `bin` 下生成的转发脚本。
pub fn is_our_shim(path: &Path, bin: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let name_ok = name == "php" || name.starts_with("php.");
    let parent_ok = path.parent().map(|d| normalize_entry(&d.to_string_lossy()))
        == Some(normalize_entry(&bin.to_string_lossy()));
    name_ok && parent_ok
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

/// 将 PHPDevo 托管的 PATH 条目写入或移出当前用户 PATH（只改 HKCU\Environment，不改系统 PATH）。
pub fn set_user_php_path(
    bin: &Path,
    active_php_dir: Option<&Path>,
    enabled: bool,
) -> Result<(), AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let env = hkcu
        .open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
        .map_err(|e| AppError::runtime(format!("打开用户环境变量失败：{e}")))?;
    let raw = env.get_raw_value("Path").ok();
    let (current, vtype) = match &raw {
        Some(rv) => (decode_reg_string(rv), rv.vtype.clone()),
        None => (String::new(), RegType::REG_EXPAND_SZ),
    };
    let next = apply_php_path_entries(&current, bin, active_php_dir, enabled);
    if raw.is_none() || next != current {
        let value = winreg::RegValue {
            bytes: encode_reg_string(&next),
            vtype,
        };
        env.set_raw_value("Path", &value)
            .map_err(|e| AppError::runtime(format!("写入用户环境变量失败：{e}")))?;
        broadcast_env_change();
    }
    Ok(())
}

fn read_machine_path_raw() -> Result<Option<winreg::RegValue>, AppError> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let env = hklm
        .open_subkey_with_flags(MACHINE_ENV_SUBKEY, KEY_READ)
        .map_err(|e| AppError::runtime(format!("读取系统环境变量失败：{e}")))?;
    Ok(env.get_raw_value("Path").ok())
}

/// 读取系统（HKLM）PATH 原始值（不展开 `%VAR%`）。
pub fn read_machine_path() -> String {
    read_machine_path_raw()
        .ok()
        .flatten()
        .map(|rv| decode_reg_string(&rv))
        .unwrap_or_default()
}

/// 将 PHPDevo 托管的 PATH 条目写入或移出系统（HKLM）PATH；需管理员权限。
/// 保留原值类型（REG_EXPAND_SZ 等），只增删目标条目。
pub fn set_machine_php_path(
    bin: &Path,
    active_php_dir: Option<&Path>,
    enabled: bool,
) -> Result<(), AppError> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let env = hklm
        .open_subkey_with_flags(MACHINE_ENV_SUBKEY, KEY_READ | KEY_WRITE)
        .map_err(|e| AppError::runtime(format!("打开系统环境变量失败（需要管理员权限）：{e}")))?;
    let raw = env.get_raw_value("Path").ok();
    let (current, vtype) = match &raw {
        Some(rv) => (decode_reg_string(rv), rv.vtype.clone()),
        None => (String::new(), RegType::REG_EXPAND_SZ),
    };
    let next = apply_php_path_entries(&current, bin, active_php_dir, enabled);
    if raw.is_none() || next != current {
        let value = winreg::RegValue {
            bytes: encode_reg_string(&next),
            vtype,
        };
        env.set_raw_value("Path", &value)
            .map_err(|e| AppError::runtime(format!("写入系统环境变量失败：{e}")))?;
        broadcast_env_change();
    }
    Ok(())
}

fn read_php_version(exe: &Path) -> Option<String> {
    let out = crate::platform::run_capture(
        exe,
        &[OsString::from("-r"), OsString::from("echo PHP_VERSION;")],
        Duration::from_secs(5),
    )
    .ok()?;
    let s = crate::platform::output_text(&out);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// 当前生效（所选或自动最高）且已安装的 PHP 运行时目录（含真实 `php.exe`）。
pub fn active_php_dir(state: &AppState) -> Option<PathBuf> {
    let settings = state.settings.read().clone();
    let installed = state.installed_php_versions();
    effective_version(&settings.cli_php_version, &installed)
        .filter(|v| state.paths.php_exe(v).is_file())
        .map(|v| state.paths.php_dir(&v))
}

/// 自检并修复全局 php 命令：
/// 只要全局命令处于开启状态（系统或用户 PATH 中存在 PHPDevo 托管条目），
/// 就自动把当前版本的运行时目录与 `bin` 放到系统 PATH 最前，并清理用户 PATH 里的旧条目；
/// 切换 PHP 版本后再次调用会自动替换为新的运行时目录。
/// 仅在当前进程已提权时执行；返回是否发生了修改。
pub fn self_heal_path(state: &AppState) -> bool {
    if !crate::platform::is_elevated() {
        return false;
    }
    let bin = state.paths.bin_dir();
    let active = active_php_dir(state);
    let user = read_user_path();
    let machine = read_machine_path();
    let enabled = path_has_managed_entry(&user, &bin) || path_has_managed_entry(&machine, &bin);
    if !enabled {
        return false;
    }
    let mut changed = false;
    let wanted = apply_php_path_entries(&machine, &bin, active.as_deref(), true);
    if wanted != machine {
        match set_machine_php_path(&bin, active.as_deref(), true) {
            Ok(()) => changed = true,
            Err(e) => {
                tracing::warn!("自检修复系统 PATH 失败：{e}");
                return false;
            }
        }
    }
    if path_has_managed_entry(&user, &bin) {
        match set_user_php_path(&bin, None, false) {
            Ok(()) => changed = true,
            Err(e) => tracing::warn!("清理用户 PATH 旧条目失败：{e}"),
        }
    }
    changed
}

/// 管理员任务 `cli-path-sync`：同步系统 PATH 中的运行时目录与 `bin` 条目。
pub fn elevated_path_sync(req: &Value) -> Result<Value, AppError> {
    let bin_s = req["bin"].as_str().unwrap_or("");
    let bin = PathBuf::from(bin_s);
    let valid = bin.is_absolute()
        && bin
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("bin"));
    if !valid {
        return Err(AppError::runtime("非法的程序目录参数"));
    }
    let php_dir = match req["php_dir"].as_str().filter(|s| !s.is_empty()) {
        Some(s) => {
            let dir = PathBuf::from(s);
            let root = runtime_php_root(&bin);
            if !dir.is_absolute() || !entry_under(&dir.to_string_lossy(), &root.to_string_lossy()) {
                return Err(AppError::runtime("非法的 PHP 运行时目录参数"));
            }
            Some(dir)
        }
        None => None,
    };
    let enabled = req["enabled"].as_bool().unwrap_or(true);
    set_machine_php_path(&bin, php_dir.as_deref(), enabled)?;
    Ok(json!({ "enabled": enabled }))
}

pub fn path_enabled(bin: &Path) -> bool {
    path_has_managed_entry(&read_user_path(), bin)
        || path_has_managed_entry(&read_machine_path(), bin)
}

pub fn status(state: &AppState) -> CliPhpStatus {
    let settings = state.settings.read().clone();
    let installed = state.installed_php_versions();
    let effective = effective_version(&settings.cli_php_version, &installed);
    let bin = state.paths.bin_dir();
    let active_exe = effective
        .as_ref()
        .map(|v| state.paths.php_exe(v))
        .filter(|p| p.is_file());
    let shim_ready = active_exe.is_some() && bin.join("php.cmd").is_file();
    let effective_display = effective
        .as_ref()
        .and_then(|v| read_php_version(&state.paths.php_exe(v)));

    let user_path = read_user_path();
    let machine_path = read_machine_path();
    let user_enabled = path_has_managed_entry(&user_path, &bin);
    let system_path_enabled = path_has_managed_entry(&machine_path, &bin);
    let path_enabled = user_enabled || system_path_enabled;
    let resolved = resolve_external_php_with(&machine_path, &user_path);
    // 真正命中：当前版本的运行时 php.exe（首选，兼容 Node spawn）或旧的 bin 转发脚本
    let resolved_is_active = match (&resolved, &active_exe) {
        (Some(p), Some(e)) => {
            normalize_entry(&p.to_string_lossy()) == normalize_entry(&e.to_string_lossy())
        }
        _ => false,
    };
    let resolved_is_ours = resolved_is_active
        || resolved
            .as_ref()
            .map(|p| is_our_shim(p, &bin))
            .unwrap_or(false);
    let command_ready = shim_ready && path_enabled && resolved_is_ours;
    // 已启用但仍被更靠前的其它 PHP 抢先：把抢先者告知前端，便于提示
    let shadowed_by = if path_enabled && shim_ready && !resolved_is_ours {
        resolved.as_ref().map(|p| p.to_string_lossy().to_string())
    } else {
        None
    };
    let resolved_display = match &resolved {
        Some(_) if resolved_is_ours => effective_display.clone(),
        Some(p) => read_php_version(p),
        None => None,
    };
    CliPhpStatus {
        selected: settings.cli_php_version.clone(),
        effective,
        effective_display,
        installed,
        bin_dir: bin.to_string_lossy().to_string(),
        shim_ready,
        path_enabled,
        system_path_enabled,
        resolved_php: resolved.map(|p| p.to_string_lossy().to_string()),
        resolved_display,
        shadowed_by,
        command_ready,
    }
}

pub fn open_terminal(state: &AppState, shell: &str) -> Result<(), AppError> {
    write_shims(state)?;
    self_heal_path(state);
    let bin = state.paths.bin_dir();
    let active = active_php_dir(state);
    // 子进程 PATH：运行时目录（真实 php.exe）→ bin → 原 PATH，确保覆盖其它 PHP 且兼容 Node spawn
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let mut new_path = OsString::new();
    if let Some(dir) = &active {
        new_path.push(dir.as_os_str());
        new_path.push(";");
    }
    new_path.push(bin.as_os_str());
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
    fn php_path_entries_prepend_runtime_then_bin_and_remove_stale() {
        let bin = PathBuf::from(r"E:\PHPDevo\bin");
        let php73 = PathBuf::from(r"E:\PHPDevo\runtime\php\7.3");
        let php74 = PathBuf::from(r"E:\PHPDevo\runtime\php\7.4");
        let orig = r"C:\Windows;E:\PHPDevo\bin;E:\PHPDevo\runtime\php\7.4;C:\Tools";
        let next = apply_php_path_entries(orig, &bin, Some(&php73), true);
        assert_eq!(
            next,
            r"E:\PHPDevo\runtime\php\7.3;E:\PHPDevo\bin;C:\Windows;C:\Tools"
        );
        assert!(path_has_managed_entry(&next, &bin));
        // 幂等：重复应用保持不变
        assert_eq!(
            apply_php_path_entries(&next, &bin, Some(&php73), true),
            next
        );
        // 切换版本自动替换运行时目录
        let switched = apply_php_path_entries(&next, &bin, Some(&php74), true);
        assert_eq!(
            switched,
            r"E:\PHPDevo\runtime\php\7.4;E:\PHPDevo\bin;C:\Windows;C:\Tools"
        );
        // 关闭后移除 bin 与所有版本的运行时目录
        let off = apply_php_path_entries(&switched, &bin, None, false);
        assert_eq!(off, r"C:\Windows;C:\Tools");
        assert!(!path_has_managed_entry(&off, &bin));
    }

    #[test]
    fn expand_env_vars_handles_known_and_unknown() {
        std::env::set_var("PHPDEVO_CLI_TEST_VAR", "hello");
        assert_eq!(
            expand_env_vars(r"%PHPDEVO_CLI_TEST_VAR%\world"),
            "hello\\world"
        );
        // 未知变量原样保留，未闭合的 % 也不 panic
        assert_eq!(
            expand_env_vars(r"%PHPDEVO_NOT_EXIST_VAR%"),
            r"%PHPDEVO_NOT_EXIST_VAR%"
        );
        assert_eq!(expand_env_vars("100% done"), "100% done");
    }

    #[test]
    fn effective_path_puts_machine_before_user() {
        let dirs = effective_path_entries(r#" C:\Windows ; "D:\php\bin" "#, r"C:\Tools;");
        assert_eq!(
            dirs,
            vec![
                r"C:\Windows".to_string(),
                r"D:\php\bin".to_string(),
                r"C:\Tools".to_string()
            ]
        );
    }

    #[test]
    fn resolve_php_follows_merged_path_order_and_detects_shim() {
        let base = std::env::temp_dir().join("phpdevo-cli-resolve-test");
        let _ = std::fs::remove_dir_all(&base);
        let machine_dir = base.join("machine");
        let user_dir = base.join("user");
        let bin_dir = base.join("bin");
        for d in [&machine_dir, &user_dir, &bin_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(machine_dir.join("php.exe"), b"dummy").unwrap();
        std::fs::write(user_dir.join("php.exe"), b"dummy").unwrap();
        std::fs::write(bin_dir.join("php.cmd"), b"dummy").unwrap();
        let exts: Vec<String> = vec![".com".into(), ".exe".into(), ".bat".into(), ".cmd".into()];

        // 旧问题：bin 只在用户 PATH，系统 PATH 中的旧 PHP 永远先命中
        let dirs = effective_path_entries(
            &machine_dir.to_string_lossy(),
            &format!("{};{}", user_dir.display(), bin_dir.display()),
        );
        let hit = find_php_in_paths(&dirs, &exts).unwrap();
        assert_eq!(
            normalize_entry(&hit.to_string_lossy()),
            normalize_entry(&machine_dir.join("php.exe").to_string_lossy())
        );
        assert!(!is_our_shim(&hit, &bin_dir));

        // 修复后：bin 位于系统 PATH 最前，命中 shim（无需 php.exe）
        let dirs = effective_path_entries(
            &format!("{};{}", bin_dir.display(), machine_dir.display()),
            &user_dir.to_string_lossy(),
        );
        let hit = find_php_in_paths(&dirs, &exts).unwrap();
        assert_eq!(
            normalize_entry(&hit.to_string_lossy()),
            normalize_entry(&bin_dir.join("php.cmd").to_string_lossy())
        );
        assert!(is_our_shim(&hit, &bin_dir));
        assert!(is_our_shim(&bin_dir.join("php.bat"), &bin_dir));
        assert!(!is_our_shim(&user_dir.join("php.cmd"), &bin_dir));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn runtime_php_dir_exe_wins_over_bin_shim_and_foreign_php() {
        let base = std::env::temp_dir().join("phpdevo-cli-runtime-first-test");
        let _ = std::fs::remove_dir_all(&base);
        let runtime = base.join("runtime").join("php").join("7.3");
        let bin = base.join("bin");
        let foreign = base.join("foreign");
        for d in [&runtime, &bin, &foreign] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(runtime.join("php.exe"), b"dummy").unwrap();
        std::fs::write(bin.join("php.cmd"), b"dummy").unwrap();
        std::fs::write(foreign.join("php.exe"), b"dummy").unwrap();
        let exts: Vec<String> = vec![".com".into(), ".exe".into(), ".bat".into(), ".cmd".into()];

        // 新方案：运行时目录（真实 php.exe）→ bin → 其它 PHP，命中真实 exe（Node spawn 可用）
        let dirs = effective_path_entries(
            &format!("{};{}", runtime.display(), bin.display()),
            &foreign.to_string_lossy(),
        );
        let hit = find_php_in_paths(&dirs, &exts).unwrap();
        assert_eq!(
            normalize_entry(&hit.to_string_lossy()),
            normalize_entry(&runtime.join("php.exe").to_string_lossy())
        );
        assert!(!is_our_shim(&hit, &bin));

        // 旧方案（bin 在前）会命中批处理 shim，Node child_process.spawn 无法直接启动
        let dirs_old =
            effective_path_entries(&format!("{};{}", bin.display(), runtime.display()), "");
        let hit_old = find_php_in_paths(&dirs_old, &exts).unwrap();
        assert!(is_our_shim(&hit_old, &bin));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn elevated_path_sync_rejects_non_bin_paths() {
        assert!(elevated_path_sync(&json!({
            "bin": r"D:\Program Files\Other",
            "enabled": true
        }))
        .is_err());
        assert!(elevated_path_sync(&json!({
            "bin": "relative\\bin",
            "enabled": true
        }))
        .is_err());
        // 运行时目录必须位于 bin 所在根目录的 runtime/php 下
        assert!(elevated_path_sync(&json!({
            "bin": r"D:\Program Files\PHPDevo\bin",
            "php_dir": r"C:\Windows\System32",
            "enabled": true
        }))
        .is_err());
        assert!(elevated_path_sync(&json!({
            "bin": r"D:\Program Files\PHPDevo\bin",
            "php_dir": r"D:\Other\runtime\php\7.4",
            "enabled": false
        }))
        .is_err());
        // 注意：合法 bin + 合法 php_dir 会写真实系统注册表，故不在单测中覆盖
    }
}
