use crate::types::ObjectViewColumn as Column;
use anyhow::Result;
use async_trait::async_trait;
use one_core::storage::{DatabaseType, DbConnectionConfig};
use rust_i18n::t;
use std::collections::HashMap;
use std::sync::LazyLock;

use super::http_tunnel::{
    HTTP_TUNNEL_ALLOW_INSECURE, HTTP_TUNNEL_ENABLED, HTTP_TUNNEL_PASSWORD,
    HTTP_TUNNEL_TIMEOUT_SECS, HTTP_TUNNEL_URL, HTTP_TUNNEL_USERNAME, HttpSqliteConnection,
    is_http_tunnel_enabled,
};
use crate::connection::{DbConnection, DbError};
use crate::executor::SqlResult;
use crate::import_export::{
    ExportConfig, ExportProgressSender, ExportResult, ImportAtomicity, ImportConfig,
    ImportProgressSender, ImportResult,
};
use crate::manifest_helpers::{
    DatabaseActionDescriptorExt, action, action_with_scope, equals_rule, field, tab,
};
use crate::plugin::{DatabasePlugin, SqlCompletionInfo};
use crate::plugin_manifest::{
    DatabaseActionId, DatabaseActionManifest, DatabaseActionPlacement, DatabaseActionToolbarScope,
    DatabaseCapabilities, DatabaseFormFieldType, DatabaseFormKind, DatabaseFormManifest,
    DatabaseFormTab, DatabaseUiCapabilities, DatabaseUiManifest, FormVisibilityRule,
};
use crate::sqlite::SqliteDbConnection;
use crate::types::*;

/// SQLite data types (name, description)
pub const SQLITE_DATA_TYPES: &[(&str, &str)] = &[
    ("INTEGER", "Signed integer (up to 8 bytes)"),
    ("REAL", "8-byte floating point"),
    ("TEXT", "UTF-8 text string"),
    ("BLOB", "Binary large object"),
    ("NUMERIC", "Numeric affinity"),
    ("BOOLEAN", "Boolean (stored as INTEGER)"),
    ("DATE", "Date (stored as TEXT)"),
    ("DATETIME", "Date and time (stored as TEXT)"),
];

/// SQLite 没有独立的自增列元数据：单列 INTEGER 主键是 rowid 别名，插入时自动取值。
/// 联合主键（包括 WITHOUT ROWID 表）不成立；声明成 `INT` 也不是别名，所以只认 `INTEGER`。
fn mark_rowid_alias_column(columns: &mut [ColumnInfo]) {
    let primary_keys: Vec<&ColumnInfo> = columns
        .iter()
        .filter(|column| column.is_primary_key)
        .collect();
    let is_rowid_alias =
        primary_keys.len() == 1 && primary_keys[0].data_type.eq_ignore_ascii_case("INTEGER");
    if !is_rowid_alias {
        return;
    }
    for column in columns.iter_mut().filter(|column| column.is_primary_key) {
        column.is_auto_increment = true;
    }
}

/// SQLite database plugin implementation
pub struct SqlitePlugin;

static SQLITE_UI_MANIFEST: LazyLock<DatabaseUiManifest> = LazyLock::new(build_sqlite_ui_manifest);

impl SqlitePlugin {
    pub fn new() -> Self {
        Self
    }

    fn normalize_catalog_sql(sql: &str) -> Option<String> {
        let sql = sql.trim().trim_end_matches(';').trim_end();
        (!sql.is_empty()).then(|| sql.to_string())
    }

    fn view_definition_sql(view: &str) -> String {
        format!(
            "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = '{}'",
            view.replace('\'', "''")
        )
    }

    fn foreign_key_changed(left: &ForeignKeyDefinition, right: &ForeignKeyDefinition) -> bool {
        left.columns != right.columns
            || left.ref_table != right.ref_table
            || left.ref_schema != right.ref_schema
            || left.ref_columns != right.ref_columns
            || left.on_delete.trim().to_uppercase() != right.on_delete.trim().to_uppercase()
            || left.on_update.trim().to_uppercase() != right.on_update.trim().to_uppercase()
    }

    fn foreign_keys_changed(original: &TableDesign, new: &TableDesign) -> bool {
        let original_foreign_keys = original
            .foreign_keys
            .iter()
            .map(|foreign_key| (foreign_key.name.as_str(), foreign_key))
            .collect::<HashMap<_, _>>();
        let new_foreign_keys = new
            .foreign_keys
            .iter()
            .map(|foreign_key| (foreign_key.name.as_str(), foreign_key))
            .collect::<HashMap<_, _>>();

        original_foreign_keys.len() != new_foreign_keys.len()
            || original_foreign_keys.iter().any(|(name, original_key)| {
                new_foreign_keys
                    .get(name)
                    .is_none_or(|new_key| Self::foreign_key_changed(original_key, new_key))
            })
    }

    fn build_sqlite_simple_alter_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let mut statements: Vec<String> = Vec::new();
        let table_name = self.quote_identifier(&new.table_name);

        let original_cols: HashMap<&str, &ColumnDefinition> = original
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();

        for col in new.columns.iter() {
            if !original_cols.contains_key(col.name.as_str()) {
                let col_def = self.build_column_def(col);
                statements.push(format!(
                    "ALTER TABLE {} ADD COLUMN {};",
                    table_name, col_def
                ));
            }
        }

        let original_indexes: HashMap<&str, &IndexDefinition> = original
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i))
            .collect();
        let new_indexes: HashMap<&str, &IndexDefinition> =
            new.indexes.iter().map(|i| (i.name.as_str(), i)).collect();

        for name in original_indexes.keys() {
            if !new_indexes.contains_key(name) {
                statements.push(format!(
                    "DROP INDEX IF EXISTS {};",
                    self.quote_identifier(name)
                ));
            }
        }

        for (name, idx) in &new_indexes {
            if !original_indexes.contains_key(name) {
                let idx_cols: Vec<String> = idx
                    .columns
                    .iter()
                    .map(|c| self.quote_identifier(c))
                    .collect();

                let unique_str = if idx.is_unique { "UNIQUE " } else { "" };
                statements.push(format!(
                    "CREATE {}INDEX {} ON {} ({});",
                    unique_str,
                    self.quote_identifier(name),
                    table_name,
                    idx_cols.join(", ")
                ));
            }
        }

        if statements.is_empty() {
            "-- No changes detected".to_string()
        } else {
            statements.join("\n")
        }
    }

    fn build_sqlite_recreate_table_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let mut statements: Vec<String> = Vec::new();
        let table_name = &new.table_name;
        let temp_table_name = format!("{}_dg_tmp", table_name);

        let mut column_defs: Vec<String> = Vec::new();
        let mut primary_key_cols: Vec<String> = Vec::new();

        for col in &new.columns {
            let mut col_def = format!("{} {}", self.quote_identifier(&col.name), col.data_type);

            if let Some(len) = col.length {
                if let Some(scale) = col.scale {
                    col_def = format!(
                        "{} {}({},{})",
                        self.quote_identifier(&col.name),
                        col.data_type,
                        len,
                        scale
                    );
                } else {
                    col_def = format!(
                        "{} {}({})",
                        self.quote_identifier(&col.name),
                        col.data_type,
                        len
                    );
                }
            }

            if col.is_primary_key && new.columns.iter().filter(|c| c.is_primary_key).count() == 1 {
                col_def.push_str("\n        primary key");
                if col.is_auto_increment {
                    col_def.push_str(" autoincrement");
                }
            }

            if col.is_primary_key {
                primary_key_cols.push(col.name.clone());
            }

            if !col.is_nullable && !col.is_primary_key {
                col_def.push_str(" not null");
            }

            if let Some(default) = &col.default_value {
                col_def.push_str(&format!(" default {}", default));
            }

            column_defs.push(col_def);
        }

        if primary_key_cols.len() > 1 {
            let pk_cols: Vec<String> = primary_key_cols
                .iter()
                .map(|c| self.quote_identifier(c))
                .collect();
            column_defs.push(format!("primary key ({})", pk_cols.join(", ")));
        }

        for foreign_key in &new.foreign_keys {
            column_defs.push(self.build_foreign_key_def(foreign_key));
        }

        statements.push(format!(
            "create table {}\n(\n    {}\n);",
            self.quote_identifier(&temp_table_name),
            column_defs.join(",\n    ")
        ));

        let original_col_names: std::collections::HashSet<&str> =
            original.columns.iter().map(|c| c.name.as_str()).collect();

        let common_columns: Vec<&str> = new
            .columns
            .iter()
            .filter(|c| original_col_names.contains(c.name.as_str()))
            .map(|c| c.name.as_str())
            .collect();

        if !common_columns.is_empty() {
            let col_list: Vec<String> = common_columns
                .iter()
                .map(|c| self.quote_identifier(c))
                .collect();
            let col_str = col_list.join(", ");

            statements.push(format!(
                "insert into {}({})\nselect {}\nfrom {};",
                self.quote_identifier(&temp_table_name),
                col_str,
                col_str,
                self.quote_identifier(table_name)
            ));
        }

        statements.push(format!("drop table {};", self.quote_identifier(table_name)));

        statements.push(format!(
            "alter table {}\n    rename to {};",
            self.quote_identifier(&temp_table_name),
            self.quote_identifier(table_name)
        ));

        for idx in &new.indexes {
            if !idx.is_primary && !idx.is_unique {
                let idx_cols: Vec<String> = idx
                    .columns
                    .iter()
                    .map(|c| self.quote_identifier(c))
                    .collect();

                statements.push(format!(
                    "create index {}\n    on {} ({});",
                    self.quote_identifier(&idx.name),
                    self.quote_identifier(table_name),
                    idx_cols.join(", ")
                ));
            }
        }

        for idx in &new.indexes {
            if idx.is_unique && !idx.is_primary {
                let idx_cols: Vec<String> = idx
                    .columns
                    .iter()
                    .map(|c| self.quote_identifier(c))
                    .collect();

                let nullable_cols: Vec<String> = idx
                    .columns
                    .iter()
                    .filter(|col_name| {
                        new.columns
                            .iter()
                            .find(|c| &c.name == *col_name)
                            .map(|c| c.is_nullable)
                            .unwrap_or(false)
                    })
                    .map(|c| format!("{} IS NOT NULL", self.quote_identifier(c)))
                    .collect();

                if nullable_cols.is_empty() {
                    statements.push(format!(
                        "create unique index {}\n    on {} ({});",
                        self.quote_identifier(&idx.name),
                        self.quote_identifier(table_name),
                        idx_cols.join(", ")
                    ));
                } else {
                    statements.push(format!(
                        "create unique index {}\n    on {} ({})\n    where {};",
                        self.quote_identifier(&idx.name),
                        self.quote_identifier(table_name),
                        idx_cols.join(", "),
                        nullable_cols.join(" AND ")
                    ));
                }
            }
        }

        statements.join("\n\n")
    }
}

