//! 配置渲染入口（8.7）：nginx.conf / vhost / enable-php / httpd.conf / php.ini / my.ini / redis.conf / composer.bat。

use std::collections::BTreeMap;
use std::path::Path;

use tera::{Context, Tera};

use crate::error::AppError;
use crate::sites::Site;
use crate::state::Paths;

pub const TPL_NGINX_MAIN: &str = include_str!("templates/nginx.conf.tera");
pub const TPL_NGINX_SITE: &str = include_str!("templates/nginx-site.conf.tera");
pub const TPL_ENABLE_PHP: &str = include_str!("templates/enable-php.conf.tera");
pub const TPL_HTTPD_MAIN: &str = include_str!("templates/httpd.conf.tera");
pub const TPL_APACHE_VHOST: &str = include_str!("templates/apache-vhost.conf.tera");
pub const TPL_PHP_PATCH: &str = include_str!("templates/php.ini.patch.toml");
pub const TPL_MY_INI: &str = include_str!("templates/my.ini.tera");
pub const TPL_REDIS_CONF: &str = include_str!("templates/redis.conf.tera");
pub const TPL_COMPOSER_BAT: &str = include_str!("templates/composer.bat.tera");

/// 端口规则：9000 + 次版本号 → 8.1→9081 … 8.6→9086。
pub fn php_port(version: &str) -> u16 {
    // 9000 + 主版本*10 + 次版本：8.1→9081、8.0→9080、7.4→9074
    let mut it = version.split('.');
    let major: u16 = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    let minor: u16 = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    9000 + major * 10 + minor
}

pub fn to_slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub fn render_nginx_main() -> Result<String, AppError> {
    let ctx = Context::new();
    Ok(Tera::one_off(TPL_NGINX_MAIN, &ctx, false)?)
}

pub fn render_enable_php(version: &str, paths: &Paths) -> Result<String, AppError> {
    let mut ctx = Context::new();
    ctx.insert("version", version);
    ctx.insert("port", &php_port(version));
    ctx.insert("ini_path", &to_slashes(&paths.php_ini(version)));
    Ok(Tera::one_off(TPL_ENABLE_PHP, &ctx, false)?)
}

/// Nginx 默认 `location /` 块（无伪静态 / 自定义为空时使用）。
fn default_nginx_location(site: &Site) -> String {
    if site.kind == crate::sites::SiteKind::Php {
        "location / {\n        try_files $uri $uri/ /index.php?$query_string;\n    }".to_string()
    } else {
        "location / {\n        try_files $uri $uri/ =404;\n    }".to_string()
    }
}

/// 伪静态预设模板（Nginx）：返回可直接放入 server 块的规则文本（前端也用它填充可编辑文本框）。
pub fn nginx_rewrite_template(preset: &str, is_php: bool) -> String {
    match preset {
        "wordpress" | "yii2" if is_php => {
            "location / {\n        try_files $uri $uri/ /index.php?$args;\n    }".to_string()
        }
        "laravel" | "codeigniter" if is_php => {
            "location / {\n        try_files $uri $uri/ /index.php?$query_string;\n    }".to_string()
        }
        "thinkphp" if is_php => "location / {\n        if (!-e $request_filename) {\n            rewrite ^(.*)$ /index.php?s=$1 last;\n        }\n    }".to_string(),
        "custom" => "location / {\n        try_files $uri $uri/ /index.php?$query_string;\n    }".to_string(),
        _ => String::new(),
    }
}

/// 伪静态预设模板（Apache）：返回缩进 4 空格、可直接放入 VirtualHost 的规则文本。
pub fn apache_rewrite_template(preset: &str, is_php: bool) -> String {
    match preset {
        "wordpress" if is_php => "    RewriteEngine On\n    RewriteBase /\n    RewriteRule ^index\\.php$ - [L]\n    RewriteCond %{REQUEST_FILENAME} !-f\n    RewriteCond %{REQUEST_FILENAME} !-d\n    RewriteRule . /index.php [L]\n".to_string(),
        "laravel" if is_php => "    RewriteEngine On\n    RewriteCond %{REQUEST_FILENAME} !-d\n    RewriteCond %{REQUEST_FILENAME} !-f\n    RewriteRule ^ index.php [L]\n".to_string(),
        "thinkphp" if is_php => "    RewriteEngine On\n    RewriteCond %{REQUEST_FILENAME} !-f\n    RewriteCond %{REQUEST_FILENAME} !-d\n    RewriteRule ^(.*)$ index.php?s=$1 [QSA,PT,L]\n".to_string(),
        "codeigniter" if is_php => "    RewriteEngine On\n    RewriteCond %{REQUEST_FILENAME} !-f\n    RewriteCond %{REQUEST_FILENAME} !-d\n    RewriteRule ^(.*)$ index.php/$1 [L,QSA]\n".to_string(),
        "yii2" if is_php => "    RewriteEngine On\n    RewriteCond %{REQUEST_FILENAME} !-d\n    RewriteCond %{REQUEST_FILENAME} !-f\n    RewriteRule . index.php [L]\n".to_string(),
        "custom" => "    RewriteEngine On\n    RewriteCond %{REQUEST_FILENAME} !-f\n    RewriteCond %{REQUEST_FILENAME} !-d\n    RewriteRule ^ index.php [L]\n".to_string(),
        _ => String::new(),
    }
}

/// 伪静态：Nginx 的 `location / { ... }` 块。
/// - preset = none：使用默认 `location /`（不写入伪静态）；
/// - 其它预设：若用户保存了编辑后的内容（rewrite_custom 非空）则用自定义内容，否则用预设模板。
pub fn nginx_rewrite_block(site: &Site) -> String {
    let preset = crate::sites::site_rewrite_preset(site);
    let is_php = site.kind == crate::sites::SiteKind::Php;
    if preset == "none" {
        return default_nginx_location(site);
    }
    let custom = site.rewrite_custom.trim().replace("\r\n", "\n");
    if !custom.is_empty() {
        return custom;
    }
    let tpl = nginx_rewrite_template(preset, is_php);
    if tpl.is_empty() {
        default_nginx_location(site)
    } else {
        tpl
    }
}

