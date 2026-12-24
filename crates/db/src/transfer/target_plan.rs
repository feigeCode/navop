use one_core::storage::DatabaseType;

use super::columns::{ColumnMappingContext, MappedColumns};
use super::table_lookup::{ensure_plain_table, find_optional_table};
use super::{
    TableTransferSpec, TransferColumnPlan, TransferConnection, TransferContent, TransferTableAction,
};

pub(super) struct TargetPlan {
    pub target_table: String,
    pub columns: Vec<TransferColumnPlan>,
    pub action: TransferTableAction,
    pub create_sql: Option<String>,
    pub warnings: Vec<String>,
}

pub(super) struct TargetPlanRequest<'a, 'b> {
    pub source: &'a TransferConnection<'b>,
    pub target: &'a TransferConnection<'b>,
    pub target_tables: &'a [crate::TableInfo],
    pub spec: &'a TableTransferSpec,
    pub content: TransferContent,
    pub writable_columns: &'a [crate::ColumnInfo],
}

pub(super) async fn plan_target(request: &TargetPlanRequest<'_, '_>) -> Result<TargetPlan, String> {
    let target_table = find_optional_table(request.target_tables, &request.spec.target_table);
    if let Some(table) = &target_table {
        ensure_plain_table(table)?;
    }
    let mapping = ColumnMappingContext {
        source_type: &request.source.plugin.name(),
        target_type: &request.target.plugin.name(),
        case_sensitive: false,
    };
    match target_table {
        Some(table) => plan_existing_target(request, &mapping, &table).await,
        None if request.content == TransferContent::DataOnly => Err(format!(
            "target table `{}` does not exist",
            request.spec.target_table
        )),
        None => plan_missing_target(request, &mapping).await,
    }
}

async fn plan_existing_target(
    request: &TargetPlanRequest<'_, '_>,
    mapping: &ColumnMappingContext<'_>,
    table: &crate::TableInfo,
) -> Result<TargetPlan, String> {
    let target_columns = request
        .target
        .plugin
        .list_columns(
            request.target.connection,
            &request.target.endpoint.database,
            request.target.endpoint.schema.clone(),
            &table.name,
        )
        .await
        .map_err(|error| error.to_string())?;
    let target_columns = request
        .target
        .plugin
        .export_data_columns(
            request.target.connection,
            &request.target.endpoint.database,
            request.target.endpoint.schema.as_deref(),
            &table.name,
            target_columns,
        )
        .await
        .map_err(|error| error.to_string())?;
    let columns = mapping.existing_columns(request.writable_columns, &target_columns)?;
    Ok(TargetPlan {
        target_table: table.name.clone(),
        columns,
        action: TransferTableAction::Append,
        create_sql: None,
        warnings: Vec::new(),
    })
}

async fn plan_missing_target(
    request: &TargetPlanRequest<'_, '_>,
    mapping: &ColumnMappingContext<'_>,
) -> Result<TargetPlan, String> {
    let MappedColumns { columns, warnings } = mapping.missing_columns(request.writable_columns)?;
    let design = mapping.table_design(
        request.target.endpoint,
        &request.spec.target_table,
        &columns,
    );
    let create_sql = request
        .target
        .plugin
        .build_create_table_sql_with_schema_async(
            request.target.connection,
            target_schema(request.target),
            &design,
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(TargetPlan {
        target_table: request.spec.target_table.clone(),
        columns,
        action: TransferTableAction::CreateAndAppend,
        create_sql: Some(create_sql),
        warnings,
    })
}

fn target_schema<'a>(target: &TransferConnection<'a>) -> Option<&'a str> {
    match target.plugin.name() {
        DatabaseType::PostgreSQL => Some(target.endpoint.schema.as_deref().unwrap_or("public")),
        _ => target.endpoint.schema.as_deref(),
    }
}
