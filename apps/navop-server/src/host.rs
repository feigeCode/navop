#[cfg(test)]
mod tests;

use crate::config::Config;
use anyhow::Result;
use navop_runtime::{connections, database_tools, redis_tools, sftp_tools};
use one_core::storage::{
    ConnectionRepository, ConnectionType, DatabaseType, StoredConnection, traits::Repository,
};
use public_mcp::tools::{
    DynamicToolRuntimeMcpProvider, PublicMcpToolContext, PublicMcpToolFuture,
    PublicMcpToolProvider, PublicMcpToolRegistry, ToolRuntimeMcpProvider,
};
use rmcp::{
    ErrorData as McpError,
    model::{JsonObject, Tool},
};
use serde_json::Value;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;
use tool_runtime::{
    AiAccessLevel, ResourceCapability as Cap, ResourceKind as Kind, ResourcePool, ResourceRef,
    RuntimeToolDescriptor, ToolAccessGuard, ToolError, ToolRegistry,
};

pub struct ExtensionToolSource {
    pub registry: Box<dyn Fn() -> ToolRegistry + Send + Sync>,
    pub changes: watch::Receiver<()>,
}

pub fn registry(
    repo: Arc<ConnectionRepository>,
    config: Arc<Config>,
    extensions: Option<ExtensionToolSource>,
) -> Result<PublicMcpToolRegistry> {
    let ssh = config
        .tools
        .ssh
        .then(|| runtime_ssh::Jobs::new(config.limits.max_concurrent_requests));
    let mut tools = vec![connections::saved_connection_registry(repo.clone())];
    if config.tools.database {
        tools.push(database_tools::database_tool_registry(repo.clone()));
    }
    if config.tools.redis {
        tools.push(redis_tools::redis_tool_registry(repo.clone()));
    }
    if config.tools.mongo {
        tools.push(runtime_mongo::registry(repo.clone()));
    }
    if config.tools.sftp {
        tools.push(sftp_tools::staged_file_registry(repo.clone()));
    }
    if let Some(jobs) = &ssh {
        tools.push(runtime_ssh::registry_with_limits_and_jobs(
            repo.clone(),
            (
                config.limits.max_output_bytes,
                config.limits.max_concurrent_requests,
                Duration::from_secs(config.limits.timeout_seconds),
            ),
            jobs.clone(),
        ));
    }
    let guard = Arc::new(Guard {
        repo: repo.clone(),
        config: config.clone(),
        ssh: ssh.clone(),
    });
    let tools = ToolRegistry::merge(tools)?.with_access_guard(guard.clone());
    let pool_config = config.clone();
    let provider =
        ToolRuntimeMcpProvider::new(tools).with_resource_pool_provider(Arc::new(move || {
            // None disables target validation in the adapter. A failed lookup must yield an empty pool.
            Some(pool(&repo, &pool_config).unwrap_or_default())
        }));
    let slots = Arc::new(Semaphore::new(config.limits.max_concurrent_requests));
    let mut providers: Vec<Arc<dyn PublicMcpToolProvider>> = vec![Arc::new(Bounded::new(
        provider,
        slots.clone(),
        config.clone(),
    ))];
    if let Some(source) = extensions {
        let registry = source.registry;
        let dynamic = DynamicToolRuntimeMcpProvider::new(
            move || registry().with_access_guard(guard.clone()),
            source.changes,
        );
        providers.push(Arc::new(Bounded::new(dynamic, slots, config)));
    }
    Ok(PublicMcpToolRegistry::try_new(providers)?)
}

fn pool(repo: &ConnectionRepository, config: &Config) -> Result<ResourcePool> {
    let mut pool = ResourcePool::new();
    for connection in repo.list()? {
        if connection.ai_access_level == AiAccessLevel::Denied {
            continue;
        }
        let Some(id) = connection.id else { continue };
        let Some((kind, caps)) = capabilities(&connection, config) else {
            continue;
        };
        let mut resource = ResourceRef::new(id.to_string(), kind, connection.name);
        for cap in connection.ai_access_level.narrow_capabilities(&caps) {
            resource = resource.with_capability(cap);
        }
        pool = pool.with_resource(resource.with_capability(Cap::ManageConnection));
    }
    Ok(pool)
}

fn capabilities(connection: &StoredConnection, config: &Config) -> Option<(Kind, Vec<Cap>)> {
    let tools = &config.tools;
    match connection.connection_type {
        ConnectionType::Database if tools.database => {
            let kind = match connection.to_db_connection().ok()?.database_type {
                DatabaseType::MySQL => Kind::Mysql,
                DatabaseType::PostgreSQL => Kind::Postgres,
                DatabaseType::SQLite => Kind::Sqlite,
                other => Kind::Other(other.storage_key().to_string()),
            };
            Some((kind, vec![Cap::DatabaseQuery, Cap::DatabaseExecute]))
        }
        ConnectionType::MongoDB if tools.mongo => {
            Some((Kind::Mongo, vec![Cap::Query, Cap::Execute]))
        }
        ConnectionType::Redis if tools.redis => Some((Kind::Redis, vec![Cap::Query, Cap::Execute])),
        ConnectionType::SshSftp if tools.sftp || tools.ssh => {
            let mut caps = Vec::new();
            if tools.sftp {
                caps.extend([Cap::List, Cap::ReadFile, Cap::WriteFile]);
            }
            if tools.ssh {
                caps.push(Cap::RemoteExec);
            }
            Some((Kind::Ssh, caps))
        }
        _ => None,
    }
}

