use std::collections::HashMap;

use crate::import_export::formats::sql_export::render_transfer_insert_statements;
use crate::{BinaryCell, QueryColumnMeta, QueryResult};

use super::sql::{SqlContext, execute_sql};
use super::{TransferConnection, TransferError, TransferRequest, TransferStage, TransferTablePlan};

pub(super) struct AppendPageRequest<'a, 'b> {
    pub target: &'a TransferConnection<'b>,
    pub plan: &'a TransferTablePlan,
    pub request: &'a TransferRequest,
    pub page: &'a QueryResult,
}

pub(super) async fn append_page(append: &AppendPageRequest<'_, '_>) -> Result<u64, TransferError> {
    if append.page.rows.is_empty() {
        return Ok(0);
    }
    let projected = project_page(append.page, append.plan)?;
    let table = append.target.plugin.format_table_reference(
        &append.target.endpoint.database,
        append.target.endpoint.schema.as_deref(),
        &append.plan.target_table,
    );
    let script = render_transfer_insert_statements(
        append.target.plugin,
        &table,
        &projected,
        append.request.rows_per_insert,
    )
    .map_err(|error| write_error(append.plan, error.to_string()))?;
    execute_sql(
        &SqlContext {
            plugin: append.target.plugin,
            connection: append.target.connection,
            cancellation: Some(append.request.cancellation.clone()),
        },
        &script,
    )
    .await
    .map_err(|error| write_error(append.plan, error))?;
    Ok(append.page.rows.len() as u64)
}

fn project_page(
    page: &QueryResult,
    plan: &TransferTablePlan,
) -> Result<QueryResult, TransferError> {
    let indexes = source_indexes(page, plan)?;
    let projected = QueryResult {
        sql: page.sql.clone(),
        columns: plan
            .columns
            .iter()
            .map(|mapping| mapping.target.name.clone())
            .collect(),
        column_meta: plan
            .columns
            .iter()
            .map(|mapping| {
                QueryColumnMeta::new(&mapping.target.name, &mapping.target.data_type)
                    .with_nullable(mapping.target.is_nullable)
            })
            .collect(),
        rows: project_rows(page, plan, &indexes)?,
        binary_cells: project_binary_cells(page, &indexes),
        elapsed_ms: page.elapsed_ms,
        typed_batch: None,
    };
    Ok(projected)
}

fn source_indexes(
    page: &QueryResult,
    plan: &TransferTablePlan,
) -> Result<HashMap<usize, usize>, TransferError> {
    let mut indexes = HashMap::new();
    for (target_index, mapping) in plan.columns.iter().enumerate() {
        let source_index = page
            .columns
            .iter()
            .position(|column| column == &mapping.source.name)
            .or_else(|| {
                page.columns
                    .iter()
                    .position(|column| column.eq_ignore_ascii_case(&mapping.source.name))
            })
            .ok_or_else(|| {
                write_error(
                    plan,
                    format!("source result is missing column `{}`", mapping.source.name),
                )
            })?;
        indexes.insert(target_index, source_index);
    }
    let unique = indexes.values().collect::<std::collections::HashSet<_>>();
    if unique.len() != indexes.len() {
        return Err(write_error(
            plan,
            "multiple target columns map to the same source result column",
        ));
    }
    Ok(indexes)
}

fn project_rows(
    page: &QueryResult,
    plan: &TransferTablePlan,
    indexes: &HashMap<usize, usize>,
) -> Result<Vec<Vec<Option<String>>>, TransferError> {
    page.rows
        .iter()
        .map(|row| {
            (0..plan.columns.len())
                .map(|index| {
                    row.get(indexes[&index]).cloned().ok_or_else(|| {
                        write_error(plan, "source result row is narrower than its column list")
                    })
                })
                .collect::<Result<Vec<Option<String>>, _>>()
        })
        .collect()
}

fn project_binary_cells(page: &QueryResult, indexes: &HashMap<usize, usize>) -> Vec<BinaryCell> {
    page.binary_cells
        .iter()
        .filter_map(|cell| {
            let (target_index, _) = indexes
                .iter()
                .find(|(_, source)| **source == cell.column_index)?;
            Some(BinaryCell {
                row_index: cell.row_index,
                column_index: *target_index,
                bytes: cell.bytes.clone(),
            })
        })
        .collect()
}

fn write_error(plan: &TransferTablePlan, message: impl Into<String>) -> TransferError {
    TransferError::for_table(TransferStage::Write, &plan.target_table, message)
}

#[cfg(test)]
#[path = "value_tests.rs"]
mod tests;
