use std::time::Instant;

use anyhow::{Result, anyhow};
use async_trait::async_trait;

use super::cells::{RenderCell, ResultCells};
use super::import_execution::{
    ImportStatement, execute_import_statements, import_without_rows, preflight_truncate,
};
use super::{
    format_import_table_reference, format_import_text_value, load_import_columns,
    sync_typed_batch_from_legacy,
};
use crate::DatabasePlugin;
use crate::connection::DbConnection;
use crate::executor::{QueryResult, SqlResult};
use crate::import_export::{
    ExportConfig, ExportProgressEvent, ExportProgressSender, ExportResult, FormatHandler,
    ImportConfig, ImportResult,
};

pub struct CsvFormatHandler;

pub(super) fn render_delimited_query_result(
    format_name: &str,
    query_result: &QueryResult,
    delimiter: char,
    qualifier: Option<char>,
    include_header: bool,
    record_terminator: &str,
    null_string: &str,
) -> Result<String> {
    let cells = ResultCells::new(query_result, format_name)?;
    let mut output = String::new();

    if include_header {
        for (column_index, column) in query_result.columns.iter().enumerate() {
            if column_index > 0 {
                output.push(delimiter);
            }
            output.push_str(&escape_delimited_field(
                format_name,
                column,
                delimiter,
                qualifier,
                null_string,
            )?);
        }
        output.push_str(record_terminator);
    }

    for row_index in 0..cells.row_count() {
        for column_index in 0..cells.column_count() {
            if column_index > 0 {
                output.push(delimiter);
            }
            match cells.cell(row_index, column_index) {
                Some(RenderCell::Null) => output.push_str(null_string),
                Some(RenderCell::Text(value)) => output.push_str(&escape_delimited_field(
                    format_name,
                    value,
                    delimiter,
                    qualifier,
                    null_string,
                )?),
                Some(RenderCell::Binary(_)) => {
                    return Err(anyhow!(
                        "{format_name} export does not support binary cell at row {}, column {} ({:?}) without an explicit binary encoding",
                        row_index + 1,
                        column_index + 1,
                        query_result.columns[column_index],
                    ));
                }
                None => unreachable!("typed view validated row and column bounds"),
            }
        }
        output.push_str(record_terminator);
    }

    Ok(output)
}

pub(super) fn escape_delimited_field(
    format_name: &str,
    field: &str,
    delimiter: char,
    qualifier: Option<char>,
    null_string: &str,
) -> Result<String> {
    // 空字符串和与 NULL marker 相同的文本都需要用引号包裹，以保留三态语义。
    let needs_quote = field.is_empty()
        || field == null_string
        || field.contains(delimiter)
        || field.contains('\n')
        || field.contains('\r')
        || qualifier.map(|q| field.contains(q)).unwrap_or(false);

    if needs_quote {
        let q = qualifier.ok_or_else(|| {
            anyhow!(
                "{format_name} text qualifier is required to safely export empty, NULL-marker, delimited, or multiline text"
            )
        })?;
        let escaped = field.replace(q, &format!("{}{}", q, q));
        Ok(format!("{}{}{}", q, escaped, q))
    } else {
        Ok(field.to_string())
    }
}

impl CsvFormatHandler {
    pub(crate) fn parse_csv_data_with_null_string(
        data: &str,
        delimiter: char,
        qualifier: Option<char>,
        null_string: Option<&str>,
    ) -> Vec<Vec<Option<String>>> {
        let mut records = Vec::new();
        let mut current_record: Vec<Option<String>> = Vec::new();
        let mut current_field = String::new();
        let mut in_quotes = false;
        let mut was_quoted = false;
        let mut record_has_syntax = false;
        let mut chars = data.chars().peekable();

        let push_field =
            |record: &mut Vec<Option<String>>, field: &mut String, quoted: &mut bool| {
                let field_value = std::mem::take(field);
                let is_null_marker =
                    !*quoted && null_string.is_some_and(|marker| field_value == marker);
                let value = if !*quoted && (field_value.is_empty() || is_null_marker) {
                    None
                } else {
                    Some(field_value)
                };
                record.push(value);
                *quoted = false;
            };

        while let Some(ch) = chars.next() {
            if let Some(q) = qualifier {
                if ch == q {
                    record_has_syntax = true;
                    if in_quotes {
                        if chars.peek() == Some(&q) {
                            chars.next();
                            current_field.push(q);
                        } else {
                            in_quotes = false;
                        }
                    } else {
                        in_quotes = true;
                        was_quoted = true;
                    }
                    continue;
                }
            }

            if !in_quotes && ch == delimiter {
                record_has_syntax = true;
                push_field(&mut current_record, &mut current_field, &mut was_quoted);
                continue;
            }

            if !in_quotes && (ch == '\n' || ch == '\r') {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                push_field(&mut current_record, &mut current_field, &mut was_quoted);
                if record_has_syntax {
                    records.push(std::mem::take(&mut current_record));
                } else {
                    current_record.clear();
                }
                record_has_syntax = false;
                continue;
            }

            record_has_syntax = true;
            current_field.push(ch);
        }

        push_field(&mut current_record, &mut current_field, &mut was_quoted);
        if record_has_syntax {
            records.push(current_record);
        }

        records
    }
}

