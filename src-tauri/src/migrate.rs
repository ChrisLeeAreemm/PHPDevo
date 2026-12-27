//! 迁移助手：扫描 phpStudy（小皮）/ XAMPP / WampServer / Laragon / 宝塔 等已有环境中的站点与数据库，
//! 解析 Nginx / Apache vhost、自动修正 ThinkPHP / Laravel 的 public 根目录、识别伪静态预设，供一键迁移。

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::Regex;
use serde::Serialize;

use crate::error::AppError;
use crate::platform::run_capture;
use crate::sites::{is_valid_host, slugify, Site};

#[derive(Clone, Debug, Serialize)]
pub struct DetectedSite {
    pub name: String,
    /// 迁移后的有效根目录（已自动修正 public 入口）
    pub root: String,
    pub domains: Vec<String>,
    pub port: u16,
    pub php_version: Option<String>,
    pub rewrite_preset: String,
    pub rewrite_custom: String,
    pub https: bool,
    /// php | static
    pub kind: String,
    pub source: String,
    pub exists: bool,
    pub conflict: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DetectedDbServer {
    pub engine: String,
    pub port: u16,
    pub client_exe: String,
    pub dump_exe: String,
    pub reachable: bool,
    pub used_password: Option<String>,
    pub databases: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DetectedEnv {
    pub id: String,
    pub label: String,
    pub root: String,
    pub sites: Vec<DetectedSite>,
    pub db_servers: Vec<DetectedDbServer>,
    pub php_versions: Vec<String>,
    pub warnings: Vec<String>,
}

const SYSTEM_DBS: [&str; 4] = ["information_schema", "performance_schema", "mysql", "sys"];

fn read_text(p: &Path) -> String {
    fs::read(p)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default()
}

fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

fn child_files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|x| x.eq_ignore_ascii_case(ext))
                    .unwrap_or(false)
        })
        .collect();
    v.sort();
    v
}

fn file_name_lower(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// 递归查找 vhost 风格的 `.conf` 文件（限制深度与数量，避免扫描过大目录）。
fn find_conf_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() >= 200 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name()
                .map(|n| n.to_string_lossy().starts_with('.'))
                .unwrap_or(false)
            {
                continue;
            }
            find_conf_files(&p, depth - 1, out);
        } else if p
            .extension()
            .map(|x| x.eq_ignore_ascii_case("conf"))
            .unwrap_or(false)
        {
            out.push(p);
        }
        if out.len() >= 200 {
            return;
        }
    }
}

fn known_envs() -> Vec<(&'static str, &'static str, Vec<&'static str>)> {
    vec![
        (
            "phpstudy",
            "phpStudy（小皮面板）",
            vec![
                "D:/phpstudy_pro",
                "C:/phpstudy_pro",
                "E:/phpstudy_pro",
                "D:/phpStudy",
                "C:/phpStudy",
                "D:/PHPTutorial",
                "C:/PHPTutorial",
            ],
        ),
        ("xampp", "XAMPP", vec!["C:/xampp", "D:/xampp", "E:/xampp"]),
        (
            "wamp",
            "WampServer",
            vec!["C:/wamp64", "D:/wamp64", "C:/wamp", "D:/wamp"],
        ),
        (
            "laragon",
            "Laragon",
            vec!["C:/laragon", "D:/laragon", "E:/laragon"],
        ),
        (
            "bt",
            "宝塔 Windows",
            vec!["C:/BtSoft", "D:/BtSoft", "E:/BtSoft"],
        ),
    ]
}

fn is_env(kind: &str, p: &Path) -> bool {
    if !p.is_dir() {
        return false;
    }
    match kind {
        "phpstudy" => {
            p.join("WWW").is_dir()
                || p.join("Extensions").is_dir()
                || p.join("PHPTutorial").is_dir()
        }
        "xampp" => {
            p.join("htdocs").is_dir() || (p.join("apache").is_dir() && p.join("php").is_dir())
        }
        "wamp" => {
            p.join("bin").join("apache").is_dir()
                || (p.join("www").is_dir() && p.join("bin").join("mysql").is_dir())
        }
        "laragon" => p.join("etc").join("nginx").is_dir() || p.join("www").is_dir(),
        "bt" => p.join("wwwroot").is_dir() || p.join("panel").is_dir(),
        _ => false,
    }
}