/// 判断文本是否明显是 Nginx 配置（location / try_files / $request_filename 等）。
/// 站点在 Nginx 引擎下保存过自定义伪静态后切换到 Apache 时，不能把 Nginx 指令写进 Apache vhost
/// （否则 `httpd -t` 报 Invalid command 'location'），应回退为该预设对应的 Apache 规则。
pub fn looks_like_nginx_rules(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.lines().any(|line| {
        let t = line.trim();
        t.starts_with("location ")
            || t.starts_with("location~")
            || t.starts_with("location=")
            || t.starts_with("try_files ")
            || t.starts_with("fastcgi_")
            || t.starts_with("proxy_pass ")
            || (t.starts_with("return ") && t.ends_with(';'))
            || (t.starts_with("rewrite ") && t.ends_with(';'))
            || t.starts_with("if (")
            || t.contains("$request_filename")
            || t.contains("$query_string")
            || t.contains("$request_uri")
            || t.contains("$uri")
    })
}

/// 伪静态：Apache 的 rewrite 指令块（无预设时为空串）。
/// 用户保存的编辑后内容会统一规整为 4 空格缩进后写入 VirtualHost；
/// 若内容是 Nginx 语法（跨引擎切换遗留）则忽略，回退到预设的 Apache 模板。
pub fn apache_rewrite_block(site: &Site) -> String {
    let preset = crate::sites::site_rewrite_preset(site);
    let is_php = site.kind == crate::sites::SiteKind::Php;
    if preset == "none" {
        return String::new();
    }
    let raw = site.rewrite_custom.trim().replace("\r\n", "\n");
    let body = if raw.is_empty() || looks_like_nginx_rules(&raw) {
        apache_rewrite_template(preset, is_php)
    } else {
        let mut out = Vec::new();
        for line in raw.lines() {
            let stripped = line.strip_prefix("    ").unwrap_or(line);
            if stripped.trim().is_empty() {
                out.push(String::new());
            } else {
                out.push(format!("    {stripped}"));
            }
        }
        out.join("\n") + "\n"
    };
    body
}

/// 站点 HTTPS 渲染上下文：证书路径（正斜杠字符串）与端口。
#[derive(Clone, Debug)]
pub struct SiteTlsCtx {
    /// 域名模式：settings.engine_https_port；端口模式：站点自身 listen_port。
    pub https_port: u16,
    /// 域名模式：明文 HTTP 端口（settings.engine_http_port）；端口模式：None。
    pub http_port: Option<u16>,
    pub cert: String,
    pub key: String,
}

pub fn render_site_nginx(site: &Site) -> Result<String, AppError> {
    render_site_nginx_tls(site, None)
}

pub fn render_site_nginx_tls(site: &Site, tls: Option<&SiteTlsCtx>) -> Result<String, AppError> {
    let mut ctx = Context::new();
    ctx.insert("site", site);
    ctx.insert("root_slashes", &to_slashes(&site.root));
    ctx.insert(
        "php_ver_no_dot",
        &site.php_version.as_deref().map(|v| v.replace('.', "")),
    );
    ctx.insert("listen_port", &site.listen_port);

    let use_tls = site.https_enabled && tls.is_some();
    let blocks: Vec<serde_json::Value> = if use_tls {
        let t = tls.expect("checked");
        if site.address_mode == crate::sites::AddressMode::Hosts {
            let http_port = t.http_port.unwrap_or(site.listen_port);
            let mut v = Vec::new();
            if site.force_https {
                let suffix = if t.https_port == 443 {
                    String::new()
                } else {
                    format!(":{}", t.https_port)
                };
                v.push(serde_json::json!({
                    "port": http_port,
                    "ssl": false,
                    "redirect": format!("https://$host{suffix}$request_uri"),
                }));
            } else {
                v.push(serde_json::json!({
                    "port": http_port,
                    "ssl": false,
                    "redirect": serde_json::Value::Null,
                }));
            }
            v.push(serde_json::json!({
                "port": t.https_port,
                "ssl": true,
                "redirect": serde_json::Value::Null,
            }));
            v
        } else {
            vec![serde_json::json!({
                "port": site.listen_port,
                "ssl": true,
                "redirect": serde_json::Value::Null,
            })]
        }
    } else {
        vec![serde_json::json!({
            "port": site.listen_port,
            "ssl": false,
            "redirect": serde_json::Value::Null,
        })]
    };
    ctx.insert("blocks", &blocks);
    ctx.insert("cert_path", &tls.map(|t| t.cert.as_str()).unwrap_or(""));
    ctx.insert("key_path", &tls.map(|t| t.key.as_str()).unwrap_or(""));
    ctx.insert("rewrite_block", &nginx_rewrite_block(site));
    Ok(Tera::one_off(TPL_NGINX_SITE, &ctx, false)?)
}

/// Apache vhost：`listen_port` 使用站点端口，`php_port` 为对应 PHP 版本 FastCGI 端口。
pub fn render_site_apache(site: &Site, logs_dir: &Path) -> Result<String, AppError> {
    render_site_apache_tls(site, logs_dir, None)
}

