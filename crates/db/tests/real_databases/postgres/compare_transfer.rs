use db::compare::{
    DataCompareOptions, DiffStatus, SchemaCompareOptions, SyncStatementKind,
    build_data_sync_plan_with_plugin, compare_data_rows, compare_schemas, rows_from_query_result,
    table_schema_from_columns,
};
use db::connection::DbConnection;
use db::executor::{ExecOptions, SqlResult};
use db::import_export::{CsvImportConfig, DataFormat, ImportConfig};
use db::plugin::DatabasePlugin;
use db::postgresql::PostgresPlugin;
use tokio_util::sync::CancellationToken;

use crate::real_databases::common::env::{optional_database, postgres_config, skip_database};
use crate::real_databases::postgres::core_flow::{
    drop_schema, execute, reset_schema, unique_schema,
};

/// 真实 PostgreSQL 上的结构/数据比较与勾选同步闭环：
/// 源表与目标表放在两个 schema 中，验证新增/修改/删除分类、计划生成、
/// 只执行默认勾选项（跳过 DELETE），以及 PG 方言语句可执行。
#[tokio::test]
async fn postgres_real_schema_and_data_compare_then_selected_sync_round_trip() {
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
    let database = config.database.clone().unwrap_or_else(|| "postgres".into());
    let source_schema = unique_schema("cmp_src");
    let target_schema = unique_schema("cmp_tgt");
    let plugin = PostgresPlugin::new();
    let mut connection = plugin
        .create_connection(config)
        .await
        .expect("PostgreSQL should connect");

    reset_schema(&plugin, connection.as_ref(), &source_schema).await;
    reset_schema(&plugin, connection.as_ref(), &target_schema).await;
    execute(
        &plugin,
        connection.as_ref(),
        &source_table_sql(&source_schema),
    )
    .await;
    execute(
        &plugin,
        connection.as_ref(),
        &target_table_sql(&target_schema),
    )
    .await;

    let source_columns = plugin
        .list_columns(
            connection.as_ref(),
            &database,
            Some(source_schema.clone()),
            "people",
        )
        .await
        .expect("source columns");
    let target_columns = plugin
        .list_columns(
            connection.as_ref(),
            &database,
            Some(target_schema.clone()),
            "people",
        )
        .await
        .expect("target columns");
    let source_table = table_schema_from_columns("people", &source_columns);
    let target_table = table_schema_from_columns("people", &target_columns);

    let schema_diff = compare_schemas(
        vec![source_table.clone()],
        vec![target_table],
        SchemaCompareOptions::default(),
    )
    .expect("schema comparison should succeed");
    assert_eq!(schema_diff.table_diffs.len(), 1);
    assert_eq!(schema_diff.table_diffs[0].status, DiffStatus::Modified);
    assert!(
        schema_diff.table_diffs[0]
            .column_diffs
            .iter()
            .any(|diff| diff.name == "active" && diff.status == DiffStatus::Removed),
        "目标多出的 active 列应被识别为 Removed：{:?}",
        schema_diff.table_diffs[0].column_diffs
    );

    let columns = source_table
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    let source_rows = query_rows(
        connection.as_ref(),
        &format!(
            "SELECT id, name, score, payload, height FROM \"{source_schema}\".people ORDER BY id"
        ),
    )
    .await;
    let target_rows = query_rows(
        connection.as_ref(),
        &format!(
            "SELECT id, name, score, payload, height FROM \"{target_schema}\".people ORDER BY id"
        ),
    )
    .await;
    let mut data_diff = compare_data_rows(
        source_rows,
        target_rows,
        DataCompareOptions {
            source_table: "people".to_string(),
            target_table: "people".to_string(),
            key_columns: vec!["id".to_string()],
            columns: columns.clone(),
        },
    )
    .expect("data comparison should succeed");
    data_diff.column_types = source_columns
        .iter()
        .map(|column| (column.name.clone(), column.data_type.clone()))
        .collect();
    assert_eq!(data_diff.added.len(), 1, "{:?}", data_diff.added);
    assert_eq!(
        data_diff.added[0]
            .get("id")
            .and_then(|value| value.as_i64()),
        Some(3)
    );
    assert_eq!(data_diff.removed.len(), 1);
    assert_eq!(
        data_diff.removed[0]
            .get("id")
            .and_then(|value| value.as_i64()),
        Some(4)
    );
    assert_eq!(data_diff.modified.len(), 1);
    assert_eq!(
        data_diff.modified[0]
            .key_values
            .get("id")
            .and_then(|value| value.as_i64()),
        Some(2)
    );
    assert!(data_diff.modified[0].changes.contains_key("score"));

    let sync_plan =
        build_data_sync_plan_with_plugin(&data_diff, &database, Some(&target_schema), &plugin);
    assert_eq!(sync_plan.summary.insert_count, 1);
    assert_eq!(sync_plan.summary.update_count, 1);
    assert_eq!(sync_plan.summary.delete_count, 1);
    assert_eq!(sync_plan.summary.total_count, 3);
    for statement in &sync_plan.statements {
        let is_delete = matches!(statement.kind, SyncStatementKind::Delete);
        if is_delete {
            assert!(statement.destructive);
            assert!(!statement.selected_by_default);
            assert!(statement.sql.contains("WHERE"));
        } else {
            assert!(statement.selected_by_default);
            assert!(!statement.destructive);
        }
    }

    let selected_sql = sync_plan
        .statements
        .iter()
        .filter(|statement| statement.selected_by_default)
        .map(|statement| statement.sql.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = connection
        .execute(&plugin, &selected_sql, ExecOptions::default())
        .await
        .expect("selected sync statements should execute on PostgreSQL");
    let after_diff = compare_data_rows(
        query_rows(
            connection.as_ref(),
            &format!("SELECT id, name, score, payload, height FROM \"{source_schema}\".people ORDER BY id"),
        )
        .await,
        query_rows(
            connection.as_ref(),
            &format!("SELECT id, name, score, payload, height FROM \"{target_schema}\".people ORDER BY id"),
        )
        .await,
        DataCompareOptions {
            source_table: "people".to_string(),
            target_table: "people".to_string(),
            key_columns: vec!["id".to_string()],
            columns: columns.clone(),
        },
    )
    .expect("post-sync comparison should succeed");
    assert!(after_diff.added.is_empty());
    assert!(after_diff.modified.is_empty());
    assert_eq!(after_diff.removed.len(), 1, "跳过 DELETE 后删除项应保留");

    let delete_sql = sync_plan
        .statements
        .iter()
        .find(|statement| matches!(statement.kind, SyncStatementKind::Delete))
        .map(|statement| statement.sql.clone())
        .expect("plan should retain the destructive delete statement");
    execute(&plugin, connection.as_ref(), &delete_sql).await;
    let final_diff = compare_data_rows(
        query_rows(
            connection.as_ref(),
            &format!("SELECT id, name, score, payload, height FROM \"{source_schema}\".people ORDER BY id"),
        )
        .await,
        query_rows(
            connection.as_ref(),
            &format!("SELECT id, name, score, payload, height FROM \"{target_schema}\".people ORDER BY id"),
        )
        .await,
        DataCompareOptions {
            source_table: "people".to_string(),
            target_table: "people".to_string(),
            key_columns: vec!["id".to_string()],
            columns,
        },
    )
    .expect("final comparison should succeed");
    assert!(final_diff.added.is_empty());
    assert!(final_diff.removed.is_empty());
    assert!(final_diff.modified.is_empty());

    drop_schema(&plugin, connection.as_ref(), &source_schema).await;
    drop_schema(&plugin, connection.as_ref(), &target_schema).await;
    connection.disconnect().await.expect("disconnect");
}

/// 真实 PostgreSQL 事务回滚：批量导入中途主键冲突时整批回滚，
/// 原表数据保持完整且不误报已提交行数。
#[tokio::test]
async fn postgres_transactional_import_failure_keeps_original_rows() {
    let Some(fixture) = ledger_fixture("rollback").await else {
        return;
    };
    let schema = fixture.schema.clone();

    let imported = fixture
        .plugin
        .import_data(
            fixture.connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Csv,
                database: fixture.database.clone(),
                schema: Some(schema.clone()),
                table: Some("ledger".into()),
                stop_on_error: true,
                use_transaction: true,
                truncate_before_import: false,
                csv_config: Some(CsvImportConfig::default()),
                ..Default::default()
            },
            // 第一行成功写入后才遇到主键冲突：验证已写入的行也一起回滚。
            "id,amount\n5,five\n1,dup\n",
        )
        .await
        .expect("import should report row failure in result");

    assert!(!imported.success, "主键冲突必须让整个导入失败");
    assert_eq!(0, imported.rows_imported, "事务回滚后不得报告已提交行");
    assert!(!imported.truncated_before_import);
    assert!(
        imported
            .errors
            .iter()
            .any(|error| error.contains("Record 3") && error.contains("duplicate key")),
        "错误必须定位到失败行并保留驱动原因：{:?}",
        imported.errors
    );
    assert_ledger_rows(&fixture, vec![(1, "first")]).await;
    fixture.close().await;
}

