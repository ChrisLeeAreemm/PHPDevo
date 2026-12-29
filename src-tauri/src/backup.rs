//! B3 一键备份与恢复：归档格式、清单、打包/安全解包、数据库导出导入、恢复时的状态重载。
//!
//! 归档结构（格式 v1）：
//! ```text
//! manifest.json
//! state/settings.json
//! state/sites.json
//! state/custom-configs.json
//! config/...                       （与 <ROOT>/config 同相对结构，含 config/ssl）
//! databases/<engine>/<db>.sql      （--databases 导出，自带 CREATE DATABASE）
//! hosts/phpdevo.hosts              （hosts 标记块快照）
//! ```
//!
//! 不在备份内：运行时二进制（runtime/）、站点源码、日志、缓存、数据库物理文件、
//! `state/runtime-installed.json` 等与机器相关的状态。

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use chrono::Local;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::constants::APP_DISPLAY_NAME;
use crate::error::AppError;
use crate::services::DbEngine;
use crate::sites::{parse_store, Site, SiteStore};
use crate::state::{atomic_write_json, AppState, Settings};

pub const BACKUP_FORMAT_VERSION: u32 = 1;
pub const MANIFEST_ENTRY: &str = "manifest.json";
pub const SETTINGS_ENTRY: &str = "state/settings.json";
pub const SITES_ENTRY: &str = "state/sites.json";
pub const CUSTOM_CONFIGS_ENTRY: &str = "state/custom-configs.json";
pub const HOSTS_ENTRY: &str = "hosts/phpdevo.hosts";
pub const CONFIG_PREFIX: &str = "config/";
pub const DB_PREFIX: &str = "databases/";

pub const KIND_MANUAL: &str = "manual";
pub const KIND_PRE_RESTORE: &str = "pre-restore";

/// 导出/恢复时排除的系统库（大小写不敏感）。
pub const SYSTEM_DATABASES: [&str; 4] =
    ["mysql", "information_schema", "performance_schema", "sys"];

/// 读取 `manifest.json` 的字节上限（防超大/伪造清单占满内存）。
pub const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
/// 解包后单个备份条目的字节上限（4 GiB）。
pub const MAX_EXTRACT_ENTRY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// 解包后全部白名单条目的总字节上限（8 GiB）。
pub const MAX_EXTRACT_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// 普通 SQL（ping / `SHOW DATABASES` 等）等待超时。
pub const SQL_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// DDL 类 SQL（`DROP DATABASE` 等可能因大库元数据操作较慢）等待超时。
pub const SQL_DDL_TIMEOUT: Duration = Duration::from_secs(180);
/// 单个数据库导出总超时（30 分钟）。
pub const DUMP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 单个数据库导入总超时（60 分钟）。
pub const IMPORT_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// 导入临时 stderr 文件（`phpdevo-import-*.err`）超过该时长视为残留并清理。
const IMPORT_ERR_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// 轮询子进程状态的间隔。
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(50);

// ---------------------------------------------------------------------------
// 数据结构
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupDbEntry {
    /// `mysql` | `mariadb`
    pub engine: String,
    pub name: String,
    /// 导出 SQL 的原始字节数（未压缩）
    pub bytes: u64,
}

fn true_default() -> bool {
    true
}

/// 一键备份可选项：四项均可独立勾选（缺省全部包含，兼容旧调用方与恢复前安全备份）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupOptions {
    /// 站点与设置（sites.json / settings.json / custom-configs.json）
    #[serde(default = "true_default")]
    pub sites: bool,
    /// 配置与 HTTPS 证书（config/** 含 config/ssl）
    #[serde(default = "true_default")]
    pub config: bool,
    /// 数据库（MySQL / MariaDB 用户库 SQL 导出）
    #[serde(default = "true_default")]
    pub databases: bool,
    /// hosts 快照（hosts 标记块条目）
    #[serde(default = "true_default")]
    pub hosts: bool,
}

impl Default for BackupOptions {
    fn default() -> Self {
        BackupOptions {
            sites: true,
            config: true,
            databases: true,
            hosts: true,
        }
    }
}

impl BackupOptions {
    pub fn any(&self) -> bool {
        self.sites || self.config || self.databases || self.hosts
    }

    /// manifest.included 的稳定标识列表（按界面顺序）。
    pub fn included_keys(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if self.sites {
            out.push("sites".to_string());
        }
        if self.config {
            out.push("config".to_string());
        }
        if self.databases {
            out.push("databases".to_string());
        }
        if self.hosts {
            out.push("hosts".to_string());
        }
        out
    }

    pub fn validate(&self) -> Result<(), AppError> {
        if !self.any() {
            return Err(AppError::runtime("至少选择一项要备份的内容"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupManifest {
    pub format: u32,
    pub app: String,
    pub app_version: String,
    pub created_at: String,
    /// `manual` | `pre-restore`
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub data_root: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub sites_count: usize,
    #[serde(default)]
    pub site_ids: Vec<String>,
    #[serde(default)]
    pub ssl_included: bool,
    #[serde(default)]
    pub databases: Vec<BackupDbEntry>,
    #[serde(default)]
    pub notes: Vec<String>,
    /// 本次备份包含的条目标识：`sites` / `config` / `databases` / `hosts`
    #[serde(default)]
    pub included: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupProgress {
    /// `backup` | `restore`
    pub task: String,
    pub phase: String,
    pub message: String,
    pub percent: Option<u8>,
    pub current: usize,
    pub total: usize,
    pub bytes: Option<u64>,
}

impl BackupProgress {
    pub fn new(task: &str, phase: &str, message: impl Into<String>, percent: Option<u8>) -> Self {
        BackupProgress {
            task: task.to_string(),
            phase: phase.to_string(),
            message: message.into(),
            percent,
            current: 0,
            total: 0,
            bytes: None,
        }
    }

    pub fn counts(mut self, current: usize, total: usize) -> Self {
        self.current = current;
        self.total = total;
        self
    }

    pub fn with_bytes(mut self, bytes: u64) -> Self {
        self.bytes = Some(bytes);
        self
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupEntry {
    pub path: String,
    pub file_name: String,
    pub size: u64,
    pub modified_at: String,
    pub kind: String,
    pub valid: bool,
    pub error: Option<String>,
    pub manifest: Option<BackupManifest>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupList {
    pub dir: String,
    pub entries: Vec<BackupEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupSiteBrief {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub hosts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupInspect {
    pub path: String,
    pub file_name: String,
    pub size: u64,
    pub manifest: BackupManifest,
    pub sites: Vec<BackupSiteBrief>,
    pub has_settings: bool,
    pub has_ssl: bool,
    pub databases: Vec<BackupDbEntry>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ArchiveMeta {
    pub kind: String,
    pub notes: Vec<String>,
}

/// 恢复文件阶段的结果摘要。
#[derive(Clone, Debug, Default, Serialize)]
pub struct RestoredStateInfo {
    pub settings_restored: bool,
    pub sites_restored: bool,
    pub custom_configs_restored: bool,
    pub sites_count: usize,
    pub config_files_copied: usize,
    pub ssl_restored: bool,
    pub warnings: Vec<String>,
}

/// 本机已安装数据库引擎的客户端连接信息（端口/密码取自当前设置）。
#[derive(Clone, Debug)]
pub struct DbConn {
    pub engine: DbEngine,
    pub client: PathBuf,
    pub dump: PathBuf,
    pub port: u16,
    pub password: String,
}

impl DbConn {
    pub fn label(&self) -> &'static str {
        self.engine.label()
    }
    pub fn engine_name(&self) -> &'static str {
        self.engine.name()
    }
    pub fn proc_id(&self) -> crate::supervisor::ProcId {
        self.engine.proc_id()
    }
}

// ---------------------------------------------------------------------------
// 命名 / 路径 / 校验（纯函数，便于单测）
// ---------------------------------------------------------------------------

/// 备份文件名：`phpdevo-backup-YYYYMMDD-HHMMSS.zip` 或 `pre-restore-YYYYMMDD-HHMMSS.zip`。
pub fn backup_file_name(kind: &str, now: chrono::DateTime<Local>) -> String {
    let prefix = if kind == KIND_PRE_RESTORE {
        "pre-restore"
    } else {
        "phpdevo-backup"
    };
    format!("{prefix}-{}.zip", now.format("%Y%m%d-%H%M%S"))
}

/// 在目录内生成不冲突的文件名（重名追加 `-2`、`-3`…）。
pub fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let first = dir.join(file_name);
    if !first.exists() {
        return first;
    }
    let stem = file_name.strip_suffix(".zip").unwrap_or(file_name);
    let mut n = 2usize;
    loop {
        let cand = dir.join(format!("{stem}-{n}.zip"));
        if !cand.exists() {
            return cand;
        }
        n += 1;
    }
}

/// 备份解包只接受的条目前缀（防路径穿越 / 防污染其它目录）。
pub fn is_allowed_entry(rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    if rel.is_empty() || rel.starts_with('/') || rel.contains(':') || rel.contains("..") {
        return false;
    }
    rel == MANIFEST_ENTRY
        || rel.starts_with(CONFIG_PREFIX)
        || rel.starts_with(DB_PREFIX)
        || rel == HOSTS_ENTRY
        || rel == SETTINGS_ENTRY
        || rel == SITES_ENTRY
        || rel == CUSTOM_CONFIGS_ENTRY
}

pub fn engine_from_name(name: &str) -> Option<DbEngine> {
    match name.trim().to_ascii_lowercase().as_str() {
        "mysql" => Some(DbEngine::Mysql),
        "mariadb" => Some(DbEngine::MariaDb),
        _ => None,
    }
}

pub fn dump_entry_name(engine: &str, db: &str) -> String {
    format!("{DB_PREFIX}{engine}/{db}.sql")
}

pub fn dump_entry_path(extract_dir: &Path, engine: &str, db: &str) -> PathBuf {
    extract_dir
        .join(DB_PREFIX)
        .join(engine)
        .join(format!("{db}.sql"))
}

/// 数据库名合法字符（与迁移模块一致，并限制 MySQL 64 字符上限）。
pub fn valid_db_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$' | '.'))
}

pub fn is_system_database(name: &str) -> bool {
    SYSTEM_DATABASES
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name.trim()))
}

/// 解析 `SHOW DATABASES` 输出：过滤系统库/非法名并去重排序。
pub fn parse_user_databases(stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let name = line.trim();
        if name.is_empty()
            || name.starts_with('#')
            || !valid_db_name(name)
            || is_system_database(name)
        {
            continue;
        }
        if !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// 压缩包底层
// ---------------------------------------------------------------------------

fn zip_options() -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)
}

fn zip_err(msg: impl Into<String>) -> AppError {
    AppError::runtime(msg)
}

fn zip_add_file(zip: &mut ZipWriter<File>, src: &Path, entry: &str) -> Result<u64, AppError> {
    let mut f = File::open(src).map_err(|e| AppError::io(src, e))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    zip.start_file(entry, zip_options())
        .map_err(|e| zip_err(format!("写入备份归档失败（{entry}）：{e}")))?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| AppError::io(src, e))?;
        if n == 0 {
            break;
        }
        zip.write_all(&buf[..n])
            .map_err(|e| zip_err(format!("写入备份归档失败（{entry}）：{e}")))?;
    }
    Ok(len)
}

fn zip_add_dir(
    zip: &mut ZipWriter<File>,
    dir: &Path,
    prefix: &str,
    count: &mut usize,
    names: &mut Vec<String>,
) -> Result<(), AppError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut items: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| AppError::io(dir, e))?
        .flatten()
        .collect();
    items.sort_by_key(|e| e.file_name());
    for item in items {
        let path = item.path();
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = item.file_name().to_string_lossy().to_string();
        let entry = format!("{prefix}{name}");
        if ft.is_dir() {
            zip_add_dir(zip, &path, &format!("{entry}/"), count, names)?;
        } else if ft.is_file() {
            zip_add_file(zip, &path, &entry)?;
            names.push(entry);
            *count += 1;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 数据库：连接、列出、导出、导入
// ---------------------------------------------------------------------------

/// 本机已安装的数据库引擎连接信息；未安装返回 `None`。
pub fn db_conn(state: &AppState, engine: DbEngine) -> Result<Option<DbConn>, AppError> {
    if !state.is_runtime_installed(engine.name()) {
        return Ok(None);
    }
    let paths = &state.paths;
    let settings = state.settings.read().clone();
    let (client, dump, port) = match engine {
        DbEngine::Mysql => (
            paths.mysql_bin("mysql.exe"),
            paths.mysql_bin("mysqldump.exe"),
            settings.mysql_port,
        ),
        DbEngine::MariaDb => {
            let client = crate::services::mariadb_client_exe(paths);
            let mut dump = paths.mariadb_bin("mariadb-dump.exe");
            if !dump.is_file() {
                dump = paths.mariadb_bin("mysqldump.exe");
            }
            (client, dump, settings.mariadb_port)
        }
    };
    if !client.is_file() {
        return Err(AppError::runtime(format!(
            "找不到 {} 客户端：{}",
            engine.label(),
            client.display()
        )));
    }
    if !dump.is_file() {
        return Err(AppError::runtime(format!(
            "找不到 {} 导出程序：{}",
            engine.label(),
            dump.display()
        )));
    }
    Ok(Some(DbConn {
        engine,
        client,
        dump,
        port,
        password: settings.db_root_password,
    }))
}

/// 数据库客户端公共参数：密码不再通过 `-p<密码>` 命令行参数传递（避免出现在进程命令行中），
/// 改由 [`client_env`] 以 `MYSQL_PWD` 环境变量注入（mysql / mysqldump / mariadb / mariadb-dump 均支持）。
fn base_conn_args(conn: &DbConn) -> Vec<OsString> {
    vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{}", conn.port)),
        OsString::from("-uroot"),
    ]
}

/// 数据库客户端进程所需的环境变量（root 密码经 `MYSQL_PWD` 传递，不进命令行）。
pub fn client_env(conn: &DbConn) -> Vec<(String, String)> {
    if conn.password.is_empty() {
        Vec::new()
    } else {
        vec![("MYSQL_PWD".to_string(), conn.password.clone())]
    }
}

fn sql_client_args(conn: &DbConn, sql: &str) -> Vec<OsString> {
    let mut args = base_conn_args(conn);
    args.extend([
        OsString::from("--default-character-set=utf8mb4"),
        OsString::from("-N"),
        OsString::from("-B"),
        OsString::from("-e"),
        OsString::from(sql),
    ]);
    args
}

fn stream_client_args(conn: &DbConn) -> Vec<OsString> {
    let mut args = base_conn_args(conn);
    args.extend([
        OsString::from("--default-character-set=utf8mb4"),
        OsString::from("--max_allowed_packet=256M"),
    ]);
    args
}

fn run_sql_with_timeout(
    conn: &DbConn,
    sql: &str,
    timeout: Duration,
) -> Result<std::process::Output, AppError> {
    crate::platform::run_capture_with_env(
        &conn.client,
        &sql_client_args(conn, sql),
        &client_env(conn),
        timeout,
    )
}

/// 短查询（ping、`SHOW DATABASES` 等）沿用 30 秒超时。
fn run_sql(conn: &DbConn, sql: &str) -> Result<std::process::Output, AppError> {
    run_sql_with_timeout(conn, sql, SQL_QUERY_TIMEOUT)
}

fn stderr_text(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_string()
}

/// 带总超时等待子进程结束（轮询 `try_wait`）：
/// - 正常退出：返回 `Ok(Some(status))`；
/// - 超过 `timeout`：kill 子进程并 wait 回收，返回 `Ok(None)`（由调用方给出业务超时错误）；
/// - 等待本身出错：返回 `Err`。
pub fn wait_child_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
    tick: Duration,
) -> Result<Option<std::process::ExitStatus>, AppError> {
    let tick = tick.max(Duration::from_millis(1));
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(None);
                }
                let remain = deadline.saturating_duration_since(now);
                std::thread::sleep(tick.min(remain));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::runtime(format!("等待子进程退出失败：{e}")));
            }
        }
    }
}

