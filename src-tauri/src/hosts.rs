//! hosts 管理：标记块合并（纯函数）+ 提权写入实现（8.6）。
//! 只修改标记块内的行，永不触碰其它内容；保留原编码与换行风格。

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::constants::{HOSTS_BACKUP_KEEP, HOSTS_BEGIN, HOSTS_END};
use crate::error::AppError;
use crate::models::{HostsStatus, HostsSyncResult};
use crate::state::AppState;

#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostsEntry {
    pub ip: String,
    pub host: String,
}

/// 纯函数：替换标记块；无标记则在末尾追加。保留其它行与原换行风格。
pub fn merge_hosts(original: &str, entries: &[HostsEntry]) -> String {
    let nl = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut block = String::from(HOSTS_BEGIN);
    block.push_str(nl);
    for e in entries {
        block.push_str(&format!("{} {}{}", e.ip, e.host, nl));
    }
    block.push_str(HOSTS_END);

    let (head, tail) = match (original.find(HOSTS_BEGIN), original.find(HOSTS_END)) {
        (Some(b), Some(e)) if e > b => (&original[..b], &original[e + HOSTS_END.len()..]),
        _ => (original, ""),
    };
    let mut out = String::from(head.trim_end_matches(['\r', '\n']));
    if !out.is_empty() {
        out.push_str(nl);
    }
    out.push_str(&block);
    out.push_str(tail);
    if !out.ends_with(nl) {
        out.push_str(nl);
    }
    out
}

pub fn parse_managed(original: &str) -> Vec<HostsEntry> {
    let Some(b) = original.find(HOSTS_BEGIN) else {
        return vec![];
    };
    let Some(e) = original[b..].find(HOSTS_END) else {
        return vec![];
    };
    original[b + HOSTS_BEGIN.len()..b + e]
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some(HostsEntry {
                ip: it.next()?.into(),
                host: it.next()?.into(),
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostsEncoding {
    Utf8,
    Utf8Bom,
    Gbk,
}

/// 识别 UTF-8 BOM；非法 UTF-8 回退 GBK。
pub fn decode_preserving(raw: &[u8]) -> (HostsEncoding, String) {
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let s = String::from_utf8_lossy(&raw[3..]).into_owned();
        return (HostsEncoding::Utf8Bom, s);
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return (HostsEncoding::Utf8, s.to_string());
    }
    let (cow, _, _) = encoding_rs::GBK.decode(raw);
    (HostsEncoding::Gbk, cow.into_owned())
}

pub fn encode_preserving(enc: HostsEncoding, text: &str) -> Vec<u8> {
    match enc {
        HostsEncoding::Utf8 => text.as_bytes().to_vec(),
        HostsEncoding::Utf8Bom => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(text.as_bytes());
            v
        }
        HostsEncoding::Gbk => {
            let (bytes, _, _) = encoding_rs::GBK.encode(text);
            bytes.into_owned()
        }
    }
}

pub fn hosts_file_path() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    Path::new(&root)
        .join("System32")
        .join("drivers")
        .join("etc")
        .join("hosts")
}

pub fn desired_entries(state: &AppState) -> Vec<HostsEntry> {
    crate::sites::hosts_entries(state)
}

fn entry_key(e: &HostsEntry) -> (String, String) {
    (e.ip.trim().to_string(), e.host.trim().to_ascii_lowercase())
}

/// 待写入条目：期望中存在、当前标记块中缺失的条目（按 IP + 域名不区分大小写比较，去重）。
/// 只返回真正的新增差异，已在 hosts 中的域名不会重复列出。
pub fn compute_pending(desired: &[HostsEntry], managed: &[HostsEntry]) -> Vec<HostsEntry> {
    let have: std::collections::HashSet<(String, String)> = managed.iter().map(entry_key).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in desired {
        let key = entry_key(e);
        if !have.contains(&key) && seen.insert(key) {
            out.push(e.clone());
        }
    }
    out
}

/// 待移除条目：当前标记块中存在、期望中已不存在的条目（站点删除或修改域名后的旧域名）。
pub fn compute_obsolete(desired: &[HostsEntry], managed: &[HostsEntry]) -> Vec<HostsEntry> {
    let want: std::collections::HashSet<(String, String)> = desired.iter().map(entry_key).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in managed {
        let key = entry_key(e);
        if !want.contains(&key) && seen.insert(key) {
            out.push(e.clone());
        }
    }
    out
}

