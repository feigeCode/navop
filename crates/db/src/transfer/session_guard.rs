use one_core::gpui_tokio::Tokio;
use one_core::storage::DatabaseType;
use tokio_util::sync::CancellationToken;

use super::{
    TransferEndpoint, TransferError, TransferRequest, TransferStage, validate_transfer_configs,
};
use crate::GlobalDbState;

pub(super) struct TransferSession {
    state: GlobalDbState,
    pub session_id: String,
    cancel_watcher: Option<tokio::task::JoinHandle<()>>,
    live: bool,
}

impl TransferSession {
    pub async fn finish(mut self) -> Result<(), String> {
        if let Some(watcher) = self.cancel_watcher.take() {
            watcher.abort();
        }
        let result = self
            .state
            .close_session_direct(&self.session_id)
            .await
            .or_else(|error| {
                if error.to_string().contains("session not found") {
                    Ok(())
                } else {
                    Err(error)
                }
            });
        self.live = false;
        result.map_err(|error| error.to_string())
    }
}

impl Drop for TransferSession {
    fn drop(&mut self) {
        if !self.live {
            return;
        }
        if let Some(watcher) = self.cancel_watcher.take() {
            watcher.abort();
        }
        let Some(handle) =
            Tokio::try_handle().or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return;
        };
        let state = self.state.clone();
        let session_id = self.session_id.clone();
        handle.spawn(async move {
            let _ = state.close_session_direct(&session_id).await;
        });
    }
}

pub(super) struct SessionPair {
    pub source: TransferSession,
    pub target: TransferSession,
}

impl SessionPair {
    async fn close_source_only(source: TransferSession) -> Vec<String> {
        source
            .finish()
            .await
            .err()
            .map(|error| vec![format!("failed to close source session: {error}")])
            .unwrap_or_default()
    }

    pub async fn finish(self) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Err(error) = self.source.finish().await {
            warnings.push(format!("failed to close source session: {error}"));
        }
        if let Err(error) = self.target.finish().await {
            warnings.push(format!("failed to close target session: {error}"));
        }
        warnings
    }
}

struct SessionOptions<'a> {
    endpoint: &'a TransferEndpoint,
    cancellation: CancellationToken,
    watch_cancellation: bool,
}

pub(super) async fn open_sessions(
    state: &GlobalDbState,
    request: &TransferRequest,
    executing: bool,
) -> Result<SessionPair, TransferError> {
    validate_configs(state, request)?;
    let source = open_session(
        state,
        SessionOptions {
            endpoint: &request.source,
            cancellation: request.cancellation.clone(),
            watch_cancellation: true,
        },
    )
    .await?;
    let target = match open_session(
        state,
        SessionOptions {
            endpoint: &request.target,
            cancellation: request.cancellation.clone(),
            watch_cancellation: !executing,
        },
    )
    .await
    {
        Ok(target) => target,
        Err(error) => {
            let warnings = SessionPair::close_source_only(source).await;
            return Err(with_cleanup_warnings(error, &warnings));
        }
    };
    Ok(SessionPair { source, target })
}

fn with_cleanup_warnings(mut error: TransferError, warnings: &[String]) -> TransferError {
    if !warnings.is_empty() {
        error.message.push_str(&format!(
            "; session cleanup warnings: {}",
            warnings.join("; ")
        ));
    }
    error
}

async fn open_session(
    state: &GlobalDbState,
    options: SessionOptions<'_>,
) -> Result<TransferSession, TransferError> {
    let endpoint = options.endpoint;
    let config = state
        .get_config(&endpoint.connection_id)
        .ok_or_else(|| TransferError::new(TransferStage::Validation, "connection not found"))?;
    let database =
        (config.database_type != DatabaseType::SQLite).then(|| endpoint.database.clone());
    let session_id = state
        .create_leased_session(endpoint.connection_id.clone(), database)
        .await
        .map_err(|error| TransferError::new(TransferStage::Preflight, error.to_string()))?;
    if let Some(schema) = endpoint
        .schema
        .as_deref()
        .filter(|schema| !schema.is_empty())
    {
        if let Err(error) = state
            .switch_session_schema(session_id.clone(), schema.to_string())
            .await
        {
            let _ = state.close_session_direct(&session_id).await;
            return Err(TransferError::new(
                TransferStage::Preflight,
                error.to_string(),
            ));
        }
    }
    let cancel_watcher = options
        .watch_cancellation
        .then(|| spawn_cancel_watcher(state, &session_id, options.cancellation));
    Ok(TransferSession {
        state: state.clone(),
        session_id,
        cancel_watcher,
        live: true,
    })
}

fn spawn_cancel_watcher(
    state: &GlobalDbState,
    session_id: &str,
    cancellation: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let state = state.clone();
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        cancellation.cancelled().await;
        let _ = state.close_session_direct(&session_id).await;
    })
}

fn validate_configs(state: &GlobalDbState, request: &TransferRequest) -> Result<(), TransferError> {
    let source = state
        .get_config(&request.source.connection_id)
        .ok_or_else(|| {
            TransferError::new(TransferStage::Validation, "source connection not found")
        })?;
    let target = state
        .get_config(&request.target.connection_id)
        .ok_or_else(|| {
            TransferError::new(TransferStage::Validation, "target connection not found")
        })?;
    validate_transfer_configs(request, &source, &target)
}
