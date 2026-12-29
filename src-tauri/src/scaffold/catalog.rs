//! 框架静态目录与国内镜像源计划（纯数据 / 纯函数，不依赖运行时状态）。

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameworkKind {
    Web,
    Cli,
}

impl FrameworkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FrameworkKind::Web => "web",
            FrameworkKind::Cli => "cli",
        }
    }
    pub fn is_web(self) -> bool {
        matches!(self, FrameworkKind::Web)
    }
}

/// 单个框架的完整定义（内部静态表）。
#[derive(Clone, Debug)]
pub struct FrameworkDef {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: FrameworkKind,
    pub description: &'static str,
    /// Composer 包名（三框架均为 Composer 骨架，不接受用户自定义包名）
    pub package: &'static str,
    /// 固定主版本约束；空串表示不指定版本
    pub version_req: &'static str,
    pub php_min: (u32, u32),
    pub php_max: Option<(u32, u32)>,
    /// 仅列出可通过 php.ini 开关的内置扩展（Windows 下 tokenizer/xml/ctype 等为静态编译）
    pub required_extensions: &'static [&'static str],
    /// 站点根相对项目目录的子目录（`public` 或空）
    pub root_subdir: &'static str,
    pub rewrite_preset: &'static str,
    pub supports_database: bool,
    pub default_port: Option<u16>,
    pub docs_url: &'static str,
}

impl FrameworkDef {
    pub fn php_min_label(&self) -> String {
        format!("{}.{}", self.php_min.0, self.php_min.1)
    }
    pub fn php_max_label(&self) -> Option<String> {
        self.php_max.map(|(a, b)| format!("{a}.{b}"))
    }
    pub fn requires_composer(&self) -> bool {
        true
    }
    pub fn php_allows(&self, ver: &str) -> bool {
        let (major, minor) = match parse_php_key(ver) {
            Some(v) => v,
            None => return false,
        };
        if (major, minor) < self.php_min {
            return false;
        }
        if let Some(max) = self.php_max {
            if (major, minor) > max {
                return false;
            }
        }
        true
    }
}

/// 对外（IPC `scaffold_catalog`）的框架描述。
#[derive(Clone, Debug, Serialize)]
pub struct FrameworkSpec {
    pub id: String,
    pub name: String,
    /// web | cli
    pub kind: String,
    pub description: String,
    pub requires_composer: bool,
    pub supports_database: bool,
    pub php_min: String,
    pub php_max: Option<String>,
    pub required_extensions: Vec<String>,
    pub root_subdir: String,
    pub rewrite_preset: String,
    pub default_port: Option<u16>,
    pub docs_url: String,
}

impl From<&FrameworkDef> for FrameworkSpec {
    fn from(d: &FrameworkDef) -> Self {
        FrameworkSpec {
            id: d.id.to_string(),
            name: d.name.to_string(),
            kind: d.kind.as_str().to_string(),
            description: d.description.to_string(),
            requires_composer: d.requires_composer(),
            supports_database: d.supports_database,
            php_min: d.php_min_label(),
            php_max: d.php_max_label(),
            required_extensions: d
                .required_extensions
                .iter()
                .map(|s| s.to_string())
                .collect(),
            root_subdir: d.root_subdir.to_string(),
            rewrite_preset: d.rewrite_preset.to_string(),
            default_port: d.default_port,
            docs_url: d.docs_url.to_string(),
        }
    }
}

/// 解析 PHP 版本键（如 "8.3"）为 (major, minor)。
pub fn parse_php_key(ver: &str) -> Option<(u32, u32)> {
    let mut it = ver.trim().split('.');
    let major: u32 = it.next()?.parse().ok()?;
    let minor: u32 = it.next()?.parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some((major, minor))
}

