//! 全局状态：Paths（数据根目录解析）、Settings、InstalledMap、AppState。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use crate::constants::*;
use crate::downloader::manifest::Manifest;
use crate::engine::{EngineKind, EngineSlot};
use crate::error::AppError;
use crate::models::RecoveryReport;
use crate::sites::SiteStore;
use crate::supervisor::job::JobHandle;
use crate::supervisor::monitor::ProcEntry;
use crate::supervisor::ProcId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataRootMode {
    AppData,
    /// 发布构建（安装版）默认：数据目录、运行时与服务配置全部位于安装目录本身
    InstallDir,
    Portable,
    Custom(PathBuf),
}

impl DataRootMode {
    pub fn label(&self) -> &'static str {
        match self {
            DataRootMode::AppData => "appdata",
            DataRootMode::InstallDir => "install",
            DataRootMode::Portable => "portable",
            DataRootMode::Custom(_) => "custom",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
    pub runtime: PathBuf,
    pub servers: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub logs: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
}

fn dir_is_empty(p: &Path) -> bool {
    std::fs::read_dir(p)
        .map(|mut it| it.next().is_none())
        .unwrap_or(false)
}

/// MySQL / MariaDB 数据目录是否包含用户库（排除系统库与 InnoDB 临时对象）。
fn db_dir_has_user_dbs(p: &Path) -> bool {
    const SYS: [&str; 4] = ["mysql", "performance_schema", "sys", "information_schema"];
    std::fs::read_dir(p)
        .map(|rd| {
            rd.flatten().any(|e| {
                let path = e.path();
                if !path.is_dir() {
                    return false;
                }
                let name = e.file_name().to_string_lossy().to_lowercase();
                !name.is_empty() && !name.starts_with('#') && !SYS.contains(&name.as_str())
            })
        })
        .unwrap_or(false)
}

impl Paths {
    pub fn from_root(root: PathBuf) -> Self {
        Paths {
            runtime: root.join("runtime"),
            servers: root.join("servers"),
            config: root.join("config"),
            data: root.join("data"),
            logs: root.join("logs"),
            cache: root.join("cache"),
            state: root.join("state"),
            root,
        }
    }

    /// 解析数据根目录并校验（4.2：禁止包含空格与非 ASCII 字符）。
    pub fn resolve(mode: DataRootMode) -> Result<Paths, AppError> {
        let root = match &mode {
            DataRootMode::Portable => {
                let exe = std::env::current_exe().map_err(|e| AppError::io("current_exe", e))?;
                let dir = exe
                    .parent()
                    .ok_or_else(|| AppError::runtime("无法定位程序目录"))?;
                dir.join("data")
            }
            DataRootMode::InstallDir => {
                // 安装版：root 即安装目录，data/ runtime/ servers/ config/ logs/ state/ cache/ 都在安装目录下
                let exe = std::env::current_exe().map_err(|e| AppError::io("current_exe", e))?;
                exe.parent()
                    .ok_or_else(|| AppError::runtime("无法定位程序目录"))?
                    .to_path_buf()
            }
            DataRootMode::Custom(p) => {
                if !p.is_absolute() {
                    return Err(AppError::runtime(format!(
                        "--data-dir 必须是绝对路径：{}",
                        p.display()
                    )));
                }
                p.clone()
            }
            DataRootMode::AppData => appdata_root(),
        };
        let root = dunce::canonicalize(&root).unwrap_or(root);
        let s = root.to_string_lossy();
        let bad = s.is_empty() || !s.bytes().all(|b| (0x21..=0x7E).contains(&b));
        if bad {
            let msg = match mode {
                DataRootMode::AppData => format!(
                    "默认数据目录包含空格或非 ASCII 字符：{s}\n\n这通常是 Windows 用户名含中文或空格导致的，部分运行时（php-cgi-spawner、MySQL 等）无法在此路径下工作。\n\n请改用便携模式：\n  1. 将 phpdevo.exe 放到纯英文、无空格的目录（例如 D:\\phpdevo）\n  2. 在该目录创建空文件 portable.flag（或使用启动参数 --data-dir D:\\phpdevo\\data）\n  3. 重新启动 PHPDevo"
                ),
                DataRootMode::InstallDir => format!(
                    "安装目录不能包含空格或非 ASCII 字符：{s}\n\nPHPDevo 的数据目录、运行时与服务配置都位于安装目录下，部分运行时（php-cgi-spawner、MySQL 等）无法在含空格或中文的路径下工作。\n\n请重新安装到纯英文、无空格的目录（例如 D:\\PHPDevo），或使用启动参数 --data-dir 指向合法目录。"
                ),
                DataRootMode::Portable => format!(
                    "便携目录不能包含空格或非 ASCII 字符：{s}\n\n请将程序放到纯英文、无空格的目录（例如 D:\\phpdevo），或使用 --data-dir 指向合法目录。"
                ),
                DataRootMode::Custom(_) => format!(
                    "数据目录路径不能包含空格或非 ASCII 字符：{s}\n\n请将程序放到纯英文、无空格的目录（例如 D:\\phpdevo），或使用 --data-dir 指向合法目录。"
                ),
            };
            return Err(AppError::runtime(msg));
        }
        Ok(Paths::from_root(root))
    }

