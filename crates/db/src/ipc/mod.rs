pub mod client;
pub mod connection;
#[cfg(feature = "desktop")]
pub mod display;
pub mod export;
pub mod import;
pub mod import_parse;
pub mod method_support;
pub mod plugin;
pub mod protocol;
pub mod registry;
#[cfg(feature = "desktop")]
pub mod resources;
mod value_adapter;

pub use client::REQUEST_TIMEOUT_SECS_PARAM;
pub use connection::ExternalDbConnection;
#[cfg(feature = "desktop")]
pub use display::{IpcDriverDisplay, driver_icon_from_asset_path, driver_icon_from_file_path};
pub use method_support::{MethodSet, MethodSupport};
pub use plugin::ExternalDatabasePlugin;
pub use registry::{
    IpcDriverEngines, IpcDriverEntry, IpcDriverManifest, IpcDriverRegistry, IpcDriverTransport,
    LimitStyle, current_host_version, set_host_version,
};
#[cfg(feature = "desktop")]
pub use resources::{
    DRIVER_ICON_ASSET_PREFIX, DriverAssetSource, DriverResourceLoader, LOCAL_ICON_ASSET_PREFIX,
    is_icon_asset_path, local_icon_asset_path, local_icon_file_path,
};
