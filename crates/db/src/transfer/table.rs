use super::event::emit_progress;
use super::pager::{TransferPage, TransferPageRequest, read_transfer_page};
use super::sql::{SqlContext, execute_sql};
use super::transaction::{
    begin_source_snapshot, begin_target_transaction, commit_target, rollback_source,
    rollback_target, sync_target_sequence,
};
use super::value::{AppendPageRequest, append_page};
use super::{
    TransferConnection, TransferError, TransferProgressEvent, TransferRequest, TransferStage,
    TransferTablePlan, TransferTableResult, TransferTableStatus,
};

pub(super) struct TableContext<'a, 'b> {
    pub source: &'a TransferConnection<'b>,
    pub target: &'a TransferConnection<'b>,
    pub request: &'a TransferRequest,
    pub plan: &'a TransferTablePlan,
}

pub(super) struct TableExecution {
    pub result: TransferTableResult,
    pub error: Option<TransferError>,
    pub cancelled: bool,
}

impl TableExecution {
    fn new(plan: &TransferTablePlan) -> Self {
        Self {
            result: TransferTableResult::from_plan(plan, TransferTableStatus::Failed),
            error: None,
            cancelled: false,
        }
    }

    fn fail(mut self, error: TransferError, cancelled: bool) -> Self {
        self.result.status = if cancelled {
            TransferTableStatus::Cancelled
        } else {
            TransferTableStatus::Failed
        };
        self.error = Some(error);
        self.cancelled = cancelled;
        self
    }

    fn succeed(&mut self, rows: u64) {
        self.result.status = TransferTableStatus::Succeeded;
        self.result.rows_transferred = rows;
    }
}

pub(super) async fn execute_table(context: &TableContext<'_, '_>) -> TableExecution {
    let mut execution = TableExecution::new(context.plan);
    if let Err(error) = begin_source_snapshot(
        context.source,
        context.plan,
        context.request.cancellation.clone(),
    )
    .await
    {
        if let Err(cleanup) = rollback_source(context.source).await {
            execution
                .result
                .warnings
                .push(format!("failed to clean up source snapshot: {cleanup}"));
        }
        return execution.fail(error, context.request.cancellation.is_cancelled());
    }
    execution = execute_with_source_snapshot(context, execution).await;
    if let Err(error) = rollback_source(context.source).await {
        execution
            .result
            .warnings
            .push(format!("failed to roll back source snapshot: {error}"));
    }
    execution
}

async fn execute_with_source_snapshot(
    context: &TableContext<'_, '_>,
    mut execution: TableExecution,
) -> TableExecution {
    let first_page = match read_page(context, None).await {
        Ok(page) => page,
        Err(error) => return execution.fail(error, context.request.cancellation.is_cancelled()),
    };
    if context.request.cancellation.is_cancelled() {
        return execution.fail(cancelled_error(context.plan), true);
    }
    if let Some(sql) = &context.plan.create_sql {
        if let Err(error) = create_table(context, sql).await {
            return execution.fail(error, context.request.cancellation.is_cancelled());
        }
        execution.result.created_table = true;
        emit_progress(
            context.request.progress.as_ref(),
            TransferProgressEvent::TableCreated {
                table: context.plan.target_table.clone(),
            },
        );
    }
    if first_page.result.rows.is_empty() {
        execution.succeed(0);
        return execution;
    }
    execute_target_pages(context, first_page, execution).await
}

async fn execute_target_pages(
    context: &TableContext<'_, '_>,
    first_page: TransferPage,
    mut execution: TableExecution,
) -> TableExecution {
    if let Err(error) = begin_target_transaction(
        context.target,
        context.plan,
        context.request.cancellation.clone(),
    )
    .await
    {
        return execution.fail(error, context.request.cancellation.is_cancelled());
    }
    let mut page = first_page;
    let mut rows = 0u64;
    loop {
        execution = match write_current_page(context, execution, &page, &mut rows).await {
            Ok(execution) => execution,
            Err(failed) => return failed,
        };
        if page.eof {
            break;
        }
        let keyset = page.next_keyset.clone();
        page = match read_page(context, keyset.as_deref()).await {
            Ok(page) => page,
            Err(error) => {
                rollback_after_failure(context.target, &mut execution, rows).await;
                return execution.fail(error, context.request.cancellation.is_cancelled());
            }
        };
    }
    finish_commit(context, execution, rows).await
}

