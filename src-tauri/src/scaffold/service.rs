//! 创建项目编排：互斥任务、暂存目录、阶段推进、提升、清理、报告与取消。
//! 真实进程/数据库/站点登记由 `frameworks::RealOps` 实现；单测使用桩实现覆盖失败/取消/部分成功路径。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::sites::Site;
use crate::state::AppState;

use super::catalog::{framework_by_id, FrameworkDef};
use super::preflight::{
    preflight, NormalizedPlan, ScaffoldIssue, ScaffoldPreflight, ScaffoldRequest,
};
use super::{
    classify_line, phase_label, OutputTag, ScaffoldLogLine, ScaffoldOutput, ScaffoldProgress,
    ScaffoldTaskRequest, ScaffoldTaskSnapshot, PHASE_CONFIGURE, PHASE_DATABASE, PHASE_FINALIZE,
    PHASE_OBTAIN, PHASE_PREPARE, PHASE_PROMOTE, PHASE_REGISTER,
};

pub const TASK_DONE: &str = "done";
pub const TASK_FAILED: &str = "failed";
pub const TASK_CANCELLED: &str = "cancelled";

const LOG_CAP: usize = 500;
const SNAPSHOT_LOG_CAP: usize = 120;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct DbReport {
    pub engine: String,
    pub name: String,
    /// 是否原本已存在（None = 未检查）
    pub existed: Option<bool>,
    pub created: bool,
    /// None = 不适用（如 ThinkPHP 不执行迁移）
    pub migrated: Option<bool>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhaseResult {
    pub phase: String,
    pub ok: bool,
    pub message: String,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct MirrorAttempt {
    pub mirror: String,
    pub name: String,
    pub ok: bool,
    pub message: String,
}

/// 创建结果报告（`scaffold_create` 返回值）。
#[derive(Clone, Debug, Default, Serialize)]
pub struct ScaffoldReport {
    pub ok: bool,
    pub partial: bool,
    pub cancelled: bool,
    pub task_id: String,
    pub framework: String,
    pub framework_name: String,
    pub site: Option<Site>,
    pub is_cli: bool,
    pub root: String,
    pub url: Option<String>,
    pub database: Option<DbReport>,
    pub phases: Vec<PhaseResult>,
    pub warnings: Vec<String>,
    pub failed_phase: Option<String>,
    pub message: String,
    pub log_tail: String,
    pub cleanup_note: Option<String>,
    pub attempts: Vec<MirrorAttempt>,
    pub issues: Vec<ScaffoldIssue>,
    /// 项目目录当前是否存在（`root` 只在 promote 之后才落到最终位置；失败时前端据此显示「打开目录」）
    pub root_exists: bool,
    /// 部分成功时供前端预填「新建站点」
    pub suggested_host: Option<String>,
    pub suggested_php: Option<String>,
}

// ---------------------------------------------------------------------------
// 执行器抽象（真实实现见 frameworks::RealOps；测试用桩实现）
// ---------------------------------------------------------------------------

type SayFn = Arc<dyn Fn(String) + Send + Sync>;
type LineFn = Arc<dyn Fn(&str, &str) + Send + Sync>;
type AttemptFn = Arc<dyn Fn(MirrorAttempt) + Send + Sync>;

#[derive(Clone, Debug, Default)]
pub struct DbState {
    pub engine: String,
    pub name: String,
    /// 本次是否新建（仅当 `existed == Some(false)` 时为 true；未知时为 false，避免误报「已创建」）
    pub created: bool,
    /// 创建前库是否已存在；None = 未能确认（预检/查询失败）
    pub existed: Option<bool>,
    pub started_by_task: bool,
}

#[derive(Clone, Debug)]
pub struct Registration {
    pub site: Site,
    pub url: String,
    pub is_cli: bool,
}

#[derive(Clone, Debug)]
pub enum OpError {
    Cancelled,
    Failed { message: String, detail: String },
}

impl OpError {
    pub fn failed(message: impl Into<String>) -> Self {
        OpError::Failed {
            message: message.into(),
            detail: String::new(),
        }
    }
    pub fn detailed(message: impl Into<String>, detail: impl Into<String>) -> Self {
        OpError::Failed {
            message: message.into(),
            detail: detail.into(),
        }
    }
    pub fn message(&self) -> String {
        match self {
            OpError::Cancelled => "已取消".to_string(),
            OpError::Failed { message, .. } => message.clone(),
        }
    }
    pub fn detail(&self) -> String {
        match self {
            OpError::Cancelled => String::new(),
            OpError::Failed { detail, .. } => detail.clone(),
        }
    }
}

/// 进度与输出回调集合（线程安全、可克隆，供子进程线程调用）。
#[derive(Clone)]
pub struct Sink {
    pub say: SayFn,
    pub line: LineFn,
    pub attempt: AttemptFn,
}

pub struct OpCtx<'a> {
    pub plan: &'a NormalizedPlan,
    pub def: &'static FrameworkDef,
    /// 暂存父目录（`<parent>/.phpdevo-staging-<task>`）
    pub staging_parent: &'a Path,
    /// 暂存项目目录（`staging_parent/<slug>`）
    pub staging_proj: &'a Path,
    /// 任务私有 COMPOSER_HOME（`<cache>/scaffold-composer-home/<task>`）
    pub composer_home: &'a Path,
    pub cancel: Arc<AtomicBool>,
    pub sink: Sink,
}

pub trait ScaffoldOps {
    /// 获取项目骨架（Composer create-project；自动镜像模式下负责回退与 attempts 记录）。
    fn install(&self, ctx: &OpCtx) -> Result<(), OpError>;
    /// 写入配置（.env / APP_KEY / Webman 端口）。
    fn configure(&self, ctx: &OpCtx) -> Result<(), OpError>;
    /// 创建数据库（按需启动数据库并记录初态）。未建库时返回 Ok(None)。
    fn database(&self, ctx: &OpCtx) -> Result<Option<DbState>, OpError>;
    /// 数据库迁移（Laravel 返回 Some(true/false)；ThinkPHP/Webman 返回 None）。
    fn migrate(&self, ctx: &OpCtx, db: &DbState) -> Result<Option<bool>, OpError>;
    /// 恢复数据库初态（若由本任务启动则停止）。
    fn finish_database(&self, ctx: &OpCtx, db: &DbState);
    /// 登记站点或 CLI 项目（复用现有站点/项目登记逻辑）。
    fn register(&self, ctx: &OpCtx, final_root: &Path) -> Result<Registration, OpError>;
}

// ---------------------------------------------------------------------------
// 任务状态（进程内互斥 + 页面恢复快照 + 取消标志）
// ---------------------------------------------------------------------------

struct ActiveTask {
    task_id: String,
    phase: String,
    percent: Option<u8>,
    message: String,
    status: String,
    started_at_ms: u64,
    request: ScaffoldTaskRequest,
    log_tail: VecDeque<ScaffoldLogLine>,
    cancel: Arc<AtomicBool>,
    report: Option<ScaffoldReport>,
}

static ACTIVE: Mutex<Option<ActiveTask>> = Mutex::new(None);
static TASK_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn new_task_id() -> String {
    let seq = TASK_SEQ.fetch_add(1, Ordering::SeqCst);
    format!("sc-{}-{seq}", now_millis())
}

/// 是否有创建任务正在运行（预检提示用）。
pub fn is_busy() -> bool {
    ACTIVE
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|t| t.status == "running"))
        .unwrap_or(false)
}

/// 请求取消当前任务（task_id 必须匹配且处于运行中；进入「移动到位 / 登记 / 收尾」阶段后不可取消）。
pub fn request_cancel(task_id: &str) -> Result<String, AppError> {
    let g = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(t) = g.as_ref() else {
        return Err(AppError::runtime("当前没有正在进行的创建任务"));
    };
    if !task_id.is_empty() && t.task_id != task_id {
        return Err(AppError::runtime("任务已结束或任务标识不匹配"));
    }
    if t.status != "running" {
        return Err(AppError::runtime("任务已结束，无法取消"));
    }
    // 与前端按钮禁用语义一致：进入移动/登记/收尾阶段后执行层忽略取消，这里直接拒绝
    if matches!(
        t.phase.as_str(),
        PHASE_PROMOTE | PHASE_REGISTER | PHASE_FINALIZE | TASK_DONE | TASK_FAILED | TASK_CANCELLED
    ) {
        return Err(AppError::runtime(
            "当前阶段不可取消：项目正在移动到位或登记站点/项目，请等待完成",
        ));
    }
    t.cancel.store(true, Ordering::SeqCst);
    Ok("已请求取消，当前步骤结束后停止".to_string())
}

