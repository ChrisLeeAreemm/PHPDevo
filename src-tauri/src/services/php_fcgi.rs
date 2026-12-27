//! PHP-FastCGI：每版本一个 php-cgi-spawner 池（9.3）。

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::config::render::{load_php_patch, php_port, render_php_ini};
use crate::constants::{PHP_FCGI_MAX_REQUESTS, PHP_HELP_MAX_REQUESTS, PHP_VERSIONS};
use crate::error::AppError;
use crate::ports::RequiredPort;
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;
use crate::supervisor::ProcId;

use super::{display_cmd, write_config, PostStart, ServiceSpec, StopStrategy};

pub fn is_valid_version(v: &str) -> bool {
    PHP_VERSIONS.iter().any(|(ver, _)| *ver == v)
}

/// 根据补丁默认值与用户开关计算最终生效的扩展列表。
pub fn effective_extensions(
    patch: &crate::config::render::PhpIniPatch,
    toggles: Option<&std::collections::BTreeMap<String, bool>>,
) -> (Vec<String>, Vec<String>) {
    let mut exts = patch.extensions.clone();
    let mut zends = patch.zend_extensions.clone();
    if let Some(m) = toggles {
        exts.retain(|e| m.get(e).copied().unwrap_or(true));
        zends.retain(|z| m.get(z).copied().unwrap_or(true));
        for (k, v) in m {
            if *v
                && !exts.contains(k)
                && !zends.contains(k)
                && !patch.extensions.contains(k)
                && !patch.zend_extensions.contains(k)
            {
                if crate::php_ext::is_zend(k) {
                    zends.push(k.clone());
                } else {
                    exts.push(k.clone());
                }
            }
        }
    }
    (exts, zends)
}

/// 渲染 `<ROOT>/config/php/<ver>/php.ini`（基于官方 php.ini-development）。
pub fn write_ini_files(state: &AppState, version: &str) -> Result<(), AppError> {
    let paths = &state.paths;
    crate::config::ensure_ca_bundle(paths)?;
    let patch = load_php_patch()?;
    let settings = state.settings.read().clone();
    let toggles = settings.php_extensions.get(version);
    let (exts, zends) = effective_extensions(&patch, toggles);
    let ini = render_php_ini(
        version,
        paths,
        &patch,
        &settings.php_ini_overrides,
        &exts,
        &zends,
    )?;
    write_config(state, &paths.php_ini(version), &ini)?;
    Ok(())
}

/// Composer 运行参数：若当前 PHP 配置未启用 openssl，则追加 `-d extension=openssl`（Composer HTTPS 必需）。
pub fn composer_openssl_args(state: &AppState, version: &str) -> Result<Vec<OsString>, AppError> {
    let patch = load_php_patch()?;
    let settings = state.settings.read().clone();
    let toggles = settings.php_extensions.get(version);
    let (exts, _) = effective_extensions(&patch, toggles);
    if exts.iter().any(|e| e.eq_ignore_ascii_case("openssl")) {
        Ok(vec![])
    } else {
        Ok(vec![
            OsString::from("-d"),
            OsString::from("extension=openssl"),
        ])
    }
}

/// 渲染所有已安装版本的 php.ini。
pub fn write_all_installed_inis(state: &AppState) -> Result<(), AppError> {
    for v in state.installed_php_versions() {
        write_ini_files(state, &v)?;
    }
    Ok(())
}