pub fn hosts_status(state: &AppState) -> Result<HostsStatus, AppError> {
    let path = hosts_file_path();
    let raw = std::fs::read(&path).map_err(|e| AppError::io(&path, e))?;
    let (_enc, text) = decode_preserving(&raw);
    let managed_entries = parse_managed(&text);
    let desired = desired_entries(state);
    let pending_entries = compute_pending(&desired, &managed_entries);
    let obsolete_entries = compute_obsolete(&desired, &managed_entries);
    let elevated = crate::platform::is_elevated();
    let locked_by = lock_holders(&path);
    // 只读探测：能否以写方式打开（不修改内容）；只读/系统属性在提权后可由同步流程清除
    let probe_ok = std::fs::OpenOptions::new().write(true).open(&path).is_ok();
    let readonly_blocked = file_attrs(&path)
        .map(|a| a & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0)
        .unwrap_or(false);
    let writable = probe_ok || (elevated && readonly_blocked && locked_by.is_empty());
    Ok(HostsStatus {
        writable,
        elevated,
        locked_by,
        managed_entries,
        pending_entries,
        obsolete_entries,
        hosts_path: path.to_string_lossy().to_string(),
    })
}

fn normalize_lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 判断 child 是否位于 root 内（大小写不敏感的规范化前缀比较）。
fn path_within(child: &Path, root: &Path) -> bool {
    let root_n = normalize_lexical(root);
    let child_n = normalize_lexical(child);
    let r = root_n.to_string_lossy().replace('/', "\\").to_lowercase();
    let c = child_n.to_string_lossy().replace('/', "\\").to_lowercase();
    let r = r.trim_end_matches('\\').to_string();
    c == r || c.starts_with(&format!("{r}\\"))
}

fn prune_backups(backup_dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(backup_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    n.starts_with("hosts.") && n.ends_with(".bak")
                })
                .unwrap_or(false)
        })
        .collect();
    // 文件名含时间戳，按名称倒序即最新在前
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for old in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

/// 规范化目标路径：只 canonicalize 父目录，不打开文件本身
/// （hosts 被安全软件/编辑器独占时 open 会 ACCESS_DENIED，避免把规范化误判成写入失败）。
fn canon_path(p: &Path) -> std::io::Result<PathBuf> {
    let parent = p.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    let name = p.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
    })?;
    Ok(dunce::canonicalize(parent)?.join(name))
}

/// 读取 hosts：短暂被占用（扫描 / 安全软件）时重试几次。
fn read_hosts(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut last: Option<std::io::Error> = None;
    for attempt in 0..5u64 {
        match std::fs::read(path) {
            Ok(b) => return Ok(b),
            Err(e) => {
                last = Some(e);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(80 * (attempt + 1)));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("read hosts failed")))
}

/// 清除 hosts 的只读 / 系统属性（MoveFileEx 替换带只读或 SYSTEM 属性的目标会返回拒绝访问），返回原属性。
#[cfg(windows)]
fn clear_blocking_attrs(target: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_FLAGS_AND_ATTRIBUTES};
    let w: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let attrs = file_attrs(target)?;
        let blocking = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0;
        if attrs & blocking != 0 {
            let cleared = attrs & !blocking;
            if SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(cleared)).is_err() {
                return None;
            }
        }
        Some(attrs)
    }
}

#[cfg(not(windows))]
fn clear_blocking_attrs(_target: &Path) -> Option<u32> {
    None
}

#[cfg(windows)]
fn restore_attrs(target: &Path, attrs: Option<u32>) {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_FLAGS_AND_ATTRIBUTES};
    let Some(a) = attrs else { return };
    let w: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a));
    }
}

#[cfg(not(windows))]
fn restore_attrs(_target: &Path, _attrs: Option<u32>) {}

/// 原地覆写 hosts（不创建临时文件、不需要 DELETE 权限）：用于 etc 目录禁止新建文件或 hosts 被锁定的场景。
fn overwrite_in_place(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let saved = clear_blocking_attrs(target);
    let res = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(target)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    restore_attrs(target, saved);
    res
}

#[cfg(windows)]
fn file_attrs(target: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetFileAttributesW;
    let w: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let a = GetFileAttributesW(PCWSTR(w.as_ptr()));
        if a == u32::MAX {
            None
        } else {
            Some(a)
        }
    }
}

