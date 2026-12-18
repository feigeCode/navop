use crate::DatabasePlugin;
use crate::executor::{ExecOptions, SqlResult, SqlSource};
use async_trait::async_trait;
use one_core::storage::DbConnectionConfig;
use serde_json::Value;
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::mpsc;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("connection error: {message}")]
    Connection {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },

    #[error("query error: {message}")]
    Query {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },

    #[error("transaction error: {message}")]
    Transaction {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },

    #[error("not connected to database")]
    NotConnected,

    #[error("operation not supported: {0}")]
    NotSupported(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl DbError {
    pub fn connection(message: impl Into<String>) -> Self {
        Self::Connection {
            message: message.into(),
            source: None,
        }
    }

    pub fn connection_with_source<E>(message: impl Into<String>, source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let message = format!("{}: {}", message.into(), source);
        Self::Connection {
            message,
            source: Some(Box::new(source)),
        }
    }

    pub fn query(message: impl Into<String>) -> Self {
        Self::Query {
            message: message.into(),
            source: None,
        }
    }

    pub fn query_with_source<E>(message: impl Into<String>, source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let message = format!("{}: {}", message.into(), source);
        Self::Query {
            message,
            source: Some(Box::new(source)),
        }
    }

    pub fn transaction(message: impl Into<String>) -> Self {
        Self::Transaction {
            message: message.into(),
            source: None,
        }
    }

    pub fn transaction_with_source<E>(message: impl Into<String>, source: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let message = format!("{}: {}", message.into(), source);
        Self::Transaction {
            message,
            source: Some(Box::new(source)),
        }
    }
}

/// 流式执行进度信息
#[derive(Clone, Debug)]
pub struct StreamingProgress {
    pub current: usize,
    pub total: usize,
    pub result: SqlResult,
    /// 已读取字节数（文件流式模式）
    pub bytes_read: u64,
    /// 文件总大小（文件流式模式，0 表示非文件模式）
    pub file_size: u64,
}

impl StreamingProgress {
    pub fn new(current: usize, total: usize, result: SqlResult) -> Self {
        Self {
            current,
            total,
            result,
            bytes_read: 0,
            file_size: 0,
        }
    }

    pub fn with_file_progress(
        current: usize,
        result: SqlResult,
        bytes_read: u64,
        file_size: u64,
    ) -> Self {
        Self {
            current,
            total: 0,
            result,
            bytes_read,
            file_size,
        }
    }

    /// 计算进度百分比
    /// 文件模式使用字节比例，脚本模式使用语句比例
    pub fn progress_percent(&self) -> f32 {
        if self.file_size > 0 {
            (self.bytes_read as f64 / self.file_size as f64 * 100.0) as f32
        } else if self.total > 0 {
            (self.current as f64 / self.total as f64 * 100.0) as f32
        } else {
            0.0
        }
    }
}

/// 不持有连接锁即可请求驱动取消当前语句的共享句柄。
///
/// 由 [`DbConnection::cancel_handle`] 返回，与连接共享取消状态；连接断开或
/// 不在执行中时 [`Self::cancel_current_operation`] 返回 [`DbError::NotConnected`]。
#[async_trait]
pub trait CancelHandle: Sync + Send {
    /// 请求驱动取消该连接上正在执行的语句。
    async fn cancel_current_operation(&self) -> Result<(), DbError>;
}

/// One prepared read-only statement. A full batch is followed by another
/// batch (possibly empty); the first short batch marks EOF.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundQuery {
    pub sql: String,
    pub params: Vec<crate::SqlValue>,
    pub batch_size: usize,
    pub single_page: bool,
}

#[async_trait]
pub trait DbConnection: Sync + Send {
    fn config(&self) -> &DbConnectionConfig;

    /// Update database field in config (used when connection's actual database changes)
    fn set_config_database(&mut self, database: Option<String>);

    /// Whether this database type supports switching database within a connection
    fn supports_database_switch(&self) -> bool {
        true
    }

