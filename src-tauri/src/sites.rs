//! 站点模型、持久化（sites.json 原子写）与校验。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::constants::*;
use crate::error::AppError;
use crate::state::AppState;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Site {
    /// slug：^[a-z0-9-]{1,64}$，同时用于 vhost 文件名与 CLI 进程 id
    pub id: String,
    pub kind: SiteKind,
    pub name: String,
    /// 站点分组（用于站点列表分组筛选，留空为未分组）
    #[serde(default)]
    pub group: String,
    /// 绝对路径，必须存在且为目录
    pub root: PathBuf,
    /// ["myapp.test"]
    pub hosts: Vec<String>,
    /// kind = php 时必填
    pub php_version: Option<String>,
    /// 引擎监听端口（hosts 模式 = 引擎端口；端口模式 = 独立端口；CLI = 项目端口）
    pub listen_port: u16,
    pub address_mode: AddressMode,
    /// kind = webman 时存在
    pub cli: Option<CliProjectMeta>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 启用 HTTPS（首次使用自动生成自签名证书）
    #[serde(default)]
    pub https_enabled: bool,
    /// 强制 HTTPS：HTTP 访问自动跳转到 HTTPS（仅域名访问模式）
    #[serde(default)]
    pub force_https: bool,
    /// 伪静态预设：none / wordpress / laravel / thinkphp / codeigniter / yii2 / custom
    #[serde(default)]
    pub rewrite_preset: Option<String>,
    /// 伪静态自定义规则（preset = custom 时原样写入 vhost，按当前引擎语法）
    #[serde(default)]
    pub rewrite_custom: String,
    /// 高级配置：错误日志（<id>.error.log）
    #[serde(default = "default_true")]
    pub error_log: bool,
    /// 高级配置：访问日志（<id>.access.log）
    #[serde(default = "default_true")]
    pub access_log: bool,
    /// 高级配置：访问日志按天切分
    #[serde(default)]
    pub log_daily: bool,
    /// 高级配置：静态资源缓存（7 天）
    #[serde(default)]
    pub page_cache: bool,
    /// 高级配置：gzip 压缩
    #[serde(default = "default_true")]
    pub gzip: bool,
    /// 高级配置：目录索引（autoindex）
    #[serde(default)]
    pub autoindex: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn default_true() -> bool {
    true
}

/// 合法的伪静态预设 id。
pub const REWRITE_PRESETS: [&str; 7] = [
    "none",
    "wordpress",
    "laravel",
    "thinkphp",
    "codeigniter",
    "yii2",
    "custom",
];

pub fn normalize_rewrite_preset(v: Option<&str>) -> String {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) if REWRITE_PRESETS.contains(&p) => p.to_string(),
        _ => "none".to_string(),
    }
}

