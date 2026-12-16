use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use crate::types::ObjectViewColumn as Column;
use anyhow::Result;
use one_core::storage::{DatabaseType, DbConnectionConfig};
use regex::Regex;
use rust_i18n::t;
use tracing::info;

use crate::SqlFormatOptions;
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
use crate::mssql::connection::MssqlDbConnection;
use crate::plugin::{
    DatabasePlugin, DatabaseUserOperationRequest, PaginatedQuery, SqlCompletionInfo,
};
use crate::plugin_manifest::{
    DatabaseActionId, DatabaseActionManifest, DatabaseActionPlacement, DatabaseActionToolbarScope,
    DatabaseCapabilities, DatabaseFormFieldType, DatabaseFormKind, DatabaseFormManifest,
    DatabaseUiCapabilities, DatabaseUiManifest, FormSelectOption, ReferenceDataKind,
};
use crate::schema_preferences::{SchemaFilterProfile, filter_schemas};
use crate::types::*;

/// MSSQL 元数据里的布尔值渲染形式不统一：typed 解码后的 `bit` 是 `true`/`false`，
/// 而 SQL 里 `CASE ... THEN 1 ELSE 0 END` 这类表达式是 `1`/`0`。
/// 二者都要能识别为真，否则索引唯一性这类标志会被误判为假。
fn mssql_text_is_true(text: &str) -> bool {
    text == "1" || text.eq_ignore_ascii_case("true")
}

/// SQL Server 从兼容级别 110（SQL Server 2012）开始支持 `OFFSET … FETCH NEXT`。
///
/// 从旧版本还原的库即使挂在 2012+ 实例上，兼容级别仍可能停在 100；此时任何
/// OFFSET/FETCH 分页都会报 “'OFFSET' 附近有语法错误”和“FETCH 语句中选项 NEXT
/// 的用法无效”，表预览因此整页空白（issue #471）。
const MSSQL_OFFSET_FETCH_MIN_COMPATIBILITY_LEVEL: i64 = 110;

/// 回退分页在结果集里追加的行号列，展示前由 [`PaginatedQuery`] 去掉。
const MSSQL_PAGINATION_ROW_NUMBER_COLUMN: &str = "__navop_pagination_rownum__";

fn mssql_offset_fetch_supported(compatibility_level: i64) -> bool {
    compatibility_level >= MSSQL_OFFSET_FETCH_MIN_COMPATIBILITY_LEVEL
}

fn mssql_compatibility_level_sql(database: &str) -> String {
    let database = database.trim().replace('\'', "''");
    if database.is_empty() {
        "SELECT compatibility_level FROM sys.databases WHERE database_id = DB_ID()".to_string()
    } else {
        format!("SELECT compatibility_level FROM sys.databases WHERE name = N'{database}'")
    }
}

/// 探测连接的目标数据库能否使用 OFFSET/FETCH。
///
/// 探测本身失败（权限、非 SQL Server 驱动等）时返回 `true`，保持修复前的行为，
/// 避免把与兼容级别无关的方言差异误判成旧库。
pub(crate) async fn mssql_supports_offset_fetch(
    connection: &dyn DbConnection,
    database: &str,
) -> Result<bool> {
    let sql = mssql_compatibility_level_sql(database);
    let query_result = match connection.query(&sql).await {
        Ok(SqlResult::Query(query_result)) => query_result,
        _ => return Ok(true),
    };
    let Some(compatibility_level) = crate::metadata_read::metadata_integer(&query_result, 0, 0)?
    else {
        return Ok(true);
    };
    Ok(mssql_offset_fetch_supported(compatibility_level))
}

/// 取 `ORDER BY` 子句里的排序表达式；没有排序时用 SQL Server 的任意顺序写法。
fn mssql_pagination_order_by(order_clause: &str) -> &str {
    let order_clause = order_clause.trim();
    order_clause
        .strip_prefix("ORDER BY")
        .or_else(|| order_clause.strip_prefix("order by"))
        .map(str::trim)
        .filter(|body| !body.is_empty())
        .unwrap_or("(SELECT NULL)")
}

/// 兼容级别 < 110 时的分页：用 `ROW_NUMBER()` 包装派生表，兼容 SQL Server 2005+。
///
/// 派生表里不允许出现 `ORDER BY`，所以 `base_sql` 必须不含排序子句，排序表达式
/// 由 `order_clause` 单独传入并放进 `ROW_NUMBER() OVER (...)`。
pub(crate) fn mssql_legacy_paginated_query(
    base_sql: &str,
    limit: usize,
    offset: usize,
    order_clause: &str,
) -> PaginatedQuery {
    let order_by = mssql_pagination_order_by(order_clause);
    let rownum = MSSQL_PAGINATION_ROW_NUMBER_COLUMN;
    let first_row = offset.saturating_add(1);
    let last_row = offset.saturating_add(limit);
    PaginatedQuery::new(format!(
        "SELECT * FROM (SELECT *, ROW_NUMBER() OVER (ORDER BY {order_by}) AS [{rownum}] FROM ({base_sql}) AS [navop_pagination_source]) AS [navop_pagination_page] WHERE [{rownum}] BETWEEN {first_row} AND {last_row} ORDER BY [{rownum}]"
    ))
    .with_hidden_result_column(rownum)
}

/// MSSQL data types (name, description)
pub const MSSQL_DATA_TYPES: &[(&str, &str)] = &[
    ("BIT", "Boolean (0/1)"),
    ("TINYINT", "1 byte integer (0-255)"),
    ("SMALLINT", "2 byte integer"),
    ("INT", "4 byte integer"),
    ("BIGINT", "8 byte integer"),
    ("DECIMAL", "Fixed-point number"),
    ("NUMERIC", "Fixed-point number"),
    ("MONEY", "Currency (8 bytes)"),
    ("SMALLMONEY", "Currency (4 bytes)"),
    ("FLOAT", "Floating point"),
    ("REAL", "Single-precision float"),
    ("CHAR", "Fixed-length string"),
    ("VARCHAR", "Variable-length string"),
    ("TEXT", "Large text (deprecated)"),
    ("NCHAR", "Fixed-length Unicode string"),
    ("NVARCHAR", "Variable-length Unicode string"),
    ("NTEXT", "Large Unicode text (deprecated)"),
    ("BINARY", "Fixed-length binary"),
    ("VARBINARY", "Variable-length binary"),
    ("IMAGE", "Large binary (deprecated)"),
    ("DATE", "Date only"),
    ("TIME", "Time only"),
    ("DATETIME", "Date and time (legacy)"),
    ("DATETIME2", "High precision datetime"),
    ("SMALLDATETIME", "Low precision datetime"),
    ("DATETIMEOFFSET", "Datetime with timezone"),
    ("TIMESTAMP", "Row version number"),
    ("UNIQUEIDENTIFIER", "GUID"),
    ("XML", "XML document"),
    ("SQL_VARIANT", "Variable type"),
    ("GEOGRAPHY", "Spatial geography data"),
    ("GEOMETRY", "Spatial geometry data"),
];

/// Fix MSSQL bracket identifier spacing issue
/// sql format formats [name] as [ name ], this fixes it back
fn fix_mssql_brackets(sql: &str) -> String {
    let re = Regex::new(r"\[\s*([^\]]+?)\s*\]").expect("Invalid regex");
    re.replace_all(sql, "[$1]").to_string()
}

/// MSSQL database plugin implementation (stateless)
pub struct MsSqlPlugin;

static MSSQL_UI_MANIFEST: LazyLock<DatabaseUiManifest> = LazyLock::new(build_mssql_ui_manifest);

impl MsSqlPlugin {
    pub fn new() -> Self {
        Self
    }
}

fn build_mssql_ui_manifest() -> DatabaseUiManifest {
    let mut forms = vec![
        mssql_connection_form(),
        mssql_database_form(false),
        mssql_database_form(true),
        mssql_schema_form(),
    ];
    forms.extend(mssql_user_forms());

    DatabaseUiManifest {
        capabilities: DatabaseUiCapabilities {
            supports_schema: true,
            supports_multi_row_values: true,
            supports_users: true,
            supports_user_create: true,
            supports_user_edit: true,
            supports_user_delete: true,
            supports_user_privileges: true,
            supports_sequences: true,
            supports_functions: true,
            supports_procedures: true,
            supports_triggers: true,
            supports_table_collation: true,
            ..DatabaseUiCapabilities::default()
        },
        forms,
        actions: mssql_action_manifest(),
        ..DatabaseUiManifest::default()
    }
}

fn mssql_string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn mssql_nstring_literal(value: &str) -> String {
    format!("N'{}'", value.replace('\'', "''"))
}

fn mssql_table_comment_sql(table_name: &str, comment: &str, operation: &str) -> String {
    format!(
        "EXEC sp_{operation}extendedproperty @name=N'MS_Description', @value={}, @level0type=N'SCHEMA', @level0name=N'dbo', @level1type=N'TABLE', @level1name={};",
        mssql_nstring_literal(comment),
        mssql_nstring_literal(table_name)
    )
}

fn mssql_drop_table_comment_sql(table_name: &str) -> String {
    format!(
        "EXEC sp_dropextendedproperty @name=N'MS_Description', @level0type=N'SCHEMA', @level0name=N'dbo', @level1type=N'TABLE', @level1name={};",
        mssql_nstring_literal(table_name)
    )
}

fn mssql_column_comment_sql(
    table_name: &str,
    column_name: &str,
    comment: &str,
    operation: &str,
) -> String {
    format!(
        "EXEC sp_{operation}extendedproperty @name=N'MS_Description', @value={}, @level0type=N'SCHEMA', @level0name=N'dbo', @level1type=N'TABLE', @level1name={}, @level2type=N'COLUMN', @level2name={};",
        mssql_nstring_literal(comment),
        mssql_nstring_literal(table_name),
        mssql_nstring_literal(column_name)
    )
}

fn mssql_drop_column_comment_sql(table_name: &str, column_name: &str) -> String {
    format!(
        "EXEC sp_dropextendedproperty @name=N'MS_Description', @level0type=N'SCHEMA', @level0name=N'dbo', @level1type=N'TABLE', @level1name={}, @level2type=N'COLUMN', @level2name={};",
        mssql_nstring_literal(table_name),
        mssql_nstring_literal(column_name)
    )
}

fn mssql_export_row_value(row: &[Option<String>], index: usize) -> Option<&str> {
    row.get(index).and_then(|value| value.as_deref())
}

fn mssql_export_required_row_value(
    row: &[Option<String>],
    index: usize,
    field: &str,
) -> Result<String> {
    mssql_export_row_value(row, index)
        .map(str::to_string)
        .ok_or_else(|| anyhow::anyhow!("SQL Server export returned NULL {field}"))
}

fn mssql_export_bool(row: &[Option<String>], index: usize) -> bool {
    matches!(
        mssql_export_row_value(row, index)
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "t" | "yes")
    )
}

fn mssql_export_normalize_ddl(sql: &str) -> Option<String> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    (!sql.is_empty()).then(|| sql.to_string())
}

fn mssql_export_referential_action(action: &str) -> Option<&'static str> {
    match action.trim().to_ascii_uppercase().as_str() {
        "" => None,
        "NO_ACTION" | "NO ACTION" => Some("NO ACTION"),
        "CASCADE" => Some("CASCADE"),
        "SET_NULL" | "SET NULL" => Some("SET NULL"),
        "SET_DEFAULT" | "SET DEFAULT" => Some("SET DEFAULT"),
        _ => None,
    }
}

async fn mssql_export_query_rows(
    connection: &dyn DbConnection,
    query: &str,
) -> Result<Vec<Vec<Option<String>>>> {
    match connection
        .query(query)
        .await
        .map_err(|error| anyhow::anyhow!("SQL Server export query failed: {error}"))?
    {
        // 保留 legacy：SHOW CREATE/导出会把这些行整体交给列/键/索引解析器，
        // 迁移到 metadata_read 需重构解析器边界，暂不改动。
        SqlResult::Query(result) => Ok(result.rows),
        SqlResult::Exec(_) => Err(anyhow::anyhow!(
            "SQL Server export metadata query returned an execution result"
        )),
        SqlResult::Error(error) => Err(anyhow::anyhow!(
            "SQL Server export metadata query failed: {}",
            error.message
        )),
    }
}

fn mssql_view_definition_sql(database: &str, schema: &str, view: &str) -> String {
    let database = database.trim();
    let database_prefix = if database.is_empty() {
        String::new()
    } else {
        format!("[{}].", database.replace(']', "]]"))
    };
    format!(
        r#"
        SELECT CAST(sm.definition AS NVARCHAR(MAX)) AS view_definition
        FROM {database_prefix}sys.views v
        INNER JOIN {database_prefix}sys.schemas s ON v.schema_id = s.schema_id
        INNER JOIN {database_prefix}sys.sql_modules sm ON sm.object_id = v.object_id
        WHERE s.name = N'{schema}' AND v.name = N'{view}'
        "#,
        schema = schema.replace('\'', "''"),
        view = view.replace('\'', "''"),
    )
}

fn mssql_referential_action_label(action: &str) -> String {
    action.trim().replace('_', " ")
}

/// `sys.foreign_keys` 明细查询（列顺序：约束名、列序号、列名、引用 schema、引用表、
/// 引用列、删除动作、更新动作）。导出建表与 `list_foreign_keys` 共用，避免两处漂移。
fn mssql_foreign_keys_sql(
    database_identifier: &str,
    schema_literal: &str,
    table_literal: &str,
) -> String {
    format!(
        r#"
        SELECT
            fk.name AS constraint_name,
            fkc.constraint_column_id,
            pc.name AS column_name,
            rs.name AS referenced_schema,
            rt.name AS referenced_table,
            rc.name AS referenced_column,
            fk.delete_referential_action_desc AS on_delete,
            fk.update_referential_action_desc AS on_update
        FROM [{database_identifier}].sys.foreign_keys fk
        INNER JOIN [{database_identifier}].sys.tables pt
            ON pt.object_id = fk.parent_object_id
        INNER JOIN [{database_identifier}].sys.schemas ps
            ON ps.schema_id = pt.schema_id
        INNER JOIN [{database_identifier}].sys.foreign_key_columns fkc
            ON fkc.constraint_object_id = fk.object_id
        INNER JOIN [{database_identifier}].sys.columns pc
            ON pc.object_id = fkc.parent_object_id
            AND pc.column_id = fkc.parent_column_id
        INNER JOIN [{database_identifier}].sys.tables rt
            ON rt.object_id = fk.referenced_object_id
        INNER JOIN [{database_identifier}].sys.schemas rs
            ON rs.schema_id = rt.schema_id
        INNER JOIN [{database_identifier}].sys.columns rc
            ON rc.object_id = fkc.referenced_object_id
            AND rc.column_id = fkc.referenced_column_id
        WHERE ps.name = N'{schema_literal}'
            AND pt.name = N'{table_literal}'
        ORDER BY fk.name, fkc.constraint_column_id
        "#
    )
}