    /// Whether an idle release should close the physical connection.
    ///
    /// File-backed engines such as DuckDB hold exclusive file handles, so keeping
    /// them idle in the shared session pool can block a later open of the file.
    fn close_on_release(&self) -> bool {
        false
    }

    async fn connect(&mut self) -> Result<(), DbError>;
    async fn disconnect(&mut self) -> Result<(), DbError>;
    async fn execute(
        &self,
        plugin: &dyn DatabasePlugin,
        script: &str,
        options: ExecOptions,
    ) -> Result<Vec<SqlResult>, DbError>;
    async fn query(&self, query: &str) -> Result<SqlResult, DbError>;

    async fn query_batches(
        &self,
        _query: BoundQuery,
        _tx: mpsc::Sender<SqlResult>,
    ) -> Result<(), DbError> {
        Err(DbError::NotSupported("prepared query batches".into()))
    }

    /// 驱动本地已判定连接死亡（语句必然尚未发出）时返回 `Some(true)`。
    ///
    /// 这是"发送前断连"最廉价的信号（零网络往返）：不同于执行后的错误文案，
    /// 它不依赖字符串归类。默认 `None`（驱动无法本地判死），探活退回有界
    /// ping（见 `probe_session_liveness`）。
    ///
    /// [`execute_session`]: crate::manager::GlobalDbState::execute_session
    fn connection_closed_locally(&self) -> Option<bool> {
        None
    }

    /// 探活语句：默认 `SELECT 1`，驱动可换成更廉价的形式（如 Oracle 的
    /// `ping_query`）。探活只验证连接可达，不触碰事务/会话状态。
    fn ping_query(&self) -> &'static str {
        "SELECT 1"
    }

    async fn driver_request_value(&self, _method: &str, _params: Value) -> Result<Value, DbError> {
        Err(DbError::NotSupported(
            "driver request is not supported by this connection".to_string(),
        ))
    }

    /// 请求驱动取消当前正在执行的语句。
    ///
    /// 与直接 drop 掉执行 future 不同，本方法让服务端尽快停止语句（例如
    /// `pg_cancel_backend` / `KILL QUERY`），从而不必断开整个会话。默认实现
    /// 返回 [`DbError::NotSupported`]，调用方应回退为断开会话。
    async fn cancel_current_operation(&self) -> Result<(), DbError> {
        Err(DbError::NotSupported(
            "cancelling the current statement is not supported by this connection".to_string(),
        ))
    }

    /// 返回一个不需要连接锁即可中断当前语句的共享句柄。
    ///
    /// 执行中的语句持有连接的独占借用，取消路径只能通过这个句柄请求驱动取消
    /// （`pg_cancel_backend` / `KILL QUERY`）。默认 `None` 表示驱动不支持，
    /// 调用方应回退为断开会话。句柄与连接共享取消状态，重连后自动指向新会话。
    fn cancel_handle(&self) -> Option<Arc<dyn CancelHandle + Send + Sync>> {
        None
    }

    async fn ping(&self) -> Result<(), DbError> {
        match self.query(self.ping_query()).await? {
            SqlResult::Error(error) => Err(DbError::connection(format!(
                "connection ping failed: {}",
                error.message
            ))),
            _ => Ok(()),
        }
    }

    /// Get current database/schema name from the connection
    async fn current_database(&self) -> Result<Option<String>, DbError>;

    /// Switch to a different database
    async fn switch_database(&self, database: &str) -> Result<(), DbError>;

    /// Switch to a different schema within the current database
    /// For PostgreSQL: SET search_path TO schema
    /// For Oracle: Uses switch_database instead (schema = user)
    /// Other databases: No-op (use schema table in SQL)
    async fn switch_schema(&self, _schema: &str) -> Result<(), DbError> {
        Ok(())
    }

    async fn execute_streaming(
        &self,
        plugin: &dyn DatabasePlugin,
        source: SqlSource,
        options: ExecOptions,
        sender: mpsc::Sender<StreamingProgress>,
    ) -> Result<(), DbError>;
}
