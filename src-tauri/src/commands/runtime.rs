//! runtime_* 命令：列表、安装（异步 + 事件）、卸载、本地导入。

use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::downloader::manifest::install_key;
use crate::engine::EngineKind;
use crate::error::AppError;
use crate::models::{InstallReport, InstallTicket, RuntimeStatus};
use crate::state::AppState;
use crate::supervisor::ProcId;

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_list(app: AppHandle) -> Result<Vec<RuntimeStatus>, AppError> {
    let state = app.state::<AppState>();
    let manifest = state.manifest.read().clone();
    let installed = state.installed.read().clone();
    let installing = state.installing.lock().clone();
    let sources = state.settings.read().download_sources.clone();
    Ok(manifest.status_list(&installed, &installing, &sources))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_install(
    app: AppHandle,
    id: String,
    version: Option<String>,
) -> Result<InstallTicket, AppError> {
    let state = app.state::<AppState>();
    // 预先校验条目可解析，避免异步任务里才发现参数错误
    let resolved = {
        let m = state.manifest.read();
        m.resolve(&id, version.as_deref())?
    };
    if id == "mysql" {
        let other = state
            .installed
            .read()
            .get("mysql")
            .and_then(|m| m.keys().find(|k| **k != resolved.variant_key).cloned());
        if let Some(other) = other {
            return Err(AppError::runtime(format!(
                "已安装 MySQL {other}，请先卸载后再安装 MySQL {}",
                resolved.variant_key
            )));
        }
    }
    if id == "phpmyadmin" {
        let installed = state.installed_php_versions();
        let default_php = state.settings.read().default_php.clone();
        if crate::services::phpmyadmin::pick_php_version(&installed, &default_php).is_none() {
            return Err(AppError::runtime(
                "phpMyAdmin 需要 PHP 7.2 或更高版本，请先在「运行时」安装一个 PHP 版本",
            ));
        }
    }
    let key = install_key(&id, &resolved.variant_key);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut inst = state.installing.lock();
        if !inst.insert(key.clone()) {
            return Err(AppError::runtime("该运行时正在安装中，请稍候"));
        }
    }
    // 全局独占闸门：在 spawn 前获取并 move 进后台任务，整个安装期间（含 PHP 安装完成后自动补装
    // php-cgi-spawner 与写 shim）持续持有；任务结束（成功/失败/取消/panic 展开）时守卫随任务
    // future 一起 Drop 释放。获取失败则回滚已登记的 installing 标记。
    let op_guard = match crate::ops::try_acquire(crate::ops::OpKind::Runtime) {
        Ok(g) => g,
        Err(e) => {
            state.installing.lock().remove(&key);
            return Err(e);
        }
    };
    state
        .install_cancels
        .lock()
        .insert(key.clone(), cancel.clone());
    let ticket = uuid::Uuid::new_v4().to_string();
    let app2 = app.clone();
    let id2 = id.clone();
    let ver2 = version.clone();
    tauri::async_runtime::spawn(async move {
        // 守卫绑定在任务最外层局部变量：覆盖安装、自动补装与事件收尾全过程
        let _op = op_guard;
        let res = crate::downloader::install_with_cancel(&app2, &id2, ver2, cancel).await;
        {
            let st = app2.state::<AppState>();
            st.installing.lock().remove(&key);
            st.install_cancels.lock().remove(&key);
        }
        match res {
            Ok(rep) => {
                let _ = app2.emit("runtime://installed", &rep);
                // php-cgi-spawner 为默认组件：安装 PHP 后自动一并安装（已安装则跳过）
                if id2 == "php" {
                    if let Err(e) = crate::services::php_fcgi::ensure_spawner_async(&app2).await {
                        tracing::warn!("自动安装 php-cgi-spawner 失败：{e}");
                    }
                    let st = app2.state::<AppState>();
                    let _ = crate::cli::write_shims(&st);
                }
            }
            Err(e) => {
                let _ = app2.emit(
                    "runtime://error",
                    crate::downloader::error_payload(&e, &id2),
                );
            }
        }
    });
    Ok(InstallTicket { ticket })
}

