use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use gpui::AsyncApp;
use one_core::gpui_tokio::Tokio;
use one_core::storage::DatabaseType;
use tokio_util::sync::CancellationToken;

use crate::{
    ColumnInfo, ForeignKeyDefinition, GlobalDbState, QueryColumnMeta, QueryResult, SqlResult,
    TableDataResponse, TableInfo, TableObjectType, plugin::DatabasePlugin,
};

use super::data_paging::{apply_keyset_where_clause, build_keyset_where_clause};
use super::{
    CompareRowSide, CompareTaskEvent, DEFAULT_DATA_COMPARE_PAGE_SIZE, DataCompareBatchResult,
    DataCompareBatchWarning, DataCompareBatchWarningKind, DataCompareColumnMapping,
    DataCompareLimits, DataCompareOptions, DataComparePagingDecision, DataCompareResult,
    DataCompareTableDependency, DataCompareTableFailure, DataCompareTablePair, RowData, SyncPlan,
    TableSchema, append_table_data_page_without_resync, build_table_data_request,
    common_column_mappings, compare_data_rows, data_compare_next_page_size,
    data_compare_paging_decision, identifier_key, map_column_type,
    normalize_compare_table_data_response, resync_typed_batch,
    rows_from_query_result_with_mappings, table_data_terminal_probe_required,
    table_schema_from_columns,
};

/// 数据比较用的 pinned 快照会话的 drop-safe 守卫。
///
/// 持有期间会话由守卫负责；正常路径调用 [`Self::finish`] 做回滚并关闭会话。
/// 查询 future 被 drop（UI 取消、任务 panic）时，`Drop` 把同样的清理作为独立
/// tokio 任务提交，不随被取消的 future 一起消失。
///
/// 守卫本身不是 RAII 的「构造即开启」：会话和快照由调用方先建立，再交给
/// [`Self::new`]，这样开启失败时不需要守卫介入。
pub struct SnapshotSessionGuard {
    db_state: GlobalDbState,
    session_id: String,
    transaction_begun: bool,
    live: bool,
}

struct DataCompareSnapshots {
    source: Option<SnapshotSessionGuard>,
    target: Option<SnapshotSessionGuard>,
}

impl DataCompareSnapshots {
    fn source_id(&self) -> Option<&str> {
        self.source.as_ref().map(SnapshotSessionGuard::session_id)
    }

    fn target_id(&self) -> Option<&str> {
        self.target.as_ref().map(SnapshotSessionGuard::session_id)
    }

    async fn finish(self) -> anyhow::Result<()> {
        let mut errors = Vec::new();
        for snapshot in [self.source, self.target].into_iter().flatten() {
            if let Err(error) = snapshot.finish().await {
                errors.push(error);
            }
        }
        let mut errors = errors.into_iter();
        let Some(mut result) = errors.next() else {
            return Ok(());
        };
        for error in errors {
            result = attach_snapshot_cleanup_error(result, Some(error));
        }
        Err(result)
    }
}

async fn open_data_compare_snapshots(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
) -> anyhow::Result<DataCompareSnapshots> {
    let source = open_data_compare_snapshot_side(
        db_state,
        cx,
        &params.source_connection_id,
        &params.source_database,
        "source",
    )
    .await?;
    let target = open_data_compare_snapshot_side(
        db_state,
        cx,
        &params.target_connection_id,
        &params.target_database,
        "target",
    )
    .await?;
    Ok(DataCompareSnapshots { source, target })
}

async fn open_data_compare_snapshot_side(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    connection_id: &str,
    database: &str,
    side: &str,
) -> anyhow::Result<Option<SnapshotSessionGuard>> {
    let config = db_state
        .get_config(connection_id)
        .ok_or_else(|| anyhow::anyhow!("Connection not found: {connection_id}"))?;
    let DataCompareSnapshotStrategy::Transaction(begin_statements) =
        data_compare_snapshot_strategy(&config.database_type)
    else {
        return Ok(None);
    };
    let session_id = db_state
        .create_leased_session_on_runtime(cx, connection_id.to_string(), Some(database.to_string()))
        .await
        .map_err(|error| {
            anyhow::anyhow!("failed to open the leased {side} snapshot session: {error:#}")
        })?;
    let mut guard = SnapshotSessionGuard::new(db_state.clone(), session_id);
    if let Err(error) =
        begin_data_compare_snapshot(db_state, cx, guard.session_id(), begin_statements).await
    {
        let cleanup_error = guard.finish().await.err();
        return Err(attach_snapshot_cleanup_error(error, cleanup_error));
    }
    guard.mark_transaction_begun();
    Ok(Some(guard))
}

impl SnapshotSessionGuard {
    /// 绑定到已开启（尚未开启事务）的快照会话。
    pub fn new(db_state: GlobalDbState, session_id: String) -> Self {
        Self {
            db_state,
            session_id,
            transaction_begun: false,
            live: true,
        }
    }

    /// 已绑定的会话 id。
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 事务语句已成功执行：之后的清理必须先回滚。
    pub fn mark_transaction_begun(&mut self) {
        self.transaction_begun = true;
    }

    /// 正常结束：同步执行回滚与关闭，返回清理错误。
    pub async fn finish(mut self) -> anyhow::Result<()> {
        let result =
            cleanup_snapshot_session(&self.db_state, &self.session_id, self.transaction_begun)
                .await;
        self.live = false;
        result
    }
}

impl Drop for SnapshotSessionGuard {
    fn drop(&mut self) {
        if self.live {
            spawn_snapshot_session_cleanup(
                self.db_state.clone(),
                self.session_id.clone(),
                self.transaction_begun,
            );
        }
    }
}

/// 回滚只读事务并关闭快照会话。
async fn cleanup_snapshot_session(
    db_state: &GlobalDbState,
    session_id: &str,
    rollback: bool,
) -> anyhow::Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return cleanup_snapshot_session_in_runtime(db_state, session_id, rollback).await;
    }
    // 清理经常发生在没有 Tokio 上下文的 GPUI 前台执行器上；直接 await 会被
    // 运行时契约拒绝，导致回滚失败、事务泄漏。这里丢回登记的运行时执行。
    let Some(handle) = Tokio::try_handle() else {
        return cleanup_snapshot_session_in_runtime(db_state, session_id, rollback).await;
    };
    let db_state = db_state.clone();
    let session_id = session_id.to_string();
    handle
        .spawn(async move {
            cleanup_snapshot_session_in_runtime(&db_state, &session_id, rollback).await
        })
        .await
        .map_err(|error| anyhow::anyhow!("snapshot session cleanup task failed: {error:#}"))?
}

async fn cleanup_snapshot_session_in_runtime(
    db_state: &GlobalDbState,
    session_id: &str,
    rollback: bool,
) -> anyhow::Result<()> {
    let rollback_error = if rollback {
        match db_state
            .execute_session(session_id.to_string(), "ROLLBACK".to_string(), None)
            .await
        {
            Ok(results) => validate_snapshot_statement_results(&results).err(),
            Err(error) => Some(error),
        }
        .map(|error| anyhow::anyhow!("failed to rollback consistent read snapshot: {error:#}"))
    } else {
        None
    };
    let close_error = db_state
        .close_session_direct(session_id)
        .await
        .err()
        .map(|error| anyhow::anyhow!("failed to close snapshot session: {error:#}"));
    match (rollback_error, close_error) {
        (None, None) => Ok(()),
        (Some(error), None) | (None, Some(error)) => Err(error),
        (Some(rollback), Some(close)) => Err(attach_snapshot_cleanup_error(rollback, Some(close))),
    }
}

/// 被取消的路径：把清理提交为独立任务，不随持有守卫的 future 一起被 drop。
fn spawn_snapshot_session_cleanup(db_state: GlobalDbState, session_id: String, rollback: bool) {
    // Drop 可能发生在任意线程：优先用应用登记的运行时；当前线程就在运行时里时
    // （例如测试、或取消来自 tokio worker）直接用当前句柄，避免清理被静默丢弃。
    let handle = Tokio::try_handle().or_else(|| tokio::runtime::Handle::try_current().ok());
    let Some(handle) = handle else {
        tracing::warn!(
            "tokio runtime is gone; abandoning data-compare snapshot session {session_id}"
        );
        return;
    };
    handle.spawn(async move {
        if let Err(error) = cleanup_snapshot_session(&db_state, &session_id, rollback).await {
            tracing::error!("data-compare snapshot session cleanup after drop failed: {error:#}");
        }
    });
}

/// Records one table result without allowing a single table failure to discard
/// results that were already compared successfully.
pub fn record_data_compare_pair_result(
    table_results: &mut Vec<DataCompareResult>,
    table_failures: &mut Vec<DataCompareTableFailure>,
    target_table: String,
    result: anyhow::Result<DataCompareResult>,
) {
    match result {
        Ok(result) => table_results.push(result),
        Err(error) => table_failures.push(DataCompareTableFailure {
            table: target_table,
            error: format!("{error:#}"),
        }),
    }
}

