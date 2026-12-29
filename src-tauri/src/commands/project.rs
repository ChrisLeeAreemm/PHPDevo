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
        let _op = crate::ops::try_acquire(crate::ops::OpKind::Site)?;
        let _ = options;
        register_webman_project(state, &path, None, None)
    })
    .await
}

/// 脚手架路径的登记覆盖项（保留用户填写的名称/标识/分组/端口；导入向导传 None 保持原有行为）。
pub(crate) struct WebmanRegisterOverride {
    pub site_id: Option<String>,
    pub name: Option<String>,
    pub group: Option<String>,
    /// 脚手架已按计划改写项目监听端口，登记时以计划端口为准（`None` 时用检测到的端口）
    pub listen_port: Option<u16>,
}

/// 登记一个 Webman 项目目录为 CLI 项目（`project_import` 与 B6 脚手架共用）。
/// `php_version`: `None` 时按 composer 约束自动选择（原有导入行为）；`Some` 时使用指定已安装版本（脚手架路径）。
pub(crate) fn register_webman_project(
    state: &AppState,
    path: &str,
    php_version: Option<String>,
    overrides: Option<WebmanRegisterOverride>,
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
    let (ov_id, ov_name, ov_group, ov_port) = match overrides {
        Some(o) => (o.site_id, o.name, o.group, o.listen_port),
        None => (None, None, None, None),
    };
    let port = ov_port.filter(|p| *p > 0).unwrap_or(det.port);
    let name = ov_name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| root.file_name().map(|s| s.to_string_lossy().to_string()))
        .unwrap_or_else(|| "project".to_string());
    let id = match ov_id.filter(|s| !s.trim().is_empty()) {
        Some(id) => {
            if id == crate::constants::DEFAULT_SITE_ID
                || id == crate::constants::PHPMYADMIN_SITE_ID
                || state.sites.read().get(&id).is_some()
            {
                return Err(AppError::runtime(format!(
                    "站点 id 已存在或为保留标识：{id}"
                )));
            }
            id
        }
        None => unique_site_id(state, &sites::slugify(&name)),
    };
    let group = sites::normalize_group(ov_group.as_deref());
    let now = sites::now_string();

    let chosen = match php_version {
        Some(v) => {
            if !state.is_php_installed(&v) {
                return Err(AppError::runtime(format!(
                    "PHP {v} 未安装，请先在「运行时」安装"
                )));
            }
            Some(v)
        }
        None => crate::services::workerman::choose_php_version(
            state,
            det.php_constraint.as_deref(),
            (8, 1),
        ),
    };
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
        port,
        start_script: det.launch_script.clone(),
        php_version: Some(ver.clone()),
    };
    let site = Site {
        id,
        kind: SiteKind::Webman,
        name,
        group,
        root: root.clone(),
        hosts: vec![],
        php_version: Some(ver),
        listen_port: port,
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
