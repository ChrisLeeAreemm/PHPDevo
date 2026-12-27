//! 日志：句柄直写日志文件 + tail 读取 + 路径白名单校验（8.9）。

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::models::LogFile;
use crate::state::AppState;

/// 读取文件末尾 max_bytes 字节（不整文件读入内存），丢弃首个可能被截断的半行。
pub fn tail(path: &Path, max_bytes: u32) -> Result<String, AppError> {
    let mut f = std::fs::File::open(path).map_err(|e| AppError::io(path, e))?;
    let len = f.metadata().map_err(|e| AppError::io(path, e))?.len();
    let max = (max_bytes as u64).max(1);
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start))
        .map_err(|e| AppError::io(path, e))?;
    let mut reader = BufReader::new(f);
    if start > 0 {
        // 丢弃首个可能被截断的半行
        let mut skip = Vec::new();
        let _ = reader.read_until(b'\n', &mut skip);
    }
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .map_err(|e| AppError::io(path, e))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn clear(path: &Path) -> Result<(), AppError> {
    let f = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|e| AppError::io(path, e))?;
    drop(f);
    Ok(())
}

/// 允许读取/清空日志的根目录：`<ROOT>/logs`、`<ROOT>/servers/nginx/logs`、`<ROOT>/runtime/apache/logs`。
pub fn allowed_log_roots(state: &AppState) -> Vec<PathBuf> {
    vec![
        state.paths.logs.clone(),
        state.paths.nginx_prefix().join("logs"),
        state.paths.apache_root().join("logs"),
    ]
}

/// 规范化（解析 `..` 与符号链接）后必须落在允许目录内，否则拒绝。
pub fn validate_log_path(state: &AppState, path: &Path) -> Result<PathBuf, AppError> {
    let canon = dunce::canonicalize(path)
        .map_err(|_| AppError::runtime(format!("日志文件不存在或不可访问：{}", path.display())))?;
    for root in allowed_log_roots(state) {
        if let Ok(rc) = dunce::canonicalize(&root) {
            if canon.starts_with(&rc) {
                return Ok(canon);
            }
        }
    }
    Err(AppError::runtime(
        "拒绝访问：日志路径必须位于 PHPDevo 日志目录内",
    ))
}

fn collect_logs(dir: &Path, prefix: &str, out: &mut Vec<LogFile>, depth: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if depth > 0 {
                collect_logs(&p, prefix, out, depth - 1);
            }
            continue;
        }
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext != "log" && ext != "txt" {
            continue;
        }
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let rel = p
            .strip_prefix(dir)
            .ok()
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| name.clone());
        let modified_at = meta.modified().ok().map(|t| {
            let dt: chrono::DateTime<chrono::Local> = t.into();
            dt.format("%Y-%m-%d %H:%M:%S").to_string()
        });
        out.push(LogFile {
            id: format!("{prefix}/{rel}"),
            path: p.to_string_lossy().to_string(),
            size: meta.len(),
            modified_at,
        });
    }
}

pub fn list_log_files(state: &AppState) -> Vec<LogFile> {
    let mut out = Vec::new();
    collect_logs(&state.paths.logs, "logs", &mut out, 1);
    collect_logs(
        &state.paths.nginx_prefix().join("logs"),
        "nginx",
        &mut out,
        0,
    );
    collect_logs(
        &state.paths.apache_root().join("logs"),
        "apache",
        &mut out,
        0,
    );
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 某站点的日志文件：Nginx 运行前缀 logs 与 Apache logs 下命名为 `<site_id>.access*.log` / `<site_id>.error*.log`（含按天切分文件）。
pub fn site_log_files(state: &AppState, site_id: &str) -> Vec<LogFile> {
    let mut out: Vec<LogFile> = Vec::new();
    let dirs = [
        ("nginx", state.paths.nginx_prefix().join("logs")),
        ("apache", state.paths.apache_root().join("logs")),
    ];
    for (tag, dir) in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.filter_map(|e| e.ok()) {
            let p = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_lowercase();
            if !lower.starts_with(&format!("{}.", site_id.to_lowercase())) {
                continue;
            }
            if !lower.ends_with(".log") {
                continue;
            }
            if !(lower.contains(".access.") || lower.contains(".error.")) {
                continue;
            }
            let modified_at = meta.modified().ok().map(|t| {
                let dt: chrono::DateTime<chrono::Local> = t.into();
                dt.format("%Y-%m-%d %H:%M:%S").to_string()
            });
            out.push(LogFile {
                id: format!("{tag}/{name}"),
                path: p.to_string_lossy().to_string(),
                size: meta.len(),
                modified_at,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_reads_only_tail_and_drops_partial_line() {
        let dir = std::env::temp_dir().join("phpdevo-log-test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.log");
        let mut content = String::new();
        for i in 0..2000 {
            content.push_str(&format!("line-{i:05}-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"));
        }
        std::fs::write(&p, &content).unwrap();
        let t = tail(&p, 200).unwrap();
        assert!(t.len() <= 200);
        assert!(t.ends_with('\n'));
        // 第一行必须完整（不是从中间截断的半行）
        let first = t.lines().next().unwrap();
        assert!(first.starts_with("line-"));
        assert_eq!(first.len(), 41);
        let _ = std::fs::remove_file(&p);
    }
}
