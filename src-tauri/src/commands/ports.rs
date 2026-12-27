//! ports_scan / ports_check_required 命令。

use tauri::AppHandle;

use crate::commands::blocking;
use crate::constants::PHP_VERSIONS;
use crate::error::AppError;
use crate::models::ActionResult;
use crate::ports::{PortDiagnosis, PortInfo, RequiredPort};

#[tauri::command(rename_all = "snake_case")]
pub async fn ports_scan(app: AppHandle) -> Result<Vec<PortInfo>, AppError> {
    blocking(&app, |_app, state| {
        let jobs = state.job_handles();
        let mut list = crate::ports::list_listeners(&jobs)?;
        list.sort_by(|a, b| {
            a.port
                .cmp(&b.port)
                .then_with(|| a.family.cmp(&b.family))
                .then_with(|| a.owner.pid.cmp(&b.owner.pid))
        });
        Ok(list)
    })
    .await
}

fn required_for_components(
    state: &crate::state::AppState,
    components: &[String],
) -> Vec<RequiredPort> {
    let settings = state.settings.read().clone();
    let mut out: Vec<RequiredPort> = Vec::new();
    let mut push = |component: String, port: u16| {
        if port > 0
            && !out
                .iter()
                .any(|r: &RequiredPort| r.port == port && r.component == component)
        {
            out.push(RequiredPort { component, port });
        }
    };
    for raw in components {
        let c = raw.trim().to_lowercase();
        match c.as_str() {
            "engine" | "nginx" | "apache" => push("engine".into(), settings.engine_http_port),
            "mysql" => push("mysql".into(), settings.mysql_port),
            "mariadb" => push("mariadb".into(), settings.mariadb_port),
            "redis" => push("redis".into(), settings.redis_port),
            "php" => {
                for (v, p) in PHP_VERSIONS {
                    push(format!("php:{v}"), p);
                }
            }
            "webman" | "cli" => {
                let sites = state.sites.read();
                for s in sites.list().iter().filter(|s| s.kind.is_cli()) {
                    if let Some(cli) = &s.cli {
                        push(format!("cli:{}", s.id), cli.port);
                    }
                }
            }
            other => {
                if let Some(v) = other.strip_prefix("php:") {
                    if let Some((_, p)) = PHP_VERSIONS.iter().find(|(ver, _)| *ver == v) {
                        push(format!("php:{v}"), *p);
                    }
                } else if let Some(sid) = other
                    .strip_prefix("cli:")
                    .or_else(|| other.strip_prefix("site:"))
                {
                    if let Some(site) = state.sites.read().get(sid).cloned() {
                        let port = if site.kind.is_cli() {
                            site.cli
                                .as_ref()
                                .map(|c| c.port)
                                .unwrap_or(site.listen_port)
                        } else {
                            site.listen_port
                        };
                        push(other.to_string(), port);
                    }
                }
            }
        }
    }
    out
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ports_check_required(
    app: AppHandle,
    components: Vec<String>,
) -> Result<Vec<PortDiagnosis>, AppError> {
    blocking(&app, move |_app, state| {
        let required = required_for_components(state, &components);
        Ok(crate::ports::diagnose(state, &required))
    })
    .await
}

/// 附加命令：打开系统 hosts 文件所在目录提示（手动模式用）。
#[tauri::command(rename_all = "snake_case")]
pub async fn hosts_manual_info() -> Result<ActionResult, AppError> {
    Ok(ActionResult {
        ok: true,
        message: "notepad C:\\Windows\\System32\\drivers\\etc\\hosts".to_string(),
    })
}
