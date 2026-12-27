//! Nginx：配置渲染、`-t` 校验、`-s reload/quit`、运行前缀目录准备（9.1）。

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use crate::config::render::{
    render_enable_php, render_nginx_main, render_site_nginx_tls, to_slashes, SiteTlsCtx,
};
use crate::constants::PHP_VERSIONS;
use crate::error::AppError;
use crate::models::ReloadReport;
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;
use crate::supervisor::ProcId;

use super::{
    display_cmd, ordered_web_sites, web_required_ports, with_trailing_sep, write_config, PostStart,
    ServiceSpec, StopStrategy,
};

/// 渲染全部 Nginx 配置：`<ROOT>/config/nginx/**` 为生成物，镜像到 `<prefix>/conf/**` 供 nginx 实际加载。
pub fn render_all(state: &AppState) -> Result<(), AppError> {
    let paths = &state.paths;
    let prefix = paths.nginx_prefix();
    let conf_dir = prefix.join("conf");
    let cfg_dir = paths.nginx_config_dir();

    for d in [
        conf_dir.join("conf.d").join("php"),
        conf_dir.join("conf.d").join("sites"),
        prefix.join("logs"),
        prefix.join("temp").join("client_body"),
        prefix.join("temp").join("proxy"),
        prefix.join("temp").join("fastcgi"),
        prefix.join("temp").join("uwsgi"),
        prefix.join("temp").join("scgi"),
        cfg_dir.join("conf.d").join("php"),
        cfg_dir.join("conf.d").join("sites"),
    ] {
        std::fs::create_dir_all(&d).map_err(|e| AppError::io(&d, e))?;
    }

    // 复制官方 mime.types / fastcgi_params 到运行前缀（运行时未安装时跳过）
    for f in ["mime.types", "fastcgi_params"] {
        let src = paths.runtime.join("nginx").join("conf").join(f);
        if src.is_file() {
            let dst = conf_dir.join(f);
            let need = match (std::fs::read(&src), std::fs::read(&dst)) {
                (Ok(a), Ok(b)) => a != b,
                _ => true,
            };
            if need {
                std::fs::copy(&src, &dst).map_err(|e| AppError::io(&dst, e))?;
            }
        }
    }

    // 主配置：若 config/nginx/nginx.conf 已被用户自定义，优先使用自定义内容并同步到运行前缀
    let cfg_main = cfg_dir.join("nginx.conf");
    let main = if state.is_config_customized(&cfg_main) {
        std::fs::read_to_string(&cfg_main).unwrap_or(render_nginx_main()?)
    } else {
        render_nginx_main()?
    };
    write_config(state, &cfg_main, &main)?;
    write_config(state, &conf_dir.join("nginx.conf"), &main)?;

    // enable-php-<ver>.conf（每版本一份）
    for (ver, _) in PHP_VERSIONS {
        let content = render_enable_php(ver, paths)?;
        let name = format!("enable-php-{}.conf", ver.replace('.', ""));
        write_config(
            state,
            &cfg_dir.join("conf.d").join("php").join(&name),
            &content,
        )?;
        write_config(
            state,
            &conf_dir.join("conf.d").join("php").join(&name),
            &content,
        )?;
    }

    // 站点 vhost：仅启用的 php/static 站点；清理已删除/禁用站点的残留文件
    let wanted = ordered_web_sites(state);
    let wanted_names: HashSet<String> = wanted.iter().map(|s| format!("{}.conf", s.id)).collect();
    for dir in [
        cfg_dir.join("conf.d").join("sites"),
        conf_dir.join("conf.d").join("sites"),
    ] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".conf") && !wanted_names.contains(&name) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
    let settings = state.settings.read().clone();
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
        let content = render_site_nginx_tls(s, tls.as_ref())?;
        let name = format!("{}.conf", s.id);
        write_config(
            state,
            &cfg_dir.join("conf.d").join("sites").join(&name),
            &content,
        )?;
        write_config(
            state,
            &conf_dir.join("conf.d").join("sites").join(&name),
            &content,
        )?;
    }
    Ok(())
}

pub fn spec(state: &AppState) -> Result<ServiceSpec, AppError> {
    let paths = &state.paths;
    let exe = paths.nginx_exe();
    if !exe.is_file() {
        return Err(AppError::runtime(
            "Nginx 未安装，请先在「运行时」安装 nginx",
        ));
    }
    let prefix = paths.nginx_prefix();
    let prefix_s = with_trailing_sep(&prefix);
    let (stdout, stderr) = crate::supervisor::log_paths(paths, &ProcId::Engine);
    let args = vec![
        OsString::from("-p"),
        OsString::from(prefix_s.clone()),
        OsString::from("-c"),
        OsString::from("conf/nginx.conf"),
    ];
    Ok(ServiceSpec {
        display: display_cmd(&exe, &args),
        spawn: SpawnSpec {
            exe: exe.clone(),
            args,
            cwd: prefix,
            env: vec![],
            stdout: Some(stdout),
            stderr: Some(stderr),
            force_quote_first: false,
        },
        stop: StopStrategy::NginxQuit {
            exe,
            prefix: prefix_s,
        },
        stop_timeout: Duration::from_secs(5),
        post_start: PostStart::None,
        required_ports: web_required_ports(state),
    })
}

/// `nginx -p <prefix> -t` 配置校验。
pub fn test_config(state: &AppState) -> (bool, String) {
    let paths = &state.paths;
    let exe = paths.nginx_exe();
    if !exe.is_file() {
        return (false, "Nginx 未安装".to_string());
    }
    let prefix = with_trailing_sep(&paths.nginx_prefix());
    match crate::platform::run_short(&exe, &["-p", &prefix, "-t"]) {
        Ok(out) => {
            let text = crate::platform::output_text(&out);
            let ok = out.status.success() && text.contains("test is successful");
            (ok, text)
        }
        Err(e) => (false, format!("执行 nginx -t 失败：{e}")),
    }
}

/// `nginx -s reload`（先 `-t` 校验）。
pub fn reload(state: &AppState) -> ReloadReport {
    let (ok_test, out_test) = test_config(state);
    if !ok_test {
        return ReloadReport {
            checked: false,
            ok: false,
            output: out_test,
        };
    }
    let paths = &state.paths;
    let exe = paths.nginx_exe();
    let prefix = with_trailing_sep(&paths.nginx_prefix());
    match crate::platform::run_short(&exe, &["-p", &prefix, "-s", "reload"]) {
        Ok(out) => {
            let text = crate::platform::output_text(&out);
            let ok = out.status.success();
            let combined = if text.is_empty() {
                out_test
            } else {
                format!("{out_test}\n{text}")
            };
            ReloadReport {
                checked: true,
                ok,
                output: combined,
            }
        }
        Err(e) => ReloadReport {
            checked: true,
            ok: false,
            output: format!("{out_test}\n执行 nginx -s reload 失败：{e}"),
        },
    }
}

/// `nginx -v` 提取版本号。
pub fn version(exe: &Path) -> Option<String> {
    let out = crate::platform::run_short(exe, &["-v"]).ok()?;
    let text = crate::platform::output_text(&out);
    let idx = text.find("nginx/")?;
    let rest = &text[idx + "nginx/".len()..];
    let ver: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if ver.is_empty() {
        None
    } else {
        Some(ver)
    }
}

#[allow(dead_code)]
pub fn to_slashes_pub(p: &Path) -> String {
    to_slashes(p)
}
