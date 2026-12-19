use std::{sync::Arc, time::Duration};

use extension_component::{
    SqlAccess,
    protocol::{ExecOptions, ExecuteSqlRequest},
};
use extension_runtime::extension_db_gateway::ExtensionDbGateway;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::super::{
    abi_db::{self, batch_json, db_failure},
    host_events,
};
use super::{SurfaceApi, metadata_source, optional_str, required_str};

pub(super) const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const MAX_PAGE: u64 = 1000;
const MAX_ROWS: u64 = 100_000;

pub(super) fn connection_id(opts: &Value) -> Result<Option<String>, String> {
    if !opts.is_object() {
        return Err("INVALID_ARGUMENT: 需要参数对象".into());
    }
    match opts.get("connectionId") {
        None => Ok(None),
        Some(Value::String(id)) if !id.trim().is_empty() => Ok(Some(id.clone())),
        Some(id) if id.as_u64().is_some_and(|v| v <= MAX_SAFE_INTEGER) => Ok(Some(id.to_string())),
        _ => Err("INVALID_ARGUMENT: connectionId 需要非空字符串或安全整数".into()),
    }
}

pub(super) fn bounded(
    opts: &Value,
    key: &str,
    default: u64,
    range: std::ops::RangeInclusive<u64>,
) -> Result<u64, String> {
    let Some(value) = opts.get(key) else {
        return Ok(default);
    };
    value
        .as_u64()
        .filter(|n| range.contains(n))
        .ok_or_else(|| format!("INVALID_ARGUMENT: {key} 需要 {range:?} 内的整数"))
}

pub(super) fn current() -> Result<Arc<SurfaceApi>, String> {
    let api = SurfaceApi::current()?;
    api.require("navop.db")?;
    Ok(api)
}

pub(super) fn gateway(api: &SurfaceApi) -> Result<ExtensionDbGateway, String> {
    let state = abi_db::current_db_state().ok_or("RUNTIME_UNAVAILABLE: 数据库状态未初始化")?;
    Ok(abi_db::gateway(&api.abi, state))
}

pub(super) struct Source {
    pub id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub gateway: ExtensionDbGateway,
}

pub(super) fn source(opts: &Value) -> Result<Source, String> {
    let api = current()?;
    let (id, database) = metadata_source(&api, opts, "Db")?;
    Ok(Source {
        id,
        database,
        schema: optional_str(opts, "schema"),
        gateway: gateway(&api)?,
    })
}

impl Source {
    pub fn driver(&self) -> Result<Arc<dyn db::DatabasePlugin>, String> {
        self.gateway.driver(&self.id).map_err(db_failure)
    }

    pub async fn ddl(self, opts: &Value) -> Result<Value, String> {
        let database = self
            .gateway
            .metadata_database(&self.id, self.database)
            .map_err(db_failure)?;
        self.gateway
            .table_ddl(db::DirectTableMetadataRequest {
                connection_id: self.id,
                database,
                schema: self.schema,
                table: required_str(opts, "table", "Db.getTableDdl")?,
                include_table_metadata: true,
            })
            .await
            .map(Value::String)
            .map_err(db_failure)
    }
}

pub(super) async fn query_table(opts: Value) -> Result<Value, String> {
    let api = current()?;
    let id = required_str(&opts, "sessionId", "Db.queryTable")?;
    let session = api
        .db_plane
        .get(&id)
        .ok_or("INVALID_HANDLE: 会话不存在或已关闭")?;
    let database = required_str(&opts, "database", "Db.queryTable")?;
    let table = required_str(&opts, "table", "Db.queryTable")?;
    let offset = bounded(&opts, "offset", 0, 0..=MAX_SAFE_INTEGER)?;
    let limit = bounded(&opts, "limit", 100, 1..=MAX_PAGE)?;
    let mut request = db::TableDataRequest::new(database, table)
        .with_page(1, limit as usize)
        .with_offset(usize::try_from(offset).map_err(|_| "INVALID_ARGUMENT: offset")?);
    request.schema = optional_str(&opts, "schema");
    let guard = ActiveQuery::start(&api, &id)?;
    let gateway = gateway(&api)?;
    let (batch, total) = guard
        .run(&opts, gateway.table_page(&session, request))
        .await?;
    let mut page = batch_json(batch);
    page["totalCount"] = json!(total);
    Ok(page)
}

pub(super) struct ActiveQuery {
    plane: std::sync::Weak<abi_db::DbPlane>,
    id: String,
    pub(super) token: CancellationToken,
    page: extension_host::CancellationToken,
}

