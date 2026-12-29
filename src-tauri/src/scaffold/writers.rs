//! 脚手架纯写入函数：Composer 镜像配置、Laravel/ThinkPHP `.env`、Webman 端口改写、脱敏、原子写。
//! 本模块不触碰运行时状态，所有输出均为纯函数结果（便于单测）。

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use crate::error::AppError;

/// 删除目录并带短重试（Windows 上文件被占用时 `remove_dir_all` 常瞬时失败）。
/// - 目录不存在（`NotFound`）视为成功；
/// - 最多重试 5 次（间隔 150ms）；
/// - 仍失败返回 `AppError::runtime("无法清理目录（可能被占用）：{path}：{err}")`。
pub(crate) fn remove_dir_all_retry(path: &Path) -> Result<(), AppError> {
    const MAX_RETRIES: u32 = 5;
    const RETRY_INTERVAL: Duration = Duration::from_millis(150);
    let mut last_err: Option<std::io::Error> = None;
    for attempt in 0..=MAX_RETRIES {
        match std::fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < MAX_RETRIES {
                    std::thread::sleep(RETRY_INTERVAL);
                }
            }
        }
    }
    let detail = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "未知错误".to_string());
    Err(AppError::runtime(format!(
        "无法清理目录（可能被占用）：{}：{detail}",
        path.display()
    )))
}

/// 写文本：UTF-8 无 BOM，先写同目录 `.tmp` 再原子替换。
pub fn atomic_write_text(path: &Path, content: &str) -> Result<(), AppError> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::runtime(format!("写入路径无效：{}", path.display())))?;
    std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp = path.with_file_name(format!("{name}.phpdevo.tmp"));
    std::fs::write(&tmp, content.as_bytes()).map_err(|e| AppError::io(&tmp, e))?;
    crate::platform::move_file_replace(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        AppError::io(path, e)
    })?;
    Ok(())
}

/// 生成任务私有 `COMPOSER_HOME/config.json` 内容；`mirror_url = None` 表示官方源（不覆盖 packagist.org）。
pub fn composer_home_config(mirror_url: Option<&str>) -> String {
    match mirror_url {
        Some(url) => {
            let mut v = serde_json::Map::new();
            let mut config = serde_json::Map::new();
            config.insert("secure-http".to_string(), serde_json::Value::Bool(true));
            let mut repo = serde_json::Map::new();
            repo.insert(
                "type".to_string(),
                serde_json::Value::String("composer".to_string()),
            );
            repo.insert(
                "url".to_string(),
                serde_json::Value::String(url.to_string()),
            );
            let mut repos = serde_json::Map::new();
            repos.insert("packagist.org".to_string(), serde_json::Value::Object(repo));
            v.insert("config".to_string(), serde_json::Value::Object(config));
            v.insert("repositories".to_string(), serde_json::Value::Object(repos));
            serde_json::to_string_pretty(&serde_json::Value::Object(v))
                .unwrap_or_else(|_| "{}".to_string())
        }
        None => {
            let mut v = serde_json::Map::new();
            let mut config = serde_json::Map::new();
            config.insert("secure-http".to_string(), serde_json::Value::Bool(true));
            v.insert("config".to_string(), serde_json::Value::Object(config));
            serde_json::to_string_pretty(&serde_json::Value::Object(v))
                .unwrap_or_else(|_| "{}".to_string())
        }
    }
}

/// 写入 `<composer_home>/config.json`（不触碰全局 Composer 配置）。
pub fn write_composer_home(composer_home: &Path, mirror_url: Option<&str>) -> Result<(), AppError> {
    std::fs::create_dir_all(composer_home).map_err(|e| AppError::io(composer_home, e))?;
    atomic_write_text(
        &composer_home.join("config.json"),
        &composer_home_config(mirror_url),
    )
}

/// `.env` 值转义：拒绝换行/控制字符；含空白、`#`、引号等特殊字符时用双引号包裹并转义。
pub fn dotenv_value(raw: &str) -> Result<String, String> {
    if raw
        .chars()
        .any(|c| c == '\r' || c == '\n' || c.is_control())
    {
        return Err("配置值不能包含换行或控制字符".to_string());
    }
    let needs_quote = raw
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '#' | '"' | '\'' | '$' | '\\' | '='));
    if !needs_quote {
        return Ok(raw.to_string());
    }
    let mut out = String::from("\"");
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            other => out.push(other),
        }
    }
    out.push('"');
    Ok(out)
}

/// ThinkPHP 8 的 `.env` 是 INI 格式，由 `parse_ini_file($file, true, INI_SCANNER_RAW)` 读取。
/// RAW 模式下 PHP **不会**去掉双引号内的反斜杠（`\"` 会原样读回 `\"`），因此这里不做反斜杠转义，
/// 只校验控制字符并整体加双引号：实测 PHP 7.4 / 8.5 / 8.6 下 `"<raw>"` 可无损往返包含
/// `" ' \ ; $ ( ) & |` 与首尾空格的任意值（值内含 `"` 时同样取首尾引号内的原文）。
pub fn ini_env_value(raw: &str) -> Result<String, String> {
    if raw
        .chars()
        .any(|c| c == '\r' || c == '\n' || c.is_control())
    {
        return Err("配置值不能包含换行或控制字符".to_string());
    }
    Ok(format!("\"{raw}\""))
}