#[async_trait]
impl FormatHandler for CsvFormatHandler {
    async fn import(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ImportConfig,
        data: &str,
    ) -> Result<ImportResult> {
        let start = Instant::now();
        let mut errors = Vec::new();

        let table = config
            .table
            .as_ref()
            .ok_or_else(|| anyhow!("Table name required for CSV import"))?;
        let table_ref = format_import_table_reference(plugin, config, table);

        let csv_config = config.csv_config.clone().unwrap_or_default();
        let delimiter = csv_config.field_delimiter;
        let qualifier = csv_config.text_qualifier;
        let has_header = csv_config.has_header;
        let null_string = csv_config.null_string;

        let records =
            Self::parse_csv_data_with_null_string(data, delimiter, qualifier, Some(&null_string));
        if records.is_empty() {
            return import_without_rows(
                plugin,
                connection,
                config,
                &table_ref,
                start.elapsed().as_millis(),
            )
            .await;
        }

        let columns: Vec<String>;
        let data_start_record: usize;

        if has_header {
            columns = records[0]
                .clone()
                .into_iter()
                .map(|opt| opt.unwrap_or_default())
                .collect();
            data_start_record = 1;
        } else {
            let first_row = &records[0];
            columns = (0..first_row.len())
                .map(|i| format!("col{}", i + 1))
                .collect();
            data_start_record = 0;
        }

        if columns.is_empty() {
            return Err(anyhow!("CSV header is empty"));
        }
        if columns.iter().any(|column| column.trim().is_empty()) {
            return Err(anyhow!("CSV header contains empty column names"));
        }
        let table_columns = load_import_columns(plugin, connection, config, table).await?;

        let truncated = preflight_truncate(plugin, config, records.len() > data_start_record)?;
        let mut statements = Vec::new();
        if truncated {
            statements.push(ImportStatement::truncate(format!(
                "TRUNCATE TABLE {table_ref}"
            )));
        }

        for (record_num, values) in records.iter().skip(data_start_record).enumerate() {
            let record_number = record_num + data_start_record + 1;
            if values.len() != columns.len() {
                errors.push(format!("Record {}: column count mismatch", record_number));
                if config.stop_on_error {
                    break;
                }
                continue;
            }

            let mut insert_sql = format!("INSERT INTO {} (", table_ref);
            for (i, col) in columns.iter().enumerate() {
                if i > 0 {
                    insert_sql.push_str(", ");
                }
                insert_sql.push_str(&plugin.quote_identifier(col));
            }
            insert_sql.push_str(") VALUES (");

            for (i, (column, val)) in columns.iter().zip(values).enumerate() {
                if i > 0 {
                    insert_sql.push_str(", ");
                }
                insert_sql.push_str(&format_import_text_value(
                    plugin,
                    val,
                    column,
                    &table_columns,
                ));
            }
            insert_sql.push(')');
            statements.push(ImportStatement::row(
                insert_sql,
                format!("Record {record_number}"),
            ));
        }

        if config.use_transaction && !errors.is_empty() {
            return Ok(ImportResult {
                success: false,
                rows_imported: 0,
                errors,
                elapsed_ms: start.elapsed().as_millis(),
                atomicity: plugin.import_atomicity(),
                ..Default::default()
            });
        }
        let execution = execute_import_statements(plugin, connection, config, statements).await;
        errors.extend(execution.errors);

        Ok(ImportResult {
            success: !execution.cancelled && errors.is_empty(),
            rows_imported: execution.rows_imported,
            failed_rows: execution.failed_rows,
            errors,
            elapsed_ms: start.elapsed().as_millis(),
            atomicity: plugin.import_atomicity(),
            truncated_before_import: execution.truncated,
            cancelled: execution.cancelled,
            ..Default::default()
        })
    }

