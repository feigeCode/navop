#[cfg(test)]
mod tests;

mod build;
mod draft;
mod extended_build;
mod input;
mod management;
#[cfg(feature = "database")]
mod schema;
mod validation;

use one_core::storage::traits::Repository;
use one_core::storage::{ConnectionRepository, StoredConnection, WorkspaceRepository};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tool_runtime::{
    ResourceCapability, RiskLevel, ToolAdapter, ToolAnnotations, ToolCallContext, ToolContext,
    ToolDescriptor, ToolError, ToolFuture, ToolHandler, ToolMode, ToolRegistry, ToolResult,
    ToolTargetSpec,
};

pub use draft::{
    CONNECTION_KINDS, ConnectionEditorMode, ConnectionOpenMode, ConnectionOpenSource,
    ConnectionTarget, OpenConnectionEditorRequest, OpenConnectionRequest, build_connection_draft,
    parse_connection_editor_request, parse_connection_open_request, public_connection_json,
    public_connection_kind, resolve_draft_secret_refs,
};

#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "database"), allow(dead_code))]
enum ConnectionTool {
    List,
    Show,
    ListKinds,
    GetSchema,
    Validate,
    Save,
    Find,
    Delete,
    Test,
    TestSaved,
    OpenSession,
}

pub trait ConnectionSessionOpener: Send + Sync + 'static {
    fn open_session(&self, connection: StoredConnection) -> ToolFuture;

    /// 打开会话并传递调用元数据；旧实现可继续只覆盖 `open_session`。
    fn open_session_with_context(
        &self,
        connection: StoredConnection,
        call: ToolCallContext,
    ) -> ToolFuture {
        let _ = call;
        self.open_session(connection)
    }
}

#[derive(Debug, Clone)]
pub enum ConnectionSaveEvent {
    Created(StoredConnection),
    Updated(StoredConnection),
}

pub type ConnectionSaveNotifyFuture = Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send>>;

pub trait ConnectionSaveNotifier: Send + Sync + 'static {
    fn notify_save(&self, event: ConnectionSaveEvent) -> ConnectionSaveNotifyFuture;
}

#[derive(Clone, Default)]
pub struct ConnectionToolHooks {
    session_opener: Option<Arc<dyn ConnectionSessionOpener>>,
    save_notifier: Option<Arc<dyn ConnectionSaveNotifier>>,
}

impl ConnectionToolHooks {
    pub fn with_session_opener(
        mut self,
        session_opener: Option<Arc<dyn ConnectionSessionOpener>>,
    ) -> Self {
        self.session_opener = session_opener;
        self
    }

    pub fn with_save_notifier(
        mut self,
        save_notifier: Option<Arc<dyn ConnectionSaveNotifier>>,
    ) -> Self {
        self.save_notifier = save_notifier;
        self
    }
}

#[derive(Clone)]
struct ConnectionToolHandler {
    repo: Arc<ConnectionRepository>,
    workspaces: Option<Arc<WorkspaceRepository>>,
    session_opener: Option<Arc<dyn ConnectionSessionOpener>>,
    save_notifier: Option<Arc<dyn ConnectionSaveNotifier>>,
    tool: ConnectionTool,
}

/// Saved connections only: no desktop hooks, editing or session creation.
#[cfg(feature = "database")]
pub fn saved_connection_registry(repo: Arc<ConnectionRepository>) -> ToolRegistry {
    let tools = [
        ConnectionTool::List,
        ConnectionTool::Show,
        ConnectionTool::TestSaved,
    ];
    ToolRegistry::new(
        tools
            .into_iter()
            .map(|tool| {
                Arc::new(ConnectionToolHandler::new(repo.clone(), None, tool))
                    as Arc<dyn ToolHandler>
            })
            .collect(),
    )
}

pub fn connection_tool_registry(repo: Arc<ConnectionRepository>) -> ToolRegistry {
    connection_tool_registry_with_workspaces(repo, None)
}

pub fn connection_tool_registry_with_workspaces(
    repo: Arc<ConnectionRepository>,
    workspaces: Option<Arc<WorkspaceRepository>>,
) -> ToolRegistry {
    connection_tool_registry_with_workspaces_and_hooks(
        repo,
        workspaces,
        ConnectionToolHooks::default(),
    )
}

