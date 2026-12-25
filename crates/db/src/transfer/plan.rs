use super::metadata::{SourceMetadata, load_source_metadata};
use super::order::order_transfer_plans;
use super::target_plan::{TargetPlanRequest, plan_target};
use super::{
    TableTransferSpec, TransferConnection, TransferError, TransferPlan, TransferRequest,
    TransferStage, TransferTablePlan,
};

pub async fn build_transfer_plan(
    source: &TransferConnection<'_>,
    target: &TransferConnection<'_>,
    request: &TransferRequest,
) -> Result<TransferPlan, TransferError> {
    let source_tables = list_tables(source).await?;
    let target_tables = list_tables(target).await?;
    let mut plans = Vec::with_capacity(request.tables.len());
    for spec in &request.tables {
        let plan = build_table_in_context(&BuildTableRequest {
            source,
            target,
            request,
            spec,
            source_tables: &source_tables,
            target_tables: &target_tables,
        })
        .await
        .map_err(|error| {
            TransferError::for_table(TransferStage::Preflight, &spec.source_table, error)
        })?;
        plans.push(plan);
    }
    let tables = order_transfer_plans(plans)?;
    let warnings = (tables.len() > 1)
        .then(|| "each table uses its own source snapshot and target transaction".to_string())
        .into_iter()
        .collect();
    Ok(TransferPlan { tables, warnings })
}

async fn list_tables(
    connection: &TransferConnection<'_>,
) -> Result<Vec<crate::TableInfo>, TransferError> {
    connection
        .plugin
        .list_tables(
            connection.connection,
            &connection.endpoint.database,
            connection.endpoint.schema.clone(),
        )
        .await
        .map_err(|error| TransferError::new(TransferStage::Preflight, error.to_string()))
}

struct BuildTableRequest<'a, 'b> {
    source: &'a TransferConnection<'b>,
    target: &'a TransferConnection<'b>,
    request: &'a TransferRequest,
    spec: &'a TableTransferSpec,
    source_tables: &'a [crate::TableInfo],
    target_tables: &'a [crate::TableInfo],
}

async fn build_table_in_context(
    context: &BuildTableRequest<'_, '_>,
) -> Result<TransferTablePlan, String> {
    let metadata =
        load_source_metadata(context.source, context.source_tables, context.spec).await?;
    let target = plan_target(&TargetPlanRequest {
        source: context.source,
        target: context.target,
        target_tables: context.target_tables,
        spec: context.spec,
        content: context.request.content,
        writable_columns: &metadata.writable_columns,
    })
    .await?;
    Ok(table_plan_from_metadata(metadata, target))
}

fn table_plan_from_metadata(
    metadata: SourceMetadata,
    target: super::target_plan::TargetPlan,
) -> TransferTablePlan {
    let key_columns = metadata
        .writable_columns
        .iter()
        .filter(|column| column.is_primary_key)
        .map(|column| column.name.clone())
        .collect();
    let dependencies = metadata
        .foreign_keys
        .iter()
        .map(|key| key.ref_table.clone())
        .collect();
    let mut warnings = target.warnings;
    if metadata.omitted_columns {
        warnings.push("generated or non-writable source columns are omitted".into());
    }
    if metadata
        .indexes
        .iter()
        .any(|index| !index.is_primary && index.name != "PRIMARY")
    {
        warnings.push("secondary indexes are not copied in the first transfer version".into());
    }
    if !metadata.foreign_keys.is_empty() {
        warnings.push("foreign-key definitions are used for ordering but are not copied".into());
    }
    TransferTablePlan {
        source_table: metadata.table.name,
        target_table: target.target_table,
        action: target.action,
        create_sql: target.create_sql,
        columns: target.columns,
        key_columns,
        dependencies,
        warnings,
    }
}