impl GlobalDbState {
    /// Builds the data synchronization plan using the target connection's
    /// dialect. A blocked result intentionally falls back to the generic plan
    /// so callers can still inspect warnings without requiring a live target
    /// connection or plugin.
    pub fn prepare_data_sync_plan_for_target(
        &self,
        result: &DataCompareBatchResult,
        target_connection_id: &str,
        target_database: &str,
        target_schema: Option<&str>,
    ) -> anyhow::Result<SyncPlan> {
        if result.is_sync_sql_blocked() {
            return Ok(super::build_data_sync_batch_plan(result));
        }

        let config = self
            .get_config(target_connection_id)
            .ok_or_else(|| anyhow::anyhow!("Connection not found: {target_connection_id}"))?;
        let plugin = self.get_plugin(&config.database_type)?;

        Ok(super::build_data_sync_batch_plan_with_plugin(
            result,
            target_database,
            target_schema,
            plugin.as_ref(),
        ))
    }

    /// Loads, compares, and prepares all selected table pairs.
    ///
    /// This is deliberately database-layer orchestration. Callers only provide
    /// connection/table parameters and translate the structured events into
    /// localized progress UI.
    pub async fn prepare_data_compare_from_tables(
        &self,
        cx: &mut AsyncApp,
        params: super::DataCompareParams,
        mut report: impl FnMut(CompareTaskEvent),
    ) -> anyhow::Result<DataCompareBatchResult> {
        let started_at = Instant::now();
        let total_tables = params.table_pairs.len();
        report(CompareTaskEvent::Started {
            task_id: uuid::Uuid::new_v4().to_string(),
            total_tables,
        });

        let mut table_results = Vec::with_capacity(total_tables);
        let mut table_failures = Vec::new();
        let mut batch_warnings = data_compare_snapshot_warnings(self, &params)?;
        let snapshots = open_data_compare_snapshots(self, cx, &params).await?;
        for (index, pair) in params.table_pairs.iter().cloned().enumerate() {
            ensure_data_compare_not_cancelled(&params.cancellation)?;
            report(CompareTaskEvent::TableStarted {
                table: pair.target_table.clone(),
                table_index: index + 1,
                total_tables,
            });
            let target_table = pair.target_table.clone();
            // 取消与单表读取竞争：取消后立刻返回，正在进行的读取由守卫的 Drop
            // 回滚并关闭快照会话；被取消的那张表的结果不记录。
            let result = tokio::select! {
                biased;
                _ = params.cancellation.cancelled() => {
                    Err(anyhow::anyhow!(crate::executor::CANCELLED_MESSAGE))
                }
                result = execute_data_compare_pair_with_savepoints(
                    self,
                    cx,
                    &params,
                    pair,
                    index,
                    snapshots.source_id(),
                    snapshots.target_id(),
                    &mut report,
                ) => result,
            };
            ensure_data_compare_not_cancelled(&params.cancellation)?;
            match &result {
                Ok(result) => {
                    report(CompareTaskEvent::TableFinished {
                        table: result.target_table.clone(),
                        added: result.added.len(),
                        removed: result.removed.len(),
                        modified: result.modified.len(),
                    });
                }
                Err(error) => {
                    let message = format!("{error:#}");
                    report(CompareTaskEvent::Error {
                        table: Some(target_table.clone()),
                        message: message.clone(),
                    });
                }
            }
            record_data_compare_pair_result(
                &mut table_results,
                &mut table_failures,
                target_table,
                result,
            );
        }

        ensure_data_compare_not_cancelled(&params.cancellation)?;
        snapshots.finish().await?;
        report(CompareTaskEvent::LoadingMetadata { table: None });
        let successful_target_tables =
            successful_target_table_keys(&table_results, params.case_sensitive_identifiers);
        let missing_target_tables =
            missing_target_table_keys(&table_results, params.case_sensitive_identifiers);
        let dependency_result = if successful_target_tables.is_empty() {
            DataCompareDependencyLoadResult::default()
        } else {
            load_data_compare_table_dependencies(
                self,
                cx,
                &params,
                &successful_target_tables,
                &missing_target_tables,
                &mut report,
            )
            .await
        };
        let result = DataCompareBatchResult {
            table_results,
            table_dependencies: dependency_result.dependencies,
            table_failures,
            batch_warnings: {
                batch_warnings.extend(dependency_result.warnings);
                batch_warnings
            },
        };
        report(CompareTaskEvent::Finished {
            elapsed_ms: started_at.elapsed().as_millis().min(u64::MAX as u128) as u64,
        });
        Ok(result)
    }
}

/// 比较被取消时返回统一的取消错误，调用方据此丢弃本轮结果。
fn ensure_data_compare_not_cancelled(cancellation: &CancellationToken) -> anyhow::Result<()> {
    if cancellation.is_cancelled() {
        anyhow::bail!(crate::executor::CANCELLED_MESSAGE);
    }
    Ok(())
}

async fn execute_data_compare_pair_with_savepoints(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
    pair: DataCompareTablePair,
    index: usize,
    source_snapshot_session: Option<&str>,
    target_snapshot_session: Option<&str>,
    report: &mut impl FnMut(CompareTaskEvent),
) -> anyhow::Result<DataCompareResult> {
    let savepoint = format!("navop_compare_pair_{index}");
    let sessions = [source_snapshot_session, target_snapshot_session];
    let started = begin_pair_savepoints(db_state, cx, &sessions, &savepoint).await?;
    let result = execute_data_compare_pair(
        db_state,
        cx,
        params,
        pair,
        source_snapshot_session,
        target_snapshot_session,
        report,
    )
    .await;
    let cleanup = finish_pair_savepoints(db_state, cx, &started, &savepoint, result.is_ok()).await;
    match (result, cleanup) {
        (Ok(result), Ok(())) => Ok(result),
        (Ok(_), Err(error)) | (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => Err(attach_snapshot_cleanup_error(error, Some(cleanup))),
    }
}

async fn begin_pair_savepoints<'a>(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    sessions: &[Option<&'a str>],
    savepoint: &str,
) -> anyhow::Result<Vec<&'a str>> {
    let mut started = Vec::new();
    for session_id in sessions.iter().flatten() {
        let statement = format!("SAVEPOINT {savepoint}");
        if let Err(error) = execute_snapshot_statement(db_state, cx, session_id, &statement).await {
            let cleanup = finish_pair_savepoints(db_state, cx, &started, savepoint, false).await;
            return Err(attach_snapshot_cleanup_error(error, cleanup.err()));
        }
        started.push(*session_id);
    }
    Ok(started)
}

async fn finish_pair_savepoints(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    sessions: &[&str],
    savepoint: &str,
    release: bool,
) -> anyhow::Result<()> {
    let mut errors = Vec::new();
    for session_id in sessions {
        let statement = if release {
            format!("RELEASE SAVEPOINT {savepoint}")
        } else {
            format!("ROLLBACK TO SAVEPOINT {savepoint}")
        };
        if let Err(error) = execute_snapshot_statement(db_state, cx, session_id, &statement).await {
            errors.push(error);
            continue;
        }
        if !release {
            let statement = format!("RELEASE SAVEPOINT {savepoint}");
            if let Err(error) =
                execute_snapshot_statement(db_state, cx, session_id, &statement).await
            {
                errors.push(error);
            }
        }
    }
    let mut errors = errors.into_iter();
    let Some(mut result) = errors.next() else {
        return Ok(());
    };
    for error in errors {
        result = attach_snapshot_cleanup_error(result, Some(error));
    }
    Err(result)
}