/// 扫描本机已知集成环境 + 用户指定的额外目录。
pub fn scan(extra_roots: &[String]) -> Vec<DetectedEnv> {
    let mut envs: Vec<DetectedEnv> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (kind, label, candidates) in known_envs() {
        for cand in candidates {
            let p = PathBuf::from(cand);
            if !is_env(kind, &p) {
                continue;
            }
            let key = p.to_string_lossy().to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            envs.push(scan_env(kind, label, &p));
        }
    }
    for raw in extra_roots {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let p = PathBuf::from(raw);
        if !p.is_dir() {
            continue;
        }
        let key = p.to_string_lossy().to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let label = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| raw.to_string());
        envs.push(scan_env("custom", &label, &p));
    }
    envs
}

/// 用 PHPDevo 已有站点填充冲突提示（同名或同域名）。
pub fn fill_conflicts(envs: &mut [DetectedEnv], existing: &[Site]) {
    for env in envs.iter_mut() {
        for s in env.sites.iter_mut() {
            let id = slugify(&s.name);
            if let Some(e) = existing.iter().find(|e| {
                e.id == id
                    || e.hosts
                        .iter()
                        .any(|h| s.domains.iter().any(|d| d.eq_ignore_ascii_case(h)))
            }) {
                s.conflict = Some(format!("已存在站点「{}」（{}）", e.name, e.id));
            }
        }
    }
}

fn scan_env(kind: &str, label: &str, root: &Path) -> DetectedEnv {
    let mut warnings = Vec::new();
    let php_versions = detect_php_versions(kind, root);
    let sites = scan_sites(kind, root, &mut warnings);
    let db_servers = scan_db_servers(kind, root);
    DetectedEnv {
        id: kind.to_string(),
        label: label.to_string(),
        root: root.to_string_lossy().to_string(),
        sites,
        db_servers,
        php_versions,
        warnings,
    }
}

// ---------------------------------------------------------------- PHP 版本

fn detect_php_versions(kind: &str, root: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |v: String| {
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    };
    let ver_re = Regex::new(r"(?i)php[-_]?(\d)\.?(\d)").unwrap();
    let dirs: Vec<PathBuf> = match kind {
        "phpstudy" => child_dirs(&root.join("Extensions").join("php")),
        "wamp" => child_dirs(&root.join("bin").join("php")),
        "laragon" => child_dirs(&root.join("bin").join("php")),
        "bt" => child_dirs(&root.join("php")),
        "xampp" => {
            let exe = root.join("php").join("php.exe");
            if exe.is_file() {
                if let Ok(o) = run_capture(
                    &exe,
                    &[OsString::from("-r"), OsString::from("echo PHP_VERSION;")],
                    Duration::from_secs(3),
                ) {
                    let s = String::from_utf8_lossy(&o.stdout);
                    if let Some(v) = version_major_minor(s.trim()) {
                        push(v);
                    }
                }
            }
            vec![]
        }
        _ => child_dirs(root),
    };
    for d in dirs {
        let name = file_name_lower(&d);
        if let Some(c) = ver_re.captures(&name) {
            push(format!("{}.{}", &c[1], &c[2]));
        }
    }
    out.sort();
    out.dedup();
    out
}

fn version_major_minor(s: &str) -> Option<String> {
    let mut parts = s.trim().split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    if major.chars().all(|c| c.is_ascii_digit()) && minor.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{major}.{minor}"))
    } else {
        None
    }
}

// ---------------------------------------------------------------- 站点扫描

