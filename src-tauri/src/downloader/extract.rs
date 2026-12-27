//! zip 解压（zip-slip 防护、strip_dirs、原子替换）与文件 SHA-256。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::AppError;

/// 解压到临时目录后原子 rename 到目标；拒绝 zip-slip 条目；跳过符号链接。
pub fn extract_zip(archive: &Path, dest: &Path, strip_dirs: usize) -> Result<PathBuf, AppError> {
    let file = std::fs::File::open(archive).map_err(|e| AppError::io(archive, e))?;
    let mut zip = zip::ZipArchive::new(file)?;
    let file_name = dest
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "target".into());
    let tmp = dest.with_file_name(format!("{file_name}.extracting"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| AppError::io(&tmp, e))?;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        // 含 ".." / 绝对路径的条目 → enclosed_name 返回 None → 跳过
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let comps: Vec<_> = rel.components().collect();
        if comps.len() <= strip_dirs {
            continue;
        }
        let stripped: PathBuf = comps[strip_dirs..].iter().collect();
        if stripped.as_os_str().is_empty() {
            continue;
        }
        let out = tmp.join(&stripped);
        // 二次防护：最终路径必须位于临时目录内
        if !out.starts_with(&tmp) {
            continue;
        }
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| AppError::io(&out, e))?;
            continue;
        }
        if entry.is_symlink() {
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
        }
        let mut f = std::fs::File::create(&out).map_err(|e| AppError::io(&out, e))?;
        std::io::copy(&mut entry, &mut f).map_err(|e| AppError::io(&out, e))?;
    }

    if dest.exists() {
        std::fs::remove_dir_all(dest).map_err(|e| AppError::io(dest, e))?;
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    std::fs::rename(&tmp, dest).map_err(|e| AppError::io(dest, e))?;
    Ok(dest.to_path_buf())
}

/// 外层 zip 内嵌内层 zip（如 Chocolatey 的 nssm 包）：取出内层 zip 后按 `strip_dirs` 解压。
pub fn extract_nested_zip(
    archive: &Path,
    inner_rel: &str,
    dest: &Path,
    strip_dirs: usize,
) -> Result<PathBuf, AppError> {
    let file = std::fs::File::open(archive).map_err(|e| AppError::io(archive, e))?;
    let mut zip = zip::ZipArchive::new(file)?;
    let file_name = dest
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "target".into());
    let tmp_dir = dest.with_file_name(format!("{file_name}.outer"));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).map_err(|e| AppError::io(&tmp_dir, e))?;
    let mut extracted: Option<PathBuf> = None;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        let name = rel
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if norm == inner_rel || name == inner_rel || norm.ends_with(&format!("/{inner_rel}")) {
            if entry.is_dir() {
                continue;
            }
            let out = tmp_dir.join(&name);
            let mut f = std::fs::File::create(&out).map_err(|e| AppError::io(&out, e))?;
            std::io::copy(&mut entry, &mut f).map_err(|e| AppError::io(&out, e))?;
            extracted = Some(out);
            break;
        }
    }
    let Some(inner) = extracted else {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(AppError::runtime(format!(
            "压缩包内未找到内层归档：{inner_rel}"
        )));
    };
    let res = extract_zip(&inner, dest, strip_dirs);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    res
}

/// 流式计算文件 SHA-256（小写十六进制）。
pub fn sha256_file(path: &Path) -> Result<String, AppError> {
    let mut f = std::fs::File::open(path).map_err(|e| AppError::io(path, e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| AppError::io(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 复制文件（覆盖），必要时创建父目录。
pub fn copy_file(src: &Path, dest: &Path) -> Result<(), AppError> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    let mut r = std::fs::File::open(src).map_err(|e| AppError::io(src, e))?;
    let mut w = std::fs::File::create(dest).map_err(|e| AppError::io(dest, e))?;
    std::io::copy(&mut r, &mut w).map_err(|e| AppError::io(dest, e))?;
    w.flush().map_err(|e| AppError::io(dest, e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn extract_zip_strips_and_blocks_zip_slip() {
        let dir = std::env::temp_dir().join("phpdevo-zip-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("a.zip");
        {
            let f = std::fs::File::create(&archive).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("top/ok.txt", opts).unwrap();
            zw.write_all(b"hello").unwrap();
            zw.start_file("top/sub/deep.txt", opts).unwrap();
            zw.write_all(b"deep").unwrap();
            zw.start_file("../../evil.txt", opts).unwrap();
            zw.write_all(b"evil").unwrap();
            zw.finish().unwrap();
        }
        let dest = dir.join("out");
        extract_zip(&archive, &dest, 1).unwrap();
        assert!(dest.join("ok.txt").is_file());
        assert!(dest.join("sub").join("deep.txt").is_file());
        assert!(!dir.join("evil.txt").exists());
        assert!(!dest.join("..").join("evil.txt").exists());
        let h = sha256_file(&dest.join("ok.txt")).unwrap();
        assert_eq!(h.len(), 64);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