async fn execute_data_compare_pair(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
    pair: DataCompareTablePair,
    source_snapshot_session: Option<&str>,
    target_snapshot_session: Option<&str>,
    report: &mut impl FnMut(CompareTaskEvent),
) -> anyhow::Result<DataCompareResult> {
    let source_table = target_table_info(
        db_state,
        cx,
        &params.source_connection_id,
        &params.source_database,
        params.source_schema.clone(),
        &pair.source_table,
        params.case_sensitive_identifiers,
    )
    .await?;
    if matches!(
        source_table.as_ref().map(|table| table.object_type),
        Some(TableObjectType::View)
    ) {
        anyhow::bail!(
            "Source object `{}` is a view; data comparison and synchronization for views is not supported",
            pair.source_table
        );
    }

    report(CompareTaskEvent::LoadingMetadata {
        table: Some(pair.source_table.clone()),
    });
    let source_columns = load_table_columns(
        db_state,
        cx,
        &params.source_connection_id,
        &params.source_database,
        params.source_schema.clone(),
        &pair.source_table,
    )
    .await?;

    let target_table = target_table_info(
        db_state,
        cx,
        &params.target_connection_id,
        &params.target_database,
        params.target_schema.clone(),
        &pair.target_table,
        params.case_sensitive_identifiers,
    )
    .await?;
    match target_table {
        None => {
            return execute_data_compare_missing_target_pair(
                db_state,
                cx,
                params,
                pair,
                source_columns,
                source_snapshot_session,
                report,
            )
            .await;
        }
        Some(target_table) if target_table.object_type == TableObjectType::View => {
            anyhow::bail!(
                "Target object `{}` is a view; data comparison and synchronization for views is not supported",
                pair.target_table
            );
        }
        Some(_) => {}
    }

    report(CompareTaskEvent::LoadingMetadata {
        table: Some(pair.target_table.clone()),
    });
    let target_columns = load_table_columns(
        db_state,
        cx,
        &params.target_connection_id,
        &params.target_database,
        params.target_schema.clone(),
        &pair.target_table,
    )
    .await?;
    let key_columns = resolve_key_columns_for_table(
        &params.key_columns,
        &source_columns,
        &target_columns,
        params.case_sensitive_identifiers,
        &pair,
    )?;
    let target_key_columns = matching_target_columns(
        &key_columns,
        &target_columns,
        params.case_sensitive_identifiers,
    );

    report(CompareTaskEvent::CountingRows {
        table: pair.source_table.clone(),
        side: CompareRowSide::Source,
    });
    let source_response = load_table_data(
        db_state,
        cx,
        &params.source_connection_id,
        &params.source_database,
        params.source_schema.clone(),
        &pair.source_table,
        source_snapshot_session,
        &key_columns,
        &source_columns,
        params.case_sensitive_identifiers,
        params.limits,
        CompareRowSide::Source,
        &pair.source_table,
        report,
    )
    .await?;
    report(CompareTaskEvent::CountingRows {
        table: pair.target_table.clone(),
        side: CompareRowSide::Target,
    });
    let target_response = load_table_data(
        db_state,
        cx,
        &params.target_connection_id,
        &params.target_database,
        params.target_schema.clone(),
        &pair.target_table,
        target_snapshot_session,
        &target_key_columns,
        &target_columns,
        params.case_sensitive_identifiers,
        params.limits,
        CompareRowSide::Target,
        &pair.target_table,
        report,
    )
    .await?;

    report(CompareTaskEvent::ComparingRows {
        table: pair.target_table.clone(),
    });
    build_data_compare_result(
        pair,
        key_columns,
        source_response,
        target_response,
        params.case_sensitive_identifiers,
    )
}

async fn execute_data_compare_missing_target_pair(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
    pair: DataCompareTablePair,
    source_columns: Vec<ColumnInfo>,
    source_snapshot_session: Option<&str>,
    report: &mut impl FnMut(CompareTaskEvent),
) -> anyhow::Result<DataCompareResult> {
    let source_db_type = db_state
        .get_config(&params.source_connection_id)
        .ok_or_else(|| anyhow::anyhow!("Connection not found: {}", params.source_connection_id))?
        .database_type
        .clone();
    let target_db_type = db_state
        .get_config(&params.target_connection_id)
        .ok_or_else(|| anyhow::anyhow!("Connection not found: {}", params.target_connection_id))?
        .database_type
        .clone();
    let target_columns =
        map_missing_target_columns(&source_columns, &source_db_type, &target_db_type)?;
    let key_columns = resolve_key_columns_for_table(
        &params.key_columns,
        &source_columns,
        &source_columns,
        params.case_sensitive_identifiers,
        &pair,
    )?;
    report(CompareTaskEvent::CountingRows {
        table: pair.source_table.clone(),
        side: CompareRowSide::Source,
    });
    let source_response = load_table_data(
        db_state,
        cx,
        &params.source_connection_id,
        &params.source_database,
        params.source_schema.clone(),
        &pair.source_table,
        source_snapshot_session,
        &key_columns,
        &source_columns,
        params.case_sensitive_identifiers,
        params.limits,
        CompareRowSide::Source,
        &pair.source_table,
        report,
    )
    .await?;
    report(CompareTaskEvent::ComparingRows {
        table: pair.target_table.clone(),
    });
    build_missing_target_table_result(
        pair,
        key_columns,
        &target_columns,
        source_response,
        params.case_sensitive_identifiers,
    )
}

fn map_missing_target_columns(
    source_columns: &[ColumnInfo],
    source_db_type: &DatabaseType,
    target_db_type: &DatabaseType,
) -> anyhow::Result<Vec<ColumnInfo>> {
    source_columns
        .iter()
        .map(|column| {
            let mapping = map_column_type(&column.data_type, source_db_type, target_db_type);
            if !mapping.compatibility.is_safe_for_automatic_sync() {
                let warning = mapping.warning.as_deref().unwrap_or(
                    "目标数据库无法在不损失字段语义或精度的情况下表示该类型",
                );
                anyhow::bail!(
                    "字段 `{}` 的类型 `{}` 无法安全映射到目标数据库类型 `{}`，无法为缺失目标表生成 CREATE TABLE：{}",
                    column.name,
                    column.data_type,
                    mapping.target_type,
                    warning
                );
            }
            let mut mapped = column.clone();
            mapped.data_type = mapping.target_type;
            Ok(mapped)
        })
        .collect()
}

async fn load_table_columns(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    connection_id: &str,
    database: &str,
    schema: Option<String>,
    table: &str,
) -> anyhow::Result<Vec<ColumnInfo>> {
    let db_state = db_state.clone();
    let connection_id = connection_id.to_string();
    let database = database.to_string();
    let table = table.to_string();
    Tokio::spawn_result(cx, async move {
        db_state
            .list_columns_direct(&connection_id, &database, schema, &table)
            .await
    })
    .await
}

async fn target_table_info(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    connection_id: &str,
    database: &str,
    schema: Option<String>,
    table: &str,
    case_sensitive_identifiers: bool,
) -> anyhow::Result<Option<TableInfo>> {
    let db_state = db_state.clone();
    let connection_id = connection_id.to_string();
    let database = database.to_string();
    let tables = Tokio::spawn_result(cx, async move {
        db_state
            .list_tables_direct(&connection_id, &database, schema)
            .await
    })
    .await?;
    Ok(matching_table(&tables, table, case_sensitive_identifiers).cloned())
}

fn matching_table<'a>(
    tables: &'a [TableInfo],
    table: &str,
    case_sensitive_identifiers: bool,
) -> Option<&'a TableInfo> {
    let expected = table_lookup_key(table, case_sensitive_identifiers);
    tables
        .iter()
        .find(|candidate| table_lookup_key(&candidate.name, case_sensitive_identifiers) == expected)
}

async fn load_table_data(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    connection_id: &str,
    database: &str,
    schema: Option<String>,
    table: &str,
    snapshot_session: Option<&str>,
    key_columns: &[String],
    business_columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
    limits: DataCompareLimits,
    side: CompareRowSide,
    progress_table: &str,
    report: &mut impl FnMut(CompareTaskEvent),
) -> anyhow::Result<TableDataResponse> {
    if snapshot_session.is_some() {
        return load_table_data_pages(
            db_state,
            cx,
            connection_id,
            snapshot_session,
            database,
            schema,
            table,
            key_columns,
            business_columns,
            case_sensitive_identifiers,
            limits,
            side,
            progress_table,
            report,
        )
        .await;
    }
    let config = db_state
        .get_config(connection_id)
        .ok_or_else(|| anyhow::anyhow!("Connection not found: {connection_id}"))?;
    let snapshot = data_compare_snapshot_strategy(&config.database_type);
    let DataCompareSnapshotStrategy::Transaction(begin_statements) = snapshot else {
        return load_table_data_pages(
            db_state,
            cx,
            connection_id,
            None,
            database,
            schema,
            table,
            key_columns,
            business_columns,
            case_sensitive_identifiers,
            limits,
            side,
            progress_table,
            report,
        )
        .await;
    };

    let session_id = db_state
        .create_leased_session_on_runtime(
            cx,
            connection_id.to_string(),
            Some(database.to_string()),
        )
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to open a pinned session for the consistent read snapshot on {side:?}: {error:#}"
            )
        })?;

    // 守卫从此刻起负责该会话：无论下面的 future 如何结束（正常返回、报错、
    // 被 UI 取消而 drop），会话都会被回滚并关闭。
    let mut snapshot_guard = SnapshotSessionGuard::new(db_state.clone(), session_id.clone());
    if let Err(error) =
        begin_data_compare_snapshot(db_state, cx, &session_id, begin_statements).await
    {
        let cleanup_error = snapshot_guard.finish().await.err();
        return Err(attach_snapshot_cleanup_error(error, cleanup_error));
    }
    // 只有事务确实开启成功，回滚才有意义；开启失败的会话只需关闭。
    snapshot_guard.mark_transaction_begun();

    let result = load_table_data_pages(
        db_state,
        cx,
        connection_id,
        Some(&snapshot_guard.session_id()),
        database,
        schema,
        table,
        key_columns,
        business_columns,
        case_sensitive_identifiers,
        limits,
        side,
        progress_table,
        report,
    )
    .await;
    let cleanup_error = snapshot_guard.finish().await.err();
    match result {
        Ok(response) => match cleanup_error {
            Some(error) => Err(error),
            None => Ok(response),
        },
        Err(error) => Err(attach_snapshot_cleanup_error(error, cleanup_error)),
    }
}