/// 在一份 KEY=VALUE 文本中更新/追加键值。已存在的 `KEY=` 行（允许行首可选 `export `）被整行替换；不存在则追加到末尾。
pub fn upsert_env_key(content: &str, key: &str, value: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    for line in content.lines() {
        let trimmed = line.trim_start();
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let is_target = body
            .split_once('=')
            .map(|(k, _)| k.trim() == key)
            .unwrap_or(false);
        if is_target {
            if !replaced {
                out.push(format!("{key}={value}"));
                replaced = true;
            }
            // 重复键只保留一行（继续跳过）
        } else {
            out.push(line.to_string());
        }
    }
    if !replaced {
        out.push(format!("{key}={value}"));
    }
    let mut s = out.join("\n");
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

#[derive(Clone, Debug)]
pub struct EnvDbOpts<'a> {
    pub app_name: &'a str,
    pub app_url: &'a str,
    pub db_engine: &'a str,
    pub db_host: &'a str,
    pub db_port: u16,
    pub db_name: &'a str,
    pub db_user: &'a str,
    pub db_password: &'a str,
}

/// 生成 Laravel `.env`：基于骨架 `.env.example` 更新关键键；若基础内容缺少键则追加。
pub fn laravel_env(base_example: &str, opts: &EnvDbOpts) -> Result<String, String> {
    let q = |raw: &str| dotenv_value(raw);
    let mut out = base_example.replace("\r\n", "\n");
    out = upsert_env_key(&out, "APP_NAME", &q(opts.app_name)?);
    out = upsert_env_key(&out, "APP_URL", &q(opts.app_url)?);
    out = upsert_env_key(&out, "DB_CONNECTION", &q(opts.db_engine)?);
    out = upsert_env_key(&out, "DB_HOST", &q(opts.db_host)?);
    out = upsert_env_key(&out, "DB_PORT", &q(&opts.db_port.to_string())?);
    out = upsert_env_key(&out, "DB_DATABASE", &q(opts.db_name)?);
    out = upsert_env_key(&out, "DB_USERNAME", &q(opts.db_user)?);
    out = upsert_env_key(&out, "DB_PASSWORD", &q(opts.db_password)?);
    Ok(out)
}

/// 不创建数据库时：只写应用信息，并把会话 / 缓存 / 队列改为不依赖数据库的驱动。
/// 骨架默认 `DB_CONNECTION=sqlite` + `SESSION_DRIVER/CACHE_STORE/QUEUE_CONNECTION=database`，
/// 而 `--no-scripts` 跳过了 `touch database/database.sqlite` 与 `artisan migrate`，
/// 不处理的话首个请求就会因 sqlite 文件/表不存在而 500；保留骨架默认数据库段（sqlite）。
pub fn laravel_env_without_db(
    base_example: &str,
    app_name: &str,
    app_url: &str,
) -> Result<String, String> {
    let q = |raw: &str| dotenv_value(raw);
    let mut out = base_example.replace("\r\n", "\n");
    out = upsert_env_key(&out, "APP_NAME", &q(app_name)?);
    out = upsert_env_key(&out, "APP_URL", &q(app_url)?);
    out = upsert_env_key(&out, "SESSION_DRIVER", &q("file")?);
    out = upsert_env_key(&out, "CACHE_STORE", &q("file")?);
    out = upsert_env_key(&out, "QUEUE_CONNECTION", &q("sync")?);
    Ok(out)
}

/// 生成 ThinkPHP 8 `.env`（扁平 INI 键，对应骨架 `config/database.php` 的 `env('DB_*')`）。
/// `DB_TYPE` 恒为 `mysql`：think-orm 没有 `mariadb` 连接器（`\think\db\connector\` 仅
/// Mysql/Pgsql/Sqlite/Sqlsrv/Oracle/Mongo），MariaDB 也走 `mysql` 类型，引擎只影响端口与建库。
/// 未建库时同样写入默认库名，方便用户之后手动创建。所有值加双引号以兼容 `; " ' ( ) $ & |` 等字符。
pub fn thinkphp_env(opts: &EnvDbOpts) -> Result<String, String> {
    let v = |raw: &str| ini_env_value(raw);
    let mut s = String::new();
    s.push_str(&format!("APP_DEBUG = {}\n", v("true")?));
    s.push_str(&format!("DEFAULT_LANG = {}\n\n", v("zh-cn")?));
    s.push_str(&format!("DB_TYPE = {}\n", v("mysql")?));
    s.push_str(&format!("DB_HOST = {}\n", v(opts.db_host)?));
    s.push_str(&format!("DB_NAME = {}\n", v(opts.db_name)?));
    s.push_str(&format!("DB_USER = {}\n", v(opts.db_user)?));
    s.push_str(&format!("DB_PASS = {}\n", v(opts.db_password)?));
    s.push_str(&format!("DB_PORT = {}\n", v(&opts.db_port.to_string())?));
    s.push_str(&format!("DB_CHARSET = {}\n", v("utf8mb4")?));
    Ok(s)
}

