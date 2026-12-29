//! MySQL 端到端验证：首次初始化（--initialize-insecure）→ 启动 → 设置 root 密码 → 建库 → 优雅关闭。
//! 运行：cargo run --example e2e_db（需要 .calib/mysql.zip）

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;

use phpdevo_lib::platform;
use phpdevo_lib::services::{mysql as db, DbEngine, StopStrategy};
use phpdevo_lib::state::{self, AppState, DataRootMode, InstalledRecord, Paths};
use phpdevo_lib::supervisor::monitor::{ProcEntry, ProcState};
use phpdevo_lib::supervisor::spawn::{is_running, spawn_supervised};
use phpdevo_lib::supervisor::ProcId;

fn check(cond: bool, msg: &str) {
    if !cond {
        eprintln!("[FAIL] {msg}");
        std::process::exit(1);
    }
    println!("[ OK ] {msg}");
}

fn main() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let calib = base.join(".calib");
    let root = base.join(".e2e-db-data");
    let _ = std::fs::remove_dir_all(&root);
    let paths = Paths::from_root(root.clone());
    phpdevo_lib::supervisor::ensure_dirs(&paths).unwrap();
    let manifest_text = std::fs::read_to_string(base.join("runtime-manifest.json")).unwrap();
    let state = AppState::init(
        paths.clone(),
        DataRootMode::Portable,
        std::env::current_exe().unwrap(),
        &manifest_text,
    )
    .unwrap();
    // 使用非默认端口，避免与本机已有 MySQL 冲突
    {
        let next = {
            let mut s = state.settings.write();
            s.mysql_port = 33306;
            s.clone()
        };
        state::atomic_write_json(&paths.settings_path(), &next).unwrap();
    }

    let mysql_dest = paths.runtime.join("mysql");
    phpdevo_lib::downloader::extract::extract_zip(&calib.join("mysql.zip"), &mysql_dest, 1)
        .expect("mysql zip");
    {
        let mut inst = state.installed.write();
        inst.entry("mysql".into()).or_default().insert(
            "8.4.13.1".into(),
            InstalledRecord {
                version: "8.4.13.1".into(),
                sha256: String::new(),
                installed_at: "e2e".into(),
                path: mysql_dest.to_string_lossy().to_string(),
            },
        );
        state::save_installed(&paths, &inst).unwrap();
    }

    // 1) 首次初始化
    let t0 = std::time::Instant::now();
    db::prepare(&state, DbEngine::Mysql).expect("prepare/initialize mysql");
    check(
        db::is_initialized(&db::data_dir(&paths, DbEngine::Mysql)),
        &format!(
            "首次初始化完成（--initialize-insecure，耗时 {:.1}s）",
            t0.elapsed().as_secs_f32()
        ),
    );
    let ini = std::fs::read_to_string(paths.mysql_ini()).unwrap();
    check(
        ini.contains("port=33306") && ini.contains("bind-address=127.0.0.1"),
        "my.ini 端口 33306 且仅绑定 127.0.0.1",
    );

    // 2) 启动（ServiceSpec）
    let spec = db::spec(&state, DbEngine::Mysql).expect("mysql spec");
    check(
        matches!(spec.stop, StopStrategy::DbShutdown { .. }),
        "MySQL 停止策略为 DbShutdown（mysqladmin shutdown）",
    );
    check(
        spec.stop_timeout == Duration::from_secs(15),
        "MySQL 停止超时 15s",
    );
    let proc = spawn_supervised(&spec.spawn).expect("spawn mysqld");
    let wait_handle = proc.process.try_clone().unwrap();
    let job = Arc::new(proc.job);
    // 模拟 supervisor 登记（create_database 会检查服务是否在运行）
    state.procs.lock().insert(
        ProcId::Mysql,
        ProcEntry {
            id: ProcId::Mysql,
            pid: proc.pid,
            process: proc.process,
            job: job.clone(),
            started_at: SystemTime::now(),
            spec_display: spec.display.clone(),
            state: ProcState::Running,
            stop: spec.stop.clone(),
            stop_timeout: spec.stop_timeout,
        },
    );

    // 3) 设置 root 密码（首次启动后）
    db::ensure_root_password(&state, DbEngine::Mysql).expect("set root password");
    let ping = platform::run_short(
        &paths.mysql_bin("mysqladmin.exe"),
        &["-h127.0.0.1", "-P33306", "-uroot", "-proot", "ping"],
    )
    .unwrap();
    let ping_text = platform::output_text(&ping);
    check(
        ping_text.contains("mysqld is alive"),
        &format!("mysqladmin ping（root/root）=> {ping_text}"),
    );

    let stderr_log =
        std::fs::read_to_string(paths.logs.join("mysql.stderr.log")).unwrap_or_default();
    check(
        stderr_log.contains("ready for connections"),
        "logs/mysql.stderr.log 含 ready for connections",
    );

    // 4) 建库（名称校验 + 参数数组）
    db::create_database(&state, DbEngine::Mysql, "phpdevo_test").expect("create database");
    let bad = db::create_database(&state, DbEngine::Mysql, "bad-name;drop");
    check(bad.is_err(), "非法数据库名被拒绝");
    let show = platform::run_short(
        &paths.mysql_bin("mysql.exe"),
        &[
            "-h127.0.0.1",
            "-P33306",
            "-uroot",
            "-proot",
            "-N",
            "-e",
            "SHOW DATABASES LIKE 'phpdevo_test';",
        ],
    )
    .unwrap();
    check(
        platform::output_text(&show).contains("phpdevo_test"),
        "数据库 phpdevo_test 创建成功",
    );

    // 5) 优雅关闭（与 StopStrategy::DbShutdown 一致）
    if let StopStrategy::DbShutdown { exe, args, env } = &spec.stop {
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let out =
            platform::run_capture_with_env(exe, &os_args, env, Duration::from_secs(20)).unwrap();
        check(out.status.success(), "mysqladmin shutdown 返回成功");
    }
    let mut exited = false;
    for _ in 0..100 {
        if !is_running(&wait_handle) {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    check(exited, "mysqld 优雅退出");
    let _ = job.terminate_all(0);
    state.procs.lock().remove(&ProcId::Mysql);
    std::thread::sleep(Duration::from_millis(300));
    let stderr_log2 =
        std::fs::read_to_string(paths.logs.join("mysql.stderr.log")).unwrap_or_default();
    check(
        stderr_log2.contains("Shutdown complete"),
        "logs/mysql.stderr.log 含 Shutdown complete",
    );

    // 6) 数据目录保留：再次启动不需要重新初始化
    check(
        db::is_initialized(&db::data_dir(&paths, DbEngine::Mysql)),
        "数据目录保持已初始化状态",
    );

    let _ = std::fs::remove_dir_all(&root);
    println!("\nMYSQL E2E ALL PASSED");
}
