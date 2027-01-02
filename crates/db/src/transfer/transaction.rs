use one_core::storage::DatabaseType;
use tokio_util::sync::CancellationToken;

use super::sql::{SqlContext, execute_sql};
use super::{TransferConnection, TransferError, TransferStage, TransferTablePlan};

pub(super) async fn begin_source_snapshot(
    source: &TransferConnection<'_>,
    plan: &TransferTablePlan,
    cancellation: CancellationToken,
) -> Result<(), TransferError> {
    for statement in snapshot_statements(&source.plugin.name()) {
        execute_sql(&sql_context(source, Some(cancellation.clone())), statement)
            .await
            .map_err(|error| {
                TransferError::for_table(TransferStage::Read, &plan.source_table, error)
            })?;
    }
    Ok(())
}

pub(super) async fn begin_target_transaction(
    target: &TransferConnection<'_>,
    plan: &TransferTablePlan,
    cancellation: CancellationToken,
) -> Result<(), TransferError> {
    execute_sql(&sql_context(target, Some(cancellation)), "BEGIN")
        .await
        .map_err(|error| TransferError::for_table(TransferStage::Write, &plan.target_table, error))
}

pub(super) async fn commit_target(
    target: &TransferConnection<'_>,
    plan: &TransferTablePlan,
) -> Result<(), TransferError> {
    execute_sql(&sql_context(target, None), "COMMIT")
        .await
        .map_err(|error| TransferError::for_table(TransferStage::Commit, &plan.target_table, error))
}

pub(super) async fn sync_target_sequence(
    target: &TransferConnection<'_>,
    plan: &TransferTablePlan,
    cancellation: CancellationToken,
) -> Result<(), TransferError> {
    let statements = target
        .plugin
        .transfer_table_sequence_sync_sql(crate::TransferSequenceRequest {
            connection: target.connection,
            database: &target.endpoint.database,
            schema: target.endpoint.schema.as_deref(),
            table: &plan.target_table,
        })
        .await
        .map_err(|error| {
            TransferError::for_table(TransferStage::Write, &plan.target_table, error.to_string())
        })?;
    for statement in statements {
        execute_sql(&sql_context(target, Some(cancellation.clone())), &statement)
            .await
            .map_err(|error| {
                TransferError::for_table(TransferStage::Write, &plan.target_table, error)
            })?;
    }
    Ok(())
}

pub(super) async fn rollback_target(target: &TransferConnection<'_>) -> Result<(), String> {
    execute_sql(&sql_context(target, None), "ROLLBACK").await
}

pub(super) async fn rollback_source(source: &TransferConnection<'_>) -> Result<(), String> {
    execute_sql(&sql_context(source, None), "ROLLBACK").await
}

fn snapshot_statements(database_type: &DatabaseType) -> &'static [&'static str] {
    match database_type {
        DatabaseType::PostgreSQL => {
            &["BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"]
        }
        DatabaseType::MySQL => &[
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            "START TRANSACTION READ ONLY",
        ],
        DatabaseType::SQLite => &["BEGIN"],
        _ => &[],
    }
}

fn sql_context<'a>(
    connection: &TransferConnection<'a>,
    cancellation: Option<CancellationToken>,
) -> SqlContext<'a> {
    SqlContext {
        plugin: connection.plugin,
        connection: connection.connection,
        cancellation,
    }
}