pub fn connection_tool_registry_with_workspaces_and_session_opener(
    repo: Arc<ConnectionRepository>,
    workspaces: Option<Arc<WorkspaceRepository>>,
    session_opener: Option<Arc<dyn ConnectionSessionOpener>>,
) -> ToolRegistry {
    connection_tool_registry_with_workspaces_and_hooks(
        repo,
        workspaces,
        ConnectionToolHooks::default().with_session_opener(session_opener),
    )
}

pub fn connection_tool_registry_with_workspaces_and_hooks(
    repo: Arc<ConnectionRepository>,
    workspaces: Option<Arc<WorkspaceRepository>>,
    hooks: ConnectionToolHooks,
) -> ToolRegistry {
    let mut tools: Vec<Arc<dyn ToolHandler>> = Vec::new();
    for tool in [
        ConnectionTool::List,
        ConnectionTool::Show,
        ConnectionTool::Validate,
        ConnectionTool::Save,
        ConnectionTool::Find,
        ConnectionTool::Delete,
        ConnectionTool::OpenSession,
    ] {
        tools.push(Arc::new(
            ConnectionToolHandler::new(repo.clone(), workspaces.clone(), tool)
                .with_hooks(hooks.clone()),
        ));
    }
    #[cfg(feature = "database")]
    for tool in [
        ConnectionTool::ListKinds,
        ConnectionTool::GetSchema,
        ConnectionTool::Test,
    ] {
        tools.push(Arc::new(
            ConnectionToolHandler::new(repo.clone(), workspaces.clone(), tool)
                .with_hooks(hooks.clone()),
        ));
    }
    ToolRegistry::new(tools)
}

impl ConnectionToolHandler {
    fn new(
        repo: Arc<ConnectionRepository>,
        workspaces: Option<Arc<WorkspaceRepository>>,
        tool: ConnectionTool,
    ) -> Self {
        Self {
            repo,
            workspaces,
            session_opener: None,
            save_notifier: None,
            tool,
        }
    }

    fn with_hooks(mut self, hooks: ConnectionToolHooks) -> Self {
        self.session_opener = hooks.session_opener;
        self.save_notifier = hooks.save_notifier;
        self
    }

    async fn call_tool(&self, input: Value, context: ToolContext) -> Result<ToolResult, ToolError> {
        match self.tool {
            ConnectionTool::List => {
                management::list_saved(&self.repo, self.workspaces.as_ref(), input)
            }
            ConnectionTool::Show => management::show(&self.repo, self.workspaces.as_ref(), input),
            ConnectionTool::ListKinds => {
                #[cfg(feature = "database")]
                {
                    Ok(ToolResult::structured(schema::list_kinds()))
                }
                #[cfg(not(feature = "database"))]
                {
                    Err(feature_disabled("database"))
                }
            }
            ConnectionTool::GetSchema => {
                #[cfg(feature = "database")]
                {
                    Ok(ToolResult::structured(schema::schema_for(input)?))
                }
                #[cfg(not(feature = "database"))]
                {
                    Err(feature_disabled("database"))
                }
            }
            ConnectionTool::Validate => Ok(ToolResult::structured(validation::validate(input))),
            ConnectionTool::Save => self.save(input).await,
            ConnectionTool::Find => management::find(&self.repo, self.workspaces.as_ref(), input),
            ConnectionTool::Delete => {
                management::delete(&self.repo, self.workspaces.as_ref(), input)
            }
            ConnectionTool::Test | ConnectionTool::TestSaved => {
                #[cfg(feature = "database")]
                {
                    let repos = (&*self.repo, self.workspaces.as_ref());
                    management::test_connection(
                        repos,
                        input,
                        matches!(self.tool, ConnectionTool::TestSaved),
                    )
                    .await
                }
                #[cfg(not(feature = "database"))]
                {
                    Err(feature_disabled("database"))
                }
            }
            ConnectionTool::OpenSession => self.open_session(input, context).await,
        }
    }

