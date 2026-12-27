//! 端口诊断：GetExtendedTcpTable + IsProcessInJob + QueryFullProcessImageNameW。
//! 禁止 TcpListener::bind 探测与解析 netstat 文本。

use std::net::Ipv6Addr;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
    TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::engine::EngineKind;
use crate::error::AppError;
use crate::state::AppState;
use crate::supervisor::job::JobHandle;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortOwner {
    pub pid: u32,
    pub process_name: String,
    pub image_path: Option<String>,
    pub managed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortInfo {
    pub port: u16,
    pub family: u8,
    pub local_addr: String,
    pub state: String,
    pub owner: PortOwner,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortDiagnosis {
    pub port: u16,
    pub component: String,
    pub owner: PortOwner,
    /// `managed` | `in_use` | `engine_conflict`
    pub kind: String,
    /// 端口是否位于系统保留/排除端口段（Hyper-V / WinNAT）
    pub excluded: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequiredPort {
    pub component: String,
    pub port: u16,
}

impl PortDiagnosis {
    pub fn engine_conflict(other: EngineKind, wanted: EngineKind) -> Self {
        let message = format!(
            "{} 正在运行，{} 与 {} 互斥：请先停止 {} 后再启动 {}。",
            other.label(),
            other.label(),
            wanted.label(),
            other.label(),
            wanted.label()
        );
        PortDiagnosis {
            port: 0,
            component: "engine".to_string(),
            owner: PortOwner {
                pid: 0,
                process_name: other.exe_name().to_string(),
                image_path: None,
                managed: true,
            },
            kind: "engine_conflict".to_string(),
            excluded: false,
            message,
        }
    }
}

pub fn list_listeners(jobs: &[Arc<JobHandle>]) -> Result<Vec<PortInfo>, AppError> {
    let mut v = list_tcp(2u32, jobs)?; // AF_INET
    v.extend(list_tcp(23u32, jobs)?); // AF_INET6
    Ok(v)
}

fn list_tcp(af: u32, jobs: &[Arc<JobHandle>]) -> Result<Vec<PortInfo>, AppError> {
    let mut size = 0u32;
    // 第一次调用取所需缓冲区大小；返回非 0 是预期（ERROR_INSUFFICIENT_BUFFER）
    unsafe {
        GetExtendedTcpTable(None, &mut size, false, af, TCP_TABLE_OWNER_PID_LISTENER, 0);
    }
    if size == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u8; size as usize + 16];
    let mut size2 = buf.len() as u32;
    let rc = unsafe {
        GetExtendedTcpTable(
            Some(buf.as_mut_ptr() as *mut _),
            &mut size2,
            false,
            af,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if rc != ERROR_SUCCESS.0 {
        return Err(AppError::win32("GetExtendedTcpTable", rc));
    }

    let mut out = Vec::new();
    unsafe {
        if af == 2 {
            let t = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
            let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
            for r in rows {
                out.push(PortInfo {
                    port: u16::from_be((r.dwLocalPort & 0xFFFF) as u16),
                    family: 4,
                    local_addr: ipv4_str(r.dwLocalAddr),
                    state: tcp_state_name(r.dwState).to_string(),
                    owner: owner_of(r.dwOwningPid, jobs),
                });
            }
        } else {
            let t = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
            let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
            for r in rows {
                out.push(PortInfo {
                    port: u16::from_be((r.dwLocalPort & 0xFFFF) as u16),
                    family: 6,
                    local_addr: ipv6_str(&r.ucLocalAddr),
                    state: tcp_state_name(r.dwState).to_string(),
                    owner: owner_of(r.dwOwningPid, jobs),
                });
            }
        }
    }
    Ok(out)
}

fn owner_of(pid: u32, jobs: &[Arc<JobHandle>]) -> PortOwner {
    if pid == 0 || pid == 4 {
        return PortOwner {
            pid,
            process_name: "System".into(),
            image_path: None,
            managed: false,
        };
    }
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => {
            let image = image_path_of(h).ok();
            let name = image
                .as_ref()
                .and_then(|p| Path::new(p).file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown".into());
            // 识别孙进程：IsProcessInJob（nginx worker / php-cgi 等）
            let managed = jobs.iter().any(|j| j.contains(h));
            unsafe {
                let _ = CloseHandle(h);
            }
            PortOwner {
                pid,
                process_name: name,
                image_path: image,
                managed,
            }
        }
        Err(_) => PortOwner {
            pid,
            process_name: "unknown".into(),
            image_path: None,
            managed: false,
        },
    }
}

fn image_path_of(h: HANDLE) -> Result<String, AppError> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .map_err(|e| AppError::win32("QueryFullProcessImageNameW", e.code().0 as u32))?;
    }
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

fn tcp_state_name(s: u32) -> &'static str {
    match s {
        1 => "CLOSED",
        2 => "LISTEN",
        3 => "SYN_SENT",
        4 => "SYN_RCVD",
        5 => "ESTABLISHED",
        6 => "FIN_WAIT1",
        7 => "FIN_WAIT2",
        8 => "CLOSE_WAIT",
        9 => "CLOSING",
        10 => "LAST_ACK",
        11 => "TIME_WAIT",
        12 => "DELETE_TCB",
        _ => "OTHER",
    }
}

fn ipv4_str(a: u32) -> String {
    a.to_ne_bytes()
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join(".")
}

fn ipv6_str(a: &[u8; 16]) -> String {
    Ipv6Addr::from(*a).to_string()
}

/// 解析 `netsh int ipv4 show excludedportrange protocol=tcp` 输出中的保留端口段。
/// 输出随系统语言变化，但端口段行始终是两个十进制数字，按数字行解析即可。
fn parse_excluded_ranges(text: &str) -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let nums: Vec<u32> = line
            .split_whitespace()
            .filter_map(|t| t.parse::<u32>().ok())
            .collect();
        if nums.len() == 2 {
            let (a, b) = (nums[0], nums[1]);
            if a >= 1 && b >= a && b <= 65535 {
                out.push((a as u16, b as u16));
            }
        }
    }
    out
}