fn scan_sites(kind: &str, root: &Path, warnings: &mut Vec<String>) -> Vec<DetectedSite> {
    let mut vhost_files: Vec<PathBuf> = Vec::new();
    match kind {
        "phpstudy" => {
            for ext in child_dirs(&root.join("Extensions")) {
                let n = file_name_lower(&ext);
                if n.starts_with("nginx") || n.starts_with("apache") {
                    vhost_files.extend(child_files(&ext.join("conf").join("vhosts"), "conf"));
                }
            }
        }
        "xampp" => {
            let f = root
                .join("apache")
                .join("conf")
                .join("extra")
                .join("httpd-vhosts.conf");
            if f.is_file() {
                vhost_files.push(f);
            }
        }
        "wamp" => {
            for a in child_dirs(&root.join("bin").join("apache")) {
                let f = a.join("conf").join("extra").join("httpd-vhosts.conf");
                if f.is_file() {
                    vhost_files.push(f);
                }
            }
        }
        "laragon" => {
            vhost_files.extend(child_files(
                &root.join("etc").join("nginx").join("sites-enabled"),
                "conf",
            ));
            vhost_files.extend(child_files(
                &root.join("etc").join("nginx").join("auto"),
                "conf",
            ));
        }
        "bt" => {
            vhost_files.extend(child_files(
                &root.join("panel").join("vhost").join("nginx"),
                "conf",
            ));
            vhost_files.extend(child_files(
                &root.join("panel").join("vhost").join("apache"),
                "conf",
            ));
        }
        "custom" => {
            let mut found = Vec::new();
            find_conf_files(root, 3, &mut found);
            for f in found {
                let t = read_text(&f);
                if t.contains("server_name") || t.contains("<VirtualHost") {
                    vhost_files.push(f);
                }
            }
        }
        _ => {}
    }

    let mut sites: Vec<DetectedSite> = Vec::new();
    for f in &vhost_files {
        let text = read_text(f);
        if text.trim().is_empty() {
            continue;
        }
        if text.contains("<VirtualHost") {
            parse_apache_vhosts(&text, f, &mut sites);
        } else if text.contains("server_name") {
            parse_nginx_vhosts(&text, f, &mut sites);
        }
    }

    // WWW / htdocs / www / wwwroot 下未被 vhost 覆盖的目录也作为候选站点
    let www_dirs: Vec<PathBuf> = match kind {
        "phpstudy" => vec![root.join("WWW")],
        "xampp" => vec![root.join("htdocs")],
        "wamp" => vec![root.join("www")],
        "laragon" => vec![root.join("www")],
        "bt" => vec![root.join("wwwroot")],
        "custom" => vec![root.to_path_buf()],
        _ => vec![],
    };
    for www in www_dirs {
        if kind == "custom" {
            if let Some(s) = site_from_dir(&www) {
                push_dir_site(&mut sites, s);
            }
        }
        for d in child_dirs(&www) {
            if let Some(s) = site_from_dir(&d) {
                push_dir_site(&mut sites, s);
            }
        }
    }
    if vhost_files.is_empty() && sites.is_empty() {
        warnings.push("未发现站点配置或站点目录".to_string());
    }
    sites
}

/// 目录兜底站点：仅当该根目录尚未被 vhost 配置覆盖时加入。
/// 已有 vhost 的站点默认维持原项目配置的域名（不追加目录推断的 `<目录名>.test`）。
fn push_dir_site(out: &mut Vec<DetectedSite>, s: DetectedSite) {
    let key = s.root.replace('\\', "/").to_lowercase();
    if out
        .iter()
        .any(|x| x.root.replace('\\', "/").to_lowercase() == key)
    {
        return;
    }
    out.push(s);
}

fn push_site(out: &mut Vec<DetectedSite>, s: DetectedSite) {
    let key = s.root.replace('\\', "/").to_lowercase();
    if let Some(e) = out
        .iter_mut()
        .find(|x| x.root.replace('\\', "/").to_lowercase() == key)
    {
        for d in s.domains {
            if !e.domains.contains(&d) {
                e.domains.push(d);
            }
        }
        if e.php_version.is_none() {
            e.php_version = s.php_version;
        }
        if e.rewrite_preset == "none" && s.rewrite_preset != "none" {
            e.rewrite_preset = s.rewrite_preset;
        }
        return;
    }
    out.push(s);
}

