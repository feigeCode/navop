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
use crate::real_databases::mysql::core_flow::{drop_database, execute, unique_database};

#[tokio::test]
async fn mysql_real_direct_transfer_to_postgres() {
    let (Some(mysql_config), Some(postgres_config)) = (mysql_config(), postgres_config()) else {
        eprintln!("skipping MySQL to PostgreSQL transfer: configure both test databases");
        return;
    };
    let source_db = unique_database("cross_pg_source");
    let target_schema = format!("navop_real_pg_{}_cross_mysql_target", std::process::id());
    let postgres_config = optional_database(&postgres_config, "postgres");
    let database = postgres_config
        .database
        .clone()
        .unwrap_or_else(|| "postgres".into());
    let mysql = MySqlPlugin::new();
    let postgres = PostgresPlugin::new();
    let mut source = mysql
        .create_connection(mysql_config)
        .await
        .expect("MySQL connect");
    let mut target = postgres
        .create_connection(postgres_config)
        .await
        .expect("PostgreSQL connect");
    execute(&mysql, source.as_ref(), &format!("DROP DATABASE IF EXISTS `{source_db}`; CREATE DATABASE `{source_db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci")).await;
    source
        .switch_database(&source_db)
        .await
        .expect("source database");
    execute(&mysql, source.as_ref(), "CREATE TABLE items (id INT PRIMARY KEY, name VARCHAR(100), payload BLOB, score DECIMAL(8,2)); INSERT INTO items VALUES (1, 'Alice', X'0001', 12.30), (2, 'O''Reilly', NULL, NULL), (3, '中文 🚀', X'00FF', -1.25)").await;
    postgres_execute(
        &postgres,
        target.as_ref(),
        &format!(
            "DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE; CREATE SCHEMA \"{target_schema}\""
        ),
    )
    .await;
    target
        .switch_schema(&target_schema)
        .await
        .expect("target schema");
    let request = TransferRequest::new(
        TransferEndpoint::new("mysql-source", &source_db, None),
        TransferEndpoint::new("postgres-target", &database, Some(target_schema.clone())),
        vec![TableTransferSpec::same("items")],
    )
    .content(TransferContent::StructureAndData)
    .page_sizes(2, 1);

    let result = execute_transfer(
        TransferConnection::new(&mysql, source.as_ref(), &request.source),
        TransferConnection::new(&postgres, target.as_ref(), &request.target),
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
            &format!("SELECT COUNT(*) FROM `{source_db}`.items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT COUNT(*) FROM \"{target_schema}\".items")
        )
        .await,
        "3"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT name FROM \"{target_schema}\".items WHERE id = 2")
        )
        .await,
        "O'Reilly"
    );
    assert_eq!(
        scalar(
            target.as_ref(),
            &format!("SELECT encode(payload, 'hex') FROM \"{target_schema}\".items WHERE id = 3")
        )
        .await,
        "00ff"
    );
    drop_database(&mysql, source.as_ref(), &source_db).await;
    postgres_execute(
        &postgres,
        target.as_ref(),
        &format!("DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE"),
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

async fn postgres_execute(
    plugin: &PostgresPlugin,
    connection: &(dyn DbConnection + Send + Sync),
    sql: &str,
) {
    let results = connection
        .execute(plugin, sql, ExecOptions::default())
        .await
        .expect("PostgreSQL setup should execute");
    assert!(
        !results.iter().any(SqlResult::is_error),
        "PostgreSQL setup should not report SQL errors: {results:?}"
    );
}
