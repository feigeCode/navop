//! nsh `Connections` 能力面的应用壳实现。
//!
//! 所有写库仍由现有表单在用户确认后执行；本模块只解析内存草稿、解析受限
//! secretRef，并把动作投递到既有主页打开策略或 `ConnectionFormRequest`。

use std::sync::Arc;

use app_kit::{
    ConnectionHost, ConnectionHostCaller, ConnectionHostEditorMode, ConnectionHostEditorRequest,
    ConnectionHostOpenMode, ConnectionHostOpenRequest, ConnectionHostResult, ConnectionPublicInfo,
};
use domain_api::{ConnectionFormRequest, TabOpenOptions};
use gpui::{App, SharedString};
use gpui_component::WindowExt as _;
use navop_runtime::connections::public_connection_kind;
use one_core::storage::traits::Repository as _;
use one_core::storage::{ConnectionRepository, ConnectionType, StoredConnection};
use one_core::tab_container::TabOpenMode;
use one_core::tab_source::TabSource;
use serde_json::Value;

use crate::app_init::resolve_navop_window;
use crate::navop_app::GlobalHomePage;

mod secrets;

use secrets::build_draft;

pub(crate) struct NavopConnectionHost;

impl ConnectionHost for NavopConnectionHost {
    fn open_connection(
        &self,
        request: ConnectionHostOpenRequest,
        cx: &mut App,
    ) -> Result<ConnectionHostResult, String> {
        require_caller_permission(&request.caller, "connections:open")?;
        if request
            .connection
            .as_ref()
            .and_then(|draft| draft.get("kind"))
            .and_then(Value::as_str)
            == Some("extension")
        {
            return Err("EPHEMERAL_UNSUPPORTED: save the extension connection in the editor before opening it".into());
        }
        let connection = resolve_connection(
            request.connection_id,
            request.connection,
            None,
            &request.caller,
            cx,
        )?;
        require_terminal_process_permission(&connection, &request.caller, cx)?;
        ensure_open_supported(&connection, cx)?;
        let info = public_info(&connection);
        open_connection(&connection, request.mode, &request.caller, cx)?;
        Ok(ConnectionHostResult {
            accepted: true,
            connection: info,
            editor_mode: None,
        })
    }

    fn open_connection_editor(
        &self,
        request: ConnectionHostEditorRequest,
        cx: &mut App,
    ) -> Result<ConnectionHostResult, String> {
        require_caller_permission(&request.caller, "connections:editor")?;
        let mut connection = resolve_connection(
            request.connection_id,
            request.connection,
            request.workspace_id,
            &request.caller,
            cx,
        )?;
        // 编辑器复用历史 MQTT 的既有迁移；打开路径仍由原 MiddlewareExtensionOpenStrategy 处理。
        if connection.connection_type == ConnectionType::Mqtt
            && !connection.try_migrate_legacy_middleware_connection()
        {
            return Err("INVALID_CONNECTION: legacy MQTT parameters could not be migrated".into());
        }
        let info = public_info(&connection);
        open_editor(connection, request.mode, request.workspace_id, cx)?;
        Ok(ConnectionHostResult {
            accepted: true,
            connection: info,
            editor_mode: Some(request.mode),
        })
    }
}

fn resolve_connection(
    connection_id: Option<String>,
    draft: Option<Value>,
    workspace_id: Option<i64>,
    caller: &ConnectionHostCaller,
    cx: &mut App,
) -> Result<StoredConnection, String> {
    match (connection_id, draft) {
        (Some(id), None) => saved_connection(&id, cx),
        (None, Some(draft)) => build_draft(draft, workspace_id, caller, cx),
        _ => Err("INVALID_ARGUMENT: exactly one connection source is required".into()),
    }
}

fn saved_connection(id: &str, cx: &App) -> Result<StoredConnection, String> {
    let id = id
        .parse::<i64>()
        .map_err(|_| "INVALID_ARGUMENT: connectionId must be numeric".to_string())?;
    let repository = repository(cx)
        .ok_or_else(|| "HOST_UNAVAILABLE: connection repository is not initialized".to_string())?;
    let connection = repository
        .get(id)
        .map_err(|_| "NOT_FOUND: saved connection could not be read".to_string())?
        .ok_or_else(|| "NOT_FOUND: saved connection does not exist".to_string())?;
    Ok(connection)
}

fn require_caller_permission(
    caller: &ConnectionHostCaller,
    permission: &str,
) -> Result<(), String> {
    if caller.has_permission(permission) {
        Ok(())
    } else {
        Err(format!("PERMISSION_DENIED: {permission} is required"))
    }
}

fn require_terminal_process_permission(
    connection: &StoredConnection,
    caller: &ConnectionHostCaller,
    cx: &App,
) -> Result<(), String> {
    if connection.connection_type != ConnectionType::Extension {
        return Ok(());
    }
    let params = connection
        .to_extension_params()
        .map_err(|_| "INVALID_CONNECTION: extension parameters are invalid".to_string())?;
    let terminal = cx
        .try_global::<extension_runtime::GlobalExtensionRuntimeCatalog>()
        .and_then(|catalog| catalog.get())
        .and_then(|catalog| {
            catalog
                .resource_connection(&params.extension_id, &params.contribution_id)
                .cloned()
        })
        .is_some_and(|contribution| contribution.terminal.is_some());
    require_process_permission(terminal, caller)
}

