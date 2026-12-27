//! runtime-manifest.json 解析与校验（第 12 章）。

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::models::RuntimeStatus;
use crate::state::{InstalledMap, Paths};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RuntimeEntry {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub strip_dirs: usize,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub sha256_url: Option<String>,
    #[serde(default)]
    pub rename: Option<String>,
    #[serde(default)]
    pub sub_path: Option<String>,
    #[serde(default)]
    pub post_install: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub fallback_variant: Option<Box<RuntimeEntry>>,
    #[serde(default)]
    pub variants: BTreeMap<String, RuntimeEntry>,
    #[serde(default)]
    pub vc: Option<String>,
    /// 可选：外层 zip 内还包含内层 zip 时的内层相对路径（如 nssm 的 Chocolatey 回退包）
    #[serde(default)]
    pub inner_zip: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub manifest_version: u32,
    #[serde(default)]
    pub updated_at: String,
    pub runtimes: BTreeMap<String, RuntimeEntry>,
}

/// 展开后的单个可安装条目（变体已合并父级字段）。
#[derive(Clone, Debug)]
pub struct ResolvedEntry {
    pub id: String,
    /// 变体键（如 php: "8.3"）；单版本条目为 manifest version
    pub variant_key: String,
    /// 完整版本号（"8.3.38" / "1.30.3"）
    pub version: String,
    pub kind: String,
    pub strip_dirs: usize,
    pub target: String,
    pub file: Option<String>,
    pub urls: Vec<String>,
    pub sha256: Option<String>,
    pub sha256_url: Option<String>,
    pub rename: Option<String>,
    pub sub_path: Option<String>,
    pub post_install: Option<String>,
    pub inner_zip: Option<String>,
    pub fallback: Option<Box<ResolvedEntry>>,
}

static EMPTY_MIRRORS: Vec<String> = Vec::new();

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn is_https(u: &str) -> bool {
    u.starts_with("https://")
}

