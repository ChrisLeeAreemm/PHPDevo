//! 系统资源采集：CPU / 内存 / 磁盘 / 显卡（Windows 原生 API，避免额外依赖）。

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

use crate::error::AppError;
use crate::models::{DiskInfo, SystemResources};

#[repr(C)]
struct FileTime {
    low: u32,
    high: u32,
}
impl FileTime {
    fn value(&self) -> u64 {
        ((self.high as u64) << 32) | self.low as u64
    }
}

#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalMemoryStatusEx(buf: *mut MemoryStatusEx) -> i32;
    fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    fn GetLogicalDriveStringsW(len: u32, buf: *mut u16) -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetDiskFreeSpaceExW(
        dir: *const u16,
        free_avail: *mut u64,
        total: *mut u64,
        total_free: *mut u64,
    ) -> i32;
}

fn cpu_times() -> Option<(u64, u64, u64)> {
    let (mut idle, mut kernel, mut user) = (
        FileTime { low: 0, high: 0 },
        FileTime { low: 0, high: 0 },
        FileTime { low: 0, high: 0 },
    );
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        None
    } else {
        Some((idle.value(), kernel.value(), user.value()))
    }
}

fn cpu_usage_sample() -> f32 {
    let Some((i1, k1, u1)) = cpu_times() else {
        return 0.0;
    };
    std::thread::sleep(std::time::Duration::from_millis(180));
    let Some((i2, k2, u2)) = cpu_times() else {
        return 0.0;
    };
    let idle = i2.saturating_sub(i1);
    // kernel 时间包含 idle 时间
    let total = k2.saturating_sub(k1).saturating_add(u2.saturating_sub(u1));
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(idle);
    ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
}

fn memory() -> (u64, u64) {
    let mut m = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
    if ok == 0 {
        (0, 0)
    } else {
        (
            m.ull_total_phys,
            m.ull_total_phys.saturating_sub(m.ull_avail_phys),
        )
    }
}

fn utf16_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn disks() -> Vec<DiskInfo> {
    let mut out = Vec::new();
    let mut buf = [0u16; 512];
    let n = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
    if n == 0 {
        return out;
    }
    let mut start = 0usize;
    for i in 0..n as usize {
        if buf[i] == 0 {
            if i > start {
                let root = OsString::from_wide(&buf[start..i])
                    .to_string_lossy()
                    .to_string();
                let wide = utf16_z(&root);
                // DRIVE_FIXED = 3
                if unsafe { GetDriveTypeW(wide.as_ptr()) } == 3 {
                    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
                    let ok = unsafe {
                        GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free)
                    };
                    if ok != 0 && total > 0 {
                        out.push(DiskInfo {
                            mount: root.trim_end_matches('\\').to_string(),
                            total,
                            used: total.saturating_sub(free),
                            free,
                        });
                    }
                }
            }
            start = i + 1;
        }
    }
    out
}

fn registry_string(path: &str, value: &str) -> Option<String> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm.open_subkey(path).ok()?;
    let s: String = key.get_value(value).ok()?;
    let s = s.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn cpu_name() -> String {
    registry_string(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    )
    .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
    .unwrap_or_else(|| "未知处理器".to_string())
}

fn gpus() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(key) = hklm.open_subkey(
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}",
    ) else {
        return out;
    };
    for name in key.enum_keys().flatten() {
        if let Ok(sub) = key.open_subkey(&name) {
            if let Ok(desc) = sub.get_value::<String, _>("DriverDesc") {
                let d = desc.trim().to_string();
                if !d.is_empty() && !out.contains(&d) {
                    out.push(d);
                }
            }
        }
    }
    out
}

pub fn collect() -> Result<SystemResources, AppError> {
    let cpu_usage = cpu_usage_sample();
    let (memory_total, memory_used) = memory();
    Ok(SystemResources {
        cpu_usage,
        cpu_name: cpu_name(),
        memory_total,
        memory_used,
        disks: disks(),
        gpus: gpus(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_resources_collect_returns_basic_info() {
        let r = collect().unwrap();
        assert!(r.memory_total > 0, "应能读取内存总量");
        assert!(r.memory_used <= r.memory_total);
        assert!(r.cpu_usage >= 0.0 && r.cpu_usage <= 100.0);
        assert!(!r.disks.is_empty(), "应至少检测到一个固定磁盘");
        assert!(!r.cpu_name.is_empty());
    }
}
