use crate::approval::PublicMcpApprovalManager;
use crate::permissions::PermissionMode;
use crate::registry::PublicMcpRegistry;
use crate::tools::{
    PublicMcpToolContext, PublicMcpToolRegistry, PublicMcpToolRegistryError,
    public_mcp_call_context,
};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool,
    },
    service::{MaybeSendFuture, NotificationContext, RequestContext},
};
use std::{
    future,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};
use tokio::sync::watch;
use tokio::time::Duration;

const SERVER_NAME: &str = "navop-public-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
pub struct PublicMcpServer {
    tool_registry: PublicMcpToolRegistry,
    permission_mode: SharedPermissionMode,
    approval_manager: PublicMcpApprovalManager,
}

#[derive(Clone)]
pub struct SharedPermissionMode {
    mode: Arc<AtomicU8>,
}

impl SharedPermissionMode {
    pub fn new(mode: PermissionMode) -> Self {
        Self {
            mode: Arc::new(AtomicU8::new(permission_mode_to_u8(mode))),
        }
    }

    pub fn get(&self) -> PermissionMode {
        permission_mode_from_u8(self.mode.load(Ordering::SeqCst))
    }

    pub fn set(&self, mode: PermissionMode) {
        self.mode
            .store(permission_mode_to_u8(mode), Ordering::SeqCst);
    }
}

impl PublicMcpServer {
    pub fn new(
        registry: PublicMcpRegistry,
        permission_mode: PermissionMode,
    ) -> Result<Self, PublicMcpToolRegistryError> {
        Ok(Self::with_tool_registry(
            PublicMcpToolRegistry::terminal(registry)?,
            permission_mode,
        ))
    }

    pub fn with_tool_registry(
        tool_registry: PublicMcpToolRegistry,
        permission_mode: PermissionMode,
    ) -> Self {
        Self::with_tool_registry_and_approval(
            tool_registry,
            permission_mode,
            PublicMcpApprovalManager::default(),
        )
    }

    pub fn with_tool_registry_and_approval(
        tool_registry: PublicMcpToolRegistry,
        permission_mode: PermissionMode,
        approval_manager: PublicMcpApprovalManager,
    ) -> Self {
        Self::with_shared_permission_and_approval(
            tool_registry,
            SharedPermissionMode::new(permission_mode),
            approval_manager,
        )
    }

    pub fn with_shared_permission(
        tool_registry: PublicMcpToolRegistry,
        permission_mode: SharedPermissionMode,
    ) -> Self {
        Self::with_shared_permission_and_approval(
            tool_registry,
            permission_mode,
            PublicMcpApprovalManager::default(),
        )
    }

    pub fn with_shared_permission_and_approval(
        tool_registry: PublicMcpToolRegistry,
        permission_mode: SharedPermissionMode,
        approval_manager: PublicMcpApprovalManager,
    ) -> Self {
        Self {
            tool_registry,
            permission_mode,
            approval_manager,
        }
    }
}

impl ServerHandler for PublicMcpServer {
    fn get_info(&self) -> ServerInfo {
        let permission_mode = self.permission_mode.get();
        let capabilities = ServerCapabilities::builder().enable_tools();
        let capabilities = if self
            .tool_registry
            .tool_change_subscriptions()
            .next()
            .is_some()
        {
            capabilities.enable_tool_list_changed()
        } else {
            capabilities
        };
        ServerInfo::new(capabilities.build())
            .with_server_info(
                Implementation::new(SERVER_NAME, SERVER_VERSION).with_title("Navop Public MCP"),
            )
            .with_instructions(server_instructions(permission_mode))
    }

