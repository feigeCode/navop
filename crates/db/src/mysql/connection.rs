use std::time::{Duration, Instant};

use async_trait::async_trait;
use mysql_async::{Conn, Opts, OptsBuilder, SslOpts, prelude::*};

use one_core::storage::DbConnectionConfig;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

/// TCP keepalive 空闲间隔（毫秒）：与 SSH 侧 keepalive 默认 30s 对齐。
const TCP_KEEPALIVE_MS: u32 = 30_000;

use crate::connection::{CancelHandle, DbConnection, DbError, StreamingProgress};
use crate::executor::{
    ExecOptions, ExecResult, QueryColumnMeta, QueryResult, SqlErrorInfo, SqlResult, SqlSource,
};
use crate::mysql::codec;
use crate::rustls_provider::ensure_rustls_crypto_provider;
use crate::ssh_tunnel::{resolve_connection_target, resolve_tunnel_destination};
use crate::{DatabasePlugin, FieldType, format_message, truncate_str};
use connection_tunnel::TunnelGuard;
use db_value::{ColumnDescriptor, Nullability, ResultBatch, ResultRow};

fn is_mysql_access_denied(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("access denied for user")
}

pub struct MysqlDbConnection {
    config: DbConnectionConfig,
    conn: Arc<Mutex<Option<Conn>>>,
    tunnel: Option<TunnelGuard>,
    /// 当前会话 id（`Conn::id()`），供 `KILL QUERY` 中断正在执行的语句。
    /// 主连接被长语句占用时无法再查询它，因此在 `connect` 时记录。
    connection_id: Arc<Mutex<Option<u32>>>,
}

impl MysqlDbConnection {
    const DEFAULT_MYSQL_CHARSET: &str = "utf8mb4";
    const LEGACY_MYSQL_CHARSET: &str = "utf8";
    const MYSQL_UTF8MB4_MIN_VERSION: (u16, u16, u16) = (5, 5, 3);

    pub fn new(config: DbConnectionConfig) -> Self {
        Self {
            connection_id: Arc::new(Mutex::new(None)),
            config,
            conn: Arc::new(Mutex::new(None)),
            tunnel: None,
        }
    }

