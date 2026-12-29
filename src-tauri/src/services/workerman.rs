//! Workerman / Webman：项目检测（composer.json / composer.lock / 端口 / windows.php）与 PHP-CLI 常驻规格（9.9 / 11.1）。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use crate::constants::{DEFAULT_WEBMAN_PORT, WEBMAN_MIN_PHP, WEBMAN_MIN_WORKERMAN};
use crate::error::AppError;
use crate::models::ProjectDetection;
use crate::ports::RequiredPort;
use crate::sites::{CliRuntimeChoice, Site};
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;
use crate::supervisor::ProcId;

use super::{display_cmd, with_trailing_sep, PostStart, ServiceSpec, StopStrategy};

#[derive(Clone, Debug, Default)]
pub struct ComposerInfo {
    pub require: BTreeMap<String, String>,
    pub lock: Vec<(String, String)>,
}

/// 读取 composer.json（require）与 composer.lock（packages + packages-dev）。
pub fn read_composer(path: &Path) -> Result<ComposerInfo, String> {
    let cj = path.join("composer.json");
    let text = std::fs::read_to_string(&cj).map_err(|e| format!("无法读取 composer.json：{e}"))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("composer.json 解析失败：{e}"))?;
    let mut require = BTreeMap::new();
    if let Some(obj) = v.get("require").and_then(|r| r.as_object()) {
        for (k, val) in obj {
            if let Some(s) = val.as_str() {
                require.insert(k.clone(), s.to_string());
            }
        }
    }
    let mut lock = Vec::new();
    if let Ok(lt) = std::fs::read_to_string(path.join("composer.lock")) {
        if let Ok(lv) = serde_json::from_str::<serde_json::Value>(&lt) {
            for key in ["packages", "packages-dev"] {
                if let Some(arr) = lv.get(key).and_then(|x| x.as_array()) {
                    for p in arr {
                        let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        let version = p.get("version").and_then(|x| x.as_str()).unwrap_or("");
                        if !name.is_empty() {
                            lock.push((name.to_string(), version.to_string()));
                        }
                    }
                }
            }
        }
    }
    Ok(ComposerInfo { require, lock })
}

pub fn lock_version(info: &ComposerInfo, package: &str) -> Option<String> {
    info.lock
        .iter()
        .rev()
        .find(|(n, _)| n.eq_ignore_ascii_case(package))
        .map(|(_, v)| v.trim().trim_start_matches('v').to_string())
        .filter(|v| !v.is_empty())
}

