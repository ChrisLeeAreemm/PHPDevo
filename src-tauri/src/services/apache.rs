//! Apache：httpd.conf / vhosts 渲染、`-t` 校验、mod_proxy_fcgi 接入 PHP-FastCGI（9.2）。

use std::ffi::OsString;
use std::time::Duration;

use crate::config::render::{
    render_httpd_managed, render_site_apache_tls, to_slashes, HttpdMainVars, SiteTlsCtx,
};
use crate::error::AppError;
use crate::models::ReloadReport;
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;
use crate::supervisor::ProcId;

use super::{
    display_cmd, ordered_web_sites, web_required_ports, write_config, PostStart, ServiceSpec,
    StopStrategy,
};

const MANAGED_BEGIN: &str = "# >>> PHPDevo managed directives >>>";
const MANAGED_END: &str = "# <<< PHPDevo managed directives <<<";

const REQUIRED_MODULES: [(&str, &str); 6] = [
    ("proxy_module", "modules/mod_proxy.so"),
    ("proxy_fcgi_module", "modules/mod_proxy_fcgi.so"),
    // 伪静态 / 静态缓存 / gzip（Apache Lounge 自带模块）
    ("rewrite_module", "modules/mod_rewrite.so"),
    ("expires_module", "modules/mod_expires.so"),
    ("deflate_module", "modules/mod_deflate.so"),
    // HTTPS 站点（自动 SSL / 强制 HTTPS）
    ("ssl_module", "modules/mod_ssl.so"),
];

/// 渲染 httpd.conf 与 httpd-vhosts.conf。
pub fn render_all(state: &AppState) -> Result<(), AppError> {
    let paths = &state.paths;
    let logs_dir = paths.apache_logs();
    let cfg_dir = paths.config.join("apache");
    for d in [logs_dir.clone(), cfg_dir.join("conf").join("extra")] {
        std::fs::create_dir_all(&d).map_err(|e| AppError::io(&d, e))?;
    }

    // vhosts：所有启用的 php/static 站点
    let settings = state.settings.read().clone();
    let wanted = ordered_web_sites(state);
    let mut vhosts = String::from("# PHPDevo generated vhosts — edits will be overwritten\r\n");
    for s in &wanted {
        let tls = if s.https_enabled {
            let certs = crate::ssl::ensure_site_cert(state, &s.id, &s.hosts)?;
            Some(SiteTlsCtx {
                https_port: if s.address_mode == crate::sites::AddressMode::Hosts {
                    settings.engine_https_port
                } else {
                    s.listen_port
                },
                http_port: if s.address_mode == crate::sites::AddressMode::Hosts {
                    Some(settings.engine_http_port)
                } else {
                    None
                },
                cert: to_slashes(&certs.cert),
                key: to_slashes(&certs.key),
            })
        } else {
            None
        };
        vhosts.push_str(&render_site_apache_tls(s, &logs_dir, tls.as_ref())?);
        vhosts.push_str("\r\n");
    }
    write_config(state, &paths.apache_vhosts(), &vhosts)?;

    let mut extra_listens: Vec<u16> = Vec::new();
    for s in &wanted {
        if !s.kind.is_web() {
            continue;
        }
        if s.https_enabled {
            if s.address_mode == crate::sites::AddressMode::Hosts {
                extra_listens.push(settings.engine_https_port);
                if !s.force_https {
                    extra_listens.push(s.listen_port);
                }
            } else {
                extra_listens.push(s.listen_port);
            }
        } else {
            extra_listens.push(s.listen_port);
        }
    }
    extra_listens.retain(|p| *p != settings.engine_http_port);
    extra_listens.sort_unstable();
    extra_listens.dedup();

    let managed = render_httpd_managed(&HttpdMainVars {
        server_root: &paths.apache_root(),
        listen_port: settings.engine_http_port,
        extra_listens: &extra_listens,
        logs_dir: &logs_dir,
        www_dir: &paths.data.join("www"),
        vhosts_file: &paths.apache_vhosts(),
    })?;

    let base_path = paths.apache_root().join("conf").join("httpd.conf");
    let base = std::fs::read_to_string(&base_path).unwrap_or_default();
    let merged = merge_httpd_conf(&base, &managed, &to_slashes(&paths.apache_root()));
    write_config(state, &paths.apache_conf(), &merged)?;
    Ok(())
}