pub fn render_site_apache_tls(
    site: &Site,
    logs_dir: &Path,
    tls: Option<&SiteTlsCtx>,
) -> Result<String, AppError> {
    let use_tls = site.https_enabled && tls.is_some();
    let mut vhost_port = site.listen_port;
    let mut http_redirect_port: Option<u16> = None;
    let mut redirect_url = String::new();
    if use_tls {
        let t = tls.expect("checked");
        if site.address_mode == crate::sites::AddressMode::Hosts {
            vhost_port = t.https_port;
            if site.force_https {
                http_redirect_port = Some(t.http_port.unwrap_or(site.listen_port));
                let host = site.hosts.first().cloned().unwrap_or_default();
                let suffix = if t.https_port == 443 {
                    String::new()
                } else {
                    format!(":{}", t.https_port)
                };
                redirect_url = format!("https://{host}{suffix}/");
            }
        } else {
            vhost_port = site.listen_port;
        }
    }
    let mut ctx = Context::new();
    ctx.insert("site", site);
    ctx.insert(
        "site_host",
        &site
            .hosts
            .first()
            .cloned()
            .unwrap_or_else(|| "localhost".to_string()),
    );
    ctx.insert("root_slashes", &to_slashes(&site.root));
    ctx.insert("listen_port", &vhost_port);
    ctx.insert("ssl", &use_tls);
    ctx.insert("http_redirect_port", &http_redirect_port);
    ctx.insert("redirect_url", &redirect_url);
    ctx.insert("cert_path", &tls.map(|t| t.cert.as_str()).unwrap_or(""));
    ctx.insert("key_path", &tls.map(|t| t.key.as_str()).unwrap_or(""));
    ctx.insert("logs_dir", &to_slashes(logs_dir));
    let port = site.php_version.as_deref().map(php_port).unwrap_or(0);
    ctx.insert("php_port", &port);
    ctx.insert("rewrite_block", &apache_rewrite_block(site));
    // rotatelogs.exe 位于 <apache_root>/bin（logs_dir 的父目录）
    let rotatelogs = logs_dir
        .parent()
        .map(|p| p.join("bin").join("rotatelogs.exe"))
        .unwrap_or_default();
    ctx.insert("rotatelogs", &to_slashes(&rotatelogs));
    Ok(Tera::one_off(TPL_APACHE_VHOST, &ctx, false)?)
}

pub struct HttpdMainVars<'a> {
    pub server_root: &'a Path,
    pub listen_port: u16,
    pub extra_listens: &'a [u16],
    pub logs_dir: &'a Path,
    pub www_dir: &'a Path,
    pub vhosts_file: &'a Path,
}

pub fn render_httpd_managed(vars: &HttpdMainVars<'_>) -> Result<String, AppError> {
    let mut ctx = Context::new();
    ctx.insert("server_root", &to_slashes(vars.server_root));
    ctx.insert("listen_port", &vars.listen_port);
    ctx.insert("extra_listens", &vars.extra_listens);
    ctx.insert("logs_dir", &to_slashes(vars.logs_dir));
    ctx.insert("www_dir", &to_slashes(vars.www_dir));
    ctx.insert("vhosts_file", &to_slashes(vars.vhosts_file));
    Ok(Tera::one_off(TPL_HTTPD_MAIN, &ctx, false)?)
}

/// `native_auth`：MySQL 8.4 启用 `mysql_native_password` 插件并把新账号默认认证方式设为它，
/// 避免 PHP 5.6–7.3（旧 mysqlnd）连接时报 `SQLSTATE[HY000] [2054]`。
pub fn render_my_ini(
    name: &str,
    data_leaf: &str,
    paths: &Paths,
    port: u16,
    native_auth: bool,
) -> Result<String, AppError> {
    let mut ctx = Context::new();
    ctx.insert("name", name);
    ctx.insert("data_leaf", data_leaf);
    ctx.insert("port", &port);
    ctx.insert("native_auth", &native_auth);
    ctx.insert("runtime_dir", &to_slashes(&paths.runtime));
    ctx.insert("data_dir", &to_slashes(&paths.data));
    ctx.insert("logs_dir", &to_slashes(&paths.logs));
    ctx.insert("state_dir", &to_slashes(&paths.state));
    Ok(Tera::one_off(TPL_MY_INI, &ctx, false)?)
}

pub fn render_redis_conf(paths: &Paths, port: u16) -> Result<String, AppError> {
    let mut ctx = Context::new();
    ctx.insert("port", &port);
    ctx.insert("data_dir", &to_slashes(&paths.redis_data_dir()));
    ctx.insert("logs_dir", &to_slashes(&paths.logs));
    Ok(Tera::one_off(TPL_REDIS_CONF, &ctx, false)?)
}

pub fn render_composer_bat(paths: &Paths, php_exe: &Path) -> Result<String, AppError> {
    let mut ctx = Context::new();
    ctx.insert("data_dir_win", &paths.data.display().to_string());
    ctx.insert("php_exe_win", &php_exe.display().to_string());
    ctx.insert(
        "composer_phar_win",
        &paths.composer_phar().display().to_string(),
    );
    Ok(Tera::one_off(TPL_COMPOSER_BAT, &ctx, false)?)
}

// ---------------------------------------------------------------------------
// php.ini
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct PhpIniPatch {
    /// (key, value)，value 中可含 {{ROOT}} / {{VER}} 占位符
    pub core: Vec<(String, String)>,
    pub extensions: Vec<String>,
    pub zend_extensions: Vec<String>,
}

fn flatten_core(prefix: &str, table: &toml::Table, out: &mut Vec<(String, String)>) {
    for (k, v) in table {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            toml::Value::Table(t) => flatten_core(&key, t, out),
            toml::Value::String(s) => out.push((key, s.clone())),
            toml::Value::Integer(i) => out.push((key, i.to_string())),
            toml::Value::Float(f) => out.push((key, f.to_string())),
            toml::Value::Boolean(b) => out.push((key, if *b { "1" } else { "0" }.to_string())),
            _ => {}
        }
    }
}

