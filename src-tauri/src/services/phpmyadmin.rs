//! phpMyAdmin（按需下载）：配置文件生成与内置站点 `__phpmyadmin` 维护。

use std::path::Path;

use crate::constants::{PHPMYADMIN_HOST, PHPMYADMIN_SITE_ID};
use crate::error::AppError;
use crate::sites::{AddressMode, Site, SiteKind};
use crate::state::AppState;

pub fn is_installed(state: &AppState) -> bool {
    state.paths.phpmyadmin_dir().join("index.php").is_file()
}

fn php_literal(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").replace('\'', "\\'")
}

/// phpMyAdmin 需要 PHP 7.2 及以上：优先使用已安装的默认 PHP，否则取最高已安装版本。
pub fn pick_php_version(installed: &[String], default_php: &str) -> Option<String> {
    let eligible = |v: &String| {
        let mut it = v.split('.');
        let major: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        let minor: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        (major, minor) >= (7, 2)
    };
    if installed.iter().any(|v| v == default_php) && eligible(&default_php.to_string()) {
        return Some(default_php.to_string());
    }
    installed.iter().rfind(|v| eligible(v)).cloned()
}

fn secret(state: &AppState) -> Result<String, AppError> {
    let path = state.paths.state.join("phpmyadmin-secret.txt");
    if let Ok(s) = std::fs::read_to_string(&path) {
        let s = s.trim().to_string();
        if s.len() >= 32 {
            return Ok(s);
        }
    }
    let s = uuid::Uuid::new_v4().simple().to_string();
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| AppError::io(p, e))?;
    }
    std::fs::write(&path, &s).map_err(|e| AppError::io(&path, e))?;
    Ok(s)
}

pub fn render_config(secret: &str, dir: &Path, mysql_port: u16, mariadb_port: u16) -> String {
    let tmp = php_literal(&dir.join("tmp"));
    format!(
        r#"<?php
// 由 PHPDevo 自动生成，重新保存设置或重装 phpMyAdmin 时会更新。
declare(strict_types=1);

$cfg['blowfish_secret'] = '{secret}';
$cfg['TempDir'] = '{tmp}';
$cfg['PmaNoRelation_DisableWarning'] = false;

$i = 0;
$i++;
$cfg['Servers'][$i]['verbose'] = 'MySQL';
$cfg['Servers'][$i]['auth_type'] = 'cookie';
$cfg['Servers'][$i]['host'] = '127.0.0.1';
$cfg['Servers'][$i]['port'] = '{mysql}';
$cfg['Servers'][$i]['compress'] = false;
$cfg['Servers'][$i]['AllowNoPassword'] = false;

$i++;
$cfg['Servers'][$i]['verbose'] = 'MariaDB';
$cfg['Servers'][$i]['auth_type'] = 'cookie';
$cfg['Servers'][$i]['host'] = '127.0.0.1';
$cfg['Servers'][$i]['port'] = '{mariadb}';
$cfg['Servers'][$i]['compress'] = false;
$cfg['Servers'][$i]['AllowNoPassword'] = false;
"#,
        secret = secret,
        tmp = tmp,
        mysql = mysql_port,
        mariadb = mariadb_port,
    )
}

/// 写入 `config.inc.php`（目录不存在时跳过）。
pub fn write_config_if_installed(state: &AppState) -> Result<(), AppError> {
    let dir = state.paths.phpmyadmin_dir();
    if !dir.is_dir() {
        return Ok(());
    }
    let cfg_dir = dir.join("tmp");
    std::fs::create_dir_all(&cfg_dir).map_err(|e| AppError::io(&cfg_dir, e))?;
    let settings = state.settings.read().clone();
    let content = render_config(
        &secret(state)?,
        &dir,
        settings.mysql_port,
        settings.mariadb_port,
    );
    crate::services::write_config(state, &state.paths.phpmyadmin_config(), &content)
}

