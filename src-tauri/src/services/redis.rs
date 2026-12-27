//! Redis：redis.conf 渲染、redis-cli shutdown nosave 停止（9.6）。

use std::ffi::OsString;
use std::time::Duration;

use crate::config::render::render_redis_conf;
use crate::error::AppError;
use crate::ports::RequiredPort;
use crate::state::AppState;
use crate::supervisor::spawn::SpawnSpec;
use crate::supervisor::ProcId;

use super::{display_cmd, write_config, PostStart, ServiceSpec, StopStrategy};

pub fn prepare(state: &AppState) -> Result<(), AppError> {
    let paths = &state.paths;
    for d in [paths.redis_data_dir(), paths.logs.join("redis")] {
        std::fs::create_dir_all(&d).map_err(|e| AppError::io(&d, e))?;
    }
    let port = state.settings.read().redis_port;
    let conf = render_redis_conf(paths, port)?;
    write_config(state, &paths.redis_conf(), &conf)?;
    Ok(())
}

pub fn spec(state: &AppState) -> Result<ServiceSpec, AppError> {
    let paths = &state.paths;
    let exe = paths.redis_bin("redis-server.exe");
    if !exe.is_file() {
        return Err(AppError::runtime(
            "Redis 未安装，请先在「运行时」安装 redis",
        ));
    }
    prepare(state)?;
    let port = state.settings.read().redis_port;
    let (stdout, stderr) = crate::supervisor::log_paths(paths, &ProcId::Redis);
    // 实测（redis-windows msys2 构建 8.12.2）：命令行传入 Windows 绝对路径会被 MSYS 运行时
    // 拼成 "<cwd>/D:/..." 导致 "can't open config file"。cwd 固定为 <ROOT>/runtime/redis，
    // 因此用相对路径 ../../config/redis/redis.conf 稳定可用；配置内的绝对路径（dir/logfile）不受影响。
    let args = vec![OsString::from("../../config/redis/redis.conf")];
    Ok(ServiceSpec {
        display: display_cmd(&exe, &args),
        spawn: SpawnSpec {
            exe: exe.clone(),
            args,
            cwd: paths.runtime.join("redis"),
            env: vec![],
            stdout: Some(stdout),
            stderr: Some(stderr),
            force_quote_first: false,
        },
        stop: StopStrategy::RedisShutdown {
            exe: paths.redis_bin("redis-cli.exe"),
            port,
        },
        stop_timeout: Duration::from_secs(5),
        post_start: PostStart::None,
        required_ports: vec![RequiredPort {
            component: "redis".into(),
            port,
        }],
    })
}
