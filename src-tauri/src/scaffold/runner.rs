//! Composer / PHP CLI 子进程执行器：Job Object 管理、流式输出、可取消、空闲/总超时。
//! 与既有 `composer_run` 不同：等待循环可被取消标志打断，并支持超时与按任务隔离的 COMPOSER_HOME。

use std::ffi::{OsStr, OsString};
use std::io::{BufRead, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::AppError;
use crate::state::AppState;
use crate::supervisor::spawn::{exit_code_of, is_running, spawn_piped, SpawnSpec};

/// 单行最大字节数（超出截断，防异常输出撑爆内存）。
const MAX_LINE_BYTES: usize = 4096;

/// 脚手架 Composer 下载并发上限（见 `composer_create_project_spec` 注释）。
const COMPOSER_MAX_PARALLEL_HTTP: u32 = 4;

/// 等待管道读线程结束的上限（每个线程；超时后 detach，避免任务被逃逸孙进程永久卡住）。
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// 带超时 join：在 `timeout` 内轮询 `is_finished()`；已结束则正常 join 返回 `true`，
/// 超时则 detach（drop JoinHandle）并返回 `false`。
fn join_with_timeout(handle: std::thread::JoinHandle<()>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = handle.join();
    true
}

#[derive(Clone, Debug, Default)]
pub struct CommandOutcome {
    pub code: i32,
    pub cancelled: bool,
    pub timed_out: bool,
    /// 过程输出尾部（最近 N 行，已脱敏由调用方负责）
    pub tail: String,
}

/// 执行一个被 Job 托管的管道子进程。`on_line(stream, line)` 实时回调（stream 为 "out" | "err"）。
pub fn run_streaming<F>(
    spec: &SpawnSpec,
    cancel: Arc<AtomicBool>,
    idle_timeout: Duration,
    total_timeout: Duration,
    on_line: F,
) -> Result<CommandOutcome, AppError>
where
    F: Fn(&str, &str) + Send + Sync + 'static,
{
    let spawned = spawn_piped(spec)?;
    let job = Arc::new(spawned.job);
    let process = spawned.process;
    let pid = spawned.pid;
    let _ = pid;

    let lines: Arc<Mutex<std::collections::VecDeque<String>>> =
        Arc::new(Mutex::new(std::collections::VecDeque::new()));
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let on_line = Arc::new(on_line);

    let spawn_reader = |handle: std::os::windows::io::OwnedHandle,
                        stream: &'static str,
                        lines: Arc<Mutex<std::collections::VecDeque<String>>>,
                        last_activity: Arc<Mutex<Instant>>,
                        on_line: Arc<F>| {
        std::thread::spawn(move || {
            let file = std::fs::File::from(handle);
            let mut reader = std::io::BufReader::new(file);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                let mut overlong = false;
                {
                    let mut limited = reader.by_ref().take((MAX_LINE_BYTES + 2) as u64);
                    match limited.read_until(b'\n', &mut buf) {
                        Ok(0) => break,
                        Ok(_) => {
                            if !buf.ends_with(b"\n") && buf.len() > MAX_LINE_BYTES {
                                overlong = true;
                            }
                        }
                        Err(_) => break,
                    }
                }
                if overlong {
                    // 丢弃超长行剩余部分直到换行，避免 read_until 无界分配
                    let mut sink = Vec::new();
                    loop {
                        sink.clear();
                        match reader.read_until(b'\n', &mut sink) {
                            Ok(0) => break,
                            Ok(_) => {
                                if sink.ends_with(b"\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                let raw = String::from_utf8_lossy(&buf);
                let mut line = raw.trim_end_matches(['\r', '\n']).to_string();
                if line.len() > MAX_LINE_BYTES {
                    // 按字符边界截断
                    let mut end = MAX_LINE_BYTES;
                    while end > 0 && !line.is_char_boundary(end) {
                        end -= 1;
                    }
                    line.truncate(end);
                }
                if let Ok(mut la) = last_activity.lock() {
                    *la = Instant::now();
                }
                on_line(stream, &line);
                if let Ok(mut l) = lines.lock() {
                    l.push_back(line);
                    while l.len() > 500 {
                        l.pop_front();
                    }
                }
            }
        })
    };

    let t_out = spawn_reader(
        spawned.stdout,
        "out",
        lines.clone(),
        last_activity.clone(),
        on_line.clone(),
    );
    let t_err = spawn_reader(
        spawned.stderr,
        "err",
        lines.clone(),
        last_activity.clone(),
        on_line,
    );

    let started = Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    loop {
        if !is_running(&process) {
            break;
        }
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            let _ = job.terminate_all(1);
            break;
        }
        if started.elapsed() >= total_timeout {
            timed_out = true;
            let _ = job.terminate_all(1);
            break;
        }
        let idle = last_activity
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_default();
        let since_start = started.elapsed();
        // 空闲超时：仅在已经运行超过一小段宽限期后生效，避免连接建立阶段被误杀
        if idle >= idle_timeout && since_start >= idle_timeout {
            timed_out = true;
            let _ = job.terminate_all(1);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // 等待进程退出（最多 3 秒）并确保子孙进程清理，保证管道写端关闭
    let deadline = Instant::now() + Duration::from_secs(3);
    while is_running(&process) && Instant::now() < deadline {
        if cancelled || timed_out {
            let _ = job.terminate_all(1);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if is_running(&process) {
        let _ = job.terminate_all(1);
    }
    // 进程已退出后清理可能残留的孙进程（例如 Composer 派生的子进程持有管道写端）
    let _ = job.terminate_all(0);
    // 读线程 join 带超时：若孙进程逃逸并仍持有管道写端，读线程会一直阻塞在 read 上，
    // 无限等待会让整个创建任务永久卡住；超时后直接 detach（丢弃 JoinHandle）。
    let _ = join_with_timeout(t_out, READER_JOIN_TIMEOUT);
    let _ = join_with_timeout(t_err, READER_JOIN_TIMEOUT);

    let code = exit_code_of(&process).unwrap_or(1) as i32;
    let tail = {
        let l = lines.lock().unwrap_or_else(|e| e.into_inner());
        let skip = l.len().saturating_sub(200);
        l.iter().skip(skip).cloned().collect::<Vec<_>>().join("\n")
    };
    Ok(CommandOutcome {
        code,
        cancelled,
        timed_out,
        tail,
    })
}

/// 构造脚手架使用的 Composer 命令规格（复用 `services::composer::build_spec_for`）。
pub fn composer_create_project_spec(
    state: &AppState,
    staging_parent: &Path,
    php_version: &str,
    package: &str,
    version_req: &str,
    dir_name: &str,
    composer_home: &Path,
) -> Result<(SpawnSpec, String), AppError> {
    let mut args: Vec<String> = vec![
        "create-project".to_string(),
        package.to_string(),
        dir_name.to_string(),
    ];
    if !version_req.trim().is_empty() {
        args.push(version_req.trim().to_string());
    }
    args.extend(
        [
            "--no-interaction",
            "--prefer-dist",
            "--no-scripts",
            "--no-plugins",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    let (mut spec, display) = crate::services::composer::build_spec_for(
        state,
        staging_parent,
        Some(php_version),
        &args,
        Some(composer_home),
    )?;
    // 限制 Composer 并发下载数：Windows 上同时创建大量 `vendor/composer/tmp-*.zip~` 时，
    // 容易被安全软件 / 索引器短暂占用而报 `Permission denied`（实测 12 并发冷缓存必现多处失败）。
    // 4 并发显著降低冲突概率；瞬时失败仍由 frameworks::install 的镜像内重试兜底。
    spec.env.push((
        "COMPOSER_MAX_PARALLEL_HTTP".to_string(),
        COMPOSER_MAX_PARALLEL_HTTP.to_string(),
    ));
    Ok((spec, display))
}

/// 构造 PHP CLI 规格（`php.exe -c <ini> -d ... <script> <args...>`），cwd 为项目目录。
pub fn php_cli_spec(
    state: &AppState,
    cwd: &Path,
    php_version: &str,
    script_args: &[String],
) -> Result<(SpawnSpec, String), AppError> {
    let paths = &state.paths;
    if !state.is_php_installed(php_version) {
        return Err(AppError::runtime(format!("PHP {php_version} 未安装")));
    }
    crate::services::php_fcgi::write_ini_files(state, php_version)?;
    let ini = paths.php_ini(php_version);
    let ini_dir = ini
        .parent()
        .map(|p| format!("{}\\", p.display()))
        .unwrap_or_default();
    let exe = paths.php_exe(php_version);
    let mut os_args: Vec<OsString> = vec![
        OsString::from("-c"),
        OsString::from(ini.display().to_string()),
    ];
    os_args.extend(crate::services::php_fcgi::composer_openssl_args(
        state,
        php_version,
    )?);
    os_args.extend([OsString::from("-d"), OsString::from("memory_limit=1G")]);
    os_args.extend(script_args.iter().map(OsString::from));
    let spec = SpawnSpec {
        exe,
        args: os_args,
        cwd: cwd.to_path_buf(),
        env: vec![("PHPRC".to_string(), ini_dir)],
        stdout: None,
        stderr: None,
        force_quote_first: false,
    };
    let display = crate::services::display_cmd(&spec.exe, &spec.args);
    Ok((spec, display))
}

/// 供其它模块复用的辅助：`OsStr` 转字符串（不访问文件系统）。
pub fn display_args(exe: &Path, args: &[String]) -> String {
    let os: Vec<OsString> = args.iter().map(OsString::from).collect();
    crate::services::display_cmd(exe, &os)
}

#[allow(dead_code)]
fn _os_str_hint(_s: &OsStr) {}

/// 运行超时常量（集中定义，避免魔法数字散落）。
pub mod timeouts {
    use std::time::Duration;
    /// Composer 无输出空闲超时（10 分钟）
    pub const COMPOSER_IDLE: Duration = Duration::from_secs(10 * 60);
    /// Composer 总时长上限（30 分钟）
    pub const COMPOSER_TOTAL: Duration = Duration::from_secs(30 * 60);
    /// Apache 迁移里的 PHP CLI 命令（如 migrate）空闲/总时长
    pub const PHP_IDLE: Duration = Duration::from_secs(5 * 60);
    pub const PHP_TOTAL: Duration = Duration::from_secs(10 * 60);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd_spec(script: &str) -> SpawnSpec {
        SpawnSpec {
            exe: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            args: vec![OsString::from("/C"), OsString::from(script)],
            cwd: std::env::temp_dir(),
            env: vec![],
            stdout: None,
            stderr: None,
            force_quote_first: false,
        }
    }

    use std::path::PathBuf;

    #[test]
    fn streaming_collects_lines_and_exit_code() {
        let lines: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let l2 = lines.clone();
        let out = run_streaming(
            &cmd_spec("echo hello-b6 & echo err-line 1>&2 & exit /b 0"),
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(20),
            Duration::from_secs(30),
            move |stream, line| {
                l2.lock()
                    .unwrap()
                    .push((stream.to_string(), line.to_string()));
            },
        )
        .unwrap();
        assert_eq!(out.code, 0);
        assert!(!out.cancelled);
        assert!(!out.timed_out);
        let got = lines.lock().unwrap().clone();
        assert!(
            got.iter()
                .any(|(s, l)| s == "out" && l.contains("hello-b6")),
            "{got:?}"
        );
        assert!(
            got.iter()
                .any(|(s, l)| s == "err" && l.contains("err-line")),
            "{got:?}"
        );
        assert!(out.tail.contains("hello-b6"));
    }

    #[test]
    fn non_zero_exit_is_reported() {
        let out = run_streaming(
            &cmd_spec("echo boom 1>&2 & exit /b 3"),
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(20),
            Duration::from_secs(30),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(out.code, 3);
        assert!(!out.cancelled);
        assert!(out.tail.contains("boom"));
    }

    #[test]
    fn cancel_terminates_long_process_quickly() {
        let spec = SpawnSpec {
            exe: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            args: vec![
                OsString::from("-NoProfile"),
                OsString::from("-Command"),
                OsString::from("Start-Sleep -Seconds 30"),
            ],
            cwd: std::env::temp_dir(),
            env: vec![],
            stdout: None,
            stderr: None,
            force_quote_first: false,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            c2.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let out = run_streaming(
            &spec,
            cancel,
            Duration::from_secs(20),
            Duration::from_secs(30),
            |_, _| {},
        )
        .unwrap();
        assert!(out.cancelled, "应被取消");
        assert!(!out.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "取消应立即生效，实际 {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn join_with_timeout_returns_on_timeout_and_joins_finished_threads() {
        // 长睡线程：50ms 超时内必须返回 false（detach，不阻塞等待）
        let sleeper = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(600));
        });
        let started = Instant::now();
        let joined = join_with_timeout(sleeper, Duration::from_millis(50));
        let elapsed = started.elapsed();
        assert!(!joined, "未结束的线程应超时返回 false");
        assert!(
            elapsed < Duration::from_millis(400),
            "超时应远小于线程睡眠时长，实际 {elapsed:?}"
        );

        // 已完成的线程正常 join
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        let quick = std::thread::spawn(move || {
            done2.store(true, Ordering::SeqCst);
        });
        assert!(join_with_timeout(quick, Duration::from_secs(2)));
        assert!(done.load(Ordering::SeqCst));

        // 稍晚结束的线程在超时上限内也能正常 join
        let later = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
        });
        assert!(join_with_timeout(later, Duration::from_secs(2)));
    }

    #[test]
    fn idle_timeout_triggers() {
        let spec = SpawnSpec {
            exe: PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            args: vec![
                OsString::from("-NoProfile"),
                OsString::from("-Command"),
                OsString::from("Start-Sleep -Seconds 10"),
            ],
            cwd: std::env::temp_dir(),
            env: vec![],
            stdout: None,
            stderr: None,
            force_quote_first: false,
        };
        let started = Instant::now();
        let out = run_streaming(
            &spec,
            Arc::new(AtomicBool::new(false)),
            Duration::from_millis(500),
            Duration::from_secs(20),
            |_, _| {},
        )
        .unwrap();
        assert!(out.timed_out, "应超时");
        assert!(!out.cancelled);
        assert!(started.elapsed() < Duration::from_secs(8));
    }
}
