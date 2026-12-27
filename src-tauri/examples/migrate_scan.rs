//! 调试用：打印本机扫描到的迁移环境（cargo run --example migrate_scan）。

fn main() {
    let envs = phpdevo_lib::migrate::scan(&[]);
    println!(
        "{}",
        serde_json::to_string_pretty(&envs).unwrap_or_else(|_| "[]".to_string())
    );
}
