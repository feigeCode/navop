use std::collections::{HashMap, HashSet};

use one_core::storage::DatabaseType;

use crate::compare::{SchemaTypeMappingContext, column_types_equivalent, map_column_type};
use crate::{ColumnDefinition, ColumnInfo, TableDesign};

use super::{TransferColumnPlan, TransferEndpoint};

pub(super) struct ColumnMappingContext<'a> {
    pub source_type: &'a DatabaseType,
    pub target_type: &'a DatabaseType,
    pub case_sensitive: bool,
}

pub(super) struct MappedColumns {
    pub columns: Vec<TransferColumnPlan>,
    pub warnings: Vec<String>,
}

impl ColumnMappingContext<'_> {
    pub fn existing_columns(
        &self,
        sources: &[ColumnInfo],
        targets: &[ColumnInfo],
    ) -> Result<Vec<TransferColumnPlan>, String> {
        let target_map = target_column_map(targets, self.case_sensitive)?;
        ensure_unique_sources(sources, self.case_sensitive)?;
        let mut used = Vec::new();
        let mut columns = Vec::with_capacity(sources.len());
        for source in sources {
            let key = identifier_key(&source.name, self.case_sensitive);
            let index = *target_map
                .get(&key)
                .ok_or_else(|| format!("target column `{}` is missing", source.name))?;
            let target = &targets[index];
            ensure_compatible_type(self, source, target)?;
            if used.contains(&index) {
                return Err(format!(
                    "multiple source columns map to target column `{}`",
                    target.name
                ));
            }
            used.push(index);
            columns.push(TransferColumnPlan {
                source: source.clone(),
                target: target.clone(),
            });
        }
        ensure_required_targets_mapped(targets, &used)?;
        Ok(columns)
    }

    pub fn missing_columns(&self, sources: &[ColumnInfo]) -> Result<MappedColumns, String> {
        ensure_unique_sources(sources, self.case_sensitive)?;
        let mut columns = Vec::with_capacity(sources.len());
        let mut warnings = Vec::new();
        for source in sources {
            let mapping = map_column_type(&source.data_type, self.source_type, self.target_type);
            if !mapping.compatibility.is_safe_for_automatic_sync() {
                return Err(format!(
                    "column `{}` type `{}` cannot be mapped safely: {}",
                    source.name,
                    source.data_type,
                    mapping.warning.as_deref().unwrap_or("unsupported type")
                ));
            }
            let mut target = source.clone();
            target.data_type = mapping.target_type;
            if target.default_value.is_some() {
                target.default_value = None;
                warnings.push(format!(
                    "column `{}`: source default expression was not copied",
                    source.name
                ));
            }
            if self.source_type != self.target_type {
                cross_dialect_adjustments(&mut target)?;
            }
            columns.push(TransferColumnPlan {
                source: source.clone(),
                target,
            });
        }
        Ok(MappedColumns { columns, warnings })
    }

    pub fn table_design(
        &self,
        endpoint: &TransferEndpoint,
        table: &str,
        columns: &[TransferColumnPlan],
    ) -> TableDesign {
        let same_type = self.source_type == self.target_type;
        let mut design = TableDesign::new(endpoint.database.clone(), table.to_string());
        design.columns = columns
            .iter()
            .map(|mapping| {
                let target = &mapping.target;
                let mut definition = ColumnDefinition::new(target.name.clone())
                    .data_type(target.data_type.clone())
                    .nullable(target.is_nullable)
                    .primary_key(target.is_primary_key)
                    .auto_increment(same_type && target.is_auto_increment);
                if same_type {
                    if !target.is_auto_increment {
                        definition.default_value = target.default_value.clone();
                    }
                    definition.charset = target.charset.clone();
                    definition.collation = target.collation.clone();
                }
                definition
            })
            .collect();
        design
    }
}

fn ensure_unique_sources(sources: &[ColumnInfo], case_sensitive: bool) -> Result<(), String> {
    let mut names = HashSet::new();
    for source in sources {
        if !names.insert(identifier_key(&source.name, case_sensitive)) {
            return Err(format!("source column `{}` is ambiguous", source.name));
        }
    }
    Ok(())
}

fn target_column_map(
    targets: &[ColumnInfo],
    case_sensitive: bool,
) -> Result<HashMap<String, usize>, String> {
    let mut map = HashMap::new();
    for (index, target) in targets.iter().enumerate() {
        let key = identifier_key(&target.name, case_sensitive);
        if map.insert(key.clone(), index).is_some() {
            return Err(format!("target column name `{key}` is ambiguous"));
        }
    }
    Ok(map)
}

fn ensure_compatible_type(
    context: &ColumnMappingContext<'_>,
    source: &ColumnInfo,
    target: &ColumnInfo,
) -> Result<(), String> {
    let mapping_context = SchemaTypeMappingContext::new(context.source_type, context.target_type);
    if column_types_equivalent(&source.data_type, &target.data_type, mapping_context) {
        return Ok(());
    }
    Err(format!(
        "column `{}` source type `{}` is not safely compatible with target type `{}`",
        source.name, source.data_type, target.data_type
    ))
}

fn ensure_required_targets_mapped(targets: &[ColumnInfo], used: &[usize]) -> Result<(), String> {
    for (index, target) in targets.iter().enumerate() {
        if used.contains(&index)
            || target.is_nullable
            || target.is_auto_increment
            || target.default_value.is_some()
        {
            continue;
        }
        return Err(format!(
            "required target column `{}` has no source value",
            target.name
        ));
    }
    Ok(())
}

fn cross_dialect_adjustments(target: &mut ColumnInfo) -> Result<(), String> {
    if target.is_auto_increment {
        return Err(format!(
            "column `{}`: automatic value generation cannot be mapped safely across dialects",
            target.name
        ));
    }
    target.charset = None;
    target.collation = None;
    Ok(())
}

fn identifier_key(value: &str, case_sensitive: bool) -> String {
    let value = value.trim();
    if case_sensitive {
        value.to_string()
    } else {
        value.to_lowercase()
    }
}

#[cfg(test)]
#[path = "columns_tests.rs"]
mod tests;
