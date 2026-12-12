use crate::import_export::formats::{
    CANCELLED_MESSAGE, execute_truncate, is_cancelled, preflight_truncate,
};
use std::time::Instant;

use anyhow::{Result, anyhow};
use extension_protocol::data as wire_data;
use extension_protocol::method as wire_method;
use extension_protocol::row::Row;
use serde_json::Value;

use crate::connection::{DbConnection, DbError};
use crate::import_export::{
    CleanupReport, DataFormat, ImportAtomicity, ImportConfig, ImportProgressEvent,
    ImportProgressSender, ImportResult,
};
use crate::ipc::import_parse::{ParsedRows, parse_rows};
use crate::{DatabasePlugin, plugin};

const IMPORT_CHUNK_ROWS: usize = 1_000;

pub async fn import_data_with_progress(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    data: &str,
    file_name: &str,
    progress_tx: Option<ImportProgressSender>,
) -> Result<ImportResult> {
    if matches!(config.format, DataFormat::Sql | DataFormat::Xml) {
        return fallback_import(plugin, connection, config, data, file_name, progress_tx).await;
    }
    match import_rows_via_driver(
        plugin,
        connection,
        config,
        data,
        file_name,
        progress_tx.clone(),
    )
    .await
    {
        Ok(result) => Ok(result),
        Err(error) if is_not_supported(&error) => {
            fallback_import(plugin, connection, config, data, file_name, None).await
        }
        Err(error) => Err(error),
    }
}

async fn import_rows_via_driver(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    data: &str,
    file_name: &str,
    progress_tx: Option<ImportProgressSender>,
) -> Result<ImportResult> {
    let start = Instant::now();
    let table = config
        .table
        .as_ref()
        .ok_or_else(|| anyhow!("Table name required for external import"))?;
    send_progress(
        &progress_tx,
        ImportProgressEvent::FileStart {
            file: file_name.to_string(),
            file_index: 0,
            total_files: 1,
        },
    );
    send_progress(
        &progress_tx,
        ImportProgressEvent::ParsingFile {
            file: file_name.to_string(),
        },
    );
    // 先完成解析与能力检查，再触碰目标表：解析失败或驱动不满足原子性要求时
    // 不得执行 TRUNCATE。
    let parsed = parse_rows(config, data)?;
    let has_data = !parsed.rows.is_empty();
    if !has_data {
        // 空输入：没有任何会话可以依托，只能单独清表（或按配置跳过）。
        let truncated = truncate_target_if_needed(plugin, connection, config, table, false).await?;
        return Ok(import_result(
            true,
            0,
            0,
            Vec::new(),
            start,
            plugin.import_atomicity(),
            truncated,
            CleanupReport::default(),
        ));
    }
    preflight_truncate(plugin, config, true)?;
    // 清表必须发生在导入会话内部，才能与写入、提交同生共死；驱动不支持会话内清表时
    // 上面的事务性检查已经拒绝（atomicity 永远是 Unsupported），到这里说明调用方
    // 明确放弃了原子性，会话外清表是可接受的降级。
    let import_id = begin_import(connection, config, table, &parsed).await?;
    // 会话已经开启：清表失败也必须 abort，否则驱动侧导入会话和它持有的锁会
    // 留到连接归还之后，被后续任务复用。
    let truncated =
        match truncate_inside_import(plugin, connection, config, table, &import_id).await {
            Ok(truncated) => truncated,
            Err(error) => {
                let cleanup = abort_after_failure(connection, &import_id, "truncate failed").await;
                let summary = cleanup_summary(&cleanup);
                return Err(anyhow!(
                    "Truncate failed (import_id={import_id}): {error}{}",
                    if summary.is_empty() {
                        String::new()
                    } else {
                        format!(" cleanup: {summary};")
                    }
                ));
            }
        };
    let import_outcome = send_import_chunks(connection, &import_id, &parsed.rows, config).await;
    let cancelled = is_cancelled(config.cancellation.as_ref());
    match import_outcome {
        // 取消或 stop_on_error 中断：绝不提交，统一走 abort 回滚。
        Ok(_) if cancelled => {
            let cleanup = abort_after_failure(connection, &import_id, "import cancelled").await;
            Ok(import_result(
                false,
                0,
                0,
                vec![CANCELLED_MESSAGE.to_string()],
                start,
                plugin.import_atomicity(),
                truncated,
                cleanup,
            ))
        }
        Ok((rows_imported, failed_rows, errors)) if errors.is_empty() || !config.stop_on_error => {
            match commit_import(connection, &import_id).await {
                Ok(()) => Ok(import_result(
                    errors.is_empty(),
                    rows_imported,
                    failed_rows,
                    errors,
                    start,
                    plugin.import_atomicity(),
                    truncated,
                    CleanupReport::default(),
                )),
                Err(commit_error) => {
                    let cleanup = abort_after_failure(
                        connection,
                        &import_id,
                        &format!("commit failed: {commit_error}"),
                    )
                    .await;
                    let message = format!("Commit failed (import_id={import_id}): {commit_error}");
                    Ok(import_result(
                        false,
                        0,
                        0,
                        vec![message],
                        start,
                        plugin.import_atomicity(),
                        truncated,
                        cleanup,
                    ))
                }
            }
        }
        Ok((_, failed_rows, errors)) => {
            let cleanup =
                abort_after_failure(connection, &import_id, "import stopped on error").await;
            send_progress_error(&progress_tx, file_name, &errors);
            Ok(import_result(
                false,
                0,
                failed_rows,
                errors,
                start,
                plugin.import_atomicity(),
                truncated,
                cleanup,
            ))
        }
        Err(error) => {
            let cleanup = abort_after_failure(connection, &import_id, "chunk upload failed").await;
            let summary = cleanup_summary(&cleanup);
            Err(anyhow!(
                "{error} (import_id={import_id};{} )",
                if summary.is_empty() {
                    String::new()
                } else {
                    format!(" cleanup: {summary};")
                }
            ))
        }
    }
}