async fn write_current_page(
    context: &TableContext<'_, '_>,
    mut execution: TableExecution,
    page: &TransferPage,
    rows: &mut u64,
) -> Result<TableExecution, TableExecution> {
    if context.request.cancellation.is_cancelled() {
        rollback_after_failure(context.target, &mut execution, *rows).await;
        return Err(execution.fail(cancelled_error(context.plan), true));
    }
    match append_page(&AppendPageRequest {
        target: context.target,
        plan: context.plan,
        request: context.request,
        page: &page.result,
    })
    .await
    {
        Ok(written) => {
            *rows += written;
            emit_rows(context, *rows);
            Ok(execution)
        }
        Err(error) => {
            let cancelled = context.request.cancellation.is_cancelled();
            rollback_after_failure(context.target, &mut execution, *rows).await;
            Err(execution.fail(error, cancelled))
        }
    }
}

async fn read_page(
    context: &TableContext<'_, '_>,
    keyset: Option<&str>,
) -> Result<TransferPage, TransferError> {
    read_transfer_page(&TransferPageRequest {
        source: context.source,
        plan: context.plan,
        request: context.request,
        keyset,
    })
    .await
}

async fn rollback_after_failure(
    target: &TransferConnection<'_>,
    execution: &mut TableExecution,
    attempted_rows: u64,
) {
    match rollback_target(target).await {
        Ok(()) => execution.result.rows_transferred = 0,
        Err(error) => {
            execution.result.rows_transferred = attempted_rows;
            execution.result.warnings.push(format!(
                "target rollback failed; committed state is unknown: {error}"
            ));
        }
    }
}

async fn finish_commit(
    context: &TableContext<'_, '_>,
    mut execution: TableExecution,
    rows: u64,
) -> TableExecution {
    execution = match ensure_commit_not_cancelled(context, execution, rows).await {
        Ok(execution) => execution,
        Err(cancelled) => return cancelled,
    };
    emit_progress(
        context.request.progress.as_ref(),
        TransferProgressEvent::Committing {
            table: context.plan.target_table.clone(),
        },
    );
    execution = match ensure_commit_not_cancelled(context, execution, rows).await {
        Ok(execution) => execution,
        Err(cancelled) => return cancelled,
    };
    if let Err(error) = commit_target(context.target, context.plan).await {
        execution.result.rows_transferred = rows;
        execution
            .result
            .warnings
            .push("commit returned an error; target transaction outcome must be verified".into());
        return execution.fail(error, false);
    }
    execution.succeed(rows);
    sync_sequence_after_commit(context, &mut execution).await;
    execution
}

async fn sync_sequence_after_commit(
    context: &TableContext<'_, '_>,
    execution: &mut TableExecution,
) {
    if let Err(error) = sync_target_sequence(
        context.target,
        context.plan,
        context.request.cancellation.clone(),
    )
    .await
    {
        execution.result.warnings.push(format!(
            "table data was committed, but target sequence synchronization failed: {error}"
        ));
    }
}

async fn ensure_commit_not_cancelled(
    context: &TableContext<'_, '_>,
    mut execution: TableExecution,
    rows: u64,
) -> Result<TableExecution, TableExecution> {
    if context.request.cancellation.is_cancelled() {
        rollback_after_failure(context.target, &mut execution, rows).await;
        return Err(execution.fail(cancelled_error(context.plan), true));
    }
    Ok(execution)
}

async fn create_table(context: &TableContext<'_, '_>, sql: &str) -> Result<(), TransferError> {
    execute_sql(
        &SqlContext {
            plugin: context.target.plugin,
            connection: context.target.connection,
            cancellation: Some(context.request.cancellation.clone()),
        },
        sql,
    )
    .await
    .map_err(|error| {
        TransferError::for_table(
            TransferStage::CreateTable,
            &context.plan.target_table,
            error,
        )
    })
}

fn emit_rows(context: &TableContext<'_, '_>, rows: u64) {
    emit_progress(
        context.request.progress.as_ref(),
        TransferProgressEvent::RowsTransferred {
            table: context.plan.target_table.clone(),
            rows,
        },
    );
}

fn cancelled_error(plan: &TransferTablePlan) -> TransferError {
    TransferError::for_table(
        TransferStage::Write,
        &plan.target_table,
        crate::CANCELLED_MESSAGE,
    )
}
