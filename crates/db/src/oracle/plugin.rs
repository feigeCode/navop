use std::collections::HashMap;

use std::sync::LazyLock;

use crate::types::ObjectViewColumn as Column;
use anyhow::Result;
use chrono::{DateTime, FixedOffset};
use one_core::storage::{DatabaseType, DbConnectionConfig};
use rust_i18n::t;

use crate::QueryResult;
use crate::connection::{DbConnection, DbError};
use crate::executor::SqlResult;
use crate::import_export::{
    ExportConfig, ExportProgressSender, ExportResult, ImportAtomicity, ImportConfig,
    ImportProgressSender, ImportResult,
};
use crate::manifest_helpers::{
    DatabaseActionDescriptorExt, action, action_with_scope, field, option,
    schema_preference_fields, ssh_auth_options, ssh_auth_rules, ssh_enabled_rules, ssh_field,
    ssh_number_field, ssh_password_field, tab, yes_no_options,
};
use crate::oracle::connection::OracleDbConnection;
use crate::plugin::{
    DatabasePlugin, DatabaseUserOperationRequest, PaginatedQuery, SqlCompletionInfo,
    parse_table_data_total_count,
};
use crate::plugin_manifest::{
    DatabaseActionId, DatabaseActionManifest, DatabaseActionPlacement, DatabaseActionToolbarScope,
    DatabaseCapabilities, DatabaseFormFieldType, DatabaseFormKind, DatabaseFormManifest,
    DatabaseUiCapabilities, DatabaseUiManifest,
};
use crate::schema_preferences::{SchemaFilterProfile, filter_schemas};
use crate::types::*;

/// Oracle data types (name, description)
pub const ORACLE_DATA_TYPES: &[(&str, &str)] = &[
    ("NUMBER", "Numeric (default precision)"),
    ("VARCHAR2", "Variable-length string"),
    ("NVARCHAR2", "Unicode variable-length string"),
    ("CHAR", "Fixed-length string"),
    ("NCHAR", "Unicode fixed-length string"),
    ("CLOB", "Character large object"),
    ("NCLOB", "Unicode character large object"),
    ("BLOB", "Binary large object"),
    ("BFILE", "External binary file"),
    ("DATE", "Date and time"),
    ("TIMESTAMP", "Timestamp"),
    ("TIMESTAMP WITH TIME ZONE", "Timestamp with timezone"),
    (
        "TIMESTAMP WITH LOCAL TIME ZONE",
        "Timestamp with local timezone",
    ),
    ("INTERVAL YEAR TO MONTH", "Year-month interval"),
    ("INTERVAL DAY TO SECOND", "Day-second interval"),
    ("RAW", "Raw binary data"),
    ("LONG RAW", "Long raw binary (deprecated)"),
    ("ROWID", "Row identifier"),
    ("UROWID", "Universal row identifier"),
    ("XMLTYPE", "XML data"),
    ("JSON", "JSON data (21c+)"),
    ("BOOLEAN", "Boolean (23c+)"),
    ("BINARY_FLOAT", "32-bit floating point"),
    ("BINARY_DOUBLE", "64-bit floating point"),
];

pub struct OraclePlugin;

static ORACLE_UI_MANIFEST: LazyLock<DatabaseUiManifest> = LazyLock::new(build_oracle_ui_manifest);
const ORACLE_SQL_LITERAL_CHUNK_BYTES: usize = 3000;
const ORACLE_DATE_FORMAT: &str = "YYYY-MM-DD";
const ORACLE_DATETIME_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS";
const ORACLE_DATETIME_FRACTION_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS.FF6";
const ORACLE_DATETIME_TZ_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS TZH:TZM";
const ORACLE_DATETIME_TZ_FRACTION_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS.FF6 TZH:TZM";
const ORACLE_PAGINATION_ROWNUM_COLUMN: &str = "__navop_pagination_rownum__";

impl OraclePlugin {
    pub fn new() -> Self {
        Self
    }