/// 失败后尝试回滚导入会话，并把回滚结果记录到 [`CleanupReport`]。
///
/// 回滚失败不能让目标表被当作干净状态继续复用，因此标记
/// `target_may_need_recovery`，由调用方决定是否关闭连接。
async fn abort_after_failure(
    connection: &dyn DbConnection,
    import_id: &str,
    reason: &str,
) -> CleanupReport {
    let mut cleanup = CleanupReport {
        rollback_attempted: true,
        ..CleanupReport::default()
    };
    match abort_import(connection, import_id).await {
        Ok(()) => cleanup.rollback_succeeded = true,
        Err(error) => {
            cleanup.target_may_need_recovery = true;
            cleanup.warning(format!(
                "abort import {import_id} failed after {reason}: {error}"
            ));
        }
    }
    cleanup
}

/// 在已开启的导入会话内清空目标表。
///
/// 驱动声明了 `data/import_truncate` 时通过该方法在会话事务内清表；否则回退为
/// 在同一连接上直接执行 `TRUNCATE`（会话外，无法随导入回滚）。
async fn truncate_inside_import(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    table: &str,
    import_id: &str,
) -> Result<bool> {
    if !preflight_truncate(plugin, config, true)? {
        return Ok(false);
    }
    if plugin.driver_declares_method(wire_method::DATA_IMPORT_TRUNCATE) {
        let _: wire_data::ImportTruncateResult = serde_json::from_value(
            connection
                .driver_request_value(
                    wire_method::DATA_IMPORT_TRUNCATE,
                    serde_json::to_value(wire_data::ImportTruncateParams {
                        import_id: import_id.to_string(),
                    })
                    .map_err(|error| anyhow!("serialize import truncate params: {error}"))?,
                )
                .await?,
        )?;
        return Ok(true);
    }
    let table_ref =
        plugin.format_table_reference(&config.database, config.schema.as_deref(), table);
    let sql = format!("TRUNCATE TABLE {table_ref}");
    if let Some(error) =
        execute_truncate(plugin, connection, &sql, config.cancellation.as_ref()).await
    {
        return Err(anyhow!("Truncate failed: {error}"));
    }
    Ok(true)
}

async fn begin_import(
    connection: &dyn DbConnection,
    config: &ImportConfig,
    table: &str,
    parsed: &ParsedRows,
) -> Result<String> {
    let value = connection
        .driver_request_value(
            wire_method::DATA_IMPORT_BEGIN,
            serde_json::json!({
                "table": table,
                "schema": config.schema,
                "database": empty_to_null(&config.database),
                "format": parsed.format,
                "columns": parsed.columns,
                "options": {"track_failed_rows": true}
            }),
        )
        .await?;
    let result: wire_data::ImportBeginResult = serde_json::from_value(value)?;
    Ok(result.import_id)
}

