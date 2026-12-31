use super::agent_runtime_tool_registry;
use agent_runtime::{ResourceContext, RiskLevel, ToolName};
use gpui::TestAppContext;
use one_core::settings::{AppSettings, ToolExposureToolsetSettings};
use one_core::storage::connection::SqliteConnection;
use one_core::storage::migration::run_migrations;
use one_core::storage::{
    ConnectionRepository, GlobalStorageState, StorageManager, WorkspaceRepository,
};

/// 独立产品（`navop-shell` / `navop-data`）只注册内置 Agent 的工具面、不启动
/// `public_mcp_runtime` 的 MCP 服务器。这里在没有 `GlobalPublicMcpRuntime` 的
/// 前提下断言 `init_agent_tools` 之后内置 Agent 的 plan 工具表非空：之前独立
/// 产品根本没人注册 provider，`build_plan_tool_registry` 返回空表，表现为
/// “AI 拿不到任何工具”。
#[gpui::test]
fn init_agent_tools_registers_plan_registry_without_public_mcp_runtime(cx: &mut TestAppContext) {
    let names = cx.update(|cx| {
        register_connection_repository(cx);
        cx.set_global(AppSettings::default());
        assert!(
            !super::session::runtime_session_enabled(cx),
            "本用例要模拟没有全量产品 MCP runtime 的进程"
        );

        super::init_agent_tools(cx);

        ai_chat_view::build_plan_tool_registry(cx)
            .expect("plan tool registry should build")
            .names()
            .into_iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    });

    assert!(!names.is_empty(), "内置 Agent 必须能拿到工具");
    assert!(names.contains(&"db_query".to_string()));
    assert!(names.contains(&"connections_list".to_string()));
    assert!(names.contains(&"internal_functions_call".to_string()));
}

#[gpui::test]
fn agent_runtime_tool_registry_uses_native_database_tools(cx: &mut TestAppContext) {
    let registry = cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.agent = ToolExposureToolsetSettings {
            terminal: false,
            connections: false,
            database: true,
            ..Default::default()
        };
        cx.set_global(settings);

        agent_runtime_tool_registry(cx).expect("agent registry should build")
    });
    let names = registry
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();

    assert!(names.contains(&"db_query".to_string()));
    assert!(names.contains(&"db_schema".to_string()));
    assert!(names.contains(&"db_tables".to_string()));
    assert!(names.contains(&"db_describe_table".to_string()));
    assert!(names.contains(&"db_sample_rows".to_string()));
    assert!(names.contains(&"db_exec".to_string()));
    assert!(!names.contains(&"db_execute_sql".to_string()));
    assert!(!names.contains(&"db_list_tables".to_string()));

    let db_query = registry
        .get(&ToolName::new("db.query"))
        .expect("runtime-backed db.query should be registered");
    let spec = db_query.spec(&ResourceContext::new());
    assert_eq!(RiskLevel::Read, spec.risk);
    assert!(
        spec.description
            .contains("Run read-only SQL through a saved database connection"),
        "db_query should be backed by tool_runtime db.query descriptor"
    );
    assert_agent_target_schema(&registry, "db.query", serde_json::json!(["target", "sql"]));
    assert_tool_risk(&registry, "db.tables", RiskLevel::Read);
    assert_tool_risk(&registry, "db.describe_table", RiskLevel::Read);
    assert_tool_risk(&registry, "db.sample_rows", RiskLevel::Read);
    assert_tool_risk(&registry, "db.exec", RiskLevel::High);
}

#[gpui::test]
fn agent_runtime_tool_registry_filters_disabled_database_tools(cx: &mut TestAppContext) {
    cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.agent.database = true;
        settings.tool_exposure.disabled_tools.insert("db.exec".into());
        cx.set_global(settings);

        let registry = agent_runtime_tool_registry(cx).unwrap();
        assert!(registry.get(&ToolName::new("db.exec")).is_none());
        assert!(registry.get(&ToolName::new("db.query")).is_some());
    });
}

