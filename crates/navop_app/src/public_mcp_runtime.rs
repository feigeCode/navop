mod access_guard;
mod config;
mod connection_sessions;
mod diagnostics;
mod internal_functions;
mod notes_tools;
mod resource_pool;
mod session;
mod status;
mod tool_registry;

#[cfg(test)]
mod agent_db_registry_tests;
#[cfg(test)]
mod extension_tools_tests;
#[cfg(test)]
pub(crate) use tool_registry::tests_helpers;

pub use config::{PublicMcpEnvOverride, PublicMcpStartConfig};
pub use session::{mcp_server_enabled, set_mcp_server_enabled, set_mcp_server_mode};
pub use status::PublicMcpRuntimeStatus;

use agent_runtime::ToolExecutionMode;
use gpui::{App, AsyncApp, Global, Subscription};
use one_core::gpui_tokio::Tokio;
use one_core::settings::{AppSettings, McpPermissionMode, ToolExposureToolsetSettings};
use public_mcp::approval::PublicMcpApprovalManager;
use public_mcp::discovery::{
    legacy_public_mcp_discovery_path, public_mcp_discovery_path, read_discovery, remove_discovery,
    write_discovery,
};
use public_mcp::runtime::PublicMcpRuntime;
use public_mcp::tools::InternalFunctionDefinition;
use rust_i18n::t;
use std::path::PathBuf;
use tool_registry::{build_agent_tool_registry, build_tool_registry};

pub struct GlobalPublicMcpRuntime {
    runtime: Option<PublicMcpRuntime>,
    active_config: Option<PublicMcpStartConfig>,
    status: PublicMcpRuntimeStatus,
    generation: u64,
    session_enabled: bool,
    _settings_subscription: Subscription,
}

impl Global for GlobalPublicMcpRuntime {}

impl Drop for GlobalPublicMcpRuntime {
    fn drop(&mut self) {
        if self.runtime.is_some() {
            remove_own_discovery(&public_mcp_discovery_path());
            remove_own_discovery(&legacy_public_mcp_discovery_path());
            tracing::debug!("Public MCP runtime stopped");
        }
    }
}

pub fn init(cx: &mut App) {
    init_agent_tools(cx);
    let discovery_path = public_mcp_discovery_path();
    remove_own_discovery(&discovery_path);
    remove_own_discovery(&legacy_public_mcp_discovery_path());
    let settings_subscription = cx.observe_global::<AppSettings>(reconcile_runtime);
    cx.set_global(GlobalPublicMcpRuntime {
        runtime: None,
        active_config: None,
        status: PublicMcpRuntimeStatus::Disabled,
        generation: 0,
        session_enabled: false,
        _settings_subscription: settings_subscription,
    });
    reconcile_runtime(cx);
}

/// 设置页的完整内置/领域工具目录：忽略用户模块开关，只枚举注册能力。
/// 扩展工具仍由 runtime catalog 单独枚举，避免把两种权限模型混成一份配置。
pub(crate) fn registered_builtin_tool_catalog(
    cx: &mut App,
    agent: bool,
) -> anyhow::Result<Vec<tool_runtime::RuntimeToolDescriptor>> {
    let toolsets = ToolExposureToolsetSettings::all_enabled_for_catalog();
    let mut descriptors = Vec::new();
    if agent {
        tool_registry::build_agent_tool_registry_with_catalog(cx, &toolsets, &mut descriptors)?;
    } else {
        tool_registry::build_tool_registry_with_catalog(cx, &toolsets, &mut descriptors)?;
    }
    descriptors.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
    descriptors.dedup_by(|left, right| left.id == right.id);
    Ok(descriptors)
}