    pub fn php_dir(&self, ver: &str) -> PathBuf {
        self.runtime.join("php").join(ver)
    }
    pub fn php_exe(&self, ver: &str) -> PathBuf {
        self.php_dir(ver).join("php.exe")
    }
    pub fn php_cgi_exe(&self, ver: &str) -> PathBuf {
        self.php_dir(ver).join("php-cgi.exe")
    }
    pub fn php_ini(&self, ver: &str) -> PathBuf {
        self.config.join("php").join(ver).join("php.ini")
    }
    pub fn nginx_prefix(&self) -> PathBuf {
        self.servers.join("nginx")
    }
    pub fn nginx_exe(&self) -> PathBuf {
        self.runtime.join("nginx").join("nginx.exe")
    }
    pub fn nginx_config_dir(&self) -> PathBuf {
        self.config.join("nginx")
    }
    pub fn apache_root(&self) -> PathBuf {
        self.runtime.join("apache")
    }
    pub fn apache_exe(&self) -> PathBuf {
        self.apache_root().join("bin").join("httpd.exe")
    }
    pub fn apache_logs(&self) -> PathBuf {
        self.apache_root().join("logs")
    }
    pub fn apache_conf(&self) -> PathBuf {
        self.config.join("apache").join("httpd.conf")
    }
    pub fn apache_vhosts(&self) -> PathBuf {
        self.config
            .join("apache")
            .join("conf")
            .join("extra")
            .join("httpd-vhosts.conf")
    }
    pub fn mysql_bin(&self, name: &str) -> PathBuf {
        self.runtime.join("mysql").join("bin").join(name)
    }
    pub fn mariadb_bin(&self, name: &str) -> PathBuf {
        self.runtime.join("mariadb").join("bin").join(name)
    }
    pub fn redis_bin(&self, name: &str) -> PathBuf {
        self.runtime.join("redis").join(name)
    }
    pub fn spawner_exe(&self) -> PathBuf {
        self.runtime
            .join("php-cgi-spawner")
            .join("php-cgi-spawner.exe")
    }
    pub fn composer_phar(&self) -> PathBuf {
        self.data
            .join("tools")
            .join("composer")
            .join("composer.phar")
    }
    pub fn phpmyadmin_dir(&self) -> PathBuf {
        self.data.join("tools").join("phpmyadmin-5.2")
    }
    pub fn phpmyadmin_config(&self) -> PathBuf {
        self.phpmyadmin_dir().join("config.inc.php")
    }
    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }
    pub fn nssm_exe(&self) -> PathBuf {
        self.runtime.join("nssm").join("win64").join("nssm.exe")
    }
    pub fn vcredist_exe(&self) -> PathBuf {
        self.runtime.join("vcredist").join("vc_redist.x64.exe")
    }
    pub fn site_conf(&self, id: &str) -> PathBuf {
        self.config
            .join("nginx")
            .join("conf.d")
            .join("sites")
            .join(format!("{id}.conf"))
    }
    pub fn mysql_ini(&self) -> PathBuf {
        self.config.join("mysql").join("my.ini")
    }
    pub fn mariadb_ini(&self) -> PathBuf {
        self.config.join("mariadb").join("my.ini")
    }
    pub fn redis_conf(&self) -> PathBuf {
        self.config.join("redis").join("redis.conf")
    }
    pub fn composer_bat(&self) -> PathBuf {
        self.config.join("composer").join("composer.bat")
    }
    pub fn settings_path(&self) -> PathBuf {
        self.state.join("settings.json")
    }
    /// 用户自定义（手工编辑）配置文件锁定列表，避免自动渲染覆盖。
    pub fn custom_configs_path(&self) -> PathBuf {
        self.state.join("custom-configs.json")
    }
    /// MySQL 数据目录：按版本区分（`data/mysql-8.4` / `data/mysql-5.7`）。
    pub fn mysql_data_dir(&self, variant: &str) -> PathBuf {
        if variant == "5.7" {
            self.data.join("mysql-5.7")
        } else {
            self.data.join("mysql-8.4")
        }
    }
    /// MariaDB 数据目录（带版本号，区分多版本）。
    pub fn mariadb_data_dir(&self) -> PathBuf {
        self.data.join("mariadb-11.8")
    }
    /// Redis 数据目录（带版本号，区分多版本）。
    pub fn redis_data_dir(&self) -> PathBuf {
        self.data.join("redis-8.12")
    }
    /// 升级迁移：把旧版无版本号的数据目录改名为带版本号目录（保留原数据）。
    /// - 新目录不存在或为空目录：直接改名；
    /// - 新目录是刚初始化出来的空库（仅系统表）而旧目录含用户库：把新目录备份为 `*.empty-bak-<日期>` 后以旧目录为准；
    /// - 新目录已有用户数据：不覆盖（保留旧目录，避免覆盖用户新数据）。
    pub fn migrate_legacy_data_dirs(&self) {
        let pairs = [
            (self.data.join("mysql"), self.data.join("mysql-8.4"), true),
            (
                self.data.join("mariadb"),
                self.data.join("mariadb-11.8"),
                true,
            ),
            (self.data.join("redis"), self.data.join("redis-8.12"), false),
            (
                self.data.join("tools").join("phpmyadmin"),
                self.data.join("tools").join("phpmyadmin-5.2"),
                false,
            ),
        ];
        for (old, new, db_like) in pairs {
            if !old.is_dir() {
                continue;
            }
            if !new.exists() {
                // 直接改名
            } else if dir_is_empty(&new) {
                let _ = std::fs::remove_dir(&new);
            } else if db_like && db_dir_has_user_dbs(&old) && !db_dir_has_user_dbs(&new) {
                // 新目录只是初始化的系统库空壳：备份后以旧目录为准，避免用户库“消失”
                let leaf = new
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "data".to_string());
                let stamp = chrono::Local::now().format("%Y%m%d").to_string();
                let base = format!("{leaf}.empty-bak-{stamp}");
                let mut bak = new.with_file_name(&base);
                let mut n = 2;
                while bak.exists() {
                    bak = new.with_file_name(format!("{base}-{n}"));
                    n += 1;
                }
                if std::fs::rename(&new, &bak).is_err() {
                    continue;
                }
            } else {
                continue;
            }
            if let Some(parent) = new.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::rename(&old, &new);
        }
    }
    pub fn sites_path(&self) -> PathBuf {
        self.state.join("sites.json")
    }
    pub fn installed_path(&self) -> PathBuf {
        self.state.join("runtime-installed.json")
    }
    pub fn recovery_path(&self) -> PathBuf {
        self.state.join(RECOVERY_FILE)
    }
    pub fn hosts_backup_dir(&self) -> PathBuf {
        self.state.join("hosts-backup")
    }
    /// B3 备份归档目录（`<ROOT>/backups`）。
    pub fn backup_dir(&self) -> PathBuf {
        self.root.join("backups")
    }
}