/// 默认框架目录（v1）。版本约束为当前实测通过的主版本：
/// - Laravel 13（要求 PHP >= 8.3）
/// - ThinkPHP 8（要求 PHP >= 8.0）
/// - Webman 2（要求 PHP >= 8.1）
pub const FRAMEWORKS: &[FrameworkDef] = &[
    FrameworkDef {
        id: "laravel",
        name: "Laravel",
        kind: FrameworkKind::Web,
        description: "生态完善的 PHP Web 框架，适合中大型与现代 Web 应用。",
        package: "laravel/laravel",
        version_req: "^13.0",
        php_min: (8, 3),
        php_max: None,
        required_extensions: &["openssl", "pdo_mysql", "mbstring", "fileinfo", "curl"],
        root_subdir: "public",
        rewrite_preset: "laravel",
        supports_database: true,
        default_port: None,
        docs_url: "https://laravel.com/docs",
    },
    FrameworkDef {
        id: "thinkphp",
        name: "ThinkPHP",
        kind: FrameworkKind::Web,
        description: "国内常用的轻量 PHP 框架，上手快、约定简洁，适合中小型项目与学习。",
        package: "topthink/think",
        version_req: "^8.0",
        php_min: (8, 0),
        php_max: None,
        required_extensions: &["openssl", "pdo_mysql", "mbstring", "curl"],
        root_subdir: "public",
        rewrite_preset: "thinkphp",
        supports_database: true,
        default_port: None,
        docs_url: "https://doc.thinkphp.cn/",
    },
    FrameworkDef {
        id: "webman",
        name: "Webman",
        kind: FrameworkKind::Cli,
        description: "基于 Workerman 的常驻内存 PHP 框架，作为 CLI 项目创建与启停，独立端口访问。",
        package: "workerman/webman",
        version_req: "^2.0",
        php_min: (8, 1),
        php_max: None,
        required_extensions: &["openssl", "pdo_mysql", "mbstring", "curl"],
        root_subdir: "",
        rewrite_preset: "none",
        supports_database: false,
        default_port: Some(8787),
        docs_url: "https://www.workerman.net/doc/webman",
    },
];

pub fn framework_specs() -> Vec<FrameworkSpec> {
    FRAMEWORKS.iter().map(FrameworkSpec::from).collect()
}

pub fn framework_by_id(id: &str) -> Option<&'static FrameworkDef> {
    FRAMEWORKS.iter().find(|f| f.id == id.trim())
}

// ---------------------------------------------------------------------------
// 国内镜像源
// ---------------------------------------------------------------------------

pub const MIRROR_AUTO: &str = "auto";
pub const MIRROR_ALIYUN: &str = "aliyun";
pub const MIRROR_TENCENT: &str = "tencent";
pub const MIRROR_OFFICIAL: &str = "official";

/// 合法镜像源选择值（设置项与请求共用）。
pub const MIRROR_IDS: [&str; 4] = [MIRROR_AUTO, MIRROR_ALIYUN, MIRROR_TENCENT, MIRROR_OFFICIAL];

/// 解析镜像源选择：空值按 auto；非法值返回 None（由调用方决定报错或回落）。
pub fn normalize_mirror(sel: Option<&str>) -> Option<&'static str> {
    let raw = sel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(MIRROR_AUTO);
    MIRROR_IDS.iter().copied().find(|id| *id == raw)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorCandidate {
    pub id: &'static str,
    pub name: &'static str,
    /// None = 官方默认 Packagist（不写 repositories 覆盖）
    pub url: Option<&'static str>,
}

const ALIYUN_MIRROR: MirrorCandidate = MirrorCandidate {
    id: MIRROR_ALIYUN,
    name: "阿里云",
    url: Some("https://mirrors.aliyun.com/composer/"),
};
const TENCENT_MIRROR: MirrorCandidate = MirrorCandidate {
    id: MIRROR_TENCENT,
    name: "腾讯云",
    url: Some("https://mirrors.cloud.tencent.com/composer/"),
};
const OFFICIAL_MIRROR: MirrorCandidate = MirrorCandidate {
    id: MIRROR_OFFICIAL,
    name: "官方",
    url: None,
};