#[cfg(not(windows))]
fn file_attrs(_target: &Path) -> Option<u32> {
    None
}

/// 归一化 std::io::Error 中的 Win32 错误码（兼容 HRESULT_FROM_WIN32 形式）。
fn win32_code(e: &std::io::Error) -> Option<u32> {
    let raw = e.raw_os_error()? as u32;
    if raw & 0xFFFF_0000 == 0x8007_0000 {
        Some(raw & 0xFFFF)
    } else {
        Some(raw)
    }
}

fn is_access_denied(e: &std::io::Error) -> bool {
    matches!(win32_code(e), Some(5))
}

fn is_locked(e: &std::io::Error) -> bool {
    matches!(win32_code(e), Some(32 | 33))
}

/// 探测占用指定文件的外部进程（Restart Manager，可能返回空：例如纯驱动层拦截不会产生句柄）。
#[cfg(windows)]
fn lock_holders(path: &Path) -> Vec<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
        RM_PROCESS_INFO,
    };
    let mut names: Vec<String> = Vec::new();
    unsafe {
        let mut session: u32 = 0;
        let mut key = [0u16; (CCH_RM_SESSION_KEY + 1) as usize];
        if RmStartSession(&mut session, Some(0), PWSTR(key.as_mut_ptr())) != ERROR_SUCCESS {
            return names;
        }
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let files = [PCWSTR(wide.as_ptr())];
        let mut listed = false;
        if RmRegisterResources(session, Some(&files), None, None) == ERROR_SUCCESS {
            let mut needed = 0u32;
            let mut count = 0u32;
            let mut reasons = 0u32;
            let mut err = RmGetList(session, &mut needed, &mut count, None, &mut reasons);
            if err == ERROR_MORE_DATA && needed > 0 {
                let mut info = vec![RM_PROCESS_INFO::default(); needed as usize];
                count = needed;
                err = RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    Some(info.as_mut_ptr()),
                    &mut reasons,
                );
                if err == ERROR_SUCCESS {
                    for p in info.iter().take(count as usize) {
                        let len = p
                            .strAppName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(p.strAppName.len());
                        let name = String::from_utf16_lossy(&p.strAppName[..len]);
                        if !name.is_empty() && !names.contains(&name) {
                            names.push(name);
                        }
                    }
                    listed = true;
                }
            }
        }
        let _ = listed;
        let _ = RmEndSession(session);
    }
    names
}

#[cfg(not(windows))]
fn lock_holders(_path: &Path) -> Vec<String> {
    Vec::new()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostsFailureKind {
    Locked,
    AccessDenied,
    Other,
}

#[derive(Debug)]
struct HostsWriteFailure {
    kind: HostsFailureKind,
    path: String,
    detail: String,
    locked_by: Vec<String>,
    repaired: bool,
    elevated: bool,
}

impl std::fmt::Display for HostsWriteFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            HostsFailureKind::Locked => {
                let holders = if self.locked_by.is_empty() {
                    String::new()
                } else {
                    format!("（占用进程：{}）", self.locked_by.join("、"))
                };
                write!(
                    f,
                    "hosts 文件被其他程序占用，无法写入：{}{holders}。请关闭相关程序（常见为安全软件的 hosts 保护或 hosts 编辑工具）后重试，或在「设置 → hosts」手动编辑。",
                    self.path
                )
            }
            HostsFailureKind::AccessDenied if !self.elevated => write!(
                f,
                "没有管理员权限，无法写入：{}。请以管理员身份运行 PHPDevo 后重试。",
                self.path
            ),
            HostsFailureKind::AccessDenied => write!(
                f,
                "拒绝访问：{}（已清除只读/系统属性{}并尝试修复文件权限）。可能被安全软件拦截或文件权限异常，请关闭安全软件的 hosts 保护后重试，或在「设置 → hosts」点击「以管理员身份打开 hosts 文件」手动编辑。",
                self.path,
                if self.repaired { "" } else { "失败" }
            ),
            HostsFailureKind::Other => {
                write!(f, "写入 hosts 失败：{}（{}）", self.path, self.detail)
            }
        }
    }
}

