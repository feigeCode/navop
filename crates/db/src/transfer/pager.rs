use one_core::storage::DatabaseType;

use crate::compare::build_keyset_where_clause;
use crate::import_export::formats::{self, sql_export};
use crate::{QueryResult, query_result_normalization::normalize_query_result_binary_semantics};

use super::{TransferConnection, TransferError, TransferRequest, TransferStage, TransferTablePlan};

pub(super) struct TransferPage {
    pub result: QueryResult,
    pub next_keyset: Option<String>,
    pub eof: bool,
}

pub(super) struct TransferPageRequest<'a, 'b> {
    pub source: &'a TransferConnection<'b>,
    pub plan: &'a TransferTablePlan,
    pub request: &'a TransferRequest,
    pub keyset: Option<&'a str>,
}

pub(super) async fn read_transfer_page(
    page: &TransferPageRequest<'_, '_>,
) -> Result<TransferPage, TransferError> {
    let paginated = page
        .source
        .plugin
        .paginated_query_for_connection(
            page.source.connection,
            &page.source.endpoint.database,
            &select_sql(page),
            page.request.page_size,
            0,
            &order_clause(page.plan, page.source),
        )
        .await
        .map_err(|error| read_error(page.plan, error.to_string()))?;
    let mut result = sql_export::query_export_page(page.source.connection, &paginated)
        .await
        .map_err(|error| read_error(page.plan, error.to_string()))?;
    normalize_source_result(page.source, page.plan, &mut result)?;
    let eof = result.rows.len() < page.request.page_size;
    let next_keyset = if eof {
        None
    } else {
        Some(next_keyset(page, &result)?)
    };
    Ok(TransferPage {
        result,
        next_keyset,
        eof,
    })
}

fn select_sql(page: &TransferPageRequest<'_, '_>) -> String {
    let columns = page
        .plan
        .columns
        .iter()
        .map(|mapping| {
            let source = &mapping.source;
            page.source.plugin.export_select_expression(
                &page.source.plugin.quote_identifier(&source.name),
                source,
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let table = page.source.plugin.format_table_reference(
        &page.source.endpoint.database,
        page.source.endpoint.schema.as_deref(),
        &page.plan.source_table,
    );
    let mut sql = format!("SELECT {columns} FROM {table}");
    if let Some(keyset) = page.keyset {
        sql.push_str(" WHERE ");
        sql.push_str(keyset);
    }
    sql
}

fn order_clause(plan: &TransferTablePlan, source: &TransferConnection<'_>) -> String {
    if plan.key_columns.is_empty() {
        return String::new();
    }
    let columns = plan
        .key_columns
        .iter()
        .map(|column| source.plugin.quote_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" ORDER BY {columns}")
}

fn next_keyset(
    page: &TransferPageRequest<'_, '_>,
    result: &QueryResult,
) -> Result<String, TransferError> {
    let mut source_columns = page
        .plan
        .columns
        .iter()
        .map(|mapping| mapping.source.clone())
        .collect::<Vec<_>>();
    if page.source.plugin.name() == DatabaseType::SQLite
        && page.plan.key_columns.len() == 1
        && source_columns
            .iter()
            .any(|column| column.is_primary_key && column.data_type.eq_ignore_ascii_case("INTEGER"))
    {
        // Only a single-column INTEGER PRIMARY KEY is guaranteed to be a rowid
        // alias. Other SQLite primary keys may legally contain NULL.
        for column in &mut source_columns {
            if column.is_primary_key {
                column.is_nullable = false;
            }
        }
    }
    let keyset = build_keyset_where_clause(
        page.source.plugin,
        &page.plan.key_columns,
        &source_columns,
        result,
        false,
    )
    .map_err(|error| read_error(page.plan, error.to_string()))?;
    keyset.ok_or_else(|| {
        read_error(
            page.plan,
            "multi-page transfer requires non-nullable, orderable primary-key columns; no rows were written",
        )
    })
}

fn normalize_source_result(
    source: &TransferConnection<'_>,
    plan: &TransferTablePlan,
    result: &mut QueryResult,
) -> Result<(), TransferError> {
    if source.plugin.name() == DatabaseType::MySQL {
        let columns = plan
            .columns
            .iter()
            .map(|mapping| mapping.source.clone())
            .collect::<Vec<_>>();
        normalize_query_result_binary_semantics(result, &DatabaseType::MySQL, &columns)
            .map_err(|error| read_error(plan, error.to_string()))?;
        formats::sync_typed_batch_from_legacy(result)
            .map_err(|error| read_error(plan, error.to_string()))?;
    }
    Ok(())
}

fn read_error(plan: &TransferTablePlan, message: impl Into<String>) -> TransferError {
    TransferError::for_table(TransferStage::Read, &plan.source_table, message)
}