/// 从 PHP 配置文本解析端口（兼容 `'listen' => 'http://0.0.0.0:8787'`、`env('X', 8787)`、`env('X', 'http://...:8787')`、`'port' => 9501`）。
pub fn parse_port(content: &str, key: &str, default: u16) -> u16 {
    let k = regex::escape(key);
    let patterns = [
        format!(r#"['"]{k}['"]\s*=>\s*['"][^'"]*?:(\d+)['"]"#),
        format!(r#"['"]{k}['"]\s*=>\s*env\(\s*['"][^'"]+['"]\s*,\s*['"][^'"]*?:(\d+)['"]\s*\)"#),
        format!(r#"['"]{k}['"]\s*=>\s*env\(\s*['"][^'"]+['"]\s*,\s*['"]?(\d+)['"]?\s*\)"#),
        format!(r#"['"]{k}['"]\s*=>\s*['"]?(\d+)['"]?"#),
    ];
    for p in patterns {
        if let Ok(re) = regex::Regex::new(&p) {
            if let Some(c) = re.captures(content) {
                if let Some(m) = c.get(1) {
                    if let Ok(v) = m.as_str().parse::<u16>() {
                        if v > 0 {
                            return v;
                        }
                    }
                }
            }
        }
    }
    default
}

/// 规范化 composer 版本约束（处理 `>= 8.1`、`>=8.1 <9.0`、`^8.1|^8.2`）。
pub fn normalize_req(c: &str) -> String {
    let first = c.split('|').next().unwrap_or(c).trim();
    let re = regex::Regex::new(r"([<>=~^!]+)\s+").unwrap();
    let s = re.replace_all(first, "$1").to_string();
    let tokens: Vec<&str> = s.split_whitespace().collect();
    if tokens.len() > 1 && !s.contains(',') {
        tokens.join(", ")
    } else {
        s
    }
}

pub fn version_satisfies(ver_major_minor: &str, constraint: &str) -> bool {
    let full = format!("{ver_major_minor}.0");
    let Ok(v) = semver::Version::parse(&full) else {
        return false;
    };
    let norm = normalize_req(constraint);
    match semver::VersionReq::parse(&norm) {
        Ok(req) => req.matches(&v),
        Err(_) => true,
    }
}

pub fn version_at_least(ver_major_minor: &str, major: u64, minor: u64) -> bool {
    let full = format!("{ver_major_minor}.0");
    match semver::Version::parse(&full) {
        Ok(v) => v >= semver::Version::new(major, minor, 0),
        Err(_) => false,
    }
}

/// 在已安装 PHP 中选择满足约束的最高版本。
pub fn choose_php_version(
    state: &AppState,
    constraint: Option<&str>,
    min: (u64, u64),
) -> Option<String> {
    let installed = state.installed_php_versions();
    for v in installed.iter().rev() {
        if !version_at_least(v, min.0, min.1) {
            continue;
        }
        if let Some(c) = constraint {
            if !version_satisfies(v, c) {
                continue;
            }
        }
        return Some(v.clone());
    }
    None
}

/// 项目检测入口（`project_detect`）。
pub fn detect(path: &Path) -> ProjectDetection {
    let mut det = ProjectDetection {
        path: path.to_string_lossy().to_string(),
        framework: "unknown".to_string(),
        driver: "unknown".to_string(),
        php_constraint: None,
        port: 0,
        has_windows_launcher: false,
        launch_script: String::new(),
        workerman_version: None,
        warnings: Vec::new(),
        suggested_runtime: None,
        fallback_hint: None,
        required_php: None,
    };
    if !path.is_dir() {
        det.warnings.push(format!("目录不存在：{}", path.display()));
        return det;
    }
    let info = match read_composer(path) {
        Ok(i) => i,
        Err(e) => {
            det.warnings.push(e);
            return det;
        }
    };
    let has_webman = info.require.contains_key("workerman/webman-framework");

    if has_webman {
        det.framework = "webman".to_string();
        det.driver = "workerman".to_string();
        det.php_constraint = info.require.get("php").cloned();
        det.required_php = Some(
            det.php_constraint
                .clone()
                .unwrap_or_else(|| format!(">={WEBMAN_MIN_PHP}")),
        );
        det.workerman_version = lock_version(&info, "workerman/workerman");
        if let Some(v) = &det.workerman_version {
            if let Ok(ver) = semver::Version::parse(v.trim_start_matches('v')) {
                let min = semver::Version::parse(WEBMAN_MIN_WORKERMAN)
                    .unwrap_or_else(|_| semver::Version::new(5, 1, 0));
                if ver < min {
                    det.warnings.push(format!(
                        "Workerman {v} < {WEBMAN_MIN_WORKERMAN}，建议 composer update workerman/workerman"
                    ));
                }
            }
        }
        // 端口解析：Webman 2.x 的监听地址在 `config/process.php` 的 `webman` 进程段（`'listen' => 'http://0.0.0.0:8787'`），
        // 旧版在 `config/server.php`；两处都没有（或不是字面量）时回退默认 8787。
        let process_php =
            std::fs::read_to_string(path.join("config").join("process.php")).unwrap_or_default();
        let server_php =
            std::fs::read_to_string(path.join("config").join("server.php")).unwrap_or_default();
        let from_process = parse_port(&process_php, "listen", 0);
        let from_server = parse_port(&server_php, "listen", 0);
        det.port = if from_process > 0 {
            from_process
        } else if from_server > 0 {
            from_server
        } else {
            DEFAULT_WEBMAN_PORT
        };
        det.has_windows_launcher = path.join("windows.php").is_file();
        if det.has_windows_launcher {
            det.launch_script = "windows.php".to_string();
        } else {
            det.launch_script = "start.php".to_string();
            det.warnings.push(
                "项目缺少 windows.php（官方 Windows 启动器），已回退 start.php；Windows 下每个启动文件只能实例化一个容器".to_string(),
            );
        }
        det.suggested_runtime = Some(CliRuntimeChoice::PhpCli);
    } else {
        det.warnings
            .push("composer.json 未声明 workerman/webman-framework，无法识别项目类型".to_string());
    }
    det
}

/// Webman 启动规格：PHP-CLI（windows.php，缺失时回退 start.php start）。
pub fn spec(state: &AppState, site: &Site) -> Result<ServiceSpec, AppError> {
    let cli = site
        .cli
        .as_ref()
        .ok_or_else(|| AppError::runtime("缺少 cli 元数据"))?;
    let paths = &state.paths;
    let default_php = state.settings.read().default_php.clone();
    let ver = cli
        .php_version
        .clone()
        .or_else(|| site.php_version.clone())
        .unwrap_or(default_php);
    if !state.is_php_installed(&ver) {
        return Err(AppError::runtime(format!(
            "PHP {ver} 未安装，请先在「运行时」安装"
        )));
    }
    crate::services::php_fcgi::write_ini_files(state, &ver)?;
    let (stdout, stderr) = crate::supervisor::log_paths(paths, &ProcId::Cli(site.id.clone()));
    let exe = paths.php_exe(&ver);
    // 官方 Windows 启动方式：存在 windows.php 时使用它；仅无 windows.php 时回退 start.php start
    let args = if site.root.join("windows.php").is_file() {
        vec![OsString::from("windows.php")]
    } else {
        vec![OsString::from("start.php"), OsString::from("start")]
    };
    let ini_dir = paths
        .php_ini(&ver)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.config.clone());
    let env = vec![("PHPRC".to_string(), with_trailing_sep(&ini_dir))];
    let display = display_cmd(&exe, &args);
    Ok(ServiceSpec {
        spawn: SpawnSpec {
            exe,
            args,
            cwd: site.root.clone(),
            env,
            stdout: Some(stdout),
            stderr: Some(stderr),
            force_quote_first: false,
        },
        stop: StopStrategy::ConsoleBreak,
        stop_timeout: Duration::from_secs(5),
        display,
        post_start: PostStart::None,
        required_ports: vec![RequiredPort {
            component: format!("cli:{}", site.id),
            port: cli.port,
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_port_variants() {
        assert_eq!(
            parse_port("'listen' => 'http://0.0.0.0:8787',", "listen", 0),
            8787
        );
        assert_eq!(
            parse_port(
                "'listen' => env('SERVER_LISTEN', 'http://0.0.0.0:8790'),",
                "listen",
                0
            ),
            8790
        );
        assert_eq!(
            parse_port("'listen' => env('SERVER_LISTEN', 8791),", "listen", 0),
            8791
        );
        assert_eq!(
            parse_port("'listen' => 'http://[::]:8788'", "listen", 0),
            8788
        );
        assert_eq!(parse_port("'port' => 9501,", "port", 0), 9501);
        assert_eq!(parse_port("'port' => env('PORT', 9502),", "port", 0), 9502);
        assert_eq!(parse_port("nothing here", "port", 9501), 9501);
    }

    #[test]
    fn version_constraints() {
        assert!(version_satisfies("8.3", ">=8.1"));
        assert!(!version_satisfies("8.0", ">=8.1"));
        assert!(version_satisfies("8.2", "^8.1"));
        assert!(version_satisfies("8.3", ">=8.1 <9.0"));
        assert!(version_satisfies("8.4", ">= 8.2"));
        assert!(version_satisfies("8.2", ">=8.1, >=8.2"));
        assert!(!version_satisfies("8.1", ">=8.1, >=8.2"));
        assert!(version_at_least("8.2", 8, 2));
        assert!(!version_at_least("8.1", 8, 2));
    }

    fn temp_webman_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "phpdevo-webman-detect-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(
            dir.join("composer.json"),
            r#"{"require":{"php":">=8.1","workerman/webman-framework":"^2.1"}}"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn detect_port_prefers_process_php_listen() {
        // Webman 2.x 骨架：listen 在 config/process.php 的 webman 段，config/server.php 里没有 listen
        let dir = temp_webman_dir("process");
        std::fs::write(
            dir.join("config").join("process.php"),
            "<?php\nreturn [\n    'webman' => [\n        'handler' => Http::class,\n        'listen' => 'http://0.0.0.0:8788',\n        'count' => 4,\n    ],\n    'monitor' => [\n        'handler' => app\\process\\Monitor::class,\n    ],\n];\n",
        )
        .unwrap();
        // server.php 存在但只有其他配置（没有 listen），不能因它回退成 8787
        std::fs::write(
            dir.join("config").join("server.php"),
            "<?php\nreturn [\n    'event_loop' => '',\n    'stop_timeout' => 2,\n];\n",
        )
        .unwrap();
        let det = detect(&dir);
        assert_eq!(det.framework, "webman");
        assert_eq!(det.port, 8788, "应读取 config/process.php 的 listen 端口");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_port_falls_back_to_server_php_then_default() {
        // 只有旧版 config/server.php（含 listen）→ 回退读取
        let dir = temp_webman_dir("server");
        std::fs::write(
            dir.join("config").join("server.php"),
            "<?php\nreturn [\n    'listen' => 'http://0.0.0.0:8799',\n];\n",
        )
        .unwrap();
        let det = detect(&dir);
        assert_eq!(
            det.port, 8799,
            "process.php 不存在时应回退 config/server.php"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // 两个文件都不存在（或都没有 listen）→ 默认 8787
        let dir = temp_webman_dir("none");
        let det = detect(&dir);
        assert_eq!(det.port, 8787, "无配置时应回退默认端口 8787");
        std::fs::write(
            dir.join("config").join("process.php"),
            "<?php\nreturn [\n    'webman' => [\n        'listen' => 'http://0.0.0.0:0',\n    ],\n];\n",
        )
        .unwrap();
        let det = detect(&dir);
        assert_eq!(det.port, 8787, "无法解析出有效端口时应回退默认 8787");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_fixtures() {
        let fx = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("tests")
            .join("fixtures");
        let w = detect(&fx.join("webman-demo"));
        assert_eq!(w.framework, "webman");
        assert_eq!(w.driver, "workerman");
        assert_eq!(w.port, 8787);
        assert!(w.has_windows_launcher);
        assert_eq!(w.launch_script, "windows.php");
        assert_eq!(w.workerman_version.as_deref(), Some("5.1.4"));
        assert_eq!(w.suggested_runtime, Some(CliRuntimeChoice::PhpCli));
        assert!(w.warnings.is_empty(), "warnings: {:?}", w.warnings);

        let unk = detect(&fx.join("phpinfo-site"));
        assert_eq!(unk.framework, "unknown");
        assert!(!unk.warnings.is_empty());

        // 缺少 windows.php 的项目：回退 start.php 并给出警告；Workerman < 5.1 警告
        let tmp = std::env::temp_dir().join("phpdevo-webman-nowin");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("config")).unwrap();
        std::fs::write(
            tmp.join("composer.json"),
            r#"{"require":{"php":">=8.1","workerman/webman-framework":"^2.1"}}"#,
        )
        .unwrap();
        std::fs::write(
            tmp.join("composer.lock"),
            r#"{"packages":[{"name":"workerman/workerman","version":"v5.0.0"}]}"#,
        )
        .unwrap();
        std::fs::write(
            tmp.join("config").join("server.php"),
            "<?php return ['listen' => 'http://0.0.0.0:8799'];",
        )
        .unwrap();
        let nw = detect(&tmp);
        assert_eq!(nw.port, 8799);
        assert!(!nw.has_windows_launcher);
        assert_eq!(nw.launch_script, "start.php");
        assert!(nw.warnings.iter().any(|w| w.contains("windows.php")));
        assert!(nw.warnings.iter().any(|w| w.contains("Workerman")));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