/// 拒绝访问时尝试修复 hosts 的可写条件（仅提权后执行；仅针对单个 hosts 文件）：
/// 清除只读/系统属性 → icacls 授予 Administrators 完全控制 → 仍失败则 takeown 后重新授权。
fn repair_hosts_permissions(target: &Path) -> bool {
    // 失败路径上不再恢复原属性，保持可写属性方便后续重试/手动编辑
    let _ = clear_blocking_attrs(target);
    if !crate::platform::is_elevated() {
        return false;
    }
    if std::fs::OpenOptions::new().write(true).open(target).is_ok() {
        return true;
    }
    let p = target.to_string_lossy().to_string();
    let icacls = crate::platform::system32_exe("icacls.exe");
    let _ = crate::platform::run_short(&icacls, &[&p, "/grant", "*S-1-5-32-544:F"]);
    if std::fs::OpenOptions::new().write(true).open(target).is_ok() {
        return true;
    }
    let takeown = crate::platform::system32_exe("takeown.exe");
    let _ = crate::platform::run_short(&takeown, &["/f", &p, "/a"]);
    let _ = crate::platform::run_short(&icacls, &[&p, "/grant", "*S-1-5-32-544:F"]);
    std::fs::OpenOptions::new().write(true).open(target).is_ok()
}

/// 写 hosts：优先「同目录临时文件 + MoveFileEx 原子替换」；失败立即回退「原地覆写」；
/// 多轮退避重试；拒绝访问时执行一次权限修复。返回带分类的失败原因（占用 / 拒绝访问 / 其它）。
fn write_hosts(target: &Path, bytes: &[u8]) -> Result<(), HostsWriteFailure> {
    let tmp = target.with_file_name("hosts.phpdevo.tmp");
    let mut last_err: Option<std::io::Error> = None;
    let mut saw_locked = false;
    let mut repaired = false;
    let attempts = 5u64;
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(120 * attempt));
        }
        // 1) 同目录临时文件 + MoveFileEx 原子替换（需要目标可删除/可替换）
        let saved = clear_blocking_attrs(target);
        let replaced = std::fs::write(&tmp, bytes)
            .and_then(|_| crate::platform::move_file_replace(&tmp, target));
        let _ = std::fs::remove_file(&tmp);
        if replaced.is_ok() {
            restore_attrs(target, saved);
            return Ok(());
        }
        if let Err(e) = replaced {
            if is_locked(&e) {
                saw_locked = true;
            }
        }
        restore_attrs(target, saved);
        // 2) 原地覆写（目标被打开但允许写入共享时可用）
        match overwrite_in_place(target, bytes) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if is_locked(&e) {
                    saw_locked = true;
                }
                last_err = Some(e);
            }
        }
        // 3) 拒绝访问：修复只读/ACL（仅一次），随后立即重试原地覆写
        if !repaired && last_err.as_ref().map(is_access_denied).unwrap_or(false) {
            repaired = true;
            if repair_hosts_permissions(target) {
                match overwrite_in_place(target, bytes) {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        if is_locked(&e) {
                            saw_locked = true;
                        }
                        last_err = Some(e);
                    }
                }
            }
        }
    }
    let err = last_err.unwrap_or_else(|| std::io::Error::other("write hosts failed"));
    let code = win32_code(&err);
    let elevated = crate::platform::is_elevated();
    let mut kind = if saw_locked || matches!(code, Some(32 | 33)) {
        HostsFailureKind::Locked
    } else if matches!(code, Some(5)) {
        HostsFailureKind::AccessDenied
    } else {
        HostsFailureKind::Other
    };
    let locked_by = if kind == HostsFailureKind::Other {
        Vec::new()
    } else {
        lock_holders(target)
    };
    if !locked_by.is_empty() {
        kind = HostsFailureKind::Locked;
    }
    Err(HostsWriteFailure {
        kind,
        path: target.to_string_lossy().to_string(),
        detail: match code {
            Some(c) => format!("错误码 {c}"),
            None => err.to_string(),
        },
        locked_by,
        repaired,
        elevated,
    })
}

