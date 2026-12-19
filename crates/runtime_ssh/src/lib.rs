mod jobs;
pub use jobs::Jobs;
pub mod ssh_config;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use one_core::storage::{
    ConnectionRepository, ConnectionType, StoredConnection, traits::Repository,
};
use public_mcp::command_store::CommandEntry;
use serde_json::{Value, json};
use ssh::{ChannelEvent, RusshClient, SshChannel, SshClient};
use std::{sync::Arc, time::Duration};
use tool_runtime::{
    ResourceCapability, ResourceKind, ToolAdapter, ToolAnnotations, ToolContext, ToolDescriptor,
    ToolError, ToolFuture, ToolHandler, ToolMode, ToolRegistry, ToolResult, ToolTargetSpec,
};

pub fn registry(repo: Arc<ConnectionRepository>, output_limit: usize) -> ToolRegistry {
    registry_with_limits(repo, (output_limit, 8, Duration::from_secs(60)))
}

pub fn registry_with_limits(
    repo: Arc<ConnectionRepository>,
    limits: (usize, usize, Duration),
) -> ToolRegistry {
    registry_with_limits_and_jobs(repo, limits, jobs::Jobs::new(limits.1))
}

pub fn registry_with_limits_and_jobs(
    repo: Arc<ConnectionRepository>,
    limits: (usize, usize, Duration),
    jobs: jobs::Jobs,
) -> ToolRegistry {
    let mut handlers = jobs.handlers();
    handlers.push(Arc::new(Exec {
        repo,
        jobs,
        output_limit: limits.0,
    }));
    ToolRegistry::new(handlers)
}

#[derive(Clone)]
struct Exec {
    repo: Arc<ConnectionRepository>,
    jobs: jobs::Jobs,
    output_limit: usize,
}

impl ToolHandler for Exec {
    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor {
            id: "ssh.exec".into(),
            title: "Execute SSH command".into(),
            description: "Run a non-interactive command on a saved SSH connection. Foreground returns exit_code. A timeout or background mode returns command_id for ssh.command.poll/output/cancel. No PTY or interactive stdin.".into(),
            input_schema: json!({
                "type":"object", "additionalProperties": false,
                "properties": {
                    "connection":{"type":"string"}, "command":{"type":"string","minLength":1},
                    "mode":{"type":"string","enum":["foreground", "background"]},
                    "cwd":{"type":"string"},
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
        let jobs = self.jobs.clone();
        Box::pin(async move {
            let result = tokio::select! {
                _ = context.cancellation.cancelled() => Err(anyhow::anyhow!("SSH cancelled")),
                result = execute(&repo, input, limit, jobs) => result,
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
    cwd: Option<String>,
}

async fn execute(
    repo: &ConnectionRepository,
    input: Value,
    limit: usize,
    jobs: jobs::Jobs,
) -> Result<ToolResult> {
    let request: Request = serde_json::from_value(input)?;
    ensure!(!request.command.trim().is_empty(), "empty SSH command");
    let background = request.mode.as_deref().unwrap_or("foreground") == "background";
    ensure!(
        background || request.mode.as_deref().unwrap_or("foreground") == "foreground",
        "invalid execution mode"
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
    let run = Run {
        connection: resolved,
        command: request.command,
        cwd: request.cwd,
        limit,
    };
    if background {
        return jobs.start(run, Duration::from_millis(timeout));
    }
    let started = std::time::Instant::now();
    match tokio::time::timeout(Duration::from_millis(timeout), run.clone().execute(None)).await {
        Ok(result) => result,
        Err(_) => jobs.start(run, Duration::from_secs(3600)).map(|result| {
            let mut data = result.structured_content;
            data["status"] = json!("running");
            data["duration_ms"] = json!(started.elapsed().as_millis());
            data["timed_out"] = json!(true);
            ToolResult::structured(data)
        }),
    }
}

#[derive(Clone)]
struct Run {
    connection: StoredConnection,
    command: String,
    cwd: Option<String>,
    limit: usize,
}

impl Run {
    async fn start(&self) -> Result<(RusshClient, String)> {
        let client = RusshClient::connect(ssh_config::shell_config(&self.connection)?).await?;
        let command = match self
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            Some(dir) => format!("cd -- {} && {}", shell_quote(dir)?, self.command),
            None => self.command.clone(),
        };
        Ok((client, command))
    }

    async fn execute(self, entry: Option<&CommandEntry>) -> Result<ToolResult> {
        let (mut client, command) = self.start().await?;
        let mut channel = client.open_channel().await?;
        let result = collect(&mut channel, &command, self.limit, entry).await;
        let _ = channel.close().await;
        let _ = client.disconnect().await;
        result
    }
}

fn shell_quote(path: &str) -> Result<String> {
    ensure!(!path.contains('\0'), "invalid cwd");
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

async fn collect(
    channel: &mut impl SshChannel,
    command: &str,
    limit: usize,
    entry: Option<&CommandEntry>,
) -> Result<ToolResult> {
    channel.exec(command).await?;
    channel.eof().await?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut exit_code = None;
    while let Some(event) = channel.recv().await {
        match event {
            ChannelEvent::Data(data) => jobs::emit(entry, data, &mut stdout, false),
            ChannelEvent::ExtendedData { data, .. } => jobs::emit(entry, data, &mut stderr, true),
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