pub fn appdata_root() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join(APP_IDENTIFIER);
        }
    }
    let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\Public".to_string());
    PathBuf::from(profile)
        .join("AppData")
        .join("Roaming")
        .join(APP_IDENTIFIER)
}

/// 解析启动参数：`--data-dir <path>` > `portable.flag` > 发布构建默认（数据根 = 安装目录）> 应用数据模式。
///
/// - 发布构建（安装版 / 便携 exe）：数据目录、运行时、服务配置全部落在程序所在目录，
///   不再写入 C 盘 `%APPDATA%`；若安装目录不可写（如受保护的 Program Files）则回退应用数据模式。
/// - 调试构建（`cargo build` / `tauri dev`）：保持应用数据模式，避免污染 `target/debug`；
///   调试时如需便携布局，在 exe 旁放 `portable.flag`（root = `<exe_dir>\data`）。
pub fn detect_data_root_mode(args: &[String]) -> DataRootMode {
    if let Some(i) = args.iter().position(|a| a == "--data-dir") {
        if let Some(p) = args.get(i + 1) {
            return DataRootMode::Custom(PathBuf::from(p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join(PORTABLE_FLAG).is_file() {
                return DataRootMode::Portable;
            }
            if !cfg!(debug_assertions) && ensure_writable_dir(dir) {
                return DataRootMode::InstallDir;
            }
        }
    }
    DataRootMode::AppData
}

/// 目录可写探测：先确保目录存在，再写入并删除探针文件。
fn ensure_writable_dir(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".phpdevo-write-probe");
    match std::fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
#[derive(Default)]
pub struct AutoStartSettings {
    pub mysql: bool,
    pub mariadb: bool,
    pub redis: bool,
    pub cli_projects: bool,
}

impl AutoStartSettings {
    /// 全部自启（一键启动时启动已安装的 MySQL / MariaDB / Redis / CLI 项目）。
    pub fn all() -> Self {
        Self {
            mysql: true,
            mariadb: true,
            redis: true,
            cli_projects: true,
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.mysql || self.mariadb || self.redis || self.cli_projects
    }
}

fn default_true_bool() -> bool {
    true
}

fn default_composer_mirror() -> String {
    crate::scaffold::catalog::MIRROR_AUTO.to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_php: String,
    pub engine: EngineKind,
    pub engine_http_port: u16,
    pub engine_https_port: u16,
    pub mysql_port: u16,
    pub mariadb_port: u16,
    pub redis_port: u16,
    pub auto_start: AutoStartSettings,
    /// 是否已完成「一键启动默认全部自启」迁移（旧版本保存的默认值为全 false，导致一键启动不启数据库）
    /// 注意：字段级 default=false（旧文件缺该字段时触发迁移）；Settings::default() 为全新安装设为 true。
    #[serde(default)]
    pub auto_start_migrated: bool,
    pub hosts_auto_sync: bool,
    /// 是否已完成「hosts 自动同步默认开启」迁移（旧版默认 false → 升级后开启一次；之后手动关闭不再覆盖）
    #[serde(default)]
    pub hosts_auto_sync_migrated: bool,
    /// 关闭主窗口时最小化到系统托盘（默认开启；关闭后关闭窗口即退出程序）
    #[serde(default = "default_true_bool")]
    pub close_to_tray: bool,
    pub php_fcgi_children: String,
    /// php.ini [core] 用户覆盖项（key → value）
    pub php_ini_overrides: BTreeMap<String, String>,
    /// 每版本额外启用的扩展：version → (ext → enabled)
    pub php_extensions: BTreeMap<String, BTreeMap<String, bool>>,
    pub db_root_password: String,
    /// 命令行（终端）使用的 PHP 版本；空字符串表示自动选择最高已安装版本
    #[serde(default)]
    pub cli_php_version: String,
    /// 用户自定义下载源：key 为 `<runtime_id>:<variant_key>`（如 `php:8.3`），value 为完整 https 下载地址。
    /// 未配置的运行时使用内置清单地址；自定义地址仍按清单中的官方 SHA-256 校验。
    #[serde(default)]
    pub download_sources: BTreeMap<String, String>,
    /// B6 创建框架项目时 Composer 镜像源：auto（默认，腾讯云→阿里云→官方回退）/ aliyun / tencent / official
    #[serde(default = "default_composer_mirror")]
    pub composer_mirror: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_php: DEFAULT_PHP_VERSION.to_string(),
            engine: EngineKind::Nginx,
            engine_http_port: DEFAULT_ENGINE_HTTP_PORT,
            engine_https_port: DEFAULT_ENGINE_HTTPS_PORT,
            mysql_port: DEFAULT_MYSQL_PORT,
            mariadb_port: DEFAULT_MARIADB_PORT,
            redis_port: DEFAULT_REDIS_PORT,
            auto_start: AutoStartSettings::all(),
            auto_start_migrated: true,
            hosts_auto_sync: true,
            hosts_auto_sync_migrated: true,
            close_to_tray: true,
            php_fcgi_children: DEFAULT_PHP_FCGI_CHILDREN.to_string(),
            php_ini_overrides: BTreeMap::new(),
            php_extensions: BTreeMap::new(),
            db_root_password: DEFAULT_DB_ROOT_PASSWORD.to_string(),
            cli_php_version: String::new(),
            download_sources: BTreeMap::new(),
            composer_mirror: default_composer_mirror(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SettingsPatch {
    pub default_php: Option<String>,
    pub engine: Option<EngineKind>,
    pub engine_http_port: Option<u16>,
    pub engine_https_port: Option<u16>,
    pub mysql_port: Option<u16>,
    pub mariadb_port: Option<u16>,
    pub redis_port: Option<u16>,
    pub auto_start: Option<AutoStartSettings>,
    pub hosts_auto_sync: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub php_fcgi_children: Option<String>,
    pub php_ini_overrides: Option<BTreeMap<String, String>>,
    pub db_root_password: Option<String>,
    pub cli_php_version: Option<String>,
    pub download_sources: Option<BTreeMap<String, String>>,
    pub composer_mirror: Option<String>,
}

// ---------------------------------------------------------------------------
// Installed
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstalledRecord {
    pub version: String,
    pub sha256: String,
    pub installed_at: String,
    #[serde(default)]
    pub path: String,
}

/// `{ "php": { "8.3": { ... } }, "nginx": { "1.30.3": { ... } } }`
pub type InstalledMap = BTreeMap<String, BTreeMap<String, InstalledRecord>>;

// ---------------------------------------------------------------------------
// 原子写工具
// ---------------------------------------------------------------------------

pub fn backup_path(path: &Path) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => path.with_extension(format!("{ext}.bak")),
        _ => path.with_extension("bak"),
    }
}

/// 原子写 JSON：临时文件 + rename；覆盖前保留 .bak。
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    let data = serde_json::to_vec_pretty(value)?;
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
    let tmp = path.with_file_name(format!("{name}.tmp"));
    std::fs::write(&tmp, &data).map_err(|e| AppError::io(&tmp, e))?;
    if path.exists() {
        let bak = backup_path(path);
        let _ = std::fs::copy(path, &bak);
    }
    crate::platform::move_file_replace(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        AppError::io(path, e)
    })?;
    Ok(())
}

pub fn load_json_or_backup<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(v) = serde_json::from_str::<T>(&text) {
            return v;
        }
    }
    let bak = backup_path(path);
    if let Ok(text) = std::fs::read_to_string(&bak) {
        if let Ok(v) = serde_json::from_str::<T>(&text) {
            let _ = std::fs::copy(&bak, path);
            return v;
        }
    }
    T::default()
}

