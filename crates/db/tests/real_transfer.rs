#[path = "transfer_support/mod.rs"]
mod support;

use db::sqlite::SqlitePlugin;
use db::transfer::{TransferConnection, TransferContent, TransferRunStatus, execute_transfer};
use support::*;

#[tokio::test]
async fn transfer_creates_missing_target_then_writes_all_rows() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, payload BLOB);\
         INSERT INTO items VALUES (1, 'Alice', X'0001'), (2, 'O''Reilly', NULL), (3, NULL, X'FF');",
        "",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::StructureAndData,
    );

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(
        result.status,
        TransferRunStatus::Succeeded,
        "{:?}",
        result.error
    );
    assert!(result.tables[0].created_table);
    assert_eq!(result.tables[0].rows_transferred, 3);
    assert_eq!(
        query(&target, "SELECT id FROM items ORDER BY id")
            .await
            .len(),
        3
    );
    assert_eq!(
        query(&target, "SELECT name FROM items WHERE id = 2").await[0][0].as_deref(),
        Some("O'Reilly")
    );
    assert_eq!(
        query(&source, "SELECT COUNT(*) FROM items").await[0][0].as_deref(),
        Some("3")
    );
    assert_eq!(
        query(&target, "SELECT hex(payload) FROM items WHERE id = 3").await[0][0].as_deref(),
        Some("FF")
    );
}

#[tokio::test]
async fn transfer_data_only_appends_and_preserves_existing_rows() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);\
         INSERT INTO items VALUES (1, 'one'), (2, 'two');",
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);\
         INSERT INTO items VALUES (100, 'existing');",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::DataOnly,
    );

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(
        result.status,
        TransferRunStatus::Succeeded,
        "{:?}",
        result.error
    );
    assert!(!result.tables[0].created_table);
    assert_eq!(
        query(&target, "SELECT COUNT(*) FROM items").await[0][0].as_deref(),
        Some("3")
    );
}

#[tokio::test]
async fn transfer_write_failure_rolls_back_current_table() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);\
         INSERT INTO items VALUES (1, 'one'), (2, 'two'), (3, 'three');",
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);\
         INSERT INTO items VALUES (2, 'already-here');",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::DataOnly,
    );

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert_eq!(result.tables[0].rows_transferred, 0);
    assert_eq!(
        query(&target, "SELECT COUNT(*) FROM items").await[0][0].as_deref(),
        Some("1")
    );
    assert_eq!(
        query(&target, "SELECT name FROM items WHERE id = 2").await[0][0].as_deref(),
        Some("already-here")
    );
}

#[tokio::test]
async fn transfer_empty_source_creates_target_without_inserting() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);",
        "",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::StructureAndData,
    );

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(
        result.status,
        TransferRunStatus::Succeeded,
        "{:?}",
        result.error
    );
    assert_eq!(result.tables[0].rows_transferred, 0);
    assert_eq!(
        query(&target, "SELECT COUNT(*) FROM items").await[0][0].as_deref(),
        Some("0")
    );
}

#[tokio::test]
async fn transfer_unsafe_multi_page_table_fails_before_creating_target() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (value TEXT); INSERT INTO items VALUES ('a'), ('b'), ('c');",
        "",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::StructureAndData,
    );

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert!(result.error.is_some());
    assert_eq!(
        query(
            &target,
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'items'"
        )
        .await[0][0]
            .as_deref(),
        Some("0")
    );
}

#[tokio::test]
async fn transfer_cancelled_before_start_touches_neither_side() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY); INSERT INTO items VALUES (1);",
        "",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::StructureAndData,
    );
    request.cancellation.cancel();

    let result = execute_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await;

    assert_eq!(result.status, TransferRunStatus::Cancelled);
    assert!(result.tables.is_empty());
    assert_eq!(
        query(
            &target,
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'items'"
        )
        .await[0][0]
            .as_deref(),
        Some("0")
    );
}