fn build_sqlite_ui_manifest() -> DatabaseUiManifest {
    let default_db_path = one_core::storage::manager::get_config_dir()
        .map(|path| {
            path.join("onetcli_default.db")
                .to_string_lossy()
                .to_string()
        })
        .unwrap_or_else(|_| "onetcli_default.db".to_string());

    DatabaseUiManifest {
        capabilities: DatabaseUiCapabilities {
            supports_multi_row_values: true,
            supports_auto_increment: true,
            ..DatabaseUiCapabilities::default()
        },
        forms: vec![
            sqlite_connection_form(&default_db_path),
            sqlite_database_form(false),
            sqlite_database_form(true),
        ],
        actions: sqlite_action_manifest(),
        ..DatabaseUiManifest::default()
    }
}

fn sqlite_connection_form(default_db_path: &str) -> DatabaseFormManifest {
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
                    .with_placeholder("My SQLite Database")
                    .with_default("Local SQLite"),
                    field(
                        "host",
                        "ConnectionForm.database_file_path",
                        DatabaseFormFieldType::FilePath,
                    )
                    .with_placeholder("/path/to/database.db")
                    .with_default(default_db_path),
                ],
            ),
            sqlite_http_tab(),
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

fn http_enabled_rules() -> Vec<FormVisibilityRule> {
    vec![equals_rule(HTTP_TUNNEL_ENABLED, "true")]
}

fn sqlite_http_tab() -> DatabaseFormTab {
    tab(
        "http",
        "ConnectionForm.http",
        vec![
            field(
                HTTP_TUNNEL_ENABLED,
                "ConnectionForm.http_tunnel_enabled",
                DatabaseFormFieldType::Checkbox,
            )
            .optional()
            .with_default("false"),
            field(
                HTTP_TUNNEL_URL,
                "ConnectionForm.http_tunnel_url",
                DatabaseFormFieldType::Text,
            )
            .optional()
            .with_placeholder("https://example.com/ntunnel_sqlite.php")
            .with_visibility(http_enabled_rules()),
            field(
                HTTP_TUNNEL_ALLOW_INSECURE,
                "ConnectionForm.http_tunnel_allow_insecure",
                DatabaseFormFieldType::Checkbox,
            )
            .optional()
            .with_default("false")
            .with_visibility(http_enabled_rules()),
            field(
                HTTP_TUNNEL_USERNAME,
                "ConnectionForm.http_tunnel_username",
                DatabaseFormFieldType::Text,
            )
            .optional()
            .with_visibility(http_enabled_rules()),
            field(
                HTTP_TUNNEL_PASSWORD,
                "ConnectionForm.http_tunnel_password",
                DatabaseFormFieldType::Password,
            )
            .optional()
            .with_visibility(http_enabled_rules()),
            field(
                HTTP_TUNNEL_TIMEOUT_SECS,
                "ConnectionForm.http_tunnel_timeout_secs",
                DatabaseFormFieldType::Number,
            )
            .optional()
            .with_default("30")
            .with_visibility(http_enabled_rules()),
        ],
    )
}