fn parse_mssql_foreign_keys(rows: Vec<Vec<Option<String>>>) -> Vec<ForeignKeyDefinition> {
    let mut foreign_keys: Vec<ForeignKeyDefinition> = Vec::new();
    for row in rows {
        let name = mssql_export_row_value(&row, 0).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let index = match foreign_keys
            .iter()
            .position(|foreign_key| foreign_key.name == name)
        {
            Some(index) => index,
            None => {
                let referenced_schema = mssql_export_row_value(&row, 3)
                    .unwrap_or_default()
                    .to_string();
                foreign_keys.push(ForeignKeyDefinition {
                    name: name.to_string(),
                    columns: Vec::new(),
                    ref_table: mssql_export_row_value(&row, 4)
                        .unwrap_or_default()
                        .to_string(),
                    ref_schema: Some(referenced_schema).filter(|schema| !schema.is_empty()),
                    ref_columns: Vec::new(),
                    on_delete: mssql_referential_action_label(
                        mssql_export_row_value(&row, 6).unwrap_or_default(),
                    ),
                    on_update: mssql_referential_action_label(
                        mssql_export_row_value(&row, 7).unwrap_or_default(),
                    ),
                });
                foreign_keys.len() - 1
            }
        };

        foreign_keys[index].columns.push(
            mssql_export_row_value(&row, 2)
                .unwrap_or_default()
                .to_string(),
        );
        foreign_keys[index].ref_columns.push(
            mssql_export_row_value(&row, 5)
                .unwrap_or_default()
                .to_string(),
        );
    }
    foreign_keys
}

fn mssql_comment_operation(original: &str, new: &str) -> Option<&'static str> {
    if original == new {
        None
    } else if new.is_empty() {
        Some("drop")
    } else if original.is_empty() {
        Some("add")
    } else {
        Some("update")
    }
}

fn mssql_user_password(request: &DatabaseUserOperationRequest) -> &str {
    request
        .field_values
        .get("password")
        .map(String::as_str)
        .filter(|password| !password.is_empty())
        .unwrap_or("change_me")
}

fn mssql_user_role(request: &DatabaseUserOperationRequest) -> &str {
    match request.field_values.get("role").map(String::as_str) {
        Some("db_datareader") => "db_datareader",
        Some("db_datawriter") => "db_datawriter",
        Some("db_owner") => "db_owner",
        _ => "db_datareader",
    }
}

fn mssql_user_forms() -> Vec<DatabaseFormManifest> {
    vec![
        mssql_user_form(DatabaseFormKind::CreateUser, true, false),
        mssql_user_form(DatabaseFormKind::EditUser, true, false),
        mssql_user_form(DatabaseFormKind::DeleteUser, false, false),
        mssql_user_form(DatabaseFormKind::UserPrivileges, false, true),
    ]
}

fn mssql_user_form(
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
                .with_default("db_datareader")
                .with_options(vec![
                    option("db_datareader", "DatabaseUser.role_datareader"),
                    option("db_datawriter", "DatabaseUser.role_datawriter"),
                    option("db_owner", "DatabaseUser.role_owner"),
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

fn mssql_connection_form() -> DatabaseFormManifest {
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
                    .with_placeholder("My SQL Server Database")
                    .with_default("Local SQL Server"),
                    field("host", "ConnectionForm.host", DatabaseFormFieldType::Text)
                        .with_placeholder("localhost")
                        .with_default("localhost"),
                    field("port", "ConnectionForm.port", DatabaseFormFieldType::Number)
                        .with_placeholder("1433")
                        .with_default("1433"),
                    field(
                        "username",
                        "ConnectionForm.username",
                        DatabaseFormFieldType::Text,
                    )
                    .with_placeholder("sa")
                    .with_default("sa"),
                    field(
                        "password",
                        "ConnectionForm.password",
                        DatabaseFormFieldType::Password,
                    )
                    .with_placeholder("Enter password"),
                    field(
                        "database",
                        "ConnectionForm.database",
                        DatabaseFormFieldType::Text,
                    )
                    .optional()
                    .with_placeholder("database name (optional)"),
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
                    field(
                        "application_name",
                        "ConnectionForm.application_name",
                        DatabaseFormFieldType::Text,
                    )
                    .optional()
                    .with_placeholder("Application Name"),
                ];
                fields.extend(schema_preference_fields());
                tab("advanced", "ConnectionForm.advanced", fields)
            },
            tab(
                "ssl",
                "ConnectionForm.ssl",
                vec![
                    field(
                        "encrypt",
                        "ConnectionForm.encrypt",
                        DatabaseFormFieldType::Select,
                    )
                    .optional()
                    .with_default("off")
                    .with_options(vec![
                        option("off", "ConnectionForm.encrypt_off"),
                        option("on", "ConnectionForm.encrypt_on"),
                        option("required", "ConnectionForm.encrypt_strict"),
                    ]),
                    field(
                        "trust_cert",
                        "ConnectionForm.trust_certificate",
                        DatabaseFormFieldType::Select,
                    )
                    .optional()
                    .with_default("true")
                    .with_options(yes_no_options()),
                ],
            ),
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
                        .with_placeholder("1433"),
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

fn mssql_database_form(is_edit_mode: bool) -> DatabaseFormManifest {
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
                    "collation",
                    "Database.collation",
                    DatabaseFormFieldType::Select,
                )
                .optional()
                .with_default("Chinese_PRC_CI_AS")
                .with_options_source(ReferenceDataKind::MsSqlCollations),
            ],
        )],
    }
}

fn mssql_schema_form() -> DatabaseFormManifest {
    DatabaseFormManifest {
        kind: DatabaseFormKind::CreateSchema,
        title_i18n_key: "Database.new_schema".into(),
        submit_i18n_key: "Common.create".into(),
        tabs: vec![tab(
            "general",
            "ConnectionForm.general",
            vec![
                field("name", "Database.schema_name", DatabaseFormFieldType::Text)
                    .with_placeholder("Database.enter_schema_name"),
                field(
                    "comment",
                    "Database.remark",
                    DatabaseFormFieldType::TextArea,
                )
                .optional()
                .with_rows(3)
                .with_placeholder("Database.enter_remark"),
            ],
        )],
    }
}