/// 生成 ThinkPHP 8 的欢迎页控制器 `app/controller/Index.php`。
///
/// 保留上游行为：`index()` 返回指向官方欢迎页 `https://www.thinkphp.cn/welcome?version=<版本>` 的 iframe，
/// 不替换为本地页面。与上游的区别是返回**完整 HTML 文档**（`<!DOCTYPE html>`、`<title>`、内联 `<style>`
/// 与 `<script>`）而非裸片段：浏览器 JSON 解析类扩展（如 JSON-handle）只有在页面同时存在
/// `script` + `title` + `style` 时才判定为 HTML；上游片段缺少 `<title>`，其可见文本（ThinkPHP trace 的运行
/// 时间数字）会被扩展误判为 JSON 并用自身查看器替换 DOM，导致欢迎页 iframe 被中止（ERR_ABORTED）而白屏。
/// 输出完整文档结构可避免这类误判/劫持；iframe 加 `referrerpolicy="no-referrer"`，不向第三方泄露本地来源。
/// `hello()` 保持上游实现，兼容 `/hello/:name` 路由。
pub fn thinkphp_welcome_controller() -> String {
    const TEMPLATE: &str = r##"<?php

namespace app\controller;

use app\BaseController;

class Index extends BaseController
{
    public function index()
    {
        $version = htmlspecialchars((string) \think\facade\App::version(), ENT_QUOTES, 'UTF-8');

        return <<<HTML
<!DOCTYPE html>
<html lang="zh-CN">
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>ThinkPHP 欢迎页</title>
    <style>
        html, body { height: 100%; margin: 0; padding: 0; }
        body { overflow: hidden; }
        .welcome-frame { display: block; width: 100%; height: 100%; border: 0; }
    </style>
</head>
<body>
    <iframe class="welcome-frame" src="https://www.thinkphp.cn/welcome?version={$version}" width="100%" height="100%" frameborder="0" scrolling="auto" title="ThinkPHP 欢迎页" referrerpolicy="no-referrer"></iframe>
    <script>
        // 完整 HTML 文档（含 title / style / script）：避免部分浏览器扩展把缺少这些标签的片段页当作 JSON 解析并替换页面。
    </script>
</body>
</html>
HTML;
    }

    public function hello($name = 'ThinkPHP8')
    {
        return 'hello,' . $name;
    }
}
"##;
    TEMPLATE.to_string()
}

/// 改写 Webman 监听端口（`config/server.php` / `config/process.php` 中的 `listen` 项）。
///
/// 支持：
/// - 单引号或双引号键/值：`'listen' => 'http://0.0.0.0:8787'`、`"listen" => "http://0.0.0.0:8787"`；
/// - 任意空白（键与 `=>`、`=>` 与值之间，含换行）；
/// - 域名 / IPv4 / IPv6 主机：`'http://[::]:8787'`、`'http://[::1]:8787'`；
/// - `env('SERVER_LISTEN', 'http://0.0.0.0:8787')` 形式（只改写环境变量默认值里的端口）。
///
/// 只替换 `listen` 地址中的端口数字；替换后回读校验新端口确实出现在 listen 配置中。
pub fn patch_webman_server_port(content: &str, port: u16) -> Result<String, String> {
    let (start, end) = find_webman_listen_port(content)
        .ok_or_else(|| "未找到形如 'listen' => 'http://0.0.0.0:8787' 的配置".to_string())?;
    let new_port = port.to_string();
    let mut out = String::with_capacity(content.len() + new_port.len());
    out.push_str(&content[..start]);
    out.push_str(&new_port);
    out.push_str(&content[end..]);
    // 回读校验：重新解析 listen 端口，必须等于新端口
    let verified = find_webman_listen_port(&out)
        .map(|(s, e)| out[s..e] == new_port)
        .unwrap_or(false);
    if !verified {
        return Err("改写监听端口失败".to_string());
    }
    Ok(out)
}

