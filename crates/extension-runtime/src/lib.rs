rust_i18n::i18n!("locales", fallback = "en");

#[cfg(all(feature = "wasm-components", feature = "database"))]
mod action;
mod catalog;
pub mod connection_import_provider;
#[cfg(all(feature = "desktop", feature = "database"))]
pub mod database_driver_install;
#[cfg(all(
    feature = "desktop",
    any(feature = "database", feature = "remote-desktop")
))]
mod database_driver_install_progress;
pub mod extension;
#[cfg(all(feature = "desktop", feature = "database"))]
mod extension_action_handler;
#[cfg(feature = "database")]
pub mod extension_db_gateway;
#[cfg(feature = "database")]
pub use db_view::extension_targets;
#[cfg(feature = "database")]
mod extension_db_gateway_conversion;
#[cfg(feature = "desktop")]
pub mod extension_downloader;
mod extension_package_layout;
#[cfg(feature = "desktop")]
mod extension_view_host;
pub mod global;
#[cfg(all(
    feature = "desktop",
    any(feature = "database", feature = "remote-desktop")
))]
mod install_flow;
#[cfg(feature = "desktop")]
mod install_lock;
#[cfg(feature = "desktop")]
pub mod language_extensions;
#[cfg(feature = "desktop")]
mod mirror;
pub mod nsh_permissions;
mod registration;
#[cfg(all(feature = "desktop", feature = "remote-desktop"))]
pub mod remote_desktop_provider_install;
mod types;

pub use catalog::ExtensionRuntimeCatalog;
#[cfg(feature = "desktop")]
pub use extension::init;
pub use extension::manifest::set_current_host_version;
pub use extension::manifest::{ToolAnnotations, ToolContrib, ToolResultAction, ToolRisk};
#[cfg(feature = "desktop")]
pub use extension_view_host::MainExtensionViewHost;
#[cfg(feature = "wasm-components")]
pub use extension_wasm::{DocumentRenderArtifact, DocumentRenderRequest, DocumentRenderTheme};
pub use global::GlobalExtensionRuntimeCatalog;
#[cfg(feature = "desktop")]
pub use global::{
    global_catalog, notify_extension_catalog_refreshed, refresh_global_runtime_catalog,
    set_extension_catalog_refresh_listener,
};
#[cfg(feature = "desktop")]
pub use mirror::{extension_mirror, set_extension_mirror};
pub use types::{
    RegisteredDocumentExporter, RegisteredIpcRuntimeBinding, RegisteredPanelContribution,
    RegisteredRemoteFileEditorCommand, RegisteredRemoteFileEditorContribution,
    RegisteredResourceConnectionContribution, RegisteredShellAppContribution,
    RegisteredToolContribution,
};

#[cfg(all(test, feature = "wasm-components"))]
mod connection_import_provider_tests;
#[cfg(all(test, feature = "desktop", feature = "database"))]
mod database_driver_install_tests;
#[cfg(all(test, feature = "desktop", feature = "database"))]
mod extension_downloader_archive_tests;
#[cfg(all(test, feature = "desktop", feature = "database"))]
mod extension_downloader_network_tests;
#[cfg(all(test, feature = "desktop"))]
mod extension_downloader_policy_tests;
#[cfg(all(test, feature = "desktop", feature = "database"))]
mod extension_downloader_tests;
#[cfg(all(test, feature = "database"))]
mod extension_runtime_contract_tests;
#[cfg(all(test, feature = "wasm-components", feature = "database"))]
mod extension_runtime_wasm_contract_tests;