/// 启动时校正内置 phpMyAdmin 站点（返回是否有修改）：
/// - 已安装 phpMyAdmin：站点根目录更新为当前带版本号的目录（旧版曾指向 `data/tools/phpmyadmin`），
///   并确保启用、保留内置域名；
/// - 未安装：移除失效的内置站点，避免生成指向不存在目录的 vhost
///   （Apache 校验时会报 DocumentRoot does not exist）。
pub fn reconcile_site(state: &AppState) -> Result<bool, AppError> {
    let root = state.paths.phpmyadmin_dir();
    let installed = is_installed(state);
    let mut changed = false;
    {
        let mut store = state.sites.write();
        if let Some(mut site) = store.get(PHPMYADMIN_SITE_ID).cloned() {
            if installed {
                let mut touched = false;
                if site.root != root {
                    site.root = root;
                    touched = true;
                }
                if !site.enabled {
                    site.enabled = true;
                    touched = true;
                }
                if !site.hosts.iter().any(|h| h == PHPMYADMIN_HOST) {
                    site.hosts = vec![PHPMYADMIN_HOST.to_string()];
                    touched = true;
                }
                if touched {
                    site.updated_at = crate::sites::now_string();
                    if !store.update(site.clone()) {
                        store.insert(site);
                    }
                    changed = true;
                }
            } else {
                changed = store.remove(PHPMYADMIN_SITE_ID).is_some();
            }
        }
        if changed {
            store.save(&state.paths.sites_path())?;
        }
    }
    Ok(changed)
}

/// 创建或更新内置 phpMyAdmin 站点，并重渲染当前 Web 引擎配置。
pub fn ensure_site(state: &AppState) -> Result<String, AppError> {
    let settings = state.settings.read().clone();
    let installed: Vec<String> = state.installed_php_versions();
    let version = pick_php_version(&installed, &settings.default_php).ok_or_else(|| {
        AppError::runtime(
            "phpMyAdmin 需要 PHP 7.2 或更高版本，请先在「运行时」安装并启用一个 PHP 版本",
        )
    })?;
    let root = state.paths.phpmyadmin_dir();
    std::fs::create_dir_all(&root).map_err(|e| AppError::io(&root, e))?;
    let now = crate::sites::now_string();
    {
        let mut store = state.sites.write();
        let mut site = store
            .get(PHPMYADMIN_SITE_ID)
            .cloned()
            .unwrap_or_else(|| Site {
                id: PHPMYADMIN_SITE_ID.to_string(),
                kind: SiteKind::Php,
                name: "phpMyAdmin".to_string(),
                group: String::new(),
                root: root.clone(),
                hosts: vec![PHPMYADMIN_HOST.to_string()],
                php_version: Some(version.clone()),
                listen_port: settings.engine_http_port,
                address_mode: AddressMode::Hosts,
                cli: None,
                enabled: true,
                https_enabled: false,
                force_https: false,
                rewrite_preset: Some("none".to_string()),
                rewrite_custom: String::new(),
                error_log: true,
                access_log: true,
                log_daily: false,
                page_cache: false,
                gzip: true,
                autoindex: false,
                created_at: now.clone(),
                updated_at: now.clone(),
            });
        site.root = root;
        site.enabled = true;
        site.php_version = Some(version.clone());
        site.listen_port = settings.engine_http_port;
        if !site.hosts.iter().any(|h| h == PHPMYADMIN_HOST) {
            site.hosts = vec![PHPMYADMIN_HOST.to_string()];
        }
        site.updated_at = now;
        if !store.update(site.clone()) {
            store.insert(site);
        }
        store.save(&state.paths.sites_path())?;
    }
    crate::services::render_engine(state, settings.engine)?;
    Ok(version)
}

pub fn remove_site(state: &AppState) -> Result<(), AppError> {
    let removed = {
        let mut store = state.sites.write();
        let r = store.remove(PHPMYADMIN_SITE_ID).is_some();
        if r {
            store.save(&state.paths.sites_path())?;
        }
        r
    };
    if removed {
        let engine = state.settings.read().engine;
        crate::services::render_engine(state, engine)?;
    }
    Ok(())
}

/// 安装（解压）后处理：写入配置并创建内置站点。
pub fn post_extract(state: &AppState) -> Result<(), AppError> {
    write_config_if_installed(state)?;
    ensure_site(state)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_php_version_requires_72() {
        let installed = vec!["7.3".to_string(), "8.3".to_string()];
        assert_eq!(pick_php_version(&installed, "8.3").as_deref(), Some("8.3"));
        assert_eq!(pick_php_version(&installed, "5.6").as_deref(), Some("8.3"));
        assert_eq!(pick_php_version(&["5.6".into(), "7.1".into()], "5.6"), None);
    }

    #[test]
    fn config_contains_ports_and_temp_dir() {
        let txt = render_config(
            "abc123",
            Path::new("D:/PHPDevo/data/tools/phpmyadmin-5.2"),
            3306,
            3307,
        );
        assert!(txt.contains("blowfish_secret"));
        assert!(txt.contains("D:/PHPDevo/data/tools/phpmyadmin-5.2/tmp"));
        assert!(txt.contains("3306"));
        assert!(txt.contains("3307"));
        assert!(txt.contains("MariaDB"));
    }
}
