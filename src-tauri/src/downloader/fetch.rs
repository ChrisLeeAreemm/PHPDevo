//! 流式下载 + SHA-256 边写边算（8.10）。

use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};

use crate::error::AppError;

pub fn build_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .user_agent(format!("PHPDevo/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| AppError::runtime(format!("HTTP 客户端初始化失败：{e}")))
}

pub async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, AppError> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| AppError::runtime(format!("请求失败 {url}：{e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::runtime(format!(
            "请求失败 {url}：HTTP {}",
            resp.status()
        )));
    }
    resp.text()
        .await
        .map_err(|e| AppError::runtime(format!("读取响应失败 {url}：{e}")))
}

/// 流式下载（无预置哈希校验值，如 PECL Windows 构建 zip）：边写边回报进度；取消时清理临时文件。
/// 返回写入字节数；下载失败/中断/取消时删除 `dest` 并返回错误。
pub async fn download_stream<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut F,
) -> Result<u64, AppError>
where
    F: FnMut(u64, Option<u64>),
{
    use std::sync::atomic::Ordering;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::runtime(format!("下载失败 {url}：{e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::runtime(format!(
            "下载失败 {url}：HTTP {}",
            resp.status()
        )));
    }
    let total = resp.content_length();
    let mut file = match std::fs::File::create(dest) {
        Ok(f) => std::io::BufWriter::new(f),
        Err(e) => return Err(AppError::io(dest, e)),
    };
    let mut received = 0u64;
    let mut last_emit = Instant::now();
    let mut last_emit_bytes = 0u64;
    let mut stream = resp.bytes_stream();
    progress(0, total);
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = std::fs::remove_file(dest);
            return Err(AppError::Cancelled);
        }
        let next = match tokio::time::timeout(Duration::from_millis(250), stream.next()).await {
            Err(_) => continue,
            Ok(v) => v,
        };
        let chunk = match next {
            None => break,
            Some(Ok(c)) => c,
            Some(Err(e)) => {
                drop(file);
                let _ = std::fs::remove_file(dest);
                return Err(AppError::runtime(format!("下载中断 {url}：{e}")));
            }
        };
        if let Err(e) = std::io::Write::write_all(&mut file, &chunk) {
            drop(file);
            let _ = std::fs::remove_file(dest);
            return Err(AppError::io(dest, e));
        }
        received += chunk.len() as u64;
        if last_emit.elapsed() >= Duration::from_millis(200)
            || received - last_emit_bytes >= 1024 * 1024
        {
            progress(received, total);
            last_emit = Instant::now();
            last_emit_bytes = received;
        }
    }
    if cancel.load(Ordering::Relaxed) {
        drop(file);
        let _ = std::fs::remove_file(dest);
        return Err(AppError::Cancelled);
    }
    if let Err(e) = std::io::Write::flush(&mut file) {
        drop(file);
        let _ = std::fs::remove_file(dest);
        return Err(AppError::io(dest, e));
    }
    drop(file);
    progress(received, total);
    Ok(received)
}

/// 按顺序尝试 urls（首个成功即用），边下载边计算 SHA-256；不一致删除文件并报错。
/// `cancel` 置 true 时尽快中止（包括等待网络数据期间，最长 250ms 响应），清理临时文件并返回 `AppError::Cancelled`。
pub async fn download_verified<F>(
    client: &reqwest::Client,
    urls: &[String],
    expected_sha: &str,
    dest: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut F,
) -> Result<String, AppError>
where
    F: FnMut(u64, Option<u64>),
{
    use std::sync::atomic::Ordering;
    if urls.is_empty() {
        return Err(AppError::Manifest("没有可用的下载地址".into()));
    }
    let mut last_err: Option<AppError> = None;
    for url in urls {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::Cancelled);
        }
        let resp = match client.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(AppError::Cancelled);
                }
                last_err = Some(AppError::runtime(format!("下载失败 {url}：{e}")));
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = Some(AppError::runtime(format!(
                "下载失败 {url}：HTTP {}",
                resp.status()
            )));
            continue;
        }
        let total = resp.content_length();
        let mut hasher = Sha256::new();
        let mut file = match std::fs::File::create(dest) {
            Ok(f) => std::io::BufWriter::new(f),
            Err(e) => return Err(AppError::io(dest, e)),
        };
        let mut received = 0u64;
        let mut last_emit = Instant::now();
        let mut last_emit_bytes = 0u64;
        let mut stream = resp.bytes_stream();
        let mut stream_err: Option<String> = None;
        progress(0, total);
        loop {
            // 取消检查：即使网络停滞（stream.next 长期 pending）也能在约 250ms 内响应
            if cancel.load(Ordering::Relaxed) {
                drop(file);
                let _ = std::fs::remove_file(dest);
                return Err(AppError::Cancelled);
            }
            let next = match tokio::time::timeout(Duration::from_millis(250), stream.next()).await {
                Err(_) => continue,
                Ok(v) => v,
            };
            let chunk = match next {
                None => break,
                Some(Ok(c)) => c,
                Some(Err(e)) => {
                    stream_err = Some(format!("{e}"));
                    break;
                }
            };
            hasher.update(&chunk);
            if let Err(e) = std::io::Write::write_all(&mut file, &chunk) {
                return Err(AppError::io(dest, e));
            }
            received += chunk.len() as u64;
            if last_emit.elapsed() >= Duration::from_millis(200)
                || received - last_emit_bytes >= 1024 * 1024
            {
                progress(received, total);
                last_emit = Instant::now();
                last_emit_bytes = received;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = std::fs::remove_file(dest);
            return Err(AppError::Cancelled);
        }
        if let Some(e) = stream_err {
            drop(file);
            let _ = std::fs::remove_file(dest);
            last_err = Some(AppError::runtime(format!("下载中断 {url}：{e}")));
            continue;
        }
        if let Err(e) = std::io::Write::flush(&mut file) {
            return Err(AppError::io(dest, e));
        }
        drop(file);
        progress(received, total);
        let hash = format!("{:x}", hasher.finalize());
        if !hash.eq_ignore_ascii_case(expected_sha) {
            let _ = std::fs::remove_file(dest);
            return Err(AppError::Manifest(format!(
                "SHA-256 校验失败（{}）：期望 {}，实际 {hash}",
                url, expected_sha
            )));
        }
        return Ok(hash);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::Cancelled);
    }
    Err(last_err.unwrap_or_else(|| AppError::runtime("全部下载地址均不可用")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn download_verified_returns_cancelled_before_network_when_flag_set() {
        let cancel = AtomicBool::new(true);
        let client = build_client().unwrap();
        let dest = std::env::temp_dir().join("phpdevo-cancel-test.part");
        let _ = std::fs::remove_file(&dest);
        let res = tauri::async_runtime::block_on(download_verified(
            &client,
            &["http://127.0.0.1:9/should-not-connect".to_string()],
            &"0".repeat(64),
            &dest,
            &cancel,
            &mut |_, _| {},
        ));
        assert!(matches!(res, Err(AppError::Cancelled)), "got {res:?}");
        assert!(!dest.exists());
    }
}