async fn load_table_data_pages(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    connection_id: &str,
    session_id: Option<&str>,
    database: &str,
    schema: Option<String>,
    table: &str,
    key_columns: &[String],
    business_columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
    limits: DataCompareLimits,
    side: CompareRowSide,
    progress_table: &str,
    report: &mut impl FnMut(CompareTaskEvent),
) -> anyhow::Result<TableDataResponse> {
    let config = db_state
        .get_config(connection_id)
        .ok_or_else(|| anyhow::anyhow!("Connection not found: {connection_id}"))?;
    let plugin = db_state.get_plugin(&config.database_type)?;
    let order_columns =
        stable_order_columns(key_columns, business_columns, case_sensitive_identifiers);
    let order_by_clause = quoted_order_by_clause(plugin.as_ref(), &order_columns);
    let has_internal_rowid = plugin.supports_rowid();
    let internal_rowid_alias = plugin.rowid_column_alias().to_string();
    let mut page = 1usize;
    let mut accumulated: Option<TableDataResponse> = None;
    let mut keyset_where_clause: Option<String> = None;

    loop {
        let accumulated_rows = accumulated
            .as_ref()
            .map(|response| response.query_result.rows.len())
            .unwrap_or_default();
        let requested_page_size =
            data_compare_next_page_size(DEFAULT_DATA_COMPARE_PAGE_SIZE, accumulated_rows, limits)?;
        let request = build_table_data_request(
            database.to_string(),
            schema.clone(),
            table.to_string(),
            order_by_clause.as_deref(),
            page,
            accumulated_rows,
            requested_page_size,
        );
        let mut request = apply_keyset_where_clause(request, keyset_where_clause.as_deref());
        if let Some(total_count) = accumulated.as_ref().map(|response| response.total_count) {
            request = request.with_known_total_count(total_count);
        }
        let response =
            query_compare_table_data(db_state, cx, connection_id, session_id, request).await?;
        let response = normalize_compare_table_data_response(
            response,
            has_internal_rowid.then_some(internal_rowid_alias.as_str()),
            &config.database_type,
            business_columns,
        )?;
        let page_row_count = response.query_result.rows.len();
        let next_keyset_where_clause = build_keyset_where_clause(
            plugin.as_ref(),
            key_columns,
            business_columns,
            &response.query_result,
            case_sensitive_identifiers,
        )?;
        append_table_data_page_without_resync(&mut accumulated, response)?;
        keyset_where_clause = next_keyset_where_clause;
        let accumulated_response = accumulated
            .as_ref()
            .expect("append_table_data_page always initializes the accumulator");
        report(CompareTaskEvent::FetchingRows {
            table: progress_table.to_string(),
            side,
            fetched_rows: accumulated_response.query_result.rows.len(),
            total_rows: Some(accumulated_response.total_count),
        });
        match data_compare_paging_decision(
            accumulated_response.query_result.rows.len(),
            accumulated_response.total_count,
            page_row_count,
            requested_page_size,
            page,
            limits,
        )? {
            DataComparePagingDecision::Complete => {
                if table_data_terminal_probe_required(
                    accumulated_response.query_result.rows.len(),
                    accumulated_response.total_count,
                    page_row_count,
                    requested_page_size,
                ) {
                    let probe_page = page
                        .checked_add(1)
                        .ok_or_else(|| anyhow::anyhow!("data compare page number overflow"))?;
                    let probe_request = build_table_data_request(
                        database.to_string(),
                        schema.clone(),
                        table.to_string(),
                        order_by_clause.as_deref(),
                        probe_page,
                        accumulated_response.query_result.rows.len(),
                        1,
                    )
                    .with_known_total_count(accumulated_response.total_count);
                    let probe_request =
                        apply_keyset_where_clause(probe_request, keyset_where_clause.as_deref());
                    let probe = query_compare_table_data(
                        db_state,
                        cx,
                        connection_id,
                        session_id,
                        probe_request,
                    )
                    .await?;
                    let probe = normalize_compare_table_data_response(
                        probe,
                        has_internal_rowid.then_some(internal_rowid_alias.as_str()),
                        &config.database_type,
                        business_columns,
                    )?;
                    append_table_data_page_without_resync(&mut accumulated, probe)?;
                }
                return Ok(accumulated.take().expect("accumulated response exists"));
            }
            DataComparePagingDecision::Truncated => {
                return Ok(accumulated.take().expect("accumulated response exists"));
            }
            DataComparePagingDecision::Continue => {}
        }
        page = page
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("data compare page number overflow"))?;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataCompareSnapshotStrategy {
    Transaction(&'static [&'static str]),
    BestEffort(&'static str),
}

fn data_compare_snapshot_strategy(database_type: &DatabaseType) -> DataCompareSnapshotStrategy {
    match database_type {
        DatabaseType::PostgreSQL => DataCompareSnapshotStrategy::Transaction(&[
            "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
        ]),
        DatabaseType::MySQL => DataCompareSnapshotStrategy::Transaction(&[
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            "START TRANSACTION READ ONLY",
        ]),
        DatabaseType::SQLite => DataCompareSnapshotStrategy::Transaction(&["BEGIN"]),
        DatabaseType::MSSQL => DataCompareSnapshotStrategy::BestEffort(
            "SQL Server SNAPSHOT isolation requires database-level ALLOW_SNAPSHOT_ISOLATION configuration; the compare workflow does not silently substitute a long-running SERIALIZABLE transaction",
        ),
        DatabaseType::ClickHouse => DataCompareSnapshotStrategy::BestEffort(
            "ClickHouse does not provide a transaction snapshot spanning the separate COUNT and page queries used by this workflow",
        ),
        DatabaseType::TDengine => DataCompareSnapshotStrategy::BestEffort(
            "TDengine does not provide a transaction snapshot spanning the separate COUNT and page queries used by this workflow",
        ),
        DatabaseType::DuckDB => DataCompareSnapshotStrategy::BestEffort(
            "DuckDB snapshot semantics have not been enabled for the compare workflow",
        ),
        DatabaseType::Oracle => DataCompareSnapshotStrategy::BestEffort(
            "Oracle snapshot semantics have not been enabled for the compare workflow",
        ),
        DatabaseType::External { .. } => DataCompareSnapshotStrategy::BestEffort(
            "external drivers do not declare a host-verifiable consistent snapshot contract",
        ),
    }
}

fn data_compare_snapshot_warnings(
    db_state: &GlobalDbState,
    params: &super::DataCompareParams,
) -> anyhow::Result<Vec<DataCompareBatchWarning>> {
    let sides = [
        (
            "source",
            params.source_connection_id.as_str(),
            params.source_database.as_str(),
        ),
        (
            "target",
            params.target_connection_id.as_str(),
            params.target_database.as_str(),
        ),
    ];
    let mut warnings = Vec::new();
    for (side, connection_id, database) in sides {
        let config = db_state
            .get_config(connection_id)
            .ok_or_else(|| anyhow::anyhow!("Connection not found: {connection_id}"))?;
        if let DataCompareSnapshotStrategy::BestEffort(reason) =
            data_compare_snapshot_strategy(&config.database_type)
        {
            warnings.push(DataCompareBatchWarning {
                table: None,
                kind: DataCompareBatchWarningKind::ConsistentSnapshotUnavailable,
                error: format!(
                    "{side} connection `{connection_id}` database `{database}` ({}) is using best-effort paging: {reason}",
                    config.database_type.as_str()
                ),
            });
        }
    }
    Ok(warnings)
}

async fn query_compare_table_data(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    connection_id: &str,
    session_id: Option<&str>,
    request: crate::types::TableDataRequest,
) -> anyhow::Result<TableDataResponse> {
    match session_id {
        Some(session_id) => {
            db_state
                .query_table_data_session_on_runtime(cx, session_id.to_string(), request)
                .await
        }
        None => {
            db_state
                .query_table_data(cx, connection_id.to_string(), request)
                .await
        }
    }
}

async fn begin_data_compare_snapshot(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    session_id: &str,
    statements: &[&str],
) -> anyhow::Result<()> {
    for statement in statements {
        execute_snapshot_statement(db_state, cx, session_id, statement)
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to begin consistent read snapshot with `{statement}`: {error:#}"
                )
            })?;
    }
    Ok(())
}