fn validate_leaf(id: &str, e: &RuntimeEntry) -> Result<(), AppError> {
    if e.kind != "zip" && e.kind != "file" {
        return Err(AppError::Manifest(format!("{id}: type 必须为 zip 或 file")));
    }
    let Some(url) = e.url.as_deref() else {
        return Err(AppError::Manifest(format!("{id}: 缺少 url")));
    };
    if !is_https(url) {
        return Err(AppError::Manifest(format!("{id}: url 必须为 https")));
    }
    for m in &e.mirrors {
        if !is_https(m) {
            return Err(AppError::Manifest(format!("{id}: mirror 必须为 https")));
        }
    }
    let has_sha = e.sha256.as_deref().map(is_hex64).unwrap_or(false);
    let has_sha_url = e.sha256_url.as_deref().map(is_https).unwrap_or(false);
    if !has_sha && !has_sha_url {
        return Err(AppError::Manifest(format!(
            "{id}: 缺少合法的 sha256（64 位十六进制）或 sha256_url"
        )));
    }
    if let Some(fb) = &e.fallback_variant {
        let mut fb2 = (**fb).clone();
        if fb2.kind.is_empty() {
            fb2.kind = e.kind.clone();
        }
        if fb2.target.is_empty() {
            fb2.target = e.target.clone();
        }
        if fb2.strip_dirs == 0 {
            fb2.strip_dirs = e.strip_dirs;
        }
        validate_leaf(&format!("{id}.fallback_variant"), &fb2)?;
    }
    Ok(())
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, AppError> {
        let m: Manifest =
            serde_json::from_str(text).map_err(|e| AppError::Manifest(format!("解析失败：{e}")))?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> Result<(), AppError> {
        if self.manifest_version != 1 {
            return Err(AppError::Manifest("manifest_version 必须为 1".into()));
        }
        for (id, entry) in &self.runtimes {
            if entry.kind.is_empty() {
                return Err(AppError::Manifest(format!("{id}: 缺少 type")));
            }
            if entry.kind != "zip" && entry.kind != "file" {
                return Err(AppError::Manifest(format!("{id}: type 必须为 zip 或 file")));
            }
            if entry.target.is_empty()
                || entry.target.contains("..")
                || std::path::Path::new(&entry.target).is_absolute()
            {
                return Err(AppError::Manifest(format!("{id}: 非法 target")));
            }
            if entry.variants.is_empty() {
                validate_leaf(id, entry)?;
            } else {
                for (vk, v) in &entry.variants {
                    let mut merged = v.clone();
                    merged.kind = entry.kind.clone();
                    if merged.target.is_empty() {
                        merged.target = entry.target.clone();
                    }
                    if merged.strip_dirs == 0 {
                        merged.strip_dirs = entry.strip_dirs;
                    }
                    validate_leaf(&format!("{id}[{vk}]"), &merged)?;
                }
            }
        }
        Ok(())
    }

    /// 解析条目（含变体合并）；`version` 为变体键（如 "8.3"）。
    pub fn resolve(&self, id: &str, version: Option<&str>) -> Result<ResolvedEntry, AppError> {
        let entry = self
            .runtimes
            .get(id)
            .ok_or_else(|| AppError::runtime(format!("未知的运行时：{id}")))?;
        if entry.variants.is_empty() {
            let vk = version
                .map(str::to_string)
                .or_else(|| entry.version.clone())
                .unwrap_or_default();
            let full = entry.version.clone().unwrap_or_else(|| vk.clone());
            return Ok(self.make_resolved(id, &vk, &full, entry, entry, true));
        }
        let vk = version.ok_or_else(|| {
            AppError::runtime(format!(
                "运行时 {id} 需要指定版本（可选：{}）",
                entry
                    .variants
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
        let v = entry
            .variants
            .get(vk)
            .ok_or_else(|| AppError::runtime(format!("运行时 {id} 不存在版本 {vk}")))?;
        let full = v.version.clone().unwrap_or_else(|| vk.to_string());
        Ok(self.make_resolved(id, vk, &full, entry, v, true))
    }

    fn make_resolved(
        &self,
        id: &str,
        vk: &str,
        full: &str,
        parent: &RuntimeEntry,
        v: &RuntimeEntry,
        inherit_mirrors: bool,
    ) -> ResolvedEntry {
        let strip_dirs = if v.strip_dirs > 0 {
            v.strip_dirs
        } else {
            parent.strip_dirs
        };
        let target = if v.target.is_empty() {
            parent.target.clone()
        } else {
            v.target.clone()
        };
        let target = target.replace("{version}", vk).replace("{php_version}", vk);
        let mut urls = Vec::new();
        if let Some(u) = v.url.clone().or_else(|| parent.url.clone()) {
            urls.push(u);
        }
        let mirrors: &Vec<String> = if !v.mirrors.is_empty() {
            &v.mirrors
        } else if inherit_mirrors {
            &parent.mirrors
        } else {
            &EMPTY_MIRRORS
        };
        for m in mirrors {
            if !urls.contains(m) {
                urls.push(m.clone());
            }
        }
        let sha = v
            .sha256
            .clone()
            .or_else(|| parent.sha256.clone())
            .filter(|s| !s.is_empty());
        let sha_url = v
            .sha256_url
            .clone()
            .or_else(|| parent.sha256_url.clone())
            .filter(|s| !s.is_empty());
        // 仅主条目继承父级 fallback_variant；回退变体自身不再继续继承，避免无限递归
        let fb_src = v.fallback_variant.as_ref().or(if inherit_mirrors {
            parent.fallback_variant.as_ref()
        } else {
            None
        });
        let fallback = fb_src.map(|fb| {
            let mut fb2 = (**fb).clone();
            if fb2.kind.is_empty() {
                fb2.kind = parent.kind.clone();
            }
            if fb2.target.is_empty() {
                fb2.target = parent.target.clone();
            }
            if fb2.strip_dirs == 0 {
                fb2.strip_dirs = parent.strip_dirs;
            }
            Box::new(self.make_resolved(id, vk, full, parent, &fb2, false))
        });
        ResolvedEntry {
            id: id.to_string(),
            variant_key: vk.to_string(),
            version: full.to_string(),
            kind: v.kind.clone().if_empty(parent.kind.clone()),
            strip_dirs,
            target,
            file: v.file.clone().or_else(|| parent.file.clone()),
            urls,
            sha256: sha,
            sha256_url: sha_url,
            rename: v.rename.clone().or_else(|| parent.rename.clone()),
            sub_path: v.sub_path.clone().or_else(|| parent.sub_path.clone()),
            post_install: v
                .post_install
                .clone()
                .or_else(|| parent.post_install.clone()),
            inner_zip: v.inner_zip.clone().or_else(|| parent.inner_zip.clone()),
            fallback,
        }
    }

    /// 合成运行时列表（manifest + installed.json + installing 集合）。
    pub fn status_list(
        &self,
        installed: &InstalledMap,
        installing: &HashSet<String>,
        sources: &BTreeMap<String, String>,
    ) -> Vec<RuntimeStatus> {
        let mut out = Vec::new();
        for (id, entry) in &self.runtimes {
            // php-cgi-spawner 为随 PHP 自动安装的后台组件，不展示在运行时列表
            if id == "php-cgi-spawner" {
                continue;
            }
            if entry.variants.is_empty() {
                let vk = entry.version.clone().unwrap_or_default();
                let key = install_key(id, &vk);
                let rec = installed.get(id).and_then(|m| m.get(&vk));
                let (url, custom) = effective_source(&key, entry.url.as_deref(), sources);
                out.push(RuntimeStatus {
                    id: id.clone(),
                    version: vk.clone(),
                    display_version: vk,
                    installed: rec.is_some(),
                    installing: installing.contains(&key),
                    installed_at: rec.map(|r| r.installed_at.clone()),
                    target: entry.target.clone(),
                    kind: entry.kind.clone(),
                    group: id.clone(),
                    description: describe(id).to_string(),
                    download_url: url,
                    download_customized: custom,
                });
            } else {
                for (vk, v) in &entry.variants {
                    let key = install_key(id, vk);
                    let rec = installed.get(id).and_then(|m| m.get(vk));
                    let full = v.version.clone().unwrap_or_else(|| vk.clone());
                    let (url, custom) =
                        effective_source(&key, v.url.as_deref().or(entry.url.as_deref()), sources);
                    out.push(RuntimeStatus {
                        id: id.clone(),
                        version: vk.clone(),
                        display_version: full,
                        installed: rec.is_some(),
                        installing: installing.contains(&key),
                        installed_at: rec.map(|r| r.installed_at.clone()),
                        target: v.target.clone().if_empty(entry.target.clone()),
                        kind: entry.kind.clone(),
                        group: id.clone(),
                        description: describe(id).to_string(),
                        download_url: url,
                        download_customized: custom,
                    });
                }
            }
        }
        // 同组件内：已安装的排在未安装之前；同状态按版本号升序
        out.sort_by(|a, b| {
            let oa = order_of(&a.id);
            let ob = order_of(&b.id);
            oa.cmp(&ob)
                .then_with(|| b.installed.cmp(&a.installed))
                .then_with(|| a.version.cmp(&b.version))
        });
        out
    }
}

/// 计算某个运行时条目的生效下载源：用户自定义优先，否则用内置清单主地址。
fn effective_source(
    key: &str,
    default_url: Option<&str>,
    sources: &BTreeMap<String, String>,
) -> (String, bool) {
    if let Some(u) = sources.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        return (u.to_string(), true);
    }
    (default_url.unwrap_or_default().to_string(), false)
}

trait IfEmpty {
    fn if_empty(self, fallback: String) -> String;
}
impl IfEmpty for String {
    fn if_empty(self, fallback: String) -> String {
        if self.is_empty() {
            fallback
        } else {
            self
        }
    }
}

pub fn install_key(id: &str, version: &str) -> String {
    format!("{id}:{version}")
}

fn order_of(id: &str) -> usize {
    const ORDER: [&str; 10] = [
        "php",
        "php-cgi-spawner",
        "nginx",
        "apache",
        "mysql",
        "mariadb",
        "redis",
        "composer",
        "phpmyadmin",
        "vcredist",
    ];
    ORDER.iter().position(|x| *x == id).unwrap_or(99)
}

pub fn describe(id: &str) -> &'static str {
    match id {
        "php" => "PHP NTS x64（FastCGI / CLI）",
        "php-cgi-spawner" => "php-cgi 进程池管理器（随 PHP 自动安装）",
        "nginx" => "Nginx Web 服务器",
        "apache" => "Apache HTTP Server（mod_proxy_fcgi）",
        "mysql" => "MySQL 数据库",
        "mariadb" => "MariaDB 11.8 LTS",
        "redis" => "Redis for Windows",
        "composer" => "Composer 依赖管理（phar）",
        "phpmyadmin" => "",
        "vcredist" => "Visual C++ 2015-2022 x64 运行库",
        "nssm" => "NSSM 服务包装器",
        _ => "",
    }
}

/// 解析 `target` 为绝对路径：`data/...` 相对 `<ROOT>`，其余相对 `<ROOT>/runtime`。
pub fn resolve_target(paths: &Paths, target: &str) -> std::path::PathBuf {
    let norm = target.replace('\\', "/");
    if norm.starts_with("data/") {
        paths.root.join(norm)
    } else {
        paths.runtime.join(norm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql_version_keys_ok(rows: &[&RuntimeStatus]) -> bool {
        rows.iter()
            .any(|r| r.version == "5.7" && r.display_version == "5.7.44")
            && rows
                .iter()
                .any(|r| r.version == "8.4" && r.display_version == "8.4.13.1")
    }

    #[test]
    fn manifest_validation_rejects_bad_entries() {
        let good = r#"{
            "manifest_version": 1,
            "runtimes": {
                "nginx": {"type":"zip","strip_dirs":1,"target":"nginx","version":"1.0.0",
                  "url":"https://example.com/nginx.zip","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            }
        }"#;
        assert!(Manifest::parse(good).is_ok());

        let http = good.replace("https://example.com", "http://example.com");
        assert!(Manifest::parse(&http).is_err());

        let bad_sha = good.replace(&"a".repeat(64), "<64-hex>");
        assert!(Manifest::parse(&bad_sha).is_err());

        let traversal = good.replace("\"target\":\"nginx\"", "\"target\":\"../evil\"");
        assert!(Manifest::parse(&traversal).is_err());
    }

    #[test]
    fn embedded_manifest_is_valid_and_resolvable() {
        let text = include_str!("../../../runtime-manifest.json");
        let m = Manifest::parse(text).expect("embedded manifest should be valid");
        for v in [
            "5.6", "7.0", "7.1", "7.2", "7.3", "7.4", "8.1", "8.2", "8.3", "8.4", "8.5", "8.6",
        ] {
            let r = m.resolve("php", Some(v)).unwrap();
            assert_eq!(r.target, format!("php/{v}"));
            // 官方 PHP zip 无顶层目录（php.exe 直接在根），strip_dirs 必须为 0
            assert_eq!(r.strip_dirs, 0);
        }
        let listed = m.status_list(&InstalledMap::new(), &HashSet::new(), &BTreeMap::new());
        assert!(
            !listed.iter().any(|r| r.id == "php-cgi-spawner"),
            "php-cgi-spawner 为后台自动组件，不应出现在运行时列表"
        );
        let nssm = m.resolve("nssm", None).unwrap();
        let fb = nssm.fallback.as_ref().expect("nssm fallback");
        assert_eq!(
            fb.inner_zip.as_deref(),
            Some("tools/nssm-2.24-101-g897c7ad.zip")
        );
        assert_eq!(fb.strip_dirs, 1);
        assert_eq!(fb.target, "nssm");
        let m57 = m.resolve("mysql", Some("5.7")).unwrap();
        assert_eq!(m57.version, "5.7.44");
        assert_eq!(m57.target, "mysql");
        assert_eq!(m57.post_install.as_deref(), Some("db_init"));
        let m84 = m.resolve("mysql", Some("8.4")).unwrap();
        assert_eq!(m84.version, "8.4.13.1");
        assert_eq!(m84.target, "mysql");
        let mysql_rows: Vec<_> = listed.iter().filter(|r| r.id == "mysql").collect();
        assert_eq!(mysql_rows.len(), 2, "MySQL 提供 5.7 / 8.4 两个版本选项");
        assert!(mysql_version_keys_ok(&mysql_rows));
        let composer = m.resolve("composer", None).unwrap();
        assert!(composer.sha256.is_none() && composer.sha256_url.is_some());
        assert_eq!(
            m.resolve("composer", None).unwrap().target,
            "data/tools/composer/composer.phar"
        );
    }

    #[test]
    fn resolve_variant_merges_parent_fields() {
        let m = Manifest::parse(r#"{
            "manifest_version": 1,
            "runtimes": {
                "php": {"type":"zip","strip_dirs":1,"target":"php/{version}",
                  "variants": {
                    "8.3": {"version":"8.3.38","file":"php-8.3.38.zip","url":"https://example.com/php-8.3.38.zip",
                             "sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
                  }},
                "composer": {"type":"file","target":"data/tools/composer/composer.phar","version":"latest-stable",
                  "url":"https://example.com/composer.phar","sha256_url":"https://example.com/composer.phar.sha256sum","sha256":""}
            }
        }"#).unwrap();
        let r = m.resolve("php", Some("8.3")).unwrap();
        assert_eq!(r.strip_dirs, 1);
        assert_eq!(r.target, "php/8.3");
        assert_eq!(r.version, "8.3.38");
        assert!(r.sha256.as_deref().unwrap().starts_with("bbbb"));
        assert!(m.resolve("php", Some("9.9")).is_err());
        assert!(m.resolve("php", None).is_err());
        let c = m.resolve("composer", None).unwrap();
        assert_eq!(c.kind, "file");
        assert_eq!(c.target, "data/tools/composer/composer.phar");
        assert!(c.sha256.is_none());
        assert!(c.sha256_url.is_some());
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;
    use crate::state::InstalledRecord;

    #[test]
    fn status_list_sorts_installed_first_and_exposes_download_source() {
        let text = include_str!("../../../runtime-manifest.json");
        let m = Manifest::parse(text).unwrap();
        let mut installed = InstalledMap::new();
        installed.entry("php".to_string()).or_default().insert(
            "8.6".to_string(),
            InstalledRecord {
                version: "8.6.1".to_string(),
                sha256: "a".repeat(64),
                installed_at: "2026-12-26 10:00:00".to_string(),
                path: "runtime/php/8.6".to_string(),
            },
        );
        let mut sources = BTreeMap::new();
        sources.insert(
            "nginx:1.30.3".to_string(),
            "https://mirror.example.com/nginx.zip".to_string(),
        );
        let list = m.status_list(&installed, &HashSet::new(), &sources);
        // 已安装的 PHP 8.6 排在所有未安装版本之前（版本号最大也不再排到最后）
        let first_php = list.iter().find(|r| r.id == "php").unwrap();
        assert_eq!(first_php.version, "8.6");
        assert!(first_php.installed);
        // 自定义下载源优先；未自定义的保持内置地址
        let nginx = list.iter().find(|r| r.id == "nginx").unwrap();
        assert!(nginx.download_customized);
        assert_eq!(nginx.download_url, "https://mirror.example.com/nginx.zip");
        let php83 = list
            .iter()
            .find(|r| r.id == "php" && r.version == "8.3")
            .unwrap();
        assert!(!php83.download_customized);
        assert_eq!(
            php83.download_url,
            "https://downloads.php.net/~windows/releases/archives/php-8.3.38-nts-Win32-vs16-x64.zip"
        );
        // 空值 / 不存在覆盖时回退内置源
        let mut empty = BTreeMap::new();
        empty.insert("nginx:1.30.3".to_string(), "   ".to_string());
        let list2 = m.status_list(&InstalledMap::new(), &HashSet::new(), &empty);
        let nginx2 = list2.iter().find(|r| r.id == "nginx").unwrap();
        assert!(!nginx2.download_customized);
        assert!(nginx2.download_url.starts_with("https://nginx.org/"));
    }
}
