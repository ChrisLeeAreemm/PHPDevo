//! 系统托盘：显示主窗口、一键启动 / 停止、退出；关闭窗口可最小化到托盘。

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WindowEvent};

use crate::state::AppState;

const TRAY_ID: &str = "phpdevo-tray";

/// 显示并激活主窗口（从托盘恢复）。
pub fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// 主窗口关闭事件：开启「关闭到托盘」时隐藏窗口而不退出程序。
pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        let close_to_tray = {
            let state = window.state::<AppState>();
            let v = state.settings.read().close_to_tray;
            v
        };
        if close_to_tray {
            api.prevent_close();
            let _ = window.hide();
        }
    }
}

/// 创建系统托盘与右键菜单。
pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let start = MenuItem::with_id(app, "start", "一键启动", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "一键停止", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "退出 PHPDevo", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &start, &stop, &sep, &quit])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("PHPDevo")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(on_menu_event)
        .on_tray_icon_event(on_tray_event);
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn on_menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    match event.id().as_ref() {
        "show" => show_main_window(app),
        "start" => {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = crate::commands::app::services_start_all(handle).await {
                    tracing::warn!("托盘一键启动失败：{e}");
                }
            });
        }
        "stop" => {
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = crate::commands::app::services_stop_all(handle).await {
                    tracing::warn!("托盘一键停止失败：{e}");
                }
            });
        }
        "quit" => {
            app.exit(0);
        }
        _ => {}
    }
}

fn on_tray_event(tray: &tauri::tray::TrayIcon, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        ..
    } = event
    {
        show_main_window(tray.app_handle());
    }
}
