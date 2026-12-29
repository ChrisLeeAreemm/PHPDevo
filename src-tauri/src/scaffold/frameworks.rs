//! 真实执行器：Composer/PHP 进程、镜像回退、`.env` 写入、数据库创建/迁移、站点/CLI 登记。

use std::path::Path;
use std::time::Duration;

use tauri::AppHandle;

use crate::error::AppError;
use crate::services::DbEngine;
use crate::state::AppState;

use super::catalog::{mirror_plan, FrameworkKind};
use super::preflight::db_exists;
use super::runner::{self, timeouts, CommandOutcome};
use super::service::{DbState, OpCtx, OpError, Registration, ScaffoldOps};
use super::writers;

pub struct RealOps<'a> {
    pub state: &'a AppState,
    pub app: &'a AppHandle,
}

fn parse_db_engine(name: &str) -> Option<DbEngine> {
    match name {
        "mysql" => Some(DbEngine::Mysql),
        "mariadb" => Some(DbEngine::MariaDb),
        _ => None,
    }
}

fn db_port(state: &AppState, engine: &str) -> u16 {
    let s = state.settings.read();
    if engine == "mariadb" {
        s.mariadb_port
    } else {
        s.mysql_port
    }
}

/// 单个镜像源内部遇到「下载临时文件被短暂占用 / 拒绝写入」时的额外重试次数（不切换镜像）。
const TRANSIENT_LOCK_RETRIES: usize = 2;

/// 瞬时占用重试前的等待间隔（给安全软件 / 索引器释放文件句柄留出时间）。
const TRANSIENT_LOCK_RETRY_DELAY: Duration = Duration::from_millis(900);

/// 判断 Composer 失败是否属于「临时文件被短暂占用」类瞬时错误，可在同一镜像源上重试。
///
/// Windows 上安全软件 / 索引器可能短暂锁定 Composer 写入中的 `vendor/composer/tmp-*.zip~`，
/// 表现为 `Failed to download ...: The "..." file could not be written to ...: Failed to open stream: Permission denied`
/// 或 `being used by another process`。这类错误重试（命中已下载缓存）通常即可成功；
/// 而认证/网络/包不存在/版本约束等错误不应重试。
fn is_transient_file_lock_error(text: &str) -> bool {
    let s = text.to_ascii_lowercase();
    let denied =
        s.contains("permission denied") || s.contains("access is denied") || s.contains("拒绝访问");
    let write_failed = s.contains("could not be written to")
        || s.contains("failed to open stream")
        || s.contains("failed to download")
        || s.contains("could not be saved to");
    (denied && write_failed)
        || s.contains("being used by another process")
        || s.contains("sharing violation")
        || s.contains("另一个程序正在使用此文件")
}

fn outcome_error(prefix: &str, outcome: CommandOutcome) -> OpError {
    if outcome.cancelled {
        return OpError::Cancelled;
    }
    if outcome.timed_out {
        return OpError::detailed(format!("{prefix}超时"), outcome.tail);
    }
    OpError::detailed(
        format!("{prefix}失败（退出码 {}）", outcome.code),
        outcome.tail,
    )
}

impl RealOps<'_> {
    fn run_php(
        &self,
        ctx: &OpCtx,
        args: &[String],
        progress: &str,
        err_prefix: &str,
    ) -> Result<(), OpError> {
        (ctx.sink.say)(progress.to_string());
        let (spec, _) =
            runner::php_cli_spec(self.state, ctx.staging_proj, &ctx.plan.php_version, args)
                .map_err(|e| OpError::failed(format!("无法启动 PHP：{}", e.message())))?;
        let line_cb = ctx.sink.line.clone();
        let outcome = runner::run_streaming(
            &spec,
            ctx.cancel.clone(),
            timeouts::PHP_IDLE,
            timeouts::PHP_TOTAL,
            move |stream, line| line_cb(stream, line),
        )
        .map_err(|e| OpError::failed(format!("PHP 执行失败：{}", e.message())))?;
        if outcome.cancelled {
            return Err(OpError::Cancelled);
        }
        if outcome.timed_out || outcome.code != 0 {
            return Err(outcome_error(err_prefix, outcome));
        }
        Ok(())
    }
}