/// 读取站点生效的伪静态预设（缺省/非法值按 none）。
pub fn site_rewrite_preset(site: &Site) -> &str {
    match site.rewrite_preset.as_deref() {
        Some(p) if REWRITE_PRESETS.contains(&p) => p,
        _ => "none",
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SiteKind {
    Php,
    Static,
    Webman,
}

impl SiteKind {
    pub fn label(self) -> &'static str {
        match self {
            SiteKind::Php => "PHP",
            SiteKind::Static => "静态",
            SiteKind::Webman => "Webman",
        }
    }

    pub fn is_web(self) -> bool {
        matches!(self, SiteKind::Php | SiteKind::Static)
    }

    pub fn is_cli(self) -> bool {
        matches!(self, SiteKind::Webman)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AddressMode {
    Hosts,
    Port,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CliRuntimeChoice {
    #[default]
    Auto,
    PhpCli,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CliProjectMeta {
    /// "webman"
    pub framework: String,
    /// "workerman"
    pub driver: String,
    pub runtime: CliRuntimeChoice,
    /// 从项目配置解析
    pub port: u16,
    /// "windows.php" | "start.php"
    pub start_script: String,
    /// 运行使用的 PHP 版本
    pub php_version: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SiteInput {
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub group: Option<String>,
    pub root: Option<String>,
    pub hosts: Option<Vec<String>>,
    pub kind: SiteKind,
    pub php_version: Option<String>,
    pub address_mode: Option<AddressMode>,
    pub listen_port: Option<u16>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub https_enabled: Option<bool>,
    #[serde(default)]
    pub force_https: Option<bool>,
    #[serde(default)]
    pub rewrite_preset: Option<String>,
    #[serde(default)]
    pub rewrite_custom: Option<String>,
    #[serde(default)]
    pub error_log: Option<bool>,
    #[serde(default)]
    pub access_log: Option<bool>,
    #[serde(default)]
    pub log_daily: Option<bool>,
    #[serde(default)]
    pub page_cache: Option<bool>,
    #[serde(default)]
    pub gzip: Option<bool>,
    #[serde(default)]
    pub autoindex: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct SitePatch {
    pub name: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    pub root: Option<String>,
    pub hosts: Option<Vec<String>>,
    pub php_version: Option<String>,
    pub address_mode: Option<AddressMode>,
    pub listen_port: Option<u16>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub https_enabled: Option<bool>,
    #[serde(default)]
    pub force_https: Option<bool>,
    pub kind: Option<SiteKind>,
    #[serde(default)]
    pub rewrite_preset: Option<String>,
    #[serde(default)]
    pub rewrite_custom: Option<String>,
    #[serde(default)]
    pub error_log: Option<bool>,
    #[serde(default)]
    pub access_log: Option<bool>,
    #[serde(default)]
    pub log_daily: Option<bool>,
    #[serde(default)]
    pub page_cache: Option<bool>,
    #[serde(default)]
    pub gzip: Option<bool>,
    #[serde(default)]
    pub autoindex: Option<bool>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SiteStore {
    pub sites: Vec<Site>,
}

pub fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 站点分组名规整：去首尾空白、去掉控制字符、最多 30 个字符。
pub fn normalize_group(raw: Option<&str>) -> String {
    raw.unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(30)
        .collect()
}

fn slug_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9-]{1,64}$").unwrap())
}

fn host_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9-]+)+$").unwrap())
}

/// 合法站点域名：小写主机名（至少含一个点）或 `localhost`。
/// 内置默认站点使用 `localhost`（DEFAULT_SITE_HOSTS），故 localhost 必须视为合法。
pub fn is_valid_host(h: &str) -> bool {
    h == "localhost" || host_re().is_match(h)
}

pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.truncate(64);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "site".to_string()
    } else {
        out
    }
}

/// 反序列化并迁移旧版数据：移除已下线的 Hyperf CLI 项目；
/// 旧的 Webman 协程运行时（swoole_cli / php_swow）统一回落为 PHP 直接运行。
fn parse_migrated(text: &str) -> Option<SiteStore> {
    let mut v = serde_json::from_str::<serde_json::Value>(text).ok()?;
    if let Some(arr) = v.get_mut("sites").and_then(|x| x.as_array_mut()) {
        arr.retain(|s| s.get("kind").and_then(|k| k.as_str()) != Some("hyperf"));
        for s in arr.iter_mut() {
            let Some(cli) = s.get_mut("cli").and_then(|c| c.as_object_mut()) else {
                continue;
            };
            let rt = cli
                .get("runtime")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string();
            if rt == "swoole_cli" || rt == "php_swow" {
                cli.insert("runtime".into(), serde_json::json!("php_cli"));
                cli.insert("framework".into(), serde_json::json!("webman"));
                cli.insert("driver".into(), serde_json::json!("workerman"));
                if cli.get("start_script").and_then(|x| x.as_str()) == Some("bin/hyperf.php") {
                    cli.insert("start_script".into(), serde_json::json!("windows.php"));
                }
            }
        }
    }
    serde_json::from_value(v).ok()
}

/// 从 JSON 文本解析站点库（含旧版数据迁移）；供备份恢复严格校验使用（不回落默认值）。
pub fn parse_store(text: &str) -> Option<SiteStore> {
    parse_migrated(text)
}

impl SiteStore {
    pub fn load(path: &Path) -> SiteStore {
        let parse = |p: &Path| -> Option<SiteStore> {
            let text = std::fs::read_to_string(p).ok()?;
            parse_migrated(&text)
        };
        if let Some(s) = parse(path) {
            return s;
        }
        // 损坏：尝试 .bak
        let bak = path.with_extension("json.bak");
        if let Some(s) = parse(&bak) {
            let _ = std::fs::copy(&bak, path);
            return s;
        }
        SiteStore::default()
    }

    /// 原子写：临时文件 + rename；覆盖前保留 .bak。
    pub fn save(&self, path: &Path) -> Result<(), AppError> {
        crate::state::atomic_write_json(path, self)
    }

    pub fn list(&self) -> &[Site] {
        &self.sites
    }

    pub fn get(&self, id: &str) -> Option<&Site> {
        self.sites.iter().find(|s| s.id == id)
    }

    pub fn insert(&mut self, site: Site) {
        self.sites.push(site);
    }

    pub fn update(&mut self, site: Site) -> bool {
        if let Some(slot) = self.sites.iter_mut().find(|s| s.id == site.id) {
            *slot = site;
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<Site> {
        let idx = self.sites.iter().position(|s| s.id == id)?;
        Some(self.sites.remove(idx))
    }
}

pub fn next_free_port(state: &AppState) -> u16 {
    let settings = state.settings.read().clone();
    let sites = state.sites.read().clone();
    let mut used: Vec<u16> = vec![
        settings.engine_http_port,
        settings.engine_https_port,
        settings.mysql_port,
        settings.mariadb_port,
        settings.redis_port,
    ];
    used.extend(PHP_VERSIONS.iter().map(|(_, p)| *p));
    for s in sites.sites.iter() {
        if s.kind.is_web() && s.address_mode == AddressMode::Port {
            used.push(s.listen_port);
        }
        if let Some(cli) = &s.cli {
            used.push(cli.port);
        }
    }
    let mut p = PORT_MODE_BASE_PORT;
    while used.contains(&p) {
        p += 1;
    }
    p
}

fn normalize_hosts(hosts: Option<Vec<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in hosts.unwrap_or_default() {
        let h = h.trim().to_lowercase();
        if !h.is_empty() && !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

/// 创建流程：由 `SiteInput` 规范化出 `Site`（校验由 `validate` 完成）。
pub fn build_from_input(state: &AppState, input: SiteInput) -> Result<Site, AppError> {
    if input.name.trim().is_empty() {
        return Err(AppError::runtime("站点名称不能为空"));
    }
    let settings = state.settings.read().clone();
    let existing_ids: Vec<String> = state
        .sites
        .read()
        .list()
        .iter()
        .map(|s| s.id.clone())
        .collect();

    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let id = raw.to_lowercase();
            if existing_ids.contains(&id) {
                return Err(AppError::runtime(format!("站点 id 已存在：{id}")));
            }
            id
        }
        None => {
            let base = slugify(&input.name);
            let mut candidate = base.clone();
            let mut n = 2;
            while existing_ids.contains(&candidate) {
                candidate = format!("{base}-{n}");
                n += 1;
            }
            candidate
        }
    };

    let address_mode = input.address_mode.unwrap_or(AddressMode::Hosts);
    let mut hosts = normalize_hosts(input.hosts);
    if input.kind.is_web() && address_mode == AddressMode::Hosts && hosts.is_empty() {
        hosts.push(format!("{id}.test"));
    }
    if input.kind.is_cli() {
        hosts.clear();
    }

    let listen_port = match input.kind {
        SiteKind::Php | SiteKind::Static => match address_mode {
            AddressMode::Hosts => settings.engine_http_port,
            AddressMode::Port => input.listen_port.unwrap_or_else(|| next_free_port(state)),
        },
        SiteKind::Webman => settings.engine_http_port,
    };

    let root = match input
        .root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(p) => PathBuf::from(p),
        None => {
            let p = state.paths.data.join("www").join(&id);
            std::fs::create_dir_all(&p).map_err(|e| AppError::io(&p, e))?;
            p
        }
    };

    let php_version = match input.kind {
        SiteKind::Php => Some(
            input
                .php_version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| settings.default_php.clone()),
        ),
        SiteKind::Static => None,
        _ => None,
    };

    let https_enabled = input.kind.is_web() && input.https_enabled.unwrap_or(false);
    let force_https =
        https_enabled && address_mode == AddressMode::Hosts && input.force_https.unwrap_or(false);
    let now = now_string();
    Ok(Site {
        id,
        kind: input.kind,
        name: input.name.trim().to_string(),
        group: normalize_group(input.group.as_deref()),
        root,
        hosts,
        php_version,
        listen_port,
        address_mode,
        cli: None,
        enabled: input.enabled.unwrap_or(true),
        https_enabled,
        force_https,
        rewrite_preset: Some(normalize_rewrite_preset(input.rewrite_preset.as_deref())),
        rewrite_custom: input.rewrite_custom.unwrap_or_default(),
        error_log: input.error_log.unwrap_or(true),
        access_log: input.access_log.unwrap_or(true),
        log_daily: input.log_daily.unwrap_or(false),
        page_cache: input.page_cache.unwrap_or(false),
        gzip: input.gzip.unwrap_or(true),
        autoindex: input.autoindex.unwrap_or(false),
        created_at: now.clone(),
        updated_at: now,
    })
}

/// 更新流程：把 `SitePatch` 合并到已有站点。
pub fn apply_patch(state: &AppState, current: &Site, patch: SitePatch) -> Result<Site, AppError> {
    let mut site = current.clone();
    let settings = state.settings.read().clone();
    if let Some(name) = patch.name {
        if name.trim().is_empty() {
            return Err(AppError::runtime("站点名称不能为空"));
        }
        site.name = name.trim().to_string();
    }
    if let Some(group) = patch.group {
        site.group = normalize_group(Some(&group));
    }
    if let Some(root) = patch.root {
        let root = root.trim();
        if !root.is_empty() {
            site.root = PathBuf::from(root);
        }
    }
    if let Some(kind) = patch.kind {
        if kind.is_cli() != site.kind.is_cli() {
            return Err(AppError::runtime(
                "不能通过编辑在 Web 站点与 CLI 项目之间转换",
            ));
        }
        if site.kind.is_web() {
            site.kind = kind;
            if kind == SiteKind::Static {
                site.php_version = None;
            } else if site.php_version.is_none() {
                site.php_version = Some(settings.default_php.clone());
            }
        }
    }
    if let Some(php_version) = patch.php_version {
        if site.kind == SiteKind::Php {
            let v = php_version.trim().to_string();
            if !v.is_empty() {
                site.php_version = Some(v);
            }
        }
    }
    if let Some(mode) = patch.address_mode {
        if site.kind.is_web() {
            site.address_mode = mode;
        }
    }
    if let Some(hosts) = patch.hosts {
        if site.kind.is_web() {
            site.hosts = normalize_hosts(Some(hosts));
        }
    }
    if let Some(enabled) = patch.enabled {
        site.enabled = enabled;
    }
    if let Some(v) = patch.https_enabled {
        site.https_enabled = v && site.kind.is_web();
    }
    if let Some(v) = patch.force_https {
        site.force_https = v;
    }
    if site.kind.is_web() {
        match site.address_mode {
            AddressMode::Hosts => {
                site.listen_port = settings.engine_http_port;
                if site.hosts.is_empty() {
                    site.hosts.push(format!("{}.test", site.id));
                }
            }
            AddressMode::Port => {
                let cur_is_port = current.address_mode == AddressMode::Port;
                let wanted = patch.listen_port.or(if cur_is_port {
                    Some(current.listen_port)
                } else {
                    None
                });
                site.listen_port = match wanted {
                    Some(p) if p != 0 => p,
                    _ => next_free_port(state),
                };
            }
        }
    }
    if site.kind.is_cli() {
        site.hosts.clear();
        site.address_mode = AddressMode::Port;
    }
    if !site.kind.is_web() {
        site.https_enabled = false;
    }
    if !site.https_enabled || site.address_mode != AddressMode::Hosts {
        site.force_https = false;
    }
    if let Some(preset) = patch.rewrite_preset {
        let p = preset.trim();
        if !REWRITE_PRESETS.contains(&p) {
            return Err(AppError::runtime(format!("不支持的伪静态预设：{p}")));
        }
        site.rewrite_preset = Some(p.to_string());
    }
    if let Some(custom) = patch.rewrite_custom {
        if custom.len() > 20_000 {
            return Err(AppError::runtime("自定义伪静态规则过长（上限 20000 字符）"));
        }
        site.rewrite_custom = custom;
    }
    if let Some(v) = patch.error_log {
        site.error_log = v;
    }
    if let Some(v) = patch.access_log {
        site.access_log = v;
    }
    if let Some(v) = patch.log_daily {
        site.log_daily = v;
    }
    if let Some(v) = patch.page_cache {
        site.page_cache = v;
    }
    if let Some(v) = patch.gzip {
        site.gzip = v;
    }
    if let Some(v) = patch.autoindex {
        site.autoindex = v;
    }
    site.updated_at = now_string();
    Ok(site)
}

/// 站点校验（8.8 + 边界规则）。内置站点跳过 PHP 已安装检查（卸载后仍保留）。
pub fn validate(site: &Site, state: &AppState) -> Result<(), AppError> {
    let builtin = site.id == DEFAULT_SITE_ID || site.id == PHPMYADMIN_SITE_ID;
    if !builtin && !slug_re().is_match(&site.id) {
        return Err(AppError::runtime("站点 id 必须匹配 ^[a-z0-9-]{1,64}$"));
    }
    if site.name.trim().is_empty() {
        return Err(AppError::runtime("站点名称不能为空"));
    }
    if !site.root.is_absolute() {
        return Err(AppError::runtime(format!(
            "站点根目录必须是绝对路径：{}",
            site.root.display()
        )));
    }
    if !site.root.is_dir() {
        return Err(AppError::runtime(format!(
            "站点根目录不存在或不是目录：{}",
            site.root.display()
        )));
    }
    for h in &site.hosts {
        if !is_valid_host(h) {
            return Err(AppError::runtime(format!(
                "非法域名：{h}（示例：myapp.test）"
            )));
        }
    }
    let dup = state
        .sites
        .read()
        .list()
        .iter()
        .any(|s| s.id != site.id && s.hosts.iter().any(|h| site.hosts.contains(h)));
    if dup {
        return Err(AppError::runtime("域名已被其它站点使用"));
    }

    match site.kind {
        SiteKind::Php => {
            let v = site.php_version.as_deref().unwrap_or("");
            if v.is_empty() {
                return Err(AppError::runtime("PHP 站点必须指定 php_version"));
            }
            if !builtin && !state.is_php_installed(v) {
                return Err(AppError::runtime(format!(
                    "PHP {v} 未安装，请先在「运行时」安装"
                )));
            }
            if site.address_mode == AddressMode::Hosts && site.hosts.is_empty() {
                return Err(AppError::runtime("hosts 模式至少需要一个域名"));
            }
        }
        SiteKind::Static => {
            if site.php_version.is_some() {
                return Err(AppError::runtime("静态站点不应设置 php_version"));
            }
            if site.address_mode == AddressMode::Hosts && site.hosts.is_empty() {
                return Err(AppError::runtime("hosts 模式至少需要一个域名"));
            }
        }
        SiteKind::Webman => {
            let Some(cli) = &site.cli else {
                return Err(AppError::runtime("CLI 项目缺少 cli 元数据"));
            };
            if !site.hosts.is_empty() {
                return Err(AppError::runtime(
                    "Webman 项目自带 HTTP 服务，不生成 vhost，hosts 必须为空",
                ));
            }
            if cli.port == 0 {
                return Err(AppError::runtime("CLI 项目端口无效"));
            }
            let v = site.php_version.as_deref().unwrap_or("");
            if v.is_empty() {
                return Err(AppError::runtime("CLI 项目需要选择 PHP 版本"));
            }
            if !state.is_php_installed(v) {
                return Err(AppError::runtime(format!(
                    "PHP {v} 未安装，请先在「运行时」安装"
                )));
            }
        }
    }

    if site.kind.is_web() {
        let settings = state.settings.read();
        if site.address_mode == AddressMode::Port {
            if site.listen_port < 1024 {
                return Err(AppError::runtime("端口模式站点端口需 >= 1024"));
            }
            if site.listen_port == settings.engine_http_port {
                return Err(AppError::runtime("端口模式站点端口不能与引擎端口相同"));
            }
            if PHP_VERSIONS.iter().any(|(_, p)| *p == site.listen_port) {
                return Err(AppError::runtime(
                    "端口不能落在 PHP FastCGI 端口段（9056 / 9070–9074 / 9081–9086）",
                ));
            }
            if [
                settings.mysql_port,
                settings.mariadb_port,
                settings.redis_port,
            ]
            .contains(&site.listen_port)
            {
                return Err(AppError::runtime("端口不能与数据库/缓存端口冲突"));
            }
            let used = state.sites.read().list().iter().any(|s| {
                s.id != site.id
                    && s.kind.is_web()
                    && s.address_mode == AddressMode::Port
                    && s.listen_port == site.listen_port
            });
            if used {
                return Err(AppError::runtime(format!(
                    "端口 {} 已被其它站点使用",
                    site.listen_port
                )));
            }
        }
    }
    Ok(())
}

/// 站点访问地址（默认 HTTPS 端口 443；如需自定义 HTTPS 端口用 `site_url_with_https_port`）。
pub fn site_url(site: &Site) -> String {
    site_url_with_https_port(site, DEFAULT_HTTPS_PORT)
}

pub const DEFAULT_HTTPS_PORT: u16 = 443;

pub fn site_url_with_https_port(site: &Site, https_port: u16) -> String {
    match site.kind {
        SiteKind::Webman => {
            let port = site
                .cli
                .as_ref()
                .map(|c| c.port)
                .unwrap_or(site.listen_port);
            format!("http://127.0.0.1:{port}/")
        }
        _ => {
            let scheme = if site.https_enabled { "https" } else { "http" };
            match site.address_mode {
                AddressMode::Port => format!("{scheme}://127.0.0.1:{}/", site.listen_port),
                AddressMode::Hosts => {
                    let host = site
                        .hosts
                        .first()
                        .cloned()
                        .unwrap_or_else(|| format!("{}.test", site.id));
                    let port = if site.https_enabled {
                        https_port
                    } else {
                        site.listen_port
                    };
                    let default_port = if site.https_enabled { 443 } else { 80 };
                    if port == default_port {
                        format!("{scheme}://{host}/")
                    } else {
                        format!("{scheme}://{host}:{port}/")
                    }
                }
            }
        }
    }
}

/// 需要写入 hosts 的条目：启用的 hosts 模式 Web 站点。
pub fn hosts_entries(state: &AppState) -> Vec<crate::hosts::HostsEntry> {
    let mut out = Vec::new();
    for s in state.sites.read().list() {
        if s.kind.is_web() && s.enabled && s.address_mode == AddressMode::Hosts {
            for h in &s.hosts {
                let e = crate::hosts::HostsEntry {
                    ip: "127.0.0.1".to_string(),
                    host: h.clone(),
                };
                if !out.contains(&e) {
                    out.push(e);
                }
            }
        }
    }
    out
}

/// 首次启动创建内置站点（default）；已存在则不重复创建。
pub fn ensure_builtin_sites(state: &AppState) -> Result<(), AppError> {
    let settings = state.settings.read().clone();
    let now = now_string();
    let mut store = state.sites.write();
    let mut changed = false;

    // 默认站点
    if store.get(DEFAULT_SITE_ID).is_none() {
        let root = state.paths.data.join("www").join("default");
        std::fs::create_dir_all(&root).map_err(|e| AppError::io(&root, e))?;
        let idx_php = root.join("index.php");
        if !idx_php.exists() {
            std::fs::write(&idx_php, DEFAULT_INDEX_PHP).map_err(|e| AppError::io(&idx_php, e))?;
        }
        let idx_html = root.join("index.html");
        if !idx_html.exists() {
            std::fs::write(&idx_html, DEFAULT_INDEX_HTML)
                .map_err(|e| AppError::io(&idx_html, e))?;
        }
        store.insert(Site {
            id: DEFAULT_SITE_ID.to_string(),
            kind: SiteKind::Php,
            name: "默认站点".to_string(),
            group: String::new(),
            root,
            hosts: DEFAULT_SITE_HOSTS.iter().map(|s| s.to_string()).collect(),
            php_version: Some(settings.default_php.clone()),
            listen_port: settings.engine_http_port,
            address_mode: AddressMode::Hosts,
            cli: None,
            enabled: true,
            https_enabled: false,
            force_https: false,
            rewrite_preset: Some("none".to_string()),
            rewrite_custom: String::new(),
            error_log: true,
            access_log: true,
            log_daily: false,
            page_cache: false,
            gzip: true,
            autoindex: false,
            created_at: now.clone(),
            updated_at: now.clone(),
        });
        changed = true;
    }

    if changed {
        store.save(&state.paths.state.join("sites.json"))?;
    }
    Ok(())
}

/// 引擎端口变更后同步所有 hosts 模式站点的 listen_port。
pub fn sync_listen_ports(state: &AppState) -> Result<(), AppError> {
    let engine_port = state.settings.read().engine_http_port;
    let mut store = state.sites.write();
    let mut changed = false;
    for s in store.sites.iter_mut() {
        if s.kind.is_web() && s.address_mode == AddressMode::Hosts && s.listen_port != engine_port {
            s.listen_port = engine_port;
            s.updated_at = now_string();
            changed = true;
        }
    }
    if changed {
        store.save(&state.paths.state.join("sites.json"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_host_allows_localhost_and_standard_domains() {
        assert!(is_valid_host("localhost"));
        assert!(is_valid_host("myapp.test"));
        assert!(is_valid_host("phpmyadmin.phpdevo.test"));
        assert!(is_valid_host("a-b.c-d.test"));
        assert!(!is_valid_host("Localhost"));
        assert!(!is_valid_host("bad_host.test"));
        assert!(!is_valid_host(".test"));
        assert!(!is_valid_host("test"));
    }

    #[test]
    fn slugify_rules() {
        assert_eq!(slugify("My App!"), "my-app");
        assert_eq!(slugify("  "), "site");
        assert_eq!(slugify("中文名"), "site");
        assert_eq!(slugify("a--b__c"), "a-b-c");
        assert!(slugify(&"x".repeat(100)).len() <= 64);
    }

    #[test]
    fn group_normalization_trims_and_limits() {
        assert_eq!(normalize_group(None), "");
        assert_eq!(normalize_group(Some("  公司项目  ")), "公司项目");
        assert_eq!(normalize_group(Some("a\nb\tc")), "abc");
        assert_eq!(normalize_group(Some(&"组".repeat(40))).chars().count(), 30);
    }

    #[test]
    fn site_url_rules() {
        let mk = |kind, mode, port, hosts: Vec<&str>, cli_port: Option<u16>| Site {
            id: "a".into(),
            kind,
            name: "A".into(),
            group: String::new(),
            root: PathBuf::from("C:/x"),
            hosts: hosts.into_iter().map(String::from).collect(),
            php_version: None,
            listen_port: port,
            address_mode: mode,
            cli: cli_port.map(|p| CliProjectMeta {
                framework: "webman".into(),
                driver: "workerman".into(),
                runtime: CliRuntimeChoice::PhpCli,
                port: p,
                start_script: "windows.php".into(),
                php_version: Some("8.3".into()),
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
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(
            site_url(&mk(
                SiteKind::Php,
                AddressMode::Hosts,
                80,
                vec!["a.test"],
                None
            )),
            "http://a.test/"
        );
        assert_eq!(
            site_url(&mk(
                SiteKind::Php,
                AddressMode::Hosts,
                8088,
                vec!["a.test"],
                None
            )),
            "http://a.test:8088/"
        );
        assert_eq!(
            site_url(&mk(SiteKind::Static, AddressMode::Port, 8081, vec![], None)),
            "http://127.0.0.1:8081/"
        );
        assert_eq!(
            site_url(&mk(
                SiteKind::Webman,
                AddressMode::Port,
                8787,
                vec![],
                Some(8787)
            )),
            "http://127.0.0.1:8787/"
        );
        let mut https_site = mk(SiteKind::Php, AddressMode::Hosts, 80, vec!["a.test"], None);
        https_site.https_enabled = true;
        assert_eq!(site_url(&https_site), "https://a.test/");
        assert_eq!(
            site_url_with_https_port(&https_site, 8443),
            "https://a.test:8443/"
        );
        let mut https_port = mk(SiteKind::Static, AddressMode::Port, 8081, vec![], None);
        https_port.https_enabled = true;
        assert_eq!(site_url(&https_port), "https://127.0.0.1:8081/");
    }
}
