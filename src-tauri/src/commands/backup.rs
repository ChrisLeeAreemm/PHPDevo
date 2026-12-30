//! backup_* 命令：一键备份 / 恢复、备份历史、检查与删除，进度事件 `backup://progress`。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::backup::{
    self, ArchiveMeta, BackupInspect, BackupList, BackupManifest, BackupOptions, BackupProgress,
    DbConn, KIND_MANUAL, KIND_PRE_RESTORE,
};
use crate::commands::blocking;
use crate::error::AppError;
use crate::ops::{try_acquire, OpKind};
use crate::services::DbEngine;
use crate::state::AppState;
use crate::supervisor::ProcId;

struct CleanupDir(PathBuf);

impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BackupCreateReport {
    pub path: String,
    pub file_name: String,
    pub size: u64,
    pub duration_ms: u64,
    pub manifest: BackupManifest,
    /// 备份已完成但收尾步骤（如停回本次临时启动的数据库）失败时的告警。
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RestoreDbItem {
    pub engine: String,
    pub name: String,
    /// `restored` | `failed` | `skipped`
    pub status: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RestoreReport {
    pub safety_backup: String,
    pub sites_count: usize,
    pub settings_restored: bool,
    pub custom_configs_restored: bool,
    pub ssl_restored: bool,
    pub databases: Vec<RestoreDbItem>,
    pub restarted: Vec<String>,
    pub warnings: Vec<String>,
    pub duration_ms: u64,
}

fn emit_progress(app: &AppHandle, p: BackupProgress) {
    let _ = app.emit("backup://progress", p);
}

fn running_ids(state: &AppState) -> Vec<ProcId> {
    crate::supervisor::status(state)
        .into_iter()
        .filter(|s| s.state == "running" && !matches!(s.id, ProcId::Composer(_)))
        .map(|s| s.id)
        .collect()
}

/// 停止顺序：CLI → 引擎 → PHP 池 → Redis → 数据库。
fn stop_rank(id: &ProcId) -> u8 {
    match id {
        ProcId::Cli(_) | ProcId::Composer(_) => 0,
        ProcId::Engine => 1,
        ProcId::PhpFcg(_) => 2,
        ProcId::Redis => 3,
        ProcId::Mysql | ProcId::MariaDb => 4,
    }
}

/// 启动顺序：数据库/Redis → 引擎（内部确保 PHP 池）→ PHP 池 → CLI 项目。
fn start_rank(id: &ProcId) -> u8 {
    match id {
        ProcId::Mysql | ProcId::MariaDb | ProcId::Redis => 0,
        ProcId::Engine => 1,
        ProcId::PhpFcg(_) => 2,
        ProcId::Cli(_) => 3,
        ProcId::Composer(_) => 4,
    }
}

/// 恢复失败时的回滚重启顺序：停服顺序的逆序（数据库 → Redis → PHP 池 → 引擎 → CLI 项目）。
fn rollback_rank(id: &ProcId) -> u8 {
    match id {
        ProcId::Mysql | ProcId::MariaDb => 0,
        ProcId::Redis => 1,
        ProcId::PhpFcg(_) => 2,
        ProcId::Engine => 3,
        ProcId::Cli(_) => 4,
        ProcId::Composer(_) => 5,
    }
}

/// 重启单个此前运行的服务：
/// - `Ok(Some(label))`：已重启（或本就在运行）；
/// - `Ok(None)`：按规则跳过（Composer 一次性进程、恢复后已不存在的 CLI 站点）；
/// - `Err(message)`：无法重启（PHP 未安装、启动失败），由调用方收集为告警或回滚失败。
fn restart_one_service(
    state: &AppState,
    app: &AppHandle,
    id: &ProcId,
) -> Result<Option<String>, String> {
    if matches!(id, ProcId::Composer(_)) {
        return Ok(None);
    }
    // 幂等：服务当前仍在运行（例如停服阶段失败的那一个，或回滚时尚未被停止的）直接视为已恢复
    if let Some(st) = crate::supervisor::status(state)
        .into_iter()
        .find(|s| s.id == *id && s.state == "running")
    {
        return Ok(Some(st.label));
    }
    match id {
        ProcId::Cli(sid) => {
            let exists = state.sites.read().list().iter().any(|s| s.id == *sid);
            if !exists {
                return Ok(None);
            }
        }
        ProcId::PhpFcg(v) if !state.is_php_installed(v) => {
            return Err(format!("PHP {v} 未安装，原运行中的 PHP 池未重启"));
        }
        _ => {}
    }
    match crate::supervisor::start(state, id, app) {
        Ok(st) => Ok(Some(st.label)),
        Err(e) => Err(format!(
            "重启 {} 失败：{}",
            crate::supervisor::proc_log_id(id),
            e.message()
        )),
    }
}

/// 停服后恢复主体的失败回滚骨架（纯逻辑，便于单测）：
/// - `body` 成功：原样返回，不触碰任何服务；
/// - `body` 失败：若此前有运行中的服务，按 [`rollback_rank`] 顺序调用 `restart_one` 重新拉起
///   （单个失败不中断，收集进错误消息）；无论是否重启过，都把安全备份路径追加到错误消息尾部
///   （此前没有任何运行中的服务时文案改为「此前没有运行中的服务」）。
fn restore_with_rollback<T>(
    safety_backup: &str,
    prior_running: &[ProcId],
    body: impl FnOnce() -> Result<T, AppError>,
    mut restart_one: impl FnMut(&ProcId) -> Result<(), String>,
) -> Result<T, AppError> {
    match body() {
        Ok(v) => Ok(v),
        Err(e) => {
            let mut ordered: Vec<ProcId> = prior_running.to_vec();
            ordered.sort_by_key(rollback_rank);
            let mut failed: Vec<String> = Vec::new();
            let mut any_restart_target = false;
            for id in &ordered {
                if matches!(id, ProcId::Composer(_)) {
                    continue;
                }
                any_restart_target = true;
                if let Err(msg) = restart_one(id) {
                    failed.push(msg);
                }
            }
            let extra = if failed.is_empty() {
                String::new()
            } else {
                format!("；部分服务未能恢复：{}", failed.join("；"))
            };
            let suffix = if any_restart_target {
                format!(
                    "（已尝试恢复此前运行的服务；如需回滚，可在「备份历史」中恢复安全备份：{safety_backup}）"
                )
            } else {
                format!(
                    "（此前没有运行中的服务；如需回滚，可在「备份历史」中恢复安全备份：{safety_backup}）"
                )
            };
            Err(AppError::runtime(format!("{}{extra}{suffix}", e.message())))
        }
    }
}

/// 恢复前安全备份失败的统一文案（表明已在改动当前环境前中止）。
fn safety_backup_error(e: AppError) -> AppError {
    AppError::runtime(format!(
        "恢复前安全备份失败，已中止恢复（当前环境未改动）：{}",
        e.message()
    ))
}

/// 按 [`stop_rank`] 顺序停止此前运行的服务；任一服务停止失败立即返回 Err
///（错误消息包含停止失败的服务 id 与原因）。停服失败后调用方不得继续改动文件/导入数据库，
/// 由 [`restore_with_rollback`] 按逆序回滚重启此前运行的服务并附安全备份路径。
fn stop_services_for_restore(
    prior_running: &[ProcId],
    mut stop_one: impl FnMut(&ProcId) -> Result<(), String>,
) -> Result<(), AppError> {
    let mut stop_list = prior_running.to_vec();
    stop_list.sort_by_key(stop_rank);
    for id in &stop_list {
        if let Err(reason) = stop_one(id) {
            return Err(AppError::runtime(format!(
                "停止 {} 失败，已中止恢复：{}",
                crate::supervisor::proc_log_id(id),
                reason
            )));
        }
    }
    Ok(())
}

/// 仅恢复设置（未恢复站点）时，按恢复后的引擎端口同步 hosts 模式站点的监听端口；
/// `sync_listen_ports` 在有变化时会保存 sites.json。返回是否实际修改了站点。
fn sync_site_ports_after_settings_restore(state: &AppState) -> Result<bool, AppError> {
    fn hosts_ports(state: &AppState) -> Vec<(String, u16)> {
        state
            .sites
            .read()
            .list()
            .iter()
            .filter(|s| s.kind.is_web() && s.address_mode == crate::sites::AddressMode::Hosts)
            .map(|s| (s.id.clone(), s.listen_port))
            .collect()
    }
    let before = hosts_ports(state);
    crate::sites::sync_listen_ports(state)?;
    Ok(before != hosts_ports(state))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn backup_list(app: AppHandle) -> Result<BackupList, AppError> {
    blocking(&app, |_app, state| Ok(backup::list_backups(state))).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn backup_inspect(app: AppHandle, path: String) -> Result<BackupInspect, AppError> {
    blocking(&app, move |_app, state| {
        let mut info = backup::inspect_backup(Path::new(&path))?;
        // 机器相关告警：本机缺少备份中数据库对应的运行时
        let mut missing: Vec<String> = Vec::new();
        for entry in &info.manifest.databases {
            if let Some(engine) = backup::engine_from_name(&entry.engine) {
                let label = engine.label().to_string();
                if !state.is_runtime_installed(engine.name()) && !missing.contains(&label) {
                    missing.push(label);
                }
            }
        }
        if !missing.is_empty() {
            info.warnings.push(format!(
                "本机未安装 {}，恢复时无法恢复对应数据库（可取消勾选「同时恢复数据库」仅恢复站点与配置）",
                missing.join(" / ")
            ));
        }
        Ok(info)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn backup_create(
    app: AppHandle,
    options: Option<BackupOptions>,
) -> Result<BackupCreateReport, AppError> {
    let options = options.unwrap_or_default();
    // 全局独占闸门在阻塞任务内获取并持有（不随 async future 取消而泄漏）
    blocking(&app, move |app, state| {
        let _op = try_acquire(OpKind::Backup)?;
        options.validate()?;
        create_backup_inner(app, state, KIND_MANUAL, "backup", true, &options)
    })
    .await
}

fn create_backup_inner(
    app: &AppHandle,
    state: &AppState,
    kind: &str,
    task: &str,
    mark_done: bool,
    options: &BackupOptions,
) -> Result<BackupCreateReport, AppError> {
    let started = Instant::now();
    emit_progress(
        app,
        BackupProgress::new(task, "preparing", "正在准备备份…", Some(2)),
    );

    // 仅勾选数据库时组装连接并确保数据库运行（未勾选则不触碰数据库）
    let mut conns: Vec<DbConn> = Vec::new();
    if options.databases {
        for engine in [DbEngine::Mysql, DbEngine::MariaDb] {
            if let Some(conn) = backup::db_conn(state, engine)? {
                conns.push(conn);
            }
        }
    }
    // 先解析/创建目标路径：失败时不启动数据库，避免留下未停回的临时实例
    let target = backup::next_backup_path(state, kind)?;

    let mut started_dbs: Vec<ProcId> = Vec::new();
    let prep = (|| -> Result<(), AppError> {
        let running = running_ids(state);
        for conn in &conns {
            let pid = conn.proc_id();
            if !running.contains(&pid) {
                emit_progress(
                    app,
                    BackupProgress::new(
                        task,
                        "starting_db",
                        format!("正在启动 {} 以导出数据库…", conn.label()),
                        Some(3),
                    ),
                );
                crate::supervisor::start(state, &pid, app).map_err(|e| {
                    AppError::runtime(format!(
                        "无法启动 {}（备份需要导出数据库）：{}",
                        conn.label(),
                        e.message()
                    ))
                })?;
                started_dbs.push(pid);
            }
            if !backup::wait_ready(conn, Duration::from_secs(60)) {
                return Err(AppError::runtime(format!(
                    "{} 未能在 60 秒内就绪，无法导出数据库（请查看日志）",
                    conn.label()
                )));
            }
        }
        Ok(())
    })();

    let mut result = match prep {
        Ok(()) => {
            let meta = ArchiveMeta {
                kind: kind.to_string(),
                notes: Vec::new(),
            };
            backup::create_archive(state, &target, meta, &conns, options, &mut |p| {
                let mut p = p;
                p.task = task.to_string();
                if !mark_done {
                    // 恢复流程内的安全备份：进度压缩到 8%–18%，避免与后续恢复阶段倒跳
                    let sub = p.percent.unwrap_or(0) as u16;
                    p.percent = Some((8 + sub * 10 / 100) as u8);
                    p.message = format!("恢复前安全备份：{}", p.message);
                }
                emit_progress(app, p);
            })
            .map(|manifest| {
                let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                BackupCreateReport {
                    path: target.to_string_lossy().to_string(),
                    file_name: target
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    size,
                    duration_ms: started.elapsed().as_millis() as u64,
                    manifest,
                    warnings: Vec::new(),
                }
            })
        }
        Err(e) => Err(e),
    };

    // 恢复备份前环境：停止本次为备份而启动的数据库；停止失败写入报告告警（不再静默忽略）
    let mut warnings: Vec<String> = Vec::new();
    for pid in &started_dbs {
        if let Err(e) = crate::supervisor::stop(state, pid, None, Some(app)) {
            warnings.push(format!(
                "结束后停止 {} 失败：{}",
                crate::supervisor::proc_log_id(pid),
                e.message()
            ));
        }
    }
    if let Ok(rep) = result.as_mut() {
        rep.warnings = warnings.clone();
    }
    if mark_done {
        match &result {
            Ok(rep) => {
                emit_progress(
                    app,
                    BackupProgress::new(task, "done", "备份完成", Some(100)),
                );
                if !rep.warnings.is_empty() {
                    let _ = app.emit(
                        "app://notice",
                        crate::models::Notice {
                            level: "warn".to_string(),
                            title: "备份完成，但收尾步骤有告警".to_string(),
                            message: rep.warnings.join("；"),
                            action: None,
                        },
                    );
                }
            }
            Err(e) => {
                for w in &warnings {
                    tracing::warn!("{w}");
                }
                emit_progress(
                    app,
                    BackupProgress::new(task, "failed", format!("备份失败：{}", e.message()), None),
                );
            }
        }
    } else {
        for w in &warnings {
            tracing::warn!("{w}");
        }
    }
    result
}

#[tauri::command(rename_all = "snake_case")]
pub async fn backup_restore(
    app: AppHandle,
    path: String,
    restore_databases: bool,
) -> Result<RestoreReport, AppError> {
    blocking(&app, move |app, state| {
        let _op = try_acquire(OpKind::Restore)?;
        restore_inner(app, state, Path::new(&path), restore_databases)
    })
    .await
}

fn restore_inner(
    app: &AppHandle,
    state: &AppState,
    zip_path: &Path,
    restore_databases: bool,
) -> Result<RestoreReport, AppError> {
    let started = Instant::now();
    let prog = |phase: &str, message: String, percent: Option<u8>| {
        emit_progress(app, BackupProgress::new("restore", phase, message, percent));
    };

    prog("preparing", "正在检查备份文件…".to_string(), Some(2));
    if !zip_path.is_file() {
        return Err(AppError::runtime(format!(
            "备份文件不存在：{}",
            zip_path.display()
        )));
    }
    let manifest = backup::read_manifest(zip_path)?;

    // 预检（一）：数据库条目合法性、系统库名拒绝与目标机运行时——全部在安全备份与停服之前完成
    if restore_databases {
        backup::validate_restore_databases(&manifest, &|id| state.is_runtime_installed(id))?;
    }

    // 解包到临时目录并校验完整性
    prog("extracting", "正在解包备份文件…".to_string(), Some(6));
    let extract_dir = state
        .paths
        .cache
        .join(format!("restore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&extract_dir);
    let _extract_guard = CleanupDir(extract_dir.clone());
    backup::extract_backup(zip_path, &extract_dir)?;
    // 预检（二）：数据库导出文件完整性——存在、非空、解压后字节数与清单记录一致
    if restore_databases {
        backup::validate_restore_dumps(&manifest, &extract_dir)?;
    }
    // 预检（三）：state/settings.json、state/sites.json、state/custom-configs.json 全量解析与校验（不写盘）。
    // 任何非法在此直接报错，不改动当前环境；避免「停服后才发现备份内容非法」。
    backup::validate_archive_state(state, &extract_dir)?;

    // 恢复前安全备份（含当前数据库）；失败直接中止，不改动任何状态
    prog(
        "safety_backup",
        "正在备份当前环境（恢复前安全备份）…".to_string(),
        Some(10),
    );
    let safety = create_backup_inner(
        app,
        state,
        KIND_PRE_RESTORE,
        "restore",
        false,
        &BackupOptions::default(),
    )
    .map_err(safety_backup_error)?;

    // 记录运行中的服务（停服与恢复均在 restore_with_rollback 守卫内进行：
    // 停服失败同样中止并回滚已停止的服务，不再继续改动文件/导入数据库）
    let prior_running = running_ids(state);

    // 停服与恢复主体：任何一步返回 Err 都由 restore_with_rollback 兜底——
    // 按逆序重新启动此前运行的服务（收集单个失败），并把安全备份路径追加到错误消息中。
    let body = || -> Result<RestoreReport, AppError> {
        let mut warnings: Vec<String> = Vec::new();

        // 按序停服：任一服务停止失败立即返回 Err，由回滚重新拉起已停止的服务
        prog("stopping", "正在停止运行中的服务…".to_string(), Some(30));
        stop_services_for_restore(&prior_running, |id| {
            crate::supervisor::stop(state, id, None, Some(app)).map_err(|e| e.message().to_string())
        })?;

        // 恢复站点、设置、自定义配置与 config/（含 SSL 证书）
        prog(
            "restoring_files",
            "正在恢复站点、设置与配置文件…".to_string(),
            Some(38),
        );
        let info = backup::apply_restored_state(state, &extract_dir)?;
        warnings.extend(info.warnings.clone());
        let ssl_restored = info.ssl_restored;

        // 仅恢复设置、未恢复站点时：按恢复后的引擎端口同步站点监听端口
        if info.settings_restored && !info.sites_restored {
            match sync_site_ports_after_settings_restore(state) {
                Ok(true) => warnings.push("已按恢复后的引擎端口同步站点监听端口".to_string()),
                Ok(false) => {}
                Err(e) => warnings.push(format!(
                    "按恢复后的引擎端口同步站点监听端口失败：{}",
                    e.message()
                )),
            }
        }

        // 重建引擎/PHP/数据库/Composer/phpMyAdmin/CLI 配置与证书
        prog(
            "rebuilding",
            "正在重建引擎与运行时配置…".to_string(),
            Some(46),
        );
        warnings.extend(rebuild_configs_after_restore(state));

        // 数据库恢复（可选）
        let mut db_items: Vec<RestoreDbItem> = Vec::new();
        let mut import_started: Vec<ProcId> = Vec::new();
        if restore_databases && !manifest.databases.is_empty() {
            let mut engines: Vec<DbEngine> = Vec::new();
            for entry in &manifest.databases {
                if let Some(engine) = backup::engine_from_name(&entry.engine) {
                    if !engines.contains(&engine) {
                        engines.push(engine);
                    }
                }
            }
            let mut ready_engines: Vec<DbEngine> = Vec::new();
            for engine in engines {
                let conn = match backup::db_conn(state, engine)? {
                    Some(c) => c,
                    None => {
                        warnings.push(format!("{} 未安装，跳过其数据库恢复", engine.label()));
                        continue;
                    }
                };
                let pid = engine.proc_id();
                let mut started_here = false;
                if !running_ids(state).contains(&pid) {
                    prog(
                        "starting_db",
                        format!("正在启动 {} 以导入数据库…", engine.label()),
                        Some(48),
                    );
                    if let Err(e) = crate::supervisor::start(state, &pid, app) {
                        warnings.push(format!(
                            "{} 启动失败，无法恢复其数据库：{}",
                            engine.label(),
                            e.message()
                        ));
                        continue;
                    }
                    started_here = true;
                }
                if !backup::wait_ready(&conn, Duration::from_secs(60)) {
                    warnings.push(format!(
                        "{} 未能在 60 秒内就绪，无法恢复其数据库",
                        engine.label()
                    ));
                    if started_here && !prior_running.contains(&pid) {
                        import_started.push(pid);
                    }
                    continue;
                }
                if started_here && !prior_running.contains(&pid) {
                    import_started.push(pid);
                }
                ready_engines.push(engine);
            }

            let total = manifest.databases.len();
            let mut done = 0usize;
            for entry in &manifest.databases {
                let Some(engine) = backup::engine_from_name(&entry.engine) else {
                    db_items.push(RestoreDbItem {
                        engine: entry.engine.clone(),
                        name: entry.name.clone(),
                        status: "skipped".to_string(),
                        message: "未知数据库类型".to_string(),
                    });
                    continue;
                };
                if !ready_engines.contains(&engine) {
                    db_items.push(RestoreDbItem {
                        engine: entry.engine.clone(),
                        name: entry.name.clone(),
                        status: "skipped".to_string(),
                        message: format!("{} 未就绪，已跳过", engine.label()),
                    });
                    continue;
                }
                let conn = match backup::db_conn(state, engine) {
                    Ok(Some(c)) => c,
                    Ok(None) => {
                        db_items.push(RestoreDbItem {
                            engine: entry.engine.clone(),
                            name: entry.name.clone(),
                            status: "skipped".to_string(),
                            message: format!("{} 未安装或连接信息不可用，已跳过", engine.label()),
                        });
                        done += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let dump_file = backup::dump_entry_path(&extract_dir, &entry.engine, &entry.name);
                let base_pct =
                    (50.0 + (done as f32 / total.max(1) as f32) * 38.0).clamp(0.0, 99.0) as u8;
                prog(
                    "importing_db",
                    format!(
                        "正在导入 {} 数据库 {}（{} / {}）",
                        conn.label(),
                        entry.name,
                        done + 1,
                        total
                    ),
                    Some(base_pct.min(88)),
                );
                let mut last_emit = Instant::now();
                let result = backup::import_database(
                    &conn,
                    &entry.name,
                    &dump_file,
                    &mut |done_bytes, total_bytes| {
                        if last_emit.elapsed() >= Duration::from_millis(400)
                            || done_bytes >= total_bytes
                        {
                            let frac = if total_bytes > 0 {
                                done_bytes as f32 / total_bytes as f32
                            } else {
                                0.0
                            };
                            let pct = (50.0 + ((done as f32 + frac) / total.max(1) as f32) * 38.0)
                                .clamp(0.0, 99.0) as u8;
                            emit_progress(
                                app,
                                BackupProgress::new(
                                    "restore",
                                    "importing_db",
                                    format!(
                                        "正在导入 {} 数据库 {}（{} / {}）",
                                        conn.label(),
                                        entry.name,
                                        done + 1,
                                        total
                                    ),
                                    Some(pct.min(88)),
                                )
                                .with_bytes(done_bytes),
                            );
                            last_emit = Instant::now();
                        }
                    },
                );
                match result {
                    Ok(_) => db_items.push(RestoreDbItem {
                        engine: entry.engine.clone(),
                        name: entry.name.clone(),
                        status: "restored".to_string(),
                        message: String::new(),
                    }),
                    Err(e) => db_items.push(RestoreDbItem {
                        engine: entry.engine.clone(),
                        name: entry.name.clone(),
                        status: "failed".to_string(),
                        message: e.message(),
                    }),
                }
                done += 1;
            }
        } else if !restore_databases && !manifest.databases.is_empty() {
            warnings.push("已选择仅恢复站点与配置，备份中的数据库未恢复".to_string());
        }

        // 仅因导入而启动、且原本未运行的数据库恢复停止状态
        for pid in &import_started {
            let _ = crate::supervisor::stop(state, pid, None, Some(app));
        }

        // 按原运行状态重启服务
        prog("restarting", "正在恢复服务运行状态…".to_string(), Some(90));
        let mut restarted: Vec<String> = Vec::new();
        let mut ordered = prior_running.clone();
        ordered.sort_by_key(start_rank);
        for id in ordered {
            match restart_one_service(state, app, &id) {
                Ok(Some(label)) => {
                    if !restarted.contains(&label) {
                        restarted.push(label);
                    }
                }
                Ok(None) => {}
                Err(msg) => warnings.push(msg),
            }
        }

        // 本地根 CA：恢复后未在当前系统信任时提示
        if ssl_restored {
            let https_sites = state
                .sites
                .read()
                .list()
                .iter()
                .filter(|s| s.https_enabled && s.kind.is_web())
                .count();
            if https_sites > 0 {
                let thumb = crate::ssl::ca_thumbprint(state).unwrap_or_default();
                let trusted = !thumb.is_empty() && crate::platform::cert_in_root_store(&thumb);
                if !trusted {
                    warnings.push(
                    "备份中的本地根 CA 已恢复但尚未在当前系统信任；若浏览器提示证书不受信任，请到「设置 → 本地 HTTPS 证书」点击「安装并信任」".to_string(),
                );
                }
            }
        }

        // hosts 按恢复后的站点同步（遵循恢复后的 hosts_auto_sync 设置）
        if state.settings.read().hosts_auto_sync {
            prog("hosts", "正在同步 hosts…".to_string(), Some(96));
            if let Err(e) = crate::hosts::sync_via_elevated(state) {
                warnings.push(format!("hosts 同步失败：{}", e.message()));
            }
        }

        prog("done", "恢复完成".to_string(), Some(100));
        Ok(RestoreReport {
            safety_backup: safety.path.clone(),
            sites_count: info.sites_count,
            settings_restored: info.settings_restored,
            custom_configs_restored: info.custom_configs_restored,
            ssl_restored,
            databases: db_items,
            restarted,
            warnings,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    };

    // 停服后任一步失败：逆序重启此前运行的服务，并把安全备份路径追加到错误消息
    restore_with_rollback(&safety.path, &prior_running, body, |id| {
        restart_one_service(state, app, id).map(|_| ())
    })
}

/// 恢复后按新设置重建全部生成配置（与启动流程保持一致）。
fn rebuild_configs_after_restore(state: &AppState) -> Vec<String> {
    let mut warnings: Vec<String> = Vec::new();
    if let Err(e) = crate::sites::ensure_builtin_sites(state) {
        warnings.push(format!("补齐内置站点失败：{}", e.message()));
    }
    if let Err(e) = crate::services::phpmyadmin::reconcile_site(state) {
        warnings.push(format!("校正 phpMyAdmin 站点失败：{}", e.message()));
    }
    let engine = state.settings.read().engine;
    if let Err(e) = crate::services::render_engine(state, engine) {
        warnings.push(format!("渲染 Web 引擎配置失败：{}", e.message()));
    }
    if let Err(e) = crate::services::php_fcgi::write_all_installed_inis(state) {
        warnings.push(format!("重新生成 PHP 配置失败：{}", e.message()));
    }
    if state.is_runtime_installed("mysql") {
        if let Err(e) = crate::services::mysql::write_ini_only(state, DbEngine::Mysql) {
            warnings.push(format!("重新生成 MySQL 配置失败：{}", e.message()));
        }
    }
    if state.is_runtime_installed("mariadb") {
        if let Err(e) = crate::services::mysql::write_ini_only(state, DbEngine::MariaDb) {
            warnings.push(format!("重新生成 MariaDB 配置失败：{}", e.message()));
        }
    }
    if let Err(e) = crate::services::composer::ensure_bat(state) {
        warnings.push(format!("重新生成 Composer 入口失败：{}", e.message()));
    }
    if let Err(e) = crate::services::phpmyadmin::write_config_if_installed(state) {
        warnings.push(format!("重新生成 phpMyAdmin 配置失败：{}", e.message()));
    }
    if let Err(e) = crate::cli::write_shims(state) {
        warnings.push(format!("重新生成命令行 shim 失败：{}", e.message()));
    }
    crate::cli::self_heal_path(state);
    for msg in crate::ssl::reconcile_https_sites(state) {
        warnings.push(format!("HTTPS 证书：{msg}"));
    }
    warnings
}

#[tauri::command(rename_all = "snake_case")]
pub async fn backup_delete(app: AppHandle, path: String) -> Result<(), AppError> {
    blocking(&app, move |_app, state| {
        let _op = try_acquire(OpKind::Backup)?;
        backup::delete_backup(state, Path::new(&path))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_restarts_prior_services_in_reverse_stop_order_and_appends_safety_path() {
        let prior = vec![
            ProcId::Cli("webman-demo".to_string()),
            ProcId::Engine,
            ProcId::PhpFcg("8.3".to_string()),
            ProcId::Redis,
            ProcId::Mysql,
            ProcId::Composer("webman-demo".to_string()),
        ];
        let safety = r"D:\PHPDevo\backups\pre-restore-20261229-150000.zip";
        let mut called: Vec<ProcId> = Vec::new();
        let mut restarted: Vec<ProcId> = Vec::new();
        let out: Result<u32, AppError> = restore_with_rollback(
            safety,
            &prior,
            || Err(AppError::runtime("模拟恢复失败：写盘错误")),
            |id| {
                called.push(id.clone());
                if matches!(id, ProcId::Cli(_)) {
                    return Err("重启 cli.webman-demo 失败：端口被占用".to_string());
                }
                restarted.push(id.clone());
                Ok(())
            },
        );
        let msg = out.unwrap_err().message();
        // 顺序：数据库 → Redis → PHP 池 → 引擎 → CLI（停服顺序的逆序），Composer 不参与
        assert_eq!(
            called,
            vec![
                ProcId::Mysql,
                ProcId::Redis,
                ProcId::PhpFcg("8.3".to_string()),
                ProcId::Engine,
                ProcId::Cli("webman-demo".to_string()),
            ]
        );
        assert_eq!(restarted.len(), 4);
        assert!(msg.contains("模拟恢复失败：写盘错误"), "{msg}");
        assert!(
            msg.contains("部分服务未能恢复：重启 cli.webman-demo 失败：端口被占用"),
            "{msg}"
        );
        assert!(
            msg.ends_with(&format!(
                "（已尝试恢复此前运行的服务；如需回滚，可在「备份历史」中恢复安全备份：{safety}）"
            )),
            "{msg}"
        );
    }

    #[test]
    fn rollback_success_path_does_not_touch_services() {
        let prior = vec![ProcId::Mysql, ProcId::Engine];
        let mut called = 0usize;
        let out = restore_with_rollback(
            "pre-restore-x.zip",
            &prior,
            || Ok(42u32),
            |_id| {
                called += 1;
                Ok(())
            },
        );
        assert_eq!(out.unwrap(), 42);
        assert_eq!(called, 0);
    }

    #[test]
    fn rollback_without_prior_services_still_reports_safety_backup() {
        let out: Result<(), AppError> = restore_with_rollback(
            r"D:\data\backups\pre-restore-1.zip",
            &[],
            || Err(AppError::runtime("boom")),
            |_id| panic!("没有此前运行的服务时不应调用重启"),
        );
        let msg = out.unwrap_err().message();
        assert!(msg.contains("boom"), "{msg}");
        // 此前没有任何运行中的服务：不写「已尝试恢复」，改用专门文案，且仍附安全备份路径
        assert!(
            msg.ends_with(
                r"（此前没有运行中的服务；如需回滚，可在「备份历史」中恢复安全备份：D:\data\backups\pre-restore-1.zip）"
            ),
            "{msg}"
        );
        assert!(!msg.contains("已尝试恢复此前运行的服务"), "{msg}");
        assert!(!msg.contains("部分服务未能恢复"), "{msg}");
    }

    #[test]
    fn rollback_ignores_single_restart_failure_but_collects_it() {
        let prior = vec![ProcId::Mysql, ProcId::Redis, ProcId::Engine];
        let mut called: Vec<ProcId> = Vec::new();
        let out: Result<(), AppError> = restore_with_rollback(
            r"D:\data\backups\pre-restore-2.zip",
            &prior,
            || Err(AppError::runtime("导入数据库失败")),
            |id| {
                called.push(id.clone());
                if matches!(id, ProcId::Redis) {
                    Err("重启 redis 失败：端口被占用".to_string())
                } else {
                    Ok(())
                }
            },
        );
        let msg = out.unwrap_err().message();
        // 单个失败不中断：Redis 之后的引擎仍会被尝试重启
        assert_eq!(called, vec![ProcId::Mysql, ProcId::Redis, ProcId::Engine]);
        assert!(msg.contains("导入数据库失败"), "{msg}");
        assert!(msg.contains("重启 redis 失败：端口被占用"), "{msg}");
        assert!(msg.contains("pre-restore-2.zip"), "{msg}");
    }

    #[test]
    fn stop_failure_aborts_restore_without_touching_files_and_rolls_back() {
        let prior = vec![
            ProcId::Cli("webman-demo".to_string()),
            ProcId::Engine,
            ProcId::PhpFcg("8.3".to_string()),
            ProcId::Redis,
            ProcId::Mysql,
        ];
        let safety = r"D:\PHPDevo\backups\pre-restore-20261229-160000.zip";
        let mut stop_calls: Vec<ProcId> = Vec::new();
        let mut restarted: Vec<ProcId> = Vec::new();
        let mut files_touched = false;
        let out: Result<(), AppError> = restore_with_rollback(
            safety,
            &prior,
            || {
                stop_services_for_restore(&prior, |id| {
                    stop_calls.push(id.clone());
                    if matches!(id, ProcId::Redis) {
                        return Err("服务拒绝停止（模拟）".to_string());
                    }
                    Ok(())
                })?;
                // 停服失败时不得继续改文件 / 导入数据库
                files_touched = true;
                Ok(())
            },
            |id| {
                restarted.push(id.clone());
                Ok(())
            },
        );
        let msg = out.unwrap_err().message();
        // 按停服顺序停止；Redis 失败后立即中止，不再尝试停止 MySQL
        assert_eq!(
            stop_calls,
            vec![
                ProcId::Cli("webman-demo".to_string()),
                ProcId::Engine,
                ProcId::PhpFcg("8.3".to_string()),
                ProcId::Redis,
            ]
        );
        assert!(!files_touched, "停服失败后不应继续改动文件或导入数据库");
        assert!(
            msg.contains("停止 redis 失败，已中止恢复：服务拒绝停止（模拟）"),
            "{msg}"
        );
        // 回滚按逆序（数据库 → Redis → PHP 池 → 引擎 → CLI）重新拉起此前运行的服务
        assert_eq!(
            restarted,
            vec![
                ProcId::Mysql,
                ProcId::Redis,
                ProcId::PhpFcg("8.3".to_string()),
                ProcId::Engine,
                ProcId::Cli("webman-demo".to_string()),
            ]
        );
        assert!(
            msg.ends_with(&format!(
                "（已尝试恢复此前运行的服务；如需回滚，可在「备份历史」中恢复安全备份：{safety}）"
            )),
            "{msg}"
        );
    }

    #[test]
    fn safety_backup_failure_message_wraps_original_error() {
        let e = safety_backup_error(AppError::runtime("磁盘空间不足"));
        assert_eq!(
            e.message(),
            "恢复前安全备份失败，已中止恢复（当前环境未改动）：磁盘空间不足"
        );
    }

    fn make_test_state(tag: &str) -> (AppState, PathBuf) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "phpdevo-b3cmd-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let paths = crate::state::Paths::from_root(root.clone());
        let state = AppState::init(
            paths,
            crate::state::DataRootMode::Portable,
            PathBuf::from("phpdevo.exe"),
            crate::EMBEDDED_MANIFEST,
        )
        .unwrap();
        (state, root)
    }

    #[test]
    fn settings_only_restore_syncs_site_listen_ports() {
        let (state, root) = make_test_state("syncports");
        let default_port = state.sites.read().get("default").unwrap().listen_port;
        let default_mode = state.sites.read().get("default").unwrap().address_mode;
        assert_eq!(default_mode, crate::sites::AddressMode::Hosts);

        // 仅含 settings（不含 sites.json）的备份：引擎 HTTP 端口改为 8090
        let extract = root.join("extract-settings-only");
        std::fs::create_dir_all(extract.join("state")).unwrap();
        let manifest_json = serde_json::json!({
            "format": 1,
            "app": "PHPDevo",
            "app_version": "0.1.43",
            "created_at": "2026-12-29 12:00:00",
            "kind": "manual",
            "data_root": state.paths.root.to_string_lossy(),
            "engine": "nginx",
            "sites_count": 0,
            "site_ids": [],
            "ssl_included": false,
            "databases": [],
            "notes": [],
            "included": ["sites"]
        });
        std::fs::write(
            extract.join("manifest.json"),
            serde_json::to_vec(&manifest_json).unwrap(),
        )
        .unwrap();
        let mut s = state.settings.read().clone();
        s.engine_http_port = 8090;
        std::fs::write(
            extract.join("state").join("settings.json"),
            serde_json::to_vec(&s).unwrap(),
        )
        .unwrap();

        let info = backup::apply_restored_state(&state, &extract).unwrap();
        assert!(info.settings_restored && !info.sites_restored);
        assert_eq!(
            state.sites.read().get("default").unwrap().listen_port,
            default_port,
            "apply 阶段不改站点端口"
        );

        // 仅恢复设置后：按恢复后的引擎端口同步 hosts 模式站点监听端口，并在有变化时报告
        let changed = sync_site_ports_after_settings_restore(&state).unwrap();
        assert!(changed, "站点端口与恢复后的引擎端口不一致时应同步");
        assert_eq!(state.sites.read().get("default").unwrap().listen_port, 8090);
        let text = std::fs::read_to_string(state.paths.sites_path()).unwrap();
        assert!(text.contains("8090"), "同步后应持久化 sites.json：{text}");

        // 已一致时不再报告变化
        assert!(!sync_site_ports_after_settings_restore(&state).unwrap());

        let _ = std::fs::remove_dir_all(&root);
    }
}
