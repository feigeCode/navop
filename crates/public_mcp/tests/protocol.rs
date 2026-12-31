use public_mcp::approval::{
    PublicMcpApprovalFuture, PublicMcpApprovalManager, PublicMcpApprovalOutcome,
    PublicMcpApprovalRequest, PublicMcpApprover,
};
use public_mcp::permissions::PermissionMode;
use public_mcp::protocol::PublicMcpServer;
use public_mcp::registry::{
    ConnectionState, PublicMcpRegistry, RemoteOpsSessionHandle, TerminalConnectionKind,
    TerminalSessionHandle, TerminalSessionSnapshot,
};
use public_mcp::remote_ops::{
    RemoteCommandStatus, RemoteExecRequest, RemoteExecResult, RemoteFileWriteRequest,
    RemoteFileWriteResult, SessionDiagnosticsRequest, SessionDiagnosticsResult,
};
use public_mcp::server::serve_on_stream;
use public_mcp::tools::{DynamicToolRuntimeMcpProvider, PublicMcpToolRegistry};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tool_runtime::{
    ToolAdapter, ToolAnnotations, ToolContext, ToolDescriptor, ToolHandler, ToolMode, ToolRegistry,
    ToolResult,
};

#[derive(Clone)]
struct FakeRemoteSession {
    executed_commands: Arc<Mutex<Vec<String>>>,
}

fn fake_snapshot() -> TerminalSessionSnapshot {
    TerminalSessionSnapshot {
        session_id: "ssh-1".to_string(),
        connection_id: Some(42),
        title: "prod shell".to_string(),
        host_label: "prod.example".to_string(),
        cwd: Some("/srv/app".to_string()),
        rows: 30,
        cols: 120,
        connection_kind: TerminalConnectionKind::Ssh,
        connection_state: ConnectionState::Connected,
    }
}

impl TerminalSessionHandle for FakeRemoteSession {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        fake_snapshot()
    }
}

impl RemoteOpsSessionHandle for FakeRemoteSession {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        fake_snapshot()
    }

    fn exec(&self, request: RemoteExecRequest) -> anyhow::Result<RemoteExecResult> {
        self.executed_commands
            .lock()
            .unwrap()
            .push(request.command.clone());
        Ok(RemoteExecResult::foreground(
            RemoteCommandStatus::Exited,
            "/srv/app\n".to_string(),
            String::new(),
            Some(0),
            5,
            false,
        ))
    }

    fn write_file(&self, request: RemoteFileWriteRequest) -> anyhow::Result<RemoteFileWriteResult> {
        Ok(RemoteFileWriteResult {
            path: request.path,
            bytes_written: request.content.len(),
            sha256: "abc".to_string(),
        })
    }

    fn diagnostics(
        &self,
        request: SessionDiagnosticsRequest,
    ) -> anyhow::Result<SessionDiagnosticsResult> {
        Ok(SessionDiagnosticsResult {
            session_id: request.session_id,
            connection_id: Some(42),
            host_label: "prod.example".to_string(),
            cwd: Some("/srv/app".to_string()),
            rows: 30,
            cols: 120,
            connection_kind: TerminalConnectionKind::Ssh,
            state: ConnectionState::Connected,
            last_error: None,
            recoverable: true,
            suggested_action: None,
        })
    }
}

#[derive(Clone)]
struct FixedApprover {
    outcome: PublicMcpApprovalOutcome,
    requests: Arc<Mutex<Vec<PublicMcpApprovalRequest>>>,
}

impl FixedApprover {
    fn new(outcome: PublicMcpApprovalOutcome) -> Self {
        Self {
            outcome,
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<PublicMcpApprovalRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl PublicMcpApprover for FixedApprover {
    fn request_approval(&self, request: PublicMcpApprovalRequest) -> PublicMcpApprovalFuture {
        self.requests.lock().unwrap().push(request);
        let outcome = self.outcome.clone();
        Box::pin(async move { outcome })
    }
}

/// 注册一个 SSH 会话，同时挂上 remote ops，供工具清单/调用用例复用。
fn registry_with_remote_ops(executed_commands: Arc<Mutex<Vec<String>>>) -> PublicMcpRegistry {
    let registry = PublicMcpRegistry::default();
    let session = FakeRemoteSession { executed_commands };
    registry.register(session.clone());
    registry.register_remote_ops(session);
    registry
}

fn tool_names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn tools_call_rejects_ssh_list_sessions() {
    let registry = PublicMcpRegistry::default();
    registry.register(FakeRemoteSession {
        executed_commands: Arc::new(Mutex::new(Vec::new())),
    });
    let mut client = TestClient::connect(registry, PermissionMode::Allow).await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "ssh.list_sessions",
                "arguments": {}
            }
        }))
        .await;

    assert_eq!(json!(2), response["id"]);
    assert_eq!(-32602, response["error"]["code"]);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown public MCP tool")
    );
}

