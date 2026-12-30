//! 管理员任务（8.4）：程序默认以管理员身份运行（清单 requireAdministrator，启动时 UAC 一次），
//! 此时 hosts 写入 / 服务安装卸载启停 / VC++ 安装由 `run_privileged` 在当前进程直接执行；
//! 仅在未提权场景（调试构建等）才回退到同一 exe 的 `--elevated` 短生命周期 helper（分流在 Tauri 初始化之前）。

use std::path::Path;

use serde_json::{json, Value};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HWND};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::error::{AppError, ElevatedError};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn raw_win32_code(e: &windows::core::Error) -> u32 {
    let raw = e.code().0 as u32;
    if raw & 0xFFFF_0000 == 0x8007_0000 {
        raw & 0xFFFF
    } else {
        raw
    }
}

/// 以管理员身份运行 `phpdevo.exe --elevated <task> --request <json>`，等待结果。
pub fn run_elevated(app_exe: &Path, task: &str, request: &Value) -> Result<Value, AppError> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let req_path = std::env::temp_dir().join(format!("phpdevo-elev-{id}.json"));
    let res_path = std::env::temp_dir().join(format!("phpdevo-elev-{id}.result.json"));
    std::fs::write(&req_path, serde_json::to_vec_pretty(request)?)
        .map_err(|e| AppError::io(&req_path, e))?;

    let params = format!("--elevated {task} --request \"{}\"", req_path.display());
    let exe_w = wide(&app_exe.to_string_lossy());
    let par_w = wide(&params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND::default(),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(par_w.as_ptr()),
        lpDirectory: PCWSTR::null(),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    let mut exit_code: u32 = 0;
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            let mut code = raw_win32_code(&e);
            if code == 0 {
                code = GetLastError().0;
            }
            let _ = std::fs::remove_file(&req_path);
            return Err(match code {
                1223 => AppError::Elevated(ElevatedError::Cancelled), // ERROR_CANCELLED：用户点了"否"
                c => AppError::win32("ShellExecuteExW", c),
            });
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let _ = GetExitCodeProcess(info.hProcess, &mut exit_code);
        let _ = CloseHandle(info.hProcess);
    }
    let _ = std::fs::remove_file(&req_path);

    let raw = std::fs::read(&res_path).ok();
    let _ = std::fs::remove_file(&res_path);
    match raw {
        Some(bytes) => {
            let v: Value = serde_json::from_slice(&bytes).map_err(|e| {
                AppError::Elevated(ElevatedError::Failed(format!("结果解析失败：{e}")))
            })?;
            if exit_code != 0 {
                let msg = v["message"]
                    .as_str()
                    .unwrap_or("管理员操作失败")
                    .to_string();
                return Err(AppError::Elevated(ElevatedError::Failed(msg)));
            }
            Ok(v)
        }
        None => {
            if exit_code == 0 {
                Err(AppError::Elevated(ElevatedError::NoResult))
            } else {
                Err(AppError::Elevated(ElevatedError::Failed(format!(
                    "提权实例异常退出（退出码 {exit_code}）"
                ))))
            }
        }
    }
}

/// 白名单管理员任务分发：按任务名执行对应实现（hosts 写入 / 服务安装卸载启停 / VC++ 安装）。
/// 调用方需保证已处于管理员权限：`run_helper`（--elevated 实例）或 `run_privileged`（已提权的主进程）。
pub fn dispatch_local(task: &str, req: &Value) -> Result<Value, AppError> {
    let out = match task {
        "hosts-sync" => crate::hosts::elevated_sync(req)?,
        "service-install" => crate::services::system_service::install(req)?,
        "service-uninstall" => crate::services::system_service::uninstall(req)?,
        "service-start" => crate::services::system_service::start_stop(req, true)?,
        "service-stop" => crate::services::system_service::start_stop(req, false)?,
        "vcredist-install" => crate::platform::install_vcredist(req)?,
        "cli-path-sync" => crate::cli::elevated_path_sync(req)?,
        other => return Err(AppError::runtime(format!("unknown elevated task: {other}"))),
    };
    Ok(out)
}

/// 执行管理员任务（默认路径）：
/// - 当前进程已是管理员（程序清单 `requireAdministrator`，启动时 UAC 一次）→ 直接在本进程执行，不再弹 UAC；
/// - 未提权（调试构建或未提权运行）→ 回退到 `phpdevo.exe --elevated <task>` 短生命周期 helper。
pub fn run_privileged(app_exe: &Path, task: &str, request: &Value) -> Result<Value, AppError> {
    if crate::platform::is_elevated() {
        let mut out = dispatch_local(task, request)?;
        if let Some(obj) = out.as_object_mut() {
            // 任务自身已返回 ok（如 vcredist 安装结果）时保留真实值，仅在缺失时补 true
            if !obj.contains_key("ok") {
                obj.insert("ok".to_string(), json!(true));
            }
        }
        Ok(out)
    } else {
        run_elevated(app_exe, task, request)
    }
}

/// 提权实例入口：只接受白名单任务；所有路径在各自任务内做白名单校验。
pub fn run_helper(args: &[String]) -> i32 {
    let result = (|| -> Result<Value, AppError> {
        let task = args
            .first()
            .ok_or_else(|| AppError::runtime("missing task"))?
            .as_str();
        let req_path = args
            .iter()
            .position(|a| a == "--request")
            .and_then(|i| args.get(i + 1))
            .ok_or_else(|| AppError::runtime("missing --request"))?;
        let req_bytes = std::fs::read(req_path).map_err(|e| AppError::io(req_path, e))?;
        let req: Value = serde_json::from_slice(&req_bytes)?;

        dispatch_local(task, &req)
    })();

    let res_path = args
        .iter()
        .position(|a| a == "--request")
        .and_then(|i| args.get(i + 1))
        .map(|p| Path::new(p).with_extension("result.json"));

    match result {
        Ok(out) => {
            if let Some(rp) = &res_path {
                let mut payload = out.clone();
                if let Some(obj) = payload.as_object_mut() {
                    if !obj.contains_key("ok") {
                        obj.insert("ok".to_string(), json!(true));
                    }
                }
                let _ = std::fs::write(rp, serde_json::to_vec_pretty(&payload).unwrap_or_default());
            }
            0
        }
        Err(e) => {
            let msg = e.message();
            if let Some(rp) = &res_path {
                let _ = std::fs::write(
                    rp,
                    serde_json::to_vec_pretty(&json!({ "ok": false, "message": msg }))
                        .unwrap_or_default(),
                );
            }
            eprintln!("{e}");
            1
        }
    }
}