    fn sql_literal(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn normalize_export_ddl(sql: &str) -> Option<String> {
        let sql = sql.trim().trim_end_matches(';').trim_end();
        (!sql.is_empty()).then(|| sql.to_string())
    }

    fn view_definition_sql(schema: Option<&str>, view: &str, materialized: bool) -> String {
        let object_type = if materialized {
            "MATERIALIZED_VIEW"
        } else {
            "VIEW"
        };
        let view = Self::sql_literal(view);
        match schema.map(str::trim).filter(|schema| !schema.is_empty()) {
            Some(owner) => format!(
                "SELECT DBMS_METADATA.GET_DDL('{}', {}, {}) FROM DUAL",
                object_type,
                view,
                Self::sql_literal(owner)
            ),
            None => format!(
                "SELECT DBMS_METADATA.GET_DDL('{}', {}) FROM DUAL",
                object_type, view
            ),
        }
    }

    // 导出 DDL 加载器整体消费多列行数据（表/列注释、索引 DDL），由调用方按
    // 列索引解析；此处的 legacy `rows` 投影属于“整体交给定义加载器”的例外，
    // 逐格迁移到 metadata_read 改动过大，暂保留。
    async fn export_query_rows(
        connection: &dyn DbConnection,
        query: &str,
        context: &str,
    ) -> Result<Vec<Vec<Option<String>>>> {
        match connection.query(query).await {
            Ok(SqlResult::Query(result)) => Ok(result.rows),
            Ok(SqlResult::Exec(_)) => {
                Err(anyhow::anyhow!("{context} returned an execution result"))
            }
            Ok(SqlResult::Error(error)) => {
                Err(anyhow::anyhow!("{context} failed: {}", error.message))
            }
            Err(error) => Err(anyhow::anyhow!("{context} failed: {error}")),
        }
    }

    fn comment_literal(comment: &str) -> String {
        format!("'{}'", comment.replace('\'', "''"))
    }

    fn table_comment_sql(&self, table_name: &str, comment: &str) -> String {
        format!(
            "COMMENT ON TABLE {} IS {};",
            self.quote_identifier(table_name),
            Self::comment_literal(comment)
        )
    }

    fn column_comment_sql(&self, table_name: &str, column_name: &str, comment: &str) -> String {
        format!(
            "COMMENT ON COLUMN {}.{} IS {};",
            self.quote_identifier(table_name),
            self.quote_identifier(column_name),
            Self::comment_literal(comment)
        )
    }

    fn design_comment_sql(&self, design: &TableDesign) -> Vec<String> {
        let mut statements = Vec::new();
        if !design.options.comment.is_empty() {
            statements.push(self.table_comment_sql(&design.table_name, &design.options.comment));
        }
        statements.extend(
            design
                .columns
                .iter()
                .filter(|column| !column.comment.is_empty())
                .map(|column| {
                    self.column_comment_sql(&design.table_name, &column.name, &column.comment)
                }),
        );
        statements
    }

    fn foreign_key_delete_action_sql(action: &str) -> Option<String> {
        let action = action
            .trim()
            .split_whitespace()
            .map(str::to_ascii_uppercase)
            .collect::<Vec<_>>()
            .join(" ");
        match action.as_str() {
            "CASCADE" | "SET NULL" => Some(action),
            _ => None,
        }
    }

    fn table_change_value_expr(
        &self,
        value: &TableCellValue,
        column: Option<&ColumnInfo>,
    ) -> String {
        let value = match value {
            TableCellValue::Null => return "NULL".to_string(),
            TableCellValue::Binary(bytes) => return self.format_binary_literal(bytes),
            TableCellValue::Text(value) => value,
        };
        if value.is_empty() {
            return "NULL".to_string();
        }

        if let Some(expr) = crate::sql_literal::format_special_table_value_for_database(
            &DatabaseType::Oracle,
            value,
            column,
        ) {
            return expr;
        }

        if let Some(expr) = oracle_temporal_value_expr(value, column) {
            return expr;
        }

        if is_oracle_lob_column(column) {
            return oracle_lob_literal_expr(value, column);
        }

        if escaped_sql_literal_len(value) > ORACLE_SQL_LITERAL_CHUNK_BYTES {
            return oracle_chunked_string_literal_expr(value);
        }

        oracle_string_literal(value)
    }

    fn build_oracle_table_change_sql(
        &self,
        request: &TableSaveRequest,
        change: &TableRowChange,
    ) -> Option<String> {
        match change {
            TableRowChange::Added { .. } => self.build_oracle_added_sql(request, change),
            TableRowChange::Updated { .. } => self.build_oracle_updated_sql(request, change),
            TableRowChange::Deleted { .. } => self.build_oracle_deleted_sql(request, change),
        }
    }

    fn oracle_table_ident(&self, request: &TableSaveRequest) -> String {
        self.format_table_reference(&request.database, request.schema.as_deref(), &request.table)
    }

    fn build_oracle_added_sql(
        &self,
        request: &TableSaveRequest,
        change: &TableRowChange,
    ) -> Option<String> {
        let TableRowChange::Added { data } = change else {
            return None;
        };
        if data.is_empty() {
            return None;
        }

        let columns: Vec<String> = request
            .columns
            .iter()
            .map(|column| self.quote_identifier(&column.name))
            .collect();
        let values: Vec<String> = data
            .iter()
            .enumerate()
            .map(|(ix, value)| self.table_change_value_expr(value, request.columns.get(ix)))
            .collect();

        Some(format!(
            "INSERT INTO {} ({}) VALUES ({})",
            self.oracle_table_ident(request),
            columns.join(", "),
            values.join(", ")
        ))
    }

    fn build_oracle_updated_sql(
        &self,
        request: &TableSaveRequest,
        change: &TableRowChange,
    ) -> Option<String> {
        let TableRowChange::Updated {
            original_data,
            changes,
            rowid,
        } = change
        else {
            return None;
        };
        if changes.is_empty() {
            return None;
        }

        let set_clause = self.oracle_update_set_clause(request, changes);
        if let Some(rid) = rowid {
            return Some(format!(
                "UPDATE {} SET {} WHERE {} = {}",
                self.oracle_table_ident(request),
                set_clause.join(", "),
                self.rowid_column_name(),
                oracle_string_literal(rid)
            ));
        }

        let (where_clause, limit_clause) =
            self.build_where_and_limit_clause(request, original_data);
        Some(format!(
            "UPDATE {} SET {}{}{}{}",
            self.oracle_table_ident(request),
            set_clause.join(", "),
            if where_clause.is_empty() {
                ""
            } else {
                " WHERE "
            },
            where_clause,
            limit_clause
        ))
    }

    fn oracle_update_set_clause(
        &self,
        request: &TableSaveRequest,
        changes: &[TableCellChange],
    ) -> Vec<String> {
        changes
            .iter()
            .map(|change| {
                let column_name = self.oracle_change_column_name(request, change);
                let ident = self.quote_identifier(&column_name);
                let value = self.table_change_value_expr(
                    &change.new_value,
                    request.columns.get(change.column_index),
                );
                format!("{} = {}", ident, value)
            })
            .collect()
    }

    fn oracle_change_column_name(
        &self,
        request: &TableSaveRequest,
        change: &TableCellChange,
    ) -> String {
        if !change.column_name.is_empty() {
            return change.column_name.clone();
        }

        request
            .columns
            .get(change.column_index)
            .map(|column| column.name.clone())
            .unwrap_or_default()
    }

    fn build_oracle_deleted_sql(
        &self,
        request: &TableSaveRequest,
        change: &TableRowChange,
    ) -> Option<String> {
        let TableRowChange::Deleted {
            original_data,
            rowid,
        } = change
        else {
            return None;
        };

        if let Some(rid) = rowid {
            return Some(format!(
                "DELETE FROM {} WHERE {} = {}",
                self.oracle_table_ident(request),
                self.rowid_column_name(),
                oracle_string_literal(rid)
            ));
        }

        let (where_clause, limit_clause) =
            self.build_where_and_limit_clause(request, original_data);
        Some(format!(
            "DELETE FROM {}{}{}{}",
            self.oracle_table_ident(request),
            if where_clause.is_empty() {
                ""
            } else {
                " WHERE "
            },
            where_clause,
            limit_clause
        ))
    }

    /// 查出表内 identity 列名。
    ///
    /// `all_tab_identity_cols` 是 Oracle 12c 才有的字典视图，查询在 11g 会报错；
    /// 这里容许失败（记日志后当没有 identity 列），不能因为自增元数据把整个列清单弄挂。
    async fn identity_columns(
        &self,
        connection: &dyn DbConnection,
        owner: &str,
        table: &str,
    ) -> Vec<String> {
        let sql = format!(
            "SELECT column_name FROM all_tab_identity_cols \
             WHERE owner = '{}' AND table_name = '{}'",
            owner.replace("'", "''"),
            table.replace("'", "''")
        );
        let Ok(SqlResult::Query(result)) = connection.query(&sql).await else {
            tracing::debug!(
                owner = %owner,
                table = %table,
                "Oracle identity columns unavailable; treating table as having none"
            );
            return Vec::new();
        };
        (0..result.rows.len())
            .filter_map(|row_index| {
                crate::metadata_read::metadata_text(&result, row_index, 0, "utf8mb4")
                    .ok()
                    .flatten()
            })
            .collect()
    }
}

fn is_oracle_lob_column(column: Option<&ColumnInfo>) -> bool {
    column
        .map(|column| {
            let data_type = column.data_type.to_ascii_uppercase();
            data_type.contains("CLOB") || data_type.contains("NCLOB")
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
enum OracleTemporalKind {
    Date,
    Timestamp,
    TimestampTz,
}

fn oracle_temporal_value_expr(value: &str, column: Option<&ColumnInfo>) -> Option<String> {
    let kind = oracle_temporal_kind(column)?;
    let value = normalize_oracle_temporal_value(value);
    let has_time = value.contains(':');
    let has_fraction = value.contains('.');
    let has_timezone = oracle_temporal_has_timezone(&value);

    match kind {
        OracleTemporalKind::Date if has_timezone => Some(format!(
            "CAST({} AS DATE)",
            oracle_timestamp_tz_expr(&value)
        )),
        OracleTemporalKind::Date if has_fraction => {
            Some(format!("CAST({} AS DATE)", oracle_timestamp_expr(&value)))
        }
        OracleTemporalKind::Date if has_time => Some(oracle_date_expr(&value, true)),
        OracleTemporalKind::Date => Some(oracle_date_expr(&value, false)),
        OracleTemporalKind::Timestamp if has_timezone => Some(format!(
            "CAST({} AS TIMESTAMP)",
            oracle_timestamp_tz_expr(&value)
        )),
        OracleTemporalKind::Timestamp => Some(oracle_timestamp_expr(&value)),
        OracleTemporalKind::TimestampTz if has_timezone => Some(oracle_timestamp_tz_expr(&value)),
        OracleTemporalKind::TimestampTz => Some(oracle_timestamp_expr(&value)),
    }
}

fn oracle_temporal_kind(column: Option<&ColumnInfo>) -> Option<OracleTemporalKind> {
    let data_type = column?.data_type.to_ascii_uppercase();
    if data_type.contains("TIMESTAMP WITH TIME ZONE")
        || data_type.contains("TIMESTAMP WITH LOCAL TIME ZONE")
    {
        return Some(OracleTemporalKind::TimestampTz);
    }
    if data_type.contains("TIMESTAMP") {
        return Some(OracleTemporalKind::Timestamp);
    }
    if data_type.trim() == "DATE" {
        return Some(OracleTemporalKind::Date);
    }
    None
}

fn normalize_oracle_temporal_value(value: &str) -> String {
    let trimmed = value.trim();
    if let Ok(datetime) = DateTime::parse_from_rfc3339(trimmed) {
        return format_oracle_offset_datetime(datetime);
    }

    let normalized = trimmed.replace('T', " ");
    match normalized.strip_suffix('Z') {
        Some(prefix) => format!("{} +00:00", prefix.trim_end()),
        None => normalized,
    }
}

fn format_oracle_offset_datetime(value: DateTime<FixedOffset>) -> String {
    let micros = value.timestamp_subsec_micros();
    let datetime = if micros == 0 {
        value.format("%Y-%m-%d %H:%M:%S").to_string()
    } else {
        format!("{}.{:06}", value.format("%Y-%m-%d %H:%M:%S"), micros)
    };
    format!("{} {}", datetime, value.format("%:z"))
}

fn oracle_temporal_has_timezone(value: &str) -> bool {
    let value = value.trim();
    if value.ends_with('Z') {
        return true;
    }
    if value.len() < 6 {
        return false;
    }
    let Some(suffix) = value.get(value.len().saturating_sub(6)..) else {
        return false;
    };
    let mut chars = suffix.chars();
    matches!(chars.next(), Some('+') | Some('-'))
        && chars.nth(2) == Some(':')
        && suffix[1..3].chars().all(|ch| ch.is_ascii_digit())
        && suffix[4..6].chars().all(|ch| ch.is_ascii_digit())
}

fn oracle_date_expr(value: &str, has_time: bool) -> String {
    let format = if has_time {
        ORACLE_DATETIME_FORMAT
    } else {
        ORACLE_DATE_FORMAT
    };
    format!(
        "TO_DATE({}, {})",
        oracle_string_literal(value),
        oracle_string_literal(format)
    )
}

fn oracle_timestamp_expr(value: &str) -> String {
    let format = oracle_timestamp_format(value);
    format!(
        "TO_TIMESTAMP({}, {})",
        oracle_string_literal(value),
        oracle_string_literal(format)
    )
}

fn oracle_timestamp_tz_expr(value: &str) -> String {
    let format = if value.contains('.') {
        ORACLE_DATETIME_TZ_FRACTION_FORMAT
    } else {
        ORACLE_DATETIME_TZ_FORMAT
    };
    format!(
        "TO_TIMESTAMP_TZ({}, {})",
        oracle_string_literal(value),
        oracle_string_literal(format)
    )
}

fn oracle_timestamp_format(value: &str) -> &'static str {
    if value.contains('.') {
        ORACLE_DATETIME_FRACTION_FORMAT
    } else if value.contains(':') {
        ORACLE_DATETIME_FORMAT
    } else {
        ORACLE_DATE_FORMAT
    }
}

fn escaped_sql_literal_len(value: &str) -> usize {
    value
        .chars()
        .map(|ch| if ch == '\'' { 2 } else { ch.len_utf8() })
        .sum()
}

fn oracle_lob_literal_expr(value: &str, column: Option<&ColumnInfo>) -> String {
    let chunks = split_oracle_literal_chunks(value, ORACLE_SQL_LITERAL_CHUNK_BYTES);
    let constructor = if column
        .map(|column| column.data_type.to_ascii_uppercase().contains("NCLOB"))
        .unwrap_or(false)
    {
        "TO_NCLOB"
    } else {
        "TO_CLOB"
    };

    chunks
        .into_iter()
        .map(|chunk| format!("{}({})", constructor, oracle_string_literal(&chunk)))
        .collect::<Vec<_>>()
        .join(" || ")
}

fn oracle_chunked_string_literal_expr(value: &str) -> String {
    split_oracle_literal_chunks(value, ORACLE_SQL_LITERAL_CHUNK_BYTES)
        .into_iter()
        .map(|chunk| oracle_string_literal(&chunk))
        .collect::<Vec<_>>()
        .join(" || ")
}

fn oracle_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn split_oracle_literal_chunks(value: &str, max_escaped_bytes: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0;

    for ch in value.chars() {
        let escaped_len = if ch == '\'' { 2 } else { ch.len_utf8() };
        if current_len + escaped_len > max_escaped_bytes && !current.is_empty() {
            chunks.push(current);
            current = String::new();
            current_len = 0;
        }
        current.push(ch);
        current_len += escaped_len;
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    chunks
}

fn build_oracle_ui_manifest() -> DatabaseUiManifest {
    let mut forms = vec![
        oracle_connection_form(),
        oracle_database_form(false),
        oracle_database_form(true),
    ];
    forms.extend(oracle_user_forms());

    DatabaseUiManifest {
        capabilities: DatabaseUiCapabilities {
            uses_schema_as_database: true,
            supports_multi_row_values: false,
            supports_users: true,
            supports_user_create: true,
            supports_user_edit: true,
            supports_user_delete: true,
            supports_user_privileges: true,
            supports_sequences: true,
            supports_functions: true,
            supports_procedures: true,
            supports_triggers: true,
            supports_tablespace: true,
            ..DatabaseUiCapabilities::default()
        },
        forms,
        actions: oracle_action_manifest(),
        ..DatabaseUiManifest::default()
    }
}

fn oracle_quoted_password(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn oracle_user_password(request: &DatabaseUserOperationRequest) -> &str {
    request
        .field_values
        .get("password")
        .map(String::as_str)
        .filter(|password| !password.is_empty())
        .unwrap_or("change_me")
}

fn oracle_user_role(request: &DatabaseUserOperationRequest) -> &str {
    match request.field_values.get("role").map(String::as_str) {
        Some("CONNECT") => "CONNECT",
        Some("RESOURCE") => "RESOURCE",
        Some("DBA") => "DBA",
        _ => "CONNECT",
    }
}

fn oracle_user_forms() -> Vec<DatabaseFormManifest> {
    vec![
        oracle_user_form(DatabaseFormKind::CreateUser, true, false),
        oracle_user_form(DatabaseFormKind::EditUser, true, false),
        oracle_user_form(DatabaseFormKind::DeleteUser, false, false),
        oracle_user_form(DatabaseFormKind::UserPrivileges, false, true),
    ]
}

fn oracle_user_form(
    kind: DatabaseFormKind,
    include_password: bool,
    include_role: bool,
) -> DatabaseFormManifest {
    let mut fields = vec![field(
        "name",
        "DatabaseUser.name",
        DatabaseFormFieldType::Text,
    )];
    if include_password {
        fields.push(field(
            "password",
            "DatabaseUser.password",
            DatabaseFormFieldType::Password,
        ));
    }
    if include_role {
        fields.push(
            field("role", "DatabaseUser.role", DatabaseFormFieldType::Select)
                .with_default("CONNECT")
                .with_options(vec![
                    option("CONNECT", "DatabaseUser.role_connect"),
                    option("RESOURCE", "DatabaseUser.role_resource"),
                    option("DBA", "DatabaseUser.role_dba"),
                ]),
        );
    }
    DatabaseFormManifest {
        kind,
        title_i18n_key: user_form_title_key(kind).into(),
        submit_i18n_key: "Common.save".into(),
        tabs: vec![tab("user", "DatabaseUser.user_tab", fields)],
    }
}

fn user_form_title_key(kind: DatabaseFormKind) -> &'static str {
    match kind {
        DatabaseFormKind::CreateUser => "DatabaseUser.create_title",
        DatabaseFormKind::EditUser => "DatabaseUser.edit_title",
        DatabaseFormKind::DeleteUser => "DatabaseUser.delete_title",
        DatabaseFormKind::UserPrivileges => "DatabaseUser.privileges_title",
        _ => "DatabaseUser.user_title",
    }
}

fn oracle_connection_form() -> DatabaseFormManifest {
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
                    .with_placeholder("My Oracle Database")
                    .with_default("Local Oracle"),
                    field("host", "ConnectionForm.host", DatabaseFormFieldType::Text)
                        .with_placeholder("localhost")
                        .with_default("localhost"),
                    field("port", "ConnectionForm.port", DatabaseFormFieldType::Number)
                        .with_placeholder("1521")
                        .with_default("1521"),
                    field(
                        "username",
                        "ConnectionForm.username",
                        DatabaseFormFieldType::Text,
                    )
                    .with_placeholder("system")
                    .with_default("system"),
                    field(
                        "password",
                        "ConnectionForm.password",
                        DatabaseFormFieldType::Password,
                    )
                    .with_placeholder("Enter password"),
                    field("service_name", "Service Name", DatabaseFormFieldType::Text)
                        .optional()
                        .with_placeholder("ORCL (or use SID)"),
                    field("sid", "SID", DatabaseFormFieldType::Text)
                        .optional()
                        .with_placeholder("orcl (or use Service Name)"),
                ],
            ),
            {
                let mut fields = vec![
                    field(
                        "connect_timeout",
                        "ConnectionForm.connect_timeout",
                        DatabaseFormFieldType::Number,
                    )
                    .optional()
                    .with_placeholder("30")
                    .with_default("30"),
                ];
                fields.extend(schema_preference_fields());
                tab("advanced", "ConnectionForm.advanced", fields)
            },
            tab(
                "ssh",
                "ConnectionForm.ssh",
                vec![
                    field(
                        "ssh_tunnel_enabled",
                        "ConnectionForm.ssh_tunnel_enabled",
                        DatabaseFormFieldType::Select,
                    )
                    .optional()
                    .with_default("false")
                    .with_options(yes_no_options()),
                    ssh_field("ssh_host", "ConnectionForm.ssh_host")
                        .with_placeholder("jump.example.com"),
                    ssh_number_field("ssh_port", "ConnectionForm.ssh_port")
                        .with_default("22")
                        .with_placeholder("22"),
                    ssh_field("ssh_username", "ConnectionForm.ssh_username")
                        .with_placeholder("root"),
                    field(
                        "ssh_auth_type",
                        "ConnectionForm.ssh_auth_type",
                        DatabaseFormFieldType::Select,
                    )
                    .optional()
                    .with_default("password")
                    .with_options(ssh_auth_options())
                    .with_visibility(ssh_enabled_rules()),
                    ssh_password_field(
                        "ssh_password",
                        "ConnectionForm.ssh_password",
                        "Enter SSH password",
                    )
                    .with_visibility(ssh_auth_rules("password")),
                    ssh_field(
                        "ssh_private_key_path",
                        "ConnectionForm.ssh_private_key_path",
                    )
                    .with_placeholder("~/.ssh/id_rsa")
                    .with_visibility(ssh_auth_rules("private_key")),
                    ssh_password_field(
                        "ssh_private_key_passphrase",
                        "ConnectionForm.ssh_private_key_passphrase",
                        "Enter key passphrase",
                    )
                    .with_visibility(ssh_auth_rules("private_key")),
                    ssh_field("ssh_target_host", "ConnectionForm.ssh_target_host")
                        .with_placeholder("127.0.0.1"),
                    ssh_number_field("ssh_target_port", "ConnectionForm.ssh_target_port")
                        .with_placeholder("1521"),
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

fn oracle_database_form(is_edit_mode: bool) -> DatabaseFormManifest {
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
                    "Connection.username_schema",
                    DatabaseFormFieldType::Text,
                )
                .with_placeholder("Connection.enter_username_schema")
                .disabled_when_editing(is_edit_mode),
                field("charset", "Database.charset", DatabaseFormFieldType::Select)
                    .optional()
                    .with_default("AL32UTF8")
                    .with_options(vec![
                        option("AL32UTF8", "Connection.charset_utf8"),
                        option("UTF8", "Connection.charset_utf8_old"),
                        option("ZHS16GBK", "Connection.charset_gbk"),
                        option("ZHT16MSWIN950", "Connection.charset_big5"),
                        option("JA16SJIS", "Connection.charset_shift_jis"),
                        option("KO16MSWIN949", "Connection.charset_korean"),
                        option("US7ASCII", "US ASCII"),
                        option("WE8ISO8859P1", "Western European ISO 8859-1"),
                        option("WE8MSWIN1252", "Western European Windows"),
                        option("AL16UTF16", "Unicode UTF-16"),
                    ]),
                field(
                    "tablespace",
                    "Connection.default_tablespace",
                    DatabaseFormFieldType::Text,
                )
                .optional()
                .with_placeholder("Connection.tablespace_users"),
            ],
        )],
    }
}

