// PHPDevo 入口：`--elevated` 分流必须在 Tauri 初始化之前（否则会被 single-instance 插件转交给已运行的主实例）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("PHPDevo only supports Windows 10/11 x64");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--elevated") {
        std::process::exit(phpdevo_lib::elevated::run_helper(&args[i + 1..]));
    }
    phpdevo_lib::run()
}
