use std::time::Instant;

use super::event::emit_progress;
use super::table::{TableContext, execute_table};
use super::{
    TransferConnection, TransferError, TransferPlan, TransferProgressEvent, TransferRequest,
    TransferResult, TransferRunStatus, TransferStage, TransferTableStatus, build_transfer_plan,
    validate_transfer_configs,
};

pub async fn preview_transfer(
    source: TransferConnection<'_>,
    target: TransferConnection<'_>,
    request: &TransferRequest,
) -> Result<TransferPlan, TransferError> {
    validate_transfer_configs(
        request,
        source.connection.config(),
        target.connection.config(),
    )?;
    if request.cancellation.is_cancelled() {
        return Err(TransferError::new(
            TransferStage::Validation,
            crate::CANCELLED_MESSAGE,
        ));
    }
    build_transfer_plan(&source, &target, request).await
}

pub async fn execute_transfer(
    source: TransferConnection<'_>,
    target: TransferConnection<'_>,
    request: &TransferRequest,
) -> TransferResult {
    let started_at = Instant::now();
    let mut result = TransferResult {
        status: TransferRunStatus::Succeeded,
        tables: Vec::new(),
        error: None,
        warnings: Vec::new(),
        elapsed_ms: 0,
    };
    if request.cancellation.is_cancelled() {
        result.status = TransferRunStatus::Cancelled;
        return finish_transfer(result, request, started_at);
    }
    if let Err(error) = validate_transfer_configs(
        request,
        source.connection.config(),
        target.connection.config(),
    ) {
        result.status = TransferRunStatus::Failed;
        result.error = Some(error);
        return finish_transfer(result, request, started_at);
    }
    let plan = match build_transfer_plan(&source, &target, request).await {
        Ok(plan) => plan,
        Err(error) => {
            result.status = if request.cancellation.is_cancelled() {
                TransferRunStatus::Cancelled
            } else {
                TransferRunStatus::Failed
            };
            result.error = Some(error);
            return finish_transfer(result, request, started_at);
        }
    };
    result.warnings = plan.warnings.clone();
    let result = run_plan(PlanRun {
        source,
        target,
        request,
        plan,
        result,
    })
    .await;
    finish_transfer(result, request, started_at)
}

struct PlanRun<'a, 'b> {
    source: TransferConnection<'b>,
    target: TransferConnection<'b>,
    request: &'a TransferRequest,
    plan: TransferPlan,
    result: TransferResult,
}

async fn run_plan(run: PlanRun<'_, '_>) -> TransferResult {
    let PlanRun {
        source,
        target,
        request,
        plan,
        mut result,
    } = run;
    for (index, table_plan) in plan.tables.iter().enumerate() {
        if request.cancellation.is_cancelled() {
            result.status = TransferRunStatus::Cancelled;
            break;
        }
        let keep_running = run_table_step(
            &TableContext {
                source: &source,
                target: &target,
                request,
                plan: table_plan,
            },
            TablePosition {
                index,
                total: plan.tables.len(),
            },
            &mut result,
        )
        .await;
        if !keep_running {
            break;
        }
    }
    result
}

struct TablePosition {
    index: usize,
    total: usize,
}

async fn run_table_step(
    context: &TableContext<'_, '_>,
    position: TablePosition,
    result: &mut TransferResult,
) -> bool {
    emit_progress(
        context.request.progress.as_ref(),
        TransferProgressEvent::TableStarted {
            table: context.plan.target_table.clone(),
            table_index: position.index + 1,
            total_tables: position.total,
        },
    );
    let execution = execute_table(context).await;
    if execution.result.status == TransferTableStatus::Succeeded {
        emit_progress(
            context.request.progress.as_ref(),
            TransferProgressEvent::TableFinished {
                table: context.plan.target_table.clone(),
                rows: execution.result.rows_transferred,
            },
        );
    }
    result.warnings.extend(
        execution
            .result
            .warnings
            .iter()
            .map(|warning| format!("{}: {warning}", execution.result.target_table)),
    );
    result.tables.push(execution.result);
    if let Some(error) = execution.error {
        result.status = if execution.cancelled {
            TransferRunStatus::Cancelled
        } else {
            TransferRunStatus::Failed
        };
        result.error = Some(error);
        return false;
    }
    true
}

fn finish_transfer(
    mut result: TransferResult,
    request: &TransferRequest,
    started_at: Instant,
) -> TransferResult {
    result.elapsed_ms = started_at.elapsed().as_millis();
    let total_rows = result
        .tables
        .iter()
        .map(|table| table.rows_transferred)
        .sum();
    emit_progress(
        request.progress.as_ref(),
        TransferProgressEvent::Finished {
            status: result.status,
            total_rows,
        },
    );
    result
}
