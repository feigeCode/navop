use db::connection::DbConnection;
use db::executor::SqlResult;
use db::mysql::MySqlPlugin;
use db::plugin::DatabasePlugin;
use db::transfer::{
    TableTransferSpec, TransferConnection, TransferContent, TransferEndpoint,
    TransferProgressEvent, TransferRequest, TransferResult, TransferRunStatus, execute_transfer,
};

use crate::real_databases::common::env::{mysql_config, skip_database};
use crate::real_databases::mysql::core_flow::{drop_database, execute, unique_database};

#[tokio::test]
async fn mysql_real_direct_transfer_create_append_pages_and_auto_increment() {
    let Some(config) = mysql_config() else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let source_db = unique_database("direct_create_source");
    let target_db = unique_database("direct_create_target");
    let plugin = MySqlPlugin::new();
    let mut source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let mut target = plugin
        .create_connection(config)
        .await
        .expect("target connect");
    setup_databases(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_db,
        &target_db,
    )
    .await;
    execute(&plugin, source.as_ref(), "CREATE TABLE items (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(100), payload VARBINARY(32), score DECIMAL(8,2), active BOOLEAN, created_at DATETIME DEFAULT CURRENT_TIMESTAMP)").await;
    execute(&plugin, source.as_ref(), "INSERT INTO items (id, name, payload, score, active) VALUES (1, 'Alice', X'0001', 12.30, true), (3, 'O''Reilly', NULL, NULL, false), (5, '中文 🚀', X'00FF', -1.25, NULL)").await;

    let request = make_request(
        &source_db,
        &target_db,
        "copied_items",
        TransferContent::StructureAndData,
    );
    let result = run(&plugin, source.as_ref(), target.as_ref(), &request).await;
    assert_eq!(
        result.status,
        TransferRunStatus::Succeeded,
        "{:?}",
        result.error
    );
    assert!(result.tables[0].created_table);
    assert_eq!(result.tables[0].rows_transferred, 3);
    assert_eq!(
        scalar(
            source.as_ref(),
            &format!("SELECT COUNT(*) FROM `{source_db}`.items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT COUNT(*) FROM `{target_db}`.copied_items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT name FROM `{target_db}`.copied_items WHERE id = 3")
        )
        .await,
        "O'Reilly"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT HEX(payload) FROM `{target_db}`.copied_items WHERE id = 5")
        )
        .await,
        "00FF"
    );

    execute(
        &plugin,
        source.as_ref(),
        "CREATE TABLE append_items (id INT PRIMARY KEY, name VARCHAR(100)); INSERT INTO append_items VALUES (7, 'append')",
    )
    .await;
    let append = make_mapped_request(
        &source_db,
        &target_db,
        "append_items",
        "copied_items",
        TransferContent::DataOnly,
    );
    let result = run(&plugin, source.as_ref(), target.as_ref(), &append).await;
    assert_eq!(
        result.status,
        TransferRunStatus::Succeeded,
        "{:?}",
        result.error
    );
    assert!(!result.tables[0].created_table);
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT COUNT(*) FROM `{target_db}`.copied_items")
        )
        .await,
        "4"
    );
    execute(
        &plugin,
        target.as_ref(),
        &format!("INSERT INTO `{target_db}`.copied_items (name) VALUES ('next')"),
    )
    .await;
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT id FROM `{target_db}`.copied_items WHERE name = 'next'")
        )
        .await,
        "8"
    );

    let columns = plugin
        .list_columns(target.as_ref(), &target_db, None, "copied_items")
        .await
        .expect("target columns");
    let created_at = columns
        .iter()
        .find(|column| column.name == "created_at")
        .expect("created_at");
    assert!(
        created_at.default_value.is_none(),
        "source defaults must not be copied"
    );
    drop_database(&plugin, source.as_ref(), &source_db).await;
    drop_database(&plugin, source.as_ref(), &target_db).await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

