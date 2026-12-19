//! Prepared queries use one bounded channel per cursor, never an in-memory
//! copy of the full result. A cursor is scoped to one engine and one lease.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use db::{BoundQuery, SqlResult, SqlValue};
use extension_component::protocol::DbError;
use extension_runtime::extension_db_gateway::ExtensionDbGateway;
use serde_json::{Value, json};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::super::abi_db::{batch_json, db_failure};
use super::{
    SurfaceApi,
    database::{ActiveQuery, MAX_SAFE_INTEGER, bounded, current, gateway},
    required_str,
};

const MAX_CURSORS: usize = 8;
const MAX_PARAMS: usize = 1024;
const INVALID: &str = "INVALID_HANDLE: 游标不存在或已关闭";

type Producer = JoinHandle<Result<(), DbError>>;
struct Reader {
    rx: mpsc::Receiver<SqlResult>,
    task: Producer,
}

struct Cursor {
    session: String,
    batch_size: usize,
    timeout_ms: u64,
    single: bool,
    cancel: CancellationToken,
    reader: tokio::sync::Mutex<Reader>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
pub(in crate::nsh_host) struct Cursors(Mutex<HashMap<String, Arc<Cursor>>>);

impl Cursors {
    pub(in crate::nsh_host) fn remove_session(&self, id: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, cursor| cursor.session != id);
    }

    fn remove(&self, key: &str) -> Option<Arc<Cursor>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(key)
    }
}

fn param(value: &Value) -> Result<SqlValue, String> {
    match value {
        Value::Null => Ok(SqlValue::Null),
        Value::Bool(v) => Ok(SqlValue::Bool(*v)),
        Value::String(v) => Ok(SqlValue::String(v.clone())),
        Value::Number(n) if n.is_f64() => Ok(SqlValue::Float(
            n.as_f64().ok_or("INVALID_ARGUMENT: float")?,
        )),
        Value::Number(n) => n
            .as_i64()
            .filter(|n| n.unsigned_abs() <= MAX_SAFE_INTEGER)
            .map(SqlValue::Int)
            .ok_or_else(|| "INVALID_ARGUMENT: 整数超出 JS 安全范围".into()),
        Value::Array(bytes) => bytes
            .iter()
            .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
            .collect::<Option<Vec<u8>>>()
            .map(SqlValue::Bytes)
            .ok_or_else(|| "INVALID_ARGUMENT: 非法字节".into()),
        _ => Err("INVALID_ARGUMENT: 仅支持标量或字节数组参数".into()),
    }
}

fn request(opts: &Value, single: bool) -> Result<BoundQuery, String> {
    let sql = required_str(opts, "sql", "Db.query")?;
    let params = match opts.get("params") {
        None => Vec::new(),
        Some(Value::Array(values)) if values.len() <= MAX_PARAMS => {
            values.iter().map(param).collect::<Result<_, _>>()?
        }
        _ => return Err("INVALID_ARGUMENT: params 需要数组，最多 1024 项".into()),
    };
    let batch_size = if single {
        bounded(opts, "maxRows", 1000, 1..=100_000)?
    } else {
        bounded(opts, "batchSize", 500, 1..=1000)?
    };
    Ok(BoundQuery {
        sql,
        params,
        batch_size: batch_size as usize,
        single_page: single,
    })
}

fn start(api: &SurfaceApi, opts: &Value, single: bool) -> Result<Cursor, String> {
    let id = required_str(opts, "sessionId", "Db.query")?;
    let session = api
        .db_plane
        .get(&id)
        .ok_or("INVALID_HANDLE: 数据库会话已关闭")?;
    let query = request(opts, single)?;
    let timeout_ms = bounded(opts, "timeoutMs", 0, 0..=86_400_000)?;
    let gateway = gateway(api)?;
    gateway
        .validate_query(&session, &query.sql)
        .map_err(db_failure)?;
    let active = ActiveQuery::start(api, &id)?;
    let cancel = active.token.clone();
    let batch_size = query.batch_size;
    let (tx, rx) = mpsc::channel(1);
    let task = api.session.tokio().spawn(async move {
        let _active = active;
        gateway.query_batches(&session, query, tx).await
    });
    Ok(Cursor {
        session: id,
        batch_size,
        timeout_ms,
        single,
        cancel,
        reader: tokio::sync::Mutex::new(Reader { rx, task }),
    })
}