fn nginx_server_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while let Some(pos) = text[i..].find("server") {
        let start = i + pos;
        // 跳过 server_name / server_tokens 等标识符
        let prev = text[..start].chars().next_back();
        if prev
            .map(|c| c.is_alphanumeric() || c == '_')
            .unwrap_or(false)
        {
            i = start + 6;
            continue;
        }
        let after = &text[start + 6..];
        let trimmed = after.trim_start();
        if let Some(rest) = trimmed.strip_prefix('{') {
            let open = start + 6 + (after.len() - trimmed.len());
            let mut depth = 0i32;
            let mut end = None;
            for (j, ch) in text[open..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(open + j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(e) = end {
                let _ = rest;
                blocks.push(text[start..=e].to_string());
                i = e + 1;
                continue;
            }
        }
        i = start + 6;
    }
    blocks
}

fn parse_nginx_vhosts(text: &str, source: &Path, out: &mut Vec<DetectedSite>) {
    let sn_re = Regex::new(r"(?is)server_name\s+([^;]+);").unwrap();
    let root_re = Regex::new(r"(?is)(?:^|\s)root\s+([^;]+);").unwrap();
    let listen_re = Regex::new(r"(?is)listen\s+([^;]+);").unwrap();
    for block in nginx_server_blocks(text) {
        let Some(sn) = sn_re.captures(&block) else {
            continue;
        };
        let mut domains: Vec<String> = Vec::new();
        for tok in sn[1].split_whitespace() {
            let t = tok.trim().trim_matches('"').to_lowercase();
            if t == "_" || t == "localhost" || t.starts_with('*') || t.starts_with('~') {
                continue;
            }
            if is_valid_host(&t) && !domains.contains(&t) {
                domains.push(t);
            }
        }
        if domains.is_empty() {
            continue;
        }
        let Some(rm) = root_re.captures(&block) else {
            continue;
        };
        let raw_root = rm[1].trim().trim_matches('"').trim_matches('\'');
        if raw_root.is_empty() {
            continue;
        }
        let mut port = 80u16;
        let mut https = block.contains("ssl_certificate");
        for lm in listen_re.captures_iter(&block) {
            let v = &lm[1];
            if v.contains("ssl") {
                https = true;
            }
            if let Some(p) = first_port(v) {
                if port == 80 || p == 443 {
                    port = p;
                }
            }
        }
        if port == 443 {
            https = true;
        }
        let php_version = detect_php_version_in(&block);
        if let Some(s) = build_site(
            Path::new(raw_root),
            domains,
            port,
            https,
            php_version,
            source,
            None,
        ) {
            push_site(out, s);
        }
    }
}

fn parse_apache_vhosts(text: &str, source: &Path, out: &mut Vec<DetectedSite>) {
    let block_re = Regex::new(r"(?is)<VirtualHost[^>]*>(.*?)</VirtualHost>").unwrap();
    let header_re = Regex::new(r"(?is)<VirtualHost\s+([^>]*)>").unwrap();
    let sn_re = Regex::new(r"(?im)^\s*ServerName\s+(\S+)").unwrap();
    let alias_re = Regex::new(r"(?im)^\s*ServerAlias\s+(.+)").unwrap();
    let root_re = Regex::new(r#"(?im)^\s*DocumentRoot\s+"?([^"\r\n]+)"?"#).unwrap();
    for cap in block_re.captures_iter(text) {
        let body = &cap[1];
        let Some(rm) = root_re.captures(body) else {
            continue;
        };
        let raw_root = rm[1].trim().trim_matches('"').trim_matches('\'');
        if raw_root.is_empty() {
            continue;
        }
        let mut domains: Vec<String> = Vec::new();
        if let Some(m) = sn_re.captures(body) {
            let t = m[1].trim().trim_matches('"').to_lowercase();
            if is_valid_host(&t) {
                domains.push(t);
            }
        }
        if let Some(m) = alias_re.captures(body) {
            for tok in m[1].split_whitespace() {
                let t = tok.trim().trim_matches('"').to_lowercase();
                if is_valid_host(&t) && !domains.contains(&t) {
                    domains.push(t);
                }
            }
        }
        if domains.is_empty() {
            continue;
        }
        let mut port = 80u16;
        let full = &cap[0];
        if let Some(h) = header_re.captures(full) {
            if let Some(p) = first_port(&h[1]) {
                port = p;
            }
        }
        let https = port == 443 || body.to_lowercase().contains("ssleengine on");
        let php_version = detect_php_version_in(body);
        if let Some(s) = build_site(
            Path::new(raw_root),
            domains,
            port,
            https,
            php_version,
            source,
            None,
        ) {
            push_site(out, s);
        }
    }
}

fn first_port(s: &str) -> Option<u16> {
    let re = Regex::new(r"(?::|\s|^)(\d{2,5})(?:\s|$|;|,)").unwrap();
    re.captures(s)
        .and_then(|c| c[1].parse::<u16>().ok())
        .filter(|p| *p > 0)
}

fn detect_php_version_in(text: &str) -> Option<String> {
    let patterns = [
        r"(?i)enable-php-(\d)(\d)",
        r"(?i)php-cgi-(\d)(\d)",
        r"(?i)php[-_]?(\d)\.(\d)",
    ];
    for p in patterns {
        if let Ok(re) = Regex::new(p) {
            if let Some(c) = re.captures(text) {
                return Some(format!("{}.{}", &c[1], &c[2]));
            }
        }
    }
    None
}

/// 由项目目录构造候选站点（用于 WWW / htdocs / www 子目录）。
fn site_from_dir(dir: &Path) -> Option<DetectedSite> {
    if !dir.is_dir() {
        return None;
    }
    let effective = if dir.join("public").join("index.php").is_file()
        && (!dir.join("index.php").is_file() || framework_from_composer(dir).is_some())
    {
        dir.join("public")
    } else {
        dir.to_path_buf()
    };
    let has_entry = effective.join("index.php").is_file()
        || effective.join("index.html").is_file()
        || effective.join("index.htm").is_file();
    if !has_entry {
        return None;
    }
    let name = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "site".to_string());
    let slug = {
        let s = slugify(&name);
        if s.is_empty() {
            "site".to_string()
        } else {
            s
        }
    };
    build_site(
        dir,
        vec![format!("{slug}.test")],
        80,
        false,
        None,
        dir,
        Some(name),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_site(
    raw_root: &Path,
    mut domains: Vec<String>,
    port: u16,
    https: bool,
    php_version: Option<String>,
    source: &Path,
    name_override: Option<String>,
) -> Option<DetectedSite> {
    let (root, project_root, mut warnings) = resolve_site_root(raw_root);
    let exists = root.is_dir();
    if !exists {
        warnings.push(format!("根目录不存在：{}", root.display()));
    }
    let name = name_override.unwrap_or_else(|| {
        let n = raw_root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "site".to_string());
        if n.eq_ignore_ascii_case("public") {
            raw_root
                .parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or(n)
        } else {
            n
        }
    });
    if domains.is_empty() {
        let s = slugify(&name);
        let s = if s.is_empty() { "site".to_string() } else { s };
        domains.push(format!("{s}.test"));
    }
    let preset = detect_preset(&root, &project_root);
    let kind = if has_php_entry(&root) {
        "php"
    } else {
        "static"
    };
    Some(DetectedSite {
        name,
        root: root.to_string_lossy().replace('\\', "/"),
        domains,
        port: if port == 443 { 443 } else { port },
        php_version,
        rewrite_preset: preset,
        rewrite_custom: String::new(),
        https,
        kind: kind.to_string(),
        source: source.to_string_lossy().replace('\\', "/"),
        exists,
        conflict: None,
        warnings,
    })
}

fn has_php_entry(root: &Path) -> bool {
    if root.join("index.php").is_file() {
        return true;
    }
    child_files(root, "php")
        .into_iter()
        .next()
        .map(|p| !p.ends_with("composer.json"))
        .unwrap_or(false)
}

/// 若项目根指向 ThinkPHP / Laravel 项目根且存在 `public/index.php`，自动修正为 `public` 入口目录。
fn resolve_site_root(raw: &Path) -> (PathBuf, PathBuf, Vec<String>) {
    let mut warnings = Vec::new();
    let project_root = raw.to_path_buf();
    let mut root = raw.to_path_buf();
    let public = raw.join("public");
    if public.join("index.php").is_file() {
        let has_root_index = raw.join("index.php").is_file();
        let is_framework =
            framework_from_composer(raw).is_some() || framework_from_composer(&public).is_some();
        if !has_root_index || is_framework {
            root = public;
            warnings.push("检测到入口位于 public/index.php，根目录已自动指向 public".to_string());
        }
    }
    (root, project_root, warnings)
}

/// 从 composer.json 识别常见 PHP 框架。
fn framework_from_composer(dir: &Path) -> Option<&'static str> {
    let p = dir.join("composer.json");
    let text = fs::read_to_string(&p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let mut keys: Vec<String> = Vec::new();
    for sec in ["require", "require-dev"] {
        if let Some(obj) = v.get(sec).and_then(|x| x.as_object()) {
            keys.extend(obj.keys().cloned());
        }
    }
    for k in keys {
        let k = k.to_lowercase();
        if k == "topthink/framework" || k == "topthink/think" {
            return Some("thinkphp");
        }
        if k == "laravel/framework" {
            return Some("laravel");
        }
        if k == "codeigniter4/framework" {
            return Some("codeigniter");
        }
        if k == "yiisoft/yii2" {
            return Some("yii2");
        }
    }
    None
}

fn detect_preset(root: &Path, project_root: &Path) -> String {
    if let Some(fw) =
        framework_from_composer(project_root).or_else(|| framework_from_composer(root))
    {
        return fw.to_string();
    }
    for d in [project_root, root] {
        if d.join("wp-config.php").is_file() || d.join("wp-includes").is_dir() {
            return "wordpress".to_string();
        }
    }
    for f in ["nginx.htaccess", ".htaccess"] {
        for d in [project_root, root] {
            let t = read_text(&d.join(f)).to_lowercase();
            if t.is_empty() {
                continue;
            }
            if t.contains("index.php?s=") {
                return "thinkphp".to_string();
            }
            if t.contains("wp-") || t.contains("wordpress") {
                return "wordpress".to_string();
            }
            if t.contains("laravel") {
                return "laravel".to_string();
            }
        }
    }
    "none".to_string()
}

// ---------------------------------------------------------------- 数据库扫描

fn scan_db_servers(kind: &str, root: &Path) -> Vec<DetectedDbServer> {
    let mut found: Vec<(String, PathBuf, PathBuf, u16)> = Vec::new(); // (engine, client, dump, port)
    let mut add = |engine: &str, bin_dir: &Path, port: u16| {
        let client = bin_dir.join("mysql.exe");
        if !client.is_file() {
            return;
        }
        let dump = if engine == "mariadb" && bin_dir.join("mariadb-dump.exe").is_file() {
            bin_dir.join("mariadb-dump.exe")
        } else {
            bin_dir.join("mysqldump.exe")
        };
        found.push((engine.to_string(), client, dump, port));
    };
    match kind {
        "phpstudy" => {
            for d in child_dirs(&root.join("Extensions")) {
                let n = file_name_lower(&d);
                if n.starts_with("mysql") || n.starts_with("mariadb") {
                    let port = port_from_ini(&d).unwrap_or(3306);
                    let engine = if n.starts_with("mariadb") {
                        "mariadb"
                    } else {
                        "mysql"
                    };
                    add(engine, &d.join("bin"), port);
                }
            }
        }
        "xampp" => add("mysql", &root.join("mysql").join("bin"), 3306),
        "wamp" => {
            for d in child_dirs(&root.join("bin").join("mysql")) {
                add("mysql", &d.join("bin"), port_from_ini(&d).unwrap_or(3306));
            }
        }
        "laragon" => {
            for d in child_dirs(&root.join("bin").join("mysql")) {
                add("mysql", &d.join("bin"), port_from_ini(&d).unwrap_or(3306));
            }
        }
        "bt" => {
            for d in child_dirs(&root.join("mysql")) {
                add("mysql", &d.join("bin"), port_from_ini(&d).unwrap_or(3306));
            }
        }
        "custom" => {
            let mut confs = Vec::new();
            find_conf_files(root, 2, &mut confs);
            for c in confs {
                let name = file_name_lower(&c);
                if name.contains("vhost") || name == "nginx.conf" || name == "httpd.conf" {
                    continue;
                }
                if name == "my.ini" {
                    let bin = c.parent().map(|p| p.join("bin")).unwrap_or_default();
                    add(
                        "mysql",
                        &bin,
                        port_from_ini(c.parent().unwrap_or(root)).unwrap_or(3306),
                    );
                }
            }
            for d in child_dirs(&root.join("mysql")) {
                add("mysql", &d.join("bin"), port_from_ini(&d).unwrap_or(3306));
            }
        }
        _ => {}
    }
    // 去重（同端口只探测一次）
    let mut seen_ports: Vec<u16> = Vec::new();
    let mut out: Vec<DetectedDbServer> = Vec::new();
    for (engine, client, dump, port) in found {
        if seen_ports.contains(&port) {
            continue;
        }
        seen_ports.push(port);
        let mut reachable = false;
        let mut used_password = None;
        let mut databases = Vec::new();
        let mut error = None;
        let mut last_err = String::new();
        for pwd in ["root", ""] {
            match probe_databases(&client, port, "root", pwd) {
                Ok(dbs) => {
                    reachable = true;
                    used_password = Some(pwd.to_string());
                    databases = dbs;
                    break;
                }
                Err(e) => last_err = e.message().to_string(),
            }
        }
        if !reachable {
            error = Some(format!(
                "未连接：请先启动原环境 MySQL（127.0.0.1:{port}）或手动输入 root 密码重试（{}）",
                truncate(&last_err, 120)
            ));
        }
        out.push(DetectedDbServer {
            engine,
            port,
            client_exe: client.to_string_lossy().to_string(),
            dump_exe: dump.to_string_lossy().to_string(),
            reachable,
            used_password,
            databases,
            error,
        });
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.trim().replace(['\r', '\n'], " ");
    if s.chars().count() <= max {
        s
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

fn port_from_ini(dir: &Path) -> Option<u16> {
    let re = Regex::new(r"(?im)^\s*port\s*=\s*(\d+)").unwrap();
    for name in ["my.ini", "my.cnf"] {
        let p = dir.join(name);
        if !p.is_file() {
            continue;
        }
        let t = read_text(&p);
        if let Some(c) = re.captures(&t) {
            if let Ok(v) = c[1].parse::<u16>() {
                if v > 0 {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// 连接旧数据库并列出用户库（排除系统库）。失败返回错误信息（密码错误 / 未启动 / 超时）。
pub fn probe_databases(
    client_exe: &Path,
    port: u16,
    user: &str,
    password: &str,
) -> Result<Vec<String>, AppError> {
    let mut args: Vec<OsString> = vec![
        OsString::from("-h127.0.0.1"),
        OsString::from(format!("-P{port}")),
        OsString::from(format!("-u{user}")),
    ];
    if !password.is_empty() {
        args.push(OsString::from(format!("-p{password}")));
    }
    args.extend([
        OsString::from("-N"),
        OsString::from("-B"),
        OsString::from("-e"),
        OsString::from("SHOW DATABASES"),
    ]);
    let out = run_capture(client_exe, &args, Duration::from_secs(3))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(AppError::runtime(if msg.is_empty() {
            "连接失败".to_string()
        } else {
            msg
        }));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !SYSTEM_DBS.contains(&l.to_lowercase().as_str()))
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("phpdevo_mig_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn parses_phpstudy_nginx_vhost_and_fixes_public_root() {
        let dir = temp_dir("tp");
        let proj = dir.join("demo");
        fs::create_dir_all(proj.join("public")).unwrap();
        fs::write(proj.join("public").join("index.php"), "<?php").unwrap();
        fs::write(
            proj.join("composer.json"),
            r#"{"require":{"topthink/framework":"^5.0"}}"#,
        )
        .unwrap();
        let vhost = format!(
            r#"server {{
        listen        80;
        server_name  demo.local;
        root   "{}";
        location ~ \.php(.*)$ {{
            fastcgi_pass   127.0.0.1:9000;
        }}
    }}"#,
            proj.to_string_lossy().replace('\\', "/")
        );
        let mut out = Vec::new();
        parse_nginx_vhosts(&vhost, Path::new("vhosts/demo.local_80.conf"), &mut out);
        assert_eq!(out.len(), 1);
        let s = &out[0];
        assert_eq!(s.domains, vec!["demo.local".to_string()]);
        assert_eq!(s.name, "demo");
        assert!(s.root.replace('\\', "/").ends_with("demo/public"));
        assert_eq!(s.rewrite_preset, "thinkphp");
        assert_eq!(s.kind, "php");
        assert!(!s.https);
        assert!(s.warnings.iter().any(|w| w.contains("public/index.php")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_nginx_php_version_and_https() {
        let dir = temp_dir("https");
        fs::create_dir_all(&dir).unwrap();
        let vhost = format!(
            r#"server {{
        listen 443 ssl;
        server_name a.test b.test;
        root "{}";
        include enable-php-73.conf;
        ssl_certificate cert.pem;
        ssl_certificate_key key.pem;
    }}"#,
            dir.to_string_lossy().replace('\\', "/")
        );
        let mut out = Vec::new();
        parse_nginx_vhosts(&vhost, Path::new("v.conf"), &mut out);
        assert_eq!(out.len(), 1);
        let s = &out[0];
        assert_eq!(s.domains, vec!["a.test".to_string(), "b.test".to_string()]);
        assert_eq!(s.php_version.as_deref(), Some("7.3"));
        assert!(s.https);
        assert_eq!(s.port, 443);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_apache_vhost() {
        let dir = temp_dir("apache");
        let www = dir.join("www");
        fs::create_dir_all(&www).unwrap();
        fs::write(www.join("index.php"), "<?php").unwrap();
        let vhost = format!(
            r#"<VirtualHost *:80>
    ServerName demo.test
    ServerAlias www.demo.test
    DocumentRoot "{}"
    <Directory "{}">
        AllowOverride All
    </Directory>
</VirtualHost>"#,
            www.to_string_lossy().replace('\\', "/"),
            www.to_string_lossy().replace('\\', "/")
        );
        let mut out = Vec::new();
        parse_apache_vhosts(&vhost, Path::new("httpd-vhosts.conf"), &mut out);
        assert_eq!(out.len(), 1);
        let s = &out[0];
        assert_eq!(
            s.domains,
            vec!["demo.test".to_string(), "www.demo.test".to_string()]
        );
        assert_eq!(s.kind, "php");
        assert!(!s.https);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_framework_and_preset() {
        let dir = temp_dir("preset");
        fs::write(
            dir.join("composer.json"),
            r#"{"require":{"laravel/framework":"^11.0"}}"#,
        )
        .unwrap();
        assert_eq!(detect_preset(&dir, &dir), "laravel");
        fs::write(dir.join("wp-config.php"), "<?php").unwrap();
        assert_eq!(detect_preset(&dir, &dir), "laravel"); // composer 优先
        let d2 = temp_dir("wp");
        fs::write(d2.join("wp-config.php"), "<?php").unwrap();
        assert_eq!(detect_preset(&d2, &d2), "wordpress");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&d2);
    }

    #[test]
    fn site_from_dir_skips_non_site_dirs() {
        let dir = temp_dir("sites");
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("assets").join("a.css"), "x").unwrap();
        assert!(site_from_dir(&dir.join("assets")).is_none());
        fs::create_dir_all(dir.join("blog")).unwrap();
        fs::write(dir.join("blog").join("index.php"), "<?php").unwrap();
        let s = site_from_dir(&dir.join("blog")).unwrap();
        assert_eq!(s.name, "blog");
        assert_eq!(s.domains, vec!["blog.test".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vhost_domain_wins_over_www_dir_default() {
        let dir = temp_dir("vhostdomain");
        let proj = dir.join("WWW").join("proj");
        fs::create_dir_all(proj.join("public")).unwrap();
        fs::write(proj.join("public").join("index.php"), "<?php").unwrap();
        fs::write(
            proj.join("composer.json"),
            r#"{"require":{"topthink/framework":"^5.0"}}"#,
        )
        .unwrap();
        let vdir = dir
            .join("Extensions")
            .join("Nginx1.15.11")
            .join("conf")
            .join("vhosts");
        fs::create_dir_all(&vdir).unwrap();
        let vhost = format!(
            r#"server {{
    listen 80;
    server_name orig.local;
    root "{}";
}}"#,
            proj.to_string_lossy().replace('\\', "/")
        );
        fs::write(vdir.join("orig.local_80.conf"), vhost).unwrap();
        let mut warnings = Vec::new();
        let sites = scan_sites("phpstudy", &dir, &mut warnings);
        let s = sites.iter().find(|x| x.name == "proj").expect("site");
        // 原 vhost 域名保留，不追加目录推断的 proj.test
        assert_eq!(s.domains, vec!["orig.local".to_string()]);
        assert_eq!(s.rewrite_preset, "thinkphp");
        assert!(s.root.replace('\\', "/").ends_with("proj/public"));
        // 未被 vhost 覆盖的目录仍使用默认域名
        let other = dir.join("WWW").join("blog");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("index.php"), "<?php").unwrap();
        let sites2 = scan_sites("phpstudy", &dir, &mut warnings);
        let blog = sites2.iter().find(|x| x.name == "blog").expect("blog");
        assert_eq!(blog.domains, vec!["blog.test".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_known_envs_returns_without_panic() {
        let envs = scan(&[]);
        for e in &envs {
            assert!(!e.id.is_empty());
        }
    }
}
