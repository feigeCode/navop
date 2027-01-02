use db::connection::DbConnection;
use db::executor::{ExecOptions, SqlResult};
use db::mysql::MySqlPlugin;
use db::plugin::DatabasePlugin;
use db::postgresql::PostgresPlugin;
use db::transfer::{
    TableTransferSpec, TransferConnection, TransferContent, TransferEndpoint, TransferRequest,
    TransferRunStatus, execute_transfer,
};

use crate::real_databases::common::env::{mysql_config, optional_database, postgres_config};
use crate::real_databases::postgres::core_flow::{
    drop_schema, execute, reset_schema, unique_schema,
};

#[tokio::test]
async fn postgres_real_direct_transfer_to_mysql() {
    let (Some(postgres_config), Some(mysql_config)) = (postgres_config(), mysql_config()) else {
        eprintln!("skipping PostgreSQL to MySQL transfer: configure both test databases");
        return;
    };
    let source_schema = unique_schema("cross_mysql_source");
    let target_db = format!("navop_real_mysql_{}_cross_pg_target", std::process::id());
    let postgres_config = optional_database(&postgres_config, "postgres");
    let database = postgres_config
        .database
        .clone()
        .unwrap_or_else(|| "postgres".into());
    let postgres = PostgresPlugin::new();
    let mysql = MySqlPlugin::new();
    let mut source = postgres
        .create_connection(postgres_config)
        .await
        .expect("PostgreSQL connect");
    let mut target = mysql
        .create_connection(mysql_config)
        .await
        .expect("MySQL connect");
    reset_schema(&postgres, source.as_ref(), &source_schema).await;
    source
        .switch_schema(&source_schema)
        .await
        .expect("source schema");
    execute(&postgres, source.as_ref(), "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT, payload BYTEA, score NUMERIC(8,2)); INSERT INTO items VALUES (1, 'Alice', '\\x0001', 12.30), (2, 'O''Reilly', NULL, NULL), (3, '中文 🚀', '\\x00ff', -1.25)").await;
    mysql_execute(&mysql, target.as_ref(), &format!("DROP DATABASE IF EXISTS `{target_db}`; CREATE DATABASE `{target_db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci")).await;
    target
        .switch_database(&target_db)
        .await
        .expect("target database");
    let request = TransferRequest::new(
        TransferEndpoint::new("postgres-source", &database, Some(source_schema.clone())),
        TransferEndpoint::new("mysql-target", &target_db, None),
        vec![TableTransferSpec::same("items")],
    )
    .content(TransferContent::StructureAndData)
    .page_sizes(2, 1);

    let result = execute_transfer(
        TransferConnection::new(&postgres, source.as_ref(), &request.source),
        TransferConnection::new(&mysql, target.as_ref(), &request.target),
        &request,
    )
    .await;

    assert_eq!(
        result.status,
        TransferRunStatus::Succeeded,
        "{:?}",
        result.error
    );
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
            &format!("SELECT COUNT(*) FROM `{target_db}`.items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT name FROM `{target_db}`.items WHERE id = 2")
        )
        .await,
        "O'Reilly"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT HEX(payload) FROM `{target_db}`.items WHERE id = 3")
        )
        .await,
        "00FF"
    );
    drop_schema(&postgres, source.as_ref(), &source_schema).await;
    mysql_execute(
        &mysql,
        target.as_ref(),
        &format!("DROP DATABASE IF EXISTS `{target_db}`"),
    )
    .await;
    source.disconnect().await.expect("source disconnect");
    target.disconnect().await.expect("target disconnect");
}

async fn scalar(connection: &(dyn DbConnection + Send + Sync), sql: &str) -> String {
    let result = connection.query(sql).await.expect("scalar query");
    let SqlResult::Query(result) = result else {
        panic!("expected query result")
    };
    result.rows[0][0].clone().unwrap_or_default()
}

async fn mysql_execute(
    plugin: &MySqlPlugin,
    connection: &(dyn DbConnection + Send + Sync),
    sql: &str,
) {
    let results = connection
        .execute(plugin, sql, ExecOptions::default())
        .await
        .expect("MySQL setup should execute");
    assert!(
        !results.iter().any(SqlResult::is_error),
        "MySQL setup should not report SQL errors: {results:?}"
    );
}
