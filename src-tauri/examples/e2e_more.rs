//! Redis 与 MariaDB 端到端验证：配置渲染 → 启动 → ping / 建库 → 优雅停止。
//! 运行：cargo run --example e2e_more（需要 .calib/redis.zip、.calib/mariadb.zip）

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use phpdevo_lib::platform;
use phpdevo_lib::services::{mysql as db, redis as rd, DbEngine, StopStrategy};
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

#[allow(clippy::too_many_arguments)]
fn register(
    state: &AppState,
    id: ProcId,
    pid: u32,
    process: std::os::windows::io::OwnedHandle,
    job: Arc<phpdevo_lib::supervisor::job::JobHandle>,
    display: &str,
    stop: StopStrategy,
    timeout: Duration,
) {
    state.procs.lock().insert(
        id.clone(),
        ProcEntry {
            id,
            pid,
            process,
            job,
            started_at: SystemTime::now(),
            spec_display: display.to_string(),
            state: ProcState::Running,
            stop,
            stop_timeout: timeout,
        },
    );
}

fn main() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let calib = base.join(".calib");
    let root = base.join(".e2e-more-data");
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
    {
        let next = {
            let mut s = state.settings.write();
            s.redis_port = 36379;
            s.mariadb_port = 33307;
            s.clone()
        };
        state::atomic_write_json(&paths.settings_path(), &next).unwrap();
    }

    // ================= Redis =================
    let redis_dest = paths.runtime.join("redis");
    phpdevo_lib::downloader::extract::extract_zip(&calib.join("redis.zip"), &redis_dest, 1)
        .expect("redis zip");
    check(
        paths.redis_bin("redis-server.exe").is_file(),
        "redis-server.exe 解压到 runtime/redis/",
    );
    check(
        paths.redis_bin("redis-cli.exe").is_file(),
        "redis-cli.exe 存在",
    );
    {
        let mut inst = state.installed.write();
        inst.entry("redis".into()).or_default().insert(
            "8.12.2".into(),
            InstalledRecord {
                version: "8.12.2".into(),
                sha256: String::new(),
                installed_at: "e2e".into(),
                path: redis_dest.to_string_lossy().to_string(),
            },
        );
        state::save_installed(&paths, &inst).unwrap();
    }
    let rspec = rd::spec(&state).expect("redis spec");
    let conf = std::fs::read_to_string(paths.redis_conf()).unwrap();
    check(
        conf.contains("bind 127.0.0.1")
            && conf.contains("port 36379")
            && conf.contains("save \"\""),
        "redis.conf 绑定 127.0.0.1、端口 36379、默认不落盘",
    );
    check(
        matches!(rspec.stop, StopStrategy::RedisShutdown { .. }),
        "Redis 停止策略为 RedisShutdown（redis-cli shutdown nosave）",
    );
    let rproc = spawn_supervised(&rspec.spawn).expect("spawn redis-server");
    let rjob = Arc::new(rproc.job);
    register(
        &state,
        ProcId::Redis,
        rproc.pid,
        rproc.process,
        rjob.clone(),
        &rspec.display,
        rspec.stop.clone(),
        rspec.stop_timeout,
    );
    std::thread::sleep(Duration::from_millis(1500));
    let ping =
        platform::run_short(&paths.redis_bin("redis-cli.exe"), &["-p", "36379", "ping"]).unwrap();
    check(
        platform::output_text(&ping).trim() == "PONG",
        &format!("redis-cli ping => {}", platform::output_text(&ping)),
    );
    // 端口诊断：36379 属于 PHPDevo 托管
    let listeners = phpdevo_lib::ports::list_listeners(&state.job_handles()).unwrap();
    let hit = listeners.iter().find(|l| l.port == 36379);
    check(
        hit.map(|l| l.owner.managed).unwrap_or(false),
        "端口 36379 占用者 managed=true",
    );
    // 优雅停止
    if let StopStrategy::RedisShutdown { exe, port } = &rspec.stop {
        let out =
            platform::run_short(exe, &["-p", &port.to_string(), "shutdown", "nosave"]).unwrap();
        let _ = out;
    }
    let mut rexited = false;
    for _ in 0..50 {
        if !is_running(&state.procs.lock().get(&ProcId::Redis).unwrap().process) {
            rexited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    check(rexited, "redis-server 优雅退出（shutdown nosave）");
    let _ = rjob.terminate_all(0);
    state.procs.lock().remove(&ProcId::Redis);
    std::thread::sleep(Duration::from_millis(300));
    let after = phpdevo_lib::ports::list_listeners(&state.job_handles()).unwrap();
    check(
        after.iter().all(|l| l.port != 36379),
        "Redis 停止后端口 36379 释放",
    );

    // ================= MariaDB =================
    let maria_dest = paths.runtime.join("mariadb");
    phpdevo_lib::downloader::extract::extract_zip(&calib.join("mariadb.zip"), &maria_dest, 1)
        .expect("mariadb zip");
    check(
        paths.mariadb_bin("mariadbd.exe").is_file() || paths.mariadb_bin("mysqld.exe").is_file(),
        "MariaDB 服务端可执行文件存在",
    );
    check(
        paths.mariadb_bin("mariadb-install-db.exe").is_file(),
        "mariadb-install-db.exe 存在",
    );
    {
        let mut inst = state.installed.write();
        inst.entry("mariadb".into()).or_default().insert(
            "11.8.10".into(),
            InstalledRecord {
                version: "11.8.10".into(),
                sha256: String::new(),
                installed_at: "e2e".into(),
                path: maria_dest.to_string_lossy().to_string(),
            },
        );
        state::save_installed(&paths, &inst).unwrap();
    }
    db::prepare(&state, DbEngine::MariaDb).expect("prepare mariadb");
    check(
        db::is_initialized(&db::data_dir(&paths, DbEngine::MariaDb)),
        "MariaDB 首次初始化完成（mariadb-install-db）",
    );
    let mspec = db::spec(&state, DbEngine::MariaDb).expect("mariadb spec");
    let mproc = spawn_supervised(&mspec.spawn).expect("spawn mariadbd");
    let mwait = mproc.process.try_clone().unwrap();
    let mjob = Arc::new(mproc.job);
    register(
        &state,
        ProcId::MariaDb,
        mproc.pid,
        mproc.process,
        mjob.clone(),
        &mspec.display,
        mspec.stop.clone(),
        mspec.stop_timeout,
    );
    db::ensure_root_password(&state, DbEngine::MariaDb).expect("set mariadb root password");
    let admin = phpdevo_lib::services::mariadb_admin_exe(&paths);
    let ping = platform::run_short(
        &admin,
        &["-h127.0.0.1", "-P33307", "-uroot", "-proot", "ping"],
    )
    .unwrap();
    check(
        platform::output_text(&ping)
            .to_lowercase()
            .contains("alive"),
        &format!(
            "mariadb-admin ping（root/root）=> {}",
            platform::output_text(&ping).lines().last().unwrap_or("")
        ),
    );
    db::create_database(&state, DbEngine::MariaDb, "phpdevo_maria")
        .expect("create database on mariadb");
    check(true, "MariaDB 建库 phpdevo_maria 成功");
    if let StopStrategy::DbShutdown { exe, args, env } = &mspec.stop {
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let out =
            platform::run_capture_with_env(exe, &os_args, env, Duration::from_secs(20)).unwrap();
        check(out.status.success(), "mariadb-admin shutdown 返回成功");
    }
    let mut mexited = false;
    for _ in 0..100 {
        if !is_running(&mwait) {
            mexited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    check(mexited, "mariadbd 优雅退出");
    let _ = mjob.terminate_all(0);
    state.procs.lock().remove(&ProcId::MariaDb);
    let log = std::fs::read_to_string(paths.logs.join("mariadb.stderr.log")).unwrap_or_default();
    check(
        log.contains("Shutdown complete") || log.contains("shutdown"),
        "logs/mariadb.stderr.log 含关闭完成日志",
    );

    let _ = std::fs::remove_dir_all(&root);
    println!("\nREDIS + MARIADB E2E ALL PASSED");
}