/// 当前/最近任务快照（页面刷新后恢复用）。
pub fn snapshot() -> Option<ScaffoldTaskSnapshot> {
    let g = ACTIVE.lock().ok()?;
    let t = g.as_ref()?;
    Some(ScaffoldTaskSnapshot {
        task_id: t.task_id.clone(),
        phase: t.phase.clone(),
        percent: t.percent,
        message: t.message.clone(),
        status: t.status.clone(),
        started_at_ms: t.started_at_ms,
        request: t.request.clone(),
        log_tail: t.log_tail.iter().cloned().collect(),
        report: t.report.clone(),
    })
}

fn active_set(phase: &str, percent: Option<u8>, message: &str) {
    if let Ok(mut g) = ACTIVE.lock() {
        if let Some(t) = g.as_mut() {
            t.phase = phase.to_string();
            t.percent = percent;
            t.message = message.to_string();
        }
    }
}

fn active_log(entry: &ScaffoldLogLine) {
    if let Ok(mut g) = ACTIVE.lock() {
        if let Some(t) = g.as_mut() {
            t.log_tail.push_back(entry.clone());
            while t.log_tail.len() > SNAPSHOT_LOG_CAP {
                t.log_tail.pop_front();
            }
        }
    }
}

fn active_finish(status: &str, phase: &str, message: &str) {
    if let Ok(mut g) = ACTIVE.lock() {
        if let Some(t) = g.as_mut() {
            t.status = status.to_string();
            t.phase = phase.to_string();
            t.percent = if status == TASK_DONE { Some(100) } else { None };
            t.message = message.to_string();
        }
    }
}

// ---------------------------------------------------------------------------
// 共享跟踪器
// ---------------------------------------------------------------------------

struct Shared {
    task_id: String,
    phase: String,
    log: VecDeque<ScaffoldLogLine>,
    attempts: Vec<MirrorAttempt>,
    secret: String,
    progress: Option<Arc<dyn Fn(ScaffoldProgress) + Send + Sync>>,
    output: Option<Arc<dyn Fn(ScaffoldOutput) + Send + Sync>>,
}

fn make_sink(shared: Arc<Mutex<Shared>>) -> Sink {
    let say_shared = shared.clone();
    let say = Arc::new(move |msg: String| {
        let (phase, task_id, cb) = {
            let s = say_shared.lock().unwrap_or_else(|e| e.into_inner());
            (s.phase.clone(), s.task_id.clone(), s.progress.clone())
        };
        active_set(&phase, None, &msg);
        if let Some(cb) = cb {
            cb(ScaffoldProgress {
                task_id,
                phase,
                percent: None,
                message: msg,
            });
        }
    });
    let line_shared = shared.clone();
    let line = Arc::new(move |stream: &str, raw: &str| {
        let mut s = line_shared.lock().unwrap_or_else(|e| e.into_inner());
        // 先对原文脱敏（避免密码被 ANSI 颜色码拆开后漏脱敏），再清洗 ANSI，最后按语义分类
        let clean = super::writers::redact_secrets(raw, &[s.secret.as_str()]);
        let clean = super::log::strip_ansi(&clean);
        let tag = classify_line(stream, &clean);
        let entry = ScaffoldLogLine {
            tag,
            text: clean.clone(),
        };
        s.log.push_back(entry.clone());
        while s.log.len() > LOG_CAP {
            s.log.pop_front();
        }
        let task_id = s.task_id.clone();
        let cb = s.output.clone();
        active_log(&entry);
        drop(s);
        if let Some(cb) = cb {
            cb(ScaffoldOutput {
                task_id,
                stream: stream.to_string(),
                tag,
                line: clean,
            });
        }
    });
    let attempt_shared = shared.clone();
    let attempt = Arc::new(move |a: MirrorAttempt| {
        let msg = if a.ok {
            format!("{}镜像获取成功", a.name)
        } else if a.message.is_empty() {
            format!("{}镜像获取失败", a.name)
        } else {
            format!("{}镜像获取失败（{}）", a.name, a.message)
        };
        let (phase, task_id, cb) = {
            let mut s = attempt_shared.lock().unwrap_or_else(|e| e.into_inner());
            s.attempts.push(a);
            (s.phase.clone(), s.task_id.clone(), s.progress.clone())
        };
        active_set(&phase, None, &msg);
        if let Some(cb) = cb {
            cb(ScaffoldProgress {
                task_id,
                phase,
                percent: None,
                message: msg,
            });
        }
    });
    Sink { say, line, attempt }
}

/// 把错误详情行写入日志环形缓冲，并同步发出 `scaffold://output` 事件（让前端实时/结果页都能看到）。
/// 这些行来自失败详情（`OpError::Failed.detail` / 超时尾部），语义上就是错误，统一标记 `Error`。
fn push_detail_line(shared: &Arc<Mutex<Shared>>, secret: &str, raw: &str) {
    let clean = super::writers::redact_secrets(raw, &[secret]);
    let clean = super::log::strip_ansi(&clean);
    let entry = ScaffoldLogLine {
        tag: OutputTag::Error,
        text: clean.clone(),
    };
    let (task_id, cb) = {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.log.push_back(entry);
        while s.log.len() > LOG_CAP {
            s.log.pop_front();
        }
        (s.task_id.clone(), s.output.clone())
    };
    if let Some(cb) = cb {
        cb(ScaffoldOutput {
            task_id,
            stream: "err".to_string(),
            tag: OutputTag::Error,
            line: clean,
        });
    }
}

fn emit_phase(shared: &Arc<Mutex<Shared>>, task_id: &str, phase: &str, message: &str) {
    {
        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
        s.phase = phase.to_string();
        if let Some(cb) = s.progress.clone() {
            drop(s);
            cb(ScaffoldProgress {
                task_id: task_id.to_string(),
                phase: phase.to_string(),
                percent: None,
                message: message.to_string(),
            });
        }
    }
    active_set(phase, None, message);
}

