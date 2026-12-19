use std::collections::{HashMap, HashSet};

use crate::compare::{
    DataCompareLimits, DataCompareParams, DataCompareTablePair, SchemaCompareParams,
};
use db::compare::TypeMappingOverrides;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub(super) struct DataCompareSelection {
    pub connection_id: String,
    pub database: String,
    pub schema: String,
    pub tables: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct DataCompareSettings {
    pub key_columns: String,
    pub case_sensitive_identifiers: bool,
    pub limits: DataCompareLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DataCompareTableMapping {
    pub source_table: String,
    pub target_table: String,
    pub matched: bool,
}

#[derive(Debug, Clone)]
pub(super) struct SchemaCompareSelection {
    pub connection_id: String,
    pub database: String,
    pub schema: String,
    pub tables: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct SchemaCompareSettings {
    pub case_sensitive_identifiers: bool,
    pub compare_views: bool,
    pub compare_routines: bool,
    pub compare_triggers: bool,
    pub compare_indexes: bool,
    pub compare_foreign_keys: bool,
    pub ignore_comments: bool,
    pub ignore_auto_increment: bool,
    pub ignore_charset_collation: bool,
    pub ignore_table_options: bool,
    pub compare_column_order: bool,
    pub type_mapping_overrides: TypeMappingOverrides,
}

impl Default for SchemaCompareSettings {
    fn default() -> Self {
        Self {
            case_sensitive_identifiers: false,
            compare_views: false,
            compare_routines: false,
            compare_triggers: false,
            compare_indexes: true,
            compare_foreign_keys: true,
            ignore_comments: false,
            ignore_auto_increment: false,
            ignore_charset_collation: false,
            ignore_table_options: false,
            compare_column_order: false,
            type_mapping_overrides: TypeMappingOverrides::default(),
        }
    }
}

pub(super) fn data_compare_params(
    source: DataCompareSelection,
    target: DataCompareSelection,
    settings: DataCompareSettings,
) -> Result<DataCompareParams, &'static str> {
    if source.connection_id.trim().is_empty() || source.database.trim().is_empty() {
        return Err("Source connection and database are required");
    }
    if target.connection_id.trim().is_empty() || target.database.trim().is_empty() {
        return Err("Target connection and database are required");
    }
    let table_pairs = data_compare_table_pairs(
        &source.tables,
        &target.tables,
        settings.case_sensitive_identifiers,
    )?;

    Ok(DataCompareParams {
        source_connection_id: source.connection_id,
        source_database: source.database,
        source_schema: empty_to_none(source.schema),
        target_connection_id: target.connection_id,
        target_database: target.database,
        target_schema: empty_to_none(target.schema),
        table_pairs,
        key_columns: split_columns(settings.key_columns),
        case_sensitive_identifiers: settings.case_sensitive_identifiers,
        limits: settings.limits,
        cancellation: CancellationToken::new(),
    })
}

pub(super) fn parse_optional_positive_limit(value: &str) -> Result<Option<usize>, &'static str> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let limit = value
        .parse::<usize>()
        .map_err(|_| "Compare limits must be positive whole numbers")?;
    if limit == 0 {
        return Err("Compare limits must be greater than zero");
    }
    Ok(Some(limit))
}

fn data_compare_table_pairs(
    source_tables: &[String],
    target_tables: &[String],
    case_sensitive_identifiers: bool,
) -> Result<Vec<DataCompareTablePair>, &'static str> {
    let source_tables = normalized_table_list(source_tables, case_sensitive_identifiers)?;
    let target_tables = normalized_table_list(target_tables, case_sensitive_identifiers)?;
    if source_tables.is_empty() {
        return Err("Select at least one source table");
    }
    if target_tables.is_empty() {
        return Ok(source_tables
            .into_iter()
            .map(|source| DataCompareTablePair {
                target_table: source.clone(),
                source_table: source,
            })
            .collect());
    }
    if source_tables.len() == 1 && target_tables.len() == 1 {
        return Ok(vec![DataCompareTablePair {
            source_table: source_tables[0].clone(),
            target_table: target_tables[0].clone(),
        }]);
    }

    let target_by_normalized =
        table_map_by_identifier_key(&target_tables, case_sensitive_identifiers)?;
    Ok(source_tables
        .iter()
        .map(|source| {
            let target_table = target_by_normalized
                .get(&identifier_key(source, case_sensitive_identifiers))
                .cloned()
                .unwrap_or_else(|| source.clone());
            DataCompareTablePair {
                source_table: source.clone(),
                target_table,
            }
        })
        .collect())
}