/// 取消进行中的运行时安装（下载/校验/解压前检查点）：返回是否找到进行中的任务。
#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_cancel_install(
    app: AppHandle,
    id: String,
    version: Option<String>,
) -> Result<bool, AppError> {
    let state = app.state::<AppState>();
    let key = {
        let m = state.manifest.read();
        m.resolve(&id, version.as_deref())
            .ok()
            .map(|r| install_key(&id, &r.variant_key))
    };
    let Some(key) = key else {
        return Ok(false);
    };
    let flag = state.install_cancels.lock().get(&key).cloned();
    match flag {
        Some(f) => {
            f.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(true)
        }
        None => Ok(false),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_uninstall(
    app: AppHandle,
    id: String,
    version: Option<String>,
) -> Result<(), AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Runtime)?;
        let manifest = state.manifest.read().clone();
        let entry = manifest.resolve(&id, version.as_deref())?;
        let vk = entry.variant_key.clone();
        let paths = &state.paths;

        // 先确认关联进程已停止
        match id.as_str() {
            "nginx" | "apache" => {
                let kind = EngineKind::parse(&id).unwrap();
                if state.is_running(&ProcId::Engine) && state.settings.read().engine == kind {
                    return Err(AppError::runtime(format!(
                        "请先停止 {} 引擎再卸载",
                        kind.label()
                    )));
                }
                if crate::services::system_service::is_installed(kind) {
                    return Err(AppError::runtime(format!(
                        "{} 系统服务已安装，请先在设置中卸载系统服务",
                        kind.label()
                    )));
                }
            }
            "php" => {
                if state.is_running(&ProcId::PhpFcg(vk.clone())) {
                    return Err(AppError::runtime(format!("请先停止 PHP {vk} FastCGI 服务")));
                }
            }
            "mysql" => {
                if state.is_running(&ProcId::Mysql) {
                    return Err(AppError::runtime("请先停止 MySQL 服务"));
                }
            }
            "mariadb" => {
                if state.is_running(&ProcId::MariaDb) {
                    return Err(AppError::runtime("请先停止 MariaDB 服务"));
                }
            }
            "redis" => {
                if state.is_running(&ProcId::Redis) {
                    return Err(AppError::runtime("请先停止 Redis 服务"));
                }
            }
            "php-cgi-spawner" => {
                if state
                    .procs
                    .lock()
                    .keys()
                    .any(|k| matches!(k, ProcId::PhpFcg(_)))
                {
                    return Err(AppError::runtime("请先停止所有 PHP FastCGI 池"));
                }
            }
            "nssm" => {
                let services = crate::services::system_service::status_all();
                if services.iter().any(|s| s.installed) {
                    return Err(AppError::runtime("系统服务已安装，请先卸载服务"));
                }
            }
            _ => {}
        }

        let target = crate::downloader::manifest::resolve_target(paths, &entry.target);
        let target = match &entry.rename {
            Some(rn) => target.with_file_name(rn),
            None => target,
        };
        if target.is_dir() {
            std::fs::remove_dir_all(&target).map_err(|e| AppError::io(&target, e))?;
        } else if target.is_file() {
            std::fs::remove_file(&target).map_err(|e| AppError::io(&target, e))?;
        }

        {
            let mut inst = state.installed.write();
            if let Some(m) = inst.get_mut(&id) {
                m.remove(&vk);
                if m.is_empty() {
                    inst.remove(&id);
                }
            }
            crate::state::save_installed(paths, &inst)?;
        }
        if id == "phpmyadmin" {
            crate::services::phpmyadmin::remove_site(state)?;
            crate::commands::reload_engine_if_running(app, state)?;
        }
        if id == "mysql" {
            // 卸载后重新安装其它版本时需要重新设置 root 密码
            let _ = std::fs::remove_file(paths.state.join("mysql-root-password-set.flag"));
        }
        if id == "php" {
            let cleared = {
                let mut s = state.settings.write();
                if !s.cli_php_version.is_empty() && !state.is_php_installed(&s.cli_php_version) {
                    s.cli_php_version.clear();
                    true
                } else {
                    false
                }
            };
            if cleared {
                let next = state.settings.read().clone();
                let _ = crate::state::atomic_write_json(&state.paths.settings_path(), &next);
            }
            let _ = crate::cli::write_shims(state);
            let _ = crate::cli::self_heal_path(state);
        }
        Ok(())
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_import_local(
    app: AppHandle,
    id: String,
    archive_path: String,
    version: Option<String>,
) -> Result<InstallReport, AppError> {
    blocking(&app, move |app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Runtime)?;
        let variant_key = {
            let m = state.manifest.read();
            let r = m.resolve(&id, version.as_deref())?;
            if id == "mysql" {
                let other = state
                    .installed
                    .read()
                    .get("mysql")
                    .and_then(|m| m.keys().find(|k| **k != r.variant_key).cloned());
                if let Some(other) = other {
                    return Err(AppError::runtime(format!(
                        "已安装 MySQL {other}，请先卸载后再导入 MySQL {}",
                        r.variant_key
                    )));
                }
            }
            r.variant_key
        };
        let key = install_key(&id, &variant_key);
        {
            let mut inst = state.installing.lock();
            if !inst.insert(key.clone()) {
                return Err(AppError::runtime("该运行时正在安装中，请稍候"));
            }
        }
        let res = crate::downloader::import_local(app, &id, &archive_path, version);
        state.installing.lock().remove(&key);
        let rep = res?;
        let _ = app.emit("runtime://installed", &rep);
        // 本地导入 PHP 后同样确保默认组件 php-cgi-spawner 已安装
        if id == "php" {
            if let Err(e) = crate::services::php_fcgi::ensure_spawner(app) {
                tracing::warn!("自动安装 php-cgi-spawner 失败：{e}");
            }
        }
        Ok(rep)
    })
    .await
}

