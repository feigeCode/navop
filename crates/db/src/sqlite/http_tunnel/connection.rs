use std::time::Instant;

use async_trait::async_trait;
use one_core::storage::DbConnectionConfig;
use tokio::sync::mpsc;

use super::client::{HttpTunnelClient, HttpTunnelError};
use super::config::HttpTunnelConfig;
use super::protocol::ProtocolError;
use super::result::statement_to_result;
use crate::DatabasePlugin;
use crate::connection::{BoundQuery, DbConnection, DbError, StreamingProgress};
use crate::executor::{ExecOptions, SqlResult, SqlSource};

pub(crate) struct HttpSqliteConnection {
    pub(super) config: DbConnectionConfig,
    pub(super) client: HttpTunnelClient,
    connected: bool,
}

impl HttpSqliteConnection {
    pub(crate) fn new(config: DbConnectionConfig) -> Result<Self, DbError> {
        let tunnel = HttpTunnelConfig::from_connection(&config)
            .map_err(|error| DbError::connection(error.to_string()))?
            .ok_or_else(|| DbError::connection("SQLite HTTP tunnel is not enabled"))?;
        let client = HttpTunnelClient::new(tunnel)
            .map_err(|error| DbError::connection(error.to_string()))?;
        Ok(Self {
            config,
            client,
            connected: false,
        })
    }

    pub(super) fn ensure_connected(&self) -> Result<(), DbError> {
        if self.connected {
            Ok(())
        } else {
            Err(DbError::NotConnected)
        }
    }
}

#[async_trait]
impl DbConnection for HttpSqliteConnection {
    fn config(&self) -> &DbConnectionConfig {
        &self.config
    }

    fn set_config_database(&mut self, database: Option<String>) {
        self.config.database = database;
    }

    fn supports_database_switch(&self) -> bool {
        false
    }

    async fn connect(&mut self) -> Result<(), DbError> {
        self.client
            .connect()
            .await
            .map_err(|error| DbError::connection(error.to_string()))?;
        self.connected = true;
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<(), DbError> {
        self.connected = false;
        Ok(())
    }

    async fn execute(
        &self,
        plugin: &dyn DatabasePlugin,
        script: &str,
        options: ExecOptions,
    ) -> Result<Vec<SqlResult>, DbError> {
        self.execute_remote(plugin, script, options).await
    }

    async fn query(&self, query: &str) -> Result<SqlResult, DbError> {
        self.ensure_connected()?;
        let start = Instant::now();
        match self.client.query(query).await {
            Ok(statement) => statement_to_result(statement, query.to_string(), start.elapsed()),
            Err(HttpTunnelError::Protocol(ProtocolError::Server { message, .. })) => {
                Ok(SqlResult::Error(crate::SqlErrorInfo {
                    sql: query.to_string(),
                    message,
                }))
            }
            Err(error) => Err(DbError::query(error.to_string())),
        }
    }

    async fn query_batches(
        &self,
        query: BoundQuery,
        tx: mpsc::Sender<SqlResult>,
    ) -> Result<(), DbError> {
        self.query_batches_remote(query, tx).await
    }

    async fn current_database(&self) -> Result<Option<String>, DbError> {
        Ok(self.config.database.clone())
    }

    async fn switch_database(&self, _database: &str) -> Result<(), DbError> {
        Err(DbError::NotSupported(
            "SQLite does not support switching databases. Each database is a separate file connection.".to_string(),
        ))
    }

    async fn execute_streaming(
        &self,
        plugin: &dyn DatabasePlugin,
        source: SqlSource,
        options: ExecOptions,
        sender: mpsc::Sender<StreamingProgress>,
    ) -> Result<(), DbError> {
        self.execute_streaming_remote(plugin, source, options, sender)
            .await
    }
}