    fn build_ssl_opts(config: &DbConnectionConfig) -> Option<SslOpts> {
        ensure_rustls_crypto_provider();

        let require_ssl = config.get_param_bool("require_ssl");
        let verify_ca = config
            .get_param("verify_ca")
            .map(|value| value != "false")
            .unwrap_or(true);
        let verify_identity = config
            .get_param("verify_identity")
            .map(|value| value != "false")
            .unwrap_or(true);
        let root_cert_path = config
            .get_param("ssl_root_cert_path")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty());
        let hostname_override = config
            .get_param("tls_hostname_override")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty());

        if !require_ssl {
            return None;
        }

        let mut ssl_opts = SslOpts::default();
        if let Some(root_cert_path) = root_cert_path {
            ssl_opts = ssl_opts.with_root_certs(vec![PathBuf::from(root_cert_path).into()]);
        }
        if !verify_ca {
            ssl_opts = ssl_opts.with_danger_accept_invalid_certs(true);
        }
        if !verify_identity {
            ssl_opts = ssl_opts.with_danger_skip_domain_validation(true);
        }
        if let Some(hostname_override) = hostname_override {
            ssl_opts =
                ssl_opts.with_danger_tls_hostname_override(Some(hostname_override.to_string()));
        }

        Some(ssl_opts)
    }

    fn configured_charset(config: &DbConnectionConfig) -> Option<&str> {
        config
            .get_param("charset")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }

    fn session_charset(config: &DbConnectionConfig, server_version: (u16, u16, u16)) -> &str {
        Self::configured_charset(config).unwrap_or_else(|| {
            if server_version >= Self::MYSQL_UTF8MB4_MIN_VERSION {
                Self::DEFAULT_MYSQL_CHARSET
            } else {
                Self::LEGACY_MYSQL_CHARSET
            }
        })
    }

    fn get_connect_timeout_secs(config: &DbConnectionConfig) -> u64 {
        config.get_param_as::<u64>("connect_timeout").unwrap_or(30)
    }

    /// 构造到 `host:port` 的连接选项；`connect` 与取消用的辅助连接共用。
    fn connect_opts(config: &DbConnectionConfig, host: &str, port: u16) -> OptsBuilder {
        let mut opts_builder = OptsBuilder::default()
            .ip_or_hostname(host)
            .tcp_port(port)
            .user(Some(&config.username))
            .pass(Some(&config.password))
            // 禁用 prefer_socket：远程数据库管理工具始终走 TCP,
            // 同时避免驱动在握手后查询 `@@socket`,从而兼容 StarRocks/Doris
            // 等不支持该系统变量的 MySQL 协议兼容引擎(GitHub issue #36)。
            .prefer_socket(false)
            // TCP keepalive：空闲期让中间设备/NAT 看到 probe，尽早暴露被丢弃的死连接，
            // 避免长时间挂机后第一次查询才挂在已死 socket 上。
            .tcp_keepalive(Some(TCP_KEEPALIVE_MS));

        if let Some(ref db) = config.database {
            opts_builder = opts_builder.db_name(Some(db));
        }
        if let Some(ssl_opts) = Self::build_ssl_opts(config) {
            opts_builder = opts_builder.ssl_opts(ssl_opts);
        }
        opts_builder
    }

    fn build_init_commands(
        config: &DbConnectionConfig,
        server_version: (u16, u16, u16),
    ) -> Result<Vec<String>, DbError> {
        let configured_charset = Self::configured_charset(config);
        let collation = config
            .get_param("collation")
            .map(|value| value.trim())
            .filter(|value| !value.is_empty());

        if configured_charset.is_none() && collation.is_some() {
            return Err(DbError::connection(
                "collation requires charset for MySQL connection".to_string(),
            ));
        }
        let charset = Self::session_charset(config, server_version);

        Self::validate_mysql_identifier("charset", charset)?;
        if configured_charset.is_none() {
            return Ok(vec![format!("SET character_set_results = {charset}")]);
        }
        let mut command = format!("SET NAMES {}", charset);

        if let Some(collation) = collation {
            Self::validate_mysql_identifier("collation", collation)?;
            command.push_str(&format!(" COLLATE {}", collation));
        }

        Ok(vec![command])
    }

    fn validate_mysql_identifier(field_name: &str, value: &str) -> Result<(), DbError> {
        if value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return Ok(());
        }

        Err(DbError::connection(format!(
            "invalid MySQL {}: only letters, numbers, and underscores are allowed",
            field_name
        )))
    }

    fn enrich_connect_error_message(config: &DbConnectionConfig, message: &str) -> String {
        if !config.get_param_bool("ssh_tunnel_enabled") || !is_mysql_access_denied(message) {
            return message.to_string();
        }

        let destination = resolve_tunnel_destination(config);
        format!(
            "{message}. SSH tunnel target is {}:{}. Check that the MySQL user host grants allow this source, for example `{}@localhost`, `{}@127.0.0.1`, or `{}@%`.",
            destination.host, destination.port, config.username, config.username, config.username
        )
    }

    fn build_exec_result(sql: String, rows_affected: u64, elapsed_ms: u128) -> SqlResult {
        let message = format_message(&sql, rows_affected);
        SqlResult::Exec(ExecResult {
            sql,
            rows_affected,
            elapsed_ms,
            message: Some(message),
        })
    }

    async fn process_query_result<'a, 't, P>(
        mut query_result: mysql_async::QueryResult<'a, 't, P>,
        sql: String,
        elapsed_ms: u128,
    ) -> Result<SqlResult, DbError>
    where
        P: Protocol,
    {
        let columns_arc = query_result.columns();
        let affected_rows = query_result.affected_rows();

        if columns_arc.is_none()
            || columns_arc
                .as_ref()
                .is_none_or(|cols: &Arc<[mysql_async::Column]>| cols.is_empty())
        {
            return Ok(Self::build_exec_result(sql, affected_rows, elapsed_ms));
        }

        let columns_arc = columns_arc.unwrap();

        Self::read_page(&mut query_result, &columns_arc, sql, elapsed_ms, usize::MAX).await
    }

    async fn read_page<P: Protocol>(
        query_result: &mut mysql_async::QueryResult<'_, '_, P>,
        columns_arc: &[mysql_async::Column],
        sql: String,
        elapsed_ms: u128,
        limit: usize,
    ) -> Result<SqlResult, DbError> {
        let encodings: Vec<codec::MysqlResultEncoding> = columns_arc
            .iter()
            .map(|col: &mysql_async::Column| codec::result_encoding(col.character_set()))
            .collect();

        let column_meta: Vec<QueryColumnMeta> = columns_arc
            .iter()
            .zip(&encodings)
            .map(|(col, encoding)| {
                let name = col.name_str().to_string();
                let db_type = format!("{:?}", col.column_type());
                QueryColumnMeta::new(name, db_type).with_result_encoding(
                    encoding.charset.clone(),
                    encoding.collation.clone(),
                    Some(encoding.collation_id),
                )
            })
            .collect();

        let descriptors: Vec<ColumnDescriptor> = columns_arc
            .iter()
            .zip(&encodings)
            .enumerate()
            .map(|(index, (col, encoding))| {
                let native_type = format!("{:?}", col.column_type());
                ColumnDescriptor {
                    id: format!("column:{index}"),
                    label: col.name_str().to_string(),
                    logical_type: format!("{:?}", FieldType::from_db_type(&native_type)),
                    native_type,
                    nullable: Nullability::Yes,
                    charset: encoding.charset.clone(),
                    collation: encoding.collation.clone(),
                    precision: None,
                    scale: None,
                }
            })
            .collect();

        let mut batch_rows = Vec::new();
        let mut display_rows = Vec::new();
        while batch_rows.len() < limit {
            let Some(row) = query_result
                .next()
                .await
                .map_err(|e| DbError::query_with_source("failed to fetch row", e))?
            else {
                break;
            };
            let row_index = batch_rows.len();
            let mut cells = Vec::with_capacity(columns_arc.len());
            let mut display_row = Vec::with_capacity(columns_arc.len());
            for (column_index, value) in row.unwrap().into_iter().enumerate() {
                let (state, display) = codec::decode_cell(value, columns_arc.get(column_index));
                cells.push(state);
                display_row.push(display);
            }
            batch_rows.push(ResultRow {
                id: row_index as u64,
                cells,
            });
            display_rows.push(display_row);
        }

        let batch = ResultBatch::try_new(0, descriptors, batch_rows, true).map_err(|error| {
            DbError::query(format!("failed to build typed result batch: {error}"))
        })?;
        let mut result =
            QueryResult::from_typed_batch(sql, batch, elapsed_ms).map_err(|error| {
                DbError::query(format!("failed to build typed query result: {error}"))
            })?;

        // `from_typed_batch` derives `column_meta` without the raw wire
        // collation ID and projects binary values with a generic hex preview,
        // so restore the pre-typed MySQL metadata and bounded display.
        result.column_meta = column_meta;
        result.rows = display_rows;

        Ok(SqlResult::Query(result))
    }

    async fn execute_single(conn: &mut Conn, sql: &str) -> Result<SqlResult, DbError> {
        let start = Instant::now();
        let sql_string = sql.to_string();
        let sql_preview = if sql.len() > 1000 {
            format!("{}...", truncate_str(sql, 1000))
        } else {
            sql.to_string()
        };
        debug!("[MySQL] Executing SQL: {}", sql_preview);

        match conn.query_iter(sql).await {
            Ok(query_result) => {
                let elapsed_ms = start.elapsed().as_millis();
                debug!("[MySQL] Query submitted successfully, processing result...");
                Self::process_query_result(query_result, sql_string, elapsed_ms).await
            }
            Err(e) => {
                error!(
                    "[MySQL] Query execution failed: {}, SQL: {}",
                    e, sql_preview
                );
                Ok(SqlResult::Error(SqlErrorInfo {
                    sql: sql_string,
                    message: e.to_string(),
                }))
            }
        }
    }
    /// 用一条辅助连接执行 `KILL QUERY <id>`，中断主连接上正在执行的语句。
    ///
    /// 主连接此时被该语句占用，不能用它自己发 `KILL`；辅助连接复用同一组
    /// 连接选项（含 TLS / 隧道本地地址），用完即丢弃。`KILL QUERY` 只终止
    /// 当前语句，会话本身保持可用。
    async fn cancel_running_query(
        connection_id: Option<u32>,
        config: &DbConnectionConfig,
    ) -> Result<(), DbError> {
        const CANCEL_CONNECT_TIMEOUT_SECS: u64 = 10;
        let Some(connection_id) = connection_id else {
            return Err(DbError::NotConnected);
        };
        let target = resolve_connection_target(config).await?;
        let opts = Opts::from(Self::connect_opts(config, &target.host, target.port));
        let mut kill_conn = match timeout(
            Duration::from_secs(CANCEL_CONNECT_TIMEOUT_SECS),
            Conn::new(opts),
        )
        .await
        {
            Ok(Ok(conn)) => conn,
            Ok(Err(error)) => {
                drop(target.tunnel);
                return Err(DbError::connection_with_source(
                    "failed to open a helper connection to cancel the running statement",
                    error,
                ));
            }
            Err(_) => {
                drop(target.tunnel);
                return Err(DbError::connection(
                    "timed out opening a helper connection to cancel the running statement",
                ));
            }
        };
        let result = kill_conn
            .query_drop(format!("KILL QUERY {connection_id}"))
            .await;
        // 辅助连接的关闭与 drop 只是清理，不覆盖取消本身的结果。
        let _ = kill_conn.disconnect().await;
        result.map_err(|error| {
            DbError::query(format!(
                "KILL QUERY {connection_id} failed: {}",
                Self::enrich_connect_error_message(config, &error.to_string())
            ))
        })
    }
}