async fn send_import_chunks(
    connection: &dyn DbConnection,
    import_id: &str,
    rows: &[Row],
    config: &ImportConfig,
) -> Result<(u64, u64, Vec<String>)> {
    let mut rows_imported = 0u64;
    let mut failed_rows = 0u64;
    let mut errors = Vec::new();
    for chunk in rows.chunks(IMPORT_CHUNK_ROWS) {
        if is_cancelled(config.cancellation.as_ref()) {
            break;
        }
        let value = connection
            .driver_request_value(
                wire_method::DATA_IMPORT_CHUNK,
                serde_json::json!({ "import_id": import_id, "rows": chunk }),
            )
            .await?;
        let result: wire_data::ImportChunkResult = serde_json::from_value(value)?;
        rows_imported = rows_imported.saturating_add(result.inserted);
        failed_rows = failed_rows.saturating_add(result.failed.len() as u64);
        errors.extend(result.failed.into_iter().map(|row| row.message));
        if config.stop_on_error && !errors.is_empty() {
            break;
        }
    }
    Ok((rows_imported, failed_rows, errors))
}

async fn commit_import(connection: &dyn DbConnection, import_id: &str) -> Result<()> {
    connection
        .driver_request_value(
            wire_method::DATA_IMPORT_COMMIT,
            serde_json::json!({ "import_id": import_id }),
        )
        .await?;
    Ok(())
}

async fn abort_import(connection: &dyn DbConnection, import_id: &str) -> Result<()> {
    connection
        .driver_request_value(
            wire_method::DATA_IMPORT_ABORT,
            serde_json::json!({ "import_id": import_id }),
        )
        .await?;
    Ok(())
}

async fn truncate_target_if_needed(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    table: &str,
    has_data: bool,
) -> Result<bool> {
    if !preflight_truncate(plugin, config, has_data)? {
        return Ok(false);
    }
    let table_ref =
        plugin.format_table_reference(&config.database, config.schema.as_deref(), table);
    let sql = format!("TRUNCATE TABLE {table_ref}");
    if let Some(error) =
        execute_truncate(plugin, connection, &sql, config.cancellation.as_ref()).await
    {
        return Err(anyhow!("Truncate failed: {error}"));
    }
    Ok(true)
}

async fn fallback_import(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    config: &ImportConfig,
    data: &str,
    file_name: &str,
    progress_tx: Option<ImportProgressSender>,
) -> Result<ImportResult> {
    plugin::default_import_data_with_progress(
        plugin,
        connection,
        config,
        data,
        file_name,
        progress_tx,
    )
    .await
}

fn empty_to_null(value: &str) -> Value {
    if value.trim().is_empty() {
        Value::Null
    } else {
        Value::String(value.to_string())
    }
}

fn import_result(
    success: bool,
    rows_imported: u64,
    failed_rows: u64,
    errors: Vec<String>,
    start: Instant,
    atomicity: ImportAtomicity,
    truncated: bool,
    cleanup: CleanupReport,
) -> ImportResult {
    let cancelled = errors.iter().any(|error| error == CANCELLED_MESSAGE);
    ImportResult {
        success,
        rows_imported,
        failed_rows,
        errors,
        elapsed_ms: start.elapsed().as_millis(),
        atomicity,
        truncated_before_import: truncated,
        cancelled,
        cleanup,
    }
}

fn cleanup_summary(cleanup: &CleanupReport) -> String {
    let mut parts = Vec::new();
    if cleanup.target_may_need_recovery {
        parts.push("target may need recovery".to_string());
    }
    parts.extend(cleanup.warnings.iter().cloned());
    parts.join("; ")
}

fn send_progress(progress_tx: &Option<ImportProgressSender>, event: ImportProgressEvent) {
    if let Some(tx) = progress_tx {
        let _ = tx.send(event);
    }
}

fn send_progress_error(
    progress_tx: &Option<ImportProgressSender>,
    file_name: &str,
    errors: &[String],
) {
    for error in errors {
        send_progress(
            progress_tx,
            ImportProgressEvent::Error {
                file: file_name.to_string(),
                message: error.clone(),
            },
        );
    }
}

fn is_not_supported(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<DbError>()
        .is_some_and(|error| matches!(error, DbError::NotSupported(_)))
}