/// 定位 listen 配置中端口数字的字节范围 `[start, end)`。
fn find_webman_listen_port(content: &str) -> Option<(usize, usize)> {
    static KEY_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = KEY_RE.get_or_init(|| {
        // 行首缩进 + 带引号的 listen 键 + =>；键两侧引号是否配对在代码中校验（regex crate 不支持反向引用）
        regex::Regex::new(r#"(?m)^[ \t]*(?P<q1>['"])listen(?P<q2>['"])[ \t]*=>"#).unwrap()
    });
    for caps in re.captures_iter(content) {
        let q1 = caps.name("q1").map(|m| m.as_str()).unwrap_or("");
        let q2 = caps.name("q2").map(|m| m.as_str()).unwrap_or("");
        if q1 != q2 {
            continue;
        }
        let after = caps.get(0).map(|m| m.end()).unwrap_or(0);
        if let Some((ps, pe)) = parse_listen_value(&content[after..]) {
            return Some((after + ps, after + pe));
        }
    }
    None
}

/// 解析 `=>` 之后的值，返回 URL 中端口数字的范围（相对当前切片）。
fn parse_listen_value(s: &str) -> Option<(usize, usize)> {
    let i = skip_ws(s, 0);
    match s.as_bytes().get(i)? {
        b'\'' | b'"' => parse_quoted_listen_url(s, i),
        _ if starts_with_ignore_case(&s[i..], "env(") => parse_env_default_url(s, i),
        _ => None,
    }
}

/// 解析 `'http://host:port'` / `"http://[::]:port"`，返回端口数字范围（`start..end`，end 指向闭合引号）。
fn parse_quoted_listen_url(s: &str, quote_at: usize) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let q = *bytes.get(quote_at)?;
    if q != b'\'' && q != b'"' {
        return None;
    }
    let scheme = "http://";
    let mut i = quote_at + 1;
    if !s[i..].starts_with(scheme) {
        return None;
    }
    i += scheme.len();
    // 主机：IPv6 方括号形式或普通主机名（到 ':' 为止，不能含空白/引号）
    if bytes.get(i) == Some(&b'[') {
        let close = s[i..].find(']')? + i;
        i = close + 1;
    } else {
        let host_start = i;
        while i < bytes.len()
            && !matches!(bytes[i], b':' | b'\'' | b'"' | b' ' | b'\t' | b'\r' | b'\n')
        {
            i += 1;
        }
        if i == host_start {
            return None;
        }
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let port_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == port_start {
        return None;
    }
    if bytes.get(i) != Some(&q) {
        return None;
    }
    Some((port_start, i))
}

/// 解析 `env('SERVER_LISTEN', 'http://0.0.0.0:8787')` 的默认值端口（允许任意空白，含换行）。
fn parse_env_default_url(s: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = at + 4; // 跳过 "env("
    i = skip_ws(s, i);
    let q1 = *bytes.get(i)?;
    if q1 != b'\'' && q1 != b'"' {
        return None;
    }
    i += 1;
    let name_start = i;
    while i < bytes.len() && bytes[i] != q1 {
        i += 1;
    }
    if i == name_start || i >= bytes.len() {
        return None;
    }
    i += 1; // 闭合引号
    i = skip_ws(s, i);
    if bytes.get(i) != Some(&b',') {
        return None;
    }
    i += 1;
    i = skip_ws(s, i);
    let (ps, pe) = parse_quoted_listen_url(s, i)?;
    // pe 指向默认值的闭合引号，之后应（在可选空白后）闭合 env(
    let after = skip_ws(s, pe + 1);
    if bytes.get(after) != Some(&b')') {
        return None;
    }
    Some((ps, pe))
}

fn skip_ws(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// 脱敏：把文本中出现的本机数据库密码等敏感串替换为 `***`。
///
/// - 长度 >= 6 的敏感串：全局替换（足够长，不会误伤正常文本）；
/// - 长度 <= 5 的短密码（如默认 `root`）：仅在两侧都不是 `[A-Za-z0-9_@.-]` 时替换，
///   避免把日志里的 `root@localhost`、`root.php` 之类正常内容打成 `***`，
///   而 `MYSQL_PWD=root`、`密码是root。` 仍会被脱敏为 `***`。
pub fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for s in secrets {
        if s.is_empty() {
            continue;
        }
        if !out.contains(s) {
            continue;
        }
        if s.chars().count() >= 6 {
            out = out.replace(s, "***");
        } else {
            out = replace_bounded(&out, s);
        }
    }
    out
}

/// 小写/大写字母、数字、下划线、`@`、`.`、`-`：短密码两侧若紧邻这些字符则视为更大标识符的一部分，不替换。
fn is_secret_boundary_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '.' | '-')
}

