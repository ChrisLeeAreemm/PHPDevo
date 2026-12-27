//! 配置渲染：Tera 模板内嵌（include_str!），生成物统一写入 `<ROOT>/config` 与引擎运行前缀。

pub mod render;

pub use render::*;

/// 内嵌 CA 证书包（curl.se 官方 cacert.pem）：供 PHP curl/openssl 校验 HTTPS 证书（Composer 必需）。
const CA_BUNDLE_PEM: &str = include_str!("cacert.pem");

/// 确保 `<ROOT>/config/certs/cacert.pem` 存在且为最新内容，返回其路径。
pub fn ensure_ca_bundle(
    paths: &crate::state::Paths,
) -> Result<std::path::PathBuf, crate::error::AppError> {
    let path = paths.config.join("certs").join("cacert.pem");
    if let Ok(old) = std::fs::read_to_string(&path) {
        if old == CA_BUNDLE_PEM {
            return Ok(path);
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::error::AppError::io(parent, e))?;
    }
    std::fs::write(&path, CA_BUNDLE_PEM).map_err(|e| crate::error::AppError::io(&path, e))?;
    Ok(path)
}