pub fn excluded_port_ranges() -> &'static Vec<(u16, u16)> {
    static CACHE: OnceLock<Vec<(u16, u16)>> = OnceLock::new();
    CACHE.get_or_init(|| {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            match std::process::Command::new("netsh")
                .args(["int", "ipv4", "show", "excludedportrange", "protocol=tcp"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.stdout);
                    parse_excluded_ranges(&text)
                }
                Err(_) => Vec::new(),
            }
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    })
}

fn port_excluded(port: u16, ranges: &[(u16, u16)]) -> bool {
    ranges.iter().any(|(a, b)| port >= *a && port <= *b)
}

/// 针对给定端口列表生成诊断（只返回被占用的端口）。
pub fn diagnose_with(listeners: &[PortInfo], required: &[RequiredPort]) -> Vec<PortDiagnosis> {
    let mut out = Vec::new();
    let ranges = excluded_port_ranges();
    for req in required {
        // 同一端口可能同时有 IPv4 与 IPv6 监听，优先取 IPv4 记录
        let hit = listeners
            .iter()
            .find(|l| l.port == req.port && l.family == 4)
            .or_else(|| listeners.iter().find(|l| l.port == req.port));
        let Some(info) = hit else { continue };
        let managed = info.owner.managed;
        let mut d = PortDiagnosis {
            port: req.port,
            component: req.component.clone(),
            owner: info.owner.clone(),
            kind: if managed {
                "managed".into()
            } else {
                "in_use".into()
            },
            excluded: port_excluded(req.port, ranges),
            message: String::new(),
        };
        d.message = humanize(&d);
        out.push(d);
    }
    out
}

pub fn diagnose(state: &AppState, required: &[RequiredPort]) -> Vec<PortDiagnosis> {
    let jobs = state.job_handles();
    let listeners = match list_listeners(&jobs) {
        Ok(l) => l,
        Err(_) => return Vec::new(),
    };
    diagnose_with(&listeners, required)
}

