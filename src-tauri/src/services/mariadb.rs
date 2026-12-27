//! MariaDB：复用 mysql 共用实现，端口默认 3307，可与 MySQL 并存（9.5）。

use crate::error::AppError;
use crate::state::AppState;

use super::{mysql, DbEngine, ServiceSpec};

pub fn spec(state: &AppState) -> Result<ServiceSpec, AppError> {
    mysql::spec(state, DbEngine::MariaDb)
}

pub fn create_database(state: &AppState, name: &str) -> Result<(), AppError> {
    mysql::create_database(state, DbEngine::MariaDb, name)
}