fn mssql_action_manifest() -> DatabaseActionManifest {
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
            action_with_scope(
                DatabaseActionId::CreateDatabase,
                "Database.new_database",
                vec![DbNodeType::Connection],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::CurrentNode),
            ),
            action_with_scope(
                DatabaseActionId::EditDatabase,
                "Database.edit_database",
                vec![DbNodeType::Database],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action(
                DatabaseActionId::CreateSchema,
                "Database.new_schema",
                vec![DbNodeType::Database],
                DatabaseActionPlacement::Both,
            )
            .with_toolbar_scope(DatabaseActionToolbarScope::CurrentNode),
            action(
                DatabaseActionId::CloseDatabase,
                "Database.close_database",
                vec![DbNodeType::Database],
                DatabaseActionPlacement::ContextMenu,
            )
            .always_enabled(),
            action_with_scope(
                DatabaseActionId::DeleteDatabase,
                "Database.delete_database",
                vec![DbNodeType::Database],
                DatabaseActionPlacement::Both,
                false,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action_with_scope(
                DatabaseActionId::DeleteSchema,
                "Database.delete_schema",
                vec![DbNodeType::Schema],
                DatabaseActionPlacement::Both,
                true,
                Some(DatabaseActionToolbarScope::SelectedRow),
            ),
            action(
                DatabaseActionId::DesignTable,
                "Table.new_table",
                vec![
                    DbNodeType::Database,
                    DbNodeType::Schema,
                    DbNodeType::TablesFolder,
                ],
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
                vec![DbNodeType::Database, DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::DumpSqlData,
                "ImportExport.export_data",
                vec![DbNodeType::Database, DbNodeType::Table],
                DatabaseActionPlacement::ContextMenu,
            ),
            action(
                DatabaseActionId::DumpSqlStructureAndData,
                "ImportExport.export_structure_and_data",
                vec![DbNodeType::Database, DbNodeType::Table],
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
                DatabaseActionId::CreateNewQuery,
                "Query.new_query",
                vec![
                    DbNodeType::Database,
                    DbNodeType::Schema,
                    DbNodeType::QueriesFolder,
                ],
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
impl DatabasePlugin for MsSqlPlugin {
    fn import_atomicity(&self) -> ImportAtomicity {
        ImportAtomicity::Atomic
    }

    fn name(&self) -> DatabaseType {
        DatabaseType::MSSQL
    }

    fn quote_identifier(&self, identifier: &str) -> String {
        format!("[{}]", identifier.replace("]", "]]"))
    }

    fn capabilities(&self) -> DatabaseCapabilities {
        DatabaseUiCapabilities {
            supports_schema: true,
            supports_multi_row_values: true,
            supports_sequences: true,
            supports_functions: true,
            supports_procedures: true,
            supports_triggers: true,
            supports_users: true,
            supports_user_create: true,
            supports_user_edit: true,
            supports_user_delete: true,
            supports_user_privileges: true,
            supports_table_collation: true,
            ..DatabaseUiCapabilities::default()
        }
    }

    fn ui_manifest(&self) -> DatabaseUiManifest {
        MSSQL_UI_MANIFEST.clone()
    }

    fn resolve_reference_data(
        &self,
        kind: ReferenceDataKind,
        context: &HashMap<String, String>,
    ) -> Vec<FormSelectOption> {
        match kind {
            ReferenceDataKind::MsSqlCharsets => self
                .get_charsets()
                .into_iter()
                .map(|charset| FormSelectOption {
                    value: charset.name,
                    label_i18n_key: charset.description,
                })
                .collect(),
            ReferenceDataKind::MsSqlCollations => {
                let charset = context
                    .get("charset")
                    .cloned()
                    .unwrap_or_else(|| "Chinese_PRC".to_string());
                self.get_collations(&charset)
                    .into_iter()
                    .map(|collation| FormSelectOption {
                        value: collation.name.clone(),
                        label_i18n_key: collation.name,
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn get_completion_info(&self) -> SqlCompletionInfo {
        SqlCompletionInfo {
            keywords: vec![
                // MSSQL-specific keywords
                ("IDENTITY", "Auto-increment column"),
                ("CLUSTERED", "Clustered index"),
                ("NONCLUSTERED", "Non-clustered index"),
                ("FILEGROUP", "Filegroup specification"),
                ("GO", "Batch separator"),
                ("TRY", "Begin try block"),
                ("CATCH", "Begin catch block"),
                ("THROW", "Throw exception"),
                ("RAISERROR", "Raise error"),
                ("EXEC", "Execute stored procedure"),
                ("EXECUTE", "Execute SQL statement"),
                ("WAITFOR", "Wait for time/statement"),
                ("TOP", "Limit rows"),
                ("OFFSET", "Skip rows"),
                ("FETCH", "Fetch rows"),
                ("PARTITION BY", "Partition window function"),
                ("PIVOT", "Pivot rows to columns"),
                ("UNPIVOT", "Unpivot columns to rows"),
                ("CROSS APPLY", "Apply right expression for each left row"),
                ("OUTER APPLY", "Outer apply"),
                ("MERGE", "Merge statement"),
                ("OUTPUT", "Output clause"),
                ("INSERTED", "Inserted pseudo table"),
                ("DELETED", "Deleted pseudo table"),
                ("OVER", "Window function"),
                ("ROW_NUMBER", "Row number window function"),
            ],
            functions: vec![
                // MSSQL-specific functions
                ("LEN(str)", "String length"),
                ("DATALENGTH(expr)", "Data length in bytes"),
                ("CHARINDEX(substr, str)", "Find substring position"),
                ("PATINDEX(pattern, str)", "Pattern index"),
                ("STUFF(str, start, len, new)", "Replace part of string"),
                ("REPLICATE(str, count)", "Repeat string"),
                ("QUOTENAME(str)", "Quote identifier"),
                ("FORMAT(value, format)", "Format value"),
                ("ISNULL(expr, alt)", "Return alt if expr is NULL"),
                ("COALESCE(expr1, expr2, ...)", "Return first non-NULL"),
                ("NULLIF(expr1, expr2)", "Return NULL if equal"),
                ("IIF(cond, then, else)", "Conditional expression"),
                ("CHOOSE(index, val1, val2, ...)", "Choose value by index"),
                ("CAST(expr AS type)", "Type conversion"),
                ("CONVERT(type, expr)", "Type conversion"),
                ("TRY_CAST(expr AS type)", "Safe type conversion"),
                ("TRY_CONVERT(type, expr)", "Safe type conversion"),
                ("GETDATE()", "Current datetime"),
                ("GETUTCDATE()", "Current UTC datetime"),
                ("SYSDATETIME()", "High precision datetime"),
                ("DATEADD(part, num, date)", "Add interval to date"),
                ("DATEDIFF(part, date1, date2)", "Difference between dates"),
                ("DATEPART(part, date)", "Extract date part"),
                ("YEAR(date)", "Extract year"),
                ("MONTH(date)", "Extract month"),
                ("DAY(date)", "Extract day"),
                ("EOMONTH(date)", "End of month"),
                ("DATEFROMPARTS(y,m,d)", "Create date from parts"),
                ("ROUND(num, decimals)", "Round number"),
                ("CEILING(num)", "Ceiling function"),
                ("FLOOR(num)", "Floor function"),
                ("ABS(num)", "Absolute value"),
                ("POWER(x, y)", "Power function"),
                ("SQRT(num)", "Square root"),
                ("RAND()", "Random number 0-1"),
                ("NEWID()", "Generate GUID"),
                ("NEWSEQUENTIALID()", "Generate sequential GUID"),
                ("SCOPE_IDENTITY()", "Last identity value"),
                ("@@IDENTITY", "Last identity value"),
                ("@@ROWCOUNT", "Affected rows count"),
                ("@@VERSION", "SQL Server version"),
                ("DB_NAME()", "Current database name"),
                ("USER_NAME()", "Current user name"),
                ("OBJECT_NAME(id)", "Object name by ID"),
                ("OBJECT_ID(name)", "Object ID by name"),
                ("STRING_AGG(col, sep)", "Aggregate strings"),
                ("STRING_SPLIT(str, sep)", "Split string to table"),
                ("JSON_VALUE(json, path)", "Extract JSON scalar"),
                ("JSON_QUERY(json, path)", "Extract JSON object/array"),
                ("OPENJSON(json)", "Parse JSON to table"),
                ("FOR JSON", "Format result as JSON"),
                ("OPENXML(doc, xpath)", "Parse XML to table"),
                ("ISJSON(expr)", "Check if valid JSON"),
            ],
            operators: vec![
                ("+=", "Add and assign"),
                ("-=", "Subtract and assign"),
                ("*=", "Multiply and assign"),
                ("/=", "Divide and assign"),
                ("%=", "Modulo and assign"),
                ("!=", "Not equal"),
                ("!<", "Not less than"),
                ("!>", "Not greater than"),
            ],
            data_types: MSSQL_DATA_TYPES.to_vec(),
            snippets: vec![
                (
                    "crt",
                    "CREATE TABLE $1 (\n  id INT IDENTITY(1,1) PRIMARY KEY,\n  $2\n)",
                    "Create table",
                ),
                ("idx", "CREATE INDEX $1 ON $2 ($3)", "Create index"),
                ("alt", "ALTER TABLE $1 ADD $2", "Add column"),
                ("jn", "JOIN $1 ON $2.$3 = $4.$5", "Join clause"),
                ("lj", "LEFT JOIN $1 ON $2.$3 = $4.$5", "Left join clause"),
                (
                    "sp",
                    "CREATE PROCEDURE $1\nAS\nBEGIN\n  $2\nEND",
                    "Create stored procedure",
                ),
                (
                    "try",
                    "BEGIN TRY\n  $1\nEND TRY\nBEGIN CATCH\n  SELECT ERROR_MESSAGE()\nEND CATCH",
                    "Try-catch block",
                ),
            ],
        }
        .with_standard_sql()
    }

    async fn create_connection(
        &self,
        config: DbConnectionConfig,
    ) -> Result<Box<dyn DbConnection + Send + Sync>, DbError> {
        info!(
            "[MSSQL Plugin] Creating connection to {}:{}",
            config.host, config.port
        );
        let mut conn = MssqlDbConnection::new(config);
        conn.connect().await?;
        info!("[MSSQL Plugin] Connection created successfully");
        Ok(Box::new(conn))
    }

    async fn list_databases(&self, connection: &dyn DbConnection) -> Result<Vec<String>> {
        info!("[MSSQL Plugin] Listing databases...");
        let result = connection.query(
            "SELECT name FROM sys.databases WHERE name NOT IN ('master', 'tempdb', 'model', 'msdb') ORDER BY name"
        ).await.map_err(|e| anyhow::anyhow!("Failed to list databases: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut databases = Vec::new();
            for row_index in 0..query_result.rows.len() {
                if let Some(name) =
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                {
                    databases.push(name);
                }
            }
            info!("[MSSQL Plugin] Found {} databases", databases.len());
            Ok(databases)
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    async fn list_databases_view(&self, connection: &dyn DbConnection) -> Result<ObjectView> {
        let sql = r#"
            SELECT
                d.name,
                SUSER_SNAME(d.owner_sid) as owner,
                d.create_date,
                d.compatibility_level,
                d.collation_name
            FROM sys.databases d
            WHERE d.name NOT IN ('master', 'tempdb', 'model', 'msdb')
            ORDER BY d.name
        "#;

        let result = connection
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list databases: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_integer(&query_result, row_index, 3)?
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 4, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("owner", "ObjectView.columns.owner").width(120.0),
            Column::localized("created", "ObjectView.columns.created").width(180.0),
            Column::localized("compat_level", "ObjectView.columns.compatibility_level")
                .width(100.0),
            Column::localized("collation", "ObjectView.columns.collation").width(200.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Database,
            title: t!("ObjectView.titles.databases").to_string(),
        })
    }

    async fn list_databases_detailed(
        &self,
        connection: &dyn DbConnection,
    ) -> Result<Vec<DatabaseInfo>> {
        let sql = r#"
            SELECT
                d.name,
                SUSER_SNAME(d.owner_sid) as owner,
                d.create_date,
                d.collation_name,
                COUNT(t.name) as table_count
            FROM sys.databases d
            LEFT JOIN sys.tables t ON d.database_id = DB_ID(d.name)
            WHERE d.name NOT IN ('master', 'tempdb', 'model', 'msdb')
            GROUP BY d.name, d.owner_sid, d.create_date, d.collation_name
            ORDER BY d.name
        "#;

        let result = connection
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list databases: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut databases = Vec::new();
            for row_index in 0..query_result.rows.len() {
                databases.push(DatabaseInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    charset: None,
                    collation: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        3,
                        "utf8mb4",
                    )?,
                    size: None,
                    table_count: crate::metadata_read::metadata_integer(
                        &query_result,
                        row_index,
                        4,
                    )?,
                    comment: None,
                });
            }
            Ok(databases)
        } else {
            Ok(vec![])
        }
    }

    fn sql_dialect(&self) -> Box<dyn sqlparser::dialect::Dialect> {
        Box::new(sqlparser::dialect::MsSqlDialect {})
    }

    fn format_sql_with_options(&self, sql: &str, options: SqlFormatOptions) -> String {
        fix_mssql_brackets(&crate::format_sql_with_options(sql, options))
    }

    async fn list_schemas(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<Vec<String>> {
        let sql = format!(
            r#"
            SELECT s.name
            FROM [{database}].sys.schemas s
            ORDER BY s.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list schemas: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut schemas = Vec::new();
            for row_index in 0..query_result.rows.len() {
                if let Some(schema) =
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                {
                    schemas.push(schema);
                }
            }
            Ok(filter_schemas(
                connection.config(),
                SchemaFilterProfile::MsSql,
                schemas,
            ))
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    // === Database/Schema Level Operations ===

    async fn list_schemas_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                s.name AS schema_name,
                dp.name AS owner,
                (SELECT COUNT(*) FROM [{database}].sys.tables t WHERE t.schema_id = s.schema_id) AS table_count
            FROM [{database}].sys.schemas s
            LEFT JOIN [{database}].sys.database_principals dp ON s.principal_id = dp.principal_id
            WHERE s.name NOT IN (
                'INFORMATION_SCHEMA', 'sys',
                'db_owner', 'db_accessadmin', 'db_securityadmin', 'db_ddladmin',
                'db_backupoperator', 'db_datareader', 'db_datawriter',
                'db_denydatareader', 'db_denydatawriter'
            )
            ORDER BY s.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list schemas: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let columns = vec![
                Column::localized("name", "ObjectView.columns.name").width(180.0),
                Column::localized("owner", "ObjectView.columns.owner").width(120.0),
                Column::localized("tables", "ObjectView.columns.tables")
                    .width(80.0)
                    .text_right(),
            ];

            let mut rows: Vec<Vec<String>> = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_integer(&query_result, row_index, 2)?
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "0".to_string()),
                ]);
            }

            Ok(ObjectView {
                db_node_type: DbNodeType::Schema,
                title: t!("ObjectView.counts.schemas", count = rows.len()).to_string(),
                columns,
                rows,
            })
        } else {
            Err(anyhow::anyhow!("Unexpected result type"))
        }
    }

    async fn list_tables(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<TableInfo>> {
        let schema_filter = match &schema {
            Some(s) => format!("AND s.name = '{}'", s.replace("'", "''")),
            None => String::new(),
        };
        let sql = format!(
            r#"
            SELECT
                t.name AS table_name,
                s.name AS schema_name,
                CAST(ep.value AS NVARCHAR(MAX)) AS table_comment,
                t.create_date
            FROM [{database}].sys.tables t
            INNER JOIN [{database}].sys.schemas s ON t.schema_id = s.schema_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = t.object_id
                AND ep.minor_id = 0
                AND ep.name = 'MS_Description'
            WHERE 1=1 {schema_filter}
            ORDER BY s.name, t.name
            "#,
            database = database.replace("]", "]]"),
            schema_filter = schema_filter
        );

        let result = connection
            .query(&sql)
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
                    schema: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        1,
                        "utf8mb4",
                    )?,
                    comment: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        2,
                        "utf8mb4",
                    )?,
                    engine: None,
                    create_time: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        3,
                        "utf8mb4",
                    )?,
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
        database: &str,
        schema: Option<String>,
    ) -> Result<ObjectView> {
        let schema_filter = match &schema {
            Some(s) => format!("AND s.name = '{}'", s.replace("'", "''")),
            None => String::new(),
        };
        let sql = format!(
            r#"
            SELECT
                t.name AS table_name,
                s.name AS schema_name,
                CAST(ep.value AS NVARCHAR(MAX)) AS table_comment,
                t.create_date
            FROM [{database}].sys.tables t
            INNER JOIN [{database}].sys.schemas s ON t.schema_id = s.schema_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = t.object_id
                AND ep.minor_id = 0
                AND ep.name = 'MS_Description'
            WHERE 1=1 {schema_filter}
            ORDER BY s.name, t.name
            "#,
            database = database.replace("]", "]]"),
            schema_filter = schema_filter
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list tables: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 3, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("schema", "ObjectView.columns.schema").width(100.0),
            Column::localized("comment", "ObjectView.columns.comment").width(250.0),
            Column::localized("created", "ObjectView.columns.created").width(150.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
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
        let schema_val = schema.unwrap_or_else(|| "dbo".to_string());
        let sql = format!(
            r#"
            SELECT
                c.name AS column_name,
                ty.name + CASE
                    WHEN ty.name IN ('varchar', 'nvarchar', 'char', 'nchar', 'binary', 'varbinary')
                        THEN '(' + CASE WHEN c.max_length = -1 THEN 'MAX' ELSE CAST(CASE WHEN ty.name LIKE 'n%' THEN c.max_length/2 ELSE c.max_length END AS VARCHAR) END + ')'
                    WHEN ty.name IN ('decimal', 'numeric')
                        THEN '(' + CAST(c.precision AS VARCHAR) + ',' + CAST(c.scale AS VARCHAR) + ')'
                    ELSE ''
                END AS data_type,
                c.is_nullable,
                dc.definition AS default_value,
                c.is_identity,
                CAST(ep.value AS NVARCHAR(MAX)) AS column_comment,
                CASE WHEN ic.column_id IS NOT NULL THEN 1 ELSE 0 END AS is_primary_key
            FROM [{database}].sys.columns c
            INNER JOIN [{database}].sys.tables t ON c.object_id = t.object_id
            INNER JOIN [{database}].sys.schemas s ON t.schema_id = s.schema_id
            INNER JOIN [{database}].sys.types ty ON c.user_type_id = ty.user_type_id
            LEFT JOIN [{database}].sys.default_constraints dc ON c.default_object_id = dc.object_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = c.object_id
                AND ep.minor_id = c.column_id
                AND ep.name = 'MS_Description'
            LEFT JOIN [{database}].sys.indexes i
                ON i.object_id = t.object_id AND i.is_primary_key = 1
            LEFT JOIN [{database}].sys.index_columns ic
                ON ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.column_id = c.column_id
            WHERE s.name = '{schema}' AND t.name = '{table}'
            ORDER BY c.column_id
            "#,
            database = database.replace("]", "]]"),
            schema = schema_val.replace("'", "''"),
            table = table.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list columns: {}", e))?;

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
                let is_nullable = cell(2)?.map(|v| mssql_text_is_true(&v)).unwrap_or(true);
                let is_primary_key = cell(6)?.map(|v| v == "1").unwrap_or(false);
                // `c.is_identity` 在 SQL 里一直有查，但以前没读：设计器拿不到 IDENTITY，
                // 重建列时会丢自增。
                let is_auto_increment = cell(4)?.map(|v| mssql_text_is_true(&v)).unwrap_or(false);
                columns.push(ColumnInfo {
                    name: cell(0)?.unwrap_or_default(),
                    data_type: cell(1)?.unwrap_or_default(),
                    is_nullable,
                    is_primary_key,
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

    async fn export_table_create_sql(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<&str>,
        table: &str,
    ) -> Result<String> {
        let schema = schema
            .map(str::trim)
            .filter(|schema| !schema.is_empty())
            .unwrap_or("dbo");
        let database_identifier = database.replace(']', "]]");
        let schema_literal = schema.replace('\'', "''");
        let table_literal = table.replace('\'', "''");
        let table_reference = self.format_export_table_reference(database, Some(schema), table);

        let columns_sql = format!(
            r#"
            SELECT
                c.column_id,
                c.name AS column_name,
                CASE
                    WHEN c.is_computed = 1 THEN NULL
                    WHEN ty.is_user_defined = 1 OR ty.is_assembly_type = 1
                        THEN QUOTENAME(tys.name) + '.' + QUOTENAME(ty.name)
                    WHEN ty.name IN ('varchar', 'char', 'varbinary', 'binary')
                        THEN ty.name + '(' + CASE
                            WHEN c.max_length = -1 THEN 'MAX'
                            ELSE CONVERT(varchar(10), c.max_length)
                        END + ')'
                    WHEN ty.name IN ('nvarchar', 'nchar')
                        THEN ty.name + '(' + CASE
                            WHEN c.max_length = -1 THEN 'MAX'
                            ELSE CONVERT(varchar(10), c.max_length / 2)
                        END + ')'
                    WHEN ty.name IN ('decimal', 'numeric')
                        THEN ty.name + '(' + CONVERT(varchar(10), c.precision) + ',' +
                            CONVERT(varchar(10), c.scale) + ')'
                    WHEN ty.name IN ('datetime2', 'datetimeoffset', 'time')
                        THEN ty.name + '(' + CONVERT(varchar(10), c.scale) + ')'
                    WHEN ty.name = 'float'
                        THEN ty.name + '(' + CONVERT(varchar(10), c.precision) + ')'
                    ELSE ty.name
                END AS type_sql,
                c.is_nullable,
                c.is_identity,
                CONVERT(nvarchar(128), ic.seed_value) AS identity_seed,
                CONVERT(nvarchar(128), ic.increment_value) AS identity_increment,
                c.is_computed,
                cc.definition AS computed_definition,
                cc.is_persisted,
                dc.name AS default_name,
                dc.definition AS default_definition,
                CAST(ep.value AS nvarchar(max)) AS column_comment
            FROM [{database_identifier}].sys.columns c
            INNER JOIN [{database_identifier}].sys.tables t
                ON t.object_id = c.object_id
            INNER JOIN [{database_identifier}].sys.schemas s
                ON s.schema_id = t.schema_id
            INNER JOIN [{database_identifier}].sys.types ty
                ON ty.user_type_id = c.user_type_id
            LEFT JOIN [{database_identifier}].sys.schemas tys
                ON tys.schema_id = ty.schema_id
            LEFT JOIN [{database_identifier}].sys.identity_columns ic
                ON ic.object_id = c.object_id
                AND ic.column_id = c.column_id
            LEFT JOIN [{database_identifier}].sys.computed_columns cc
                ON cc.object_id = c.object_id
                AND cc.column_id = c.column_id
            LEFT JOIN [{database_identifier}].sys.default_constraints dc
                ON dc.parent_object_id = c.object_id
                AND dc.parent_column_id = c.column_id
            LEFT JOIN [{database_identifier}].sys.extended_properties ep
                ON ep.class = 1
                AND ep.major_id = c.object_id
                AND ep.minor_id = c.column_id
                AND ep.name = N'MS_Description'
            WHERE s.name = N'{schema_literal}'
                AND t.name = N'{table_literal}'
            ORDER BY c.column_id
            "#
        );
        let column_rows = mssql_export_query_rows(connection, &columns_sql).await?;
        if column_rows.is_empty() {
            return Ok(String::new());
        }

        let keys_sql = format!(
            r#"
            SELECT
                kc.name AS constraint_name,
                CASE kc.type WHEN 'PK' THEN 'PK' WHEN 'UQ' THEN 'UQ' END AS constraint_kind,
                i.type_desc AS index_type,
                ic.key_ordinal,
                c.name AS column_name,
                ic.is_descending_key
            FROM [{database_identifier}].sys.key_constraints kc
            INNER JOIN [{database_identifier}].sys.tables t
                ON t.object_id = kc.parent_object_id
            INNER JOIN [{database_identifier}].sys.schemas s
                ON s.schema_id = t.schema_id
            INNER JOIN [{database_identifier}].sys.indexes i
                ON i.object_id = kc.parent_object_id
                AND i.index_id = kc.unique_index_id
            INNER JOIN [{database_identifier}].sys.index_columns ic
                ON ic.object_id = i.object_id
                AND ic.index_id = i.index_id
                AND ic.key_ordinal > 0
            INNER JOIN [{database_identifier}].sys.columns c
                ON c.object_id = ic.object_id
                AND c.column_id = ic.column_id
            WHERE s.name = N'{schema_literal}'
                AND t.name = N'{table_literal}'
            ORDER BY
                CASE kc.type WHEN 'PK' THEN 0 ELSE 1 END,
                kc.name,
                ic.key_ordinal
            "#
        );
        let key_rows = mssql_export_query_rows(connection, &keys_sql).await?;

        let foreign_keys_sql =
            mssql_foreign_keys_sql(&database_identifier, &schema_literal, &table_literal);
        let foreign_key_rows = mssql_export_query_rows(connection, &foreign_keys_sql).await?;

        let checks_sql = format!(
            r#"
            SELECT
                cc.name AS constraint_name,
                cc.definition
            FROM [{database_identifier}].sys.check_constraints cc
            INNER JOIN [{database_identifier}].sys.tables t
                ON t.object_id = cc.parent_object_id
            INNER JOIN [{database_identifier}].sys.schemas s
                ON s.schema_id = t.schema_id
            WHERE s.name = N'{schema_literal}'
                AND t.name = N'{table_literal}'
            ORDER BY cc.name
            "#
        );
        let check_rows = mssql_export_query_rows(connection, &checks_sql).await?;

        let table_comment_sql = format!(
            r#"
            SELECT CAST(ep.value AS nvarchar(max)) AS table_comment
            FROM [{database_identifier}].sys.tables t
            INNER JOIN [{database_identifier}].sys.schemas s
                ON s.schema_id = t.schema_id
            LEFT JOIN [{database_identifier}].sys.extended_properties ep
                ON ep.class = 1
                AND ep.major_id = t.object_id
                AND ep.minor_id = 0
                AND ep.name = N'MS_Description'
            WHERE s.name = N'{schema_literal}'
                AND t.name = N'{table_literal}'
            "#
        );
        let table_comment_rows = mssql_export_query_rows(connection, &table_comment_sql).await?;

        let indexes_sql = format!(
            r#"
            SELECT
                i.name AS index_name,
                i.is_unique,
                i.type_desc AS index_type,
                i.filter_definition,
                ic.key_ordinal,
                c.name AS column_name,
                ic.is_descending_key,
                ic.is_included_column
            FROM [{database_identifier}].sys.indexes i
            INNER JOIN [{database_identifier}].sys.tables t
                ON t.object_id = i.object_id
            INNER JOIN [{database_identifier}].sys.schemas s
                ON s.schema_id = t.schema_id
            INNER JOIN [{database_identifier}].sys.index_columns ic
                ON ic.object_id = i.object_id
                AND ic.index_id = i.index_id
            INNER JOIN [{database_identifier}].sys.columns c
                ON c.object_id = ic.object_id
                AND c.column_id = ic.column_id
            WHERE s.name = N'{schema_literal}'
                AND t.name = N'{table_literal}'
                AND i.type IN (1, 2)
                AND i.is_primary_key = 0
                AND i.is_unique_constraint = 0
                AND i.is_hypothetical = 0
                AND i.name IS NOT NULL
            ORDER BY
                i.name,
                CASE WHEN ic.key_ordinal > 0 THEN 0 ELSE 1 END,
                CASE
                    WHEN ic.key_ordinal > 0 THEN ic.key_ordinal
                    ELSE ic.index_column_id
                END
            "#
        );
        let index_rows = mssql_export_query_rows(connection, &indexes_sql).await?;

        let mut definitions = Vec::new();
        let mut column_comments = Vec::new();
        for row in &column_rows {
            let name = mssql_export_required_row_value(row, 1, "column name")?;
            let mut definition = format!("    {}", self.quote_identifier(&name));
            if mssql_export_bool(row, 7) {
                let expression =
                    mssql_export_required_row_value(row, 8, "computed column definition")?;
                definition.push_str(" AS ");
                definition.push_str(&expression);
                if mssql_export_bool(row, 9) {
                    definition.push_str(" PERSISTED");
                }
            } else {
                let type_sql = mssql_export_required_row_value(row, 2, "column type")?;
                definition.push(' ');
                definition.push_str(&type_sql);

                if mssql_export_bool(row, 4) {
                    let seed = mssql_export_row_value(row, 5).unwrap_or("1");
                    let increment = mssql_export_row_value(row, 6).unwrap_or("1");
                    definition.push_str(&format!(" IDENTITY({seed},{increment})"));
                }

                definition.push_str(if mssql_export_bool(row, 3) {
                    " NULL"
                } else {
                    " NOT NULL"
                });

                if let Some(default_definition) = mssql_export_row_value(row, 11) {
                    if let Some(default_name) = mssql_export_row_value(row, 10) {
                        definition.push_str(&format!(
                            " CONSTRAINT {}",
                            self.quote_identifier(default_name)
                        ));
                    }
                    definition.push_str(" DEFAULT ");
                    definition.push_str(default_definition);
                }
            }
            definitions.push(definition);

            if let Some(comment) =
                mssql_export_row_value(row, 12).filter(|comment| !comment.is_empty())
            {
                column_comments.push((name, comment.to_string()));
            }
        }

        struct ExportKey {
            kind: String,
            index_type: String,
            columns: Vec<String>,
        }
        let mut keys: BTreeMap<String, ExportKey> = BTreeMap::new();
        for row in &key_rows {
            let name = mssql_export_required_row_value(row, 0, "key constraint name")?;
            let kind = mssql_export_required_row_value(row, 1, "key constraint kind")?;
            let index_type = mssql_export_required_row_value(row, 2, "key index type")?;
            let column = mssql_export_required_row_value(row, 4, "key column name")?;
            let direction = if mssql_export_bool(row, 5) {
                "DESC"
            } else {
                "ASC"
            };
            keys.entry(name)
                .or_insert_with(|| ExportKey {
                    kind,
                    index_type,
                    columns: Vec::new(),
                })
                .columns
                .push(format!("{} {direction}", self.quote_identifier(&column)));
        }
        for (name, key) in keys {
            let keyword = if key.kind.eq_ignore_ascii_case("PK") {
                "PRIMARY KEY"
            } else {
                "UNIQUE"
            };
            definitions.push(format!(
                "    CONSTRAINT {} {keyword} {} ({})",
                self.quote_identifier(&name),
                key.index_type,
                key.columns.join(", ")
            ));
        }

        for row in &check_rows {
            let name = mssql_export_required_row_value(row, 0, "check constraint name")?;
            let expression =
                mssql_export_required_row_value(row, 1, "check constraint definition")?;
            definitions.push(format!(
                "    CONSTRAINT {} CHECK {}",
                self.quote_identifier(&name),
                expression
            ));
        }

        struct ExportForeignKey {
            referenced_schema: String,
            referenced_table: String,
            columns: Vec<String>,
            referenced_columns: Vec<String>,
            on_delete: String,
            on_update: String,
        }
        let mut foreign_keys: BTreeMap<String, ExportForeignKey> = BTreeMap::new();
        for row in &foreign_key_rows {
            let name = mssql_export_required_row_value(row, 0, "foreign key name")?;
            let column = mssql_export_required_row_value(row, 2, "foreign key column")?;
            let referenced_schema = mssql_export_required_row_value(row, 3, "referenced schema")?;
            let referenced_table = mssql_export_required_row_value(row, 4, "referenced table")?;
            let referenced_column = mssql_export_required_row_value(row, 5, "referenced column")?;
            let on_delete = mssql_export_row_value(row, 6)
                .unwrap_or("NO_ACTION")
                .to_string();
            let on_update = mssql_export_row_value(row, 7)
                .unwrap_or("NO_ACTION")
                .to_string();
            let foreign_key = foreign_keys
                .entry(name)
                .or_insert_with(|| ExportForeignKey {
                    referenced_schema,
                    referenced_table,
                    columns: Vec::new(),
                    referenced_columns: Vec::new(),
                    on_delete,
                    on_update,
                });
            foreign_key.columns.push(self.quote_identifier(&column));
            foreign_key
                .referenced_columns
                .push(self.quote_identifier(&referenced_column));
        }
        for (name, foreign_key) in foreign_keys {
            let mut definition = format!(
                "    CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({})",
                self.quote_identifier(&name),
                foreign_key.columns.join(", "),
                self.quote_identifier(&foreign_key.referenced_schema),
                self.quote_identifier(&foreign_key.referenced_table),
                foreign_key.referenced_columns.join(", ")
            );
            if let Some(action) = mssql_export_referential_action(&foreign_key.on_delete) {
                definition.push_str(&format!(" ON DELETE {action}"));
            }
            if let Some(action) = mssql_export_referential_action(&foreign_key.on_update) {
                definition.push_str(&format!(" ON UPDATE {action}"));
            }
            definitions.push(definition);
        }

        let mut statements = vec![format!(
            "CREATE TABLE {table_reference} (\n{}\n)",
            definitions.join(",\n")
        )];

        if let Some(comment) = table_comment_rows
            .first()
            .and_then(|row| mssql_export_row_value(row, 0))
            .filter(|comment| !comment.is_empty())
        {
            statements.push(format!(
                "EXEC sys.sp_addextendedproperty @name=N'MS_Description', @value={}, @level0type=N'SCHEMA', @level0name={}, @level1type=N'TABLE', @level1name={}",
                mssql_nstring_literal(comment),
                mssql_nstring_literal(schema),
                mssql_nstring_literal(table)
            ));
        }
        for (column, comment) in column_comments {
            statements.push(format!(
                "EXEC sys.sp_addextendedproperty @name=N'MS_Description', @value={}, @level0type=N'SCHEMA', @level0name={}, @level1type=N'TABLE', @level1name={}, @level2type=N'COLUMN', @level2name={}",
                mssql_nstring_literal(&comment),
                mssql_nstring_literal(schema),
                mssql_nstring_literal(table),
                mssql_nstring_literal(&column)
            ));
        }

        struct ExportIndex {
            is_unique: bool,
            index_type: String,
            filter: Option<String>,
            key_columns: Vec<String>,
            include_columns: Vec<String>,
        }
        let mut indexes: BTreeMap<String, ExportIndex> = BTreeMap::new();
        for row in &index_rows {
            let name = mssql_export_required_row_value(row, 0, "index name")?;
            let column = mssql_export_required_row_value(row, 5, "index column")?;
            let index = indexes.entry(name).or_insert_with(|| ExportIndex {
                is_unique: mssql_export_bool(row, 1),
                index_type: mssql_export_row_value(row, 2)
                    .unwrap_or("NONCLUSTERED")
                    .to_string(),
                filter: mssql_export_row_value(row, 3).map(str::to_string),
                key_columns: Vec::new(),
                include_columns: Vec::new(),
            });
            if mssql_export_bool(row, 7) {
                index.include_columns.push(self.quote_identifier(&column));
            } else if mssql_export_row_value(row, 4)
                .and_then(|ordinal| ordinal.parse::<usize>().ok())
                .is_some_and(|ordinal| ordinal > 0)
            {
                let direction = if mssql_export_bool(row, 6) {
                    "DESC"
                } else {
                    "ASC"
                };
                index
                    .key_columns
                    .push(format!("{} {direction}", self.quote_identifier(&column)));
            }
        }
        for (name, index) in indexes {
            if index.key_columns.is_empty() {
                continue;
            }
            let unique = if index.is_unique { "UNIQUE " } else { "" };
            let mut statement = format!(
                "CREATE {unique}{} INDEX {} ON {table_reference} ({})",
                index.index_type,
                self.quote_identifier(&name),
                index.key_columns.join(", ")
            );
            if !index.include_columns.is_empty() {
                statement.push_str(&format!(" INCLUDE ({})", index.include_columns.join(", ")));
            }
            if let Some(filter) = index.filter.filter(|filter| !filter.trim().is_empty()) {
                statement.push_str(" WHERE ");
                statement.push_str(&filter);
            }
            statements.push(statement);
        }

        Ok(statements
            .into_iter()
            .filter_map(|statement| mssql_export_normalize_ddl(&statement))
            .collect::<Vec<_>>()
            .join(";\n"))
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
                    col.default_value.as_deref().unwrap_or("-").to_string(),
                    col.comment.as_deref().unwrap_or("-").to_string(),
                ]
            })
            .collect();

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(180.0),
            Column::localized("type", "ObjectView.columns.type").width(120.0),
            Column::localized("nullable", "ObjectView.columns.nullable").width(60.0),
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
        let schema_val = schema.unwrap_or_else(|| "dbo".to_string());
        let sql = format!(
            r#"
            SELECT
                i.name as index_name,
                COL_NAME(ic.object_id, ic.column_id) as column_name,
                i.type_desc as index_type,
                i.is_unique
            FROM [{database}].sys.indexes i
            INNER JOIN [{database}].sys.index_columns ic
                ON i.object_id = ic.object_id AND i.index_id = ic.index_id
            WHERE i.object_id = OBJECT_ID('[{database}].[{schema}].[{table}]')
                AND i.type > 0
                AND i.is_primary_key = 0
            ORDER BY i.name, ic.key_ordinal
            "#,
            database = database.replace("]", "]]"),
            schema = schema_val.replace("'", "''"),
            table = table.replace("'", "''")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list indexes: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut indexes: HashMap<String, IndexInfo> = HashMap::new();

            for row_index in 0..query_result.rows.len() {
                let index_name =
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default();
                let column_name =
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_default();
                let index_type =
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .unwrap_or_default();
                let is_unique =
                    crate::metadata_read::metadata_text(&query_result, row_index, 3, "utf8mb4")?
                        .as_deref()
                        .is_some_and(mssql_text_is_true);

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
        let schema = schema
            .as_deref()
            .map(str::trim)
            .filter(|schema| !schema.is_empty())
            .unwrap_or("dbo");
        let database_identifier = database.replace(']', "]]");
        let schema_literal = schema.replace('\'', "''");
        let table_literal = table.replace('\'', "''");
        let sql = mssql_foreign_keys_sql(&database_identifier, &schema_literal, &table_literal);

        let rows = mssql_export_query_rows(connection, &sql).await?;
        Ok(parse_mssql_foreign_keys(rows))
    }

    async fn list_views(
        &self,
        connection: &dyn DbConnection,
        database: &str,
        schema: Option<String>,
    ) -> Result<Vec<ViewInfo>> {
        let schema_filter = match &schema {
            Some(s) => format!("AND s.name = '{}'", s.replace("'", "''")),
            None => String::new(),
        };
        let sql = format!(
            r#"
            SELECT
                v.name AS view_name,
                s.name AS schema_name,
                CAST(ep.value AS NVARCHAR(MAX)) AS view_comment
            FROM [{database}].sys.views v
            INNER JOIN [{database}].sys.schemas s ON v.schema_id = s.schema_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = v.object_id
                AND ep.minor_id = 0
                AND ep.name = 'MS_Description'
            WHERE 1=1 {schema_filter}
            ORDER BY s.name, v.name
            "#,
            database = database.replace("]", "]]"),
            schema_filter = schema_filter
        );

        let result = connection
            .query(&sql)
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
                    schema: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        1,
                        "utf8mb4",
                    )?,
                    definition: None,
                    comment: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        2,
                        "utf8mb4",
                    )?,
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
        database: &str,
        schema: Option<&str>,
        view: &str,
        _materialized: bool,
    ) -> Result<String> {
        let schema = schema
            .map(str::trim)
            .filter(|schema| !schema.is_empty())
            .unwrap_or("dbo");
        let sql = mssql_view_definition_sql(database, schema, view);
        let rows = mssql_export_query_rows(connection, &sql).await?;
        rows.into_iter()
            .next()
            .and_then(|row| row.into_iter().next())
            .flatten()
            .and_then(|definition| mssql_export_normalize_ddl(&definition))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "view definition unavailable for {schema}.{view} (encrypted or missing)"
                )
            })
    }

    async fn list_views_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                v.name AS view_name,
                s.name AS schema_name,
                CAST(ep.value AS NVARCHAR(MAX)) AS view_comment,
                v.create_date
            FROM [{database}].sys.views v
            INNER JOIN [{database}].sys.schemas s ON v.schema_id = s.schema_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = v.object_id
                AND ep.minor_id = 0
                AND ep.name = 'MS_Description'
            ORDER BY s.name, v.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list views: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 3, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("schema", "ObjectView.columns.schema").width(100.0),
            Column::localized("comment", "ObjectView.columns.comment").width(250.0),
            Column::localized("created", "ObjectView.columns.created").width(150.0),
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
        database: &str,
    ) -> Result<Vec<FunctionInfo>> {
        let sql = format!(
            r#"
            SELECT
                o.name AS function_name,
                s.name AS schema_name,
                CASE o.type
                    WHEN 'FN' THEN 'Scalar'
                    WHEN 'IF' THEN 'Inline Table'
                    WHEN 'TF' THEN 'Table'
                    WHEN 'FS' THEN 'CLR Scalar'
                    WHEN 'FT' THEN 'CLR Table'
                    ELSE o.type_desc
                END AS function_type,
                CAST(ep.value AS NVARCHAR(MAX)) AS function_comment
            FROM [{database}].sys.objects o
            INNER JOIN [{database}].sys.schemas s ON o.schema_id = s.schema_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = o.object_id
                AND ep.minor_id = 0
                AND ep.name = 'MS_Description'
            WHERE o.type IN ('FN', 'IF', 'TF', 'FS', 'FT')
            ORDER BY s.name, o.name
            "#,
            database = database.replace("]", "]]")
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
                    return_type: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        2,
                        "utf8mb4",
                    )?,
                    parameters: vec![],
                    identity_arguments: None,
                    object_id: None,
                    definition: None,
                    comment: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        3,
                        "utf8mb4",
                    )?,
                });
            }
            Ok(functions)
        } else {
            Ok(vec![])
        }
    }

    async fn list_functions_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                o.name AS function_name,
                s.name AS schema_name,
                CASE o.type
                    WHEN 'FN' THEN 'Scalar'
                    WHEN 'IF' THEN 'Inline Table'
                    WHEN 'TF' THEN 'Table'
                    WHEN 'FS' THEN 'CLR Scalar'
                    WHEN 'FT' THEN 'CLR Table'
                    ELSE o.type_desc
                END AS function_type,
                o.create_date
            FROM [{database}].sys.objects o
            INNER JOIN [{database}].sys.schemas s ON o.schema_id = s.schema_id
            WHERE o.type IN ('FN', 'IF', 'TF', 'FS', 'FT')
            ORDER BY s.name, o.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list functions: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 3, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("schema", "ObjectView.columns.schema").width(100.0),
            Column::localized("type", "ObjectView.columns.type").width(120.0),
            Column::localized("created", "ObjectView.columns.created").width(150.0),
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
        database: &str,
    ) -> Result<Vec<FunctionInfo>> {
        let sql = format!(
            r#"
            SELECT
                p.name AS procedure_name,
                s.name AS schema_name,
                CAST(ep.value AS NVARCHAR(MAX)) AS procedure_comment
            FROM [{database}].sys.procedures p
            INNER JOIN [{database}].sys.schemas s ON p.schema_id = s.schema_id
            LEFT JOIN [{database}].sys.extended_properties ep
                ON ep.major_id = p.object_id
                AND ep.minor_id = 0
                AND ep.name = 'MS_Description'
            ORDER BY s.name, p.name
            "#,
            database = database.replace("]", "]]")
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
                    comment: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        2,
                        "utf8mb4",
                    )?,
                });
            }
            Ok(procedures)
        } else {
            Ok(vec![])
        }
    }

    // === Missing trait methods ===

    async fn list_procedures_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                p.name AS procedure_name,
                s.name AS schema_name,
                p.create_date,
                p.modify_date
            FROM [{database}].sys.procedures p
            INNER JOIN [{database}].sys.schemas s ON p.schema_id = s.schema_id
            ORDER BY s.name, p.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list procedures: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 3, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("schema", "ObjectView.columns.schema").width(100.0),
            Column::localized("created", "ObjectView.columns.created").width(150.0),
            Column::localized("modified", "ObjectView.columns.modified").width(150.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Procedure,
            title: t!("ObjectView.titles.stored_procedures").to_string(),
        })
    }

    async fn list_triggers(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<Vec<TriggerInfo>> {
        let sql = format!(
            r#"
            SELECT
                tr.name as trigger_name,
                OBJECT_NAME(tr.parent_id) as table_name,
                tr.is_disabled
            FROM [{database}].sys.triggers tr
            WHERE tr.parent_class = 1
            ORDER BY tr.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list triggers: {}", e))?;

        if let SqlResult::Query(query_result) = result {
            let mut triggers = Vec::new();
            for row_index in 0..query_result.rows.len() {
                triggers.push(TriggerInfo {
                    name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        0,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    table_name: crate::metadata_read::metadata_text(
                        &query_result,
                        row_index,
                        1,
                        "utf8mb4",
                    )?
                    .unwrap_or_default(),
                    event: "UNKNOWN".to_string(),
                    timing: "UNKNOWN".to_string(),
                    definition: None,
                });
            }
            Ok(triggers)
        } else {
            Ok(vec![])
        }
    }

    async fn list_triggers_view(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                tr.name as trigger_name,
                OBJECT_NAME(tr.parent_id) as table_name,
                tr.is_disabled
            FROM [{database}].sys.triggers tr
            WHERE tr.parent_class = 1
            ORDER BY tr.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list triggers: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_text(&query_result, row_index, 2, "utf8mb4")?
                        .map(|v| if v == "0" { "Enabled" } else { "Disabled" }.to_string())
                        .unwrap_or_else(|| "Unknown".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(250.0),
            Column::localized("table", "ObjectView.columns.table").width(200.0),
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
        database: &str,
        _schema: Option<String>,
    ) -> Result<Vec<SequenceInfo>> {
        let sql = format!(
            r#"
            SELECT
                s.name,
                TYPE_NAME(s.user_type_id) as data_type,
                CAST(s.start_value AS VARCHAR) as start_value,
                CAST(s.increment AS VARCHAR) as increment,
                CAST(s.current_value AS VARCHAR) as current_value
            FROM [{database}].sys.sequences s
            ORDER BY s.name
            "#,
            database = database.replace("]", "]]")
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
                        2,
                    )?,
                    increment: crate::metadata_read::metadata_integer(&query_result, row_index, 3)?,
                    min_value: None,
                    max_value: None,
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
        database: &str,
    ) -> Result<ObjectView> {
        let sql = format!(
            r#"
            SELECT
                s.name,
                TYPE_NAME(s.user_type_id) as data_type,
                CAST(s.start_value AS VARCHAR) as start_value,
                CAST(s.increment AS VARCHAR) as increment,
                CAST(s.current_value AS VARCHAR) as current_value
            FROM [{database}].sys.sequences s
            ORDER BY s.name
            "#,
            database = database.replace("]", "]]")
        );

        let result = connection
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to list sequences: {}", e))?;

        let rows: Vec<Vec<String>> = if let SqlResult::Query(query_result) = result {
            let mut rows = Vec::new();
            for row_index in 0..query_result.rows.len() {
                rows.push(vec![
                    crate::metadata_read::metadata_text(&query_result, row_index, 0, "utf8mb4")?
                        .unwrap_or_default(),
                    crate::metadata_read::metadata_text(&query_result, row_index, 1, "utf8mb4")?
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_integer(&query_result, row_index, 2)?
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_integer(&query_result, row_index, 3)?
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    crate::metadata_read::metadata_integer(&query_result, row_index, 4)?
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                ]);
            }
            rows
        } else {
            vec![]
        };

        let columns = vec![
            Column::localized("name", "ObjectView.columns.name").width(200.0),
            Column::localized("type", "ObjectView.columns.type").width(100.0),
            Column::localized("start", "ObjectView.columns.start").width(100.0),
            Column::localized("increment", "ObjectView.columns.increment").width(100.0),
            Column::localized("current", "ObjectView.columns.current").width(100.0),
        ];

        Ok(ObjectView {
            columns,
            rows,
            db_node_type: DbNodeType::Sequence,
            title: t!("ObjectView.titles.sequences").to_string(),
        })
    }

    fn get_data_types(&self) -> &[(&'static str, &'static str)] {
        MSSQL_DATA_TYPES
    }

    fn get_charsets(&self) -> Vec<CharsetInfo> {
        vec![
            CharsetInfo {
                name: "Chinese_PRC".into(),
                description: "简体中文 (GBK)".into(),
                default_collation: "Chinese_PRC_CI_AS".into(),
            },
            CharsetInfo {
                name: "Chinese_Taiwan".into(),
                description: "繁体中文 (Big5)".into(),
                default_collation: "Chinese_Taiwan_Stroke_CI_AS".into(),
            },
            CharsetInfo {
                name: "Latin1_General".into(),
                description: "Latin1 General (CP1252)".into(),
                default_collation: "Latin1_General_CI_AS".into(),
            },
            CharsetInfo {
                name: "Latin1_General_100".into(),
                description: "Latin1 General 100 (Unicode)".into(),
                default_collation: "Latin1_General_100_CI_AS_SC".into(),
            },
            CharsetInfo {
                name: "SQL_Latin1_General".into(),
                description: "SQL Latin1 General (CP1252)".into(),
                default_collation: "SQL_Latin1_General_CP1_CI_AS".into(),
            },
            CharsetInfo {
                name: "Japanese".into(),
                description: "日本語 (CP932)".into(),
                default_collation: "Japanese_CI_AS".into(),
            },
            CharsetInfo {
                name: "Korean_Wansung".into(),
                description: "한국어 (EUC-KR)".into(),
                default_collation: "Korean_Wansung_CI_AS".into(),
            },
        ]
    }

    fn get_collations(&self, charset: &str) -> Vec<CollationInfo> {
        match charset {
            "Chinese_PRC" => vec![
                CollationInfo {
                    name: "Chinese_PRC_CI_AS".into(),
                    charset: "Chinese_PRC".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "Chinese_PRC_CS_AS".into(),
                    charset: "Chinese_PRC".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Chinese_PRC_CI_AI".into(),
                    charset: "Chinese_PRC".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Chinese_PRC_BIN".into(),
                    charset: "Chinese_PRC".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Chinese_PRC_BIN2".into(),
                    charset: "Chinese_PRC".into(),
                    is_default: false,
                },
            ],
            "Chinese_Taiwan" => vec![
                CollationInfo {
                    name: "Chinese_Taiwan_Stroke_CI_AS".into(),
                    charset: "Chinese_Taiwan".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "Chinese_Taiwan_Stroke_CS_AS".into(),
                    charset: "Chinese_Taiwan".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Chinese_Taiwan_Bopomofo_CI_AS".into(),
                    charset: "Chinese_Taiwan".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Chinese_Taiwan_Stroke_BIN".into(),
                    charset: "Chinese_Taiwan".into(),
                    is_default: false,
                },
            ],
            "Latin1_General" => vec![
                CollationInfo {
                    name: "Latin1_General_CI_AS".into(),
                    charset: "Latin1_General".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "Latin1_General_CS_AS".into(),
                    charset: "Latin1_General".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Latin1_General_CI_AI".into(),
                    charset: "Latin1_General".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Latin1_General_BIN".into(),
                    charset: "Latin1_General".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Latin1_General_BIN2".into(),
                    charset: "Latin1_General".into(),
                    is_default: false,
                },
            ],
            "Latin1_General_100" => vec![
                CollationInfo {
                    name: "Latin1_General_100_CI_AS_SC".into(),
                    charset: "Latin1_General_100".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "Latin1_General_100_CS_AS_SC".into(),
                    charset: "Latin1_General_100".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Latin1_General_100_CI_AS_SC_UTF8".into(),
                    charset: "Latin1_General_100".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Latin1_General_100_BIN2".into(),
                    charset: "Latin1_General_100".into(),
                    is_default: false,
                },
            ],
            "SQL_Latin1_General" => vec![
                CollationInfo {
                    name: "SQL_Latin1_General_CP1_CI_AS".into(),
                    charset: "SQL_Latin1_General".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "SQL_Latin1_General_CP1_CS_AS".into(),
                    charset: "SQL_Latin1_General".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "SQL_Latin1_General_CP1_CI_AI".into(),
                    charset: "SQL_Latin1_General".into(),
                    is_default: false,
                },
            ],
            "Japanese" => vec![
                CollationInfo {
                    name: "Japanese_CI_AS".into(),
                    charset: "Japanese".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "Japanese_CS_AS".into(),
                    charset: "Japanese".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Japanese_BIN".into(),
                    charset: "Japanese".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Japanese_BIN2".into(),
                    charset: "Japanese".into(),
                    is_default: false,
                },
            ],
            "Korean_Wansung" => vec![
                CollationInfo {
                    name: "Korean_Wansung_CI_AS".into(),
                    charset: "Korean_Wansung".into(),
                    is_default: true,
                },
                CollationInfo {
                    name: "Korean_Wansung_CS_AS".into(),
                    charset: "Korean_Wansung".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Korean_Wansung_BIN".into(),
                    charset: "Korean_Wansung".into(),
                    is_default: false,
                },
                CollationInfo {
                    name: "Korean_Wansung_BIN2".into(),
                    charset: "Korean_Wansung".into(),
                    is_default: false,
                },
            ],
            _ => vec![],
        }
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
        } else {
            def.push_str(" NULL");
        }

        if let Some(default) = &column.default_value {
            def.push_str(&format!(" DEFAULT {}", default));
        }

        if column.is_primary_key {
            def.push_str(" PRIMARY KEY");
        }

        def
    }

    fn build_list_users_sql(&self, _database: Option<&str>) -> Option<String> {
        Some(
            r#"SELECT
  name,
  type_desc,
  authentication_type_desc,
  default_schema_name,
  create_date,
  modify_date
FROM sys.database_principals
WHERE type IN ('S', 'U', 'G', 'R')
  AND name NOT LIKE '##%'
ORDER BY name;"#
                .to_string(),
        )
    }

    fn user_list_columns(&self) -> Vec<Column> {
        vec![
            Column::localized("name", "DatabaseUser.columns.name").width(180.0),
            Column::localized("type_desc", "DatabaseUser.columns.principal_type").width(180.0),
            Column::localized(
                "authentication_type_desc",
                "DatabaseUser.columns.authentication_type",
            )
            .width(200.0),
            Column::localized("default_schema_name", "DatabaseUser.columns.default_schema")
                .width(160.0),
            Column::localized("create_date", "DatabaseUser.columns.created_at").width(180.0),
            Column::localized("modify_date", "DatabaseUser.columns.updated_at").width(180.0),
        ]
    }

    fn build_create_user_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        let user = self.quote_identifier(&request.user_name);
        Some(format!(
            "CREATE LOGIN {} WITH PASSWORD = {};\nCREATE USER {} FOR LOGIN {};",
            user,
            mssql_string_literal(mssql_user_password(request)),
            user,
            user
        ))
    }

    fn build_modify_user_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        Some(format!(
            "ALTER LOGIN {} WITH PASSWORD = {};",
            self.quote_identifier(&request.user_name),
            mssql_string_literal(mssql_user_password(request))
        ))
    }

    fn build_drop_user_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        let user = self.quote_identifier(&request.user_name);
        Some(format!("DROP USER {};\nDROP LOGIN {};", user, user))
    }

    fn build_user_privileges_sql(&self, request: &DatabaseUserOperationRequest) -> Option<String> {
        Some(format!(
            "ALTER ROLE {} ADD MEMBER {};",
            self.quote_identifier(mssql_user_role(request)),
            self.quote_identifier(&request.user_name)
        ))
    }

    fn build_create_database_sql(
        &self,
        request: &crate::plugin::DatabaseOperationRequest,
    ) -> String {
        let db_name = &request.database_name;
        let collation = request.field_values.get("collation").map(|s| s.as_str());

        let mut sql = format!("CREATE DATABASE [{}]", db_name.replace("]", "]]"));
        if let Some(coll) = collation {
            sql.push_str(&format!(" COLLATE {}", coll));
        }
        sql.push(';');
        sql
    }

    fn build_modify_database_sql(
        &self,
        request: &crate::plugin::DatabaseOperationRequest,
    ) -> String {
        let db_name = &request.database_name;
        let collation = request.field_values.get("collation").map(|s| s.as_str());

        let mut sql = format!("ALTER DATABASE [{}]", db_name.replace("]", "]]"));
        if let Some(coll) = collation {
            sql.push_str(&format!(" COLLATE {}", coll));
        }
        sql.push(';');
        sql
    }

    fn build_drop_database_sql(&self, database_name: &str) -> String {
        format!("DROP DATABASE [{}];", database_name.replace("]", "]]"))
    }

    fn build_create_schema_sql(&self, schema_name: &str) -> String {
        format!("CREATE SCHEMA [{}];", schema_name.replace("]", "]]"))
    }

    fn build_drop_schema_sql(&self, schema_name: &str) -> String {
        format!("DROP SCHEMA [{}];", schema_name.replace("]", "]]"))
    }

    fn build_comment_schema_sql(&self, schema_name: &str, comment: &str) -> Option<String> {
        Some(format!(
            "EXEC sp_addextendedproperty @name=N'MS_Description', @value=N'{}', @level0type=N'SCHEMA', @level0name=N'{}';",
            comment.replace("'", "''"),
            schema_name.replace("'", "''")
        ))
    }

    fn format_pagination(&self, limit: usize, offset: usize, order_clause: &str) -> String {
        if order_clause.is_empty() {
            format!(
                " ORDER BY (SELECT NULL) OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
                offset, limit
            )
        } else {
            format!(" OFFSET {} ROWS FETCH NEXT {} ROWS ONLY", offset, limit)
        }
    }

    async fn supports_offset_fetch_pagination(
        &self,
        connection: &dyn DbConnection,
        database: &str,
    ) -> Result<bool> {
        mssql_supports_offset_fetch(connection, database).await
    }

    fn build_legacy_paginated_query(
        &self,
        base_sql: &str,
        limit: usize,
        offset: usize,
        order_clause: &str,
    ) -> Option<PaginatedQuery> {
        Some(mssql_legacy_paginated_query(
            base_sql,
            limit,
            offset,
            order_clause,
        ))
    }

    fn format_table_reference(&self, database: &str, schema: Option<&str>, table: &str) -> String {
        match schema {
            Some(s) => format!(
                "{}.{}.{}",
                self.quote_identifier(database),
                self.quote_identifier(s),
                self.quote_identifier(table)
            ),
            None => format!(
                "{}..{}",
                self.quote_identifier(database),
                self.quote_identifier(table)
            ),
        }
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

    fn drop_table(&self, _database: &str, schema: Option<&str>, table: &str) -> String {
        // SQL Server uses schema.table format, database is typically set via USE statement
        // SQL Server 2016+ supports IF EXISTS
        if let Some(schema) = schema {
            format!(
                "DROP TABLE IF EXISTS {}.{}",
                self.quote_identifier(schema),
                self.quote_identifier(table)
            )
        } else {
            format!("DROP TABLE IF EXISTS {}", self.quote_identifier(table))
        }
    }

    fn rename_table(&self, _database: &str, old_name: &str, new_name: &str) -> String {
        format!(
            "EXEC sp_rename '{}', '{}'",
            old_name.replace("'", "''"),
            new_name.replace("'", "''")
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
            "SELECT * INTO {} FROM {};",
            qualify(target_table),
            qualify(source_table)
        )
    }

    fn build_column_def(&self, col: &ColumnDefinition) -> String {
        let mut def = String::new();
        def.push_str(&format!("[{}]", col.name.replace("]", "]]")));
        def.push(' ');

        let type_str = self.build_type_string(col);
        def.push_str(&type_str);

        if col.is_auto_increment {
            def.push_str(" IDENTITY(1,1)");
        }

        if !col.is_nullable {
            def.push_str(" NOT NULL");
        } else {
            def.push_str(" NULL");
        }

        if let Some(default) = &col.default_value {
            if !default.is_empty() {
                def.push_str(&format!(" DEFAULT {}", default));
            }
        }

        def
    }

    fn build_create_table_sql(&self, design: &TableDesign) -> String {
        let mut sql = String::new();
        sql.push_str("CREATE TABLE ");
        sql.push_str(&format!("[{}]", design.table_name.replace("]", "]]")));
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
                .map(|c| format!("[{}]", c.replace("]", "]]")))
                .collect();
            definitions.push(format!("  PRIMARY KEY ({})", pk_cols.join(", ")));
        }

        for foreign_key in &design.foreign_keys {
            definitions.push(format!("  {}", self.build_foreign_key_def(foreign_key)));
        }

        sql.push_str(&definitions.join(",\n"));
        sql.push_str("\n);");

        if !design.options.comment.is_empty() {
            sql.push('\n');
            sql.push_str(&mssql_table_comment_sql(
                &design.table_name,
                &design.options.comment,
                "add",
            ));
        }
        for col in &design.columns {
            if !col.comment.is_empty() {
                sql.push('\n');
                sql.push_str(&mssql_column_comment_sql(
                    &design.table_name,
                    &col.name,
                    &col.comment,
                    "add",
                ));
            }
        }

        for idx in &design.indexes {
            if idx.is_primary {
                continue;
            }
            let idx_cols: Vec<String> = idx
                .columns
                .iter()
                .map(|c| format!("[{}]", c.replace("]", "]]")))
                .collect();
            let unique_str = if idx.is_unique { "UNIQUE " } else { "" };
            sql.push_str(&format!(
                "\nCREATE {}INDEX [{}] ON [{}] ({});",
                unique_str,
                idx.name.replace("]", "]]"),
                design.table_name.replace("]", "]]"),
                idx_cols.join(", ")
            ));
        }

        sql
    }

    /// MSSQL 使用 EXEC sp_rename 进行列重命名。
    fn build_column_rename_sql(
        &self,
        table_name: &str,
        old_name: &str,
        new_name: &str,
        _new_column: Option<&ColumnDefinition>,
    ) -> String {
        let quoted_table = self.quote_identifier(table_name);
        let quoted_old = self.quote_identifier(old_name);
        let table_column_ref = format!("{}.{}", quoted_table, quoted_old);
        format!(
            "EXEC sp_rename '{}', '{}', 'COLUMN';",
            table_column_ref.replace('\'', "''"),
            new_name.replace('\'', "''")
        )
    }

    fn build_alter_table_sql(&self, original: &TableDesign, new: &TableDesign) -> String {
        let mut statements: Vec<String> = Vec::new();
        let table_name = format!("[{}]", new.table_name.replace("]", "]]"));

        let original_cols: HashMap<&str, &ColumnDefinition> = original
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        let new_cols: HashMap<&str, &ColumnDefinition> =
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
                    "ALTER TABLE {} DROP COLUMN [{}];",
                    table_name,
                    name.replace("]", "]]")
                ));
            }
        }

        for col in new.columns.iter() {
            if let Some(orig_col) = original_cols.get(col.name.as_str()) {
                if self.column_changed(orig_col, col) {
                    let col_name = format!("[{}]", col.name.replace("]", "]]"));
                    let type_str = self.build_type_string(col);
                    let null_str = if col.is_nullable { "NULL" } else { "NOT NULL" };
                    statements.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} {} {};",
                        table_name, col_name, type_str, null_str
                    ));
                }
                if let Some(operation) = mssql_comment_operation(&orig_col.comment, &col.comment) {
                    if operation == "drop" {
                        statements.push(mssql_drop_column_comment_sql(&new.table_name, &col.name));
                    } else {
                        statements.push(mssql_column_comment_sql(
                            &new.table_name,
                            &col.name,
                            &col.comment,
                            operation,
                        ));
                    }
                }
            } else {
                let col_def = self.build_column_def(col);
                statements.push(format!("ALTER TABLE {} ADD {};", table_name, col_def));
                if !col.comment.is_empty() {
                    statements.push(mssql_column_comment_sql(
                        &new.table_name,
                        &col.name,
                        &col.comment,
                        "add",
                    ));
                }
            }
        }

        let original_indexes: HashMap<&str, &IndexDefinition> = original
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i))
            .collect();
        let new_indexes: HashMap<&str, &IndexDefinition> =
            new.indexes.iter().map(|i| (i.name.as_str(), i)).collect();

        for (name, idx) in &original_indexes {
            if !new_indexes.contains_key(name) {
                if idx.is_primary {
                    statements.push(format!(
                        "ALTER TABLE {} DROP CONSTRAINT [{}];",
                        table_name,
                        name.replace("]", "]]")
                    ));
                } else {
                    statements.push(format!(
                        "DROP INDEX [{}] ON {};",
                        name.replace("]", "]]"),
                        table_name
                    ));
                }
            }
        }

        for (name, idx) in &new_indexes {
            if !original_indexes.contains_key(name) {
                let idx_cols: Vec<String> = idx
                    .columns
                    .iter()
                    .map(|c| format!("[{}]", c.replace("]", "]]")))
                    .collect();

                if idx.is_primary {
                    statements.push(format!(
                        "ALTER TABLE {} ADD CONSTRAINT [{}] PRIMARY KEY ({});",
                        table_name,
                        name.replace("]", "]]"),
                        idx_cols.join(", ")
                    ));
                } else {
                    let unique_str = if idx.is_unique { "UNIQUE " } else { "" };
                    statements.push(format!(
                        "CREATE {}INDEX [{}] ON {} ({});",
                        unique_str,
                        name.replace("]", "]]"),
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

        if let Some(operation) =
            mssql_comment_operation(&original.options.comment, &new.options.comment)
        {
            if operation == "drop" {
                statements.push(mssql_drop_table_comment_sql(&new.table_name));
            } else {
                statements.push(mssql_table_comment_sql(
                    &new.table_name,
                    &new.options.comment,
                    operation,
                ));
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::{ExecOptions, QueryResult, SqlSource};
    use crate::plugin::DatabasePlugin;
    use crate::plugin_manifest::{DatabaseActionId, DatabaseFormKind};
    use crate::types::{
        ColumnDefinition, ForeignKeyDefinition, IndexDefinition, TableDesign, TableOptions,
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
                    id: "mssql-export-ddl".to_string(),
                    name: "SQL Server export DDL".to_string(),
                    database_type: DatabaseType::MSSQL,
                    host: "localhost".to_string(),
                    port: 1433,
                    username: "sa".to_string(),
                    password: String::new(),
                    credential_reference: None,
                    database: Some("salesdb".to_string()),
                    service_name: None,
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

            let rows = if query.contains("sys.computed_columns") {
                vec![
                    vec![
                        Some("1".to_string()),
                        Some("tenant_id".to_string()),
                        Some("bigint".to_string()),
                        Some("0".to_string()),
                        Some("1".to_string()),
                        Some("100".to_string()),
                        Some("5".to_string()),
                        Some("0".to_string()),
                        None,
                        Some("0".to_string()),
                        None,
                        None,
                        Some("Tenant identifier".to_string()),
                    ],
                    vec![
                        Some("2".to_string()),
                        Some("order_id".to_string()),
                        Some("int".to_string()),
                        Some("0".to_string()),
                        Some("0".to_string()),
                        None,
                        None,
                        Some("0".to_string()),
                        None,
                        Some("0".to_string()),
                        Some("DF_orders_order_id".to_string()),
                        Some("((0))".to_string()),
                        None,
                    ],
                    vec![
                        Some("3".to_string()),
                        Some("total".to_string()),
                        None,
                        Some("1".to_string()),
                        Some("0".to_string()),
                        None,
                        None,
                        Some("1".to_string()),
                        Some("([quantity]*[unit_price])".to_string()),
                        Some("1".to_string()),
                        None,
                        None,
                        None,
                    ],
                    vec![
                        Some("4".to_string()),
                        Some("note".to_string()),
                        Some("nvarchar(200)".to_string()),
                        Some("1".to_string()),
                        Some("0".to_string()),
                        None,
                        None,
                        Some("0".to_string()),
                        None,
                        Some("0".to_string()),
                        None,
                        None,
                        Some("Customer's note".to_string()),
                    ],
                    vec![
                        Some("5".to_string()),
                        Some("status".to_string()),
                        Some("int".to_string()),
                        Some("0".to_string()),
                        Some("0".to_string()),
                        None,
                        None,
                        Some("0".to_string()),
                        None,
                        Some("0".to_string()),
                        None,
                        None,
                        None,
                    ],
                ]
            } else if query.contains("sys.key_constraints") {
                vec![
                    vec![
                        Some("PK_orders".to_string()),
                        Some("PK".to_string()),
                        Some("NONCLUSTERED".to_string()),
                        Some("1".to_string()),
                        Some("tenant_id".to_string()),
                        Some("0".to_string()),
                    ],
                    vec![
                        Some("PK_orders".to_string()),
                        Some("PK".to_string()),
                        Some("NONCLUSTERED".to_string()),
                        Some("2".to_string()),
                        Some("order_id".to_string()),
                        Some("1".to_string()),
                    ],
                    vec![
                        Some("UQ_orders_note".to_string()),
                        Some("UQ".to_string()),
                        Some("NONCLUSTERED".to_string()),
                        Some("1".to_string()),
                        Some("tenant_id".to_string()),
                        Some("0".to_string()),
                    ],
                    vec![
                        Some("UQ_orders_note".to_string()),
                        Some("UQ".to_string()),
                        Some("NONCLUSTERED".to_string()),
                        Some("2".to_string()),
                        Some("note".to_string()),
                        Some("0".to_string()),
                    ],
                ]
            } else if query.contains("sys.foreign_keys") {
                vec![
                    vec![
                        Some("FK_orders_customer".to_string()),
                        Some("1".to_string()),
                        Some("tenant_id".to_string()),
                        Some("crm".to_string()),
                        Some("customers".to_string()),
                        Some("tenant_id".to_string()),
                        Some("CASCADE".to_string()),
                        Some("NO_ACTION".to_string()),
                    ],
                    vec![
                        Some("FK_orders_customer".to_string()),
                        Some("2".to_string()),
                        Some("order_id".to_string()),
                        Some("crm".to_string()),
                        Some("customers".to_string()),
                        Some("customer_order_id".to_string()),
                        Some("CASCADE".to_string()),
                        Some("NO_ACTION".to_string()),
                    ],
                ]
            } else if query.contains("sys.check_constraints") {
                vec![vec![
                    Some("CK_orders_status".to_string()),
                    Some("([status]>=(0))".to_string()),
                ]]
            } else if query.contains("ep.minor_id = 0") {
                vec![vec![Some("Customer's orders".to_string())]]
            } else if query.contains("i.is_unique_constraint = 0") {
                vec![
                    vec![
                        Some("IX_orders_clustered".to_string()),
                        Some("0".to_string()),
                        Some("CLUSTERED".to_string()),
                        None,
                        Some("1".to_string()),
                        Some("status".to_string()),
                        Some("0".to_string()),
                        Some("0".to_string()),
                    ],
                    vec![
                        Some("IX_orders_lookup".to_string()),
                        Some("1".to_string()),
                        Some("NONCLUSTERED".to_string()),
                        Some("([status]>(0))".to_string()),
                        Some("1".to_string()),
                        Some("order_id".to_string()),
                        Some("1".to_string()),
                        Some("0".to_string()),
                    ],
                    vec![
                        Some("IX_orders_lookup".to_string()),
                        Some("1".to_string()),
                        Some("NONCLUSTERED".to_string()),
                        Some("([status]>(0))".to_string()),
                        Some("2".to_string()),
                        Some("note".to_string()),
                        Some("0".to_string()),
                        Some("1".to_string()),
                    ],
                ]
            } else {
                return Err(DbError::query(format!(
                    "unexpected SQL Server export query: {query}"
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
            Ok(self.config.database.clone())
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

    fn create_plugin() -> MsSqlPlugin {
        MsSqlPlugin::new()
    }

    fn user_request(
        user_name: &str,
        database: Option<&str>,
        values: &[(&str, &str)],
    ) -> crate::plugin::DatabaseUserOperationRequest {
        crate::plugin::DatabaseUserOperationRequest {
            user_name: user_name.to_string(),
            host: None,
            database: database.map(str::to_string),
            field_values: values
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        }
    }

    // ==================== Basic Plugin Info Tests ====================

    #[test]
    fn test_plugin_name() {
        let plugin = create_plugin();
        assert_eq!(plugin.name(), DatabaseType::MSSQL);
    }

    #[test]
    fn test_quote_identifier() {
        let plugin = create_plugin();
        assert_eq!(plugin.quote_identifier("table_name"), "[table_name]");
        assert_eq!(plugin.quote_identifier("column"), "[column]");
        assert_eq!(plugin.quote_identifier("col]umn"), "[col]]umn]");
    }

    #[tokio::test]
    async fn export_table_create_sql_preserves_sql_server_metadata() {
        let connection = ExportDdlConnection::new();
        let ddl = create_plugin()
            .export_table_create_sql(&connection, "salesdb", Some("app"), "orders")
            .await
            .expect("SQL Server DDL export should succeed");

        assert!(ddl.starts_with("CREATE TABLE [app].[orders]"));
        assert!(ddl.contains("[tenant_id] bigint IDENTITY(100,5) NOT NULL"));
        assert!(
            ddl.contains("[order_id] int NOT NULL CONSTRAINT [DF_orders_order_id] DEFAULT ((0))")
        );
        assert!(ddl.contains("[total] AS ([quantity]*[unit_price]) PERSISTED"));
        assert!(ddl.contains(
            "CONSTRAINT [PK_orders] PRIMARY KEY NONCLUSTERED ([tenant_id] ASC, [order_id] DESC)"
        ));
        assert!(ddl.contains(
            "CONSTRAINT [UQ_orders_note] UNIQUE NONCLUSTERED ([tenant_id] ASC, [note] ASC)"
        ));
        assert!(ddl.contains(
            "CONSTRAINT [FK_orders_customer] FOREIGN KEY ([tenant_id], [order_id]) REFERENCES [crm].[customers] ([tenant_id], [customer_order_id]) ON DELETE CASCADE ON UPDATE NO ACTION"
        ));
        assert!(ddl.contains("CONSTRAINT [CK_orders_status] CHECK ([status]>=(0))"));
        assert!(ddl.contains("@level0name=N'app'"));
        assert!(ddl.contains("@level1name=N'orders'"));
        assert!(ddl.contains("@value=N'Customer''s orders'"));
        assert!(ddl.contains("@level2name=N'note'"));
        assert!(ddl.contains("@value=N'Customer''s note'"));
        assert!(ddl.contains(
            "CREATE CLUSTERED INDEX [IX_orders_clustered] ON [app].[orders] ([status] ASC)"
        ));
        assert!(ddl.contains(
            "CREATE UNIQUE NONCLUSTERED INDEX [IX_orders_lookup] ON [app].[orders] ([order_id] DESC) INCLUDE ([note]) WHERE ([status]>(0))"
        ));
        assert!(ddl.contains(");\nEXEC sys.sp_addextendedproperty"));
        assert!(
            !ddl.ends_with(';'),
            "format handler owns the final script semicolon"
        );

        let queries = connection.queries();
        assert_eq!(queries.len(), 6);
        assert!(queries.iter().all(|query| query.contains("[salesdb].sys.")));
        let index_query = queries
            .iter()
            .find(|query| query.contains("i.is_unique_constraint = 0"))
            .expect("ordinary index metadata query should be executed");
        assert!(index_query.contains("i.is_primary_key = 0"));
    }

    #[tokio::test]
    async fn list_foreign_keys_groups_columns_by_constraint() {
        let connection = ExportDdlConnection::new();
        let foreign_keys = create_plugin()
            .list_foreign_keys(&connection, "salesdb", Some("app".to_string()), "orders")
            .await
            .expect("SQL Server foreign keys should load");

        assert_eq!(1, foreign_keys.len());
        let foreign_key = &foreign_keys[0];
        assert_eq!("FK_orders_customer", foreign_key.name);
        assert_eq!(vec!["tenant_id", "order_id"], foreign_key.columns);
        assert_eq!(Some("crm"), foreign_key.ref_schema.as_deref());
        assert_eq!("customers", foreign_key.ref_table);
        assert_eq!(
            vec!["tenant_id", "customer_order_id"],
            foreign_key.ref_columns
        );
        assert_eq!("CASCADE", foreign_key.on_delete);
        assert_eq!("NO ACTION", foreign_key.on_update);
    }

    #[test]
    fn test_capabilities_support_schema() {
        let plugin = create_plugin();
        assert!(plugin.capabilities().supports_schema);
    }

    #[test]
    fn test_capabilities_support_sequences() {
        let plugin = create_plugin();
        assert!(plugin.capabilities().supports_sequences);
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
                DatabaseFormKind::CreateSchema,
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
                .any(|action| action.id == DatabaseActionId::CreateSchema)
        );
    }

    #[test]
    fn test_format_pagination() {
        let plugin = create_plugin();
        assert_eq!(
            plugin.format_pagination(10, 20, " ORDER BY id"),
            " OFFSET 20 ROWS FETCH NEXT 10 ROWS ONLY"
        );
        assert_eq!(
            plugin.format_pagination(500, 0, ""),
            " ORDER BY (SELECT NULL) OFFSET 0 ROWS FETCH NEXT 500 ROWS ONLY"
        );
    }

    /// 只回答兼容级别探测的假连接，用于分页能力分流测试。
    struct PaginationProbeConnection {
        config: DbConnectionConfig,
        compatibility_level: Option<&'static str>,
    }

    impl PaginationProbeConnection {
        fn new(compatibility_level: Option<&'static str>) -> Self {
            Self {
                config: DbConnectionConfig {
                    id: "mssql-pagination-probe".to_string(),
                    name: "SQL Server pagination probe".to_string(),
                    database_type: DatabaseType::MSSQL,
                    host: "localhost".to_string(),
                    port: 1433,
                    username: "sa".to_string(),
                    password: String::new(),
                    credential_reference: None,
                    database: Some("legacy_compat".to_string()),
                    service_name: None,
                    sid: None,
                    workspace_id: None,
                    proxy: None,
                    extra_params: Default::default(),
                },
                compatibility_level,
            }
        }
    }

    #[async_trait::async_trait]
    impl DbConnection for PaginationProbeConnection {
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
            Err(DbError::query(
                "execute should not be used by pagination tests",
            ))
        }

        async fn query(&self, query: &str) -> Result<SqlResult, DbError> {
            let Some(compatibility_level) = self.compatibility_level else {
                return Err(DbError::query("compatibility probe denied"));
            };
            assert!(
                query.contains("compatibility_level"),
                "unexpected probe query: {query}"
            );
            Ok(SqlResult::Query(QueryResult {
                sql: query.to_string(),
                columns: vec!["compatibility_level".to_string()],
                column_meta: vec![],
                rows: vec![vec![Some(compatibility_level.to_string())]],
                binary_cells: vec![],
                elapsed_ms: 0,
                ..Default::default()
            }))
        }

        async fn current_database(&self) -> Result<Option<String>, DbError> {
            Ok(self.config.database.clone())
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
    fn offset_fetch_requires_compatibility_level_110() {
        assert_eq!(false, mssql_offset_fetch_supported(100));
        assert_eq!(false, mssql_offset_fetch_supported(109));
        assert_eq!(true, mssql_offset_fetch_supported(110));
        assert_eq!(true, mssql_offset_fetch_supported(160));
    }

    #[test]
    fn compatibility_probe_sql_escapes_database_name() {
        assert_eq!(
            "SELECT compatibility_level FROM sys.databases WHERE name = N'O''Brien'",
            mssql_compatibility_level_sql("O'Brien")
        );
        assert_eq!(
            "SELECT compatibility_level FROM sys.databases WHERE database_id = DB_ID()",
            mssql_compatibility_level_sql("  ")
        );
    }

    #[test]
    fn legacy_pagination_wraps_row_number_without_offset_fetch() {
        let query = mssql_legacy_paginated_query(
            "SELECT * FROM [sales].[dbo].[orders] WHERE [status] = 'open'",
            25,
            50,
            " ORDER BY [id] DESC",
        );

        let expected = concat!(
            "SELECT * FROM (SELECT *, ROW_NUMBER() OVER (ORDER BY [id] DESC) AS ",
            "[__navop_pagination_rownum__] FROM (SELECT * FROM [sales].[dbo].[orders] ",
            "WHERE [status] = 'open') AS [navop_pagination_source]) AS ",
            "[navop_pagination_page] WHERE [__navop_pagination_rownum__] BETWEEN 51 AND 75 ",
            "ORDER BY [__navop_pagination_rownum__]",
        );
        assert_eq!(expected, query.sql);
        assert_eq!(false, query.sql.contains("OFFSET"));
        assert_eq!(false, query.sql.contains("FETCH NEXT"));
    }

    #[test]
    fn legacy_pagination_without_order_uses_arbitrary_order() {
        let query = mssql_legacy_paginated_query("SELECT * FROM [orders]", 10, 0, "");

        assert_eq!(
            true,
            query
                .sql
                .contains("ROW_NUMBER() OVER (ORDER BY (SELECT NULL))")
        );
        assert_eq!(
            true,
            query
                .sql
                .contains("WHERE [__navop_pagination_rownum__] BETWEEN 1 AND 10")
        );
    }

    #[tokio::test]
    async fn legacy_compatibility_level_uses_row_number_pagination() {
        let plugin = create_plugin();
        let connection = PaginationProbeConnection::new(Some("100"));

        assert_eq!(
            false,
            plugin
                .supports_offset_fetch_pagination(&connection, "legacy_compat")
                .await
                .expect("compatibility probe should succeed")
        );

        let query = plugin
            .paginated_query_for_connection(
                &connection,
                "legacy_compat",
                "SELECT * FROM [sales].[dbo].[orders]",
                25,
                0,
                " ORDER BY [id]",
            )
            .await
            .expect("legacy pagination should be available");

        assert_eq!(
            true,
            query.sql.contains("ROW_NUMBER() OVER (ORDER BY [id])")
        );
        assert_eq!(true, query.sql.contains("BETWEEN 1 AND 25"));
        assert_eq!(false, query.sql.contains("FETCH NEXT"));
    }

    #[tokio::test]
    async fn modern_compatibility_level_keeps_offset_fetch() {
        let plugin = create_plugin();
        let connection = PaginationProbeConnection::new(Some("150"));

        let query = plugin
            .paginated_query_for_connection(
                &connection,
                "legacy_compat",
                "SELECT * FROM [sales].[dbo].[orders]",
                25,
                50,
                " ORDER BY [id]",
            )
            .await
            .expect("offset fetch pagination should be available");

        assert_eq!(
            "SELECT * FROM [sales].[dbo].[orders] ORDER BY [id] OFFSET 50 ROWS FETCH NEXT 25 ROWS ONLY",
            query.sql
        );
    }

    #[tokio::test]
    async fn compatibility_probe_failure_keeps_offset_fetch() {
        let plugin = create_plugin();
        let connection = PaginationProbeConnection::new(None);

        assert_eq!(
            true,
            plugin
                .supports_offset_fetch_pagination(&connection, "legacy_compat")
                .await
                .expect("probe failure must not fail table data loading")
        );
    }

    #[test]
    fn test_format_table_reference() {
        let plugin = create_plugin();
        assert_eq!(
            plugin.format_table_reference("mydb", None, "users"),
            "[mydb]..[users]"
        );
    }

    // ==================== DDL SQL Generation Tests ====================

    #[test]
    fn test_drop_database() {
        let plugin = create_plugin();
        let sql = plugin.drop_database("test_db");
        assert!(sql.contains("DROP DATABASE"));
        assert!(sql.contains("[test_db]"));
    }

    #[test]
    fn test_drop_table() {
        let plugin = create_plugin();

        // Test without schema
        let sql = plugin.drop_table("test_db", None, "users");
        assert!(sql.contains("DROP TABLE IF EXISTS"));
        assert!(sql.contains("[users]"));
        assert!(!sql.contains("test_db")); // database should not be in the SQL

        // Test with schema
        let sql_with_schema = plugin.drop_table("test_db", Some("dbo"), "users");
        assert!(sql_with_schema.contains("DROP TABLE IF EXISTS"));
        assert!(sql_with_schema.contains("[dbo]"));
        assert!(sql_with_schema.contains("[users]"));
        assert!(!sql_with_schema.contains("test_db")); // database should not be in the SQL
    }

    #[test]
    fn test_truncate_table() {
        let plugin = create_plugin();
        let sql = plugin.truncate_table("test_db", "users");
        assert!(sql.contains("TRUNCATE TABLE"));
        assert!(sql.contains("[users]"));
    }

    #[test]
    fn test_build_backup_table_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_backup_table_sql("test_db", Some("dbo"), "orders", "orders_bak");
        assert_eq!(sql, "SELECT * INTO [dbo].[orders_bak] FROM [dbo].[orders];");
    }

    #[test]
    fn test_drop_view() {
        let plugin = create_plugin();
        let sql = plugin.drop_view("test_db", "my_view");
        assert!(sql.contains("DROP VIEW"));
        assert!(sql.contains("[my_view]"));
    }

    #[test]
    fn test_build_list_users_sql() {
        let plugin = create_plugin();
        let sql = plugin
            .build_list_users_sql(Some("appdb"))
            .expect("MSSQL supports user listing");

        assert!(sql.contains("FROM sys.database_principals"));
        assert!(sql.contains("authentication_type_desc"));
        assert!(sql.contains("default_schema_name"));
    }

    #[test]
    fn test_build_mssql_user_operation_sql() {
        let plugin = create_plugin();
        let request = user_request(
            "app]user",
            Some("appdb"),
            &[("password", "pa'ss"), ("role", "db_datareader")],
        );

        assert_eq!(
            Some(
                "CREATE LOGIN [app]]user] WITH PASSWORD = 'pa''ss';\nCREATE USER [app]]user] FOR LOGIN [app]]user];"
                    .to_string()
            ),
            plugin.build_create_user_sql(&request)
        );
        assert_eq!(
            Some("ALTER LOGIN [app]]user] WITH PASSWORD = 'pa''ss';".to_string()),
            plugin.build_modify_user_sql(&request)
        );
        assert_eq!(
            Some("DROP USER [app]]user];\nDROP LOGIN [app]]user];".to_string()),
            plugin.build_drop_user_sql(&request)
        );
        assert_eq!(
            Some("ALTER ROLE [db_datareader] ADD MEMBER [app]]user];".to_string()),
            plugin.build_user_privileges_sql(&request)
        );
    }

    // ==================== Database Operations Tests ====================

    #[test]
    fn test_build_create_database_sql() {
        let plugin = create_plugin();
        let mut field_values = HashMap::new();
        field_values.insert(
            "collation".to_string(),
            "SQL_Latin1_General_CP1_CI_AS".to_string(),
        );

        let request = crate::plugin::DatabaseOperationRequest {
            database_name: "new_db".to_string(),
            field_values,
        };

        let sql = plugin.build_create_database_sql(&request);
        assert!(sql.contains("CREATE DATABASE"));
        assert!(sql.contains("[new_db]"));
        assert!(sql.contains("COLLATE"));
    }

    #[test]
    fn test_build_modify_database_sql() {
        let plugin = create_plugin();
        let mut field_values = HashMap::new();
        field_values.insert(
            "collation".to_string(),
            "SQL_Latin1_General_CP1_CI_AS".to_string(),
        );

        let request = crate::plugin::DatabaseOperationRequest {
            database_name: "my_db".to_string(),
            field_values,
        };

        let sql = plugin.build_modify_database_sql(&request);
        assert!(sql.contains("ALTER DATABASE"));
        assert!(sql.contains("[my_db]"));
    }

    #[test]
    fn test_build_drop_database_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_drop_database_sql("old_db");
        assert!(sql.contains("DROP DATABASE"));
        assert!(sql.contains("[old_db]"));
    }

    // ==================== Schema Operations Tests ====================

    #[test]
    fn test_build_create_schema_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_create_schema_sql("my_schema");
        assert!(sql.contains("CREATE SCHEMA"));
        assert!(sql.contains("[my_schema]"));
    }

    #[test]
    fn test_build_drop_schema_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_drop_schema_sql("my_schema");
        assert!(sql.contains("DROP SCHEMA"));
        assert!(sql.contains("[my_schema]"));
    }

    #[test]
    fn test_build_comment_schema_sql() {
        let plugin = create_plugin();
        let sql = plugin.build_comment_schema_sql("my_schema", "Test schema");
        assert!(sql.is_some());
        let sql = sql.unwrap();
        assert!(sql.contains("sp_addextendedproperty"));
        assert!(sql.contains("my_schema"));
        assert!(sql.contains("Test schema"));
    }

    // ==================== Column Definition Tests ====================

    #[test]
    fn test_build_column_def_simple() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("id")
            .data_type("INT")
            .nullable(false)
            .primary_key(true);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("[id]"));
        assert!(def.contains("INT"));
        assert!(def.contains("NOT NULL"));
    }

    #[test]
    fn test_build_column_def_with_length() {
        let plugin = create_plugin();
        let col = ColumnDefinition::new("name")
            .data_type("NVARCHAR")
            .length(255)
            .nullable(true);

        let def = plugin.build_column_def(&col);
        assert!(def.contains("[name]"));
        assert!(def.contains("NVARCHAR(255)"));
        assert!(!def.contains("NOT NULL"));
    }

    #[test]
    fn test_build_column_def_with_default() {
        let plugin = create_plugin();
        let mut col = ColumnDefinition::new("status")
            .data_type("INT")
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
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INT")
                    .nullable(false)
                    .primary_key(true)
                    .auto_increment(true),
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
                    .length(100),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_create_table_sql(&design);
        assert!(sql.contains("CREATE TABLE [users]"));
        assert!(sql.contains("[id]"));
        assert!(sql.contains("INT"));
        assert!(sql.contains("[name]"));
        assert!(sql.contains("NVARCHAR(100)"));
        assert!(sql.contains("PRIMARY KEY"));
    }

    #[test]
    fn test_build_create_table_sql_with_comments() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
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
        assert!(sql.contains("sp_addextendedproperty"));
        assert!(sql.contains("@level1name=N'users'"));
        assert!(sql.contains("@level2name=N'name'"));
        assert!(sql.contains("@value=N'User table'"));
        assert!(sql.contains("@value=N'Display name'"));
    }

    #[test]
    fn test_build_create_table_sql_with_indexes() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "orders".to_string(),
            columns: vec![
                ColumnDefinition::new("id")
                    .data_type("INT")
                    .nullable(false)
                    .primary_key(true),
                ColumnDefinition::new("user_id")
                    .data_type("INT")
                    .nullable(false),
                ColumnDefinition::new("email")
                    .data_type("NVARCHAR")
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
        assert!(sql.contains("INDEX [idx_user_id]"));
        assert!(sql.contains("UNIQUE INDEX [idx_email]"));
    }

    #[test]
    fn test_build_create_table_sql_with_foreign_keys() {
        let plugin = create_plugin();
        let design = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT").nullable(false),
                ColumnDefinition::new("order_id")
                    .data_type("INT")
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
            "CONSTRAINT [fk_order_items_order] FOREIGN KEY ([order_id]) REFERENCES [orders] ([id]) ON DELETE CASCADE ON UPDATE NO ACTION"
        ));
    }

    // ==================== ALTER TABLE Tests ====================

    #[test]
    fn test_build_alter_table_sql_add_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("id").data_type("INT")],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT"),
                ColumnDefinition::new("email")
                    .data_type("NVARCHAR")
                    .length(100),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("ADD"));
        assert!(sql.contains("[email]"));
    }

    #[test]
    fn test_build_alter_table_sql_drop_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT"),
                ColumnDefinition::new("old_column")
                    .data_type("NVARCHAR")
                    .length(50),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![ColumnDefinition::new("id").data_type("INT")],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("DROP COLUMN"));
        assert!(sql.contains("[old_column]"));
    }

    #[test]
    fn test_build_alter_table_sql_modify_column() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
                    .length(50),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
                    .length(100)
                    .nullable(false),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("ALTER COLUMN"));
        assert!(sql.contains("[name] NVARCHAR(100)"));
        assert!(sql.contains("NOT NULL"));
    }

    #[test]
    fn test_build_alter_table_sql_updates_comments_only() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
                    .length(50),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };
        let new = TableDesign {
            columns: vec![
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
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
        assert!(sql.contains("sp_addextendedproperty"));
        assert!(sql.contains("@level1name=N'users'"));
        assert!(sql.contains("@level2name=N'name'"));
        assert!(sql.contains("@value=N'User table'"));
        assert!(sql.contains("@value=N'Display name'"));
    }

    #[test]
    fn test_build_alter_table_sql_add_unique_index() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT"),
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
                    .length(50),
            ],
            indexes: vec![],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let new = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "users".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT"),
                ColumnDefinition::new("name")
                    .data_type("NVARCHAR")
                    .length(50),
            ],
            indexes: vec![
                IndexDefinition::new("idx_name")
                    .columns(vec!["name".to_string()])
                    .unique(true),
            ],
            foreign_keys: vec![],
            options: TableOptions::default(),
        };

        let sql = plugin.build_alter_table_sql(&original, &new);
        assert!(sql.contains("CREATE UNIQUE INDEX"));
        assert!(sql.contains("[idx_name]"));
        assert!(sql.contains("[name]"));
    }

    #[test]
    fn test_build_alter_table_sql_add_and_drop_foreign_keys() {
        let plugin = create_plugin();

        let original = TableDesign {
            database_name: "test_db".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT"),
                ColumnDefinition::new("order_id").data_type("INT"),
                ColumnDefinition::new("legacy_order_id").data_type("INT"),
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
            database_name: "test_db".to_string(),
            table_name: "order_items".to_string(),
            columns: vec![
                ColumnDefinition::new("id").data_type("INT"),
                ColumnDefinition::new("order_id").data_type("INT"),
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

        assert!(sql.contains("ALTER TABLE [order_items] DROP CONSTRAINT [fk_order_items_legacy];"));
        assert!(
            sql.find("DROP CONSTRAINT [fk_order_items_legacy]").unwrap()
                < sql.find("DROP COLUMN [legacy_order_id]").unwrap()
        );
        assert!(sql.contains(
            "ALTER TABLE [order_items] ADD CONSTRAINT [fk_order_items_order] FOREIGN KEY ([order_id]) REFERENCES [orders] ([id]) ON DELETE CASCADE ON UPDATE NO ACTION;"
        ));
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

        assert!(info.keywords.iter().any(|(k, _)| *k == "TOP"));
    }

    #[test]
    fn view_definition_query_quotes_catalog_identifiers_and_literals() {
        let sql = mssql_view_definition_sql("app]db", "dbo'x", "v'1");

        assert!(sql.contains("FROM [app]]db].sys.views v"));
        assert!(sql.contains("INNER JOIN [app]]db].sys.sql_modules sm"));
        assert!(sql.contains("s.name = N'dbo''x'"));
        assert!(sql.contains("v.name = N'v''1'"));
        assert!(mssql_view_definition_sql("", "dbo", "v1").contains("FROM sys.views v"));
        assert!(create_plugin().supports_view_definition());
    }
}
