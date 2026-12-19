use gpui::App;
use mongodb_view::GlobalMongoState;
use public_mcp::tools::{
    MongoConnectionSnapshot, MongoConnectionSnapshotProvider, MongoOperation,
    MongoOperationProvider, MongoToolProvider,
};
use serde_json::Value;
use std::sync::Arc;
use tool_runtime::{ToolError, ToolHandler};

pub fn mongo_tool_handlers(cx: &App) -> Vec<Arc<dyn ToolHandler>> {
    match cx.try_global::<GlobalMongoState>().cloned() {
        Some(state) => MongoToolProvider::handlers(Arc::new(MongoRuntimeAdapter { state })),
        None => {
            tracing::warn!(
                "Public MCP MongoDB toolset enabled before MongoDB state is initialized"
            );
            MongoToolProvider::empty()
        }
    }
}

struct MongoRuntimeAdapter {
    state: GlobalMongoState,
}

impl MongoConnectionSnapshotProvider for MongoRuntimeAdapter {
    fn list_connections(&self) -> Vec<MongoConnectionSnapshot> {
        self.state
            .connection_ids()
            .into_iter()
            .map(|connection_id| MongoConnectionSnapshot { connection_id })
            .collect()
    }
}

impl MongoOperationProvider for MongoRuntimeAdapter {
    fn execute(
        &self,
        operation: MongoOperation,
        connection_id: &str,
        input: Value,
    ) -> tool_runtime::ToolFuture {
        let state = self.state.clone();
        let connection_id = connection_id.to_string();
        Box::pin(async move {
            let connection =
                state
                    .get_connection(&connection_id)
                    .ok_or_else(|| ToolError::Failed {
                        message: format!("unknown MongoDB connection: {connection_id}"),
                    })?;
            let guard = connection.read().await;
            runtime_mongo::execute(guard.as_ref(), operation, input).await
        })
    }
}