pub(super) fn data_compare_target_tables_for_selection(
    source_tables: &[String],
    available_target_tables: &[String],
    selected_target_table: &str,
) -> Vec<String> {
    if source_tables.len() == 1 {
        let selected_target_table = selected_target_table.trim();
        return available_target_tables
            .iter()
            .any(|table| table == selected_target_table)
            .then(|| vec![selected_target_table.to_string()])
            .unwrap_or_default();
    }
    available_target_tables.to_vec()
}

pub(super) fn data_compare_same_name_mappings(
    source_tables: &[String],
    available_target_tables: &[String],
    case_sensitive_identifiers: bool,
) -> Vec<DataCompareTableMapping> {
    let target_by_normalized = available_target_tables
        .iter()
        .map(|target| {
            (
                identifier_key(target, case_sensitive_identifiers),
                target.clone(),
            )
        })
        .collect::<HashMap<_, _>>();

    source_tables
        .iter()
        .map(|source| {
            let target =
                target_by_normalized.get(&identifier_key(source, case_sensitive_identifiers));
            DataCompareTableMapping {
                source_table: source.clone(),
                target_table: target.cloned().unwrap_or_else(|| source.clone()),
                matched: target.is_some(),
            }
        })
        .collect()
}

fn normalized_table_list(
    tables: &[String],
    case_sensitive_identifiers: bool,
) -> Result<Vec<String>, &'static str> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for table in tables
        .iter()
        .map(|table| table.trim())
        .filter(|table| !table.is_empty())
    {
        if !seen.insert(identifier_key(table, case_sensitive_identifiers)) {
            return Err("Duplicate selected table names are not supported");
        }
        normalized.push(table.to_string());
    }
    Ok(normalized)
}

fn table_map_by_identifier_key(
    tables: &[String],
    case_sensitive_identifiers: bool,
) -> Result<HashMap<String, String>, &'static str> {
    let mut map = HashMap::new();
    for table in tables {
        if map
            .insert(
                identifier_key(table, case_sensitive_identifiers),
                table.clone(),
            )
            .is_some()
        {
            return Err("Duplicate selected table names are not supported");
        }
    }
    Ok(map)
}

pub(super) fn schema_compare_params(
    source: SchemaCompareSelection,
    target: SchemaCompareSelection,
    settings: SchemaCompareSettings,
) -> Result<SchemaCompareParams, &'static str> {
    if source.connection_id.trim().is_empty() || source.database.trim().is_empty() {
        return Err("Source connection and database are required");
    }
    if target.connection_id.trim().is_empty() || target.database.trim().is_empty() {
        return Err("Target connection and database are required");
    }
    let source_tables = normalized_table_list(&source.tables, settings.case_sensitive_identifiers)?;
    let target_tables = source_tables.clone();

    Ok(SchemaCompareParams {
        source_connection_id: source.connection_id,
        source_database: source.database,
        source_schema: empty_to_none(source.schema),
        source_tables,
        target_connection_id: target.connection_id,
        target_database: target.database,
        target_schema: empty_to_none(target.schema),
        target_tables,
        case_sensitive_identifiers: settings.case_sensitive_identifiers,
        compare_views: settings.compare_views,
        compare_routines: settings.compare_routines,
        compare_triggers: settings.compare_triggers,
        compare_indexes: settings.compare_indexes,
        compare_foreign_keys: settings.compare_foreign_keys,
        ignore_comments: settings.ignore_comments,
        ignore_auto_increment: settings.ignore_auto_increment,
        ignore_charset_collation: settings.ignore_charset_collation,
        ignore_table_options: settings.ignore_table_options,
        compare_column_order: settings.compare_column_order,
        type_mapping_overrides: settings.type_mapping_overrides,
        cancellation: CancellationToken::new(),
    })
}

pub(super) fn split_columns(value: String) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|column| !column.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn empty_to_none(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn identifier_key(value: &str, case_sensitive_identifiers: bool) -> String {
    if case_sensitive_identifiers {
        value.trim().to_string()
    } else {
        value.trim().to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::parse_optional_positive_limit;

    #[test]
    fn optional_positive_limit_accepts_empty_and_positive_values() {
        assert_eq!(Ok(None), parse_optional_positive_limit(""));
        assert_eq!(Ok(None), parse_optional_positive_limit("  "));
        assert_eq!(Ok(Some(42)), parse_optional_positive_limit(" 42 "));
    }

    #[test]
    fn optional_positive_limit_rejects_zero_invalid_and_overflow_values() {
        assert!(parse_optional_positive_limit("0").is_err());
        assert!(parse_optional_positive_limit("-1").is_err());
        assert!(parse_optional_positive_limit("abc").is_err());
        assert!(parse_optional_positive_limit(&format!("{}0", usize::MAX)).is_err());
    }
}