/// 脱离连接锁的取消句柄：共享会话 id 与连接配置，用辅助连接执行 `KILL QUERY`。
struct MysqlCancelHandle {
    connection_id: Arc<Mutex<Option<u32>>>,
    config: DbConnectionConfig,
}

#[async_trait]
impl CancelHandle for MysqlCancelHandle {
    async fn cancel_current_operation(&self) -> Result<(), DbError> {
        let connection_id = *self.connection_id.lock().await;
        MysqlDbConnection::cancel_running_query(connection_id, &self.config).await
    }
}

#[async_trait]
impl DbConnection for MysqlDbConnection {
    async fn query_batches(
        &self,
        request: crate::BoundQuery,
        tx: mpsc::Sender<SqlResult>,
    ) -> Result<(), DbError> {
        use crate::SqlValue;
        use mysql_async::Value;
        let params = request
            .params
            .into_iter()
            .map(|value| match value {
                SqlValue::Null => Value::NULL,
                SqlValue::Bool(v) => Value::Int(i64::from(v)),
                SqlValue::Int(v) => Value::Int(v),
                SqlValue::Float(v) => Value::Double(v),
                SqlValue::String(v) => Value::Bytes(v.into_bytes()),
                SqlValue::Bytes(v) => Value::Bytes(v),
                SqlValue::Json(v) => Value::Bytes(v.to_string().into_bytes()),
            })
            .collect::<Vec<_>>();
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;
        let start = Instant::now();
        let mut result = conn
            .exec_iter(&request.sql, params)
            .await
            .map_err(|e| DbError::query(e.to_string()))?;
        let columns = result
            .columns()
            .ok_or_else(|| DbError::query("expected a result set"))?;
        while !tx.is_closed() {
            let batch = Self::read_page(
                &mut result,
                &columns,
                request.sql.clone(),
                start.elapsed().as_millis(),
                request.batch_size,
            )
            .await?;
            let last = request.single_page
                || !matches!(&batch, SqlResult::Query(q) if q.rows.len() == request.batch_size);
            if tx.send(batch).await.is_err() || last {
                break;
            }
        }
        Ok(())
    }

