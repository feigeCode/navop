use crate::{ColumnInfo, ForeignKeyDefinition, IndexInfo, TableInfo};

use super::table_lookup::{ensure_plain_table, find_table};
use super::{TableTransferSpec, TransferConnection};

pub(super) struct SourceMetadata {
    pub table: TableInfo,
    pub writable_columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKeyDefinition>,
    pub omitted_columns: bool,
}

pub(super) async fn load_source_metadata(
    source: &TransferConnection<'_>,
    tables: &[TableInfo],
    spec: &TableTransferSpec,
) -> Result<SourceMetadata, String> {
    let table = find_table(tables, &spec.source_table)?;
    ensure_plain_table(&table)?;
    let (all_columns, writable_columns) = load_columns(source, &table.name).await?;
    let indexes = load_indexes(source, &table.name).await?;
    let foreign_keys = load_foreign_keys(source, &table.name).await?;
    if writable_columns.is_empty() {
        return Err("source table has no transferable columns".into());
    }
    Ok(SourceMetadata {
        table,
        omitted_columns: writable_columns.len() != all_columns.len(),
        writable_columns,
        indexes,
        foreign_keys,
    })
}

async fn load_columns(
    source: &TransferConnection<'_>,
    table: &str,
) -> Result<(Vec<ColumnInfo>, Vec<ColumnInfo>), String> {
    let all_columns = source
        .plugin
        .list_columns(
            source.connection,
            &source.endpoint.database,
            source.endpoint.schema.clone(),
            table,
        )
        .await
        .map_err(|error| error.to_string())?;
    let writable = source
        .plugin
        .export_data_columns(
            source.connection,
            &source.endpoint.database,
            source.endpoint.schema.as_deref(),
            table,
            all_columns.clone(),
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok((all_columns, writable))
}

async fn load_indexes(
    source: &TransferConnection<'_>,
    table: &str,
) -> Result<Vec<IndexInfo>, String> {
    source
        .plugin
        .list_indexes(
            source.connection,
            &source.endpoint.database,
            source.endpoint.schema.clone(),
            table,
        )
        .await
        .map_err(|error| error.to_string())
}

async fn load_foreign_keys(
    source: &TransferConnection<'_>,
    table: &str,
) -> Result<Vec<ForeignKeyDefinition>, String> {
    source
        .plugin
        .list_foreign_keys(
            source.connection,
            &source.endpoint.database,
            source.endpoint.schema.clone(),
            table,
        )
        .await
        .map_err(|error| error.to_string())
}
