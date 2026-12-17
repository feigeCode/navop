use crate::types::ObjectViewColumn as Column;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use one_core::storage::{DatabaseType, DbConnectionConfig};
use rust_i18n::t;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::connection::{DbConnection, DbError};
use crate::duckdb::DuckDbConnection;
use crate::executor::SqlResult;
use crate::import_export::{
    ExportConfig, ExportProgressSender, ExportResult, ImportAtomicity, ImportConfig,
    ImportProgressSender, ImportResult,
};
use crate::manifest_helpers::{DatabaseActionDescriptorExt, action, action_with_scope, field, tab};
use crate::plugin::{
    ConnectionLifecycle, DatabaseOperationRequest, DatabasePlugin, SqlCompletionInfo,
};
use crate::plugin_manifest::{
    DatabaseActionId, DatabaseActionManifest, DatabaseActionPlacement, DatabaseActionToolbarScope,
    DatabaseCapabilities, DatabaseFormFieldType, DatabaseFormKind, DatabaseFormManifest,
    DatabaseUiCapabilities, DatabaseUiManifest,
};
use crate::sqlite::SqlitePlugin;
use crate::types::*;

pub const DUCKDB_DATA_TYPES: &[(&str, &str)] = &[
    ("BIGINT", "Signed 64-bit integer"),
    ("INTEGER", "Signed 32-bit integer"),
    ("SMALLINT", "Signed 16-bit integer"),
    ("TINYINT", "Signed 8-bit integer"),
    ("UBIGINT", "Unsigned 64-bit integer"),
    ("UINTEGER", "Unsigned 32-bit integer"),
    ("USMALLINT", "Unsigned 16-bit integer"),
    ("UTINYINT", "Unsigned 8-bit integer"),
    ("HUGEINT", "Signed 128-bit integer"),
    ("DECIMAL", "Fixed-point decimal"),
    ("DOUBLE", "Double precision floating point"),
    ("REAL", "Single precision floating point"),
    ("BOOLEAN", "Boolean value"),
    ("VARCHAR", "Variable-length string"),
    ("TEXT", "Text string"),
    ("BLOB", "Binary large object"),
    ("DATE", "Calendar date"),
    ("TIME", "Time of day"),
    ("TIMESTAMP", "Timestamp without timezone"),
    ("TIMESTAMPTZ", "Timestamp with timezone"),
    ("JSON", "JSON document"),
    ("UUID", "Universally unique identifier"),
];

pub struct DuckDbPlugin {
    sqlite: SqlitePlugin,
}

static DUCKDB_UI_MANIFEST: LazyLock<DatabaseUiManifest> = LazyLock::new(build_duckdb_ui_manifest);

impl DuckDbPlugin {
    pub fn new() -> Self {
        Self {
            sqlite: SqlitePlugin::new(),
        }
    }

    fn escape_sql_literal(value: &str) -> String {
        value.replace('\'', "''")
    }

    fn normalize_catalog_sql(sql: &str) -> Option<String> {
        let sql = sql.trim().trim_end_matches(';').trim_end();
        (!sql.is_empty()).then(|| sql.to_string())
    }

    fn query_filter(
        database: &str,
        schema: Option<&str>,
        object_column: &str,
        object_name: &str,
    ) -> String {
        let mut filters = vec![format!(
            "{} = '{}'",
            object_column,
            Self::escape_sql_literal(object_name)
        )];

        if !database.is_empty() && database != "main" {
            filters.push(format!(
                "database_name = '{}'",
                Self::escape_sql_literal(database)
            ));
        }

        if let Some(schema_name) =
            schema.filter(|schema_name| Self::should_filter_schema(schema_name))
        {
            filters.push(format!(
                "schema_name = '{}'",
                Self::escape_sql_literal(schema_name)
            ));
        }

        filters.join(" AND ")
    }

    fn view_definition_sql(database: &str, schema: Option<&str>, view: &str) -> String {
        let filter = Self::query_filter(database, schema, "view_name", view);
        format!(
            "SELECT sql FROM duckdb_views() \
             WHERE internal = FALSE AND temporary = FALSE AND {filter} LIMIT 1"
        )
    }

    fn normalize_column_definition(&self, column: &ColumnDefinition) -> ColumnDefinition {
        let mut normalized = column.clone();
        normalized.is_auto_increment = false;
        normalized
    }

    fn normalize_design(&self, design: &TableDesign) -> TableDesign {
        let mut normalized = design.clone();
        normalized.columns = design
            .columns
            .iter()
            .map(|column| self.normalize_column_definition(column))
            .collect();
        normalized
    }

    fn build_type_string(&self, column: &ColumnDefinition) -> String {
        if let Some(length) = column.length {
            if let Some(scale) = column.scale {
                format!("{}({},{})", column.data_type, length, scale)
            } else {
                format!("{}({})", column.data_type, length)
            }
        } else if let Some(precision) = column.precision {
            if let Some(scale) = column.scale {
                format!("{}({},{})", column.data_type, precision, scale)
            } else {
                format!("{}({})", column.data_type, precision)
            }
        } else {
            column.data_type.clone()
        }
    }

    fn primary_key_columns(design: &TableDesign) -> Vec<&str> {
        design
            .columns
            .iter()
            .filter(|column| column.is_primary_key)
            .map(|column| column.name.as_str())
            .collect()
    }

    fn primary_key_changed(original: &TableDesign, new: &TableDesign) -> bool {
        Self::primary_key_columns(original) != Self::primary_key_columns(new)
    }

