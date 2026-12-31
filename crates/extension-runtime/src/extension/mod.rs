#[cfg(feature = "desktop")]
mod composite_provider;
#[cfg(all(feature = "desktop", feature = "database"))]
mod database_driver_provider;
mod kind;
#[cfg(feature = "desktop")]
pub(crate) mod language_bundle_provider;
#[cfg(feature = "desktop")]
mod language_provider;
pub mod manifest;
#[cfg(feature = "desktop")]
mod provider;
#[cfg(all(feature = "desktop", feature = "remote-desktop"))]
mod remote_desktop_provider;
#[cfg(feature = "desktop")]
mod summary;

#[cfg(feature = "desktop")]
pub use composite_provider::CompositeExtensionProvider;
#[cfg(all(feature = "desktop", feature = "database"))]
pub use database_driver_provider::DatabaseDriverExtensionProvider;
pub use kind::ExtensionKind;
#[cfg(feature = "desktop")]
pub use language_bundle_provider::LanguageBundleExtensionProvider;
#[cfg(feature = "desktop")]
pub use language_provider::LanguageExtensionProvider;
#[cfg(feature = "desktop")]
pub use provider::{ExtensionProvider, ExtensionRegistry, init_global};
#[cfg(all(feature = "desktop", feature = "remote-desktop"))]
pub use remote_desktop_provider::RemoteDesktopProviderExtensionProvider;
#[cfg(feature = "desktop")]
pub use summary::ExtensionSummary;

use std::path::PathBuf;
#[cfg(feature = "desktop")]
use std::sync::Arc;

#[cfg(all(feature = "desktop", feature = "database"))]
use db_view::extension_menu::DbTreeExtensionMenuRegistry;
#[cfg(feature = "desktop")]
use gpui::{App, BorrowAppContext};
#[cfg(feature = "desktop")]
use gpui_component::highlighter::LanguageRegistry;

#[cfg(feature = "desktop")]
use crate::language_extensions::{
    LoadReport, load_extensions_dir, register_extension_manifests_dir,
};

#[cfg(feature = "desktop")]
pub fn init(cx: &mut App) {
    let Some(root) = extensions_root() else {
        tracing::warn!("无法解析扩展根目录,跳过 ExtensionRegistry 初始化");
        return;
    };
    let registry = builtin_registry(root.clone());
    init_global(registry);
    register_language_extension_manifests(&root);
    crate::refresh_global_runtime_catalog(cx);
    refresh_runtime_contributions(cx);
    #[cfg(feature = "database")]
    crate::extension_action_handler::register_db_tree_extension_action_handler(cx);
}

#[cfg(feature = "desktop")]
pub fn builtin_registry(extensions_root: PathBuf) -> ExtensionRegistry {
    let mut registry = ExtensionRegistry::new(extensions_root);
    registry.register_provider(Arc::new(LanguageExtensionProvider));
    registry.register_provider(Arc::new(LanguageBundleExtensionProvider));
    #[cfg(feature = "database")]
    registry.register_provider(Arc::new(DatabaseDriverExtensionProvider));
    #[cfg(feature = "remote-desktop")]
    registry.register_provider(Arc::new(RemoteDesktopProviderExtensionProvider));
    registry.register_provider(Arc::new(CompositeExtensionProvider));
    registry
}

pub fn extensions_root() -> Option<PathBuf> {
    let base = one_core::storage::manager::get_config_dir().ok()?;
    Some(base.join("extensions"))
}

pub(crate) fn is_active_install_dir_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    !name.starts_with(['.', '_']) && !name.contains(".backup-")
}

#[cfg(feature = "desktop")]
pub fn load_language_extensions_from_root(root: &std::path::Path) -> anyhow::Result<LoadReport> {
    load_extensions_dir(
        &root.join(ExtensionKind::Language.dir_name()),
        LanguageRegistry::singleton(),
    )
}

#[cfg(feature = "desktop")]
pub fn register_language_extension_manifests_from_root(
    root: &std::path::Path,
) -> anyhow::Result<LoadReport> {
    register_extension_manifests_dir(&root.join(ExtensionKind::Language.dir_name()))
}

#[cfg(feature = "desktop")]
fn register_language_extension_manifests(root: &std::path::Path) {
    match register_language_extension_manifests_from_root(root) {
        Ok(report) => {
            if !report.loaded.is_empty() {
                tracing::info!(
                    "已注册 {} 个语言扩展 manifest: {:?}",
                    report.loaded.len(),
                    report.loaded
                );
            }
            if !report.failed.is_empty() {
                tracing::warn!(
                    "有 {} 个语言扩展 manifest 注册失败: {:?}",
                    report.failed.len(),
                    report.failed
                );
            }
        }
        Err(err) => {
            tracing::warn!("注册语言扩展 manifest 失败: {err:?}");
        }
    }
}

#[cfg(feature = "desktop")]
pub fn refresh_runtime_contributions(cx: &mut impl BorrowAppContext) {
    #[cfg(feature = "database")]
    {
        let registry = load_db_tree_extension_menu_registry(cx);
        cx.update_default_global::<DbTreeExtensionMenuRegistry, _>(|global, _| {
            *global = registry;
        });
    }
    #[cfg(not(feature = "database"))]
    let _ = cx;
}

#[cfg(all(feature = "desktop", feature = "database"))]
fn load_db_tree_extension_menu_registry(
    cx: &mut impl BorrowAppContext,
) -> DbTreeExtensionMenuRegistry {
    let cached = cx
        .update_default_global::<crate::GlobalExtensionRuntimeCatalog, _>(|global, _| global.get());
    if let Some(catalog) = cached {
        return catalog.db_tree_menu_registry();
    }

    let Some(root) = extensions_root() else {
        return DbTreeExtensionMenuRegistry::default();
    };
    let composite_root = root.join(ExtensionKind::Composite.dir_name());
    match crate::ExtensionRuntimeCatalog::from_installed_composite_root(&composite_root) {
        Ok(catalog) => catalog.db_tree_menu_registry(),
        Err(err) => {
            tracing::warn!("加载扩展运行时贡献点失败: {err:?}");
            DbTreeExtensionMenuRegistry::default()
        }
    }
}

#[cfg(all(test, feature = "desktop"))]
mod composite_provider_tests;
#[cfg(all(
    test,
    feature = "desktop",
    feature = "database",
    feature = "remote-desktop"
))]
mod provider_tests;
