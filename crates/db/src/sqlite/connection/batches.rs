use super::*;
use crate::{BoundQuery, SqlValue};
use rusqlite::types::Value;

fn bind(value: SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Int(n) => Value::Integer(n),
        SqlValue::Bool(b) => Value::Integer(i64::from(b)),
        SqlValue::Float(n) => Value::Real(n),
        SqlValue::String(s) => Value::Text(s),
        SqlValue::Bytes(bytes) => Value::Blob(bytes),
        SqlValue::Json(value) => Value::Text(value.to_string()),
    }
}

pub(super) fn read(
    conn: &Connection,
    query: BoundQuery,
    tx: mpsc::Sender<SqlResult>,
) -> rusqlite::Result<()> {
    let start = Instant::now();
    let mut stmt = conn.prepare(&query.sql)?;
    if !stmt.readonly() || stmt.column_count() == 0 || query.batch_size == 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let columns = stmt.columns();
    let names: Vec<_> = columns.iter().map(|col| col.name().to_owned()).collect();
    let types: Vec<_> = columns
        .iter()
        .map(|col| col.decl_type().map(str::to_owned))
        .collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(
        query.params.into_iter().map(bind),
    ))?;
    while !tx.is_closed() {
        let mut cells = Vec::new();
        let mut display = Vec::new();
        while cells.len() < query.batch_size {
            let Some(row) = rows.next()? else { break };
            let values = (0..names.len())
                .map(|i| row.get_ref(i).map(SqliteDbConnection::extract_value))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let (typed, text) = values.into_iter().unzip();
            cells.push(typed);
            display.push(text);
        }
        let last = cells.len() < query.batch_size || query.single_page;
        let result = SqliteDbConnection::build_query_result(
            names.clone(),
            types.clone(),
            cells,
            display,
            query.sql.clone(),
            start.elapsed().as_millis(),
        );
        if tx.blocking_send(result).is_err() || last {
            break;
        }
    }
    Ok(())
}
