//! 预检：规范化请求 + 无副作用校验（预检与执行共用同一份 `NormalizedPlan`）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::constants::{DEFAULT_SITE_ID, PHPMYADMIN_SITE_ID, PHP_VERSIONS};
use crate::ops::{self, OpKind};
use crate::sites::{AddressMode, Site};
use crate::state::AppState;

use super::catalog::{framework_by_id, normalize_mirror, FrameworkDef, FrameworkKind, MIRROR_AUTO};

pub const MAX_NAME_CHARS: usize = 40;
/// 目标路径上限：需为暂存前缀（`.phpdevo-staging-<task_id>\` ≈ +20 字符）与依赖深路径
/// （如 Laravel `vendor/…` 可达 100+ 字符）留出余量，避免撞 Windows 260 字符路径上限。
pub const MAX_TARGET_PATH: usize = 120;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScaffoldRequest {
    pub framework: String,
    pub name: String,
    #[serde(default)]
    pub site_id: Option<String>,
    #[serde(default)]
    pub parent_dir: Option<String>,
    #[serde(default)]
    pub address_mode: Option<AddressMode>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    pub php_version: String,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub create_database: bool,
    #[serde(default)]
    pub db_engine: Option<String>,
    #[serde(default)]
    pub db_name: Option<String>,
    #[serde(default)]
    pub mirror: Option<String>,
}

/// 规范化后的创建计划（预检返回，执行时原样使用）。
#[derive(Clone, Debug, Serialize)]
pub struct NormalizedPlan {
    pub framework: String,
    pub site_id: String,
    pub name: String,
    pub root: String,
    pub parent_dir: String,
    /// 站点根目录（Web 为 `root/public` 或 `root`；CLI 为项目根）
    pub site_root: String,
    pub address_mode: AddressMode,
    pub host: Option<String>,
    pub listen_port: Option<u16>,
    pub php_version: String,
    pub group: String,
    pub create_database: bool,
    pub db_engine: Option<String>,
    pub db_name: Option<String>,
    pub mirror: String,
    pub rewrite_preset: String,
    pub root_subdir: String,
    pub default_port: Option<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FixAction {
    InstallRuntime { id: String, version: Option<String> },
    EnableExtension { version: String, ext: String },
    StartDatabase { engine: String },
    OpenRuntimes,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckItem {
    pub id: String,
    pub label: String,
    pub ok: bool,
    /// blocking | warning | info
    pub level: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScaffoldIssue {
    /// 表单字段：framework / name / site_id / parent_dir / php_version / extensions / composer /
    /// engine / host / listen_port / database / mirror / task / disk
    pub field: String,
    /// error | warning
    pub level: String,
    pub code: String,
    pub message: String,
    pub fix: Option<FixAction>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScaffoldPreflight {
    pub ok: bool,
    pub normalized: NormalizedPlan,
    pub checks: Vec<CheckItem>,
    pub issues: Vec<ScaffoldIssue>,
}

struct Builder {
    issues: Vec<ScaffoldIssue>,
    checks: Vec<CheckItem>,
}

impl Builder {
    fn new() -> Self {
        Self {
            issues: Vec::new(),
            checks: Vec::new(),
        }
    }
    fn error(
        &mut self,
        field: &str,
        code: &str,
        message: impl Into<String>,
        fix: Option<FixAction>,
    ) {
        self.issues.push(ScaffoldIssue {
            field: field.to_string(),
            level: "error".to_string(),
            code: code.to_string(),
            message: message.into(),
            fix,
        });
    }
    fn warn(
        &mut self,
        field: &str,
        code: &str,
        message: impl Into<String>,
        fix: Option<FixAction>,
    ) {
        self.issues.push(ScaffoldIssue {
            field: field.to_string(),
            level: "warning".to_string(),
            code: code.to_string(),
            message: message.into(),
            fix,
        });
    }
    fn check(&mut self, id: &str, label: &str, ok: bool, fail_message: &str) {
        self.checks.push(CheckItem {
            id: id.to_string(),
            label: label.to_string(),
            ok,
            level: if ok { "info" } else { "blocking" }.to_string(),
            message: if ok {
                String::new()
            } else {
                fail_message.to_string()
            },
        });
    }
    fn ok(&self) -> bool {
        !self.issues.iter().any(|i| i.level == "error")
    }
}

fn norm_lower(p: &Path) -> String {
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn is_ascii_no_space(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

fn is_unc_or_device(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with(r"\\") || t.starts_with("//")
}

/// 拒绝 `.` / `..`、空分量（重复分隔符）、以点或空格结尾的分量（Windows 会静默裁剪）——
/// 这些都会被操作系统解析成与字符串表面不同的真实路径，从而绕过保留目录检查。
fn has_bad_path_components(raw: &str) -> bool {
    let mut s = raw.trim().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if s.len() >= 2 && s.as_bytes()[1] == b':' {
        s = s[2..].trim_start_matches('\\').to_string();
    } else {
        s = s.trim_start_matches('\\').to_string();
    }
    if s.is_empty() {
        return true;
    }
    s.split('\\')
        .any(|c| c.is_empty() || c == "." || c == ".." || c.ends_with('.') || c.ends_with(' '))
}

/// 对路径做真实解析：从最深的已存在祖先 canonicalize（解析 8.3 短名 / 符号链接 / 联接点 / `..`），
/// 再拼回尚未创建的分量。失败时返回错误（由调用方转为预检 issue）。
fn canonicalize_with_missing(path: &Path) -> Result<PathBuf, String> {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if cur.exists() {
            let mut base = dunce::canonicalize(&cur).map_err(|e| format!("路径无法解析：{e}"))?;
            for m in missing.iter().rev() {
                base.push(m);
            }
            return Ok(base);
        }
        match cur.file_name() {
            Some(n) => {
                missing.push(n.to_os_string());
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p.to_path_buf(),
                    _ => return Err("存放目录没有有效的父目录".to_string()),
                }
            }
            None => return Err("存放目录没有有效的父目录".to_string()),
        }
    }
}

fn is_reserved_device_name(slug: &str) -> bool {
    let s = slug.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    matches!(s.as_str(), "con" | "prn" | "aux" | "nul")
        || (s.len() == 4
            && (s.starts_with("com") || s.starts_with("lpt"))
            && s.as_bytes()[3].is_ascii_digit()
            && s.as_bytes()[3] != b'0')
}

fn path_is_under(target_norm: &str, base: &Path) -> bool {
    let b = norm_lower(base);
    target_norm == b || target_norm.starts_with(&format!("{b}\\"))
}

fn reserved_bases(state: &AppState) -> Vec<PathBuf> {
    let p = &state.paths;
    vec![
        p.runtime.clone(),
        p.servers.clone(),
        p.config.clone(),
        p.state.clone(),
        p.logs.clone(),
        p.cache.clone(),
        p.backup_dir(),
        p.data.join("tools"),
        p.data.join("composer"),
    ]
}

fn system_bases() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                out.push(PathBuf::from(v));
            }
        }
    }
    out
}