async fn execute_snapshot_statement(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    session_id: &str,
    statement: &str,
) -> anyhow::Result<()> {
    let results = db_state
        .execute_session_on_runtime(cx, session_id.to_string(), statement.to_string(), None)
        .await?;
    validate_snapshot_statement_results(&results)
}

fn validate_snapshot_statement_results(results: &[SqlResult]) -> anyhow::Result<()> {
    if results.is_empty() {
        anyhow::bail!("database returned no result");
    }
    for result in results {
        if let SqlResult::Error(error) = result {
            anyhow::bail!("{}", error.message);
        }
    }
    Ok(())
}

fn attach_snapshot_cleanup_error(
    error: anyhow::Error,
    cleanup_error: Option<anyhow::Error>,
) -> anyhow::Error {
    match cleanup_error {
        Some(cleanup_error) => error.context(format!(
            "consistent read snapshot cleanup also failed: {cleanup_error:#}"
        )),
        None => error,
    }
}

#[derive(Debug, Default)]
struct DataCompareDependencyLoadResult {
    dependencies: Vec<DataCompareTableDependency>,
    warnings: Vec<DataCompareBatchWarning>,
}

#[derive(Clone, Copy)]
struct DataCompareDependencyScope<'a> {
    source_database: &'a str,
    source_schema: Option<&'a str>,
    target_database: &'a str,
    target_schema: Option<&'a str>,
    case_sensitive_identifiers: bool,
}

async fn load_data_compare_table_dependencies(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
    successful_target_tables: &HashSet<String>,
    missing_target_tables: &HashSet<String>,
    report: &mut impl FnMut(CompareTaskEvent),
) -> DataCompareDependencyLoadResult {
    let mut result = DataCompareDependencyLoadResult::default();
    report(CompareTaskEvent::LoadingDependencyMetadata { table: None });
    let existing_target_tables = match load_target_table_lookup(db_state, cx, params).await {
        Ok(tables) => tables,
        Err(error) => {
            record_dependency_metadata_failure(
                &mut result.warnings,
                None,
                DataCompareBatchWarningKind::TargetTableMetadataUnavailable,
                error,
            );
            return result;
        }
    };
    let selected_target_tables = target_table_lookup(params);
    let mut seen = HashSet::new();
    for pair in &params.table_pairs {
        let table_key = table_lookup_key(&pair.target_table, params.case_sensitive_identifiers);
        let successful = successful_target_tables.contains(&table_key);
        let existing_name = existing_target_tables.get(&table_key);
        if !successful {
            continue;
        }
        if existing_name.is_none() {
            if !missing_target_tables.contains(&table_key) {
                record_dependency_metadata_failure(
                    &mut result.warnings,
                    Some(pair.target_table.clone()),
                    DataCompareBatchWarningKind::TargetTableMetadataUnavailable,
                    anyhow::anyhow!(
                        "target table `{}` disappeared before dependency metadata was loaded",
                        pair.target_table
                    ),
                );
            }
            continue;
        }
        report(CompareTaskEvent::LoadingDependencyMetadata {
            table: Some(pair.target_table.clone()),
        });
        let foreign_keys =
            match load_target_foreign_keys(db_state, cx, params, &pair.target_table).await {
                Ok(foreign_keys) => foreign_keys,
                Err(error) => {
                    record_dependency_metadata_failure(
                        &mut result.warnings,
                        Some(pair.target_table.clone()),
                        DataCompareBatchWarningKind::ForeignKeyMetadataUnavailable,
                        error,
                    );
                    continue;
                }
            };
        collect_table_dependencies(
            &mut result.dependencies,
            &mut seen,
            &selected_target_tables,
            &pair.target_table,
            foreign_keys,
            DataCompareDependencyScope {
                source_database: params.source_database.as_str(),
                source_schema: params.source_schema.as_deref(),
                target_database: params.target_database.as_str(),
                target_schema: params.target_schema.as_deref(),
                case_sensitive_identifiers: params.case_sensitive_identifiers,
            },
        );
    }
    result
}

pub fn record_dependency_metadata_failure(
    warnings: &mut Vec<DataCompareBatchWarning>,
    table: Option<String>,
    kind: DataCompareBatchWarningKind,
    error: anyhow::Error,
) {
    warnings.push(DataCompareBatchWarning {
        table,
        kind,
        error: format!("{error:#}"),
    });
}

async fn load_target_table_lookup(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
) -> anyhow::Result<HashMap<String, String>> {
    let db_state = db_state.clone();
    let connection_id = params.target_connection_id.clone();
    let database = params.target_database.clone();
    let schema = params.target_schema.clone();
    let tables = Tokio::spawn_result(cx, async move {
        db_state
            .list_tables_direct(&connection_id, &database, schema)
            .await
    })
    .await?;
    Ok(tables
        .into_iter()
        .map(|table| {
            (
                table_lookup_key(&table.name, params.case_sensitive_identifiers),
                table.name,
            )
        })
        .collect())
}

async fn load_target_foreign_keys(
    db_state: &GlobalDbState,
    cx: &mut AsyncApp,
    params: &super::DataCompareParams,
    table: &str,
) -> anyhow::Result<Vec<ForeignKeyDefinition>> {
    let db_state = db_state.clone();
    let connection_id = params.target_connection_id.clone();
    let database = params.target_database.clone();
    let schema = params.target_schema.clone();
    let table = table.to_string();
    Tokio::spawn_result(cx, async move {
        db_state
            .list_foreign_keys_direct(&connection_id, &database, schema, &table)
            .await
    })
    .await
}

fn target_table_lookup(params: &super::DataCompareParams) -> HashMap<String, String> {
    params
        .table_pairs
        .iter()
        .map(|pair| {
            (
                table_lookup_key(&pair.target_table, params.case_sensitive_identifiers),
                pair.target_table.clone(),
            )
        })
        .collect()
}

fn identifiers_equal(left: &str, right: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        left.trim() == right.trim()
    } else {
        left.trim().eq_ignore_ascii_case(right.trim())
    }
}

fn collect_table_dependencies(
    dependencies: &mut Vec<DataCompareTableDependency>,
    seen: &mut HashSet<(String, String)>,
    target_tables: &HashMap<String, String>,
    table: &str,
    foreign_keys: Vec<ForeignKeyDefinition>,
    scope: DataCompareDependencyScope<'_>,
) {
    for foreign_key in foreign_keys {
        let (parent_name, _, _) = resolve_dependency_parent_name(&foreign_key, scope);
        let parent_key = table_lookup_key(&parent_name, scope.case_sensitive_identifiers);
        let parent_table = target_tables
            .get(&parent_key)
            .cloned()
            .unwrap_or(parent_name);
        if table_lookup_key(table, scope.case_sensitive_identifiers) == parent_key {
            continue;
        }
        let edge = (table.to_string(), parent_table);
        if seen.insert(edge.clone()) {
            dependencies.push(DataCompareTableDependency {
                table: edge.0,
                referenced_table: edge.1,
            });
        }
    }
}

fn resolve_dependency_parent_name(
    foreign_key: &ForeignKeyDefinition,
    scope: DataCompareDependencyScope<'_>,
) -> (String, bool, bool) {
    let Some(namespace) = foreign_key.ref_schema.as_deref() else {
        return (foreign_key.ref_table.clone(), false, true);
    };
    let source_matches = namespace_matches_scope(
        namespace,
        scope.source_database,
        scope.source_schema,
        scope.case_sensitive_identifiers,
    );
    let target_matches = namespace_matches_scope(
        namespace,
        scope.target_database,
        scope.target_schema,
        scope.case_sensitive_identifiers,
    );
    let parent_name = if source_matches || target_matches {
        foreign_key.ref_table.clone()
    } else {
        format!("{namespace}.{}", foreign_key.ref_table)
    };
    (parent_name, source_matches, target_matches)
}

fn namespace_matches_scope(
    namespace: &str,
    database: &str,
    schema: Option<&str>,
    case_sensitive: bool,
) -> bool {
    identifiers_equal(namespace, database, case_sensitive)
        || schema.is_some_and(|schema| identifiers_equal(namespace, schema, case_sensitive))
}

