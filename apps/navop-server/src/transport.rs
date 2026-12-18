use anyhow::{Context, Result, ensure};
use one_core::app_paths::AppPaths;
use public_mcp::{
    discovery::{PublicMcpMode, public_mcp_discovery_paths_in},
    permissions::PermissionMode,
    protocol::PublicMcpServer,
    runtime::PublicMcpRuntime,
    tools::{PublicMcpToolContext, PublicMcpToolRegistry},
};
use rmcp::ServiceExt;
use serde_json::json;

pub async fn stdio(registry: PublicMcpToolRegistry, mode: PermissionMode) -> Result<()> {
    let server = PublicMcpServer::with_tool_registry(registry, mode);
    let service = server
        .serve((tokio::io::stdin(), tokio::io::stdout()))
        .await?;
    service.waiting().await?;
    Ok(())
}

pub async fn serve(
    registry: PublicMcpToolRegistry,
    mode: PermissionMode,
    paths: &AppPaths,
) -> Result<()> {
    let directory = paths.data_dir().context("missing state directory")?;
    let (path, _) = public_mcp_discovery_paths_in(directory);
    let _runtime =
        PublicMcpRuntime::start_with_tool_registry(registry, PublicMcpMode::Persistent, mode, path)
            .await?;
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut termination = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = termination.recv() => (),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

pub async fn connection_tool(
    registry: PublicMcpToolRegistry,
    mode: PermissionMode,
    target: Option<&str>,
) -> Result<()> {
    let (name, args) = match target {
        Some(target) => ("connections.test", json!({"target": target})),
        None => ("connections.list", json!({})),
    };
    let context = PublicMcpToolContext {
        permission_mode: mode,
        approver: Default::default(),
    };
    let result = registry
        .call_tool(name, args.as_object().cloned(), context)
        .await?;
    let failed = result.is_error == Some(true)
        || result
            .structured_content
            .as_ref()
            .is_some_and(|value| value["ok"] == false);
    println!("{}", serde_json::to_string(&result)?);
    ensure!(!failed, "connection tool failed");
    Ok(())
}