    fn config(&self) -> &DbConnectionConfig {
        &self.config
    }

    fn set_config_database(&mut self, database: Option<String>) {
        self.config.database = database;
    }

    async fn connect(&mut self) -> Result<(), DbError> {
        let config = &self.config;
        info!("[MySQL] Connecting to {}:{}", config.host, config.port);
        let target = resolve_connection_target(config).await?;
        self.tunnel = target.tunnel;

        let opts_builder = Self::connect_opts(config, &target.host, target.port);

        // 获取连接超时，默认 30 秒
        let connect_timeout_secs = Self::get_connect_timeout_secs(config);

        debug!(
            "[MySQL] Establishing connection with timeout {}s...",
            connect_timeout_secs
        );
        let opts = Opts::from(opts_builder);
        let connect_timeout = Duration::from_secs(connect_timeout_secs);
        let connect_started = Instant::now();

        // 使用 tokio::timeout 包装连接操作
        let conn_result = timeout(connect_timeout, Conn::new(opts)).await;

        let mut conn = match conn_result {
            Ok(Ok(conn)) => conn,
            Ok(Err(e)) => {
                error!("[MySQL] Connection failed: {}", e);
                let message = Self::enrich_connect_error_message(config, &e.to_string());
                return Err(DbError::Connection {
                    message: format!("failed to connect: {message}"),
                    source: Some(Box::new(e)),
                });
            }
            Err(_) => {
                error!(
                    "[MySQL] Connection timed out after {}s",
                    connect_timeout_secs
                );
                return Err(DbError::connection(format!(
                    "connection timed out after {}s",
                    connect_timeout_secs
                )));
            }
        };

        let init_commands = Self::build_init_commands(config, conn.server_version())?;
        debug!("[MySQL] Applying init commands: {:?}", init_commands);
        for command in init_commands {
            let Some(remaining) = connect_timeout.checked_sub(connect_started.elapsed()) else {
                return Err(DbError::connection(format!(
                    "MySQL connection initialization timed out after {connect_timeout_secs}s"
                )));
            };
            match timeout(remaining, conn.query_drop(&command)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    return Err(DbError::connection_with_source(
                        format!("failed to initialize MySQL session with `{command}`"),
                        error,
                    ));
                }
                Err(_) => {
                    return Err(DbError::connection(format!(
                        "MySQL connection initialization timed out after {connect_timeout_secs}s"
                    )));
                }
            }
        }
        let connection_id = conn.id();
        {
            let mut guard = self.conn.lock().await;
            *guard = Some(conn);
        }
        *self.connection_id.lock().await = Some(connection_id);

        info!("[MySQL] Connected successfully (connection id {connection_id})");
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<(), DbError> {
        debug!("[MySQL] Disconnecting...");
        let conn_opt = {
            let mut guard = self.conn.lock().await;
            guard.take()
        };

        *self.connection_id.lock().await = None;
        if let Some(conn) = conn_opt {
            conn.disconnect().await.map_err(|e| {
                error!("[MySQL] Disconnect failed: {}", e);
                DbError::connection_with_source("failed to disconnect", e)
            })?;
        }

        info!("[MySQL] Disconnected");
        self.tunnel = None;
        Ok(())
    }

    async fn execute(
        &self,
        plugin: &dyn DatabasePlugin,
        script: &str,
        options: ExecOptions,
    ) -> Result<Vec<SqlResult>, DbError> {
        debug!(
            "[MySQL] execute() called, transactional={}, stop_on_error={}",
            options.transactional, options.stop_on_error
        );
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;

        let parser = plugin
            .create_parser(SqlSource::Script(script.to_string()))
            .map_err(|e| DbError::query(format!("Failed to create parser: {}", e)))?;
        let statements: Vec<String> = parser
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| DbError::query_with_source("failed to parse SQL script", e))?
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        debug!("[MySQL] Split into {} statement(s)", statements.len());
        let mut results = Vec::new();