impl ScaffoldOps for RealOps<'_> {
    fn install(&self, ctx: &OpCtx) -> Result<(), OpError> {
        let plan = ctx.plan;
        let candidates = mirror_plan(&plan.mirror);
        let total = candidates.len();
        let mut last_err: Option<OpError> = None;

        for (i, cand) in candidates.iter().enumerate() {
            let mut ok = false;
            let mut note = String::new();
            let mut last_tail = String::new();
            // 同一镜像源内：遇到临时文件被占用的瞬时错误时原地重试（已下载的包命中缓存，通常很快成功）；
            // 其它错误（认证/包不存在/超时/取消）直接结束该候选，交给下一镜像或失败返回。
            for attempt in 0..=TRANSIENT_LOCK_RETRIES {
                if ctx.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(OpError::Cancelled);
                }
                // 清掉上一次尝试的半成品与私有 home（带重试；清理失败明确中止并说明原因，
                // 避免在残留目录上继续 clone 导致莫名失败）
                writers::remove_dir_all_retry(ctx.staging_proj).map_err(|e| {
                    OpError::failed(format!("清理上次尝试的暂存项目失败：{}", e.message()))
                })?;
                writers::remove_dir_all_retry(ctx.composer_home).map_err(|e| {
                    OpError::failed(format!(
                        "清理上次尝试的 Composer 临时目录失败：{}",
                        e.message()
                    ))
                })?;
                writers::write_composer_home(ctx.composer_home, cand.url).map_err(|e| {
                    OpError::failed(format!("写入 Composer 镜像配置失败：{}", e.message()))
                })?;
                (ctx.sink.say)(if attempt == 0 {
                    if cand.url.is_some() {
                        format!("正在通过{}镜像获取项目骨架…", cand.name)
                    } else {
                        "正在通过官方源获取项目骨架…".to_string()
                    }
                } else {
                    format!(
                        "{}下载的部分临时文件被短暂占用，正在重试（{}/{}）…",
                        cand.name, attempt, TRANSIENT_LOCK_RETRIES
                    )
                });
                let (spec, _) = runner::composer_create_project_spec(
                    self.state,
                    ctx.staging_parent,
                    &plan.php_version,
                    ctx.def.package,
                    ctx.def.version_req,
                    &plan.site_id,
                    ctx.composer_home,
                )
                .map_err(|e| OpError::failed(format!("无法启动 Composer：{}", e.message())))?;
                let line_cb = ctx.sink.line.clone();
                let outcome = runner::run_streaming(
                    &spec,
                    ctx.cancel.clone(),
                    timeouts::COMPOSER_IDLE,
                    timeouts::COMPOSER_TOTAL,
                    move |stream, line| line_cb(stream, line),
                )
                .map_err(|e| OpError::failed(format!("Composer 启动失败：{}", e.message())))?;
                if outcome.cancelled {
                    return Err(OpError::Cancelled);
                }
                ok = outcome.code == 0 && ctx.staging_proj.join("composer.json").is_file();
                note = if ok {
                    String::new()
                } else if outcome.timed_out {
                    "超时".to_string()
                } else if outcome.code != 0 {
                    format!("退出码 {}", outcome.code)
                } else {
                    "未生成 composer.json".to_string()
                };
                let transient =
                    !ok && !outcome.timed_out && is_transient_file_lock_error(&outcome.tail);
                last_tail = outcome.tail;
                if ok || !transient || attempt == TRANSIENT_LOCK_RETRIES {
                    break;
                }
                // 稍等后重试：下一次循环顶部会清理暂存目录与私有 home 并重写镜像配置。
                std::thread::sleep(TRANSIENT_LOCK_RETRY_DELAY);
            }
            (ctx.sink.attempt)(super::service::MirrorAttempt {
                mirror: cand.id.to_string(),
                name: cand.name.to_string(),
                ok,
                message: note.clone(),
            });
            if ok {
                return Ok(());
            }
            let err = OpError::detailed(
                format!("{}：获取项目骨架失败（{}）", cand.name, note),
                last_tail,
            );
            last_err = Some(err);
            if i + 1 < total {
                (ctx.sink.say)(format!(
                    "{}获取失败，切换至{}重试（{}/{}）",
                    cand.name,
                    candidates[i + 1].name,
                    i + 2,
                    total
                ));
            }
        }
        Err(last_err.unwrap_or_else(|| OpError::failed("获取项目骨架失败")))
    }

    fn configure(&self, ctx: &OpCtx) -> Result<(), OpError> {
        let plan = ctx.plan;
        let proj = ctx.staging_proj;
        let app_url = match &plan.host {
            Some(h) => {
                // 与 sites::site_url_with_https_port 的域名模式一致：引擎 HTTP 端口非 80 时带端口
                let http_port = self.state.settings.read().engine_http_port;
                if http_port == 80 {
                    format!("http://{h}")
                } else {
                    format!("http://{h}:{http_port}")
                }
            }
            None => format!(
                "http://127.0.0.1:{}/",
                plan.listen_port
                    .unwrap_or_else(|| ctx.def.default_port.unwrap_or(80))
            ),
        };
        match ctx.def.id {
            "laravel" => {
                let base = std::fs::read_to_string(proj.join(".env.example"))
                    .map_err(|_| OpError::failed("项目骨架缺少 .env.example"))?;
                let db_name = plan
                    .db_name
                    .clone()
                    .unwrap_or_else(|| plan.site_id.replace('-', "_"));
                let env_text = if plan.create_database {
                    let engine = plan.db_engine.clone().unwrap_or_else(|| "mysql".into());
                    let opts = writers::EnvDbOpts {
                        app_name: &plan.name,
                        app_url: &app_url,
                        db_engine: &engine,
                        db_host: "127.0.0.1",
                        db_port: db_port(self.state, &engine),
                        db_name: db_name.as_str(),
                        db_user: "root",
                        db_password: &self.state.settings.read().db_root_password,
                    };
                    writers::laravel_env(&base, &opts)
                } else {
                    writers::laravel_env_without_db(&base, &plan.name, &app_url)
                }
                .map_err(|e| OpError::failed(format!("生成 .env 失败：{e}")))?;
                writers::atomic_write_text(&proj.join(".env"), &env_text)
                    .map_err(|e| OpError::failed(format!("写入 .env 失败：{}", e.message())))?;
                self.run_php(
                    ctx,
                    &[
                        "artisan".to_string(),
                        "key:generate".to_string(),
                        "--force".to_string(),
                        "--no-interaction".to_string(),
                    ],
                    "正在生成 APP_KEY…",
                    "生成 APP_KEY",
                )?;
                // 回读 `.env` 校验 APP_KEY 已真实写入（Laravel 13 格式为 `base64:...`）
                let env_after = std::fs::read_to_string(proj.join(".env")).unwrap_or_default();
                let app_key = env_after
                    .lines()
                    .map(str::trim_start)
                    .find(|l| !l.starts_with('#') && l.starts_with("APP_KEY="))
                    .map(|l| {
                        l.trim_start_matches("APP_KEY=")
                            .trim()
                            .trim_matches('"')
                            .to_string()
                    })
                    .unwrap_or_default();
                if !app_key.starts_with("base64:") || app_key.len() <= "base64:".len() {
                    return Err(OpError::failed(
                        "APP_KEY 生成失败：.env 中未找到有效的 APP_KEY",
                    ));
                }
            }
            "thinkphp" => {
                let engine = plan.db_engine.clone().unwrap_or_else(|| "mysql".into());
                // 未建库时也保持与预检一致：库名默认 slug 中 '-' 转 '_'
                let db_name = plan
                    .db_name
                    .clone()
                    .unwrap_or_else(|| plan.site_id.replace('-', "_"));
                let opts = writers::EnvDbOpts {
                    app_name: &plan.name,
                    app_url: &app_url,
                    // 仅用于取端口（MariaDB 用 mariadb_port）；`.env` 的 DB_TYPE 恒为 mysql
                    db_engine: &engine,
                    db_host: "127.0.0.1",
                    db_port: db_port(self.state, &engine),
                    db_name: &db_name,
                    db_user: "root",
                    db_password: &self.state.settings.read().db_root_password,
                };
                let env_text = writers::thinkphp_env(&opts)
                    .map_err(|e| OpError::failed(format!("生成 .env 失败：{e}")))?;
                writers::atomic_write_text(&proj.join(".env"), &env_text)
                    .map_err(|e| OpError::failed(format!("写入 .env 失败：{}", e.message())))?;
                // `--no-scripts` 跳过了 composer 的 post-autoload-dump（service:discover / vendor:publish），
                // 这里显式补跑，确保包服务与配置正常注册。
                self.run_php(
                    ctx,
                    &["think".to_string(), "service:discover".to_string()],
                    "正在注册服务（think service:discover）…",
                    "注册服务",
                )?;
                self.run_php(
                    ctx,
                    &["think".to_string(), "vendor:publish".to_string()],
                    "正在发布包配置（think vendor:publish）…",
                    "发布包配置",
                )?;
                // 骨架自带的 `app/controller/Index.php` 返回裸片段（无 `<title>`，只有 iframe + trace），
                // 会被 JSON 解析类浏览器扩展误判为 JSON 并替换 DOM，导致官方欢迎页 iframe 被中止而白屏。
                // 改写为完整 HTML 文档包装同一个官方 iframe（保留 App::version() 版本参数），不改为本地页面。
                let index_path = proj.join("app/controller/Index.php");
                if let Some(parent) = index_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        OpError::failed(format!(
                            "写入 ThinkPHP 欢迎页失败：无法创建目录 {}：{e}",
                            parent.display()
                        ))
                    })?;
                }
                let welcome = writers::thinkphp_welcome_controller();
                writers::atomic_write_text(&index_path, &welcome).map_err(|e| {
                    OpError::failed(format!("写入 ThinkPHP 欢迎页失败：{}", e.message()))
                })?;
            }
            "webman" => {
                let default_port = ctx.def.default_port.unwrap_or(8787);
                if let Some(port) = plan.listen_port.filter(|p| *p != default_port) {
                    // Webman 2.x 的监听地址在 config/process.php 的 webman 进程段；旧版在 config/server.php。
                    // 按内容回退：先尝试存在的文件里能匹配到 `'listen' => 'http://…:port'` 的那个。
                    let candidates = [
                        proj.join("config").join("process.php"),
                        proj.join("config").join("server.php"),
                    ];
                    let existing: Vec<&std::path::PathBuf> =
                        candidates.iter().filter(|p| p.is_file()).collect();
                    if existing.is_empty() {
                        return Err(OpError::failed(
                            "改写 Webman 监听端口失败：config/process.php 与 config/server.php 均不存在",
                        ));
                    }
                    let mut errs: Vec<String> = Vec::new();
                    let mut patched_ok = false;
                    for file in &existing {
                        let name = file
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let content = match std::fs::read_to_string(file) {
                            Ok(c) => c,
                            Err(e) => {
                                errs.push(format!("{name} 读取失败：{e}"));
                                continue;
                            }
                        };
                        match writers::patch_webman_server_port(&content, port) {
                            Ok(patched) => {
                                writers::atomic_write_text(file, &patched).map_err(|e| {
                                    OpError::failed(format!(
                                        "写入 Webman 端口配置失败（{name}）：{}",
                                        e.message()
                                    ))
                                })?;
                                patched_ok = true;
                                break;
                            }
                            Err(e) => errs.push(format!("{name}：{e}")),
                        }
                    }
                    if !patched_ok {
                        return Err(OpError::failed(format!(
                            "改写 Webman 监听端口失败（已尝试 config/process.php、config/server.php）：{}",
                            errs.join("；")
                        )));
                    }
                }
            }
            other => {
                return Err(OpError::failed(format!("未实现配置步骤的框架：{other}")));
            }
        }
        Ok(())
    }

    fn database(&self, ctx: &OpCtx) -> Result<Option<DbState>, OpError> {
        let plan = ctx.plan;
        if !plan.create_database {
            return Ok(None);
        }
        let Some(engine_name) = plan.db_engine.clone() else {
            return Err(OpError::failed("未选择数据库引擎"));
        };
        let Some(engine) = parse_db_engine(&engine_name) else {
            return Err(OpError::failed(format!(
                "不支持的数据库引擎：{engine_name}"
            )));
        };
        if !self.state.is_runtime_installed(&engine_name) {
            return Err(OpError::failed(format!("{} 尚未安装", engine.label())));
        }
        let pid = engine.proc_id();
        let was_running = crate::services::mysql::db_is_running(self.state, engine);
        if !was_running {
            (ctx.sink.say)(format!("正在启动 {}…", engine.label()));
            crate::supervisor::start(self.state, &pid, self.app).map_err(|e| {
                OpError::failed(format!("无法启动 {}：{}", engine.label(), e.message()))
            })?;
            (ctx.sink.say)(format!("正在等待 {} 就绪…", engine.label()));
            if let Err(e) = crate::services::mysql::wait_db_ready(
                self.state,
                engine,
                std::time::Duration::from_secs(30),
            ) {
                let _ = crate::supervisor::stop(self.state, &pid, None, Some(self.app));
                return Err(OpError::failed(e.message()));
            }
        }
        let name = plan.db_name.clone().unwrap_or_default();
        // 无法确认库是否已存在时保持 None（不再误报「已创建」）
        let existed = db_exists(self.state, &engine_name, &name);
        (ctx.sink.say)(format!("正在创建数据库 {name}…"));
        let created = crate::services::mysql::create_database(self.state, engine, &name);
        match created {
            Ok(()) => Ok(Some(DbState {
                engine: engine_name,
                name,
                // 仅当明确确认「原本不存在」时才标记为本次新建
                created: existed == Some(false),
                existed,
                started_by_task: !was_running,
            })),
            Err(e) => {
                if !was_running {
                    let _ = crate::supervisor::stop(self.state, &pid, None, Some(self.app));
                }
                Err(OpError::detailed(
                    format!("创建数据库失败：{}", e.message()),
                    String::new(),
                ))
            }
        }
    }

    fn migrate(&self, ctx: &OpCtx, _db: &DbState) -> Result<Option<bool>, OpError> {
        if ctx.def.id != "laravel" {
            return Ok(None);
        }
        self.run_php(
            ctx,
            &[
                "artisan".to_string(),
                "migrate".to_string(),
                "--force".to_string(),
                "--no-interaction".to_string(),
            ],
            "正在执行数据库迁移…",
            "数据库迁移",
        )?;
        Ok(Some(true))
    }

    fn finish_database(&self, _ctx: &OpCtx, db: &DbState) {
        if db.started_by_task {
            if let Some(engine) = parse_db_engine(&db.engine) {
                let pid = engine.proc_id();
                let _ = crate::supervisor::stop(self.state, &pid, None, Some(self.app));
            }
        }
    }

    fn register(&self, ctx: &OpCtx, final_root: &Path) -> Result<Registration, OpError> {
        let plan = ctx.plan;
        if ctx.def.kind == FrameworkKind::Cli {
            let outcome = crate::commands::project::register_webman_project(
                self.state,
                &final_root.to_string_lossy(),
                Some(plan.php_version.clone()),
                Some(crate::commands::project::WebmanRegisterOverride {
                    site_id: Some(plan.site_id.clone()),
                    name: Some(plan.name.clone()),
                    group: Some(plan.group.clone()),
                    listen_port: plan.listen_port,
                }),
            )
            .map_err(|e| OpError::failed(format!("登记 CLI 项目失败：{}", e.message())))?;
            if let Some(site) = outcome.site {
                let url = crate::sites::site_url(&site);
                return Ok(Registration {
                    site,
                    url,
                    is_cli: true,
                });
            }
            let hint = outcome
                .need_install
                .unwrap_or_else(|| "项目未通过 Webman 检测".to_string());
            return Err(OpError::failed(format!("登记 CLI 项目失败：{hint}")));
        }
        let input = super::preflight::site_input_from_plan(plan, &plan.name);
        let site = crate::commands::site::create_site_internal(self.app, self.state, input)
            .map_err(|e: AppError| OpError::failed(format!("登记站点失败：{}", e.message())))?;
        let https_port = self.state.settings.read().engine_https_port;
        let url = crate::sites::site_url_with_https_port(&site, https_port);
        Ok(Registration {
            site,
            url,
            is_cli: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_file_lock_errors_are_detected() {
        let real = " 103/109 [====================>-------]  71%    Failed to download mockery/mockery from dist: The \"https://codeload.github.com/mockery/mockery/legacy.zip/967a801bd188989a5669bd280f252d51c0fdc9ee\" file could not be written to D:\\tmp\\proj/vendor/composer/tmp-cb8576bf68b93b0b801cc539c112717a.zip: Failed to open stream: Permission denied";
        assert!(is_transient_file_lock_error(real));
        assert!(is_transient_file_lock_error(
            "The \"x\" file could not be saved to y: Failed to open stream: Permission denied"
        ));
        assert!(is_transient_file_lock_error(
            "copy(x): The process cannot access the file because it is being used by another process"
        ));
        assert!(is_transient_file_lock_error(
            "另一个程序正在使用此文件，进程无法访问。"
        ));
    }

    #[test]
    fn non_transient_errors_are_not_retried() {
        assert!(!is_transient_file_lock_error(""));
        assert!(!is_transient_file_lock_error(
            "The \"https://mirrors.cloud.tencent.com/repository/composer/p2/illuminate/process.json\" file could not be downloaded (HTTP/2 567 )"
        ));
        assert!(!is_transient_file_lock_error(
            "Could not find package laravel/laravel with version ^13.0."
        ));
        assert!(!is_transient_file_lock_error(
            "The checksum verification of the file failed"
        ));
        assert!(!is_transient_file_lock_error(
            "The \"x\" file could not be written to y: Failed to open stream: No such file or directory"
        ));
    }
}
