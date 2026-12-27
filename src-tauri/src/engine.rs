//! 引擎互斥状态机：Nginx 与 Apache 不能同时运行（与端口无关的架构约束）。

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::ports::PortDiagnosis;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Nginx,
    Apache,
}

impl EngineKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nginx => "Nginx",
            Self::Apache => "Apache",
        }
    }

    /// 与 manifest 中运行时 id 对应。
    pub fn runtime_id(self) -> &'static str {
        match self {
            Self::Nginx => "nginx",
            Self::Apache => "apache",
        }
    }

    pub fn exe_name(self) -> &'static str {
        match self {
            Self::Nginx => "nginx.exe",
            Self::Apache => "httpd.exe",
        }
    }

    pub fn service_name(self) -> &'static str {
        match self {
            Self::Nginx => crate::constants::SYSTEM_SERVICE_NAMES[0].1,
            Self::Apache => crate::constants::SYSTEM_SERVICE_NAMES[1].1,
        }
    }

    pub fn from_service_name(name: &str) -> Option<Self> {
        match name {
            "PHPDevoNginx" => Some(Self::Nginx),
            "PHPDevoApache" => Some(Self::Apache),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "nginx" => Some(Self::Nginx),
            "apache" => Some(Self::Apache),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct EngineSlot(Mutex<Option<EngineKind>>);

impl EngineSlot {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// 引擎进程启动前调用：槽位为空或已是同一引擎 → 成功；被其它引擎占用 → 冲突。
    pub fn acquire(&self, kind: EngineKind) -> Result<(), AppError> {
        let mut g = self.0.lock();
        match *g {
            Some(k) if k == kind => Ok(()),
            Some(other) => Err(AppError::Port(PortDiagnosis::engine_conflict(other, kind))),
            None => {
                *g = Some(kind);
                Ok(())
            }
        }
    }

    pub fn release(&self, kind: EngineKind) {
        let mut g = self.0.lock();
        if *g == Some(kind) {
            *g = None;
        }
    }

    pub fn current(&self) -> Option<EngineKind> {
        *self.0.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_slot_is_mutually_exclusive() {
        let slot = EngineSlot::new();
        assert_eq!(slot.current(), None);
        assert!(slot.acquire(EngineKind::Nginx).is_ok());
        assert!(slot.acquire(EngineKind::Nginx).is_ok());
        let err = slot.acquire(EngineKind::Apache).unwrap_err();
        match err {
            AppError::Port(d) => {
                assert_eq!(d.kind, "engine_conflict");
                assert!(d.message.contains("Nginx"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        slot.release(EngineKind::Apache); // 不是当前引擎，不释放
        assert_eq!(slot.current(), Some(EngineKind::Nginx));
        slot.release(EngineKind::Nginx);
        assert_eq!(slot.current(), None);
        assert!(slot.acquire(EngineKind::Apache).is_ok());
    }
}