    async fn save(&self, input: Value) -> Result<ToolResult, ToolError> {
        if input.get("id").is_some() {
            let id = input::optional_i64(&input, "id").ok_or_else(|| ToolError::Failed {
                message: "missing integer field: id".to_string(),
            })?;
            let result = management::update(&self.repo, self.workspaces.as_ref(), input)?;
            let connection = management::find_unique_connection(&self.repo, &id.to_string())?;
            self.notify_save(ConnectionSaveEvent::Updated(connection))
                .await?;
            return Ok(result);
        }
        self.create_and_notify(input).await
    }

    async fn create_and_notify(&self, input: Value) -> Result<ToolResult, ToolError> {
        let validation = validation::validate(input.clone());
        if !validation["can_apply"].as_bool().unwrap_or(false) {
            return Ok(ToolResult::structured(validation));
        }
        let mut connection = build::build_connection(&input)?;
        self.repo
            .insert(&mut connection)
            .map_err(input::tool_error)?;
        self.notify_save(ConnectionSaveEvent::Created(connection.clone()))
            .await?;
        Ok(ToolResult::structured(json!({
            "ok": true,
            "connection": management::summarize(&connection, self.workspaces.as_ref(), true)?
        })))
    }

    async fn notify_save(&self, event: ConnectionSaveEvent) -> Result<(), ToolError> {
        if let Some(notifier) = &self.save_notifier {
            notifier.notify_save(event).await?;
        }
        Ok(())
    }

    async fn open_session(
        &self,
        input: Value,
        context: ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let reference = input::required_str(&input, "connection")?;
        let connection = management::find_unique_connection(&self.repo, reference)?;
        let summary = management::summarize(&connection, self.workspaces.as_ref(), true)?;
        let adapter = adapter_name(context.adapter);

        let Some(opener) = self.session_opener.clone() else {
            return Ok(ToolResult::structured(json!({
                "ok": true,
                "opened": false,
                "adapter": adapter,
                "connection": summary,
                "message": "No UI session opener is available in this runtime; the connection was resolved only."
            })));
        };

        let opened = opener
            .open_session_with_context(connection, context.call)
            .await?;
        Ok(ToolResult::structured(json!({
            "ok": true,
            "opened": true,
            "adapter": adapter,
            "connection": summary,
            "session": opened.structured_content
        })))
    }
}

