use crate::{app_init::resolve_navop_window, navop_app::GlobalHomePage};
use domain_api::TabOpenOptions;
use gpui::{App, AsyncApp};
use gpui_component::WindowExt;
use one_core::connection_notifier::{ConnectionDataEvent, get_notifier};
use one_core::storage::StoredConnection;
use one_core::tab_container::TabOpenMode;
use one_core::tab_source::TabSource;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use tool_runtime::{ToolCallContext, ToolCaller, ToolError, ToolFuture, ToolResult};

use navop_runtime::connections::{
    ConnectionSaveEvent, ConnectionSaveNotifier, ConnectionSaveNotifyFuture,
};

struct OpenConnectionRequest {
    connection: StoredConnection,
    source: TabSource,
    source_title: Option<String>,
    reply: oneshot::Sender<Result<Value, String>>,
}

struct SaveNotificationRequest {
    event: ConnectionSaveEvent,
}

#[derive(Clone)]
struct GpuiConnectionSessionOpener {
    requests: mpsc::UnboundedSender<OpenConnectionRequest>,
}

#[derive(Clone)]
struct GpuiConnectionSaveNotifier {
    requests: mpsc::UnboundedSender<SaveNotificationRequest>,
}

pub(super) fn connection_session_opener(
    cx: &mut App,
    open_mode: TabOpenMode,
) -> Arc<dyn navop_runtime::connections::ConnectionSessionOpener> {
    let (tx, mut rx) = mpsc::unbounded_channel::<OpenConnectionRequest>();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(request) = rx.recv().await {
            let result = cx
                .update(|cx| {
                    open_connection_on_navop_window(
                        request.connection,
                        open_mode,
                        request.source,
                        request.source_title,
                        cx,
                    )
                })
                .map_err(|error| error.to_string());
            let _ = request.reply.send(result);
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
    Arc::new(GpuiConnectionSessionOpener { requests: tx })
}

fn tab_source_from_call_context(call: &ToolCallContext) -> TabSource {
    match call.caller {
        Some(ToolCaller::Agent | ToolCaller::Acp) => TabSource::agent(
            call.session_id
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
        ),
        Some(ToolCaller::Mcp) => TabSource::public_mcp(
            call.client_name
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
        ),
        _ => TabSource::Manual,
    }
}

fn usable_source_title(title: Option<String>, source: &TabSource) -> Option<String> {
    let title = title?.trim().to_string();
    let identity = source.metadata_value();
    let is_identity = match source {
        TabSource::Agent { session_id } => {
            title == identity || title == *session_id || title == "unknown"
        }
        TabSource::PublicMcp { client } => {
            title == identity || title == *client || title == "unknown"
        }
        TabSource::Manual | TabSource::SftpOrphan => false,
    };
    (!title.is_empty() && !is_identity).then_some(title)
}

fn resolve_source_title(cx: &App, source: &TabSource, title: Option<String>) -> Option<String> {
    if let Some(title) = usable_source_title(title, source) {
        return Some(title);
    }
    match source {
        TabSource::Agent { session_id } => ai_chat_view::session_title(cx, session_id),
        TabSource::Manual | TabSource::PublicMcp { .. } | TabSource::SftpOrphan => None,
    }
}

pub(super) fn connection_save_notifier(cx: &mut App) -> Arc<dyn ConnectionSaveNotifier> {
    let (tx, mut rx) = mpsc::unbounded_channel::<SaveNotificationRequest>();
    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(request) = rx.recv().await {
            cx.update(|cx| emit_connection_save_event(request.event, cx));
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
    Arc::new(GpuiConnectionSaveNotifier { requests: tx })
}

impl navop_runtime::connections::ConnectionSessionOpener for GpuiConnectionSessionOpener {
    fn open_session(&self, connection: StoredConnection) -> ToolFuture {
        self.open_session_with_context(connection, ToolCallContext::default())
    }

    fn open_session_with_context(
        &self,
        connection: StoredConnection,
        call: ToolCallContext,
    ) -> ToolFuture {
        let source = tab_source_from_call_context(&call);
        let source_title = call.session_title.clone();
        let requests = self.requests.clone();
        Box::pin(async move {
            let (reply, response) = oneshot::channel();
            requests
                .send(OpenConnectionRequest {
                    connection,
                    source,
                    source_title,
                    reply,
                })
                .map_err(|_| ToolError::Failed {
                    message: "connection session opener is no longer available".to_string(),
                })?;
            let opened = response.await.map_err(|_| ToolError::Failed {
                message: "connection session opener dropped before replying".to_string(),
            })?;
            Ok(ToolResult::structured(
                opened.map_err(|message| ToolError::Failed { message })?,
            ))
        })
    }
}

impl ConnectionSaveNotifier for GpuiConnectionSaveNotifier {
    fn notify_save(&self, event: ConnectionSaveEvent) -> ConnectionSaveNotifyFuture {
        let requests = self.requests.clone();
        Box::pin(async move {
            requests
                .send(SaveNotificationRequest { event })
                .map_err(|_| ToolError::Failed {
                    message: "connection save notifier is no longer available".to_string(),
                })?;
            Ok(())
        })
    }
}

fn emit_connection_save_event(event: ConnectionSaveEvent, cx: &mut App) {
    let Some(notifier) = get_notifier(cx) else {
        tracing::warn!("connection save notification skipped because notifier is not initialized");
        return;
    };
    notifier.update(cx, |_, cx| {
        cx.emit(match event {
            ConnectionSaveEvent::Created(connection) => {
                ConnectionDataEvent::ConnectionCreated { connection }
            }
            ConnectionSaveEvent::Updated(connection) => {
                ConnectionDataEvent::ConnectionUpdated { connection }
            }
        });
    });
}

fn open_connection_on_navop_window(
    connection: StoredConnection,
    open_mode: TabOpenMode,
    source: TabSource,
    source_title: Option<String>,
    cx: &mut App,
) -> Result<Value, String> {
    let source_title = resolve_source_title(cx, &source, source_title);
    let target_window =
        resolve_navop_window(cx).ok_or_else(|| "no Navop window is available".to_string())?;
    let home_page = cx
        .try_global::<GlobalHomePage>()
        .ok_or_else(|| "home page is not initialized".to_string())?
        .home_page
        .clone();
    if home_page.read(cx).startup_master_key_lock_active(cx) {
        return Err("Navop is locked; enter the master key in the app first".to_string());
    }
    let connection_id = connection.id;
    let connection_name = connection.name.clone();
    let connection_type = connection.connection_type.label().to_string();

    target_window
        .update(cx, |_, window, cx| {
            if open_mode == TabOpenMode::Activate && window.has_active_dialog(cx) {
                window.close_all_dialogs(cx);
            }
            home_page.update(cx, |home, cx| {
                home.open_connection_from_quick_with_options(
                    &connection,
                    TabOpenOptions::new(open_mode, source).with_source_title(source_title),
                    window,
                    cx,
                );
            });
        })
        .map_err(|error| error.to_string())?;

    Ok(json!({
        "target": "navop_window",
        "connection_id": connection_id,
        "connection_name": connection_name,
        "connection_type": connection_type,
        "activated": open_mode == TabOpenMode::Activate
    }))
}

#[cfg(test)]
mod tests {
    use super::{tab_source_from_call_context, usable_source_title};
    use one_core::tab_source::TabSource;
    use tool_runtime::{ToolCallContext, ToolCaller};

    #[test]
    fn tool_call_context_maps_to_tab_source() {
        assert_eq!(
            TabSource::Manual,
            tab_source_from_call_context(&ToolCallContext::default())
        );
        assert_eq!(
            TabSource::agent("session-1"),
            tab_source_from_call_context(&ToolCallContext::agent("session-1"))
        );
        assert_eq!(
            TabSource::public_mcp("Visual Studio Code"),
            tab_source_from_call_context(&ToolCallContext::public_mcp("Visual Studio Code"))
        );
        assert_eq!(
            TabSource::agent("unknown"),
            tab_source_from_call_context(&ToolCallContext::for_caller(ToolCaller::Agent))
        );
        assert_eq!(
            TabSource::agent("acp-session"),
            tab_source_from_call_context(&ToolCallContext {
                caller: Some(ToolCaller::Acp),
                session_id: Some("acp-session".to_string()),
                client_name: None,
                session_title: None,
            })
        );
        assert_eq!(
            TabSource::public_mcp("unknown"),
            tab_source_from_call_context(&ToolCallContext::for_caller(ToolCaller::Mcp))
        );
    }

    #[test]
    fn source_title_rejects_identity_but_keeps_display_name() {
        let source = TabSource::agent("session-1");
        assert_eq!(
            usable_source_title(Some("agent:session-1".to_string()), &source),
            None
        );
        assert_eq!(
            usable_source_title(Some("session-1".to_string()), &source),
            None
        );
        assert_eq!(
            usable_source_title(Some("排查 Docker 镜像".to_string()), &source),
            Some("排查 Docker 镜像".to_string())
        );
    }

    #[test]
    fn public_session_open_cannot_replace_the_startup_lock_dialog() {
        let source = include_str!("connection_sessions.rs");
        let open = source
            .split("fn open_connection_on_navop_window(")
            .nth(1)
            .and_then(|source| source.split("\n#[cfg(test)]").next())
            .expect("open_connection_on_navop_window source");

        let guard = open
            .find("startup_master_key_lock_active")
            .expect("startup lock guard");
        let close_dialogs = open.find("close_all_dialogs").expect("dialog replacement");
        assert!(guard < close_dialogs);
    }
}