pub fn save_installed(paths: &Paths, installed: &InstalledMap) -> Result<(), AppError> {
    atomic_write_json(&paths.installed_path(), installed)
}

// ---------------------------------------------------------------------------
// AppState
// ---------------------------------------------------------------------------

pub struct AppState {
    pub paths: Paths,
    pub app_exe: PathBuf,
    pub mode: DataRootMode,
    pub settings: RwLock<Settings>,
    pub sites: RwLock<SiteStore>,
    pub installed: RwLock<InstalledMap>,
    pub manifest: RwLock<Manifest>,
    pub procs: Mutex<HashMap<ProcId, ProcEntry>>,
    pub engine: EngineSlot,
    pub installing: Mutex<HashSet<String>>,
    /// 进行中的安装取消标志（key = install_key(id, variant_key)）
    pub install_cancels:
        Mutex<std::collections::HashMap<String, std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    pub recovery: Mutex<Option<RecoveryReport>>,
    /// 已被用户手工修改并锁定的配置文件（小写、正斜杠路径）
    pub custom_configs: RwLock<HashSet<String>>,
}

/// 设置迁移（各执行一次）：
///
/// - 旧版默认「仅 Web」（auto_start 全 false）→ 升级为「全部自启」；
/// - 旧版「hosts 自动同步」默认关闭 → 升级后默认开启（之后用户手动关闭不再覆盖）。
///
/// 返回是否需要写回文件。
pub fn migrate_settings(settings: &mut Settings) -> bool {
    let mut changed = false;
    if !settings.auto_start_migrated {
        if !settings.auto_start.any_enabled() {
            settings.auto_start = AutoStartSettings::all();
        }
        settings.auto_start_migrated = true;
        changed = true;
    }
    if !settings.hosts_auto_sync_migrated {
        settings.hosts_auto_sync = true;
        settings.hosts_auto_sync_migrated = true;
        changed = true;
    }
    changed
}

