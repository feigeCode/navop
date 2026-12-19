use anyhow::{Result, bail};

use crate::DatabasePlugin;
use crate::connection::DbConnection;
use crate::executor::{ExecOptions, SqlResult};
use tokio_util::sync::CancellationToken;

use crate::import_export::{ImportAtomicity, ImportConfig, ImportResult};

pub(crate) struct ImportStatement {
    pub sql: String,
    pub error_prefix: String,
    pub counts_as_row: bool,
}

impl ImportStatement {
    pub fn truncate(sql: String) -> Self {
        Self {
            sql,
            error_prefix: "Truncate failed".to_string(),
            counts_as_row: false,
        }
    }

    pub fn row(sql: String, error_prefix: impl Into<String>) -> Self {
        Self {
            sql,
            error_prefix: error_prefix.into(),
            counts_as_row: true,
        }
    }
}

pub(super) struct ImportExecution {
    pub rows_imported: u64,
    pub failed_rows: u64,
    pub errors: Vec<String>,
    /// 清表语句是否已成功执行（事务回滚后视为未清表）。
    pub truncated: bool,
    /// 执行过程中收到取消信号；此时未执行的语句不再计入失败。
    pub cancelled: bool,
}

impl ImportExecution {
    pub fn failure(errors: Vec<String>) -> Self {
        Self {
            rows_imported: 0,
            failed_rows: 0,
            errors,
            truncated: false,
            cancelled: false,
        }
    }

    pub fn cancelled() -> Self {
        Self::failure(vec![CANCELLED_MESSAGE.to_string()]).with_cancelled()
    }

    fn with_cancelled(mut self) -> Self {
        self.cancelled = true;
        self
    }
}

/// 取消时写入 `errors` 的统一文案，UI 据此展示「已取消」而不是「失败」。
pub(crate) const CANCELLED_MESSAGE: &str = "Execution cancelled";

/// 取消信号是否已触发。
pub(crate) fn is_cancelled(cancellation: Option<&CancellationToken>) -> bool {
    cancellation.is_some_and(|token| token.is_cancelled())
}

/// 决定是否允许执行「导入前清表」，并在破坏性语句执行前完成能力检查。
///
/// 返回 `Ok(false)` 表示本次不执行清表：未请求、输入为空且未显式允许空清表，
/// 或调用方选择放弃清表。返回 `Err` 表示驱动无法满足原子性要求，调用方必须
/// 在生成/执行任何 SQL 之前中止。
pub(crate) fn preflight_truncate(
    plugin: &dyn DatabasePlugin,
    config: &ImportConfig,
    has_data: bool,
) -> Result<bool> {
    if !config.truncate_before_import {
        return Ok(false);
    }
    if !has_data && !config.allow_empty_truncate {
        return Ok(false);
    }
    if config.use_transaction && !config.allow_partial_commit {
        let atomicity = plugin.import_atomicity();
        if atomicity != ImportAtomicity::Atomic {
            bail!(
                "Import driver cannot atomically truncate and import data (atomicity: {atomicity}); \
                 disable truncate, disable transactions, or explicitly allow partial commit"
            );
        }
    }
    Ok(true)
}

/// 输入中没有任何数据行时的导入收尾。
///
/// 默认不清表；只有 `allow_empty_truncate` 且原子性检查通过时才执行清表。
pub(super) async fn import_without_rows(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    table_ref: &str,
    elapsed_ms: u128,
) -> Result<ImportResult> {
    let truncated = preflight_truncate(plugin, config, false)?;
    let mut errors = Vec::new();
    let mut cancelled = false;
    // 只有清表语句真正执行成功后才标记为「已清表」：失败/取消时表仍保持原样。
    let mut truncate_ok = false;
    if truncated && is_cancelled(config.cancellation.as_ref()) {
        // 清表是破坏性语句：取消后不得再执行。
        cancelled = true;
        errors.push(CANCELLED_MESSAGE.to_string());
    } else if truncated {
        let sql = format!("TRUNCATE TABLE {table_ref}");
        match execute_truncate(plugin, connection, &sql, config.cancellation.as_ref()).await {
            Some(error) => errors.push(format!("Truncate failed: {error}")),
            None => truncate_ok = true,
        }
    }
    Ok(ImportResult {
        success: errors.is_empty(),
        rows_imported: 0,
        failed_rows: 0,
        errors,
        elapsed_ms,
        atomicity: plugin.import_atomicity(),
        truncated_before_import: truncate_ok,
        cancelled,
        ..Default::default()
    })
}