pub fn build_data_compare_result(
    pair: DataCompareTablePair,
    key_columns: Vec<String>,
    mut source_response: TableDataResponse,
    mut target_response: TableDataResponse,
    case_sensitive_identifiers: bool,
) -> anyhow::Result<DataCompareResult> {
    // The compare chain prefers the in-process typed batch when one is present,
    // so reconcile it with the legacy projection the callers own before reading.
    resync_typed_batch(&mut source_response.query_result, false);
    resync_typed_batch(&mut target_response.query_result, false);
    validate_unique_query_columns(
        &source_response.query_result.columns,
        "source result columns",
        case_sensitive_identifiers,
    )?;
    validate_unique_query_columns(
        &target_response.query_result.columns,
        "target result columns",
        case_sensitive_identifiers,
    )?;
    let columns = common_column_mappings(
        &source_response.query_result.columns,
        &target_response.query_result.columns,
        case_sensitive_identifiers,
    );
    if columns.is_empty() {
        anyhow::bail!("No common columns to compare");
    }
    let compare_columns = columns
        .iter()
        .map(|column| column.source.clone())
        .collect::<Vec<_>>();
    let source_mappings = columns
        .iter()
        .map(|column| DataCompareColumnMapping {
            source: column.source.clone(),
            target: column.source.clone(),
        })
        .collect::<Vec<_>>();
    let source_rows = rows_from_query_result_with_mappings(
        &source_response.query_result,
        &source_mappings,
        case_sensitive_identifiers,
    )
    .map_err(|error| anyhow::anyhow!("Invalid source comparison data: {error}"))?;
    let target_rows = rows_from_query_result_with_mappings(
        &target_response.query_result,
        &columns,
        case_sensitive_identifiers,
    )
    .map_err(|error| anyhow::anyhow!("Invalid target comparison data: {error}"))?;
    let mut result = compare_data_rows(
        source_rows,
        target_rows,
        DataCompareOptions {
            source_table: pair.source_table,
            target_table: pair.target_table,
            key_columns,
            columns: compare_columns,
        },
    )?;
    result.source_truncated = source_response.query_result.rows.len() < source_response.total_count;
    result.target_truncated = target_response.query_result.rows.len() < target_response.total_count;
    let result = remap_data_compare_result_to_target_columns(result, &columns);
    Ok(attach_target_column_types(
        result,
        &target_response.query_result.column_meta,
    ))
}

pub fn build_missing_target_table_result(
    pair: DataCompareTablePair,
    key_columns: Vec<String>,
    source_columns: &[ColumnInfo],
    source_response: TableDataResponse,
    case_sensitive_identifiers: bool,
) -> anyhow::Result<DataCompareResult> {
    let mut result = build_data_compare_result(
        pair.clone(),
        key_columns,
        source_response,
        empty_target_response_from_columns(source_columns),
        case_sensitive_identifiers,
    )?;
    result.target_table_missing = true;
    result.missing_target_schema = Some(missing_target_table_schema(
        &pair.target_table,
        source_columns,
    ));
    Ok(result)
}

fn missing_target_table_schema(table_name: &str, source_columns: &[ColumnInfo]) -> TableSchema {
    table_schema_from_columns(table_name, source_columns)
}

fn attach_target_column_types(
    mut result: DataCompareResult,
    column_meta: &[QueryColumnMeta],
) -> DataCompareResult {
    result.column_types = result
        .columns
        .iter()
        .filter_map(|column| {
            column_meta
                .iter()
                .find(|meta| meta.name.eq_ignore_ascii_case(column))
                .map(|meta| (column.clone(), meta.db_type.clone()))
        })
        .collect();
    result
}

fn empty_target_response_from_columns(columns: &[ColumnInfo]) -> TableDataResponse {
    TableDataResponse {
        total_count: 0,
        page: 1,
        page_size: DEFAULT_DATA_COMPARE_PAGE_SIZE,
        duration: 0,
        query_result: QueryResult {
            sql: String::new(),
            columns: columns.iter().map(|column| column.name.clone()).collect(),
            column_meta: columns
                .iter()
                .map(|column| QueryColumnMeta::new(&column.name, &column.data_type))
                .collect(),
            rows: Vec::new(),
            binary_cells: Vec::new(),
            elapsed_ms: 0,
            ..Default::default()
        },
    }
}

pub fn resolve_key_columns(
    requested: &[String],
    source_columns: &[ColumnInfo],
    target_columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
) -> anyhow::Result<Vec<String>> {
    validate_unique_column_infos(
        source_columns,
        "source table columns",
        case_sensitive_identifiers,
    )?;
    validate_unique_column_infos(
        target_columns,
        "target table columns",
        case_sensitive_identifiers,
    )?;
    let source_names = column_map_by_identifier_key(source_columns, case_sensitive_identifiers);
    let target_names = column_map_by_identifier_key(target_columns, case_sensitive_identifiers);
    if !requested.is_empty() {
        let mut resolved = Vec::with_capacity(requested.len());
        for key_column in requested {
            let key = identifier_key(key_column, case_sensitive_identifiers);
            let Some(source_name) = source_names.get(&key) else {
                anyhow::bail!("Key column `{key_column}` does not exist on source table");
            };
            if !target_names.contains_key(&key) {
                anyhow::bail!("Key column `{key_column}` does not exist on target table");
            }
            resolved.push(source_name.clone());
        }
        return Ok(resolved);
    }

    let source_primary = source_columns
        .iter()
        .filter(|column| column.is_primary_key)
        .collect::<Vec<_>>();
    if source_primary.is_empty() {
        anyhow::bail!("Key columns are required when no common primary key can be inferred");
    }
    let target_primary_names = target_columns
        .iter()
        .filter(|column| column.is_primary_key)
        .map(|column| identifier_key(&column.name, case_sensitive_identifiers))
        .collect::<HashSet<_>>();
    if target_primary_names.len() != source_primary.len()
        || source_primary.iter().any(|column| {
            !target_primary_names
                .contains(&identifier_key(&column.name, case_sensitive_identifiers))
        })
    {
        anyhow::bail!(
            "No complete common primary key can be inferred; specify a unique key explicitly"
        );
    }
    Ok(source_primary
        .into_iter()
        .map(|column| column.name.clone())
        .collect())
}

pub fn resolve_key_columns_for_table(
    requested: &[String],
    source_columns: &[ColumnInfo],
    target_columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
    pair: &DataCompareTablePair,
) -> anyhow::Result<Vec<String>> {
    resolve_key_columns(
        requested,
        source_columns,
        target_columns,
        case_sensitive_identifiers,
    )
    .map_err(|error| {
        anyhow::anyhow!(
            "Key columns for `{}` -> `{}`: {error}",
            pair.source_table,
            pair.target_table
        )
    })
}

fn matching_target_columns(
    source_names: &[String],
    target_columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
) -> Vec<String> {
    let target_names = column_map_by_identifier_key(target_columns, case_sensitive_identifiers);
    source_names
        .iter()
        .filter_map(|name| {
            target_names
                .get(&identifier_key(name, case_sensitive_identifiers))
                .cloned()
        })
        .collect()
}

fn column_map_by_identifier_key(
    columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
) -> HashMap<String, String> {
    columns
        .iter()
        .map(|column| {
            (
                identifier_key(&column.name, case_sensitive_identifiers),
                column.name.clone(),
            )
        })
        .collect()
}

fn validate_unique_column_infos(
    columns: &[ColumnInfo],
    scope: &str,
    case_sensitive_identifiers: bool,
) -> anyhow::Result<()> {
    validate_unique_identifier_names(
        columns.iter().map(|column| column.name.as_str()),
        scope,
        case_sensitive_identifiers,
    )
}

fn validate_unique_query_columns(
    columns: &[String],
    scope: &str,
    case_sensitive_identifiers: bool,
) -> anyhow::Result<()> {
    validate_unique_identifier_names(
        columns.iter().map(String::as_str),
        scope,
        case_sensitive_identifiers,
    )
}

fn validate_unique_identifier_names<'a>(
    names: impl IntoIterator<Item = &'a str>,
    scope: &str,
    case_sensitive_identifiers: bool,
) -> anyhow::Result<()> {
    let mut seen = HashMap::new();
    for name in names {
        let key = identifier_key(name, case_sensitive_identifiers);
        if let Some(previous) = seen.insert(key, name.to_string()) {
            anyhow::bail!(
                "Duplicate case-insensitive column names in {scope}: `{previous}` and `{name}`"
            );
        }
    }
    Ok(())
}

fn stable_order_columns(
    key_columns: &[String],
    business_columns: &[ColumnInfo],
    case_sensitive_identifiers: bool,
) -> Vec<String> {
    let mut columns = key_columns.to_vec();
    let mut seen = columns
        .iter()
        .map(|column| identifier_key(column, case_sensitive_identifiers))
        .collect::<HashSet<_>>();
    columns.extend(
        business_columns
            .iter()
            .filter(|column| {
                column.is_primary_key
                    && seen.insert(identifier_key(&column.name, case_sensitive_identifiers))
            })
            .map(|column| column.name.clone()),
    );
    columns
}