struct Guard {
    repo: Arc<ConnectionRepository>,
    config: Arc<Config>,
    ssh: Option<runtime_ssh::Jobs>,
}

impl ToolAccessGuard for Guard {
    fn authorize(&self, tool: &RuntimeToolDescriptor, input: &Value) -> Result<(), ToolError> {
        let name = tool.id.as_str();
        if name.starts_with("ssh.command.") {
            let id = input["command_id"]
                .as_str()
                .ok_or_else(|| ToolError::Failed {
                    message: "missing command_id".into(),
                })?;
            let owner = self
                .ssh
                .as_ref()
                .and_then(|jobs| jobs.connection_id(id))
                .ok_or_else(|| ToolError::Failed {
                    message: "unknown command".into(),
                })?;
            let level = self
                .repo
                .ai_access_level(owner)
                .map_err(|_| ToolError::Failed {
                    message: "permission denied".into(),
                })?;
            if level == AiAccessLevel::Denied {
                return Err(ToolError::Failed {
                    message: "permission denied".into(),
                });
            }
            return Ok(());
        }
        if matches!(name, "connections.list" | "mongo.list_connections") {
            return Ok(());
        }
        let denied = || ToolError::Failed {
            message: "permission denied by server or connection policy".into(),
        };
        if name.starts_with("ext_") {
            // Extension connection permissions are checked again by the extension handler.
            return if tool.annotations.read_only || self.config.writable(name) {
                Ok(())
            } else {
                Err(denied())
            };
        }
        let field = if name.starts_with("mongo.") {
            "connection_id"
        } else {
            "connection"
        };
        let id = input[field]
            .as_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(denied)?;
        let level = self.repo.ai_access_level(id).map_err(|_| denied())?;
        if !level.permits(&tool.annotations)
            || (!tool.annotations.read_only && !self.config.writable(name))
        {
            return Err(denied());
        }
        match name {
            "db.exec" if input.get("file").is_some() => return Err(denied()),
            "sftp.upload" | "sftp.download" => {
                let root = self.config.transfer_dir.as_deref().ok_or_else(denied)?;
                let path = Path::new(input["local_path"].as_str().ok_or_else(denied)?);
                if !transfer_allowed(root, path, name == "sftp.download") {
                    return Err(denied());
                }
            }
            "sftp.read"
                if input["max_bytes"]
                    .as_u64()
                    .is_some_and(|n| n > self.config.limits.max_output_bytes as u64) =>
            {
                return Err(denied());
            }
            _ => (),
        }
        Ok(())
    }
}

// Limit transfers to individual files directly inside a dedicated staging directory.
fn transfer_allowed(root: &Path, path: &Path, download: bool) -> bool {
    if path.parent() != Some(root) || path.file_name().is_none() {
        return false;
    }
    match path.symlink_metadata() {
        Ok(meta) => meta.is_file(),
        Err(error) => download && error.kind() == std::io::ErrorKind::NotFound,
    }
}

struct Bounded {
    provider: Arc<dyn PublicMcpToolProvider>,
    slots: Arc<Semaphore>,
    config: Arc<Config>,
}

impl Bounded {
    fn new(
        provider: impl PublicMcpToolProvider,
        slots: Arc<Semaphore>,
        config: Arc<Config>,
    ) -> Self {
        Self {
            provider: Arc::new(provider),
            slots,
            config,
        }
    }
}

impl PublicMcpToolProvider for Bounded {
    fn tools(&self) -> Vec<Tool> {
        self.provider.tools()
    }

    fn subscribe_tool_changes(&self) -> Option<watch::Receiver<()>> {
        self.provider.subscribe_tool_changes()
    }

    fn snapshot(&self) -> Option<Arc<dyn PublicMcpToolProvider>> {
        let provider = self
            .provider
            .snapshot()
            .unwrap_or_else(|| self.provider.clone());
        Some(Arc::new(Self {
            provider,
            slots: self.slots.clone(),
            config: self.config.clone(),
        }))
    }

    fn call_tool(
        &self,
        name: &str,
        args: Option<JsonObject>,
        context: PublicMcpToolContext,
    ) -> Option<PublicMcpToolFuture> {
        self.call_tool_with_cancellation(name, args, context, CancellationToken::new())
    }

    fn call_tool_with_cancellation(
        &self,
        name: &str,
        args: Option<JsonObject>,
        context: PublicMcpToolContext,
        cancel: CancellationToken,
    ) -> Option<PublicMcpToolFuture> {
        let child = cancel.child_token();
        let future =
            self.provider
                .call_tool_with_cancellation(name, args, context, child.clone())?;
        let permit = self.slots.clone().try_acquire_owned();
        let config = self.config.clone();
        Some(Box::pin(async move {
            let _permit = permit.map_err(|_| McpError::internal_error("server busy", None))?;
            let timeout = Duration::from_secs(config.limits.timeout_seconds);
            let _cancel_guard = child.clone().drop_guard();
            let result = tokio::select! {
                _ = cancel.cancelled() => return Err(McpError::internal_error("cancelled", None)),
                result = tokio::time::timeout(timeout, future) => result.map_err(|_| McpError::internal_error("tool timeout", None))??,
            };
            if serde_json::to_vec(&result)
                .map_or(true, |data| data.len() > config.limits.max_output_bytes)
            {
                return Err(McpError::internal_error(
                    "response exceeds server output limit",
                    None,
                ));
            }
            Ok(result)
        }))
    }
}
