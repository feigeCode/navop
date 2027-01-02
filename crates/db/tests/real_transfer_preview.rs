#[path = "transfer_support/mod.rs"]
mod support;

use db::sqlite::SqlitePlugin;
use db::transfer::{TableTransferSpec, TransferConnection, TransferContent, preview_transfer};
use support::*;

#[tokio::test]
async fn transfer_existing_target_uses_metadata_canonical_name() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY);",
        "CREATE TABLE Items (id INTEGER PRIMARY KEY);",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::DataOnly,
    );

    let plan = preview_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await
    .expect("preview should succeed");

    assert_eq!(plan.tables[0].target_table, "Items");
}

#[tokio::test]
async fn transfer_preview_is_read_only_and_supports_target_mapping() {
    let (_source_dir, _target_dir, source, target) = connections(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO items VALUES (1, 'one');",
        "",
    )
    .await;
    let plugin = SqlitePlugin::new();
    let mut request = request(
        "transfer-source",
        "transfer-target",
        TransferContent::StructureAndData,
    );
    request.tables = vec![TableTransferSpec::new("items", "items_copy")];

    let plan = preview_transfer(
        TransferConnection::new(&plugin, &source, &request.source),
        TransferConnection::new(&plugin, &target, &request.target),
        &request,
    )
    .await
    .expect("preview should succeed");

    assert_eq!(plan.tables[0].target_table, "items_copy");
    assert!(plan.tables[0].create_sql.is_some());
    assert_eq!(
        query(
            &target,
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'items_copy'"
        )
        .await[0][0]
            .as_deref(),
        Some("0")
    );
}