impl ToolHandler for ConnectionToolHandler {
    fn descriptor(&self) -> ToolDescriptor {
        let (id, title, description, read_only) = match self.tool {
            ConnectionTool::List => (
                "connections.list",
                "List saved connections",
                "List saved Navop connection profiles with filters and pagination. Supports kind, database_type, workspace_id, name_contains, host, limit, cursor, and include_summary. By default it returns compact metadata without connection params; set include_summary=true when redacted fields are needed.",
                true,
            ),
            ConnectionTool::Show => (
                "connections.show",
                "Show saved connection",
                "Show one saved Navop connection profile by numeric id or exact name. If the name is duplicated, the call fails and asks for an id; use connections.find to list candidates. Returned details redact secrets.",
                true,
            ),
            ConnectionTool::ListKinds => (
                "connections.list_kinds",
                "List connection kinds",
                "List connection kinds that can be created through Navop, including kind ids such as ssh_sftp, database, redis, mongodb, serial, port_forwarding, rdp, and vnc. Use before connections.get_schema when you do not know the exact kind string.",
                true,
            ),
            ConnectionTool::GetSchema => (
                "connections.get_schema",
                "Get connection schema",
                "Return the required fields, optional fields, defaults, and enum values for creating a specific connection kind. Use this before connections.validate or connections.save so arguments match the selected kind.",
                true,
            ),
            ConnectionTool::Validate => (
                "connections.validate",
                "Validate connection",
                "Validate a proposed connection creation request without saving it. Use the same creation arguments as connections.save, including kind and values, to check missing fields and type errors before mutating saved connections.",
                true,
            ),
            ConnectionTool::Save => (
                "connections.save",
                "Save connection",
                "Create or update a Navop connection profile. Omit id and pass kind plus values to create; pass id plus patch to update top-level fields or connection params. Call connections.get_schema first for the selected kind, and call connections.validate first when unsure. Use top-level remark, not values.remark. Password-like values are redacted in responses but may still appear in MCP tool-call arguments/logs depending on the client.",
                false,
            ),
            ConnectionTool::Find => (
                "connections.find",
                "Find saved connections",
                "Find saved connections using filters such as exact name, name_contains, kind, database_type, workspace_id, and host. Returns an array and never chooses among duplicate names; automation should prefer ids from this result.",
                true,
            ),
            ConnectionTool::Delete => (
                "connections.delete",
                "Delete saved connection",
                "Delete a saved connection by numeric id. Use connections.find or connections.show first if the id is not known.",
                false,
            ),
            ConnectionTool::Test | ConnectionTool::TestSaved => (
                "connections.test",
                "Test saved connection",
                if matches!(self.tool, ConnectionTool::TestSaved) {
                    "Test a saved database, Redis or SSH/SFTP connection using enabled backends."
                } else {
                    "Test whether a saved database connection can actually connect and ping. This is different from connections.validate, which only validates request shape before saving. Non-database connection kinds return a structured unsupported_kind result."
                },
                false,
            ),
            ConnectionTool::OpenSession => (
                "connections.open_session",
                "Open connection session",
                "Open a saved Navop connection in the running app UI by numeric id or exact name. Use this when active session lists are empty and automation needs Navop to open a connection first. Built-in AI surfaces open the session in the background without changing the user's active tab; inspect session.activated to determine whether the UI switched. In CLI-only runtimes this resolves the connection and reports opened=false because no UI opener is available.",
                false,
            ),
        };
        ToolDescriptor {
            id: id.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            input_schema: input_schema(self.tool),
            output_schema: json!({ "type": "object" }),
            permissions: Vec::new(),
            mode: ToolMode::Deterministic,
            adapters: vec![ToolAdapter::Mcp, ToolAdapter::FunctionCalling],
            annotations: match self.tool {
                ConnectionTool::Save => save_annotations(title),
                _ => annotations(title, read_only),
            },
        }
    }

    fn call(&self, input: Value, context: ToolContext) -> tool_runtime::ToolFuture {
        let handler = self.clone();
        Box::pin(async move { handler.call_tool(input, context).await })
    }

    fn target_spec(&self) -> ToolTargetSpec {
        match self.tool {
            ConnectionTool::Show | ConnectionTool::Test | ConnectionTool::TestSaved => {
                ToolTargetSpec::required_with_capabilities(
                    Vec::new(),
                    vec![ResourceCapability::ManageConnection],
                )
            }
            ConnectionTool::OpenSession => ToolTargetSpec::required_with_capabilities(
                Vec::new(),
                vec![ResourceCapability::OpenSession],
            ),
            _ => ToolTargetSpec::none(),
        }
    }
}

fn annotations(title: &str, read_only: bool) -> ToolAnnotations {
    if read_only {
        ToolAnnotations::read_only(title)
    } else {
        ToolAnnotations::mutating(title)
    }
}

fn save_annotations(title: &str) -> ToolAnnotations {
    ToolAnnotations {
        title: title.to_string(),
        read_only: false,
        destructive: false,
        idempotent: false,
        open_world: false,
        supports_parallel: false,
        risk: RiskLevel::Medium,
    }
}

fn input_schema(tool: ConnectionTool) -> Value {
    match tool {
        ConnectionTool::List | ConnectionTool::Find => list_schema(),
        ConnectionTool::ListKinds => json!({
            "type": "object",
            "properties": {}
        }),
        ConnectionTool::Show => json!({
            "type": "object",
            "properties": { "connection": connection_ref_schema() },
            "required": ["connection"]
        }),
        ConnectionTool::GetSchema => kind_schema(true),
        ConnectionTool::Validate => create_schema(),
        ConnectionTool::Save => save_schema(),
        ConnectionTool::Delete => id_schema(),
        ConnectionTool::Test | ConnectionTool::TestSaved | ConnectionTool::OpenSession => json!({
            "type": "object",
            "properties": { "connection": connection_ref_schema() },
            "required": ["connection"]
        }),
    }
}