#[gpui::test]
fn agent_runtime_tool_registry_ignores_public_mcp_toolset_exposure(cx: &mut TestAppContext) {
    let registry = cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.mcp = ToolExposureToolsetSettings {
            terminal: false,
            terminal_ssh_exec: false,
            terminal_exec: false,
            connections: false,
            sftp: false,
            database: false,
            redis: false,
            mongo: false,
            notes: false,
            internal_functions: false,
            extensions: false,
        };
        cx.set_global(settings);

        agent_runtime_tool_registry(cx).expect("agent registry should build")
    });
    let names = registry
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();

    assert!(names.contains(&"connections_save".to_string()));
    assert!(names.contains(&"internal_functions_call".to_string()));
    assert!(names.contains(&"db_query".to_string()));
    assert!(names.contains(&"redis_get".to_string()));
    assert!(names.contains(&"mongo_find".to_string()));
    assert!(names.contains(&"sftp_read".to_string()));
}

#[gpui::test]
fn agent_runtime_tool_registry_respects_agent_tool_exposure(cx: &mut TestAppContext) {
    let registry = cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.agent = ToolExposureToolsetSettings {
            terminal: false,
            connections: false,
            sftp: false,
            database: false,
            redis: false,
            mongo: false,
            internal_functions: false,
            ..Default::default()
        };
        cx.set_global(settings);

        agent_runtime_tool_registry(cx).expect("agent registry should build")
    });
    let names = registry
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();

    assert!(!names.contains(&"connections_save".to_string()));
    assert!(!names.contains(&"internal_functions_call".to_string()));
    assert!(!names.contains(&"db_query".to_string()));
    assert!(!names.contains(&"redis_get".to_string()));
    assert!(!names.contains(&"mongo_find".to_string()));
    assert!(!names.contains(&"sftp_read".to_string()));
}

#[gpui::test]
fn agent_runtime_tool_registry_uses_native_redis_tools(cx: &mut TestAppContext) {
    let registry = cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.agent = ToolExposureToolsetSettings {
            terminal: false,
            connections: false,
            redis: true,
            ..Default::default()
        };
        cx.set_global(settings);

        agent_runtime_tool_registry(cx).expect("agent registry should build")
    });
    let names = registry
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();

    assert!(names.contains(&"redis_command".to_string()));
    assert!(names.contains(&"redis_keys".to_string()));
    assert!(names.contains(&"redis_get".to_string()));
    assert!(names.contains(&"redis_set".to_string()));
    assert!(!names.contains(&"redis_execute_command".to_string()));
    assert!(!names.contains(&"redis.execute_command".to_string()));
    assert_agent_target_schema(
        &registry,
        "redis.command",
        serde_json::json!(["target", "command"]),
    );
    assert_tool_risk(&registry, "redis.command", RiskLevel::High);
    assert_tool_risk(&registry, "redis.keys", RiskLevel::Medium);
    assert_tool_risk(&registry, "redis.get", RiskLevel::Low);
    assert_tool_risk(&registry, "redis.set", RiskLevel::High);
}

#[gpui::test]
fn agent_runtime_tool_registry_uses_rust_hosted_mongo_tools(cx: &mut TestAppContext) {
    let registry = cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.agent = ToolExposureToolsetSettings {
            terminal: false,
            connections: false,
            mongo: true,
            ..Default::default()
        };
        cx.set_global(settings);

        agent_runtime_tool_registry(cx).expect("agent registry should build")
    });
    let names = registry
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();

    assert!(names.contains(&"mongo_find".to_string()));
    assert!(names.contains(&"mongo_aggregate".to_string()));
    assert!(names.contains(&"mongo_insert".to_string()));
    assert!(names.contains(&"mongo_delete".to_string()));
    assert_agent_target_schema(
        &registry,
        "mongo.find",
        serde_json::json!(["target", "database", "collection"]),
    );
    assert_tool_risk(&registry, "mongo.find", RiskLevel::Read);
    assert_tool_risk(&registry, "mongo.insert", RiskLevel::High);
    assert_tool_risk(&registry, "mongo.drop_database", RiskLevel::High);
}