/// 注册内置 Agent 的工具面：工具注册表 provider、ACP 工具模式 provider、内置函数。
///
/// 三产品共用内置 Agent，但只有全量产品会启动 `public_mcp_runtime` 的 MCP 服务器。
/// 这里注册的内容不依赖 `GlobalPublicMcpRuntime`（只有 ACP 模式读取的
/// `session_enabled` 会因此退化为临时会话），所以独立产品也要调用，
/// 否则内置 Agent 拿到的是一张空工具表。
pub fn init_agent_tools(cx: &mut App) {
    if let Some(opener) = connection_sessions::extension_connection_draft_opener(
        cx,
        one_core::tab_container::TabOpenMode::Background,
    ) {
        universal_plugins::extension_tools::set_connection_session_opener(cx, opener);
    }
    ai_chat_view::set_plan_tool_registry_provider(cx, agent_runtime_tool_registry);
    ai_chat_view::set_acp_tool_mode_provider(
        cx,
        |cx| {
            let settings = AppSettings::current(cx);
            let config = PublicMcpStartConfig::from_settings_session_and_env(
                &settings,
                session::runtime_session_enabled(cx),
                PublicMcpEnvOverride::from_env(),
            );
            Some(tool_execution_mode_for_permission(config.permission_mode))
        },
        |cx, mode| {
            if let Some(override_mode) = PublicMcpEnvOverride::from_env().permission_mode {
                anyhow::bail!(
                    "{}",
                    t!(
                        "Settings.General.Mcp.acp_permission_env_override",
                        mode = format!("{override_mode:?}")
                    )
                );
            }
            let permission_mode = mcp_permission_mode_for_tool_execution(mode);
            AppSettings::update_and_save(cx, |settings| {
                settings.mcp.permission_mode = permission_mode;
            });
            Ok(())
        },
    );
    internal_functions::ensure_registry(cx);
    for definition in internal_functions::builtin_definitions() {
        register_internal_function(cx, definition);
    }
}

fn tool_execution_mode_for_permission(
    mode: public_mcp::permissions::PermissionMode,
) -> ToolExecutionMode {
    match mode {
        public_mcp::permissions::PermissionMode::Deny => ToolExecutionMode::ReadOnly,
        public_mcp::permissions::PermissionMode::Ask => ToolExecutionMode::Manual,
        public_mcp::permissions::PermissionMode::Allow => ToolExecutionMode::Auto,
    }
}

fn mcp_permission_mode_for_tool_execution(mode: ToolExecutionMode) -> McpPermissionMode {
    match mode {
        ToolExecutionMode::ReadOnly => McpPermissionMode::Deny,
        ToolExecutionMode::Manual => McpPermissionMode::Ask,
        ToolExecutionMode::Auto => McpPermissionMode::Allow,
    }
}

pub fn runtime_status(cx: &App) -> PublicMcpRuntimeStatus {
    match cx.try_global::<GlobalPublicMcpRuntime>() {
        Some(state) => {
            let client_count = state
                .runtime
                .as_ref()
                .map(PublicMcpRuntime::client_count)
                .unwrap_or_default();
            state.status.clone().with_client_count(client_count)
        }
        // 独立产品的 server 由 `mcp_host` 托管，状态也从那里映射过来，
        // 否则设置页永远显示「已禁用」。
        None => status_from_mcp_host(mcp_host::status(cx)),
    }
}

fn status_from_mcp_host(status: mcp_host::McpHostStatus) -> PublicMcpRuntimeStatus {
    match status {
        mcp_host::McpHostStatus::Disabled => PublicMcpRuntimeStatus::Disabled,
        mcp_host::McpHostStatus::Starting => PublicMcpRuntimeStatus::Starting { generation: 0 },
        mcp_host::McpHostStatus::Running {
            bind_addr,
            mode,
            discovery_path,
            client_count,
        } => PublicMcpRuntimeStatus::Running {
            generation: 0,
            bind_addr,
            mode,
            discovery_path,
            client_count,
        },
        mcp_host::McpHostStatus::Failed { message } => PublicMcpRuntimeStatus::Failed {
            generation: 0,
            message,
        },
    }
}

pub fn register_internal_function(cx: &mut App, definition: InternalFunctionDefinition) {
    internal_functions::register_internal_function(cx, definition);
}

