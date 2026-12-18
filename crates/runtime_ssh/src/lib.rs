pub mod ssh_config;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use one_core::storage::{
    ConnectionRepository, ConnectionType, StoredConnection, traits::Repository,
};
use serde_json::{Value, json};
use ssh::{ChannelEvent, RusshClient, SshChannel, SshClient};
use std::{sync::Arc, time::Duration};
use tool_runtime::{
    ResourceCapability, ResourceKind, ToolAdapter, ToolAnnotations, ToolContext, ToolDescriptor,
    ToolError, ToolFuture, ToolHandler, ToolMode, ToolRegistry, ToolResult, ToolTargetSpec,
};

pub fn registry(repo: Arc<ConnectionRepository>, output_limit: usize) -> ToolRegistry {
    ToolRegistry::new(vec![Arc::new(Exec { repo, output_limit })])
}

struct Exec {
    repo: Arc<ConnectionRepository>,
    output_limit: usize,
}

impl ToolHandler for Exec {
    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor {
            id: "ssh.exec".into(),
            title: "Execute SSH command".into(),
            description: "Run a foreground command on a saved SSH connection. No PTY or interactive stdin. Returns stdout, stderr and exit_code.".into(),
            input_schema: json!({
                "type":"object", "additionalProperties": false,
                "properties": {
                    "connection":{"type":"string"}, "command":{"type":"string","minLength":1},
                    "mode":{"type":"string","enum":["foreground"]},
                    "timeout_ms":{"type":"integer","minimum":1,"maximum":3600000}
                }, "required":["connection", "command"]
            }),
            output_schema: json!({"type":"object"}),
            permissions: vec![],
            mode: ToolMode::Deterministic,
            adapters: vec![ToolAdapter::Mcp],
            annotations: ToolAnnotations::mutating("Execute SSH command"),
        }
    }

    fn target_spec(&self) -> ToolTargetSpec {
        ToolTargetSpec::required_with_capabilities(
            vec![ResourceKind::Ssh],
            vec![ResourceCapability::RemoteExec],
        )
    }

    fn call(&self, input: Value, context: ToolContext) -> ToolFuture {
        let repo = self.repo.clone();
        let limit = self.output_limit;
        Box::pin(async move {
            let result = tokio::select! {
                _ = context.cancellation.cancelled() => Err(anyhow::anyhow!("SSH cancelled")),
                result = execute(&repo, input, limit) => result,
            };
            result.map_err(|error| ToolError::Failed {
                message: error.to_string(),
            })
        })
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    connection: String,
    command: String,
    mode: Option<String>,
    timeout_ms: Option<u64>,
}

async fn execute(repo: &ConnectionRepository, input: Value, limit: usize) -> Result<ToolResult> {
    let request: Request = serde_json::from_value(input)?;
    ensure!(!request.command.trim().is_empty(), "empty SSH command");
    ensure!(
        request.mode.as_deref().unwrap_or("foreground") == "foreground",
        "only foreground SSH execution is supported"
    );
    let timeout = request.timeout_ms.unwrap_or(60_000);
    ensure!((1..=3_600_000).contains(&timeout), "invalid SSH timeout");
    let stored = repo
        .get(request.connection.parse()?)?
        .context("unknown SSH connection")?;
    ensure!(
        stored.connection_type == ConnectionType::SshSftp,
        "expected an SSH connection"
    );
    let resolved = repo.resolve_runtime_connection(&stored)?;
    tokio::time::timeout(
        Duration::from_millis(timeout),
        run(&resolved, &request.command, limit),
    )
    .await
    .context("SSH timeout; remote completion unknown")?
}

async fn run(connection: &StoredConnection, command: &str, limit: usize) -> Result<ToolResult> {
    let mut client = RusshClient::connect(ssh_config::shell_config(connection)?).await?;
    let mut channel = client.open_channel().await?;
    let result = collect(&mut channel, command, limit).await;
    let _ = channel.close().await;
    let _ = client.disconnect().await;
    result
}

async fn collect(channel: &mut impl SshChannel, command: &str, limit: usize) -> Result<ToolResult> {
    channel.exec(command).await?;
    channel.eof().await?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut exit_code = None;
    while let Some(event) = channel.recv().await {
        match event {
            ChannelEvent::Data(data) => stdout.extend(data),
            ChannelEvent::ExtendedData { data, .. } => stderr.extend(data),
            ChannelEvent::ExitStatus(code) => exit_code = Some(code),
            ChannelEvent::ExitSignal { signal_name, .. } => {
                bail!("SSH command terminated: {signal_name}")
            }
            ChannelEvent::Eof => continue,
            ChannelEvent::Close => break,
        }
        ensure!(
            stdout.len() + stderr.len() <= limit,
            "SSH output limit exceeded"
        );
    }
    let code = exit_code.context("SSH closed without exit status")?;
    Ok(ToolResult::structured(json!({
        "stdout": String::from_utf8_lossy(&stdout),
        "stderr": String::from_utf8_lossy(&stderr),
        "exit_code": code,
        "status": "exited"
    })))
}