/// 从 httpd-vhosts.conf 中提取 `# >>> PHPDevo site <id> >>>` 到 `# <<< PHPDevo site <id> <<<` 的块（含标记行）。
pub fn extract_site_block(vhosts: &str, site_id: &str) -> Option<String> {
    let begin = format!("# >>> PHPDevo site {site_id} >>>");
    let end = format!("# <<< PHPDevo site {site_id} <<<");
    let mut out: Vec<&str> = Vec::new();
    let mut inside = false;
    for line in vhosts.lines() {
        let t = line.trim();
        if !inside {
            if t == begin {
                inside = true;
                out.push(t);
            }
        } else {
            out.push(t);
            if t == end {
                return Some(out.join("\n"));
            }
        }
    }
    None
}

/// 把 Apache Lounge 默认 httpd.conf 与 PHPDevo 受控指令合并：
/// 重写 `Define SRVROOT`（模块相对路径基于 ServerRoot 解析）、注释冲突的默认指令、
/// 启用 proxy 模块、追加受控块（可重复渲染，幂等）。
pub fn merge_httpd_conf(base: &str, managed: &str, server_root_slashes: &str) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_managed = false;
    let mut module_found = [false; REQUIRED_MODULES.len()];
    let mut srvroot_found = false;

    for raw in base.lines() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed == MANAGED_BEGIN {
            in_managed = true;
            continue;
        }
        if in_managed {
            if trimmed == MANAGED_END {
                in_managed = false;
            }
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();

        // 重写 Define SRVROOT：LoadModule 的相对 modules/ 路径依赖它
        if lower.starts_with("define ") && lower.contains("srvroot") {
            out_lines.push(format!("Define SRVROOT \"{server_root_slashes}\""));
            srvroot_found = true;
            continue;
        }

        // 已注释或生效的 LoadModule：替换为启用状态
        let mut replaced = false;
        for (i, (mname, mfile)) in REQUIRED_MODULES.iter().enumerate() {
            let active = format!("loadmodule {}", mname.to_ascii_lowercase());
            let stripped = lower.trim_start_matches('#').trim_start();
            if stripped.starts_with(&active)
                && (stripped.len() == active.len() || stripped.as_bytes()[active.len()] == b' ')
            {
                out_lines.push(format!("LoadModule {mname} {mfile}"));
                module_found[i] = true;
                replaced = true;
                break;
            }
        }
        if replaced {
            continue;
        }

        // 与受控指令冲突的默认行 → 注释掉（保持行位置，便于排错）
        let conflicts = [
            "listen ",
            "servername ",
            "documentroot ",
            "errorlog ",
            "customlog ",
            "pidfile ",
        ];
        if !trimmed.starts_with('#') && conflicts.iter().any(|k| lower.starts_with(k)) {
            out_lines.push(format!("#PHPDevo-disabled {line}"));
            continue;
        }
        out_lines.push(line.to_string());
    }

    let mut result = out_lines.join("\r\n");
    if !result.is_empty() && !result.ends_with("\r\n") {
        result.push_str("\r\n");
    }
    if !srvroot_found {
        result.push_str(&format!("Define SRVROOT \"{server_root_slashes}\"\r\n"));
    }
    for (i, (mname, mfile)) in REQUIRED_MODULES.iter().enumerate() {
        if !module_found[i] {
            result.push_str(&format!("LoadModule {mname} {mfile}\r\n"));
        }
    }
    result.push_str(managed);
    if !result.ends_with('\n') {
        result.push_str("\r\n");
    }
    result
}