/// 提权实例内执行：校验 → 备份 → 合并 → 原子替换 → 刷新 DNS。
pub fn elevated_sync(req: &Value) -> Result<Value, AppError> {
    let hosts_path = Path::new(
        req["hosts_path"]
            .as_str()
            .ok_or_else(|| AppError::runtime("missing hosts_path"))?,
    );
    let expected = hosts_file_path();
    // 只规范化父目录（不打开 hosts 文件本身）：hosts 被安全软件/编辑器短暂独占时也能继续
    let canon_hosts = canon_path(hosts_path).map_err(|e| AppError::io(hosts_path, e))?;
    let canon_expected = canon_path(&expected).map_err(|e| AppError::io(&expected, e))?;
    if canon_hosts.to_string_lossy().to_lowercase()
        != canon_expected.to_string_lossy().to_lowercase()
    {
        return Err(AppError::runtime("hosts_path rejected"));
    }

    let entries: Vec<HostsEntry> = serde_json::from_value(
        req.get("entries")
            .cloned()
            .ok_or_else(|| AppError::runtime("missing entries"))?,
    )?;
    for e in &entries {
        // 只允许写入 127.0.0.1 / ::1 的合法主机名，防注入换行
        if !(e.ip == "127.0.0.1" || e.ip == "::1") {
            return Err(AppError::runtime("hosts entry ip rejected"));
        }
        if e.host.is_empty()
            || e.host.len() > 253
            || !e
                .host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return Err(AppError::runtime("hosts entry host rejected"));
        }
    }

    let root = Path::new(
        req["root"]
            .as_str()
            .ok_or_else(|| AppError::runtime("missing root"))?,
    );
    let root_c = dunce::canonicalize(root).map_err(|e| AppError::io(root, e))?;
    let backup_dir = PathBuf::from(
        req["backup_dir"]
            .as_str()
            .ok_or_else(|| AppError::runtime("missing backup_dir"))?,
    );
    if !backup_dir.is_absolute() || !path_within(&backup_dir, &root_c) {
        return Err(AppError::runtime("backup_dir rejected"));
    }
    std::fs::create_dir_all(&backup_dir).map_err(|e| AppError::io(&backup_dir, e))?;

    let raw = read_hosts(&canon_hosts).map_err(|e| AppError::io(&canon_hosts, e))?;
    let (enc, text) = decode_preserving(&raw);

    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut backup = backup_dir.join(format!("hosts.{stamp}.bak"));
    let mut n = 1;
    while backup.exists() {
        backup = backup_dir.join(format!("hosts.{stamp}-{n}.bak"));
        n += 1;
    }
    // 用已读取的原始字节写备份（不再二次读 hosts，避免被独占锁定时失败）
    std::fs::write(&backup, &raw).map_err(|e| AppError::io(&backup, e))?;

    let merged = merge_hosts(&text, &entries);
    let bytes = encode_preserving(enc, &merged);
    write_hosts(&canon_hosts, &bytes).map_err(|e| AppError::runtime(e.to_string()))?;

    prune_backups(&backup_dir, HOSTS_BACKUP_KEEP);
    let _ = crate::platform::run_short_name("ipconfig", &["/flushdns"]);

    Ok(json!({
        "ok": true,
        "written": entries.len(),
        "backup_path": backup.to_string_lossy(),
    }))
}

