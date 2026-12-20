use std::collections::HashMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use one_core::storage::{DatabaseType, DbConnectionConfig};
use tokio::sync::oneshot;

use super::client::{HttpTunnelClient, HttpTunnelError};
use super::config::{
    HTTP_TUNNEL_ALLOW_INSECURE, HTTP_TUNNEL_ENABLED, HTTP_TUNNEL_PASSWORD,
    HTTP_TUNNEL_TIMEOUT_SECS, HTTP_TUNNEL_URL, HTTP_TUNNEL_USERNAME, HttpTunnelConfig,
};
use super::mock_server::{MockResponse, spawn_server, spawn_server_inner};
use super::test_fixtures::{connect_response, exec_response, query_response};

fn client(url: String) -> HttpTunnelClient {
    let config = DbConnectionConfig {
        id: "http-test".into(),
        database_type: DatabaseType::SQLite,
        name: "HTTP test".into(),
        host: "/remote data/app.db".into(),
        port: 0,
        username: String::new(),
        password: String::new(),
        credential_reference: None,
        database: None,
        service_name: None,
        sid: None,
        workspace_id: None,
        proxy: None,
        extra_params: HashMap::from([
            (HTTP_TUNNEL_ENABLED.into(), "true".into()),
            (HTTP_TUNNEL_URL.into(), url),
            (HTTP_TUNNEL_ALLOW_INSECURE.into(), "true".into()),
            (HTTP_TUNNEL_USERNAME.into(), "alice".into()),
            (HTTP_TUNNEL_PASSWORD.into(), "secret".into()),
        ]),
    };
    HttpTunnelClient::new(HttpTunnelConfig::from_connection(&config).unwrap().unwrap()).unwrap()
}

fn form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

#[tokio::test]
async fn connect_uses_navicat_post_contract_and_basic_authentication() {
    let server = spawn_server(MockResponse::ok(connect_response())).await;
    let tunnel = client(server.url.clone());

    tunnel.connect().await.unwrap();
    let request = server.finish().await;

    assert!(
        request
            .head
            .starts_with("POST /ntunnel_sqlite.php HTTP/1.1\r\n")
    );
    assert!(
        request
            .head
            .to_ascii_lowercase()
            .contains("content-type: application/x-www-form-urlencoded\r\n")
    );
    let expected_auth = format!("Basic {}", BASE64.encode("alice:secret"));
    assert!(
        request
            .head
            .contains(&format!("authorization: {expected_auth}\r\n"))
    );
    let form = form(&request.body);
    assert_eq!(Some("C"), form.get("actn").map(String::as_str));
    assert_eq!(
        Some("/remote data/app.db"),
        form.get("dbfile").map(String::as_str)
    );
}

#[tokio::test]
async fn query_base64_encodes_sql_and_parses_binary_response() {
    let server = spawn_server(MockResponse::ok(query_response())).await;
    let tunnel = client(server.url.clone());

    let result = tunnel.query("SELECT '雪' & ?").await.unwrap();
    let request = server.finish().await;

    assert_eq!(5, result.columns.len());
    let form = form(&request.body);
    assert_eq!(Some("Q"), form.get("actn").map(String::as_str));
    assert_eq!(Some("1"), form.get("encodeBase64").map(String::as_str));
    let encoded = form.get("q[]").expect("query should be present");
    let decoded = BASE64.decode(encoded).unwrap();
    assert_eq!("SELECT '雪' & ?", std::str::from_utf8(&decoded).unwrap());
}

#[tokio::test]
async fn authentication_and_http_failures_do_not_parse_response_as_protocol() {
    for status in [401, 403] {
        let server = spawn_server(MockResponse {
            status,
            ..MockResponse::ok(exec_response(1))
        })
        .await;
        let error = client(server.url.clone())
            .query("DELETE FROM app")
            .await
            .unwrap_err();
        assert!(matches!(error, HttpTunnelError::Authentication(actual) if actual == status));
        server.finish().await;
    }

    let server = spawn_server(MockResponse {
        status: 500,
        ..MockResponse::ok(exec_response(1))
    })
    .await;
    let error = client(server.url.clone())
        .query("SELECT 1")
        .await
        .unwrap_err();
    assert!(matches!(error, HttpTunnelError::HttpStatus(500)));
    server.finish().await;
}

#[tokio::test]
async fn timeout_cancels_a_pending_response() {
    let (release_tx, release_rx) = oneshot::channel();
    let server = spawn_server_inner(MockResponse::ok(query_response()), Some(release_rx)).await;
    let config = HttpTunnelConfig {
        timeout: Duration::from_millis(30),
        ..HttpTunnelConfig::from_connection(&DbConnectionConfig {
            id: String::new(),
            database_type: DatabaseType::SQLite,
            name: String::new(),
            host: "/db.sqlite".into(),
            port: 0,
            username: String::new(),
            password: String::new(),
            credential_reference: None,
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: HashMap::from([
                (HTTP_TUNNEL_ENABLED.into(), "true".into()),
                (HTTP_TUNNEL_URL.into(), server.url.clone()),
                (HTTP_TUNNEL_ALLOW_INSECURE.into(), "true".into()),
                (HTTP_TUNNEL_TIMEOUT_SECS.into(), "1".into()),
            ]),
        })
        .unwrap()
        .unwrap()
    };
    let tunnel = HttpTunnelClient::new(config).unwrap();

    let error = tunnel.query("SELECT 1").await.unwrap_err();
    assert!(matches!(error, HttpTunnelError::Timeout(_)));
    let _ = release_tx.send(());
    server.finish().await;
}

#[tokio::test]
async fn malformed_truncated_and_oversized_responses_are_rejected() {
    for body in [
        b"<html>not a tunnel</html>".to_vec(),
        query_response()[..20].to_vec(),
    ] {
        let server = spawn_server(MockResponse::ok(body)).await;
        let error = client(server.url.clone())
            .query("SELECT 1")
            .await
            .unwrap_err();
        assert!(matches!(error, HttpTunnelError::Protocol(_)));
        server.finish().await;
    }

    let server = spawn_server(MockResponse {
        include_content_length: false,
        ..MockResponse::ok(vec![0; 64])
    })
    .await;
    let mut tunnel = HttpTunnelClient::new(HttpTunnelConfig {
        ..HttpTunnelConfig::from_connection(&DbConnectionConfig {
            id: String::new(),
            database_type: DatabaseType::SQLite,
            name: String::new(),
            host: "/db.sqlite".into(),
            port: 0,
            username: String::new(),
            password: String::new(),
            credential_reference: None,
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: HashMap::from([
                (HTTP_TUNNEL_ENABLED.into(), "true".into()),
                (HTTP_TUNNEL_URL.into(), server.url.clone()),
                (HTTP_TUNNEL_ALLOW_INSECURE.into(), "true".into()),
            ]),
        })
        .unwrap()
        .unwrap()
    })
    .unwrap();
    tunnel.max_response_bytes = 32;
    let error = tunnel.query("SELECT 1").await.unwrap_err();
    assert!(matches!(
        error,
        HttpTunnelError::ResponseTooLarge { limit: 32 }
    ));
    server.finish().await;
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let server = spawn_server(MockResponse {
        status: 302,
        body: Vec::new(),
        include_content_length: true,
        extra_headers: vec![(
            "Location".into(),
            "http://127.0.0.1:1/ntunnel_sqlite.php".into(),
        )],
    })
    .await;

    let error = client(server.url.clone()).connect().await.unwrap_err();
    assert!(matches!(error, HttpTunnelError::HttpStatus(302)));
    server.finish().await;
}
