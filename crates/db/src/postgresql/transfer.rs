use anyhow::Result;

use crate::plugin::{DatabasePlugin, TransferSequenceRequest};
use crate::{SqlResult, SqlResult::*};

use super::plugin::PostgresPlugin;

pub(super) async fn advance_sequences_after_transfer(
    plugin: &PostgresPlugin,
    request: TransferSequenceRequest<'_>,
) -> Result<Vec<String>> {
    let columns = plugin
        .list_columns(
            request.connection,
            request.database,
            request.schema.map(str::to_string),
            request.table,
        )
        .await?;
    let table = plugin.format_table_reference(request.database, request.schema, request.table);
    let mut statements = Vec::new();
    for column in columns.iter().filter(|column| column.is_auto_increment) {
        let lookup = sequence_lookup_sql(&table, &column.name);
        let result = request.connection.query(&lookup).await?;
        let Some(sequence) = first_text(&result) else {
            continue;
        };
        statements.push(sequence_advance_sql(
            &table,
            &plugin.quote_identifier(&column.name),
            &sequence,
        ));
    }
    Ok(statements)
}

fn sequence_lookup_sql(table: &str, column: &str) -> String {
    format!(
        "SELECT pg_catalog.pg_get_serial_sequence('{}', '{}')",
        table.replace('\'', "''"),
        column.replace('\'', "''")
    )
}

fn sequence_advance_sql(table: &str, column: &str, sequence: &str) -> String {
    format!(
        "SELECT pg_catalog.setval('{sequence_literal}', GREATEST(\
         (SELECT MAX({column_name}) FROM {table}), \
         (SELECT last_value FROM {sequence})), true)",
        sequence_literal = sequence.replace('\'', "''"),
        column_name = column,
    )
}

fn first_text(result: &SqlResult) -> Option<String> {
    let Query(result) = result else {
        return None;
    };
    result.rows.first()?.first()?.as_deref().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_sequence_advance_uses_max_and_current_without_moving_backwards() {
        let sql = sequence_advance_sql("public.items", "id", "public.items_id_seq");

        assert!(sql.contains("GREATEST"), "{sql}");
        assert!(sql.contains("MAX(id)"), "{sql}");
        assert!(sql.contains("last_value FROM public.items_id_seq"), "{sql}");
        assert!(sql.ends_with("true)"), "{sql}");
    }
}