// ---------------------------------------------------------------------------
// 运行时配置（「运行时 → 配置」）：列出已安装组件的配置文件，支持查看/编辑/恢复默认
// ---------------------------------------------------------------------------

use crate::models::{RuntimeConfigContent, RuntimeConfigFile, RuntimeConfigGroup};
use std::path::PathBuf;

fn runtime_label(id: &str) -> &'static str {
    match id {
        "php" => "PHP",
        "nginx" => "Nginx",
        "apache" => "Apache",
        "mysql" => "MySQL",
        "mariadb" => "MariaDB",
        "redis" => "Redis",
        "composer" => "Composer",
        "phpmyadmin" => "phpMyAdmin",
        _ => "运行时",
    }
}

fn category_of(id: &str) -> &'static str {
    match id {
        "php" => "php",
        "nginx" | "apache" => "web",
        "mysql" | "mariadb" => "db",
        "redis" => "redis",
        "composer" | "phpmyadmin" => "tools",
        _ => "system",
    }
}

fn category_order(c: &str) -> usize {
    match c {
        "php" => 0,
        "web" => 1,
        "db" => 2,
        "redis" => 3,
        "tools" => 4,
        _ => 5,
    }
}

fn runtime_order(id: &str) -> usize {
    [
        "php",
        "nginx",
        "apache",
        "mysql",
        "mariadb",
        "redis",
        "composer",
        "phpmyadmin",
    ]
    .iter()
    .position(|x| *x == id)
    .unwrap_or(99)
}

/// 已安装运行时的可配置关键文件（只暴露这些路径，不接受前端任意路径）。
fn config_files_for(
    state: &AppState,
    id: &str,
    version: &str,
) -> Vec<(&'static str, &'static str, PathBuf)> {
    let paths = &state.paths;
    match id {
        "php" => vec![("php_ini", "php.ini", paths.php_ini(version))],
        "nginx" => vec![(
            "nginx_conf",
            "nginx.conf",
            paths.nginx_config_dir().join("nginx.conf"),
        )],
        "apache" => vec![("httpd_conf", "httpd.conf", paths.apache_conf())],
        "mysql" => vec![("mysql_ini", "my.ini", paths.mysql_ini())],
        "mariadb" => vec![("mariadb_ini", "my.ini", paths.mariadb_ini())],
        "redis" => vec![("redis_conf", "redis.conf", paths.redis_conf())],
        "phpmyadmin" => vec![(
            "phpmyadmin_config",
            "config.inc.php",
            paths.phpmyadmin_config(),
        )],
        _ => Vec::new(),
    }
}

