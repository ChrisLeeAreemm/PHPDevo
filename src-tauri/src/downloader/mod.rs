//! 安装编排：解析 manifest → 下载（缓存 + 校验）→ 解压 → 校验产物 → 登记 installed.json。

pub mod extract;
pub mod fetch;
pub mod manifest;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::error::AppError;
use crate::models::{DownloadProgress, InstallReport};
use crate::state::{AppState, InstalledRecord};
use manifest::{install_key, resolve_target, ResolvedEntry};

fn join_err(e: tauri::Error) -> AppError {
    AppError::runtime(format!("后台任务失败：{e}"))
}

pub fn emit_progress(app: &AppHandle, id: &str, received: u64, total: Option<u64>, phase: &str) {
    let _ = app.emit(
        "download://progress",
        DownloadProgress {
            id: id.to_string(),
            received,
            total,
            phase: phase.to_string(),
        },
    );
}

/// 安装入口。不可取消版本（供自动组件安装使用）。
pub async fn install(
    app: &AppHandle,
    id: &str,
    version: Option<String>,
) -> Result<InstallReport, AppError> {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    install_with_cancel(app, id, version, cancel).await
}

/// 安装入口（可取消）：`cancel` 置 true 时在下载/校验/解压前尽快中止。
pub async fn install_with_cancel(
    app: &AppHandle,
    id: &str,
    version: Option<String>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<InstallReport, AppError> {
    use std::sync::atomic::Ordering;
    let state = app.state::<AppState>();
    let manifest = state.manifest.read().clone();
    let mut primary = manifest.resolve(id, version.as_deref())?;
    // 用户为「运行时:版本」指定了自定义下载源时，优先且仅使用该地址（仍校验官方 SHA-256）
    let source_key = install_key(&primary.id, &primary.variant_key);
    if let Some(custom) = state
        .settings
        .read()
        .download_sources
        .get(&source_key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        primary.urls = vec![custom];
    }
    let client = fetch::build_client()?;

    // 主条目 + 可选回退变体（nssm 的官方源→Chocolatey 包）
    let mut candidates: Vec<ResolvedEntry> = vec![primary.clone()];
    if let Some(fb) = &primary.fallback {
        candidates.push((**fb).clone());
    }

    let mut last_err: Option<AppError> = None;
    for (idx, entry) in candidates.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::Cancelled);
        }
        match install_once(app, &state, &client, entry, &cancel).await {
            Ok(rep) => return Ok(rep),
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(e) => {
                last_err = Some(e);
                if idx + 1 < candidates.len() {
                    continue;
                }
                break;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::runtime("安装失败")))
}

async fn install_once(
    app: &AppHandle,
    state: &AppState,
    client: &reqwest::Client,
    entry: &ResolvedEntry,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<InstallReport, AppError> {
    use std::sync::atomic::Ordering;
    let paths = &state.paths;
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::Cancelled);
    }

    // 1) 解析期望 SHA-256（manifest 留空时从 sha256_url 获取）
    let expected = match &entry.sha256 {
        Some(s) => s.clone(),
        None => {
            emit_progress(app, &entry.id, 0, None, "verify");
            let url = entry
                .sha256_url
                .clone()
                .ok_or_else(|| AppError::Manifest(format!("{}: 缺少 sha256", entry.id)))?;
            let text = fetch::fetch_text(client, &url).await?;
            let parsed = text
                .split_whitespace()
                .find(|t| t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()))
                .ok_or_else(|| AppError::Manifest(format!("无法从 {url} 解析 SHA-256")))?;
            parsed.to_lowercase()
        }
    };

    // 2) 下载（带缓存）
    let cache_dir = paths.cache.join("downloads");
    std::fs::create_dir_all(&cache_dir).map_err(|e| AppError::io(&cache_dir, e))?;
    let file_name = entry
        .file
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            entry
                .urls
                .first()
                .and_then(|u| u.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .unwrap_or("download.bin")
                .to_string()
        });
    let cache_path = cache_dir.join(&file_name);
    let mut cached_ok = false;
    if cache_path.is_file() {
        let cp = cache_path.clone();
        let hash_res = tauri::async_runtime::spawn_blocking(move || extract::sha256_file(&cp))
            .await
            .map_err(join_err)?;
        if let Ok(h) = hash_res {
            if h.eq_ignore_ascii_case(&expected) {
                cached_ok = true;
            } else {
                let _ = std::fs::remove_file(&cache_path);
            }
        }
    }
    if !cached_ok {
        let tmp = cache_dir.join(format!("{file_name}.part"));
        let _ = std::fs::remove_file(&tmp);
        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let app_cb = app.clone();
        let id_cb = entry.id.clone();
        let res = fetch::download_verified(
            client,
            &entry.urls,
            &expected,
            &tmp,
            cancel,
            &mut |received, total| {
                if last_emit.elapsed() >= Duration::from_millis(200) {
                    let _ = app_cb.emit(
                        "download://progress",
                        DownloadProgress {
                            id: id_cb.clone(),
                            received,
                            total,
                            phase: "download".to_string(),
                        },
                    );
                    last_emit = Instant::now();
                }
            },
        )
        .await;
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        let _ = std::fs::remove_file(&cache_path);
        std::fs::rename(&tmp, &cache_path).map_err(|e| AppError::io(&tmp, e))?;
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::Cancelled);
    }
    // 3) 解压 / 落盘
    emit_progress(app, &entry.id, 0, None, "extract");
    let mut dest = resolve_target(paths, &entry.target);
    if let Some(rn) = &entry.rename {
        dest = dest.with_file_name(rn);
    }
    match entry.kind.as_str() {
        "zip" => {
            let (a, d, s) = (cache_path.clone(), dest.clone(), entry.strip_dirs);
            let inner = entry.inner_zip.clone();
            tauri::async_runtime::spawn_blocking(move || match inner {
                Some(rel) => extract::extract_nested_zip(&a, &rel, &d, s),
                None => extract::extract_zip(&a, &d, s),
            })
            .await
            .map_err(join_err)??;
        }
        "file" => {
            let (a, d) = (cache_path.clone(), dest.clone());
            tauri::async_runtime::spawn_blocking(move || extract::copy_file(&a, &d))
                .await
                .map_err(join_err)??;
        }
        other => return Err(AppError::Manifest(format!("未知的产物类型：{other}"))),
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::Cancelled);
    }
    if let Some(sub) = &entry.sub_path {
        let p = dest.join(sub);
        if !p.is_file() {
            return Err(AppError::runtime(format!(
                "安装产物缺少 {sub}：{}",
                p.display()
            )));
        }
    }

    // 4) 安装后处理
    if entry.id == "php" {
        let app2 = app.clone();
        let v = entry.variant_key.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let st = app2.state::<AppState>();
            crate::services::php_fcgi::write_ini_files(&st, &v)
        })
        .await
        .map_err(join_err)??;
    }
    if entry.id == "phpmyadmin" {
        crate::services::phpmyadmin::post_extract(state)?;
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::Cancelled);
    }
    // 5) 登记 installed.json
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let rec = InstalledRecord {
        version: entry.version.clone(),
        sha256: expected.clone(),
        installed_at: now,
        path: dest.to_string_lossy().to_string(),
    };
    {
        let mut inst = state.installed.write();
        inst.entry(entry.id.clone())
            .or_default()
            .insert(entry.variant_key.clone(), rec);
        crate::state::save_installed(paths, &inst)?;
    }
    if entry.id == "phpmyadmin" {
        crate::commands::reload_engine_if_running(app, state)?;
        crate::commands::hosts::maybe_auto_sync(app, state);
    }

    Ok(InstallReport {
        id: entry.id.clone(),
        version: entry.variant_key.clone(),
        path: dest.to_string_lossy().to_string(),
        sha256: expected,
    })
}