pub fn agent_runtime_tool_registry(cx: &mut App) -> anyhow::Result<agent_runtime::ToolRegistry> {
    let settings = AppSettings::current(cx);
    let session_enabled = session::runtime_session_enabled(cx);
    let config = PublicMcpStartConfig::from_settings_session_and_env(
        &settings,
        session_enabled,
        PublicMcpEnvOverride::from_env(),
    );
    let mut agent_toolsets = settings.tool_exposure.agent.clone();
    #[cfg(feature = "database")]
    let agent_database_enabled = agent_toolsets.database;
    #[cfg(feature = "database")]
    let agent_redis_enabled = agent_toolsets.redis;
    #[cfg(feature = "shell")]
    let agent_sftp_enabled = agent_toolsets.sftp;
    agent_toolsets.database = false;
    agent_toolsets.redis = false;
    agent_toolsets.sftp = false;
    let registry = build_agent_tool_registry(cx, &agent_toolsets)?;
    let mut agent_registry = public_mcp::tools::agent_runtime_tool_registry(
        registry,
        config.permission_mode,
        build_approval_manager(cx),
    );
    #[cfg(feature = "database")]
    if agent_database_enabled {
        if let Some(repo) = connection_repository(cx) {
            let runtime_db_registry =
                retain_enabled_builtin_tools(cx, navop_runtime::database_tools::database_tool_registry(repo))
                    .with_optional_access_guard(access_guard::connection_ai_access_guard(cx));
            let runtime_agent_db_registry = agent_runtime::tools::tool_runtime_agent_tool_registry(
                runtime_db_registry,
                tool_runtime::ToolAdapter::FunctionCalling,
            );
            agent_registry.try_extend(runtime_agent_db_registry)?;
        } else {
            tracing::warn!("Agent database tools enabled without ConnectionRepository");
        }
    }
    #[cfg(feature = "database")]
    if agent_redis_enabled {
        register_runtime_redis_tools(cx, &mut agent_registry)?;
    }
    #[cfg(feature = "shell")]
    if agent_sftp_enabled {
        if let Some(repo) = connection_repository(cx) {
            register_runtime_sftp_tools(cx, repo, &mut agent_registry)?;
        } else {
            tracing::warn!("Agent SSH/SFTP tools enabled without ConnectionRepository");
        }
    }
    if agent_toolsets.extensions {
        register_extension_tools(cx, &mut agent_registry)?;
    }
    Ok(agent_registry)
}

/// 把扩展声明的 AI 工具（`contributes.tools`）追加进 Agent 注册表。
///
/// 每轮对话重建一次注册表；扩展目录（catalog）在构建时读快照，无失效通知。
fn register_extension_tools(
    cx: &App,
    agent_registry: &mut agent_runtime::ToolRegistry,
) -> anyhow::Result<()> {
    let Some(service) = cx.try_global::<universal_plugins::GlobalUniversalPluginService>() else {
        tracing::warn!("Agent extension tools enabled without UniversalPluginService");
        return Ok(());
    };
    let connections = connection_repository(cx).map(|repo| {
        std::sync::Arc::new(
            universal_plugins::extension_tools::RepositoryConnectionSource::new(repo),
        )
            as std::sync::Arc<
                dyn universal_plugins::extension_tools::ConnectionSource + Send + Sync,
            >
    });
    let disabled = AppSettings::current(cx)
        .tool_exposure
        .disabled_extension_tools
        .clone();
    let snapshot = universal_plugins::extension_tools::build_extension_tool_registry(
        &service.service(),
        connections,
        &disabled,
        universal_plugins::extension_tools::connection_session_opener(cx),
    );
    if snapshot.index.is_empty() {
        tracing::debug!("Agent extension tools enabled but no tools registered");
    }
    agent_registry.try_extend(snapshot.registry)?;
    Ok(())
}

#[cfg(feature = "database")]
fn register_runtime_redis_tools(
    cx: &App,
    agent_registry: &mut agent_runtime::ToolRegistry,
) -> anyhow::Result<()> {
    let Some(repo) = connection_repository(cx) else {
        tracing::warn!("Agent Redis runtime tools enabled without ConnectionRepository");
        return Ok(());
    };
    let runtime_redis_registry =
        retain_enabled_builtin_tools(cx, navop_runtime::redis_tools::redis_tool_registry(repo))
            .with_optional_access_guard(access_guard::connection_ai_access_guard(cx));
    let runtime_agent_redis_registry = agent_runtime::tools::tool_runtime_agent_tool_registry(
        runtime_redis_registry,
        tool_runtime::ToolAdapter::FunctionCalling,
    );
    agent_registry.try_extend(runtime_agent_redis_registry)?;
    Ok(())
}

#[cfg(feature = "shell")]
fn register_runtime_sftp_tools(
    cx: &App,
    repo: std::sync::Arc<one_core::storage::ConnectionRepository>,
    agent_registry: &mut agent_runtime::ToolRegistry,
) -> anyhow::Result<()> {
    let runtime_sftp_registry =
        retain_enabled_builtin_tools(cx, navop_runtime::sftp_tools::sftp_tool_registry(repo))
            .with_optional_access_guard(access_guard::connection_ai_access_guard(cx));
    let runtime_agent_sftp_registry = agent_runtime::tools::tool_runtime_agent_tool_registry(
        runtime_sftp_registry,
        tool_runtime::ToolAdapter::FunctionCalling,
    );
    agent_registry.try_extend(runtime_agent_sftp_registry)?;
    Ok(())
}

