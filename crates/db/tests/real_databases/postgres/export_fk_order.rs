use db::executor::ExecOptions;
use db::import_export::{DataFormat, ExportConfig};
use db::plugin::DatabasePlugin;
use db::postgresql::PostgresPlugin;

use crate::real_databases::common::env::{optional_database, postgres_config, skip_database};
use crate::real_databases::postgres::core_flow::{execute, reset_schema, unique_schema};

/// 结构+数据转储在执行时必须能按外键依赖顺序回放。
///
/// `orders` 按名称排在 `users` 之前，但它的外键指向 `users`；因此转储
/// 必须把被引用表排在前面（或把外键约束延后），否则回放时会报
/// `relation "users" does not exist` / 外键约束冲突。
#[tokio::test]
async fn postgres_real_schema_dump_restores_foreign_key_tables_in_dependency_order() {
    let Some(config) = postgres_config() else {
        skip_database(
            "PostgreSQL",
            "ONETCLI_TEST_POSTGRES_PASSWORD (empty string is valid)",
        );
        return;
    };
    let config = optional_database(
        &config,
        &std::env::var("ONETCLI_TEST_POSTGRES_DATABASE").unwrap_or_else(|_| "postgres".to_string()),
    );
    let schema = unique_schema("fk_dump");
    let plugin = PostgresPlugin::new();
    let mut connection = plugin
        .create_connection(config)
        .await
        .expect("PostgreSQL should connect");
    reset_schema(&plugin, connection.as_ref(), &schema).await;

    execute(
        &plugin,
        connection.as_ref(),
        &format!(
            r#"CREATE TABLE "{schema}".users (id INT PRIMARY KEY, name TEXT);
CREATE TABLE "{schema}".orders (
    id INT PRIMARY KEY,
    user_id INT NOT NULL REFERENCES "{schema}".users(id)
);
INSERT INTO "{schema}".users VALUES (1, 'alice');
INSERT INTO "{schema}".orders VALUES (10, 1);"#
        ),
    )
    .await;

    let database = connection
        .current_database()
        .await
        .expect("current database")
        .unwrap_or_default();
    let tables = plugin
        .list_tables(connection.as_ref(), &database, Some(schema.clone()))
        .await
        .expect("list tables")
        .into_iter()
        .map(|table| table.name)
        .collect::<Vec<_>>();
    // 名称顺序必然是 orders 在 users 之前，依赖顺序恰好相反。
    assert_eq!(vec!["orders", "users"], tables);

    let dump = plugin
        .export_data(
            connection.as_ref(),
            &ExportConfig {
                format: DataFormat::Sql,
                database,
                schema: Some(schema.clone()),
                tables,
                columns: None,
                include_schema: true,
                include_data: true,
                rows_per_statement: 100,
                ..Default::default()
            },
        )
        .await
        .expect("export schema dump");
    assert!(dump.output.contains("INSERT INTO"));

    // 用同一 schema 干净回放：先删掉再按转储重建。
    execute(
        &plugin,
        connection.as_ref(),
        &format!("DROP SCHEMA \"{schema}\" CASCADE;\nCREATE SCHEMA \"{schema}\";"),
    )
    .await;
    let replay = connection
        .execute(&plugin, &dump.output, ExecOptions::default())
        .await;
    let results = replay.unwrap_or_else(|error| {
        panic!(
            "schema dump should replay: {error}\n--- dump ---\n{}",
            dump.output
        )
    });
    if let Some(error) = results.iter().find_map(|result| match result {
        db::executor::SqlResult::Error(error) => Some(error.clone()),
        _ => None,
    }) {
        panic!(
            "schema dump should replay without SQL errors: {error:?}\n--- dump ---\n{}",
            dump.output
        );
    }

    let restored = connection
        .query(&format!(
            "SELECT (SELECT COUNT(*) FROM \"{schema}\".users) || '/' || (SELECT COUNT(*) FROM \"{schema}\".orders)"
        ))
        .await
        .expect("count restored rows");
    let db::executor::SqlResult::Query(restored) = restored else {
        panic!("count query should return rows");
    };
    assert_eq!("1/1", restored.rows[0][0].as_deref().unwrap_or_default());

    // 清场。
    execute(
        &plugin,
        connection.as_ref(),
        &format!("DROP SCHEMA \"{schema}\" CASCADE;"),
    )
    .await;
    connection.disconnect().await.expect("disconnect");
}