fn resolve_config_file(
    state: &AppState,
    id: &str,
    version: &str,
    file: &str,
) -> Result<PathBuf, AppError> {
    let installed = state
        .installed
        .read()
        .get(id)
        .map(|m| m.contains_key(version))
        .unwrap_or(false);
    if !installed {
        return Err(AppError::runtime("该运行时尚未安装"));
    }
    let found = config_files_for(state, id, version)
        .into_iter()
        .find(|(fid, _, _)| *fid == file)
        .map(|(_, _, p)| p);
    found.ok_or_else(|| AppError::runtime("配置文件不存在"))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_config_catalog(app: AppHandle) -> Result<Vec<RuntimeConfigGroup>, AppError> {
    blocking(&app, move |_app, state| {
        let installed = state.installed.read().clone();
        let manifest = state.manifest.read().clone();
        let mut out: Vec<RuntimeConfigGroup> = Vec::new();
        for (id, versions) in &installed {
            if id == "php-cgi-spawner" {
                continue;
            }
            for (vk, rec) in versions {
                let specs = config_files_for(state, id, vk);
                if specs.is_empty() {
                    continue;
                }
                let display_version = manifest
                    .resolve(id, Some(vk))
                    .map(|r| r.version)
                    .unwrap_or_else(|_| rec.version.clone());
                let mut files = Vec::new();
                for (fid, title, path) in specs {
                    let meta = std::fs::metadata(&path).ok();
                    files.push(RuntimeConfigFile {
                        id: fid.to_string(),
                        title: title.to_string(),
                        path: path.to_string_lossy().to_string(),
                        exists: meta.is_some(),
                        customized: state.is_config_customized(&path),
                        size: meta.map(|m| m.len()).unwrap_or(0),
                    });
                }
                out.push(RuntimeConfigGroup {
                    runtime_id: id.clone(),
                    runtime_label: runtime_label(id).to_string(),
                    version: vk.clone(),
                    display_version,
                    category: category_of(id).to_string(),
                    files,
                });
            }
        }
        out.sort_by(|a, b| {
            category_order(&a.category)
                .cmp(&category_order(&b.category))
                .then_with(|| runtime_order(&a.runtime_id).cmp(&runtime_order(&b.runtime_id)))
                .then_with(|| a.version.cmp(&b.version))
        });
        Ok(out)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_config_read(
    app: AppHandle,
    id: String,
    version: String,
    file: String,
) -> Result<RuntimeConfigContent, AppError> {
    blocking(&app, move |_app, state| {
        let path = resolve_config_file(state, &id, &version, &file)?;
        if !path.is_file() {
            return Err(AppError::runtime("配置文件尚未生成，请先启动一次对应服务"));
        }
        let content = std::fs::read_to_string(&path).map_err(|e| AppError::io(&path, e))?;
        Ok(RuntimeConfigContent {
            path: path.to_string_lossy().to_string(),
            content,
            customized: state.is_config_customized(&path),
        })
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_config_save(
    app: AppHandle,
    id: String,
    version: String,
    file: String,
    content: String,
) -> Result<RuntimeConfigContent, AppError> {
    blocking(&app, move |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
        let path = resolve_config_file(state, &id, &version, &file)?;
        if content.len() > 4 * 1024 * 1024 {
            return Err(AppError::runtime("配置文件内容过大（上限 4 MB）"));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
        }
        std::fs::write(&path, content.as_bytes()).map_err(|e| AppError::io(&path, e))?;
        state.set_config_customized(&path, true)?;
        Ok(RuntimeConfigContent {
            path: path.to_string_lossy().to_string(),
            content,
            customized: true,
        })
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn runtime_config_reset(
    app: AppHandle,
    id: String,
    version: String,
    file: String,
) -> Result<RuntimeConfigContent, AppError> {
    blocking(&app, move |_app, state| {
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Config)?;
        let path = resolve_config_file(state, &id, &version, &file)?;
        state.set_config_customized(&path, false)?;
        match id.as_str() {
            "php" => crate::services::php_fcgi::write_ini_files(state, &version)?,
            "nginx" => crate::services::nginx::render_all(state)?,
            "apache" => crate::services::apache::render_all(state)?,
            "mysql" => {
                crate::services::mysql::write_ini_only(state, crate::services::DbEngine::Mysql)?
            }
            "mariadb" => {
                crate::services::mysql::write_ini_only(state, crate::services::DbEngine::MariaDb)?
            }
            "redis" => crate::services::redis::prepare(state)?,
            "phpmyadmin" => crate::services::phpmyadmin::write_config_if_installed(state)?,
            _ => return Err(AppError::runtime("该组件不支持配置恢复")),
        }
        if !path.is_file() {
            return Err(AppError::runtime("配置文件生成失败"));
        }
        let content = std::fs::read_to_string(&path).map_err(|e| AppError::io(&path, e))?;
        Ok(RuntimeConfigContent {
            path: path.to_string_lossy().to_string(),
            content,
            customized: state.is_config_customized(&path),
        })
    })
    .await
}