#[tokio::test]
async fn tools_call_rejects_legacy_public_mcp_tool_names() {
    let registry = PublicMcpRegistry::default();
    let mut client = TestClient::connect(registry, PermissionMode::Allow).await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "public_mcp.list_sessions",
                "arguments": {}
            }
        }))
        .await;

    assert_eq!(json!(20), response["id"]);
    assert_eq!(-32602, response["error"]["code"]);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown public MCP tool")
    );
}

#[tokio::test]
async fn tools_call_rejects_untyped_remote_tool_names() {
    let registry = PublicMcpRegistry::default();
    let mut client = TestClient::connect(registry, PermissionMode::Allow).await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "remote_exec",
                "arguments": {
                    "session_id": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(json!(21), response["id"]);
    assert_eq!(-32602, response["error"]["code"]);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown public MCP tool")
    );
}

#[tokio::test]
async fn tools_list_only_advertises_function_calling_safe_names() {
    let registry = registry_with_remote_ops(Arc::new(Mutex::new(Vec::new())));
    let mut client = TestClient::connect(registry, PermissionMode::Allow).await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/list",
            "params": {}
        }))
        .await;

    let tools = response["result"]["tools"]
        .as_array()
        .expect("tools/list should return a tool array");
    let names = tool_names(tools);

    // 内部 id 是 `ssh.command.poll` 这样的分层名字，线上必须已经净化。
    assert!(
        names.contains(&"ssh_exec".to_string()),
        "dotted tool ids must be sanitized on the wire, got {names:?}"
    );
    assert!(
        names.contains(&"ssh_command_poll".to_string()),
        "dotted tool ids must be sanitized on the wire, got {names:?}"
    );

    // Grok 在注册函数时只接受字母/数字/`_`/`-`，其余名字会被整批丢弃（issue #194）。
    let unfriendly: Vec<&String> = names
        .iter()
        .filter(|name| {
            !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        })
        .collect();
    assert!(
        unfriendly.is_empty(),
        "these names would be dropped by Grok: {unfriendly:?}"
    );
}

