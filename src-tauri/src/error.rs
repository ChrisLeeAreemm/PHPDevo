//! 统一错误类型：`AppError` 序列化为 `{ code, message, detail }` 供前端展示。

use std::fmt;
use std::path::PathBuf;

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

use crate::ports::{humanize, PortDiagnosis};

#[derive(Debug, Clone)]
pub enum ElevatedError {
    Cancelled,
    Failed(String),
    NoResult,
}

#[derive(Debug)]
pub enum AppError {
    Win32 {
        api: String,
        code: u32,
    },
    Io(PathBuf, std::io::Error),
    Runtime(String),
    Port(PortDiagnosis),
    Elevated(ElevatedError),
    Manifest(String),
    /// 用户取消安装（runtime_cancel_install）
    Cancelled,
}

impl AppError {
    pub fn runtime(msg: impl Into<String>) -> Self {
        AppError::Runtime(msg.into())
    }

    pub fn io(path: impl Into<PathBuf>, err: std::io::Error) -> Self {
        AppError::Io(path.into(), err)
    }

    pub fn win32(api: &str, code: u32) -> Self {
        AppError::Win32 {
            api: api.to_string(),
            code,
        }
    }

    /// IPC 错误码。
    pub fn code(&self) -> &'static str {
        match self {
            AppError::Win32 { .. } => "win32.error",
            AppError::Io(..) => "io.error",
            AppError::Runtime(_) => "runtime.error",
            AppError::Port(d) => match d.kind.as_str() {
                "engine_conflict" => "port.engine_conflict",
                _ => "port.in_use",
            },
            AppError::Elevated(ElevatedError::Cancelled) => "elevated.cancelled",
            AppError::Elevated(ElevatedError::Failed(_)) => "elevated.failed",
            AppError::Elevated(ElevatedError::NoResult) => "elevated.no_result",
            AppError::Manifest(_) => "manifest.invalid",
            AppError::Cancelled => "install.cancelled",
        }
    }

    pub fn message(&self) -> String {
        match self {
            AppError::Win32 { api, code } => format!("Windows API {api} 调用失败（错误码 {code}）"),
            AppError::Io(path, err) => {
                if path.as_os_str().is_empty() {
                    format!("文件操作失败：{err}")
                } else {
                    format!("文件操作失败：{}（{}）", path.display(), err)
                }
            }
            AppError::Runtime(msg) => msg.clone(),
            AppError::Port(d) => humanize(d),
            AppError::Elevated(ElevatedError::Cancelled) => "已取消管理员授权".to_string(),
            AppError::Elevated(ElevatedError::Failed(msg)) => format!("管理员操作失败：{msg}"),
            AppError::Elevated(ElevatedError::NoResult) => "管理员操作未返回结果".to_string(),
            AppError::Manifest(msg) => format!("运行时清单错误：{msg}"),
            AppError::Cancelled => "已取消安装".to_string(),
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self {
            AppError::Win32 { api, code } => Some(format!("{api}: {code}")),
            AppError::Io(path, err) => {
                if path.as_os_str().is_empty() {
                    None
                } else {
                    Some(format!("{}: {err}", path.display()))
                }
            }
            AppError::Runtime(_) => None,
            AppError::Port(d) => serde_json::to_string(d).ok(),
            AppError::Elevated(ElevatedError::Failed(msg)) => Some(msg.clone()),
            AppError::Elevated(_) => None,
            AppError::Manifest(_) => None,
            AppError::Cancelled => None,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::Win32 { api, code } => write!(f, "{api} failed (win32 error {code})"),
            AppError::Io(path, err) => write!(f, "{}: {err}", path.display()),
            AppError::Runtime(msg) => write!(f, "{msg}"),
            AppError::Port(d) => write!(f, "{}", humanize(d)),
            AppError::Elevated(ElevatedError::Cancelled) => write!(f, "elevated.cancelled"),
            AppError::Elevated(ElevatedError::Failed(msg)) => write!(f, "elevated.failed: {msg}"),
            AppError::Elevated(ElevatedError::NoResult) => write!(f, "elevated.no_result"),
            AppError::Manifest(msg) => write!(f, "manifest: {msg}"),
            AppError::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for AppError {}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut st = serializer.serialize_struct("AppErrorPayload", 3)?;
        st.serialize_field("code", self.code())?;
        st.serialize_field("message", &self.message())?;
        st.serialize_field("detail", &self.detail())?;
        st.end()
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::Io(PathBuf::new(), e)
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError::Runtime(format!("JSON 解析失败：{e}"))
    }
}

impl From<tera::Error> for AppError {
    fn from(e: tera::Error) -> Self {
        AppError::Runtime(format!("模板渲染失败：{e}"))
    }
}

impl From<zip::result::ZipError> for AppError {
    fn from(e: zip::result::ZipError) -> Self {
        AppError::Runtime(format!("压缩包处理失败：{e}"))
    }
}

#[cfg(windows)]
impl From<windows::core::Error> for AppError {
    fn from(e: windows::core::Error) -> Self {
        let raw = e.code().0 as u32;
        let code = if raw & 0xFFFF_0000 == 0x8007_0000 {
            raw & 0xFFFF
        } else {
            raw
        };
        AppError::Win32 {
            api: "Win32".into(),
            code,
        }
    }
}

/// 兼容未使用 cfg 的测试/文档构建。
#[allow(dead_code)]
pub fn _io_err(path: &str, e: std::io::Error) -> AppError {
    AppError::io(path, e)
}
