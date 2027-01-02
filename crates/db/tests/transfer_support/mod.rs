#![allow(dead_code)]

use std::collections::HashMap;

use db::connection::DbConnection;
use db::executor::{ExecOptions, SqlResult};
use db::sqlite::{SqliteDbConnection, SqlitePlugin};
use db::transfer::{TableTransferSpec, TransferContent, TransferEndpoint, TransferRequest};
use one_core::storage::{DatabaseType, DbConnectionConfig};

pub fn config(id: &str, path: &std::path::Path) -> DbConnectionConfig {
    DbConnectionConfig {
        id: id.to_string(),
        database_type: DatabaseType::SQLite,
        name: id.to_string(),
        host: path.to_string_lossy().to_string(),
        port: 0,
        username: String::new(),
        password: String::new(),
        credential_reference: None,
        database: None,
        service_name: None,
        sid: None,
        workspace_id: None,
        proxy: None,
        extra_params: HashMap::new(),
    }
}

pub async fn execute(connection: &SqliteDbConnection, sql: &str) {
    let results = connection
        .execute(&SqlitePlugin::new(), sql, ExecOptions::default())
        .await
        .expect("SQLite setup should execute");
    assert!(
        !results.iter().any(SqlResult::is_error),
        "SQLite setup should not report SQL errors: {results:?}"
    );
}

pub async fn query(connection: &SqliteDbConnection, sql: &str) -> Vec<Vec<Option<String>>> {
    let result = connection.query(sql).await.expect("SQLite query");
    let SqlResult::Query(result) = result else {
        panic!("expected query result for {sql}")
    };
    result.rows
}

pub fn endpoint(id: &str) -> TransferEndpoint {
    TransferEndpoint::new(id, "main", None)
}

pub fn request(source: &str, target: &str, content: TransferContent) -> TransferRequest {
    TransferRequest::new(
        endpoint(source),
        endpoint(target),
        vec![TableTransferSpec::same("items")],
    )
    .content(content)
    .page_sizes(2, 1)
}

pub async fn connections(
    source_sql: &str,
    target_sql: &str,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    SqliteDbConnection,
    SqliteDbConnection,
) {
    let source_dir = tempfile::tempdir().expect("source temp dir");
    let target_dir = tempfile::tempdir().expect("target temp dir");
    let mut source = SqliteDbConnection::new(config(
        "transfer-source",
        &source_dir.path().join("source.db"),
    ));
    let mut target = SqliteDbConnection::new(config(
        "transfer-target",
        &target_dir.path().join("target.db"),
    ));
    source.connect().await.expect("source should connect");
    target.connect().await.expect("target should connect");
    execute(&source, source_sql).await;
    execute(&target, target_sql).await;
    (source_dir, target_dir, source, target)
}
