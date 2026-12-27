fn main() {
    // 默认管理员启动：嵌入 requireAdministrator 清单（清单同时保留 Common-Controls v6 依赖）。
    let windows =
        tauri_build::WindowsAttributes::new().app_manifest(include_str!("phpdevo.manifest"));
    let attrs = tauri_build::Attributes::new().windows_attributes(windows);
    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