/// 配置文件锁定键：统一小写正斜杠路径。
pub fn config_key(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

impl AppState {
    pub fn init(
        paths: Paths,
        mode: DataRootMode,
        app_exe: PathBuf,
        manifest_text: &str,
    ) -> Result<AppState, AppError> {
        // 先迁移旧版数据目录（在 ensure_dirs 预建目录之前，避免空目录挡住改名）
        paths.migrate_legacy_data_dirs();
        crate::supervisor::ensure_dirs(&paths)?;
        let manifest = Manifest::parse(manifest_text)?;

        let mut settings: Settings = load_json_or_backup(&paths.settings_path());
        if migrate_settings(&mut settings) {
            let _ = atomic_write_json(&paths.settings_path(), &settings);
        }
        // 启动清理：上次异常退出遗留的数据库迁移临时实例（及其半成品库/临时 SQL），
        // 避免残留 mysqld 占用数据目录导致正式 MySQL / MariaDB 启动报 ibdata1 must be writable。
        crate::commands::migrate::cleanup_stale_migration(&paths, &settings);
        let mut sites = SiteStore::load(&paths.sites_path());
        let mut installed: InstalledMap = load_json_or_backup(&paths.installed_path());

        // 升级清理：移除旧版内置 Adminer 站点、安装记录与文件
        if sites
            .get(crate::constants::LEGACY_ADMINER_SITE_ID)
            .is_some()
        {
            sites.remove(crate::constants::LEGACY_ADMINER_SITE_ID);
            sites.save(&paths.sites_path())?;
        }
        if installed.remove("adminer").is_some() {
            let _ = save_installed(&paths, &installed);
        }
        // 升级清理：已下线的 Swoole-CLI / Swow 运行时与 Hyperf 项目配置
        let mut removed_deprecated = false;
        for old_id in ["swoole-cli", "swow"] {
            if installed.remove(old_id).is_some() {
                removed_deprecated = true;
            }
        }
        if removed_deprecated {
            let _ = save_installed(&paths, &installed);
        }
        for stale in [
            paths.runtime.join("swoole-cli"),
            paths.runtime.join("php-swow"),
        ] {
            if stale.is_dir() {
                let _ = std::fs::remove_dir_all(&stale);
            }
        }
        if let Ok(rd) = std::fs::read_dir(paths.config.join("php")) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().ends_with("-swow") && e.path().is_dir() {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        // 旧 Webman 协程项目迁移为 PHP 直接运行后，若缺 PHP 版本则回填默认版本
        let mut migrated_sites = false;
        for s in sites.sites.iter_mut() {
            if s.kind == crate::sites::SiteKind::Webman && s.php_version.is_none() {
                s.php_version = Some(settings.default_php.clone());
                migrated_sites = true;
            }
        }
        if migrated_sites {
            sites.save(&paths.sites_path())?;
        }
        // 兼容旧版 MySQL 8.4 安装记录（键为完整版本号），迁移为变体键 "8.4"
        if let Some(m) = installed.get_mut("mysql") {
            if !m.contains_key("8.4") {
                let legacy: Vec<String> =
                    m.keys().filter(|k| k.starts_with("8.4")).cloned().collect();
                if let Some(old_key) = legacy.first() {
                    if let Some(rec) = m.remove(old_key) {
                        m.insert("8.4".into(), rec);
                        let _ = save_installed(&paths, &installed);
                    }
                }
            }
        }
        let custom_configs: HashSet<String> =
            load_json_or_backup::<Vec<String>>(&paths.custom_configs_path())
                .into_iter()
                .collect();
        let legacy_adminer_dir = paths.data.join("tools").join("adminer");
        if legacy_adminer_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&legacy_adminer_dir);
        }

        // 崩溃恢复：上次运行中残留的 recovery.json
        let recovery = {
            let rp = paths.recovery_path();
            if rp.is_file() {
                let parsed: Option<serde_json::Value> = std::fs::read_to_string(&rp)
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok());
                let _ = std::fs::remove_file(&rp);
                let procs: Vec<String> = parsed
                    .as_ref()
                    .and_then(|v| v["procs"].as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if procs.is_empty() {
                    None
                } else {
                    Some(RecoveryReport {
                        detected_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                        message: format!(
                            "检测到上次运行异常退出（{} 个受监督进程已被 Job Object 自动清理）。站点与配置已通过原子写保护，无需手动修复。",
                            procs.len()
                        ),
                        procs,
                    })
                }
            } else {
                None
            }
        };

        let state = AppState {
            paths,
            app_exe,
            mode,
            settings: RwLock::new(settings),
            sites: RwLock::new(sites),
            installed: RwLock::new(installed),
            manifest: RwLock::new(manifest),
            procs: Mutex::new(HashMap::new()),
            engine: EngineSlot::new(),
            installing: Mutex::new(HashSet::new()),
            install_cancels: Mutex::new(std::collections::HashMap::new()),
            recovery: Mutex::new(recovery),
            custom_configs: RwLock::new(custom_configs),
        };

        crate::sites::ensure_builtin_sites(&state)?;
        // 默认 PHP 未安装时让内置站点不阻塞启动（validate 对内置站点已豁免）
        Ok(state)
    }

    pub fn is_php_installed(&self, ver: &str) -> bool {
        let ok = self
            .installed
            .read()
            .get("php")
            .map(|m| m.contains_key(ver))
            .unwrap_or(false);
        ok && self.paths.php_exe(ver).is_file()
    }

    /// 当前已安装的 MySQL 变体键（"5.7" / "8.4"）；未安装时返回 "8.4"。
    pub fn active_mysql_variant(&self) -> String {
        let inst = self.installed.read();
        if let Some(m) = inst.get("mysql") {
            if m.contains_key("5.7") {
                return "5.7".to_string();
            }
            if m.contains_key("8.4") {
                return "8.4".to_string();
            }
            if let Some(k) = m.keys().next() {
                return k.clone();
            }
        }
        "8.4".to_string()
    }

    pub fn mysql_data_dir(&self) -> PathBuf {
        self.paths.mysql_data_dir(&self.active_mysql_variant())
    }

    pub fn is_config_customized(&self, path: &std::path::Path) -> bool {
        self.custom_configs.read().contains(&config_key(path))
    }

    pub fn set_config_customized(
        &self,
        path: &std::path::Path,
        custom: bool,
    ) -> Result<(), AppError> {
        let key = config_key(path);
        {
            let mut set = self.custom_configs.write();
            if custom {
                set.insert(key);
            } else {
                set.remove(&key);
            }
        }
        let list: Vec<String> = self.custom_configs.read().iter().cloned().collect();
        atomic_write_json(&self.paths.custom_configs_path(), &list)
    }

    pub fn is_runtime_installed(&self, id: &str) -> bool {
        self.installed
            .read()
            .get(id)
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    }

    pub fn is_php_runtime_installed(&self) -> bool {
        self.installed
            .read()
            .get("php")
            .map(|m| m.keys().any(|k| self.paths.php_exe(k).is_file()))
            .unwrap_or(false)
    }

    pub fn installed_php_versions(&self) -> Vec<String> {
        PHP_VERSION_KEYS
            .iter()
            .filter(|v| self.is_php_installed(v))
            .map(|v| v.to_string())
            .collect()
    }

    pub fn job_handles(&self) -> Vec<Arc<JobHandle>> {
        self.procs.lock().values().map(|e| e.job.clone()).collect()
    }

    pub fn running_pid(&self, id: &ProcId) -> Option<u32> {
        self.procs.lock().get(id).map(|e| e.pid)
    }

    pub fn is_running(&self, id: &ProcId) -> bool {
        self.procs.lock().contains_key(id)
    }
}