#[tokio::test]
async fn tools_call_accepts_the_sanitized_tool_name() {
    let executed_commands = Arc::new(Mutex::new(Vec::new()));
    let registry = registry_with_remote_ops(executed_commands.clone());
    let mut client = TestClient::connect(registry, PermissionMode::Allow).await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "tools/call",
            "params": {
                "name": "ssh_exec",
                "arguments": {
                    "target": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(0, response["result"]["structuredContent"]["exit_code"]);
    assert_eq!(
        vec!["pwd".to_string()],
        *executed_commands.lock().unwrap(),
        "the sanitized name must resolve back to ssh.exec"
    );
}

#[tokio::test]
async fn remote_exec_rejects_when_permission_mode_denies() {
    let executed_commands = Arc::new(Mutex::new(Vec::new()));
    let registry = PublicMcpRegistry::default();
    let session = FakeRemoteSession {
        executed_commands: executed_commands.clone(),
    };
    registry.register(session.clone());
    registry.register_remote_ops(session);
    let mut client = TestClient::connect(registry, PermissionMode::Deny).await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "ssh.exec",
                "arguments": {
                    "target": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(
        "permission_denied",
        response["result"]["structuredContent"]["code"]
    );
    assert_eq!(json!(true), response["result"]["isError"]);
    assert!(executed_commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn remote_exec_uses_updated_permission_mode() {
    let executed_commands = Arc::new(Mutex::new(Vec::new()));
    let registry = PublicMcpRegistry::default();
    let session = FakeRemoteSession {
        executed_commands: executed_commands.clone(),
    };
    registry.register(session.clone());
    registry.register_remote_ops(session);
    let permission = public_mcp::protocol::SharedPermissionMode::new(PermissionMode::Deny);
    let protocol = PublicMcpServer::with_shared_permission(
        PublicMcpToolRegistry::terminal(registry).expect("terminal registry should be valid"),
        permission.clone(),
    );
    let mut client = TestClient::connect_protocol(protocol).await;

    let denied = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "ssh.exec",
                "arguments": {
                    "target": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(
        "permission_denied",
        denied["result"]["structuredContent"]["code"]
    );
    permission.set(PermissionMode::Allow);

    let allowed = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": {
                "name": "ssh.exec",
                "arguments": {
                    "target": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(Value::Null, allowed["result"]["structuredContent"]["code"]);
    assert_eq!(
        &["pwd".to_string()],
        executed_commands.lock().unwrap().as_slice()
    );
}

#[tokio::test]
async fn remote_exec_asks_and_runs_when_approved() {
    let executed_commands = Arc::new(Mutex::new(Vec::new()));
    let registry = PublicMcpRegistry::default();
    let session = FakeRemoteSession {
        executed_commands: executed_commands.clone(),
    };
    registry.register(session.clone());
    registry.register_remote_ops(session);
    let approver = Arc::new(FixedApprover::new(PublicMcpApprovalOutcome::Approved));
    let mut client = TestClient::connect_with_approval(
        registry,
        PermissionMode::Ask,
        PublicMcpApprovalManager::new(approver.clone()),
    )
    .await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "ssh.exec",
                "arguments": {
                    "target": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(0, response["result"]["structuredContent"]["exit_code"]);
    assert_eq!(vec!["pwd".to_string()], *executed_commands.lock().unwrap());
    let requests = approver.requests();
    assert_eq!(1, requests.len());
    assert_eq!("ssh.exec", requests[0].tool_name);
}

#[tokio::test]
async fn remote_exec_asks_and_does_not_run_when_denied() {
    let executed_commands = Arc::new(Mutex::new(Vec::new()));
    let registry = PublicMcpRegistry::default();
    let session = FakeRemoteSession {
        executed_commands: executed_commands.clone(),
    };
    registry.register(session.clone());
    registry.register_remote_ops(session);
    let approver = Arc::new(FixedApprover::new(PublicMcpApprovalOutcome::Denied {
        reason: Some("operator denied".to_string()),
    }));
    let mut client = TestClient::connect_with_approval(
        registry,
        PermissionMode::Ask,
        PublicMcpApprovalManager::new(approver.clone()),
    )
    .await;

    let response = client
        .request(json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "ssh.exec",
                "arguments": {
                    "target": "ssh-1",
                    "command": "pwd"
                }
            }
        }))
        .await;

    assert_eq!(
        "permission_denied",
        response["result"]["structuredContent"]["code"]
    );
    assert_eq!(
        "operator denied",
        response["result"]["structuredContent"]["message"]
    );
    assert_eq!(json!(true), response["result"]["isError"]);
    assert!(executed_commands.lock().unwrap().is_empty());
    assert_eq!(1, approver.requests().len());
}

#[tokio::test]
async fn initialized_notification_does_not_produce_response() {
    let mut client = TestClient::connect(PublicMcpRegistry::default(), PermissionMode::Allow).await;

    client
        .notify(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await;

    assert!(client.next_response_timeout().await.is_none());
}

struct ReloadableTool(&'static str);

impl ToolHandler for ReloadableTool {
    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor {
            id: "extension.echo".into(),
            title: "Echo".into(),
            description: self.0.into(),
            input_schema: json!({"type": "object"}),
            output_schema: json!({"type": "object"}),
            permissions: Vec::new(),
            mode: ToolMode::Deterministic,
            adapters: vec![ToolAdapter::Mcp],
            annotations: ToolAnnotations::read_only("Echo"),
        }
    }

    fn call(&self, _input: Value, _context: ToolContext) -> tool_runtime::ToolFuture {
        let version = self.0;
        Box::pin(async move { Ok(ToolResult::structured(json!({"version": version}))) })
    }
}

#[tokio::test]
async fn connected_client_sees_installed_reloaded_and_removed_tools() {
    let (source, catalog) = tokio::sync::watch::channel(ToolRegistry::default());
    let (changes, subscription) = tokio::sync::watch::channel(());
    let provider =
        DynamicToolRuntimeMcpProvider::new(move || catalog.borrow().clone(), subscription);
    let protocol = PublicMcpServer::with_tool_registry(
        PublicMcpToolRegistry::new(vec![Arc::new(provider)]),
        PermissionMode::Allow,
    );
    let mut client = TestClient::connect_protocol(protocol).await;
    assert_eq!(
        client.initialize_response["result"]["capabilities"]["tools"]["listChanged"],
        true
    );
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let call = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "extension_echo"}});
    assert_eq!(
        client.request(list.clone()).await["result"]["tools"],
        json!([])
    );

    for version in ["installed", "reloaded"] {
        source.send_replace(ToolRegistry::new(vec![Arc::new(ReloadableTool(version))]));
        changes.send_replace(());
        client.expect_tool_list_changed().await;
        let tools = client.request(list.clone()).await;
        assert_eq!(tools["result"]["tools"][0]["description"], version);
        let result = client.request(call.clone()).await;
        assert_eq!(result["result"]["structuredContent"]["version"], version);
    }

    source.send_replace(ToolRegistry::default());
    changes.send_replace(());
    client.expect_tool_list_changed().await;
    assert_eq!(client.request(list).await["result"]["tools"], json!([]));
    assert_eq!(client.request(call).await["error"]["code"], -32602);
}

struct TestClient {
    reader: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    initialize_response: Value,
}

impl TestClient {
    async fn connect(registry: PublicMcpRegistry, mode: PermissionMode) -> Self {
        let protocol =
            PublicMcpServer::new(registry, mode).expect("terminal registry should be valid");
        Self::connect_protocol(protocol).await
    }

    async fn connect_with_approval(
        registry: PublicMcpRegistry,
        mode: PermissionMode,
        approval_manager: PublicMcpApprovalManager,
    ) -> Self {
        let protocol = PublicMcpServer::with_tool_registry_and_approval(
            PublicMcpToolRegistry::terminal(registry).expect("terminal registry should be valid"),
            mode,
            approval_manager,
        );
        Self::connect_protocol(protocol).await
    }

    async fn connect_protocol(protocol: PublicMcpServer) -> Self {
        // 用 in-memory duplex 驱动 token 校验 + rmcp 服务,避免依赖真实 TCP 绑定。
        let (client_stream, server_stream) = tokio::io::duplex(8 * 1024);
        tokio::spawn(async move {
            if let Err(error) = serve_on_stream(server_stream, protocol, "correct-token").await {
                tracing::debug!(?error, "test public MCP stream closed");
            }
        });

        let (read_half, mut writer) = tokio::io::split(client_stream);
        writer.write_all(b"correct-token\n").await.unwrap();
        let mut client = Self {
            reader: BufReader::new(read_half),
            writer,
            initialize_response: Value::Null,
        };
        client.initialize().await;
        client
    }

    async fn initialize(&mut self) {
        self.initialize_response = self
            .request(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "test-client", "version": "0.0.1" }
                }
            }))
            .await;
        self.notify(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await;
    }

    async fn request(&mut self, message: Value) -> Value {
        self.write_json(message).await;
        self.next_response().await
    }

    async fn notify(&mut self, message: Value) {
        self.write_json(message).await;
    }

    async fn write_json(&mut self, message: Value) {
        self.writer
            .write_all(serde_json::to_string(&message).unwrap().as_bytes())
            .await
            .unwrap();
        self.writer.write_all(b"\n").await.unwrap();
    }

    async fn next_response(&mut self) -> Value {
        let mut line = String::new();
        self.reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn next_response_timeout(&mut self) -> Option<Value> {
        match tokio::time::timeout(std::time::Duration::from_millis(300), self.next_response())
            .await
        {
            Ok(value) => Some(value),
            Err(_) => None,
        }
    }

    async fn expect_tool_list_changed(&mut self) {
        let notification =
            tokio::time::timeout(std::time::Duration::from_secs(2), self.next_response())
                .await
                .expect("tool change notification should arrive on the existing connection");
        assert_eq!(notification["method"], "notifications/tools/list_changed");
        assert!(notification.get("id").is_none());
    }
}
