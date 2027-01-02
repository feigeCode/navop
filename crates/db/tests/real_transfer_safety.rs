#[path = "transfer_support/mod.rs"]
mod support;

use db::connection::DbConnection;
use db::executor::SqlResult;
use db::sqlite::{SqliteDbConnection, SqlitePlugin};
use db::transfer::{
    TableTransferSpec, TransferConnection, TransferContent, TransferEndpoint,
    TransferProgressEvent, TransferRequest, TransferRunStatus, execute_transfer,
};
use support::{config, execute};

async fn count(connection: &SqliteDbConnection) -> usize {
    let SqlResult::Query(result) = connection
        .query("SELECT COUNT(*) FROM items")
        .await
        .expect("count query")
    else {
        panic!("expected count query")
    };
    result.rows[0][0].as_deref().unwrap().parse().unwrap()
}

#[tokio::test]
async fn transfer_rejects_same_physical_sqlite_file_through_public_api() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("same.db");
    let mut source = SqliteDbConnection::new(config("source-id", &path));
    let mut target = SqliteDbConnection::new(config("target-id", &path));
    source.connect().await.expect("source connect");
    target.connect().await.expect("target connect");
    execute(
        &source,
        "CREATE TABLE items (id INTEGER PRIMARY KEY); INSERT INTO items VALUES (1);",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = TransferRequest::new(
        TransferEndpoint::new("source-id", "main", None),
        TransferEndpoint::new("target-id", "main", None),
        vec![TableTransferSpec::same("items")],
    )
    .content(TransferContent::DataOnly);

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert!(result.error.unwrap().message.contains("must differ"));
    assert_eq!(count(&target).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transfer_cancel_between_pages_rolls_back_current_table() {
    let source_dir = tempfile::tempdir().expect("source dir");
    let target_dir = tempfile::tempdir().expect("target dir");
    let mut source =
        SqliteDbConnection::new(config("source", &source_dir.path().join("source.db")));
    let target_path = target_dir.path().join("target.db");
    let mut target = SqliteDbConnection::new(config("target", &target_path));
    source.connect().await.expect("source connect");
    target.connect().await.expect("target connect");
    execute(
        &source,
        "CREATE TABLE items (id INTEGER PRIMARY KEY);\
         WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM ids LIMIT 1000)\
         INSERT INTO items SELECT id FROM ids;",
    )
    .await;
    execute(&target, "CREATE TABLE items (id INTEGER PRIMARY KEY);").await;
    let mut request = TransferRequest::new(
        TransferEndpoint::new("source", "main", None),
        TransferEndpoint::new("target", "main", None),
        vec![TableTransferSpec::same("items")],
    )
    .content(TransferContent::DataOnly)
    .page_sizes(10, 10);
    let cancellation = request.cancellation.clone();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    request.progress = Some(sender);
    let task = tokio::spawn(async move {
        let plugin = SqlitePlugin::new();
        execute_transfer(
            TransferConnection::new(&plugin, &source, &request.source),
            TransferConnection::new(&plugin, &target, &request.target),
            &request,
        )
        .await
    });
    while let Some(event) = receiver.recv().await {
        if matches!(event, TransferProgressEvent::RowsTransferred { .. }) {
            cancellation.cancel();
            break;
        }
    }
    let result = task.await.expect("transfer task");

    assert_eq!(result.status, TransferRunStatus::Cancelled);
    let mut verify = SqliteDbConnection::new(config("verify", &target_path));
    verify.connect().await.expect("verification connect");
    assert_eq!(count(&verify).await, 0);
}
