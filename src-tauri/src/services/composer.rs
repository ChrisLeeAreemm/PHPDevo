//! Composer：composer.bat 包装脚本 + `composer_run` / 当前目录执行管道输出（9.7）。

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use tauri::{AppHandle, Emitter};

use crate::config::render::render_composer_bat;
use crate::error::AppError;
use crate::models::{ComposerOutput, ComposerResult, ComposerTargetInfo};
use crate::state::AppState;
use crate::supervisor::monitor::{ProcEntry, ProcState};
use crate::supervisor::spawn::{exit_code_of, spawn_piped, SpawnSpec};
use crate::supervisor::ProcId;

use super::{display_cmd, write_config, StopStrategy};

/// 目录模式（「当前目录执行」）使用的 ProcId / 事件 key（与站点 id 隔离）。
pub const DIR_RUN_KEY: &str = "__current_dir__";

/// 从给定目录向上（含自身）定位 Composer 项目根目录（就近第一个含 `composer.json` 的目录）。
///
/// 返回 `(work_dir, has_composer_json, auto_located)`：
/// - 输入为已存在的绝对路径目录：`dunce::canonicalize` 规范化后逐级向上查找；找到则返回该目录，
///   `auto_located` 表示 `work_dir` 与规范化后的输入目录不同；找不到返回规范化后的输入目录本身；
/// - 输入不存在 / 不是目录：尽量规范化（失败则原样返回），不向上查找；
/// - 输入为相对路径：不访问进程当前目录，原样返回 `(input, false, false)`。
pub fn resolve_project_dir(input: &Path) -> (PathBuf, bool, bool) {
    if !input.is_absolute() {
        return (input.to_path_buf(), false, false);
    }
    // dunce 消除 Windows `\\?\` 前缀；路径不存在等原因失败时原样使用
    let base = dunce::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    if !base.is_dir() {
        return (base, false, false);
    }
    let mut cur: Option<&Path> = Some(base.as_path());
    while let Some(dir) = cur {
        if dir.join("composer.json").is_file() {
            let auto = dir != base.as_path();
            return (dir.to_path_buf(), true, auto);
        }
        cur = dir.parent();
    }
    (base, false, false)
}

/// 选择实际将使用的 PHP 版本：首选版本非空优先，否则 `settings.default_php`；
/// 未安装则回退到已安装的最高版本。返回 `(版本, 是否已安装)`，与 `build_spec_for` 原有逻辑一致。
fn pick_php_version(state: &AppState, preferred: Option<&str>) -> (String, bool) {
    let default_php = state.settings.read().default_php.clone();
    let mut ver = preferred
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(default_php);
    // 首选版本未安装时回退到已安装的最高 PHP 版本（避免默认版本设置过期导致 Composer 无法运行）
    if !state.is_php_installed(&ver) {
        if let Some(v) = state.installed_php_versions().last() {
            ver = v.clone();
        }
    }
    let installed = state.is_php_installed(&ver);
    (ver, installed)
}

/// 实际将使用的 PHP 版本（已安装时 `Some`，无可用 PHP 时为 `None`）。
pub fn effective_php_version(state: &AppState, preferred: Option<&str>) -> Option<String> {
    let (ver, installed) = pick_php_version(state, preferred);
    if installed {
        Some(ver)
    } else {
        None
    }
}

/// 渲染 `<ROOT>/config/composer/composer.bat`（使用默认 PHP 版本，不加入 PATH）。
pub fn ensure_bat(state: &AppState) -> Result<(), AppError> {
    let paths = &state.paths;
    let ver = state.settings.read().default_php.clone();
    let php_exe = paths.php_exe(&ver);
    let content = render_composer_bat(paths, &php_exe)?;
    write_config(state, &paths.composer_bat(), &content)
}