#[cfg(not(feature = "database"))]
fn feature_disabled(feature: &str) -> ToolError {
    ToolError::Failed {
        message: format!("connection tool requires the `{feature}` feature"),
    }
}

fn adapter_name(adapter: ToolAdapter) -> &'static str {
    match adapter {
        ToolAdapter::FunctionCalling => "function_calling",
        ToolAdapter::Mcp => "mcp",
        ToolAdapter::Gui => "gui",
    }
}

fn list_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "kind": kind_value_schema(),
            "database_type": database_type_schema(),
            "workspace_id": { "type": ["integer", "null"] },
            "name": { "type": "string", "description": "Exact saved connection name." },
            "name_contains": { "type": "string" },
            "host": { "type": "string" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
            "cursor": { "type": "integer", "minimum": 0 },
            "include_summary": { "type": "boolean" }
        }
    })
}

fn kind_schema(include_database_type: bool) -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert("kind".to_string(), kind_value_schema());
    if include_database_type {
        properties.insert("database_type".to_string(), database_type_schema());
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": ["kind"]
    })
}

fn create_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "kind": kind_value_schema(),
            "database_type": database_type_schema(),
            "values": {
                "type": "object",
                "description": "Connection fields for the selected kind. Get exact fields from connections.get_schema."
            },
            "workspace_id": {
                "type": ["integer", "null"],
                "description": "Optional workspace id to associate with the connection."
            },
            "remark": {
                "type": ["string", "null"],
                "description": "Optional human-readable note for the saved connection. Pass remark here at the top level; values.remark is not used."
            },
            "sync_enabled": {
                "type": "boolean",
                "description": "Whether this saved connection should participate in sync."
            },
            "team_id": {
                "type": ["string", "null"],
                "description": "Optional team id for team-scoped connections."
            }
        },
        "required": ["kind", "values"]
    })
}

/// `connections.save` 的 function-calling 用法说明。
///
/// 创建与更新无法用顶层 `oneOf` / `not` 表达：provider 要求工具参数 schema 顶层是
/// 纯 object，出现组合关键字会直接拒绝整个模型请求。因此这里保留扁平 object
/// schema，把"二选一"的约束写进描述，并由 `ConnectionToolHandler::save` 在运行时
/// 按是否携带 `id` 分流。
const SAVE_SCHEMA_DESCRIPTION: &str = "Create a connection by passing kind and values without id. Update a saved connection by passing id and patch, for example id plus patch.name; do not send kind or values together with id.";

fn save_schema() -> Value {
    let mut schema = create_schema();
    let Some(object) = schema.as_object_mut() else {
        return schema;
    };
    object.remove("required");
    object.insert("description".to_string(), json!(SAVE_SCHEMA_DESCRIPTION));
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert(
            "id".to_string(),
            json!({
                "type": "integer",
                "description": "Existing connection id to update. Omit it to create a new connection."
            }),
        );
        properties.insert("patch".to_string(), update_patch_schema());
    }
    schema
}

fn update_patch_schema() -> Value {
    json!({
        "type": "object",
        "description": "Fields to update when id is set. Use values for connection params, and top-level name, remark, workspace_id, sync_enabled, or database_type for the rest.",
        "properties": {
            "name": { "type": "string" },
            "remark": { "type": ["string", "null"] },
            "workspace_id": { "type": ["integer", "null"] },
            "sync_enabled": { "type": "boolean" },
            "database_type": database_type_schema(),
            "values": { "type": "object" }
        }
    })
}

fn id_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "id": { "type": "integer" } },
        "required": ["id"]
    })
}

fn connection_ref_schema() -> Value {
    json!({
        "type": "string",
        "description": "Saved connection numeric id as a string, or the exact saved connection name."
    })
}

fn kind_value_schema() -> Value {
    json!({
        "type": "string",
        "description": "Connection kind id. Use connections.list_kinds for supported values.",
        "enum": CONNECTION_KINDS
    })
}

fn database_type_schema() -> Value {
    json!({
        "type": ["string", "null"],
        "description": "Database engine when kind is database, for example MySQL, PostgreSQL, SQLite, DuckDB, MSSQL, Oracle, or ClickHouse."
    })
}