/// 同步 hosts：已提权（默认管理员启动）时直接写入；未提权时回退 `--elevated` helper。
pub fn sync_via_elevated(state: &AppState) -> Result<HostsSyncResult, AppError> {
    let entries = desired_entries(state);
    let req = json!({
        "hosts_path": hosts_file_path().to_string_lossy(),
        "entries": entries,
        "backup_dir": state.paths.state.join("hosts-backup").to_string_lossy(),
        "root": state.paths.root.to_string_lossy(),
    });
    let v = crate::elevated::run_privileged(&state.app_exe, "hosts-sync", &req)?;
    Ok(HostsSyncResult {
        ok: v["ok"].as_bool().unwrap_or(false),
        written: v["written"].as_u64().unwrap_or(0) as usize,
        backup_path: v["backup_path"].as_str().unwrap_or("").to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(ip: &str, host: &str) -> HostsEntry {
        HostsEntry {
            ip: ip.into(),
            host: host.into(),
        }
    }

    #[test]
    #[allow(clippy::permissions_set_readonly_false)] // 仅 Windows 平台；测试清理时取消只读属性
    fn write_hosts_replaces_readonly_target_and_restores_attr() {
        let dir = std::env::temp_dir().join("phpdevo-hosts-write");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("hosts");
        std::fs::write(&target, b"old\r\n").unwrap();
        let mut perm = std::fs::metadata(&target).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&target, perm).unwrap();
        write_hosts(&target, b"new\r\n").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new\r\n");
        assert!(
            std::fs::metadata(&target).unwrap().permissions().readonly(),
            "原只读属性应恢复"
        );
        let mut perm = std::fs::metadata(&target).unwrap().permissions();
        perm.set_readonly(false);
        std::fs::set_permissions(&target, perm).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_hosts_falls_back_to_in_place_when_target_open_without_delete_share() {
        // 复现用户现场：其他进程打开 hosts 但未共享 DELETE（如部分工具/安全软件），
        // MoveFileEx 替换会返回 ACCESS_DENIED；此时应回退原地覆写并成功。
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let dir = std::env::temp_dir().join("phpdevo-hosts-lock");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("hosts");
        std::fs::write(&target, b"old\r\n").unwrap();
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .open(&target)
            .unwrap();
        // 主路径（同目录临时文件 + MoveFileEx 替换）会失败，回退原地覆写成功
        write_hosts(&target, b"new\r\n").unwrap();
        drop(holder);
        assert_eq!(std::fs::read(&target).unwrap(), b"new\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_in_place_truncates_and_writes() {
        let dir = std::env::temp_dir().join("phpdevo-hosts-inplace");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("hosts");
        std::fs::write(&target, b"longer old content here").unwrap();
        overwrite_in_place(&target, b"short").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"short");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn canon_path_accepts_missing_target() {
        let dir = std::env::temp_dir().join("phpdevo-hosts-canon");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = canon_path(&dir.join("hosts")).unwrap();
        assert!(c.ends_with("hosts"));
        assert!(c.parent().unwrap().is_absolute());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_appends_block_and_preserves_lines() {
        let original = "# comment\r\n127.0.0.1 localhost\r\n10.0.0.1 router\r\n";
        let entries = vec![e("127.0.0.1", "a.test"), e("127.0.0.1", "b.test")];
        let merged = merge_hosts(original, &entries);
        assert!(merged.starts_with("# comment\r\n127.0.0.1 localhost\r\n10.0.0.1 router\r\n"));
        assert!(merged.contains(HOSTS_BEGIN));
        assert!(merged.contains("127.0.0.1 a.test\r\n127.0.0.1 b.test\r\n"));
        assert!(merged.ends_with(&format!("{HOSTS_END}\r\n")));
        assert_eq!(parse_managed(&merged), entries);
    }

    #[test]
    fn merge_is_idempotent_and_replaces_block() {
        let original = "127.0.0.1 localhost\n";
        let v1 = merge_hosts(original, &[e("127.0.0.1", "a.test")]);
        let v2 = merge_hosts(&v1, &[e("127.0.0.1", "a.test")]);
        assert_eq!(v1, v2);
        assert_eq!(v2.matches(HOSTS_BEGIN).count(), 1);
        let v3 = merge_hosts(&v2, &[e("127.0.0.1", "c.test")]);
        assert!(!v3.contains("a.test"));
        assert!(v3.contains("c.test"));
        assert!(v3.starts_with("127.0.0.1 localhost\n"));
        assert_eq!(v3.matches(HOSTS_BEGIN).count(), 1);
    }

    #[test]
    fn merge_keeps_content_after_block() {
        let original = format!("127.0.0.1 localhost\n{HOSTS_BEGIN}\n127.0.0.1 old.test\n{HOSTS_END}\n# tail line\n10.1.1.1 nas\n");
        let merged = merge_hosts(&original, &[e("127.0.0.1", "new.test")]);
        assert!(merged.contains("# tail line\n10.1.1.1 nas\n"));
        assert!(!merged.contains("old.test"));
        assert!(merged.contains("127.0.0.1 new.test"));
    }

    #[test]
    fn encoding_roundtrip() {
        let (enc, text) = decode_preserving(&[0xEF, 0xBB, 0xBF, b'#', b' ', b'x']);
        assert_eq!(enc, HostsEncoding::Utf8Bom);
        assert_eq!(text, "# x");
        let bytes = encode_preserving(enc, &text);
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);

        let gbk = encoding_rs::GBK
            .encode("# 本地 hosts\r\n127.0.0.1 localhost\r\n")
            .0
            .into_owned();
        let (enc2, text2) = decode_preserving(&gbk);
        assert_eq!(enc2, HostsEncoding::Gbk);
        assert!(text2.contains("本地"));
        let back = encode_preserving(enc2, &text2);
        assert_eq!(back, gbk);
    }

    #[test]
    fn pending_computation() {
        let desired = vec![e("127.0.0.1", "a.test")];
        assert_eq!(compute_pending(&desired, &[]), desired);
        assert!(compute_pending(&desired, &desired).is_empty());
        let managed = vec![e("127.0.0.1", "old.test")];
        assert_eq!(compute_pending(&desired, &managed), desired);
        assert!(compute_obsolete(&desired, &managed) == managed);
    }

    #[test]
    fn pending_only_lists_missing_and_obsolete_lists_removed() {
        let desired = vec![
            e("127.0.0.1", "a.test"),
            e("127.0.0.1", "b.test"),
            e("127.0.0.1", "new.test"),
        ];
        // a/b 已写入 hosts，只有一个新域名 + 一个失效旧域名
        let managed = vec![
            e("127.0.0.1", "a.test"),
            e("127.0.0.1", "b.test"),
            e("127.0.0.1", "old.test"),
        ];
        assert_eq!(
            compute_pending(&desired, &managed),
            vec![e("127.0.0.1", "new.test")]
        );
        assert_eq!(
            compute_obsolete(&desired, &managed),
            vec![e("127.0.0.1", "old.test")]
        );
        // 仅大小写不同视为同一域名
        let managed_upper = vec![e("127.0.0.1", "A.TEST"), e("127.0.0.1", "B.TEST")];
        assert_eq!(
            compute_pending(&desired, &managed_upper),
            vec![e("127.0.0.1", "new.test")]
        );
        assert!(compute_obsolete(&desired, &managed_upper).is_empty());
    }

    #[test]
    fn path_within_checks_prefix() {
        let root = Path::new(r"D:\phpdevo\data");
        assert!(path_within(
            Path::new(r"D:\phpdevo\data\state\hosts-backup"),
            root
        ));
        assert!(!path_within(Path::new(r"D:\phpdevo\data2\x"), root));
        assert!(!path_within(Path::new(r"D:\phpdevo\data\..\evil"), root));
    }

    #[test]
    fn win32_code_normalizes_hresult_and_classifies() {
        let denied = std::io::Error::from_raw_os_error(0x8007_0005u32 as i32);
        assert_eq!(win32_code(&denied), Some(5));
        assert!(is_access_denied(&denied));
        assert!(!is_locked(&denied));

        let direct_denied = std::io::Error::from_raw_os_error(5);
        assert!(is_access_denied(&direct_denied));

        let locked = std::io::Error::from_raw_os_error(32);
        assert!(is_locked(&locked));
        assert!(!is_access_denied(&locked));
    }

    #[test]
    fn failure_kind_messages_are_actionable() {
        let locked = HostsWriteFailure {
            kind: HostsFailureKind::Locked,
            path: r"C:\Windows\System32\drivers\etc\hosts".into(),
            detail: "错误码 5".into(),
            locked_by: vec!["360tray.exe".into()],
            repaired: false,
            elevated: true,
        };
        let msg = locked.to_string();
        assert!(msg.contains("占用"), "msg: {msg}");
        assert!(msg.contains("360tray.exe"), "msg: {msg}");

        let not_elevated = HostsWriteFailure {
            kind: HostsFailureKind::AccessDenied,
            path: r"C:\Windows\System32\drivers\etc\hosts".into(),
            detail: "错误码 5".into(),
            locked_by: vec![],
            repaired: false,
            elevated: false,
        };
        let msg = not_elevated.to_string();
        assert!(msg.contains("管理员权限"), "msg: {msg}");

        let blocked = HostsWriteFailure {
            elevated: true,
            repaired: true,
            ..not_elevated
        };
        let msg = blocked.to_string();
        assert!(msg.contains("拒绝访问"), "msg: {msg}");
        assert!(msg.contains("安全软件"), "msg: {msg}");
    }

    #[test]
    fn write_hosts_reports_locked_when_holder_blocks_writes() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
        let dir = std::env::temp_dir().join("phpdevo-hosts-locked-exclusive");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("hosts");
        std::fs::write(&target, b"old\r\n").unwrap();
        // 其他进程只允许读共享：MoveFileEx 替换（缺 DELETE 共享）与原地写（缺 WRITE 共享）都失败
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&target)
            .unwrap();
        let err = write_hosts(&target, b"new\r\n").unwrap_err();
        assert_eq!(err.kind, HostsFailureKind::Locked);
        assert!(err.to_string().contains("占用"), "msg: {err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old\r\n");
        drop(holder);
        // 占用解除后可正常写入
        write_hosts(&target, b"new\r\n").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
