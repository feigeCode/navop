//! MongoDB tools for saved connections, sharing the desktop BSON operation contract.
mod config;
mod input;
mod operations;

pub use config::MongoManager;
pub use operations::execute;
rust_i18n::i18n!("../mongodb_view/locales", fallback = "en");

use mongodb_runtime::{MongoConnection, MongoConnectionFactory};
use one_core::storage::{
    self, ConnectionRepository, ConnectionType, StoredConnection, traits::Repository,
};
use public_mcp::tools::{
    MongoConnectionSnapshot, MongoConnectionSnapshotProvider, MongoOperation,
    MongoOperationProvider, MongoToolProvider,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tool_runtime::{AiAccessLevel, ToolError, ToolFuture, ToolRegistry};

struct Saved(Arc<ConnectionRepository>);

pub fn registry(repo: Arc<ConnectionRepository>) -> ToolRegistry {
    ToolRegistry::new(MongoToolProvider::handlers(Arc::new(Saved(repo))))
}

impl MongoConnectionSnapshotProvider for Saved {
    fn list_connections(&self) -> Vec<MongoConnectionSnapshot> {
        self.0
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                c.connection_type == ConnectionType::MongoDB
                    && c.ai_access_level != AiAccessLevel::Denied
            })
            .filter_map(|c| c.id)
            .map(|id| MongoConnectionSnapshot {
                connection_id: id.to_string(),
            })
            .collect()
    }
}

async fn open(stored: &StoredConnection) -> Result<Box<dyn MongoConnection>, ToolError> {
    let root = storage::get_config_dir()
        .map_err(|_| input::invalid("missing driver directory"))?
        .join("extensions/database_drivers");
    let config = MongoManager::config_from_stored(stored)
        .map_err(|_| input::invalid("invalid MongoDB configuration"))?;
    let driver = config.driver_id.clone();
    MongoConnectionFactory::from_installed_root(root)
        .create(config)
        .await
        .map_err(|_| {
            input::invalid(format!(
                "MongoDB connection failed; check profile and driver {driver}"
            ))
        })
}

pub async fn test_connection(stored: &StoredConnection) -> Result<(), ToolError> {
    let mut connection = open(stored).await?;
    let result = connection.ping().await;
    let _ = connection.disconnect().await;
    result.map_err(|_| input::invalid("MongoDB ping failed"))
}

impl MongoOperationProvider for Saved {
    fn execute(&self, operation: MongoOperation, id: &str, mut input: Value) -> ToolFuture {
        let repo = self.0.clone();
        let id = id.parse::<i64>();
        Box::pin(async move {
            bound_read(operation, &mut input)?;
            let stored = repo
                .get(id.map_err(|_| input::invalid("expected saved MongoDB id"))?)
                .map_err(|_| input::invalid("profile lookup failed"))?
                .filter(|c| {
                    c.connection_type == ConnectionType::MongoDB
                        && c.ai_access_level != AiAccessLevel::Denied
                })
                .ok_or_else(|| input::invalid("unknown MongoDB connection"))?;
            let resolved = repo
                .resolve_runtime_connection(&stored)
                .map_err(|_| input::invalid("MongoDB credentials unavailable"))?;
            let mut connection = open(&resolved).await?;
            let result = execute(connection.as_ref(), operation, input).await;
            let _ = connection.disconnect().await;
            result
        })
    }
}

// Aggregation is advertised as read-only. Never send database-writing stages to a driver.
fn bound_read(operation: MongoOperation, input: &mut Value) -> Result<(), ToolError> {
    const ROW_LIMIT: i64 = 1000;
    match operation {
        MongoOperation::Find => {
            let limit = input::optional_i64(input, "limit")?.unwrap_or(ROW_LIMIT);
            input["limit"] = json!(if limit == 0 {
                ROW_LIMIT
            } else {
                limit.min(ROW_LIMIT)
            });
        }
        MongoOperation::Aggregate => {
            let stages = input["pipeline"]
                .as_array_mut()
                .ok_or_else(|| input::invalid("pipeline must be an array"))?;
            if stages
                .iter()
                .any(|s| s.get("$out").is_some() || s.get("$merge").is_some())
            {
                return Err(input::invalid(
                    "write stages are disabled for mongo.aggregate",
                ));
            }
            stages.push(json!({"$limit":ROW_LIMIT}));
        }
        _ => (),
    }
    Ok(())
}
