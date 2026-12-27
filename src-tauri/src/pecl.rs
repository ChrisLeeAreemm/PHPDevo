//! PECL 扩展（windows.php.net 官方 Windows 构建）的页面解析与产物匹配。
//!
//! 目录形如 `https://windows.php.net/downloads/pecl/releases/<ext>/<version>/`，
//! 文件名形如 `php_xlswriter-3.0.0-7.3-nts-vc15-x64.zip`；本模块只做纯字符串解析，便于单测。

use regex::Regex;

pub const PECL_BASE: &str = "https://windows.php.net/downloads/pecl/releases";

pub fn release_url(ext: &str) -> String {
    format!("{PECL_BASE}/{ext}/")
}

pub fn version_url(ext: &str, version: &str) -> String {
    format!("{PECL_BASE}/{ext}/{version}/")
}

pub fn file_url(ext: &str, version: &str, file: &str) -> String {
    format!("{PECL_BASE}/{ext}/{version}/{file}")
}

fn version_key(s: &str) -> Vec<u64> {
    s.split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse::<u64>().ok())
        .collect()
}

fn valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .next()
            .map(|b| b.is_ascii_digit())
            .unwrap_or(false)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// 解析 `releases/<ext>/` 页面里的版本目录，按版本号降序（最新在前）。
pub fn parse_version_dirs(html: &str) -> Vec<String> {
    let re = Regex::new(r#"href="([0-9][0-9A-Za-z._-]*)/""#).unwrap();
    let mut out: Vec<String> = Vec::new();
    for cap in re.captures_iter(html) {
        let v = &cap[1];
        if valid_token(v) && !out.contains(&v.to_string()) {
            out.push(v.to_string());
        }
    }
    out.sort_by(|a, b| version_key(b).cmp(&version_key(a)).then_with(|| b.cmp(a)));
    out
}

/// 在 `releases/<ext>/<ver>/` 页面里匹配当前 PHP 版本（NTS x64）的扩展 zip 文件名。
///
/// 兼容 PECL 常见命名：`php_<ext>-<ver>-<phpver>-nts-<vc15|vs16|vs17|vs18>-x64.zip`；
/// 若前缀不是 `php_<ext>-` 也接受包含 `<ext>-` 且带 `-<phpver>-nts-` 的 x64 zip。
pub fn pick_zip(html: &str, ext: &str, php_version: &str) -> Option<String> {
    let re = Regex::new(r#"href="([^"]+\.zip)""#).unwrap();
    let marker = format!("-{php_version}-nts-");
    let prefix = format!("php_{ext}-");
    let mut cands: Vec<String> = Vec::new();
    for cap in re.captures_iter(html) {
        let name = &cap[1];
        let low = name.to_ascii_lowercase();
        if !low.ends_with("-x64.zip") {
            continue;
        }
        if !low.contains(&marker) {
            continue;
        }
        if !(low.starts_with(&prefix) || low.contains(&format!("{ext}-"))) {
            continue;
        }
        if !cands.contains(&low) {
            cands.push(low);
        }
    }
    cands.sort();
    cands.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_sorts_versions() {
        let html = r#"<a href="1.0.0/">1.0.0/</a><a href="1.5.8/">1.5.8/</a><a href="1.5.7/">1.5.7/</a>
<a href="3.0.0/">3.0.0/</a><a href="2.0.3/">2.0.3/</a><a href="1.2.10/">1.2.10/</a><a href="../">../</a>"#;
        let v = parse_version_dirs(html);
        assert_eq!(
            v,
            vec![
                "3.0.0".to_string(),
                "2.0.3".to_string(),
                "1.5.8".to_string(),
                "1.5.7".to_string(),
                "1.2.10".to_string(),
                "1.0.0".to_string()
            ]
        );
    }

    #[test]
    fn picks_nts_x64_zip_for_php_version() {
        let html = r#"<a href="php_xlswriter-3.0.0-7.3-nts-vc15-x64.zip">x</a>
<a href="php_xlswriter-3.0.0-7.3-nts-vc15-x86.zip">x</a>
<a href="php_xlswriter-3.0.0-7.3-ts-vc15-x64.zip">x</a>
<a href="php_xlswriter-3.0.0-7.4-nts-vc15-x64.zip">x</a>
<a href="php_xlswriter-3.0.0-8.5-nts-vs17-x64.zip">x</a>
<a href="php_xlswriter-3.0.0-8.6-nts-vs18-x64.zip">x</a>"#;
        assert_eq!(
            pick_zip(html, "xlswriter", "7.3").as_deref(),
            Some("php_xlswriter-3.0.0-7.3-nts-vc15-x64.zip")
        );
        assert_eq!(
            pick_zip(html, "xlswriter", "8.5").as_deref(),
            Some("php_xlswriter-3.0.0-8.5-nts-vs17-x64.zip")
        );
        assert_eq!(
            pick_zip(html, "xlswriter", "8.6").as_deref(),
            Some("php_xlswriter-3.0.0-8.6-nts-vs18-x64.zip")
        );
        // 未提供的版本返回 None
        assert_eq!(pick_zip(html, "xlswriter", "7.0"), None);
    }

    #[test]
    fn picks_generic_style_zip_name() {
        // 少数扩展压缩包不带 php_ 前缀，仍按 <ext>- 与 -<phpver>-nts- 匹配
        let html = r#"<a href="xlswriter-3.0.0-8.3-nts-vs16-x64.zip">x</a>"#;
        assert_eq!(
            pick_zip(html, "xlswriter", "8.3").as_deref(),
            Some("xlswriter-3.0.0-8.3-nts-vs16-x64.zip")
        );
    }

    #[test]
    fn builds_urls() {
        assert_eq!(
            file_url("xlswriter", "3.0.0", "php_xlswriter-3.0.0-7.3-nts-vc15-x64.zip"),
            "https://windows.php.net/downloads/pecl/releases/xlswriter/3.0.0/php_xlswriter-3.0.0-7.3-nts-vc15-x64.zip"
        );
        assert_eq!(
            release_url("xlswriter"),
            "https://windows.php.net/downloads/pecl/releases/xlswriter/"
        );
    }
}