    async fn export(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ExportConfig,
    ) -> Result<ExportResult> {
        self.export_with_progress(plugin, connection, config, None)
            .await
    }

    async fn export_with_progress(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ExportConfig,
        progress_tx: Option<ExportProgressSender>,
    ) -> Result<ExportResult> {
        let start = Instant::now();
        let mut output = String::new();
        let mut total_rows = 0u64;
        let total_tables = config.tables.len();
        let is_streaming = progress_tx.is_some();

        let csv_config = config.csv_config.clone().unwrap_or_default();
        let delimiter = csv_config.field_delimiter;
        let qualifier = csv_config.text_qualifier;
        let include_header = csv_config.include_header;
        let record_terminator = csv_config.record_terminator;
        let null_string = csv_config.null_string;

        // 接收端关闭（UI 写文件失败、视图关闭）时发送会失败：此时继续查询后面的表
        // 只会占用连接做无用功。按「导出已中止」处理并如实报告，而不是返回成功。
        let mut progress_tx = progress_tx;
        let send_progress =
            |event: ExportProgressEvent, progress_tx: &mut Option<ExportProgressSender>| -> bool {
                match progress_tx {
                    Some(tx) => tx.send(event).is_ok(),
                    None => true,
                }
            };
        let receiver_closed =
            |start: Instant| aborted_export_result(start, "export receiver closed");

        for (index, table) in config.tables.iter().enumerate() {
            if export_is_cancelled(config) {
                return Ok(cancelled_export_result(start));
            }
            if !send_progress(
                ExportProgressEvent::TableStart {
                    table: table.clone(),
                    table_index: index,
                    total_tables,
                },
                &mut progress_tx,
            ) || !send_progress(
                ExportProgressEvent::FetchingData {
                    table: table.clone(),
                },
                &mut progress_tx,
            ) {
                return Ok(receiver_closed(start));
            }

            let table_ref =
                plugin.format_table_reference(&config.database, config.schema.as_deref(), table);
            let columns_str = if let Some(cols) = &config.columns {
                cols.iter()
                    .map(|c| plugin.quote_identifier(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                "*".to_string()
            };

            let mut base_sql = format!("SELECT {} FROM {}", columns_str, table_ref);
            if let Some(where_clause) = &config.where_clause {
                base_sql.push_str(" WHERE ");
                base_sql.push_str(where_clause);
            }
            let paginated_query = match config.limit {
                Some(limit) => Some(
                    plugin
                        .paginated_query_for_connection(
                            connection,
                            &config.database,
                            &base_sql,
                            limit,
                            0,
                            "",
                        )
                        .await?,
                ),
                None => None,
            };
            let select_sql = paginated_query
                .as_ref()
                .map(|query| query.sql.as_str())
                .unwrap_or(base_sql.as_str());

            let result = match tokio::select! {
                biased;
                _ = wait_for_export_cancel(config) => None,
                result = connection.query(select_sql) => Some(result),
            } {
                Some(result) => result.map_err(|e| anyhow!("Query failed: {}", e))?,
                None => return Ok(cancelled_export_result(start)),
            };

            if let SqlResult::Query(mut query_result) = result {
                if let Some(paginated_query) = &paginated_query {
                    paginated_query.strip_hidden_result_columns(&mut query_result)?;
                }
                crate::query_result_normalization::normalize_table_query_result(
                    plugin,
                    connection,
                    &config.database,
                    config.schema.as_deref(),
                    table,
                    &mut query_result,
                )
                .await?;
                sync_typed_batch_from_legacy(&mut query_result)?;
                let rows_count = query_result.rows.len() as u64;
                let table_output = render_delimited_query_result(
                    "CSV",
                    &query_result,
                    delimiter,
                    qualifier,
                    include_header,
                    &record_terminator,
                    &null_string,
                )?;

                if !send_progress(
                    ExportProgressEvent::DataExported {
                        table: table.clone(),
                        rows: rows_count,
                        data: table_output.clone(),
                    },
                    &mut progress_tx,
                ) {
                    return Ok(receiver_closed(start));
                }
                total_rows += rows_count;

                if !is_streaming {
                    if index > 0 {
                        output.push_str("\n\n");
                    }
                    output.push_str(&table_output);
                }
            }

            if !send_progress(
                ExportProgressEvent::TableFinished {
                    table: table.clone(),
                },
                &mut progress_tx,
            ) {
                return Ok(receiver_closed(start));
            }
        }

        let elapsed_ms = start.elapsed().as_millis();
        if !send_progress(
            ExportProgressEvent::Finished {
                total_rows,
                elapsed_ms,
            },
            &mut progress_tx,
        ) {
            return Ok(receiver_closed(start));
        }

        Ok(ExportResult {
            success: true,
            errors: Vec::new(),
            output,
            rows_exported: total_rows,
            elapsed_ms,
            ..Default::default()
        })
    }
}

/// 导出请求被取消时完成；没有取消令牌时永远挂起，`select!` 等价于直接等待查询。
pub(super) async fn wait_for_export_cancel(config: &ExportConfig) {
    match config.cancellation.as_ref() {
        Some(token) => token.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

/// 接收端在导出完成前关闭：导出没有成功送达，不能报告成功。
pub(super) fn aborted_export_result(start: Instant, reason: &str) -> ExportResult {
    ExportResult {
        success: false,
        errors: vec![reason.to_string()],
        output: String::new(),
        rows_exported: 0,
        elapsed_ms: start.elapsed().as_millis(),
        ..Default::default()
    }
}

/// 只在不驱动查询 Future 的位置做同步检查。
pub(super) fn export_is_cancelled(config: &ExportConfig) -> bool {
    config
        .cancellation
        .as_ref()
        .is_some_and(|token| token.is_cancelled())
}

pub(super) fn cancelled_export_result(start: Instant) -> ExportResult {
    ExportResult {
        success: false,
        cancelled: true,
        errors: vec![crate::executor::CANCELLED_MESSAGE.to_string()],
        elapsed_ms: start.elapsed().as_millis(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{CsvFormatHandler, escape_delimited_field, render_delimited_query_result};
    use crate::executor::{BinaryCell, QueryColumnMeta, QueryResult};
    use crate::import_export::{ExportConfig, ExportProgressEvent, FormatHandler};
    use async_trait::async_trait;
    use one_core::storage::DbConnectionConfig;

    /// 查询永远不返回的连接：用来证明取消不会被查询卡住。
    struct NeverCompletingConnection {
        config: one_core::storage::DbConnectionConfig,
        started: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::connection::DbConnection for NeverCompletingConnection {
        fn config(&self) -> &one_core::storage::DbConnectionConfig {
            &self.config
        }

        fn set_config_database(&mut self, _database: Option<String>) {}

        async fn connect(&mut self) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }

        async fn disconnect(&mut self) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }

        async fn execute(
            &self,
            _plugin: &dyn crate::DatabasePlugin,
            _script: &str,
            _options: crate::executor::ExecOptions,
        ) -> std::result::Result<Vec<crate::executor::SqlResult>, crate::connection::DbError>
        {
            Ok(Vec::new())
        }

        async fn query(
            &self,
            _query: &str,
        ) -> std::result::Result<crate::executor::SqlResult, crate::connection::DbError> {
            self.started
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::pending().await
        }

        async fn current_database(
            &self,
        ) -> std::result::Result<Option<String>, crate::connection::DbError> {
            Ok(Some("app".to_string()))
        }

        async fn switch_database(
            &self,
            _database: &str,
        ) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }

        async fn execute_streaming(
            &self,
            _plugin: &dyn crate::DatabasePlugin,
            _source: crate::executor::SqlSource,
            _options: crate::executor::ExecOptions,
            _sender: tokio::sync::mpsc::Sender<crate::connection::StreamingProgress>,
        ) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }
    }

    fn export_config(cancellation: Option<tokio_util::sync::CancellationToken>) -> ExportConfig {
        ExportConfig {
            database: "app".to_string(),
            tables: vec!["users".to_string(), "orders".to_string()],
            cancellation,
            ..ExportConfig::default()
        }
    }

    async fn assert_cancel_is_not_blocked_by_a_query(
        handler: &dyn FormatHandler,
        cancel_after_start: bool,
    ) {
        let token = tokio_util::sync::CancellationToken::new();
        if !cancel_after_start {
            token.cancel();
        }
        let started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connection = NeverCompletingConnection {
            config: test_connection_config(),
            started: started.clone(),
        };
        let config = export_config(Some(token.clone()));
        let plugin = crate::mysql::MySqlPlugin::default();
        let export = handler.export(&plugin, &connection, &config);

        let result = if cancel_after_start {
            tokio::pin!(export);
            // 先让查询开始，再取消：模拟用户在导出进行中点击取消。
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                _ = &mut export => panic!("查询永不返回，导出不应当自行结束"),
            }
            assert!(started.load(std::sync::atomic::Ordering::SeqCst) >= 1);
            token.cancel();
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut export)
                .await
                .expect("取消后导出必须立即返回，不能被未完成的查询卡住")
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(1), export)
                .await
                .expect("已取消的导出必须立即返回")
        };

        let result = result.expect("取消是正常返回路径，不是 Err");
        assert!(result.cancelled, "结果必须标记为已取消: {result:?}");
        assert!(!result.success, "被取消的导出不能报告成功");
        assert_eq!(
            result.errors,
            vec![crate::executor::CANCELLED_MESSAGE.to_string()]
        );
    }

