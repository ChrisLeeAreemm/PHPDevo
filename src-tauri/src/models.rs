//! IPC 数据结构（与前端 `src/types/models.ts` 一一对应）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::hosts::HostsEntry;
use crate::scaffold::log::OutputTag;
use crate::sites::{CliRuntimeChoice, Site};
use crate::state::{Paths, Settings};
use crate::supervisor::ProcId;

#[derive(Clone, Debug, Serialize)]
pub struct PathsInfo {
    pub root: String,
    pub runtime: String,
    pub servers: String,
    pub config: String,
    pub data: String,
    pub logs: String,
    pub cache: String,
    pub state: String,
}

impl From<&Paths> for PathsInfo {
    fn from(p: &Paths) -> Self {
        PathsInfo {
            root: p.root.to_string_lossy().to_string(),
            runtime: p.runtime.to_string_lossy().to_string(),
            servers: p.servers.to_string_lossy().to_string(),
            config: p.config.to_string_lossy().to_string(),
            data: p.data.to_string_lossy().to_string(),
            logs: p.logs.to_string_lossy().to_string(),
            cache: p.cache.to_string_lossy().to_string(),
            state: p.state.to_string_lossy().to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub exe: String,
    pub paths: PathsInfo,
    /// `appdata` | `portable` | `custom`
    pub mode: String,
    pub os_build: u32,
    pub vcredist: Option<String>,
    pub wsl2: bool,
    /// 当前进程是否已提权（管理员令牌）
    pub elevated: bool,
    pub settings: Settings,
}

#[derive(Clone, Debug, Serialize)]
pub struct PrereqReport {
    pub os_ok: bool,
    pub vcredist_ok: bool,
    pub vcredist_version: Option<String>,
    pub os_build: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeStatus {
    pub id: String,
    /// 变体键（如 php: "8.3"；单版本: manifest version）
    pub version: String,
    /// 完整版本号（如 "8.3.38"）
    pub display_version: String,
    pub installed: bool,
    pub installing: bool,
    pub installed_at: Option<String>,
    pub target: String,
    pub kind: String,
    pub group: String,
    pub description: String,
    /// 当前生效的下载源地址（自定义优先，否则为内置清单主地址）
    pub download_url: String,
    /// 是否使用了用户自定义下载源
    pub download_customized: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallTicket {
    pub ticket: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallReport {
    pub id: String,
    pub version: String,
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ServiceStatus {
    pub id: ProcId,
    /// `running` | `stopped` | `exited` | `stopping`
    pub state: String,
    pub pid: Option<u32>,
    pub exit_code: Option<u32>,
    pub started_at: Option<String>,
    pub log_id: String,
    /// 展示名（Nginx / PHP 8.3 FastCGI / MySQL ...）
    pub label: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReloadReport {
    pub checked: bool,
    pub ok: bool,
    pub output: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhpVersion {
    pub version: String,
    pub installed: bool,
    pub port: u16,
    pub running: bool,
    pub extensions: BTreeMap<String, bool>,
    pub ini_path: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhpExtension {
    pub name: String,
    pub title: String,
    pub description: String,
    pub zend: bool,
    /// 是否属于「常用可下载扩展」
    pub recommended: bool,
    /// 是否为 PHP 默认自带并已启用
    pub bundled: bool,
    pub installed: bool,
    pub enabled: bool,
    pub downloadable: bool,
    pub version: Option<String>,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CliPhpStatus {
    pub selected: String,
    pub effective: Option<String>,
    pub effective_display: Option<String>,
    pub installed: Vec<String>,
    pub bin_dir: String,
    pub shim_ready: bool,
    /// bin 是否已加入用户或系统 PATH
    pub path_enabled: bool,
    /// bin 是否位于系统（HKLM）PATH（能覆盖系统级旧 PHP）
    pub system_path_enabled: bool,
    /// 合并 PATH（系统 + 用户）中 `php` 实际命中的文件
    pub resolved_php: Option<String>,
    /// 实际命中文件对应的 PHP 版本（可读取时）
    pub resolved_display: Option<String>,
    /// 已启用但仍被更靠前的其它 PHP 抢先时的命中路径
    pub shadowed_by: Option<String>,
    /// 终端里运行 `php` 是否确实指向所选版本
    pub command_ready: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiskInfo {
    pub mount: String,
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SystemResources {
    pub cpu_usage: f32,
    pub cpu_name: String,
    pub memory_total: u64,
    pub memory_used: u64,
    pub disks: Vec<DiskInfo>,
    pub gpus: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhpIniDiff {
    pub version: String,
    pub ext: String,
    pub enabled: bool,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub path: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeConfigFile {
    pub id: String,
    pub title: String,
    pub path: String,
    pub exists: bool,
    pub customized: bool,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeConfigGroup {
    pub runtime_id: String,
    pub runtime_label: String,
    /// 变体键（php: 8.3；mysql: 5.7/8.4；单版本: 版本号）
    pub version: String,
    pub display_version: String,
    /// 对应运行时分类：php / web / db / redis / tools / system
    pub category: String,
    pub files: Vec<RuntimeConfigFile>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeConfigContent {
    pub path: String,
    pub content: String,
    pub customized: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostsStatus {
    pub writable: bool,
    /// 当前进程是否已以管理员身份运行
    pub elevated: bool,
    /// 正占用 hosts 文件的外部进程名（Restart Manager 探测，可能为空）
    pub locked_by: Vec<String>,
    pub managed_entries: Vec<HostsEntry>,
    /// 待写入：期望中有、标记块中缺失的条目（仅新增差异）
    pub pending_entries: Vec<HostsEntry>,
    /// 待移除：标记块中有、期望中已不存在的条目（删除站点 / 修改域名后的旧域名）
    pub obsolete_entries: Vec<HostsEntry>,
    pub hosts_path: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostsSyncResult {
    pub ok: bool,
    pub written: usize,
    pub backup_path: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct LogFile {
    pub id: String,
    pub path: String,
    pub size: u64,
    pub modified_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectDetection {
    pub path: String,
    /// `webman` | `unknown`
    pub framework: String,
    /// `workerman` | `unknown`
    pub driver: String,
    pub php_constraint: Option<String>,
    pub port: u16,
    pub has_windows_launcher: bool,
    pub launch_script: String,
    pub workerman_version: Option<String>,
    pub warnings: Vec<String>,
    pub suggested_runtime: Option<CliRuntimeChoice>,
    pub fallback_hint: Option<String>,
    pub required_php: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ImportOptions {
    #[serde(default)]
    pub runtime: CliRuntimeChoice,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportOutcome {
    pub site: Option<Site>,
    pub need_install: Option<String>,
    pub fallback_hint: Option<String>,
    pub warnings: Vec<String>,
    pub detection: ProjectDetection,
}

/// 删除站点/CLI 项目的可选项：默认仅删除配置，代码目录默认保留。
#[derive(Clone, Debug, Deserialize)]
pub struct SiteDeleteOptions {
    #[serde(default = "default_delete_config")]
    pub delete_config: bool,
    #[serde(default)]
    pub delete_dir: bool,
}

fn default_delete_config() -> bool {
    true
}

#[derive(Clone, Debug, Serialize)]
pub struct SiteDeleteReport {
    pub config_deleted: bool,
    pub dir_deleted: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ComposerResult {
    pub code: i32,
    pub output_tail: String,
    /// 实际执行的工作目录（自动定位后）
    pub work_dir: String,
    /// work_dir 是否由输入目录向上定位得到（两者规范化后不同）
    pub auto_located: bool,
}

/// Composer 目标目录探测结果（站点根 / 任意目录，供前端展示与提示）。
#[derive(Clone, Debug, Serialize)]
pub struct ComposerTargetInfo {
    /// 用户输入 / 站点原始 root
    pub input_dir: String,
    /// 解析后的实际工作目录
    pub work_dir: String,
    /// 输入目录是否存在且为目录（相对路径一律 false）
    pub dir_exists: bool,
    /// work_dir 下是否存在 composer.json 文件
    pub has_composer_json: bool,
    pub auto_located: bool,
    /// 实际将使用的 PHP 版本（已安装），无可用 PHP 时为 None
    pub php_version: Option<String>,
    /// composer.phar 是否已安装
    pub composer_installed: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ComposerOutput {
    pub site_id: String,
    pub stream: String,
    /// 语义标签（复用 scaffold 构建输出分类：进度/下载/安装/配置/成功/提醒/警告/错误/失败…）
    pub tag: OutputTag,
    pub line: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct DownloadProgress {
    pub id: String,
    pub received: u64,
    pub total: Option<u64>,
    /// `download` | `verify` | `extract`
    pub phase: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Notice {
    pub level: String,
    pub title: String,
    pub message: String,
    pub action: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SystemService {
    pub name: String,
    pub kind: String,
    pub installed: bool,
    pub state: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ServiceTaskResult {
    pub ok: bool,
    pub message: String,
    pub output: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub detected_at: String,
    pub procs: Vec<String>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActionResult {
    pub ok: bool,
    pub message: String,
}
