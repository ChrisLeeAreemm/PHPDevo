//! Composer：composer.bat 包装脚本 + `composer_run` 管道输出（9.7）。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use tauri::{AppHandle, Emitter};

use crate::config::render::render_composer_bat;
use crate::error::AppError;
use crate::models::{ComposerOutput, ComposerResult};
use crate::state::AppState;
use crate::supervisor::monitor::{ProcEntry, ProcState};
use crate::supervisor::spawn::{exit_code_of, spawn_piped, SpawnSpec};
use crate::supervisor::ProcId;

use super::{display_cmd, write_config, StopStrategy};

/// 渲染 `<ROOT>/config/composer/composer.bat`（使用默认 PHP 版本，不加入 PATH）。
pub fn ensure_bat(state: &AppState) -> Result<(), AppError> {
    let paths = &state.paths;
    let ver = state.settings.read().default_php.clone();
    let php_exe = paths.php_exe(&ver);
    let content = render_composer_bat(paths, &php_exe)?;
    write_config(state, &paths.composer_bat(), &content)
}

/// 构造一次性 Composer 进程规格（参数数组传递，禁止字符串拼接 / cmd /c）。
pub fn build_spec(
    state: &AppState,
    site_id: &str,
    args: &[String],
) -> Result<(SpawnSpec, String), AppError> {
    let site = state
        .sites
        .read()
        .get(site_id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{site_id}")))?;
    let paths = &state.paths;
    if !paths.composer_phar().is_file() {
        return Err(AppError::runtime(
            "Composer 未安装，请先在「运行时」安装 composer",
        ));
    }
    let default_php = state.settings.read().default_php.clone();
    let mut ver = site.php_version.clone().unwrap_or(default_php);
    // 首选版本未安装时回退到已安装的最高 PHP 版本（避免默认版本设置过期导致 Composer 无法运行）
    if !state.is_php_installed(&ver) {
        if let Some(v) = state.installed_php_versions().last() {
            ver = v.clone();
        }
    }
    if !state.is_php_installed(&ver) {
        return Err(AppError::runtime(format!(
            "PHP {ver} 未安装，无法运行 Composer"
        )));
    }
    // 确保生成的 php.ini（含 openssl / CA 证书配置）存在并与当前设置一致
    crate::services::php_fcgi::write_ini_files(state, &ver)?;
    let ini = paths.php_ini(&ver);
    let ini_dir = ini
        .parent()
        .map(|p| format!("{}\\", p.display()))
        .unwrap_or_default();
    let exe = paths.php_exe(&ver);
    let mut os_args: Vec<OsString> = vec![
        OsString::from("-c"),
        OsString::from(ini.display().to_string()),
    ];
    os_args.extend(crate::services::php_fcgi::composer_openssl_args(
        state, &ver,
    )?);
    os_args.extend([
        OsString::from("-d"),
        OsString::from("memory_limit=2G"),
        OsString::from(paths.composer_phar().display().to_string()),
    ]);
    os_args.extend(args.iter().map(OsString::from));
    let data_dir = paths.data.display().to_string();
    let spec = SpawnSpec {
        exe,
        args: os_args,
        cwd: site.root.clone(),
        env: vec![
            ("PHPRC".to_string(), ini_dir),
            ("COMPOSER_HOME".to_string(), format!("{data_dir}\\composer")),
            (
                "COMPOSER_CACHE_DIR".to_string(),
                format!("{data_dir}\\composer\\cache"),
            ),
            ("COMPOSER_NO_INTERACTION".to_string(), "1".to_string()),
        ],
        stdout: None,
        stderr: None,
        force_quote_first: false,
    };
    let display = display_cmd(&spec.exe, &spec.args);
    Ok((spec, display))
}

/// 运行一次性 Composer 进程：管道逐行 emit `composer://output`，完成后移出 procs。
pub fn run(
    state: &AppState,
    app: &AppHandle,
    site_id: &str,
    args: Vec<String>,
) -> Result<ComposerResult, AppError> {
    let pid = ProcId::Composer(site_id.to_string());
    if state.is_running(&pid) {
        return Err(AppError::runtime("该项目已有 Composer 进程在运行"));
    }
    let (spec, display) = build_spec(state, site_id, &args)?;
    let spawned = spawn_piped(&spec)?;
    let wait_handle = spawned
        .process
        .try_clone()
        .map_err(|e| AppError::runtime(format!("复制进程句柄失败：{e}")))?;
    let job = Arc::new(spawned.job);
    let entry = ProcEntry {
        id: pid.clone(),
        pid: spawned.pid,
        process: spawned.process,
        job: job.clone(),
        started_at: SystemTime::now(),
        spec_display: display,
        state: ProcState::Running,
        stop: StopStrategy::Kill,
        stop_timeout: Duration::from_secs(2),
    };
    state.procs.lock().insert(pid.clone(), entry);
    crate::state::update_recovery(state);

    let lines: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let spawn_reader = |handle: std::os::windows::io::OwnedHandle,
                        stream: &'static str,
                        app: AppHandle,
                        site: String,
                        lines: Arc<Mutex<VecDeque<String>>>| {
        std::thread::spawn(move || {
            use std::io::BufRead;
            let file = std::fs::File::from(handle);
            let mut reader = std::io::BufReader::new(file);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf)
                            .trim_end_matches(['\r', '\n'])
                            .to_string();
                        let _ = app.emit(
                            "composer://output",
                            ComposerOutput {
                                site_id: site.clone(),
                                stream: stream.to_string(),
                                line: line.clone(),
                            },
                        );
                        let mut l = lines.lock();
                        l.push_back(line);
                        while l.len() > 500 {
                            l.pop_front();
                        }
                    }
                    Err(_) => break,
                }
            }
        })
    };
    let t_out = spawn_reader(
        spawned.stdout,
        "out",
        app.clone(),
        site_id.to_string(),
        lines.clone(),
    );
    let t_err = spawn_reader(
        spawned.stderr,
        "err",
        app.clone(),
        site_id.to_string(),
        lines.clone(),
    );

    // 等待进程退出（阻塞等待由调用方放在 spawn_blocking 中）
    unsafe {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        WaitForSingleObject(HANDLE(wait_handle.as_raw_handle()), INFINITE);
    }
    let code = exit_code_of(&wait_handle).unwrap_or(0) as i32;
    // 清理可能残留的孙进程（例如 composer 派生的子进程），确保管道写端关闭
    let _ = job.terminate_all(0);
    let _ = t_out.join();
    let _ = t_err.join();

    {
        let mut procs = state.procs.lock();
        if procs
            .get(&pid)
            .map(|e| e.pid == spawned.pid)
            .unwrap_or(false)
        {
            procs.remove(&pid);
        }
    }
    crate::state::update_recovery(state);

    let tail: Vec<String> = {
        let l = lines.lock();
        let skip = l.len().saturating_sub(200);
        l.iter().skip(skip).cloned().collect()
    };
    Ok(ComposerResult {
        code,
        output_tail: tail.join("\n"),
    })
}
