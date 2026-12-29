//! `navop.connections`：通用连接打开与编辑器预填。
//!
//! handler 只做身份/权限与纯数据解析；所有 GPUI 工作经 `MainThread` 回到应用壳
//! 注册的 `app_kit::ConnectionHost`，不反向依赖 `navop_app`。

use app_kit::{
    ConnectionHostCaller, ConnectionHostEditorMode, ConnectionHostEditorRequest,
    ConnectionHostOpenMode, ConnectionHostOpenRequest,
};
use navop_runtime::connections::{
    ConnectionEditorMode, ConnectionOpenMode, ConnectionOpenSource, ConnectionTarget,
    parse_connection_editor_request, parse_connection_open_request,
};
use one_core::tab_source::TabSource;
use serde_json::Value;

use super::SurfaceApi;

#[nsh_core::element::module]
pub(crate) struct Connections;

#[nsh_core::element::module]
impl Connections {
    pub(crate) async fn open_connection(opts: Value) -> Result<Value, String> {
        let api = SurfaceApi::current()?;
        api.require("navop.connections")?;
        require_permission(&api.abi.permissions, "connections:open")?;
        let request = parse_connection_open_request(&opts)?;
        ensure_ephemeral_open_supported(&request.target)?;
        let caller = caller(&api);
        let source = open_tab_source(request.source, &caller);
        let (connection_id, connection) = split_target(request.target);
        let host_request = ConnectionHostOpenRequest {
            caller,
            connection_id,
            connection,
            source,
            mode: match request.mode {
                ConnectionOpenMode::Activate => ConnectionHostOpenMode::Activate,
                ConnectionOpenMode::Background => ConnectionHostOpenMode::Background,
            },
        };
        api.dispatcher
            .run(move |cx| {
                let host = app_kit::connection_host().ok_or_else(|| {
                    "HOST_UNAVAILABLE: ConnectionHost is not registered".to_string()
                })?;
                host.open_connection(host_request, cx)
                    .map(app_kit::ConnectionHostResult::into_json)
            })
            .await
    }

    pub(crate) async fn open_connection_editor(opts: Value) -> Result<Value, String> {
        let api = SurfaceApi::current()?;
        api.require("navop.connections")?;
        require_permission(&api.abi.permissions, "connections:editor")?;
        let request = parse_connection_editor_request(&opts)?;
        let caller = caller(&api);
        let (connection_id, connection) = split_target(request.target);
        let host_request = ConnectionHostEditorRequest {
            caller,
            connection_id,
            connection,
            mode: match request.mode {
                ConnectionEditorMode::New => ConnectionHostEditorMode::New,
                ConnectionEditorMode::Edit => ConnectionHostEditorMode::Edit,
                ConnectionEditorMode::Duplicate => ConnectionHostEditorMode::Duplicate,
            },
            workspace_id: request.workspace_id,
        };
        api.dispatcher
            .run(move |cx| {
                let host = app_kit::connection_host().ok_or_else(|| {
                    "HOST_UNAVAILABLE: ConnectionHost is not registered".to_string()
                })?;
                host.open_connection_editor(host_request, cx)
                    .map(app_kit::ConnectionHostResult::into_json)
            })
            .await
    }
}

fn caller(api: &SurfaceApi) -> ConnectionHostCaller {
    ConnectionHostCaller {
        extension_id: api.extension_id().to_string(),
        permissions: api.abi.permissions.clone(),
    }
}

fn open_tab_source(source: ConnectionOpenSource, caller: &ConnectionHostCaller) -> TabSource {
    match source {
        ConnectionOpenSource::Mcp => {
            TabSource::public_mcp(format!("extension:{}", caller.extension_id))
        }
        ConnectionOpenSource::Manual => TabSource::Manual,
    }
}

fn require_permission(permissions: &[String], permission: &str) -> Result<(), String> {
    if permissions.iter().any(|declared| declared == permission) {
        Ok(())
    } else {
        Err(format!(
            "PERMISSION_DENIED: manifest permission `{permission}` is required"
        ))
    }
}

fn split_target(target: ConnectionTarget) -> (Option<String>, Option<Value>) {
    match target {
        ConnectionTarget::Saved(id) => (Some(id), None),
        ConnectionTarget::Draft(draft) => (None, Some(draft)),
    }
}

fn ensure_ephemeral_open_supported(target: &ConnectionTarget) -> Result<(), String> {
    if matches!(target, ConnectionTarget::Draft(draft) if is_extension(draft)) {
        Err(
            "EPHEMERAL_UNSUPPORTED: save the extension connection in the editor before opening it"
                .into(),
        )
    } else {
        Ok(())
    }
}

fn is_extension(draft: &Value) -> bool {
    draft.get("kind").and_then(Value::as_str) == Some("extension")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_methods_require_their_own_permission() {
        assert!(require_permission(&["connections:open".into()], "connections:open").is_ok());
        let error =
            require_permission(&["connections:open".into()], "connections:editor").unwrap_err();
        assert!(error.starts_with("PERMISSION_DENIED"), "{error}");
    }

    #[test]
    fn open_source_selects_manual_or_host_owned_mcp() {
        let caller = ConnectionHostCaller {
            extension_id: "com.example.caller".into(),
            permissions: vec!["connections:open".into()],
        };

        assert_eq!(
            TabSource::Manual,
            open_tab_source(ConnectionOpenSource::Manual, &caller)
        );
        assert_eq!(
            TabSource::public_mcp("extension:com.example.caller"),
            open_tab_source(ConnectionOpenSource::Mcp, &caller)
        );
    }

    #[test]
    fn extension_drafts_cannot_bypass_persistence_requirements() {
        let extension = ConnectionTarget::Draft(serde_json::json!({"kind":"extension"}));
        let error = ensure_ephemeral_open_supported(&extension).unwrap_err();
        assert!(error.starts_with("EPHEMERAL_UNSUPPORTED"), "{error}");
        let ssh = ConnectionTarget::Draft(serde_json::json!({"kind":"ssh_sftp"}));
        assert!(ensure_ephemeral_open_supported(&ssh).is_ok());
        assert!(ensure_ephemeral_open_supported(&ConnectionTarget::Saved("42".into())).is_ok());
    }
}