pub fn spec(state: &AppState) -> Result<ServiceSpec, AppError> {
    let paths = &state.paths;
    let exe = paths.apache_exe();
    if !exe.is_file() {
        return Err(AppError::runtime(
            "Apache 未安装，请先在「运行时」安装 apache",
        ));
    }
    let conf = paths.apache_conf();
    let (stdout, stderr) = crate::supervisor::log_paths(paths, &ProcId::Engine);
    let args = vec![
        OsString::from("-f"),
        OsString::from(conf.display().to_string()),
    ];

    // 端口：引擎端口 + HTTPS 端口 + 端口模式站点独立端口
    let required = web_required_ports(state);

    Ok(ServiceSpec {
        display: display_cmd(&exe, &args),
        spawn: SpawnSpec {
            exe,
            args,
            cwd: paths.apache_root(),
            env: vec![],
            stdout: Some(stdout),
            stderr: Some(stderr),
            force_quote_first: false,
        },
        stop: StopStrategy::ConsoleBreak,
        stop_timeout: Duration::from_secs(5),
        post_start: PostStart::None,
        required_ports: required,
    })
}

/// `httpd.exe -f <conf> -t` 配置校验（输出 Syntax OK）。
pub fn test_config(state: &AppState) -> (bool, String) {
    let paths = &state.paths;
    let exe = paths.apache_exe();
    if !exe.is_file() {
        return (false, "Apache 未安装".to_string());
    }
    let conf = paths.apache_conf();
    match crate::platform::run_short(&exe, &["-f", &conf.display().to_string(), "-t"]) {
        Ok(out) => {
            let text = crate::platform::output_text(&out);
            let ok = out.status.success() && text.contains("Syntax OK");
            (ok, text)
        }
        Err(e) => (false, format!("执行 httpd -t 失败：{e}")),
    }
}

#[allow(dead_code)]
pub fn vhosts_slashes(state: &AppState) -> String {
    to_slashes(&state.paths.apache_vhosts())
}

#[allow(dead_code)]
pub fn reload_not_supported() -> ReloadReport {
    ReloadReport {
        checked: false,
        ok: false,
        output: "Apache 非服务模式不支持热重载，请重启引擎".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_conf_is_idempotent_and_activates_modules() {
        let base = "\r\nDefine SRVROOT \"c:/Apache24\"\r\nListen 80\r\n#Listen 443\r\nServerName localhost:80\r\nDocumentRoot \"${SRVROOT}/htdocs\"\r\nErrorLog \"logs/error.log\"\r\nCustomLog \"logs/access.log\" common\r\n#LoadModule proxy_module modules/mod_proxy.so\r\n#LoadModule proxy_fcgi_module modules/mod_proxy_fcgi.so\r\nLoadModule rewrite_module modules/mod_rewrite.so\r\n";
        let managed = "# >>> PHPDevo managed directives >>>\r\nServerRoot \"D:/root/runtime/apache\"\r\nListen 80\r\n# <<< PHPDevo managed directives <<<\r\n";
        let once = merge_httpd_conf(base, managed, "D:/root/runtime/apache");
        assert!(once.contains("Define SRVROOT \"D:/root/runtime/apache\"\r\n"));
        assert!(!once.contains("c:/Apache24"));
        assert!(once.contains("LoadModule proxy_module modules/mod_proxy.so\r\n"));
        assert!(once.contains("LoadModule proxy_fcgi_module modules/mod_proxy_fcgi.so\r\n"));
        assert!(once.contains("#PHPDevo-disabled Listen 80"));
        assert!(
            once.contains("#Listen 443"),
            "already commented line should be untouched"
        );
        assert!(once.contains("LoadModule rewrite_module modules/mod_rewrite.so"));
        assert_eq!(once.matches(MANAGED_BEGIN).count(), 1);
        // 再次合并（以第一次结果为 base）不应产生重复
        let twice = merge_httpd_conf(&once, managed, "D:/root/runtime/apache");
        assert_eq!(twice.matches(MANAGED_BEGIN).count(), 1);
        assert_eq!(twice.matches("LoadModule proxy_module").count(), 1);
        assert_eq!(twice.matches("#PHPDevo-disabled Listen 80").count(), 1);
        assert!(!twice.contains("#PHPDevo-disabled #PHPDevo-disabled"));
    }
}
