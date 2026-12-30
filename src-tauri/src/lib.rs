#![allow(clippy::result_large_err)]
//! PHPDevo 库入口：模块声明、Tauri Builder、命令注册、AppState 注入、退出钩子。

pub mod backup;
pub mod cli;
pub mod commands;
pub mod config;
pub mod constants;
pub mod downloader;
pub mod elevated;
pub mod engine;
pub mod error;
pub mod hosts;
pub mod logs;
pub mod migrate;
pub mod models;
pub mod ops;
pub mod pecl;
pub mod php_ext;
pub mod platform;
pub mod ports;
pub mod scaffold;
pub mod services;
pub mod sites;
pub mod ssl;
pub mod state;
pub mod supervisor;
pub mod sysres;
pub mod tray;

use std::path::PathBuf;

use tauri::Manager;

use crate::state::{AppState, Paths};

/// 随二进制内嵌的运行时清单（资源目录存在可解析的 runtime-manifest.json 时优先使用资源文件，支持热更新）。
pub const EMBEDDED_MANIFEST: &str = include_str!("../../runtime-manifest.json");

fn load_manifest_text(app: &tauri::AppHandle) -> String {
    if let Ok(p) = app.path().resolve(
        "runtime-manifest.json",
        tauri::path::BaseDirectory::Resource,
    ) {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if crate::downloader::manifest::Manifest::parse(&text).is_ok() {
                return text;
            }
        }
    }
    EMBEDDED_MANIFEST.to_string()
}

pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    let start_minimized = args.iter().any(|a| a == "--minimized");
    let mode = state::detect_data_root_mode(&args);
    let paths = match Paths::resolve(mode.clone()) {
        Ok(p) => p,
        Err(e) => {
            platform::show_error_box("PHPDevo 无法启动", &e.message());
            std::process::exit(2);
        }
    };
    let app_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("phpdevo.exe"));

    let builder = tauri::Builder::default();
    #[cfg(not(feature = "e2e"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
        if let Some(w) = app.webview_windows().values().next() {
            let _ = w.set_focus();
        }
    }));
    builder
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .setup(move |app| {
            let handle = app.handle().clone();
            let manifest_text = load_manifest_text(&handle);
            let st = AppState::init(paths.clone(), mode.clone(), app_exe.clone(), &manifest_text)
                .map_err(|e| -> Box<dyn std::error::Error> {
                Box::new(std::io::Error::other(e.to_string()))
            })?;
            app.manage(st);
            {
                let state = app.state::<AppState>();
                let engine = state.settings.read().engine;
                // 先校正内置 phpMyAdmin 站点（旧版本根目录 / 已卸载残留），再渲染引擎配置
                if let Err(e) = services::phpmyadmin::reconcile_site(&state) {
                    tracing::warn!("校正 phpMyAdmin 站点失败：{e}");
                }
                // 旧版自签证书 / 根 CA 变更后重新签发全部 HTTPS 站点证书
                for msg in ssl::reconcile_https_sites(&state) {
                    tracing::warn!("{msg}");
                }
                if let Err(e) = services::render_engine(&state, engine) {
                    tracing::warn!("初始配置渲染失败：{e}");
                }
                if let Err(e) = services::php_fcgi::write_all_installed_inis(&state) {
                    tracing::warn!("重新生成已安装 PHP 配置失败：{e}");
                }
                // 重新生成已安装数据库的 my.ini（确保 MySQL 8.4 启用 mysql_native_password 等新配置生效）
                if state.is_runtime_installed("mysql") {
                    if let Err(e) =
                        services::mysql::write_ini_only(&state, services::DbEngine::Mysql)
                    {
                        tracing::warn!("重新生成 MySQL 配置失败：{e}");
                    }
                }
                if state.is_runtime_installed("mariadb") {
                    if let Err(e) =
                        services::mysql::write_ini_only(&state, services::DbEngine::MariaDb)
                    {
                        tracing::warn!("重新生成 MariaDB 配置失败：{e}");
                    }
                }
                let _ = services::composer::ensure_bat(&state);
                let _ = services::phpmyadmin::write_config_if_installed(&state);
                let _ = cli::write_shims(&state);
                // 自检自修 PATH 优先级：已开启全局命令时自动把 bin 提到系统 PATH 最前
                cli::self_heal_path(&state);
            }
            #[cfg(not(feature = "e2e"))]
            if let Err(e) = tray::setup(&handle) {
                tracing::warn!("创建系统托盘失败：{e}");
            }
            if start_minimized {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            Ok(())
        })
        .on_window_event(tray::on_window_event)
        .invoke_handler(tauri::generate_handler![
            // app / settings
            commands::app::app_get_info,
            commands::app::app_open_dir,
            commands::app::app_open_url,
            commands::app::app_reveal_path,
            commands::app::app_clear_cache,
            commands::app::app_storage_info,
            commands::app::prereq_check,
            commands::app::recovery_check,
            commands::app::settings_get,
            commands::app::settings_update,
            commands::app::services_start_all,
            commands::app::services_stop_all,
            commands::app::vcredist_install,
            commands::app::vcredist_setup,
            commands::app::system_resources,
            commands::app::app_autostart_get,
            commands::app::app_autostart_set,
            // backup（B3 一键备份 / 恢复）
            commands::backup::backup_list,
            commands::backup::backup_create,
            commands::backup::backup_inspect,
            commands::backup::backup_restore,
            commands::backup::backup_delete,
            // scaffold（B6 一键创建框架项目）
            commands::scaffold::scaffold_catalog,
            commands::scaffold::scaffold_preflight,
            commands::scaffold::scaffold_create,
            commands::scaffold::scaffold_cancel,
            commands::scaffold::scaffold_task,
            // ssl / local ca
            commands::ssl::ssl_ca_status,
            commands::ssl::ssl_ca_trust,
            commands::ssl::ssl_ca_untrust,
            // cli php
            commands::cli::cli_php_status,
            commands::cli::cli_php_set,
            commands::cli::cli_php_path_set,
            commands::cli::cli_open_terminal,
            // php extensions
            commands::php::php_extension_catalog,
            commands::php::php_extension_install,
            commands::php::php_extension_pecl_install,
            // runtime
            commands::runtime::runtime_list,
            commands::runtime::runtime_install,
            commands::runtime::runtime_cancel_install,
            commands::runtime::runtime_uninstall,
            commands::runtime::runtime_import_local,
            commands::runtime::runtime_config_catalog,
            commands::runtime::runtime_config_read,
            commands::runtime::runtime_config_save,
            commands::runtime::runtime_config_reset,
            // service / engine / service mode / db
            commands::service::service_list,
            commands::service::service_start,
            commands::service::service_stop,
            commands::service::service_restart,
            commands::service::engine_get,
            commands::service::engine_set,
            commands::service::engine_reload,
            commands::service::service_mode_install,
            commands::service::service_mode_uninstall,
            commands::service::service_mode_status,
            commands::service::db_create_database,
            // site / php
            commands::site::site_list,
            commands::site::site_get,
            commands::site::site_create,
            commands::site::site_update,
            commands::site::site_delete,
            commands::site::site_delete_with_options,
            commands::site::site_open_url,
            commands::site::site_get_config,
            commands::site::site_logs,
            commands::site::rewrite_template,
            commands::site::php_list_versions,
            commands::site::php_set_site_version,
            commands::site::php_toggle_extension,
            // hosts
            commands::hosts::hosts_status,
            commands::hosts::hosts_sync,
            commands::hosts::hosts_open_editor,
            // ports
            commands::ports::ports_scan,
            commands::ports::ports_check_required,
            commands::ports::hosts_manual_info,
            // logs
            commands::logs::log_list,
            commands::logs::log_tail,
            commands::logs::log_clear,
            // project
            commands::project::project_detect,
            commands::project::project_import,
            // migrate
            commands::migrate::migrate_scan,
            commands::migrate::migrate_probe_db,
            commands::migrate::migrate_import_sites,
            commands::migrate::migrate_import_databases,
            commands::migrate::migrate_cancel,
            // composer
            commands::composer::composer_run,
            commands::composer::composer_run_in_dir,
            commands::composer::composer_target_info,
            commands::composer::composer_install,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                let state = app.state::<AppState>();
                supervisor::stop_all(&state, None);
            }
        });
}