/// 探测 Composer 目标信息（只读，不占操作闸门）：
/// `site_id` 非空时按站点（root 自动向上定位项目根、PHP 首选站点版本）；否则按 `dir`（目录模式，默认 PHP）。
pub fn target_info(
    state: &AppState,
    site_id: Option<&str>,
    dir: Option<&str>,
) -> Result<ComposerTargetInfo, AppError> {
    let site_key = site_id.filter(|s| !s.trim().is_empty());
    let dir_key = dir.map(str::trim).filter(|s| !s.is_empty());
    let (input_dir, preferred_php, from_site): (PathBuf, Option<String>, bool) =
        if let Some(sid) = site_key {
            let site = state
                .sites
                .read()
                .get(sid)
                .cloned()
                .ok_or_else(|| AppError::runtime(format!("站点不存在：{sid}")))?;
            (site.root.clone(), site.php_version.clone(), true)
        } else if let Some(d) = dir_key {
            (PathBuf::from(d), None, false)
        } else {
            return Err(AppError::runtime("请先选择目标项目或指定工作目录"));
        };

    let php_version = effective_php_version(state, preferred_php.as_deref());
    let composer_installed = state.paths.composer_phar().is_file();

    // 目录模式：相对路径不解析（避免误读进程当前目录而被误判为存在）
    if !from_site && !input_dir.is_absolute() {
        let raw = input_dir.to_string_lossy().to_string();
        return Ok(ComposerTargetInfo {
            input_dir: raw.clone(),
            work_dir: raw,
            dir_exists: false,
            has_composer_json: false,
            auto_located: false,
            php_version,
            composer_installed,
        });
    }

    // 输入目录是否存在：在解析前按原始绝对路径判断
    let dir_exists = input_dir.is_absolute() && input_dir.is_dir();
    let (work_dir, has_composer_json, auto_located) = resolve_project_dir(&input_dir);
    Ok(ComposerTargetInfo {
        input_dir: input_dir.to_string_lossy().to_string(),
        work_dir: work_dir.to_string_lossy().to_string(),
        dir_exists,
        has_composer_json,
        auto_located,
        php_version,
        composer_installed,
    })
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
    // 站点 root 可能误填为 public 等子目录：统一向上定位到含 composer.json 的项目根
    let (work_dir, _has_composer_json, _auto_located) = resolve_project_dir(&site.root);
    build_spec_for(state, &work_dir, site.php_version.as_deref(), args, None)
}

