use std::sync::Arc;

use gpui::{AppContext, Task};
use one_core::gpui_tokio::Tokio;

use super::session_guard::{SessionPair, open_sessions};
use super::{
    TransferConnection, TransferError, TransferPlan, TransferRequest, TransferResult,
    TransferStage, preview_transfer,
};
use crate::{DatabasePlugin, GlobalDbState, SessionConnectionGuard};

impl GlobalDbState {
    pub fn preview_table_transfer<C: AppContext>(
        &self,
        cx: &C,
        request: TransferRequest,
    ) -> Task<anyhow::Result<TransferPlan>> {
        let state = self.clone();
        Tokio::spawn_result(cx, async move {
            let sessions = open_sessions(&state, &request, false).await?;
            let operation = async {
                let mut connections = bind_sessions(&state, &sessions, &request).await?;
                let (source, target) = connections.endpoints(&request)?;
                preview_transfer(source, target, &request).await
            }
            .await;
            let warnings = sessions.finish().await;
            match operation {
                Ok(mut plan) => {
                    plan.warnings.extend(warnings);
                    Ok(plan)
                }
                Err(error) => {
                    if warnings.is_empty() {
                        Err(error.into())
                    } else {
                        Err(anyhow::anyhow!(
                            "{error}; session cleanup warnings: {}",
                            warnings.join("; ")
                        ))
                    }
                }
            }
        })
    }

    pub fn execute_table_transfer<C: AppContext>(
        &self,
        cx: &C,
        request: TransferRequest,
    ) -> Task<anyhow::Result<TransferResult>> {
        let state = self.clone();
        Tokio::spawn_result(cx, async move {
            if request.cancellation.is_cancelled() {
                return Ok(cancelled_execution());
            }
            let sessions = open_sessions(&state, &request, true).await?;
            let operation = async {
                let mut connections = bind_sessions(&state, &sessions, &request).await?;
                let (source, target) = connections.endpoints(&request)?;
                Ok::<TransferResult, anyhow::Error>(
                    super::execute_transfer(source, target, &request).await,
                )
            }
            .await;
            let mut result = match operation {
                Ok(result) => result,
                Err(_) if request.cancellation.is_cancelled() => cancelled_execution(),
                Err(error) => {
                    let warnings = sessions.finish().await;
                    return Err(with_cleanup_warnings(error, &warnings));
                }
            };
            result.warnings.extend(sessions.finish().await);
            Ok(result)
        })
    }
}

struct BoundSessions {
    source_guard: SessionConnectionGuard,
    target_guard: SessionConnectionGuard,
    source_plugin: Arc<dyn DatabasePlugin>,
    target_plugin: Arc<dyn DatabasePlugin>,
}

impl BoundSessions {
    fn endpoints<'a>(
        &'a mut self,
        request: &'a TransferRequest,
    ) -> Result<(TransferConnection<'a>, TransferConnection<'a>), TransferError> {
        let source_connection = self.source_guard.connection().ok_or_else(|| {
            TransferError::new(
                TransferStage::Preflight,
                "source session connection not found",
            )
        })?;
        let target_connection = self.target_guard.connection().ok_or_else(|| {
            TransferError::new(
                TransferStage::Preflight,
                "target session connection not found",
            )
        })?;
        Ok((
            TransferConnection::new(
                self.source_plugin.as_ref(),
                source_connection,
                &request.source,
            ),
            TransferConnection::new(
                self.target_plugin.as_ref(),
                target_connection,
                &request.target,
            ),
        ))
    }
}

async fn bind_sessions(
    state: &GlobalDbState,
    sessions: &SessionPair,
    request: &TransferRequest,
) -> Result<BoundSessions, TransferError> {
    let source_plugin = plugin_for(state, &request.source.connection_id)?;
    let target_plugin = plugin_for(state, &request.target.connection_id)?;
    let source_guard = state
        .connection_manager
        .get_session_connection(&sessions.source.session_id)
        .await
        .map_err(|error| TransferError::new(TransferStage::Preflight, error.to_string()))?;
    let target_guard = state
        .connection_manager
        .get_session_connection(&sessions.target.session_id)
        .await
        .map_err(|error| TransferError::new(TransferStage::Preflight, error.to_string()))?;
    Ok(BoundSessions {
        source_guard,
        target_guard,
        source_plugin,
        target_plugin,
    })
}

fn plugin_for(
    state: &GlobalDbState,
    connection_id: &str,
) -> Result<Arc<dyn DatabasePlugin>, TransferError> {
    let config = state
        .get_config(connection_id)
        .ok_or_else(|| TransferError::new(TransferStage::Validation, "connection not found"))?;
    state
        .get_plugin(&config.database_type)
        .map_err(|error| TransferError::new(TransferStage::Validation, error.to_string()))
}

fn with_cleanup_warnings(error: anyhow::Error, warnings: &[String]) -> anyhow::Error {
    if warnings.is_empty() {
        error
    } else {
        anyhow::anyhow!("{error}; session cleanup warnings: {}", warnings.join("; "))
    }
}

fn cancelled_execution() -> TransferResult {
    TransferResult {
        status: super::TransferRunStatus::Cancelled,
        tables: Vec::new(),
        error: None,
        warnings: Vec::new(),
        elapsed_ms: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::connection::DbConnection;
    use crate::executor::ExecOptions;
    use crate::sqlite::{SqliteDbConnection, SqlitePlugin};
    use one_core::storage::{DatabaseType, DbConnectionConfig};

    fn config(id: &str, path: &std::path::Path) -> DbConnectionConfig {
        DbConnectionConfig {
            id: id.into(),
            database_type: DatabaseType::SQLite,
            name: id.into(),
            host: path.to_string_lossy().to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            credential_reference: None,
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: HashMap::new(),
        }
    }

    #[tokio::test]
    async fn leased_session_adapter_executes_real_transfer() {
        let source_dir = tempfile::tempdir().expect("source dir");
        let target_dir = tempfile::tempdir().expect("target dir");
        let source_path = source_dir.path().join("source.db");
        let target_path = target_dir.path().join("target.db");
        let mut source = SqliteDbConnection::new(config("source", &source_path));
        source.connect().await.expect("source connect");
        source
            .execute(
                &SqlitePlugin::new(),
                "CREATE TABLE items (id INTEGER PRIMARY KEY); INSERT INTO items VALUES (1), (2);",
                ExecOptions::default(),
            )
            .await
            .expect("source setup");
        drop(source);
        let mut state = GlobalDbState::new();
        state.register_connection(config("source", &source_path));
        state.register_connection(config("target", &target_path));
        let request = TransferRequest::new(
            super::super::TransferEndpoint::new("source", "main", None),
            super::super::TransferEndpoint::new("target", "main", None),
            vec![super::super::TableTransferSpec::same("items")],
        )
        .page_sizes(1, 1);
        let sessions = open_sessions(&state, &request, true)
            .await
            .expect("sessions");
        let result = {
            let mut connections = bind_sessions(&state, &sessions, &request)
                .await
                .expect("bound connections");
            let (source, target) = connections.endpoints(&request).expect("endpoints");
            super::super::execute_transfer(source, target, &request).await
        };
        let warnings = sessions.finish().await;

        assert_eq!(result.status, super::super::TransferRunStatus::Succeeded);
        assert_eq!(result.tables[0].rows_transferred, 2);
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}
