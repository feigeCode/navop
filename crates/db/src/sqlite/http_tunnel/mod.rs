mod client;
mod config;
mod connection;
mod execution;
#[cfg(test)]
mod mock_server;
mod protocol;
mod result;

pub(crate) use config::{
    HTTP_TUNNEL_ALLOW_INSECURE, HTTP_TUNNEL_ENABLED, HTTP_TUNNEL_PASSWORD,
    HTTP_TUNNEL_TIMEOUT_SECS, HTTP_TUNNEL_URL, HTTP_TUNNEL_USERNAME, is_http_tunnel_enabled,
};
pub use config::{HttpTunnelConfigError, validate_http_tunnel_config};
pub(crate) use connection::HttpSqliteConnection;

#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod protocol_tests;
#[cfg(test)]
mod test_fixtures;
#[cfg(test)]
mod transport_tests;