pub fn quoted_order_by_clause(
    plugin: &dyn DatabasePlugin,
    key_columns: &[String],
) -> Option<String> {
    if key_columns.is_empty() {
        return None;
    }
    Some(
        key_columns
            .iter()
            .map(|column| plugin.quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn remap_data_compare_result_to_target_columns(
    mut result: DataCompareResult,
    mappings: &[DataCompareColumnMapping],
) -> DataCompareResult {
    let column_map = mappings
        .iter()
        .map(|mapping| (mapping.source.clone(), mapping.target.clone()))
        .collect::<HashMap<_, _>>();
    result.key_columns = result
        .key_columns
        .iter()
        .map(|column| target_column_name(column, &column_map))
        .collect();
    result.columns = result
        .columns
        .iter()
        .map(|column| target_column_name(column, &column_map))
        .collect();
    result.added = result
        .added
        .into_iter()
        .map(|row| remap_row_to_target_columns(row, &column_map))
        .collect();
    result.removed = result
        .removed
        .into_iter()
        .map(|row| remap_row_to_target_columns(row, &column_map))
        .collect();
    result.modified = result
        .modified
        .into_iter()
        .map(|row| super::DataCompareModifiedRow {
            key_values: row
                .key_values
                .into_iter()
                .map(|(column, value)| (target_column_name(&column, &column_map), value))
                .collect(),
            source_values: remap_row_to_target_columns(row.source_values, &column_map),
            target_values: remap_row_to_target_columns(row.target_values, &column_map),
            changes: row
                .changes
                .into_iter()
                .map(|(column, values)| (target_column_name(&column, &column_map), values))
                .collect(),
        })
        .collect();
    result
}

fn remap_row_to_target_columns(row: RowData, mappings: &HashMap<String, String>) -> RowData {
    row.into_iter()
        .filter_map(|(source, value)| mappings.get(&source).map(|target| (target.clone(), value)))
        .collect()
}

fn target_column_name(source_column: &str, mappings: &HashMap<String, String>) -> String {
    mappings
        .get(source_column)
        .cloned()
        .unwrap_or_else(|| source_column.to_string())
}

pub fn table_lookup_key(value: &str, case_sensitive_identifiers: bool) -> String {
    let value = value.trim();
    let value = match (value.chars().next(), value.chars().last()) {
        (Some('`'), Some('`')) | (Some('"'), Some('"')) | (Some('['), Some(']'))
            if value.len() >= 2 =>
        {
            &value[1..value.len() - 1]
        }
        _ => value,
    };
    identifier_key(value, case_sensitive_identifiers)
}

fn successful_target_table_keys(
    table_results: &[DataCompareResult],
    case_sensitive_identifiers: bool,
) -> HashSet<String> {
    table_results
        .iter()
        .map(|result| table_lookup_key(&result.target_table, case_sensitive_identifiers))
        .collect()
}

fn missing_target_table_keys(
    table_results: &[DataCompareResult],
    case_sensitive_identifiers: bool,
) -> HashSet<String> {
    table_results
        .iter()
        .filter(|result| result.target_table_missing)
        .map(|result| table_lookup_key(&result.target_table, case_sensitive_identifiers))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_info(name: &str, object_type: TableObjectType) -> TableInfo {
        TableInfo {
            name: name.to_string(),
            object_type,
            schema: None,
            comment: None,
            engine: None,

            create_time: None,
            charset: None,
            collation: None,
        }
    }

    fn compare_column(name: &str, primary: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: "BIGINT".to_string(),
            is_nullable: false,
            is_primary_key: primary,
            default_value: None,
            comment: None,
            charset: None,
            collation: None,
            is_auto_increment: false,
        }
    }

    #[test]
    fn inferred_keys_require_the_complete_common_primary_key() {
        let source = vec![
            compare_column("tenant_id", true),
            compare_column("id", true),
        ];
        let matching_target = source.clone();
        assert_eq!(
            resolve_key_columns(&[], &source, &matching_target, false).unwrap(),
            vec!["tenant_id".to_string(), "id".to_string()]
        );

        let partial_target = vec![
            compare_column("tenant_id", true),
            compare_column("id", false),
        ];
        let error = resolve_key_columns(&[], &source, &partial_target, false)
            .expect_err("a common subset of a composite key is not unique");
        assert!(error.to_string().contains("complete common primary key"));

        assert_eq!(
            resolve_key_columns(&["tenant_id".to_string()], &source, &source, false).unwrap(),
            vec!["tenant_id".to_string()],
            "explicit non-unique keys remain available for diagnostics and OFFSET pagination"
        );
    }

    #[test]
    fn offset_order_appends_remaining_primary_key_columns() {
        let columns = vec![
            compare_column("tenant_id", true),
            compare_column("id", true),
        ];
        let order = stable_order_columns(&["tenant_id".to_string()], &columns, false);
        assert_eq!(order, vec!["tenant_id".to_string(), "id".to_string()]);

        let plugin = crate::mysql::MySqlPlugin::default();
        assert_eq!(
            quoted_order_by_clause(&plugin, &order).as_deref(),
            Some("`tenant_id`, `id`")
        );
    }

    #[test]
    fn snapshot_statement_results_reject_empty_and_sql_errors() {
        assert!(validate_snapshot_statement_results(&[]).is_err());
        let results = [SqlResult::Error(crate::SqlErrorInfo {
            sql: "ROLLBACK".to_string(),
            message: "rollback failed".to_string(),
        })];
        let error = validate_snapshot_statement_results(&results).unwrap_err();
        assert_eq!(error.to_string(), "rollback failed");
    }

    #[test]
    fn cancelled_data_compare_reports_the_cancel_message() {
        let token = CancellationToken::new();
        assert!(ensure_data_compare_not_cancelled(&token).is_ok());
        token.cancel();
        let error = ensure_data_compare_not_cancelled(&token).unwrap_err();
        assert_eq!(error.to_string(), crate::executor::CANCELLED_MESSAGE);
    }

    #[tokio::test]
    async fn cancelled_data_compare_does_not_finish_a_table_read() {
        // 单表读取永远不结束；取消必须先于读取完成到达，而不是等到读取返回。
        let token = CancellationToken::new();
        token.cancel();
        let never = std::future::pending::<()>();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::select! {
                biased;
                _ = token.cancelled() => "cancelled",
                _ = never => "finished",
            }
        })
        .await
        .expect("取消应当立即解除等待");
        assert_eq!(outcome, "cancelled");
    }

    #[test]
    fn table_lookup_key_does_not_drop_dots_inside_identifiers() {
        assert_eq!(table_lookup_key("`a.b`", false), "a.b");
        assert_eq!(table_lookup_key("a.b", false), "a.b");
    }

    #[test]
    fn quoted_order_by_clause_quotes_keys_in_order() {
        let plugin = crate::mysql::MySqlPlugin::default();
        let keys = vec!["id".to_string(), "created_at".to_string()];
        assert_eq!(
            quoted_order_by_clause(&plugin, &keys).as_deref(),
            Some("`id`, `created_at`")
        );
    }

    #[test]
    fn matching_table_preserves_object_type_and_respects_case_sensitivity() {
        let tables = vec![
            table_info("users", TableObjectType::Table),
            table_info("AuditLog", TableObjectType::View),
        ];

        assert_eq!(
            matching_table(&tables, "users", true).map(|table| table.object_type),
            Some(TableObjectType::Table)
        );
        assert_eq!(
            matching_table(&tables, "auditlog", false).map(|table| table.object_type),
            Some(TableObjectType::View)
        );
        assert!(matching_table(&tables, "auditlog", true).is_none());
        assert!(matching_table(&tables, "missing", false).is_none());
    }

    #[test]
    fn cross_schema_foreign_keys_are_external_dependencies() {
        let target_tables =
            HashMap::from([(table_lookup_key("users", false), "users".to_string())]);
        let mut dependencies = Vec::new();
        let mut seen = HashSet::new();
        collect_table_dependencies(
            &mut dependencies,
            &mut seen,
            &target_tables,
            "orders",
            vec![ForeignKeyDefinition {
                name: "fk_orders_user".to_string(),
                columns: vec!["user_id".to_string()],
                ref_table: "users".to_string(),
                ref_schema: Some("audit".to_string()),
                ref_columns: vec!["id".to_string()],
                on_delete: String::new(),
                on_update: String::new(),
            }],
            DataCompareDependencyScope {
                source_database: "source_app",
                source_schema: Some("source_public"),
                target_database: "app",
                target_schema: Some("public"),
                case_sensitive_identifiers: false,
            },
        );

        assert_eq!(
            dependencies,
            vec![DataCompareTableDependency {
                table: "orders".to_string(),
                referenced_table: "audit.users".to_string(),
            }]
        );
    }

    #[test]
    fn foreign_keys_using_target_database_namespace_match_selected_tables() {
        let target_tables = HashMap::from([(
            table_lookup_key("QRTZ_TRIGGERS", false),
            "QRTZ_TRIGGERS".to_string(),
        )]);
        let mut dependencies = Vec::new();
        let mut seen = HashSet::new();

        collect_table_dependencies(
            &mut dependencies,
            &mut seen,
            &target_tables,
            "QRTZ_BLOB_TRIGGERS",
            vec![ForeignKeyDefinition {
                name: "FK_BLOB_TRIGGER".to_string(),
                columns: vec!["TRIGGER_NAME".to_string()],
                ref_table: "QRTZ_TRIGGERS".to_string(),
                ref_schema: Some("comi_app_test".to_string()),
                ref_columns: vec!["TRIGGER_NAME".to_string()],
                on_delete: String::new(),
                on_update: String::new(),
            }],
            DataCompareDependencyScope {
                source_database: "source_app",
                source_schema: Some("source_public"),
                target_database: "comi_app_test",
                target_schema: Some("public"),
                case_sensitive_identifiers: false,
            },
        );

        assert_eq!(
            dependencies,
            vec![DataCompareTableDependency {
                table: "QRTZ_BLOB_TRIGGERS".to_string(),
                referenced_table: "QRTZ_TRIGGERS".to_string(),
            }]
        );
    }

    #[test]
    fn foreign_keys_using_source_database_namespace_match_selected_target_tables() {
        let target_tables = HashMap::from([(
            table_lookup_key("QRTZ_TRIGGERS", false),
            "QRTZ_TRIGGERS".to_string(),
        )]);
        let mut dependencies = Vec::new();
        let mut seen = HashSet::new();

        collect_table_dependencies(
            &mut dependencies,
            &mut seen,
            &target_tables,
            "QRTZ_BLOB_TRIGGERS",
            vec![ForeignKeyDefinition {
                name: "FK_BLOB_TRIGGER".to_string(),
                columns: vec!["TRIGGER_NAME".to_string()],
                ref_table: "QRTZ_TRIGGERS".to_string(),
                ref_schema: Some("comi_app_test".to_string()),
                ref_columns: vec!["TRIGGER_NAME".to_string()],
                on_delete: String::new(),
                on_update: String::new(),
            }],
            DataCompareDependencyScope {
                source_database: "comi_app_test",
                source_schema: None,
                target_database: "sync_test",
                target_schema: None,
                case_sensitive_identifiers: false,
            },
        );

        assert_eq!(
            dependencies,
            vec![DataCompareTableDependency {
                table: "QRTZ_BLOB_TRIGGERS".to_string(),
                referenced_table: "QRTZ_TRIGGERS".to_string(),
            }]
        );
    }

    #[test]
    fn successful_target_table_keys_only_contains_successful_results() {
        let results = vec![
            DataCompareResult {
                target_table: "Users".to_string(),
                ..Default::default()
            },
            DataCompareResult {
                target_table: "`Audit.Log`".to_string(),
                ..Default::default()
            },
        ];

        assert_eq!(
            successful_target_table_keys(&results, false),
            HashSet::from(["users".to_string(), "audit.log".to_string()])
        );
        assert_eq!(
            successful_target_table_keys(&results[..1], true),
            HashSet::from(["Users".to_string()])
        );
    }

    #[test]
    fn snapshot_support_matrix_is_conservative() {
        assert_eq!(
            data_compare_snapshot_strategy(&DatabaseType::PostgreSQL),
            DataCompareSnapshotStrategy::Transaction(&[
                "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"
            ])
        );
        assert_eq!(
            data_compare_snapshot_strategy(&DatabaseType::MySQL),
            DataCompareSnapshotStrategy::Transaction(&[
                "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
                "START TRANSACTION READ ONLY",
            ])
        );
        assert_eq!(
            data_compare_snapshot_strategy(&DatabaseType::SQLite),
            DataCompareSnapshotStrategy::Transaction(&["BEGIN"])
        );

        for database_type in [
            DatabaseType::MSSQL,
            DatabaseType::ClickHouse,
            DatabaseType::DuckDB,
            DatabaseType::Oracle,
            DatabaseType::external("example"),
        ] {
            assert!(matches!(
                data_compare_snapshot_strategy(&database_type),
                DataCompareSnapshotStrategy::BestEffort(_)
            ));
        }
    }

    #[test]
    fn missing_target_columns_are_mapped_to_the_target_database_and_keep_metadata() {
        let source_columns = vec![ColumnInfo {
            name: "amount".to_string(),
            data_type: "INT".to_string(),
            is_nullable: false,
            is_primary_key: true,
            default_value: Some("7".to_string()),
            comment: Some("important amount".to_string()),
            charset: Some("utf8mb4".to_string()),
            collation: Some("utf8mb4_bin".to_string()),
            is_auto_increment: false,
        }];

        let mapped = map_missing_target_columns(
            &source_columns,
            &DatabaseType::MySQL,
            &DatabaseType::PostgreSQL,
        )
        .unwrap();

        assert_eq!(mapped[0].data_type, "INTEGER");
        assert_eq!(mapped[0].name, source_columns[0].name);
        assert_eq!(mapped[0].is_nullable, source_columns[0].is_nullable);
        assert_eq!(mapped[0].is_primary_key, source_columns[0].is_primary_key);
        assert_eq!(mapped[0].default_value, source_columns[0].default_value);
        assert_eq!(mapped[0].comment, source_columns[0].comment);
        assert_eq!(mapped[0].charset, source_columns[0].charset);
        assert_eq!(mapped[0].collation, source_columns[0].collation);
    }

    #[test]
    fn missing_target_columns_reject_unsupported_cross_database_types() {
        let error = map_missing_target_columns(
            &[ColumnInfo {
                name: "tags".to_string(),
                data_type: "Array(Int32)".to_string(),
                is_nullable: true,
                is_primary_key: false,
                default_value: None,
                comment: None,
                charset: None,
                collation: None,
                is_auto_increment: false,
            }],
            &DatabaseType::ClickHouse,
            &DatabaseType::PostgreSQL,
        )
        .unwrap_err();

        assert!(error.to_string().contains("tags"));
        assert!(error.to_string().contains("Array(Int32)"));
        assert!(error.to_string().contains("无法安全映射"));
    }

    #[test]
    fn missing_target_columns_reject_lossy_cross_database_types() {
        let error = map_missing_target_columns(
            &[ColumnInfo {
                name: "occurred_at".to_string(),
                data_type: "TIMESTAMPTZ(9)".to_string(),
                is_nullable: true,
                is_primary_key: false,
                default_value: None,
                comment: None,
                charset: None,
                collation: None,
                is_auto_increment: false,
            }],
            &DatabaseType::PostgreSQL,
            &DatabaseType::MySQL,
        )
        .unwrap_err();

        assert!(error.to_string().contains("occurred_at"));
        assert!(error.to_string().contains("TIMESTAMPTZ(9)"));
        assert!(error.to_string().contains("无法安全映射"));
        assert!(error.to_string().contains("精度"));
    }

    fn table_response(columns: &[&str], rows: Vec<Vec<Option<&str>>>) -> TableDataResponse {
        TableDataResponse {
            total_count: rows.len(),
            page: 1,
            page_size: 10,
            duration: 0,
            query_result: QueryResult {
                sql: String::new(),
                columns: columns.iter().map(|column| (*column).to_string()).collect(),
                column_meta: columns
                    .iter()
                    .map(|column| QueryColumnMeta::new(*column, "TEXT"))
                    .collect(),
                rows: rows
                    .into_iter()
                    .map(|row| {
                        row.into_iter()
                            .map(|value| value.map(str::to_string))
                            .collect()
                    })
                    .collect(),
                binary_cells: Vec::new(),
                elapsed_ms: 0,
                ..Default::default()
            },
        }
    }

    #[test]
    fn build_data_compare_result_resyncs_stale_typed_batch_before_comparing() {
        let mut source = table_response(&["id", "value"], vec![vec![Some("1"), Some("new")]]);
        source.query_result.typed_batch = Some(std::sync::Arc::new(
            db_value::ResultBatch::try_new(
                0,
                ["id", "value"]
                    .into_iter()
                    .map(|label| db_value::ColumnDescriptor {
                        id: label.to_string(),
                        label: label.to_string(),
                        native_type: "TEXT".to_string(),
                        logical_type: "Text".to_string(),
                        nullable: db_value::Nullability::Unknown,
                        charset: None,
                        collation: None,
                        precision: None,
                        scale: None,
                    })
                    .collect(),
                vec![db_value::ResultRow {
                    id: 0,
                    cells: vec![
                        db_value::CellState::Decoded(db_value::DbValue::Integer("1".to_string())),
                        db_value::CellState::Decoded(db_value::DbValue::Text("old".to_string())),
                    ],
                }],
                true,
            )
            .unwrap(),
        ));
        let target = table_response(&["id", "value"], vec![vec![Some("1"), Some("new")]]);

        let result = build_data_compare_result(
            DataCompareTablePair {
                source_table: "t".to_string(),
                target_table: "t".to_string(),
            },
            vec!["id".to_string()],
            source,
            target,
            false,
        )
        .unwrap();

        assert!(result.modified.is_empty());
        assert!(result.added.is_empty());
        assert!(result.removed.is_empty());
    }
}