    fn on_initialized(
        &self,
        context: NotificationContext<RoleServer>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        for changes in self.tool_registry.tool_change_subscriptions() {
            spawn_tool_list_changed_forwarder(changes, context.peer.clone());
        }
        future::ready(())
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + MaybeSendFuture + '_ {
        // 只暴露函数调用安全的名字（`.` → `_`），否则 Grok 这类只接受
        // `[A-Za-z0-9_-]` 的客户端会把整批工具丢掉（issue #194）。
        let tools = self.tool_registry.client_tools();
        future::ready(Ok(ListToolsResult {
            tools,
            next_cursor: None,
            meta: None,
        }))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tool_registry.client_tool(name)
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        request_context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResult, McpError>> + MaybeSendFuture + '_ {
        let tool_registry = self.tool_registry.snapshot();
        let client_info = request_context.peer.peer_info();
        let context = PublicMcpToolContext {
            permission_mode: self.permission_mode.get(),
            approver: self.approval_manager.clone(),
            call: public_mcp_call_context(
                client_info
                    .as_deref()
                    .map(|info| info.client_info.name.as_str()),
            ),
        };
        // 客户端用的是净化后的名字，这里翻回内部 id 再分发；无法解析时保持原样，
        // 让注册表给出统一的 unknown tool 错误。
        let name = tool_registry
            .resolve_client_tool_name(request.name.as_ref())
            .unwrap_or_else(|| request.name.to_string());
        let arguments = request.arguments;
        async move {
            tool_registry
                .call_tool_with_cancellation(&name, arguments, context, request_context.ct)
                .await
        }
    }
}

fn spawn_tool_list_changed_forwarder(
    mut changes: watch::Receiver<()>,
    peer: rmcp::service::Peer<RoleServer>,
) {
    tokio::spawn(async move {
        // NotificationContext does not expose the connection cancellation token.
        // Poll the transport as a fallback so an idle closed HTTP/stdio session
        // does not leave its watcher alive for the lifetime of the catalog.
        let mut closed = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = closed.tick() => {
                    if peer.is_transport_closed() {
                        break;
                    }
                }
                changed = changes.changed() => {
                    if changed.is_err() || peer.is_transport_closed() {
                        break;
                    }
                    if peer.notify_tool_list_changed().await.is_err() {
                        break;
                    }
                }
            }
        }
    });
}

fn server_instructions(mode: PermissionMode) -> String {
    let (id, approval) = match mode {
        PermissionMode::Deny => (
            "deny",
            "mutating tools are denied; enable confirmation or automatic mode in Navop when the user wants writes",
        ),
        PermissionMode::Ask => (
            "ask",
            "mutating tools require approval in Navop; preserve rejections and never bypass them",
        ),
        PermissionMode::Allow => (
            "allow",
            "mutating tools run automatically; confirm user intent before destructive operations",
        ),
    };
    format!(
        "Navop Public MCP permission_mode={id}: {approval}. Available tools also depend on Navop Tool Exposure settings and active connection sessions. If a tool is missing, ask the user to enable its tool group and open the relevant connection/session."
    )
}

fn permission_mode_to_u8(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Deny => 0,
        PermissionMode::Ask => 1,
        PermissionMode::Allow => 2,
    }
}

fn permission_mode_from_u8(value: u8) -> PermissionMode {
    match value {
        1 => PermissionMode::Ask,
        2 => PermissionMode::Allow,
        _ => PermissionMode::Deny,
    }
}

#[cfg(test)]
mod tests {
    use super::public_mcp_call_context;
    use tool_runtime::{ToolCallContext, ToolCaller};

    #[test]
    fn client_info_name_is_injected_as_public_mcp_call_source() {
        let call = public_mcp_call_context(Some("Visual Studio Code"));

        assert_eq!(ToolCallContext::public_mcp("Visual Studio Code"), call);
        assert_eq!(Some(ToolCaller::Mcp), call.caller);
        assert_eq!(Some("Visual Studio Code"), call.client_name.as_deref());
    }

    #[test]
    fn missing_client_name_falls_back_to_unknown_mcp_client() {
        let call = public_mcp_call_context(None);

        assert_eq!(Some("unknown"), call.client_name.as_deref());
        assert_eq!(Some(ToolCaller::Mcp), call.caller);
    }
}