    fn foreign_key_action(action: &str) -> String {
        action
            .trim()
            .split_whitespace()
            .map(str::to_ascii_uppercase)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn foreign_key_changed(left: &ForeignKeyDefinition, right: &ForeignKeyDefinition) -> bool {
        left.columns != right.columns
            || left.ref_table != right.ref_table
            || left.ref_schema != right.ref_schema
            || left.ref_columns != right.ref_columns
            || Self::foreign_key_action(&left.on_delete)
                != Self::foreign_key_action(&right.on_delete)
            || Self::foreign_key_action(&left.on_update)
                != Self::foreign_key_action(&right.on_update)
    }

    fn foreign_keys_changed(original: &TableDesign, new: &TableDesign) -> bool {
        let original_foreign_keys: HashMap<&str, &ForeignKeyDefinition> = original
            .foreign_keys
            .iter()
            .map(|foreign_key| (foreign_key.name.as_str(), foreign_key))
            .collect();
        let new_foreign_keys: HashMap<&str, &ForeignKeyDefinition> = new
            .foreign_keys
            .iter()
            .map(|foreign_key| (foreign_key.name.as_str(), foreign_key))
            .collect();

        if original_foreign_keys.len() != new_foreign_keys.len() {
            return true;
        }

        original_foreign_keys.iter().any(|(name, original_key)| {
            new_foreign_keys
                .get(name)
                .map(|new_key| Self::foreign_key_changed(original_key, new_key))
                .unwrap_or(true)
        })
    }

    fn column_changed_for_alter(original: &ColumnDefinition, new: &ColumnDefinition) -> bool {
        original.data_type.to_uppercase() != new.data_type.to_uppercase()
            || original.length != new.length
            || original.precision != new.precision
            || original.scale != new.scale
            || original.is_nullable != new.is_nullable
            || original.default_value != new.default_value
    }

    fn index_changed(original: &IndexDefinition, new: &IndexDefinition) -> bool {
        original.columns != new.columns
            || original.is_unique != new.is_unique
            || original.index_type != new.index_type
    }

    fn build_index_sql(&self, table_name: &str, index: &IndexDefinition) -> String {
        let columns: Vec<String> = index
            .columns
            .iter()
            .map(|column| self.quote_identifier(column))
            .collect();
        let unique = if index.is_unique { "UNIQUE " } else { "" };

        format!(
            "CREATE {}INDEX {} ON {} ({});",
            unique,
            self.quote_identifier(&index.name),
            self.quote_identifier(table_name),
            columns.join(", ")
        )
    }

    fn build_recreate_table_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let mut statements = Vec::new();
        let temp_table_name = format!("{}_duckdb_tmp", new.table_name);

        let mut temp_design = self.normalize_design(new);
        temp_design.table_name = temp_table_name.clone();
        temp_design.indexes = vec![];

        statements.push(self.sqlite.build_create_table_sql(&temp_design));

        let original_column_names: HashSet<&str> = original
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        let common_columns: Vec<String> = new
            .columns
            .iter()
            .filter(|column| original_column_names.contains(column.name.as_str()))
            .map(|column| self.quote_identifier(&column.name))
            .collect();

        if !common_columns.is_empty() {
            let column_list = common_columns.join(", ");
            statements.push(format!(
                "INSERT INTO {} ({}) SELECT {} FROM {};",
                self.quote_identifier(&temp_table_name),
                column_list,
                column_list,
                self.quote_identifier(&original.table_name)
            ));
        }

        statements.push(format!(
            "DROP TABLE {};",
            self.quote_identifier(&original.table_name)
        ));
        statements.push(format!(
            "ALTER TABLE {} RENAME TO {};",
            self.quote_identifier(&temp_table_name),
            self.quote_identifier(&new.table_name)
        ));

        for index in &new.indexes {
            if index.is_primary {
                continue;
            }
            statements.push(self.build_index_sql(&new.table_name, index));
        }

        statements.join("\n")
    }

    fn build_native_alter_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let table_name = self.quote_identifier(&new.table_name);
        let original_columns: HashMap<&str, &ColumnDefinition> = original
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column))
            .collect();
        let new_columns: HashMap<&str, &ColumnDefinition> = new
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column))
            .collect();

        let dropped_columns: Vec<&str> = original_columns
            .keys()
            .filter(|name| !new_columns.contains_key(*name))
            .copied()
            .collect();

        let added_columns: Vec<&ColumnDefinition> = new
            .columns
            .iter()
            .filter(|column| !original_columns.contains_key(column.name.as_str()))
            .collect();

        let modified_columns: Vec<(&ColumnDefinition, &ColumnDefinition)> = new
            .columns
            .iter()
            .filter_map(|new_column| {
                original_columns
                    .get(new_column.name.as_str())
                    .map(|original_column| (*original_column, new_column))
            })
            .filter(|(original_column, new_column)| {
                Self::column_changed_for_alter(original_column, new_column)
            })
            .collect();

        let affected_columns: HashSet<&str> = dropped_columns
            .iter()
            .copied()
            .chain(
                modified_columns
                    .iter()
                    .map(|(original_column, _)| original_column.name.as_str()),
            )
            .collect();

        let original_indexes: HashMap<&str, &IndexDefinition> = original
            .indexes
            .iter()
            .map(|index| (index.name.as_str(), index))
            .collect();
        let new_indexes: HashMap<&str, &IndexDefinition> = new
            .indexes
            .iter()
            .map(|index| (index.name.as_str(), index))
            .collect();

        let indexes_to_drop: Vec<&IndexDefinition> = original
            .indexes
            .iter()
            .filter(|index| {
                affected_columns.iter().any(|column| {
                    index
                        .columns
                        .iter()
                        .any(|index_column| index_column == column)
                }) || !new_indexes.contains_key(index.name.as_str())
                    || new_indexes
                        .get(index.name.as_str())
                        .is_some_and(|new_index| Self::index_changed(index, new_index))
            })
            .collect();

        let indexes_to_create: Vec<&IndexDefinition> = new
            .indexes
            .iter()
            .filter(|index| {
                affected_columns.iter().any(|column| {
                    index
                        .columns
                        .iter()
                        .any(|index_column| index_column == column)
                }) || !original_indexes.contains_key(index.name.as_str())
                    || original_indexes
                        .get(index.name.as_str())
                        .is_some_and(|original_index| Self::index_changed(original_index, index))
            })
            .collect();

        let mut statements = Vec::new();

        for index in indexes_to_drop {
            statements.push(format!(
                "DROP INDEX IF EXISTS {};",
                self.quote_identifier(&index.name)
            ));
        }

        for column_name in dropped_columns {
            statements.push(format!(
                "ALTER TABLE {} DROP COLUMN {};",
                table_name,
                self.quote_identifier(column_name)
            ));
        }

        for (original_column, new_column) in modified_columns {
            let quoted_column = self.quote_identifier(&new_column.name);
            if original_column.data_type.to_uppercase() != new_column.data_type.to_uppercase()
                || original_column.length != new_column.length
                || original_column.precision != new_column.precision
                || original_column.scale != new_column.scale
            {
                statements.push(format!(
                    "ALTER TABLE {} ALTER COLUMN {} SET DATA TYPE {};",
                    table_name,
                    quoted_column,
                    self.build_type_string(new_column)
                ));
            }

            if original_column.is_nullable != new_column.is_nullable {
                let nullable_sql = if new_column.is_nullable {
                    "DROP NOT NULL".to_string()
                } else {
                    "SET NOT NULL".to_string()
                };
                statements.push(format!(
                    "ALTER TABLE {} ALTER COLUMN {} {};",
                    table_name, quoted_column, nullable_sql
                ));
            }

            if original_column.default_value != new_column.default_value {
                match &new_column.default_value {
                    Some(default_value) if !default_value.is_empty() => statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT {};",
                        table_name, quoted_column, default_value
                    )),
                    _ => statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT;",
                        table_name, quoted_column
                    )),
                }
            }
        }

        for column in added_columns {
            statements.push(format!(
                "ALTER TABLE {} ADD COLUMN {};",
                table_name,
                self.build_column_def(column)
            ));
        }

        for index in indexes_to_create {
            if index.is_primary {
                continue;
            }
            statements.push(self.build_index_sql(&new.table_name, index));
        }

        if statements.is_empty() {
            "-- No changes detected".to_string()
        } else {
            statements.join("\n")
        }
    }

    async fn query_rows(
        &self,
        connection: &dyn DbConnection,
        sql: &str,
        context: &str,
    ) -> Result<Vec<Vec<Option<String>>>> {
        match connection
            .query(sql)
            .await
            .map_err(|error| anyhow!("{}: {}", context, error))?
        {
            SqlResult::Query(query_result) => {
                let mut rows = Vec::with_capacity(query_result.rows.len());
                for row_index in 0..query_result.rows.len() {
                    let mut row = Vec::with_capacity(query_result.columns.len());
                    for column_index in 0..query_result.columns.len() {
                        row.push(crate::metadata_read::metadata_text(
                            &query_result,
                            row_index,
                            column_index,
                            "utf8mb4",
                        )?);
                    }
                    rows.push(row);
                }
                Ok(rows)
            }
            _ => Err(anyhow!("Unexpected result type")),
        }
    }

    fn parse_bool(value: Option<&str>) -> bool {
        matches!(
            value.map(|text| text.to_ascii_lowercase()),
            Some(value) if matches!(value.as_str(), "true" | "t" | "1" | "yes" | "y")
        )
    }

    fn should_filter_schema(schema_name: &str) -> bool {
        !schema_name.is_empty() && schema_name != "main"
    }
}