/// 上游目录链中是否存在符号链接（Windows 联接点也会被 canonicalize 解析，这里做保守拒绝）。
fn ancestor_has_symlink(path: &Path) -> bool {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if let Ok(md) = std::fs::symlink_metadata(p) {
            if md.file_type().is_symlink() {
                return true;
            }
            // 只检查到已存在的最深层，再往上逐级检查
            let _ = md;
        }
        cur = p.parent();
    }
    false
}

fn known_reserved_ports(state: &AppState) -> Vec<u16> {
    let s = state.settings.read();
    let mut v = vec![
        s.engine_http_port,
        s.engine_https_port,
        s.mysql_port,
        s.mariadb_port,
        s.redis_port,
    ];
    v.extend(PHP_VERSIONS.iter().map(|(_, p)| *p));
    v
}

fn known_used_ports(state: &AppState) -> Vec<u16> {
    let mut v = known_reserved_ports(state);
    for s in state.sites.read().list() {
        if s.kind.is_web() && s.address_mode == AddressMode::Port {
            v.push(s.listen_port);
        }
        if let Some(cli) = &s.cli {
            v.push(cli.port);
        }
        if s.kind == crate::sites::SiteKind::Webman {
            v.push(s.listen_port);
        }
    }
    v
}

fn default_parent_dir(state: &AppState) -> PathBuf {
    state.paths.data.join("www")
}

fn generate_unique_slug(state: &AppState, name: &str) -> String {
    let existing: Vec<String> = state
        .sites
        .read()
        .list()
        .iter()
        .map(|s| s.id.clone())
        .collect();
    let reserved = [DEFAULT_SITE_ID, PHPMYADMIN_SITE_ID];
    let base = crate::sites::slugify(name);
    let base = if base.is_empty() {
        "site".to_string()
    } else {
        base
    };
    if !existing.contains(&base) && !reserved.contains(&base.as_str()) {
        return base;
    }
    for n in 2..=999u32 {
        let suffix = format!("-{n}");
        let max_base = 64usize.saturating_sub(suffix.len());
        let mut stem: String = base.chars().take(max_base).collect();
        // 截断后可能以 '-' 结尾
        while stem.ends_with('-') {
            stem.pop();
        }
        let cand = format!("{stem}{suffix}");
        if !existing.contains(&cand) && !reserved.contains(&cand.as_str()) {
            return cand;
        }
    }
    format!("site-{}", std::process::id())
}

fn slug_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").unwrap())
}

fn valid_host(host: &str) -> bool {
    crate::sites::is_valid_host(host)
}

fn host_in_use(state: &AppState, host: &str) -> bool {
    state
        .sites
        .read()
        .list()
        .iter()
        .any(|s| s.hosts.iter().any(|h| h.eq_ignore_ascii_case(host)))
}

fn port_in_use_by_sites(state: &AppState, port: u16) -> bool {
    state.sites.read().list().iter().any(|s| {
        (s.kind.is_web() && s.address_mode == AddressMode::Port && s.listen_port == port)
            || s.cli.as_ref().map(|c| c.port == port).unwrap_or(false)
            || (s.kind == crate::sites::SiteKind::Webman && s.listen_port == port)
    })
}

fn external_port_listener(state: &AppState, port: u16) -> Option<String> {
    let jobs = state.job_handles();
    let listeners = crate::ports::list_listeners(&jobs).ok()?;
    listeners
        .iter()
        .find(|l| l.port == port)
        .map(|l| l.owner.process_name.clone())
}

fn disk_free_bytes(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        // 取最近的已存在目录（目标目录可能尚未创建）
        let mut cur = path.to_path_buf();
        loop {
            if cur.exists() {
                break;
            }
            match cur.parent() {
                Some(p) if !p.as_os_str().is_empty() => cur = p.to_path_buf(),
                _ => return None,
            }
        }
        let wide: Vec<u16> = cur
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut avail: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide.as_ptr()),
                Some(&mut avail as *mut u64),
                None,
                None,
            )
        };
        return ok.is_ok().then_some(avail);
    }
    #[allow(unreachable_code)]
    None
}

fn db_name_valid(name: &str) -> bool {
    let ok_len = (1..=64).contains(&name.len());
    ok_len && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `db_exists` 查询结果的短期缓存：预检输入防抖时同一库会被反复查询，
/// 每次查询都要 spawn 一次 mysql.exe（约 350ms），缓存 2 秒可显著减少开销。
pub(crate) struct DbExistsCache {
    ttl: Duration,
    entries: HashMap<String, (Instant, bool)>,
}

impl DbExistsCache {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: HashMap::new(),
        }
    }

    fn is_fresh(&self, at: Instant, now: Instant) -> bool {
        now.checked_duration_since(at)
            .map(|d| d < self.ttl)
            .unwrap_or(false)
    }

    /// 读取未过期条目；过期条目会被移除并返回 `None`。
    fn get(&mut self, key: &str, now: Instant) -> Option<bool> {
        let (at, value) = *self.entries.get(key)?;
        if self.is_fresh(at, now) {
            Some(value)
        } else {
            self.entries.remove(key);
            None
        }
    }

    /// 写入条目，并顺带清理已过期条目（避免长期运行后无限增长）。
    fn put(&mut self, key: &str, value: bool, now: Instant) {
        let ttl = self.ttl;
        self.entries.retain(|_, (at, _)| {
            now.checked_duration_since(*at)
                .map(|d| d < ttl)
                .unwrap_or(false)
        });
        self.entries.insert(key.to_string(), (now, value));
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.entries.clear();
    }
}

const DB_EXISTS_CACHE_TTL: Duration = Duration::from_secs(2);

static DB_EXISTS_CACHE: OnceLock<Mutex<DbExistsCache>> = OnceLock::new();

fn db_exists_cache() -> &'static Mutex<DbExistsCache> {
    DB_EXISTS_CACHE.get_or_init(|| Mutex::new(DbExistsCache::new(DB_EXISTS_CACHE_TTL)))
}

/// 清空 `db_exists` 全局缓存（测试用）。
#[cfg(test)]
pub(crate) fn clear_db_exists_cache() {
    if let Some(cache) = DB_EXISTS_CACHE.get() {
        let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
        g.clear();
    }
}