/// 可读冲突文案（8.5）。
pub fn humanize(d: &PortDiagnosis) -> String {
    if d.kind == "engine_conflict" {
        return d.message.clone();
    }
    let n = d.owner.process_name.to_lowercase();
    if d.owner.managed {
        return format!(
            "端口 {} 已被 PHPDevo 管理的 {} (PID {}) 占用，属正常状态；如需释放请先停止该服务。",
            d.port, n, d.owner.pid
        );
    }
    let excluded_note = if d.excluded {
        " 该端口位于系统保留端口段（Hyper-V/WinNAT），可用 `netsh int ipv4 show excludedportrange protocol=tcp` 查看，建议改用其它端口（如 8088）。"
    } else {
        ""
    };
    match n.as_str() {
        "system" => format!(
            "端口 {} 被 System (PID 4) 占用：通常是 IIS/W3SVC、HTTP.sys 或 SQL Server。可在「服务」中停用 World Wide Web 发布服务，或以管理员执行 `net stop http` 临时释放；若仍失败，可能是 Hyper-V/WinNAT 保留端口段，用 `netsh int ipv4 show excludedportrange protocol=tcp` 查看。{}",
            d.port, excluded_note
        ),
        "httpd.exe" => format!(
            "端口 {} 被其它 Apache (PID {}) 占用，可能来自 XAMPP/WampServer 等已安装服务；请在 services.msc 中停止对应服务。{}",
            d.port, d.owner.pid, excluded_note
        ),
        "mysqld.exe" | "mariadbd.exe" => format!(
            "端口 {} 被已安装的 MySQL/MariaDB 服务 (PID {}) 占用；请停止该服务或在设置中改用其它端口。{}",
            d.port, d.owner.pid, excluded_note
        ),
        "vmware-hostd.exe" => format!(
            "端口 {} 被 VMware Workstation (PID {}) 占用；可在 VMware 设置中关闭「共享虚拟机」或更改其 443 端口。{}",
            d.port, d.owner.pid, excluded_note
        ),
        "w3wp.exe" | "svchost.exe" => format!(
            "端口 {} 被 IIS/Windows 服务 (PID {}) 占用；请在「启用或关闭 Windows 功能」中关闭 IIS，或 `net stop w3svc`。{}",
            d.port, d.owner.pid, excluded_note
        ),
        _ => format!(
            "端口 {} 被进程 {} (PID {}, {}) 占用，请关闭该程序或更改端口。{}",
            d.port,
            d.owner.process_name,
            d.owner.pid,
            d.owner.image_path.as_deref().unwrap_or("路径未知"),
            excluded_note
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_netsh_output() {
        let text = "\r\nProtocol tcp Port Exclusion Ranges\r\n\r\nStart Port    End Port\r\n----------    --------\r\n     50000       50059     *\r\n      8080        8080\r\n\r\n* - Administered port exclusions.\r\n";
        let r = parse_excluded_ranges(text);
        assert_eq!(r, vec![(50000, 50059), (8080, 8080)]);
    }

    #[test]
    fn humanize_messages() {
        let d = PortDiagnosis {
            port: 80,
            component: "engine".into(),
            owner: PortOwner {
                pid: 4,
                process_name: "System".into(),
                image_path: None,
                managed: false,
            },
            kind: "in_use".into(),
            excluded: false,
            message: String::new(),
        };
        assert!(humanize(&d).contains("System (PID 4)"));
        let d2 = PortDiagnosis {
            port: 9083,
            component: "php:8.3".into(),
            owner: PortOwner {
                pid: 123,
                process_name: "php-cgi.exe".into(),
                image_path: None,
                managed: true,
            },
            kind: "managed".into(),
            excluded: false,
            message: String::new(),
        };
        assert!(humanize(&d2).contains("正常状态"));
    }

    #[test]
    fn diagnose_picks_occupied() {
        let listeners = vec![PortInfo {
            port: 3306,
            family: 4,
            local_addr: "127.0.0.1".into(),
            state: "LISTEN".into(),
            owner: PortOwner {
                pid: 999,
                process_name: "mysqld.exe".into(),
                image_path: None,
                managed: false,
            },
        }];
        let req = vec![
            RequiredPort {
                component: "mysql".into(),
                port: 3306,
            },
            RequiredPort {
                component: "redis".into(),
                port: 6379,
            },
        ];
        let d = diagnose_with(&listeners, &req);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].component, "mysql");
        assert!(d[0].message.contains("MySQL/MariaDB"));
    }
}
