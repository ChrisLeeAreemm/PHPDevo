//! PHP 扩展管理与常用扩展下载安装命令。

use std::collections::BTreeSet;
use std::path::Path;

use tauri::{AppHandle, Emitter, Manager};

use crate::commands::blocking;
use crate::config::render::{load_php_patch, php_supports_short_ext_names, resolve_ext_line};
use crate::constants::PHP_VERSIONS;
use crate::downloader::extract;
use crate::error::AppError;
use crate::models::{DownloadProgress, PhpExtension, PhpIniDiff};
use crate::php_ext;
use crate::state::AppState;

/// 推送扩展安装进度（复用 download://progress；id = `ext:<PHP 版本>:<扩展名>`）。
/// phase: resolve（匹配版本构建）| download（下载中，带 received/total）| extract（解压放置）| enable（写入配置生效）。
fn emit_ext_progress(app: &AppHandle, id: &str, received: u64, total: Option<u64>, phase: &str) {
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

fn valid_version(state: &AppState, version: &str) -> Result<(), AppError> {
    if !PHP_VERSIONS.iter().any(|(v, _)| *v == version) {
        return Err(AppError::runtime(format!("不支持的 PHP 版本：{version}")));
    }
    if !state.is_php_installed(version) {
        return Err(AppError::runtime(format!("PHP {version} 未安装")));
    }
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn php_extension_catalog(
    app: AppHandle,
    version: String,
) -> Result<Vec<PhpExtension>, AppError> {
    blocking(&app, move |_app, state| list_extensions(state, &version)).await
}

fn list_extensions(state: &AppState, version: &str) -> Result<Vec<PhpExtension>, AppError> {
    if !PHP_VERSIONS.iter().any(|(v, _)| *v == version) {
        return Err(AppError::runtime(format!("不支持的 PHP 版本：{version}")));
    }
    let patch = load_php_patch()?;
    let settings = state.settings.read().clone();
    let ext_dir = state.paths.php_dir(version).join("ext");
    let short = php_supports_short_ext_names(version);
    let catalog = php_ext::catalog();
    let toggles = settings
        .php_extensions
        .get(version)
        .cloned()
        .unwrap_or_default();

    let mut names: BTreeSet<String> = BTreeSet::new();
    for e in &patch.extensions {
        names.insert(e.clone());
    }
    for e in &patch.zend_extensions {
        names.insert(e.clone());
    }
    for e in catalog.extensions.keys() {
        names.insert(e.clone());
    }
    if let Ok(rd) = std::fs::read_dir(&ext_dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("php_") && lower.ends_with(".dll") {
                let stem = &lower[4..lower.len() - 4];
                let norm = php_ext::normalize_ext(stem);
                if !norm.is_empty() {
                    names.insert(norm.to_string());
                }
            }
        }
    }

    let mut out = Vec::new();
    for name in names {
        if let Some(entry) = catalog.extensions.get(&name) {
            let dll_ok = ext_dir.join(&entry.dll).is_file()
                || resolve_ext_line(&ext_dir, short, &name).is_some();
            let avail = entry.versions.get(version);
            let enabled = toggles.get(&name).copied().unwrap_or(false);
            out.push(PhpExtension {
                name: name.clone(),
                title: entry.title.clone(),
                description: entry.description.clone(),
                zend: entry.zend,
                recommended: true,
                bundled: false,
                installed: dll_ok,
                enabled: enabled && dll_ok,
                downloadable: avail.is_some() && !dll_ok,
                version: avail.map(|v| v.version.clone()),
                size: avail.map(|v| v.size),
            });
        } else {
            let bundled = patch.extensions.contains(&name) || patch.zend_extensions.contains(&name);
            let dll_ok = resolve_ext_line(&ext_dir, short, &name).is_some()
                || ext_dir.join(format!("php_{name}.dll")).is_file();
            let enabled = toggles.get(&name).copied().unwrap_or(bundled);
            let (title, desc) = php_ext::builtin_meta(&name);
            out.push(PhpExtension {
                name: name.clone(),
                title: title.to_string(),
                description: desc.to_string(),
                zend: patch.zend_extensions.contains(&name) || php_ext::is_zend(&name),
                recommended: false,
                bundled,
                installed: dll_ok || bundled,
                enabled: enabled && (dll_ok || bundled),
                downloadable: false,
                version: None,
                size: None,
            });
        }
    }
    // 常用扩展排前（未安装的下载项优先），其余按名称排序
    out.sort_by(|a, b| {
        b.recommended
            .cmp(&a.recommended)
            .then_with(|| b.downloadable.cmp(&a.downloadable))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

/// 启用/禁用扩展（修改设置 → 重渲染 php.ini → 池运行中则重启）。
pub(crate) fn toggle_extension_impl(
    app: &AppHandle,
    state: &AppState,
    version: &str,
    ext: &str,
    enable: bool,
) -> Result<PhpIniDiff, AppError> {
    let ext = ext.trim().to_lowercase();
    let ext_re = regex::Regex::new(r"^[a-z0-9_]{1,32}$").unwrap();
    if !ext_re.is_match(&ext) {
        return Err(AppError::runtime("扩展名不合法"));
    }
    valid_version(state, version)?;
    let paths = &state.paths;
    let patch = load_php_patch()?;
    let bundled = patch.extensions.iter().any(|e| e == &ext)
        || patch.zend_extensions.iter().any(|e| e == &ext);
    let ext_dir = paths.php_dir(version).join("ext");
    let short = php_supports_short_ext_names(version);
    let mut note: Option<String> = None;
    if enable && !bundled {
        let has_dll = resolve_ext_line(&ext_dir, short, &ext).is_some()
            || ext_dir.join(format!("php_{ext}.dll")).is_file();
        if !has_dll {
            if php_ext::catalog().extensions.contains_key(&ext) {
                return Err(AppError::runtime(format!(
                    "扩展 {ext} 尚未安装，请先下载安装"
                )));
            }
            return Err(AppError::runtime(format!(
                "PHP {version} 中未找到扩展 {ext}"
            )));
        }
        note = Some(format!("已启用扩展 {ext}"));
    }

    let old_ini = std::fs::read_to_string(paths.php_ini(version)).unwrap_or_default();
    {
        let next = {
            let mut s = state.settings.write();
            s.php_extensions
                .entry(version.to_string())
                .or_default()
                .insert(ext.clone(), enable);
            s.clone()
        };
        crate::state::atomic_write_json(&paths.settings_path(), &next)?;
    }
    crate::services::php_fcgi::write_ini_files(state, version)?;
    let new_ini = std::fs::read_to_string(paths.php_ini(version)).unwrap_or_default();
    let (added, removed) = diff_lines(&old_ini, &new_ini);

    let pool = crate::supervisor::ProcId::PhpFcg(version.to_string());
    if state.is_running(&pool) {
        crate::supervisor::stop(state, &pool, None, Some(app))?;
        let _ = crate::supervisor::start(state, &pool, app);
    }

    Ok(PhpIniDiff {
        version: version.to_string(),
        ext,
        enabled: enable,
        added,
        removed,
        path: paths.php_ini(version).to_string_lossy().to_string(),
        note,
    })
}

fn diff_lines(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
    use std::collections::HashMap;
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for l in old.lines() {
        *counts.entry(l).or_insert(0) += 1;
    }
    let mut added = Vec::new();
    for l in new.lines() {
        let c = counts.entry(l).or_insert(0);
        if *c > 0 {
            *c -= 1;
        } else {
            added.push(l.to_string());
        }
    }
    let mut counts2: HashMap<&str, i64> = HashMap::new();
    for l in new.lines() {
        *counts2.entry(l).or_insert(0) += 1;
    }
    let mut removed = Vec::new();
    for l in old.lines() {
        let c = counts2.entry(l).or_insert(0);
        if *c > 0 {
            *c -= 1;
        } else {
            removed.push(l.to_string());
        }
    }
    (added, removed)
}

fn copy_dir_merge(src: &Path, dst: &Path) -> Result<(), AppError> {
    std::fs::create_dir_all(dst).map_err(|e| AppError::io(dst, e))?;
    for ent in std::fs::read_dir(src)
        .map_err(|e| AppError::io(src, e))?
        .flatten()
    {
        let p = ent.path();
        let out = dst.join(ent.file_name());
        if p.is_dir() {
            copy_dir_merge(&p, &out)?;
        } else if p.is_file() {
            std::fs::copy(&p, &out).map_err(|e| AppError::io(&out, e))?;
        }
    }
    Ok(())
}

fn place_extension_files(
    staging: &Path,
    php_dir: &Path,
    ext_dir: &Path,
    dll_name: &str,
) -> Result<(), AppError> {
    let main = staging.join(dll_name);
    let main = if main.is_file() {
        main
    } else {
        // 容错：取压缩包内第一个 php_*.dll 并重命名为约定文件名
        let found = std::fs::read_dir(staging)
            .map_err(|e| AppError::io(staging, e))?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                let n = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                n.starts_with("php_") && n.ends_with(".dll")
            })
            .ok_or_else(|| AppError::runtime("扩展包中未找到可用的扩展文件"))?;
        found
    };
    std::fs::create_dir_all(ext_dir).map_err(|e| AppError::io(ext_dir, e))?;
    let dst = ext_dir.join(dll_name);
    std::fs::copy(&main, &dst).map_err(|e| AppError::io(&dst, e))?;

    // 随扩展分发的依赖 DLL 与 config 目录放到 PHP 根目录
    for ent in std::fs::read_dir(staging)
        .map_err(|e| AppError::io(staging, e))?
        .flatten()
    {
        let p = ent.path();
        let name = ent.file_name().to_string_lossy().to_string();
        if p.is_dir() && name.eq_ignore_ascii_case("config") {
            copy_dir_merge(&p, &php_dir.join("config"))?;
            copy_dir_merge(&p, &ext_dir.join("config"))?;
        } else if p.is_file() && name.to_ascii_lowercase().ends_with(".dll") && p != main {
            let out = php_dir.join(&name);
            std::fs::copy(&p, &out).map_err(|e| AppError::io(&out, e))?;
        }
    }
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn php_extension_install(
    app: AppHandle,
    version: String,
    ext: String,
) -> Result<PhpIniDiff, AppError> {
    let ext = ext.trim().to_lowercase();
    let entry = php_ext::catalog()
        .extensions
        .get(&ext)
        .cloned()
        .ok_or_else(|| AppError::runtime("该扩展不支持自动下载，请稍后重试"))?;
    {
        let st = app.state::<AppState>();
        valid_version(&st, &version)?;
    }
    let ver = entry
        .versions
        .get(&version)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("当前 PHP {version} 暂不支持该扩展")))?;

    // 全局独占闸门（PHP 扩展变更）：本命令主体是「异步下载/解压 → 阻塞启用」，在此获取后随 async
    // 流程持有，并在末尾 move 进 blocking 闭包由阻塞线程持有至启用完成；若 future 在进入 blocking
    // 前被丢弃，守卫随 future 释放（此时没有仍在运行的后台任务）。
    let op_guard = crate::ops::try_acquire(crate::ops::OpKind::PhpExt)?;

    let (paths, already) = {
        let st = app.state::<AppState>();
        let p = st.paths.clone();
        let ext_dir = p.php_dir(&version).join("ext");
        (p, ext_dir.join(&entry.dll).is_file())
    };

    if !already {
        let client = crate::downloader::fetch::build_client()?;
        let cache_dir = paths.cache.join("downloads");
        std::fs::create_dir_all(&cache_dir).map_err(|e| AppError::io(&cache_dir, e))?;
        let cache_path = cache_dir.join(&ver.file);
        let mut cached_ok = false;
        if cache_path.is_file() {
            if let Ok(h) = extract::sha256_file(&cache_path) {
                cached_ok = h.eq_ignore_ascii_case(&ver.sha256);
            }
            if !cached_ok {
                let _ = std::fs::remove_file(&cache_path);
            }
        }
        let progress_id = format!("ext:{version}:{ext}");
        if !cached_ok {
            let tmp = cache_dir.join(format!("{}.part", ver.file));
            let _ = std::fs::remove_file(&tmp);
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let app_cb = app.clone();
            let pid = progress_id.clone();
            crate::downloader::fetch::download_verified(
                &client,
                std::slice::from_ref(&ver.url),
                &ver.sha256,
                &tmp,
                &cancel,
                &mut |received, total| {
                    let _ = app_cb.emit(
                        "download://progress",
                        DownloadProgress {
                            id: pid.clone(),
                            received,
                            total,
                            phase: "download".to_string(),
                        },
                    );
                },
            )
            .await?;
            let _ = std::fs::remove_file(&cache_path);
            std::fs::rename(&tmp, &cache_path).map_err(|e| AppError::io(&tmp, e))?;
        }
        let _ = app.emit(
            "download://progress",
            DownloadProgress {
                id: progress_id,
                received: 0,
                total: None,
                phase: "extract".to_string(),
            },
        );
        let app2 = app.clone();
        let version2 = version.clone();
        let cache2 = cache_path.clone();
        let dll_name = entry.dll.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<(), AppError> {
            let st = app2.state::<AppState>();
            let paths = &st.paths;
            let staging = paths.cache.join("downloads").join(format!(
                "ext-{version2}-{}",
                dll_name.trim_end_matches(".dll")
            ));
            let _ = std::fs::remove_dir_all(&staging);
            extract::extract_zip(&cache2, &staging, 0)?;
            let php_dir = paths.php_dir(&version2);
            let ext_dir = php_dir.join("ext");
            let res = place_extension_files(&staging, &php_dir, &ext_dir, &dll_name);
            let _ = std::fs::remove_dir_all(&staging);
            res
        })
        .await
        .map_err(|e| AppError::runtime(format!("扩展解压失败：{e}")))??;
    }

    emit_ext_progress(&app, &format!("ext:{version}:{ext}"), 0, None, "enable");
    let app2 = app.clone();
    blocking(&app2, move |app, state| {
        let _op = op_guard;
        toggle_extension_impl(app, state, &version, &ext, true)
    })
    .await
}