pub fn spec(state: &AppState, version: &str) -> Result<ServiceSpec, AppError> {
    if !is_valid_version(version) {
        return Err(AppError::runtime(format!("不支持的 PHP 版本：{version}")));
    }
    let paths = &state.paths;
    let spawner = paths.spawner_exe();
    if !spawner.is_file() {
        return Err(AppError::runtime(
            "php-cgi-spawner 未安装且自动安装未完成，请稍后重试或在「运行时」检查 php-cgi-spawner",
        ));
    }
    let php_cgi = paths.php_cgi_exe(version);
    if !php_cgi.is_file() {
        return Err(AppError::runtime(format!(
            "PHP {version} 未安装，请先在「运行时」安装"
        )));
    }
    write_ini_files(state, version)?;
    let ini = paths.php_ini(version);
    let port = php_port(version);
    let children = state.settings.read().php_fcgi_children.clone();
    let id = ProcId::PhpFcg(version.to_string());
    let (stdout, stderr) = crate::supervisor::log_paths(paths, &id);

    // php-cgi-spawner 参数：[0] 子命令（整体加引号） [1] 端口 [2] N[+M]
    let child_cmd = format!("{} -c {}", php_cgi.display(), ini.display());
    let args = vec![
        OsString::from(child_cmd),
        OsString::from(port.to_string()),
        OsString::from(children.clone()),
    ];
    Ok(ServiceSpec {
        display: format!(
            "php-cgi-spawner.exe \"{}\" {} {}",
            php_cgi.display(),
            port,
            children
        ),
        spawn: SpawnSpec {
            exe: spawner.clone(),
            args,
            cwd: paths.php_dir(version),
            env: vec![
                (
                    "PHP_FCGI_MAX_REQUESTS".to_string(),
                    PHP_FCGI_MAX_REQUESTS.to_string(),
                ),
                (
                    "PHP_HELP_MAX_REQUESTS".to_string(),
                    PHP_HELP_MAX_REQUESTS.to_string(),
                ),
            ],
            stdout: Some(stdout),
            stderr: Some(stderr),
            force_quote_first: true,
        },
        stop: StopStrategy::Kill,
        stop_timeout: Duration::from_secs(5),
        post_start: PostStart::None,
        required_ports: vec![RequiredPort {
            component: format!("php:{version}"),
            port,
        }],
    })
}

/// 确保指定版本的池在运行（幂等）。
pub fn ensure(state: &AppState, version: &str, app: &AppHandle) -> Result<(), AppError> {
    let id = ProcId::PhpFcg(version.to_string());
    if state.is_running(&id) {
        return Ok(());
    }
    crate::supervisor::start(state, &id, app)?;
    Ok(())
}

/// 被启用 PHP 站点引用的版本集合。
pub fn referenced_versions(state: &AppState) -> BTreeSet<String> {
    state
        .sites
        .read()
        .list()
        .iter()
        .filter(|s| s.enabled && s.kind == crate::sites::SiteKind::Php)
        .filter_map(|s| s.php_version.clone())
        .collect()
}

/// 停止不再被任何启用站点引用的 PHP 池。
pub fn stop_unused(state: &AppState) {
    let referenced = referenced_versions(state);
    let running: Vec<String> = state
        .procs
        .lock()
        .keys()
        .filter_map(|id| match id {
            ProcId::PhpFcg(v) if !referenced.contains(v) => Some(v.clone()),
            _ => None,
        })
        .collect();
    for v in running {
        let _ = crate::supervisor::stop(
            state,
            &ProcId::PhpFcg(v),
            Some(Duration::from_secs(5)),
            None,
        );
    }
}

/// 把「站点引用的版本」分成可启动（已安装）与未安装两组：未安装的版本无法启动池，启动引擎时忽略。
pub fn partition_referenced(
    referenced: BTreeSet<String>,
    installed: &BTreeSet<String>,
) -> (BTreeSet<String>, Vec<String>) {
    let mut runnable = BTreeSet::new();
    let mut missing = Vec::new();
    for v in referenced {
        if installed.contains(&v) {
            runnable.insert(v);
        } else {
            missing.push(v);
        }
    }
    (runnable, missing)
}

/// 被启用 PHP 站点引用、且对应运行时已安装的版本集合。
pub fn referenced_installed_versions(state: &AppState) -> BTreeSet<String> {
    let installed: BTreeSet<String> = state.installed_php_versions().into_iter().collect();
    partition_referenced(referenced_versions(state), &installed).0
}

