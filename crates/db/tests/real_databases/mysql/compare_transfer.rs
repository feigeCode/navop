use db::compare::{
    DataCompareOptions, DiffStatus, SchemaCompareOptions, SyncStatementKind,
    build_data_sync_plan_with_plugin, compare_data_rows, compare_schemas, rows_from_query_result,
    table_schema_from_columns,
};
use db::connection::DbConnection;
use db::executor::SqlResult;
use db::import_export::{CsvImportConfig, DataFormat, ImportConfig};
use db::mysql::MySqlPlugin;
use db::plugin::DatabasePlugin;
use tokio_util::sync::CancellationToken;

use crate::real_databases::common::env::{mysql_config, skip_database};
use crate::real_databases::mysql::core_flow::{drop_database, execute, unique_database};

type Connection = Box<dyn DbConnection + Send + Sync>;

async fn connect() -> Option<(MySqlPlugin, Connection)> {
    let config = mysql_config()?;
    let plugin = MySqlPlugin::new();
    let connection = plugin
        .create_connection(config)
        .await
        .expect("MySQL should connect");
    Some((plugin, connection))
}

/// 真实 MySQL 上的结构/数据比较与勾选同步闭环：
/// 源库与目标库各建 `people` 表，验证列差异识别、数据分类、计划生成
/// （反引号方言），以及只执行默认勾选项后再次比较的结果。
#[tokio::test]
async fn mysql_real_schema_and_data_compare_then_selected_sync_round_trip() {
    let Some((plugin, mut connection)) = connect().await else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let source_db = unique_database("cmp_src");
    let target_db = unique_database("cmp_tgt");
    execute(&plugin, connection.as_ref(), &source_table_sql(&source_db)).await;
    execute(&plugin, connection.as_ref(), &target_table_sql(&target_db)).await;

    let source_columns = plugin
        .list_columns(connection.as_ref(), &source_db, None, "people")
        .await
        .expect("source columns");
    let target_columns = plugin
        .list_columns(connection.as_ref(), &target_db, None, "people")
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
    let mut data_diff = compare_data_rows(
        query_rows(connection.as_ref(), &source_rows_sql(&source_db)).await,
        query_rows(connection.as_ref(), &source_rows_sql(&target_db)).await,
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

    let sync_plan = build_data_sync_plan_with_plugin(&data_diff, &target_db, None, &plugin);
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
    execute(&plugin, connection.as_ref(), &selected_sql).await;
    let after_diff = compare_data_rows(
        query_rows(connection.as_ref(), &source_rows_sql(&source_db)).await,
        query_rows(connection.as_ref(), &source_rows_sql(&target_db)).await,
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
        query_rows(connection.as_ref(), &source_rows_sql(&source_db)).await,
        query_rows(connection.as_ref(), &source_rows_sql(&target_db)).await,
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

    drop_database(&plugin, connection.as_ref(), &source_db).await;
    drop_database(&plugin, connection.as_ref(), &target_db).await;
    connection.disconnect().await.expect("disconnect");
}

/// 真实 MySQL（InnoDB）事务回滚：批量导入中途主键冲突时整批回滚，
/// 包括冲突前已成功执行的 INSERT。
#[tokio::test]
async fn mysql_transactional_import_failure_keeps_original_rows() {
    let Some((plugin, mut connection)) = connect().await else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let database = unique_database("tx");
    setup_ledger(&plugin, connection.as_ref(), &database).await;

    let imported = plugin
        .import_data(
            connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Csv,
                database: database.clone(),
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
            .any(|error| error.contains("Record 3") && error.contains("Duplicate entry")),
        "错误必须定位到失败行并保留驱动原因：{:?}",
        imported.errors
    );
    assert_ledger_rows(connection.as_ref(), &database).await;

    drop_database(&plugin, connection.as_ref(), &database).await;
    connection.disconnect().await.expect("disconnect");
}

/// 真实 MySQL：清表 + 导入无法原子回滚时，在未显式允许部分提交的情况下，
/// 必须在执行任何语句前失败，原表数据保持完整。
#[tokio::test]
async fn mysql_truncate_with_transaction_requires_explicit_partial_commit() {
    let Some((plugin, mut connection)) = connect().await else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let database = unique_database("partial");
    setup_ledger(&plugin, connection.as_ref(), &database).await;

    let error = plugin
        .import_data(
            connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Csv,
                database: database.clone(),
                table: Some("ledger".into()),
                stop_on_error: true,
                use_transaction: true,
                truncate_before_import: true,
                allow_partial_commit: false,
                csv_config: Some(CsvImportConfig::default()),
                ..Default::default()
            },
            "id,amount\n2,second\n",
        )
        .await
        .expect_err("MySQL 无法原子清表时必须拒绝执行");
    assert!(
        error.to_string().contains("atomically"),
        "错误应说明原子性限制：{error}"
    );
    assert_ledger_rows(connection.as_ref(), &database).await;

    drop_database(&plugin, connection.as_ref(), &database).await;
    connection.disconnect().await.expect("disconnect");
}

/// 真实 MySQL：导入开始前已取消时不得写入任何行。
#[tokio::test]
async fn mysql_cancelled_import_leaves_table_untouched() {
    let Some((plugin, mut connection)) = connect().await else {
        skip_database("MySQL", "ONETCLI_TEST_MYSQL_PASSWORD");
        return;
    };
    let database = unique_database("cancel");
    setup_ledger(&plugin, connection.as_ref(), &database).await;

    let token = CancellationToken::new();
    token.cancel();
    let imported = plugin
        .import_data(
            connection.as_ref(),
            &ImportConfig {
                format: DataFormat::Csv,
                database: database.clone(),
                table: Some("ledger".into()),
                stop_on_error: true,
                use_transaction: true,
                truncate_before_import: false,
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
    assert_eq!(0, imported.rows_imported);
    assert_ledger_rows(connection.as_ref(), &database).await;

    drop_database(&plugin, connection.as_ref(), &database).await;
    connection.disconnect().await.expect("disconnect");
}

async fn setup_ledger(
    plugin: &MySqlPlugin,
    connection: &(dyn DbConnection + Send + Sync),
    database: &str,
) {
    execute(
        plugin,
        connection,
        &format!(
            "CREATE DATABASE `{database}`;\n\
             CREATE TABLE `{database}`.`ledger` (\
                 id INT PRIMARY KEY, amount VARCHAR(64) NOT NULL\
             ) ENGINE=InnoDB;\n\
             INSERT INTO `{database}`.`ledger` VALUES (1, 'first');"
        ),
    )
    .await;
}

async fn assert_ledger_rows(connection: &(dyn DbConnection + Send + Sync), database: &str) {
    let rows = query_rows(
        connection,
        &format!("SELECT id, amount FROM `{database}`.`ledger` ORDER BY id"),
    )
    .await;
    assert_eq!(rows.len(), 1, "失败导入不得留下部分数据");
    assert_eq!(rows[0].get("id").and_then(|value| value.as_i64()), Some(1));
    assert_eq!(
        rows[0].get("amount").and_then(|value| value.as_str()),
        Some("first")
    );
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

fn source_rows_sql(database: &str) -> String {
    format!("SELECT id, name, score, payload, height FROM `{database}`.`people` ORDER BY id")
}

fn source_table_sql(database: &str) -> String {
    format!(
        "CREATE DATABASE `{database}`;\n\
         CREATE TABLE `{database}`.`people` (\n\
             id INT PRIMARY KEY, name VARCHAR(64) NOT NULL, score DECIMAL(8,2),\n\
             payload VARBINARY(16), height DECIMAL(8,2),\n\
             UNIQUE KEY idx_people_name (name)\n\
         ) ENGINE=InnoDB;\n\
         INSERT INTO `{database}`.`people` VALUES\n\
         (1, 'Alice', 91.50, UNHEX('000102FF'), 170.20),\n\
         (2, '中文 🚀', NULL, UNHEX(''), NULL),\n\
         (3, 'O''Reilly', 72.00, UNHEX('FF'), -3.25);"
    )
}

fn target_table_sql(database: &str) -> String {
    format!(
        "CREATE DATABASE `{database}`;\n\
         CREATE TABLE `{database}`.`people` (\n\
             id INT PRIMARY KEY, name VARCHAR(64) NOT NULL, score DECIMAL(8,2),\n\
             payload VARBINARY(16), height DECIMAL(8,2), active TINYINT NOT NULL DEFAULT 0,\n\
             UNIQUE KEY idx_people_name (name)\n\
         ) ENGINE=InnoDB;\n\
         INSERT INTO `{database}`.`people` (id, name, score, payload, height, active) VALUES\n\
         (1, 'Alice', 91.50, UNHEX('000102FF'), 170.20, 1),\n\
         (2, '中文 🚀', 88.00, UNHEX(''), NULL, 0),\n\
         (4, 'Deleted', NULL, NULL, NULL, 0);"
    )
}
