use std::collections::HashMap;
use std::time::Duration;

use one_core::storage::{DatabaseType, DbConnectionConfig};

use super::config::{
    DEFAULT_TIMEOUT_SECS, HTTP_TUNNEL_ALLOW_INSECURE, HTTP_TUNNEL_ENABLED, HTTP_TUNNEL_PASSWORD,
    HTTP_TUNNEL_TIMEOUT_SECS, HTTP_TUNNEL_URL, HTTP_TUNNEL_USERNAME, HttpTunnelConfig,
};
use super::{HttpTunnelConfigError, validate_http_tunnel_config};

fn connection(extra_params: HashMap<String, String>) -> DbConnectionConfig {
    DbConnectionConfig {
        id: "sqlite-http".into(),
        database_type: DatabaseType::SQLite,
        name: "SQLite HTTP".into(),
        host: "/var/www/data/app.db".into(),
        port: 0,
        username: String::new(),
        password: String::new(),
        credential_reference: None,
        database: None,
        service_name: None,
        sid: None,
        workspace_id: None,
        proxy: None,
        extra_params,
    }
}

fn enabled(url: &str) -> DbConnectionConfig {
    connection(HashMap::from([
        (HTTP_TUNNEL_ENABLED.into(), "true".into()),
        (HTTP_TUNNEL_URL.into(), url.into()),
    ]))
}

#[test]
fn legacy_sqlite_configuration_stays_local_and_ignores_dormant_http_fields() {
    let config = connection(HashMap::from([
        (HTTP_TUNNEL_URL.into(), "not a URL".into()),
        (HTTP_TUNNEL_TIMEOUT_SECS.into(), "invalid".into()),
    ]));

    assert!(
        HttpTunnelConfig::from_connection(&config)
            .unwrap()
            .is_none()
    );
    validate_http_tunnel_config(&config).unwrap();
}

#[test]
fn https_configuration_parses_credentials_and_default_timeout() {
    let mut config = enabled("  https://db.example.test/ntunnel_sqlite.php  ");
    config.extra_params.extend([
        (HTTP_TUNNEL_USERNAME.into(), "alice".into()),
        (HTTP_TUNNEL_PASSWORD.into(), "secret".into()),
    ]);

    let parsed = HttpTunnelConfig::from_connection(&config)
        .unwrap()
        .expect("HTTP tunnel should be enabled");

    assert_eq!(
        "https://db.example.test/ntunnel_sqlite.php",
        parsed.endpoint.as_str()
    );
    assert_eq!("/var/www/data/app.db", parsed.database_path);
    assert_eq!(Some("alice".into()), parsed.username);
    assert_eq!(Some("secret".into()), parsed.password);
    assert_eq!(Duration::from_secs(DEFAULT_TIMEOUT_SECS), parsed.timeout);
}

#[test]
fn http_tunnel_uses_database_path_fallback_like_local_sqlite() {
    let mut config = enabled("https://db.example.test/ntunnel_sqlite.php");
    config.host = String::new();
    config.database = Some("/var/www/fallback.db".into());

    let parsed = HttpTunnelConfig::from_connection(&config).unwrap().unwrap();
    assert_eq!("/var/www/fallback.db", parsed.database_path);
}

#[test]
fn plain_http_requires_explicit_per_connection_opt_in() {
    let mut config = enabled("http://10.0.0.8/ntunnel_sqlite.php");

    assert_eq!(
        Err(HttpTunnelConfigError::InsecureHttpNotAllowed),
        validate_http_tunnel_config(&config)
    );

    config
        .extra_params
        .insert(HTTP_TUNNEL_ALLOW_INSECURE.into(), "true".into());
    validate_http_tunnel_config(&config).unwrap();
}

#[test]
fn insecure_opt_in_does_not_enable_another_connection() {
    let opted_in = enabled("http://10.0.0.8/ntunnel_sqlite.php");
    let other = enabled("http://10.0.0.9/ntunnel_sqlite.php");
    let mut opted_in = opted_in;
    opted_in
        .extra_params
        .insert(HTTP_TUNNEL_ALLOW_INSECURE.into(), "true".into());

    validate_http_tunnel_config(&opted_in).unwrap();
    assert_eq!(
        Err(HttpTunnelConfigError::InsecureHttpNotAllowed),
        validate_http_tunnel_config(&other)
    );
}

#[test]
fn rejects_invalid_urls_schemes_and_embedded_credentials() {
    for (url, expected) in [
        ("not a URL", HttpTunnelConfigError::MissingHost),
        (
            "ftp://db.example.test/tunnel.php",
            HttpTunnelConfigError::UnsupportedScheme,
        ),
        ("https://", HttpTunnelConfigError::MissingHost),
        (
            "https://alice:secret@db.example.test/tunnel.php",
            HttpTunnelConfigError::EmbeddedCredentials,
        ),
    ] {
        let result = validate_http_tunnel_config(&enabled(url));
        assert!(result.is_err(), "{url} should be rejected");
        assert_eq!(expected, result.unwrap_err(), "{url}");
    }
}

#[test]
fn requires_remote_database_path_and_basic_username() {
    let mut missing_path = enabled("https://db.example.test/tunnel.php");
    missing_path.host = "  ".into();
    assert_eq!(
        Err(HttpTunnelConfigError::MissingDatabasePath),
        validate_http_tunnel_config(&missing_path)
    );

    let mut missing_username = enabled("https://db.example.test/tunnel.php");
    missing_username
        .extra_params
        .insert(HTTP_TUNNEL_PASSWORD.into(), "secret".into());
    assert_eq!(
        Err(HttpTunnelConfigError::MissingUsername),
        validate_http_tunnel_config(&missing_username)
    );
}

#[test]
fn validates_timeout_bounds_and_numeric_syntax() {
    for value in ["0", "301", "1.5", "later"] {
        let mut config = enabled("https://db.example.test/tunnel.php");
        config
            .extra_params
            .insert(HTTP_TUNNEL_TIMEOUT_SECS.into(), value.into());
        assert_eq!(
            Err(HttpTunnelConfigError::InvalidTimeout),
            validate_http_tunnel_config(&config),
            "{value}"
        );
    }

    let mut config = enabled("https://db.example.test/tunnel.php");
    config
        .extra_params
        .insert(HTTP_TUNNEL_TIMEOUT_SECS.into(), "45".into());
    let parsed = HttpTunnelConfig::from_connection(&config).unwrap().unwrap();
    assert_eq!(Duration::from_secs(45), parsed.timeout);
}
