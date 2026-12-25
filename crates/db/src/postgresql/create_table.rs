use crate::TableDesign;
use crate::plugin::DatabasePlugin;

use super::plugin::PostgresPlugin;

pub(super) fn build_create_table_sql(
    plugin: &PostgresPlugin,
    design: &TableDesign,
    schema: Option<&str>,
) -> String {
    let table_reference = match schema {
        Some(schema) => {
            plugin.format_table_reference(&design.database_name, Some(schema), &design.table_name)
        }
        None => plugin.quote_identifier(&design.table_name),
    };
    let mut sql = format!("CREATE TABLE {table_reference} (\n");
    let mut definitions = Vec::new();
    for column in &design.columns {
        definitions.push(format!("  {}", plugin.build_column_def(column)));
    }
    append_primary_key(plugin, design, &mut definitions);
    for foreign_key in &design.foreign_keys {
        definitions.push(format!("  {}", plugin.build_foreign_key_def(foreign_key)));
    }
    sql.push_str(&definitions.join(",\n"));
    sql.push_str("\n);");
    for comment in design_comment_sql(plugin, design, &table_reference) {
        sql.push('\n');
        sql.push_str(&comment);
    }
    append_indexes(plugin, design, &table_reference, &mut sql);
    sql
}

fn append_primary_key(
    plugin: &PostgresPlugin,
    design: &TableDesign,
    definitions: &mut Vec<String>,
) {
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

fn design_comment_sql(
    plugin: &PostgresPlugin,
    design: &TableDesign,
    table_reference: &str,
) -> Vec<String> {
    let mut statements = Vec::new();
    if !design.options.comment.is_empty() {
        statements.push(format!(
            "COMMENT ON TABLE {table_reference} IS '{}';",
            design.options.comment.replace('\'', "''")
        ));
    }
    statements.extend(
        design
            .columns
            .iter()
            .filter(|column| !column.comment.is_empty())
            .map(|column| {
                format!(
                    "COMMENT ON COLUMN {table_reference}.{} IS '{}';",
                    plugin.quote_identifier(&column.name),
                    column.comment.replace('\'', "''")
                )
            }),
    );
    statements
}

fn append_indexes(
    plugin: &PostgresPlugin,
    design: &TableDesign,
    table_reference: &str,
    sql: &mut String,
) {
    for index in design.indexes.iter().filter(|index| !index.is_primary) {
        let columns = index
            .columns
            .iter()
            .map(|column| plugin.quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let unique = if index.is_unique { "UNIQUE " } else { "" };
        sql.push_str(&format!(
            "\nCREATE {unique}INDEX {} ON {table_reference} ({columns});",
            plugin.quote_identifier(&index.name)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ColumnDefinition;

    #[test]
    fn transfer_create_uses_explicit_target_schema() {
        let mut design = TableDesign::new("app", "users");
        design.columns.push(
            ColumnDefinition::new("id")
                .data_type("BIGINT")
                .primary_key(true),
        );

        let sql = build_create_table_sql(&PostgresPlugin::new(), &design, Some("tenant"));

        assert!(
            sql.starts_with("CREATE TABLE \"tenant\".\"users\""),
            "{sql}"
        );
    }

    #[test]
    fn default_create_preserves_unqualified_reference() {
        let mut design = TableDesign::new("app", "users");
        design
            .columns
            .push(ColumnDefinition::new("id").data_type("BIGINT"));

        let sql = build_create_table_sql(&PostgresPlugin::new(), &design, None);

        assert!(sql.starts_with("CREATE TABLE \"users\""), "{sql}");
        assert!(!sql.contains("public"), "{sql}");
    }
}