/// 真实 PostgreSQL 取消：导入开始前已取消时不得清表、不得写入。
#[tokio::test]
async fn postgres_cancelled_import_leaves_table_untouched() {
    let Some(fixture) = ledger_fixture("cancel").await else {
        return;
    };
    let schema = fixture.schema.clone();

    let token = CancellationToken::new();
    token.cancel();
    let imported = fixture
        .plugin
        .import_data(
            fixture.connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Csv,
                database: fixture.database.clone(),
                schema: Some(schema),
                table: Some("ledger".into()),
                stop_on_error: true,
                use_transaction: true,
                truncate_before_import: true,
                csv_config: Some(CsvImportConfig::default()),
                cancellation: Some(token),
                ..Default::default()
            },
            "id,amount\n2,second\n",
        )
        .await
        .expect("cancelled import should not fail the caller");

    assert!(imported.cancelled);
    assert!(!imported.success);
    assert!(!imported.truncated_before_import);
    assert_eq!(0, imported.rows_imported);
    assert_ledger_rows(&fixture, vec![(1, "first")]).await;
    fixture.close().await;
}

struct LedgerFixture {
    plugin: PostgresPlugin,
    connection: Box<dyn DbConnection + Send + Sync>,
    database: String,
    schema: String,
}

impl LedgerFixture {
    async fn close(mut self) {
        drop_schema(&self.plugin, self.connection.as_ref(), &self.schema).await;
        self.connection
            .disconnect()
            .await
            .expect("should disconnect");
    }
}

