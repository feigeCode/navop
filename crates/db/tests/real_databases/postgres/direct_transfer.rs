use db::connection::DbConnection;
use db::executor::SqlResult;
use db::plugin::DatabasePlugin;
use db::postgresql::PostgresPlugin;
use db::transfer::{
    TableTransferSpec, TransferConnection, TransferContent, TransferEndpoint,
    TransferProgressEvent, TransferRequest, TransferResult, TransferRunStatus, execute_transfer,
};

use crate::real_databases::common::env::{optional_database, postgres_config, skip_database};
use crate::real_databases::postgres::core_flow::{
    drop_schema, execute, reset_schema, unique_schema,
};

#[tokio::test]
async fn postgres_real_direct_transfer_create_append_pages_and_sequence() {
    let Some(config) = postgres_config() else {
        skip_database("PostgreSQL", "ONETCLI_TEST_POSTGRES_PASSWORD");
        return;
    };
    let config = optional_database(&config, "postgres");
    let database = config.database.clone().unwrap_or_else(|| "postgres".into());
    let source_schema = unique_schema("direct_create_source");
    let target_schema = unique_schema("direct_create_target");
    let plugin = PostgresPlugin::new();
    let mut source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let mut target = plugin
        .create_connection(config)
        .await
        .expect("target connect");
    setup_schemas(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_schema,
        &target_schema,
    )
    .await;
    execute(&plugin, source.as_ref(), "CREATE TABLE items (id SERIAL PRIMARY KEY, name TEXT, payload BYTEA, score NUMERIC(8,2), active BOOLEAN, created_at TIMESTAMPTZ DEFAULT now()); INSERT INTO items (id, name, payload, score, active) VALUES (1, 'Alice', '\\x0001', 12.30, true), (3, 'O''Reilly', NULL, NULL, false), (5, '中文 🚀', '\\x00ff', -1.25, NULL)").await;

    let request = make_request(
        &database,
        &source_schema,
        &target_schema,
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
            &format!("SELECT COUNT(*) FROM \"{source_schema}\".items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT COUNT(*) FROM \"{target_schema}\".copied_items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT name FROM \"{target_schema}\".copied_items WHERE id = 3")
        )
        .await,
        "O'Reilly"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!(
                "SELECT encode(payload, 'hex') FROM \"{target_schema}\".copied_items WHERE id = 5"
            )
        )
        .await,
        "00ff"
    );

    execute(
        &plugin,
        source.as_ref(),
        "CREATE TABLE append_items (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO append_items VALUES (7, 'append')",
    )
    .await;
    let append = make_mapped_request(
        &database,
        &source_schema,
        &target_schema,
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
            &format!("SELECT COUNT(*) FROM \"{target_schema}\".copied_items")
        )
        .await,
        "4"
    );
    execute(
        &plugin,
        target.as_ref(),
        "INSERT INTO copied_items (name) VALUES ('next')",
    )
    .await;
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT id FROM \"{target_schema}\".copied_items WHERE name = 'next'")
        )
        .await,
        "8"
    );

    let columns = plugin
        .list_columns(
            target.as_ref(),
            &database,
            Some(target_schema.clone()),
            "copied_items",
        )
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
    drop_schema(&plugin, source.as_ref(), &source_schema).await;
    drop_schema(&plugin, source.as_ref(), &target_schema).await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