fn connection_repository(
    cx: &App,
) -> Option<std::sync::Arc<one_core::storage::ConnectionRepository>> {
    cx.try_global::<one_core::storage::GlobalStorageState>()?
        .storage
        .get::<one_core::storage::ConnectionRepository>()
}

pub(super) fn retain_enabled_builtin_tools(
    cx: &App,
    registry: tool_runtime::ToolRegistry,
) -> tool_runtime::ToolRegistry {
    let disabled = cx
        .try_global::<AppSettings>()
        .map(|settings| settings.tool_exposure.disabled_tools.clone())
        .unwrap_or_default();
    registry.retain(|descriptor| !disabled.contains(descriptor.id.as_str()))
}

fn reconcile_runtime(cx: &mut App) {
    let settings = AppSettings::current(cx);
    let session_enabled = session::runtime_session_enabled(cx);
    let config = PublicMcpStartConfig::from_settings_session_and_env(
        &settings,
        session_enabled,
        PublicMcpEnvOverride::from_env(),
    );
    if !config.enabled {
        stop_runtime(cx);
        return;
    }
    if update_active_runtime_without_restart(cx, &config) {
        return;
    }
    start_runtime(cx, config);
}

fn update_active_runtime_without_restart(cx: &mut App, config: &PublicMcpStartConfig) -> bool {
    let Some(state) = cx.try_global::<GlobalPublicMcpRuntime>() else {
        return false;
    };
    let Some(active_config) = state.active_config.as_ref() else {
        return false;
    };
    if active_config.requires_runtime_restart(config) || state.runtime.is_none() {
        return false;
    }

    let state = cx.global_mut::<GlobalPublicMcpRuntime>();
    if let Some(runtime) = state.runtime.as_ref() {
        runtime.set_permission_mode(config.permission_mode);
    }
    state.active_config = Some(config.clone());
    true
}