/// 给定用户选择，返回实际尝试顺序：
/// - auto：腾讯云 → 阿里云 → 官方（实测腾讯云镜像对 Laravel 13 / ThinkPHP 8 / Webman 2 的元数据与 dist 更新更及时；
///   阿里云镜像在 2026-12 实测缺少 topthink/think-trace 2.0 等新包，故置于其次作为回退）
/// - 手动：仅该项
pub fn mirror_plan(selection: &str) -> Vec<MirrorCandidate> {
    match selection.trim() {
        MIRROR_AUTO => vec![TENCENT_MIRROR, ALIYUN_MIRROR, OFFICIAL_MIRROR],
        MIRROR_ALIYUN => vec![ALIYUN_MIRROR],
        MIRROR_TENCENT => vec![TENCENT_MIRROR],
        MIRROR_OFFICIAL => vec![OFFICIAL_MIRROR],
        _ => vec![TENCENT_MIRROR, ALIYUN_MIRROR, OFFICIAL_MIRROR],
    }
}

/// 按镜像 id 查找候选（用于单测与展示）。
pub fn mirror_by_id(id: &str) -> Option<MirrorCandidate> {
    match id {
        MIRROR_ALIYUN => Some(ALIYUN_MIRROR),
        MIRROR_TENCENT => Some(TENCENT_MIRROR),
        MIRROR_OFFICIAL => Some(OFFICIAL_MIRROR),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_three_frameworks_and_valid_fields() {
        let specs = framework_specs();
        let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["laravel", "thinkphp", "webman"]);
        for s in &specs {
            assert!(!s.name.is_empty());
            assert!(!s.description.is_empty());
            let def = framework_by_id(&s.id).unwrap();
            assert!(!def.package.is_empty());
            assert!(!def.version_req.is_empty());
            assert!(s.requires_composer);
            assert!(
                s.rewrite_preset == "none"
                    || s.rewrite_preset == "laravel"
                    || s.rewrite_preset == "thinkphp"
            );
            if s.kind == "cli" {
                assert!(!s.supports_database);
                assert!(s.default_port.is_some());
                assert!(s.root_subdir.is_empty());
            } else {
                assert_eq!(s.root_subdir, "public");
            }
            assert!(s.docs_url.starts_with("https://"));
        }
        assert!(framework_by_id("laravel").is_some());
        assert!(framework_by_id("wordpress").is_none());
        assert!(framework_by_id("").is_none());
    }

    #[test]
    fn php_constraints_respected() {
        let l = framework_by_id("laravel").unwrap();
        assert!(!l.php_allows("8.2"));
        assert!(l.php_allows("8.3"));
        assert!(l.php_allows("8.6"));
        assert!(!l.php_allows("7.4"));
        let t = framework_by_id("thinkphp").unwrap();
        assert!(!t.php_allows("7.4"));
        assert!(t.php_allows("8.1"));
        let w = framework_by_id("webman").unwrap();
        assert!(!w.php_allows("8.0"));
        assert!(w.php_allows("8.1"));
    }

    #[test]
    fn mirror_plan_orders_and_validation() {
        let auto: Vec<&str> = mirror_plan("auto").iter().map(|m| m.id).collect();
        assert_eq!(auto, vec!["tencent", "aliyun", "official"]);
        assert_eq!(mirror_plan("aliyun").len(), 1);
        assert_eq!(mirror_plan("tencent")[0].id, "tencent");
        assert_eq!(mirror_plan("official")[0].url, None);
        assert!(mirror_plan("aliyun")[0]
            .url
            .unwrap()
            .starts_with("https://"));
        assert!(mirror_plan("unknown").len() >= 2);
        assert_eq!(normalize_mirror(None), Some("auto"));
        assert_eq!(normalize_mirror(Some("  ")), Some("auto"));
        assert_eq!(normalize_mirror(Some("tencent")), Some("tencent"));
        assert_eq!(normalize_mirror(Some("evil")), None);
    }
}