/// 仅在两侧都不是边界字符时把 `needle` 替换为 `***`（手写扫描；regex crate 不支持 lookaround）。
fn replace_bounded(haystack: &str, needle: &str) -> String {
    let mut out = String::with_capacity(haystack.len());
    let mut cursor = 0usize;
    while let Some(rel) = haystack[cursor..].find(needle) {
        let start = cursor + rel;
        let end = start + needle.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .map(|c| !is_secret_boundary_char(c))
            .unwrap_or(true);
        let right_ok = haystack[end..]
            .chars()
            .next()
            .map(|c| !is_secret_boundary_char(c))
            .unwrap_or(true);
        if left_ok && right_ok {
            out.push_str(&haystack[cursor..start]);
            out.push_str("***");
            cursor = end;
        } else {
            // 仅越过命中处的首个字符继续扫描（保持字符边界），该字符原样保留
            let next = haystack[start..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(1);
            out.push_str(&haystack[cursor..start + next]);
            cursor = start + next;
        }
    }
    out.push_str(&haystack[cursor..]);
    out
}

/// 取文本最后 N 行（日志尾部）。
pub fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composer_config_official_vs_mirror() {
        let off = composer_home_config(None);
        let v: serde_json::Value = serde_json::from_str(&off).unwrap();
        assert!(v.get("repositories").is_none());
        assert_eq!(v["config"]["secure-http"], serde_json::json!(true));

        let aliyun = composer_home_config(Some("https://mirrors.aliyun.com/composer/"));
        let v: serde_json::Value = serde_json::from_str(&aliyun).unwrap();
        assert_eq!(
            v["repositories"]["packagist.org"]["url"],
            "https://mirrors.aliyun.com/composer/"
        );
        assert_eq!(v["repositories"]["packagist.org"]["type"], "composer");
    }

    #[test]
    fn dotenv_values_escape_specials_and_reject_newlines() {
        assert_eq!(dotenv_value("root").unwrap(), "root");
        assert_eq!(dotenv_value("hello world").unwrap(), "\"hello world\"");
        assert_eq!(dotenv_value("a#b").unwrap(), "\"a#b\"");
        assert_eq!(dotenv_value("a\"b").unwrap(), "\"a\\\"b\"");
        assert_eq!(dotenv_value("a\\b").unwrap(), "\"a\\\\b\"");
        assert_eq!(dotenv_value("p$ss").unwrap(), "\"p\\$ss\"");
        assert!(dotenv_value("a\nb").is_err());
        assert!(dotenv_value("a\rb").is_err());
    }

    #[test]
    fn upsert_env_key_replaces_existing_and_appends_missing() {
        let base = "APP_NAME=Laravel\n# comment\nDB_HOST=127.0.0.1\nDB_HOST=dup\nOTHER=1\n";
        let out = upsert_env_key(base, "APP_NAME", "\"My App\"");
        assert!(out.contains("APP_NAME=\"My App\"\n"));
        assert!(!out.contains("APP_NAME=Laravel"));
        let out2 = upsert_env_key(&out, "DB_HOST", "localhost");
        assert_eq!(out2.matches("DB_HOST=").count(), 1);
        assert!(out2.contains("DB_HOST=localhost\n"));
        assert!(out2.contains("# comment\n"));
        let out3 = upsert_env_key(&out2, "NEW_KEY", "v");
        assert!(out3.ends_with("NEW_KEY=v\n"));
    }

    #[test]
    fn laravel_env_writes_db_and_app_values() {
        let base = "APP_NAME=Laravel\nAPP_URL=http://localhost\nDB_CONNECTION=sqlite\nDB_DATABASE=database.sqlite\n";
        let opts = EnvDbOpts {
            app_name: "My Blog",
            app_url: "http://my-blog.test",
            db_engine: "mysql",
            db_host: "127.0.0.1",
            db_port: 3306,
            db_name: "my_blog",
            db_user: "root",
            db_password: "p@ss word#1",
        };
        let out = laravel_env(base, &opts).unwrap();
        assert!(out.contains("APP_NAME=\"My Blog\"\n"));
        assert!(out.contains("APP_URL=http://my-blog.test\n"));
        assert!(out.contains("DB_CONNECTION=mysql\n"));
        assert!(out.contains("DB_PORT=3306\n"));
        assert!(out.contains("DB_DATABASE=my_blog\n"));
        assert!(out.contains("DB_USERNAME=root\n"));
        assert!(out.contains("DB_PASSWORD=\"p@ss word#1\"\n"));
        assert!(laravel_env(
            base,
            &EnvDbOpts {
                db_password: "bad\nvalue",
                ..opts
            }
        )
        .is_err());
    }

    #[test]
    fn laravel_env_without_db_switches_session_cache_queue_off_database() {
        // 骨架 .env.example 形态：三键未注释（database），另有一个被注释的键用于验证 upsert 追加行为
        let base = "APP_NAME=Laravel\nAPP_URL=http://localhost:8000\nDB_CONNECTION=sqlite\n# DB_HOST=127.0.0.1\nSESSION_DRIVER=database\nQUEUE_CONNECTION=database\nCACHE_STORE=database\n# SESSION_LIFETIME=120\n";
        let out = laravel_env_without_db(base, "My Blog", "http://my-blog.test").unwrap();
        assert!(out.contains("APP_NAME=\"My Blog\"\n"), "{out}");
        assert!(out.contains("APP_URL=http://my-blog.test\n"), "{out}");
        assert!(out.contains("SESSION_DRIVER=file\n"), "{out}");
        assert!(out.contains("CACHE_STORE=file\n"), "{out}");
        assert!(out.contains("QUEUE_CONNECTION=sync\n"), "{out}");
        // 原有 database 值被整行替换，不再残留生效的 database 驱动
        assert!(!out.contains("SESSION_DRIVER=database"), "{out}");
        assert!(!out.contains("CACHE_STORE=database"), "{out}");
        assert!(!out.contains("QUEUE_CONNECTION=database"), "{out}");
        // 骨架默认数据库段（sqlite）保留
        assert!(out.contains("DB_CONNECTION=sqlite\n"), "{out}");
        assert!(out.contains("# DB_HOST=127.0.0.1\n"), "{out}");
        // 注释形式的旧键不当作已存在：未注释的键不应被注释行「命中」
        let commented =
            "# SESSION_DRIVER=database\n# CACHE_STORE=database\n# QUEUE_CONNECTION=database\n";
        let out2 = laravel_env_without_db(commented, "A", "http://a.test").unwrap();
        assert!(out2.contains("\nSESSION_DRIVER=file\n"), "{out2}");
        assert!(out2.contains("\nCACHE_STORE=file\n"), "{out2}");
        assert!(out2.contains("\nQUEUE_CONNECTION=sync\n"), "{out2}");
        assert!(out2.contains("# SESSION_DRIVER=database\n"), "{out2}");
    }

    /// 与 ThinkPHP 8 骨架 `config/database.php`（`env('DB_TYPE')`/`env('DB_HOST')`/`env('DB_NAME')`/
    /// `env('DB_USER')`/`env('DB_PASS')`/`env('DB_PORT')`/`env('DB_CHARSET')`）逐键对齐。
    #[test]
    fn thinkphp_env_uses_thinkphp8_flat_keys() {
        let opts = EnvDbOpts {
            app_name: "Demo",
            app_url: "http://demo.test",
            db_engine: "mariadb",
            db_host: "127.0.0.1",
            db_port: 3307,
            db_name: "demo_db",
            db_user: "root",
            db_password: "root",
        };
        let out = thinkphp_env(&opts).unwrap();
        assert!(out.contains("APP_DEBUG = \"true\"\n"), "{out}");
        assert!(out.contains("DEFAULT_LANG = \"zh-cn\"\n"), "{out}");
        // DB_TYPE 恒为 mysql（think-orm 无 mariadb 连接器），mariadb 仅影响端口
        assert!(out.contains("DB_TYPE = \"mysql\"\n"), "{out}");
        assert!(out.contains("DB_HOST = \"127.0.0.1\"\n"), "{out}");
        assert!(out.contains("DB_NAME = \"demo_db\"\n"), "{out}");
        assert!(out.contains("DB_USER = \"root\"\n"), "{out}");
        assert!(out.contains("DB_PASS = \"root\"\n"), "{out}");
        assert!(out.contains("DB_PORT = \"3307\"\n"), "{out}");
        assert!(out.contains("DB_CHARSET = \"utf8mb4\"\n"), "{out}");
        // 旧版 [DATABASE] 段格式必须不再出现（ThinkPHP 8 读不到）
        assert!(!out.contains("[DATABASE]"), "{out}");
        assert!(!out.contains("\nTYPE = "), "{out}");
        assert!(!out.contains("HOSTNAME = "), "{out}");
    }

    #[test]
    fn thinkphp_env_quotes_special_characters_for_ini_raw_scanner() {
        // INI_SCANNER_RAW 下双引号内的 `\` 不转义，只加双引号即可无损往返；
        // 含 `;` 的值不会被当注释截断、含 `"` 的值不会破坏引号配对。
        let opts = EnvDbOpts {
            app_name: "Demo",
            app_url: "http://demo.test",
            db_engine: "mysql",
            db_host: "127.0.0.1",
            db_port: 3306,
            db_name: "demo_db",
            db_user: "root",
            db_password: "p@ss;word\"\\()$&|'",
        };
        let out = thinkphp_env(&opts).unwrap();
        assert!(
            out.contains("DB_PASS = \"p@ss;word\"\\()$&|'\"\n"),
            "密码应原样包裹在双引号内、不做反斜杠转义：{out}"
        );
        // 每个键都只有一行、值都以双引号起始与结束
        for key in [
            "APP_DEBUG",
            "DEFAULT_LANG",
            "DB_TYPE",
            "DB_HOST",
            "DB_NAME",
            "DB_USER",
            "DB_PASS",
            "DB_PORT",
            "DB_CHARSET",
        ] {
            let line = out
                .lines()
                .find(|l| l.starts_with(&format!("{key} = ")))
                .unwrap_or_else(|| panic!("缺少 {key}：{out}"));
            let val = line.split_once(" = ").unwrap().1;
            assert!(val.starts_with('"') && val.ends_with('"'), "{line}");
        }
        // 换行 / 控制字符仍拒绝
        let bad = EnvDbOpts {
            db_password: "bad\nvalue",
            ..opts.clone()
        };
        assert!(thinkphp_env(&bad).is_err());
        let bad2 = EnvDbOpts {
            db_password: "bad\rvalue",
            ..opts.clone()
        };
        assert!(thinkphp_env(&bad2).is_err());
        // 值本身以双引号开头/结尾也不能被破坏（`"<raw>"` 形式在 RAW 模式取首尾引号内的原文）
        let quoted = EnvDbOpts {
            db_password: "\"quoted\"",
            ..opts
        };
        let out2 = thinkphp_env(&quoted).unwrap();
        assert!(out2.contains("DB_PASS = \"\"quoted\"\"\n"), "{out2}");
    }

    #[test]
    fn webman_port_patch_rewrites_only_listen_port() {
        let src =
            "<?php\nreturn [\n    'listen' => 'http://0.0.0.0:8787',\n    'count' => 4,\n];\n";
        let out = patch_webman_server_port(src, 8790).unwrap();
        assert!(out.contains("'listen' => 'http://0.0.0.0:8790',"), "{out}");
        assert!(out.contains("'count' => 4,"), "{out}");
        assert!(patch_webman_server_port("nothing here", 8790).is_err());
    }

    #[test]
    fn webman_port_patch_supports_quotes_whitespace_ipv6_and_env_default() {
        // 双引号键与值
        let dq = "<?php\nreturn [\n    \"listen\" => \"http://0.0.0.0:8787\",\n];\n";
        let out = patch_webman_server_port(dq, 8791).unwrap();
        assert!(
            out.contains("\"listen\" => \"http://0.0.0.0:8791\","),
            "{out}"
        );
        assert!(!out.contains("8787"), "{out}");

        // 任意空白（键与 => 之间、=> 与值之间、以及行首更多缩进）
        let ws = "<?php\nreturn [\n\t  'listen'   =>\t  'http://127.0.0.1:8787'  ,\n];\n";
        let out = patch_webman_server_port(ws, 8792).unwrap();
        assert!(
            out.contains("'listen'   =>\t  'http://127.0.0.1:8792'  ,"),
            "{out}"
        );
        assert!(!out.contains("8787"), "{out}");

        // IPv6 主机
        let v6 = "<?php\nreturn [\n    'listen' => 'http://[::]:8787',\n];\n";
        let out = patch_webman_server_port(v6, 8793).unwrap();
        assert!(out.contains("'listen' => 'http://[::]:8793',"), "{out}");
        let v6b = "<?php\nreturn [\n    'listen' => 'http://[::1]:8787',\n];\n";
        let out = patch_webman_server_port(v6b, 8794).unwrap();
        assert!(out.contains("'listen' => 'http://[::1]:8794',"), "{out}");

        // env('SERVER_LISTEN', '...')：只改写默认值里的端口，环境变量名不变
        let env_src = "<?php\nreturn [\n    'listen' => env('SERVER_LISTEN', 'http://0.0.0.0:8787'),\n    'count' => 4,\n];\n";
        let out = patch_webman_server_port(env_src, 8795).unwrap();
        assert!(
            out.contains("'listen' => env('SERVER_LISTEN', 'http://0.0.0.0:8795'),"),
            "{out}"
        );
        assert!(out.contains("'count' => 4,"), "{out}");
        assert!(!out.contains("8787"), "{out}");

        // env 形式 + 双引号 + 多行空白
        let env_ml = "<?php\nreturn [\n    \"listen\" => env(\n        \"SERVER_LISTEN\",\n        \"http://[::]:8787\"\n    ),\n];\n";
        let out = patch_webman_server_port(env_ml, 8796).unwrap();
        assert!(out.contains("\"http://[::]:8796\""), "{out}");
        assert!(out.contains("\"SERVER_LISTEN\""), "{out}");
        assert!(!out.contains("8787"), "{out}");

        // 其它端口（如 metrics/管理端口）不受影响
        let multi = "<?php\nreturn [\n    'listen' => 'http://0.0.0.0:8787',\n    'other' => 'http://0.0.0.0:8787',\n];\n";
        let out = patch_webman_server_port(multi, 8797).unwrap();
        assert_eq!(out, "<?php\nreturn [\n    'listen' => 'http://0.0.0.0:8797',\n    'other' => 'http://0.0.0.0:8787',\n];\n");

        // 不匹配的结构：明确报错
        let err =
            patch_webman_server_port("<?php\nreturn ['listen' => 'tcp://0.0.0.0:8787'];\n", 8790)
                .unwrap_err();
        assert!(err.contains("listen"), "{err}");
        // 注释掉的 listen 行不应被当作配置
        assert!(
            patch_webman_server_port("<?php\n// 'listen' => 'http://0.0.0.0:8787',\n", 8790)
                .is_err()
        );
        // 键引号不配对不算有效配置
        assert!(
            patch_webman_server_port("<?php\n'listen\" => 'http://0.0.0.0:8787',\n", 8790).is_err()
        );
        // URL 缺端口
        assert!(patch_webman_server_port("<?php\n'listen' => 'http://0.0.0.0',\n", 8790).is_err());
    }

    #[test]
    fn redact_secrets_and_tail_lines() {
        let text = "connect root with secret-pass failed; secret-pass again";
        assert_eq!(
            redact_secrets(text, &["secret-pass"]),
            "connect root with *** failed; *** again"
        );
        assert_eq!(redact_secrets("ok", &["", "x"]), "ok");
        let t = "a\nb\nc\nd";
        assert_eq!(tail_lines(t, 2), "c\nd");
        assert_eq!(tail_lines(t, 10), "a\nb\nc\nd");
    }

    #[test]
    fn redact_short_password_respects_identifier_boundaries() {
        // 短密码（<= 5）只在两侧都不是 [A-Za-z0-9_@.-] 时替换
        let pwd = "root";
        // 正常文本里作为标识符一部分出现时保持可读
        assert_eq!(
            redact_secrets("connect root@localhost via root.php ok", &[pwd]),
            "connect root@localhost via root.php ok"
        );
        assert_eq!(
            redact_secrets("user=root2; dir=/root-1/x", &[pwd]),
            "user=root2; dir=/root-1/x"
        );
        assert_eq!(redact_secrets("aroot and rootx", &[pwd]), "aroot and rootx");
        // 与边界字符不相邻的独立出现仍被脱敏（`=` / `;` 不是边界字符）
        assert_eq!(redact_secrets("user=root; next", &[pwd]), "user=***; next");

        // 独立出现的密码仍被脱敏
        assert_eq!(redact_secrets("MYSQL_PWD=root", &[pwd]), "MYSQL_PWD=***");
        assert_eq!(redact_secrets("密码是root。", &[pwd]), "密码是***。");
        assert_eq!(redact_secrets("root", &[pwd]), "***");
        assert_eq!(
            redact_secrets("pwd: root, again root!", &[pwd]),
            "pwd: ***, again ***!"
        );
        assert_eq!(
            redact_secrets("root@localhost denied (pwd=root)", &[pwd]),
            "root@localhost denied (pwd=***)"
        );

        // 长度 >= 6 的敏感串保持全局替换（不做边界限制）
        assert_eq!(
            redact_secrets("xsecret-passx secret-pass", &["secret-pass"]),
            "x***x ***"
        );
        // 边界长度 5 走短密码规则、6 走全局替换
        assert_eq!(redact_secrets("xabcde", &["abcde"]), "xabcde");
        assert_eq!(redact_secrets("xabcdef", &["abcdef"]), "x***");
        // 多密码混合：短密码与长密码各自规则
        assert_eq!(
            redact_secrets(
                "MYSQL_PWD=root host=root@localhost pw=p@ss-secret",
                &["root", "p@ss-secret"]
            ),
            "MYSQL_PWD=*** host=root@localhost pw=***"
        );
    }

    #[test]
    fn remove_dir_all_retry_handles_dir_missing_and_non_dir() {
        let base = std::env::temp_dir().join(format!(
            "phpdevo-b6-rmdir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // 普通目录（含子文件）删除成功
        let dir = base.join("sub");
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("inner").join("a.txt"), b"x").unwrap();
        remove_dir_all_retry(&dir).unwrap();
        assert!(!dir.exists());

        // 不存在的路径视为成功
        remove_dir_all_retry(&base.join("missing")).unwrap();

        // 对文件路径调用：重试后仍失败，返回清晰错误
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("occupied.txt");
        std::fs::write(&file, b"x").unwrap();
        let err = remove_dir_all_retry(&file).unwrap_err();
        assert!(
            err.message().contains("无法清理目录（可能被占用）"),
            "{}",
            err.message()
        );
        assert!(err.message().contains("occupied.txt"), "{}", err.message());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn atomic_write_text_writes_without_bom() {
        let dir = std::env::temp_dir().join(format!(
            "phpdevo-b6-writers-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let p = dir.join("sub").join("a.env");
        atomic_write_text(&p, "A=1\n").unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(bytes, b"A=1\n");
        assert!(!dir.join("sub").join("a.env.phpdevo.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thinkphp_welcome_controller_wraps_official_iframe_in_full_html() {
        let php = thinkphp_welcome_controller();
        // 基本 PHP 结构
        assert!(php.starts_with("<?php\n"), "{php}");
        assert!(php.contains("namespace app\\controller;"), "{php}");
        assert!(php.contains("use app\\BaseController;"), "{php}");
        assert!(php.contains("class Index extends BaseController"), "{php}");
        // hello 路由行为保持
        assert!(
            php.contains("public function hello($name = 'ThinkPHP8')"),
            "{php}"
        );
        assert!(php.contains("return 'hello,' . $name;"), "{php}");
        // 官方欢迎页 iframe（版本取框架 App::version()）保留，不改为本地页面
        assert!(
            php.contains("https://www.thinkphp.cn/welcome?version={$version}"),
            "{php}"
        );
        assert!(php.contains("\\think\\facade\\App::version()"), "{php}");
        assert!(php.contains("referrerpolicy=\"no-referrer\""), "{php}");
        // 完整 HTML 文档：doctype / title / style / script / charset / viewport
        assert!(php.contains("<!DOCTYPE html>"), "{php}");
        assert!(php.contains("<html lang=\"zh-CN\">"), "{php}");
        assert!(php.contains("<title>ThinkPHP 欢迎页</title>"), "{php}");
        assert!(php.contains("<style>"), "{php}");
        assert!(php.contains("<script>"), "{php}");
        assert!(php.contains("<meta charset=\"utf-8\">"), "{php}");
        assert!(php.contains("</html>"), "{php}");
        assert!(php.ends_with("\n"), "{php}");
        assert!(php.trim_end().ends_with('}'), "{php}");
    }
}
