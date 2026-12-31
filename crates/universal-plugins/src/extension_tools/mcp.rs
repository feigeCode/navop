use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tool_runtime::{ToolHandler, ToolRegistry};

use super::{ConnectionStore, ExtensionConnectionDraftOpener, handler::ExtensionToolHandler};
use crate::universal_plugins::UniversalPluginService;

pub fn extension_mcp_tool_source(
    service: UniversalPluginService,
    connections: Option<ConnectionStore>,
    disabled_extensions: BTreeSet<String>,
    session_opener: Option<Arc<dyn ExtensionConnectionDraftOpener>>,
) -> (impl Fn() -> ToolRegistry + Send + Sync, watch::Receiver<()>) {
    let changes = service.catalog_source().subscribe();
    let cache = Mutex::new(None::<(u64, ToolRegistry)>);
    let registry = move || {
        let mut cache = cache.lock().expect("extension MCP registry cache poisoned");
        let (revision, catalog) = service.catalog_source().snapshot();
        if let Some((cached_revision, registry)) = cache.as_ref()
            && *cached_revision == revision
        {
            return registry.clone();
        }
        let registry = catalog.map_or_else(ToolRegistry::default, |catalog| {
            extension_mcp_tool_registry(
                &service,
                &catalog,
                &connections,
                &disabled_extensions,
                &session_opener,
            )
        });
        *cache = Some((revision, registry.clone()));
        registry
    };
    (registry, changes)
}

fn extension_mcp_tool_registry(
    service: &UniversalPluginService,
    catalog: &extension_runtime::ExtensionRuntimeCatalog,
    connections: &Option<ConnectionStore>,
    disabled_extensions: &BTreeSet<String>,
    session_opener: &Option<Arc<dyn ExtensionConnectionDraftOpener>>,
) -> ToolRegistry {
    let mut handlers = BTreeMap::<String, Option<Arc<dyn ToolHandler>>>::new();
    for contribution in catalog.tools() {
        if one_core::tool_exposure::extension_tool_disabled(
            disabled_extensions,
            &contribution.extension_id,
            &contribution.id,
        ) {
            continue;
        }
        let Some(app) = catalog.shell_app(&contribution.extension_id) else {
            tracing::warn!(
                extension = %contribution.extension_id,
                tool = %contribution.id,
                "扩展工具没有 shellApp，跳过 MCP 暴露"
            );
            continue;
        };
        let tool_id =
            crate::extension_tools::public_tool_name(&contribution.extension_id, &contribution.id)
                .as_str()
                .to_string();
        match handlers.entry(tool_id.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(Some(Arc::new(ExtensionToolHandler::new(
                    service.clone(),
                    connections.clone(),
                    app.clone(),
                    contribution.clone(),
                    tool_id,
                    session_opener.clone(),
                ))));
            }
            Entry::Occupied(mut entry) => {
                tracing::warn!(tool_id, "扩展工具公开名冲突，跳过 MCP 暴露");
                entry.insert(None);
            }
        }
    }
    ToolRegistry::new(handlers.into_values().flatten().collect())
}