pub fn ping(conn: &DbConn) -> bool {
    run_sql(conn, "SELECT 1")
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// 列出用户数据库（排除系统库）。
pub fn list_databases(conn: &DbConn) -> Result<Vec<String>, AppError> {
    let out = run_sql(conn, "SHOW DATABASES")?;
    if !out.status.success() {
        return Err(AppError::runtime(format!(
            "{} 读取数据库列表失败：{}",
            conn.label(),
            stderr_text(&out)
        )));
    }
    Ok(parse_user_databases(&String::from_utf8_lossy(&out.stdout)))
}

/// 导出参数：`--databases` 让 SQL 自带 CREATE DATABASE / USE，保留原字符集。
pub fn dump_args(conn: &DbConn, db: &str, gtid_off: bool) -> Vec<OsString> {
    let mut args = base_conn_args(conn);
    args.extend(
        [
            "--default-character-set=utf8mb4",
            "--single-transaction",
            "--quick",
            "--routines",
            "--triggers",
            "--events",
            "--skip-lock-tables",
            "--max_allowed_packet=256M",
        ]
        .into_iter()
        .map(OsString::from),
    );
    if gtid_off {
        args.push(OsString::from("--set-gtid-purged=OFF"));
    }
    args.push(OsString::from("--databases"));
    args.push(OsString::from(db));
    args
}

/// 判断 mysqldump 是否支持 `--set-gtid-purged`（MySQL 5.6+ 支持；MariaDB 不支持）。
pub fn dump_supports_gtid_off(dump_exe: &Path) -> bool {
    let Ok(out) = crate::platform::run_capture(
        dump_exe,
        &[OsString::from("--version")],
        Duration::from_secs(3),
    ) else {
        return false;
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if text.to_lowercase().contains("mariadb") {
        return false;
    }
    let re = regex::Regex::new(r"Ver\s+(\d+)\.(\d+)").unwrap();
    match re.captures(&text) {
        Some(c) => {
            let major: u32 = c[1].parse().unwrap_or(0);
            let minor: u32 = c[2].parse().unwrap_or(0);
            major > 5 || (major == 5 && minor >= 6)
        }
        None => false,
    }
}

/// 导出单个数据库到 SQL 文件；对 `--set-gtid-purged` 不兼容的旧版导出程序自动去掉参数重试一次。
/// 总时长超过 [`DUMP_TIMEOUT`] 时终止导出进程并删除半成品文件。
pub fn dump_database(conn: &DbConn, db: &str, out_file: &Path) -> Result<u64, AppError> {
    if !valid_db_name(db) {
        return Err(AppError::runtime(format!("数据库名包含非法字符：{db}")));
    }
    if let Some(parent) = out_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    let mut gtid = dump_supports_gtid_off(&conn.dump);
    for attempt in 0..2 {
        let args = dump_args(conn, db, gtid);
        let stdout = File::create(out_file).map_err(|e| AppError::io(out_file, e))?;
        let mut cmd = Command::new(&conn.dump);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::piped())
            .creation_flags(crate::platform::CREATE_NO_WINDOW);
        for (k, v) in client_env(conn) {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| AppError::runtime(format!("无法启动数据库导出程序：{e}")))?;
        // stderr 由独立线程读取，避免导出程序输出较多时写满管道造成阻塞死锁
        let stderr = child.stderr.take();
        let err_reader = std::thread::spawn(move || -> Vec<u8> {
            let mut buf = Vec::new();
            if let Some(mut s) = stderr {
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });
        let waited = wait_child_with_timeout(&mut child, DUMP_TIMEOUT, CHILD_POLL_INTERVAL);
        let err_bytes = err_reader.join().unwrap_or_default();
        let err = String::from_utf8_lossy(&err_bytes).trim().to_string();
        let status = match waited {
            Ok(Some(status)) => status,
            Ok(None) => {
                let _ = std::fs::remove_file(out_file);
                return Err(AppError::runtime(format!(
                    "导出 {} 数据库 {db} 超时（30 分钟）",
                    conn.label()
                )));
            }
            Err(e) => {
                let _ = std::fs::remove_file(out_file);
                return Err(e);
            }
        };
        if status.success() {
            let bytes = std::fs::metadata(out_file).map(|m| m.len()).unwrap_or(0);
            return Ok(bytes);
        }
        if attempt == 0 && gtid && err.contains("set-gtid-purged") {
            gtid = false;
            continue;
        }
        let _ = std::fs::remove_file(out_file);
        return Err(AppError::runtime(format!(
            "导出 {} 数据库 {db} 失败：{}",
            conn.label(),
            if err.is_empty() {
                format!("退出码 {:?}", status.code())
            } else {
                err
            }
        )));
    }
    Err(AppError::runtime(format!("导出数据库 {db} 失败")))
}

/// 导入临时错误输出文件守卫：离开作用域（含提前返回/报错）时删除 `phpdevo-import-*.err`。
struct ImportErrGuard {
    path: PathBuf,
    file: Option<File>,
}

impl ImportErrGuard {
    fn create(path: PathBuf) -> Result<Self, AppError> {
        let file = File::create(&path).map_err(|e| AppError::io(&path, e))?;
        Ok(Self {
            path,
            file: Some(file),
        })
    }

    fn take_file(&mut self) -> Option<File> {
        self.file.take()
    }

    fn read_trimmed(&self) -> String {
        std::fs::read(&self.path)
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default()
    }
}

impl Drop for ImportErrGuard {
    fn drop(&mut self) {
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 清理目录中超过 `max_age` 的 `phpdevo-import-*.err` 残留文件，返回删除数量（失败忽略）。
fn cleanup_stale_import_errs(dir: &Path, max_age: Duration) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().to_lowercase();
        if !(name.starts_with("phpdevo-import-") && name.ends_with(".err")) {
            continue;
        }
        let path = item.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default();
        if age > max_age && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 导入 SQL 文件到指定库：先 DROP DATABASE，再由客户端回放（导出文件自带 CREATE DATABASE / USE）。
/// 总时长超过 [`IMPORT_TIMEOUT`] 时终止导入进程并返回超时错误。
pub fn import_database(
    conn: &DbConn,
    db: &str,
    dump_file: &Path,
    on_bytes: &mut dyn FnMut(u64, u64),
) -> Result<u64, AppError> {
    if !valid_db_name(db) {
        return Err(AppError::runtime(format!("数据库名包含非法字符：{db}")));
    }
    // DROP DATABASE 可能触发大库元数据/文件删除，使用更长的 DDL 超时
    let drop_out = run_sql_with_timeout(
        conn,
        &format!("DROP DATABASE IF EXISTS `{db}`"),
        SQL_DDL_TIMEOUT,
    )?;
    if !drop_out.status.success() {
        return Err(AppError::runtime(format!(
            "无法清理现有数据库 {db}：{}",
            stderr_text(&drop_out)
        )));
    }
    let total = std::fs::metadata(dump_file)
        .map_err(|e| AppError::io(dump_file, e))?
        .len();
    // 尽力清理系统临时目录中超过 24 小时的旧残留（上次异常退出遗留）
    cleanup_stale_import_errs(&std::env::temp_dir(), IMPORT_ERR_MAX_AGE);
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    let mut err_guard =
        ImportErrGuard::create(std::env::temp_dir().join(format!("phpdevo-import-{stamp}.err")))?;
    let err_file = err_guard
        .take_file()
        .ok_or_else(|| AppError::runtime("无法建立数据库导入错误输出"))?;
    let mut cmd = Command::new(&conn.client);
    cmd.args(stream_client_args(conn))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(err_file))
        .creation_flags(crate::platform::CREATE_NO_WINDOW);
    for (k, v) in client_env(conn) {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::runtime(format!("无法启动数据库导入客户端：{e}")))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AppError::runtime("无法建立数据库导入通道"))?;
    let mut reader = File::open(dump_file).map_err(|e| AppError::io(dump_file, e))?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let mut write_err: Option<std::io::Error> = None;
    let started = Instant::now();
    let mut timed_out = false;
    loop {
        if started.elapsed() >= IMPORT_TIMEOUT {
            timed_out = true;
            break;
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::io(dump_file, e));
            }
        };
        if n == 0 {
            break;
        }
        if let Err(e) = stdin.write_all(&buf[..n]) {
            write_err = Some(e);
            break;
        }
        done += n as u64;
        on_bytes(done.min(total), total);
    }
    drop(stdin);
    let remaining = IMPORT_TIMEOUT.saturating_sub(started.elapsed());
    if timed_out {
        let _ = child.kill();
        let _ = child.wait();
        return Err(AppError::runtime(format!(
            "导入数据库 {db} 超时（60 分钟）"
        )));
    }
    // 数据写完后再客户端仍未退出（例如卡在提交/回放）时同样按总超时终止
    let status = match wait_child_with_timeout(&mut child, remaining, CHILD_POLL_INTERVAL) {
        Ok(Some(status)) => status,
        Ok(None) => {
            return Err(AppError::runtime(format!(
                "导入数据库 {db} 超时（60 分钟）"
            )));
        }
        Err(e) => {
            return Err(AppError::runtime(format!(
                "等待数据库导入进程失败：{}",
                e.message()
            )));
        }
    };
    let err_text = err_guard.read_trimmed();
    if let Some(e) = write_err {
        return Err(AppError::runtime(format!("写入数据库导入通道失败：{e}")));
    }
    if !status.success() {
        return Err(AppError::runtime(format!(
            "导入数据库 {db} 失败：{}",
            if err_text.is_empty() {
                format!("退出码 {:?}", status.code())
            } else {
                err_text
            }
        )));
    }
    Ok(total)
}

