use std::time::Instant;

use tokio::sync::mpsc;

use super::connection::HttpSqliteConnection;
use super::protocol::ProtocolStatement;
use super::result::statement_to_result;
use crate::DatabasePlugin;
use crate::connection::{BoundQuery, DbConnection, DbError, StreamingProgress};
use crate::executor::{ExecOptions, SqlErrorInfo, SqlResult, SqlSource};

impl HttpSqliteConnection {
    pub(super) async fn execute_remote(
        &self,
        plugin: &dyn DatabasePlugin,
        script: &str,
        options: ExecOptions,
    ) -> Result<Vec<SqlResult>, DbError> {
        self.ensure_connected()?;
        reject_transactional(options.transactional)?;
        let statements = parse_statements(plugin, script)?;
        let mut results = Vec::with_capacity(statements.len());
        for sql in statements {
            if options.is_cancelled() {
                results.push(options.cancelled_result(&sql));
                break;
            }
            let executable = plugin.apply_query_max_rows(&sql, options.max_rows);
            let result = self.query(&executable).await?.with_original_sql(&sql);
            let is_error = result.is_error();
            results.push(result);
            if is_error && options.stop_on_error {
                break;
            }
        }
        Ok(results)
    }

    pub(super) async fn execute_streaming_remote(
        &self,
        plugin: &dyn DatabasePlugin,
        source: SqlSource,
        options: ExecOptions,
        sender: mpsc::Sender<StreamingProgress>,
    ) -> Result<(), DbError> {
        self.ensure_connected()?;
        reject_transactional(options.transactional)?;
        let total_size = source.file_size().unwrap_or(0);
        let mut parser = plugin
            .create_parser(source)
            .map_err(|error| DbError::query(format!("Failed to create parser: {error}")))?;
        let mut current = 0;
        while let Some(statement) = parser.next() {
            let bytes_read = parser.bytes_read();
            let sql = match statement {
                Ok(sql) if !sql.trim().is_empty() => sql,
                Ok(_) => continue,
                Err(error) => {
                    let result = SqlResult::Error(SqlErrorInfo {
                        sql: String::new(),
                        message: format!("Parse error: {error}"),
                    });
                    let progress = StreamingProgress::with_file_progress(
                        current, result, bytes_read, total_size,
                    );
                    let _ = sender.send(progress).await;
                    if options.stop_on_error {
                        break;
                    }
                    continue;
                }
            };
            current += 1;
            let result = if options.is_cancelled() {
                options.cancelled_result(&sql)
            } else {
                let executable = plugin.apply_query_max_rows(&sql, options.max_rows);
                self.query(&executable).await?.with_original_sql(&sql)
            };
            let is_error = result.is_error();
            let progress =
                StreamingProgress::with_file_progress(current, result, bytes_read, total_size);
            if sender.send(progress).await.is_err() {
                break;
            }
            if options.is_cancelled() || (is_error && options.stop_on_error) {
                break;
            }
        }
        Ok(())
    }

    pub(super) async fn query_batches_remote(
        &self,
        query: BoundQuery,
        tx: mpsc::Sender<SqlResult>,
    ) -> Result<(), DbError> {
        self.ensure_connected()?;
        if !query.params.is_empty() {
            return Err(DbError::NotSupported(
                "bound parameters are not supported by Navicat SQLite HTTP tunnels".into(),
            ));
        }
        if query.batch_size == 0 {
            return Err(DbError::query("query batch size must be greater than zero"));
        }
        let start = Instant::now();
        let statement = self
            .client
            .query(&query.sql)
            .await
            .map_err(|error| DbError::query(error.to_string()))?;
        if statement.columns.is_empty() {
            return Err(DbError::query(
                "query batches require a row-returning statement",
            ));
        }
        send_batches(statement, query, tx, start.elapsed()).await
    }
}

fn reject_transactional(transactional: bool) -> Result<(), DbError> {
    if transactional {
        return Err(DbError::NotSupported(
            "transactional scripts are unsupported by Navicat SQLite HTTP tunnels because each POST opens a new database connection".into(),
        ));
    }
    Ok(())
}

fn parse_statements(plugin: &dyn DatabasePlugin, script: &str) -> Result<Vec<String>, DbError> {
    let statements = plugin
        .create_parser(SqlSource::Script(script.to_string()))
        .map_err(|error| DbError::query(format!("Failed to create parser: {error}")))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| DbError::query_with_source("failed to parse SQL script", error))?;
    Ok(statements
        .into_iter()
        .map(|sql| sql.trim().to_string())
        .filter(|sql| !sql.is_empty())
        .collect())
}

async fn send_batches(
    statement: ProtocolStatement,
    query: BoundQuery,
    tx: mpsc::Sender<SqlResult>,
    elapsed: std::time::Duration,
) -> Result<(), DbError> {
    let mut offset: usize = 0;
    loop {
        let end = if statement.rows.is_empty() {
            0
        } else {
            (offset.saturating_add(query.batch_size)).min(statement.rows.len())
        };
        let page = ProtocolStatement {
            rows_affected: statement.rows_affected,
            columns: statement.columns.clone(),
            rows: statement.rows[offset..end].to_vec(),
        };
        let result = statement_to_result(page, query.sql.clone(), elapsed)?;
        let last = query.single_page || end == statement.rows.len();
        if tx.send(result).await.is_err() || last {
            break;
        }
        offset = end;
    }
    Ok(())
}
