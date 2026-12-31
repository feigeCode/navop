use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use extension_runtime::{ExtensionRuntimeCatalog, GlobalExtensionRuntimeCatalog};
use notify::{RecursiveMode, Watcher};
use one_core::storage::ConnectionRepository;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use universal_plugins::UniversalPluginService;
use universal_plugins::extension_tools::{
    ConnectionStore, RepositoryConnectionSource, extension_mcp_tool_source,
};

use crate::host::ExtensionToolSource;

const RELOAD_DEBOUNCE: Duration = Duration::from_millis(250);

pub struct ExtensionRuntime {
    repo: Arc<ConnectionRepository>,
    service: UniversalPluginService,
    watcher: Option<notify::RecommendedWatcher>,
    reload_task: Option<JoinHandle<()>>,
    shutdown: CancellationToken,
}

impl ExtensionRuntime {
    pub fn start(repo: Arc<ConnectionRepository>, config_dir: &Path) -> Result<Self> {
        let config_dir = config_dir
            .canonicalize()
            .unwrap_or_else(|_| config_dir.to_path_buf());
        let catalog = GlobalExtensionRuntimeCatalog::default();
        let composite_root = composite_root(&config_dir);
        catalog.replace(ExtensionRuntimeCatalog::from_installed_composite_root(
            &composite_root,
        )?);
        let service = UniversalPluginService::new_headless(catalog.clone(), Some(repo.clone()));
        service.start_monitor()?;
        let shutdown = CancellationToken::new();
        let (watcher, reload_task) = match watch_catalog(
            service.clone(),
            &config_dir,
            composite_root,
            shutdown.clone(),
        ) {
            Ok(parts) => (Some(parts.0), Some(parts.1)),
            Err(error) => {
                tracing::warn!(%error, "extension catalog watcher unavailable; hot reload disabled");
                (None, None)
            }
        };
        Ok(Self {
            repo,
            service,
            watcher,
            reload_task,
            shutdown,
        })
    }

    pub fn tool_source(&self) -> ExtensionToolSource {
        let connections =
            Some(Arc::new(RepositoryConnectionSource::new(self.repo.clone())) as ConnectionStore);
        let (registry, changes) =
            extension_mcp_tool_source(self.service.clone(), connections, BTreeSet::new(), None);
        ExtensionToolSource {
            registry: Box::new(registry),
            changes,
        }
    }

    pub async fn shutdown(&mut self) {
        self.shutdown.cancel();
        self.watcher.take();
        if let Some(task) = self.reload_task.take() {
            let _ = task.await;
        }
        self.service.shutdown().await;
    }
}

impl Drop for ExtensionRuntime {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = &self.reload_task {
            task.abort();
        }
    }
}

fn composite_root(config_dir: &Path) -> PathBuf {
    config_dir.join("extensions/composite")
}

fn watch_catalog(
    service: UniversalPluginService,
    config_dir: &Path,
    composite_root: PathBuf,
    shutdown: CancellationToken,
) -> Result<(notify::RecommendedWatcher, JoinHandle<()>)> {
    let (events, receiver) = mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |event| {
        let _ = events.send(event);
    })?;
    watcher.watch(config_dir, RecursiveMode::Recursive)?;
    let task = tokio::spawn(reload_on_changes(
        service,
        composite_root,
        receiver,
        shutdown,
    ));
    Ok((watcher, task))
}

async fn reload_on_changes(
    service: UniversalPluginService,
    composite_root: PathBuf,
    mut events: mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
    shutdown: CancellationToken,
) {
    let mut affected = BTreeSet::new();
    loop {
        let event = tokio::select! {
            _ = shutdown.cancelled() => break,
            event = events.recv() => event,
        };
        if !record_event(event, &composite_root, &mut affected) {
            break;
        }
        if affected.is_empty() {
            continue;
        }
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = tokio::time::sleep(RELOAD_DEBOUNCE) => {}
        }
        while let Ok(event) = events.try_recv() {
            record_event(Some(event), &composite_root, &mut affected);
        }
        match ExtensionRuntimeCatalog::from_installed_composite_root(&composite_root) {
            Ok(next) => service.replace_catalog(next, &affected).await,
            Err(error) => tracing::warn!(%error, "failed to reload extension catalog"),
        }
        affected.clear();
    }
}

fn record_event(
    event: Option<notify::Result<notify::Event>>,
    composite_root: &Path,
    affected: &mut BTreeSet<PathBuf>,
) -> bool {
    match event {
        Some(Ok(event)) => {
            affected.extend(affected_roots(&event, composite_root));
            true
        }
        Some(Err(error)) => {
            tracing::warn!(%error, "extension catalog watch event failed");
            true
        }
        None => false,
    }
}

fn affected_roots(event: &notify::Event, composite_root: &Path) -> Vec<PathBuf> {
    event
        .paths
        .iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(composite_root).ok()?;
            Some(relative.components().next().map_or_else(
                || composite_root.to_path_buf(),
                |directory| composite_root.join(directory.as_os_str()),
            ))
        })
        .collect()
}
