#[cfg(feature = "desktop")]
use gpui::App;

rust_i18n::i18n!("locales", fallback = "zh-CN");

pub mod app_dirs;
pub mod app_paths;
#[cfg(feature = "desktop")]
pub mod background_task_panel;
#[cfg(feature = "desktop")]
pub mod background_tasks;
#[cfg(feature = "desktop")]
pub mod cloud_sync;
#[cfg(feature = "desktop")]
pub mod command_registry;
#[cfg(feature = "desktop")]
pub mod config;
#[cfg(feature = "desktop")]
pub mod connection_notifier;
#[cfg(feature = "desktop")]
pub mod contributions;
pub mod crypto;
#[cfg(feature = "desktop")]
pub mod dock;
#[cfg(feature = "desktop")]
pub mod extension_marketplace;
#[cfg(feature = "desktop")]
pub mod gpui_tokio;
pub mod key_storage;
#[cfg(feature = "desktop")]
pub mod keybindings;
#[cfg(feature = "desktop")]
pub mod layout;
#[cfg(feature = "desktop")]
pub mod license;
#[cfg(feature = "desktop")]
pub mod llm;
#[cfg(feature = "desktop")]
pub mod master_key_meta;
#[cfg(feature = "desktop")]
pub mod notification_throttle;
#[cfg(feature = "desktop")]
pub mod popup_lifecycle;
#[cfg(feature = "desktop")]
pub mod popup_window;
#[cfg(feature = "desktop")]
pub mod session_lock;
#[cfg(feature = "desktop")]
pub mod settings;
#[cfg(feature = "desktop")]
pub mod sidebar_contribution;
pub mod sql_preferences;
pub mod storage;
#[cfg(feature = "desktop")]
pub mod tab_actions;
#[cfg(feature = "desktop")]
pub mod tab_container;
#[cfg(feature = "desktop")]
pub mod tab_group;
#[cfg(feature = "desktop")]
pub mod tab_navigation;
#[cfg(feature = "desktop")]
pub mod tab_source;
#[cfg(feature = "desktop")]
mod tab_split_help;
#[cfg(feature = "desktop")]
pub mod tab_switcher;
#[cfg(feature = "desktop")]
mod theme_import;
#[cfg(feature = "desktop")]
mod theme_sources;
#[cfg(feature = "desktop")]
pub mod themes;
#[cfg(feature = "desktop")]
pub mod utils;
#[cfg(feature = "desktop")]
pub mod when_clause;
#[cfg(feature = "desktop")]
pub mod window_close;

#[cfg(all(test, feature = "desktop"))]
mod extension_core_contract_tests;
#[cfg(all(test, feature = "desktop"))]
mod popup_window_tests;
#[cfg(all(test, feature = "desktop"))]
mod sidebar_contribution_tests;
#[cfg(all(test, feature = "desktop"))]
mod tab_container_drag_contract_tests;
#[cfg(all(test, feature = "desktop"))]
mod tab_container_external_drag_contract_tests;
#[cfg(all(test, feature = "desktop"))]
mod tab_container_layout_contract_tests;
#[cfg(all(test, feature = "desktop"))]
mod tab_content_contract_tests;

#[cfg(feature = "desktop")]
pub fn init(cx: &mut App) -> anyhow::Result<()> {
    background_tasks::init(cx);
    gpui_tokio::init(cx);
    themes::init(cx);
    storage::init(cx)?;
    llm::init(cx);
    connection_notifier::init(cx);
    window_close::init(cx);
    popup_window::init(cx);
    tab_container::init(cx);
    Ok(())
}