pub(super) async fn execute_import_statements(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    statements: Vec<ImportStatement>,
) -> ImportExecution {
    if statements.is_empty() {
        return ImportExecution::failure(Vec::new());
    }
    if is_cancelled(config.cancellation.as_ref()) {
        return ImportExecution::cancelled();
    }

    let mut statements = statements;
    let truncate_requested = statements.first().is_some_and(|item| !item.counts_as_row);
    // 非事务模式下 TRUNCATE 不能与后续 INSERT 同批执行：一旦清表失败，
    // 同批后续语句仍可能继续，造成在未清空的表上追加数据。
    if !config.use_transaction && statements.first().is_some_and(|item| !item.counts_as_row) {
        let truncate = statements.remove(0);
        if let Some(error) = execute_truncate(
            plugin,
            connection,
            &truncate.sql,
            config.cancellation.as_ref(),
        )
        .await
        {
            return ImportExecution::failure(vec![format!("{}: {error}", truncate.error_prefix)]);
        }
    }

    let script = statements
        .iter()
        .map(|statement| statement.sql.as_str())
        .collect::<Vec<_>>()
        .join(";\n");
    let options = ExecOptions {
        stop_on_error: config.stop_on_error,
        transactional: config.use_transaction,
        max_rows: None,
        streaming: false,
        reconnect_on_lost_connection: false,
        cancellation: config.cancellation.clone(),
    };
    let results = match connection.execute(plugin, &script, options).await {
        Ok(results) => results,
        Err(error) => {
            let mut execution = ImportExecution::failure(vec![format!("Import failed: {error}")]);
            execution.cancelled = is_cancelled(config.cancellation.as_ref());
            return execution;
        }
    };

    let mut execution = ImportExecution {
        rows_imported: 0,
        failed_rows: 0,
        errors: Vec::new(),
        truncated: truncate_requested,
        cancelled: false,
    };
    for (index, result) in results.into_iter().enumerate() {
        let context = statements.get(index);
        match result {
            SqlResult::Exec(result) if context.is_some_and(|item| item.counts_as_row) => {
                execution.rows_imported += result.rows_affected;
            }
            SqlResult::Error(error) => {
                if error.message == CANCELLED_MESSAGE {
                    execution.cancelled = true;
                    execution.errors.push(CANCELLED_MESSAGE.to_string());
                    continue;
                }
                let prefix = context
                    .map(|item| item.error_prefix.as_str())
                    .unwrap_or("Import failed");
                if context.is_some_and(|item| item.counts_as_row) {
                    execution.failed_rows += 1;
                }
                execution
                    .errors
                    .push(format!("{prefix}: {}", error.message));
            }
            SqlResult::Exec(_) | SqlResult::Query(_) => {}
        }
    }
    if config.use_transaction && !execution.errors.is_empty() {
        // 事务已回滚，不能把驱动返回的 rows_affected 当成已提交行数。
        execution.rows_imported = 0;
        execution.truncated = false;
    }
    if is_cancelled(config.cancellation.as_ref()) && !execution.cancelled {
        // 驱动不支持取消时语句照常跑完，但调用方已要求取消：结果按取消上报，
        // 已提交行数保持真实值，便于 UI 说明「当前请求结束后停止」。
        execution.cancelled = true;
    }
    execution
}

