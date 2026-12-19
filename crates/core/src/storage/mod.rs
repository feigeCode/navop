pub mod connection;
#[cfg(feature = "desktop")]
pub mod connection_icon;
pub mod credential_vault;
#[cfg(feature = "desktop")]
pub mod demo_database;
pub mod manager;
pub mod master_key_rotation;
pub mod migration;
pub mod models;
pub mod query_directory;
#[cfg(feature = "desktop")]
pub mod quick_command;
pub mod rdp_settings;
pub mod repository;
pub mod row_mapping;
#[cfg(feature = "desktop")]
pub mod sftp_favorite_path;
#[cfg(feature = "desktop")]
pub mod sql_execution_history;
#[cfg(feature = "desktop")]
pub mod sql_library;
#[cfg(feature = "desktop")]
pub mod team_key_cache;
#[cfg(feature = "desktop")]
pub mod team_membership_cache;
#[cfg(feature = "desktop")]
pub mod terminal_command_history;
pub mod traits;

#[cfg(all(test, feature = "desktop"))]
#[path = "team_key_cache_tests.rs"]
mod team_key_cache_tests;

#[cfg(all(test, feature = "desktop"))]
#[path = "quick_command_defaults_tests.rs"]
mod quick_command_defaults_tests;

#[cfg(test)]
#[path = "rdp_settings_tests.rs"]
mod rdp_settings_tests;

#[cfg(all(test, feature = "desktop"))]
#[path = "master_key_rotation_tests.rs"]
mod master_key_rotation_tests;

#[cfg(feature = "desktop")]
use anyhow::Result;
#[cfg(feature = "desktop")]
pub use connection_icon::*;
pub use credential_vault::*;
#[cfg(feature = "desktop")]
use gpui::App;
pub use manager::*;
pub use master_key_rotation::*;
pub use models::*;
pub use query_directory::*;
#[cfg(feature = "desktop")]
pub use quick_command::*;
pub use rdp_settings::*;
pub use repository::*;
#[cfg(feature = "desktop")]
pub use sftp_favorite_path::*;
#[cfg(feature = "desktop")]
pub use sql_execution_history::*;
#[cfg(feature = "desktop")]
pub use sql_library::*;
#[cfg(feature = "desktop")]
pub use team_key_cache::*;
#[cfg(feature = "desktop")]
pub use team_membership_cache::*;
#[cfg(feature = "desktop")]
pub use terminal_command_history::*;

#[cfg(feature = "desktop")]
pub fn init(cx: &mut App) -> Result<()> {
    cx.set_global(ActiveConnections::new());
    manager::init(cx)?;
    repository::init(cx);

    // 首次启动时创建演示数据库
    let storage = cx.global::<GlobalStorageState>().storage.clone();
    if let Some(conn_repo) = storage.get::<ConnectionRepository>() {
        demo_database::try_init_demo(&conn_repo);
    }
    Ok(())
}
