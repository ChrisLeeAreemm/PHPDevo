//! 全局常量：端口表、服务名、hosts 标记串、内置站点标识。
//! 禁止在其它模块硬编码端口/服务名。

/// PHP 版本与 FastCGI 端口（规则：9000 + 主版本*10 + 次版本）。
/// 含旧版本 5.6 / 7.0–7.4（Windows 官方 NTS x64 归档构建）与 8.1–8.6。
pub const PHP_VERSIONS: [(&str, u16); 12] = [
    ("5.6", 9056),
    ("7.0", 9070),
    ("7.1", 9071),
    ("7.2", 9072),
    ("7.3", 9073),
    ("7.4", 9074),
    ("8.1", 9081),
    ("8.2", 9082),
    ("8.3", 9083),
    ("8.4", 9084),
    ("8.5", 9085),
    ("8.6", 9086),
];

/// PHP 版本键列表（与 PHP_VERSIONS 顺序一致）。
pub const PHP_VERSION_KEYS: [&str; 12] = [
    "5.6", "7.0", "7.1", "7.2", "7.3", "7.4", "8.1", "8.2", "8.3", "8.4", "8.5", "8.6",
];

pub const DEFAULT_ENGINE_HTTP_PORT: u16 = 80;
pub const DEFAULT_ENGINE_HTTPS_PORT: u16 = 443;
pub const DEFAULT_MYSQL_PORT: u16 = 3306;
pub const DEFAULT_MARIADB_PORT: u16 = 3307;
pub const DEFAULT_REDIS_PORT: u16 = 6379;
pub const DEFAULT_WEBMAN_PORT: u16 = 8787;
pub const DEFAULT_PHP_VERSION: &str = "8.3";
pub const DEFAULT_PHP_FCGI_CHILDREN: &str = "4+16";
pub const DEFAULT_DB_ROOT_PASSWORD: &str = "root";

/// 端口模式站点自动分配端口的起始值。
pub const PORT_MODE_BASE_PORT: u16 = 8081;

/// hosts 标记块。
pub const HOSTS_BEGIN: &str = "# >>> PHPDevo managed sites (do not edit inside) >>>";
pub const HOSTS_END: &str = "# <<< PHPDevo managed sites <<<";
pub const HOSTS_BACKUP_KEEP: usize = 20;

/// 系统服务名（NSSM / httpd -k install / mysqld --install）。
/// 前两项顺序与 `EngineKind` 命名对应保持一致（engine.rs 按索引取用）。
pub const SYSTEM_SERVICE_NAMES: [(&str, &str); 4] = [
    ("nginx", "PHPDevoNginx"),
    ("apache", "PHPDevoApache"),
    ("mysql", "PHPDevoMySQL"),
    ("mariadb", "PHPDevoMariaDB"),
];

/// 内置站点。
pub const DEFAULT_SITE_ID: &str = "default";
pub const PHPMYADMIN_SITE_ID: &str = "__phpmyadmin";
pub const PHPMYADMIN_HOST: &str = "phpmyadmin.phpdevo.test";
/// 旧版内置 Adminer 站点（升级时清理）。
pub const LEGACY_ADMINER_SITE_ID: &str = "__adminer";
pub const DEFAULT_SITE_HOSTS: [&str; 2] = ["phpdevo.test", "localhost"];

/// 应用标识与数据目录名。
pub const APP_IDENTIFIER: &str = "com.phpdevo.app";
pub const APP_DISPLAY_NAME: &str = "PHPDevo";

/// 便携模式标记文件。
pub const PORTABLE_FLAG: &str = "portable.flag";

/// 默认的 php-cgi-spawner 子进程数。
pub const PHP_FCGI_MAX_REQUESTS: &str = "1000";
pub const PHP_HELP_MAX_REQUESTS: &str = "100";

pub const WEBMAN_MIN_PHP: &str = "8.1";
pub const WEBMAN_MIN_WORKERMAN: &str = "5.1";

/// 应用级日志文件名。
pub const APP_LOG_FILE: &str = "phpdevo.log";

/// 崩溃恢复文件（相对 state 目录）。
pub const RECOVERY_FILE: &str = "recovery.json";

/// 默认站点首页内容。
pub const DEFAULT_INDEX_PHP: &str = r#"<?php
// PHPDevo 默认站点 — 由工具首次启动时生成
phpinfo();
"#;

pub const DEFAULT_INDEX_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><title>PHPDevo</title></head>
<body>
<h1>PHPDevo 已就绪</h1>
<p>这是默认站点。你可以在「站点」中创建自己的 PHP / 静态站点，并在「运行时」安装更多 PHP 版本。</p>
</body>
</html>
"#;
