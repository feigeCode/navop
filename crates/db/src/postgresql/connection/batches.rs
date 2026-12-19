use super::*;
use crate::{BoundQuery, SqlValue};
use smol::stream::StreamExt;
use tokio_postgres::types::{ToSql, Type, IsNull, to_sql_checked};
use ::bytes::BytesMut;

#[derive(Debug)]
struct SqlNull;

impl ToSql for SqlNull {
    fn to_sql(&self, _: &Type, _: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        Ok(IsNull::Yes)
    }

    fn accepts(_: &Type) -> bool { true }
    to_sql_checked!();
}

type Param = Box<dyn ToSql + Sync + Send>;

fn bind(value: SqlValue, ty: &Type) -> Result<Param, DbError> {
    let invalid = || DbError::query(format!("invalid parameter for {}", ty.name()));
    let param: Param = match value {
        SqlValue::Null => Box::new(SqlNull),
        SqlValue::Json(_) => return Err(invalid()),
        _ => match (value, ty) {
        (SqlValue::Int(n), &Type::INT2) => Box::new(i16::try_from(n).map_err(|_| invalid())?),
        (SqlValue::Int(n), &Type::INT4) => Box::new(i32::try_from(n).map_err(|_| invalid())?),
        (SqlValue::Int(n), &Type::FLOAT4) => Box::new(n as f32),
        (SqlValue::Int(n), &Type::FLOAT8) => Box::new(n as f64),
        (SqlValue::Int(n), &Type::NUMERIC) => Box::new(n.to_string()),
        (SqlValue::Int(n), &Type::INT8) => Box::new(n),
        (SqlValue::Int(n), _) => Box::new(n.to_string()),
        (SqlValue::Float(n), &Type::FLOAT4) => Box::new(n as f32),
        (SqlValue::Float(n), _) => Box::new(n),
        (SqlValue::Bool(v), _) => Box::new(v),
        (SqlValue::String(v), _) => Box::new(v),
        (SqlValue::Bytes(v), _) => Box::new(v),
        (SqlValue::Null | SqlValue::Json(_), _) => unreachable!(),
        },
    };
    Ok(param)
}

pub(super) async fn read(
    client: &Client,
    request: BoundQuery,
    tx: mpsc::Sender<SqlResult>,
) -> Result<(), DbError> {
    let failure =
        |e: tokio_postgres::Error| DbError::query(PostgresDbConnection::postgres_error_message(&e));
    let start = Instant::now();
    let stmt = client.prepare(&request.sql).await.map_err(failure)?;
    if stmt.params().len() != request.params.len() || stmt.columns().is_empty() {
        return Err(DbError::query("expected a query with matching parameters"));
    }
    let params = request
        .params
        .into_iter()
        .zip(stmt.params())
        .map(|(v, ty)| bind(v, ty))
        .collect::<Result<Vec<_>, _>>()?;
    let refs = params.iter().map(|p| &**p as &(dyn ToSql + Sync));
    let stream = client.query_raw(&stmt, refs).await.map_err(failure)?;
    tokio::pin!(stream);
    while !tx.is_closed() {
        let mut rows = Vec::new();
        while rows.len() < request.batch_size {
            let Some(row) = stream.next().await else {
                break;
            };
            rows.push(row.map_err(failure)?);
        }
        let last = rows.len() < request.batch_size || request.single_page;
        let batch = PostgresDbConnection::build_query_result(
            &stmt,
            rows,
            request.sql.clone(),
            start.elapsed().as_millis(),
        );
        if tx.send(batch).await.is_err() || last {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nsh_database_postgres_null_supports_all_parameter_types() {
        for ty in [Type::TEXT, Type::NUMERIC, Type::UUID, Type::BYTEA, Type::JSONB] {
            let mut out = BytesMut::new();
            assert!(matches!(bind(SqlValue::Null, &ty).unwrap().to_sql_checked(&ty, &mut out), Ok(IsNull::Yes)));
        }
        assert!(bind(SqlValue::Json(serde_json::json!({})), &Type::JSONB).is_err());
    }
}
