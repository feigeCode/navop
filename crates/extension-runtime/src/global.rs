use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU64, Ordering},
};

#[cfg(feature = "wasm-components")]
use futures::FutureExt;
#[cfg(feature = "desktop")]
use gpui::BorrowAppContext;
use tokio::sync::watch;

use super::catalog::ExtensionRuntimeCatalog;
use crate::extension::manifest::Manifest;

/// 应用层在 catalog 发布后刷新依赖扩展列表的动态快捷键。
#[cfg(feature = "desktop")]
static EXTENSION_CATALOG_REFRESH_LISTENER: std::sync::OnceLock<fn(&mut gpui::App)> =
    std::sync::OnceLock::new();

#[cfg(feature = "desktop")]
pub fn set_extension_catalog_refresh_listener(listener: fn(&mut gpui::App)) {
    if EXTENSION_CATALOG_REFRESH_LISTENER.set(listener).is_err() {
        debug_assert!(false, "扩展 catalog 刷新监听器只能注册一次");
    }
}

#[cfg(feature = "desktop")]
pub fn notify_extension_catalog_refreshed(cx: &mut gpui::App) {
    if let Some(listener) = EXTENSION_CATALOG_REFRESH_LISTENER.get() {
        listener(cx);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevelopmentManifestFailure {
    pub extension_id: String,
    pub root: std::path::PathBuf,
    pub error: String,
}

#[derive(Debug, Default)]
pub struct DevelopmentCatalogReport {
    pub failures: Vec<DevelopmentManifestFailure>,
}

#[derive(Clone, Default)]
pub struct GlobalExtensionRuntimeCatalog {
    catalog: Arc<RwLock<Option<Arc<ExtensionRuntimeCatalog>>>>,
    revision: Arc<AtomicU64>,
    changes: Arc<watch::Sender<()>>,
    /// Session-only contributions, retained when installed extensions refresh.
    development_manifests: Vec<Manifest>,
}

#[cfg(feature = "desktop")]
impl gpui::Global for GlobalExtensionRuntimeCatalog {}

impl GlobalExtensionRuntimeCatalog {
    /// Replaces session-only development contributions. Invalid development
    /// manifests are rejected individually without disturbing valid entries.
    pub fn set_development_manifests(
        &mut self,
        manifests: Vec<Manifest>,
    ) -> anyhow::Result<DevelopmentCatalogReport> {
        let installed = load_installed_manifests()?;
        let (catalog, accepted, report) = build_catalog_with_development(installed, &manifests)?;
        self.development_manifests = accepted;
        self.publish(catalog);
        Ok(report)
    }

    pub fn refresh(&self) -> anyhow::Result<()> {
        self.refresh_installed(load_installed_manifests()?)
    }

    /// Reloads installed composite extensions from an explicit profile directory.
    pub fn refresh_composite_root(&self, root: &std::path::Path) -> anyhow::Result<()> {
        let installed = crate::registration::load_installed_composite_manifests(root)?;
        self.refresh_installed(installed)
    }

    fn refresh_installed(&self, installed: Vec<Manifest>) -> anyhow::Result<()> {
        let (catalog, _, report) =
            build_catalog_with_development(installed, &self.development_manifests)?;
        for failure in report.failures {
            tracing::warn!(
                extension_id = %failure.extension_id,
                root = %failure.root.display(),
                error = %failure.error,
                "development extension omitted while refreshing catalog"
            );
        }
        self.publish(catalog);
        Ok(())
    }

    fn publish(&self, catalog: ExtensionRuntimeCatalog) {
        let catalog = Arc::new(catalog);
        #[cfg(feature = "wasm-components")]
        install_html_preview_transform_provider(catalog.clone());
        self.replace_arc(catalog);
    }

    pub fn snapshot(&self) -> (u64, Option<Arc<ExtensionRuntimeCatalog>>) {
        loop {
            let before = self.revision.load(Ordering::Acquire);
            let catalog = self.catalog.read().ok().and_then(|catalog| catalog.clone());
            let after = self.revision.load(Ordering::Acquire);
            if before == after {
                return (after, catalog);
            }
        }
    }

    pub fn get(&self) -> Option<Arc<ExtensionRuntimeCatalog>> {
        self.catalog.read().ok()?.clone()
    }

    pub fn replace(&self, catalog: ExtensionRuntimeCatalog) {
        self.replace_arc(Arc::new(catalog));
    }

    pub fn replace_arc(&self, catalog: Arc<ExtensionRuntimeCatalog>) {
        if let Ok(mut guard) = self.catalog.write() {
            *guard = Some(catalog);
            self.revision.fetch_add(1, Ordering::Release);
            drop(guard);
            self.changes.send_replace(());
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.catalog.write() {
            *guard = None;
            self.revision.fetch_add(1, Ordering::Release);
            drop(guard);
            self.changes.send_replace(());
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }
}

fn load_installed_manifests() -> anyhow::Result<Vec<Manifest>> {
    let Some(root) = crate::extension::extensions_root() else {
        return Ok(Vec::new());
    };
    let root = root.join(crate::extension::ExtensionKind::Composite.dir_name());
    Ok(crate::registration::load_installed_composite_manifests(
        &root,
    )?)
}

fn build_catalog_with_development(
    installed: Vec<Manifest>,
    development: &[Manifest],
) -> anyhow::Result<(
    ExtensionRuntimeCatalog,
    Vec<Manifest>,
    DevelopmentCatalogReport,
)> {
    let mut accepted = Vec::new();
    // 逐个吸收已安装扩展：单个扩展不合法(如 manifest 校验失败)只跳过该扩展，
    // 不能让整个 catalog 加载失败而拖垮所有扩展。
    let mut accepted_installed: Vec<Manifest> = Vec::new();
    let mut catalog = ExtensionRuntimeCatalog::empty();
    for manifest in installed {
        let mut candidate = accepted_installed.clone();
        candidate.push(manifest.clone());
        match ExtensionRuntimeCatalog::from_manifests(candidate) {
            Ok(next) => {
                accepted_installed.push(manifest);
                catalog = next;
            }
            Err(error) => tracing::warn!(
                extension_id = %manifest.id,
                root = %manifest.manifest_dir.display(),
                error = %error,
                "installed extension omitted while building catalog"
            ),
        }
    }
    let mut report = DevelopmentCatalogReport::default();
    for manifest in development {
        let mut candidate = accepted_installed.clone();
        candidate.extend(accepted.iter().cloned());
        candidate.push(manifest.clone());
        match ExtensionRuntimeCatalog::from_manifests(candidate) {
            Ok(next) => {
                accepted.push(manifest.clone());
                catalog = next;
            }
            Err(error) => report.failures.push(DevelopmentManifestFailure {
                extension_id: manifest.id.clone(),
                root: manifest.manifest_dir.clone(),
                error: error.to_string(),
            }),
        }
    }
    Ok((catalog, accepted, report))
}

/// 读取当前全局 runtime catalog(未初始化时 None)。
#[cfg(feature = "desktop")]
pub fn global_catalog(cx: &gpui::App) -> Option<Arc<ExtensionRuntimeCatalog>> {
    cx.try_global::<GlobalExtensionRuntimeCatalog>()
        .and_then(|global| global.get())
}

#[cfg(feature = "desktop")]
pub fn refresh_global_runtime_catalog(cx: &mut gpui::App) {
    cx.update_default_global::<GlobalExtensionRuntimeCatalog, _>(|global, _| {
        if let Err(err) = global.refresh() {
            tracing::warn!("加载扩展运行时 catalog 失败: {err:?}");
        }
    });
    notify_extension_catalog_refreshed(cx);
}

#[cfg(feature = "wasm-components")]
fn install_html_preview_transform_provider(catalog: Arc<ExtensionRuntimeCatalog>) {
    html_preview::set_html_preview_transform_provider(move |language, html| {
        let catalog = catalog.clone();
        async move {
            catalog
                .transform_html_preview(&language, &html)
                .await
                .map_err(|error| error.to_string())
        }
        .boxed()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extension::manifest::{
        ApiVersions, ContributesManifest, Engines, RuntimeSection, ShellAppContrib, ShellHostModule,
    };

    fn development_manifest(id: &str, root: &str) -> Manifest {
        Manifest {
            schema_version: 1,
            id: id.into(),
            name: id.into(),
            version: "0.1.0".into(),
            publisher: String::new(),
            license: String::new(),
            homepage: String::new(),
            repository: String::new(),
            icon: String::new(),
            description_i18n: String::new(),
            description: String::new(),
            categories: Vec::new(),
            keywords: Vec::new(),
            engines: Engines {
                onetcli: ">=0.1.0".into(),
                nsh: "0.3.0".into(),
            },
            api: ApiVersions::default(),
            activation: Vec::new(),
            permissions: vec!["shell:exec".into()],
            runtime: RuntimeSection::default(),
            contributes: ContributesManifest {
                shell_app: Some(ShellAppContrib {
                    title: Some(id.into()),
                    description: None,
                    icon: None,
                    entry: "ui/tool.js".into(),
                    backends: Default::default(),
                    modules: vec![ShellHostModule::Log],
                    category: Some("test".into()),
                    keywords: None,
                }),
                ..Default::default()
            },
            manifest_dir: root.into(),
        }
    }

    #[test]
    fn invalid_development_manifest_does_not_remove_valid_apps() {
        let valid = development_manifest("dev.valid", "/tmp/valid");
        let mut invalid = development_manifest("dev.invalid", "/tmp/invalid");
        // `shellApp.category` is optional (only validated when present), so make
        // the development manifest genuinely invalid instead: an app with an
        // undeclared IPC runtime backend is rejected by `validate_backends`.
        invalid
            .contributes
            .shell_app
            .as_mut()
            .expect("shellApp")
            .backends
            .insert("search".into(), "missing".into());

        let (catalog, accepted, report) =
            build_catalog_with_development(Vec::new(), &[valid, invalid]).unwrap();

        assert!(catalog.shell_app("dev.valid").is_some());
        assert!(catalog.shell_app("dev.invalid").is_none());
        assert_eq!(accepted.len(), 1);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(
            report.failures[0].root,
            std::path::PathBuf::from("/tmp/invalid")
        );
    }

    #[test]
    fn development_apps_are_rebuilt_with_installed_apps() {
        let installed = development_manifest("installed.tools", "/tmp/installed");
        let development = development_manifest("dev.tools", "/tmp/dev");

        let (catalog, accepted, report) =
            build_catalog_with_development(vec![installed], &[development]).unwrap();

        assert!(report.failures.is_empty());
        assert_eq!(accepted.len(), 1);
        assert!(catalog.shell_app("installed.tools").is_some());
        assert!(catalog.shell_app("dev.tools").is_some());
    }
}
