//! B6 一键创建框架项目：框架目录、预检、Composer/PHP 执行器、配置写入、编排与命令。
//!
//! 模块边界：
//! - `catalog`：框架静态目录与国内镜像源计划（纯数据/纯函数）
//! - `preflight`：无副作用的规范化与校验（预检/执行共用同一份计划）
//! - `writers`：`.env`、Composer 镜像配置、Webman 端口改写、脱敏等纯函数
//! - `runner`：Composer / PHP CLI 子进程执行（流式输出、取消、超时、Job 清理）
//! - `frameworks`：三框架（Laravel / ThinkPHP / Webman）安装与配置步骤
//! - `service`：暂存目录、阶段推进、提升、清理、数据库、站点/CLI 登记、报告
//! - `log`：构建输出行的语义分类（信息/进度/下载/安装/配置/成功/提醒/警告/错误/失败）

pub mod catalog;
pub mod frameworks;
pub mod log;
pub mod preflight;
pub mod runner;
pub mod service;
pub mod writers;

use serde::{Deserialize, Serialize};

use crate::sites::Site;

pub use catalog::{framework_by_id, framework_specs, mirror_plan, FrameworkDef, FrameworkKind};
pub use frameworks::RealOps;
pub use log::{classify_line, OutputTag, ScaffoldLogLine};
pub use preflight::{
    preflight, CheckItem, FixAction, NormalizedPlan, ScaffoldIssue, ScaffoldPreflight,
    ScaffoldRequest,
};
pub use service::{DbReport, MirrorAttempt, PhaseResult, ScaffoldReport, TASK_DONE, TASK_FAILED};

// ---- 阶段常量（进度事件 phase）----
pub const PHASE_PREPARE: &str = "prepare";
pub const PHASE_OBTAIN: &str = "obtain";
pub const PHASE_CONFIGURE: &str = "configure";
pub const PHASE_DATABASE: &str = "database";
pub const PHASE_PROMOTE: &str = "promote";
pub const PHASE_REGISTER: &str = "register";
pub const PHASE_FINALIZE: &str = "finalize";

/// 阶段中文名（结果面板/错误文案使用）。
pub fn phase_label(phase: &str) -> &'static str {
    match phase {
        PHASE_PREPARE => "准备",
        PHASE_OBTAIN => "获取项目骨架",
        PHASE_CONFIGURE => "写入配置",
        PHASE_DATABASE => "创建数据库",
        PHASE_PROMOTE => "移动到位",
        PHASE_REGISTER => "登记站点/项目",
        PHASE_FINALIZE => "收尾",
        TASK_DONE => "完成",
        TASK_FAILED => "失败",
        "cancelled" => "已取消",
        _ => "处理中",
    }
}

/// 进度事件负载（`scaffold://progress`）。
#[derive(Clone, Debug, Serialize)]
pub struct ScaffoldProgress {
    pub task_id: String,
    /// prepare | obtain | configure | database | promote | register | finalize | done | failed | cancelled
    pub phase: String,
    pub percent: Option<u8>,
    pub message: String,
}

/// 流式输出事件负载（`scaffold://output`）。
#[derive(Clone, Debug, Serialize)]
pub struct ScaffoldOutput {
    pub task_id: String,
    /// out | err（原始输出流；仅作诊断，不再用来判断是否为错误）
    pub stream: String,
    /// 语义标签（进度/下载/安装/警告/错误/失败…），前端据此显示状态徽标
    pub tag: OutputTag,
    pub line: String,
}

/// 当前任务快照（`scaffold_task` 恢复用）。
#[derive(Clone, Debug, Serialize)]
pub struct ScaffoldTaskSnapshot {
    pub task_id: String,
    pub phase: String,
    pub percent: Option<u8>,
    pub message: String,
    pub status: String,
    /// 任务开始时间（Unix 毫秒），前端恢复进行中任务时据此修正已用时
    pub started_at_ms: u64,
    pub request: ScaffoldTaskRequest,
    /// 快照日志尾部（带语义标签，前端恢复时直接按标签渲染）
    pub log_tail: Vec<ScaffoldLogLine>,
    /// 任务结束后的完整报告（页面刷新/重载后恢复终态用）
    pub report: Option<service::ScaffoldReport>,
}

/// 任务快照中回显给前端的请求（脱敏，不含密码）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScaffoldTaskRequest {
    pub framework: String,
    pub name: String,
    pub php_version: String,
    pub root: String,
    pub host: Option<String>,
    pub listen_port: Option<u16>,
    pub mirror: String,
    /// 规范化计划中的「是否创建数据库」（前端刷新后恢复任务时用于决定是否展示数据库阶段）
    pub create_database: bool,
}

/// 取消结果（`scaffold_cancel`）。
#[derive(Clone, Debug, Serialize)]
pub struct ScaffoldCancelResult {
    pub ok: bool,
    pub message: String,
}

/// 统一的前端可见 `Site` 复用（仅用于报告类型文档化）。
#[allow(dead_code)]
pub type ScaffoldSite = Site;

/// 单测互斥：`service` 的 ACTIVE 任务状态是进程级静态，测试并行会互相干扰；
/// 涉及 `preflight` / `execute` / `ACTIVE` 的测试统一先获取该锁。
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
