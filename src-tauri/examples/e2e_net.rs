//! 下载/校验/嵌套解压端到端验证（需要网络；nssm 嵌套解压使用 .calib/nssm.nupkg）。
//! 运行：cargo run --example e2e_net

use std::path::PathBuf;

use phpdevo_lib::downloader::extract;
use phpdevo_lib::downloader::fetch;
use phpdevo_lib::downloader::manifest::Manifest;

fn check(cond: bool, msg: &str) {
    if !cond {
        eprintln!("[FAIL] {msg}");
        std::process::exit(1);
    }
    println!("[ OK ] {msg}");
}

fn main() {
    tauri::async_runtime::block_on(run());
}

async fn run() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let manifest =
        Manifest::parse(&std::fs::read_to_string(base.join("runtime-manifest.json")).unwrap())
            .unwrap();
    let client = fetch::build_client().unwrap();
    let work = base.join(".e2e-net-data");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();

    // 1) php-cgi-spawner：主地址 GitHub 不可达时自动回退 mirror，边下载边校验 SHA-256
    let entry = manifest.resolve("php-cgi-spawner", None).unwrap();
    let dest = work.join("spawner.exe.part");
    let mut calls = 0u32;
    let mut last_received = 0u64;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let hash = fetch::download_verified(
        &client,
        &entry.urls,
        entry.sha256.as_deref().unwrap(),
        &dest,
        &cancel,
        &mut |received, _total| {
            calls += 1;
            last_received = received;
        },
    )
    .await
    .expect("download spawner via mirrors");
    check(
        hash == entry.sha256.clone().unwrap(),
        "php-cgi-spawner 下载 SHA-256 校验通过（mirror 回退生效）",
    );
    check(
        dest.is_file() && dest.metadata().unwrap().len() == 5632,
        &format!(
            "下载产物大小正确（{} 字节，进度回调 {calls} 次，最终 received={last_received}）",
            dest.metadata().unwrap().len()
        ),
    );

    // 2) 篡改 SHA-256：必须失败且删除临时文件
    let bad_dest = work.join("bad.part");
    let err = fetch::download_verified(
        &client,
        &entry.urls,
        &"0".repeat(64),
        &bad_dest,
        &cancel,
        &mut |_, _| {},
    )
    .await;
    check(
        err.is_err() && !bad_dest.exists(),
        "SHA-256 不一致时安装失败且临时文件被清理",
    );

    // 3) composer sha256_url 动态获取
    let composer = manifest.resolve("composer", None).unwrap();
    let text = fetch::fetch_text(&client, composer.sha256_url.as_deref().unwrap())
        .await
        .expect("fetch composer sha256sum");
    let sha = text
        .split_whitespace()
        .find(|t| t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()));
    check(
        sha.is_some(),
        &format!("composer sha256_url 解析成功：{}", sha.unwrap_or("")),
    );

    // 4) 嵌套 zip：Chocolatey nupkg 内层 nssm zip（strip_dirs=1 → win64/nssm.exe）
    let nupkg = base.join(".calib").join("nssm.nupkg");
    if nupkg.is_file() {
        let nssm_entry = manifest.resolve("nssm", None).unwrap();
        let fb = nssm_entry.fallback.as_ref().unwrap();
        let actual = extract::sha256_file(&nupkg).unwrap();
        check(
            actual == fb.sha256.clone().unwrap(),
            "nssm Chocolatey 回退包 SHA-256 与 manifest 一致",
        );
        let out = work.join("nssm");
        extract::extract_nested_zip(
            &nupkg,
            fb.inner_zip.as_deref().unwrap(),
            &out,
            fb.strip_dirs,
        )
        .expect("extract nested nssm");
        check(
            out.join("win64").join("nssm.exe").is_file(),
            "嵌套解压得到 runtime/nssm/win64/nssm.exe",
        );
        check(
            out.join("win32").join("nssm.exe").is_file(),
            "嵌套解压保留 win32/nssm.exe",
        );
    } else {
        println!("[SKIP] 未找到 .calib/nssm.nupkg，跳过嵌套解压验证");
    }

    let _ = std::fs::remove_dir_all(&work);
    println!("\nNET E2E ALL PASSED");
}