/// 确保所有被启用站点引用、且已安装的 PHP 池都在运行；未安装版本给出提示但不阻塞引擎启动
/// （否则未安装 PHP 时连 Nginx / Apache 都无法启动/切换）。
pub fn ensure_referenced(state: &AppState, app: &AppHandle) -> Result<(), AppError> {
    let installed: BTreeSet<String> = state.installed_php_versions().into_iter().collect();
    let (runnable, missing) = partition_referenced(referenced_versions(state), &installed);
    if !missing.is_empty() {
        let _ = app.emit(
            "app://notice",
            crate::models::Notice {
                level: "warn".to_string(),
                title: "部分站点引用的 PHP 未安装".to_string(),
                message: format!(
                    "PHP {} 未安装，对应站点暂时无法解析 PHP；其余服务不受影响。请在「运行时」安装或在站点页切换 PHP 版本。",
                    missing.join("、")
                ),
                action: None,
            },
        );
    }
    for v in runnable {
        ensure(state, &v, app)?;
    }
    Ok(())
}

/// php-cgi-spawner 是否已就绪（可执行文件存在）。
pub fn spawner_installed(state: &AppState) -> bool {
    state.paths.spawner_exe().is_file()
}

fn spawner_install_key(state: &AppState) -> String {
    let vk = state
        .manifest
        .read()
        .resolve("php-cgi-spawner", None)
        .map(|r| r.variant_key)
        .unwrap_or_default();
    crate::downloader::manifest::install_key("php-cgi-spawner", &vk)
}

/// 确保 php-cgi-spawner 已安装（async 版本，供安装流程 await 调用）：
/// 缺失时自动下载安装并发出进度/完成/错误事件；已安装直接返回 Ok。
pub async fn ensure_spawner_async(app: &AppHandle) -> Result<(), AppError> {
    let key: Option<String> = {
        let state = app.state::<AppState>();
        if spawner_installed(&state) {
            None
        } else {
            let k = spawner_install_key(&state);
            if state.installing.lock().insert(k.clone()) {
                Some(k)
            } else {
                return Err(AppError::runtime("php-cgi-spawner 正在安装中，请稍候"));
            }
        }
    };
    let Some(key) = key else {
        return Ok(());
    };
    let res = crate::downloader::install(app, "php-cgi-spawner", None).await;
    {
        let state = app.state::<AppState>();
        state.installing.lock().remove(&key);
    }
    match res {
        Ok(rep) => {
            let _ = app.emit("runtime://installed", &rep);
            Ok(())
        }
        Err(e) => {
            let _ = app.emit(
                "runtime://error",
                crate::downloader::error_payload(&e, "php-cgi-spawner"),
            );
            Err(AppError::runtime(format!(
                "自动安装 php-cgi-spawner 失败：{}（请检查网络后重试，或在「运行时」手动安装）",
                e.message()
            )))
        }
    }
}

/// 确保 php-cgi-spawner 已安装（同步版本，供启动 PHP FastCGI 池前调用；调用方须在阻塞线程内）。
/// php-cgi-spawner 为默认组件：安装 PHP 时一并安装，启动 PHP 池时如缺失则在此自动补齐。
pub fn ensure_spawner(app: &AppHandle) -> Result<(), AppError> {
    {
        let state = app.state::<AppState>();
        if spawner_installed(&state) {
            return Ok(());
        }
    }
    tauri::async_runtime::block_on(ensure_spawner_async(app))
}

#[allow(dead_code)]
pub fn display_php(exe: &std::path::Path, args: &[OsString]) -> String {
    display_cmd(exe, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证在 spawn_blocking 线程内调用 tauri::async_runtime::block_on 不会 panic
    /// （启动 PHP 池时若需自动安装 php-cgi-spawner，会走这条路径）。
    #[test]
    fn block_on_inside_spawn_blocking_works() {
        let v = tauri::async_runtime::block_on(tauri::async_runtime::spawn_blocking(|| {
            tauri::async_runtime::block_on(async { 42u32 })
        }))
        .unwrap();
        assert_eq!(v, 42);
    }

    #[test]
    fn partition_referenced_separates_missing_versions() {
        let referenced: BTreeSet<String> = ["8.1", "8.3", "8.5"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let installed: BTreeSet<String> = ["8.1", "8.2"].iter().map(|s| s.to_string()).collect();
        let (runnable, missing) = partition_referenced(referenced, &installed);
        assert_eq!(
            runnable.into_iter().collect::<Vec<_>>(),
            vec!["8.1".to_string()]
        );
        assert_eq!(missing, vec!["8.3".to_string(), "8.5".to_string()]);
    }
}
