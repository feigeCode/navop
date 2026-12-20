use std::collections::HashMap;

use db_value::{CellState, DbValue};
use one_core::storage::{DatabaseType, DbConnectionConfig};
use tokio::sync::mpsc;

use super::client::HttpTunnelClient;
use super::config::{
    HTTP_TUNNEL_ALLOW_INSECURE, HTTP_TUNNEL_ENABLED, HTTP_TUNNEL_URL, HttpTunnelConfig,
};
use super::connection::HttpSqliteConnection;
use super::mock_server::{MockResponse, spawn_server_sequence};
use super::test_fixtures::{connect_response, exec_response, query_error_response, query_response};
use crate::DatabasePlugin as _;
use crate::connection::{BoundQuery, DbConnection, DbError};
use crate::executor::{ExecOptions, SqlResult, SqlSource};
use crate::sqlite::SqlitePlugin;

fn config(url: String) -> DbConnectionConfig {
    DbConnectionConfig {
        id: "http-connection".into(),
        database_type: DatabaseType::SQLite,
        name: "HTTP connection".into(),
        host: "/remote/app.db".into(),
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
        ]),
    }
}

fn connection(url: String) -> HttpSqliteConnection {
    HttpSqliteConnection::new(config(url)).unwrap()
}

#[tokio::test]
async fn sqlite_plugin_selects_http_backend_when_enabled() {
    let mut server = spawn_server_sequence(vec![MockResponse::ok(connect_response())]).await;
    let mut connection = SqlitePlugin::new()
        .create_connection(config(server.url.clone()))
        .await
        .unwrap();
    connection.disconnect().await.unwrap();
    server.next_request().await;
    server.shutdown().await;
}

#[tokio::test]
async fn connection_query_maps_typed_results_and_enforces_connection_state() {
    let mut server = spawn_server_sequence(vec![
        MockResponse::ok(connect_response()),
        MockResponse::ok(query_response()),
    ])
    .await;
    let mut connection = connection(server.url.clone());

    let error = connection.query("SELECT 1").await.unwrap_err();
    assert!(matches!(error, DbError::NotConnected));
    connection.connect().await.unwrap();
    let result = connection.query("SELECT * FROM app").await.unwrap();
    let SqlResult::Query(result) = result else {
        panic!("expected query result");
    };
    assert_eq!(
        vec!["id", "score", "name", "payload", "missing"],
        result.columns
    );
    assert_eq!(Some("42".into()), result.rows[0][0]);
    assert_eq!(Some("hello".into()), result.rows[0][2]);
    assert_eq!(Some("0x00ff".into()), result.rows[0][3]);
    assert_eq!(None, result.rows[0][4]);
    let batch = result.typed_batch.unwrap();
    assert!(
        matches!(batch.rows[0].cells[0], CellState::Decoded(DbValue::Integer(ref value)) if value == "42")
    );
    assert!(matches!(
        batch.rows[0].cells[1],
        CellState::Decoded(DbValue::Float { .. })
    ));
    assert!(
        matches!(batch.rows[0].cells[3], CellState::Decoded(DbValue::Binary(ref value)) if value == b"\x00\xff")
    );

    connection.disconnect().await.unwrap();
    assert!(matches!(
        connection.query("SELECT 1").await,
        Err(DbError::NotConnected)
    ));
    server.next_request().await;
    server.next_request().await;
    server.shutdown().await;
}

#[tokio::test]
async fn sql_errors_are_results() {
    let mut server = spawn_server_sequence(vec![
        MockResponse::ok(connect_response()),
        MockResponse::ok(query_error_response("near WHERE: syntax error")),
    ])
    .await;
    let mut connection = connection(server.url.clone());
    connection.connect().await.unwrap();

    let result = connection.query("SELECT * FROM").await.unwrap();
    assert!(
        matches!(result, SqlResult::Error(ref error) if error.message == "near WHERE: syntax error")
    );
    server.next_request().await;
    server.next_request().await;
    server.shutdown().await;
}

#[tokio::test]
async fn transactional_execution_is_rejected_before_any_statement_is_sent() {
    let mut server = spawn_server_sequence(vec![MockResponse::ok(connect_response())]).await;
    let mut connection = connection(server.url.clone());
    connection.connect().await.unwrap();

    let error = connection
        .execute(
            &SqlitePlugin::new(),
            "DELETE FROM app",
            ExecOptions {
                transactional: true,
                ..ExecOptions::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, DbError::NotSupported(_)));

    server.next_request().await;
    server.shutdown().await;
}

#[tokio::test]
async fn execute_stops_after_the_first_sql_error_when_requested() {
    let mut server = spawn_server_sequence(vec![
        MockResponse::ok(connect_response()),
        MockResponse::ok(query_error_response("readonly database")),
    ])
    .await;
    let mut connection = connection(server.url.clone());
    connection.connect().await.unwrap();

    let results = connection
        .execute(
            &SqlitePlugin::new(),
            "DELETE FROM app; DELETE FROM app",
            ExecOptions {
                stop_on_error: true,
                max_rows: None,
                ..ExecOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(1, results.len());
    assert!(results[0].is_error());
    server.next_request().await;
    server.next_request().await;
    server.shutdown().await;
}

#[tokio::test]
async fn streaming_and_query_batches_use_the_existing_db_connection_contract() {
    let mut server = spawn_server_sequence(vec![
        MockResponse::ok(connect_response()),
        MockResponse::ok(exec_response(3)),
        MockResponse::ok(query_response()),
    ])
    .await;
    let mut connection = connection(server.url.clone());
    connection.connect().await.unwrap();
    let (progress_tx, mut progress_rx) = mpsc::channel(4);
    connection
        .execute_streaming(
            &SqlitePlugin::new(),
            SqlSource::Script("UPDATE app SET active = 1".into()),
            ExecOptions::default(),
            progress_tx,
        )
        .await
        .unwrap();
    let progress = progress_rx.recv().await.unwrap();
    assert!(matches!(progress.result, SqlResult::Exec(ref result) if result.rows_affected == 3));

    let (batch_tx, mut batch_rx) = mpsc::channel(4);
    connection
        .query_batches(
            BoundQuery {
                sql: "SELECT * FROM app".into(),
                params: Vec::new(),
                batch_size: 1,
                single_page: false,
            },
            batch_tx,
        )
        .await
        .unwrap();
    assert!(matches!(batch_rx.recv().await, Some(SqlResult::Query(_))));
    server.next_request().await;
    server.next_request().await;
    server.next_request().await;
    server.shutdown().await;
}

#[test]
fn constructor_enforces_http_opt_in() {
    let mut config = DbConnectionConfig {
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
            (
                HTTP_TUNNEL_URL.into(),
                "http://db.example.test/tunnel.php".into(),
            ),
        ]),
    };
    let error = match HttpSqliteConnection::new(config.clone()) {
        Err(error) => error,
        Ok(_) => panic!("plain HTTP without opt-in should fail"),
    };
    assert!(error.to_string().contains("insecure HTTP opt-in"));
    config
        .extra_params
        .insert(HTTP_TUNNEL_ALLOW_INSECURE.into(), "true".into());
    let tunnel = HttpTunnelConfig::from_connection(&config).unwrap().unwrap();
    let error = HttpTunnelClient::new(tunnel)
        .err()
        .map(|error| error.to_string());
    assert!(error.is_none());
}
