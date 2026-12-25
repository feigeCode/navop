use std::collections::HashSet;

use one_core::storage::{DatabaseType, DbConnectionConfig};

use super::{TransferError, TransferRequest, TransferStage};

pub fn validate_transfer_configs(
    request: &TransferRequest,
    source: &DbConnectionConfig,
    target: &DbConnectionConfig,
) -> Result<(), TransferError> {
    validate_transfer_request(request, &source.database_type, &target.database_type)?;
    if source.database_type == DatabaseType::SQLite
        && target.database_type == DatabaseType::SQLite
        && sqlite_path(source) == sqlite_path(target)
    {
        return Err(validation_error(
            "source and target SQLite files must differ; locking across a read snapshot and writer is unsafe",
        ));
    }
    Ok(())
}

pub fn validate_transfer_request(
    request: &TransferRequest,
    source_type: &DatabaseType,
    target_type: &DatabaseType,
) -> Result<(), TransferError> {
    validate_supported_types(source_type, target_type)?;
    validate_endpoints(request)?;
    if request.page_size == 0 || request.rows_per_insert == 0 {
        return Err(validation_error(
            "page size and insert batch size must be positive",
        ));
    }
    validate_tables(request)?;
    Ok(())
}

fn validate_supported_types(
    source_type: &DatabaseType,
    target_type: &DatabaseType,
) -> Result<(), TransferError> {
    for database_type in [source_type, target_type] {
        if !matches!(
            database_type,
            DatabaseType::PostgreSQL | DatabaseType::MySQL | DatabaseType::SQLite
        ) {
            return Err(validation_error(format!(
                "database type {} is not supported by direct transfer",
                database_type.as_str()
            )));
        }
    }
    Ok(())
}

fn validate_endpoints(request: &TransferRequest) -> Result<(), TransferError> {
    for endpoint in [&request.source, &request.target] {
        if endpoint.connection_id.trim().is_empty() || endpoint.database.trim().is_empty() {
            return Err(validation_error(
                "source and target require a connection and database",
            ));
        }
    }
    Ok(())
}

fn validate_tables(request: &TransferRequest) -> Result<(), TransferError> {
    if request.tables.is_empty() {
        return Err(validation_error("select at least one source table"));
    }
    let mut sources = HashSet::new();
    let mut targets = HashSet::new();
    for table in &request.tables {
        let source = identifier_key(&table.source_table);
        let target = identifier_key(&table.target_table);
        if source.is_empty() || target.is_empty() {
            return Err(validation_error(
                "source and target table names are required",
            ));
        }
        if !sources.insert(source.clone()) {
            return Err(validation_error(format!(
                "source table `{}` is selected more than once",
                table.source_table
            )));
        }
        if !targets.insert(target.clone()) {
            return Err(validation_error(format!(
                "multiple source tables map to target `{target}`"
            )));
        }
        if same_endpoint(request) && source == target {
            return Err(validation_error(format!(
                "source and target table are identical: `{source}`"
            )));
        }
    }
    Ok(())
}

fn same_endpoint(request: &TransferRequest) -> bool {
    request.source.connection_id == request.target.connection_id
        && request.source.database == request.target.database
        && request.source.schema == request.target.schema
}

fn identifier_key(value: &str) -> String {
    value.trim().to_lowercase()
}

fn sqlite_path(config: &DbConnectionConfig) -> String {
    let path = if config.host.trim().is_empty() {
        config.database.as_deref().unwrap_or_default()
    } else {
        &config.host
    };
    std::fs::canonicalize(path)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

fn validation_error(message: impl Into<String>) -> TransferError {
    TransferError::new(TransferStage::Validation, message)
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
