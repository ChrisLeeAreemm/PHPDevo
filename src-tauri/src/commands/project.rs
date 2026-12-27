//! project_detect / project_import 命令（第 11 章）：仅支持 Webman（Workerman）PHP-CLI 常驻项目。

use std::path::{Path, PathBuf};

use tauri::AppHandle;

use crate::commands::blocking;
use crate::error::AppError;
use crate::models::{ImportOptions, ImportOutcome, ProjectDetection};
use crate::sites::{self, AddressMode, CliProjectMeta, CliRuntimeChoice, Site, SiteKind};
use crate::state::AppState;

#[tauri::command(rename_all = "snake_case")]
pub async fn project_detect(app: AppHandle, path: String) -> Result<ProjectDetection, AppError> {
    blocking(&app, move |_app, _state| {
        let p = PathBuf::from(path.trim());
        if !p.is_dir() {
            return Err(AppError::runtime(format!("目录不存在：{}", p.display())));
        }
        Ok(crate::services::workerman::detect(&p))
    })
    .await
}

fn unique_site_id(state: &AppState, base: &str) -> String {
    let existing: Vec<String> = state
        .sites
        .read()
        .list()
        .iter()
        .map(|s| s.id.clone())
        .collect();
    let mut candidate = base.to_string();
    let mut n = 2;
    while existing.contains(&candidate) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

#[tauri::command(rename_all = "snake_case")]
pub async fn project_import(
    app: AppHandle,
    path: String,
    options: ImportOptions,
) -> Result<ImportOutcome, AppError> {
    blocking(&app, move |_app, state| {
        import_project(state, &path, options)
    })
    .await
}

fn import_project(
    state: &AppState,
    path: &str,
    _options: ImportOptions,
) -> Result<ImportOutcome, AppError> {
    let root = dunce::canonicalize(Path::new(path.trim()))
        .map_err(|_| AppError::runtime(format!("项目目录不存在：{path}")))?;
    if !root.is_dir() {
        return Err(AppError::runtime("项目路径不是目录"));
    }
    let det = crate::services::workerman::detect(&root);
    if det.framework != "webman" {
        return Err(AppError::runtime(format!(
            "无法识别的项目：需要 composer.json 声明 workerman/webman-framework。{}",
            det.warnings.join("；")
        )));
    }
    if let Some(existing) = state
        .sites
        .read()
        .list()
        .iter()
        .find(|s| {
            dunce::canonicalize(&s.root)
                .map(|r| r == root)
                .unwrap_or(false)
        })
        .cloned()
    {
        return Err(AppError::runtime(format!(
            "该项目已导入为站点「{}」（{}）",
            existing.name, existing.id
        )));
    }
    let warnings = det.warnings.clone();
    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".to_string());
    let id = unique_site_id(state, &sites::slugify(&name));
    let now = sites::now_string();

    let chosen = crate::services::workerman::choose_php_version(
        state,
        det.php_constraint.as_deref(),
        (8, 1),
    );
    let Some(ver) = chosen else {
        return Ok(ImportOutcome {
            site: None,
            need_install: Some(format!(
                "php:{}",
                det.required_php
                    .clone()
                    .unwrap_or_else(|| ">=8.1".to_string())
            )),
            fallback_hint: None,
            warnings,
            detection: det,
        });
    };

    let cli = CliProjectMeta {
        framework: "webman".to_string(),
        driver: "workerman".to_string(),
        runtime: CliRuntimeChoice::PhpCli,
        port: det.port,
        start_script: det.launch_script.clone(),
        php_version: Some(ver.clone()),
    };
    let site = Site {
        id,
        kind: SiteKind::Webman,
        name,
        group: String::new(),
        root: root.clone(),
        hosts: vec![],
        php_version: Some(ver),
        listen_port: det.port,
        address_mode: AddressMode::Port,
        cli: Some(cli),
        enabled: true,
        https_enabled: false,
        force_https: false,
        rewrite_preset: None,
        rewrite_custom: String::new(),
        error_log: true,
        access_log: true,
        log_daily: false,
        page_cache: false,
        gzip: true,
        autoindex: false,
        created_at: now.clone(),
        updated_at: now,
    };
    sites::validate(&site, state)?;
    {
        let mut store = state.sites.write();
        store.insert(site.clone());
        store.save(&state.paths.sites_path())?;
    }
    // CLI 项目不渲染 vhost、不写 hosts
    Ok(ImportOutcome {
        site: Some(site),
        need_install: None,
        fallback_hint: None,
        warnings,
        detection: det,
    })
}