#[gpui::test]
fn agent_runtime_tool_registry_uses_native_ssh_sftp_tools(cx: &mut TestAppContext) {
    let registry = cx.update(|cx| {
        register_connection_repository(cx);
        let mut settings = AppSettings::default();
        settings.tool_exposure.agent = ToolExposureToolsetSettings {
            terminal: false,
            connections: false,
            sftp: true,
            ..Default::default()
        };
        cx.set_global(settings);

        agent_runtime_tool_registry(cx).expect("agent registry should build")
    });
    let names = registry
        .names()
        .into_iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();

    assert!(names.contains(&"sftp_list".to_string()));
    assert!(names.contains(&"sftp_read".to_string()));
    assert!(names.contains(&"sftp_write".to_string()));
    assert!(names.contains(&"sftp_stat".to_string()));
    assert!(names.contains(&"sftp_upload".to_string()));
    assert!(names.contains(&"sftp_download".to_string()));
    assert!(!names.contains(&"ssh_list_dir".to_string()));
    assert!(!names.contains(&"ssh_read_file".to_string()));
    assert!(!names.contains(&"ssh_file_stat".to_string()));
    assert!(!names.contains(&"ssh_write_file".to_string()));
    assert!(!names.contains(&"sftp.write".to_string()));
    assert_agent_target_schema(&registry, "sftp.list", serde_json::json!(["target"]));
    assert_tool_risk(&registry, "sftp.list", RiskLevel::Read);
    assert_tool_risk(&registry, "sftp.read", RiskLevel::Read);
    assert_tool_risk(&registry, "sftp.write", RiskLevel::High);
    assert_tool_risk(&registry, "sftp.stat", RiskLevel::Read);
    assert_tool_risk(&registry, "sftp.upload", RiskLevel::High);
    assert_tool_risk(&registry, "sftp.download", RiskLevel::High);
}

fn register_connection_repository(cx: &mut gpui::App) {
    let storage = StorageManager::new_with_connection(test_connection());
    storage.register(ConnectionRepository::new(storage.connection()));
    storage.register(WorkspaceRepository::new(storage.connection()));
    cx.set_global(GlobalStorageState { storage });
}

/// 所有暴露给模型的工具 schema 必须能被 function-calling 接受。
///
/// `connections.save` 曾在顶层用 `oneOf` 表达"创建 or 更新"，provider 会拒绝整个模型
/// 请求（`Invalid schema for function 'connections_save'`），表现为任务直接失败。这里把
/// "已暴露工具都能转换成 llm-connector 工具定义"固化为 LLM 边界契约。
#[gpui::test]
fn agent_runtime_tool_schemas_convert_to_function_calling(cx: &mut TestAppContext) {
    let specs = cx.update(|cx| {
        register_connection_repository(cx);
        cx.set_global(AppSettings::default());
        agent_runtime_tool_registry(cx)
            .expect("agent registry should build")
            .specs(&ResourceContext::new())
    });

    assert!(!specs.is_empty(), "agent registry should expose tools");
    for spec in specs {
        spec.to_llm_tool().unwrap_or_else(|error| panic!("{error}"));
    }
}

fn assert_tool_risk(registry: &agent_runtime::ToolRegistry, name: &str, risk: RiskLevel) {
    let tool = registry.get(&ToolName::new(name)).expect(name);
    assert_eq!(risk, tool.spec(&ResourceContext::new()).risk, "{name} risk");
}

fn assert_agent_target_schema(
    registry: &agent_runtime::ToolRegistry,
    name: &str,
    required: serde_json::Value,
) {
    let tool = registry.get(&ToolName::new(name)).expect(name);
    let spec = tool.spec(&ResourceContext::new());
    let properties = spec.parameters["properties"].as_object().unwrap();
    assert_eq!(required, spec.parameters["required"], "{name} required");
    assert!(properties.contains_key("target"), "{name} target");
    assert!(!properties.contains_key("connection"), "{name} connection");
    assert!(
        !properties.contains_key("connection_id"),
        "{name} connection_id"
    );
    assert!(!properties.contains_key("session_id"), "{name} session_id");
}

fn test_connection() -> SqliteConnection {
    let conn = SqliteConnection::open_with_pool_size(":memory:", 1)
        .expect("sqlite connection should open");
    conn.with_connection(|db| {
        run_migrations(db)?;
        Ok(())
    })
    .expect("migrations should run");
    conn
}