/// 更新崩溃恢复文件：记录当前运行中的进程；无进程时删除文件。
pub fn update_recovery(state: &AppState) {
    let names: Vec<String> = {
        let procs = state.procs.lock();
        procs.keys().map(crate::supervisor::proc_log_id).collect()
    };
    let rp = state.paths.recovery_path();
    if names.is_empty() {
        let _ = std::fs::remove_file(&rp);
    } else {
        let v = serde_json::json!({
            "updated_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            "procs": names,
        });
        let _ = std::fs::write(&rp, serde_json::to_vec_pretty(&v).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_root_rejects_space_and_non_ascii() {
        let tmp = std::env::temp_dir();
        // 正常 ASCII 路径可解析
        let ok_dir = tmp.join("phpdevo-resolve-test");
        std::fs::create_dir_all(&ok_dir).unwrap();
        // 注意：临时目录本身可能含非 ASCII 用户名，此时应报错而不是 panic
        let res = Paths::resolve(DataRootMode::Custom(ok_dir.clone()));
        let s = ok_dir.to_string_lossy().to_string();
        let ascii = s.bytes().all(|b| (0x21..=0x7E).contains(&b));
        assert_eq!(res.is_ok(), ascii);

        let bad = tmp.join("bad dir");
        std::fs::create_dir_all(&bad).unwrap();
        let err = Paths::resolve(DataRootMode::Custom(bad.clone())).unwrap_err();
        assert!(err.message().contains("空格或非 ASCII"));
        let _ = std::fs::remove_dir_all(&ok_dir);
        let _ = std::fs::remove_dir_all(&bad);
    }

    #[test]
    fn install_mode_layout_is_under_install_dir() {
        // 安装模式：root 即安装目录，data/runtime/servers/config/logs/state/cache 全部位于安装目录下
        let install = PathBuf::from(r"D:\PHPDevo");
        let p = Paths::from_root(install.clone());
        assert_eq!(p.root, install);
        assert_eq!(p.data, install.join("data"));
        assert_eq!(p.runtime, install.join("runtime"));
        assert_eq!(p.servers, install.join("servers"));
        assert_eq!(p.config, install.join("config"));
        assert_eq!(p.logs, install.join("logs"));
        assert_eq!(p.state, install.join("state"));
        assert_eq!(p.cache, install.join("cache"));
    }

    #[test]
    fn mode_labels() {
        assert_eq!(DataRootMode::InstallDir.label(), "install");
        assert_eq!(DataRootMode::AppData.label(), "appdata");
        assert_eq!(DataRootMode::Portable.label(), "portable");
    }

    #[test]
    fn writable_probe_creates_dir_and_cleans_probe() {
        let tmp = std::env::temp_dir().join("phpdevo-writable-probe-test");
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(ensure_writable_dir(&tmp));
        assert!(tmp.is_dir());
        assert!(!tmp.join(".phpdevo-write-probe").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn settings_roundtrip_with_defaults() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.engine_http_port, 80);
        assert_eq!(s.mysql_port, 3306);
        assert_eq!(s.mariadb_port, 3307);
        assert_eq!(s.redis_port, 6379);
        assert_eq!(s.default_php, "8.3");
        assert_eq!(s.engine, EngineKind::Nginx);
        let s2: Settings =
            serde_json::from_str(r#"{"mysql_port": 3308, "engine": "apache"}"#).unwrap();
        assert_eq!(s2.mysql_port, 3308);
        assert_eq!(s2.engine, EngineKind::Apache);
        assert_eq!(s2.redis_port, 6379);
    }

    #[test]
    fn migrates_legacy_dirs_and_recovers_user_db_from_empty_shell() {
        let root = std::env::temp_dir().join(format!("phpdevo_migdirs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::from_root(root.clone());
        let data = &paths.data;
        // 旧 mysql 含用户库 devo；新 mysql-8.4 为只含系统库的初始化空壳
        std::fs::create_dir_all(data.join("mysql").join("devo")).unwrap();
        std::fs::create_dir_all(data.join("mysql").join("mysql")).unwrap();
        std::fs::create_dir_all(data.join("mysql-8.4").join("mysql")).unwrap();
        std::fs::create_dir_all(data.join("mysql-8.4").join("sys")).unwrap();
        // 旧 mariadb 有数据，新目录不存在
        std::fs::create_dir_all(data.join("mariadb").join("shop")).unwrap();
        // 旧 redis 有数据，新目录为空
        std::fs::create_dir_all(data.join("redis")).unwrap();
        std::fs::write(data.join("redis").join("dump.rdb"), "x").unwrap();
        std::fs::create_dir_all(data.join("redis-8.12")).unwrap();
        // 新 phpmyadmin 目录已有文件 → 旧目录保留不覆盖
        std::fs::create_dir_all(data.join("tools").join("phpmyadmin")).unwrap();
        std::fs::create_dir_all(data.join("tools").join("phpmyadmin-5.2")).unwrap();
        std::fs::write(
            data.join("tools").join("phpmyadmin-5.2").join("index.php"),
            "x",
        )
        .unwrap();

        paths.migrate_legacy_data_dirs();

        assert!(data.join("mysql-8.4").join("devo").is_dir());
        assert!(data.join("mysql-8.4").join("mysql").is_dir());
        assert!(!data.join("mysql").exists());
        let baks: Vec<String> = std::fs::read_dir(data)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("mysql-8.4.empty-bak-"))
            .collect();
        assert_eq!(baks.len(), 1, "初始化空壳应备份保留：{baks:?}");
        assert!(data.join("mariadb-11.8").join("shop").is_dir());
        assert!(!data.join("mariadb").exists());
        assert!(data.join("redis-8.12").join("dump.rdb").is_file());
        assert!(!data.join("redis").exists());
        assert!(data.join("tools").join("phpmyadmin").is_dir());
        assert!(data
            .join("tools")
            .join("phpmyadmin-5.2")
            .join("index.php")
            .is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_settings_enables_all_autostart_once() {
        // 旧版本保存的 settings（仅 Web，无 auto_start_migrated 字段）
        let old = r#"{
            "default_php":"8.3","engine":"nginx","engine_http_port":80,"engine_https_port":443,
            "mysql_port":3306,"mariadb_port":3307,"redis_port":6379,
            "auto_start":{"mysql":false,"mariadb":false,"redis":false,"cli_projects":false},
            "hosts_auto_sync":false,"php_fcgi_children":"4+16","php_ini_overrides":{},
            "php_extensions":{},"db_root_password":"root"
        }"#;
        let mut s: Settings = serde_json::from_str(old).unwrap();
        assert!(!s.auto_start_migrated);
        assert!(migrate_settings(&mut s));
        assert!(
            s.auto_start.mysql
                && s.auto_start.mariadb
                && s.auto_start.redis
                && s.auto_start.cli_projects
        );
        assert!(s.auto_start_migrated);
        // hosts 自动同步默认开启（旧版保存的 false 升级为 true 一次）
        assert!(s.hosts_auto_sync);
        assert!(s.hosts_auto_sync_migrated);
        // 已迁移后即使手工改成仅 Web / 关闭 hosts 自动同步也不会再被覆盖
        s.auto_start = AutoStartSettings::default();
        s.hosts_auto_sync = false;
        assert!(!migrate_settings(&mut s));
        assert!(!s.auto_start.any_enabled());
        assert!(!s.hosts_auto_sync);
    }
}