pub(crate) fn db_exists(state: &AppState, engine: &str, name: &str) -> Option<bool> {
    if !db_name_valid(name) {
        return None;
    }
    let db = match engine {
        "mysql" => crate::services::DbEngine::Mysql,
        "mariadb" => crate::services::DbEngine::MariaDb,
        _ => return None,
    };
    if !crate::services::mysql::db_is_running(state, db) {
        return None;
    }
    let paths = &state.paths;
    let port = match engine {
        "mysql" => state.settings.read().mysql_port,
        _ => state.settings.read().mariadb_port,
    };
    // 缓存键包含引擎 + 端口 + 库名：任意一项变化都会重新查询
    let cache_key = format!("{engine}:{port}:{name}");
    if let Ok(mut cache) = db_exists_cache().lock() {
        if let Some(hit) = cache.get(&cache_key, Instant::now()) {
            return Some(hit);
        }
    }
    let password = state.settings.read().db_root_password.clone();
    let client = match engine {
        "mysql" => paths.mysql_bin("mysql.exe"),
        _ => crate::services::mariadb_client_exe(paths),
    };
    let sql =
        format!("SELECT SCHEMA_NAME FROM INFORMATION_SCHEMA.SCHEMATA WHERE SCHEMA_NAME='{name}'");
    let args = vec![
        std::ffi::OsString::from("-h127.0.0.1"),
        std::ffi::OsString::from(format!("-P{port}")),
        std::ffi::OsString::from("-uroot"),
        std::ffi::OsString::from("-N"),
        std::ffi::OsString::from("-B"),
        std::ffi::OsString::from("-e"),
        std::ffi::OsString::from(sql),
    ];
    let out = crate::platform::run_capture_with_env(
        &client,
        &args,
        &[("MYSQL_PWD".to_string(), password)],
        std::time::Duration::from_secs(8),
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = crate::platform::output_text(&out);
    let exists = text.lines().any(|l| l.trim() == name);
    if let Ok(mut cache) = db_exists_cache().lock() {
        cache.put(&cache_key, exists, Instant::now());
    }
    Some(exists)
}

/// 预检入口（无副作用：不创建目录、不写文件、不改设置）。
pub fn preflight(state: &AppState, req: &ScaffoldRequest) -> ScaffoldPreflight {
    let mut b = Builder::new();

    // ---- 框架 ----
    let def: Option<&'static FrameworkDef> = framework_by_id(&req.framework);
    if def.is_none() {
        b.error(
            "framework",
            "unknown_framework",
            format!("不支持的框架：{}", req.framework.trim()),
            None,
        );
        b.check(
            "framework",
            "框架选择",
            false,
            "请选择受支持的框架（Laravel / ThinkPHP / Webman）",
        );
        return ScaffoldPreflight {
            ok: false,
            normalized: empty_plan(req),
            checks: b.checks,
            issues: b.issues,
        };
    }
    let def = def.unwrap();
    b.check("framework", "框架选择", true, "");

    // ---- 名称 ----
    let name = req.name.trim().to_string();
    if name.is_empty() {
        b.error("name", "name_empty", "请填写项目名称", None);
    } else if name.chars().count() > MAX_NAME_CHARS {
        b.error(
            "name",
            "name_too_long",
            format!("项目名称最多 {MAX_NAME_CHARS} 个字符"),
            None,
        );
    } else if name.chars().any(|c| c.is_control()) {
        b.error("name", "name_invalid", "项目名称不能包含控制字符", None);
    }
    b.check(
        "name",
        "项目名称",
        !name.is_empty() && name.chars().count() <= MAX_NAME_CHARS,
        "项目名称需为 1–40 个字符",
    );

    // ---- slug ----
    let explicit_slug = req
        .site_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());
    let slug = match &explicit_slug {
        Some(raw) => {
            let mut ok = true;
            if !slug_regex().is_match(raw) {
                b.error(
                    "site_id",
                    "slug_invalid",
                    "项目标识需以小写字母或数字开头，只能包含小写字母、数字和连字符，长度 1–64",
                    None,
                );
                ok = false;
            } else if is_reserved_device_name(raw) {
                b.error(
                    "site_id",
                    "slug_reserved_device",
                    format!("项目标识 {raw} 是 Windows 保留设备名，请更换"),
                    None,
                );
                ok = false;
            }
            let builtin = raw == DEFAULT_SITE_ID || raw == PHPMYADMIN_SITE_ID;
            if builtin {
                b.error(
                    "site_id",
                    "slug_reserved",
                    format!("项目标识 {raw} 为内置保留标识，请更换"),
                    None,
                );
                ok = false;
            } else if state.sites.read().get(raw).is_some() {
                b.error(
                    "site_id",
                    "slug_duplicate",
                    format!("项目标识 {raw} 已被其它站点使用"),
                    None,
                );
                ok = false;
            }
            b.check("site_id", "项目标识", ok, "项目标识不合法或已被占用");
            raw.clone()
        }
        None => {
            let generated =
                generate_unique_slug(state, if name.is_empty() { "site" } else { &name });
            b.check("site_id", "项目标识", true, "");
            generated
        }
    };

    // ---- 存放位置 ----
    let parent_raw = req
        .parent_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_parent_dir(state).to_string_lossy().to_string());
    let mut parent_ok = true;
    if !Path::new(&parent_raw).is_absolute() {
        b.error(
            "parent_dir",
            "parent_not_absolute",
            "存放目录必须是绝对路径",
            None,
        );
        parent_ok = false;
    }
    if is_unc_or_device(&parent_raw) {
        b.error(
            "parent_dir",
            "parent_unc",
            "不支持网络共享或设备路径，请选择本机磁盘目录",
            None,
        );
        parent_ok = false;
    }
    if !is_ascii_no_space(&parent_raw) {
        b.error(
            "parent_dir",
            "parent_charset",
            "存放目录只能包含英文字母、数字与常见符号，且不能含空格或中文",
            None,
        );
        parent_ok = false;
    }
    if parent_ok && has_bad_path_components(&parent_raw) {
        b.error(
            "parent_dir",
            "path_components",
            "存放目录不能包含 . 或 .. 相对路径段、连续分隔符，或以点/空格结尾的目录名",
            None,
        );
        parent_ok = false;
    }
    let parent_path = PathBuf::from(&parent_raw);
    // 真实路径：解析已存在祖先的 8.3 短名 / 符号链接 / 联接点，再拼上尚未创建的分量 + 项目标识
    let canonical_parent = match canonicalize_with_missing(&parent_path) {
        Ok(p) => p,
        Err(e) => {
            b.error("parent_dir", "path_invalid", e, None);
            parent_ok = false;
            parent_path.clone()
        }
    };
    let target_path = canonical_parent.join(&slug);
    let target_norm = norm_lower(&target_path);
    if parent_ok {
        if let Ok(md) = std::fs::metadata(&parent_path) {
            if !md.is_dir() {
                b.error("parent_dir", "parent_not_dir", "存放目录不是文件夹", None);
                parent_ok = false;
            }
        }
        if ancestor_has_symlink(&parent_path) || ancestor_has_symlink(&target_path) {
            b.error(
                "parent_dir",
                "path_symlink",
                "存放目录或目标位置包含符号链接/联接点，请选择普通目录",
                None,
            );
            parent_ok = false;
        }
        for base in reserved_bases(state).into_iter().chain(system_bases()) {
            if path_is_under(&target_norm, &base) {
                b.error(
                    "parent_dir",
                    "path_reserved",
                    "不能创建在程序/运行时/配置/系统保留目录内，请更换存放位置",
                    None,
                );
                parent_ok = false;
                break;
            }
        }
        let real_root = canonicalize_with_missing(&state.paths.root)
            .map(|p| norm_lower(&p))
            .unwrap_or_else(|_| norm_lower(&state.paths.root));
        let real_data = canonicalize_with_missing(&state.paths.data)
            .map(|p| norm_lower(&p))
            .unwrap_or_else(|_| norm_lower(&state.paths.data));
        let real_data_www = format!("{}\\www", real_data.trim_end_matches('\\'));
        if target_norm == real_root || target_norm.starts_with(&format!("{real_root}\\")) {
            let is_data_www = target_norm == real_data_www
                || target_norm.starts_with(&format!("{real_data_www}\\"));
            let is_data_direct = target_norm == real_data
                || (target_norm.starts_with(&format!("{real_data}\\")) && !is_data_www);
            if is_data_direct || target_norm == real_root {
                b.error(
                    "parent_dir",
                    "path_reserved",
                    "请不要直接创建在数据根目录或其非 www 子目录中",
                    None,
                );
                parent_ok = false;
            }
        }
    }
    let target_str = target_path.to_string_lossy().to_string();
    if target_str.chars().count() > MAX_TARGET_PATH {
        b.error(
            "parent_dir",
            "path_too_long",
            format!(
                "项目路径过长（{} 个字符，上限 {MAX_TARGET_PATH}），请选择更短的存放目录",
                target_str.chars().count()
            ),
            None,
        );
        parent_ok = false;
    }
    if target_path.exists() {
        if !target_path.is_dir() {
            b.error(
                "parent_dir",
                "target_is_file",
                "目标位置已存在同名文件，请更换项目名称或存放目录",
                None,
            );
            parent_ok = false;
        } else {
            let empty = std::fs::read_dir(&target_path)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
            if !empty {
                b.error(
                    "parent_dir",
                    "target_not_empty",
                    "目标目录已存在且不为空，请更换项目名称或存放目录",
                    None,
                );
                parent_ok = false;
            }
        }
    }
    b.check(
        "parent_dir",
        "存放位置",
        parent_ok,
        "存放位置不合法或目标目录不可用",
    );
    let site_root_path = if def.root_subdir.is_empty() {
        target_path.clone()
    } else {
        target_path.join(def.root_subdir)
    };

    // ---- PHP 版本与扩展 ----
    let php_version = req.php_version.trim().to_string();
    let php_known = PHP_VERSIONS.iter().any(|(v, _)| *v == php_version);
    let php_installed = php_known && state.is_php_installed(&php_version);
    if !php_known {
        b.error("php_version", "php_unknown", "请选择 PHP 版本", None);
    } else if !php_installed {
        b.error(
            "php_version",
            "php_not_installed",
            format!("PHP {php_version} 尚未安装，请先安装或选择已安装的版本"),
            Some(FixAction::InstallRuntime {
                id: "php".to_string(),
                version: Some(php_version.clone()),
            }),
        );
    } else if !def.php_allows(&php_version) {
        let max = def
            .php_max
            .map(|(a, m)| format!("–{a}.{m}"))
            .unwrap_or_default();
        b.error(
            "php_version",
            "php_unsupported",
            format!(
                "{} 需要 PHP {}{}，当前选择的 PHP {php_version} 不满足要求",
                def.name,
                def.php_min_label(),
                max
            ),
            None,
        );
    }
    b.check(
        "php_version",
        "PHP 版本",
        php_known && php_installed && def.php_allows(&php_version),
        "PHP 版本未安装或不满足框架要求",
    );

    let mut ext_ok = true;
    if php_installed {
        match crate::config::render::load_php_patch() {
            Ok(patch) => {
                let toggles = state
                    .settings
                    .read()
                    .php_extensions
                    .get(&php_version)
                    .cloned();
                let (exts, zends) =
                    crate::services::php_fcgi::effective_extensions(&patch, toggles.as_ref());
                let enabled: Vec<String> = exts
                    .into_iter()
                    .chain(zends)
                    .map(|e| e.to_lowercase())
                    .collect();
                for ext in def.required_extensions {
                    if !enabled.iter().any(|e| e == ext) {
                        ext_ok = false;
                        b.error(
                            "extensions",
                            "ext_disabled",
                            format!("PHP {php_version} 未启用必需扩展 {ext}"),
                            Some(FixAction::EnableExtension {
                                version: php_version.clone(),
                                ext: ext.to_string(),
                            }),
                        );
                    }
                }
            }
            Err(e) => {
                b.warn(
                    "extensions",
                    "ext_check_skipped",
                    format!("无法读取 PHP 扩展配置：{}", e.message()),
                    None,
                );
            }
        }
    }
    if ext_ok {
        b.check("extensions", "PHP 必需扩展", true, "");
    }

    // ---- Composer ----
    let composer_installed = state.paths.composer_phar().is_file();
    if def.requires_composer() && !composer_installed {
        b.error(
            "composer",
            "composer_missing",
            "尚未安装 Composer，创建项目需要先安装 Composer",
            Some(FixAction::InstallRuntime {
                id: "composer".to_string(),
                version: None,
            }),
        );
    }
    b.check(
        "composer",
        "Composer",
        composer_installed,
        "Composer 未安装",
    );

    // ---- Web 引擎与 php-cgi-spawner（仅 Web 框架）----
    if def.kind == FrameworkKind::Web {
        let spawner_ok = state.is_runtime_installed("php-cgi-spawner");
        if !spawner_ok {
            b.error(
                "engine",
                "spawner_missing",
                "尚未安装 php-cgi-spawner，无法运行 PHP 站点，请前往「运行时」安装",
                Some(FixAction::OpenRuntimes),
            );
        }
        let engine = state.settings.read().engine;
        let engine_id = match engine {
            crate::engine::EngineKind::Nginx => "nginx",
            crate::engine::EngineKind::Apache => "apache",
        };
        let engine_ok = state.is_runtime_installed(engine_id);
        if !engine_ok {
            let label = if engine_id == "nginx" {
                "Nginx"
            } else {
                "Apache"
            };
            b.error(
                "engine",
                "web_engine_missing",
                format!("尚未安装 {label}，请前往「运行时」安装"),
                Some(FixAction::OpenRuntimes),
            );
        }
        b.check(
            "engine",
            "Web 引擎与 PHP 启动器",
            spawner_ok && engine_ok,
            "缺少 Web 引擎或 php-cgi-spawner",
        );
    }

    // ---- 访问方式 / 域名 / 端口 ----
    let mut address_mode = req.address_mode.unwrap_or(AddressMode::Hosts);
    let mut host_out: Option<String> = None;
    let port_out: Option<u16>;
    let mut addr_ok = true;
    if def.kind == FrameworkKind::Web {
        match address_mode {
            AddressMode::Hosts => {
                let raw_host = req
                    .host
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_lowercase())
                    .unwrap_or_else(|| format!("{slug}.test"));
                let host_ok = valid_host(&raw_host);
                if !host_ok {
                    b.error(
                        "host",
                        "host_invalid",
                        format!("域名不合法：{raw_host}（示例：myapp.test）"),
                        None,
                    );
                    addr_ok = false;
                } else if host_in_use(state, &raw_host) {
                    b.error(
                        "host",
                        "host_in_use",
                        format!("域名 {raw_host} 已被其它站点使用"),
                        None,
                    );
                    addr_ok = false;
                }
                host_out = Some(raw_host);
                port_out = Some(state.settings.read().engine_http_port);
            }
            AddressMode::Port => {
                let used = known_used_ports(state);
                let port = req
                    .listen_port
                    .filter(|p| *p > 0)
                    .unwrap_or_else(|| crate::sites::next_free_port(state));
                addr_ok = validate_listen_port(state, &mut b, "listen_port", port, &used);
                if !addr_ok {
                    // 已写入 issue
                }
                if addr_ok {
                    if let Some(proc_name) = external_port_listener(state, port) {
                        b.warn(
                            "listen_port",
                            "port_external_in_use",
                            format!(
                                "端口 {port} 当前被 {proc_name} 占用，站点可能无法访问，可更换端口"
                            ),
                            None,
                        );
                    }
                }
                port_out = Some(port);
            }
        }
    } else {
        address_mode = AddressMode::Port;
        let default_port = def
            .default_port
            .unwrap_or(crate::constants::DEFAULT_WEBMAN_PORT);
        let used = known_used_ports(state);
        let port = match req.listen_port.filter(|p| *p > 0) {
            Some(p) => p,
            None => pick_unused_port(default_port, &used),
        };
        addr_ok = validate_listen_port(state, &mut b, "listen_port", port, &used);
        if addr_ok {
            if let Some(proc_name) = external_port_listener(state, port) {
                b.warn(
                    "listen_port",
                    "port_external_in_use",
                    format!("端口 {port} 当前被 {proc_name} 占用，项目启动时可能失败，可更换端口"),
                    None,
                );
            }
        }
        port_out = Some(port);
    }
    b.check("access", "访问方式", addr_ok, "域名或端口不可用");

    // ---- 数据库 ----
    let mut create_db = def.supports_database && req.create_database;
    let mut db_engine_out: Option<String> = None;
    let mut db_name_out: Option<String> = None;
    let mut db_ok = true;
    if create_db {
        let requested = req
            .db_engine
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let engine = match requested {
            Some(e) => Some(e),
            None => {
                if state.is_runtime_installed("mysql") {
                    Some("mysql".to_string())
                } else if state.is_runtime_installed("mariadb") {
                    Some("mariadb".to_string())
                } else {
                    None
                }
            }
        };
        match engine {
            None => {
                db_ok = false;
                b.error(
                    "database",
                    "db_engine_missing",
                    "尚未安装 MySQL 或 MariaDB；可取消勾选数据库后先创建项目，或前往「运行时」安装数据库",
                    Some(FixAction::OpenRuntimes),
                );
            }
            Some(e) if e != "mysql" && e != "mariadb" => {
                db_ok = false;
                b.error(
                    "database",
                    "db_engine_invalid",
                    format!("不支持的数据库引擎：{e}"),
                    None,
                );
            }
            Some(e) => {
                let label = if e == "mysql" { "MySQL" } else { "MariaDB" };
                if !state.is_runtime_installed(&e) {
                    db_ok = false;
                    b.error(
                        "database",
                        "db_engine_not_installed",
                        format!("{label} 尚未安装"),
                        Some(FixAction::InstallRuntime {
                            id: e.clone(),
                            version: None,
                        }),
                    );
                } else {
                    let db = if e == "mysql" {
                        crate::services::DbEngine::Mysql
                    } else {
                        crate::services::DbEngine::MariaDb
                    };
                    if !crate::services::mysql::db_is_running(state, db) {
                        b.warn(
                            "database",
                            "db_not_running",
                            format!("{label} 当前未运行，创建时会自动启动并在完成后恢复停止"),
                            Some(FixAction::StartDatabase { engine: e.clone() }),
                        );
                    }
                }
                let db_name = req
                    .db_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| slug.replace('-', "_"));
                if !db_name_valid(&db_name) {
                    db_ok = false;
                    b.error(
                        "database",
                        "db_name_invalid",
                        "数据库名只能包含字母、数字、下划线，长度 1–64",
                        None,
                    );
                } else if db_exists(state, &e, &db_name) == Some(true) {
                    b.warn(
                        "database",
                        "db_exists",
                        format!("数据库 {db_name} 已存在，将直接复用，不会清空已有数据"),
                        None,
                    );
                }
                db_engine_out = Some(e);
                db_name_out = Some(db_name);
            }
        }
    } else {
        create_db = false;
    }
    b.check("database", "数据库", db_ok, "数据库设置不可用");

    // ---- 镜像源 ----
    let mirror = normalize_mirror(req.mirror.as_deref());
    if mirror.is_none() {
        b.error("mirror", "mirror_invalid", "不支持的镜像源选项", None);
    }
    b.check("mirror", "Composer 镜像源", mirror.is_some(), "镜像源无效");
    let mirror_out = mirror.unwrap_or(MIRROR_AUTO).to_string();

    // ---- 并发任务 ----
    let busy = super::service::is_busy();
    if busy {
        b.error(
            "task",
            "task_busy",
            "已有项目创建任务正在进行，请等待完成后再试",
            None,
        );
    }
    // 跨模块互斥：备份/恢复、迁移、Composer、服务启停等独占操作持有全局闸门时同样阻断。
    // 本任务自己的 ACTIVE 运行中会同时持闸门（持有方为 Scaffold），不算跨模块冲突。
    let external_busy = match ops::busy() {
        Some(k) if k != OpKind::Scaffold => {
            b.error(
                "task",
                "task_busy",
                format!("当前有正在进行的{}操作，请等待完成后再试", k.label()),
                None,
            );
            true
        }
        _ => false,
    };
    b.check(
        "task",
        "并发任务",
        !busy && !external_busy,
        "已有项目创建任务正在进行",
    );

    // ---- 磁盘空间（warning）----
    if let Some(free) = disk_free_bytes(&parent_path) {
        if free < 500 * 1024 * 1024 {
            b.warn(
                "disk",
                "disk_low",
                format!(
                    "目标磁盘可用空间约 {} MB，框架依赖通常需要 300MB 以上，建议清理空间",
                    free / (1024 * 1024)
                ),
                None,
            );
        }
    }

    let normalized = NormalizedPlan {
        framework: def.id.to_string(),
        site_id: slug,
        name,
        root: target_str,
        parent_dir: canonical_parent.to_string_lossy().to_string(),
        site_root: site_root_path.to_string_lossy().to_string(),
        address_mode,
        host: host_out,
        listen_port: port_out,
        php_version,
        group: crate::sites::normalize_group(req.group.as_deref()),
        create_database: create_db,
        db_engine: db_engine_out,
        db_name: db_name_out,
        mirror: mirror_out,
        rewrite_preset: def.rewrite_preset.to_string(),
        root_subdir: def.root_subdir.to_string(),
        default_port: def.default_port,
    };

    ScaffoldPreflight {
        ok: b.ok(),
        normalized,
        checks: b.checks,
        issues: b.issues,
    }
}