fn start_runtime(cx: &mut App, config: PublicMcpStartConfig) {
    let tool_registry = match build_tool_registry(cx, &config.toolsets) {
        Ok(registry) => registry,
        Err(error) => {
            let generation = next_generation(cx);
            record_runtime_failure(cx, generation, error.to_string());
            tracing::warn!(error = %error, "Invalid Public MCP tool registry");
            return;
        }
    };
    let approval_manager = build_approval_manager(cx);
    let generation = next_generation(cx);
    let task_config = config.clone();
    let staged_discovery_path = staged_discovery_path(generation);
    let task = Tokio::spawn_result(cx, async move {
        PublicMcpRuntime::start_with_tool_registry_and_approval(
            tool_registry,
            task_config.mode,
            task_config.permission_mode,
            staged_discovery_path,
            approval_manager,
        )
        .await
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        match task.await {
            Ok(runtime) => {
                let bind_addr = runtime.bind_addr();
                let canonical_discovery_path = public_mcp_discovery_path();
                let activated =
                    cx.update(move |cx| activate_runtime(cx, generation, config, runtime));
                if activated {
                    tracing::info!(
                        bind_addr = %bind_addr,
                        discovery_path = %canonical_discovery_path.display(),
                        "Public MCP runtime started"
                    );
                }
            }
            Err(error) => {
                let message = error.to_string();
                let _ = cx.update(move |cx| record_runtime_failure(cx, generation, message));
                tracing::warn!(error = %error, "Failed to start Public MCP runtime");
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

fn build_approval_manager(cx: &App) -> PublicMcpApprovalManager {
    mcp_approval::approval_manager(cx)
}

fn next_generation(cx: &mut App) -> u64 {
    let state = cx.global_mut::<GlobalPublicMcpRuntime>();
    state.generation += 1;
    state.runtime = None;
    state.active_config = None;
    state.status = state.status.clone().starting(state.generation);
    remove_own_discovery(&public_mcp_discovery_path());
    remove_own_discovery(&legacy_public_mcp_discovery_path());
    state.generation
}

fn activate_runtime(
    cx: &mut App,
    generation: u64,
    config: PublicMcpStartConfig,
    runtime: PublicMcpRuntime,
) -> bool {
    let state = cx.global_mut::<GlobalPublicMcpRuntime>();
    if state.generation != generation {
        return false;
    }
    if let Err(error) = publish_runtime_discovery(&runtime) {
        tracing::warn!(error = %error, "Failed to publish Public MCP discovery");
        state
            .status
            .try_set_failed(generation, format!("Failed to publish discovery: {error}"));
        return false;
    }
    let bind_addr = runtime.bind_addr();
    let discovery_path = public_mcp_discovery_path();
    state.status =
        state
            .status
            .clone()
            .running(generation, bind_addr, config.mode, discovery_path, 0);
    state.active_config = Some(config);
    state.runtime = Some(runtime);
    true
}

fn record_runtime_failure(cx: &mut App, generation: u64, message: String) {
    let state = cx.global_mut::<GlobalPublicMcpRuntime>();
    state.status.try_set_failed(generation, message);
}

fn stop_runtime(cx: &mut App) {
    if !cx.has_global::<GlobalPublicMcpRuntime>() {
        return;
    }
    let state = cx.global_mut::<GlobalPublicMcpRuntime>();
    state.generation += 1;
    state.runtime = None;
    state.active_config = None;
    state.status = state.status.clone().disabled();
    remove_own_discovery(&public_mcp_discovery_path());
    remove_own_discovery(&legacy_public_mcp_discovery_path());
}

/// 只清理属于本进程（或已损坏的）发现文件。
///
/// 发现文件里有 pid：另一个实例（例如已经装好的正式版）正在运行时，删掉它的
/// 文档会让它的 MCP 客户端全部报「discovery file is missing」。开发版与正式版
/// 现在各写各的目录，这里再加一道护栏，避免任何路径配置失误重新造成串台。
fn remove_own_discovery(path: &std::path::Path) {
    match read_discovery(path) {
        Ok(document) if document.pid != std::process::id() => {
            tracing::debug!(
                path = %path.display(),
                pid = document.pid,
                "保留其他实例发布的 Public MCP 发现文件"
            );
        }
        _ => {
            let _ = remove_discovery(path);
        }
    }
}

fn publish_runtime_discovery(runtime: &PublicMcpRuntime) -> anyhow::Result<()> {
    publish_discovery_documents(
        runtime.discovery_path(),
        &public_mcp_discovery_path(),
        &legacy_public_mcp_discovery_path(),
    )
}

fn publish_discovery_documents(
    source: &std::path::Path,
    canonical: &std::path::Path,
    legacy: &std::path::Path,
) -> anyhow::Result<()> {
    let document = read_discovery(source)?;
    write_discovery(canonical, &document)?;
    write_discovery(legacy, &document.legacy_compatible())?;
    // 发布成功后立刻清掉中转文件：以前每次启动都会在目录里留下一个
    // `public-mcp-<generation>.staging.json`，一直没人清理。
    if let Err(error) = std::fs::remove_file(source) {
        tracing::debug!(path = %source.display(), error = %error, "清理中转的发现文件失败");
    }
    Ok(())
}

fn staged_discovery_path(generation: u64) -> PathBuf {
    public_mcp_discovery_path().with_file_name(format!("public-mcp-{generation}.staging.json"))
}

#[cfg(test)]
mod tests {
    use super::{
        GlobalPublicMcpRuntime, PublicMcpRuntimeStatus, mcp_permission_mode_for_tool_execution,
        next_generation, publish_discovery_documents, remove_own_discovery, staged_discovery_path,
        tool_execution_mode_for_permission,
    };
    use agent_runtime::ToolExecutionMode;
    use gpui::{Subscription, TestAppContext};
    use one_core::settings::McpPermissionMode;
    use public_mcp::discovery::public_mcp_discovery_path;
    use public_mcp::permissions::PermissionMode;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn standalone_status_maps_from_mcp_host() {
        use super::{PublicMcpRuntimeStatus, status_from_mcp_host};
        use public_mcp::discovery::PublicMcpMode;
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::path::PathBuf;

        let status = status_from_mcp_host(mcp_host::McpHostStatus::Running {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1234),
            mode: PublicMcpMode::Temporary,
            discovery_path: PathBuf::from("/tmp/public-mcp.json"),
            client_count: 2,
        });
        match status {
            PublicMcpRuntimeStatus::Running {
                bind_addr,
                mode,
                discovery_path,
                client_count,
                ..
            } => {
                assert_eq!(bind_addr.port(), 1234);
                assert_eq!(mode, PublicMcpMode::Temporary);
                assert_eq!(discovery_path, PathBuf::from("/tmp/public-mcp.json"));
                assert_eq!(client_count, 2);
            }
            other => panic!("unexpected status: {other:?}"),
        }
        assert!(matches!(
            status_from_mcp_host(mcp_host::McpHostStatus::Disabled),
            PublicMcpRuntimeStatus::Disabled
        ));
        assert!(matches!(
            status_from_mcp_host(mcp_host::McpHostStatus::Starting),
            PublicMcpRuntimeStatus::Starting { .. }
        ));
    }

    #[test]
    fn staged_discovery_path_stays_next_to_canonical_discovery() {
        let canonical = public_mcp_discovery_path();
        let staged = staged_discovery_path(42);

        assert_ne!(canonical, staged);
        assert_eq!(canonical.parent(), staged.parent());
        assert_eq!(
            Some("public-mcp-42.staging.json"),
            staged.file_name().and_then(|name| name.to_str())
        );
    }

    #[test]
    fn publishing_discovery_keeps_legacy_installed_helpers_working() {
        use public_mcp::discovery::{
            DiscoveryDocument, PublicMcpMode, read_discovery, write_discovery,
        };
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("staged.json");
        let canonical = dir.path().join("navop/public-mcp.json");
        let legacy = dir.path().join("onetcli/public-mcp.json");
        let document = DiscoveryDocument::new(
            1,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 49152),
            "a".repeat(64),
            PublicMcpMode::Persistent,
        );
        write_discovery(&source, &document).unwrap();

        publish_discovery_documents(&source, &canonical, &legacy).unwrap();

        let current = read_discovery(&canonical).unwrap();
        let old = read_discovery(&legacy).unwrap();
        assert_eq!("navop", current.app);
        assert_eq!("onetcli", old.app);
        assert_eq!(current.port, old.port);
        assert_eq!(current.token, old.token);
    }

    #[test]
    fn removal_guard_keeps_discovery_owned_by_another_instance() {
        use public_mcp::discovery::{DiscoveryDocument, PublicMcpMode, write_discovery};
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        let dir = tempfile::tempdir().unwrap();
        let foreign = dir.path().join("foreign.json");
        let own = dir.path().join("own.json");
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 49152);
        let token = "a".repeat(64);
        write_discovery(
            &foreign,
            &DiscoveryDocument::new(
                std::process::id() + 1,
                addr,
                token.clone(),
                PublicMcpMode::Persistent,
            ),
        )
        .unwrap();
        write_discovery(
            &own,
            &DiscoveryDocument::new(std::process::id(), addr, token, PublicMcpMode::Persistent),
        )
        .unwrap();

        remove_own_discovery(&foreign);
        remove_own_discovery(&own);

        // 另一个实例（例如已安装版）发布的文档必须保留：删了它，对方的
        // MCP 客户端会全部报 discovery file is missing。
        assert!(foreign.exists());
        assert!(!own.exists());
    }

    #[test]
    fn acp_tool_modes_round_trip_to_mcp_permission_profiles() {
        assert_eq!(
            ToolExecutionMode::ReadOnly,
            tool_execution_mode_for_permission(PermissionMode::Deny)
        );
        assert_eq!(
            ToolExecutionMode::Manual,
            tool_execution_mode_for_permission(PermissionMode::Ask)
        );
        assert_eq!(
            ToolExecutionMode::Auto,
            tool_execution_mode_for_permission(PermissionMode::Allow)
        );

        assert_eq!(
            McpPermissionMode::Deny,
            mcp_permission_mode_for_tool_execution(ToolExecutionMode::ReadOnly)
        );
        assert_eq!(
            McpPermissionMode::Ask,
            mcp_permission_mode_for_tool_execution(ToolExecutionMode::Manual)
        );
        assert_eq!(
            McpPermissionMode::Allow,
            mcp_permission_mode_for_tool_execution(ToolExecutionMode::Auto)
        );
    }

    #[gpui::test]
    fn runtime_status_updates_notify_global_observers(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(GlobalPublicMcpRuntime {
                runtime: None,
                active_config: None,
                status: PublicMcpRuntimeStatus::Disabled,
                generation: 0,
                session_enabled: false,
                _settings_subscription: Subscription::new(|| {}),
            });
        });

        let notifications = Rc::new(Cell::new(0));
        let observer_notifications = notifications.clone();
        let _subscription = cx.update(|cx| {
            cx.observe_global::<GlobalPublicMcpRuntime>(move |_| {
                observer_notifications.set(observer_notifications.get() + 1);
            })
        });
        cx.run_until_parked();
        notifications.set(0);

        cx.update(|cx| {
            next_generation(cx);
        });
        cx.run_until_parked();

        assert_eq!(1, notifications.get());
    }
}