        if options.transactional {
            debug!("[MySQL] Starting transaction...");
            let mut tx = conn
                .start_transaction(Default::default())
                .await
                .map_err(|e| {
                    error!("[MySQL] Failed to begin transaction: {}", e);
                    DbError::transaction_with_source("failed to begin transaction", e)
                })?;

            for (idx, sql) in statements.iter().enumerate() {
                let sql = sql.trim();
                if sql.is_empty() {
                    continue;
                }
                if options.is_cancelled() {
                    results.push(options.cancelled_result(sql));
                    break;
                }

                let sql_to_execute = plugin.apply_query_max_rows(sql, options.max_rows);
                let sql_to_execute = sql_to_execute.as_str();
                let sql_preview = if sql_to_execute.len() > 200 {
                    format!("{}...", truncate_str(sql_to_execute, 200))
                } else {
                    sql_to_execute.to_string()
                };
                debug!(
                    "[MySQL] TX executing statement {}/{}: {}",
                    idx + 1,
                    statements.len(),
                    sql_preview
                );
                let start = Instant::now();

                let result = match tx.query_iter(sql_to_execute).await {
                    Ok(query_result) => {
                        let elapsed_ms = start.elapsed().as_millis();
                        match Self::process_query_result(
                            query_result,
                            sql_to_execute.to_string(),
                            elapsed_ms,
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(e) => {
                                error!(
                                    "[MySQL] TX failed to process result: {}, SQL: {}",
                                    e, sql_preview
                                );
                                SqlResult::Error(SqlErrorInfo {
                                    sql: sql_to_execute.to_string(),
                                    message: e.to_string(),
                                })
                            }
                        }
                    }
                    Err(e) => {
                        error!(
                            "[MySQL] TX query execution failed: {}, SQL: {}",
                            e, sql_preview
                        );
                        SqlResult::Error(SqlErrorInfo {
                            sql: sql_to_execute.to_string(),
                            message: e.to_string(),
                        })
                    }
                };

                let is_error = result.is_error();
                results.push(result.with_original_sql(sql));

                if is_error {
                    debug!(
                        "[MySQL] TX statement {}/{} returned error, will rollback",
                        idx + 1,
                        statements.len()
                    );
                    break;
                }
            }

            let has_error = results.iter().any(|r| r.is_error());
            if has_error {
                debug!("[MySQL] Rolling back transaction...");
                tx.rollback().await.map_err(|e| {
                    error!("[MySQL] Failed to rollback: {}", e);
                    DbError::transaction_with_source("failed to rollback", e)
                })?;
                debug!("[MySQL] Transaction rolled back");
            } else {
                debug!("[MySQL] Committing transaction...");
                tx.commit().await.map_err(|e| {
                    error!("[MySQL] Failed to commit: {}", e);
                    DbError::transaction_with_source("failed to commit", e)
                })?;
                debug!("[MySQL] Transaction committed");
            }
        } else {
            for (idx, sql) in statements.iter().enumerate() {
                let sql = sql.trim();
                if sql.is_empty() {
                    continue;
                }
                if options.is_cancelled() {
                    results.push(options.cancelled_result(sql));
                    break;
                }

                debug!(
                    "[MySQL] Executing statement {}/{}",
                    idx + 1,
                    statements.len()
                );
                let sql_to_execute = plugin.apply_query_max_rows(sql, options.max_rows);
                let result = Self::execute_single(conn, sql_to_execute.as_ref()).await?;

                let is_error = result.is_error();
                if is_error {
                    debug!(
                        "[MySQL] Statement {}/{} returned error",
                        idx + 1,
                        statements.len()
                    );
                }
                results.push(result.with_original_sql(sql));

                if is_error && options.stop_on_error {
                    debug!("[MySQL] Stopping execution due to error (stop_on_error=true)");
                    break;
                }
            }
        }