#[tokio::test]
async fn postgres_real_direct_transfer_write_failure_rolls_back_current_table() {
    let Some(config) = postgres_config() else {
        skip_database("PostgreSQL", "ONETCLI_TEST_POSTGRES_PASSWORD");
        return;
    };
    let config = optional_database(&config, "postgres");
    let database = config.database.clone().unwrap_or_else(|| "postgres".into());
    let source_schema = unique_schema("direct_failure_source");
    let target_schema = unique_schema("direct_failure_target");
    let plugin = PostgresPlugin::new();
    let mut source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let mut target = plugin
        .create_connection(config)
        .await
        .expect("target connect");
    setup_schemas(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_schema,
        &target_schema,
    )
    .await;
    execute(&plugin, source.as_ref(), "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO items VALUES (1, 'one'), (2, 'two'), (3, 'three')").await;
    execute(&plugin, target.as_ref(), "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO items VALUES (2, 'existing')").await;

    let request = make_request(
        &database,
        &source_schema,
        &target_schema,
        "items",
        TransferContent::DataOnly,
    );
    let result = run(&plugin, source.as_ref(), target.as_ref(), &request).await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert_eq!(result.tables[0].rows_transferred, 0);
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT COUNT(*) FROM \"{target_schema}\".items")
        )
        .await,
        "1"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT name FROM \"{target_schema}\".items WHERE id = 2")
        )
        .await,
        "existing"
    );
    drop_schema(&plugin, source.as_ref(), &source_schema).await;
    drop_schema(&plugin, source.as_ref(), &target_schema).await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_real_direct_transfer_cancel_between_pages_rolls_back() {
    let Some(config) = postgres_config() else {
        skip_database("PostgreSQL", "ONETCLI_TEST_POSTGRES_PASSWORD");
        return;
    };
    let config = optional_database(&config, "postgres");
    let database = config.database.clone().unwrap_or_else(|| "postgres".into());
    let source_schema = unique_schema("direct_cancel_source");
    let target_schema = unique_schema("direct_cancel_target");
    let plugin = PostgresPlugin::new();
    let source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let target = plugin
        .create_connection(config.clone())
        .await
        .expect("target connect");
    setup_schemas(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_schema,
        &target_schema,
    )
    .await;
    execute(&plugin, source.as_ref(), "CREATE TABLE items (id INTEGER PRIMARY KEY); INSERT INTO items SELECT generate_series(1, 100)").await;
    execute(
        &plugin,
        target.as_ref(),
        "CREATE TABLE items (id INTEGER PRIMARY KEY)",
    )
    .await;
    let mut request = make_request(
        &database,
        &source_schema,
        &target_schema,
        "items",
        TransferContent::DataOnly,
    );
    let cancellation = request.cancellation.clone();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    request.progress = Some(sender);
    let task = tokio::spawn(async move {
        let plugin = PostgresPlugin::new();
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
            &format!("SELECT COUNT(*) FROM \"{target_schema}\".items")
        )
        .await,
        "0"
    );
    drop_schema(&plugin, verify.as_ref(), &source_schema).await;
    drop_schema(&plugin, verify.as_ref(), &target_schema).await;
}

#[tokio::test]
async fn postgres_real_direct_transfer_unsafe_pages_fail_before_create() {
    let Some(config) = postgres_config() else {
        skip_database("PostgreSQL", "ONETCLI_TEST_POSTGRES_PASSWORD");
        return;
    };
    let config = optional_database(&config, "postgres");
    let database = config.database.clone().unwrap_or_else(|| "postgres".into());
    let source_schema = unique_schema("direct_unsafe_source");
    let target_schema = unique_schema("direct_unsafe_target");
    let plugin = PostgresPlugin::new();
    let mut source = plugin
        .create_connection(config.clone())
        .await
        .expect("source connect");
    let mut target = plugin
        .create_connection(config)
        .await
        .expect("target connect");
    setup_schemas(
        &plugin,
        source.as_ref(),
        target.as_ref(),
        &source_schema,
        &target_schema,
    )
    .await;
    execute(
        &plugin,
        source.as_ref(),
        "CREATE TABLE items (value TEXT); INSERT INTO items VALUES ('a'), ('b'), ('c')",
    )
    .await;

    let request = make_request(
        &database,
        &source_schema,
        &target_schema,
        "items",
        TransferContent::StructureAndData,
    );
    let result = run(&plugin, source.as_ref(), target.as_ref(), &request).await;

    assert_eq!(result.status, TransferRunStatus::Failed);
    assert_eq!(scalar(target.as_ref(), &format!("SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = '{target_schema}' AND table_name = 'items'")).await, "0");
    drop_schema(&plugin, source.as_ref(), &source_schema).await;
    drop_schema(&plugin, source.as_ref(), &target_schema).await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

fn make_request(
    database: &str,
    source: &str,
    target: &str,
    target_table: &str,
    content: TransferContent,
) -> TransferRequest {
    make_mapped_request(database, source, target, "items", target_table, content)
}

fn make_mapped_request(
    database: &str,
    source: &str,
    target: &str,
    source_table: &str,
    target_table: &str,
    content: TransferContent,
) -> TransferRequest {
    TransferRequest::new(
        TransferEndpoint::new("direct-source", database, Some(source.into())),
        TransferEndpoint::new("direct-target", database, Some(target.into())),
        vec![TableTransferSpec::new(source_table, target_table)],
    )
    .content(content)
    .page_sizes(2, 1)
}

async fn run(
    plugin: &PostgresPlugin,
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

async fn setup_schemas(
    plugin: &PostgresPlugin,
    source: &(dyn DbConnection + Send + Sync),
    target: &(dyn DbConnection + Send + Sync),
    source_schema: &str,
    target_schema: &str,
) {
    reset_schema(plugin, source, source_schema).await;
    reset_schema(plugin, target, target_schema).await;
    source
        .switch_schema(source_schema)
        .await
        .expect("source schema");
    target
        .switch_schema(target_schema)
        .await
        .expect("target schema");
}

async fn scalar(connection: &(dyn DbConnection + Send + Sync), sql: &str) -> String {
    let result = connection.query(sql).await.expect("scalar query");
    let SqlResult::Query(result) = result else {
        panic!("expected query result")
    };
    result.rows[0][0].clone().unwrap_or_default()
}