    /// 每次查询立即返回一行数据的连接：接收端关闭后，后续的表不应再被查询。
    struct SingleRowConnection {
        config: one_core::storage::DbConnectionConfig,
        queries: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::connection::DbConnection for SingleRowConnection {
        fn config(&self) -> &one_core::storage::DbConnectionConfig {
            &self.config
        }

        fn set_config_database(&mut self, _database: Option<String>) {}

        async fn connect(&mut self) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }

        async fn disconnect(&mut self) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }

        async fn execute(
            &self,
            _plugin: &dyn crate::DatabasePlugin,
            _script: &str,
            _options: crate::executor::ExecOptions,
        ) -> std::result::Result<Vec<crate::executor::SqlResult>, crate::connection::DbError>
        {
            Ok(Vec::new())
        }

        async fn query(
            &self,
            _query: &str,
        ) -> std::result::Result<crate::executor::SqlResult, crate::connection::DbError> {
            // 每次查询让出一次，让接收端有机会在两次查询之间处理进度事件并关闭。
            tokio::task::yield_now().await;
            self.queries
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(crate::executor::SqlResult::Query(QueryResult {
                columns: vec!["id".to_string()],
                column_meta: vec![QueryColumnMeta::new("id", "INT")],
                rows: vec![vec![Some("1".to_string())]],
                ..QueryResult::default()
            }))
        }

