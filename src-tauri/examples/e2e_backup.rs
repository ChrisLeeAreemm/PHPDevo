//! B3 备份/恢复端到端验证（真实 MySQL 8.4）：建库写数据 → 备份 zip → 篡改站点/设置/数据库 →
//! 解包恢复 → 校验配置与数据库数据回放一致。
//!
//! 运行：cargo run --example e2e_backup（需要 .calib/mysql.zip）

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use phpdevo_lib::backup;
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

fn os_args(args: &[&str]) -> Vec<std::ffi::OsString> {
    args.iter().map(std::ffi::OsString::from).collect()
}

fn main() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let calib = base.join(".calib");
    let root = base.join(".e2e-backup-data");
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
        let mut s = state.settings.write();
        s.mysql_port = 33306;
    }
    state::atomic_write_json(&paths.settings_path(), &*state.settings.read()).unwrap();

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

    // 1) 启动真实 MySQL
    db::prepare(&state, DbEngine::Mysql).expect("prepare/initialize mysql");
    let spec = db::spec(&state, DbEngine::Mysql).expect("mysql spec");
    let proc = spawn_supervised(&spec.spawn).expect("spawn mysqld");
    let wait_handle = proc.process.try_clone().unwrap();
    let job = Arc::new(proc.job);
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
    db::ensure_root_password(&state, DbEngine::Mysql).expect("set root password");

    let conn = backup::db_conn(&state, DbEngine::Mysql)
        .expect("db_conn")
        .expect("mysql installed");
    check(conn.port == 33306, "db_conn 使用当前设置端口 33306");
    let mut ready = false;
    for _ in 0..60 {
        if backup::ping(&conn) {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    check(ready, "MySQL 就绪（SELECT 1）");

    // 2) 建库建表写入数据（含中文）
    db::create_database(&state, DbEngine::Mysql, "b3_demo").expect("create database");
    let sql = r#"CREATE TABLE b3_demo.items (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(64) NOT NULL, note VARCHAR(255)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
INSERT INTO b3_demo.items (name, note) VALUES ('首页','中文内容'),('search','quote''s value');
CREATE VIEW b3_demo.v_items AS SELECT id, name FROM b3_demo.items;"#;
    let out = platform::run_capture(
        &paths.mysql_bin("mysql.exe"),
        &os_args(&[
            "-h127.0.0.1",
            "-P33306",
            "-uroot",
            "-proot",
            "--default-character-set=utf8mb4",
            "-e",
            sql,
        ]),
        Duration::from_secs(30),
    )
    .expect("seed sql");
    check(out.status.success(), "写入测试表与视图成功");

    // 3) 备份（含数据库导出）
    // 补一份自定义站点与配置，用于验证文件恢复
    let demo_conf = paths
        .config
        .join("nginx")
        .join("conf.d")
        .join("sites")
        .join("b3-demo.conf");
    std::fs::create_dir_all(demo_conf.parent().unwrap()).unwrap();
    std::fs::write(&demo_conf, "# b3-demo vhost").unwrap();
    {
        let mut store = state.sites.write();
        let mut site = store
            .list()
            .iter()
            .find(|x| x.id == "default")
            .cloned()
            .expect("default site");
        site.id = "b3-demo".into();
        site.name = "B3 演示".into();
        site.hosts = vec!["b3-demo.test".into()];
        store.insert(site);
        store.save(&paths.sites_path()).unwrap();
    }

    let zip_path = backup::next_backup_path(&state, backup::KIND_MANUAL).expect("backup path");
    let mut phases: Vec<String> = Vec::new();
    let manifest = backup::create_archive(
        &state,
        &zip_path,
        backup::ArchiveMeta {
            kind: backup::KIND_MANUAL.into(),
            notes: vec!["e2e".into()],
        },
        std::slice::from_ref(&conn),
        &backup::BackupOptions::default(),
        &mut |p| {
            if phases.last() != Some(&p.phase) {
                phases.push(p.phase.clone());
            }
            println!(
                "       进度 [{}] {} {}%",
                p.phase,
                p.message,
                p.percent.unwrap_or(0)
            );
        },
    )
    .expect("create archive");
    check(zip_path.is_file(), "备份 zip 已生成");
    check(
        manifest.databases.len() == 1
            && manifest.databases[0].name == "b3_demo"
            && manifest.databases[0].bytes > 0,
        "manifest 记录 1 个数据库（b3_demo）及导出字节数",
    );
    check(
        manifest.site_ids.contains(&"b3-demo".to_string()),
        "manifest 包含备份时的站点列表",
    );
    check(
        phases.iter().any(|p| p == "dumping"),
        "备份过程推送 dumping 进度",
    );

    let inspect = backup::inspect_backup(&zip_path).expect("inspect");
    check(
        inspect.databases.len() == 1 && inspect.databases[0].name == "b3_demo",
        "inspect 列出待恢复数据库",
    );
    check(
        inspect.sites.iter().any(|s| s.id == "b3-demo"),
        "inspect 列出租站点",
    );
    // 确认 zip 内 SQL 自带 CREATE DATABASE（--databases 导出的关键特征）
    {
        use std::io::Read;
        let f = std::fs::File::open(&zip_path).unwrap();
        let mut zip = zip::ZipArchive::new(f).unwrap();
        let mut dump = String::new();
        zip.by_name("databases/mysql/b3_demo.sql")
            .expect("dump entry exists")
            .read_to_string(&mut dump)
            .unwrap();
        check(
            dump.contains("CREATE DATABASE")
                && dump.contains("`b3_demo`")
                && dump.contains("USE `b3_demo`")
                && dump.contains("CREATE TABLE `items`")
                && dump.contains("`v_items`"),
            "导出 SQL 自带 CREATE DATABASE / USE、表与视图定义",
        );
    }

    // 4) 篡改当前环境：删库建同名干扰表、改设置端口、删站点、改配置
    let out = platform::run_capture(
        &paths.mysql_bin("mysql.exe"),
        &os_args(&[
            "-h127.0.0.1",
            "-P33306",
            "-uroot",
            "-proot",
            "-e",
            "DROP DATABASE b3_demo; CREATE DATABASE b3_demo; CREATE TABLE b3_demo.junk (id INT);",
        ]),
        Duration::from_secs(30),
    )
    .expect("mutate db");
    check(out.status.success(), "构造当前库为同名干扰数据");
    {
        let mut s = state.settings.write();
        s.mysql_port = 33307;
    }
    state::atomic_write_json(&paths.settings_path(), &*state.settings.read()).unwrap();
    {
        let mut store = state.sites.write();
        store.remove("b3-demo");
        store.save(&paths.sites_path()).unwrap();
    }
    std::fs::write(&demo_conf, "# mutated").unwrap();

    // 5) 解包 + 恢复文件 + 导入数据库
    let extract_dir = paths.cache.join("restore-e2e");
    let extracted = backup::extract_backup(&zip_path, &extract_dir).expect("extract");
    check(extracted >= 4, "安全解包得到配置/清单/导出文件");
    let info = backup::apply_restored_state(&state, &extract_dir).expect("apply restored state");
    check(
        info.settings_restored && info.sites_restored,
        "设置与站点恢复",
    );
    check(
        state.settings.read().mysql_port == 33306,
        "设置恢复（mysql_port 回到 33306）",
    );
    check(
        state.sites.read().get("b3-demo").is_some(),
        "站点列表恢复（b3-demo 回归）",
    );
    check(
        std::fs::read_to_string(&demo_conf).unwrap() == "# b3-demo vhost",
        "配置文件恢复",
    );
    let conn2 = backup::db_conn(&state, DbEngine::Mysql)
        .expect("db_conn after restore")
        .expect("mysql installed");
    check(conn2.port == 33306, "恢复后连接信息使用恢复的设置");

    let dump_file = backup::dump_entry_path(&extract_dir, "mysql", "b3_demo");
    let mut byte_events = 0usize;
    backup::import_database(&conn2, "b3_demo", &dump_file, &mut |_d, _t| {
        byte_events += 1;
    })
    .expect("import database");
    check(byte_events > 0, "数据库导入推送字节进度");

    // 6) 校验恢复后的数据库内容
    let q = |sql: &str| -> String {
        let o = platform::run_capture(
            &paths.mysql_bin("mysql.exe"),
            &os_args(&[
                "-h127.0.0.1",
                "-P33306",
                "-uroot",
                "-proot",
                "--default-character-set=utf8mb4",
                "-N",
                "-B",
                "-e",
                sql,
            ]),
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(o.status.success(), "query failed: {sql}");
        String::from_utf8_lossy(&o.stdout)
            .replace("\r\n", "\n")
            .trim()
            .to_string()
    };
    let tables = q("SHOW TABLES FROM b3_demo");
    let count = q("SELECT COUNT(*) FROM b3_demo.items");
    let note1 = q("SELECT note FROM b3_demo.items WHERE id=1");
    let note2 = q("SELECT note FROM b3_demo.items WHERE id=2");
    println!("       tables=[{tables}] count=[{count}] note1=[{note1}] note2=[{note2}]");
    check(
        tables == "items\nv_items",
        "干扰表 junk 已被清除，表与视图恢复",
    );
    check(count == "2", "行数恢复为 2");
    check(note1 == "中文内容", "中文内容一致");
    check(note2 == "quote's value", "特殊字符内容一致");
    let listed = backup::list_databases(&conn2).expect("list dbs");
    check(
        listed.contains(&"b3_demo".to_string())
            && !listed.iter().any(|n| backup::is_system_database(n)),
        "list_databases 过滤系统库并包含 b3_demo",
    );

    // 7) 清理：优雅关闭 mysqld
    if let StopStrategy::DbShutdown { exe, args, env } = &spec.stop {
        let os_args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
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

    let _ = std::fs::remove_dir_all(&root);
    println!("\nBACKUP E2E ALL PASSED");
}