// ---------------------------------------------------------------- PECL 安装（windows.php.net 官方构建）

/// 从 PECL（windows.php.net Windows 构建）下载扩展 DLL 并启用。
/// 例如 `ext = "xlswriter"`；`package_version` 为空时从最新版本向下匹配当前 PHP（NTS x64）构建。
#[tauri::command(rename_all = "snake_case")]
pub async fn php_extension_pecl_install(
    app: AppHandle,
    version: String,
    ext: String,
    package_version: Option<String>,
) -> Result<PhpIniDiff, AppError> {
    let ext = ext.trim().to_lowercase();
    if !regex::Regex::new(r"^[a-z0-9_]{1,32}$")
        .unwrap()
        .is_match(&ext)
    {
        return Err(AppError::runtime(
            "扩展名不合法（仅允许小写字母、数字、下划线，例如 xlswriter）",
        ));
    }
    {
        let st = app.state::<AppState>();
        valid_version(&st, &version)?;
    }
    // 全局独占闸门（PHP 扩展变更）：覆盖 PECL 版本查询、下载、解压放置与末尾启用全过程；
    // 最终 move 进 blocking 闭包由阻塞线程持有至启用完成。
    let op_guard = crate::ops::try_acquire(crate::ops::OpKind::PhpExt)?;
    let progress_id = format!("ext:{version}:{ext}");
    emit_ext_progress(&app, &progress_id, 0, None, "resolve");
    let client = crate::downloader::fetch::build_client()?;
    let wanted = package_version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut versions: Vec<String> = if let Some(w) = wanted {
        vec![w]
    } else {
        let html =
            crate::downloader::fetch::fetch_text(&client, &crate::pecl::release_url(&ext))
                .await
                .map_err(|e| {
                    AppError::runtime(format!(
                        "无法读取 PECL 扩展 {ext} 的发布列表：{}（请确认扩展名正确且在 PECL 上提供 Windows 构建）",
                        e.message()
                    ))
                })?;
        let mut v = crate::pecl::parse_version_dirs(&html);
        if v.is_empty() {
            return Err(AppError::runtime(format!(
                "PECL（windows.php.net）未找到扩展 {ext} 的 Windows 构建，请确认扩展名或该扩展是否提供 Windows DLL"
            )));
        }
        v.truncate(8);
        v
    };

    let mut chosen: Option<(String, String)> = None;
    let mut tried: Vec<String> = Vec::new();
    for ver in versions.drain(..) {
        let vurl = crate::pecl::version_url(&ext, &ver);
        match crate::downloader::fetch::fetch_text(&client, &vurl).await {
            Ok(html) => {
                if let Some(file) = crate::pecl::pick_zip(&html, &ext, &version) {
                    chosen = Some((ver, file));
                    break;
                }
                tried.push(ver);
            }
            Err(e) => tried.push(format!("{ver}（{}）", e.message())),
        }
    }
    let Some((pkg_ver, file)) = chosen else {
        return Err(AppError::runtime(format!(
            "PECL 扩展 {ext} 没有适用于 PHP {version}（NTS x64）的 Windows 构建（已检查：{}）",
            tried.join("、")
        )));
    };
    let url = crate::pecl::file_url(&ext, &pkg_ver, &file);
    let dll_name = format!("php_{ext}.dll");
    let (paths, php_dir, ext_dir) = {
        let st = app.state::<AppState>();
        let p = st.paths.clone();
        let pd = p.php_dir(&version);
        let ed = pd.join("ext");
        (p, pd, ed)
    };
    let mut note = format!("已从 PECL 安装 {ext} {pkg_ver}（{file}）并启用");
    if !ext_dir.join(&dll_name).is_file() {
        let cache_dir = paths.cache.join("downloads");
        std::fs::create_dir_all(&cache_dir).map_err(|e| AppError::io(&cache_dir, e))?;
        let part = cache_dir.join(format!("{file}.part"));
        let _ = std::fs::remove_file(&part);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let app_cb = app.clone();
        let pid_cb = progress_id.clone();
        let size = crate::downloader::fetch::download_stream(
            &client,
            &url,
            &part,
            &cancel,
            &mut |received, total| {
                emit_ext_progress(&app_cb, &pid_cb, received, total, "download");
            },
        )
        .await?;
        if size == 0 {
            let _ = std::fs::remove_file(&part);
            return Err(AppError::runtime(format!("下载 {file} 得到空文件")));
        }
        let zip_path = cache_dir.join(&file);
        let _ = std::fs::remove_file(&zip_path);
        std::fs::rename(&part, &zip_path).map_err(|e| AppError::io(&part, e))?;
        emit_ext_progress(&app, &progress_id, 0, None, "extract");
        let staging = cache_dir.join(format!("ext-{version}-{ext}"));
        let _ = std::fs::remove_dir_all(&staging);
        if let Err(e) = crate::downloader::extract::extract_zip(&zip_path, &staging, 0) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        let placed = place_extension_files(&staging, &php_dir, &ext_dir, &dll_name);
        let _ = std::fs::remove_dir_all(&staging);
        placed?;
        if !ext_dir.join(&dll_name).is_file() {
            return Err(AppError::runtime(format!(
                "解压后未找到 {dll_name}（压缩包：{file}）"
            )));
        }
    } else {
        note = format!("检测到已存在 {dll_name}，已直接启用 {ext}");
    }
    emit_ext_progress(&app, &progress_id, 0, None, "enable");
    let app2 = app.clone();
    let mut diff = blocking(&app2, move |app_h, state| {
        let _op = op_guard;
        toggle_extension_impl(app_h, state, &version, &ext, true)
    })
    .await?;
    diff.note = Some(note);
    Ok(diff)
}