        async fn current_database(
            &self,
        ) -> std::result::Result<Option<String>, crate::connection::DbError> {
            Ok(Some("app".to_string()))
        }

        async fn switch_database(
            &self,
            _database: &str,
        ) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }

        async fn execute_streaming(
            &self,
            _plugin: &dyn crate::DatabasePlugin,
            _source: crate::executor::SqlSource,
            _options: crate::executor::ExecOptions,
            _sender: tokio::sync::mpsc::Sender<crate::connection::StreamingProgress>,
        ) -> std::result::Result<(), crate::connection::DbError> {
            Ok(())
        }
    }

    fn test_connection_config() -> DbConnectionConfig {
        DbConnectionConfig {
            id: "test".to_string(),
            database_type: one_core::storage::DatabaseType::MySQL,
            name: "mysql".to_string(),
            host: "localhost".to_string(),
            port: 3306,
            username: "root".to_string(),
            password: String::new(),
            database: Some("app".to_string()),
            credential_reference: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: Default::default(),
        }
    }

    /// 接收端在第一张表之后关闭（模拟 UI 写文件失败）：导出必须停止，
    /// 不再查询第二张表，并且报告失败而不是成功。
    async fn assert_closed_receiver_stops_the_export(handler: &dyn FormatHandler) {
        let queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connection = SingleRowConnection {
            config: test_connection_config(),
            queries: queries.clone(),
        };
        let config = export_config(None);
        let plugin = crate::mysql::MySqlPlugin::default();
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();

        let export = handler.export_with_progress(&plugin, &connection, &config, Some(progress_tx));
        tokio::pin!(export);

        // 收到第一个进度事件就关闭接收端（模拟 UI 在写第一块数据前就失败）。
        // 导出 future 只在被轮询时推进：关闭之后由测试继续驱动它。
        let result = loop {
            let event = tokio::select! {
                biased;
                event = progress_rx.recv() => event,
                result = &mut export => {
                    panic!("导出在接收端关闭前就结束了: {result:?}")
                }
            }
            .expect("发送端在导出结束前就关闭了通道");
            if matches!(event, ExportProgressEvent::TableStart { .. }) {
                progress_rx.close();
                let result = tokio::time::timeout(std::time::Duration::from_secs(2), &mut export)
                    .await
                    .expect("接收端关闭后导出必须立即结束")
                    .expect("接收端关闭是正常返回路径，不是 Err");
                break result;
            }
        };
        // 关闭之后不再有新的进度事件：第一张表的数据和结束汇总都没有送达。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut delivered_after_close = Vec::new();
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, progress_rx.recv()).await {
            delivered_after_close.push(event);
        }
        assert!(
            delivered_after_close
                .iter()
                .all(|event| matches!(event, ExportProgressEvent::FetchingData { .. })),
            "关闭后只能读到关闭前已入队的事件，不能再有数据或完成事件: {delivered_after_close:?}"
        );

        assert_eq!(
            queries.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "接收端关闭后不应再查询第二张表"
        );
        assert!(!result.success, "接收端关闭的导出不能报告成功: {result:?}");
        assert_eq!(result.errors, vec!["export receiver closed".to_string()]);
        assert_eq!(result.rows_exported, 0);
    }

    #[tokio::test]
    async fn csv_export_stops_and_fails_when_the_receiver_closes() {
        assert_closed_receiver_stops_the_export(&CsvFormatHandler).await;
    }

    #[tokio::test]
    async fn txt_export_stops_and_fails_when_the_receiver_closes() {
        assert_closed_receiver_stops_the_export(&super::super::txt::TxtFormatHandler).await;
    }

    #[tokio::test]
    async fn json_export_stops_and_fails_when_the_receiver_closes() {
        assert_closed_receiver_stops_the_export(&super::super::json::JsonFormatHandler).await;
    }

    #[tokio::test]
    async fn csv_export_stops_before_the_first_table_when_already_cancelled() {
        assert_cancel_is_not_blocked_by_a_query(&CsvFormatHandler, false).await;
    }

    #[tokio::test]
    async fn csv_export_stops_a_running_query_on_cancel() {
        assert_cancel_is_not_blocked_by_a_query(&CsvFormatHandler, true).await;
    }

    #[tokio::test]
    async fn txt_export_stops_a_running_query_on_cancel() {
        assert_cancel_is_not_blocked_by_a_query(&super::super::txt::TxtFormatHandler, true).await;
    }

    #[test]
    fn test_parse_csv_data_supports_multiline_quoted_field() {
        let input = "id,content\n1,\"line1\nline2\"\n2,plain\n";
        let records =
            CsvFormatHandler::parse_csv_data_with_null_string(input, ',', Some('"'), None);
        assert_eq!(records.len(), 3);
        assert_eq!(
            records[0],
            vec![Some("id".to_string()), Some("content".to_string())]
        );
        assert_eq!(
            records[1],
            vec![Some("1".to_string()), Some("line1\nline2".to_string())]
        );
        assert_eq!(
            records[2],
            vec![Some("2".to_string()), Some("plain".to_string())]
        );
    }

    #[test]
    fn parse_csv_distinguishes_null_empty_and_literal_null_text() {
        let records = CsvFormatHandler::parse_csv_data_with_null_string(
            "\\N,\"\",NULL,\"\\N\"\n",
            ',',
            Some('"'),
            Some("\\N"),
        );
        assert_eq!(
            records,
            vec![vec![
                None,
                Some(String::new()),
                Some("NULL".to_string()),
                Some("\\N".to_string()),
            ]]
        );
    }

    #[test]
    fn parse_csv_preserves_a_row_containing_only_null_markers() {
        let records = CsvFormatHandler::parse_csv_data_with_null_string(
            "\\N,\\N\n\n",
            ',',
            Some('"'),
            Some("\\N"),
        );
        assert_eq!(records, vec![vec![None, None]]);
    }

    #[test]
    fn escape_delimited_csv_quotes_empty_and_literal_null_marker() {
        assert_eq!(
            escape_delimited_field("CSV", "", ',', Some('"'), "\\N").unwrap(),
            "\"\""
        );
        assert_eq!(
            escape_delimited_field("CSV", "\\N", ',', Some('"'), "\\N").unwrap(),
            "\"\\N\""
        );
        assert_eq!(
            escape_delimited_field("CSV", "NULL", ',', Some('"'), "\\N").unwrap(),
            "NULL"
        );
        assert!(escape_delimited_field("CSV", "", ',', None, "\\N").is_err());
    }

    #[test]
    fn csv_render_preserves_null_and_empty_text() {
        let result = QueryResult {
            sql: String::new(),
            columns: vec!["nullable".to_string(), "empty".to_string()],
            column_meta: vec![
                QueryColumnMeta::new("nullable", "TEXT"),
                QueryColumnMeta::new("empty", "TEXT"),
            ],
            rows: vec![vec![None, Some(String::new())]],
            binary_cells: vec![],
            elapsed_ms: 0,
            ..Default::default()
        };

        let output =
            render_delimited_query_result("CSV", &result, ',', Some('"'), true, "\n", "\\N")
                .expect("text-only CSV should render");

        assert_eq!(output, "nullable,empty\n\\N,\"\"\n");
    }

    #[test]
    fn csv_render_rejects_binary_sidecar_even_with_display_text() {
        let result = QueryResult {
            sql: String::new(),
            columns: vec!["payload".to_string()],
            column_meta: vec![QueryColumnMeta::new("payload", "BLOB")],
            rows: vec![vec![Some("true".to_string())]],
            binary_cells: vec![BinaryCell {
                row_index: 0,
                column_index: 0,
                bytes: b"true".to_vec(),
            }],
            elapsed_ms: 0,
            ..Default::default()
        };

        let error =
            render_delimited_query_result("CSV", &result, ',', Some('"'), true, "\n", "\\N")
                .expect_err("CSV has no binary wire encoding");

        assert!(
            error
                .to_string()
                .contains("CSV export does not support binary cell at row 1, column 1")
        );
    }

    fn typed_result(cells: Vec<db_value::CellState>) -> QueryResult {
        let labels = ["nullable", "empty", "payload"];
        let columns = labels
            .iter()
            .take(cells.len())
            .map(|label| db_value::ColumnDescriptor {
                id: (*label).to_string(),
                label: (*label).to_string(),
                native_type: "TEXT".to_string(),
                logical_type: "Text".to_string(),
                nullable: db_value::Nullability::Unknown,
                charset: None,
                collation: None,
                precision: None,
                scale: None,
            })
            .collect::<Vec<_>>();
        let batch = db_value::ResultBatch::try_new(
            0,
            columns,
            vec![db_value::ResultRow { id: 0, cells }],
            true,
        )
        .unwrap();
        QueryResult::from_typed_batch("select".to_string(), batch, 0).unwrap()
    }

    #[test]
    fn csv_render_prefers_typed_batch_over_stale_legacy_projection() {
        let mut result = typed_result(vec![
            db_value::CellState::Decoded(db_value::DbValue::Text("typed".to_string())),
            db_value::CellState::Decoded(db_value::DbValue::Null),
        ]);
        result.rows = vec![vec![Some("stale".to_string()), Some("stale".to_string())]];
        result.binary_cells = Vec::new();

        let output =
            render_delimited_query_result("CSV", &result, ',', Some('"'), true, "\n", "\\N")
                .expect("typed text cells should render");

        assert_eq!(output, "nullable,empty\ntyped,\\N\n");
    }

    #[test]
    fn csv_render_uses_typed_batch_binary_bytes_over_display_text() {
        let result = typed_result(vec![db_value::CellState::Decoded(
            db_value::DbValue::Binary(b"typed".to_vec()),
        )]);

        let error =
            render_delimited_query_result("CSV", &result, ',', Some('"'), true, "\n", "\\N")
                .expect_err("typed binary cells must be rejected");

        assert!(
            error
                .to_string()
                .contains("CSV export does not support binary cell")
        );
    }
}
