//! PHP 常用扩展目录（内嵌 `php-extensions.json`）：各 PHP 版本可下载的 Windows 扩展包与校验值。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

pub const EXT_CATALOG_JSON: &str = include_str!("../../php-extensions.json");

#[derive(Clone, Debug, Deserialize)]
pub struct ExtVersion {
    pub version: String,
    pub file: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExtEntry {
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub zend: bool,
    pub dll: String,
    #[serde(default)]
    pub versions: BTreeMap<String, ExtVersion>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExtCatalog {
    pub manifest_version: u32,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub extensions: BTreeMap<String, ExtEntry>,
}

pub fn catalog() -> &'static ExtCatalog {
    static C: OnceLock<ExtCatalog> = OnceLock::new();
    C.get_or_init(|| {
        serde_json::from_str(EXT_CATALOG_JSON).unwrap_or_else(|e| {
            tracing::error!("嵌入式 php-extensions.json 解析失败：{e}");
            ExtCatalog {
                manifest_version: 1,
                updated_at: String::new(),
                extensions: BTreeMap::new(),
            }
        })
    })
}

pub fn is_zend(name: &str) -> bool {
    catalog()
        .extensions
        .get(name)
        .map(|e| e.zend)
        .unwrap_or(false)
}

/// 扩展展示名与简短说明（内置扩展使用友好中文名；未收录的扩展直接显示扩展名）。
pub fn builtin_meta(name: &str) -> (&str, &'static str) {
    match name {
        "curl" => ("cURL", "网络请求"),
        "fileinfo" => ("Fileinfo", "文件类型识别"),
        "gd" => ("GD", "图片处理与缩略图"),
        "mbstring" => ("Mbstring", "多字节字符串处理"),
        "mysqli" => ("MySQLi", "MySQL 数据库连接"),
        "pdo_mysql" => ("PDO MySQL", "MySQL 数据库连接"),
        "zip" => ("Zip", "压缩包读写"),
        "opcache" => ("OPcache", "脚本缓存加速"),
        "openssl" => ("OpenSSL", "加密与 HTTPS 支持"),
        "intl" => ("Intl", "国际化与多语言"),
        "exif" => ("Exif", "图片信息读取"),
        "sodium" => ("Sodium", "加密支持"),
        "pdo_sqlite" => ("PDO SQLite", "SQLite 数据库连接"),
        "sqlite3" => ("SQLite3", "SQLite 数据库"),
        "ftp" => ("FTP", "FTP 文件传输"),
        "soap" => ("SOAP", "SOAP 服务"),
        "sockets" => ("Sockets", "网络通信"),
        "bcmath" => ("BCMath", "高精度数学计算"),
        "calendar" => ("Calendar", "日期换算"),
        "gettext" => ("Gettext", "多语言翻译"),
        "shmop" => ("Shmop", "共享内存"),
        "xmlrpc" => ("XML-RPC", "XML-RPC 服务"),
        "xsl" => ("XSL", "XSL 转换"),
        "ldap" => ("LDAP", "目录服务"),
        "pdo_odbc" => ("PDO ODBC", "ODBC 数据源"),
        "odbc" => ("ODBC", "ODBC 数据源"),
        "gd2" => ("GD", "图片处理与缩略图"),
        _ => (name, "PHP 扩展"),
    }
}

/// 切换指定扩展名对应的设置键（GD 在 7.x 的 DLL 名为 php_gd2.dll，统一用 `gd`）。
pub fn normalize_ext(name: &str) -> &str {
    match name {
        "gd2" => "gd",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_is_valid() {
        let c = catalog();
        assert_eq!(c.manifest_version, 1);
        assert!(c.extensions.contains_key("redis"));
        assert!(c.extensions.contains_key("xdebug"));
        assert!(is_zend("xdebug"));
        assert!(!is_zend("redis"));
        for (name, entry) in &c.extensions {
            assert!(!entry.title.is_empty(), "{name} 缺少标题");
            assert!(!entry.description.is_empty(), "{name} 缺少说明");
            assert!(entry.dll.starts_with("php_") && entry.dll.ends_with(".dll"));
            assert!(!entry.versions.is_empty(), "{name} 没有可用版本");
            for (pv, v) in &entry.versions {
                assert!(!v.version.is_empty(), "{name} {pv} 缺少版本");
                assert!(v.url.starts_with("https://"), "{name} {pv} url 非 https");
                assert_eq!(v.sha256.len(), 64, "{name} {pv} sha256 长度不对");
                assert!(v.sha256.chars().all(|ch| ch.is_ascii_hexdigit()));
            }
        }
        // 日常高频扩展在 8.3 上均应可下载
        for ext in [
            "redis", "xdebug", "imagick", "igbinary", "msgpack", "yaml", "mongodb",
        ] {
            assert!(
                c.extensions[ext].versions.contains_key("8.3"),
                "{ext} 应支持 PHP 8.3"
            );
        }
    }
}