fn log_tail(shared: &Arc<Mutex<Shared>>, max_lines: usize) -> String {
    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
    let lines: Vec<&ScaffoldLogLine> = s.log.iter().collect();
    let skip = lines.len().saturating_sub(max_lines);
    lines[skip..]
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn attempts_of(shared: &Arc<Mutex<Shared>>) -> Vec<MirrorAttempt> {
    shared
        .lock()
        .map(|s| s.attempts.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 预检失败的报告
// ---------------------------------------------------------------------------

fn preflight_failure_report(pre: &ScaffoldPreflight, task_id: &str) -> ScaffoldReport {
    let def = framework_by_id(&pre.normalized.framework);
    let first = pre
        .issues
        .iter()
        .find(|i| i.level == "error")
        .map(|i| i.message.clone())
        .unwrap_or_else(|| "预检未通过".to_string());
    ScaffoldReport {
        ok: false,
        partial: false,
        cancelled: false,
        task_id: task_id.to_string(),
        framework: pre.normalized.framework.clone(),
        framework_name: def.map(|d| d.name.to_string()).unwrap_or_default(),
        root: pre.normalized.root.clone(),
        is_cli: def.map(|d| d.kind.as_str() == "cli").unwrap_or(false),
        message: format!("预检未通过：{first}"),
        failed_phase: Some(PHASE_PREPARE.to_string()),
        warnings: pre
            .issues
            .iter()
            .filter(|i| i.level == "warning")
            .map(|i| i.message.clone())
            .collect(),
        issues: pre.issues.clone(),
        suggested_host: pre.normalized.host.clone(),
        suggested_php: Some(pre.normalized.php_version.clone()),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// 执行入口
// ---------------------------------------------------------------------------

fn temp_dir_name(task_id: &str) -> String {
    // task_id 只含安全字符
    format!(".phpdevo-staging-{task_id}")
}

fn cleanup_dir(path: &Path) -> Option<String> {
    if !path.exists() {
        return None;
    }
    match super::writers::remove_dir_all_retry(path) {
        Ok(()) => None,
        Err(_) => Some(path.to_string_lossy().to_string()),
    }
}

/// 数据库状态短语（成功阶段消息用）。
fn db_state_phrase(d: &DbState) -> &'static str {
    if d.created {
        " 已创建"
    } else if d.existed == Some(true) {
        " 已存在（复用）"
    } else {
        " 已就绪"
    }
}

/// 数据库在失败 / 取消后保留时的警告文案：
/// - `created`（明确确认原本不存在）→「已创建」；
/// - `existed == Some(true)`（复用已有库）→「已存在（复用）」；
/// - 未知（`None`，无法确认是否新建）→「已就绪（未能确认是否新建）」，不误报「已创建」。
fn db_kept_warning(d: &DbState) -> String {
    if d.created {
        format!("数据库 {} 已创建，未删除（可在数据库工具中查看）", d.name)
    } else if d.existed == Some(true) {
        format!(
            "数据库 {} 已存在（复用），未删除（可在数据库工具中查看）",
            d.name
        )
    } else {
        format!(
            "数据库 {} 已就绪（未能确认是否新建），未删除（可在数据库工具中查看）",
            d.name
        )
    }
}

/// 只带库名与处置的短文案（用于取消提示）。
fn db_kept_short(d: &DbState) -> String {
    if d.created {
        format!("数据库 {} 已创建，未删除", d.name)
    } else if d.existed == Some(true) {
        format!("数据库 {} 已存在（复用），未删除", d.name)
    } else {
        format!("数据库 {} 已就绪（未能确认是否新建），未删除", d.name)
    }
}

/// 执行创建流程（阻塞；命令层在 `spawn_blocking` 中调用）。
/// 结束后把最终报告写入任务快照，供页面刷新/重载后恢复终态。
pub fn execute(
    state: &AppState,
    ops: &dyn ScaffoldOps,
    req: &ScaffoldRequest,
    progress: Option<Arc<dyn Fn(ScaffoldProgress) + Send + Sync>>,
    output: Option<Arc<dyn Fn(ScaffoldOutput) + Send + Sync>>,
) -> ScaffoldReport {
    let mut rep = execute_inner(state, ops, req, progress, output);
    // 兜底脱敏：日志缓冲/快照已逐行脱敏，这里再对报告里的文本字段统一替换一次本机 root 密码
    // （失败消息、阶段消息、镜像尝试说明、清理提示、警告与数据库错误均不直接携带密码，此处仅作防护）。
    let secret = state.settings.read().db_root_password.clone();
    if !secret.is_empty() {
        let s = secret.as_str();
        let red = |text: &str| super::writers::redact_secrets(text, &[s]);
        rep.message = red(&rep.message);
        for p in &mut rep.phases {
            p.message = red(&p.message);
        }
        for a in &mut rep.attempts {
            a.message = red(&a.message);
        }
        for w in &mut rep.warnings {
            *w = red(w);
        }
        if let Some(n) = &mut rep.cleanup_note {
            *n = red(n);
        }
        if let Some(db) = &mut rep.database {
            if let Some(e) = &mut db.error {
                *e = red(e);
            }
        }
    }
    // 项目目录当前是否真实存在（promote 之前失败时 `root` 指向尚未创建的目标路径）
    rep.root_exists = !rep.root.is_empty() && Path::new(&rep.root).exists();
    if !rep.task_id.is_empty() {
        if let Ok(mut g) = ACTIVE.lock() {
            if let Some(t) = g.as_mut() {
                if t.task_id == rep.task_id {
                    t.report = Some(rep.clone());
                }
            }
        }
    }
    rep
}

fn execute_inner(
    state: &AppState,
    ops: &dyn ScaffoldOps,
    req: &ScaffoldRequest,
    progress: Option<Arc<dyn Fn(ScaffoldProgress) + Send + Sync>>,
    output: Option<Arc<dyn Fn(ScaffoldOutput) + Send + Sync>>,
) -> ScaffoldReport {
    let pre = preflight(state, req);
    if !pre.ok {
        return preflight_failure_report(&pre, "");
    }
    let plan = pre.normalized.clone();
    let def = framework_by_id(&plan.framework).expect("preflight validated framework");
    let task_id = new_task_id();

    // 抢占互斥
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut g = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().map(|t| t.status == "running").unwrap_or(false) {
            return ScaffoldReport {
                task_id,
                framework: plan.framework.clone(),
                framework_name: def.name.to_string(),
                message: "已有项目创建任务正在进行中，请稍候".to_string(),
                failed_phase: Some(PHASE_PREPARE.to_string()),
                ..Default::default()
            };
        }
        *g = Some(ActiveTask {
            task_id: task_id.clone(),
            phase: PHASE_PREPARE.to_string(),
            percent: None,
            message: "准备创建…".to_string(),
            status: "running".to_string(),
            started_at_ms: now_millis() as u64,
            request: ScaffoldTaskRequest {
                framework: plan.framework.clone(),
                name: plan.name.clone(),
                php_version: plan.php_version.clone(),
                root: plan.root.clone(),
                host: plan.host.clone(),
                listen_port: plan.listen_port,
                mirror: plan.mirror.clone(),
                create_database: plan.create_database,
            },
            log_tail: VecDeque::new(),
            cancel: cancel.clone(),
            report: None,
        });
    }

    let secret = state.settings.read().db_root_password.clone();
    let shared = Arc::new(Mutex::new(Shared {
        task_id: task_id.clone(),
        phase: PHASE_PREPARE.to_string(),
        log: VecDeque::new(),
        attempts: Vec::new(),
        secret: secret.clone(),
        progress,
        output,
    }));
    let sink = make_sink(shared.clone());

    let mut report = ScaffoldReport {
        task_id: task_id.clone(),
        framework: plan.framework.clone(),
        framework_name: def.name.to_string(),
        is_cli: !def.kind.is_web(),
        root: plan.root.clone(),
        suggested_host: plan.host.clone(),
        suggested_php: Some(plan.php_version.clone()),
        warnings: pre
            .issues
            .iter()
            .filter(|i| i.level == "warning")
            .map(|i| i.message.clone())
            .collect(),
        issues: pre.issues.clone(),
        ..Default::default()
    };
    let mut phases: Vec<PhaseResult> = Vec::new();
    let mut db_state: Option<DbState> = None;

    let parent = PathBuf::from(&plan.parent_dir);
    let staging_parent = parent.join(temp_dir_name(&task_id));
    let staging_proj = staging_parent.join(&plan.site_id);
    let composer_home = state
        .paths
        .cache
        .join("scaffold-composer-home")
        .join(&task_id);

    // ---- prepare ----
    emit_phase(&shared, &task_id, PHASE_PREPARE, "检查存放目录…");
    let t0 = Instant::now();
    if cancel.load(Ordering::SeqCst) {
        phases.push(PhaseResult {
            phase: PHASE_PREPARE.to_string(),
            ok: true,
            message: "已取消".into(),
            duration_ms: t0.elapsed().as_millis() as u64,
        });
        report.cancelled = true;
        report.message = "已取消创建".into();
        report.phases = phases;
        report.log_tail = log_tail(&shared, 120);
        report.attempts = attempts_of(&shared);
        active_finish(TASK_CANCELLED, "cancelled", "已取消创建");
        emit_phase(&shared, &task_id, "cancelled", "已取消创建");
        return report;
    }
    match std::fs::create_dir_all(&staging_parent) {
        Ok(()) => {
            phases.push(PhaseResult {
                phase: PHASE_PREPARE.to_string(),
                ok: true,
                message: "已准备暂存目录".into(),
                duration_ms: t0.elapsed().as_millis() as u64,
            });
        }
        Err(e) => {
            let msg = format!("无法创建暂存目录：{}", e);
            phases.push(PhaseResult {
                phase: PHASE_PREPARE.to_string(),
                ok: false,
                message: msg.clone(),
                duration_ms: t0.elapsed().as_millis() as u64,
            });
            let _ = cleanup_dir(&composer_home);
            report.ok = false;
            report.failed_phase = Some(PHASE_PREPARE.to_string());
            report.message = msg.clone();
            report.log_tail = log_tail(&shared, 120);
            report.attempts = attempts_of(&shared);
            report.phases = phases;
            active_finish(TASK_FAILED, PHASE_PREPARE, &msg);
            emit_phase(&shared, &task_id, TASK_FAILED, &msg);
            return report;
        }
    }

    let ctx = OpCtx {
        plan: &plan,
        def,
        staging_parent: &staging_parent,
        staging_proj: &staging_proj,
        composer_home: &composer_home,
        cancel: cancel.clone(),
        sink: sink.clone(),
    };

    // ---- obtain ----
    let handle_err = |report: &mut ScaffoldReport,
                      phases: &mut Vec<PhaseResult>,
                      phase: &str,
                      started: Instant,
                      err: OpError,
                      db_state_ref: Option<&DbState>,
                      cleanup_home: &Path| {
        if matches!(err, OpError::Cancelled) {
            let mut note = None;
            if let Some(p) = cleanup_dir(&staging_parent) {
                note = Some(format!("暂存目录清理失败：{p}"));
            }
            let _ = cleanup_dir(cleanup_home);
            phases.push(PhaseResult {
                phase: phase.to_string(),
                ok: false,
                message: "已取消".into(),
                duration_ms: started.elapsed().as_millis() as u64,
            });
            report.cancelled = true;
            report.ok = false;
            report.failed_phase = Some(phase.to_string());
            let mut msg = "已取消创建；未登记站点，临时目录已清理".to_string();
            if let Some(d) = db_state_ref {
                report.database = Some(DbReport {
                    engine: d.engine.clone(),
                    name: d.name.clone(),
                    existed: d.existed,
                    created: d.created,
                    migrated: None,
                    error: Some("已取消".into()),
                });
                msg = format!(
                    "已取消创建；未登记站点，临时目录已清理；{}",
                    db_kept_short(d)
                );
            }
            report.message = msg;
            report.log_tail = log_tail(&shared, 120);
            report.attempts = attempts_of(&shared);
            report.cleanup_note = note;
            report.phases = phases.clone();
            active_finish(TASK_CANCELLED, "cancelled", "已取消创建");
            emit_phase(&shared, &report.task_id, "cancelled", "已取消创建");
            return true;
        }
        let (msg, detail) = match err {
            OpError::Failed { message, detail } => (message, detail),
            OpError::Cancelled => unreachable!(),
        };
        let mut note: Option<String> = None;
        // database 阶段允许数据库副作用保留，暂存目录仍清理
        if let Some(p) = cleanup_dir(&staging_parent) {
            note = Some(format!("暂存目录清理失败：{p}"));
        }
        let _ = cleanup_dir(cleanup_home);
        if let Some(d) = db_state_ref {
            let dbmsg = db_kept_warning(d);
            report.database = Some(DbReport {
                engine: d.engine.clone(),
                name: d.name.clone(),
                existed: d.existed,
                created: d.created,
                migrated: None,
                error: Some(msg.clone()),
            });
            if !report.warnings.contains(&dbmsg) {
                report.warnings.push(dbmsg);
            }
        }
        for l in detail
            .lines()
            .rev()
            .take(50)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            push_detail_line(&shared, &secret, l);
        }
        phases.push(PhaseResult {
            phase: phase.to_string(),
            ok: false,
            message: msg.clone(),
            duration_ms: started.elapsed().as_millis() as u64,
        });
        report.ok = false;
        report.failed_phase = Some(phase.to_string());
        report.message = format!("{}失败：{}", phase_label(phase), msg);
        report.log_tail = log_tail(&shared, 120);
        report.attempts = attempts_of(&shared);
        report.cleanup_note = note;
        report.phases = phases.clone();
        active_finish(TASK_FAILED, phase, &report.message);
        emit_phase(&shared, &report.task_id, TASK_FAILED, &report.message);
        true
    };

    // 阶段之间的取消收口（阶段内部取消已由执行器返回 `Cancelled` 走 handle_err）：
    // 清理暂存目录与任务私有 COMPOSER_HOME，清理失败同样写入 cleanup_note；保留已建数据库的迁移结果。
    let finish_cancel = |report: &mut ScaffoldReport,
                         phases: &mut Vec<PhaseResult>,
                         failed_phase: &str,
                         db_state_ref: Option<&DbState>,
                         cleanup_home: &Path| {
        let mut note: Option<String> = None;
        if let Some(p) = cleanup_dir(&staging_parent) {
            note = Some(format!("暂存目录清理失败：{p}"));
        }
        let _ = cleanup_dir(cleanup_home);
        report.cancelled = true;
        report.ok = false;
        report.failed_phase = Some(failed_phase.to_string());
        report.cleanup_note = note;
        report.phases = phases.clone();
        report.log_tail = log_tail(&shared, 120);
        report.attempts = attempts_of(&shared);
        let mut msg = "已取消创建；未登记站点，临时目录已清理".to_string();
        if let Some(d) = db_state_ref {
            match report.database.as_mut() {
                // 不覆盖已记录的 migrated 结果，只补充取消说明
                Some(db) => db.error = Some("已取消".into()),
                None => {
                    report.database = Some(DbReport {
                        engine: d.engine.clone(),
                        name: d.name.clone(),
                        existed: d.existed,
                        created: d.created,
                        migrated: None,
                        error: Some("已取消".into()),
                    })
                }
            }
            let warn = db_kept_warning(d);
            if !report.warnings.contains(&warn) {
                report.warnings.push(warn);
            }
            msg = format!(
                "已取消创建；未登记站点，临时目录已清理；{}",
                db_kept_short(d)
            );
        }
        report.message = msg;
        active_finish(TASK_CANCELLED, "cancelled", "已取消创建");
        emit_phase(&shared, &report.task_id, "cancelled", "已取消创建");
    };

    emit_phase(&shared, &task_id, PHASE_OBTAIN, "正在获取项目骨架…");
    let started = Instant::now();
    if let Err(e) = ops.install(&ctx) {
        handle_err(
            &mut report,
            &mut phases,
            PHASE_OBTAIN,
            started,
            e,
            db_state.as_ref(),
            &composer_home,
        );
        return report;
    }
    phases.push(PhaseResult {
        phase: PHASE_OBTAIN.to_string(),
        ok: true,
        message: "项目骨架已获取".into(),
        duration_ms: started.elapsed().as_millis() as u64,
    });

    if cancel.load(Ordering::SeqCst) {
        finish_cancel(
            &mut report,
            &mut phases,
            PHASE_OBTAIN,
            db_state.as_ref(),
            &composer_home,
        );
        return report;
    }

    // ---- configure ----
    emit_phase(&shared, &task_id, PHASE_CONFIGURE, "正在写入项目配置…");
    let started = Instant::now();
    if let Err(e) = ops.configure(&ctx) {
        handle_err(
            &mut report,
            &mut phases,
            PHASE_CONFIGURE,
            started,
            e,
            db_state.as_ref(),
            &composer_home,
        );
        return report;
    }
    phases.push(PhaseResult {
        phase: PHASE_CONFIGURE.to_string(),
        ok: true,
        message: "项目配置已写入".into(),
        duration_ms: started.elapsed().as_millis() as u64,
    });

    if cancel.load(Ordering::SeqCst) {
        finish_cancel(
            &mut report,
            &mut phases,
            PHASE_CONFIGURE,
            db_state.as_ref(),
            &composer_home,
        );
        return report;
    }

    // ---- database ----
    if plan.create_database {
        emit_phase(&shared, &task_id, PHASE_DATABASE, "正在准备数据库…");
        let started = Instant::now();
        match ops.database(&ctx) {
            Ok(Some(db)) => {
                db_state = Some(db.clone());
                let migrated = match ops.migrate(&ctx, &db) {
                    Ok(m) => m,
                    Err(e) => {
                        // 恢复数据库初态后按失败返回
                        ops.finish_database(&ctx, &db);
                        handle_err(
                            &mut report,
                            &mut phases,
                            PHASE_DATABASE,
                            started,
                            e,
                            db_state.as_ref(),
                            &composer_home,
                        );
                        return report;
                    }
                };
                ops.finish_database(&ctx, &db);
                phases.push(PhaseResult {
                    phase: PHASE_DATABASE.to_string(),
                    ok: true,
                    message: format!(
                        "数据库 {}{}{}",
                        db.name,
                        db_state_phrase(&db),
                        match migrated {
                            Some(true) => "，迁移完成",
                            Some(false) => "，迁移未完成",
                            None => "",
                        }
                    ),
                    duration_ms: started.elapsed().as_millis() as u64,
                });
                report.database = Some(DbReport {
                    engine: db.engine.clone(),
                    name: db.name.clone(),
                    existed: db.existed,
                    created: db.created,
                    migrated,
                    error: None,
                });
            }
            Ok(None) => {
                // 未建库（理论上不会走到）
                report.database = None;
            }
            Err(e) => {
                handle_err(
                    &mut report,
                    &mut phases,
                    PHASE_DATABASE,
                    started,
                    e,
                    None,
                    &composer_home,
                );
                return report;
            }
        }
    }

    if cancel.load(Ordering::SeqCst) {
        finish_cancel(
            &mut report,
            &mut phases,
            PHASE_DATABASE,
            db_state.as_ref(),
            &composer_home,
        );
        return report;
    }

    // promote 阶段失败收口：清理暂存 / 私有 COMPOSER_HOME（失败写 cleanup_note），
    // 保留已建数据库（不删除）与已记录的迁移结果，仅补充错误说明。
    let promote_fail = |report: &mut ScaffoldReport,
                        phases: &mut Vec<PhaseResult>,
                        started: Instant,
                        msg: String,
                        cleanup_home: &Path| {
        let mut note: Option<String> = None;
        if let Some(p) = cleanup_dir(&staging_parent) {
            note = Some(format!("暂存目录清理失败：{p}"));
        }
        let _ = cleanup_dir(cleanup_home);
        phases.push(PhaseResult {
            phase: PHASE_PROMOTE.to_string(),
            ok: false,
            message: msg.clone(),
            duration_ms: started.elapsed().as_millis() as u64,
        });
        report.failed_phase = Some(PHASE_PROMOTE.to_string());
        report.message = msg.clone();
        if let Some(d) = db_state.as_ref() {
            match report.database.as_mut() {
                Some(db) => db.error = Some(msg.clone()),
                None => {
                    report.database = Some(DbReport {
                        engine: d.engine.clone(),
                        name: d.name.clone(),
                        existed: d.existed,
                        created: d.created,
                        migrated: None,
                        error: Some(msg.clone()),
                    })
                }
            }
            let warn = db_kept_warning(d);
            if !report.warnings.contains(&warn) {
                report.warnings.push(warn);
            }
        }
        report.phases = phases.clone();
        report.cleanup_note = note;
        report.log_tail = log_tail(&shared, 120);
        report.attempts = attempts_of(&shared);
        active_finish(TASK_FAILED, PHASE_PROMOTE, &report.message);
        emit_phase(&shared, &report.task_id, TASK_FAILED, &report.message);
    };

    // ---- promote ----
    emit_phase(&shared, &task_id, PHASE_PROMOTE, "正在移动到最终目录…");
    let started = Instant::now();
    let final_root = PathBuf::from(&plan.root);
    if !staging_proj.is_dir() {
        promote_fail(
            &mut report,
            &mut phases,
            started,
            "项目骨架目录不存在，创建失败".to_string(),
            &composer_home,
        );
        return report;
    }
    // 目标已存在：只允许空目录（预检已校验，这里做并发复核）
    if final_root.exists() {
        let empty = final_root.is_dir()
            && std::fs::read_dir(&final_root)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
        if !empty {
            promote_fail(
                &mut report,
                &mut phases,
                started,
                "目标目录已存在且不为空，请更换名称或位置后重试".to_string(),
                &composer_home,
            );
            return report;
        }
        let _ = std::fs::remove_dir(&final_root);
    }
    let rename_res = std::fs::rename(&staging_proj, &final_root);
    if let Err(e) = rename_res {
        promote_fail(
            &mut report,
            &mut phases,
            started,
            format!("无法将项目移动到最终目录（可能被占用）：{e}"),
            &composer_home,
        );
        return report;
    }
    let _ = cleanup_dir(&staging_parent);
    phases.push(PhaseResult {
        phase: PHASE_PROMOTE.to_string(),
        ok: true,
        message: "项目已移动到最终目录".into(),
        duration_ms: started.elapsed().as_millis() as u64,
    });

    // ---- 从这里开始忽略取消（避免留下孤儿目录/登记不一致）----

    // ---- register ----
    emit_phase(&shared, &task_id, PHASE_REGISTER, "正在登记站点/项目…");
    let started = Instant::now();
    match ops.register(&ctx, &final_root) {
        Ok(reg) => {
            phases.push(PhaseResult {
                phase: PHASE_REGISTER.to_string(),
                ok: true,
                message: if reg.is_cli {
                    "已登记为 CLI 项目".to_string()
                } else {
                    format!("已登记站点（{}）", reg.site.id)
                },
                duration_ms: started.elapsed().as_millis() as u64,
            });
            report.site = Some(reg.site);
            report.url = Some(reg.url);
            report.is_cli = reg.is_cli;
        }
        Err(e) => {
            let msg = e.message();
            phases.push(PhaseResult {
                phase: PHASE_REGISTER.to_string(),
                ok: false,
                message: msg.clone(),
                duration_ms: started.elapsed().as_millis() as u64,
            });
            // 保留用于「去新建站点」的预填信息
            report.ok = false;
            report.partial = true;
            report.failed_phase = Some(PHASE_REGISTER.to_string());
            report.root = final_root.to_string_lossy().to_string();
            report.message = format!("项目已创建，但站点登记失败：{msg}");
            report.phases = phases;
            report.log_tail = log_tail(&shared, 120);
            report.attempts = attempts_of(&shared);
            report.cleanup_note = None;
            active_finish(TASK_FAILED, PHASE_REGISTER, &report.message);
            emit_phase(&shared, &task_id, TASK_FAILED, &report.message);
            let _ = cleanup_dir(&composer_home);
            return report;
        }
    }

    // ---- finalize ----
    emit_phase(&shared, &task_id, PHASE_FINALIZE, "正在收尾…");
    let started = Instant::now();
    let _ = cleanup_dir(&staging_parent);
    let _ = cleanup_dir(&composer_home);
    phases.push(PhaseResult {
        phase: PHASE_FINALIZE.to_string(),
        ok: true,
        message: "完成".into(),
        duration_ms: started.elapsed().as_millis() as u64,
    });

    report.ok = true;
    report.partial = false;
    report.root = final_root.to_string_lossy().to_string();
    report.message = format!("{} 项目「{}」创建成功", def.name, plan.name);
    report.phases = phases;
    report.log_tail = log_tail(&shared, 120);
    report.attempts = attempts_of(&shared);
    active_finish(TASK_DONE, TASK_DONE, &report.message);
    emit_phase(&shared, &task_id, TASK_DONE, &report.message);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, DataRootMode, InstalledRecord, Paths};
    use std::cell::RefCell;
    use std::sync::atomic::AtomicUsize;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "phpdevo-b6-svc-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn runtime(state: &AppState, id: &str, variant: &str) {
        state
            .installed
            .write()
            .entry(id.to_string())
            .or_default()
            .insert(
                variant.to_string(),
                InstalledRecord {
                    version: variant.to_string(),
                    sha256: "0".repeat(64),
                    installed_at: String::new(),
                    path: String::new(),
                },
            );
    }

    fn good_state(tag: &str) -> (AppState, PathBuf) {
        let root = temp_root(tag);
        let paths = Paths::from_root(root.clone());
        let state = AppState::init(
            paths,
            DataRootMode::Portable,
            PathBuf::from("phpdevo.exe"),
            crate::EMBEDDED_MANIFEST,
        )
        .unwrap();
        let exe = state.paths.php_exe("8.3");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"MZ").unwrap();
        runtime(&state, "php", "8.3");
        let phar = state.paths.composer_phar();
        std::fs::create_dir_all(phar.parent().unwrap()).unwrap();
        std::fs::write(&phar, b"phar").unwrap();
        runtime(&state, "php-cgi-spawner", "1");
        runtime(&state, "nginx", "1");
        (state, root)
    }

    fn req(framework: &str) -> ScaffoldRequest {
        ScaffoldRequest {
            framework: framework.to_string(),
            name: "My App".into(),
            php_version: "8.3".into(),
            ..Default::default()
        }
    }

    #[derive(Default)]
    struct FakeLog {
        calls: Vec<String>,
        registered_root: Option<PathBuf>,
    }

    struct FakeOps {
        log: RefCell<FakeLog>,
        fail_install: bool,
        /// fail_install 时返回的错误消息（默认「依赖下载失败」），用于验证报告文本脱敏
        fail_install_message: Option<String>,
        fail_configure: bool,
        fail_migrate: bool,
        cancel_on_install: Option<Arc<AtomicBool>>,
        /// install 成功返回前把执行上下文里的取消标志置位（阶段之间取消 → finish_cancel 路径）
        cancel_after_install: bool,
        /// database 阶段报告「已存在（复用）」（existed=Some(true), created=false）而非新建
        db_reused: bool,
        /// database 阶段无法确认库是否原本存在（existed=None, created=false）
        db_unknown: bool,
        db_migrated: Option<bool>,
        make_project: bool,
        /// install 阶段通过 `sink.line` 发出几条典型 Composer 输出（验证语义标签）
        emit_lines: bool,
    }

    impl Default for FakeOps {
        fn default() -> Self {
            Self {
                log: RefCell::new(FakeLog::default()),
                fail_install: false,
                fail_install_message: None,
                fail_configure: false,
                fail_migrate: false,
                cancel_on_install: None,
                cancel_after_install: false,
                db_reused: false,
                db_unknown: false,
                db_migrated: None,
                make_project: true,
                emit_lines: false,
            }
        }
    }

    impl FakeOps {
        fn touch_project(&self, ctx: &OpCtx) {
            if self.make_project {
                std::fs::create_dir_all(ctx.staging_proj).unwrap();
                std::fs::write(ctx.staging_proj.join("composer.json"), b"{}").unwrap();
            }
        }
    }

    impl ScaffoldOps for FakeOps {
        fn install(&self, ctx: &OpCtx) -> Result<(), OpError> {
            self.log.borrow_mut().calls.push("install".into());
            (ctx.sink.say)("fake install".into());
            if let Some(c) = &self.cancel_on_install {
                c.store(true, Ordering::SeqCst);
                return Err(OpError::Cancelled);
            }
            if self.fail_install {
                (ctx.sink.attempt)(MirrorAttempt {
                    mirror: "aliyun".into(),
                    name: "阿里云".into(),
                    ok: false,
                    message: "boom".into(),
                });
                let msg = self
                    .fail_install_message
                    .clone()
                    .unwrap_or_else(|| "依赖下载失败".to_string());
                return Err(OpError::detailed(msg, "line1\nline2 secret-pass"));
            }
            if self.emit_lines {
                // 典型 Composer 输出：成功行在 stdout，进度条/下载/安装/错误/普通提示在 stderr
                (ctx.sink.line)("out", "Created project in E:\\dev\\my-app");
                (ctx.sink.line)(
                    "err",
                    "\u{1b}[32m  85/100 [=========>-------]  85%\u{1b}[39m",
                );
                (ctx.sink.line)("err", "  - Downloading laravel/tinker (v3.2.0)");
                (ctx.sink.line)(
                    "err",
                    "  - Installing laravel/framework (v11.6.1): Extracting archive",
                );
                (ctx.sink.line)("err", "Failed to open stream: Permission denied");
                (ctx.sink.line)("err", "composer stderr chatter");
            }
            self.touch_project(ctx);
            (ctx.sink.attempt)(MirrorAttempt {
                mirror: "aliyun".into(),
                name: "阿里云".into(),
                ok: true,
                message: String::new(),
            });
            if self.cancel_after_install {
                ctx.cancel.store(true, Ordering::SeqCst);
            }
            Ok(())
        }

        fn configure(&self, ctx: &OpCtx) -> Result<(), OpError> {
            self.log.borrow_mut().calls.push("configure".into());
            if self.fail_configure {
                return Err(OpError::failed("配置失败"));
            }
            if self.make_project {
                std::fs::write(ctx.staging_proj.join(".env"), b"APP_NAME=x\n").unwrap();
            }
            Ok(())
        }

        fn database(&self, ctx: &OpCtx) -> Result<Option<DbState>, OpError> {
            self.log.borrow_mut().calls.push("database".into());
            if !ctx.plan.create_database {
                return Ok(None);
            }
            let (created, existed) = if self.db_reused {
                (false, Some(true))
            } else if self.db_unknown {
                (false, None)
            } else {
                (true, Some(false))
            };
            Ok(Some(DbState {
                engine: ctx.plan.db_engine.clone().unwrap_or_else(|| "mysql".into()),
                name: ctx.plan.db_name.clone().unwrap_or_default(),
                created,
                existed,
                started_by_task: false,
            }))
        }

        fn migrate(&self, _ctx: &OpCtx, _db: &DbState) -> Result<Option<bool>, OpError> {
            self.log.borrow_mut().calls.push("migrate".into());
            if self.fail_migrate {
                return Err(OpError::failed("迁移失败"));
            }
            Ok(self.db_migrated.or(Some(true)))
        }

        fn finish_database(&self, _ctx: &OpCtx, _db: &DbState) {
            self.log.borrow_mut().calls.push("finish_db".into());
        }

        fn register(&self, _ctx: &OpCtx, _final_root: &Path) -> Result<Registration, OpError> {
            self.log.borrow_mut().calls.push("register".into());
            Err(OpError::failed("桩执行器未实现 register"))
        }
    }

    fn make_site(state: &AppState, plan: &NormalizedPlan, root: &Path) -> Registration {
        let mut input = super::super::preflight::site_input_from_plan(plan, &plan.name);
        input.root = Some(root.to_string_lossy().to_string());
        let site = crate::sites::build_from_input(state, input).unwrap();
        Registration {
            url: crate::sites::site_url(&site),
            is_cli: false,
            site,
        }
    }

    struct GoodOps<'a> {
        state: &'a AppState,
        log: RefCell<FakeLog>,
        make_project: bool,
    }

    impl<'a> GoodOps<'a> {
        fn new(state: &'a AppState) -> Self {
            Self {
                state,
                log: RefCell::new(FakeLog::default()),
                make_project: true,
            }
        }
    }

    impl ScaffoldOps for GoodOps<'_> {
        fn install(&self, ctx: &OpCtx) -> Result<(), OpError> {
            self.log.borrow_mut().calls.push("install".into());
            if self.make_project {
                std::fs::create_dir_all(ctx.staging_proj).unwrap();
                std::fs::write(ctx.staging_proj.join("composer.json"), b"{}").unwrap();
            }
            Ok(())
        }
        fn configure(&self, ctx: &OpCtx) -> Result<(), OpError> {
            self.log.borrow_mut().calls.push("configure".into());
            std::fs::write(ctx.staging_proj.join(".env"), b"APP_NAME=x\n").unwrap();
            Ok(())
        }
        fn database(&self, ctx: &OpCtx) -> Result<Option<DbState>, OpError> {
            self.log.borrow_mut().calls.push("database".into());
            if !ctx.plan.create_database {
                return Ok(None);
            }
            Ok(Some(DbState {
                engine: ctx.plan.db_engine.clone().unwrap_or_else(|| "mysql".into()),
                name: ctx.plan.db_name.clone().unwrap_or_default(),
                created: true,
                existed: Some(false),
                started_by_task: false,
            }))
        }
        fn migrate(&self, _ctx: &OpCtx, _db: &DbState) -> Result<Option<bool>, OpError> {
            self.log.borrow_mut().calls.push("migrate".into());
            Ok(Some(true))
        }
        fn finish_database(&self, _ctx: &OpCtx, _db: &DbState) {
            self.log.borrow_mut().calls.push("finish_db".into());
        }
        fn register(&self, ctx: &OpCtx, final_root: &Path) -> Result<Registration, OpError> {
            self.log.borrow_mut().calls.push("register".into());
            self.log.borrow_mut().registered_root = Some(final_root.to_path_buf());
            let reg = make_site(self.state, ctx.plan, final_root);
            {
                let mut store = self.state.sites.write();
                store.insert(reg.site.clone());
                let _ = store.save(&self.state.paths.sites_path());
            }
            Ok(reg)
        }
    }

    #[test]
    fn success_path_moves_project_and_registers() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("ok");
        let ops = GoodOps::new(&state);
        let r = req("thinkphp");
        let rep = execute(&state, &ops, &r, None, None);
        assert!(rep.ok, "{} {}", rep.message, rep.log_tail);
        assert!(!rep.partial);
        assert_eq!(rep.failed_phase, None);
        assert!(rep.root_exists, "成功时最终目录应存在");
        let plan_root = rep.root.clone();
        assert!(Path::new(&plan_root).join("composer.json").exists());
        assert!(Path::new(&plan_root).join(".env").exists());
        assert_eq!(rep.site.as_ref().unwrap().id, "my-app");
        assert_eq!(
            ops.log.borrow().calls,
            vec!["install", "configure", "register"]
        );
        // 暂存目录已清理，站点入库
        let staging = PathBuf::from(&plan_root)
            .parent()
            .unwrap()
            .join(".phpdevo-staging-missing");
        assert!(!staging.exists());
        assert!(state.sites.read().get("my-app").is_some());
        let phase_ids: Vec<&str> = rep.phases.iter().map(|p| p.phase.as_str()).collect();
        assert_eq!(
            phase_ids,
            vec![
                "prepare",
                "obtain",
                "configure",
                "promote",
                "register",
                "finalize"
            ]
        );
        assert!(rep.attempts.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_failure_cleans_staging_and_registers_nothing() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("fail-install");
        state.settings.write().db_root_password = "secret-pass".into();
        let ops = FakeOps {
            fail_install: true,
            ..Default::default()
        };
        let r = req("thinkphp");
        let rep = execute(&state, &ops, &r, None, None);
        assert!(!rep.ok);
        assert_eq!(rep.failed_phase.as_deref(), Some("obtain"));
        let parent = state.paths.data.join("www");
        let leftovers: Vec<_> = std::fs::read_dir(&parent)
            .map(|it| {
                it.filter_map(|e| e.ok())
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with(".phpdevo-staging-")
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "暂存目录未清理：{leftovers:?}");
        assert!(!Path::new(&rep.root).exists());
        assert!(state.sites.read().get("my-app").is_none());
        assert!(
            rep.log_tail.contains("***"),
            "密码应被脱敏: {}",
            rep.log_tail
        );
        assert!(!rep.log_tail.contains("secret-pass"));
        assert_eq!(rep.attempts.len(), 1);
        assert_eq!(rep.attempts[0].mirror, "aliyun");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn configure_failure_cleans_staging() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("fail-conf");
        let ops = FakeOps {
            fail_configure: true,
            ..Default::default()
        };
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(!rep.ok);
        assert_eq!(rep.failed_phase.as_deref(), Some("configure"));
        assert!(!Path::new(&rep.root).exists());
        assert!(state.sites.read().get("my-app").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn register_failure_is_partial_and_keeps_project() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("fail-reg");
        let ops = FakeOps::default();
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(!rep.ok);
        assert!(rep.partial);
        assert_eq!(rep.failed_phase.as_deref(), Some("register"));
        assert!(Path::new(&rep.root).join("composer.json").exists());
        assert!(rep.root_exists, "部分成功时最终目录应存在");
        assert!(state.sites.read().get("my-app").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_during_install_reports_cancelled_and_cleans() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("cancel");
        let cancel = Arc::new(AtomicBool::new(false));
        let ops = FakeOps {
            cancel_on_install: Some(cancel),
            ..Default::default()
        };
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(rep.cancelled);
        assert!(!rep.ok);
        assert_eq!(rep.failed_phase.as_deref(), Some("obtain"));
        assert!(!Path::new(&rep.root).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_failure_preserves_db_and_cleans_staging() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("fail-mig");
        let mut r = req("laravel");
        r.create_database = true;
        let ops = FakeOps {
            fail_migrate: true,
            ..Default::default()
        };
        let rep = execute(&state, &ops, &r, None, None);
        // FakeOps 的 database 仅在 create_database 时返回；预检需要 MySQL 已安装，否则走预检失败
        if rep.failed_phase.as_deref() == Some("prepare") {
            // 预检失败分支：安装 fake 数据库后重试
            let (state2, root2) = good_state("fail-mig2");
            runtime(&state2, "mysql", "8.4");
            let rep2 = execute(&state2, &ops, &r, None, None);
            assert!(!rep2.ok, "{}", rep2.message);
            assert_eq!(rep2.failed_phase.as_deref(), Some("database"));
            let db = rep2.database.as_ref().expect("db report");
            assert!(db.created);
            assert!(db.error.is_some());
            assert_eq!(rep2.database.as_ref().and_then(|d| d.migrated), None);
            assert!(!Path::new(&rep2.root).exists());
            let _ = std::fs::remove_dir_all(&root2);
        } else {
            panic!("unexpected: {}", rep.message);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn second_task_rejected_while_running() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("busy");
        // 手工占位
        {
            let mut g = ACTIVE.lock().unwrap();
            *g = Some(ActiveTask {
                task_id: "x".into(),
                phase: "obtain".into(),
                percent: None,
                message: "x".into(),
                status: "running".into(),
                started_at_ms: 0,
                request: ScaffoldTaskRequest {
                    framework: "thinkphp".into(),
                    name: "x".into(),
                    php_version: "8.3".into(),
                    root: String::new(),
                    host: None,
                    listen_port: None,
                    mirror: "auto".into(),
                    create_database: false,
                },
                log_tail: VecDeque::new(),
                cancel: Arc::new(AtomicBool::new(false)),
                report: None,
            });
        }
        let ops = GoodOps::new(&state);
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(!rep.ok);
        assert!(rep.message.contains("已有") || rep.message.contains("创建任务"));
        assert!(ACTIVE.lock().unwrap().is_some());
        assert!(is_busy());
        // 清理占位
        *ACTIVE.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn progress_and_output_callbacks_fire() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("events");
        let ops = GoodOps::new(&state);
        let ev: Arc<Mutex<Vec<ScaffoldProgress>>> = Arc::new(Mutex::new(Vec::new()));
        let ev2 = ev.clone();
        let rep = execute(
            &state,
            &ops,
            &req("thinkphp"),
            Some(Arc::new(move |p: ScaffoldProgress| {
                ev2.lock().unwrap().push(p);
            })),
            None,
        );
        assert!(rep.ok, "{}", rep.message);
        let got = ev.lock().unwrap().clone();
        let phases: Vec<&str> = got.iter().map(|p| p.phase.as_str()).collect();
        for want in [
            "prepare",
            "obtain",
            "configure",
            "promote",
            "register",
            "finalize",
            "done",
        ] {
            assert!(phases.contains(&want), "缺少阶段 {want}: {phases:?}");
        }
        assert_eq!(got.last().unwrap().phase, "done");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_and_cancel_api() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("api");
        let ops = GoodOps::new(&state);
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(rep.ok);
        let snap = snapshot().expect("snapshot");
        assert_eq!(snap.status, "done");
        assert!(snap.started_at_ms > 0, "快照应带任务开始时间用于恢复已用时");
        assert!(
            !snap.request.create_database,
            "未勾选建库时快照 request.create_database 应为 false"
        );
        // 已结束任务取消应报错
        let err = request_cancel(&snap.task_id).unwrap_err();
        assert!(err.message().contains("已结束"));
        assert!(!is_busy());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_request_includes_create_database() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("snap-db");
        runtime(&state, "mysql", "8.4");
        let ops = GoodOps::new(&state);
        let mut r = req("laravel");
        r.create_database = true;
        let rep = execute(&state, &ops, &r, None, None);
        assert!(rep.ok, "{}", rep.message);
        let snap = snapshot().expect("snapshot");
        assert_eq!(snap.status, "done");
        assert!(
            snap.request.create_database,
            "刷新后恢复任务快照应保留 create_database=true"
        );
        assert_eq!(snap.request.framework, "laravel");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn placeholder_task(phase: &str) -> ActiveTask {
        ActiveTask {
            task_id: "t-phase".into(),
            phase: phase.into(),
            percent: None,
            message: "x".into(),
            status: "running".into(),
            started_at_ms: 0,
            request: ScaffoldTaskRequest {
                framework: "laravel".into(),
                name: "x".into(),
                php_version: "8.3".into(),
                root: String::new(),
                host: None,
                listen_port: None,
                mirror: "auto".into(),
                create_database: false,
            },
            log_tail: VecDeque::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            report: None,
        }
    }

    #[test]
    fn cancel_rejected_during_promote_and_register() {
        let _guard = crate::scaffold::test_lock();
        for phase in [PHASE_PROMOTE, PHASE_REGISTER, PHASE_FINALIZE] {
            let task = placeholder_task(phase);
            let flag = task.cancel.clone();
            *ACTIVE.lock().unwrap() = Some(task);
            let err = request_cancel("t-phase").unwrap_err();
            assert!(
                err.message().contains("当前阶段不可取消"),
                "阶段 {phase} 应拒绝取消：{}",
                err.message()
            );
            assert!(
                !flag.load(Ordering::SeqCst),
                "阶段 {phase} 被拒绝时不应置位取消标志"
            );
        }
        // 登记之前（获取骨架 / 写入配置 / 创建数据库）仍可取消
        for phase in [PHASE_OBTAIN, PHASE_CONFIGURE, PHASE_DATABASE] {
            let task = placeholder_task(phase);
            let flag = task.cancel.clone();
            *ACTIVE.lock().unwrap() = Some(task);
            request_cancel("t-phase").expect("登记之前应允许取消");
            assert!(
                flag.load(Ordering::SeqCst),
                "阶段 {phase} 取消应置位取消标志"
            );
        }
        *ACTIVE.lock().unwrap() = None;
    }

    #[test]
    fn cancel_between_phases_cleans_staging_and_marks_cancelled() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("cancel-gap");
        let ops = FakeOps {
            cancel_after_install: true,
            ..Default::default()
        };
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(rep.cancelled);
        assert!(!rep.ok);
        assert_eq!(rep.failed_phase.as_deref(), Some(PHASE_OBTAIN));
        assert!(!Path::new(&rep.root).exists());
        assert!(!rep.root_exists, "promote 之前取消不应报告目录存在");
        assert_eq!(ops.log.borrow().calls, vec!["install"]);
        // 暂存目录已清理（cleanup_note 仅在清理失败时有值）
        assert!(rep.cleanup_note.is_none(), "{:?}", rep.cleanup_note);
        let parent = state.paths.data.join("www");
        let leftovers: Vec<_> = std::fs::read_dir(&parent)
            .map(|it| {
                it.filter_map(|e| e.ok())
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with(".phpdevo-staging-")
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "暂存目录未清理：{leftovers:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_after_database_keeps_migrated_and_db_report() {
        let _guard = crate::scaffold::test_lock();
        // Laravel 建库 + 迁移成功后在 database → promote 之间取消：保留 migrated 结果与数据库
        let (state, root) = good_state("cancel-db");
        runtime(&state, "mysql", "8.4");
        // 经由 FakeOps：database/migrate 完成后在 register 前的阶段间检查点检测到取消
        // 这里用 GoodOps 变体：database() 内置位取消标志（migrate 仍会执行完）
        struct CancelInDb;
        impl ScaffoldOps for CancelInDb {
            fn install(&self, ctx: &OpCtx) -> Result<(), OpError> {
                std::fs::create_dir_all(ctx.staging_proj).unwrap();
                std::fs::write(ctx.staging_proj.join("composer.json"), b"{}").unwrap();
                Ok(())
            }
            fn configure(&self, ctx: &OpCtx) -> Result<(), OpError> {
                std::fs::write(ctx.staging_proj.join(".env"), b"A=1\n").unwrap();
                Ok(())
            }
            fn database(&self, ctx: &OpCtx) -> Result<Option<DbState>, OpError> {
                // 数据库与迁移完成、但阶段之间检测到取消（模拟用户在 database 阶段点了取消）
                ctx.cancel.store(true, Ordering::SeqCst);
                Ok(Some(DbState {
                    engine: ctx.plan.db_engine.clone().unwrap_or_else(|| "mysql".into()),
                    name: ctx.plan.db_name.clone().unwrap_or_default(),
                    created: true,
                    existed: Some(false),
                    started_by_task: false,
                }))
            }
            fn migrate(&self, _ctx: &OpCtx, _db: &DbState) -> Result<Option<bool>, OpError> {
                Ok(Some(true))
            }
            fn finish_database(&self, _ctx: &OpCtx, _db: &DbState) {}
            fn register(&self, _ctx: &OpCtx, _root: &Path) -> Result<Registration, OpError> {
                panic!("取消后不应进入登记阶段");
            }
        }
        let ops = CancelInDb;
        let mut r = req("laravel");
        r.create_database = true;
        let rep = execute(&state, &ops, &r, None, None);
        assert!(rep.cancelled, "{}", rep.message);
        assert_eq!(rep.failed_phase.as_deref(), Some(PHASE_DATABASE));
        let db = rep.database.as_ref().expect("db report");
        assert_eq!(db.migrated, Some(true), "取消不应覆盖已记录的迁移结果");
        assert_eq!(db.error.as_deref(), Some("已取消"));
        assert!(
            rep.warnings.iter().any(|w| w.contains("已创建，未删除")),
            "{:?}",
            rep.warnings
        );
        assert!(rep.message.contains("数据库") && rep.message.contains("未删除"));
        assert!(!Path::new(&rep.root).exists());
        assert!(!rep.root_exists);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reused_database_warning_says_existed_not_created() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("reuse-db");
        runtime(&state, "mysql", "8.4");
        let mut r = req("laravel");
        r.create_database = true;
        let ops = FakeOps {
            fail_migrate: true,
            db_reused: true,
            ..Default::default()
        };
        let rep = execute(&state, &ops, &r, None, None);
        assert!(!rep.ok, "{}", rep.message);
        assert_eq!(rep.failed_phase.as_deref(), Some(PHASE_DATABASE));
        let db = rep.database.as_ref().expect("db report");
        assert!(!db.created && db.existed == Some(true));
        assert!(
            rep.warnings
                .iter()
                .any(|w| w.contains("已存在（复用），未删除")),
            "复用库不应写「已创建」：{:?}",
            rep.warnings
        );
        assert!(!rep.warnings.iter().any(|w| w.contains("已创建，未删除")));
        assert!(
            rep.phases.iter().all(|p| !p.message.contains("已创建")),
            "{:?}",
            rep.phases
        );
        assert!(!rep.root_exists, "database 失败时最终目录不存在");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_db_state_warns_ready_without_claiming_created() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("unknown-db");
        runtime(&state, "mysql", "8.4");
        let mut r = req("laravel");
        r.create_database = true;
        let ops = FakeOps {
            fail_migrate: true,
            db_unknown: true,
            ..Default::default()
        };
        let rep = execute(&state, &ops, &r, None, None);
        assert!(!rep.ok, "{}", rep.message);
        assert_eq!(rep.failed_phase.as_deref(), Some(PHASE_DATABASE));
        let db = rep.database.as_ref().expect("db report");
        assert!(!db.created, "无法确认时不得标记为新建");
        assert_eq!(db.existed, None);
        assert!(
            rep.warnings
                .iter()
                .any(|w| w.contains("已就绪（未能确认是否新建），未删除")),
            "未知状态应提示「已就绪（未能确认是否新建）」：{:?}",
            rep.warnings
        );
        assert!(
            !rep.warnings.iter().any(|w| w.contains("已创建")),
            "未知状态不得误报「已创建」：{:?}",
            rep.warnings
        );
        assert!(
            rep.phases.iter().all(|p| !p.message.contains("已创建")),
            "{:?}",
            rep.phases
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn report_text_fields_are_redacted() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("redact");
        state.settings.write().db_root_password = "p@ss-secret".into();
        let ops = FakeOps {
            fail_install: true,
            fail_install_message: Some("连接 p@ss-secret 失败".into()),
            ..Default::default()
        };
        let rep = execute(&state, &ops, &req("thinkphp"), None, None);
        assert!(!rep.ok);
        assert!(rep.message.contains("***"), "{}", rep.message);
        assert!(!rep.message.contains("p@ss-secret"), "{}", rep.message);
        assert!(!rep.log_tail.contains("p@ss-secret"));
        for p in &rep.phases {
            assert!(!p.message.contains("p@ss-secret"), "{}", p.message);
        }
        for a in &rep.attempts {
            assert!(!a.message.contains("p@ss-secret"), "{}", a.message);
        }
        assert!(!rep.root_exists);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `sink.line` 的输出事件与任务快照都带语义标签；进度条/普通 stderr 不再被当作错误，
    /// 而报告的 `log_tail` 仍是纯文本（兼容既有 e2e/断言）。
    #[test]
    fn output_events_and_snapshot_carry_semantic_tags() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("log-tags");
        let ops = FakeOps {
            emit_lines: true,
            ..Default::default()
        };
        let events: Arc<Mutex<Vec<ScaffoldOutput>>> = Arc::new(Mutex::new(Vec::new()));
        let events2 = events.clone();
        let rep = execute(
            &state,
            &ops,
            &req("thinkphp"),
            None,
            Some(Arc::new(move |o: ScaffoldOutput| {
                events2.lock().unwrap().push(o);
            })),
        );
        assert!(!rep.ok, "FakeOps 的 register 未实现，应为部分成功失败");
        let got = events.lock().unwrap().clone();
        let find = |needle: &str| -> ScaffoldOutput {
            got.iter()
                .find(|o| o.line.contains(needle))
                .unwrap_or_else(|| panic!("缺少输出事件：{needle}"))
                .clone()
        };

        let created = find("Created project in");
        assert_eq!(created.tag, OutputTag::Success);
        assert_eq!(created.stream, "out");

        let progress = find("85/100");
        assert_eq!(progress.tag, OutputTag::Progress, "进度条不得被标为错误");
        assert_eq!(progress.stream, "err");
        assert!(
            !progress.line.contains('\u{1b}'),
            "事件文本应已清洗 ANSI 颜色码: {:?}",
            progress.line
        );

        let download = find("Downloading laravel/tinker");
        assert_eq!(download.tag, OutputTag::Download);
        assert_eq!(download.stream, "err");

        let install = find("Installing laravel/framework");
        assert_eq!(install.tag, OutputTag::Install);

        let denied = find("Permission denied");
        assert_eq!(denied.tag, OutputTag::Error);
        assert_eq!(denied.stream, "err");

        let chatter = find("composer stderr chatter");
        assert_eq!(
            chatter.tag,
            OutputTag::Notice,
            "未匹配规则的 stderr 行默认提醒"
        );
        assert_eq!(chatter.stream, "err");

        // 快照 log_tail 结构化保留标签，JSON 中出现 tag 字段
        let snap = snapshot().expect("snapshot");
        assert!(snap
            .log_tail
            .iter()
            .any(|l| l.tag == OutputTag::Progress && l.text.contains("85/100")));
        assert!(snap
            .log_tail
            .iter()
            .any(|l| l.tag == OutputTag::Success && l.text.contains("Created project in")));
        assert!(snap
            .log_tail
            .iter()
            .any(|l| l.tag == OutputTag::Error && l.text.contains("Permission denied")));
        assert!(snap
            .log_tail
            .iter()
            .any(|l| l.tag == OutputTag::Notice && l.text.contains("composer stderr chatter")));
        let json = serde_json::to_string(&snap.log_tail).unwrap();
        assert!(json.contains("\"tag\":\"progress\""), "{json}");
        assert!(json.contains("\"tag\":\"notice\""), "{json}");
        let snap_json = serde_json::to_string(&snap).unwrap();
        assert!(snap_json.contains("\"tag\":\"progress\""), "{snap_json}");

        // 报告 log_tail 保持纯文本（无标签前缀、无 ANSI）
        assert!(rep.log_tail.contains("85/100"), "{}", rep.log_tail);
        assert!(rep.log_tail.contains("composer stderr chatter"));
        assert!(!rep.log_tail.contains("[progress]"));
        assert!(!rep.log_tail.contains("[err]"));
        assert!(!rep.log_tail.contains('\u{1b}'));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 失败详情行（`OpError::Failed.detail`）统一标记为 `Error`。
    #[test]
    fn failure_detail_lines_are_tagged_error() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("log-detail");
        state.settings.write().db_root_password = "secret-pass".into();
        let ops = FakeOps {
            fail_install: true,
            ..Default::default()
        };
        let events: Arc<Mutex<Vec<ScaffoldOutput>>> = Arc::new(Mutex::new(Vec::new()));
        let events2 = events.clone();
        let rep = execute(
            &state,
            &ops,
            &req("thinkphp"),
            None,
            Some(Arc::new(move |o: ScaffoldOutput| {
                events2.lock().unwrap().push(o);
            })),
        );
        assert!(!rep.ok);
        let got = events.lock().unwrap().clone();
        let details: Vec<ScaffoldOutput> = got
            .iter()
            .filter(|o| o.line == "line1" || o.line == "line2 ***")
            .cloned()
            .collect();
        assert_eq!(details.len(), 2, "失败详情行应发出事件: {got:?}");
        assert!(details.iter().all(|o| o.tag == OutputTag::Error));
        assert!(details.iter().all(|o| o.stream == "err"));
        assert!(
            got.iter().all(|o| !o.line.contains("secret-pass")),
            "事件行应已脱敏: {got:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
