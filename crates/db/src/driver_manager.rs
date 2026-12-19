use crate::connection::DbError;
#[cfg(feature = "builtin-duckdb")]
use crate::duckdb::DuckDbPlugin;
use crate::ipc::{ExternalDatabasePlugin, IpcDriverRegistry};
use crate::mssql::MsSqlPlugin;
use crate::mysql::MySqlPlugin;
use crate::oracle::OraclePlugin;
use crate::plugin::DatabasePlugin;
use crate::postgresql::PostgresPlugin;
use crate::sqlite::SqlitePlugin;
use one_core::storage::DatabaseType;
use std::collections::HashMap;
use std::sync::Arc;

type ExternalRegistryReloader = dyn Fn() -> IpcDriverRegistry + Send + Sync;

/// TDengine 经外部 IPC 驱动(driver_id "tdengine")提供实现,
/// 主仓不再内置原生插件;历史连接的 `DatabaseType::TDengine` 在
/// `get_plugin` 中路由到同一外部驱动解析路径。
const TDENGINE_IPC_DRIVER_ID: &str = "tdengine";

/// ClickHouse 同样经外部 IPC 驱动(driver_id "clickhouse")提供实现,
/// 历史内置连接在 `get_plugin` 中按同一路径解析。
const CLICKHOUSE_IPC_DRIVER_ID: &str = "clickhouse";

/// Shared built-in and IPC plugin selection, independent of desktop sessions.
pub struct DbManager {
    mysql: Arc<dyn DatabasePlugin>,
    postgresql: Arc<dyn DatabasePlugin>,
    sqlite: Arc<dyn DatabasePlugin>,
    duckdb: Arc<dyn DatabasePlugin>,
    mssql: Arc<dyn DatabasePlugin>,
    oracle: Arc<dyn DatabasePlugin>,
    external_drivers: HashMap<String, Arc<dyn DatabasePlugin>>,
    external_registry_reloader: Arc<ExternalRegistryReloader>,
}

impl DbManager {
    pub fn new() -> Self {
        Self::with_external_registry(IpcDriverRegistry::load_default())
    }

    fn with_external_registry(registry: IpcDriverRegistry) -> Self {
        Self::with_external_registry_reloader(registry, Arc::new(IpcDriverRegistry::load_default))
    }

    fn with_external_registry_reloader(
        registry: IpcDriverRegistry,
        external_registry_reloader: Arc<ExternalRegistryReloader>,
    ) -> Self {
        let external_drivers = registry
            .drivers()
            .iter()
            .map(|driver| {
                (
                    driver.id.clone(),
                    Arc::new(ExternalDatabasePlugin::for_driver(driver.clone()))
                        as Arc<dyn DatabasePlugin>,
                )
            })
            .collect();

        Self {
            mysql: Arc::new(MySqlPlugin::new()),
            postgresql: Arc::new(PostgresPlugin::new()),
            sqlite: Arc::new(SqlitePlugin::new()),
            duckdb: default_duckdb_plugin(&registry),
            mssql: Arc::new(MsSqlPlugin::new()),
            oracle: Arc::new(OraclePlugin::new()),
            external_drivers,
            external_registry_reloader,
        }
    }

    pub fn get_plugin(&self, db_type: &DatabaseType) -> Result<Arc<dyn DatabasePlugin>, DbError> {
        match db_type {
            DatabaseType::MySQL => Ok(Arc::clone(&self.mysql)),
            DatabaseType::PostgreSQL => Ok(Arc::clone(&self.postgresql)),
            DatabaseType::SQLite => Ok(Arc::clone(&self.sqlite)),
            DatabaseType::DuckDB => Ok(Arc::clone(&self.duckdb)),
            // ClickHouse 无原生插件,与 External 一致按 driver_id 解析 IPC 外部驱动。
            DatabaseType::ClickHouse => self.resolve_external_plugin(CLICKHOUSE_IPC_DRIVER_ID),
            // TDengine 无原生插件,与 External 一致按 driver_id 解析 IPC 外部驱动。
            DatabaseType::TDengine => self.resolve_external_plugin(TDENGINE_IPC_DRIVER_ID),
            DatabaseType::MSSQL => Ok(Arc::clone(&self.mssql)),
            DatabaseType::Oracle => Ok(Arc::clone(&self.oracle)),
            DatabaseType::External { driver_id } => self.resolve_external_plugin(driver_id),
        }
    }

    /// 按 driver_id 解析外部 IPC 驱动插件:优先实时重载注册表,回退构造时快照。
    fn resolve_external_plugin(&self, driver_id: &str) -> Result<Arc<dyn DatabasePlugin>, DbError> {
        if let Some(driver) = (self.external_registry_reloader)().find(driver_id) {
            return Ok(
                Arc::new(ExternalDatabasePlugin::for_driver(driver)) as Arc<dyn DatabasePlugin>
            );
        }
        if let Some(plugin) = self.external_drivers.get(driver_id).cloned() {
            return Ok(plugin);
        }
        Err(DbError::connection(format!(
            "external driver '{driver_id}' not found"
        )))
    }
}

#[cfg(feature = "builtin-duckdb")]
fn default_duckdb_plugin(_registry: &IpcDriverRegistry) -> Arc<dyn DatabasePlugin> {
    Arc::new(DuckDbPlugin::new())
}

#[cfg(not(feature = "builtin-duckdb"))]
fn default_duckdb_plugin(registry: &IpcDriverRegistry) -> Arc<dyn DatabasePlugin> {
    Arc::new(ExternalDatabasePlugin::with_registry_reloader(
        registry.clone(),
        Arc::new(IpcDriverRegistry::load_default),
    ))
}

impl Default for DbManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for DbManager {
    fn clone(&self) -> Self {
        Self {
            mysql: Arc::clone(&self.mysql),
            postgresql: Arc::clone(&self.postgresql),
            sqlite: Arc::clone(&self.sqlite),
            duckdb: Arc::clone(&self.duckdb),
            mssql: Arc::clone(&self.mssql),
            oracle: Arc::clone(&self.oracle),
            external_drivers: self.external_drivers.clone(),
            external_registry_reloader: Arc::clone(&self.external_registry_reloader),
        }
    }
}

#[cfg(feature = "desktop")]
#[path = "manager.rs"]
mod desktop;
#[cfg(feature = "desktop")]
pub use desktop::*;