#[tokio::test]
async fn mysql_real_direct_transfer_write_failure_rolls_back_current_table() {
    let Some(config) = mysql_config() else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let source_db = unique_database("direct_failure_source");
    let target_db = unique_database("direct_failure_target");
    let plugin = MySqlPlugin::new();
    let mut source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let mut target = plugin
        .create_connection(config)
        .await
        .expect("target connect");
    setup_databases(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_db,
        &target_db,
    )
    .await;
    execute(&plugin, source.as_ref(), &format!("CREATE TABLE `{source_db}`.items (id INT PRIMARY KEY, name VARCHAR(20)); INSERT INTO `{source_db}`.items VALUES (1, 'one'), (2, 'two'), (3, 'three')")).await;
    execute(&plugin, target.as_ref(), &format!("CREATE TABLE `{target_db}`.items (id INT PRIMARY KEY, name VARCHAR(20)); INSERT INTO `{target_db}`.items VALUES (2, 'existing')")).await;

    let request = make_request(&source_db, &target_db, "items", TransferContent::DataOnly);
    let result = run(&plugin, source.as_ref(), target.as_ref(), &request).await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert_eq!(result.tables[0].rows_transferred, 0);
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT COUNT(*) FROM `{target_db}`.items")
        )
        .await,
        "1"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT name FROM `{target_db}`.items WHERE id = 2")
        )
        .await,
        "existing"
    );
    drop_database(&plugin, source.as_ref(), &source_db).await;
    drop_database(&plugin, source.as_ref(), &target_db).await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_real_direct_transfer_cancel_between_pages_rolls_back() {
    let Some(config) = mysql_config() else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let source_db = unique_database("direct_cancel_source");
    let target_db = unique_database("direct_cancel_target");
    let plugin = MySqlPlugin::new();
    let source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let target = plugin
        .create_connection(config.clone())
        .await
        .expect("target connect");
    setup_databases(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_db,
        &target_db,
    )
    .await;
    execute(&plugin, source.as_ref(), &format!("CREATE TABLE `{source_db}`.items (id INT PRIMARY KEY); INSERT INTO `{source_db}`.items SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5")).await;
    execute(
        &plugin,
        target.as_ref(),
        &format!("CREATE TABLE `{target_db}`.items (id INT PRIMARY KEY)"),
    )
    .await;
    let mut request = make_request(&source_db, &target_db, "items", TransferContent::DataOnly);
    let cancellation = request.cancellation.clone();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    request.progress = Some(sender);
    let task = tokio::spawn(async move {
        let plugin = MySqlPlugin::new();
        run(&plugin, source.as_ref(), target.as_ref(), &request).await
    });
    while let Some(event) = receiver.recv().await {
        if matches!(event, TransferProgressEvent::RowsTransferred { .. }) {
            cancellation.cancel();
            break;
        }
    }
    let result = task.await.expect("transfer task");
    assert_eq!(result.status, TransferRunStatus::Cancelled);

    let verify = plugin
        .create_connection(config)
        .await
        .expect("verification connect");
    assert_eq!(
        scalar(
            verify.as_ref(),
            &format!("SELECT COUNT(*) FROM `{target_db}`.items")
        )
        .await,
        "0"
    );
    drop_database(&plugin, verify.as_ref(), &source_db).await;
    drop_database(&plugin, verify.as_ref(), &target_db).await;
}

#[tokio::test]
async fn mysql_real_direct_transfer_unsafe_pages_fail_before_create() {
    let Some(config) = mysql_config() else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let source_db = unique_database("direct_unsafe_source");
    let target_db = unique_database("direct_unsafe_target");
    let plugin = MySqlPlugin::new();
    let mut source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let mut target = plugin
        .create_connection(config)
        .await
        .expect("target connect");
    setup_databases(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_db,
        &target_db,
    )
    .await;
    execute(&plugin, source.as_ref(), &format!("CREATE TABLE `{source_db}`.items (value VARCHAR(20)); INSERT INTO `{source_db}`.items VALUES ('a'), ('b'), ('c')")).await;

    let request = make_request(
        &source_db,
        &target_db,
        "items",
        TransferContent::StructureAndData,
    );
    let result = run(&plugin, source.as_ref(), target.as_ref(), &request).await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert_eq!(scalar(target.as_ref(), &format!("SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = '{target_db}' AND table_name = 'items'")).await, "0");
    drop_database(&plugin, source.as_ref(), &source_db).await;
    drop_database(&plugin, source.as_ref(), &target_db).await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

fn make_request(
    source: &str,
    target: &str,
    target_table: &str,
    content: TransferContent,
) -> TransferRequest {
    make_mapped_request(source, target, "items", target_table, content)
}

fn make_mapped_request(
    source: &str,
    target: &str,
    source_table: &str,
    target_table: &str,
    content: TransferContent,
) -> TransferRequest {
    TransferRequest::new(
        TransferEndpoint::new("direct-source", source, None),
        TransferEndpoint::new("direct-target", target, None),
        vec![TableTransferSpec::new(source_table, target_table)],
    )
    .content(content)
    .page_sizes(2, 1)
}

async fn run(
    plugin: &MySqlPlugin,
    source: &(dyn DbConnection + Send + Sync),
    target: &(dyn DbConnection + Send + Sync),
    request: &TransferRequest,
) -> TransferResult {
    execute_transfer(
        TransferConnection::new(plugin, source, &request.source),
        TransferConnection::new(plugin, target, &request.target),
        request,
    )
    .await
}

async fn setup_databases(
    plugin: &MySqlPlugin,
    source: &(dyn DbConnection + Send + Sync),
    target: &(dyn DbConnection + Send + Sync),
    source_db: &str,
    target_db: &str,
) {
    execute(plugin, source, &format!("DROP DATABASE IF EXISTS `{source_db}`; CREATE DATABASE `{source_db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci")).await;
    execute(plugin, target, &format!("DROP DATABASE IF EXISTS `{target_db}`; CREATE DATABASE `{target_db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci")).await;
    source
        .switch_database(source_db)
        .await
        .expect("source database");
    target
        .switch_database(target_db)
        .await
        .expect("target database");
}

async fn scalar(connection: &(dyn DbConnection + Send + Sync), sql: &str) -> String {
    let result = connection.query(sql).await.expect("scalar query");
    let SqlResult::Query(result) = result else {
        panic!("expected query result")
    };
    result.rows[0][0].clone().unwrap_or_default()
}