fn validate_listen_port(
    state: &AppState,
    b: &mut Builder,
    field: &str,
    port: u16,
    used: &[u16],
) -> bool {
    if port < 1024 {
        b.error(field, "port_invalid", "端口需在 1024–65535 之间", None);
        return false;
    }
    if PHP_VERSIONS.iter().any(|(_, p)| *p == port) {
        b.error(
            field,
            "port_reserved",
            format!("端口 {port} 属于 PHP FastCGI 保留端口段，请更换"),
            None,
        );
        return false;
    }
    if known_reserved_ports(state).contains(&port) {
        b.error(
            field,
            "port_reserved",
            format!("端口 {port} 与 Web 引擎/数据库/缓存端口冲突，请更换"),
            None,
        );
        return false;
    }
    if port_in_use_by_sites(state, port) {
        b.error(
            field,
            "port_in_use",
            format!("端口 {port} 已被其它站点或 CLI 项目使用，请更换"),
            None,
        );
        return false;
    }
    let _ = used;
    true
}

fn pick_unused_port(start: u16, used: &[u16]) -> u16 {
    let mut p = start.max(1024);
    while used.contains(&p) && p < 65000 {
        p += 1;
    }
    p
}

fn empty_plan(req: &ScaffoldRequest) -> NormalizedPlan {
    NormalizedPlan {
        framework: req.framework.trim().to_string(),
        site_id: String::new(),
        name: req.name.trim().to_string(),
        root: String::new(),
        parent_dir: String::new(),
        site_root: String::new(),
        address_mode: req.address_mode.unwrap_or(AddressMode::Hosts),
        host: None,
        listen_port: req.listen_port,
        php_version: req.php_version.trim().to_string(),
        group: String::new(),
        create_database: false,
        db_engine: None,
        db_name: None,
        mirror: MIRROR_AUTO.to_string(),
        rewrite_preset: "none".to_string(),
        root_subdir: String::new(),
        default_port: None,
    }
}