impl ActiveQuery {
    pub(super) fn start(api: &SurfaceApi, id: &str) -> Result<Self, String> {
        let token = CancellationToken::new();
        let mut running = api
            .db_plane
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if api.db_plane.get(id).is_none() {
            return Err("INVALID_HANDLE: 数据库会话已关闭".into());
        }
        if running.contains_key(id) {
            return Err("DB_BUSY: 会话已有查询".into());
        }
        running.insert(id.to_owned(), token.clone());
        Ok(Self {
            plane: Arc::downgrade(&api.db_plane),
            id: id.to_owned(),
            token,
            page: api.session.call_token(),
        })
    }

    async fn run<T>(
        &self,
        opts: &Value,
        query: impl Future<Output = Result<T, extension_component::protocol::DbError>>,
    ) -> Result<T, String> {
        let timeout = bounded(opts, "timeoutMs", 0, 0..=86_400_000)?;
        let code = tokio::select! {
            biased;
            _ = self.page.cancelled() => "REQUEST_CANCELLED",
            _ = self.token.cancelled() => "REQUEST_CANCELLED",
            _ = tokio::time::sleep(Duration::from_millis(timeout)), if timeout > 0 => "REQUEST_TIMEOUT",
            result = query => return result.map_err(db_failure),
        };
        // The driver may still have a statement in flight. Never reuse this session.
        if let Some(plane) = self.plane.upgrade() {
            drop(plane.close(&self.id));
        }
        Err(format!("{code}: 已取消，数据库会话已失效"))
    }
}

impl Drop for ActiveQuery {
    fn drop(&mut self) {
        if let Some(plane) = self.plane.upgrade() {
            plane
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
        }
    }
}

pub(super) fn cancel(opts: Value) -> Result<Value, String> {
    let api = current()?;
    let id = required_str(&opts, "sessionId", "Db.cancelQuery")?;
    let token = api
        .db_plane
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned();
    let Some(token) = token else {
        return Ok(json!({"cancelled": false}));
    };
    token.cancel();
    drop(api.db_plane.close(&id));
    Ok(json!({"cancelled": true}))
}

pub(super) async fn execute(opts: Value, script: bool) -> Result<Value, String> {
    let api = current()?;
    let id = required_str(&opts, "sessionId", "Db.execute")?;
    let session = api
        .db_plane
        .get(&id)
        .ok_or("INVALID_HANDLE: 会话不存在或已关闭")?;
    let max = bounded(&opts, "maxRows", 1000, 1..=MAX_ROWS)?;
    let request = ExecuteSqlRequest {
        session_id: session.session_id().into(),
        connection_id: session.connection_id().into(),
        sql: required_str(&opts, "sql", "Db.execute")?,
        options: ExecOptions {
            max_rows: Some(max as u32),
            timeout_ms: None,
            stream: false,
        },
    };
    let transactional = match opts.get("transactional") {
        None => false,
        Some(Value::Bool(value)) if script => *value,
        _ => {
            return Err(
                "INVALID_ARGUMENT: transactional 仅用于 executeScript，且必须为布尔值".into(),
            );
        }
    };
    let gateway = gateway(&api)?;
    let access = gateway.validate_access(&request).map_err(db_failure)?;
    let guard = ActiveQuery::start(&api, &id)?;
    let response = if script {
        let batches = guard
            .run(&opts, gateway.execute_script(request, transactional))
            .await?;
        json!({"results": batches.into_iter().map(batch_json).collect::<Vec<_>>() })
    } else {
        batch_json(guard.run(&opts, gateway.execute(request)).await?)
    };
    if access != SqlAccess::Read {
        host_events::publish(
            "db.treeChanged",
            json!({"connectionId": session.connection_id(), "reason": "execute"}),
        );
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nsh_database_connection_ids_do_not_fall_back_to_global_refresh() {
        assert_eq!(connection_id(&json!({})).unwrap(), None);
        for id in [json!(42), json!("42")] {
            assert_eq!(
                connection_id(&json!({"connectionId": id}))
                    .unwrap()
                    .as_deref(),
                Some("42")
            );
        }
        for id in [
            json!(null),
            json!(" "),
            json!(-1),
            json!(1.5),
            json!(true),
            json!(MAX_SAFE_INTEGER + 1),
        ] {
            assert!(connection_id(&json!({"connectionId": id})).is_err());
        }
    }
}