/// 在任意工作目录构造 Composer 规格（供站点 Composer 与 B6 脚手架共用）。
/// `composer_home`: `Some` 时覆盖 `COMPOSER_HOME`（任务私有目录，用于隔离镜像配置）；
/// `php_version`: `Some` 时优先使用该 PHP 版本（未安装则回退到已安装的最高版本，与原行为一致）。
pub fn build_spec_for(
    state: &AppState,
    cwd: &Path,
    php_version: Option<&str>,
    args: &[String],
    composer_home: Option<&Path>,
) -> Result<(SpawnSpec, String), AppError> {
    let paths = &state.paths;
    if !paths.composer_phar().is_file() {
        return Err(AppError::runtime(
            "Composer 未安装，请先在「运行时」安装 composer",
        ));
    }
    let (ver, php_ready) = pick_php_version(state, php_version);
    if !php_ready {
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
    let composer_home_value = match composer_home {
        Some(p) => p.display().to_string(),
        None => format!("{data_dir}\\composer"),
    };
    let spec = SpawnSpec {
        exe,
        args: os_args,
        cwd: cwd.to_path_buf(),
        env: vec![
            ("PHPRC".to_string(), ini_dir),
            ("COMPOSER_HOME".to_string(), composer_home_value),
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

/// 共享执行逻辑：登记 procs、管道逐行 emit `composer://output`（`site_id` 填 `event_key`），
/// 阻塞等待退出（调用方须在 `spawn_blocking` 中），清理孙进程并移出 procs，返回最近 200 行输出。
#[allow(clippy::too_many_arguments)]
fn run_prepared(
    state: &AppState,
    app: &AppHandle,
    pid: ProcId,
    event_key: &str,
    spec: SpawnSpec,
    display: String,
    work_dir: PathBuf,
    auto_located: bool,
    busy_msg: &str,
) -> Result<ComposerResult, AppError> {
    if state.is_running(&pid) {
        return Err(AppError::runtime(busy_msg));
    }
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
                        key: String,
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
                        let raw = String::from_utf8_lossy(&buf);
                        let line =
                            crate::scaffold::log::strip_ansi(raw.trim_end_matches(['\r', '\n']));
                        // 与「创建项目」构建输出共用语义分类：Composer 把进度/安装/配置等写到 stderr，
                        // 不能按流标成错误；仅真正错误/失败行才归 error/fail。
                        let tag = crate::scaffold::log::classify_line(stream, &line);
                        let _ = app.emit(
                            "composer://output",
                            ComposerOutput {
                                site_id: key.clone(),
                                stream: stream.to_string(),
                                tag,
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
        event_key.to_string(),
        lines.clone(),
    );
    let t_err = spawn_reader(
        spawned.stderr,
        "err",
        app.clone(),
        event_key.to_string(),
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
        work_dir: work_dir.to_string_lossy().to_string(),
        auto_located,
    })
}

/// 站点模式：在站点项目根目录运行一次性 Composer 进程（root 自动向上定位，兼容误填子目录）。
pub fn run(
    state: &AppState,
    app: &AppHandle,
    site_id: &str,
    args: Vec<String>,
) -> Result<ComposerResult, AppError> {
    let site = state
        .sites
        .read()
        .get(site_id)
        .cloned()
        .ok_or_else(|| AppError::runtime(format!("站点不存在：{site_id}")))?;
    let (work_dir, _has_composer_json, auto_located) = resolve_project_dir(&site.root);
    let (spec, display) =
        build_spec_for(state, &work_dir, site.php_version.as_deref(), &args, None)?;
    run_prepared(
        state,
        app,
        ProcId::Composer(site_id.to_string()),
        site_id,
        spec,
        display,
        work_dir,
        auto_located,
        "该项目已有 Composer 进程在运行",
    )
}

/// 目录模式（当前目录执行）：在用户给定的任意目录（终端当前目录语义）运行 Composer，
/// 不依赖已选站点，使用默认 PHP 版本；同样向上定位项目根，找不到 composer.json 时回退到输入目录本身。
pub fn run_in_dir(
    state: &AppState,
    app: &AppHandle,
    dir: &str,
    args: Vec<String>,
) -> Result<ComposerResult, AppError> {
    let raw = dir.trim();
    if raw.is_empty() {
        return Err(AppError::runtime("请填写要执行 Composer 的工作目录"));
    }
    let input = Path::new(raw);
    if !input.is_absolute() {
        return Err(AppError::runtime(format!("工作目录必须是绝对路径：{raw}")));
    }
    if !input.is_dir() {
        return Err(AppError::runtime(format!("工作目录不存在：{raw}")));
    }
    // 找不到 composer.json 时回退到输入目录本身（兼容 init / create-project / --version 等）
    let (work_dir, _has_composer_json, auto_located) = resolve_project_dir(input);
    let (spec, display) = build_spec_for(state, &work_dir, None, &args, None)?;
    run_prepared(
        state,
        app,
        ProcId::Composer(DIR_RUN_KEY.to_string()),
        DIR_RUN_KEY,
        spec,
        display,
        work_dir,
        auto_located,
        "已有 Composer 进程在运行",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, DataRootMode, InstalledRecord, Paths};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "phpdevo-composer-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn canon(p: &Path) -> PathBuf {
        dunce::canonicalize(p).unwrap()
    }

    #[test]
    fn composer_output_lines_use_semantic_tags_not_stderr_prefix() {
        use crate::scaffold::log::{classify_line, OutputTag};
        let cases = [
            (
                "err",
                "  - Installing vendor/pkg (1.0.0)",
                OutputTag::Install,
            ),
            (
                "err",
                "  - Downloading vendor/pkg (1.0.0)",
                OutputTag::Download,
            ),
            (
                "err",
                "  0/7 [>---------------------------]   0%",
                OutputTag::Progress,
            ),
            ("err", "Generating autoload files", OutputTag::Config),
            (
                "err",
                "No security vulnerability advisories found",
                OutputTag::Success,
            ),
            ("err", "Failed to download vendor/pkg", OutputTag::Error),
            ("out", "Some arbitrary stdout line", OutputTag::Info),
            (
                "err",
                "Some arbitrary stderr progress noise",
                OutputTag::Notice,
            ),
        ];
        for (stream, line, expected) in cases {
            assert_eq!(classify_line(stream, line), expected, "line={line}");
        }
    }

    #[test]
    fn resolve_project_dir_from_project_root_is_not_auto_located() {
        let base = temp_dir("resolve-root");
        let project = base.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("composer.json"), "{}").unwrap();

        let (work, has, auto) = resolve_project_dir(&project);
        assert_eq!(work, canon(&project));
        assert!(has);
        assert!(!auto, "输入即项目根时不应标记为自动定位");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_project_dir_locates_root_from_nested_subdirectories() {
        let base = temp_dir("resolve-nested");
        let project = base.join("myapp");
        let public = project.join("public");
        let deep = public.join("assets").join("js");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(project.join("composer.json"), "{\"name\":\"demo/demo\"}").unwrap();
        let root = canon(&project);

        // public 子目录 → 项目根
        let (work, has, auto) = resolve_project_dir(&public);
        assert_eq!(work, root);
        assert!(has);
        assert!(auto, "由子目录解析得到应标记 auto_located");

        // 多级子目录 → 项目根
        let (work, has, auto) = resolve_project_dir(&deep);
        assert_eq!(work, root);
        assert!(has);
        assert!(auto);

        // 含 `..` 但规范化后即项目根：work == base → 不算自动定位
        let (work, has, auto) = resolve_project_dir(&public.join(".."));
        assert_eq!(work, root);
        assert!(has);
        assert!(!auto);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_project_dir_picks_nearest_composer_json() {
        let base = temp_dir("resolve-nearest");
        let outer = base.join("outer");
        let inner = outer.join("packages").join("inner");
        let leaf = inner.join("src");
        std::fs::create_dir_all(&leaf).unwrap();
        std::fs::write(outer.join("composer.json"), "{}").unwrap();
        std::fs::write(inner.join("composer.json"), "{}").unwrap();

        let (work, has, auto) = resolve_project_dir(&leaf);
        assert_eq!(work, canon(&inner), "应选就近第一个 composer.json 所在目录");
        assert!(has);
        assert!(auto);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_project_dir_without_composer_json_returns_input_dir() {
        let base = temp_dir("resolve-none");
        let sub = base.join("plain").join("dir");
        std::fs::create_dir_all(&sub).unwrap();

        let (work, has, auto) = resolve_project_dir(&sub);
        assert_eq!(work, canon(&sub));
        assert!(!has);
        assert!(!auto);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_project_dir_missing_dir_returns_as_is() {
        let base = temp_dir("resolve-missing");
        let missing = base.join("does-not-exist");

        let (work, has, auto) = resolve_project_dir(&missing);
        assert_eq!(work, missing);
        assert!(!has);
        assert!(!auto);

        // 普通文件（非目录）同样不向上定位
        let file = base.join("composer.json");
        std::fs::write(&file, "{}").unwrap();
        let (work, has, auto) = resolve_project_dir(&file);
        assert_eq!(work, canon(&file));
        assert!(!has);
        assert!(!auto);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_project_dir_relative_path_is_not_resolved_against_cwd() {
        // 相对路径不访问进程当前目录：原样返回、不判定存在、不向上定位
        for raw in ["public", ".", r"relative\path", r"..\project"] {
            let (work, has, auto) = resolve_project_dir(Path::new(raw));
            assert_eq!(work, PathBuf::from(raw));
            assert!(!has);
            assert!(!auto);
        }
    }

    fn make_state(tag: &str) -> (AppState, PathBuf) {
        let root = temp_dir(&format!("state-{tag}"));
        let state = AppState::init(
            Paths::from_root(root.clone()),
            DataRootMode::Portable,
            PathBuf::from("phpdevo.exe"),
            crate::EMBEDDED_MANIFEST,
        )
        .unwrap();
        (state, root)
    }

    fn install_php(state: &AppState, ver: &str) {
        let exe = state.paths.php_exe(ver);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"dummy").unwrap();
        state
            .installed
            .write()
            .entry("php".to_string())
            .or_default()
            .insert(
                ver.to_string(),
                InstalledRecord {
                    version: format!("{ver}.0"),
                    sha256: "0".repeat(64),
                    installed_at: String::new(),
                    path: exe.to_string_lossy().to_string(),
                },
            );
    }

    #[test]
    fn pick_and_effective_php_version_follow_installed_state() {
        let (state, root) = make_state("php");
        // 无任何 PHP：返回首选 / 默认版本，但标记未安装
        assert_eq!(
            pick_php_version(&state, Some("8.2")),
            ("8.2".to_string(), false)
        );
        assert_eq!(pick_php_version(&state, None), ("8.3".to_string(), false));
        assert_eq!(effective_php_version(&state, Some("8.2")), None);
        assert_eq!(effective_php_version(&state, None), None);

        // 仅安装 8.2：首选 8.2 命中；默认 8.3 未安装 → 回退 8.2
        install_php(&state, "8.2");
        assert_eq!(
            pick_php_version(&state, Some("8.2")),
            ("8.2".to_string(), true)
        );
        assert_eq!(
            effective_php_version(&state, Some("8.2")).as_deref(),
            Some("8.2")
        );
        assert_eq!(pick_php_version(&state, None), ("8.2".to_string(), true));
        assert_eq!(
            effective_php_version(&state, Some("  ")).as_deref(),
            Some("8.2")
        );

        // 再安装 8.3：默认/空白首选 → 8.3；站点首选 8.2 → 8.2；未安装的首选 → 已安装最高 8.3
        install_php(&state, "8.3");
        assert_eq!(pick_php_version(&state, None), ("8.3".to_string(), true));
        assert_eq!(effective_php_version(&state, None).as_deref(), Some("8.3"));
        assert_eq!(
            effective_php_version(&state, Some("8.2")).as_deref(),
            Some("8.2")
        );
        assert_eq!(
            effective_php_version(&state, Some("8.1")).as_deref(),
            Some("8.3")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn target_info_validates_arguments() {
        let (state, root) = make_state("target-args");
        for (sid, dir) in [
            (None, None),
            (Some(""), None),
            (Some("   "), Some("   ")),
            (None, Some("")),
        ] {
            let err = target_info(&state, sid, dir).unwrap_err();
            assert!(
                err.message().contains("请先选择目标项目或指定工作目录"),
                "空参数应报明确错误：{}",
                err.message()
            );
        }
        let err = target_info(&state, Some("no-such-site"), None).unwrap_err();
        assert!(err.message().contains("站点不存在：no-such-site"));

        // 目录模式相对路径：不判存在、不解析
        let info = target_info(&state, None, Some("  relative/dir  ")).unwrap();
        assert_eq!(info.input_dir, "relative/dir");
        assert_eq!(info.work_dir, "relative/dir");
        assert!(!info.dir_exists);
        assert!(!info.has_composer_json);
        assert!(!info.auto_located);
        assert_eq!(info.php_version, None);
        assert!(!info.composer_installed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn target_info_reports_resolved_dirs_for_dir_and_site_modes() {
        let (state, root) = make_state("target-dirs");
        let project = root.join("workspace").join("shop");
        let public = project.join("public");
        std::fs::create_dir_all(&public).unwrap();
        std::fs::write(project.join("composer.json"), "{}").unwrap();
        let root_c = canon(&project);

        // 目录模式：public 子目录 → 项目根
        let public_str = public.to_string_lossy().to_string();
        let info = target_info(&state, None, Some(&public_str)).unwrap();
        assert_eq!(info.input_dir, public_str);
        assert_eq!(info.work_dir, root_c.to_string_lossy());
        assert!(info.dir_exists);
        assert!(info.has_composer_json);
        assert!(info.auto_located);
        assert_eq!(info.php_version, None);
        assert!(!info.composer_installed);

        // 存在但无 composer.json 的目录：回退到自身
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let plain_str = plain.to_string_lossy().to_string();
        let info = target_info(&state, None, Some(&plain_str)).unwrap();
        assert_eq!(info.input_dir, plain_str);
        assert_eq!(info.work_dir, canon(&plain).to_string_lossy());
        assert!(info.dir_exists);
        assert!(!info.has_composer_json);
        assert!(!info.auto_located);

        // 不存在的绝对路径：原样回显、不判存在
        let missing = root.join("missing-dir");
        let missing_str = missing.to_string_lossy().to_string();
        let info = target_info(&state, None, Some(&missing_str)).unwrap();
        assert_eq!(info.input_dir, missing_str);
        assert_eq!(info.work_dir, missing_str);
        assert!(!info.dir_exists);
        assert!(!info.has_composer_json);
        assert!(!info.auto_located);

        // 安装 PHP 与 composer 后，php_version / composer_installed 随之变化
        install_php(&state, "8.3");
        let phar = state.paths.composer_phar();
        std::fs::create_dir_all(phar.parent().unwrap()).unwrap();
        std::fs::write(&phar, b"dummy").unwrap();
        let info = target_info(&state, None, Some(&public_str)).unwrap();
        assert_eq!(info.php_version.as_deref(), Some("8.3"));
        assert!(info.composer_installed);

        // 站点模式：站点 root 误填为 public 子目录 → 解析到项目根，PHP 首选站点版本
        {
            let mut store = state.sites.write();
            let mut site = store
                .get(crate::constants::DEFAULT_SITE_ID)
                .cloned()
                .expect("内置默认站点应存在");
            site.root = public.clone();
            site.php_version = Some("8.2".to_string());
            assert!(store.update(site));
        }
        let info = target_info(&state, Some(crate::constants::DEFAULT_SITE_ID), None).unwrap();
        assert_eq!(info.input_dir, public_str);
        assert_eq!(info.work_dir, root_c.to_string_lossy());
        assert!(info.dir_exists);
        assert!(info.has_composer_json);
        assert!(info.auto_located);
        // 站点首选 8.2 未安装 → 回退到已安装的 8.3
        assert_eq!(info.php_version.as_deref(), Some("8.3"));
        assert!(info.composer_installed);
        let _ = std::fs::remove_dir_all(&root);
    }
}