        debug!(
            "[MySQL] execute() completed with {} result(s)",
            results.len()
        );
        Ok(results)
    }

    /// 请求驱动取消当前语句：共享会话 id 仍可用时用辅助连接 `KILL QUERY`。
    async fn cancel_current_operation(&self) -> Result<(), DbError> {
        let connection_id = *self.connection_id.lock().await;
        Self::cancel_running_query(connection_id, &self.config).await
    }

    fn cancel_handle(&self) -> Option<Arc<dyn CancelHandle + Send + Sync>> {
        Some(Arc::new(MysqlCancelHandle {
            connection_id: Arc::clone(&self.connection_id),
            config: self.config.clone(),
        }))
    }

    /// 驱动级 `COM_PING`：不走查询通道、不进 general log，是 MySQL 探活的
    /// 权威信号（dbx 的 keepalive 也用它）。连接已被驱动回收时返回
    /// `NotConnected`，同样判死。
    async fn ping(&self) -> Result<(), DbError> {
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;
        conn.ping().await.map_err(|error| {
            warn!("[MySQL] liveness ping failed: {error}");
            DbError::connection(format!("connection ping failed: {error}"))
        })
    }

    async fn query(&self, query: &str) -> Result<SqlResult, DbError> {
        debug!("[MySQL] query() called");
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;
        Self::execute_single(conn, query).await
    }

    async fn current_database(&self) -> Result<Option<String>, DbError> {
        debug!("[MySQL] Querying current database");
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;

        let result: Option<Option<String>> =
            conn.query_first("SELECT DATABASE()").await.map_err(|e| {
                error!("[MySQL] Failed to get current database: {}", e);
                DbError::query_with_source("failed to get current database", e)
            })?;

        let db = result.flatten();
        debug!("[MySQL] Current database: {:?}", db);
        Ok(db)
    }

    async fn switch_database(&self, database: &str) -> Result<(), DbError> {
        debug!("[MySQL] Switching to database: {}", database);
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;

        let sql = format!("USE `{}`", database.replace("`", "``"));
        debug!("[MySQL] Executing: {}", sql);
        conn.query_drop(&sql).await.map_err(|e| {
            error!("[MySQL] Failed to switch database: {}, SQL: {}", e, sql);
            DbError::query_with_source("failed to switch database", e)
        })?;

        info!("[MySQL] Switched to database: {}", database);
        Ok(())
    }

    async fn execute_streaming(
        &self,
        plugin: &dyn DatabasePlugin,
        source: SqlSource,
        options: ExecOptions,
        sender: mpsc::Sender<StreamingProgress>,
    ) -> Result<(), DbError> {
        debug!(
            "[MySQL] execute_streaming() called, transactional={}, streaming={}",
            options.transactional, options.streaming
        );
        let mut guard = self.conn.lock().await;
        let conn = guard.as_mut().ok_or(DbError::NotConnected)?;

        let total_size = source.file_size().unwrap_or(0);
        let is_file_source = source.is_file();

        let mut parser = plugin
            .create_parser(source)
            .map_err(|e| DbError::query(format!("Failed to create parser: {}", e)))?;

        if options.streaming || is_file_source {
            let mut current = 0usize;
            let mut has_error = false;

            if options.transactional {
                debug!("[MySQL] Starting transaction for streaming...");
                let mut tx = conn
                    .start_transaction(Default::default())
                    .await
                    .map_err(|e| {
                        error!("[MySQL] Failed to begin transaction: {}", e);
                        DbError::transaction_with_source("failed to begin transaction", e)
                    })?;

                while let Some(stmt_result) = parser.next() {
                    let bytes_read = parser.bytes_read();
                    let sql = match stmt_result {
                        Ok(s) if !s.trim().is_empty() => s,
                        Ok(_) => continue,
                        Err(e) => {
                            let progress = StreamingProgress::with_file_progress(
                                current,
                                SqlResult::Error(SqlErrorInfo {
                                    sql: String::new(),
                                    message: format!("Parse error: {}", e),
                                }),
                                bytes_read,
                                total_size,
                            );
                            let _ = sender.send(progress).await;
                            has_error = true;
                            break;
                        }
                    };

                    current += 1;
                    let sql_to_execute = plugin.apply_query_max_rows(&sql, options.max_rows);
                    let sql_to_execute = sql_to_execute.as_str();
                    let sql_preview = if sql_to_execute.len() > 200 {
                        format!("{}...", truncate_str(sql_to_execute, 200))
                    } else {
                        sql_to_execute.to_string()
                    };
                    debug!("[MySQL] Streaming TX statement {}", current);
                    let start = Instant::now();

                    let result = match tx.query_iter(sql_to_execute).await {
                        Ok(query_result) => {
                            let elapsed_ms = start.elapsed().as_millis();
                            match Self::process_query_result(
                                query_result,
                                sql_to_execute.to_string(),
                                elapsed_ms,
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(e) => {
                                    error!(
                                        "[MySQL] Streaming TX failed to process result: {}, SQL: {}",
                                        e, sql_preview
                                    );
                                    SqlResult::Error(SqlErrorInfo {
                                        sql: sql_to_execute.to_string(),
                                        message: e.to_string(),
                                    })
                                }
                            }
                        }
                        Err(e) => {
                            error!(
                                "[MySQL] Streaming TX query failed: {}, SQL: {}",
                                e, sql_preview
                            );
                            SqlResult::Error(SqlErrorInfo {
                                sql: sql_to_execute.to_string(),
                                message: e.to_string(),
                            })
                        }
                    };

                    let result = result.with_original_sql(sql.as_str());
                    let is_error = result.is_error();
                    if is_error {
                        has_error = true;
                    }

                    let progress = StreamingProgress::with_file_progress(
                        current, result, bytes_read, total_size,
                    );
                    if sender.send(progress).await.is_err() {
                        has_error = true;
                        break;
                    }

                    if is_error {
                        break;
                    }
                }

                if has_error {
                    tx.rollback().await.map_err(|e| {
                        error!("[MySQL] Failed to rollback streaming transaction: {}", e);
                        DbError::transaction_with_source(
                            "failed to rollback streaming transaction",
                            e,
                        )
                    })?;
                } else {
                    tx.commit().await.map_err(|e| {
                        error!("[MySQL] Failed to commit streaming transaction: {}", e);
                        DbError::transaction_with_source(
                            "failed to commit streaming transaction",
                            e,
                        )
                    })?;
                }
            } else {
                while let Some(stmt_result) = parser.next() {
                    let bytes_read = parser.bytes_read();
                    let sql = match stmt_result {
                        Ok(s) if !s.trim().is_empty() => s,
                        Ok(_) => continue,
                        Err(e) => {
                            let progress = StreamingProgress::with_file_progress(
                                current,
                                SqlResult::Error(SqlErrorInfo {
                                    sql: String::new(),
                                    message: format!("Parse error: {}", e),
                                }),
                                bytes_read,
                                total_size,
                            );
                            let _ = sender.send(progress).await;
                            if options.stop_on_error {
                                break;
                            }
                            continue;
                        }
                    };

                    current += 1;
                    debug!("[MySQL] Streaming statement {}", current);

                    let sql_to_execute = plugin.apply_query_max_rows(&sql, options.max_rows);
                    let result = match Self::execute_single(conn, sql_to_execute.as_ref()).await {
                        Ok(r) => r,
                        Err(e) => {
                            let sql_preview = if sql.len() > 200 {
                                format!("{}...", truncate_str(&sql, 200))
                            } else {
                                sql.clone()
                            };
                            error!(
                                "[MySQL] Streaming statement {} failed: {}, SQL: {}",
                                current, e, sql_preview
                            );
                            SqlResult::Error(SqlErrorInfo {
                                sql: sql.clone(),
                                message: e.to_string(),
                            })
                        }
                    };

                    let result = result.with_original_sql(sql.as_str());
                    let is_error = result.is_error();
                    let progress = StreamingProgress::with_file_progress(
                        current, result, bytes_read, total_size,
                    );
                    if sender.send(progress).await.is_err() {
                        break;
                    }

                    if is_error && options.stop_on_error {
                        break;
                    }
                }
            }
        } else {
            let statements: Vec<String> = parser
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| DbError::query_with_source("failed to parse SQL script", e))?
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let total = statements.len();
            debug!("[MySQL] Streaming {} statement(s)", total);

            if total == 0 {
                debug!("[MySQL] No statements to execute");
                return Ok(());
            }

            if options.transactional {
                debug!("[MySQL] Starting transaction for streaming...");
                let mut tx = conn
                    .start_transaction(Default::default())
                    .await
                    .map_err(|e| {
                        error!("[MySQL] Failed to begin transaction: {}", e);
                        DbError::transaction_with_source("failed to begin transaction", e)
                    })?;

                let mut has_error = false;

                for (index, sql) in statements.into_iter().enumerate() {
                    let current = index + 1;
                    let sql_to_execute = plugin.apply_query_max_rows(&sql, options.max_rows);
                    let sql_to_execute = sql_to_execute.as_str();
                    let sql_preview = if sql_to_execute.len() > 200 {
                        format!("{}...", truncate_str(sql_to_execute, 200))
                    } else {
                        sql_to_execute.to_string()
                    };
                    debug!("[MySQL] Streaming TX statement {}/{}", current, total);
                    let start = Instant::now();

                    let result = match tx.query_iter(sql_to_execute).await {
                        Ok(query_result) => {
                            let elapsed_ms = start.elapsed().as_millis();
                            match Self::process_query_result(
                                query_result,
                                sql_to_execute.to_string(),
                                elapsed_ms,
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(e) => {
                                    error!(
                                        "[MySQL] Streaming TX failed to process result: {}, SQL: {}",
                                        e, sql_preview
                                    );
                                    SqlResult::Error(SqlErrorInfo {
                                        sql: sql_to_execute.to_string(),
                                        message: e.to_string(),
                                    })
                                }
                            }
                        }
                        Err(e) => {
                            error!(
                                "[MySQL] Streaming TX query failed: {}, SQL: {}",
                                e, sql_preview
                            );
                            SqlResult::Error(SqlErrorInfo {
                                sql: sql_to_execute.to_string(),
                                message: e.to_string(),
                            })
                        }
                    };

                    let result = result.with_original_sql(sql.as_str());
                    let is_error = result.is_error();
                    if is_error {
                        has_error = true;
                    }

                    let progress = StreamingProgress::new(current, total, result);
                    if sender.send(progress).await.is_err() {
                        has_error = true;
                        break;
                    }

                    if is_error {
                        break;
                    }
                }

                if has_error {
                    tx.rollback().await.map_err(|e| {
                        error!("[MySQL] Failed to rollback streaming transaction: {}", e);
                        DbError::transaction_with_source(
                            "failed to rollback streaming transaction",
                            e,
                        )
                    })?;
                } else {
                    tx.commit().await.map_err(|e| {
                        error!("[MySQL] Failed to commit streaming transaction: {}", e);
                        DbError::transaction_with_source(
                            "failed to commit streaming transaction",
                            e,
                        )
                    })?;
                }
            } else {
                for (index, sql) in statements.into_iter().enumerate() {
                    let current = index + 1;
                    debug!("[MySQL] Streaming statement {}/{}", current, total);

                    let sql_to_execute = plugin.apply_query_max_rows(&sql, options.max_rows);
                    let result = match Self::execute_single(conn, sql_to_execute.as_ref()).await {
                        Ok(r) => r,
                        Err(e) => {
                            let sql_preview = if sql.len() > 200 {
                                format!("{}...", truncate_str(&sql, 200))
                            } else {
                                sql.clone()
                            };
                            error!(
                                "[MySQL] Streaming statement {}/{} failed: {}, SQL: {}",
                                current, total, e, sql_preview
                            );
                            SqlResult::Error(SqlErrorInfo {
                                sql: sql.clone(),
                                message: e.to_string(),
                            })
                        }
                    };

                    let result = result.with_original_sql(sql.as_str());
                    let is_error = result.is_error();
                    let progress = StreamingProgress::new(current, total, result);
                    if sender.send(progress).await.is_err() {
                        break;
                    }

                    if is_error && options.stop_on_error {
                        break;
                    }
                }
            }
        }

        debug!("[MySQL] execute_streaming() completed");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::storage::DatabaseType;

    fn build_config(extra_params: &[(&str, &str)]) -> DbConnectionConfig {
        DbConnectionConfig {
            id: String::new(),
            database_type: DatabaseType::MySQL,
            name: "mysql".to_string(),
            host: "localhost".to_string(),
            port: 3306,
            username: "root".to_string(),
            password: String::new(),
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            credential_reference: None,
            extra_params: extra_params
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        }
    }

    #[test]
    fn build_ssl_opts_returns_none_when_ssl_not_requested() {
        let config = build_config(&[]);

        assert!(MysqlDbConnection::build_ssl_opts(&config).is_none());
    }

    #[test]
    fn build_ssl_opts_returns_none_when_ssl_disabled_even_with_stale_ssl_params() {
        let config = build_config(&[
            ("require_ssl", "false"),
            ("ssl_root_cert_path", "/tmp/wrong-ca.pem"),
            ("tls_hostname_override", "db.internal"),
        ]);

        assert!(MysqlDbConnection::build_ssl_opts(&config).is_none());
    }

    #[test]
    fn build_ssl_opts_enables_tls_for_custom_settings() {
        let config = build_config(&[
            ("require_ssl", "true"),
            ("verify_ca", "false"),
            ("verify_identity", "false"),
            ("ssl_root_cert_path", "/tmp/ca.pem"),
            ("tls_hostname_override", "db.internal"),
        ]);

        let ssl_opts = MysqlDbConnection::build_ssl_opts(&config).expect("SSL 配置应被构造出来");

        assert!(ssl_opts.accept_invalid_certs());
        assert!(ssl_opts.skip_domain_validation());
        assert_eq!(ssl_opts.root_certs().len(), 1);
        assert_eq!(ssl_opts.tls_hostname_override(), Some("db.internal"));
    }

    #[test]
    fn build_init_commands_defaults_result_encoding_to_utf8mb4() {
        let config = build_config(&[]);

        let commands = MysqlDbConnection::build_init_commands(&config, (8, 0, 45))
            .expect("default charset should be valid");

        assert_eq!(
            commands,
            vec!["SET character_set_results = utf8mb4".to_string()]
        );
    }

    #[test]
    fn build_init_commands_uses_utf8_for_legacy_mysql() {
        let config = build_config(&[]);

        let commands = MysqlDbConnection::build_init_commands(&config, (5, 5, 2))
            .expect("legacy default charset should be valid");

        assert_eq!(
            commands,
            vec!["SET character_set_results = utf8".to_string()]
        );
    }

    #[test]
    fn build_init_commands_uses_charset_only_when_collation_absent() {
        let config = build_config(&[("charset", "gbk")]);

        let commands = MysqlDbConnection::build_init_commands(&config, (8, 0, 45))
            .expect("charset should be valid");

        assert_eq!(commands, vec!["SET NAMES gbk".to_string()]);
    }

    #[test]
    fn build_init_commands_includes_collation_when_provided() {
        let config = build_config(&[("charset", "gbk"), ("collation", "gbk_chinese_ci")]);

        let commands = MysqlDbConnection::build_init_commands(&config, (8, 0, 45))
            .expect("charset should be valid");

        assert_eq!(
            commands,
            vec!["SET NAMES gbk COLLATE gbk_chinese_ci".to_string()]
        );
    }

    #[test]
    fn build_init_commands_rejects_collation_without_charset() {
        let config = build_config(&[("collation", "gbk_chinese_ci")]);

        let error = MysqlDbConnection::build_init_commands(&config, (8, 0, 45))
            .expect_err("collation alone should fail");

        assert!(error.to_string().contains("collation requires charset"));
    }

    #[test]
    fn build_init_commands_rejects_invalid_charset_identifier() {
        let config = build_config(&[("charset", "gbk;drop")]);

        let error = MysqlDbConnection::build_init_commands(&config, (8, 0, 45))
            .expect_err("invalid charset should fail");

        assert!(error.to_string().contains("invalid MySQL charset"));
    }

    #[test]
    fn enrich_connect_error_mentions_ssh_target_for_access_denied() {
        let config = build_config(&[
            ("ssh_tunnel_enabled", "true"),
            ("ssh_target_host", "127.0.0.1"),
            ("ssh_target_port", "3306"),
        ]);

        let message = MysqlDbConnection::enrich_connect_error_message(
            &config,
            "Access denied for user 'root'@'localhost' (using password: YES)",
        );

        assert!(message.contains("Access denied for user 'root'@'localhost'"));
        assert!(message.contains("SSH tunnel target is 127.0.0.1:3306"));
        assert!(message.contains("MySQL user host grants"));
        assert!(!message.contains("Navicat"));
    }

    #[test]
    fn enrich_connect_error_keeps_non_tunnel_errors_unchanged() {
        let config = build_config(&[]);
        let message = "Access denied for user 'root'@'localhost'";

        assert_eq!(
            message,
            MysqlDbConnection::enrich_connect_error_message(&config, message)
        );
    }

    #[test]
    fn enrich_connect_error_keeps_non_access_denied_tunnel_errors_unchanged() {
        let config = build_config(&[("ssh_tunnel_enabled", "true")]);
        let message = "Lost connection to MySQL server during query";

        assert_eq!(
            message,
            MysqlDbConnection::enrich_connect_error_message(&config, message)
        );
    }
}
