use std::time::Duration;

use one_core::storage::DbConnectionConfig;
use thiserror::Error;
use url::Url;

pub(crate) const HTTP_TUNNEL_ENABLED: &str = "http_tunnel_enabled";
pub(crate) const HTTP_TUNNEL_URL: &str = "http_tunnel_url";
pub(crate) const HTTP_TUNNEL_ALLOW_INSECURE: &str = "http_tunnel_allow_insecure";
pub(crate) const HTTP_TUNNEL_USERNAME: &str = "http_tunnel_username";
pub(crate) const HTTP_TUNNEL_PASSWORD: &str = "http_tunnel_password";
pub(crate) const HTTP_TUNNEL_TIMEOUT_SECS: &str = "http_tunnel_timeout_secs";

pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 30;
const MAX_TIMEOUT_SECS: u64 = 300;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HttpTunnelConfigError {
    #[error("HTTP tunnel URL is required")]
    MissingUrl,
    #[error("database file path is required for a SQLite HTTP tunnel")]
    MissingDatabasePath,
    #[error("invalid HTTP tunnel URL: {0}")]
    InvalidUrl(String),
    #[error("HTTP tunnel URL must include a host")]
    MissingHost,
    #[error("HTTP tunnel URL scheme must be https or http")]
    UnsupportedScheme,
    #[error("plain HTTP requires the per-connection insecure HTTP opt-in")]
    InsecureHttpNotAllowed,
    #[error("HTTP tunnel URL must not contain embedded credentials")]
    EmbeddedCredentials,
    #[error("HTTP Basic authentication requires a username when a password is set")]
    MissingUsername,
    #[error("HTTP tunnel timeout must be an integer from 1 to {MAX_TIMEOUT_SECS} seconds")]
    InvalidTimeout,
}

impl HttpTunnelConfigError {
    pub fn field(&self) -> &'static str {
        match self {
            Self::MissingDatabasePath => "host",
            Self::MissingUrl
            | Self::InvalidUrl(_)
            | Self::MissingHost
            | Self::UnsupportedScheme
            | Self::EmbeddedCredentials => HTTP_TUNNEL_URL,
            Self::InsecureHttpNotAllowed => HTTP_TUNNEL_ALLOW_INSECURE,
            Self::MissingUsername => HTTP_TUNNEL_USERNAME,
            Self::InvalidTimeout => HTTP_TUNNEL_TIMEOUT_SECS,
        }
    }
}

pub(crate) struct HttpTunnelConfig {
    pub(crate) endpoint: Url,
    pub(crate) database_path: String,
    pub(crate) username: Option<String>,
    pub(crate) password: Option<String>,
    pub(crate) timeout: Duration,
}

pub(crate) fn is_http_tunnel_enabled(config: &DbConnectionConfig) -> bool {
    config.get_param_bool(HTTP_TUNNEL_ENABLED)
}

pub fn validate_http_tunnel_config(
    config: &DbConnectionConfig,
) -> Result<(), HttpTunnelConfigError> {
    HttpTunnelConfig::from_connection(config).map(|_| ())
}

impl HttpTunnelConfig {
    pub(crate) fn from_connection(
        config: &DbConnectionConfig,
    ) -> Result<Option<Self>, HttpTunnelConfigError> {
        if !is_http_tunnel_enabled(config) {
            return Ok(None);
        }

        let endpoint = parse_endpoint(config)?;
        let database_path = if config.host.trim().is_empty() {
            config.database.as_deref().unwrap_or("").trim()
        } else {
            config.host.trim()
        };
        if database_path.is_empty() {
            return Err(HttpTunnelConfigError::MissingDatabasePath);
        }
        let username = optional_value(config, HTTP_TUNNEL_USERNAME);
        let password = config
            .get_param(HTTP_TUNNEL_PASSWORD)
            .filter(|value| !value.is_empty())
            .cloned();
        if password.is_some() && username.is_none() {
            return Err(HttpTunnelConfigError::MissingUsername);
        }

        Ok(Some(Self {
            endpoint,
            database_path: database_path.to_string(),
            username,
            password,
            timeout: parse_timeout(config)?,
        }))
    }
}

fn parse_endpoint(config: &DbConnectionConfig) -> Result<Url, HttpTunnelConfigError> {
    let raw = config
        .get_param(HTTP_TUNNEL_URL)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or(HttpTunnelConfigError::MissingUrl)?;
    let endpoint = Url::parse(raw).map_err(|error| match error {
        url::ParseError::RelativeUrlWithoutBase | url::ParseError::EmptyHost => {
            HttpTunnelConfigError::MissingHost
        }
        other => HttpTunnelConfigError::InvalidUrl(other.to_string()),
    })?;
    if endpoint.host_str().is_none() {
        return Err(HttpTunnelConfigError::MissingHost);
    }
    if endpoint.scheme() != "https" && endpoint.scheme() != "http" {
        return Err(HttpTunnelConfigError::UnsupportedScheme);
    }
    if endpoint.scheme() == "http" && !config.get_param_bool(HTTP_TUNNEL_ALLOW_INSECURE) {
        return Err(HttpTunnelConfigError::InsecureHttpNotAllowed);
    }
    if !endpoint.username().is_empty() || endpoint.password().is_some() {
        return Err(HttpTunnelConfigError::EmbeddedCredentials);
    }
    Ok(endpoint)
}

fn parse_timeout(config: &DbConnectionConfig) -> Result<Duration, HttpTunnelConfigError> {
    let seconds = config
        .get_param(HTTP_TUNNEL_TIMEOUT_SECS)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .filter(|seconds| (1..=MAX_TIMEOUT_SECS).contains(seconds))
                .ok_or(HttpTunnelConfigError::InvalidTimeout)
        })
        .transpose()?
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    Ok(Duration::from_secs(seconds))
}

fn optional_value(config: &DbConnectionConfig, key: &str) -> Option<String> {
    config
        .get_param(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}