fn require_process_permission(
    starts_local_process: bool,
    caller: &ConnectionHostCaller,
) -> Result<(), String> {
    if starts_local_process && !caller.has_permission("shell:exec") {
        return Err(
            "PERMISSION_DENIED: shell:exec is required to open a terminal extension connection"
                .into(),
        );
    }
    Ok(())
}

fn ensure_open_supported(connection: &StoredConnection, _cx: &App) -> Result<(), String> {
    if matches!(
        connection.connection_type,
        ConnectionType::Extension | ConnectionType::Mqtt
    ) || app_kit::registry().has_connection_opener(connection.connection_type)
        || app_kit::registry().has_connection_opener(ConnectionType::All)
    {
        Ok(())
    } else {
        Err(
            "KIND_UNAVAILABLE: the current product does not support opening this connection kind"
                .into(),
        )
    }
}

fn open_connection(
    connection: &StoredConnection,
    mode: ConnectionHostOpenMode,
    caller: &ConnectionHostCaller,
    cx: &mut App,
) -> Result<(), String> {
    let window = resolve_navop_window(cx)
        .ok_or_else(|| "HOST_UNAVAILABLE: no Navop window is available".to_string())?;
    let home = cx
        .try_global::<GlobalHomePage>()
        .ok_or_else(|| "HOST_UNAVAILABLE: home page is not initialized".to_string())?
        .home_page
        .clone();
    let connection = connection.clone();
    let open_mode = match mode {
        ConnectionHostOpenMode::Activate => TabOpenMode::Activate,
        ConnectionHostOpenMode::Background => TabOpenMode::Background,
    };
    let source = TabSource::public_mcp(format!("extension:{}", caller.extension_id));
    window
        .update(cx, |_, window, cx| {
            if open_mode == TabOpenMode::Activate && window.has_active_dialog(cx) {
                window.close_all_dialogs(cx);
            }
            home.update(cx, |home, cx| {
                home.open_connection_from_quick_with_options(
                    &connection,
                    TabOpenOptions::new(open_mode, source),
                    window,
                    cx,
                );
            });
        })
        .map_err(|error| format!("OPEN_REQUEST_FAILED: {error}"))?;
    Ok(())
}

fn open_editor(
    connection: StoredConnection,
    mode: ConnectionHostEditorMode,
    workspace_id: Option<i64>,
    cx: &mut App,
) -> Result<(), String> {
    let kind_id = connection_kind_id(&connection, cx).ok_or_else(|| {
        "KIND_UNAVAILABLE: the current product does not provide this connection form".to_string()
    })?;
    let workspace_id = workspace_id.or(connection.workspace_id);
    let request = match mode {
        ConnectionHostEditorMode::Edit => ConnectionFormRequest::editing(kind_id, connection),
        ConnectionHostEditorMode::Duplicate => {
            ConnectionFormRequest::duplicate(kind_id, connection)
        }
        ConnectionHostEditorMode::New => ConnectionFormRequest {
            initial_connection: Some(connection),
            ..ConnectionFormRequest::new(kind_id)
        },
    }
    .with_workspace(workspace_id);
    let window = resolve_navop_window(cx)
        .ok_or_else(|| "HOST_UNAVAILABLE: no Navop window is available".to_string())?;
    let opened = window
        .update(cx, |_, window, cx| {
            app_kit::connection_actions::open_form(request, window, cx)
        })
        .map_err(|error| format!("EDITOR_REQUEST_FAILED: {error}"))?;
    if opened {
        Ok(())
    } else {
        Err("EDITOR_UNAVAILABLE: the connection form could not be opened".into())
    }
}

fn connection_kind_id(connection: &StoredConnection, cx: &App) -> Option<SharedString> {
    app_kit::registry()
        .kind_for_connection(connection, cx)
        .or_else(|| app_kit::host::extensions_host()?.kind_for_connection(connection, cx))
}

fn public_info(connection: &StoredConnection) -> ConnectionPublicInfo {
    ConnectionPublicInfo {
        id: connection.id.map(|id| id.to_string()),
        name: connection.name.clone(),
        kind: public_connection_kind(connection).to_string(),
    }
}

fn repository(cx: &App) -> Option<Arc<ConnectionRepository>> {
    cx.try_global::<one_core::storage::GlobalStorageState>()
        .and_then(|state| state.storage.get::<ConnectionRepository>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(permissions: &[&str]) -> ConnectionHostCaller {
        ConnectionHostCaller {
            extension_id: "com.example.caller".into(),
            permissions: permissions.iter().map(|value| (*value).into()).collect(),
        }
    }

    #[test]
    fn terminal_extension_open_cannot_bypass_shell_exec() {
        let error = require_process_permission(true, &caller(&["connections:open"])).unwrap_err();
        assert!(error.starts_with("PERMISSION_DENIED"), "{error}");
        assert!(require_process_permission(true, &caller(&["shell:exec"])).is_ok());
        assert!(require_process_permission(false, &caller(&[])).is_ok());
    }
}