fn build_duckdb_ui_manifest() -> DatabaseUiManifest {
    let default_db_path = one_core::storage::manager::get_config_dir()
        .map(|path| {
            path.join("onetcli_default.duckdb")
                .to_string_lossy()
                .to_string()
        })
        .unwrap_or_else(|_| "onetcli_default.duckdb".to_string());

    DatabaseUiManifest {
        capabilities: DatabaseUiCapabilities {
            supports_multi_row_values: true,
            ..DatabaseUiCapabilities::default()
        },
        forms: vec![
            duckdb_connection_form(&default_db_path),
            duckdb_database_form(false),
            duckdb_database_form(true),
        ],
        actions: duckdb_action_manifest(),
        ..DatabaseUiManifest::default()
    }
}

fn duckdb_connection_form(default_db_path: &str) -> DatabaseFormManifest {
    DatabaseFormManifest {
        kind: DatabaseFormKind::Connection,
        title_i18n_key: "Common.new".into(),
        submit_i18n_key: "Common.save".into(),
        tabs: vec![
            tab(
                "general",
                "ConnectionForm.general",
                vec![
                    field(
                        "name",
                        "ConnectionForm.connection_name",
                        DatabaseFormFieldType::Text,
                    )
                    .with_placeholder("My DuckDB Database")
                    .with_default("Local DuckDB"),
                    field(
                        "host",
                        "ConnectionForm.database_file_path",
                        DatabaseFormFieldType::FilePath,
                    )
                    .with_placeholder("/path/to/database.duckdb")
                    .with_default(default_db_path),
                ],
            ),
            tab(
                "notes",
                "ConnectionForm.notes",
                vec![
                    field(
                        "remark",
                        "ConnectionForm.remark",
                        DatabaseFormFieldType::TextArea,
                    )
                    .optional()
                    .with_rows(14)
                    .with_placeholder("ConnectionForm.enter_remark")
                    .with_default(""),
                ],
            ),
        ],
    }
}

fn duckdb_database_form(is_edit_mode: bool) -> DatabaseFormManifest {
    DatabaseFormManifest {
        kind: if is_edit_mode {
            DatabaseFormKind::EditDatabase
        } else {
            DatabaseFormKind::CreateDatabase
        },
        title_i18n_key: if is_edit_mode {
            "Database.edit_database".into()
        } else {
            "Database.new_database".into()
        },
        submit_i18n_key: if is_edit_mode {
            "Common.save".into()
        } else {
            "Common.create".into()
        },
        tabs: vec![tab(
            "general",
            "ConnectionForm.general",
            vec![
                field(
                    "name",
                    "Database.database_name",
                    DatabaseFormFieldType::Text,
                )
                .with_placeholder("Database.enter_database_name")
                .disabled_when_editing(is_edit_mode),
                field(
                    "path",
                    "Database.file_path",
                    DatabaseFormFieldType::FilePath,
                )
                .optional()
                .with_placeholder("Database.file_path_placeholder"),
            ],
        )],
    }
}