/// 从本地 zip / 文件导入（下载源失效时的回退，3.8）。
pub fn import_local(
    app: &AppHandle,
    id: &str,
    archive_path: &str,
    version: Option<String>,
) -> Result<InstallReport, AppError> {
    let state = app.state::<AppState>();
    let manifest = state.manifest.read().clone();
    let archive = PathBuf::from(archive_path);
    if !archive.is_file() {
        return Err(AppError::runtime(format!(
            "本地文件不存在：{}",
            archive.display()
        )));
    }
    let mut version = version;
    if version.is_none() && id == "php" {
        // 从文件名推断版本：php-8.3.38-nts-Win32-vs16-x64.zip → 8.3
        let name = archive
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Some(caps) = regex::Regex::new(r"php-(\d+\.\d+)\.\d+")
            .unwrap()
            .captures(&name)
        {
            version = Some(caps[1].to_string());
        }
    }
    let entry = manifest.resolve(id, version.as_deref())?;

    let sha = extract::sha256_file(&archive)?;
    let mut dest = resolve_target(&state.paths, &entry.target);
    if let Some(rn) = &entry.rename {
        dest = dest.with_file_name(rn);
    }
    match entry.kind.as_str() {
        "zip" => match &entry.inner_zip {
            Some(rel) => {
                extract::extract_nested_zip(&archive, rel, &dest, entry.strip_dirs)?;
            }
            None => {
                extract::extract_zip(&archive, &dest, entry.strip_dirs)?;
            }
        },
        "file" => {
            extract::copy_file(&archive, &dest)?;
        }
        other => return Err(AppError::Manifest(format!("未知的产物类型：{other}"))),
    }
    if let Some(sub) = &entry.sub_path {
        let p = dest.join(sub);
        if !p.is_file() {
            return Err(AppError::runtime(format!(
                "导入产物缺少 {sub}：{}",
                p.display()
            )));
        }
    }
    if id == "php" {
        crate::services::php_fcgi::write_ini_files(&state, &entry.variant_key)?;
    }

    if id == "phpmyadmin" {
        crate::services::phpmyadmin::post_extract(&state)?;
    }
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    {
        let mut inst = state.installed.write();
        inst.entry(id.to_string()).or_default().insert(
            entry.variant_key.clone(),
            InstalledRecord {
                version: entry.version.clone(),
                sha256: sha.clone(),
                installed_at: now,
                path: dest.to_string_lossy().to_string(),
            },
        );
        crate::state::save_installed(&state.paths, &inst)?;
    }
    if id == "phpmyadmin" {
        crate::commands::reload_engine_if_running(app, &state)?;
        crate::commands::hosts::maybe_auto_sync(app, &state);
    }
    Ok(InstallReport {
        id: id.to_string(),
        version: entry.variant_key.clone(),
        path: dest.to_string_lossy().to_string(),
        sha256: sha,
    })
}

/// 记录安装中状态（供 runtime_list 展示）。
pub fn installing_key(id: &str, version: Option<&str>) -> String {
    install_key(id, version.unwrap_or(""))
}

/// 安装失败事件载荷。
pub fn error_payload(e: &AppError, id: &str) -> serde_json::Value {
    json!({
        "id": id,
        "code": e.code(),
        "message": e.message(),
        "detail": e.detail(),
    })
}