/// 在非事务模式下单独执行清表，失败时返回错误文本。
pub(crate) async fn execute_truncate(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    sql: &str,
    cancellation: Option<&CancellationToken>,
) -> Option<String> {
    if is_cancelled(cancellation) {
        return Some(CANCELLED_MESSAGE.to_string());
    }
    let options = ExecOptions {
        stop_on_error: true,
        transactional: false,
        max_rows: None,
        streaming: false,
        reconnect_on_lost_connection: false,
        cancellation: cancellation.cloned(),
    };
    match connection.execute(plugin, sql, options).await {
        Ok(results) => results.into_iter().find_map(|result| match result {
            SqlResult::Error(error) => Some(error.message),
            _ => None,
        }),
        Err(error) => Some(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CANCELLED_MESSAGE, ImportStatement, execute_import_statements, import_without_rows,
        preflight_truncate,
    };
    use crate::DatabasePlugin;
    use crate::connection::{DbConnection, DbError, StreamingProgress};
    use crate::executor::{ExecOptions, ExecResult, SqlErrorInfo, SqlResult, SqlSource};
    use crate::import_export::ImportConfig;
    use crate::ipc::plugin::ExternalDatabasePlugin;
    use crate::mysql::MySqlPlugin;
    use crate::postgresql::PostgresPlugin;
    use async_trait::async_trait;
    use one_core::storage::DbConnectionConfig;
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    fn truncate_config() -> ImportConfig {
        ImportConfig {
            truncate_before_import: true,
            use_transaction: true,
            ..ImportConfig::default()
        }
    }

    #[test]
    fn preflight_rejects_partial_driver_without_explicit_opt_in() {
        let config = truncate_config();
        let error = preflight_truncate(&MySqlPlugin::new(), &config, true).unwrap_err();
        assert!(error.to_string().contains("partial"));
    }

    #[test]
    fn preflight_rejects_unsupported_driver_without_explicit_opt_in() {
        // 外部扩展驱动未声明能力时保持默认 Unsupported，必须在 TRUNCATE 之前被拒绝。
        let error =
            preflight_truncate(&ExternalDatabasePlugin::default(), &truncate_config(), true)
                .unwrap_err();
        assert!(error.to_string().contains("unsupported"));
    }

    #[test]
    fn preflight_allows_partial_driver_with_explicit_opt_in() {
        let config = ImportConfig {
            allow_partial_commit: true,
            ..truncate_config()
        };
        assert!(preflight_truncate(&MySqlPlugin::new(), &config, true).unwrap());
    }

    #[test]
    fn preflight_allows_atomic_driver() {
        assert!(preflight_truncate(&PostgresPlugin::new(), &truncate_config(), true).unwrap());
    }

    #[test]
    fn preflight_skips_truncate_for_empty_input() {
        assert!(!preflight_truncate(&PostgresPlugin::new(), &truncate_config(), false).unwrap());
    }

    #[test]
    fn preflight_truncates_empty_input_when_explicitly_allowed() {
        let config = ImportConfig {
            allow_empty_truncate: true,
            ..truncate_config()
        };
        assert!(preflight_truncate(&PostgresPlugin::new(), &config, false).unwrap());
    }

    /// 可控的假连接：按脚本内容决定失败点，并记录每次执行。
    struct ScriptedConnection {
        executions: Arc<Mutex<Vec<RecordedExecution>>>,
        /// 命中该前缀的语句返回错误。
        fail_prefix: Option<&'static str>,
        /// `execute` 整体返回错误（模拟连接断开）。
        fail_execute: bool,
    }

    #[derive(Clone)]
    struct RecordedExecution {
        script: String,
        transactional: bool,
    }

    impl ScriptedConnection {
        fn new(fail_prefix: Option<&'static str>) -> Self {
            Self {
                executions: Arc::new(Mutex::new(Vec::new())),
                fail_prefix,
                fail_execute: false,
            }
        }

        fn executions(&self) -> Vec<RecordedExecution> {
            self.executions.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl DbConnection for ScriptedConnection {
        fn config(&self) -> &DbConnectionConfig {
            unreachable!("execution helper does not read connection config")
        }

        fn set_config_database(&mut self, _database: Option<String>) {}

        async fn connect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn disconnect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute(
            &self,
            _plugin: &dyn DatabasePlugin,
            script: &str,
            options: ExecOptions,
        ) -> Result<Vec<SqlResult>, DbError> {
            self.executions.lock().unwrap().push(RecordedExecution {
                script: script.to_string(),
                transactional: options.transactional,
            });
            if self.fail_execute {
                return Err(DbError::connection(format!(
                    "connection reset while executing: {script}"
                )));
            }
            Ok(script
                .split(';')
                .map(str::trim)
                .filter(|statement| !statement.is_empty())
                .map(|statement| {
                    if self
                        .fail_prefix
                        .is_some_and(|prefix| statement.starts_with(prefix))
                    {
                        SqlResult::Error(SqlErrorInfo {
                            sql: statement.to_string(),
                            message: format!("injected failure: {statement}"),
                        })
                    } else {
                        SqlResult::Exec(ExecResult {
                            sql: statement.to_string(),
                            rows_affected: if statement.starts_with("TRUNCATE") {
                                0
                            } else {
                                1
                            },
                            elapsed_ms: 1,
                            message: None,
                        })
                    }
                })
                .collect())
        }

        async fn query(&self, _query: &str) -> Result<SqlResult, DbError> {
            Err(DbError::NotSupported("not used".to_string()))
        }

        async fn current_database(&self) -> Result<Option<String>, DbError> {
            Ok(Some("app".to_string()))
        }

        async fn switch_database(&self, _database: &str) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute_streaming(
            &self,
            _plugin: &dyn DatabasePlugin,
            _source: SqlSource,
            _options: ExecOptions,
            _sender: mpsc::Sender<StreamingProgress>,
        ) -> Result<(), DbError> {
            Ok(())
        }
    }

    fn statements_with_truncate() -> Vec<ImportStatement> {
        vec![
            ImportStatement {
                sql: "TRUNCATE TABLE \"app\".\"users\"".to_string(),
                error_prefix: "Truncate failed".to_string(),
                counts_as_row: false,
            },
            ImportStatement {
                sql: "INSERT INTO \"app\".\"users\" (\"id\") VALUES (1)".to_string(),
                error_prefix: "Row 1".to_string(),
                counts_as_row: true,
            },
            ImportStatement {
                sql: "INSERT INTO \"app\".\"users\" (\"id\") VALUES (2)".to_string(),
                error_prefix: "Row 2".to_string(),
                counts_as_row: true,
            },
        ]
    }

    #[tokio::test]
    async fn non_transactional_truncate_failure_skips_all_inserts() {
        let connection = ScriptedConnection::new(Some("TRUNCATE"));
        let config = ImportConfig {
            use_transaction: false,
            truncate_before_import: true,
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert_eq!(
            1,
            connection.executions().len(),
            "TRUNCATE 失败后不得执行 INSERT"
        );
        assert!(connection.executions()[0].script.starts_with("TRUNCATE"));
        assert_eq!(0, execution.rows_imported);
        assert_eq!(0, execution.failed_rows);
        assert_eq!(1, execution.errors.len());
        assert!(execution.errors[0].starts_with("Truncate failed"));
    }

    #[tokio::test]
    async fn non_transactional_insert_errors_count_as_failed_rows() {
        let connection =
            ScriptedConnection::new(Some("INSERT INTO \"app\".\"users\" (\"id\") VALUES (1)"));
        let config = ImportConfig {
            use_transaction: false,
            truncate_before_import: true,
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        // TRUNCATE 单独执行，INSERT 合并为一次执行。
        assert_eq!(2, connection.executions().len());
        assert_eq!(1, execution.rows_imported);
        assert_eq!(1, execution.failed_rows);
        assert!(execution.truncated);
        assert_eq!(1, execution.errors.len());
        assert!(execution.errors[0].starts_with("Row 1"));
    }

    #[tokio::test]
    async fn transactional_failure_reports_zero_committed_rows_and_no_truncate() {
        let connection =
            ScriptedConnection::new(Some("INSERT INTO \"app\".\"users\" (\"id\") VALUES (2)"));
        let config = ImportConfig {
            use_transaction: true,
            truncate_before_import: true,
            stop_on_error: true,
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert_eq!(1, connection.executions().len());
        assert!(connection.executions()[0].transactional);
        // 事务已回滚：不能把驱动返回的 rows_affected 当成已提交行数。
        assert_eq!(0, execution.rows_imported);
        assert_eq!(1, execution.failed_rows);
        assert!(!execution.truncated);
        assert!(execution.errors[0].starts_with("Row 2"));
    }

    #[tokio::test]
    async fn connection_error_fails_whole_import() {
        let mut connection = ScriptedConnection::new(None);
        connection.fail_execute = true;
        let config = ImportConfig {
            use_transaction: true,
            truncate_before_import: true,
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert_eq!(0, execution.rows_imported);
        assert_eq!(1, execution.errors.len());
        assert!(execution.errors[0].starts_with("Import failed"));
    }

    #[tokio::test]
    async fn cancelled_before_start_skips_truncate_and_inserts() {
        let connection = ScriptedConnection::new(None);
        let token = CancellationToken::new();
        token.cancel();
        let config = ImportConfig {
            cancellation: Some(token),
            ..truncate_config()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert!(execution.cancelled);
        assert!(!execution.truncated);
        assert_eq!(0, execution.rows_imported);
        // 一次数据库往返都不应有：取消先于任何语句
        assert!(connection.executions().is_empty());
    }

    #[tokio::test]
    async fn driver_reported_cancellation_is_not_counted_as_failure() {
        // 驱动在语句边界检测到取消：结果按取消上报，不计入失败行，也不带错误前缀。
        #[allow(dead_code)]
        struct CancelAtInsertConnection(ScriptedConnection);

        #[async_trait]
        impl DbConnection for CancelAtInsertConnection {
            fn config(&self) -> &DbConnectionConfig {
                unreachable!("execution helper does not read connection config")
            }

            fn set_config_database(&mut self, _database: Option<String>) {}

            async fn connect(&mut self) -> Result<(), DbError> {
                Ok(())
            }

            async fn disconnect(&mut self) -> Result<(), DbError> {
                Ok(())
            }

            async fn execute(
                &self,
                _plugin: &dyn DatabasePlugin,
                script: &str,
                _options: ExecOptions,
            ) -> Result<Vec<SqlResult>, DbError> {
                Ok(script
                    .split(';')
                    .map(str::trim)
                    .filter(|statement| !statement.is_empty())
                    .map(|statement| {
                        if statement.starts_with("INSERT") {
                            SqlResult::Error(SqlErrorInfo {
                                sql: statement.to_string(),
                                message: CANCELLED_MESSAGE.to_string(),
                            })
                        } else {
                            SqlResult::Exec(ExecResult {
                                sql: statement.to_string(),
                                rows_affected: 0,
                                elapsed_ms: 1,
                                message: None,
                            })
                        }
                    })
                    .collect())
            }

            async fn query(&self, _query: &str) -> Result<SqlResult, DbError> {
                unreachable!("execution helper does not query")
            }

            async fn current_database(&self) -> Result<Option<String>, DbError> {
                Ok(None)
            }

            async fn switch_database(&self, _database: &str) -> Result<(), DbError> {
                Ok(())
            }

            async fn execute_streaming(
                &self,
                _plugin: &dyn DatabasePlugin,
                _source: SqlSource,
                _options: ExecOptions,
                _sender: mpsc::Sender<StreamingProgress>,
            ) -> Result<(), DbError> {
                unreachable!("execution helper does not stream")
            }
        }

        let connection = CancelAtInsertConnection(ScriptedConnection::new(None));
        let config = ImportConfig {
            use_transaction: true,
            truncate_before_import: true,
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert!(execution.cancelled);
        assert_eq!(0, execution.failed_rows);
        assert!(
            execution
                .errors
                .iter()
                .all(|error| error == CANCELLED_MESSAGE)
        );
    }

    #[tokio::test]
    async fn non_transactional_cancel_before_truncate_keeps_table_untouched() {
        let connection = ScriptedConnection::new(None);
        let token = CancellationToken::new();
        token.cancel();
        let config = ImportConfig {
            use_transaction: false,
            truncate_before_import: true,
            allow_partial_commit: true,
            cancellation: Some(token),
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &MySqlPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert!(execution.cancelled);
        assert!(!execution.truncated);
        assert!(connection.executions().is_empty());
    }

    /// 回归：空输入 + 显式允许清表时，清表失败必须如实上报失败，
    /// 且不能把 `truncated_before_import` 标成 true（否则 UI 会误报「已清表」）。
    #[tokio::test]
    async fn import_without_rows_truncate_failure_reports_failure_and_not_truncated() {
        let connection = ScriptedConnection::new(Some("TRUNCATE"));
        let config = ImportConfig {
            truncate_before_import: true,
            allow_empty_truncate: true,
            use_transaction: true,
            ..ImportConfig::default()
        };

        let result = import_without_rows(
            &PostgresPlugin::new(),
            &connection,
            &config,
            "\"app\".\"users\"",
            7,
        )
        .await
        .expect("empty import should report truncate failure in its result");

        assert!(!result.success);
        assert!(!result.cancelled);
        assert_eq!(0, result.rows_imported);
        assert!(!result.truncated_before_import);
        assert_eq!(7, result.elapsed_ms);
        assert_eq!(1, connection.executions().len(), "清表只应执行一次");
        assert!(result.errors[0].starts_with("Truncate failed"));
    }

    /// 回归：空输入导入在执行清表前收到取消信号时，不得再执行破坏性语句。
    #[tokio::test]
    async fn import_without_rows_cancelled_before_truncate_skips_database() {
        let connection = ScriptedConnection::new(None);
        let token = CancellationToken::new();
        token.cancel();
        let config = ImportConfig {
            truncate_before_import: true,
            allow_empty_truncate: true,
            cancellation: Some(token),
            ..ImportConfig::default()
        };

        let result = import_without_rows(
            &PostgresPlugin::new(),
            &connection,
            &config,
            "\"app\".\"users\"",
            3,
        )
        .await
        .expect("cancelled empty import should not fail the caller");

        assert!(result.cancelled);
        assert!(!result.success);
        assert!(!result.truncated_before_import);
        assert!(connection.executions().is_empty());
    }

    /// 回归：事务批内清表语句失败时同样整批回滚，不能把驱动返回的
    /// rows_affected 当成已提交行数，也不能留下「已清表」标记。
    #[tokio::test]
    async fn transactional_batch_truncate_error_rolls_back_import() {
        let connection = ScriptedConnection::new(Some("TRUNCATE"));
        let config = ImportConfig {
            use_transaction: true,
            truncate_before_import: true,
            stop_on_error: true,
            ..ImportConfig::default()
        };

        let execution = execute_import_statements(
            &PostgresPlugin::new(),
            &connection,
            &config,
            statements_with_truncate(),
        )
        .await;

        assert_eq!(1, connection.executions().len());
        assert!(connection.executions()[0].transactional);
        assert_eq!(0, execution.rows_imported);
        assert!(!execution.truncated);
        assert_eq!(1, execution.errors.len());
        assert!(execution.errors[0].starts_with("Truncate failed"));
    }
}
