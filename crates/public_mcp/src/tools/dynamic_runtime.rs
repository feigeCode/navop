use super::{
    PublicMcpToolContext, PublicMcpToolFuture, PublicMcpToolProvider, ToolRuntimeMcpProvider,
};
use rmcp::model::{JsonObject, Tool};
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tool_runtime::ToolRegistry;

pub struct DynamicToolRuntimeMcpProvider {
    registry: Box<dyn Fn() -> ToolRegistry + Send + Sync>,
    changes: watch::Receiver<()>,
}

impl DynamicToolRuntimeMcpProvider {
    pub fn new(
        registry: impl Fn() -> ToolRegistry + Send + Sync + 'static,
        changes: watch::Receiver<()>,
    ) -> Self {
        Self {
            registry: Box::new(registry),
            changes,
        }
    }

    fn current(&self) -> ToolRuntimeMcpProvider {
        ToolRuntimeMcpProvider::new((self.registry)())
    }
}

impl PublicMcpToolProvider for DynamicToolRuntimeMcpProvider {
    fn tools(&self) -> Vec<Tool> {
        self.current().tools()
    }

    fn subscribe_tool_changes(&self) -> Option<watch::Receiver<()>> {
        let mut changes = self.changes.clone();
        changes.mark_unchanged();
        Some(changes)
    }

    fn snapshot(&self) -> Option<Arc<dyn PublicMcpToolProvider>> {
        Some(Arc::new(self.current()))
    }

    fn call_tool(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
        context: PublicMcpToolContext,
    ) -> Option<PublicMcpToolFuture> {
        self.current().call_tool(name, arguments, context)
    }

    fn call_tool_with_cancellation(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
        context: PublicMcpToolContext,
        cancellation: CancellationToken,
    ) -> Option<PublicMcpToolFuture> {
        self.current()
            .call_tool_with_cancellation(name, arguments, context, cancellation)
    }
}