// ---------------------------------------------------------------------------
// hosts 快照
// ---------------------------------------------------------------------------

/// 读取 hosts 标记块条目，序列化为快照文本（无条目返回 `None`）。
pub fn hosts_snapshot(_state: &AppState) -> Option<String> {
    let path = crate::hosts::hosts_file_path();
    let raw = std::fs::read(&path).ok()?;
    let (_, text) = crate::hosts::decode_preserving(&raw);
    let entries = crate::hosts::parse_managed(&text);
    if entries.is_empty() {
        return None;
    }
    let mut out = String::new();
    for e in entries {
        out.push_str(&format!("{} {}\r\n", e.ip, e.host));
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// 打包
// ---------------------------------------------------------------------------

/// 生成下一次备份的目标路径（确保备份目录存在，自动避免重名）。
pub fn next_backup_path(state: &AppState, kind: &str) -> Result<PathBuf, AppError> {
    let dir = state.paths.backup_dir();
    std::fs::create_dir_all(&dir).map_err(|e| AppError::io(&dir, e))?;
    let name = backup_file_name(kind, Local::now());
    Ok(unique_path(&dir, &name))
}

/// 打包备份归档：按 `options` 选择性打包 state（当前内存中的 settings/sites + custom-configs 文件）、
/// config/、hosts 快照、数据库导出与 manifest。失败时不留下半成品 zip。
pub fn create_archive(
    state: &AppState,
    target: &Path,
    meta: ArchiveMeta,
    db_conns: &[DbConn],
    options: &BackupOptions,
    progress: &mut dyn FnMut(BackupProgress),
) -> Result<BackupManifest, AppError> {
    options.validate()?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    let work_dir = state
        .paths
        .cache
        .join(format!("backup-work-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).map_err(|e| AppError::io(&work_dir, e))?;
    let tmp = target.with_extension("zip.tmp");
    let _ = std::fs::remove_file(&tmp);

    let result = (|| -> Result<BackupManifest, AppError> {
        let file = File::create(&tmp).map_err(|e| AppError::io(&tmp, e))?;
        let mut zip = ZipWriter::new(file);

        if options.sites {
            progress(BackupProgress::new(
                "backup",
                "packing_state",
                "正在打包站点与设置…",
                Some(5),
            ));
            let settings_json =
                serde_json::to_vec_pretty(&*state.settings.read()).map_err(AppError::from)?;
            zip.start_file(SETTINGS_ENTRY, zip_options())
                .map_err(|e| zip_err(format!("写入 settings.json 失败：{e}")))?;
            zip.write_all(&settings_json)
                .map_err(|e| zip_err(format!("写入 settings.json 失败：{e}")))?;
            let sites_json =
                serde_json::to_vec_pretty(&*state.sites.read()).map_err(AppError::from)?;
            zip.start_file(SITES_ENTRY, zip_options())
                .map_err(|e| zip_err(format!("写入 sites.json 失败：{e}")))?;
            zip.write_all(&sites_json)
                .map_err(|e| zip_err(format!("写入 sites.json 失败：{e}")))?;
            let cc_path = state.paths.custom_configs_path();
            if cc_path.is_file() {
                zip_add_file(&mut zip, &cc_path, CUSTOM_CONFIGS_ENTRY)?;
            }
        }

        let mut ssl_included = false;
        if options.config {
            progress(BackupProgress::new(
                "backup",
                "packing_config",
                "正在打包配置与 HTTPS 证书…",
                Some(10),
            ));
            let config_dir = state.paths.config.clone();
            let mut config_files = 0usize;
            let mut config_names: Vec<String> = Vec::new();
            if config_dir.is_dir() {
                zip_add_dir(
                    &mut zip,
                    &config_dir,
                    CONFIG_PREFIX,
                    &mut config_files,
                    &mut config_names,
                )?;
            }
            // 以实际打包进归档的条目为准（与 inspect.has_ssl 的口径一致）
            ssl_included = config_names.iter().any(|n| n.starts_with("config/ssl/"));
        }
        if options.hosts {
            if let Some(snapshot) = hosts_snapshot(state) {
                zip.start_file(HOSTS_ENTRY, zip_options())
                    .map_err(|e| zip_err(format!("写入 hosts 快照失败：{e}")))?;
                zip.write_all(snapshot.as_bytes())
                    .map_err(|e| zip_err(format!("写入 hosts 快照失败：{e}")))?;
            }
        }

        // 数据库：先列出各引擎用户库，再逐库导出（导出到临时文件 → 入 zip → 删临时文件）
        let mut db_entries: Vec<BackupDbEntry> = Vec::new();
        if options.databases {
            let mut plan: Vec<(&DbConn, Vec<String>)> = Vec::new();
            for conn in db_conns {
                let dbs = list_databases(conn).map_err(|e| {
                    AppError::runtime(format!(
                        "读取 {} 数据库列表失败：{}",
                        conn.label(),
                        e.message()
                    ))
                })?;
                if !dbs.is_empty() {
                    plan.push((conn, dbs));
                }
            }
            let total_dbs: usize = plan.iter().map(|(_, d)| d.len()).sum();
            let mut done_dbs = 0usize;
            for (conn, dbs) in &plan {
                for db in dbs {
                    let pct = 15u8
                        + ((done_dbs as f32 / total_dbs.max(1) as f32) * 70.0)
                            .round()
                            .clamp(0.0, 70.0) as u8;
                    progress(
                        BackupProgress::new(
                            "backup",
                            "dumping",
                            format!(
                                "正在导出 {} 数据库 {db}（{} / {}）",
                                conn.label(),
                                done_dbs + 1,
                                total_dbs
                            ),
                            Some(pct),
                        )
                        .counts(done_dbs + 1, total_dbs),
                    );
                    let dump_file = work_dir.join(format!("{}-{}.sql", conn.engine_name(), db));
                    let bytes = dump_database(conn, db, &dump_file)?;
                    let entry = dump_entry_name(conn.engine_name(), db);
                    zip_add_file(&mut zip, &dump_file, &entry)?;
                    let _ = std::fs::remove_file(&dump_file);
                    db_entries.push(BackupDbEntry {
                        engine: conn.engine_name().to_string(),
                        name: db.clone(),
                        bytes,
                    });
                    done_dbs += 1;
                }
            }
        }

        progress(BackupProgress::new(
            "backup",
            "finalizing",
            "正在写入备份清单…",
            Some(92),
        ));
        let site_ids: Vec<String> = if options.sites {
            state
                .sites
                .read()
                .list()
                .iter()
                .map(|s| s.id.clone())
                .collect()
        } else {
            Vec::new()
        };
        let manifest = BackupManifest {
            format: BACKUP_FORMAT_VERSION,
            app: APP_DISPLAY_NAME.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            created_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            kind: meta.kind,
            data_root: state.paths.root.to_string_lossy().to_string(),
            engine: state.settings.read().engine.runtime_id().to_string(),
            sites_count: site_ids.len(),
            site_ids,
            ssl_included,
            databases: db_entries,
            notes: meta.notes,
            included: options.included_keys(),
        };
        let manifest_json = serde_json::to_vec_pretty(&manifest).map_err(AppError::from)?;
        zip.start_file(MANIFEST_ENTRY, zip_options())
            .map_err(|e| zip_err(format!("写入 manifest.json 失败：{e}")))?;
        zip.write_all(&manifest_json)
            .map_err(|e| zip_err(format!("写入 manifest.json 失败：{e}")))?;
        let inner = zip
            .finish()
            .map_err(|e| zip_err(format!("完成备份归档失败：{e}")))?;
        drop(inner);

        if target.exists() {
            std::fs::remove_file(target).map_err(|e| AppError::io(target, e))?;
        }
        std::fs::rename(&tmp, target).map_err(|e| AppError::io(target, e))?;
        Ok(manifest)
    })();

    let _ = std::fs::remove_dir_all(&work_dir);
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------------------------
// 读取 / 检查 / 列表
// ---------------------------------------------------------------------------

fn validate_manifest_version(manifest: &BackupManifest) -> Result<(), AppError> {
    if manifest.format == 0 || manifest.format > BACKUP_FORMAT_VERSION {
        return Err(AppError::runtime(format!(
            "备份格式版本 v{} 不受当前版本支持（最高 v{}），请升级 PHPDevo 后再恢复",
            manifest.format, BACKUP_FORMAT_VERSION
        )));
    }
    Ok(())
}

/// 读取备份 zip 的 manifest（并校验格式版本；体积上限 [`MAX_MANIFEST_BYTES`]）。
pub fn read_manifest(path: &Path) -> Result<BackupManifest, AppError> {
    let file = File::open(path).map_err(|e| AppError::io(path, e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| AppError::runtime(format!("无法读取备份文件（可能已损坏）：{e}")))?;
    let mut entry = archive
        .by_name(MANIFEST_ENTRY)
        .map_err(|_| AppError::runtime("不是 PHPDevo 备份文件：缺少 manifest.json"))?;
    // 先按 zip 头声明的解压后大小拒绝超大清单，再限制实际读取字节数（防伪造头/解压炸弹）
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(AppError::runtime(format!(
            "备份清单文件过大（声明 {} 字节，上限 {} 字节），已拒绝读取",
            entry.size(),
            MAX_MANIFEST_BYTES
        )));
    }
    let mut bytes: Vec<u8> = Vec::new();
    (&mut entry)
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| AppError::runtime(format!("读取备份清单失败：{e}")))?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(AppError::runtime(format!(
            "备份清单文件过大（超过 {} 字节上限），已拒绝读取",
            MAX_MANIFEST_BYTES
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| AppError::runtime("读取备份清单失败：不是有效的 UTF-8 文本"))?;
    let manifest: BackupManifest =
        serde_json::from_str(&text).map_err(|e| AppError::runtime(format!("备份清单无效：{e}")))?;
    validate_manifest_version(&manifest)?;
    Ok(manifest)
}

fn read_zip_entry_text(archive: &mut ZipArchive<File>, name: &str) -> Option<String> {
    let mut entry = archive.by_name(name).ok()?;
    let mut text = String::new();
    entry.read_to_string(&mut text).ok()?;
    Some(text)
}

fn guess_kind_from_name(file_name: &str) -> String {
    if file_name.starts_with("pre-restore-") {
        KIND_PRE_RESTORE.to_string()
    } else if file_name.starts_with("phpdevo-backup-") {
        KIND_MANUAL.to_string()
    } else {
        "unknown".to_string()
    }
}

/// 列出备份目录中的 zip 及清单摘要（按修改时间倒序）。目录不存在时自动创建（失败忽略，返回空列表）。
pub fn list_backups(state: &AppState) -> BackupList {
    let dir = state.paths.backup_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut rows: Vec<(SystemTime, BackupEntry)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for item in rd.flatten() {
            let path = item.path();
            if !path.is_file() {
                continue;
            }
            let file_name = item.file_name().to_string_lossy().to_string();
            if !file_name.to_lowercase().ends_with(".zip") {
                continue;
            }
            let meta = item.metadata().ok();
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified = meta
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let modified_at = chrono::DateTime::<Local>::from(modified)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            let (kind, valid, error, manifest) = match read_manifest(&path) {
                Ok(m) => {
                    let k = if m.kind.is_empty() {
                        guess_kind_from_name(&file_name)
                    } else {
                        m.kind.clone()
                    };
                    (k, true, None, Some(m))
                }
                Err(e) => (
                    guess_kind_from_name(&file_name),
                    false,
                    Some(e.message()),
                    None,
                ),
            };
            rows.push((
                modified,
                BackupEntry {
                    path: path.to_string_lossy().to_string(),
                    file_name,
                    size,
                    modified_at,
                    kind,
                    valid,
                    error,
                    manifest,
                },
            ));
        }
    }
    rows.sort_by_key(|a| std::cmp::Reverse(a.0));
    BackupList {
        dir: dir.to_string_lossy().to_string(),
        entries: rows.into_iter().map(|(_, e)| e).collect(),
    }
}

/// 检查备份文件并生成恢复预览信息。
pub fn inspect_backup(path: &Path) -> Result<BackupInspect, AppError> {
    if !path.is_file() {
        return Err(AppError::runtime(format!(
            "备份文件不存在：{}",
            path.display()
        )));
    }
    let manifest = read_manifest(path)?;
    let file = File::open(path).map_err(|e| AppError::io(path, e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| AppError::runtime(format!("无法读取备份文件（可能已损坏）：{e}")))?;
    let names: Vec<String> = archive.file_names().map(|s| s.to_string()).collect();
    let has_settings = names.iter().any(|n| n == SETTINGS_ENTRY);
    let has_ssl = names.iter().any(|n| n.starts_with("config/ssl/"));
    let has_sites = names.iter().any(|n| n == SITES_ENTRY);
    let mut warnings: Vec<String> = Vec::new();
    let mut sites: Vec<BackupSiteBrief> = Vec::new();
    if has_sites {
        if let Some(text) = read_zip_entry_text(&mut archive, SITES_ENTRY) {
            match parse_store(&text) {
                Some(store) => {
                    sites = store
                        .list()
                        .iter()
                        .map(|s| BackupSiteBrief {
                            id: s.id.clone(),
                            name: s.name.clone(),
                            kind: site_kind_label(s),
                            hosts: s.hosts.clone(),
                        })
                        .collect();
                }
                None => warnings.push("备份中的站点配置（sites.json）无法解析".to_string()),
            }
        } else {
            warnings.push("备份中的站点配置（sites.json）读取失败".to_string());
        }
    } else {
        warnings.push("备份不包含站点配置（sites.json）".to_string());
    }
    if !has_settings {
        warnings.push("备份不包含设置（settings.json），恢复时将保留当前设置".to_string());
    }
    // 数据库清单与归档内容核对：系统库名/非法库名/缺少导出文件/字节数不符都在预览阶段提示
    for db in &manifest.databases {
        let entry_name = dump_entry_name(&db.engine, &db.name);
        if is_system_database(&db.name) {
            warnings.push(format!(
                "备份清单包含系统数据库名 {}，恢复时将被拒绝",
                db.name
            ));
            continue;
        }
        if !valid_db_name(&db.name) {
            warnings.push(format!(
                "备份清单中的数据库名非法：{}，恢复时将被拒绝",
                db.name
            ));
            continue;
        }
        if !names.iter().any(|n| n == &entry_name) {
            warnings.push(format!(
                "备份清单列出的数据库 {} 缺少导出文件（{}），恢复时将被拒绝",
                db.name, entry_name
            ));
            continue;
        }
        let actual = archive.by_name(&entry_name).map(|e| e.size()).unwrap_or(0);
        if actual == 0 {
            warnings.push(format!(
                "备份中数据库 {} 的导出文件为空（{}）",
                db.name, entry_name
            ));
        } else if actual != db.bytes {
            warnings.push(format!(
                "备份中数据库 {} 的导出文件大小与清单记录不一致（清单 {} 字节，实际 {} 字节）",
                db.name, db.bytes, actual
            ));
        }
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Ok(BackupInspect {
        path: path.to_string_lossy().to_string(),
        file_name: path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        size,
        databases: manifest.databases.clone(),
        manifest,
        sites,
        has_settings,
        has_ssl,
        warnings,
    })
}

fn site_kind_label(site: &Site) -> String {
    match site.kind {
        crate::sites::SiteKind::Php => "PHP".to_string(),
        crate::sites::SiteKind::Static => "静态".to_string(),
        crate::sites::SiteKind::Webman => "Webman".to_string(),
    }
}

// ---------------------------------------------------------------------------
// 解包与恢复文件
// ---------------------------------------------------------------------------

/// 解包大小配额校验（纯函数，便于单测）：单个条目超过 [`MAX_EXTRACT_ENTRY_BYTES`]
/// 或白名单条目累计超过 [`MAX_EXTRACT_TOTAL_BYTES`] 时返回错误；通过时返回新的累计字节数。
pub fn check_extract_budget(
    entry_name: &str,
    entry_size: u64,
    total_so_far: u64,
) -> Result<u64, AppError> {
    if entry_size > MAX_EXTRACT_ENTRY_BYTES {
        return Err(AppError::runtime(format!(
            "备份条目 {entry_name} 解压后过大（{} 字节，单条目上限 {} 字节），已拒绝恢复",
            entry_size, MAX_EXTRACT_ENTRY_BYTES
        )));
    }
    let total = total_so_far.saturating_add(entry_size);
    if total > MAX_EXTRACT_TOTAL_BYTES {
        return Err(AppError::runtime(format!(
            "备份解压后总大小超过上限（{} 字节，上限 {} 字节），已拒绝恢复",
            total, MAX_EXTRACT_TOTAL_BYTES
        )));
    }
    Ok(total)
}

/// 安全解包备份到临时目录：只解出白名单前缀，拒绝路径穿越；并限制解压后体积（防 zip 炸弹/写满磁盘）。
pub fn extract_backup(path: &Path, dest_dir: &Path) -> Result<usize, AppError> {
    if dest_dir.exists() {
        let _ = std::fs::remove_dir_all(dest_dir);
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| AppError::io(dest_dir, e))?;
    let file = File::open(path).map_err(|e| AppError::io(path, e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| AppError::runtime(format!("无法读取备份文件（可能已损坏）：{e}")))?;
    // 第一遍：按 zip 头声明的解压后大小做总量预检（不写盘）；非法路径/非白名单条目留给提取阶段处理。
    let mut declared_total = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| AppError::runtime(format!("读取备份条目失败：{e}")))?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !is_allowed_entry(&rel_str) {
            continue;
        }
        declared_total = check_extract_budget(&rel_str, entry.size(), declared_total)?;
    }
    let mut extracted = 0usize;
    let mut written_total = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| AppError::runtime(format!("读取备份条目失败：{e}")))?;
        if entry.is_dir() {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            return Err(AppError::runtime("备份文件包含非法路径，已中止恢复"));
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !is_allowed_entry(&rel_str) {
            continue;
        }
        if entry.is_symlink() {
            continue;
        }
        let out = dest_dir.join(&rel);
        if !out.starts_with(dest_dir) {
            return Err(AppError::runtime("备份文件条目越出解包目录，已中止恢复"));
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
        }
        // 逐条限制实际写出字节数：不超过声明大小、单条目上限与剩余总配额（防伪造 zip 头）
        let declared = entry.size();
        let cap = declared
            .min(MAX_EXTRACT_ENTRY_BYTES)
            .min(MAX_EXTRACT_TOTAL_BYTES.saturating_sub(written_total));
        let mut f = File::create(&out).map_err(|e| AppError::io(&out, e))?;
        let written = std::io::copy(&mut (&mut entry).take(cap.saturating_add(1)), &mut f)
            .map_err(|e| AppError::io(&out, e))?;
        if written > cap {
            return Err(AppError::runtime(format!(
                "备份条目 {rel_str} 解压后超过声明大小或大小上限，已拒绝恢复"
            )));
        }
        written_total = check_extract_budget(&rel_str, written, written_total)?;
        extracted += 1;
    }
    if !dest_dir.join(MANIFEST_ENTRY).is_file() {
        return Err(AppError::runtime(
            "不是 PHPDevo 备份文件：缺少 manifest.json",
        ));
    }
    if extracted == 0 {
        return Err(AppError::runtime("备份文件为空或不包含可恢复内容"));
    }
    Ok(extracted)
}

/// 恢复预检（数据库条目）：引擎已知、库名合法、不是系统库、且目标机已安装对应运行时。
pub fn validate_restore_databases(
    manifest: &BackupManifest,
    is_installed: &dyn Fn(&str) -> bool,
) -> Result<(), AppError> {
    for entry in &manifest.databases {
        let Some(engine) = engine_from_name(&entry.engine) else {
            return Err(AppError::runtime(format!(
                "备份包含未知数据库类型：{}",
                entry.engine
            )));
        };
        if is_system_database(&entry.name) {
            return Err(AppError::runtime(format!(
                "备份包含系统数据库名 {}，已拒绝恢复",
                entry.name
            )));
        }
        if !valid_db_name(&entry.name) {
            return Err(AppError::runtime(format!(
                "备份中的数据库名非法：{}",
                entry.name
            )));
        }
        if !is_installed(engine.name()) {
            return Err(AppError::runtime(format!(
                "备份包含 {} 数据库（{}），但本机未安装 {}；请先安装，或取消勾选「同时恢复数据库」后仅恢复站点与配置",
                engine.label(),
                entry.name,
                engine.label()
            )));
        }
    }
    Ok(())
}

/// 恢复预检（导出文件完整性）：每个清单数据库的导出文件必须存在、非空，
/// 且解压后的字节数与清单 `databases[].bytes` 一致。
pub fn validate_restore_dumps(
    manifest: &BackupManifest,
    extract_dir: &Path,
) -> Result<(), AppError> {
    for entry in &manifest.databases {
        let entry_name = dump_entry_name(&entry.engine, &entry.name);
        let file = dump_entry_path(extract_dir, &entry.engine, &entry.name);
        let meta = std::fs::metadata(&file).ok().filter(|m| m.is_file());
        let Some(meta) = meta else {
            return Err(AppError::runtime(format!(
                "备份文件不完整：缺少数据库 {} 的导出文件（{entry_name}）",
                entry.name
            )));
        };
        let actual = meta.len();
        if actual == 0 {
            return Err(AppError::runtime(format!(
                "备份文件不完整：数据库 {} 的导出文件为空（{entry_name}）",
                entry.name
            )));
        }
        if actual != entry.bytes {
            return Err(AppError::runtime(format!(
                "备份文件不完整：数据库 {} 的导出文件大小与清单记录不一致（清单 {} 字节，实际 {} 字节，{entry_name}）",
                entry.name, entry.bytes, actual
            )));
        }
    }
    Ok(())
}

/// 恢复 settings 前的净化规则（纯逻辑，便于单测）：
/// - 与启动迁移一致：旧备份缺少 `*_migrated` 标志时执行 [`crate::state::migrate_settings`]
///   （如旧版 `hosts_auto_sync=false` → 开启一次、`auto_start` 全关 → 全部自启）；
/// - 保留本机当前数据库 root 密码（避免与数据库实例密码不一致导致锁死）；
/// - `cli_php_version` 指向本机未安装版本时回退为自动；
/// - 按当前版本规则校验端口/参数。
pub fn normalize_restored_settings(
    restored: &mut Settings,
    current_password: &str,
    php_installed: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, AppError> {
    let mut warnings: Vec<String> = Vec::new();
    crate::state::migrate_settings(restored);
    if restored.db_root_password != current_password {
        restored.db_root_password = current_password.to_string();
        warnings.push("数据库 root 密码保留本机当前设置（不随备份覆盖）".to_string());
    }
    if !restored.cli_php_version.is_empty() && !php_installed(&restored.cli_php_version) {
        warnings.push(format!(
            "备份选择的命令行 PHP {} 本机未安装，已回退为自动选择",
            restored.cli_php_version
        ));
        restored.cli_php_version = String::new();
    }
    crate::commands::app::validate_settings(restored)?;
    Ok(warnings)
}

/// 跨数据目录恢复时，把自定义配置锁定清单中的旧数据根前缀替换为当前数据根
///（`custom-configs.json` 存的是绝对路径的规整键，换目录/换机器后需要重映射）。
pub fn remap_custom_configs(list: &mut [String], old_root: &str, new_root: &str) -> usize {
    let old = old_root
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/")
        .to_lowercase();
    let new = new_root
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/")
        .to_lowercase();
    if old.is_empty() || old == new {
        return 0;
    }
    let mut changed = 0usize;
    let old_len = old.len();
    for item in list.iter_mut() {
        let norm = item.replace('\\', "/");
        let prefix_matches = norm
            .get(..old_len)
            .map(|p| p.eq_ignore_ascii_case(&old))
            .unwrap_or(false);
        if prefix_matches && norm.as_bytes().get(old_len) == Some(&b'/') {
            *item = format!("{new}{}", &norm[old_len..]);
            changed += 1;
        }
    }
    changed
}

/// 数据根比较键：去首尾空白、统一小写 + 正斜杠并去掉末尾斜杠
///（`D:\OldRoot\` 与 `d:/oldroot` 视为同一数据根）。
pub fn normalize_data_root(root: &str) -> String {
    let s = root.trim().replace('\\', "/");
    s.trim_end_matches('/').to_lowercase()
}

/// 备份清单记录的数据根与当前数据根是否不同（跨机/跨目录）。
/// 清单未记录数据根（空字符串，旧备份或无法读取）时视为相同，不做跨根处理。
pub fn is_cross_data_root(manifest_root: &str, current_root: &Path) -> bool {
    let old = normalize_data_root(manifest_root);
    if old.is_empty() {
        return false;
    }
    old != normalize_data_root(&current_root.to_string_lossy())
}

/// 从自定义配置锁定键列表中移除指定锁定键（大小写不敏感、统一反斜杠），返回移除数量。
pub fn remove_lock_keys(list: &mut Vec<String>, keys: &[String]) -> usize {
    let before = list.len();
    list.retain(|item| {
        let k = item.trim().replace('\\', "/").to_lowercase();
        !keys.iter().any(|x| x.eq_ignore_ascii_case(&k))
    });
    before - list.len()
}

/// 当前数据根下 MySQL / MariaDB `my.ini` 的锁定键。
fn db_ini_lock_keys(paths: &crate::state::Paths) -> [String; 2] {
    [
        crate::state::config_key(&paths.mysql_ini()),
        crate::state::config_key(&paths.mariadb_ini()),
    ]
}

/// 读取解包目录中 `manifest.json` 记录的数据根（缺失/非法返回空字符串）。
fn read_manifest_data_root(extract_dir: &Path) -> String {
    std::fs::read_to_string(extract_dir.join(MANIFEST_ENTRY))
        .ok()
        .and_then(|t| serde_json::from_str::<BackupManifest>(&t).ok())
        .map(|m| m.data_root)
        .unwrap_or_default()
}

/// 递归覆盖复制目录中的文件（不删除目标目录中多余文件）。
pub fn copy_tree_overlay(src: &Path, dst: &Path) -> Result<usize, AppError> {
    if !src.is_dir() {
        return Ok(0);
    }
    std::fs::create_dir_all(dst).map_err(|e| AppError::io(dst, e))?;
    let mut copied = 0usize;
    let mut items: Vec<_> = std::fs::read_dir(src)
        .map_err(|e| AppError::io(src, e))?
        .flatten()
        .collect();
    items.sort_by_key(|e| e.file_name());
    for item in items {
        let path = item.path();
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(item.file_name());
        if ft.is_dir() {
            copied += copy_tree_overlay(&path, &target)?;
        } else if ft.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
            }
            std::fs::copy(&path, &target).map_err(|e| AppError::io(&target, e))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// 解包目录中 `state/*.json` 的解析与净化结果（只读，不改动当前环境）。
#[derive(Default)]
pub struct ParsedArchiveState {
    pub settings: Option<Settings>,
    pub sites: Option<SiteStore>,
    pub custom_configs: Option<Vec<String>>,
    pub warnings: Vec<String>,
}

/// 解析并校验解包目录中的 `state/settings.json`、`state/sites.json`、`state/custom-configs.json`。
/// 文件不存在时按「备份未包含该项」跳过（保留当前环境对应数据）；任一文件非法返回带文件名的错误。
/// 不写盘、不改内存；恢复预检（[`validate_archive_state`]）与 [`apply_restored_state`] 共用同一套规则。
pub fn read_archive_state(
    state: &AppState,
    extract_dir: &Path,
) -> Result<ParsedArchiveState, AppError> {
    let settings_file = extract_dir.join(SETTINGS_ENTRY);
    let sites_file = extract_dir.join(SITES_ENTRY);
    let cc_file = extract_dir.join(CUSTOM_CONFIGS_ENTRY);
    let mut parsed = ParsedArchiveState::default();

    // settings.json：serde 解析 → 净化（保留本机 root 密码、命令行 PHP 回退）→ 校验
    if settings_file.is_file() {
        let text =
            std::fs::read_to_string(&settings_file).map_err(|e| AppError::io(&settings_file, e))?;
        let mut s: Settings = serde_json::from_str(&text)
            .map_err(|e| AppError::runtime(format!("备份中的设置（settings.json）无效：{e}")))?;
        let current_pwd = state.settings.read().db_root_password.clone();
        let ws = normalize_restored_settings(&mut s, &current_pwd, &|v| state.is_php_installed(v))
            .map_err(|e| {
                AppError::runtime(format!(
                    "备份中的设置（settings.json）无效：{}",
                    e.message()
                ))
            })?;
        parsed.warnings.extend(ws);
        parsed.settings = Some(s);
    }

    // sites.json：严格解析（不回落默认值）
    if sites_file.is_file() {
        let text =
            std::fs::read_to_string(&sites_file).map_err(|e| AppError::io(&sites_file, e))?;
        let store = parse_store(&text)
            .ok_or_else(|| AppError::runtime("备份中的站点配置（sites.json）无效，无法恢复"))?;
        parsed.sites = Some(store);
    }

    // custom-configs.json：解析 + 跨数据根锁定键重映射
    if cc_file.is_file() {
        let text = std::fs::read_to_string(&cc_file).map_err(|e| AppError::io(&cc_file, e))?;
        let mut list: Vec<String> = serde_json::from_str(&text).map_err(|e| {
            AppError::runtime(format!(
                "备份中的自定义配置清单（custom-configs.json）无效：{e}"
            ))
        })?;
        // 换数据目录/换机器时把锁定键的前缀重映射到当前数据根
        let old_root = std::fs::read_to_string(extract_dir.join(MANIFEST_ENTRY))
            .ok()
            .and_then(|t| serde_json::from_str::<BackupManifest>(&t).ok())
            .map(|m| m.data_root)
            .unwrap_or_default();
        if !old_root.is_empty() {
            let new_root = crate::state::config_key(&state.paths.root);
            let _ = remap_custom_configs(&mut list, &old_root, &new_root);
        }
        parsed.custom_configs = Some(list);
    }
    Ok(parsed)
}

/// 恢复预检：只解析与校验备份内的 state 文件（不写盘、不改当前环境）。
/// 应在安全备份与停服之前调用，避免「停服后才发现备份内容非法」。
pub fn validate_archive_state(state: &AppState, extract_dir: &Path) -> Result<(), AppError> {
    read_archive_state(state, extract_dir).map(|_| ())
}

/// 把解包目录中的 state/config 应用到当前环境（先全部解析校验通过，再写盘与更新内存）。
pub fn apply_restored_state(
    state: &AppState,
    extract_dir: &Path,
) -> Result<RestoredStateInfo, AppError> {
    // 1) 解析与校验（任一失败都不改动当前环境）
    let parsed = read_archive_state(state, extract_dir)?;
    let mut new_settings = parsed.settings;
    let new_sites = parsed.sites;
    let mut new_cc = parsed.custom_configs;
    let warnings = parsed.warnings;

    // 2) 写盘与更新内存
    let mut info = RestoredStateInfo {
        warnings,
        ..RestoredStateInfo::default()
    };

    // 跨数据根恢复：备份中的 my.ini 指向旧数据根的 datadir/路径，不能沿用；
    // 移除 MySQL/MariaDB my.ini 的锁定键，交给 rebuild_configs_after_restore 按当前数据根重新生成。
    // 同根恢复保持锁定，不覆盖用户手工修改。
    let archive_root = read_manifest_data_root(extract_dir);
    if is_cross_data_root(&archive_root, &state.paths.root) {
        let keys = db_ini_lock_keys(&state.paths);
        let removed = match new_cc.as_mut() {
            Some(list) => remove_lock_keys(list, &keys),
            None => {
                // 备份未包含 custom-configs.json：从当前锁定清单中移除并落盘
                let mut set = state.custom_configs.read().clone();
                let before = set.len();
                for k in &keys {
                    set.remove(k);
                }
                let removed = before - set.len();
                if removed > 0 {
                    let mut list: Vec<String> = set.iter().cloned().collect();
                    list.sort();
                    atomic_write_json(&state.paths.custom_configs_path(), &list)?;
                    *state.custom_configs.write() = set;
                }
                removed
            }
        };
        if removed > 0 {
            info.warnings.push(
                "跨数据根恢复：已按当前数据根重建 MySQL/MariaDB 配置（原自定义修改未保留）"
                    .to_string(),
            );
        }
    }

    if let Some(s) = new_settings.take() {
        atomic_write_json(&state.paths.settings_path(), &s)?;
        *state.settings.write() = s;
        info.settings_restored = true;
    }
    if let Some(store) = new_sites {
        store.save(&state.paths.sites_path())?;
        *state.sites.write() = store;
        info.sites_restored = true;
        crate::sites::ensure_builtin_sites(state)?;
    }
    info.sites_count = state.sites.read().list().len();
    let missing_roots: Vec<String> = state
        .sites
        .read()
        .list()
        .iter()
        .filter(|s| !s.root.is_dir())
        .map(|s| format!("{}（{}）", s.name, s.root.display()))
        .collect();
    if !missing_roots.is_empty() {
        let preview = missing_roots
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        let more = if missing_roots.len() > 3 {
            format!(" 等 {} 个", missing_roots.len())
        } else {
            String::new()
        };
        info.warnings.push(format!(
            "以下站点的根目录不存在：{preview}{more}（备份不包含站点源码，请确认目录或编辑站点）"
        ));
    }
    if let Some(list) = new_cc {
        let set: HashSet<String> = list.iter().cloned().collect();
        atomic_write_json(&state.paths.custom_configs_path(), &list)?;
        *state.custom_configs.write() = set;
        info.custom_configs_restored = true;
    }

    // 3) 覆盖 config/（含 config/ssl/ 根 CA 与站点证书）
    let src_config = extract_dir.join("config");
    info.ssl_restored = src_config.join("ssl").is_dir();
    if src_config.is_dir() {
        info.config_files_copied = copy_tree_overlay(&src_config, &state.paths.config)?;
    } else {
        info.warnings
            .push("备份不包含配置文件（config/），将按恢复后的设置重新生成。".to_string());
    }
    Ok(info)
}

/// 删除备份目录内的某个备份文件（拒绝目录外路径）。
pub fn delete_backup(state: &AppState, path: &Path) -> Result<(), AppError> {
    let dir = state.paths.backup_dir();
    std::fs::create_dir_all(&dir).map_err(|e| AppError::io(&dir, e))?;
    let canon_dir = dunce::canonicalize(&dir).map_err(|e| AppError::io(&dir, e))?;
    let canon = dunce::canonicalize(path).map_err(|e| AppError::io(path, e))?;
    if !canon.starts_with(&canon_dir) {
        return Err(AppError::runtime("只能删除备份目录内的备份文件"));
    }
    if !canon.is_file() {
        return Err(AppError::runtime(format!(
            "备份文件不存在：{}",
            path.display()
        )));
    }
    std::fs::remove_file(&canon).map_err(|e| AppError::io(&canon, e))
}

/// 等待数据库就绪（`SELECT 1` 成功），超时返回 false。
pub fn wait_ready(conn: &DbConn, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if ping(conn) {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, DataRootMode, Paths};
    use chrono::TimeZone;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "phpdevo-b3-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn make_state(tag: &str) -> (AppState, PathBuf) {
        let root = temp_root(tag);
        let paths = Paths::from_root(root.clone());
        let state = AppState::init(
            paths,
            DataRootMode::Portable,
            PathBuf::from("phpdevo.exe"),
            crate::EMBEDDED_MANIFEST,
        )
        .unwrap();
        (state, root)
    }

    #[test]
    fn backup_file_name_and_unique_path() {
        let now = chrono::Local
            .with_ymd_and_hms(2026, 12, 29, 13, 5, 9)
            .unwrap();
        assert_eq!(
            backup_file_name(KIND_MANUAL, now),
            "phpdevo-backup-20261229-130509.zip"
        );
        assert_eq!(
            backup_file_name(KIND_PRE_RESTORE, now),
            "pre-restore-20261229-130509.zip"
        );
        let dir = temp_root("unique");
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = unique_path(&dir, "pre-restore-20261229-130509.zip");
        assert_eq!(p1.file_name().unwrap(), "pre-restore-20261229-130509.zip");
        std::fs::write(&p1, b"x").unwrap();
        let p2 = unique_path(&dir, "pre-restore-20261229-130509.zip");
        assert_eq!(p2.file_name().unwrap(), "pre-restore-20261229-130509-2.zip");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn allowed_entry_prefixes_reject_traversal() {
        assert!(is_allowed_entry("manifest.json"));
        assert!(is_allowed_entry("state/settings.json"));
        assert!(is_allowed_entry("config/ssl/ca/ca.pem"));
        assert!(is_allowed_entry("databases/mysql/app.sql"));
        assert!(is_allowed_entry("hosts/phpdevo.hosts"));
        assert!(!is_allowed_entry("../evil.txt"));
        assert!(!is_allowed_entry("state/../x"));
        assert!(!is_allowed_entry("/abs/path"));
        assert!(!is_allowed_entry("C:/windows/x"));
        assert!(!is_allowed_entry("runtime/nginx/nginx.exe"));
        assert!(!is_allowed_entry("logs/phpdevo.log"));
    }

    #[test]
    fn database_filters_and_names() {
        let raw = "information_schema\nmysql\nperformance_schema\nsys\napp_db\nold-db.2\n#tmp\nbad name\napp_db\n";
        assert_eq!(parse_user_databases(raw), vec!["app_db", "old-db.2"]);
        assert!(valid_db_name("devo_2026"));
        assert!(valid_db_name("my-db.v2"));
        assert!(!valid_db_name(""));
        assert!(!valid_db_name("bad name"));
        assert!(!valid_db_name("x`; DROP DATABASE y"));
        assert!(!valid_db_name(&"a".repeat(65)));
        assert!(is_system_database("MySQL"));
        assert!(is_system_database("information_schema"));
        assert!(!is_system_database("app"));
    }

    #[test]
    fn dump_args_include_consistent_options() {
        let conn = DbConn {
            engine: DbEngine::Mysql,
            client: PathBuf::from("mysql.exe"),
            dump: PathBuf::from("mysqldump.exe"),
            port: 3306,
            password: "root".into(),
        };
        let args = dump_args(&conn, "app", true);
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(joined.contains(&"-h127.0.0.1".to_string()));
        assert!(joined.contains(&"-P3306".to_string()));
        assert!(joined.contains(&"-uroot".to_string()));
        // 密码不进命令行（经 MYSQL_PWD 环境变量传递）
        assert!(!joined.iter().any(|a| a.starts_with("-p")), "{joined:?}");
        assert!(!joined.iter().any(|a| a.contains("root") && a != "-uroot"));
        assert_eq!(
            client_env(&conn),
            vec![("MYSQL_PWD".to_string(), "root".to_string())]
        );
        assert!(joined.contains(&"--single-transaction".to_string()));
        assert!(joined.contains(&"--routines".to_string()));
        assert!(joined.contains(&"--triggers".to_string()));
        assert!(joined.contains(&"--events".to_string()));
        assert!(joined.contains(&"--set-gtid-purged=OFF".to_string()));
        assert!(joined.contains(&"--databases".to_string()));
        assert_eq!(joined.last().unwrap(), "app");
        let maria = DbConn {
            engine: DbEngine::MariaDb,
            password: String::new(),
            ..conn.clone()
        };
        let a2: Vec<String> = dump_args(&maria, "db2", false)
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!a2.iter().any(|a| a.starts_with("-p")));
        assert!(!a2.contains(&"--set-gtid-purged=OFF".to_string()));
        // 空密码不注入 MYSQL_PWD
        assert!(client_env(&maria).is_empty());
        // run_sql / 导入客户端参数同样不含口令
        let sql_args: Vec<String> = sql_client_args(&conn, "SELECT 1")
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            !sql_args.iter().any(|a| a.starts_with("-p")),
            "{sql_args:?}"
        );
        let stream_args: Vec<String> = stream_client_args(&conn)
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            !stream_args.iter().any(|a| a.starts_with("-p")),
            "{stream_args:?}"
        );
    }

    #[test]
    fn normalize_restored_settings_rules() {
        let mut s = Settings {
            db_root_password: "frombackup".into(),
            cli_php_version: "5.6".into(),
            ..Settings::default()
        };
        let warnings = normalize_restored_settings(&mut s, "localpwd", &|v| v == "8.3").unwrap();
        assert_eq!(s.db_root_password, "localpwd");
        assert_eq!(s.cli_php_version, "");
        assert!(warnings.iter().any(|w| w.contains("root 密码")));
        assert!(warnings.iter().any(|w| w.contains("命令行 PHP")));
        // 端口冲突仍被拒绝
        let mut bad = Settings {
            mysql_port: 3306,
            mariadb_port: 3306,
            ..Settings::default()
        };
        assert!(normalize_restored_settings(&mut bad, "root", &|_| true).is_err());
    }

    #[test]
    fn remap_custom_configs_across_data_roots() {
        let mut list = vec![
            "d:/oldroot/config/redis/redis.conf".to_string(),
            "D:\\OldRoot\\config\\php\\8.3\\php.ini".to_string(),
            "d:/oldroot2/config/x".to_string(),
        ];
        let n = remap_custom_configs(&mut list, r"D:\OldRoot", "D:/NewRoot");
        assert_eq!(n, 2);
        assert_eq!(list[0], "d:/newroot/config/redis/redis.conf");
        assert_eq!(list[1], "d:/newroot/config/php/8.3/php.ini");
        assert_eq!(list[2], "d:/oldroot2/config/x");
        // 相同根不修改
        let mut same = vec!["d:/root/config/a".to_string()];
        assert_eq!(remap_custom_configs(&mut same, "D:/Root", "d:/root"), 0);
    }

    #[test]
    fn archive_roundtrip_and_restore_state() {
        let (state, root) = make_state("roundtrip");

        // 写入一份自定义设置、额外站点与配置/证书
        {
            let mut s = state.settings.read().clone();
            s.engine_http_port = 8080;
            s.default_php = "8.3".into();
            atomic_write_json(&state.paths.settings_path(), &s).unwrap();
            *state.settings.write() = s;
        }
        {
            let mut site = state
                .sites
                .read()
                .list()
                .iter()
                .find(|x| x.id == "default")
                .cloned()
                .unwrap();
            site.id = "demo".into();
            site.name = "演示站点".into();
            site.hosts = vec!["demo.test".into()];
            site.group = "测试分组".into();
            state.sites.write().insert(site);
            state.sites.read().save(&state.paths.sites_path()).unwrap();
        }
        let demo_conf = state
            .paths
            .config
            .join("nginx")
            .join("conf.d")
            .join("sites")
            .join("demo.conf");
        std::fs::create_dir_all(demo_conf.parent().unwrap()).unwrap();
        std::fs::write(&demo_conf, "# demo vhost backup").unwrap();
        let ca_pem = state.paths.config.join("ssl").join("ca").join("ca.pem");
        std::fs::create_dir_all(ca_pem.parent().unwrap()).unwrap();
        std::fs::write(&ca_pem, "CA-CERT-DATA").unwrap();
        let custom_cfg = state.paths.config.join("redis").join("redis.conf");
        std::fs::create_dir_all(custom_cfg.parent().unwrap()).unwrap();
        std::fs::write(&custom_cfg, "custom redis conf").unwrap();
        atomic_write_json(
            &state.paths.custom_configs_path(),
            &vec!["x/redis.conf".to_string()],
        )
        .unwrap();
        state
            .custom_configs
            .write()
            .insert("x/redis.conf".to_string());

        // 备份
        let dir = state.paths.backup_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = unique_path(&dir, &backup_file_name(KIND_MANUAL, Local::now()));
        let mut events: Vec<String> = Vec::new();
        let manifest = create_archive(
            &state,
            &zip_path,
            ArchiveMeta {
                kind: KIND_MANUAL.into(),
                notes: vec!["note".into()],
            },
            &[],
            &BackupOptions::default(),
            &mut |p| events.push(p.phase),
        )
        .unwrap();
        assert!(zip_path.is_file());
        assert_eq!(manifest.format, BACKUP_FORMAT_VERSION);
        assert_eq!(
            manifest.included,
            vec!["sites", "config", "databases", "hosts"]
        );
        assert!(manifest.sites_count >= 2);
        assert!(manifest.site_ids.contains(&"demo".to_string()));
        assert!(manifest.ssl_included);
        assert!(manifest.databases.is_empty());
        assert!(!events.is_empty());
        let tmp_left = zip_path.with_extension("zip.tmp");
        assert!(!tmp_left.exists());

        // 列表 / 检查
        let list = list_backups(&state);
        assert_eq!(list.entries.len(), 1);
        assert!(list.entries[0].valid);
        assert_eq!(
            list.entries[0].file_name,
            zip_path.file_name().unwrap().to_string_lossy()
        );
        let inspect = inspect_backup(&zip_path).unwrap();
        assert!(inspect.has_settings);
        assert!(inspect.has_ssl);
        assert!(inspect
            .sites
            .iter()
            .any(|s| s.id == "demo" && s.name == "演示站点"));
        assert!(inspect.manifest.databases.is_empty());

        // 篡改当前环境：改设置、删站点、改配置、改自定义配置清单
        {
            let mut s = state.settings.read().clone();
            s.engine_http_port = 9999;
            atomic_write_json(&state.paths.settings_path(), &s).unwrap();
            *state.settings.write() = s;
        }
        {
            let mut store = state.sites.write();
            store.remove("demo");
            store.save(&state.paths.sites_path()).unwrap();
        }
        std::fs::write(&demo_conf, "# mutated").unwrap();
        std::fs::write(&custom_cfg, "mutated").unwrap();
        atomic_write_json(&state.paths.custom_configs_path(), &Vec::<String>::new()).unwrap();
        state.custom_configs.write().clear();

        // 解包并恢复
        let extract = state.paths.cache.join("restore-test");
        let n = extract_backup(&zip_path, &extract).unwrap();
        assert!(n >= 4);
        let info = apply_restored_state(&state, &extract).unwrap();
        assert!(info.settings_restored);
        assert!(info.sites_restored);
        assert!(info.custom_configs_restored);
        assert!(info.ssl_restored);
        assert!(info.config_files_copied >= 3);
        assert_eq!(state.settings.read().engine_http_port, 8080);
        assert!(state.sites.read().get("demo").is_some());
        assert_eq!(state.sites.read().get("demo").unwrap().group, "测试分组");
        assert_eq!(
            std::fs::read_to_string(&demo_conf).unwrap(),
            "# demo vhost backup"
        );
        assert_eq!(std::fs::read_to_string(&ca_pem).unwrap(), "CA-CERT-DATA");
        assert_eq!(
            std::fs::read_to_string(&custom_cfg).unwrap(),
            "custom redis conf"
        );
        assert!(state.custom_configs.read().contains("x/redis.conf"));

        // 删除备份：目录外拒绝，目录内允许
        let outside = root.join("outside.zip");
        std::fs::write(&outside, b"x").unwrap();
        assert!(delete_backup(&state, &outside).is_err());
        delete_backup(&state, &zip_path).unwrap();
        assert!(!zip_path.exists());

        let _ = std::fs::remove_dir_all(&extract);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_or_foreign_zip_is_rejected() {
        let dir = temp_root("badzip");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("not-a-backup.zip");
        std::fs::write(&p, b"this is not a zip").unwrap();
        let err = read_manifest(&p).unwrap_err();
        assert!(err.message().contains("损坏") || err.message().contains("备份"));
        assert!(inspect_backup(&p).is_err());
        assert!(extract_backup(&p, &dir.join("out")).is_err());
        // 缺少 manifest 的 zip
        let p2 = dir.join("no-manifest.zip");
        {
            let f = File::create(&p2).unwrap();
            let mut w = ZipWriter::new(f);
            w.start_file("state/sites.json", zip_options()).unwrap();
            w.write_all(b"{}").unwrap();
            w.finish().unwrap();
        }
        let err = read_manifest(&p2).unwrap_err();
        assert!(err.message().contains("manifest"));
        assert!(extract_backup(&p2, &dir.join("out2")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_format_is_rejected() {
        let dir = temp_root("newer");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("future.zip");
        {
            let f = File::create(&p).unwrap();
            let mut w = ZipWriter::new(f);
            w.start_file(MANIFEST_ENTRY, zip_options()).unwrap();
            let m = BackupManifest {
                format: BACKUP_FORMAT_VERSION + 1,
                app: "PHPDevo".into(),
                app_version: "9.9.9".into(),
                created_at: "2030-01-01 00:00:00".into(),
                kind: "manual".into(),
                data_root: String::new(),
                engine: "nginx".into(),
                sites_count: 0,
                site_ids: vec![],
                ssl_included: false,
                databases: vec![],
                notes: vec![],
                included: vec![],
            };
            w.write_all(&serde_json::to_vec(&m).unwrap()).unwrap();
            w.finish().unwrap();
        }
        let err = read_manifest(&p).unwrap_err();
        assert!(err.message().contains("不受当前版本支持"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_options_defaults_and_partial_archive() {
        // 缺省字段默认包含（兼容旧调用方）
        let o: BackupOptions = serde_json::from_str("{}").unwrap();
        assert!(o.sites && o.config && o.databases && o.hosts);
        let none: BackupOptions = serde_json::from_str(
            r#"{"sites":false,"config":false,"databases":false,"hosts":false}"#,
        )
        .unwrap();
        assert!(!none.any());
        assert!(none.validate().is_err());
        assert_eq!(
            BackupOptions {
                sites: true,
                config: false,
                databases: true,
                hosts: false,
            }
            .included_keys(),
            vec!["sites", "databases"]
        );

        let (state, root) = make_state("partial");
        // 写一份配置与标记文件，验证未勾选 config 时不进入归档
        let cfg_file = state.paths.config.join("nginx").join("nginx.conf");
        std::fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        std::fs::write(&cfg_file, "# cfg").unwrap();

        let dir = state.paths.backup_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = unique_path(&dir, &backup_file_name(KIND_MANUAL, Local::now()));
        let opts = BackupOptions {
            sites: false,
            config: true,
            databases: false,
            hosts: false,
        };
        let manifest = create_archive(
            &state,
            &zip_path,
            ArchiveMeta {
                kind: KIND_MANUAL.into(),
                notes: vec![],
            },
            &[],
            &opts,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(manifest.included, vec!["config"]);
        assert_eq!(manifest.sites_count, 0);
        assert!(!manifest.ssl_included);
        assert!(manifest.databases.is_empty());
        let file = File::open(&zip_path).unwrap();
        let zip = ZipArchive::new(file).unwrap();
        let names: Vec<String> = zip.file_names().map(|s| s.to_string()).collect();
        assert!(names.iter().any(|n| n == MANIFEST_ENTRY));
        assert!(names.iter().any(|n| n == "config/nginx/nginx.conf"));
        assert!(!names.iter().any(|n| n == SETTINGS_ENTRY));
        assert!(!names.iter().any(|n| n == SITES_ENTRY));
        assert!(!names.iter().any(|n| n.starts_with(DB_PREFIX)));
        assert!(!names.iter().any(|n| n == HOSTS_ENTRY));
        drop(zip);
        // inspect：站点/设置缺失给出告警，但配置存在
        let insp = inspect_backup(&zip_path).unwrap();
        assert!(!insp.has_settings);
        assert!(insp.sites.is_empty());
        assert!(insp.warnings.iter().any(|w| w.contains("sites.json")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_skips_disallowed_entries_and_rejects_traversal() {
        let dir = temp_root("extract");
        std::fs::create_dir_all(&dir).unwrap();
        // 含允许条目 + 非白名单条目（runtime/）的 zip
        let p = dir.join("mixed.zip");
        {
            let f = File::create(&p).unwrap();
            let mut w = ZipWriter::new(f);
            let m = BackupManifest {
                format: BACKUP_FORMAT_VERSION,
                app: "PHPDevo".into(),
                app_version: "0.1.43".into(),
                created_at: "2026-12-29 12:00:00".into(),
                kind: "manual".into(),
                data_root: String::new(),
                engine: "nginx".into(),
                sites_count: 0,
                site_ids: vec![],
                ssl_included: false,
                databases: vec![],
                notes: vec![],
                included: vec![],
            };
            for (name, data) in [
                (MANIFEST_ENTRY, serde_json::to_vec(&m).unwrap()),
                (SITES_ENTRY, b"{\"sites\":[]}".to_vec()),
                ("runtime/evil.exe", b"MZ".to_vec()),
            ] {
                w.start_file(name, zip_options()).unwrap();
                w.write_all(&data).unwrap();
            }
            w.finish().unwrap();
        }
        let out = dir.join("out");
        extract_backup(&p, &out).unwrap();
        assert!(out.join(MANIFEST_ENTRY).is_file());
        assert!(out.join(SITES_ENTRY).is_file());
        assert!(!out.join("runtime").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn manifest_with(dbs: Vec<BackupDbEntry>) -> BackupManifest {
        BackupManifest {
            format: BACKUP_FORMAT_VERSION,
            app: "PHPDevo".into(),
            app_version: "0.1.43".into(),
            created_at: "2026-12-29 12:00:00".into(),
            kind: "manual".into(),
            data_root: String::new(),
            engine: "nginx".into(),
            sites_count: 0,
            site_ids: vec![],
            ssl_included: false,
            databases: dbs,
            notes: vec![],
            included: vec![],
        }
    }

    fn write_zip(path: &Path, manifest: &BackupManifest, extra: &[(&str, &[u8])]) {
        let f = File::create(path).unwrap();
        let mut w = ZipWriter::new(f);
        w.start_file(MANIFEST_ENTRY, zip_options()).unwrap();
        w.write_all(&serde_json::to_vec(manifest).unwrap()).unwrap();
        for (name, data) in extra {
            w.start_file(*name, zip_options()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn extract_budget_and_manifest_size_limits() {
        // 单条目上限
        let e = check_extract_budget("databases/mysql/big.sql", MAX_EXTRACT_ENTRY_BYTES + 1, 0)
            .unwrap_err();
        assert!(e.message().contains("解压后过大"), "{}", e.message());
        // 恰好等于单条目上限可接受
        assert_eq!(
            check_extract_budget("databases/mysql/ok.sql", MAX_EXTRACT_ENTRY_BYTES, 0).unwrap(),
            MAX_EXTRACT_ENTRY_BYTES
        );
        // 总量上限：累计恰好到上限可接受，再多 1 字节即拒绝
        assert_eq!(
            check_extract_budget("config/a", 100, MAX_EXTRACT_TOTAL_BYTES - 100).unwrap(),
            MAX_EXTRACT_TOTAL_BYTES
        );
        let e = check_extract_budget("config/b", 101, MAX_EXTRACT_TOTAL_BYTES - 100).unwrap_err();
        assert!(e.message().contains("总大小超过上限"), "{}", e.message());

        // 超大 manifest.json（> 8 MiB）被拒绝
        let dir = temp_root("bigmanifest");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("big.zip");
        let m = manifest_with(vec![]);
        {
            let f = File::create(&p).unwrap();
            let mut w = ZipWriter::new(f);
            w.start_file(MANIFEST_ENTRY, zip_options()).unwrap();
            // 合法 JSON 前缀 + 尾部空白，总大小超过上限
            let mut data = serde_json::to_vec(&m).unwrap();
            data.resize(MAX_MANIFEST_BYTES as usize + 16, b' ');
            w.write_all(&data).unwrap();
            w.finish().unwrap();
        }
        let e = read_manifest(&p).unwrap_err();
        assert!(e.message().contains("清单文件过大"), "{}", e.message());
        // 正常大小的清单照常读取
        let ok_path = dir.join("ok.zip");
        write_zip(&ok_path, &m, &[]);
        assert_eq!(
            read_manifest(&ok_path).unwrap().format,
            BACKUP_FORMAT_VERSION
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_and_preflight_reject_bad_database_entries() {
        let dir = temp_root("dbcheck");
        std::fs::create_dir_all(&dir).unwrap();
        let m = manifest_with(vec![BackupDbEntry {
            engine: "mysql".into(),
            name: "app".into(),
            bytes: 100,
        }]);

        // (a) 清单列出的库缺少导出文件 → inspect 告警
        let p_missing = dir.join("missing.zip");
        write_zip(&p_missing, &m, &[]);
        let insp = inspect_backup(&p_missing).unwrap();
        assert!(
            insp.warnings.iter().any(|w| w.contains("缺少导出文件")),
            "{:?}",
            insp.warnings
        );

        // (b) 导出文件与清单记录字节数不一致（截断）→ inspect 告警
        let p_trunc = dir.join("truncated.zip");
        write_zip(
            &p_trunc,
            &m,
            &[("databases/mysql/app.sql", b"CREATE DATABASE app;")],
        );
        let insp = inspect_backup(&p_trunc).unwrap();
        assert!(
            insp.warnings.iter().any(|w| w.contains("不一致")),
            "{:?}",
            insp.warnings
        );

        // (c) 解包目录校验：缺失 / 为空 / 字节数不符均拒绝；一致则通过
        let extract = dir.join("extract");
        std::fs::create_dir_all(extract.join("databases").join("mysql")).unwrap();
        let sql = extract.join("databases").join("mysql").join("app.sql");
        let e = validate_restore_dumps(&m, &extract).unwrap_err();
        assert!(
            e.message().contains("缺少数据库 app 的导出文件"),
            "{}",
            e.message()
        );
        std::fs::write(&sql, b"").unwrap();
        let e = validate_restore_dumps(&m, &extract).unwrap_err();
        assert!(e.message().contains("导出文件为空"), "{}", e.message());
        std::fs::write(&sql, b"CREATE DATABASE app;").unwrap();
        let e = validate_restore_dumps(&m, &extract).unwrap_err();
        let msg = e.message();
        assert!(
            msg.contains("大小与清单记录不一致") && msg.contains("清单 100 字节"),
            "{msg}"
        );
        std::fs::write(&sql, vec![b'x'; 100]).unwrap();
        validate_restore_dumps(&m, &extract).unwrap();

        // (d) 恢复预检：系统库名被拒绝，并在 inspect 中给出告警
        let sys = manifest_with(vec![BackupDbEntry {
            engine: "mysql".into(),
            name: "mysql".into(),
            bytes: 1,
        }]);
        let e = validate_restore_databases(&sys, &|_| true).unwrap_err();
        assert!(
            e.message().contains("系统数据库名 mysql") && e.message().contains("已拒绝恢复"),
            "{}",
            e.message()
        );
        let p_sys = dir.join("sys.zip");
        write_zip(&p_sys, &sys, &[]);
        let insp_sys = inspect_backup(&p_sys).unwrap();
        assert!(
            insp_sys.warnings.iter().any(|w| w.contains("系统数据库名")),
            "{:?}",
            insp_sys.warnings
        );

        // 非法库名 / 未安装运行时 / 未知引擎
        let bad = manifest_with(vec![BackupDbEntry {
            engine: "mysql".into(),
            name: "bad name".into(),
            bytes: 1,
        }]);
        let e = validate_restore_databases(&bad, &|_| true).unwrap_err();
        assert!(e.message().contains("数据库名非法"), "{}", e.message());
        let p_bad = dir.join("badname.zip");
        write_zip(&p_bad, &bad, &[]);
        assert!(inspect_backup(&p_bad)
            .unwrap()
            .warnings
            .iter()
            .any(|w| w.contains("数据库名非法")));
        let e = validate_restore_databases(&m, &|_| false).unwrap_err();
        assert!(e.message().contains("本机未安装 MySQL"), "{}", e.message());
        let unk = manifest_with(vec![BackupDbEntry {
            engine: "oracle".into(),
            name: "app".into(),
            bytes: 1,
        }]);
        let e = validate_restore_databases(&unk, &|_| true).unwrap_err();
        assert!(e.message().contains("未知数据库类型"), "{}", e.message());
        // 正常条目通过
        validate_restore_databases(&m, &|_| true).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_state_preflight_rejects_invalid_files_and_allows_missing() {
        let (state, root) = make_state("statecheck");
        let extract = root.join("extract");
        std::fs::create_dir_all(extract.join("state")).unwrap();

        // 三个文件都不存在：按现行语义跳过（保留当前环境），预检通过
        validate_archive_state(&state, &extract).unwrap();
        let parsed = read_archive_state(&state, &extract).unwrap();
        assert!(
            parsed.settings.is_none() && parsed.sites.is_none() && parsed.custom_configs.is_none()
        );

        // sites.json 非法 → 预检在写盘/停服前即报错，并指明文件
        std::fs::write(extract.join("state").join("sites.json"), "{not json").unwrap();
        let e = validate_archive_state(&state, &extract).unwrap_err();
        assert!(e.message().contains("sites.json"), "{}", e.message());
        std::fs::remove_file(extract.join("state").join("sites.json")).unwrap();

        // settings.json 非法 JSON
        std::fs::write(
            extract.join("state").join("settings.json"),
            "{\"default_php\":",
        )
        .unwrap();
        let e = validate_archive_state(&state, &extract).unwrap_err();
        assert!(e.message().contains("settings.json"), "{}", e.message());

        // settings.json 可解析但校验不过（MySQL/MariaDB 同端口）
        let bad = Settings {
            mysql_port: 3306,
            mariadb_port: 3306,
            ..Settings::default()
        };
        std::fs::write(
            extract.join("state").join("settings.json"),
            serde_json::to_vec(&bad).unwrap(),
        )
        .unwrap();
        let e = validate_archive_state(&state, &extract).unwrap_err();
        let msg = e.message();
        assert!(
            msg.contains("settings.json") && msg.contains("端口冲突"),
            "{msg}"
        );

        // 合法 settings（密码不同会被净化为本机密码、未安装的命令行 PHP 回退，不算非法）
        let good = Settings {
            db_root_password: "frombackup".into(),
            cli_php_version: "5.6".into(),
            ..Settings::default()
        };
        std::fs::write(
            extract.join("state").join("settings.json"),
            serde_json::to_vec(&good).unwrap(),
        )
        .unwrap();
        // custom-configs.json 非法
        std::fs::write(extract.join("state").join("custom-configs.json"), "[1,2").unwrap();
        let e = validate_archive_state(&state, &extract).unwrap_err();
        assert!(
            e.message().contains("custom-configs.json"),
            "{}",
            e.message()
        );
        std::fs::remove_file(extract.join("state").join("custom-configs.json")).unwrap();

        // 仅剩合法 settings：预检通过，净化结果只出现在解析结果中，不改动当前环境
        let before_pwd = state.settings.read().db_root_password.clone();
        let before_port = state.settings.read().mysql_port;
        validate_archive_state(&state, &extract).unwrap();
        let parsed = read_archive_state(&state, &extract).unwrap();
        let s = parsed.settings.unwrap();
        assert_eq!(s.db_root_password, before_pwd);
        assert_eq!(s.cli_php_version, "");
        assert!(parsed.warnings.iter().any(|w| w.contains("root 密码")));
        assert!(parsed.warnings.iter().any(|w| w.contains("命令行 PHP")));
        assert_eq!(state.settings.read().mysql_port, before_port);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn list_backups_creates_dir_and_ssl_included_follows_actual_entries() {
        let (state, root) = make_state("listcreate");
        let dir = state.paths.backup_dir();
        assert!(!dir.exists());
        let list = list_backups(&state);
        assert!(list.entries.is_empty());
        assert!(dir.is_dir(), "list_backups 应自动创建 backups 目录");

        // config/ssl 为空目录：不产生 config/ssl/ 条目 → ssl_included 与 has_ssl 均为 false
        std::fs::create_dir_all(state.paths.config.join("ssl")).unwrap();
        std::fs::create_dir_all(state.paths.config.join("nginx")).unwrap();
        std::fs::write(state.paths.config.join("nginx").join("nginx.conf"), "# cfg").unwrap();
        let zip_path = unique_path(&dir, &backup_file_name(KIND_MANUAL, Local::now()));
        let manifest = create_archive(
            &state,
            &zip_path,
            ArchiveMeta {
                kind: KIND_MANUAL.into(),
                notes: vec![],
            },
            &[],
            &BackupOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        assert!(!manifest.ssl_included);
        let insp = inspect_backup(&zip_path).unwrap();
        assert!(!insp.has_ssl);
        assert_eq!(insp.manifest.ssl_included, insp.has_ssl);

        // 放入一张证书后再备份：两侧都为 true
        let cert = state.paths.config.join("ssl").join("ca").join("ca.pem");
        std::fs::create_dir_all(cert.parent().unwrap()).unwrap();
        std::fs::write(&cert, "CA").unwrap();
        let zip2 = unique_path(&dir, &backup_file_name(KIND_MANUAL, Local::now()));
        let manifest2 = create_archive(
            &state,
            &zip2,
            ArchiveMeta {
                kind: KIND_MANUAL.into(),
                notes: vec![],
            },
            &[],
            &BackupOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        assert!(manifest2.ssl_included);
        assert!(inspect_backup(&zip2).unwrap().has_ssl);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wait_child_with_timeout_kills_on_timeout_and_returns_status_for_normal_exit() {
        use std::process::{Child, Command, Stdio};
        #[cfg(windows)]
        fn sleeper(secs: u32) -> Child {
            Command::new("ping")
                .args(["-n", &(secs + 1).to_string(), "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn ping")
        }
        #[cfg(not(windows))]
        fn sleeper(secs: u32) -> Child {
            Command::new("sleep")
                .arg(secs.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sleep")
        }

        // 长睡进程：超过超时阈值后被 kill + wait 回收，返回 Ok(None)
        let mut slow = sleeper(20);
        let started = Instant::now();
        let res = wait_child_with_timeout(
            &mut slow,
            Duration::from_millis(250),
            Duration::from_millis(20),
        )
        .unwrap();
        assert!(res.is_none(), "超时应返回 None（已被终止）");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "应按超时阈值附近返回，而不是等子进程自然结束"
        );
        // 已被 kill 并回收：再次 try_wait 不应报错（进程已退出）
        match slow.try_wait() {
            Ok(_) => {}
            Err(e) => panic!("超时回收后的子进程状态异常：{e}"),
        }

        // 正常退出：返回真实退出状态
        let mut quick = sleeper(0);
        let status = wait_child_with_timeout(
            &mut quick,
            Duration::from_secs(15),
            Duration::from_millis(20),
        )
        .unwrap()
        .expect("正常退出应返回状态");
        assert!(status.success(), "短进程应正常退出成功");
    }

    #[test]
    fn import_err_guard_drops_file_and_cleanup_removes_stale_only() {
        let dir = temp_root("importerr");
        std::fs::create_dir_all(&dir).unwrap();

        // 守卫 Drop 删除临时 err 文件（含中途提前返回/报错路径）
        let guard_path = dir.join("phpdevo-import-guard.err");
        {
            let mut g = ImportErrGuard::create(guard_path.clone()).unwrap();
            assert!(guard_path.is_file());
            let _f = g.take_file().expect("文件句柄应可取走");
            assert!(guard_path.is_file());
        }
        assert!(
            !guard_path.exists(),
            "守卫 Drop 应删除 phpdevo-import-*.err"
        );

        // 过期清理：删除 >24h 的旧残留，保留新文件与无关文件
        let old = dir.join("phpdevo-import-old.err");
        let fresh = dir.join("phpdevo-import-fresh.err");
        let other = dir.join("other.err");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&fresh, b"fresh").unwrap();
        std::fs::write(&other, b"other").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        let f = File::options().write(true).open(&old).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        drop(f);
        let removed = cleanup_stale_import_errs(&dir, IMPORT_ERR_MAX_AGE);
        assert_eq!(removed, 1, "只应清理 1 个过期 err 残留");
        assert!(!old.exists(), "超过 24 小时的残留应被删除");
        assert!(fresh.exists(), "新近 err 文件应保留");
        assert!(other.exists(), "非 phpdevo-import-* 文件不应被删除");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_restored_settings_migrates_legacy_backup_flags() {
        // 模拟旧版备份的 settings.json：缺少两个 *_migrated 标志，且沿用旧默认值（全关 / hosts 关闭）
        let mut v = serde_json::to_value(Settings::default()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("auto_start_migrated");
        obj.remove("hosts_auto_sync_migrated");
        obj.insert("hosts_auto_sync".into(), serde_json::Value::Bool(false));
        obj.insert(
            "auto_start".into(),
            serde_json::json!({"mysql": false, "mariadb": false, "redis": false, "cli_projects": false}),
        );
        let mut s: Settings = serde_json::from_value(v).unwrap();
        assert!(!s.auto_start_migrated);
        assert!(!s.hosts_auto_sync_migrated);
        assert!(!s.hosts_auto_sync);

        let pwd = s.db_root_password.clone();
        normalize_restored_settings(&mut s, &pwd, &|_| true).unwrap();
        assert!(
            s.auto_start_migrated,
            "旧备份缺少 auto_start_migrated 应补齐"
        );
        assert!(
            s.hosts_auto_sync_migrated,
            "旧备份缺少 hosts_auto_sync_migrated 应补齐"
        );
        assert!(s.hosts_auto_sync, "旧备份 hosts_auto_sync 应迁移为 true");
        assert!(
            s.auto_start.any_enabled(),
            "旧备份 auto_start 全关应迁移为全部自启"
        );

        // 已迁移过的备份：用户手动关闭 hosts 自动同步的选择应保留
        let mut v2 = serde_json::to_value(Settings::default()).unwrap();
        v2.as_object_mut()
            .unwrap()
            .insert("hosts_auto_sync".into(), serde_json::Value::Bool(false));
        let mut s2: Settings = serde_json::from_value(v2).unwrap();
        let pwd2 = s2.db_root_password.clone();
        normalize_restored_settings(&mut s2, &pwd2, &|_| true).unwrap();
        assert!(
            !s2.hosts_auto_sync,
            "已迁移设置中的 hosts_auto_sync=false 不应被覆盖"
        );
        assert!(s2.hosts_auto_sync_migrated);
    }

    #[test]
    fn cross_root_restore_unlocks_and_rebuilds_db_ini() {
        let (state, root) = make_state("crossroot");
        let mysql_ini = state.paths.mysql_ini();
        let maria_ini = state.paths.mariadb_ini();
        let mysql_key = crate::state::config_key(&mysql_ini);
        let maria_key = crate::state::config_key(&maria_ini);
        atomic_write_json(
            &state.paths.custom_configs_path(),
            &vec![mysql_key.clone(), maria_key.clone()],
        )
        .unwrap();
        {
            let mut set = state.custom_configs.write();
            set.insert(mysql_key.clone());
            set.insert(maria_key.clone());
        }

        // 来自另一数据根的备份：锁定旧根下的 my.ini 与一个其它自定义配置
        let old_root = r"D:\OldMachine\PHPDevo";
        let extract = root.join("extract-cross");
        std::fs::create_dir_all(extract.join("state")).unwrap();
        std::fs::create_dir_all(extract.join("config").join("mysql")).unwrap();
        let mut m = manifest_with(vec![]);
        m.data_root = old_root.to_string();
        std::fs::write(
            extract.join(MANIFEST_ENTRY),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
        std::fs::write(
            extract.join("state").join("settings.json"),
            serde_json::to_vec(&Settings::default()).unwrap(),
        )
        .unwrap();
        let old = Path::new(old_root);
        let old_keys = vec![
            crate::state::config_key(&old.join("config").join("mysql").join("my.ini")),
            crate::state::config_key(&old.join("config").join("mariadb").join("my.ini")),
            crate::state::config_key(&old.join("config").join("redis").join("redis.conf")),
        ];
        atomic_write_json(&extract.join(CUSTOM_CONFIGS_ENTRY), &old_keys).unwrap();
        std::fs::write(
            extract.join("config").join("mysql").join("my.ini"),
            "# stale old root my.ini",
        )
        .unwrap();

        let info = apply_restored_state(&state, &extract).unwrap();
        let locks = state.custom_configs.read().clone();
        assert!(
            !locks.contains(&mysql_key),
            "跨数据根恢复应移除 MySQL my.ini 锁定键"
        );
        assert!(
            !locks.contains(&maria_key),
            "跨数据根恢复应移除 MariaDB my.ini 锁定键"
        );
        let redis_key =
            crate::state::config_key(&state.paths.config.join("redis").join("redis.conf"));
        assert!(
            locks.contains(&redis_key),
            "其它自定义配置锁定应保留并重映射到当前数据根：{locks:?}"
        );
        assert!(
            info.warnings.iter().any(|w| w
                == "跨数据根恢复：已按当前数据根重建 MySQL/MariaDB 配置（原自定义修改未保留）"),
            "{:?}",
            info.warnings
        );
        let cc_text = std::fs::read_to_string(state.paths.custom_configs_path()).unwrap();
        assert!(!cc_text.to_lowercase().contains("oldmachine"), "{cc_text}");

        // 备份 config/ 中的旧 my.ini 已覆盖到当前目录；锁被移除后重建会按当前数据根重写
        assert_eq!(
            std::fs::read_to_string(&mysql_ini).unwrap(),
            "# stale old root my.ini"
        );
        crate::services::mysql::write_ini_only(&state, DbEngine::Mysql).unwrap();
        let rendered = std::fs::read_to_string(&mysql_ini).unwrap();
        assert_ne!(rendered, "# stale old root my.ini", "锁移除后应重写 my.ini");
        let data_dir = state.paths.data.to_string_lossy().replace('\\', "/");
        assert!(
            rendered.contains(&data_dir),
            "重写的 my.ini 应按当前数据根生成（应含 {data_dir}）：{rendered}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn same_root_restore_keeps_db_ini_lock() {
        let (state, root) = make_state("sameroot");
        let mysql_ini = state.paths.mysql_ini();
        let mysql_key = crate::state::config_key(&mysql_ini);
        atomic_write_json(&state.paths.custom_configs_path(), &vec![mysql_key.clone()]).unwrap();
        state.custom_configs.write().insert(mysql_key.clone());

        // manifest 记录同一数据根（仅末尾斜杠不同也应视为同根）
        let same_root = format!("{}\\", root.to_string_lossy().replace('/', "\\"));
        let extract = root.join("extract-same");
        std::fs::create_dir_all(extract.join("state")).unwrap();
        std::fs::create_dir_all(extract.join("config").join("mysql")).unwrap();
        let mut m = manifest_with(vec![]);
        m.data_root = same_root;
        std::fs::write(
            extract.join(MANIFEST_ENTRY),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
        std::fs::write(
            extract.join("state").join("settings.json"),
            serde_json::to_vec(&Settings::default()).unwrap(),
        )
        .unwrap();
        atomic_write_json(
            &extract.join(CUSTOM_CONFIGS_ENTRY),
            &vec![mysql_key.clone()],
        )
        .unwrap();
        std::fs::write(
            extract.join("config").join("mysql").join("my.ini"),
            "# custom same root my.ini",
        )
        .unwrap();

        let info = apply_restored_state(&state, &extract).unwrap();
        assert!(
            state.custom_configs.read().contains(&mysql_key),
            "同数据根恢复应保留 my.ini 锁定键"
        );
        assert!(
            !info.warnings.iter().any(|w| w.contains("跨数据根")),
            "{:?}",
            info.warnings
        );
        // 锁仍生效：重建 my.ini 不覆盖用户自定义
        crate::services::mysql::write_ini_only(&state, DbEngine::Mysql).unwrap();
        assert_eq!(
            std::fs::read_to_string(&mysql_ini).unwrap(),
            "# custom same root my.ini"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