fn string_array(table: &toml::Table, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// 解析内嵌的 `php.ini.patch.toml`。
pub fn load_php_patch() -> Result<PhpIniPatch, AppError> {
    let table: toml::Table = toml::from_str(TPL_PHP_PATCH)
        .map_err(|e| AppError::Manifest(format!("php.ini.patch.toml 解析失败：{e}")))?;
    let mut patch = PhpIniPatch::default();
    if let Some(toml::Value::Table(core)) = table.get("core") {
        flatten_core("", core, &mut patch.core);
    }
    if let Some(toml::Value::Table(ext)) = table.get("extensions") {
        patch.extensions = string_array(ext, "load");
    }
    if let Some(toml::Value::Table(zext)) = table.get("zend_extensions") {
        patch.zend_extensions = string_array(zext, "load");
    }
    Ok(patch)
}

/// 基于官方 php.ini-development 逐项替换/追加，不整份重写（8.7）。
/// `extensions` / `zend_extensions` 为最终生效列表（调用方已合并补丁默认值与用户开关）。
/// 把扩展名解析为 php.ini 中的取值：优先按 ext 目录实际存在的 DLL 决定；
/// 目录不存在（单测/未安装）时退回按版本规则生成。目录存在但 DLL 缺失则返回 None（跳过写入）。
pub(crate) fn resolve_ext_line(ext_dir: &Path, short_names: bool, name: &str) -> Option<String> {
    // 用户显式写了 .dll 或路径：原样使用
    if name.ends_with(".dll") || name.contains('/') || name.contains('\\') {
        return Some(name.to_string());
    }
    if ext_dir.is_dir() {
        let primary = format!("php_{name}.dll");
        let alt = format!("php_{name}2.dll");
        if ext_dir.join(&primary).is_file() {
            // 7.2+ 短名可用（curl / gd / opcache）；旧版本必须完整 DLL 名
            return Some(if short_names {
                name.to_string()
            } else {
                primary
            });
        }
        if ext_dir.join(&alt).is_file() {
            // 7.x 的 GD 为 php_gd2.dll（旧版本完整 DLL 名；7.2+ 用 gd2 短名）
            return Some(if short_names { format!("{name}2") } else { alt });
        }
        return None;
    }
    // 无 ext 目录时的回退命名规则
    if short_names {
        Some(name.to_string())
    } else if name == "gd" {
        Some("php_gd2.dll".to_string())
    } else {
        Some(format!("php_{name}.dll"))
    }
}

/// PHP >= 7.2 的 Windows 构建支持短扩展名（extension=curl）；更早版本必须写 php_curl.dll。
pub(crate) fn php_supports_short_ext_names(version: &str) -> bool {
    let mut it = version.split('.');
    let major: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let minor: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (major, minor) >= (7, 2)
}

pub fn render_php_ini(
    version: &str,
    paths: &Paths,
    patch: &PhpIniPatch,
    overrides: &BTreeMap<String, String>,
    extensions: &[String],
    zend_extensions: &[String],
) -> Result<String, AppError> {
    let base_path = paths.php_dir(version).join("php.ini-development");
    let base = std::fs::read_to_string(&base_path).map_err(|e| AppError::io(&base_path, e))?;
    let mut lines: Vec<String> = base.lines().map(str::to_owned).collect();
    let root = to_slashes(&paths.root);
    let apply = |v: &str| v.replace("{{ROOT}}", &root).replace("{{VER}}", version);

    // core：补丁项 + 用户覆盖项（覆盖项优先）
    let mut core: Vec<(String, String)> = patch.core.clone();
    for (k, v) in overrides {
        if let Some(slot) = core.iter_mut().find(|(ck, _)| ck == k) {
            slot.1 = v.clone();
        } else {
            core.push((k.clone(), v.clone()));
        }
    }
    for (key, value) in &core {
        let value = apply(value);
        let re = regex::Regex::new(&format!(r"^\s*;?\s*{}\s*=", regex::escape(key)))
            .map_err(|e| AppError::runtime(format!("正则错误：{e}")))?;
        let new_line = format!("{key} = {value}");
        match lines.iter().position(|l| re.is_match(l)) {
            Some(i) => lines[i] = new_line,
            None => lines.push(new_line),
        }
    }

    // 多值键：删除全部既有生效行（保留注释行）后追加
    let ext_re = regex::Regex::new(r"^\s*extension\s*=").unwrap();
    let zend_re = regex::Regex::new(r"^\s*zend_extension\s*=").unwrap();
    lines.retain(|l| !ext_re.is_match(l) && !zend_re.is_match(l));
    // 扩展名按目标版本 ext 目录实际 DLL 解析：
    // - PHP 7.2+ 支持短名（curl / gd / opcache），但 GD 在 7.x 为 php_gd2.dll、8.x 为 php_gd.dll；
    // - PHP 5.6 / 7.0 / 7.1 必须写完整 DLL 名（php_curl.dll 等）；
    // - 8.5+ Windows 的 opcache 已内置（无 php_opcache.dll）、7.x 无 php_zip.dll —— 目录里不存在就不写入，避免启动警告。
    let ext_dir = paths.php_dir(version).join("ext");
    let short_names = php_supports_short_ext_names(version);
    for e in extensions {
        if let Some(line) = resolve_ext_line(&ext_dir, short_names, e) {
            lines.push(format!("extension = {line}"));
        }
    }
    for z in zend_extensions {
        if let Some(line) = resolve_ext_line(&ext_dir, short_names, z) {
            lines.push(format!("zend_extension = {line}"));
        }
    }
    Ok(lines.join("\r\n") + "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fake_paths(root: &str) -> Paths {
        let r = PathBuf::from(root);
        Paths {
            runtime: r.join("runtime"),
            servers: r.join("servers"),
            config: r.join("config"),
            data: r.join("data"),
            logs: r.join("logs"),
            cache: r.join("cache"),
            state: r.join("state"),
            root: r,
        }
    }

    #[test]
    fn php_port_rule() {
        assert_eq!(php_port("5.6"), 9056);
        assert_eq!(php_port("7.0"), 9070);
        assert_eq!(php_port("7.4"), 9074);
        assert_eq!(php_port("8.0"), 9080);
        assert_eq!(php_port("8.1"), 9081);
        assert_eq!(php_port("8.3"), 9083);
        assert_eq!(php_port("8.5"), 9085);
        assert_eq!(php_port("8.6"), 9086);
        assert!(!php_supports_short_ext_names("5.6"));
        assert!(!php_supports_short_ext_names("7.1"));
        assert!(php_supports_short_ext_names("7.2"));
        assert!(php_supports_short_ext_names("8.3"));
    }

    #[test]
    fn patch_toml_loads_and_flattens_dotted_keys() {
        let patch = load_php_patch().unwrap();
        let get = |k: &str| {
            patch
                .core
                .iter()
                .find(|(ck, _)| ck == k)
                .map(|(_, v)| v.clone())
        };
        assert!(get("extension_dir")
            .unwrap()
            .contains("{{ROOT}}/runtime/php/{{VER}}/ext"));
        assert_eq!(get("cgi.force_redirect").as_deref(), Some("0"));
        assert_eq!(get("cgi.fix_pathinfo").as_deref(), Some("1"));
        assert_eq!(get("opcache.enable").as_deref(), Some("1"));
        assert!(patch.extensions.contains(&"curl".to_string()));
        assert!(patch.extensions.contains(&"pdo_mysql".to_string()));
        assert_eq!(patch.zend_extensions, vec!["opcache".to_string()]);
    }

    #[test]
    fn php_ini_extension_names_follow_ext_dir_and_version() {
        let tmp = std::env::temp_dir().join("phpdevo-ini-extname-test");
        let _ = std::fs::remove_dir_all(&tmp);
        let paths = fake_paths(&tmp.to_string_lossy());
        let patch = load_php_patch().unwrap();
        // 5.6：ext 目录有 php_curl.dll / php_gd2.dll，无 php_opcache.dll?（有则加载）
        for (ver, files) in [
            (
                "5.6",
                vec![
                    "php.ini-development",
                    "ext/php_curl.dll",
                    "ext/php_gd2.dll",
                    "ext/php_opcache.dll",
                ],
            ),
            (
                "7.4",
                vec![
                    "php.ini-development",
                    "ext/php_curl.dll",
                    "ext/php_gd2.dll",
                    "ext/php_opcache.dll",
                ],
            ),
            (
                "8.3",
                vec![
                    "php.ini-development",
                    "ext/php_curl.dll",
                    "ext/php_gd.dll",
                    "ext/php_opcache.dll",
                ],
            ),
            (
                "8.5",
                vec![
                    "php.ini-development",
                    "ext/php_curl.dll",
                    "ext/php_gd.dll",
                    "ext/php_zip.dll",
                ],
            ),
            (
                "8.6",
                vec![
                    "php.ini-development",
                    "ext/php_curl.dll",
                    "ext/php_gd.dll",
                    "ext/php_zip.dll",
                ],
            ),
        ] {
            let dir = paths.php_dir(ver);
            std::fs::create_dir_all(dir.join("ext")).unwrap();
            for f in files {
                std::fs::write(dir.join(f), "x").unwrap();
            }
        }
        let render = |ver: &str| {
            render_php_ini(
                ver,
                &paths,
                &patch,
                &BTreeMap::new(),
                &["curl".into(), "gd".into(), "zip".into(), "opcache".into()],
                &["opcache".into()],
            )
            .unwrap()
        };
        let p56 = render("5.6");
        assert!(p56.contains("extension = php_curl.dll"));
        assert!(p56.contains("extension = php_gd2.dll"));
        assert!(!p56.contains("extension = zip"), "5.6 无 zip DLL 应跳过");
        assert!(p56.contains("zend_extension = php_opcache.dll"));
        let p74 = render("7.4");
        assert!(p74.contains("extension = curl"));
        assert!(
            p74.contains("extension = gd2"),
            "7.x GD 实际 DLL 为 php_gd2.dll"
        );
        assert!(!p74.contains("extension = zip"));
        assert!(p74.contains("zend_extension = opcache"));
        let p83 = render("8.3");
        assert!(p83.contains("extension = curl"));
        assert!(p83.contains("extension = gd"));
        assert!(p83.contains("extension = opcache") || p83.contains("zend_extension = opcache"));
        assert!(
            !p83.contains("extension = zip"),
            "8.3 test ext 未放 php_zip.dll 应跳过"
        );
        let p85 = render("8.5");
        assert!(p85.contains("extension = gd"));
        assert!(
            !p85.contains("zend_extension"),
            "8.5 无 php_opcache.dll（内置）不应写 zend_extension"
        );
        let p86 = render("8.6");
        assert!(p86.contains("extension = curl"));
        assert!(p86.contains("extension = gd"));
        assert!(
            !p86.contains("zend_extension"),
            "8.6 无 php_opcache.dll（内置）不应写 zend_extension"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn php_ini_render_replaces_and_appends() {
        let tmp = std::env::temp_dir().join("phpdevo-ini-test");
        let _ = std::fs::remove_dir_all(&tmp);
        let paths = fake_paths(&tmp.to_string_lossy());
        let dir = paths.php_dir("8.3");
        std::fs::create_dir_all(&dir).unwrap();
        let base = "; comment line\r\nextension_dir = \"ext\"\r\n;extension=curl\r\n;cgi.force_redirect = 1\r\nextension=old1\r\nextension=old2\r\nzend_extension=oldz\r\nmemory_limit = 128M\r\n";
        std::fs::write(dir.join("php.ini-development"), base).unwrap();
        let patch = load_php_patch().unwrap();
        let mut overrides = BTreeMap::new();
        overrides.insert("memory_limit".to_string(), "512M".to_string());
        let mut exts = patch.extensions.clone();
        exts.push("redis".to_string());
        let out = render_php_ini(
            "8.3",
            &paths,
            &patch,
            &overrides,
            &exts,
            &patch.zend_extensions,
        )
        .unwrap();
        assert!(out.contains("; comment line"));
        assert!(out.contains(&format!(
            "extension_dir = \"{}/runtime/php/8.3/ext\"",
            to_slashes(&tmp)
        )));
        assert!(out.contains("cgi.force_redirect = 0"));
        assert!(out.contains("memory_limit = 512M"));
        assert!(out.contains(&format!(
            "curl.cainfo = \"{}/config/certs/cacert.pem\"",
            to_slashes(&tmp)
        )));
        assert!(out.contains(&format!(
            "openssl.cafile = \"{}/config/certs/cacert.pem\"",
            to_slashes(&tmp)
        )));
        assert!(!out.contains("extension=old1"));
        assert!(!out.contains("zend_extension=oldz"));
        assert!(out.contains("extension = curl"));
        assert!(out.contains("extension = redis"));
        assert!(out.contains("zend_extension = opcache"));
        assert!(
            out.contains(";extension=curl"),
            "commented line should be kept"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn site_templates_rewrite_advanced_and_default_index() {
        let mk = |id: &str| Site {
            id: id.into(),
            kind: crate::sites::SiteKind::Php,
            name: "A".into(),
            group: String::new(),
            root: PathBuf::from("D:/www/a"),
            hosts: vec!["a.test".into()],
            php_version: Some("8.3".into()),
            listen_port: 80,
            address_mode: crate::sites::AddressMode::Hosts,
            cli: None,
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
        // 默认索引包含 index.php（phpMyAdmin 等应用直接使用根目录 index.php）
        let plain = render_site_nginx(&mk("a")).unwrap();
        assert!(plain.contains("index index.php index.html index.htm;"));
        assert!(plain.contains("try_files $uri $uri/ /index.php?$query_string;"));
        assert!(plain.contains("gzip on;"));
        // 端口模式（hosts 为空）：server_name 回落 "_"，不能生成非法的 "server_name ;"（nginx 会拒绝加载）
        let mut port_site = mk("port");
        port_site.address_mode = crate::sites::AddressMode::Port;
        port_site.hosts = vec![];
        port_site.listen_port = 8091;
        let ng_port = render_site_nginx(&port_site).unwrap();
        assert!(ng_port.contains("server_name _;"));
        assert!(!ng_port.contains("server_name ;"));
        assert!(ng_port.contains("listen 8091;"));
        let ap_port =
            render_site_apache(&port_site, Path::new("D:/root/runtime/apache/logs")).unwrap();
        assert!(ap_port.contains("ServerName localhost"));
        let pma = mk("__phpmyadmin");
        let ng_pma = render_site_nginx(&pma).unwrap();
        assert!(ng_pma.contains("index index.php index.html index.htm;"));
        let ap_pma = render_site_apache(&pma, Path::new("D:/root/runtime/apache/logs")).unwrap();
        assert!(ap_pma.contains("# >>> PHPDevo site __phpmyadmin >>>"));

        // ThinkPHP 伪静态
        let mut tp = mk("tp");
        tp.rewrite_preset = Some("thinkphp".into());
        let ng_tp = render_site_nginx(&tp).unwrap();
        assert!(ng_tp.contains("rewrite ^(.*)$ /index.php?s=$1 last;"));
        let ap_tp = render_site_apache(&tp, Path::new("D:/root/runtime/apache/logs")).unwrap();
        assert!(ap_tp.contains("RewriteRule ^(.*)$ index.php?s=$1 [QSA,PT,L]"));

        // 自定义规则原样写入
        let mut cu = mk("cu");
        cu.rewrite_preset = Some("custom".into());
        cu.rewrite_custom =
            "location / {\n        return 301 https://example.com$request_uri;\n    }".into();
        let ng_cu = render_site_nginx(&cu).unwrap();
        assert!(ng_cu.contains("return 301 https://example.com$request_uri;"));
        cu.rewrite_preset = Some("custom".into());
        cu.rewrite_custom = "RewriteEngine On\nRewriteRule ^old$ /new [R=301,L]".into();
        let ap_cu = render_site_apache(&cu, Path::new("D:/logs")).unwrap();
        assert!(ap_cu.contains("    RewriteRule ^old$ /new [R=301,L]"));

        // 高级配置：关闭访问/错误日志、按天记录、静态缓存、目录索引
        let mut adv = mk("adv");
        adv.error_log = false;
        adv.access_log = true;
        adv.log_daily = true;
        adv.page_cache = true;
        adv.autoindex = true;
        let ng_adv = render_site_nginx(&adv).unwrap();
        assert!(!ng_adv.contains("error_log  logs/adv.error.log;"));
        assert!(ng_adv.contains("access_log logs/adv.$phpdevo_logdate.access.log;"));
        assert!(ng_adv.contains("autoindex on;"));
        assert!(ng_adv.contains("expires 7d;"));
        let ap_adv = render_site_apache(&adv, Path::new("D:/root/runtime/apache/logs")).unwrap();
        assert!(!ap_adv.contains("ErrorLog"));
        assert!(ap_adv.contains("CustomLog \"|D:/root/runtime/apache/bin/rotatelogs.exe -l"));
        assert!(ap_adv.contains("Options Indexes FollowSymLinks"));
        assert!(ap_adv.contains("ExpiresDefault"));
        let ng_main = render_nginx_main().unwrap();
        assert!(ng_main.contains("$phpdevo_logdate"));
        assert!(ng_main.contains("server_names_hash_bucket_size 256;"));
        // Apache 站点块提取（含标记行）
        let vhosts = format!(
            "header\r\n{}\r\ntail",
            render_site_apache(&mk("a"), Path::new("D:/logs")).unwrap()
        );
        let block = crate::services::apache::extract_site_block(&vhosts, "a").unwrap();
        assert!(block.starts_with("# >>> PHPDevo site a >>>"));
        assert!(block.ends_with("# <<< PHPDevo site a <<<"));
        assert!(crate::services::apache::extract_site_block(&vhosts, "b").is_none());
    }

    #[test]
    fn rewrite_templates_and_editable_override() {
        assert!(nginx_rewrite_template("laravel", true)
            .contains("try_files $uri $uri/ /index.php?$query_string;"));
        assert!(nginx_rewrite_template("thinkphp", true)
            .contains("rewrite ^(.*)$ /index.php?s=$1 last;"));
        assert!(apache_rewrite_template("wordpress", true).contains("RewriteBase /"));
        assert!(
            apache_rewrite_template("thinkphp", true).contains("RewriteRule ^(.*)$ index.php?s=$1")
        );
        assert_eq!(nginx_rewrite_template("none", true), "");
        assert!(!nginx_rewrite_template("custom", true).is_empty());

        let mk = |preset: &str, custom: &str| Site {
            id: "rw".into(),
            kind: crate::sites::SiteKind::Php,
            name: "RW".into(),
            group: String::new(),
            root: PathBuf::from("D:/www/rw"),
            hosts: vec!["rw.test".into()],
            php_version: Some("8.3".into()),
            listen_port: 80,
            address_mode: crate::sites::AddressMode::Hosts,
            cli: None,
            enabled: true,
            https_enabled: false,
            force_https: false,
            rewrite_preset: Some(preset.into()),
            rewrite_custom: custom.into(),
            error_log: true,
            access_log: true,
            log_daily: false,
            page_cache: false,
            gzip: true,
            autoindex: false,
            created_at: String::new(),
            updated_at: String::new(),
        };
        // 预设在无自定义内容时使用内置模板
        assert!(nginx_rewrite_block(&mk("laravel", "")).contains("$query_string"));
        // 用户基于模板编辑后保存的内容优先
        let edited = mk(
            "laravel",
            "location / {\n        try_files $uri /custom.php;\n    }",
        );
        assert!(nginx_rewrite_block(&edited).contains("/custom.php"));
        let ap_edited = mk(
            "wordpress",
            "RewriteEngine On\nRewriteRule ^old$ /new [R=301,L]",
        );
        let ap = apache_rewrite_block(&ap_edited);
        assert!(
            ap.contains("    RewriteEngine On\n    RewriteRule ^old$ /new [R=301,L]\n"),
            "{ap}"
        );
        // none 始终回退默认
        assert!(nginx_rewrite_block(&mk("none", "whatever"))
            .contains("try_files $uri $uri/ /index.php"));
        assert_eq!(apache_rewrite_block(&mk("none", "whatever")), "");
        // Nginx 自定义伪静态（location / if ...）切到 Apache 时不能原样写入，回退到 Apache 预设规则
        let cross = mk(
            "thinkphp",
            "location / {\n        if (!-e $request_filename) {\n            rewrite ^(.*)$ /index.php?s=$1 last;\n        }\n    }",
        );
        let ap_cross = apache_rewrite_block(&cross);
        assert!(
            ap_cross.contains("RewriteRule ^(.*)$ index.php?s=$1 [QSA,PT,L]"),
            "{ap_cross}"
        );
        assert!(!ap_cross.contains("location"));
        let strip = render_site_apache(&cross, Path::new("D:/logs")).unwrap();
        assert!(!strip.contains("location /"));
        // 自定义预设下的 Nginx 内容回退为 Apache 通用规则
        let cross_custom = mk(
            "custom",
            "location / {\n        try_files $uri $uri/ /index.php?$query_string;\n    }",
        );
        let ap_cc = apache_rewrite_block(&cross_custom);
        assert!(ap_cc.contains("RewriteEngine On"), "{ap_cc}");
        assert!(!ap_cc.contains("location"));
    }

    #[test]
    fn nginx_site_template_uses_include_not_hardcoded_port() {
        let site = Site {
            id: "a".into(),
            kind: crate::sites::SiteKind::Php,
            name: "A".into(),
            group: String::new(),
            root: PathBuf::from(r"D:\www\a"),
            hosts: vec!["a.test".into()],
            php_version: Some("8.3".into()),
            listen_port: 80,
            address_mode: crate::sites::AddressMode::Hosts,
            cli: None,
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
        let out = render_site_nginx(&site).unwrap();
        assert!(out.contains("include conf.d/php/enable-php-83.conf;"));
        assert!(!out.contains("fastcgi_pass"));
        assert!(out.contains("root \"D:/www/a\";"));
        let apache = render_site_apache(&site, Path::new(r"D:\root\runtime\apache\logs")).unwrap();
        assert!(apache.contains("SetHandler \"proxy:fcgi://127.0.0.1:9083/\""));
        assert!(apache.contains(
            "ProxyFCGISetEnvIf \"true\" SCRIPT_FILENAME \"%{DOCUMENT_ROOT}%{reqenv:SCRIPT_NAME}\""
        ));
        assert!(apache.contains("ServerName a.test"));
        let static_site = Site {
            kind: crate::sites::SiteKind::Static,
            php_version: None,
            ..site.clone()
        };
        let nginx_static = render_site_nginx(&static_site).unwrap();
        assert!(!nginx_static.contains("enable-php"));
        let apache_static = render_site_apache(&static_site, Path::new(r"D:\logs")).unwrap();
        assert!(!apache_static.contains("proxy:fcgi"));
    }

    #[test]
    fn site_templates_https_auto_ssl_and_force_redirect() {
        let base = Site {
            id: "a".into(),
            kind: crate::sites::SiteKind::Php,
            name: "A".into(),
            group: String::new(),
            root: PathBuf::from("D:/www/a"),
            hosts: vec!["a.test".into()],
            php_version: Some("8.3".into()),
            listen_port: 80,
            address_mode: crate::sites::AddressMode::Hosts,
            cli: None,
            enabled: true,
            https_enabled: true,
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
        let tls = SiteTlsCtx {
            https_port: 443,
            http_port: Some(80),
            cert: "D:/ssl/cert.pem".into(),
            key: "D:/ssl/key.pem".into(),
        };
        // 同时开启 HTTP + HTTPS，不强制跳转
        let ng = render_site_nginx_tls(&base, Some(&tls)).unwrap();
        assert!(ng.contains("listen 80;"));
        assert!(ng.contains("listen 443 ssl;"));
        assert!(ng.contains("ssl_certificate \"D:/ssl/cert.pem\";"));
        assert!(ng.contains("ssl_certificate_key \"D:/ssl/key.pem\";"));
        assert!(!ng.contains("return 302"));
        assert!(!ng.contains("return 301"));
        // 强制 HTTPS：HTTP 临时跳转（302 不写入浏览器永久缓存，关闭后立即恢复 HTTP）

        let forced = Site {
            force_https: true,
            ..base.clone()
        };
        let ngf = render_site_nginx_tls(&forced, Some(&tls)).unwrap();
        assert!(ngf.contains("listen 80;"));
        assert!(ngf.contains("return 302 https://$host$request_uri;"));
        assert!(ngf.contains("listen 443 ssl;"));
        let ap = render_site_apache_tls(&forced, Path::new("D:/logs"), Some(&tls)).unwrap();
        assert!(ap.contains("<VirtualHost *:80>"));
        assert!(ap.contains("Redirect temp / https://a.test/"));
        assert!(ap.contains("<VirtualHost *:443>"));
        assert!(ap.contains("SSLEngine on"));
        assert!(ap.contains("SSLCertificateFile \"D:/ssl/cert.pem\""));
        assert!(ap.contains("SSLCertificateKeyFile \"D:/ssl/key.pem\""));
        // 自定义 HTTPS 端口：跳转地址带端口
        let tls2 = SiteTlsCtx {
            https_port: 8443,
            http_port: Some(8080),
            ..tls.clone()
        };
        let ng2 = render_site_nginx_tls(&forced, Some(&tls2)).unwrap();
        assert!(ng2.contains("listen 8080;"));
        assert!(ng2.contains("listen 8443 ssl;"));
        assert!(ng2.contains("return 302 https://$host:8443$request_uri;"));
        let ap2 = render_site_apache_tls(&forced, Path::new("D:/logs"), Some(&tls2)).unwrap();
        assert!(ap2.contains("<VirtualHost *:8080>"));
        assert!(ap2.contains("Redirect temp / https://a.test:8443/"));
        assert!(ap2.contains("<VirtualHost *:8443>"));
        // 端口模式：监听端口直接 SSL，无跳转块
        let port_site = Site {
            kind: crate::sites::SiteKind::Static,
            php_version: None,
            address_mode: crate::sites::AddressMode::Port,
            listen_port: 8081,
            hosts: vec![],
            force_https: false,
            ..base.clone()
        };
        let tls_port = SiteTlsCtx {
            https_port: 8081,
            http_port: None,
            ..tls.clone()
        };
        let ngp = render_site_nginx_tls(&port_site, Some(&tls_port)).unwrap();
        assert!(ngp.contains("listen 8081 ssl;"));
        assert!(!ngp.contains("return 302"));
        assert!(!ngp.contains("return 301"));
        let app =
            render_site_apache_tls(&port_site, Path::new("D:/logs"), Some(&tls_port)).unwrap();
        assert!(app.contains("<VirtualHost *:8081>"));
        assert!(app.contains("SSLEngine on"));
        assert!(!app.contains("Redirect temp"));
        // 关闭 HTTPS 后：仅 HTTP 监听，不再输出 ssl 或任何跳转
        let off = Site {
            https_enabled: false,
            force_https: false,
            ..base.clone()
        };
        let ngo = render_site_nginx_tls(&off, Some(&tls)).unwrap();
        assert!(ngo.contains("listen 80;"));
        assert!(!ngo.contains("listen 443"));
        assert!(!ngo.contains("ssl_certificate"));
        assert!(!ngo.contains("return 30"));
        let apo = render_site_apache_tls(&off, Path::new("D:/logs"), Some(&tls)).unwrap();
        assert!(apo.contains("<VirtualHost *:80>"));
        assert!(!apo.contains("<VirtualHost *:443>"));
        assert!(!apo.contains("SSLEngine on"));
        assert!(!apo.contains("Redirect temp"));
    }

    #[test]
    fn enable_php_supports_path_info() {
        let paths = fake_paths("D:/PHPDevo");
        let out = render_enable_php("7.3", &paths).unwrap();
        // 支持 /index.php/admin/index/index.html 这类 PATH_INFO 形式
        assert!(out.contains("location ~ \\.php(/|$) {"));
        assert!(out.contains("fastcgi_split_path_info ^(.+?\\.php)(/.*)$;"));
        assert!(out.contains("fastcgi_param  PATH_INFO        $fastcgi_path_info;"));
        assert!(out.contains("fastcgi_pass   127.0.0.1:9073;"));
        // 脚本不存在时返回 404（不能用 try_files：它会清空 $fastcgi_path_info）
        assert!(out.contains("if (!-f $document_root$fastcgi_script_name)"));
        assert!(!out.contains("try_files $fastcgi_script_name =404;"));
    }
}

#[cfg(test)]
mod native_ini_tests {
    use super::*;
    use std::path::PathBuf;

    fn fake_paths() -> Paths {
        let r = PathBuf::from("D:/PHPDevo");
        Paths {
            runtime: r.join("runtime"),
            servers: r.join("servers"),
            config: r.join("config"),
            data: r.join("data"),
            logs: r.join("logs"),
            cache: r.join("cache"),
            state: r.join("state"),
            root: r,
        }
    }

    #[test]
    fn mysql_84_ini_enables_native_password_plugin() {
        let p = fake_paths();
        let on = render_my_ini("mysql", "mysql-8.4", &p, 3306, true).unwrap();
        assert!(on.contains("mysql_native_password=ON"));
        assert!(on.contains("authentication_policy=mysql_native_password,,"));
        let off = render_my_ini("mariadb", "mariadb-11.8", &p, 3307, false).unwrap();
        assert!(!off.contains("mysql_native_password"));
        let m57 = render_my_ini("mysql", "mysql-5.7", &p, 3306, false).unwrap();
        assert!(!m57.contains("mysql_native_password"));
    }
}
