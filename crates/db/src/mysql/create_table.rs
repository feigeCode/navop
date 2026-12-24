use crate::TableDesign;
use crate::plugin::DatabasePlugin;

use super::plugin::{MySqlPlugin, executable_mysql_option};

pub(super) fn build_create_table_sql(
    plugin: &MySqlPlugin,
    design: &TableDesign,
    qualified: bool,
) -> String {
    let table_reference = if qualified {
        plugin.format_table_reference(&design.database_name, None, &design.table_name)
    } else {
        plugin.quote_identifier(&design.table_name)
    };
    let mut sql = format!("CREATE TABLE {table_reference} (\n");
    let mut definitions = Vec::new();
    for column in &design.columns {
        definitions.push(format!("  {}", plugin.build_column_def(column)));
    }
    append_primary_key(plugin, design, &mut definitions);
    append_indexes(plugin, design, &mut definitions);
    for foreign_key in &design.foreign_keys {
        definitions.push(format!("  {}", plugin.build_foreign_key_def(foreign_key)));
    }
    sql.push_str(&definitions.join(",\n"));
    sql.push_str("\n)");
    append_options(design, &mut sql);
    sql.push(';');
    sql
}

fn append_primary_key(plugin: &MySqlPlugin, design: &TableDesign, definitions: &mut Vec<String>) {
    let columns = design
        .columns
        .iter()
        .filter(|column| column.is_primary_key)
        .map(|column| plugin.quote_identifier(&column.name))
        .collect::<Vec<_>>();
    if !columns.is_empty() {
        definitions.push(format!("  PRIMARY KEY ({})", columns.join(", ")));
    }
}

fn append_indexes(plugin: &MySqlPlugin, design: &TableDesign, definitions: &mut Vec<String>) {
    for index in design.indexes.iter().filter(|index| !index.is_primary) {
        let columns = index
            .columns
            .iter()
            .map(|column| plugin.quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let kind = if index.is_unique {
            "UNIQUE INDEX"
        } else {
            "INDEX"
        };
        definitions.push(format!(
            "  {kind} {} ({columns})",
            plugin.quote_identifier(&index.name)
        ));
    }
}

fn append_options(design: &TableDesign, sql: &mut String) {
    if let Some(engine) = executable_mysql_option(design.options.engine.as_deref()) {
        sql.push_str(&format!(" ENGINE={engine}"));
    }
    if let Some(charset) = executable_mysql_option(design.options.charset.as_deref()) {
        sql.push_str(&format!(" DEFAULT CHARSET={charset}"));
    }
    if let Some(collation) = executable_mysql_option(design.options.collation.as_deref()) {
        sql.push_str(&format!(" COLLATE={collation}"));
    }
    if !design.options.comment.is_empty() {
        sql.push_str(&format!(
            " COMMENT={}",
            crate::sql_literal::quote_mysql_string(&design.options.comment)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ColumnDefinition;
    use crate::mysql::plugin;

    #[test]
    fn qualified_transfer_create_uses_target_database() {
        let mut design = TableDesign::new("warehouse", "users");
        design.columns.push(
            ColumnDefinition::new("id")
                .data_type("BIGINT")
                .primary_key(true),
        );

        let sql = build_create_table_sql(&MySqlPlugin::new(), &design, true);

        assert!(sql.starts_with("CREATE TABLE `warehouse`.`users`"), "{sql}");
    }

    #[test]
    fn mysql_create_escapes_default_and_comment_literals() {
        let mut design = TableDesign::new("app", "users");
        design.options.comment = r"C:\logs\".into();
        design.columns.push(
            ColumnDefinition::new("state")
                .data_type("VARCHAR(20)")
                .default_value("active")
                .comment(r"C:\logs\"),
        );
        design.columns.push(
            ColumnDefinition::new("nickname")
                .data_type("VARCHAR(40)")
                .default_value("O'Reilly\\path"),
        );
        design.columns.push(
            ColumnDefinition::new("status")
                .data_type("VARCHAR(20)")
                .default_value("'ready'"),
        );
        design.columns.push(
            ColumnDefinition::new("token")
                .data_type("VARCHAR(36)")
                .default_value("(uuid())"),
        );
        design.columns.push(
            ColumnDefinition::new("payload")
                .data_type("JSON")
                .default_value("json_object()"),
        );
        design.columns.push(
            ColumnDefinition::new("created_at")
                .data_type("DATETIME")
                .default_value("now()"),
        );
        design.columns.push(
            ColumnDefinition::new("note")
                .data_type("VARCHAR(100)")
                .default_value("json_object(); DROP TABLE users"),
        );

        let sql = build_create_table_sql(&MySqlPlugin::new(), &design, false);

        assert!(sql.contains("DEFAULT 'active'"), "{sql}");
        assert!(sql.contains(r"COMMENT 'C:\\logs\\'"), "{sql}");
        assert!(sql.contains(r"DEFAULT 'O''Reilly\\path'"), "{sql}");
        assert!(sql.contains("DEFAULT 'ready'"), "{sql}");
        assert!(sql.contains("DEFAULT (uuid())"), "{sql}");
        assert!(sql.contains("DEFAULT (json_object())"), "{sql}");
        assert!(sql.contains("DEFAULT now()"), "{sql}");
        assert!(
            sql.contains("DEFAULT 'json_object(); DROP TABLE users'"),
            "{sql}"
        );
    }

    #[test]
    fn generated_metadata_does_not_reject_default_generated_columns() {
        assert!(!plugin::mysql_extra_is_generated(
            "DEFAULT_GENERATED".into()
        ));
        assert!(plugin::mysql_extra_is_generated("VIRTUAL GENERATED".into()));
        assert!(plugin::mysql_extra_is_generated("STORED GENERATED".into()));
    }
}
