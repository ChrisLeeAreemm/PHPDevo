//! 全局独占操作闸门（跨模块互斥）。
//!
//! 设计目标：
//! - 备份/恢复、创建项目、环境迁移、Composer、运行时安装/卸载/导入、服务启停、站点/项目变更、
//!   PHP 扩展变更等「会修改环境状态」的操作，同一时刻只允许一个执行，避免并发修改配置、数据库或
//!   文件造成不一致（例如恢复期间其它页面启动数据库/写入站点）。
//! - 只读操作（列表、状态、预检、查看日志/配置等）不占用闸门。
//! - RAII：`try_acquire` 返回 `OpGuard`，Drop 时释放。调用方应在阻塞线程（`commands::blocking`
//!   闭包）内获取并持有，确保即使 async 命令的 future 被取消，守卫也会随阻塞任务结束而释放。
//! - 本闸门只负责「跨模块互斥」；模块内同类型任务的精细控制（如脚手架的 ACTIVE 快照/取消、
//!   单站点 Composer 并发）仍由各自模块负责。

use std::sync::atomic::{AtomicU8, Ordering};

use crate::error::AppError;

/// 独占操作类型（同时用于冲突提示文案）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OpKind {
    Backup = 1,
    Restore = 2,
    Scaffold = 3,
    Migrate = 4,
    Composer = 5,
    Runtime = 6,
    Service = 7,
    Site = 8,
    PhpExt = 9,
    Database = 10,
    Config = 11,
}

impl OpKind {
    /// 冲突提示中使用的操作名称。
    pub fn label(self) -> &'static str {
        match self {
            OpKind::Backup => "备份",
            OpKind::Restore => "备份恢复",
            OpKind::Scaffold => "创建项目",
            OpKind::Migrate => "环境迁移",
            OpKind::Composer => "Composer 操作",
            OpKind::Runtime => "运行时安装/卸载",
            OpKind::Service => "服务操作",
            OpKind::Site => "站点/项目变更",
            OpKind::PhpExt => "PHP 扩展变更",
            OpKind::Database => "数据库操作",
            OpKind::Config => "配置变更",
        }
    }

    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Option<OpKind> {
        match code {
            1 => Some(OpKind::Backup),
            2 => Some(OpKind::Restore),
            3 => Some(OpKind::Scaffold),
            4 => Some(OpKind::Migrate),
            5 => Some(OpKind::Composer),
            6 => Some(OpKind::Runtime),
            7 => Some(OpKind::Service),
            8 => Some(OpKind::Site),
            9 => Some(OpKind::PhpExt),
            10 => Some(OpKind::Database),
            11 => Some(OpKind::Config),
            _ => None,
        }
    }
}

/// 已获取的独占操作守卫；Drop 时释放闸门。
pub struct OpGuard {
    kind: OpKind,
}

impl OpGuard {
    pub fn kind(&self) -> OpKind {
        self.kind
    }
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        let _ = HOLDER.compare_exchange(self.kind.code(), 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

static HOLDER: AtomicU8 = AtomicU8::new(0);

/// 当前持有闸门的操作类型；空闲返回 `None`。
pub fn busy() -> Option<OpKind> {
    OpKind::from_code(HOLDER.load(Ordering::SeqCst))
}

/// 是否有独占操作正在进行（预检/界面提示用）。
pub fn is_busy() -> bool {
    busy().is_some()
}

/// 尝试获取独占闸门；若被其它操作占用则返回带持有方名称的错误。
pub fn try_acquire(kind: OpKind) -> Result<OpGuard, AppError> {
    match HOLDER.compare_exchange(0, kind.code(), Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => Ok(OpGuard { kind }),
        Err(cur) => Err(AppError::runtime(conflict_message(
            kind,
            OpKind::from_code(cur),
        ))),
    }
}

/// 冲突提示：同类备份/恢复与同类创建项目保持既有文案，其余给出持有方操作名称。
fn conflict_message(requested: OpKind, holder: Option<OpKind>) -> String {
    let Some(holder) = holder else {
        return format!(
            "当前有其它任务正在进行，无法执行{}，请稍后再试",
            requested.label()
        );
    };
    if matches!(holder, OpKind::Backup | OpKind::Restore)
        && matches!(requested, OpKind::Backup | OpKind::Restore)
    {
        return "已有备份或恢复任务正在进行，请等待完成后再试".to_string();
    }
    if holder == OpKind::Scaffold && requested == OpKind::Scaffold {
        return "已有项目创建任务正在进行中，请稍候".to_string();
    }
    format!("当前有正在进行的{}操作，请等待完成后再试", holder.label())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// 闸门是进程级状态，测试需串行。
    fn lock() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn acquire_release_and_same_kind_conflict_message() {
        let _l = lock();
        assert!(!is_busy());
        let g = try_acquire(OpKind::Backup).expect("acquire backup");
        assert_eq!(g.kind(), OpKind::Backup);
        assert!(is_busy());
        assert_eq!(busy(), Some(OpKind::Backup));

        // 同类备份/恢复冲突：沿用既有文案
        let e = try_acquire(OpKind::Restore).err().expect("busy");
        assert_eq!(e.message(), "已有备份或恢复任务正在进行，请等待完成后再试");
        let e2 = try_acquire(OpKind::Backup).err().expect("busy");
        assert_eq!(e2.message(), "已有备份或恢复任务正在进行，请等待完成后再试");

        // 跨模块冲突：提示持有方操作名称
        let e3 = try_acquire(OpKind::Service).err().expect("busy");
        assert_eq!(e3.message(), "当前有正在进行的备份操作，请等待完成后再试");
        let e4 = try_acquire(OpKind::Scaffold).err().expect("busy");
        assert_eq!(e4.message(), "当前有正在进行的备份操作，请等待完成后再试");

        drop(g);
        assert!(!is_busy());
        assert!(busy().is_none());
    }

    #[test]
    fn scaffold_same_kind_conflict_message_and_release_on_panic() {
        let _l = lock();
        let g = try_acquire(OpKind::Scaffold).expect("acquire scaffold");
        let e = try_acquire(OpKind::Scaffold).err().expect("busy");
        assert_eq!(e.message(), "已有项目创建任务正在进行中，请稍候");
        let e2 = try_acquire(OpKind::Site).err().expect("busy");
        assert_eq!(
            e2.message(),
            "当前有正在进行的创建项目操作，请等待完成后再试"
        );

        // panic 展开时守卫 Drop 仍释放闸门
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = g;
            panic!("boom");
        }));
        assert!(res.is_err());
        assert!(!is_busy());
        let g2 = try_acquire(OpKind::Site).expect("re-acquire after panic");
        drop(g2);
    }

    #[test]
    fn every_kind_round_trips() {
        let _l = lock();
        for kind in [
            OpKind::Backup,
            OpKind::Restore,
            OpKind::Scaffold,
            OpKind::Migrate,
            OpKind::Composer,
            OpKind::Runtime,
            OpKind::Service,
            OpKind::Site,
            OpKind::PhpExt,
            OpKind::Database,
            OpKind::Config,
        ] {
            let g = try_acquire(kind).expect("acquire");
            assert_eq!(busy(), Some(kind));
            assert!(!kind.label().is_empty());
            drop(g);
            assert!(!is_busy());
        }
    }
}
