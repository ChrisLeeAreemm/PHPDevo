//! 端到端验证：真实 nginx / Apache / PHP 8.3 / php-cgi-spawner 启动站点并访问 phpinfo。
//! 运行：cargo run --example e2e（需要 .calib 下已下载 nginx.zip / apache.zip / php-8.3.38.zip / spawner.exe；
//! 可用环境变量 PHPDEVO_E2E_CALIB 指定压缩包目录；数据目录为仓库下 .e2e-data，结束后自动清理）

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use phpdevo_lib::engine::EngineKind;
use phpdevo_lib::platform;
use phpdevo_lib::ports;
use phpdevo_lib::services;
use phpdevo_lib::state::{self, AppState, DataRootMode, InstalledRecord, Paths};
use phpdevo_lib::supervisor::spawn::{is_running, spawn_supervised};

fn check(cond: bool, msg: &str) {
    if !cond {
        eprintln!("[FAIL] {msg}");
        std::process::exit(1);
    }
    println!("[ OK ] {msg}");
}

fn curl(url: &str, host: &str) -> String {
    let out = platform::run_short(
        Path::new("curl.exe"),
        &["-s", "-H", &format!("Host: {host}"), url],
    )
    .expect("curl");
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn main() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let root = base.join(".e2e-data");
    let _ = std::fs::remove_dir_all(&root);
    let calib = match std::env::var("PHPDEVO_E2E_CALIB") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => base.join(".calib"),
    };
    let paths = Paths::from_root(root.clone());
    phpdevo_lib::supervisor::ensure_dirs(&paths).expect("dirs");
    let manifest_text = std::fs::read_to_string(base.join("runtime-manifest.json")).unwrap();
    let state = AppState::init(
        paths.clone(),
        DataRootMode::Portable,
        std::env::current_exe().unwrap(),
        &manifest_text,
    )
    .expect("AppState::init");

    // 设置引擎端口为 8088（避免与机器上已有 80 监听冲突）
    {
        let next = {
            let mut s = state.settings.write();
            s.engine_http_port = 8088;
            s.default_php = "8.3".to_string();
            s.clone()
        };
        state::atomic_write_json(&paths.settings_path(), &next).unwrap();
    }
    phpdevo_lib::sites::sync_listen_ports(&state).unwrap();
    check(
        state.sites.read().get("default").is_some(),
        "内置默认站点已创建",
    );
    check(
        state.sites.read().get("__adminer").is_none()
            && state.sites.read().get("__phpmyadmin").is_none(),
        "旧内置 Adminer 不再创建，phpMyAdmin 按需安装后才创建站点",
    );

    // 解压运行时（模拟 runtime_import_local 的产物）
    let nginx_dest = paths.runtime.join("nginx");
    let apache_dest = paths.runtime.join("apache");
    let php_dest = paths.php_dir("8.3");
    phpdevo_lib::downloader::extract::extract_zip(&calib.join("nginx.zip"), &nginx_dest, 1)
        .expect("nginx zip");
    phpdevo_lib::downloader::extract::extract_zip(&calib.join("apache.zip"), &apache_dest, 1)
        .expect("apache zip");
    phpdevo_lib::downloader::extract::extract_zip(&calib.join("php-8.3.38.zip"), &php_dest, 0)
        .expect("php zip");
    std::fs::create_dir_all(paths.runtime.join("php-cgi-spawner")).unwrap();
    std::fs::copy(calib.join("spawner.exe"), paths.spawner_exe()).unwrap();
    {
        let mut inst = state.installed.write();
        let rec = |v: &str, p: &Path| InstalledRecord {
            version: v.to_string(),
            sha256: String::new(),
            installed_at: "e2e".to_string(),
            path: p.to_string_lossy().to_string(),
        };
        inst.entry("nginx".into())
            .or_default()
            .insert("1.30.3".into(), rec("1.30.3", &nginx_dest));
        inst.entry("apache".into())
            .or_default()
            .insert("2.4.72".into(), rec("2.4.72", &apache_dest));
        inst.entry("php".into())
            .or_default()
            .insert("8.3".into(), rec("8.3.38", &php_dest));
        inst.entry("php-cgi-spawner".into())
            .or_default()
            .insert("1.1.23".into(), rec("1.1.23", &paths.spawner_exe()));
        state::save_installed(&paths, &inst).unwrap();
    }

    // 1) php.ini 生成 + 模块检查
    services::php_fcgi::write_ini_files(&state, "8.3").expect("write php.ini");
    let ini = paths.php_ini("8.3");
    let ini_text = std::fs::read_to_string(&ini).unwrap();
    check(
        ini_text.contains("cgi.force_redirect = 0"),
        "php.ini 含 cgi.force_redirect = 0",
    );
    check(
        ini_text.contains(&format!(
            "extension_dir = \"{}/runtime/php/8.3/ext\"",
            paths.root.to_string_lossy().replace('\\', "/")
        )),
        "php.ini extension_dir 为绝对路径",
    );
    let out = platform::run_short(&paths.php_exe("8.3"), &["-c", &ini.to_string_lossy(), "-m"])
        .expect("php -m");
    let mods = platform::output_text(&out).to_lowercase();
    check(out.status.success(), "php.exe -c php.ini -m 执行成功");
    for m in [
        "curl",
        "fileinfo",
        "gd",
        "mbstring",
        "mysqli",
        "pdo_mysql",
        "zip",
    ] {
        check(
            mods.split_whitespace().any(|x| x == m),
            &format!("php.ini 已启用扩展 {m}"),
        );
    }
    check(
        mods.contains("zend opcache") || mods.contains("opcache"),
        "opcache 已加载",
    );
    let ver_out = platform::run_short(&paths.php_exe("8.3"), &["-v"]).unwrap();
    check(
        platform::output_text(&ver_out).contains("8.3.38"),
        "PHP 版本为 8.3.38",
    );

    // 2) Nginx + PHP 池
    services::render_engine(&state, EngineKind::Nginx).expect("render nginx");
    let conf =
        std::fs::read_to_string(paths.nginx_prefix().join("conf").join("nginx.conf")).unwrap();
    check(
        conf.contains("include conf.d/sites/*.conf;"),
        "nginx.conf 含 include conf.d/sites/*.conf",
    );
    let site_conf = std::fs::read_to_string(
        paths
            .nginx_prefix()
            .join("conf")
            .join("conf.d")
            .join("sites")
            .join("default.conf"),
    )
    .unwrap();
    check(
        site_conf.contains("include conf.d/php/enable-php-83.conf;"),
        "vhost 通过 include enable-php-83.conf 选择版本（未写死 fastcgi_pass）",
    );
    check(
        !site_conf.contains("fastcgi_pass"),
        "vhost 未写死 fastcgi_pass",
    );
    let (ok, out) = services::nginx::test_config(&state);
    check(
        ok,
        &format!("nginx -t 通过：{}", out.lines().last().unwrap_or("")),
    );

    let pool_spec = services::php_fcgi::spec(&state, "8.3").expect("pool spec");
    let pool = spawn_supervised(&pool_spec.spawn).expect("spawn php-cgi-spawner");
    let pool_job = Arc::new(pool.job);
    let nginx_spec = services::nginx::spec(&state).expect("nginx spec");
    let ngx = spawn_supervised(&nginx_spec.spawn).expect("spawn nginx");
    let ngx_job = Arc::new(ngx.job);
    std::thread::sleep(Duration::from_millis(2500));
    check(is_running(&ngx.process), "nginx master 进程在运行");

    // 3) 访问默认站点 phpinfo
    let body = curl("http://127.0.0.1:8088/index.php", "phpdevo.test");
    check(
        body.contains("PHP Version 8.3.38"),
        &format!("Nginx 站点返回 PHP Version 8.3.38（{} 字节）", body.len()),
    );
    check(
        body.to_lowercase().contains("cgi/fastcgi"),
        "Nginx 站点 Server API 为 CGI/FastCGI",
    );

    // 4) 端口诊断：8088 / 9083 为 PHPDevo 管理（含 nginx worker 孙进程识别）
    let jobs = vec![ngx_job.clone(), pool_job.clone()];
    let listeners = ports::list_listeners(&jobs).expect("list_listeners");
    let l8088 = listeners
        .iter()
        .find(|l| l.port == 8088)
        .expect("8088 listener");
    let l9083 = listeners
        .iter()
        .find(|l| l.port == 9083)
        .expect("9083 listener");
    check(
        l8088.owner.managed,
        &format!(
            "端口 8088 占用者 {} (PID {}) managed=true",
            l8088.owner.process_name, l8088.owner.pid
        ),
    );
    check(
        l9083.owner.managed,
        &format!(
            "端口 9083 占用者 {} (PID {}) managed=true",
            l9083.owner.process_name, l9083.owner.pid
        ),
    );
    let req = vec![ports::RequiredPort {
        component: "engine".into(),
        port: 8088,
    }];
    let diags = ports::diagnose_with(&listeners, &req);
    check(
        diags.len() == 1 && diags[0].kind == "managed",
        "端口诊断对托管端口返回 managed 文案",
    );

    // 5) 优雅停止 nginx（-p prefix -s quit）后端口释放
    let prefix = services::with_trailing_sep(&paths.nginx_prefix());
    let q = platform::run_short(&paths.nginx_exe(), &["-p", &prefix, "-s", "quit"]).unwrap();
    check(q.status.success(), "nginx -s quit 返回 0");
    let mut exited = false;
    for _ in 0..60 {
        if !is_running(&ngx.process) {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    check(
        exited,
        "nginx 在 6 秒内优雅退出（master 与 worker 全部退出）",
    );
    let _ = ngx_job.terminate_all(0);
    let _ = pool_job.terminate_all(0);
    std::thread::sleep(Duration::from_millis(800));
    let after = ports::list_listeners(&[]).unwrap();
    check(
        after.iter().all(|l| l.port != 8088 && l.port != 9083),
        "停止后 8088 / 9083 端口已释放",
    );

    // 6) 切换引擎到 Apache：渲染 + httpd -t + 访问 phpinfo
    services::render_engine(&state, EngineKind::Apache).expect("render apache");
    let httpd_conf = std::fs::read_to_string(paths.apache_conf()).unwrap();
    check(
        httpd_conf.contains("Define SRVROOT"),
        "httpd.conf 含 Define SRVROOT",
    );
    check(
        httpd_conf.contains("LoadModule proxy_fcgi_module modules/mod_proxy_fcgi.so"),
        "httpd.conf 启用 mod_proxy_fcgi",
    );
    check(httpd_conf.contains("Listen 8088"), "httpd.conf Listen 8088");
    let vhosts = std::fs::read_to_string(paths.apache_vhosts()).unwrap();
    check(
        vhosts.contains("SetHandler \"proxy:fcgi://127.0.0.1:9083/\"")
            && vhosts.contains("ProxyFCGISetEnvIf \"true\" SCRIPT_FILENAME \"%{DOCUMENT_ROOT}%{reqenv:SCRIPT_NAME}\""),
        "Apache vhost 使用 proxy:fcgi://127.0.0.1:9083/ + ProxyFCGISetEnvIf 还原 SCRIPT_FILENAME",
    );
    let (ok, out) = services::apache::test_config(&state);
    check(
        ok,
        &format!("httpd -t 通过：{}", out.lines().last().unwrap_or("")),
    );

    let pool2 = spawn_supervised(&pool_spec.spawn).expect("spawn php-cgi-spawner #2");
    let apache_spec = services::apache::spec(&state).expect("apache spec");
    let apa = spawn_supervised(&apache_spec.spawn).expect("spawn httpd");
    std::thread::sleep(Duration::from_millis(2500));
    check(is_running(&apa.process), "httpd 进程在运行");
    let body2 = curl("http://127.0.0.1:8088/index.php", "phpdevo.test");
    if !body2.contains("PHP Version 8.3.38") {
        println!(
            "---- Apache body ({}) ----\n{}\n----",
            body2.len(),
            body2.chars().take(600).collect::<String>()
        );
        let errlog = paths.apache_logs().join("error.log");
        if let Ok(t) = std::fs::read_to_string(&errlog) {
            println!(
                "---- apache error.log ----\n{}",
                t.chars()
                    .rev()
                    .take(1500)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
        }
    }
    check(
        body2.contains("PHP Version 8.3.38"),
        &format!("Apache 站点返回 PHP Version 8.3.38（{} 字节）", body2.len()),
    );
    check(
        body2.to_lowercase().contains("cgi/fastcgi"),
        "Apache 站点 Server API 为 CGI/FastCGI",
    );
    check(
        body2.contains("Apache") || body2.to_lowercase().contains("apache"),
        "响应来自 Apache（phpinfo 中 SERVER_SOFTWARE 含 Apache）",
    );
    let _ = apa.job.terminate_all(0);
    let _ = pool2.job.terminate_all(0);
    std::thread::sleep(Duration::from_millis(500));

    // 7) 停止后无残留
    let after2 = ports::list_listeners(&[]).unwrap();
    check(
        after2.iter().all(|l| l.port != 8088 && l.port != 9083),
        "Apache 停止后端口全部释放",
    );

    let _ = std::fs::remove_dir_all(&root);
    println!("\nE2E ALL PASSED");
}
