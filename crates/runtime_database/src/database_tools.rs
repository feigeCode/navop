mod metadata;
mod schema;
#[cfg(test)]
mod tests;

use one_core::storage::traits::Repository;
use one_core::storage::{ConnectionRepository, ConnectionType, DbConnectionConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use tool_runtime::{
    ResourceCapability, ToolAdapter, ToolContext, ToolDescriptor, ToolError, ToolHandler, ToolMode,
    ToolRegistry, ToolResult, ToolTargetSpec,
};

use schema::descriptor_parts;

#[derive(Clone, Copy)]
enum DatabaseTool {
    Schema,
    Tables,
    DescribeTable,
    SampleRows,
    Query,
    Exec,
}

#[derive(Clone)]
struct DatabaseToolHandler {
    repo: Arc<ConnectionRepository>,
    tool: DatabaseTool,
}

pub fn database_tool_registry(repo: Arc<ConnectionRepository>) -> ToolRegistry {
    ToolRegistry::new(vec![
        Arc::new(DatabaseToolHandler::new(repo.clone(), DatabaseTool::Schema)),
        Arc::new(DatabaseToolHandler::new(repo.clone(), DatabaseTool::Tables)),
        Arc::new(DatabaseToolHandler::new(
            repo.clone(),
            DatabaseTool::DescribeTable,
        )),
        Arc::new(DatabaseToolHandler::new(
            repo.clone(),
            DatabaseTool::SampleRows,
        )),
        Arc::new(DatabaseToolHandler::new(repo.clone(), DatabaseTool::Query)),
        Arc::new(DatabaseToolHandler::new(repo, DatabaseTool::Exec)),
    ])
}

pub fn database_read_tool_registry(repo: Arc<ConnectionRepository>) -> ToolRegistry {
    ToolRegistry::new(vec![
        Arc::new(DatabaseToolHandler::new(repo.clone(), DatabaseTool::Schema)),
        Arc::new(DatabaseToolHandler::new(repo.clone(), DatabaseTool::Tables)),
        Arc::new(DatabaseToolHandler::new(
            repo.clone(),
            DatabaseTool::DescribeTable,
        )),
        Arc::new(DatabaseToolHandler::new(
            repo.clone(),
            DatabaseTool::SampleRows,
        )),
        Arc::new(DatabaseToolHandler::new(repo, DatabaseTool::Query)),
    ])
}

impl DatabaseToolHandler {
    fn new(repo: Arc<ConnectionRepository>, tool: DatabaseTool) -> Self {
        Self { repo, tool }
    }

    async fn call_tool(&self, input: Value, context: ToolContext) -> Result<ToolResult, ToolError> {
        match self.tool {
            DatabaseTool::Schema => self.schema(input).await,
            DatabaseTool::Tables => metadata::tables(self, input).await,
            DatabaseTool::DescribeTable => metadata::describe_table(self, input).await,
            DatabaseTool::SampleRows => metadata::sample_rows(self, input).await,
            DatabaseTool::Query => self.query(input, context).await,
            DatabaseTool::Exec => self.exec(input, context).await,
        }
    }

    async fn schema(&self, input: Value) -> Result<ToolResult, ToolError> {
        let connection = required_str(&input, "connection")?;
        let config = scoped_database_config(self.database_config(&connection)?, &input)?;
        let plugin = db::DbManager::new()
            .get_plugin(&config.database_type)
            .map_err(tool_error)?;
        let mut db_connection = plugin
            .create_connection(config.clone())
            .await
            .map_err(tool_error)?;
        db_connection.connect().await.map_err(tool_error)?;
        let databases = plugin.list_databases(&*db_connection).await;
        let _ = db_connection.disconnect().await;
        let databases = databases.map_err(tool_error)?;
        Ok(ToolResult::structured(json!({
            "connection": connection,
            "database_type": config.database_type,
            "database": config.database,
            "schema": optional_str(&input, "schema")?,
            "databases": databases
        })))
    }

    async fn query(&self, input: Value, context: ToolContext) -> Result<ToolResult, ToolError> {
        let connection = required_str(&input, "connection")?;
        let sql = required_str(&input, "sql")?;
        let options = db::ExecOptions { cancellation: Some(context.cancellation), ..Default::default() };
        let config = scoped_database_config(self.database_config(&connection)?, &input)?;
        let plugin = db::DbManager::new()
            .get_plugin(&config.database_type)
            .map_err(tool_error)?;
        if !plugin.is_read_only_query_script(&sql) {
            return Err(ToolError::Failed {
                message:
                    "db.query only accepts query statements; use db.exec for write-capable SQL"
                        .to_string(),
            });
        }
        let database = config.database.clone();
        let schema = optional_str(&input, "schema")?;
        let results = execute_sql(plugin, config, &sql, options).await?;
        Ok(ToolResult::structured(json!({
            "connection": connection,
            "database": database,
            "schema": schema,
            "sql": sql,
            "results": results
        })))
    }

    async fn exec(&self, input: Value, context: ToolContext) -> Result<ToolResult, ToolError> {
        let connection = required_str(&input, "connection")?;
        let sql = exec_sql(&input)?;
        let options = db::ExecOptions { cancellation: Some(context.cancellation), ..Default::default() };
        let config = scoped_database_config(self.database_config(&connection)?, &input)?;
        let plugin = db::DbManager::new()
            .get_plugin(&config.database_type)
            .map_err(tool_error)?;
        let database = config.database.clone();
        let schema = optional_str(&input, "schema")?;
        let results = execute_sql(plugin, config, &sql, options).await?;
        Ok(ToolResult::structured(json!({
            "connection": connection,
            "database": database,
            "schema": schema,
            "results": results
        })))
    }

    fn database_config(&self, connection: &str) -> Result<DbConnectionConfig, ToolError> {
        let stored = find_connection(&self.repo, connection)?;
        if stored.connection_type != ConnectionType::Database {
            return Err(ToolError::Failed {
                message: format!("connection is not database: {connection}"),
            });
        }
        let resolved = self
            .repo
            .resolve_runtime_connection(&stored)
            .map_err(tool_error)?;
        resolved.to_db_connection().map_err(tool_error)
    }

    pub(super) async fn open_database(&self, input: &Value) -> Result<OpenedDatabase, ToolError> {
        let connection = required_str(input, "connection")?;
        let config = scoped_database_config(self.database_config(&connection)?, input)?;
        let plugin = db::DbManager::new()
            .get_plugin(&config.database_type)
            .map_err(tool_error)?;
        let database = config.database.clone();
        let mut db_connection = plugin.create_connection(config).await.map_err(tool_error)?;
        db_connection.connect().await.map_err(tool_error)?;
        let database = database.or(db_connection.current_database().await.map_err(tool_error)?);
        Ok(OpenedDatabase {
            connection,
            database: database.unwrap_or_default(),
            schema: optional_str(input, "schema")?,
            plugin,
            db_connection,
        })
    }
}

pub(super) struct OpenedDatabase {
    pub connection: String,
    pub database: String,
    pub schema: Option<String>,
    pub plugin: Arc<dyn db::DatabasePlugin>,
    pub db_connection: Box<dyn db::DbConnection + Send + Sync>,
}

impl ToolHandler for DatabaseToolHandler {
    fn descriptor(&self) -> ToolDescriptor {
        let (id, title, description, schema, annotations) = descriptor_parts(self.tool);
        ToolDescriptor {
            id: id.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            input_schema: schema,
            output_schema: json!({ "type": "object" }),
            permissions: Vec::new(),
            mode: ToolMode::Deterministic,
            adapters: vec![ToolAdapter::Mcp, ToolAdapter::FunctionCalling],
            annotations,
        }
    }

    fn call(&self, input: Value, context: ToolContext) -> tool_runtime::ToolFuture {
        let handler = self.clone();
        Box::pin(async move { handler.call_tool(input, context).await })
    }

    fn target_spec(&self) -> ToolTargetSpec {
        let capability = match self.tool {
            DatabaseTool::Exec => ResourceCapability::DatabaseExecute,
            _ => ResourceCapability::DatabaseQuery,
        };
        ToolTargetSpec::required_with_capabilities(Vec::new(), vec![capability])
    }
}

pub(super) async fn execute_sql(
    plugin: Arc<dyn db::DatabasePlugin>,
    config: DbConnectionConfig,
    sql: &str,
    options: db::ExecOptions,
) -> Result<Vec<db::SqlResult>, ToolError> {
    let mut connection = plugin.create_connection(config).await.map_err(tool_error)?;
    connection.connect().await.map_err(tool_error)?;
    let result = connection
        .execute(plugin.as_ref(), sql, options)
        .await
        .map_err(tool_error);
    let _ = connection.disconnect().await;
    result
}

fn find_connection(
    repo: &ConnectionRepository,
    connection: &str,
) -> Result<one_core::storage::StoredConnection, ToolError> {
    if let Ok(id) = connection.parse::<i64>() {
        return repo
            .get(id)
            .map_err(tool_error)?
            .ok_or_else(|| unknown_connection(connection));
    }
    repo.list()
        .map_err(tool_error)?
        .into_iter()
        .find(|stored| stored.name == connection)
        .ok_or_else(|| unknown_connection(connection))
}

fn exec_sql(input: &Value) -> Result<String, ToolError> {
    if let Some(sql) = optional_str(input, "sql")? {
        return Ok(sql);
    }
    let file = required_str(input, "file")?;
    std::fs::read_to_string(&file).map_err(|error| ToolError::Failed {
        message: format!("failed to read SQL file `{file}`: {error}"),
    })
}

fn scoped_database_config(
    mut config: DbConnectionConfig,
    input: &Value,
) -> Result<DbConnectionConfig, ToolError> {
    if let Some(database) = optional_str(input, "database")?.filter(|value| !value.is_empty()) {
        config.database = Some(database);
    }
    Ok(config)
}

pub(super) fn required_str(input: &Value, key: &str) -> Result<String, ToolError> {
    optional_str(input, key)?.ok_or_else(|| ToolError::Failed {
        message: format!("missing required string field `{key}`"),
    })
}

pub(super) fn optional_str(input: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(ToolError::Failed {
            message: format!("field `{key}` must be a string"),
        }),
    }
}

fn unknown_connection(connection: &str) -> ToolError {
    ToolError::Failed {
        message: format!("unknown connection: {connection}"),
    }
}

pub(super) fn tool_error(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed {
        message: error.to_string(),
    }
}
