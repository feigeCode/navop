use std::time::Duration;

use db_value::CellState;
use rusqlite::types::ValueRef;

use super::protocol::{ProtocolStatement, WireCell};
use crate::connection::DbError;
use crate::executor::SqlResult;
use crate::sqlite::SqliteDbConnection;

pub(super) fn statement_to_result(
    statement: ProtocolStatement,
    sql: String,
    elapsed: Duration,
) -> Result<SqlResult, DbError> {
    if statement.columns.is_empty() {
        return Ok(SqliteDbConnection::build_exec_result(
            sql,
            statement.rows_affected,
            elapsed.as_millis(),
        ));
    }

    let column_types = (0..statement.columns.len())
        .map(|index| infer_column_type(&statement.rows, index))
        .collect();
    let mut cells_rows = Vec::with_capacity(statement.rows.len());
    let mut display_rows = Vec::with_capacity(statement.rows.len());
    for row in &statement.rows {
        let values = row.iter().map(decode_cell).collect::<Result<Vec<_>, _>>()?;
        let (cells, display) = values.into_iter().unzip();
        cells_rows.push(cells);
        display_rows.push(display);
    }
    Ok(SqliteDbConnection::build_query_result(
        statement.columns,
        column_types,
        cells_rows,
        display_rows,
        sql,
        elapsed.as_millis(),
    ))
}

fn decode_cell(cell: &WireCell) -> Result<(CellState, Option<String>), DbError> {
    let Some(bytes) = cell.value.as_deref() else {
        return Ok(SqliteDbConnection::extract_value(ValueRef::Null));
    };
    match cell.sqlite_type {
        1 => {
            let value = parse_number::<i64>(bytes, "INTEGER")?;
            Ok(SqliteDbConnection::extract_value(ValueRef::Integer(value)))
        }
        2 => {
            let value = parse_number::<f64>(bytes, "REAL")?;
            Ok(SqliteDbConnection::extract_value(ValueRef::Real(value)))
        }
        3 | -2 => Ok(SqliteDbConnection::extract_value(ValueRef::Text(bytes))),
        4 => Ok(SqliteDbConnection::extract_value(ValueRef::Blob(bytes))),
        5 => Err(DbError::query(
            "Navicat response marked a non-NULL value as NULL",
        )),
        _ => Err(DbError::query(
            "Navicat response contains an unsupported SQLite storage class",
        )),
    }
}

fn parse_number<T>(bytes: &[u8], native_type: &str) -> Result<T, DbError>
where
    T: std::str::FromStr,
{
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DbError::query(format!("Navicat {native_type} value is not UTF-8")))?;
    text.parse::<T>()
        .map_err(|_| DbError::query(format!("Navicat {native_type} value is malformed")))
}

fn infer_column_type(rows: &[Vec<WireCell>], index: usize) -> Option<String> {
    rows.iter().find_map(|row| {
        let cell = row.get(index)?;
        cell.value.as_ref()?;
        let native_type = match cell.sqlite_type {
            1 => "INTEGER",
            2 => "REAL",
            3 | -2 => "TEXT",
            4 => "BLOB",
            _ => return None,
        };
        Some(native_type.to_string())
    })
}