/// 供执行层构造站点输入（Web）：`SiteInput` 的根目录为 `plan.site_root`。
pub fn site_input_from_plan(plan: &NormalizedPlan, site_name: &str) -> crate::sites::SiteInput {
    use crate::sites::{SiteInput, SiteKind};
    SiteInput {
        id: Some(plan.site_id.clone()),
        name: site_name.to_string(),
        group: Some(plan.group.clone()),
        root: Some(plan.site_root.clone()),
        hosts: plan.host.clone().map(|h| vec![h]),
        kind: SiteKind::Php,
        php_version: Some(plan.php_version.clone()),
        address_mode: Some(plan.address_mode),
        listen_port: plan.listen_port,
        enabled: Some(true),
        https_enabled: Some(false),
        force_https: Some(false),
        rewrite_preset: Some(plan.rewrite_preset.clone()),
        rewrite_custom: Some(String::new()),
        error_log: Some(true),
        access_log: Some(true),
        log_daily: Some(false),
        page_cache: Some(false),
        gzip: Some(true),
        autoindex: Some(false),
    }
}

/// 供执行层构造站点输入（Webman CLI）。
pub fn cli_site_from_plan(
    plan: &NormalizedPlan,
    det: &crate::models::ProjectDetection,
) -> crate::sites::Site {
    use crate::sites::{AddressMode, CliProjectMeta, CliRuntimeChoice, Site, SiteKind};
    let now = crate::sites::now_string();
    Site {
        id: plan.site_id.clone(),
        kind: SiteKind::Webman,
        name: plan.name.clone(),
        group: plan.group.clone(),
        root: PathBuf::from(&plan.root),
        hosts: vec![],
        php_version: Some(plan.php_version.clone()),
        listen_port: plan
            .listen_port
            .unwrap_or(crate::constants::DEFAULT_WEBMAN_PORT),
        address_mode: AddressMode::Port,
        cli: Some(CliProjectMeta {
            framework: "webman".to_string(),
            driver: "workerman".to_string(),
            runtime: CliRuntimeChoice::PhpCli,
            port: plan
                .listen_port
                .unwrap_or(crate::constants::DEFAULT_WEBMAN_PORT),
            start_script: det.launch_script.clone(),
            php_version: Some(plan.php_version.clone()),
        }),
        enabled: true,
        https_enabled: false,
        force_https: false,
        rewrite_preset: None,
        rewrite_custom: String::new(),
        error_log: true,
        access_log: true,
        log_daily: false,
        page_cache: false,
        gzip: true,
        autoindex: false,
        created_at: now.clone(),
        updated_at: now,
    }
}