fn duckdb_action_manifest() -> DatabaseActionManifest {
    DatabaseActionManifest {
        actions: vec![
            action(
                DatabaseActionId::RunSqlFile,
                "ImportExport.run_sql_file",
                vec![DbNodeType::Connection, DbNodeType::Database],
                DatabaseActionPlacement::ContextMenu,
            ),
            action_with_scope(
                DatabaseActionId::CloseConnection,
                "Connection.close_connection",
                vec![DbNodeType::Connection],
                DatabaseActionPlacement::Both,
                false,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action_with_scope(
                DatabaseActionId::DeleteConnection,
                "Connection.delete_connection",
                vec![DbNodeType::Connection],
                DatabaseActionPlacement::Both,
                false,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action(
                DatabaseActionId::DesignTable,
                "Table.new_table",
                vec![DbNodeType::Database, DbNodeType::TablesFolder],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::CurrentNode),
            action(
                DatabaseActionId::DesignTable,
                "Table.design_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::CurrentNode),
            action(
                DatabaseActionId::CreateNewQuery,
                "Query.new_query",
                vec![DbNodeType::Database, DbNodeType::QueriesFolder],
                DatabaseActionPlacement::ContextMenu,
            ),
            action_with_scope(
                DatabaseActionId::CreateNewQuery,
                "Query.new_query",
                vec![DbNodeType::QueriesFolder, DbNodeType::NamedQuery],
                DatabaseActionPlacement::Toolbar,
                true,
                Some(DatabaseActionToolbarScope::CurrentNode),
            ),
            action_with_scope(
                DatabaseActionId::OpenTableData,
                "Table.view_data",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action_with_scope(
                DatabaseActionId::OpenTableData,
                "Table.view_data",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::Toolbar,
                true,
                Some(DatabaseActionToolbarScope::CurrentNode),
            ),
            action(
                DatabaseActionId::RenameTable,
                "Table.rename_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::CopyTable,
                "Table.copy_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::TruncateTable,
                "Table.truncate_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action_with_scope(
                DatabaseActionId::DeleteTable,
                "Table.delete_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action_with_scope(
                DatabaseActionId::DeleteTable,
                "Table.delete_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::Toolbar,
                true,
                Some(DatabaseActionToolbarScope::CurrentNode),
            ),
            action(
                DatabaseActionId::DumpSqlStructure,
                "ImportExport.export_structure",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::DumpSqlData,
                "ImportExport.export_data",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::DumpSqlStructureAndData,
                "ImportExport.export_structure_and_data",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::ImportData,
                "ImportExport.import_data",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::ExportData,
                "ImportExport.export_table",
                vec![DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action_with_scope(
                DatabaseActionId::OpenViewData,
                "View.view_data",
                vec![DbNodeType::View],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action_with_scope(
                DatabaseActionId::OpenViewData,
                "View.view_data",
                vec![DbNodeType::View],
                DatabaseActionPlacement::Toolbar,
                true,
                Some(DatabaseActionToolbarScope::CurrentNode),
            ),
            action_with_scope(
                DatabaseActionId::DeleteView,
                "View.delete_view",
                vec![DbNodeType::View],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action_with_scope(
                DatabaseActionId::DeleteView,
                "View.delete_view",
                vec![DbNodeType::View],
                DatabaseActionPlacement::Toolbar,
                true,
                Some(DatabaseActionToolbarScope::CurrentNode),
            ),
            action(
                DatabaseActionId::OpenNamedQuery,
                "Query.open_query",
                vec![DbNodeType::NamedQuery],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::SelectedRow),
            action(
                DatabaseActionId::RenameQuery,
                "Query.rename_query",
                vec![DbNodeType::NamedQuery],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::SelectedRow),
            action(
                DatabaseActionId::DeleteQuery,
                "Query.delete_query",
                vec![DbNodeType::NamedQuery],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::SelectedRow),
            action(
                DatabaseActionId::RevealQueryInFileManager,
                "Query.reveal_in_file_manager",
                vec![DbNodeType::NamedQuery],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::SelectedRow),
        ],
    }
}

impl Default for DuckDbPlugin {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_index_columns_from_sql(sql: &str) -> Vec<String> {
    let Some(open_idx) = sql.rfind('(') else {
        return Vec::new();
    };
    let Some(close_idx) = sql.rfind(')') else {
        return Vec::new();
    };
    if close_idx <= open_idx {
        return Vec::new();
    }

    sql[open_idx + 1..close_idx]
        .split(',')
        .map(|part| part.trim().trim_matches('"').to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

#[async_trait]
impl DatabasePlugin for DuckDbPlugin {
    fn import_atomicity(&self) -> ImportAtomicity {
        ImportAtomicity::Atomic
    }

    fn name(&self) -> DatabaseType {
        DatabaseType::DuckDB
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        DatabaseUiCapabilities {
            supports_multi_row_values: true,
            ..DatabaseUiCapabilities::default()
        }
    }

    fn ui_manifest(&self) -> DatabaseUiManifest {
        DUCKDB_UI_MANIFEST.clone()
    }

    fn quote_identifier(&self, identifier: &str) -> String {
        format!("\"{}\"", identifier.replace('"', "\"\""))
    }

    fn connection_lifecycle(&self, config: &DbConnectionConfig) -> ConnectionLifecycle {
        ConnectionLifecycle::single_file("duckdb", config, &[])
    }

    fn get_completion_info(&self) -> SqlCompletionInfo {
        let mut info = self.sqlite.get_completion_info();
        info.keywords.extend([
            ("COPY", "Copy query results to a file"),
            ("INSTALL", "Install an extension"),
            ("LOAD", "Load an installed extension"),
        ]);
        info.data_types = DUCKDB_DATA_TYPES.to_vec();
        info
    }

    async fn create_connection(
        &self,
        config: DbConnectionConfig,
    ) -> Result<Box<dyn DbConnection + Send + Sync>, DbError> {
        let mut conn = DuckDbConnection::new(config);
        conn.connect().await?;
        Ok(Box::new(conn))
    }

    async fn list_databases(&self, _connection: &dyn DbConnection) -> Result<Vec<String>> {
        Ok(vec!["main".to_string()])
    }

    async fn list_databases_view(&self, connection: &dyn DbConnection) -> Result<ObjectView> {
        self.sqlite.list_databases_view(connection).await
    }

    async fn list_databases_detailed(
        &self,
        connection: &dyn DbConnection,
    ) -> Result<Vec<DatabaseInfo>> {
        self.sqlite.list_databases_detailed(connection).await
    }

    fn supports_rowid(&self) -> bool {
        true
    }

    fn rowid_column_name(&self) -> &'static str {
        "rowid"
    }

    fn sql_dialect(&self) -> Box<dyn sqlparser::dialect::Dialect> {
        Box::new(sqlparser::dialect::DuckDbDialect {})
    }

    async fn list_tables(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<TableInfo>> {
        let mut filters = vec![
            "internal = FALSE".to_string(),
            "temporary = FALSE".to_string(),
        ];

        if !database.is_empty() && database != "main" {
            filters.push(format!(
                "database_name = '{}'",
                Self::escape_sql_literal(database)
            ));
        }

        if let Some(schema_name) = schema
            .as_deref()
            .filter(|schema_name| Self::should_filter_schema(schema_name))
        {
            filters.push(format!(
                "schema_name = '{}'",
                Self::escape_sql_literal(schema_name)
            ));
        }

        let sql = format!(
            "SELECT table_name, schema_name FROM duckdb_tables() WHERE {} ORDER BY schema_name, table_name",
            filters.join(" AND ")
        );
        let rows = self
            .query_rows(connection, &sql, "Failed to list tables")
            .await?;

        Ok(rows
            .iter()
            .map(|row| TableInfo {
                name: row
                    .first()
                    .and_then(|value| value.clone())
                    .unwrap_or_default(),
                object_type: crate::TableObjectType::Table,
                schema: row.get(1).and_then(|value| value.clone()),
                comment: None,
                engine: None,

                create_time: None,
                charset: None,
                collation: None,
            })
            .collect())
    }

    async fn list_tables_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<ObjectView> {
        let tables = self.list_tables(connection, database, schema).await?;

        let columns = vec![
            Column::localized("schema", "ObjectView.columns.schema").width(160.0),
            Column::localized("name", "ObjectView.columns.name").width(220.0),
        ];

        let rows: Vec<Vec<String>> = tables
            .iter()
            .map(|table| vec![table.schema.clone().unwrap_or_default(), table.name.clone()])
            .collect();

        Ok(ObjectView {
            db_node_type: DbNodeType::Table,
            title: t!("ObjectView.counts.tables", count = tables.len()).to_string(),
            columns,
            rows,
        })
    }

    async fn list_columns(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
        table: &str,
    ) -> Result<Vec<ColumnInfo>> {
        let mut filters = vec![
            format!("c.table_name = '{}'", Self::escape_sql_literal(table)),
            "c.internal = FALSE".to_string(),
        ];

        if !database.is_empty() && database != "main" {
            filters.push(format!(
                "c.database_name = '{}'",
                Self::escape_sql_literal(database)
            ));
        }

        if let Some(schema_name) = schema
            .as_deref()
            .filter(|schema_name| Self::should_filter_schema(schema_name))
        {
            filters.push(format!(
                "c.schema_name = '{}'",
                Self::escape_sql_literal(schema_name)
            ));
        }

        let sql = format!(
            "SELECT \
                c.column_name, \
                c.data_type, \
                c.is_nullable, \
                (pk.column_name IS NOT NULL) AS is_primary_key, \
                c.column_default \
             FROM duckdb_columns() AS c \
             LEFT JOIN ( \
                SELECT DISTINCT \
                    kcu.table_schema, \
                    kcu.table_name, \
                    kcu.column_name \
                FROM information_schema.table_constraints AS tc \
                JOIN information_schema.key_column_usage AS kcu \
                  ON tc.constraint_schema = kcu.constraint_schema \
                 AND tc.constraint_name = kcu.constraint_name \
                 AND tc.table_schema = kcu.table_schema \
                 AND tc.table_name = kcu.table_name \
                WHERE tc.constraint_type = 'PRIMARY KEY' \
             ) AS pk \
               ON pk.table_schema = c.schema_name \
              AND pk.table_name = c.table_name \
              AND pk.column_name = c.column_name \
             WHERE {} \
             ORDER BY c.column_index",
            filters.join(" AND ")
        );
        let rows = self
            .query_rows(connection, &sql, "Failed to list columns")
            .await?;

        Ok(rows
            .iter()
            .map(|row| {
                let column_default = row.get(4).and_then(|value| value.clone());
                ColumnInfo {
                    name: row
                        .first()
                        .and_then(|value| value.clone())
                        .unwrap_or_default(),
                    data_type: row
                        .get(1)
                        .and_then(|value| value.clone())
                        .unwrap_or_default(),
                    is_nullable: Self::parse_bool(row.get(2).and_then(|value| value.as_deref())),
                    is_primary_key: Self::parse_bool(row.get(3).and_then(|value| value.as_deref())),
                    default_value: column_default.clone(),
                    comment: None,
                    charset: None,
                    collation: None,
                    // DuckDB 没有 SERIAL/IDENTITY：自增靠 `DEFAULT nextval('seq')` 表达。
                    is_auto_increment: is_identity_default(column_default.as_deref()),
                }
            })
            .collect())
    }

    async fn list_columns_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
        table: &str,
    ) -> Result<ObjectView> {
        let columns_data = self
            .list_columns(connection, database, schema, table)
            .await?;

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("type", "ObjectView.columns.type").width(160.0),
            Column::localized("nullable", "ObjectView.columns.nullable").width(90.0),
            Column::localized("primary", "ObjectView.columns.primary_key").width(90.0),
            Column::localized("default", "ObjectView.columns.default").width(200.0),
        ];

        let rows: Vec<Vec<String>> = columns_data
            .iter()
            .map(|column| {
                vec![
                    column.name.clone(),
                    column.data_type.clone(),
                    if column.is_nullable { "YES" } else { "NO" }.to_string(),
                    if column.is_primary_key { "YES" } else { "NO" }.to_string(),
                    column.default_value.clone().unwrap_or_default(),
                ]
            })
            .collect();

        Ok(ObjectView {
            db_node_type: DbNodeType::Column,
            title: t!("ObjectView.counts.columns", count = columns_data.len()).to_string(),
            columns,
            rows,
        })
    }

    async fn list_indexes(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        schema: Option<String>,
        table: &str,
    ) -> Result<Vec<IndexInfo>> {
        let sql = match schema {
            Some(schema_name) if Self::should_filter_schema(&schema_name) => format!(
                "SELECT index_name, is_unique, sql FROM duckdb_indexes() WHERE schema_name = '{}' AND table_name = '{}' ORDER BY index_name",
                Self::escape_sql_literal(&schema_name),
                Self::escape_sql_literal(table)
            ),
            None => format!(
                "SELECT index_name, is_unique, sql FROM duckdb_indexes() WHERE table_name = '{}' ORDER BY index_name",
                Self::escape_sql_literal(table)
            ),
            Some(_) => format!(
                "SELECT index_name, is_unique, sql FROM duckdb_indexes() WHERE table_name = '{}' ORDER BY index_name",
                Self::escape_sql_literal(table)
            ),
        };

        let rows = self
            .query_rows(connection, &sql, "Failed to list indexes")
            .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                let index_name = row.first().cloned().flatten().unwrap_or_default();
                let is_unique = row
                    .get(1)
                    .and_then(|value| value.as_deref())
                    .is_some_and(|value| Self::parse_bool(Some(value)));
                let columns = row
                    .get(2)
                    .and_then(|value| value.clone())
                    .map(|sql| parse_index_columns_from_sql(&sql))
                    .unwrap_or_default();

                IndexInfo {
                    name: index_name,
                    columns,
                    is_unique,
                    is_primary: false,
                    index_type: None,
                }
            })
            .collect())
    }

    async fn list_indexes_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Result<ObjectView> {
        let indexes = self
            .list_indexes(connection, database, schema.map(str::to_string), table)
            .await?;

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("columns", "ObjectView.columns.columns").width(250.0),
            Column::localized("unique", "ObjectView.columns.unique").width(80.0),
        ];

        let rows: Vec<Vec<String>> = indexes
            .iter()
            .map(|index| {
                vec![
                    index.name.clone(),
                    index.columns.join(", "),
                    if index.is_unique { "YES" } else { "NO" }.to_string(),
                ]
            })
            .collect();

        Ok(ObjectView {
            db_node_type: DbNodeType::Index,
            title: t!("ObjectView.counts.indexes", count = indexes.len()).to_string(),
            columns,
            rows,
        })
    }

    async fn list_views(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<ViewInfo>> {
        let mut filters = vec![
            "internal = FALSE".to_string(),
            "temporary = FALSE".to_string(),
        ];

        if !database.is_empty() && database != "main" {
            filters.push(format!(
                "database_name = '{}'",
                Self::escape_sql_literal(database)
            ));
        }

        if let Some(schema_name) = schema
            .as_deref()
            .filter(|schema_name| Self::should_filter_schema(schema_name))
        {
            filters.push(format!(
                "schema_name = '{}'",
                Self::escape_sql_literal(schema_name)
            ));
        }

        let sql = format!(
            "SELECT view_name, schema_name, sql FROM duckdb_views() WHERE {} ORDER BY schema_name, view_name",
            filters.join(" AND ")
        );
        let rows = self
            .query_rows(connection, &sql, "Failed to list views")
            .await?;

        Ok(rows
            .iter()
            .map(|row| ViewInfo {
                name: row
                    .first()
                    .and_then(|value| value.clone())
                    .unwrap_or_default(),
                schema: row.get(1).and_then(|value| value.clone()),
                definition: row.get(2).and_then(|value| value.clone()),
                comment: None,
            })
            .collect())
    }

    fn supports_view_definition(&self) -> bool {
        true
    }

    async fn view_definition(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        view: &str,
        _materialized: bool,
    ) -> Result<String> {
        let sql = Self::view_definition_sql(database, schema, view);
        let rows = self
            .query_rows(connection, &sql, "Failed to read view definition")
            .await?;
        rows.into_iter()
            .next()
            .and_then(|row| row.into_iter().next())
            .flatten()
            .and_then(|sql| Self::normalize_catalog_sql(&sql))
            .ok_or_else(|| anyhow::anyhow!("view definition is unavailable for {view}"))
    }

    async fn list_views_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let views = self.list_views(connection, database, None).await?;

        let columns = vec![
            Column::localized("schema", "ObjectView.columns.schema").width(160.0),
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("definition", "ObjectView.columns.definition").width(320.0),
        ];

        let rows: Vec<Vec<String>> = views
            .iter()
            .map(|view| {
                vec![
                    view.schema.clone().unwrap_or_default(),
                    view.name.clone(),
                    view.definition.clone().unwrap_or_default(),
                ]
            })
            .collect();

        Ok(ObjectView {
            db_node_type: DbNodeType::View,
            title: t!("ObjectView.counts.views", count = views.len()).to_string(),
            columns,
            rows,
        })
    }

    async fn list_functions(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<Vec<FunctionInfo>> {
        self.sqlite.list_functions(connection, database).await
    }

    async fn list_functions_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        self.sqlite.list_functions_view(connection, database).await
    }

    async fn list_procedures(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<Vec<FunctionInfo>> {
        self.sqlite.list_procedures(connection, database).await
    }

    async fn list_procedures_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        self.sqlite.list_procedures_view(connection, database).await
    }

    async fn list_triggers(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<Vec<TriggerInfo>> {
        self.sqlite.list_triggers(connection, database).await
    }

    async fn list_triggers_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        self.sqlite.list_triggers_view(connection, database).await
    }

    async fn list_sequences(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<SequenceInfo>> {
        self.sqlite
            .list_sequences(connection, database, schema)
            .await
    }

    async fn list_sequences_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        self.sqlite.list_sequences_view(connection, database).await
    }

    fn build_column_definition(&self, column: &ColumnInfo, include_name: bool) -> String {
        self.sqlite.build_column_definition(column, include_name)
    }

    fn build_create_database_sql(&self, _request: &DatabaseOperationRequest) -> String {
        "-- DuckDB: database is created when opening a file".to_string()
    }

    fn build_modify_database_sql(&self, _request: &DatabaseOperationRequest) -> String {
        "-- DuckDB: database modification not supported".to_string()
    }

    fn build_drop_database_sql(&self, _database_name: &str) -> String {
        "-- DuckDB: delete the database file to drop the database".to_string()
    }

    fn format_table_reference(&self, _database: &str, schema: Option<&str>, table: &str) -> String {
        match schema {
            Some(schema_name) => format!(
                "{}.{}",
                self.quote_identifier(schema_name),
                self.quote_identifier(table)
            ),
            None => self.quote_identifier(table),
        }
    }

    fn build_limit_clause(&self) -> String {
        self.sqlite.build_limit_clause()
    }

    fn build_where_and_limit_clause(
        &self,
        request: &TableSaveRequest,
        original_data: &[TableCellValue],
    ) -> (String, String) {
        self.sqlite
            .build_where_and_limit_clause(request, original_data)
    }

    async fn export_table_create_sql(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Result<String> {
        let table_sql_query = format!(
            "SELECT sql FROM duckdb_tables() WHERE {}",
            Self::query_filter(database, schema, "table_name", table)
        );
        let table_rows = self
            .query_rows(connection, &table_sql_query, "Failed to export table DDL")
            .await?;
        let mut statements = table_rows
            .into_iter()
            .filter_map(|row| row.first().cloned().flatten())
            .filter_map(|sql| Self::normalize_catalog_sql(&sql))
            .collect::<Vec<_>>();

        let index_sql_query = format!(
            "SELECT sql FROM duckdb_indexes() WHERE {} ORDER BY index_name",
            Self::query_filter(database, schema, "table_name", table)
        );
        let index_rows = self
            .query_rows(connection, &index_sql_query, "Failed to export index DDL")
            .await?;
        statements.extend(
            index_rows
                .into_iter()
                .filter_map(|row| row.first().cloned().flatten())
                .filter_map(|sql| Self::normalize_catalog_sql(&sql)),
        );

        Ok(statements.join(";\n"))
    }

    fn get_data_types(&self) -> &[(&'static str, &'static str)] {
        DUCKDB_DATA_TYPES
    }

    fn drop_table(&self, database: &str, schema: Option<&str>, table: &str) -> String {
        self.sqlite.drop_table(database, schema, table)
    }

    fn truncate_table(&self, database: &str, table: &str) -> String {
        self.sqlite.truncate_table(database, table)
    }

    fn rename_table(&self, database: &str, old_name: &str, new_name: &str) -> String {
        self.sqlite.rename_table(database, old_name, new_name)
    }

    fn build_backup_table_sql(
        &self,
        database: &str,
        schema: Option<&str>,
        original_table: &str,
        backup_table: &str,
    ) -> String {
        self.sqlite
            .build_backup_table_sql(database, schema, original_table, backup_table)
    }

    fn drop_view(&self, database: &str, view: &str) -> String {
        self.sqlite.drop_view(database, view)
    }

    fn build_column_def(&self, column: &ColumnDefinition) -> String {
        let normalized = self.normalize_column_definition(column);
        self.sqlite.build_column_def(&normalized)
    }

    fn build_create_table_sql(&self, design: &TableDesign) -> String {
        let normalized = self.normalize_design(design);
        self.sqlite.build_create_table_sql(&normalized)
    }

    fn build_alter_table_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        if Self::primary_key_changed(original, new) || Self::foreign_keys_changed(original, new) {
            self.build_recreate_table_sql(original, new)
        } else {
            self.build_native_alter_sql(original, new)
        }
    }

    async fn import_data_with_progress(
        &self,
        connection: &dyn DbConnection,
        config: &ImportConfig,
        data: &str,
        file_name: &str,
        progress_tx: Option<ImportProgressSender>,
    ) -> Result<ImportResult> {
        self.sqlite
            .import_data_with_progress(connection, config, data, file_name, progress_tx)
            .await
    }

    async fn export_data_with_progress(
        &self,
        connection: &dyn DbConnection,
        config: &ExportConfig,
        progress_tx: Option<ExportProgressSender>,
    ) -> Result<ExportResult> {
        self.sqlite
            .export_data_with_progress(connection, config, progress_tx)
            .await
    }
}

/// DuckDB 没有 SERIAL/IDENTITY 关键字，自增列写成 `DEFAULT nextval('seq')`，
/// 所以只能从列默认值里认出它。
fn is_identity_default(column_default: Option<&str>) -> bool {
    column_default.is_some_and(|default| default.to_lowercase().contains("nextval("))
}

#[cfg(test)]
mod tests {
    use super::{DuckDbPlugin, is_identity_default};
    use crate::connection::DbConnection;
    use crate::duckdb::DuckDbConnection;
    use crate::plugin::DatabasePlugin;
    use crate::plugin_manifest::{DatabaseActionId, DatabaseFormKind};
    use crate::types::{
        ColumnDefinition, ForeignKeyDefinition, IndexDefinition, TableDesign, TableOptions,
    };
    use one_core::storage::{DatabaseType, DbConnectionConfig};

    fn build_config(path: String) -> DbConnectionConfig {
        DbConnectionConfig {
            id: "duckdb-plugin-test".to_string(),
            name: "duckdb-plugin-test".to_string(),
            database_type: DatabaseType::DuckDB,
            host: path,
            port: 0,
            workspace_id: None,
            credential_reference: None,
            username: String::new(),
            password: String::new(),
            database: None,
            service_name: None,
            sid: None,
            proxy: None,
            extra_params: Default::default(),
        }
    }

    async fn create_connection() -> (tempfile::TempDir, DuckDbConnection) {
        let temp_dir = tempfile::tempdir().expect("temp dir should be created");
        let db_path = temp_dir.path().join("duckdb-plugin-test.duckdb");

        let mut connection =
            DuckDbConnection::new(build_config(db_path.to_string_lossy().to_string()));
        connection.connect().await.expect("duckdb should connect");
        (temp_dir, connection)
    }

    fn create_plugin() -> DuckDbPlugin {
        DuckDbPlugin::new()
    }

    #[test]
    fn identity_default_detection_is_case_insensitive() {
        assert!(is_identity_default(Some("nextval('counter_seq')")));
        assert!(is_identity_default(Some("NEXTVAL('counter_seq')")));
        assert!(!is_identity_default(Some("0")));
        assert!(!is_identity_default(None));
    }

    #[tokio::test]
    async fn list_columns_marks_nextval_default_as_auto_increment() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query("CREATE SEQUENCE counter_seq;")
            .await
            .expect("sequence creation should succeed");
        connection
            .query(
                "CREATE TABLE counted (\n\
                    id BIGINT DEFAULT nextval('counter_seq') NOT NULL,\n\
                    label TEXT\n\
                );",
            )
            .await
            .expect("table creation should succeed");

        let columns = create_plugin()
            .list_columns(&connection, "main", Some("main".to_string()), "counted")
            .await
            .expect("list_columns should succeed");

        let flags: Vec<(&str, bool)> = columns
            .iter()
            .map(|column| (column.name.as_str(), column.is_auto_increment))
            .collect();
        assert_eq!(
            flags,
            vec![("id", true), ("label", false)],
            "DuckDB 的自增只能从 DEFAULT nextval(…) 认出来"
        );
    }

    #[test]
    fn duckdb_plugin_keeps_only_builtin_plugin_state() {
        let DuckDbPlugin { sqlite: _ } = create_plugin();
    }

    #[test]
    fn test_capabilities() {
        let capabilities = create_plugin().capabilities();
        assert!(!capabilities.supports_functions);
        assert!(!capabilities.supports_procedures);
        assert!(!capabilities.supports_sequences);
    }

    #[test]
    fn test_ui_manifest_smoke() {
        let manifest = create_plugin().ui_manifest();
        let form_kinds: Vec<_> = manifest.forms.iter().map(|form| form.kind).collect();

        assert_eq!(manifest.schema_version, 1);
        assert_eq!(
            form_kinds,
            vec![
                DatabaseFormKind::Connection,
                DatabaseFormKind::CreateDatabase,
                DatabaseFormKind::EditDatabase,
            ]
        );
        assert!(
            manifest
                .actions
                .actions
                .iter()
                .any(|action| action.id == DatabaseActionId::OpenTableData)
        );
    }

    #[test]
    fn test_user_listing_is_not_supported() {
        let plugin = create_plugin();

        assert_eq!(None, plugin.build_list_users_sql(None));
    }

    #[test]
    fn test_query_filter_scopes_attached_database_objects() {
        assert_eq!(
            DuckDbPlugin::query_filter("analytics", Some("reporting"), "table_name", "orders"),
            "table_name = 'orders' AND database_name = 'analytics' AND schema_name = 'reporting'"
        );
    }

    #[tokio::test]
    async fn test_list_indexes_returns_secondary_indexes() {
        let (_temp_dir, mut connection) = create_connection().await;
        connection
            .query("CREATE TABLE test (id INTEGER, email TEXT);")
            .await
            .expect("table creation should succeed");
        connection
            .query("CREATE UNIQUE INDEX idx_test_email ON test (email);")
            .await
            .expect("index creation should succeed");

        let plugin = create_plugin();
        let indexes = plugin
            .list_indexes(&connection, "main", None, "test")
            .await
            .expect("list_indexes should succeed");

        assert_eq!(indexes.len(), 1);
        assert_eq!(indexes[0].name, "idx_test_email");
        assert!(indexes[0].is_unique);

        connection
            .disconnect()
            .await
            .expect("duckdb should disconnect");
    }

    #[tokio::test]
    async fn test_list_tables_columns_views_and_export_sql() {
        let (_temp_dir, mut connection) = create_connection().await;
        connection
            .query(
                "CREATE TABLE test (id INTEGER PRIMARY KEY, email VARCHAR NOT NULL, score INTEGER DEFAULT 0);",
            )
            .await
            .expect("table creation should succeed");
        connection
            .query("CREATE INDEX idx_test_score ON test (score);")
            .await
            .expect("index creation should succeed");
        connection
            .query("CREATE VIEW test_view AS SELECT id, email FROM test WHERE score > 0;")
            .await
            .expect("view creation should succeed");

        let plugin = create_plugin();

        let tables = plugin
            .list_tables(&connection, "main", Some("main".to_string()))
            .await
            .expect("list_tables should succeed");
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, "test");
        assert_eq!(tables[0].schema.as_deref(), Some("main"));

        let columns = plugin
            .list_columns(&connection, "main", Some("main".to_string()), "test")
            .await
            .expect("list_columns should succeed");
        assert_eq!(columns.len(), 3);
        assert_eq!(columns[0].name, "id");
        assert!(columns[0].is_primary_key);
        assert_eq!(columns[1].name, "email");
        assert!(!columns[1].is_nullable);
        assert_eq!(columns[2].default_value.as_deref(), Some("0"));

        let views = plugin
            .list_views(&connection, "main", Some("main".to_string()))
            .await
            .expect("list_views should succeed");
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].name, "test_view");
        assert!(
            views[0]
                .definition
                .as_deref()
                .is_some_and(|definition| definition.contains("SELECT id, email FROM test"))
        );

        let ddl = plugin
            .export_table_create_sql(&connection, "main", Some("main"), "test")
            .await
            .expect("export_table_create_sql should succeed");
        assert!(ddl.contains("CREATE TABLE"));
        assert!(ddl.contains("test"));
        assert!(ddl.contains("CREATE INDEX idx_test_score"));
        let index_offset = ddl
            .find("CREATE INDEX idx_test_score")
            .expect("export should include the secondary index");
        assert!(
            ddl[..index_offset].trim_end().ends_with(';'),
            "table and index DDL must be separated by a semicolon: {ddl}"
        );

        connection
            .disconnect()
            .await
            .expect("duckdb should disconnect");
    }

    #[test]
    fn test_build_create_table_sql_omits_sqlite_autoincrement_keyword() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true)
                    .auto_increment(true),
                ColumnDefinition::new("name")
                    .data_type("VARCHAR")
                    .nullable(false),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);

        assert!(sql.contains("CREATE TABLE \"users\""));
        assert!(sql.contains("PRIMARY KEY"));
        assert!(!sql.contains("AUTOINCREMENT"));
    }

    #[test]
    fn test_build_create_table_sql_with_foreign_keys() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false),
                ColumnDefinition::new("order_id")
                    .data_type("INTEGER")
                    .nullable(false),
            ],
            indexes: vec![],
            foreign_keys: vec![ForeignKeyDefinition {
                name: "fk_order_items_order".to_string(),
                columns: vec!["order_id".to_string()],
                ref_table: "orders".to_string(),
                ref_schema: None,
                ref_columns: vec!["id".to_string()],
                on_delete: "CASCADE".to_string(),
                on_update: "NO ACTION".to_string(),
            }],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);

        assert!(sql.contains(
            "CONSTRAINT \"fk_order_items_order\" FOREIGN KEY (\"order_id\") REFERENCES \"orders\" (\"id\") ON DELETE CASCADE ON UPDATE NO ACTION"
        ));
    }

    #[test]
    fn test_build_alter_table_sql_prefers_native_duckdb_alter_statements() {
        let plugin = create_plugin();
        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("name").data_type("TEXT"),
                ColumnDefinition::new("score").data_type("INTEGER"),
            ],
            indexes: vec![IndexDefinition::new("idx_score").columns(vec!["score".to_string()])],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };
        let current = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("name")
                    .data_type("VARCHAR")
                    .nullable(false)
                    .default_value("'anon'"),
                ColumnDefinition::new("email").data_type("VARCHAR"),
            ],
            indexes: vec![
                IndexDefinition::new("idx_name")
                    .columns(vec!["name".to_string()])
                    .unique(true),
            ],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &current);

        assert!(sql.contains("DROP INDEX IF EXISTS \"idx_score\";"));
        assert!(sql.contains("ALTER TABLE \"users\" DROP COLUMN \"score\";"));
        assert!(sql.contains("ALTER TABLE \"users\" ALTER COLUMN \"name\" SET DATA TYPE VARCHAR;"));
        assert!(sql.contains("ALTER TABLE \"users\" ALTER COLUMN \"name\" SET NOT NULL;"));
        assert!(sql.contains("ALTER TABLE \"users\" ALTER COLUMN \"name\" SET DEFAULT 'anon';"));
        assert!(sql.contains("ALTER TABLE \"users\" ADD COLUMN \"email\" VARCHAR;"));
        assert!(sql.contains("CREATE UNIQUE INDEX \"idx_name\" ON \"users\" (\"name\");"));
        assert!(!sql.contains("_duckdb_tmp"));
    }

    #[test]
    fn test_build_alter_table_sql_recreates_table_when_primary_key_changes() {
        let plugin = create_plugin();
        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("email").data_type("VARCHAR"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };
        let current = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("email")
                    .data_type("VARCHAR")
                    .nullable(false)
                    .primary_key(true),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &current);

        assert!(sql.contains("users_duckdb_tmp"));
        assert!(sql.contains("INSERT INTO"));
        assert!(sql.contains("DROP TABLE \"users\";"));
        assert!(sql.contains("ALTER TABLE \"users_duckdb_tmp\" RENAME TO \"users\";"));
    }

    #[test]
    fn test_build_alter_table_sql_recreates_table_when_foreign_keys_change() {
        let plugin = create_plugin();
        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("order_id").data_type("INTEGER"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };
        let current = TableDesign {
            database_name: "main".to_string(),
            table_name: "order_items".to_string(),
            columns: original.columns.clone(),
            indexes: vec![],
            foreign_keys: vec![ForeignKeyDefinition {
                name: "fk_order_items_order".to_string(),
                columns: vec!["order_id".to_string()],
                ref_table: "orders".to_string(),
                ref_schema: None,
                ref_columns: vec!["id".to_string()],
                on_delete: "CASCADE".to_string(),
                on_update: "NO ACTION".to_string(),
            }],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &current);

        assert!(sql.contains("order_items_duckdb_tmp"));
        assert!(sql.contains(
            "CONSTRAINT \"fk_order_items_order\" FOREIGN KEY (\"order_id\") REFERENCES \"orders\" (\"id\") ON DELETE CASCADE ON UPDATE NO ACTION"
        ));
        assert!(sql.contains("DROP TABLE \"order_items\";"));
        assert!(sql.contains("ALTER TABLE \"order_items_duckdb_tmp\" RENAME TO \"order_items\";"));
    }

    #[test]
    fn view_definition_query_filters_by_database_schema_and_name() {
        let sql = DuckDbPlugin::view_definition_sql("analytics", Some("reporting"), "v'1");

        assert!(sql.contains("duckdb_views()"));
        assert!(sql.contains("view_name = 'v''1'"));
        assert!(sql.contains("database_name = 'analytics'"));
        assert!(sql.contains("schema_name = 'reporting'"));
        assert!(create_plugin().supports_view_definition());
    }
}