impl Cursor {
    async fn next(&self, api: &SurfaceApi, handle: Option<&str>) -> Result<Value, String> {
        let mut reader = self
            .reader
            .try_lock()
            .map_err(|_| "DB_BUSY: 已在读取游标")?;
        let page = api.session.call_token();
        let code = tokio::select! {
            biased;
            _ = page.cancelled() => "REQUEST_CANCELLED",
            _ = self.cancel.cancelled() => "REQUEST_CANCELLED",
            _ = tokio::time::sleep(Duration::from_millis(self.timeout_ms)), if self.timeout_ms > 0 => "REQUEST_TIMEOUT",
            answer = self.read(&mut reader, handle) => return answer,
        };
        drop(api.db_plane.close(&self.session));
        Err(format!("{code}: 查询已终止，会话已失效"))
    }

    async fn read(&self, reader: &mut Reader, handle: Option<&str>) -> Result<Value, String> {
        let result = reader.rx.recv().await;
        let last = self.single
            || !matches!(&result, Some(SqlResult::Query(q)) if q.rows.len() == self.batch_size);
        if last {
            (&mut reader.task)
                .await
                .map_err(|e| format!("QUERY_FAILED: {e}"))?
                .map_err(db_failure)?;
        }
        let mut batch =
            ExtensionDbGateway::query_batch(result.ok_or("QUERY_FAILED: missing result")?)
                .map_err(db_failure)?;
        if !last {
            batch.next_cursor = handle.map(str::to_owned);
        }
        Ok(batch_json(batch))
    }
}

pub(super) async fn query(opts: Value) -> Result<Value, String> {
    let api = current()?;
    start(&api, &opts, true)?.next(&api, None).await
}

pub(super) fn open(opts: Value) -> Result<Value, String> {
    let api = current()?;
    let mut cursors = api
        .db_plane
        .cursors
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cursors.len() >= MAX_CURSORS {
        return Err("DB_BUSY: 游标数量达到上限".into());
    }
    let handle = uuid::Uuid::new_v4().to_string();
    cursors.insert(handle.clone(), Arc::new(start(&api, &opts, false)?));
    Ok(json!({"cursor":handle}))
}

pub(super) async fn fetch(opts: Value) -> Result<Value, String> {
    let api = current()?;
    let id = required_str(&opts, "cursor", "Db.fetchCursor")?;
    let cursors = &api.db_plane.cursors;
    let cursor = cursors
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
        .ok_or(INVALID)?;
    let result = cursor.next(&api, Some(&id)).await;
    let done = match &result {
        Ok(page) => page["nextCursor"].is_null(),
        Err(error) => !error.starts_with("DB_BUSY"),
    };
    if done {
        cursors.remove(&id);
    }
    result
}

pub(super) async fn close(opts: Value) -> Result<Value, String> {
    let api = current()?;
    let id = required_str(&opts, "cursor", "Db.closeCursor")?;
    if let Some(cursor) = api.db_plane.cursors.remove(&id) {
        cursor.cancel.cancel();
        let mut reader = cursor.reader.lock().await;
        reader.rx.close();
        let _ = (&mut reader.task).await;
    }
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nsh_database_bound_query_rejects_invalid_shapes() {
        for opts in [
            json!({"sql":"SELECT ?", "params":{}}),
            json!({"sql":"SELECT ?", "params":[[256]]}),
            json!({"sql":"SELECT 1", "batchSize":0}),
        ] {
            assert!(request(&opts, false).is_err());
        }
        let q = request(&json!({"sql":"SELECT ?", "params":[[0,255]]}), true).unwrap();
        assert!(matches!(&q.params[0], SqlValue::Bytes(v) if v == &[0,255]));
    }
}