fn sqlite_database_form(is_edit_mode: bool) -> DatabaseFormManifest {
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

fn sqlite_action_manifest() -> DatabaseActionManifest {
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

#[async_trait]
impl DatabasePlugin for SqlitePlugin {
    fn supports_bound_query(&self) -> bool {
        true
    }

    fn import_atomicity(&self) -> ImportAtomicity {
        ImportAtomicity::Atomic
    }

    fn name(&self) -> DatabaseType {
        DatabaseType::SQLite
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        DatabaseUiCapabilities {
            supports_multi_row_values: true,
            supports_auto_increment: true,
            ..DatabaseUiCapabilities::default()
        }
    }

    fn ui_manifest(&self) -> DatabaseUiManifest {
        SQLITE_UI_MANIFEST.clone()
    }

    fn quote_identifier(&self, identifier: &str) -> String {
        format!("\"{}\"", identifier.replace("\"", "\"\""))
    }

    fn get_completion_info(&self) -> SqlCompletionInfo {
        SqlCompletionInfo {
            keywords: vec![
                ("AUTOINCREMENT", "Auto-increment column"),
                ("VACUUM", "Rebuild database file"),
                ("ATTACH", "Attach another database"),
                ("DETACH", "Detach attached database"),
                ("PRAGMA", "SQLite configuration"),
                ("GLOB", "Unix-style pattern matching"),
                ("REPLACE", "Insert or replace row"),
                ("INDEXED BY", "Force index usage"),
                ("NOT INDEXED", "Disable index usage"),
                ("NULLS FIRST", "Sort NULLs first"),
                ("NULLS LAST", "Sort NULLs last"),
            ],
            functions: vec![
                ("IFNULL(x, y)", "Return y if x is NULL"),
                ("NULLIF(x, y)", "Return NULL if x equals y"),
                ("IIF(cond, x, y)", "If-then-else expression"),
                ("TYPEOF(x)", "Return type name"),
                ("INSTR(str, substr)", "Find substring position"),
                ("PRINTF(fmt, ...)", "Formatted string"),
                ("SUBSTR(str, start, len)", "Extract substring"),
                ("UNICODE(str)", "First character Unicode code"),
                ("CHAR(x1, x2, ...)", "Create string from codes"),
                ("HEX(x)", "Convert to hexadecimal"),
                ("ZEROBLOB(n)", "Create n zero bytes"),
                ("LAST_INSERT_ROWID()", "Last inserted rowid"),
                ("CHANGES()", "Rows changed by last statement"),
                ("TOTAL_CHANGES()", "Total rows changed"),
                ("RANDOM()", "Random 64-bit integer"),
                ("ABS(x)", "Absolute value"),
                ("DATE(time, ...)", "Extract date"),
                ("TIME(time, ...)", "Extract time"),
                ("DATETIME(time, ...)", "Date and time"),
                ("JULIANDAY(time)", "Julian day number"),
                ("STRFTIME(fmt, time)", "Format date/time"),
                ("JSON(json)", "Parse JSON"),
                ("JSON_ARRAY(...)", "Create JSON array"),
                ("JSON_OBJECT(...)", "Create JSON object"),
                ("JSON_EXTRACT(json, path)", "Extract JSON value"),
                ("JSON_TYPE(json, path)", "Get JSON type"),
                ("GROUP_CONCAT(x, sep)", "Concatenate group values"),
            ],
            operators: vec![
                ("||", "String concatenation"),
                ("->", "JSON extract (value)"),
                ("->>", "JSON extract (text)"),
                ("GLOB", "Unix pattern match"),
                ("REGEXP", "Regular expression (if loaded)"),
            ],
            data_types: SQLITE_DATA_TYPES.to_vec(),
            snippets: vec![
                (
                    "crt",
                    "CREATE TABLE $1 (\n  id INTEGER PRIMARY KEY AUTOINCREMENT,\n  $2\n)",
                    "Create table",
                ),
                ("idx", "CREATE INDEX $1 ON $2 ($3)", "Create index"),
                (
                    "uidx",
                    "CREATE UNIQUE INDEX $1 ON $2 ($3)",
                    "Create unique index",
                ),
                ("vac", "VACUUM", "Vacuum database"),
                ("pragma", "PRAGMA $1", "Pragma statement"),
            ],
        }
        .with_standard_sql()
    }

    async fn create_connection(
        &self,
        config: DbConnectionConfig,
    ) -> Result<Box<dyn DbConnection + Send + Sync>, DbError> {
        if is_http_tunnel_enabled(&config) {
            let mut conn = HttpSqliteConnection::new(config)?;
            conn.connect().await?;
            return Ok(Box::new(conn));
        }
        let mut conn = SqliteDbConnection::new(config);
        conn.connect().await?;
        Ok(Box::new(conn))
    }

    async fn list_databases(&self, _connection: &dyn DbConnection) -> Result<Vec<String>> {
        Ok(vec!["main".to_string()])
    }

    async fn list_databases_view(&self, _connection: &dyn DbConnection) -> Result<ObjectView> {
        let columns = vec![Column::localized("name", "ObjectView.columns.name").width(180.0)];

        let rows = vec![vec!["main".to_string()]];

        Ok(ObjectView {
            db_node_type: DbNodeType::Database,
            title: t!("ObjectView.counts.databases", count = 1).to_string(),
            columns,
            rows,
        })
    }

    async fn list_databases_detailed(
        &self,
        _connection: &dyn DbConnection,
    ) -> Result<Vec<DatabaseInfo>> {
        Ok(vec![DatabaseInfo {
            name: "main".to_string(),
            charset: None,
            collation: None,
            size: None,
            table_count: None,
            comment: None,
        }])
    }

    fn supports_rowid(&self) -> bool {
        true
    }

    fn rowid_column_name(&self) -> &'static str {
        "rowid"
    }

    async fn table_supports_rowid_projection(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Result<bool> {
        // WITHOUT ROWID 表、视图与部分虚拟表没有 rowid 伪列，
        // 直接投影会让整条预览 SQL 报 no such column 而整页空白。
        // 探测一次，不可用则回退到普通 SELECT *。
        let table_ref = self.format_table_reference(database, schema, table);
        let probe = format!(
            "SELECT {} FROM {} LIMIT 0",
            self.rowid_column_name(),
            table_ref
        );
        // SQLite 连接在 SQL 错误时返回 Ok(SqlResult::Error)，只有 Query 才代表 rowid 可用
        Ok(matches!(
            connection.query(&probe).await,
            Ok(SqlResult::Query(_))
        ))
    }

    fn sql_dialect(&self) -> Box<dyn sqlparser::dialect::Dialect> {
        Box::new(sqlparser::dialect::SQLiteDialect {})
    }

    async fn list_tables(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        _schema: Option<String>,
    ) -> Result<Vec<TableInfo>> {
        let sql = "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name";

        let result = connection
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list tables: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut tables = Vec::new();
            for row_index in 0..query_result.rows.len() {
                tables.push(TableInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    object_type: crate::TableObjectType::Table,
                    schema: None,
                    comment: None,
                    engine: None,

                    create_time: None,
                    charset: None,
                    collation: None,
                });
            }
            Ok(tables)
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    async fn list_tables_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        _schema: Option<String>,
    ) -> Result<ObjectView> {
        let tables = self.list_tables(connection, database, None).await?;

        let columns = vec![Column::localized("name", "ObjectView.columns.name").width(200.0)];

        let rows: Vec<Vec<String>> = tables
            .iter()
            .map(|table| vec![table.name.clone()])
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
        _database: &str,
        _schema: Option<String>,
        table: &str,
    ) -> Result<Vec<ColumnInfo>> {
        let sql = format!("PRAGMA table_info(\"{}\")", table);
        tracing::info!("SQLite list_columns: executing SQL: {}", sql);

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list columns: {}", e))?;

        tracing::info!(
            "SQLite list_columns: result type: {:?}",
            match &result {
                SqlResult::Query(_) => "Query",
                SqlResult::Exec(_) => "Exec",
                SqlResult::Error(e) => &e.message,
            }
        );

        if let SqlResult::Query(query_result) = result {
            let mut columns = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                columns.push(ColumnInfo {
                    name: cell(1)?.unwrap_or_default(),
                    data_type: cell(2)?.unwrap_or_default(),
                    is_nullable: crate::metadata_read::metadata_integer(
                        &query_result,
                        row_index,
                        3,
                    )?
                    .map(|value| value == 0)
                    .unwrap_or(true),
                    // PRAGMA table_info 的 pk 列是联合主键内的 1-based 序号（0 = 非主键），
                    // 不能按布尔处理：`== 1` 会漏掉联合主键的第 2、3 列。
                    is_primary_key: crate::metadata_read::metadata_integer(
                        &query_result,
                        row_index,
                        5,
                    )?
                    .map(|value| value > 0)
                    .unwrap_or(false),
                    default_value: cell(4)?,
                    comment: None,
                    charset: None,
                    collation: None,
                    is_auto_increment: false,
                });
            }
            // SQLite 没有独立的列自增元数据：单列 INTEGER 主键就是 rowid 别名，
            // 插入时自动取值（声明成 INT 就不是别名，所以只认 INTEGER）。
            mark_rowid_alias_column(&mut columns);
            Ok(columns)
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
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
            Column::localized("type", "ObjectView.columns.type").width(150.0),
            Column::localized("nullable", "ObjectView.columns.nullable").width(80.0),
            Column::localized("key", "ObjectView.columns.key").width(80.0),
            Column::localized("default", "ObjectView.columns.default").width(120.0),
        ];

        let rows: Vec<Vec<String>> = columns_data
            .iter()
            .map(|col| {
                vec![
                    col.name.clone(),
                    col.data_type.clone(),
                    if col.is_nullable { "YES" } else { "NO" }.to_string(),
                    if col.is_primary_key { "PRI" } else { "" }.to_string(),
                    col.default_value.as_deref().unwrap_or("").to_string(),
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
        _schema: Option<String>,
        table: &str,
    ) -> Result<Vec<IndexInfo>> {
        let sql = format!("PRAGMA index_list(\"{}\")", table);

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list indexes: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut indexes = Vec::new();

            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                let origin = cell(3)?.unwrap_or_default();
                if origin == "pk" {
                    continue;
                }

                let index_name = cell(1)?.unwrap_or_default();
                let is_unique =
                    crate::metadata_read::metadata_integer(&query_result, row_index, 2)?
                        .map(|value| value > 0)
                        .unwrap_or(false);

                let info_sql = format!("PRAGMA index_info(\"{}\")", index_name);
                let info_result = connection.query(&info_sql).await;

                let columns = if let Ok(SqlResult::Query(info_query)) = info_result {
                    let mut columns = Vec::new();
                    for info_row_index in 0..info_query.rows.len() {
                        if let Some(column) = crate::metadata_read::metadata_text(
                            &info_query,
                            info_row_index,
                            2,
                            "utf8mb4",
                        )? {
                            columns.push(column);
                        }
                    }
                    columns
                } else {
                    Vec::new()
                };

                indexes.push(IndexInfo {
                    name: index_name,
                    columns,
                    is_unique,
                    is_primary: false,
                    index_type: None,
                });
            }

            Ok(indexes)
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    async fn list_indexes_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Result<ObjectView> {
        let indexes = self
            .list_indexes(connection, database, schema.map(|s| s.to_string()), table)
            .await?;

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("columns", "ObjectView.columns.columns").width(250.0),
            Column::localized("unique", "ObjectView.columns.unique").width(80.0),
        ];

        let rows: Vec<Vec<String>> = indexes
            .iter()
            .map(|idx| {
                vec![
                    idx.name.clone(),
                    idx.columns.join(", "),
                    if idx.is_unique { "YES" } else { "NO" }.to_string(),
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
        _database: &str,
        _schema: Option<String>,
    ) -> Result<Vec<ViewInfo>> {
        let sql = "SELECT name, sql FROM sqlite_master WHERE type='view' ORDER BY name";

        let result = connection
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list views: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut views = Vec::new();
            for row_index in 0..query_result.rows.len() {
                views.push(ViewInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    schema: None,
                    definition: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        1,
                        "utf8mb4",
                    )?,
                    comment: None,
                });
            }
            Ok(views)
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    fn supports_view_definition(&self) -> bool {
        true
    }

    async fn view_definition(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        _schema: Option<&str>,
        view: &str,
        _materialized: bool,
    ) -> Result<String> {
        let sql = Self::view_definition_sql(view);
        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to read view definition: {}", e))?;
        let SqlResult::Query(query_result) = result else {
            return Err(anyhow::anyhow!("Unexpected result type"));
        };
        if query_result.rows.is_empty() {
            return Err(anyhow::anyhow!("view {view} was not found"));
        }
        crate::metadata_read::metadata_text(&query_result, 0, 0, "utf8mb4")?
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
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("definition", "ObjectView.columns.definition").width(400.0),
        ];

        let rows: Vec<Vec<String>> = views
            .iter()
            .map(|view| {
                vec![
                    view.name.clone(),
                    view.definition.as_deref().unwrap_or("").to_string(),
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
        _connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<Vec<FunctionInfo>> {
        Ok(Vec::new())
    }

    async fn list_functions_view(
        &self,
        _connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<ObjectView> {
        let columns = vec![Column::localized("name", "ObjectView.columns.name").width(200.0)];

        Ok(ObjectView {
            db_node_type: DbNodeType::Function,
            title: t!("ObjectView.counts.functions", count = 0).to_string(),
            columns,
            rows: vec![],
        })
    }

    async fn list_procedures(
        &self,
        _connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<Vec<FunctionInfo>> {
        Ok(Vec::new())
    }

    async fn list_procedures_view(
        &self,
        _connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<ObjectView> {
        let columns = vec![Column::localized("name", "ObjectView.columns.name").width(200.0)];

        Ok(ObjectView {
            db_node_type: DbNodeType::Procedure,
            title: t!("ObjectView.counts.procedures", count = 0).to_string(),
            columns,
            rows: vec![],
        })
    }

    async fn list_triggers(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<Vec<TriggerInfo>> {
        let sql =
            "SELECT name, tbl_name, sql FROM sqlite_master WHERE type='trigger' ORDER BY name";

        let result = connection
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list triggers: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut triggers = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                triggers.push(TriggerInfo {
                    name: cell(0)?.unwrap_or_default(),
                    table_name: cell(1)?.unwrap_or_default(),
                    event: String::new(),
                    timing: String::new(),
                    definition: cell(2)?,
                });
            }
            Ok(triggers)
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    async fn list_triggers_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let triggers = self.list_triggers(connection, database).await?;

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("table", "ObjectView.columns.table").width(150.0),
        ];

        let rows: Vec<Vec<String>> = triggers
            .iter()
            .map(|trigger| vec![trigger.name.clone(), trigger.table_name.clone()])
            .collect();

        Ok(ObjectView {
            db_node_type: DbNodeType::Trigger,
            title: t!("ObjectView.counts.triggers", count = triggers.len()).to_string(),
            columns,
            rows,
        })
    }

    async fn list_sequences(
        &self,
        _connection: &dyn DbConnection,
        _database: &str,
        _schema: Option<String>,
    ) -> Result<Vec<SequenceInfo>> {
        Ok(Vec::new())
    }

    async fn list_sequences_view(
        &self,
        _connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<ObjectView> {
        let columns = vec![Column::localized("name", "ObjectView.columns.name").width(200.0)];

        Ok(ObjectView {
            db_node_type: DbNodeType::Sequence,
            title: t!("ObjectView.counts.sequences", count = 0).to_string(),
            columns,
            rows: vec![],
        })
    }

    fn build_column_definition(&self, column: &ColumnInfo, include_name: bool) -> String {
        let mut def = String::new();

        if include_name {
            def.push_str(&self.quote_identifier(&column.name));
            def.push(' ');
        }

        def.push_str(&column.data_type);

        if !column.is_nullable {
            def.push_str(" NOT NULL");
        }

        if let Some(default) = &column.default_value {
            def.push_str(&format!(" DEFAULT {}", default));
        }

        if column.is_primary_key {
            def.push_str(" PRIMARY KEY");
        }

        def
    }

    fn build_create_database_sql(
        &self,
        _request: &crate::plugin::DatabaseOperationRequest,
    ) -> String {
        "-- SQLite: database is created when opening a file".to_string()
    }

    fn build_modify_database_sql(
        &self,
        _request: &crate::plugin::DatabaseOperationRequest,
    ) -> String {
        "-- SQLite: database modification not supported".to_string()
    }

    fn build_drop_database_sql(&self, _database_name: &str) -> String {
        "-- SQLite: delete the database file to drop the database".to_string()
    }

    fn format_table_reference(
        &self,
        _database: &str,
        _schema: Option<&str>,
        table: &str,
    ) -> String {
        self.quote_identifier(table)
    }

    fn build_limit_clause(&self) -> String {
        String::new()
    }

    fn build_where_and_limit_clause(
        &self,
        request: &TableSaveRequest,
        original_data: &[TableCellValue],
    ) -> (String, String) {
        let where_clause = self.build_table_change_where_clause(request, original_data);
        let has_primary_key = request.columns.iter().any(|c| c.is_primary_key);
        let has_unique_key = has_primary_key || request.index_infos.iter().any(|idx| idx.is_unique);

        if has_unique_key {
            (where_clause, String::new())
        } else {
            (where_clause, " __SQLITE_ROWID_LIMIT__".to_string())
        }
    }

    async fn list_foreign_keys(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        _schema: Option<String>,
        table: &str,
    ) -> Result<Vec<ForeignKeyDefinition>> {
        // SQLite 没有 information_schema，用 PRAGMA 读取；列序为
        // id, seq, table, from, to, on_update, on_delete, match。
        let query = format!("PRAGMA foreign_key_list('{}')", table.replace('\'', "''"));
        let result = connection
            .query(&query)
            .await
            .map_err(|e| anyhow::anyhow!("Query failed: {}", e))?;
        let query_result = match result {
            SqlResult::Query(query_result) => query_result,
            SqlResult::Error(sql_error_info) => {
                return Err(anyhow::anyhow!("Query failed: {}", sql_error_info.message));
            }
            SqlResult::Exec(_) => return Ok(Vec::new()),
        };

        let text = |row_index: usize, column_index: usize| {
            crate::metadata_read::metadata_text(&query_result, row_index, column_index, "utf8mb4")
        };
        let mut foreign_keys: Vec<ForeignKeyDefinition> = Vec::new();
        for row_index in 0..query_result.rows.len() {
            let id = text(row_index, 0)?.unwrap_or_default();
            let column = text(row_index, 3)?;
            // `REFERENCES parent` 省略被引用列时 `to` 为 NULL，隐式指向父表主键；
            // 回填同位置的 `from` 列名，保证 ref_columns 与 columns 等长、不错位。
            let ref_column = text(row_index, 4)?.or_else(|| column.clone());
            if let Some(existing) = foreign_keys.iter_mut().find(|fk| fk.name == id) {
                // 同一约束的多列按 seq 顺序追加。
                existing.columns.extend(column);
                existing.ref_columns.extend(ref_column);
                continue;
            }
            foreign_keys.push(ForeignKeyDefinition {
                name: id,
                columns: column.into_iter().collect(),
                ref_table: text(row_index, 2)?.unwrap_or_default(),
                ref_schema: None,
                ref_columns: ref_column.into_iter().collect(),
                on_delete: text(row_index, 6)?.unwrap_or_else(|| "NO ACTION".to_string()),
                on_update: text(row_index, 5)?.unwrap_or_else(|| "NO ACTION".to_string()),
            });
        }
        Ok(foreign_keys)
    }

    async fn export_table_create_sql(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        _schema: Option<&str>,
        table: &str,
    ) -> Result<String> {
        let query = format!(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='{}'",
            table.replace('\'', "''")
        );
        let table_result = connection
            .query(&query)
            .await
            .map_err(|e| anyhow::anyhow!("Query failed: {}", e))?;

        let mut statements = match table_result {
            SqlResult::Query(query_result) => {
                let mut ddl = Vec::new();
                for row_index in 0..query_result.rows.len() {
                    if let Some(sql) =
                        crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                    {
                        if let Some(sql) = Self::normalize_catalog_sql(&sql) {
                            ddl.push(sql);
                        }
                    }
                }
                ddl
            }
            SqlResult::Error(sql_error_info) => {
                return Err(anyhow::anyhow!("Query failed: {}", sql_error_info.message));
            }
            SqlResult::Exec(_) => Vec::new(),
        };

        let index_query = format!(
            "SELECT sql FROM sqlite_master WHERE type='index' AND tbl_name='{}' AND sql IS NOT NULL ORDER BY name",
            table.replace('\'', "''")
        );
        let index_result = connection
            .query(&index_query)
            .await
            .map_err(|e| anyhow::anyhow!("Query failed: {}", e))?;
        if let SqlResult::Query(query_result) = index_result {
            for row_index in 0..query_result.rows.len() {
                if let Some(sql) =
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                {
                    if let Some(sql) = Self::normalize_catalog_sql(&sql) {
                        statements.push(sql);
                    }
                }
            }
        }

        Ok(statements.join(";\n"))
    }

    fn get_data_types(&self) -> &[(&'static str, &'static str)] {
        SQLITE_DATA_TYPES
    }

    fn drop_table(&self, _database: &str, _schema: Option<&str>, table: &str) -> String {
        format!("DROP TABLE IF EXISTS {}", self.quote_identifier(table))
    }

    fn truncate_table(&self, _database: &str, table: &str) -> String {
        format!("DELETE FROM {}", self.quote_identifier(table))
    }

    fn rename_table(&self, _database: &str, old_name: &str, new_name: &str) -> String {
        format!(
            "ALTER TABLE {} RENAME TO {}",
            self.quote_identifier(old_name),
            self.quote_identifier(new_name)
        )
    }

    fn build_backup_table_sql(
        &self,
        _database: &str,
        _schema: Option<&str>,
        source_table: &str,
        target_table: &str,
    ) -> String {
        format!(
            "CREATE TABLE {} AS SELECT * FROM {};",
            self.quote_identifier(target_table),
            self.quote_identifier(source_table)
        )
    }

    fn drop_view(&self, _database: &str, view: &str) -> String {
        format!("DROP VIEW IF EXISTS {}", self.quote_identifier(view))
    }

    fn build_column_def(&self, col: &ColumnDefinition) -> String {
        let mut def = String::new();
        def.push_str(&self.quote_identifier(&col.name));
        def.push(' ');

        let type_str = self.build_type_string(col);
        def.push_str(&type_str);

        if col.is_primary_key && col.is_auto_increment {
            def.push_str(" PRIMARY KEY AUTOINCREMENT");
        } else {
            if !col.is_nullable {
                def.push_str(" NOT NULL");
            }

            if let Some(default) = &col.default_value {
                if !default.is_empty() {
                    def.push_str(&format!(" DEFAULT {}", default));
                }
            }
        }

        def
    }

    fn build_create_table_sql(&self, design: &TableDesign) -> String {
        let mut sql = String::new();
        sql.push_str("CREATE TABLE ");
        sql.push_str(&self.quote_identifier(&design.table_name));
        sql.push_str(" (\n");

        let mut definitions: Vec<String> = Vec::new();

        for col in &design.columns {
            definitions.push(format!("  {}", self.build_column_def(col)));
        }

        let pk_columns: Vec<&str> = design
            .columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.as_str())
            .collect();
        // 单列自增主键已由 build_column_def 内联为 "PRIMARY KEY AUTOINCREMENT"，
        // 不能再追加表级 PRIMARY KEY，否则主键声明两次（SQLite 会报 more than one primary key）。
        let pk_inlined_in_column = design
            .columns
            .iter()
            .any(|c| c.is_primary_key && c.is_auto_increment);
        if !pk_columns.is_empty() && !pk_inlined_in_column {
            let pk_cols: Vec<String> = pk_columns
                .iter()
                .map(|c| self.quote_identifier(c))
                .collect();
            definitions.push(format!("  PRIMARY KEY ({})", pk_cols.join(", ")));
        }

        for foreign_key in &design.foreign_keys {
            definitions.push(format!("  {}", self.build_foreign_key_def(foreign_key)));
        }

        sql.push_str(&definitions.join(",\n"));
        sql.push_str("\n);");

        for idx in &design.indexes {
            if idx.is_primary {
                continue;
            }
            let idx_cols: Vec<String> = idx
                .columns
                .iter()
                .map(|c| self.quote_identifier(c))
                .collect();
            let unique_str = if idx.is_unique { "UNIQUE " } else { "" };
            sql.push_str(&format!(
                "\nCREATE {}INDEX {} ON {} ({});",
                unique_str,
                self.quote_identifier(&idx.name),
                self.quote_identifier(&design.table_name),
                idx_cols.join(", ")
            ));
        }

        sql
    }

    fn build_alter_table_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let original_cols: HashMap<&str, &ColumnDefinition> = original
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        let new_cols: HashMap<&str, &ColumnDefinition> =
            new.columns.iter().map(|c| (c.name.as_str(), c)).collect();

        let mut dropped_columns: Vec<&str> = Vec::new();
        let mut modified_columns: Vec<&str> = Vec::new();

        for (name, orig_col) in &original_cols {
            if !new_cols.contains_key(name) {
                dropped_columns.push(name);
            } else if let Some(new_col) = new_cols.get(name) {
                if self.column_changed(orig_col, new_col) {
                    modified_columns.push(name);
                }
            }
        }

        let has_structure_change = !dropped_columns.is_empty()
            || !modified_columns.is_empty()
            || Self::foreign_keys_changed(original, new);

        if has_structure_change {
            self.build_sqlite_recreate_table_sql(original, new)
        } else {
            self.build_sqlite_simple_alter_sql(original, new)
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
        crate::plugin::default_import_data_with_progress(
            self,
            connection,
            config,
            data,
            file_name,
            progress_tx,
        )
        .await
    }

    async fn export_data_with_progress(
        &self,
        connection: &dyn DbConnection,
        config: &ExportConfig,
        progress_tx: Option<ExportProgressSender>,
    ) -> Result<ExportResult> {
        crate::plugin::default_export_data_with_progress(self, connection, config, progress_tx)
            .await
    }
}

impl Default for SqlitePlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::DbConnection;
    use crate::plugin::DatabasePlugin;
    use crate::plugin_manifest::{DatabaseActionId, DatabaseFormKind};
    use crate::sqlite::SqliteDbConnection;
    use crate::types::{ColumnDefinition, IndexDefinition, TableDesign, TableOptions};
    use one_core::storage::{DatabaseType, DbConnectionConfig};

    fn create_plugin() -> SqlitePlugin {
        SqlitePlugin::new()
    }

    fn build_config(path: String) -> DbConnectionConfig {
        DbConnectionConfig {
            id: "sqlite-plugin-test".to_string(),
            name: "sqlite-plugin-test".to_string(),
            database_type: DatabaseType::SQLite,
            host: path,
            port: 0,
            workspace_id: None,
            username: String::new(),
            password: String::new(),
            database: None,
            service_name: None,
            sid: None,
            proxy: None,
            credential_reference: None,
            extra_params: Default::default(),
        }
    }

    async fn create_connection() -> (tempfile::TempDir, SqliteDbConnection) {
        let temp_dir = tempfile::tempdir().expect("temp dir should be created");
        let db_path = temp_dir.path().join("sqlite-plugin-test.db");
        let mut connection =
            SqliteDbConnection::new(build_config(db_path.to_string_lossy().to_string()));
        connection.connect().await.expect("sqlite should connect");
        (temp_dir, connection)
    }

    // ==================== 表展开懒加载 ====================

    fn table_node(table: &str) -> DbNode {
        let mut metadata = HashMap::new();
        metadata.insert("database".to_string(), "main".to_string());
        DbNode::new(
            format!("main:{table}"),
            table,
            DbNodeType::Table,
            "sqlite-plugin-test".to_string(),
            DatabaseType::SQLite,
        )
        .with_metadata(metadata)
    }

    fn folder_of<'a>(children: &'a [DbNode], ty: &DbNodeType) -> &'a DbNode {
        children
            .iter()
            .find(|child| &child.node_type == ty)
            .unwrap_or_else(|| panic!("folder {ty:?} should exist"))
    }

    /// 表展开只应查「字段」：索引 / 外键 / 触发器 / 检查约束必须留成空文件夹，
    /// 等用户点开才查。
    ///
    /// 这里刻意给表建了**非空**的索引与触发器、另建一张带 REFERENCES 的表，
    /// 否则「没查」与「查了但结果为空」无法区分 —— 实现被改回一次性全查时，
    /// 用例仍会通过，等于没测住。
    #[tokio::test]
    async fn load_table_children_defers_secondary_metadata_to_lazy_folders() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query("CREATE TABLE lazy_parent (id INTEGER PRIMARY KEY, label TEXT NOT NULL);")
            .await
            .expect("table creation should succeed");
        connection
            .query("CREATE INDEX idx_lazy_label ON lazy_parent(label);")
            .await
            .expect("index creation should succeed");
        connection
            .query("CREATE TRIGGER trg_lazy_parent AFTER INSERT ON lazy_parent BEGIN UPDATE lazy_parent SET label = label WHERE id = NEW.id; END;")
            .await
            .expect("trigger creation should succeed");
        connection
            .query("CREATE TABLE lazy_child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES lazy_parent(id));")
            .await
            .expect("child table creation should succeed");

        let plugin = create_plugin();
        let children = plugin
            .load_table_children(&connection, &table_node("lazy_parent"), "main:lazy_parent")
            .await
            .expect("table children should load");

        let types: Vec<DbNodeType> = children
            .iter()
            .map(|child| child.node_type.clone())
            .collect();
        assert_eq!(
            types,
            vec![
                DbNodeType::ColumnsFolder,
                DbNodeType::IndexesFolder,
                DbNodeType::ForeignKeysFolder,
                DbNodeType::TriggersFolder,
                DbNodeType::ChecksFolder,
            ],
            "表展开必须固定给出这 5 个文件夹，顺序稳定"
        );

        // 列是立即加载的：既有子项，也标记为已加载。
        let columns = folder_of(&children, &DbNodeType::ColumnsFolder);
        assert!(columns.children_loaded, "列应随表展开一起加载");
        assert_eq!(columns.children.len(), 2, "lazy_parent 有 id / label 两列");

        // 其余四类：未加载、无子项，且 metadata 足以支撑点开时的按需查询。
        for deferred in [
            DbNodeType::IndexesFolder,
            DbNodeType::ForeignKeysFolder,
            DbNodeType::TriggersFolder,
            DbNodeType::ChecksFolder,
        ] {
            let folder = folder_of(&children, &deferred);
            assert!(
                !folder.children_loaded,
                "{deferred:?} 应留待懒加载，不能被表展开顺带查掉"
            );
            assert!(
                folder.children.is_empty(),
                "{deferred:?} 在展开前不应预置子项"
            );
            assert_eq!(
                folder.get_table_name().as_deref(),
                Some("lazy_parent"),
                "{deferred:?} 必须带着表名，否则点开时查不到"
            );
            assert_eq!(
                folder.get_database_name().as_deref(),
                Some("main"),
                "{deferred:?} 必须带着库名，否则点开时查不到"
            );
        }

        // 有外键的表：外键同样不随表展开加载。
        let child_children = plugin
            .load_table_children(&connection, &table_node("lazy_child"), "main:lazy_child")
            .await
            .expect("child table children should load");
        let foreign_keys = folder_of(&child_children, &DbNodeType::ForeignKeysFolder);
        assert!(
            !foreign_keys.children_loaded && foreign_keys.children.is_empty(),
            "有外键的表展开时同样不应查外键"
        );
    }

    /// 懒加载路径必须真的取得到数据：点开索引文件夹应查到刚才建的索引。
    ///
    /// 只断言「展开表时索引为空」，一个永远返回空的实现也会通过；
    /// 这条把「延后查询」和「查询丢失」区分开。
    #[tokio::test]
    async fn expanding_indexes_folder_queries_indexes_on_demand() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query("CREATE TABLE lazy_indexed (id INTEGER PRIMARY KEY, label TEXT NOT NULL);")
            .await
            .expect("table creation should succeed");
        connection
            .query("CREATE INDEX idx_lazy_indexed_label ON lazy_indexed(label);")
            .await
            .expect("index creation should succeed");

        let plugin = create_plugin();
        let children = plugin
            .load_table_children(
                &connection,
                &table_node("lazy_indexed"),
                "main:lazy_indexed",
            )
            .await
            .expect("table children should load");
        let indexes_folder = folder_of(&children, &DbNodeType::IndexesFolder);
        assert!(
            indexes_folder.children.is_empty(),
            "展开表阶段不应已经带上索引"
        );

        let indexes = plugin
            .load_table_folder_children(&connection, indexes_folder, &indexes_folder.id)
            .await
            .expect("indexes should load on demand");

        assert_eq!(
            indexes
                .iter()
                .map(|index| index.name.as_str())
                .collect::<Vec<_>>(),
            vec!["idx_lazy_indexed_label"],
            "点开索引文件夹应查到真实索引"
        );
    }

    // ==================== Basic Plugin Info Tests ====================

    #[test]
    fn test_plugin_name() {
        let plugin = create_plugin();
        assert_eq!(plugin.name(), DatabaseType::SQLite);
    }

    #[test]
    fn test_quote_identifier() {
        let plugin = create_plugin();
        assert_eq!(plugin.quote_identifier("table_name"), "\"table_name\"");
        assert_eq!(plugin.quote_identifier("column"), "\"column\"");
        assert_eq!(plugin.quote_identifier("col\"umn"), "\"col\"\"umn\"");
    }

    #[test]
    fn test_capabilities() {
        let capabilities = create_plugin().capabilities();
        assert!(capabilities.supports_auto_increment);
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
    fn test_user_management_defaults_to_unsupported() {
        let plugin = create_plugin();
        let request = crate::plugin::DatabaseUserOperationRequest {
            user_name: "alice".to_string(),
            host: None,
            database: None,
            field_values: HashMap::new(),
        };

        assert_eq!(None, plugin.build_list_users_sql(None));
        assert_eq!(None, plugin.build_create_user_sql(&request));
        assert_eq!(None, plugin.build_modify_user_sql(&request));
        assert_eq!(None, plugin.build_drop_user_sql(&request));
        assert_eq!(None, plugin.build_user_privileges_sql(&request));
    }

    // ==================== DDL SQL Generation Tests ====================

    #[test]
    fn test_drop_table() {
        let plugin = create_plugin();
        let sql = plugin.drop_table("main", None, "users");
        assert!(sql.contains("DROP TABLE"));
        assert!(sql.contains("\"users\""));
    }

    #[test]
    fn test_truncate_table() {
        let plugin = create_plugin();
        let sql = plugin.truncate_table("main", "users");
        assert!(sql.contains("DELETE FROM"));
        assert!(sql.contains("\"users\""));
    }

    #[test]
    fn test_rename_table() {
        let plugin = create_plugin();
        let sql = plugin.rename_table("main", "old_name", "new_name");
        assert!(sql.contains("ALTER TABLE"));
        assert!(sql.contains("RENAME TO"));
        assert!(sql.contains("\"old_name\""));
        assert!(sql.contains("\"new_name\""));
    }

    #[tokio::test]
    async fn export_table_create_sql_includes_explicit_indexes() {
        let (_temp_dir, mut connection) = create_connection().await;
        connection
            .query(
                "CREATE TABLE parent (
                    tenant_id INTEGER NOT NULL,
                    id INTEGER NOT NULL,
                    PRIMARY KEY (tenant_id, id)
                );",
            )
            .await
            .expect("parent table creation should succeed");
        connection
            .query(
                "CREATE TABLE child (
                    tenant_id INTEGER NOT NULL,
                    id INTEGER NOT NULL,
                    email TEXT NOT NULL,
                    score INTEGER CHECK (score >= 0),
                    PRIMARY KEY (tenant_id, id),
                    FOREIGN KEY (tenant_id, id) REFERENCES parent (tenant_id, id)
                );",
            )
            .await
            .expect("child table creation should succeed");
        connection
            .query("CREATE UNIQUE INDEX idx_child_email ON child (email);")
            .await
            .expect("unique index creation should succeed");
        connection
            .query("CREATE INDEX idx_child_score ON child (score);")
            .await
            .expect("secondary index creation should succeed");

        let ddl = create_plugin()
            .export_table_create_sql(&connection, "main", None, "child")
            .await
            .expect("table DDL export should succeed");

        assert!(ddl.contains("PRIMARY KEY (tenant_id, id)"));
        assert!(ddl.contains("FOREIGN KEY (tenant_id, id)"));
        assert!(ddl.contains("CHECK (score >= 0)"));
        assert!(ddl.contains("CREATE UNIQUE INDEX idx_child_email"));
        assert!(ddl.contains("CREATE INDEX idx_child_score"));
        assert!(
            !ddl.contains("sqlite_autoindex"),
            "implicit SQLite indexes must not be exported"
        );

        let first_index_offset = ddl
            .find("CREATE ")
            .and_then(|table_offset| {
                ddl[table_offset + "CREATE ".len()..]
                    .find("CREATE ")
                    .map(|offset| table_offset + "CREATE ".len() + offset)
            })
            .expect("export should contain table and index statements");
        assert!(
            ddl[..first_index_offset].trim_end().ends_with(';'),
            "table and index DDL must be separated by a semicolon: {ddl}"
        );

        connection
            .disconnect()
            .await
            .expect("sqlite should disconnect");
    }

    #[tokio::test]
    async fn list_foreign_keys_groups_composite_constraints() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query(
                "CREATE TABLE parent (
                    tenant_id INTEGER NOT NULL,
                    id INTEGER NOT NULL,
                    PRIMARY KEY (tenant_id, id)
                );",
            )
            .await
            .expect("parent table creation should succeed");
        connection
            .query(
                "CREATE TABLE child (
                    tenant_id INTEGER NOT NULL,
                    id INTEGER NOT NULL,
                    parent_id INTEGER NOT NULL,
                    PRIMARY KEY (tenant_id, id),
                    CONSTRAINT fk_child_parent FOREIGN KEY (tenant_id, parent_id)
                        REFERENCES parent (tenant_id, id) ON DELETE CASCADE
                );",
            )
            .await
            .expect("child table creation should succeed");

        let foreign_keys = create_plugin()
            .list_foreign_keys(&connection, "main", None, "child")
            .await
            .expect("foreign key listing should succeed");

        assert_eq!(foreign_keys.len(), 1);
        assert_eq!(foreign_keys[0].columns, vec!["tenant_id", "parent_id"]);
        assert_eq!(foreign_keys[0].ref_table, "parent");
        assert_eq!(foreign_keys[0].ref_columns, vec!["tenant_id", "id"]);
        assert_eq!(foreign_keys[0].on_delete, "CASCADE");
        assert_eq!(foreign_keys[0].on_update, "NO ACTION");
        assert!(foreign_keys[0].ref_schema.is_none());
    }

    #[tokio::test]
    async fn list_foreign_keys_fills_implicit_referenced_columns() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query("CREATE TABLE parent (id INTEGER PRIMARY KEY);")
            .await
            .expect("parent table creation should succeed");
        connection
            .query(
                "CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent);",
            )
            .await
            .expect("child table creation should succeed");

        let foreign_keys = create_plugin()
            .list_foreign_keys(&connection, "main", None, "child")
            .await
            .expect("foreign key listing should succeed");

        assert_eq!(foreign_keys.len(), 1);
        assert_eq!(foreign_keys[0].columns, vec!["parent_id"]);
        // `to` 列为 NULL 时回填同位置的 `from` 列，保证与 columns 等长。
        assert_eq!(foreign_keys[0].ref_columns, vec!["parent_id"]);
        assert_eq!(foreign_keys[0].ref_table, "parent");
    }

    #[tokio::test]
    async fn export_ordering_places_referenced_tables_first() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query("CREATE TABLE parent (id INTEGER PRIMARY KEY);")
            .await
            .expect("parent table creation should succeed");
        connection
            .query(
                "CREATE TABLE child (
                    id INTEGER PRIMARY KEY,
                    parent_id INTEGER REFERENCES parent (id)
                );",
            )
            .await
            .expect("child table creation should succeed");

        let plugin = create_plugin();
        let tables = vec!["child".to_string(), "parent".to_string()];
        let ordered = crate::import_export::formats::sql_table_order::order_tables_by_foreign_keys(
            &plugin,
            &connection,
            "main",
            None,
            &tables,
        )
        .await;

        assert_eq!(ordered, vec!["parent".to_string(), "child".to_string()]);
    }

    #[tokio::test]
    async fn list_columns_marks_all_composite_primary_key_columns() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query(
                "CREATE TABLE datapoints (
                    device_id INTEGER NOT NULL,
                    tag_id INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    value REAL,
                    PRIMARY KEY (device_id, tag_id, ts)
                ) WITHOUT ROWID;",
            )
            .await
            .expect("WITHOUT ROWID composite-key table creation should succeed");

        let columns = create_plugin()
            .list_columns(&connection, "main", None, "datapoints")
            .await
            .expect("column listing should succeed");

        let pk_flags: Vec<(&str, bool)> = columns
            .iter()
            .map(|col| (col.name.as_str(), col.is_primary_key))
            .collect();
        assert_eq!(
            pk_flags,
            vec![
                ("device_id", true),
                ("tag_id", true),
                ("ts", true),
                ("value", false),
            ],
            "PRAGMA table_info 的 pk 是联合主键 1-based 序号，全部主键列都应被标记"
        );
    }

    #[tokio::test]
    async fn list_columns_marks_rowid_alias_only_for_single_integer_pk() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query(
                "CREATE TABLE rowid_alias (\n\
                    id INTEGER PRIMARY KEY,\n\
                    label TEXT NOT NULL\n\
                );",
            )
            .await
            .expect("rowid 别名表创建应成功");
        // `INT` 不是 `INTEGER`，构不成 rowid 别名；联合主键同理。
        connection
            .query(
                "CREATE TABLE declared_int (\n\
                    id INT PRIMARY KEY,\n\
                    label TEXT NOT NULL\n\
                );",
            )
            .await
            .expect("INT 声明表创建应成功");

        let plugin = create_plugin();
        let alias_columns = plugin
            .list_columns(&connection, "main", None, "rowid_alias")
            .await
            .expect("column listing should succeed");
        assert_eq!(
            alias_columns
                .iter()
                .map(|col| (col.name.as_str(), col.is_auto_increment))
                .collect::<Vec<_>>(),
            vec![("id", true), ("label", false)],
            "单列 INTEGER 主键是 rowid 别名，插入时自动取值"
        );

        let int_columns = plugin
            .list_columns(&connection, "main", None, "declared_int")
            .await
            .expect("column listing should succeed");
        assert!(
            int_columns.iter().all(|col| !col.is_auto_increment),
            "声明成 INT 的主键不是 rowid 别名"
        );
    }

    #[test]
    fn test_build_create_table_sql_composite_pk_not_autoincrement() {
        let plugin = create_plugin();
        // 表设计器从元数据重建 design：联合主键三列，无自增。
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "datapoints".to_string(),
            columns: vec![
                ColumnDefinition::new("device_id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("tag_id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("ts")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("value").data_type("REAL"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);

        assert!(
            !sql.contains("AUTOINCREMENT"),
            "联合主键不应渲染 AUTOINCREMENT: {sql}"
        );
        assert!(
            sql.contains("PRIMARY KEY (\"device_id\", \"tag_id\", \"ts\")"),
            "联合主键应完整出现在表级约束: {sql}"
        );
    }

    #[test]
    fn test_build_create_table_sql_single_autoincrement_pk_no_duplicate_pk() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .primary_key(true)
                    .auto_increment(true),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);

        assert!(
            sql.contains("PRIMARY KEY AUTOINCREMENT"),
            "单列自增主键应内联在列定义中: {sql}"
        );
        assert_eq!(
            sql.matches("PRIMARY KEY").count(),
            1,
            "主键只应声明一次，否则 SQLite 报 more than one primary key: {sql}"
        );
    }

    #[test]
    fn test_build_backup_table_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_backup_table_sql("main", None, "orders", "orders_bak");
        assert_eq!(
            sql,
            "CREATE TABLE \"orders_bak\" AS SELECT * FROM \"orders\";"
        );
    }

    #[test]
    fn test_drop_view() {
        let plugin = create_plugin();
        let sql = plugin.drop_view("main", "my_view");
        assert!(sql.contains("DROP VIEW"));
        assert!(sql.contains("\"my_view\""));
    }

    #[test]
    fn test_drop_table_escapes_identifier() {
        let plugin = create_plugin();
        let sql = plugin.drop_table("main", None, "weird\"table");
        assert_eq!(sql, "DROP TABLE IF EXISTS \"weird\"\"table\"");
    }

    #[test]
    fn test_drop_view_escapes_identifier() {
        let plugin = create_plugin();
        let sql = plugin.drop_view("main", "my\"view");
        assert_eq!(sql, "DROP VIEW IF EXISTS \"my\"\"view\"");
    }

    // ==================== Database Operations Tests ====================

    #[test]
    fn test_build_create_database_sql() {
        let plugin = create_plugin();
        let request = crate::plugin::DatabaseOperationRequest {
            database_name: "test.db".to_string(),
            field_values: HashMap::new(),
        };

        let sql = plugin.build_create_database_sql(&request);
        assert!(sql.contains("--"));
    }

    #[test]
    fn test_build_drop_database_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_drop_database_sql("test.db");
        assert!(sql.contains("--"));
    }

    // ==================== Column Definition Tests ====================

    #[test]
    fn test_build_column_def_simple() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("id")
            .data_type("INTEGER")
            .nullable(false)
            .primary_key(true);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("\"id\""));
        assert!(def.contains("INTEGER"));
        assert!(def.contains("NOT NULL"));
    }

    #[test]
    fn test_build_column_def_text() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("name")
            .data_type("TEXT")
            .nullable(true);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("\"name\""));
        assert!(def.contains("TEXT"));
        assert!(!def.contains("NOT NULL"));
    }

    #[test]
    fn test_build_column_def_with_default() {
        let plugin = create_plugin();
        let mut col = ColumnDefinition::new("status")
            .data_type("INTEGER")
            .default_value("0");
        col.is_nullable = false;

        let def = plugin.build_column_def(&col);
        assert!(def.contains("DEFAULT 0"));
        assert!(def.contains("NOT NULL"));
    }

    // ==================== CREATE TABLE Tests ====================

    #[test]
    fn test_build_create_table_sql_simple() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("name").data_type("TEXT"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);
        assert!(sql.contains("CREATE TABLE \"users\""));
        assert!(sql.contains("\"id\""));
        assert!(sql.contains("INTEGER"));
        assert!(sql.contains("\"name\""));
        assert!(sql.contains("TEXT"));
        assert!(sql.contains("PRIMARY KEY"));
    }

    #[test]
    fn test_build_create_table_sql_with_indexes() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "orders".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INTEGER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("user_id")
                    .data_type("INTEGER")
                    .nullable(false),
                ColumnDefinition::new("email").data_type("TEXT"),
            ],
            indexes: vec![
                IndexDefinition::new("idx_user_id")
                    .columns(vec!["user_id".to_string()])
                    .unique(false),
                IndexDefinition::new("idx_email")
                    .columns(vec!["email".to_string()])
                    .unique(true),
            ],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);
        assert!(sql.contains("INDEX \"idx_user_id\""));
        assert!(sql.contains("UNIQUE INDEX \"idx_email\""));
    }

    #[test]
    fn test_build_create_table_sql_with_foreign_keys() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "main".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("order_id").data_type("INTEGER"),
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

    // ==================== ALTER TABLE Tests ====================

    #[test]
    fn test_build_alter_table_sql_add_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("id").data_type("INTEGER")],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("email").data_type("TEXT"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("ADD COLUMN"));
        assert!(sql.contains("\"email\""));
    }

    #[test]
    fn test_build_alter_table_sql_drop_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("old_column").data_type("TEXT"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("id").data_type("INTEGER")],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("create table"));
        assert!(sql.contains("_dg_tmp"));
        assert!(sql.contains("drop table"));
        assert!(sql.contains("rename to"));
    }

    #[test]
    fn test_build_alter_table_sql_modify_column_recreate() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("name").data_type("TEXT").length(50)],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("name").data_type("TEXT").length(100)],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("create table"));
        assert!(sql.contains("_dg_tmp"));
    }

    #[test]
    fn test_build_alter_table_sql_recreate_preserves_foreign_keys() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("order_id").data_type("INTEGER"),
                ColumnDefinition::new("legacy").data_type("TEXT"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };
        let new = TableDesign {
            database_name: "main".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("order_id").data_type("INTEGER"),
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

        let sql = plugin.build_alter_table_sql(&original, &new);

        assert!(sql.contains("create table \"order_items_dg_tmp\""));
        assert!(sql.contains(
            "CONSTRAINT \"fk_order_items_order\" FOREIGN KEY (\"order_id\") REFERENCES \"orders\" (\"id\") ON DELETE CASCADE ON UPDATE NO ACTION"
        ));
    }

    #[test]
    fn test_build_alter_table_sql_reorder_columns_no_changes() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INTEGER"),
                ColumnDefinition::new("name").data_type("TEXT"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "main".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name").data_type("TEXT"),
                ColumnDefinition::new("id").data_type("INTEGER"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert_eq!(sql, "-- No changes detected");
    }

    // ==================== Data Types Tests ====================

    #[test]
    fn test_get_data_types() {
        let plugin = create_plugin();
        let types = plugin.get_data_types();

        assert!(!types.is_empty());
        assert!(types.iter().any(|t| t.0 == "INTEGER"));
        assert!(types.iter().any(|t| t.0 == "TEXT"));
        assert!(types.iter().any(|t| t.0 == "REAL"));
        assert!(types.iter().any(|t| t.0 == "BLOB"));
    }

    // ==================== Completion Info Tests ====================

    #[test]
    fn test_get_completion_info() {
        let plugin = create_plugin();
        let info = plugin.get_completion_info();

        assert!(!info.keywords.is_empty());
        assert!(!info.functions.is_empty());
        assert!(!info.data_types.is_empty());
        assert!(!info.snippets.is_empty());
    }

    #[test]
    fn view_definition_reads_sqlite_master_with_escaped_view_name() {
        assert_eq!(
            "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = 'v''1'",
            SqlitePlugin::view_definition_sql("v'1")
        );
        assert!(create_plugin().supports_view_definition());
    }

    #[tokio::test]
    async fn view_definition_returns_the_stored_create_view_statement() {
        let (_temp_dir, connection) = create_connection().await;
        connection
            .query("CREATE VIEW active_users AS SELECT 1 AS id;")
            .await
            .expect("view creation should succeed");

        let sql = create_plugin()
            .view_definition(&connection, "main", None, "active_users", false)
            .await
            .expect("view definition should load");

        assert_eq!("CREATE VIEW active_users AS SELECT 1 AS id", sql);
    }
}