async fn ledger_fixture(slug: &str) -> Option<LedgerFixture> {
    let Some(config) = postgres_config() else {
        skip_database(
            "PostgreSQL",
            "ONETCLI_TEST_POSTGRES_PASSWORD (empty string is valid)",
        );
        return None;
    };
    let config = optional_database(
        &config,
        &std::env::var("ONETCLI_TEST_POSTGRES_DATABASE").unwrap_or_else(|_| "postgres".to_string()),
    );
    let database = config.database.clone().unwrap_or_else(|| "postgres".into());
    let schema = unique_schema(slug);
    let plugin = PostgresPlugin::new();
    let connection = plugin
        .create_connection(config)
        .await
        .expect("PostgreSQL should connect");
    reset_schema(&plugin, connection.as_ref(), &schema).await;
    execute(
        &plugin,
        connection.as_ref(),
        &format!(
            "CREATE TABLE \"{schema}\".ledger (id INTEGER PRIMARY KEY, amount TEXT NOT NULL);\n\
             INSERT INTO \"{schema}\".ledger VALUES (1, 'first');"
        ),
    )
    .await;
    Some(LedgerFixture {
        plugin,
        connection,
        database,
        schema,
    })
}

async fn assert_ledger_rows(fixture: &LedgerFixture, expected: Vec<(i64, &str)>) {
    let rows = query_rows(
        fixture.connection.as_ref(),
        &format!(
            "SELECT id, amount FROM \"{}\".ledger ORDER BY id",
            fixture.schema
        ),
    )
    .await;
    assert_eq!(rows.len(), expected.len(), "失败导入不得留下部分数据");
    for (row, (id, amount)) in rows.iter().zip(expected) {
        assert_eq!(row.get("id").and_then(|value| value.as_i64()), Some(id));
        assert_eq!(
            row.get("amount").and_then(|value| value.as_str()),
            Some(amount)
        );
    }
}

async fn query_rows(
    connection: &(dyn DbConnection + Send + Sync),
    sql: &str,
) -> Vec<db::compare::RowData> {
    let result = connection.query(sql).await.expect("compare query");
    let SqlResult::Query(result) = result else {
        panic!("compare query should return rows: {sql}")
    };
    rows_from_query_result(&result).expect("query result should convert to compare rows")
}

fn source_table_sql(schema: &str) -> String {
    format!(
        "CREATE TABLE \"{schema}\".people (\n\
         id INTEGER PRIMARY KEY, name TEXT NOT NULL, score NUMERIC(8,2),\n\
         payload BYTEA, height NUMERIC(8,2));\n\
         CREATE UNIQUE INDEX idx_people_name ON \"{schema}\".people(name);\n\
         INSERT INTO \"{schema}\".people VALUES\n\
         (1, 'Alice', 91.50, '\\x000102ff'::bytea, 170.20),\n\
         (2, '中文 🚀', NULL, '\\x'::bytea, NULL),\n\
         (3, 'O''Reilly', 72.00, '\\xff'::bytea, -3.25);"
    )
}

fn target_table_sql(schema: &str) -> String {
    format!(
        "CREATE TABLE \"{schema}\".people (\n\
         id INTEGER PRIMARY KEY, name TEXT NOT NULL, score NUMERIC(8,2),\n\
         payload BYTEA, height NUMERIC(8,2), active BOOLEAN DEFAULT false);\n\
         CREATE UNIQUE INDEX idx_people_name ON \"{schema}\".people(name);\n\
         INSERT INTO \"{schema}\".people (id, name, score, payload, height, active) VALUES\n\
         (1, 'Alice', 91.50, '\\x000102ff'::bytea, 170.20, true),\n\
         (2, '中文 🚀', 88.00, '\\x'::bytea, NULL, false),\n\
         (4, 'Deleted', NULL, NULL, NULL, false);"
    )
}