// 保持 Site 引用（部分测试用）
#[allow(dead_code)]
fn _site_type_hint(_s: &Site) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, DataRootMode, InstalledRecord, Paths};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "phpdevo-b6-pre-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        // 统一解析 8.3 短名（如 CI runner 的 TEMP 为短路径），保证 state.paths 与 canonicalize 结果一致
        let _ = std::fs::create_dir_all(&root);
        dunce::canonicalize(&root).unwrap_or(root)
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

    fn add_runtime(state: &AppState, id: &str, variant: &str) {
        let mut rec = crate::state::InstalledMap::new();
        rec.entry(id.to_string()).or_default().insert(
            variant.to_string(),
            InstalledRecord {
                version: variant.to_string(),
                sha256: "0".repeat(64),
                installed_at: String::new(),
                path: String::new(),
            },
        );
        state.installed.write().extend(rec);
    }

    fn add_php(state: &AppState, ver: &str) {
        let exe = state.paths.php_exe(ver);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"MZ").unwrap();
        add_runtime(state, "php", ver);
    }

    fn add_composer(state: &AppState) {
        let p = state.paths.composer_phar();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"phar").unwrap();
    }

    fn add_web_runtimes(state: &AppState) {
        add_runtime(state, "php-cgi-spawner", "1");
        match state.settings.read().engine {
            crate::engine::EngineKind::Nginx => add_runtime(state, "nginx", "1"),
            crate::engine::EngineKind::Apache => add_runtime(state, "apache", "1"),
        }
    }

    fn req(framework: &str) -> ScaffoldRequest {
        ScaffoldRequest {
            framework: framework.to_string(),
            name: "My Blog".to_string(),
            site_id: None,
            parent_dir: None,
            address_mode: None,
            host: None,
            listen_port: None,
            php_version: "8.3".to_string(),
            group: None,
            create_database: false,
            db_engine: None,
            db_name: None,
            mirror: None,
        }
    }

    fn good_state(tag: &str) -> (AppState, PathBuf) {
        let (state, root) = make_state(tag);
        add_php(&state, "8.3");
        add_composer(&state);
        add_web_runtimes(&state);
        (state, root)
    }

    #[test]
    fn unknown_framework_rejected() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("unknown");
        let mut r = req("wordpress");
        r.php_version = "8.3".into();
        let out = preflight(&state, &r);
        assert!(!out.ok);
        assert!(out.issues.iter().any(|i| i.code == "unknown_framework"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn name_and_slug_rules() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("name");
        let mut r = req("thinkphp");
        r.name = "   ".into();
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "name_empty"));
        assert!(!out.ok);

        let mut r = req("thinkphp");
        r.name = "a".repeat(41);
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "name_too_long"));

        let mut r = req("thinkphp");
        r.site_id = Some("Bad_Slug".into());
        r.name = "ok".into();
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "slug_invalid"));

        let mut r = req("thinkphp");
        r.site_id = Some("default".into());
        r.name = "ok".into();
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "slug_reserved"));

        // 自动生成重复 slug → 追加 -2
        let mut r = req("thinkphp");
        r.name = "My Blog".into();
        let out1 = preflight(&state, &r);
        assert_eq!(out1.normalized.site_id, "my-blog");
        let dir = PathBuf::from(&out1.normalized.root);
        std::fs::create_dir_all(&dir).unwrap();
        let out2 = preflight(&state, &r);
        // 自动 slug 不会因目录存在而变化（目标目录非空才会报错），这里目标为空目录
        assert_eq!(out2.normalized.site_id, "my-blog");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn path_rules_reject_bad_targets() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("path");
        let mut r = req("thinkphp");
        r.name = "demo".into();

        r.parent_dir = Some("relative/path".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "parent_not_absolute"));

        r.parent_dir = Some(r"\\server\share\www".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "parent_unc"));

        r.parent_dir = Some("C:\\My Projects".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "parent_charset"));

        r.parent_dir = Some(
            state
                .paths
                .runtime
                .join("www")
                .to_string_lossy()
                .to_string(),
        );
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "path_reserved"));

        r.parent_dir = Some(state.paths.data.join("www").to_string_lossy().to_string());
        let target = state.paths.data.join("www").join("demo");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("file.txt"), b"x").unwrap();
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "target_not_empty"));
        std::fs::remove_file(target.join("file.txt")).unwrap();
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);

        // 同名文件
        std::fs::remove_dir_all(&target).unwrap();
        std::fs::write(&target, b"x").unwrap();
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "target_is_file"));

        // 超长目标路径（MAX_TARGET_PATH 已收紧到 120：含暂存前缀与 vendor 深路径余量）
        std::fs::remove_file(&target).unwrap();
        let long_parent = state
            .paths
            .data
            .join("www")
            .join("a".repeat(60))
            .join("b".repeat(60));
        r.parent_dir = Some(long_parent.to_string_lossy().to_string());
        let out = preflight(&state, &r);
        assert!(
            out.issues.iter().any(|i| i.code == "path_too_long"),
            "{:?}",
            out.issues
        );
        r.parent_dir = None;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn path_traversal_and_reserved_devices_rejected() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("traversal");
        let mut r = req("thinkphp");
        r.name = "demo".into();
        // `..` 越过保留目录
        let bad = state
            .paths
            .data
            .join("www")
            .join("..")
            .join("..")
            .join("runtime")
            .to_string_lossy()
            .to_string();
        r.parent_dir = Some(bad);
        let out = preflight(&state, &r);
        assert!(
            out.issues
                .iter()
                .any(|i| i.code == "path_components" || i.code == "path_reserved"),
            "runaway path must be rejected: {:?}",
            out.issues
        );
        // 重复分隔符
        r.parent_dir = Some(format!("{}\\\\www", state.paths.data.to_string_lossy()));
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "path_components"));
        // 8.3 短名/`..` 最终都落到保留目录：canonicalize 后必须命中 path_reserved
        r.parent_dir = Some(
            state
                .paths
                .runtime
                .join("www")
                .to_string_lossy()
                .to_string(),
        );
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "path_reserved"));
        // 显式 slug：前导连字符 / Windows 保留设备名
        r.parent_dir = None;
        r.site_id = Some("-demo".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "slug_invalid"));
        r.site_id = Some("con".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "slug_reserved_device"));
        r.site_id = Some("com1".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "slug_reserved_device"));
        // 正常名称仍可通过
        r.site_id = None;
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn php_and_extension_rules() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = make_state("php");
        add_composer(&state);
        add_web_runtimes(&state);
        let mut r = req("laravel");
        r.php_version = "8.3".into();
        // PHP 未安装
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "php_not_installed"));
        let fix = out
            .issues
            .iter()
            .find(|i| i.code == "php_not_installed")
            .and_then(|i| i.fix.clone());
        assert_eq!(
            fix,
            Some(FixAction::InstallRuntime {
                id: "php".into(),
                version: Some("8.3".into())
            })
        );

        add_php(&state, "8.3");
        // Laravel 13 需要 8.3；thinkphp 需要 >=8.0
        let out = preflight(&state, &r);
        assert!(!out.issues.iter().any(|i| i.code == "php_not_installed"));

        // 关闭必需扩展
        state
            .settings
            .write()
            .php_extensions
            .entry("8.3".into())
            .or_default()
            .insert("openssl".into(), false);
        let out = preflight(&state, &r);
        assert!(out
            .issues
            .iter()
            .any(|i| i.code == "ext_disabled" && i.message.contains("openssl")));
        assert!(out.issues.iter().any(|i| matches!(&i.fix, Some(FixAction::EnableExtension{version, ext}) if version=="8.3" && ext=="openssl")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn composer_and_engine_missing() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = make_state("comp");
        add_php(&state, "8.3");
        add_runtime(&state, "php-cgi-spawner", "1");
        add_runtime(&state, "nginx", "1");
        let r = req("laravel");
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "composer_missing"));

        // Webman 不要求 Web 引擎
        let r = req("webman");
        let out = preflight(&state, &r);
        assert!(!out.issues.iter().any(|i| i.code == "web_engine_missing"));
        assert!(out.issues.iter().any(|i| i.code == "composer_missing"));

        // 缺少引擎
        let (state, root2) = make_state("engine");
        add_php(&state, "8.3");
        add_composer(&state);
        add_runtime(&state, "php-cgi-spawner", "1");
        let r = req("thinkphp");
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "web_engine_missing"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn host_and_port_conflicts() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("hostport");
        let mut r = req("thinkphp");
        r.name = "demo".into();
        r.host = Some("bad host".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "host_invalid"));

        // 端口模式：撞保留端口
        let mut r = req("thinkphp");
        r.name = "demo".into();
        r.address_mode = Some(AddressMode::Port);
        r.listen_port = Some(3306);
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "port_reserved"));

        r.listen_port = Some(900);
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "port_invalid"));

        r.listen_port = Some(0);
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);
        assert!(out.normalized.listen_port.unwrap() >= 1024);

        // 已存在站点占用域名/端口
        let mut r = req("thinkphp");
        r.name = "demo".into();
        r.address_mode = Some(AddressMode::Port);
        r.listen_port = Some(18081);
        let plan = preflight(&state, &r).normalized;
        let mut site =
            crate::sites::build_from_input(&state, site_input_from_plan(&plan, "demo")).unwrap();
        site.listen_port = 18081;
        site.hosts = vec!["demo.test".to_string()];
        {
            let mut store = state.sites.write();
            store.insert(site.clone());
        }
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "port_in_use"));
        let mut r2 = req("thinkphp");
        r2.name = "other".into();
        r2.host = Some("demo.test".into());
        let out = preflight(&state, &r2);
        assert!(out.issues.iter().any(|i| i.code == "host_in_use"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn webman_defaults_and_port() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = make_state("webman");
        add_php(&state, "8.3");
        add_composer(&state);
        let r = req("webman");
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);
        assert_eq!(out.normalized.address_mode, AddressMode::Port);
        assert_eq!(out.normalized.listen_port, Some(8787));
        assert_eq!(out.normalized.host, None);
        assert!(!out.normalized.create_database);
        assert_eq!(
            out.normalized.root,
            state
                .paths
                .data
                .join("www")
                .join("my-blog")
                .to_string_lossy()
                .to_string()
        );
        assert_eq!(out.normalized.site_root, out.normalized.root);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn database_rules() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("db");
        let mut r = req("laravel");
        r.name = "Shop".into();
        r.create_database = true;
        // 未安装任何数据库
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "db_engine_missing"));
        assert!(!out.ok);

        add_runtime(&state, "mysql", "8.4");
        let out = preflight(&state, &r);
        assert!(out.normalized.create_database);
        assert_eq!(out.normalized.db_engine.as_deref(), Some("mysql"));
        assert_eq!(out.normalized.db_name.as_deref(), Some("shop"));
        assert!(out
            .issues
            .iter()
            .any(|i| i.code == "db_not_running" && i.level == "warning"));
        assert!(out.ok);

        r.db_name = Some("bad name".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "db_name_invalid"));

        // Webman 勾选建库被忽略
        let mut r = req("webman");
        r.create_database = true;
        let out = preflight(&state, &r);
        assert!(!out.normalized.create_database);
        assert!(out.ok, "{:?}", out.issues);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mirror_validation_and_preflight_has_no_side_effects() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("mirror");
        let mut r = req("thinkphp");
        r.name = "demo".into();
        r.mirror = Some("evil".into());
        let out = preflight(&state, &r);
        assert!(out.issues.iter().any(|i| i.code == "mirror_invalid"));
        assert!(!out.ok);

        r.mirror = Some("auto".into());
        let sites_before = std::fs::read(state.paths.sites_path()).unwrap_or_default();
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);
        assert_eq!(out.normalized.mirror, "auto");
        let sites_after = std::fs::read(state.paths.sites_path()).unwrap_or_default();
        assert_eq!(sites_before, sites_after);
        assert!(!Path::new(&out.normalized.root).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn preflight_reports_cross_module_busy_gate() {
        let _guard = crate::scaffold::test_lock();
        let (state, root) = good_state("gate");
        let r = req("thinkphp");

        // 空闲：通过且没有 task 类问题
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);
        assert!(!out.issues.iter().any(|i| i.field == "task"));

        // 其它模块持有全局闸门（如备份）：追加跨模块阻断项
        {
            let _op = ops::try_acquire(OpKind::Backup).expect("acquire backup gate");
            let out = preflight(&state, &r);
            assert!(!out.ok);
            let issue = out
                .issues
                .iter()
                .find(|i| i.field == "task" && i.code == "task_busy")
                .expect("应追加 task_busy 阻断项");
            assert_eq!(issue.level, "error");
            assert_eq!(issue.message, "当前有正在进行的备份操作，请等待完成后再试");
            assert!(issue.fix.is_none());
            assert!(
                out.checks.iter().any(|c| c.id == "task" && !c.ok),
                "task 检查项应标为未通过：{:?}",
                out.checks
            );
        }
        // 守卫释放后恢复
        let out = preflight(&state, &r);
        assert!(out.ok, "{:?}", out.issues);
        assert!(!out.issues.iter().any(|i| i.code == "task_busy"));

        // 闸门由 Scaffold 自身持有（但无 ACTIVE 任务）不算跨模块冲突
        {
            let _op = ops::try_acquire(OpKind::Scaffold).expect("acquire scaffold gate");
            let out = preflight(&state, &r);
            assert!(out.ok, "{:?}", out.issues);
            assert!(!out.issues.iter().any(|i| i.code == "task_busy"));
        }
        assert!(!ops::is_busy());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn db_exists_cache_hits_misses_and_expires() {
        // 纯缓存结构单测：用显式 `now` 推进时间，不依赖真实等待
        let t0 = Instant::now();
        let mut cache = DbExistsCache::new(DB_EXISTS_CACHE_TTL);

        assert_eq!(cache.get("mysql:3306:demo", t0), None);
        cache.put("mysql:3306:demo", true, t0);
        cache.put("mariadb:3307:demo", false, t0);

        // 未过期命中
        assert_eq!(
            cache.get("mysql:3306:demo", t0 + Duration::from_millis(1999)),
            Some(true)
        );
        assert_eq!(
            cache.get("mariadb:3307:demo", t0 + Duration::from_millis(500)),
            Some(false)
        );
        // 不同 key（端口 / 引擎 / 库名任一不同）互不串用
        assert_eq!(cache.get("mysql:3307:demo", t0), None);
        assert_eq!(cache.get("mysql:3306:other", t0), None);
        assert_eq!(cache.get("mariadb:3307:other", t0), None);

        // 到达 TTL 即过期并移除条目
        assert_eq!(cache.get("mysql:3306:demo", t0 + DB_EXISTS_CACHE_TTL), None);
        assert_eq!(cache.entries.len(), 1);

        // 过期后重新写入；同时清理其它已过期条目
        let t1 = t0 + Duration::from_secs(5);
        cache.put("mysql:3306:demo", false, t1);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(
            cache.get("mysql:3306:demo", t1 + Duration::from_millis(100)),
            Some(false)
        );
        // 时钟回拨（now 早于写入时间）按过期处理，不返回陈旧值
        if let Some(earlier) = t1.checked_sub(Duration::from_secs(1)) {
            assert_eq!(cache.get("mysql:3306:demo", earlier), None);
        }

        cache.clear();
        assert!(cache.entries.is_empty());
        // 全局缓存清理接口可用（仅确保可调用）
        clear_db_exists_cache();
    }
}