fn oracle_action_manifest() -> DatabaseActionManifest {
    DatabaseActionManifest {
        actions: vec![
            action(
                DatabaseActionId::RunSqlFile,
                "ImportExport.run_sql_file",
                vec![DbNodeType::Connection, DbNodeType::Schema],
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
            action_with_scope(
                DatabaseActionId::DeleteSchema,
                "Database.delete_schema",
                vec![DbNodeType::Schema],
                DatabaseActionPlacement::Toolbar,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action(
                DatabaseActionId::DesignTable,
                "Table.new_table",
                vec![DbNodeType::Schema, DbNodeType::TablesFolder],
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
                vec![DbNodeType::Schema, DbNodeType::QueriesFolder],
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
            action(
                DatabaseActionId::DumpSqlStructure,
                "ImportExport.export_structure",
                vec![DbNodeType::Schema],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::DumpSqlData,
                "ImportExport.export_data",
                vec![DbNodeType::Schema],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::DumpSqlStructureAndData,
                "ImportExport.export_structure_and_data",
                vec![DbNodeType::Schema],
                DatabaseActionPlacement::ContextMenu,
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

#[async_trait::async_trait]
impl DatabasePlugin for OraclePlugin {
    fn import_atomicity(&self) -> ImportAtomicity {
        ImportAtomicity::Partial
    }

    fn name(&self) -> DatabaseType {
        DatabaseType::Oracle
    }

    fn quote_identifier(&self, identifier: &str) -> String {
        format!("\"{}\"", identifier.replace("\"", "\"\""))
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        DatabaseUiCapabilities {
            uses_schema_as_database: true,
            supports_multi_row_values: false,
            supports_sequences: true,
            supports_functions: true,
            supports_procedures: true,
            supports_triggers: true,
            supports_users: true,
            supports_user_create: true,
            supports_user_edit: true,
            supports_user_delete: true,
            supports_user_privileges: true,
            supports_tablespace: true,
            ..DatabaseUiCapabilities::default()
        }
    }

    fn ui_manifest(&self) -> DatabaseUiManifest {
        ORACLE_UI_MANIFEST.clone()
    }

    fn sql_dialect(&self) -> Box<dyn sqlparser::dialect::Dialect> {
        Box::new(sqlparser::dialect::OracleDialect {})
    }

    fn supports_rowid(&self) -> bool {
        true
    }

    fn rowid_column_name(&self) -> &'static str {
        "ROWID"
    }

    fn build_paginated_query(
        &self,
        base_sql: &str,
        limit: usize,
        offset: usize,
        _order_clause: &str,
    ) -> PaginatedQuery {
        if offset == 0 {
            return PaginatedQuery::new(format!(
                "SELECT * FROM ({base_sql}) WHERE ROWNUM <= {limit}"
            ));
        }

        let end_row = offset.saturating_add(limit);
        PaginatedQuery::new(format!(
            "SELECT * FROM (\
             SELECT navop_page_.*, ROWNUM AS \"{ORACLE_PAGINATION_ROWNUM_COLUMN}\" \
             FROM ({base_sql}) navop_page_ \
             WHERE ROWNUM <= {end_row}\
             ) WHERE \"{ORACLE_PAGINATION_ROWNUM_COLUMN}\" > {offset}"
        ))
        .with_hidden_result_column(ORACLE_PAGINATION_ROWNUM_COLUMN)
    }

    fn format_table_reference(&self, _database: &str, schema: Option<&str>, table: &str) -> String {
        match schema {
            Some(s) => format!(
                "{}.{}",
                self.quote_identifier(s),
                self.quote_identifier(table)
            ),
            None => self.quote_identifier(table),
        }
    }

    async fn export_table_create_sql(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Result<String> {
        let owner = if let Some(owner) = schema.filter(|owner| !owner.trim().is_empty()) {
            owner.to_string()
        } else if !database.trim().is_empty() {
            database.to_string()
        } else {
            connection
                .current_database()
                .await
                .map_err(|error| anyhow::anyhow!("Failed to resolve Oracle owner: {error}"))?
                .filter(|owner| !owner.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("Oracle table owner is required for DDL export"))?
        };
        let owner_literal = Self::sql_literal(&owner);
        let table_literal = Self::sql_literal(table);
        let table_ref = format!(
            "{}.{}",
            self.quote_identifier(&owner),
            self.quote_identifier(table)
        );
        let mut statements = Vec::new();

        let table_ddl_query = format!(
            "SELECT DBMS_METADATA.GET_DDL('TABLE', {table_literal}, {owner_literal}) FROM DUAL"
        );
        let table_rows =
            Self::export_query_rows(connection, &table_ddl_query, "Oracle table DDL query").await?;
        let table_ddl = table_rows
            .first()
            .and_then(|row| row.first())
            .and_then(|value| value.as_deref())
            .and_then(Self::normalize_export_ddl)
            .ok_or_else(|| anyhow::anyhow!("Oracle table DDL query returned empty DDL"))?;
        statements.push(table_ddl);

        let table_comment_query = format!(
            "SELECT comments FROM ALL_TAB_COMMENTS \
             WHERE owner = {owner_literal} AND table_name = {table_literal} \
             AND table_type = 'TABLE'"
        );
        let table_comment_rows = Self::export_query_rows(
            connection,
            &table_comment_query,
            "Oracle table comment query",
        )
        .await?;
        if let Some(comment) = table_comment_rows
            .first()
            .and_then(|row| row.first())
            .and_then(|value| value.as_deref())
            .filter(|comment| !comment.is_empty())
        {
            statements.push(format!(
                "COMMENT ON TABLE {table_ref} IS {}",
                Self::comment_literal(comment)
            ));
        }

        let column_comment_query = format!(
            "SELECT column_name, comments FROM ALL_COL_COMMENTS \
             WHERE owner = {owner_literal} AND table_name = {table_literal} \
             AND comments IS NOT NULL ORDER BY column_name"
        );
        let column_comment_rows = Self::export_query_rows(
            connection,
            &column_comment_query,
            "Oracle column comment query",
        )
        .await?;
        for row in column_comment_rows {
            let Some(column_name) = row.first().and_then(|value| value.as_deref()) else {
                continue;
            };
            let Some(comment) = row
                .get(1)
                .and_then(|value| value.as_deref())
                .filter(|comment| !comment.is_empty())
            else {
                continue;
            };
            statements.push(format!(
                "COMMENT ON COLUMN {table_ref}.{} IS {}",
                self.quote_identifier(column_name),
                Self::comment_literal(comment)
            ));
        }

        let index_ddl_query = format!(
            "SELECT DBMS_METADATA.GET_DDL('INDEX', i.index_name, i.owner) \
             FROM ALL_INDEXES i \
             WHERE i.table_owner = {owner_literal} AND i.table_name = {table_literal} \
             AND NOT EXISTS ( \
                 SELECT 1 FROM ALL_CONSTRAINTS c \
                 WHERE c.owner = i.owner AND c.index_name = i.index_name \
                   AND c.constraint_type IN ('P', 'U') \
             ) \
             ORDER BY i.index_name"
        );
        let index_rows =
            Self::export_query_rows(connection, &index_ddl_query, "Oracle index DDL query").await?;
        statements.extend(
            index_rows
                .into_iter()
                .filter_map(|row| row.first().cloned().flatten())
                .filter_map(|ddl| Self::normalize_export_ddl(&ddl)),
        );

        Ok(statements.join(";\n"))
    }

    fn generate_table_changes_sql(&self, request: &TableSaveRequest) -> String {
        let mut sql_statements = Vec::new();

        for change in &request.changes {
            if let Some(sql) = self.build_oracle_table_change_sql(request, change) {
                sql_statements.push(sql);
            }
        }

        if sql_statements.is_empty() {
            t!("Error.no_changes").to_string()
        } else {
            sql_statements.join(";\n\n") + ";"
        }
    }

    async fn query_table_data(
        &self,
        connection: &dyn DbConnection,
        request: TableDataRequest,
    ) -> Result<TableDataResponse> {
        let start_time = std::time::Instant::now();

        let where_clause = match request.where_clause.clone() {
            Some(ref c) if !c.trim().is_empty() => format!(" WHERE {}", c.trim()),
            _ => String::new(),
        };
        let order_clause = match request.order_by_clause.clone() {
            Some(ref c) if !c.trim().is_empty() => format!(" ORDER BY {}", c.trim()),
            _ => String::new(),
        };
        let offset = request.effective_offset();

        let table_ref = self.format_table_reference(
            &request.database,
            request.schema.as_deref(),
            &request.table,
        );

        let total_count = match request.known_total_count {
            Some(total_count) => total_count,
            None => {
                let count_sql = format!("SELECT COUNT(*) FROM {}{}", table_ref, where_clause);
                parse_table_data_total_count(connection.query(&count_sql).await?)?
            }
        };

        let order_by = if order_clause.is_empty() {
            " ORDER BY ROWID".to_string()
        } else {
            order_clause.clone()
        };

        let base_sql = format!(
            "SELECT ROWID AS \"__rowid__\", t.* FROM {table_ref} t{where_clause}{order_by}"
        );
        let paginated_query =
            self.build_paginated_query(&base_sql, request.page_size, offset, &order_by);

        let sql_result = connection.query(&paginated_query.sql).await?;
        let duration = start_time.elapsed().as_millis();

        let mut query_result = match sql_result {
            SqlResult::Query(query_result) => Ok::<QueryResult, anyhow::Error>(query_result),
            SqlResult::Exec(_) => anyhow::bail!(t!("Error.query_type_error")),
            SqlResult::Error(sql_error_info) => anyhow::bail!(sql_error_info.message),
        }?;
        paginated_query.strip_hidden_result_columns(&mut query_result)?;
        crate::query_result_normalization::normalize_table_query_result(
            self,
            connection,
            &request.database,
            request.schema.as_deref(),
            &request.table,
            &mut query_result,
        )
        .await?;

        Ok(TableDataResponse {
            query_result,
            total_count,
            page: request.page,
            page_size: request.page_size,
            duration,
        })
    }

    async fn list_schemas(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<Vec<String>> {
        // 与树视图 list_schemas_view 保持同一降级链：
        // dba_users（高权限）→ all_users（普通权限，可列出全部用户即 schema）
        // → SELECT USER FROM dual（极端权限兜底）。
        // 不能只用 all_objects：普通权限下它只包含当前用户有授权对象的 owner，
        // 会导致 SQL 编辑器 schema 下拉与补全 qualifier 丢失其他用户 schema。
        let schema_queries = [
            "SELECT username FROM dba_users WHERE oracle_maintained = 'N' ORDER BY username",
            "SELECT username FROM all_users ORDER BY username",
        ];

        for sql in schema_queries {
            if let Ok(SqlResult::Query(qr)) = connection.query(sql).await {
                let mut schemas = Vec::new();
                for row_index in 0..qr.rows.len() {
                    if let Some(name) =
                        crate::metadata_read::metadata_text(&qr, row_index, 0, "utf8mb4")?
                    {
                        let name = name.trim().to_string();
                        if !name.is_empty() {
                            schemas.push(name);
                        }
                    }
                }
                let schemas =
                    filter_schemas(connection.config(), SchemaFilterProfile::Oracle, schemas);
                if !schemas.is_empty() {
                    return Ok(schemas);
                }
            }
        }

        // 兜底：仅当前用户
        let fallback_sql = "SELECT USER FROM dual";

        let result = connection
            .query(fallback_sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list schemas (fallback): {}", e))?;

        if let SqlResult::Query(qr) = result {
            let mut schemas = Vec::new();
            for row_index in 0..qr.rows.len() {
                if let Some(name) =
                    crate::metadata_read::metadata_text(&qr, row_index, 0, "utf8mb4")?
                {
                    schemas.push(name);
                }
            }
            Ok(filter_schemas(
                connection.config(),
                SchemaFilterProfile::Oracle,
                schemas,
            ))
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    fn get_completion_info(&self) -> SqlCompletionInfo {
        SqlCompletionInfo {
            keywords: vec![
                ("ROWNUM", "Row number pseudo-column"),
                ("ROWID", "Row identifier"),
                ("DUAL", "Dummy table for SELECT"),
                ("CONNECT BY", "Hierarchical query"),
                ("START WITH", "Hierarchical query start"),
                ("LEVEL", "Hierarchical query level"),
                ("PRIOR", "Parent row in hierarchy"),
                ("NOCYCLE", "Prevent cycles in hierarchy"),
                ("SIBLINGS", "Order siblings"),
                ("PIVOT", "Pivot rows to columns"),
                ("UNPIVOT", "Unpivot columns to rows"),
                ("MERGE", "Merge statement"),
                ("USING", "Merge source"),
                ("MATCHED", "When matched clause"),
                ("FLASHBACK", "Flashback query"),
                ("AS OF", "Point-in-time query"),
                ("VERSIONS", "Row versioning"),
                ("PARTITION BY", "Partition clause"),
                ("MODEL", "Model clause"),
                ("RETURNING", "Return clause"),
                ("BULK COLLECT", "Bulk collect into"),
                ("FORALL", "Bulk DML"),
                ("EXECUTE IMMEDIATE", "Dynamic SQL"),
                ("DBMS_OUTPUT", "Debug output"),
            ],
            functions: vec![
                ("NVL(expr, alt)", "Return alt if expr is NULL"),
                ("NVL2(expr, val1, val2)", "Return val1 if not NULL, else val2"),
                ("DECODE(expr, search, result, ...)", "Conditional expression"),
                ("TO_CHAR(expr, format)", "Convert to string"),
                ("TO_DATE(str, format)", "Convert to date"),
                ("TO_NUMBER(str)", "Convert to number"),
                ("TO_TIMESTAMP(str, format)", "Convert to timestamp"),
                ("TRUNC(date, fmt)", "Truncate date"),
                ("ADD_MONTHS(date, n)", "Add months to date"),
                ("MONTHS_BETWEEN(d1, d2)", "Months between dates"),
                ("LAST_DAY(date)", "Last day of month"),
                ("NEXT_DAY(date, day)", "Next occurrence of day"),
                ("EXTRACT(part FROM date)", "Extract date component"),
                ("SYSDATE", "Current date and time"),
                ("SYSTIMESTAMP", "Current timestamp with timezone"),
                ("CURRENT_DATE", "Session date"),
                ("CURRENT_TIMESTAMP", "Session timestamp"),
                ("INSTR(str, substr)", "Find substring position"),
                ("SUBSTR(str, pos, len)", "Extract substring"),
                ("REPLACE(str, from, to)", "Replace string"),
                ("TRANSLATE(str, from, to)", "Character translation"),
                ("INITCAP(str)", "Capitalize first letter"),
                ("LPAD(str, len, pad)", "Left pad string"),
                ("RPAD(str, len, pad)", "Right pad string"),
                ("REGEXP_LIKE(str, pattern)", "Regex match"),
                ("REGEXP_SUBSTR(str, pattern)", "Regex substring"),
                ("REGEXP_REPLACE(str, pattern, repl)", "Regex replace"),
                ("REGEXP_INSTR(str, pattern)", "Regex position"),
                ("LISTAGG(col, sep)", "Aggregate to list"),
                ("XMLAGG(xml)", "Aggregate XML"),
                ("XMLELEMENT(name, value)", "Create XML element"),
                ("JSON_VALUE(json, path)", "Extract JSON scalar"),
                ("JSON_QUERY(json, path)", "Extract JSON object"),
                ("JSON_TABLE(json, path)", "Parse JSON to table"),
                ("ROW_NUMBER() OVER(...)", "Row number window function"),
                ("RANK() OVER(...)", "Rank window function"),
                ("DENSE_RANK() OVER(...)", "Dense rank"),
                ("LEAD(col, offset) OVER(...)", "Next row value"),
                ("LAG(col, offset) OVER(...)", "Previous row value"),
                ("FIRST_VALUE(col) OVER(...)", "First value in window"),
                ("LAST_VALUE(col) OVER(...)", "Last value in window"),
                ("SYS_GUID()", "Generate GUID"),
                ("RAWTOHEX(raw)", "Convert raw to hex"),
                ("HEXTORAW(hex)", "Convert hex to raw"),
                ("USER", "Current user name"),
                ("SYS_CONTEXT(namespace, param)", "Get context value"),
            ],
            operators: vec![
                ("||", "String concatenation"),
                (":=", "Assignment (PL/SQL)"),
                ("=>", "Named parameter"),
                ("**", "Exponentiation"),
                ("..", "Range (PL/SQL)"),
            ],
            data_types: ORACLE_DATA_TYPES.to_vec(),
            snippets: vec![
                ("crt", "CREATE TABLE $1 (\n  id NUMBER GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n  $2\n)", "Create table with identity"),
                ("idx", "CREATE INDEX $1 ON $2 ($3)", "Create index"),
                ("seq", "CREATE SEQUENCE $1 START WITH 1 INCREMENT BY 1", "Create sequence"),
                ("pkg", "CREATE OR REPLACE PACKAGE $1 AS\n  $2\nEND $1;", "Create package"),
                ("proc", "CREATE OR REPLACE PROCEDURE $1 AS\nBEGIN\n  $2\nEND;", "Create procedure"),
                ("func", "CREATE OR REPLACE FUNCTION $1 RETURN $2 AS\nBEGIN\n  RETURN $3;\nEND;", "Create function"),
                ("trg", "CREATE OR REPLACE TRIGGER $1\nBEFORE INSERT ON $2\nFOR EACH ROW\nBEGIN\n  $3\nEND;", "Create trigger"),
            ],
        }.with_standard_sql()
    }

    async fn create_connection(
        &self,
        config: DbConnectionConfig,
    ) -> Result<Box<dyn DbConnection + Send + Sync>, DbError> {
        let mut conn = OracleDbConnection::new(config);
        conn.connect().await?;
        Ok(Box::new(conn))
    }

    async fn list_databases(&self, _connection: &dyn DbConnection) -> Result<Vec<String>> {
        // Oracle uses schemas (users) as the primary organization unit,
        // not separate databases. Use list_schemas instead.
        Ok(vec![])
    }

    async fn list_databases_view(&self, _connection: &dyn DbConnection) -> Result<ObjectView> {
        // Oracle uses schemas (users) as the primary organization unit,
        // not separate databases. Use list_schemas instead.
        Ok(ObjectView::default())
    }

    async fn list_schemas_view(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
    ) -> Result<ObjectView> {
        // 先尝试高权限视图，再逐步降级到低权限可用视图，避免普通账号 ORA-00942。
        let schema_queries = [
            (
                "dba_users",
                r#"
                SELECT
                    u.username,
                    u.created,
                    u.default_tablespace,
                    u.temporary_tablespace,
                    u.account_status
                FROM dba_users u
                WHERE u.oracle_maintained = 'N'
                ORDER BY u.username
            "#,
            ),
            (
                "all_users",
                r#"
                SELECT
                    u.username,
                    u.created,
                    '-' AS default_tablespace,
                    '-' AS temporary_tablespace,
                    'UNKNOWN' AS account_status
                FROM all_users u
                ORDER BY u.username
            "#,
            ),
            (
                "current_user",
                r#"
                SELECT
                    USER AS username,
                    '-' AS created,
                    '-' AS default_tablespace,
                    '-' AS temporary_tablespace,
                    'UNKNOWN' AS account_status
                FROM dual
            "#,
            ),
        ];

        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut last_err: Option<String> = None;
        for (name, sql) in schema_queries {
            match connection.query(sql).await {
                Ok(SqlResult::Query(query_result)) => {
                    rows = Vec::new();
                    for row_index in 0..query_result.rows.len() {
                        let cell = |column_index| {
                            crate::metadata_read::metadata_text(
                                &query_result,
                                row_index,
                                column_index,
                                "utf8mb4",
                            )
                        };
                        rows.push(vec![
                            cell(0)?.unwrap_or_default(),
                            cell(1)?.unwrap_or_else(|| "-".to_string()),
                            cell(2)?.unwrap_or_else(|| "-".to_string()),
                            cell(3)?.unwrap_or_else(|| "-".to_string()),
                            cell(4)?.unwrap_or_else(|| "-".to_string()),
                        ]);
                    }
                    if !rows.is_empty() {
                        break;
                    }
                }
                Ok(_) => {
                    tracing::warn!(
                        "[Oracle] list_schemas_view {} returned non-query result",
                        name
                    );
                }
                Err(e) => {
                    tracing::warn!("[Oracle] list_schemas_view {} failed: {}", name, e);
                    last_err = Some(e.to_string());
                }
            }
        }

        if rows.is_empty() {
            if let Some(err) = last_err {
                return Err(anyhow::anyhow!("Failed to list schemas: {}", err));
            }
        }

        let columns = vec![
            Column::localized("name", "ObjectView.columns.schema").width(180.0),
            Column::localized("created", "ObjectView.columns.created").width(180.0),
            Column::localized("tablespace", "ObjectView.columns.tablespace").width(150.0),
            Column::localized("temp_tablespace", "ObjectView.columns.temporary_tablespace")
                .width(150.0),
            Column::localized("status", "ObjectView.columns.status").width(100.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Schema,
            title: t!("ObjectView.titles.schemas").to_string(),
        })
    }

    async fn list_databases_detailed(
        &self,
        _connection: &dyn DbConnection,
    ) -> Result<Vec<DatabaseInfo>> {
        Ok(vec![])
    }

    async fn list_tables(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        schema: Option<String>,
    ) -> Result<Vec<TableInfo>> {
        let schema = schema.unwrap_or_default();
        let sql = format!(
            r#"
            SELECT
                t.table_name,
                c.comments
            FROM all_tables t
            LEFT JOIN all_tab_comments c ON t.owner = c.owner AND t.table_name = c.table_name
            WHERE t.owner = '{}'
            ORDER BY t.table_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list tables for schema '{}': {}", schema, e))?;

        if let SqlResult::Query(query_result) = result {
            let mut tables = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                tables.push(TableInfo {
                    name: cell(0)?.unwrap_or_default(),
                    object_type: crate::TableObjectType::Table,
                    schema: Some(schema.to_string()),
                    comment: cell(1)?,
                    engine: None,

                    create_time: None,
                    charset: None,
                    collation: None,
                });
            }
            Ok(tables)
        } else {
            Ok(vec![])
        }
    }

    async fn list_tables_view(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        schema: Option<String>,
    ) -> Result<ObjectView> {
        if let Some(schema) = schema {
            let sql = format!(
                r#"
            SELECT
                t.table_name,
                c.comments,
                t.num_rows,
                t.last_analyzed
            FROM all_tables t
            LEFT JOIN all_tab_comments c ON t.owner = c.owner AND t.table_name = c.table_name
            WHERE t.owner = '{}'
            ORDER BY t.table_name
            "#,
                schema.replace("'", "''")
            );

            let result = connection
                .query(&sql)
                .await
                .map_err(|e| anyhow::anyhow!("Failed to list tables: {}", e))?;

            let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
                let mut rows = Vec::new();
                for row_index in 0..query_result.rows.len() {
                    let cell = |column_index| {
                        crate::metadata_read::metadata_text(
                            &query_result,
                            row_index,
                            column_index,
                            "utf8mb4",
                        )
                    };
                    rows.push(vec![
                        cell(0)?.unwrap_or_default(),
                        cell(1)?.unwrap_or_else(|| "-".to_string()),
                        cell(2)?.unwrap_or_else(|| "-".to_string()),
                        cell(3)?.unwrap_or_else(|| "-".to_string()),
                    ]);
                }
                rows
            } else {
                vec![]
            };

            let columns = vec![
                Column::localized("name", "ObjectView.columns.name").width(200.0),
                Column::localized("comment", "ObjectView.columns.comment").width(300.0),
                Column::localized("rows", "ObjectView.columns.rows").width(100.0),
                Column::localized("analyzed", "ObjectView.columns.last_analyzed").width(180.0),
            ];

            return Ok(ObjectView {
                columns,
                rows,
                db_node_type: DbNodeType::Table,
                title: t!("ObjectView.titles.tables").to_string(),
            });
        }
        Ok(ObjectView {
            columns: vec![],
            rows: vec![],
            db_node_type: DbNodeType::Table,
            title: t!("ObjectView.titles.tables").to_string(),
        })
    }

    async fn list_columns(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
        table: &str,
    ) -> Result<Vec<ColumnInfo>> {
        let owner = schema.unwrap_or_else(|| database.to_string());
        let sql = format!(
            r#"
            SELECT
                c.column_name,
                c.data_type ||
                CASE
                    WHEN c.data_type IN ('VARCHAR2', 'NVARCHAR2', 'CHAR', 'NCHAR', 'RAW')
                    THEN '(' || c.char_length || ')'
                    WHEN c.data_type = 'NUMBER' AND c.data_precision IS NOT NULL THEN
                        CASE
                            WHEN c.data_scale > 0 THEN '(' || c.data_precision || ',' || c.data_scale || ')'
                            ELSE '(' || c.data_precision || ')'
                        END
                    ELSE ''
                END as data_type,
                c.nullable,
                c.data_default,
                (SELECT CASE WHEN COUNT(*) > 0 THEN 'Y' ELSE 'N' END
                 FROM all_cons_columns cc
                 JOIN all_constraints con ON cc.constraint_name = con.constraint_name AND cc.owner = con.owner
                 WHERE cc.owner = c.owner AND cc.table_name = c.table_name AND cc.column_name = c.column_name
                   AND con.constraint_type = 'P') as is_pk,
                cm.comments
            FROM all_tab_columns c
            LEFT JOIN all_col_comments cm ON c.owner = cm.owner AND c.table_name = cm.table_name AND c.column_name = cm.column_name
            WHERE c.owner = '{}' AND c.table_name = '{}'
            ORDER BY c.column_id
            "#,
            owner.replace("'", "''"),
            table.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list columns: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            // Oracle 12c 才有 identity 列，且 `all_tab_columns.identity_column` 在旧版本
            // 直接报错；用 `all_tab_identity_cols` 单独查并容许失败，旧库就当没有。
            let identity_columns = self.identity_columns(connection, &owner, table).await;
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
                let is_nullable = cell(2)?.unwrap_or_else(|| "Y".to_string()) == "Y";
                let is_pk = cell(4)?.unwrap_or_else(|| "N".to_string()) == "Y";
                let name = cell(0)?.unwrap_or_default();
                let is_auto_increment = identity_columns
                    .iter()
                    .any(|column| column.eq_ignore_ascii_case(&name));
                columns.push(ColumnInfo {
                    name,
                    data_type: cell(1)?.unwrap_or_default(),
                    is_nullable,
                    is_primary_key: is_pk,
                    default_value: cell(3)?,
                    comment: cell(5)?,
                    charset: None,
                    collation: None,
                    is_auto_increment,
                });
            }
            Ok(columns)
        } else {
            Ok(vec![])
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

        let rows: Vec<Vec<String>> = columns_data
            .iter()
            .map(|col| {
                vec![
                    col.name.clone(),
                    col.data_type.clone(),
                    if col.is_nullable { "YES" } else { "NO" }.to_string(),
                    if col.is_primary_key { "YES" } else { "NO" }.to_string(),
                    col.default_value.as_deref().unwrap_or("-").to_string(),
                    col.comment.as_deref().unwrap_or("-").to_string(),
                ]
            })
            .collect();

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("type", "ObjectView.columns.type").width(150.0),
            Column::localized("nullable", "ObjectView.columns.nullable").width(60.0),
            Column::localized("pk", "ObjectView.columns.primary_key").width(50.0),
            Column::localized("default", "ObjectView.columns.default").width(120.0),
            Column::localized("comment", "ObjectView.columns.comment").width(250.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Column,
            title: t!("ObjectView.named.columns", table = table).to_string(),
        })
    }

    async fn list_indexes(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
        table: &str,
    ) -> Result<Vec<IndexInfo>> {
        let owner = schema.unwrap_or_else(|| database.to_string());
        let sql = format!(
            r#"
            SELECT
                i.index_name,
                ic.column_name,
                i.index_type,
                i.uniqueness
            FROM all_indexes i
            JOIN all_ind_columns ic ON i.owner = ic.index_owner AND i.index_name = ic.index_name
            WHERE i.owner = '{}' AND i.table_name = '{}'
              AND NOT EXISTS (
                SELECT 1 FROM all_constraints c
                WHERE c.owner = i.owner
                  AND c.constraint_name = i.index_name
                  AND c.constraint_type = 'P'
              )
            ORDER BY i.index_name, ic.column_position
            "#,
            owner.replace("'", "''"),
            table.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list indexes: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut indexes: HashMap<String, IndexInfo> = HashMap::new();

            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                let index_name = cell(0)?.unwrap_or_default();
                let column_name = cell(1)?.unwrap_or_default();
                let index_type = cell(2)?.unwrap_or_default();
                let is_unique = cell(3)?.unwrap_or_else(|| "NONUNIQUE".to_string()) == "UNIQUE";

                indexes
                    .entry(index_name.clone())
                    .or_insert_with(|| IndexInfo {
                        name: index_name.clone(),
                        columns: vec![],
                        is_unique,
                        is_primary: false,
                        index_type: Some(index_type),
                    })
                    .columns
                    .push(column_name);
            }

            Ok(indexes.into_values().collect())
        } else {
            Ok(vec![])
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

        let rows: Vec<Vec<String>> = indexes
            .iter()
            .map(|idx| {
                vec![
                    idx.name.clone(),
                    idx.columns.join(", "),
                    idx.index_type.as_deref().unwrap_or("-").to_string(),
                    if idx.is_unique { "Yes" } else { "No" }.to_string(),
                ]
            })
            .collect();

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("columns", "ObjectView.columns.columns").width(250.0),
            Column::localized("type", "ObjectView.columns.type").width(150.0),
            Column::localized("unique", "ObjectView.columns.unique").width(80.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Index,
            title: t!("ObjectView.named.indexes", table = table).to_string(),
        })
    }

    async fn list_foreign_keys(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
        table: &str,
    ) -> Result<Vec<ForeignKeyDefinition>> {
        let owner = match schema
            .as_deref()
            .map(str::trim)
            .filter(|owner| !owner.is_empty())
        {
            Some(owner) => owner.to_string(),
            None if !database.trim().is_empty() => database.trim().to_string(),
            None => connection
                .current_database()
                .await
                .map_err(|error| anyhow::anyhow!("Failed to resolve Oracle owner: {error}"))?
                .filter(|owner| !owner.trim().is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("Oracle table owner is required to list foreign keys")
                })?,
        };
        let sql = format!(
            r#"
            SELECT
                c.constraint_name,
                cc.column_name,
                r.owner AS referenced_owner,
                r.table_name AS referenced_table,
                rcc.column_name AS referenced_column,
                c.delete_rule
            FROM all_constraints c
            JOIN all_cons_columns cc
                ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name
            JOIN all_constraints r
                ON r.owner = c.r_owner AND r.constraint_name = c.r_constraint_name
            JOIN all_cons_columns rcc
                ON rcc.owner = r.owner
               AND rcc.constraint_name = r.constraint_name
               AND rcc.position = cc.position
            WHERE c.constraint_type = 'R'
              AND c.owner = {}
              AND c.table_name = {}
            ORDER BY c.constraint_name, cc.position
            "#,
            Self::sql_literal(&owner),
            Self::sql_literal(table)
        );

        let rows = Self::export_query_rows(connection, &sql, "Oracle foreign keys query").await?;
        Ok(parse_oracle_foreign_keys(rows))
    }

    async fn list_views(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        schema: Option<String>,
    ) -> Result<Vec<ViewInfo>> {
        let schema = schema.unwrap_or_default();
        let sql = format!(
            r#"
            SELECT
                v.view_name,
                c.comments
            FROM all_views v
            LEFT JOIN all_tab_comments c ON v.owner = c.owner AND v.view_name = c.table_name
            WHERE v.owner = '{}'
            ORDER BY v.view_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list views: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut views = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                views.push(ViewInfo {
                    name: cell(0)?.unwrap_or_default(),
                    schema: Some(schema.to_string()),
                    definition: None,
                    comment: cell(1)?,
                });
            }
            Ok(views)
        } else {
            Ok(vec![])
        }
    }

    fn supports_view_definition(&self) -> bool {
        true
    }

    async fn view_definition(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        schema: Option<&str>,
        view: &str,
        materialized: bool,
    ) -> Result<String> {
        let sql = Self::view_definition_sql(schema, view, materialized);
        let rows = Self::export_query_rows(connection, &sql, "Oracle view DDL query").await?;
        rows.into_iter()
            .next()
            .and_then(|row| row.into_iter().next())
            .flatten()
            .and_then(|definition| Self::normalize_export_ddl(&definition))
            .ok_or_else(|| anyhow::anyhow!("view definition is unavailable for {view}"))
    }

    async fn list_views_view(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                v.view_name,
                c.comments
            FROM all_views v
            LEFT JOIN all_tab_comments c ON v.owner = c.owner AND v.view_name = c.table_name
            WHERE v.owner = '{}'
            ORDER BY v.view_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list views: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                rows.push(vec![
                    cell(0)?.unwrap_or_default(),
                    cell(1)?.unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(250.0),
            Column::localized("comment", "ObjectView.columns.comment").width(400.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::View,
            title: t!("ObjectView.titles.views").to_string(),
        })
    }

    async fn list_functions(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<Vec<FunctionInfo>> {
        let sql = format!(
            r#"
            SELECT
                object_name,
                object_type
            FROM all_objects
            WHERE owner = '{}' AND object_type = 'FUNCTION'
            ORDER BY object_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list functions: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut functions = Vec::new();
            for row_index in 0..query_result.rows.len() {
                functions.push(FunctionInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    schema: None,
                    return_type: None,
                    parameters: vec![],
                    identity_arguments: None,
                    object_id: None,
                    definition: None,
                    comment: None,
                });
            }
            Ok(functions)
        } else {
            Ok(vec![])
        }
    }

    async fn list_functions_in_schema(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<FunctionInfo>> {
        let schema = schema.unwrap_or_else(|| database.to_string());
        self.list_functions(connection, &schema).await
    }

    async fn list_functions_view(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                object_name,
                status,
                created,
                last_ddl_time
            FROM all_objects
            WHERE owner = '{}' AND object_type = 'FUNCTION'
            ORDER BY object_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list functions: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                rows.push(vec![
                    cell(0)?.unwrap_or_default(),
                    cell(1)?.unwrap_or_else(|| "-".to_string()),
                    cell(2)?.unwrap_or_else(|| "-".to_string()),
                    cell(3)?.unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(250.0),
            Column::localized("status", "ObjectView.columns.status").width(100.0),
            Column::localized("created", "ObjectView.columns.created").width(180.0),
            Column::localized("modified", "ObjectView.columns.modified").width(180.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Function,
            title: t!("ObjectView.titles.functions").to_string(),
        })
    }

    async fn list_procedures(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<Vec<FunctionInfo>> {
        let sql = format!(
            r#"
            SELECT
                object_name
            FROM all_objects
            WHERE owner = '{}' AND object_type = 'PROCEDURE'
            ORDER BY object_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list procedures: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut procedures = Vec::new();
            for row_index in 0..query_result.rows.len() {
                procedures.push(FunctionInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    schema: None,
                    return_type: None,
                    parameters: vec![],
                    identity_arguments: None,
                    object_id: None,
                    definition: None,
                    comment: None,
                });
            }
            Ok(procedures)
        } else {
            Ok(vec![])
        }
    }

    async fn list_procedures_in_schema(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<FunctionInfo>> {
        let schema = schema.unwrap_or_else(|| database.to_string());
        self.list_procedures(connection, &schema).await
    }

    async fn list_procedures_view(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                object_name,
                status,
                created,
                last_ddl_time
            FROM all_objects
            WHERE owner = '{}' AND object_type = 'PROCEDURE'
            ORDER BY object_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list procedures: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                rows.push(vec![
                    cell(0)?.unwrap_or_default(),
                    cell(1)?.unwrap_or_else(|| "-".to_string()),
                    cell(2)?.unwrap_or_else(|| "-".to_string()),
                    cell(3)?.unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(250.0),
            Column::localized("status", "ObjectView.columns.status").width(100.0),
            Column::localized("created", "ObjectView.columns.created").width(180.0),
            Column::localized("modified", "ObjectView.columns.modified").width(180.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Procedure,
            title: t!("ObjectView.titles.procedures").to_string(),
        })
    }

    async fn list_triggers(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<Vec<TriggerInfo>> {
        let sql = format!(
            r#"
            SELECT
                trigger_name,
                table_name,
                triggering_event,
                trigger_type
            FROM all_triggers
            WHERE owner = '{}'
            ORDER BY trigger_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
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
                    event: cell(2)?.unwrap_or_default(),
                    timing: cell(3)?.unwrap_or_default(),
                    definition: None,
                });
            }
            Ok(triggers)
        } else {
            Ok(vec![])
        }
    }

    async fn list_triggers_in_schema(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<TriggerInfo>> {
        let schema = schema.unwrap_or_else(|| database.to_string());
        self.list_triggers(connection, &schema).await
    }

    async fn list_triggers_view(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                trigger_name,
                table_name,
                triggering_event,
                trigger_type,
                status
            FROM all_triggers
            WHERE owner = '{}'
            ORDER BY trigger_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list triggers: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                rows.push(vec![
                    cell(0)?.unwrap_or_default(),
                    cell(1)?.unwrap_or_else(|| "-".to_string()),
                    cell(2)?.unwrap_or_else(|| "-".to_string()),
                    cell(3)?.unwrap_or_else(|| "-".to_string()),
                    cell(4)?.unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("table", "ObjectView.columns.table").width(150.0),
            Column::localized("event", "ObjectView.columns.event").width(150.0),
            Column::localized("type", "ObjectView.columns.type").width(150.0),
            Column::localized("status", "ObjectView.columns.status").width(100.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Trigger,
            title: t!("ObjectView.titles.triggers").to_string(),
        })
    }

    async fn list_sequences(
        &self,
        connection: &dyn DbConnection,
        _database: &str,
        schema: Option<String>,
    ) -> Result<Vec<SequenceInfo>> {
        let schema = schema.unwrap_or_default();
        let sql = format!(
            r#"
            SELECT
                sequence_name,
                min_value,
                max_value,
                increment_by,
                last_number
            FROM all_sequences
            WHERE sequence_owner = '{}'
            ORDER BY sequence_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list sequences: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut sequences = Vec::new();
            for row_index in 0..query_result.rows.len() {
                sequences.push(SequenceInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    start_value: crate::metadata_read::metadata_integer(
                        &query_result,
                        row_index,
                        4,
                    )?,
                    increment: crate::metadata_read::metadata_integer(&query_result, row_index, 3)?,
                    min_value: crate::metadata_read::metadata_integer(&query_result, row_index, 1)?,
                    max_value: crate::metadata_read::metadata_integer(&query_result, row_index, 2)?,
                });
            }
            Ok(sequences)
        } else {
            Ok(vec![])
        }
    }

    async fn list_sequences_view(
        &self,
        connection: &dyn DbConnection,
        schema: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                sequence_name,
                min_value,
                max_value,
                increment_by,
                last_number,
                cache_size,
                cycle_flag
            FROM all_sequences
            WHERE sequence_owner = '{}'
            ORDER BY sequence_name
            "#,
            schema.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list sequences: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                let cell = |column_index| {
                    crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        column_index,
                        "utf8mb4",
                    )
                };
                rows.push(vec![
                    cell(0)?.unwrap_or_default(),
                    cell(1)?.unwrap_or_else(|| "-".to_string()),
                    cell(2)?.unwrap_or_else(|| "-".to_string()),
                    cell(3)?.unwrap_or_else(|| "-".to_string()),
                    cell(4)?.unwrap_or_else(|| "-".to_string()),
                    cell(5)?.unwrap_or_else(|| "-".to_string()),
                    cell(6)?.unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("min", "ObjectView.columns.minimum").width(100.0),
            Column::localized("max", "ObjectView.columns.maximum").width(100.0),
            Column::localized("increment", "ObjectView.columns.increment").width(100.0),
            Column::localized("last", "ObjectView.columns.last_value").width(100.0),
            Column::localized("cache", "ObjectView.columns.cache").width(80.0),
            Column::localized("cycle", "ObjectView.columns.cycle").width(60.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Sequence,
            title: t!("ObjectView.titles.sequences").to_string(),
        })
    }

    fn build_column_definition(&self, column: &ColumnInfo, include_name: bool) -> String {
        let mut def = String::new();

        if include_name {
            def.push_str(&self.quote_identifier(&column.name));
            def.push(' ');
        }

        def.push_str(&column.data_type);

        if let Some(default) = &column.default_value {
            def.push_str(&format!(" DEFAULT {}", default));
        }

        if !column.is_nullable {
            def.push_str(" NOT NULL");
        }

        if column.is_primary_key {
            def.push_str(" PRIMARY KEY");
        }

        def
    }

    fn build_list_users_sql(&self, _database: Option<&str>) -> Option<String> {
        Some(
            r#"SELECT
  username,
  user_id,
  created
FROM all_users
ORDER BY username;"#
                .to_string(),
        )
    }

    fn user_list_columns(&self) -> Vec<Column> {
        vec![
            Column::localized("username", "DatabaseUser.columns.username").width(180.0),
            Column::localized("user_id", "DatabaseUser.columns.user_id")
                .width(100.0)
                .text_right(),
            Column::localized("created", "DatabaseUser.columns.created_at").width(180.0),
        ]
    }

    fn build_create_user_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        let user = self.quote_identifier(&request.user_name);
        Some(format!(
            "CREATE USER {} IDENTIFIED BY {};\nGRANT CONNECT TO {};",
            user,
            oracle_quoted_password(oracle_user_password(request)),
            user
        ))
    }

    fn build_modify_user_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        Some(format!(
            "ALTER USER {} IDENTIFIED BY {};",
            self.quote_identifier(&request.user_name),
            oracle_quoted_password(oracle_user_password(request))
        ))
    }

    fn build_drop_user_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        Some(format!(
            "DROP USER {} CASCADE;",
            self.quote_identifier(&request.user_name)
        ))
    }

    fn build_user_privileges_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        Some(format!(
            "GRANT {} TO {};",
            oracle_user_role(request),
            self.quote_identifier(&request.user_name)
        ))
    }

    fn build_create_database_sql(
        &self,
        request: &crate::plugin::DatabaseOperationRequest,
    ) -> String {
        let schema_name = &request.database_name;
        let password = request
            .field_values
            .get("password")
            .map(|s| s.as_str())
            .unwrap_or("password");

        format!(
            "CREATE USER \"{}\" IDENTIFIED BY \"{}\";\nGRANT CONNECT, RESOURCE TO \"{}\";",
            schema_name.replace("\"", "\"\""),
            password.replace("\"", "\"\""),
            schema_name.replace("\"", "\"\"")
        )
    }

    fn build_modify_database_sql(
        &self,
        request: &crate::plugin::DatabaseOperationRequest,
    ) -> String {
        let schema_name = &request.database_name;
        let mut statements = Vec::new();

        if let Some(tablespace) = request.field_values.get("tablespace") {
            statements.push(format!(
                "ALTER USER \"{}\" DEFAULT TABLESPACE {}",
                schema_name.replace("\"", "\"\""),
                tablespace
            ));
        }

        if statements.is_empty() {
            format!("-- No modifications for schema \"{}\"", schema_name)
        } else {
            statements.join(";\n") + ";"
        }
    }

    fn build_drop_database_sql(&self, schema_name: &str) -> String {
        format!(
            "DROP USER \"{}\" CASCADE;",
            schema_name.replace("\"", "\"\"")
        )
    }

    fn drop_table(&self, _database: &str, schema: Option<&str>, table: &str) -> String {
        // Oracle uses schema.table format, database is ignored
        if let Some(schema) = schema {
            format!(
                "DROP TABLE {}.{} CASCADE CONSTRAINTS",
                self.quote_identifier(schema),
                self.quote_identifier(table)
            )
        } else {
            format!(
                "DROP TABLE {} CASCADE CONSTRAINTS",
                self.quote_identifier(table)
            )
        }
    }

    /// 结构同步不得隐式级联删除约束：依赖的外键由计划先行删除，
    /// 仍有引用时应让语句失败而不是静默级联。
    fn drop_table_for_schema_sync(
        &self,
        _database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> String {
        if let Some(schema) = schema {
            format!(
                "DROP TABLE {}.{}",
                self.quote_identifier(schema),
                self.quote_identifier(table)
            )
        } else {
            format!("DROP TABLE {}", self.quote_identifier(table))
        }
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
        schema: Option<&str>,
        source_table: &str,
        target_table: &str,
    ) -> String {
        let qualify = |table: &str| match schema {
            Some(schema) => format!(
                "{}.{}",
                self.quote_identifier(schema),
                self.quote_identifier(table)
            ),
            None => self.quote_identifier(table),
        };
        format!(
            "CREATE TABLE {} AS SELECT * FROM {};",
            qualify(target_table),
            qualify(source_table)
        )
    }

    fn drop_view(&self, _database: &str, view: &str) -> String {
        format!("DROP VIEW {}", self.quote_identifier(view))
    }

    fn build_column_def(&self, col: &ColumnDefinition) -> String {
        let mut def = String::new();
        def.push_str(&self.quote_identifier(&col.name));
        def.push(' ');

        let type_str = self.build_type_string(col);
        def.push_str(&type_str);

        if col.is_auto_increment {
            def.push_str(" GENERATED BY DEFAULT AS IDENTITY");
        }

        if let Some(default) = &col.default_value {
            if !default.is_empty() {
                def.push_str(&format!(" DEFAULT {}", default));
            }
        }

        if !col.is_nullable {
            def.push_str(" NOT NULL");
        }

        def
    }

    fn build_foreign_key_def(&self, foreign_key: &ForeignKeyDefinition) -> String {
        let columns = foreign_key
            .columns
            .iter()
            .map(|column| self.quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let ref_columns = foreign_key
            .ref_columns
            .iter()
            .map(|column| self.quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let referenced_table = match foreign_key.ref_schema.as_deref() {
            Some(schema) if !schema.trim().is_empty() => format!(
                "{}.{}",
                self.quote_identifier(schema),
                self.quote_identifier(&foreign_key.ref_table)
            ),
            _ => self.quote_identifier(&foreign_key.ref_table),
        };
        let mut definition = format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
            self.quote_identifier(&foreign_key.name),
            columns,
            referenced_table,
            ref_columns
        );
        if let Some(action) = Self::foreign_key_delete_action_sql(&foreign_key.on_delete) {
            definition.push_str(&format!(" ON DELETE {action}"));
        }
        definition
    }

    fn foreign_key_changed(
        &self,
        left: &ForeignKeyDefinition,
        right: &ForeignKeyDefinition,
    ) -> bool {
        left.columns != right.columns
            || left.ref_table != right.ref_table
            || left.ref_schema != right.ref_schema
            || left.ref_columns != right.ref_columns
            || Self::foreign_key_delete_action_sql(&left.on_delete)
                != Self::foreign_key_delete_action_sql(&right.on_delete)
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
        if !pk_columns.is_empty() {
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

        for comment_sql in self.design_comment_sql(design) {
            sql.push('\n');
            sql.push_str(&comment_sql);
        }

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

    fn build_limit_clause(&self) -> String {
        String::new()
    }

    fn build_where_and_limit_clause(
        &self,
        request: &TableSaveRequest,
        original_data: &[TableCellValue],
    ) -> (String, String) {
        let where_clause = self.build_table_change_where_clause(request, original_data);
        (where_clause, String::new())
    }

    fn build_alter_table_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let mut statements: Vec<String> = Vec::new();
        let table_name = self.quote_identifier(&new.table_name);

        let original_cols: std::collections::HashMap<&str, &ColumnDefinition> = original
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        let new_cols: std::collections::HashMap<&str, &ColumnDefinition> =
            new.columns.iter().map(|c| (c.name.as_str(), c)).collect();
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

        for (name, original_foreign_key) in &original_foreign_keys {
            match new_foreign_keys.get(name) {
                Some(new_foreign_key)
                    if !self.foreign_key_changed(original_foreign_key, new_foreign_key) => {}
                _ => statements.push(self.build_drop_foreign_key_sql(&new.table_name, name)),
            }
        }

        for name in original_cols.keys() {
            if !new_cols.contains_key(name) {
                statements.push(format!(
                    "ALTER TABLE {} DROP COLUMN {};",
                    table_name,
                    self.quote_identifier(name)
                ));
            }
        }

        for col in new.columns.iter() {
            if let Some(orig_col) = original_cols.get(col.name.as_str()) {
                if self.column_changed(orig_col, col) {
                    let col_name = self.quote_identifier(&col.name);
                    let type_str = self.build_type_string(col);
                    let null_str = if col.is_nullable { "NULL" } else { "NOT NULL" };

                    let mut modify_parts = vec![type_str];

                    if let Some(default) = &col.default_value {
                        if !default.is_empty() {
                            modify_parts.push(format!("DEFAULT {}", default));
                        }
                    } else if orig_col.default_value.is_some() {
                        modify_parts.push("DEFAULT NULL".to_string());
                    }

                    modify_parts.push(null_str.to_string());

                    statements.push(format!(
                        "ALTER TABLE {} MODIFY {} {};",
                        table_name,
                        col_name,
                        modify_parts.join(" ")
                    ));
                }
                if orig_col.comment != col.comment {
                    statements.push(self.column_comment_sql(
                        &new.table_name,
                        &col.name,
                        &col.comment,
                    ));
                }
            } else {
                let col_def = self.build_column_def(col);
                statements.push(format!("ALTER TABLE {} ADD {};", table_name, col_def));
                if !col.comment.is_empty() {
                    statements.push(self.column_comment_sql(
                        &new.table_name,
                        &col.name,
                        &col.comment,
                    ));
                }
            }
        }

        let original_indexes: std::collections::HashMap<&str, &IndexDefinition> = original
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i))
            .collect();
        let new_indexes: std::collections::HashMap<&str, &IndexDefinition> =
            new.indexes.iter().map(|i| (i.name.as_str(), i)).collect();

        for (name, idx) in &original_indexes {
            if !new_indexes.contains_key(name) {
                if idx.is_primary {
                    statements.push(format!("ALTER TABLE {} DROP PRIMARY KEY;", table_name));
                } else {
                    statements.push(format!("DROP INDEX {};", self.quote_identifier(name)));
                }
            }
        }

        for (name, idx) in &new_indexes {
            if !original_indexes.contains_key(name) {
                let idx_cols: Vec<String> = idx
                    .columns
                    .iter()
                    .map(|c| self.quote_identifier(c))
                    .collect();

                if idx.is_primary {
                    statements.push(format!(
                        "ALTER TABLE {} ADD PRIMARY KEY ({});",
                        table_name,
                        idx_cols.join(", ")
                    ));
                } else {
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
        }

        for (name, new_foreign_key) in &new_foreign_keys {
            match original_foreign_keys.get(name) {
                Some(original_foreign_key)
                    if !self.foreign_key_changed(original_foreign_key, new_foreign_key) => {}
                _ => statements
                    .push(self.build_add_foreign_key_sql(&new.table_name, new_foreign_key)),
            }
        }

        if original.options.comment != new.options.comment {
            statements.push(self.table_comment_sql(&new.table_name, &new.options.comment));
        }

        if statements.is_empty() {
            "-- No changes detected".to_string()
        } else {
            statements.join("\n")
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

fn parse_oracle_foreign_keys(rows: Vec<Vec<Option<String>>>) -> Vec<ForeignKeyDefinition> {
    let mut foreign_keys: Vec<ForeignKeyDefinition> = Vec::new();
    for row in rows {
        let value = |index: usize| {
            row.get(index)
                .and_then(|value| value.as_deref())
                .unwrap_or_default()
        };
        let name = value(0);
        if name.is_empty() {
            continue;
        }
        let on_delete = match value(5).trim().to_ascii_uppercase().as_str() {
            "CASCADE" => "CASCADE".to_string(),
            "SET NULL" => "SET NULL".to_string(),
            _ => "NO ACTION".to_string(),
        };
        let index = match foreign_keys
            .iter()
            .position(|foreign_key| foreign_key.name == name)
        {
            Some(index) => index,
            None => {
                foreign_keys.push(ForeignKeyDefinition {
                    name: name.to_string(),
                    columns: Vec::new(),
                    ref_table: value(3).to_string(),
                    ref_schema: Some(value(2).to_string()).filter(|schema| !schema.is_empty()),
                    ref_columns: Vec::new(),
                    on_delete,
                    // Oracle 不支持 ON UPDATE 子句。
                    on_update: "NO ACTION".to_string(),
                });
                foreign_keys.len() - 1
            }
        };

        foreign_keys[index].columns.push(value(1).to_string());
        foreign_keys[index].ref_columns.push(value(4).to_string());
    }
    foreign_keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::{ExecOptions, SqlSource};
    use crate::plugin::DatabasePlugin;
    use crate::plugin_manifest::{DatabaseActionId, DatabaseFormKind};
    use crate::types::{
        ColumnDefinition, ColumnInfo, ForeignKeyDefinition, IndexDefinition, TableCellChange,
        TableDesign, TableOptions, TableRowChange, TableSaveRequest,
    };
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    struct ExportDdlConnection {
        config: DbConnectionConfig,
        queries: Mutex<Vec<String>>,
    }

    impl ExportDdlConnection {
        fn new() -> Self {
            Self {
                config: DbConnectionConfig {
                    id: "oracle-export-ddl".to_string(),
                    name: "Oracle export DDL".to_string(),
                    database_type: DatabaseType::Oracle,
                    host: "localhost".to_string(),
                    port: 1521,
                    username: "APP".to_string(),
                    password: String::new(),
                    credential_reference: None,
                    database: Some("APP".to_string()),
                    service_name: Some("FREEPDB1".to_string()),
                    sid: None,
                    workspace_id: None,
                    proxy: None,
                    extra_params: Default::default(),
                },
                queries: Mutex::new(Vec::new()),
            }
        }

        fn queries(&self) -> Vec<String> {
            self.queries.lock().expect("queries mutex poisoned").clone()
        }
    }

    #[async_trait::async_trait]
    impl DbConnection for ExportDdlConnection {
        fn config(&self) -> &DbConnectionConfig {
            &self.config
        }

        fn set_config_database(&mut self, database: Option<String>) {
            self.config.database = database;
        }

        async fn connect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn disconnect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute(
            &self,
            _plugin: &dyn DatabasePlugin,
            _script: &str,
            _options: ExecOptions,
        ) -> Result<Vec<SqlResult>, DbError> {
            Err(DbError::query("execute should not be used by export tests"))
        }

        async fn query(&self, query: &str) -> Result<SqlResult, DbError> {
            self.queries
                .lock()
                .expect("queries mutex poisoned")
                .push(query.to_string());

            let rows = if query.contains("GET_DDL('TABLE'") {
                vec![vec![Some(
                    "CREATE TABLE \"APP\".\"ORDERS\" (
  \"TENANT_ID\" NUMBER GENERATED BY DEFAULT AS IDENTITY,
  \"ORDER_ID\" NUMBER NOT NULL,
  \"CUSTOMER_ID\" NUMBER,
  CONSTRAINT \"ORDERS_PK\" PRIMARY KEY (\"TENANT_ID\", \"ORDER_ID\"),
  CONSTRAINT \"ORDERS_CUSTOMER_FK\" FOREIGN KEY (\"CUSTOMER_ID\") REFERENCES \"APP\".\"CUSTOMERS\" (\"ID\") ON DELETE CASCADE,
  CONSTRAINT \"ORDERS_AMOUNT_CK\" CHECK (\"ORDER_ID\" > 0)
) TABLESPACE \"USERS\";"
                        .to_string(),
                )]]
            } else if query.contains("ALL_TAB_COMMENTS") {
                vec![vec![Some("Customer's orders".to_string())]]
            } else if query.contains("ALL_COL_COMMENTS") {
                vec![
                    vec![
                        Some("TENANT_ID".to_string()),
                        Some("Tenant identifier".to_string()),
                    ],
                    vec![
                        Some("ORDER_ID".to_string()),
                        Some("Order identifier".to_string()),
                    ],
                ]
            } else if query.contains("all_constraints c") {
                vec![vec![
                    Some("ORDERS_CUSTOMER_FK".to_string()),
                    Some("CUSTOMER_ID".to_string()),
                    Some("APP".to_string()),
                    Some("CUSTOMERS".to_string()),
                    Some("ID".to_string()),
                    Some("CASCADE".to_string()),
                ]]
            } else if query.contains("GET_DDL('INDEX'") {
                vec![vec![Some(
                    "CREATE INDEX \"APP\".\"IDX_ORDERS_CUSTOMER\" ON \"APP\".\"ORDERS\" (\"CUSTOMER_ID\") TABLESPACE \"USERS\";"
                        .to_string(),
                )]]
            } else {
                return Err(DbError::query(format!(
                    "unexpected Oracle export query: {query}"
                )));
            };

            Ok(SqlResult::Query(QueryResult {
                sql: query.to_string(),
                columns: vec![],
                column_meta: vec![],
                rows,
                binary_cells: vec![],
                elapsed_ms: 0,
                ..Default::default()
            }))
        }

        async fn current_database(&self) -> Result<Option<String>, DbError> {
            Ok(Some("APP".to_string()))
        }

        async fn switch_database(&self, _database: &str) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute_streaming(
            &self,
            _plugin: &dyn DatabasePlugin,
            _source: SqlSource,
            _options: ExecOptions,
            _sender: mpsc::Sender<crate::connection::StreamingProgress>,
        ) -> Result<(), DbError> {
            Ok(())
        }
    }

    fn create_plugin() -> OraclePlugin {
        OraclePlugin::new()
    }

    /// 模拟普通权限 Oracle 连接：`all_objects` 只能看到自己的对象，
    /// 但 `all_users` 能列出全部用户（schema）。
    struct SchemasConnection {
        config: DbConnectionConfig,
        queries: Mutex<Vec<String>>,
    }

    impl SchemasConnection {
        fn new() -> Self {
            Self {
                config: DbConnectionConfig {
                    id: "oracle-schemas".to_string(),
                    name: "Oracle schemas".to_string(),
                    database_type: DatabaseType::Oracle,
                    host: "localhost".to_string(),
                    port: 1521,
                    username: "APP".to_string(),
                    password: String::new(),
                    credential_reference: None,
                    database: Some("APP".to_string()),
                    service_name: Some("FREEPDB1".to_string()),
                    sid: None,
                    workspace_id: None,
                    proxy: None,
                    extra_params: Default::default(),
                },
                queries: Mutex::new(Vec::new()),
            }
        }

        fn queries(&self) -> Vec<String> {
            self.queries.lock().expect("queries mutex poisoned").clone()
        }
    }

    #[async_trait::async_trait]
    impl DbConnection for SchemasConnection {
        fn config(&self) -> &DbConnectionConfig {
            &self.config
        }

        fn set_config_database(&mut self, _database: Option<String>) {}

        async fn connect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn disconnect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute(
            &self,
            _plugin: &dyn DatabasePlugin,
            _script: &str,
            _options: ExecOptions,
        ) -> Result<Vec<SqlResult>, DbError> {
            Err(DbError::query("execute should not be used by schema tests"))
        }

        async fn query(&self, query: &str) -> Result<SqlResult, DbError> {
            self.queries
                .lock()
                .expect("queries mutex poisoned")
                .push(query.to_string());

            let first_cell = |values: &[&str]| {
                values
                    .iter()
                    .map(|value| Some(value.to_string()))
                    .map(|cell| vec![cell])
                    .collect::<Vec<_>>()
            };
            let rows = if query.contains("dba_users") {
                return Err(DbError::query("ORA-00942: table or view does not exist"));
            } else if query.contains("all_users") {
                first_cell(&["APP", "OTHER_USER", "SYS"])
            } else if query.contains("dual") {
                first_cell(&["APP"])
            } else {
                return Err(DbError::query(format!(
                    "unexpected Oracle schema query: {query}"
                )));
            };

            Ok(SqlResult::Query(QueryResult {
                sql: query.to_string(),
                columns: vec!["username".to_string()],
                column_meta: vec![],
                rows,
                binary_cells: vec![],
                elapsed_ms: 0,
                ..Default::default()
            }))
        }

        async fn current_database(&self) -> Result<Option<String>, DbError> {
            Ok(Some("APP".to_string()))
        }

        async fn switch_database(&self, _database: &str) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute_streaming(
            &self,
            _plugin: &dyn DatabasePlugin,
            _source: SqlSource,
            _options: ExecOptions,
            _sender: mpsc::Sender<crate::connection::StreamingProgress>,
        ) -> Result<(), DbError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn list_schemas_lists_all_users_for_normal_privilege() {
        let connection = SchemasConnection::new();
        let schemas = create_plugin()
            .list_schemas(&connection, "")
            .await
            .expect("listing schemas should succeed");

        assert_eq!(
            schemas,
            vec!["APP".to_string(), "OTHER_USER".to_string()],
            "普通权限下应通过 all_users 列出全部用户 schema，并过滤系统 schema"
        );
        let queries = connection.queries();
        assert!(
            queries.iter().any(|query| query.contains("all_users")),
            "降级链应包含 all_users 查询，实际 {queries:?}"
        );
    }

    #[tokio::test]
    async fn list_schemas_falls_back_to_current_user() {
        let connection = CurrentUserOnlyConnection::new();
        let schemas = create_plugin()
            .list_schemas(&connection, "")
            .await
            .expect("listing schemas should succeed");

        assert_eq!(schemas, vec!["APP".to_string()]);
    }

    /// 极端权限：dba_users / all_users 都不可见，只剩 SELECT USER FROM dual。
    struct CurrentUserOnlyConnection {
        config: DbConnectionConfig,
    }

    impl CurrentUserOnlyConnection {
        fn new() -> Self {
            Self {
                config: DbConnectionConfig {
                    id: "oracle-current-user".to_string(),
                    name: "Oracle current user".to_string(),
                    database_type: DatabaseType::Oracle,
                    host: "localhost".to_string(),
                    port: 1521,
                    username: "APP".to_string(),
                    password: String::new(),
                    credential_reference: None,
                    database: Some("APP".to_string()),
                    service_name: Some("FREEPDB1".to_string()),
                    sid: None,
                    workspace_id: None,
                    proxy: None,
                    extra_params: Default::default(),
                },
            }
        }
    }

    #[async_trait::async_trait]
    impl DbConnection for CurrentUserOnlyConnection {
        fn config(&self) -> &DbConnectionConfig {
            &self.config
        }

        fn set_config_database(&mut self, _database: Option<String>) {}

        async fn connect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn disconnect(&mut self) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute(
            &self,
            _plugin: &dyn DatabasePlugin,
            _script: &str,
            _options: ExecOptions,
        ) -> Result<Vec<SqlResult>, DbError> {
            Err(DbError::query("execute should not be used by schema tests"))
        }

        async fn query(&self, query: &str) -> Result<SqlResult, DbError> {
            if query.contains("dba_users") || query.contains("all_users") {
                return Err(DbError::query("ORA-00942: table or view does not exist"));
            }
            let rows = vec![vec![Some("APP".to_string())]];
            Ok(SqlResult::Query(QueryResult {
                sql: query.to_string(),
                columns: vec!["username".to_string()],
                column_meta: vec![],
                rows,
                binary_cells: vec![],
                elapsed_ms: 0,
                ..Default::default()
            }))
        }

        async fn current_database(&self) -> Result<Option<String>, DbError> {
            Ok(Some("APP".to_string()))
        }

        async fn switch_database(&self, _database: &str) -> Result<(), DbError> {
            Ok(())
        }

        async fn execute_streaming(
            &self,
            _plugin: &dyn DatabasePlugin,
            _source: SqlSource,
            _options: ExecOptions,
            _sender: mpsc::Sender<crate::connection::StreamingProgress>,
        ) -> Result<(), DbError> {
            Ok(())
        }
    }

    #[test]
    fn table_data_pagination_uses_oracle_11g_compatible_rownum() {
        let paginated_query = create_plugin().build_paginated_query(
            "SELECT ROWID AS \"__rowid__\", t.* FROM \"APP\".\"USERS\" t WHERE active = 1 ORDER BY created_at DESC",
            10,
            20,
            " ORDER BY created_at DESC",
        );
        let sql = paginated_query.sql;

        assert!(!sql.contains("OFFSET"));
        assert!(!sql.contains("FETCH NEXT"));
        assert!(sql.contains(
            "SELECT ROWID AS \"__rowid__\", t.* FROM \"APP\".\"USERS\" t WHERE active = 1 ORDER BY created_at DESC"
        ));
        assert!(sql.contains("WHERE ROWNUM <= 30"));
        assert!(sql.contains("\"__navop_pagination_rownum__\" > 20"));
    }

    #[test]
    fn first_page_pagination_does_not_expose_an_internal_column() {
        let paginated_query =
            create_plugin().build_paginated_query("SELECT * FROM \"USERS\"", 10, 0, "");

        assert_eq!(
            paginated_query.sql,
            "SELECT * FROM (SELECT * FROM \"USERS\") WHERE ROWNUM <= 10"
        );

        let mut query_result = QueryResult {
            sql: paginated_query.sql.clone(),
            columns: vec!["id".to_string()],
            column_meta: vec![],
            rows: vec![vec![Some("42".to_string())]],
            binary_cells: vec![],
            elapsed_ms: 0,
            ..Default::default()
        };
        paginated_query
            .strip_hidden_result_columns(&mut query_result)
            .unwrap();
        assert_eq!(query_result.columns, vec!["id"]);
    }

    #[tokio::test]
    async fn list_foreign_keys_maps_referenced_columns_and_actions() {
        let connection = ExportDdlConnection::new();
        let foreign_keys = create_plugin()
            .list_foreign_keys(&connection, "APP", Some("APP".to_string()), "ORDERS")
            .await
            .expect("Oracle foreign keys should load");

        assert_eq!(1, foreign_keys.len());
        let foreign_key = &foreign_keys[0];
        assert_eq!("ORDERS_CUSTOMER_FK", foreign_key.name);
        assert_eq!(vec!["CUSTOMER_ID"], foreign_key.columns);
        assert_eq!(Some("APP"), foreign_key.ref_schema.as_deref());
        assert_eq!("CUSTOMERS", foreign_key.ref_table);
        assert_eq!(vec!["ID"], foreign_key.ref_columns);
        assert_eq!("CASCADE", foreign_key.on_delete);
        assert_eq!("NO ACTION", foreign_key.on_update);
    }

    #[tokio::test]
    async fn export_table_create_sql_preserves_oracle_metadata() {
        let connection = ExportDdlConnection::new();
        let ddl = create_plugin()
            .export_table_create_sql(&connection, "APP", Some("APP"), "ORDERS")
            .await
            .expect("Oracle DDL export should succeed");

        assert!(ddl.contains("GENERATED BY DEFAULT AS IDENTITY"));
        assert!(ddl.contains("PRIMARY KEY (\"TENANT_ID\", \"ORDER_ID\")"));
        assert!(ddl.contains("FOREIGN KEY (\"CUSTOMER_ID\")"));
        assert!(ddl.contains("CHECK (\"ORDER_ID\" > 0)"));
        assert!(ddl.contains("TABLESPACE \"USERS\""));
        assert!(ddl.contains("COMMENT ON TABLE \"APP\".\"ORDERS\" IS 'Customer''s orders'"));
        assert!(
            ddl.contains(
                "COMMENT ON COLUMN \"APP\".\"ORDERS\".\"TENANT_ID\" IS 'Tenant identifier'"
            )
        );
        assert!(ddl.contains("CREATE INDEX \"APP\".\"IDX_ORDERS_CUSTOMER\""));

        let queries = connection.queries();
        assert_eq!(queries.len(), 4);
        assert!(queries[0].contains("GET_DDL('TABLE', 'ORDERS', 'APP')"));
        assert!(
            queries[3].contains("NOT EXISTS"),
            "constraint-backed indexes must be excluded"
        );
    }

    #[test]
    fn table_data_pagination_removes_internal_rownum_column() {
        let paginated_query =
            create_plugin().build_paginated_query("SELECT * FROM \"USERS\"", 10, 20, "");
        let mut query_result = QueryResult {
            sql: "test".to_string(),
            columns: vec![
                "__rowid__".to_string(),
                "id".to_string(),
                ORACLE_PAGINATION_ROWNUM_COLUMN.to_string(),
            ],
            column_meta: vec![
                crate::executor::QueryColumnMeta::new("__rowid__", "ROWID"),
                crate::executor::QueryColumnMeta::new("id", "NUMBER"),
                crate::executor::QueryColumnMeta::new(ORACLE_PAGINATION_ROWNUM_COLUMN, "NUMBER"),
            ],
            rows: vec![vec![
                Some("AAABBB".to_string()),
                Some("42".to_string()),
                Some("21".to_string()),
            ]],
            binary_cells: vec![crate::executor::BinaryCell {
                row_index: 0,
                column_index: 1,
                bytes: vec![42],
            }],
            elapsed_ms: 0,
            ..Default::default()
        };

        paginated_query
            .strip_hidden_result_columns(&mut query_result)
            .unwrap();

        assert_eq!(query_result.columns, vec!["__rowid__", "id"]);
        assert_eq!(
            query_result.rows,
            vec![vec![Some("AAABBB".to_string()), Some("42".to_string())]]
        );
        assert_eq!(query_result.column_meta.len(), 2);
        assert_eq!(query_result.binary_cells[0].column_index, 1);
    }

    fn user_request(
        user_name: &str,
        values: &[(&str, &str)],
    ) -> crate::plugin::DatabaseUserOperationRequest {
        crate::plugin::DatabaseUserOperationRequest {
            user_name: user_name.to_string(),
            host: None,
            database: None,
            field_values: values
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        }
    }

    fn column_info(name: &str, data_type: &str, is_primary_key: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            is_nullable: !is_primary_key,
            is_primary_key,
            default_value: None,
            comment: None,
            charset: None,
            collation: None,
            is_auto_increment: false,
        }
    }

    // ==================== Basic Plugin Info Tests ====================

    #[test]
    fn test_plugin_name() {
        let plugin = create_plugin();
        assert_eq!(plugin.name(), DatabaseType::Oracle);
    }

    #[test]
    fn test_quote_identifier() {
        let plugin = create_plugin();
        assert_eq!(plugin.quote_identifier("table_name"), "\"table_name\"");
        assert_eq!(plugin.quote_identifier("column"), "\"column\"");
        assert_eq!(plugin.quote_identifier("col\"umn"), "\"col\"\"umn\"");
    }

    #[test]
    fn test_capabilities_support_sequences() {
        let plugin = create_plugin();
        assert!(plugin.capabilities().supports_sequences);
    }

    #[test]
    fn test_capabilities_do_not_support_multi_row_values() {
        let plugin = create_plugin();

        assert!(!plugin.capabilities().supports_multi_row_values);
        assert!(!plugin.ui_manifest().capabilities.supports_multi_row_values);
    }

    #[test]
    fn test_capabilities_do_not_support_schema() {
        let plugin = create_plugin();
        assert!(!plugin.capabilities().supports_schema);
    }

    #[test]
    fn test_capabilities_support_users() {
        let capabilities = create_plugin().capabilities();

        assert!(capabilities.supports_users);
        assert!(capabilities.supports_user_create);
        assert!(capabilities.supports_user_edit);
        assert!(capabilities.supports_user_delete);
        assert!(capabilities.supports_user_privileges);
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
                DatabaseFormKind::CreateUser,
                DatabaseFormKind::EditUser,
                DatabaseFormKind::DeleteUser,
                DatabaseFormKind::UserPrivileges,
            ]
        );
        assert!(
            manifest
                .actions
                .actions
                .iter()
                .any(|action| action.id == DatabaseActionId::DeleteSchema)
        );
    }

    // ==================== DDL SQL Generation Tests ====================

    #[test]
    fn test_drop_table() {
        let plugin = create_plugin();
        let sql = plugin.drop_table("", Some("test_schema"), "users");
        assert!(sql.contains("DROP TABLE"));
        assert!(sql.contains("\"test_schema\""));
        assert!(sql.contains("\"users\""));
    }

    #[test]
    fn test_truncate_table() {
        let plugin = create_plugin();
        let sql = plugin.truncate_table("test_schema", "users");
        assert!(sql.contains("TRUNCATE TABLE"));
        assert!(sql.contains("\"users\""));
    }

    #[test]
    fn test_rename_table() {
        let plugin = create_plugin();
        let sql = plugin.rename_table("test_schema", "old_name", "new_name");
        assert!(sql.contains("ALTER TABLE"));
        assert!(sql.contains("RENAME TO"));
        assert!(sql.contains("\"old_name\""));
        assert!(sql.contains("\"new_name\""));
    }

    #[test]
    fn test_build_backup_table_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_backup_table_sql("test_db", Some("APP"), "orders", "orders_bak");
        assert_eq!(
            sql,
            "CREATE TABLE \"APP\".\"orders_bak\" AS SELECT * FROM \"APP\".\"orders\";"
        );
    }

    // ==================== Table Data Change SQL Tests ====================

    #[test]
    fn table_change_sql_chunks_long_clob_literals() {
        let plugin = create_plugin();
        let long_value = "a".repeat(ORACLE_SQL_LITERAL_CHUNK_BYTES + 50);
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "DOCS".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("BODY", "CLOB", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Updated {
                original_data: vec!["1".into(), "old".into()],
                changes: vec![TableCellChange {
                    column_index: 1,
                    column_name: "BODY".to_string(),
                    old_value: "old".into(),
                    new_value: long_value.into(),
                }],
                rowid: Some("AAABBB".to_string()),
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert!(sql.contains("TO_CLOB('"));
        assert!(sql.contains(" || TO_CLOB('"));
        assert!(sql.contains("WHERE ROWID = 'AAABBB'"));
    }

    #[test]
    fn table_change_sql_keeps_short_varchar_literal() {
        let plugin = create_plugin();
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "USERS".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("NAME", "VARCHAR2", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Updated {
                original_data: vec!["1".into(), "Bob".into()],
                changes: vec![TableCellChange {
                    column_index: 1,
                    column_name: "NAME".to_string(),
                    old_value: "Bob".into(),
                    new_value: "Alice's".into(),
                }],
                rowid: Some("AAABBB".to_string()),
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert_eq!(
            "UPDATE \"APP\".\"USERS\" SET \"NAME\" = 'Alice''s' WHERE ROWID = 'AAABBB';",
            sql
        );
    }

    #[test]
    fn table_change_sql_chunks_long_varchar_without_lob_constructor() {
        let plugin = create_plugin();
        let long_value = "b".repeat(ORACLE_SQL_LITERAL_CHUNK_BYTES + 20);
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "USERS".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("NOTE", "VARCHAR2", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Updated {
                original_data: vec!["1".into(), "old".into()],
                changes: vec![TableCellChange {
                    column_index: 1,
                    column_name: "NOTE".to_string(),
                    old_value: "old".into(),
                    new_value: long_value.into(),
                }],
                rowid: Some("AAABBB".to_string()),
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert!(sql.contains("\"NOTE\" = '"));
        assert!(sql.contains("' || '"));
        assert!(!sql.contains("TO_CLOB("));
        assert!(!sql.contains("TO_NCLOB("));
    }

    #[test]
    fn table_change_sql_formats_oracle_date_literals() {
        let plugin = create_plugin();
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "EVENTS".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("STARTED_AT", "DATE", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Added {
                data: vec!["1".into(), "2026-06-21 14:05:06".into()],
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert_eq!(
            "INSERT INTO \"APP\".\"EVENTS\" (\"ID\", \"STARTED_AT\") VALUES (1, TO_DATE('2026-06-21 14:05:06', 'YYYY-MM-DD HH24:MI:SS'));",
            sql
        );
    }

    #[test]
    fn table_change_sql_formats_oracle_timestamp_literals() {
        let plugin = create_plugin();
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "EVENTS".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("CREATED_AT", "TIMESTAMP(6)", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Updated {
                original_data: vec!["1".into(), "2026-06-21 14:05:06".into()],
                changes: vec![TableCellChange {
                    column_index: 1,
                    column_name: "CREATED_AT".to_string(),
                    old_value: "2026-06-21 14:05:06".into(),
                    new_value: "2026-06-21 14:05:06.123456".into(),
                }],
                rowid: Some("AAABBB".to_string()),
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert_eq!(
            "UPDATE \"APP\".\"EVENTS\" SET \"CREATED_AT\" = TO_TIMESTAMP('2026-06-21 14:05:06.123456', 'YYYY-MM-DD HH24:MI:SS.FF6') WHERE ROWID = 'AAABBB';",
            sql
        );
    }

    #[test]
    fn table_change_sql_formats_oracle_timestamp_tz_literals() {
        let plugin = create_plugin();
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "EVENTS".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("UPDATED_AT", "TIMESTAMP WITH TIME ZONE", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Added {
                data: vec!["1".into(), "2026-06-21 14:05:06 +08:00".into()],
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert_eq!(
            "INSERT INTO \"APP\".\"EVENTS\" (\"ID\", \"UPDATED_AT\") VALUES (1, TO_TIMESTAMP_TZ('2026-06-21 14:05:06 +08:00', 'YYYY-MM-DD HH24:MI:SS TZH:TZM'));",
            sql
        );
    }

    #[test]
    fn table_change_sql_formats_oracle_scalar_and_binary_literals() {
        let plugin = create_plugin();
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "TYPED_VALUES".to_string(),
            columns: vec![
                column_info("ID", "NUMBER", true),
                column_info("ENABLED", "BOOLEAN", false),
                column_info("PAYLOAD", "RAW(16)", false),
                column_info("LABEL", "VARCHAR2(20)", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Added {
                data: vec![
                    "12.50".into(),
                    "true".into(),
                    TableCellValue::Binary(vec![0xde, 0xad, 0xbe, 0xef]),
                    "1".into(),
                ],
            }],
        };

        assert_eq!(
            "INSERT INTO \"APP\".\"TYPED_VALUES\" (\"ID\", \"ENABLED\", \"PAYLOAD\", \"LABEL\") VALUES (12.50, TRUE, HEXTORAW('deadbeef'), '1');",
            plugin.generate_table_changes_sql(&request)
        );
    }

    #[test]
    fn table_change_sql_distinguishes_null_from_literal_null_text() {
        let plugin = create_plugin();
        let request = TableSaveRequest {
            database: String::new(),
            schema: Some("APP".to_string()),
            table: "MESSAGES".to_string(),
            columns: vec![
                column_info("NULLABLE_VALUE", "VARCHAR2", false),
                column_info("LITERAL_NULL", "VARCHAR2", false),
            ],
            index_infos: vec![],
            changes: vec![TableRowChange::Added {
                data: vec![TableCellValue::Null, "NULL".into()],
            }],
        };

        let sql = plugin.generate_table_changes_sql(&request);

        assert_eq!(
            "INSERT INTO \"APP\".\"MESSAGES\" (\"NULLABLE_VALUE\", \"LITERAL_NULL\") VALUES (NULL, 'NULL');",
            sql
        );
    }

    #[test]
    fn oracle_lob_literal_chunks_escape_quotes_once() {
        let expr = oracle_lob_literal_expr("a'b", None);

        assert_eq!("TO_CLOB('a''b')", expr);
    }

    #[test]
    fn test_drop_view() {
        let plugin = create_plugin();
        let sql = plugin.drop_view("test_schema", "my_view");
        assert!(sql.contains("DROP VIEW"));
        assert!(sql.contains("\"my_view\""));
    }

    #[test]
    fn test_build_list_users_sql() {
        let plugin = create_plugin();
        let sql = plugin
            .build_list_users_sql(Some("appdb"))
            .expect("Oracle supports user listing");

        assert!(sql.contains("FROM all_users"));
        assert!(sql.contains("username"));
        assert!(sql.contains("user_id"));
    }

    #[test]
    fn test_build_oracle_user_operation_sql() {
        let plugin = create_plugin();
        let request = user_request("APP\"USER", &[("password", "pa\"ss"), ("role", "CONNECT")]);

        assert_eq!(
            Some(
                "CREATE USER \"APP\"\"USER\" IDENTIFIED BY \"pa\"\"ss\";\nGRANT CONNECT TO \"APP\"\"USER\";"
                    .to_string()
            ),
            plugin.build_create_user_sql(&request)
        );
        assert_eq!(
            Some("ALTER USER \"APP\"\"USER\" IDENTIFIED BY \"pa\"\"ss\";".to_string()),
            plugin.build_modify_user_sql(&request)
        );
        assert_eq!(
            Some("DROP USER \"APP\"\"USER\" CASCADE;".to_string()),
            plugin.build_drop_user_sql(&request)
        );
        assert_eq!(
            Some("GRANT CONNECT TO \"APP\"\"USER\";".to_string()),
            plugin.build_user_privileges_sql(&request)
        );
    }

    // ==================== Database/Schema Operations Tests ====================

    #[test]
    fn test_build_create_database_sql() {
        let plugin = create_plugin();
        let mut field_values = HashMap::new();
        field_values.insert("password".to_string(), "secret123".to_string());

        let request = crate::plugin::DatabaseOperationRequest {
            database_name: "new_schema".to_string(),
            field_values,
        };

        let sql = plugin.build_create_database_sql(&request);
        assert!(sql.contains("CREATE USER"));
        assert!(sql.contains("\"new_schema\""));
        assert!(sql.contains("IDENTIFIED BY"));
        assert!(sql.contains("GRANT CONNECT, RESOURCE"));
    }

    #[test]
    fn test_build_modify_database_sql_with_tablespace() {
        let plugin = create_plugin();
        let mut field_values = HashMap::new();
        field_values.insert("tablespace".to_string(), "USERS".to_string());

        let request = crate::plugin::DatabaseOperationRequest {
            database_name: "my_schema".to_string(),
            field_values,
        };

        let sql = plugin.build_modify_database_sql(&request);
        assert!(sql.contains("ALTER USER"));
        assert!(sql.contains("\"my_schema\""));
        assert!(sql.contains("DEFAULT TABLESPACE"));
    }

    #[test]
    fn test_build_modify_database_sql_no_changes() {
        let plugin = create_plugin();
        let field_values = HashMap::new();

        let request = crate::plugin::DatabaseOperationRequest {
            database_name: "my_schema".to_string(),
            field_values,
        };

        let sql = plugin.build_modify_database_sql(&request);
        assert!(sql.contains("--"));
    }

    #[test]
    fn test_build_drop_database_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_drop_database_sql("old_schema");
        assert!(sql.contains("DROP USER"));
        assert!(sql.contains("\"old_schema\""));
        assert!(sql.contains("CASCADE"));
    }

    // ==================== Column Definition Tests ====================

    #[test]
    fn test_build_column_def_simple() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("id")
            .data_type("NUMBER")
            .nullable(false)
            .primary_key(true);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("\"id\""));
        assert!(def.contains("NUMBER"));
        assert!(def.contains("NOT NULL"));
    }

    #[test]
    fn test_build_column_def_varchar2() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("name")
            .data_type("VARCHAR2")
            .length(100)
            .nullable(true);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("\"name\""));
        assert!(def.contains("VARCHAR2(100)"));
        assert!(!def.contains("NOT NULL"));
    }

    #[test]
    fn test_build_column_def_number_with_precision() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("price")
            .data_type("NUMBER")
            .length(10)
            .nullable(false);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("\"price\""));
        assert!(def.contains("NUMBER(10)"));
    }

    #[test]
    fn test_build_column_def_with_default() {
        let plugin = create_plugin();
        let mut col = ColumnDefinition::new("status")
            .data_type("NUMBER")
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
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("NUMBER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("name")
                    .data_type("VARCHAR2")
                    .length(100),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);
        assert!(sql.contains("CREATE TABLE \"users\""));
        assert!(sql.contains("\"id\""));
        assert!(sql.contains("NUMBER"));
        assert!(sql.contains("\"name\""));
        assert!(sql.contains("VARCHAR2(100)"));
        assert!(sql.contains("PRIMARY KEY"));
    }

    #[test]
    fn test_build_create_table_sql_with_comments() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("VARCHAR2")
                    .length(100)
                    .comment("Display name"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions {
                comment: "User table".to_string(),
                ..TableOptions::default()
            },
        };

        let sql = plugin.build_create_table_sql(&design);
        assert!(sql.contains("COMMENT ON TABLE \"users\" IS 'User table';"));
        assert!(sql.contains("COMMENT ON COLUMN \"users\".\"name\" IS 'Display name';"));
    }

    #[test]
    fn test_build_create_table_sql_with_indexes() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "orders".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("NUMBER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("user_id")
                    .data_type("NUMBER")
                    .nullable(false),
                ColumnDefinition::new("email")
                    .data_type("VARCHAR2")
                    .length(100),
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
            database_name: "test_schema".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("NUMBER")
                    .nullable(false),
                ColumnDefinition::new("order_id")
                    .data_type("NUMBER")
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
                on_update: String::new(),
            }],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);

        assert!(sql.contains(
            "CONSTRAINT \"fk_order_items_order\" FOREIGN KEY (\"order_id\") REFERENCES \"orders\" (\"id\") ON DELETE CASCADE"
        ));
    }

    #[test]
    fn test_build_create_table_sql_omits_unsupported_foreign_key_on_update() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("order_id").data_type("NUMBER"),
            ],
            indexes: vec![],
            foreign_keys: vec![ForeignKeyDefinition {
                name: "fk_order_items_order".to_string(),
                columns: vec!["order_id".to_string()],
                ref_table: "orders".to_string(),
                ref_schema: None,
                ref_columns: vec!["id".to_string()],
                on_delete: "SET NULL".to_string(),
                on_update: "CASCADE".to_string(),
            }],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);

        assert!(sql.contains("ON DELETE SET NULL"));
        assert!(!sql.contains("ON UPDATE"));
    }

    #[test]
    fn test_build_create_table_sql_with_date_column() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "events".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("NUMBER")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("created_at")
                    .data_type("DATE")
                    .nullable(false),
                ColumnDefinition::new("updated_at")
                    .data_type("TIMESTAMP")
                    .nullable(true),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);
        assert!(sql.contains("\"created_at\""));
        assert!(sql.contains("DATE"));
        assert!(sql.contains("\"updated_at\""));
        assert!(sql.contains("TIMESTAMP"));
    }

    // ==================== ALTER TABLE Tests ====================

    #[test]
    fn test_build_alter_table_sql_add_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("id").data_type("NUMBER")],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("email")
                    .data_type("VARCHAR2")
                    .length(100),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("ADD"));
        assert!(sql.contains("\"email\""));
    }

    #[test]
    fn test_build_alter_table_sql_drop_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("old_column")
                    .data_type("VARCHAR2")
                    .length(50),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("id").data_type("NUMBER")],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("DROP COLUMN"));
        assert!(sql.contains("\"old_column\""));
    }

    #[test]
    fn test_build_alter_table_sql_modify_column_default_and_null() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("status")
                    .data_type("VARCHAR2")
                    .length(20)
                    .default_value("'A'"),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("status")
                    .data_type("VARCHAR2")
                    .length(20)
                    .nullable(false),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("MODIFY"));
        assert!(sql.contains("DEFAULT NULL"));
        assert!(sql.contains("NOT NULL"));
    }

    #[test]
    fn test_build_alter_table_sql_updates_comments_only() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("VARCHAR2")
                    .length(50),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };
        let new = TableDesign {
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("VARCHAR2")
                    .length(50)
                    .comment("Display name"),
            ],
            options: TableOptions {
                comment: "User table".to_string(),
                ..TableOptions::default()
            },
            ..original.clone()
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("COMMENT ON TABLE \"users\" IS 'User table';"));
        assert!(sql.contains("COMMENT ON COLUMN \"users\".\"name\" IS 'Display name';"));
    }

    #[test]
    fn test_build_alter_table_sql_add_unique_index() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("email")
                    .data_type("VARCHAR2")
                    .length(100),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("email")
                    .data_type("VARCHAR2")
                    .length(100),
            ],
            indexes: vec![
                IndexDefinition::new("idx_email")
                    .columns(vec!["email".to_string()])
                    .unique(true),
            ],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("CREATE UNIQUE INDEX"));
        assert!(sql.contains("\"idx_email\""));
        assert!(sql.contains("\"email\""));
    }

    #[test]
    fn test_build_alter_table_sql_add_and_drop_foreign_keys() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("order_id").data_type("NUMBER"),
                ColumnDefinition::new("legacy_order_id").data_type("NUMBER"),
            ],
            indexes: vec![],
            foreign_keys: vec![ForeignKeyDefinition {
                name: "fk_order_items_legacy".to_string(),
                columns: vec!["legacy_order_id".to_string()],
                ref_table: "orders".to_string(),
                ref_schema: None,
                ref_columns: vec!["id".to_string()],
                on_delete: String::new(),
                on_update: String::new(),
            }],
            options: TableOptions::default(),
        };
        let new = TableDesign {
            database_name: "test_schema".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("NUMBER"),
                ColumnDefinition::new("order_id").data_type("NUMBER"),
            ],
            indexes: vec![],
            foreign_keys: vec![ForeignKeyDefinition {
                name: "fk_order_items_order".to_string(),
                columns: vec!["order_id".to_string()],
                ref_table: "orders".to_string(),
                ref_schema: None,
                ref_columns: vec!["id".to_string()],
                on_delete: "CASCADE".to_string(),
                on_update: String::new(),
            }],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);

        assert!(
            sql.contains("ALTER TABLE \"order_items\" DROP CONSTRAINT \"fk_order_items_legacy\";")
        );
        assert!(
            sql.find("DROP CONSTRAINT \"fk_order_items_legacy\"")
                .unwrap()
                < sql.find("DROP COLUMN \"legacy_order_id\"").unwrap()
        );
        assert!(sql.contains(
            "ALTER TABLE \"order_items\" ADD CONSTRAINT \"fk_order_items_order\" FOREIGN KEY (\"order_id\") REFERENCES \"orders\" (\"id\") ON DELETE CASCADE;"
        ));
    }

    // ==================== Completion Info Tests ====================

    #[test]
    fn test_get_completion_info() {
        let plugin = create_plugin();
        let info = plugin.get_completion_info();

        assert!(!info.keywords.is_empty());
        assert!(!info.functions.is_empty());
        assert!(!info.operators.is_empty());
        assert!(!info.data_types.is_empty());
        assert!(!info.snippets.is_empty());

        assert!(info.keywords.iter().any(|(k, _)| *k == "ROWNUM"));
        assert!(info.keywords.iter().any(|(k, _)| *k == "DUAL"));
        assert!(info.functions.iter().any(|(f, _)| f.starts_with("NVL(")));
        assert!(info.functions.iter().any(|(f, _)| f.starts_with("TO_CHAR")));
        assert!(info.data_types.iter().any(|(t, _)| *t == "VARCHAR2"));
        assert!(info.data_types.iter().any(|(t, _)| *t == "NUMBER"));
    }

    #[test]
    fn test_completion_info_has_oracle_specific_types() {
        let plugin = create_plugin();
        let info = plugin.get_completion_info();

        assert!(info.data_types.iter().any(|(t, _)| *t == "CLOB"));
        assert!(info.data_types.iter().any(|(t, _)| *t == "BLOB"));
        assert!(info.data_types.iter().any(|(t, _)| *t == "XMLTYPE"));
        assert!(info.data_types.iter().any(|(t, _)| t.contains("TIMESTAMP")));
    }

    #[test]
    fn test_completion_info_has_oracle_specific_functions() {
        let plugin = create_plugin();
        let info = plugin.get_completion_info();

        assert!(info.functions.iter().any(|(f, _)| f.starts_with("DECODE")));
        assert!(info.functions.iter().any(|(f, _)| f.starts_with("LISTAGG")));
        assert!(
            info.functions
                .iter()
                .any(|(f, _)| f.starts_with("SYS_GUID"))
        );
    }

    #[test]
    fn view_definition_uses_dbms_metadata_with_typed_object_kind() {
        let view = OraclePlugin::view_definition_sql(Some("APP"), "V'1", false);
        assert!(view.contains("DBMS_METADATA.GET_DDL('VIEW', 'V''1', 'APP')"));
        let materialized = OraclePlugin::view_definition_sql(None, "MV1", true);
        assert!(materialized.contains("DBMS_METADATA.GET_DDL('MATERIALIZED_VIEW', 'MV1')"));
        assert!(create_plugin().supports_view_definition());
    }
}
