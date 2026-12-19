use std::path::{Path, PathBuf};

use db::connection::DbConnection;
use db::executor::{ExecOptions, SqlResult};
use db::import_export::{CsvImportConfig, DataFormat, ExportConfig, ImportConfig};
use db::plugin::DatabasePlugin;
use db::sqlite::{SqliteDbConnection, SqlitePlugin};
use one_core::storage::{DatabaseType, DbConnectionConfig};
use tokio_util::sync::CancellationToken;

use crate::real_databases::common::assertions::{
    assert_binary, assert_cell, assert_columns, assert_no_sql_errors as assert_no_errors,
    assert_null,
};
use crate::real_databases::common::fixture::file_config;

fn config(id: &str, path: &Path) -> DbConnectionConfig {
    file_config(id, DatabaseType::SQLite, path)
}

#[tokio::test]
async fn sqlite_real_import_export_round_trips_sql_xml_csv_and_json() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let plugin = SqlitePlugin::new();
    let mut source = create_source(&plugin, temp_dir.path().join("source.db")).await;
    assert_sql_export(&plugin, &source).await;
    assert_xml_round_trip(&plugin, temp_dir.path().join("xml-target.db"), &source).await;
    assert_csv_and_json(&plugin, temp_dir.path().join("table-target.db"), &source).await;
    source.disconnect().await.expect("disconnect source");
}

async fn create_source(plugin: &SqlitePlugin, path: PathBuf) -> SqliteDbConnection {
    let mut connection = SqliteDbConnection::new(config("sqlite-export-source", &path));
    connection.connect().await.expect("connect source");
    assert_no_errors(&connection.execute(plugin, "CREATE TABLE data (id INTEGER PRIMARY KEY, text_value TEXT, payload BLOB); INSERT INTO data VALUES (1, '中文 🚀', X'0001FF'), (2, NULL, X'');", ExecOptions::default()).await.expect("fixture"), "fixture");
    connection
}

async fn export(
    plugin: &SqlitePlugin,
    connection: &SqliteDbConnection,
    format: DataFormat,
) -> db::import_export::ExportResult {
    plugin
        .export_data(
            connection,
            &ExportConfig {
                format,
                database: "main".into(),
                tables: vec!["data".into()],
                include_schema: true,
                include_data: true,
                ..Default::default()
            },
        )
        .await
        .expect("export should succeed")
}

async fn export_text(
    plugin: &SqlitePlugin,
    connection: &SqliteDbConnection,
    format: DataFormat,
) -> db::import_export::ExportResult {
    plugin
        .export_data(
            connection,
            &ExportConfig {
                format,
                database: "main".into(),
                tables: vec!["data".into()],
                columns: Some(vec!["id".into(), "text_value".into()]),
                include_schema: true,
                include_data: true,
                ..Default::default()
            },
        )
        .await
        .expect("text export should succeed")
}

async fn assert_sql_export(plugin: &SqlitePlugin, connection: &SqliteDbConnection) {
    let result = export(plugin, connection, DataFormat::Sql).await;
    assert_eq!(result.rows_exported, 2);
    assert!(result.output.to_uppercase().contains("INSERT INTO"));
}

async fn assert_xml_round_trip(plugin: &SqlitePlugin, path: PathBuf, source: &SqliteDbConnection) {
    let exported = export(plugin, source, DataFormat::Xml).await;
    let mut target = SqliteDbConnection::new(config("sqlite-xml-target", &path));
    target.connect().await.expect("connect target");
    assert_no_errors(
        &target
            .execute(
                plugin,
                "CREATE TABLE data (id INTEGER PRIMARY KEY, text_value TEXT, payload BLOB);",
                ExecOptions::default(),
            )
            .await
            .expect("target schema"),
        "target schema",
    );
    let imported = plugin
        .import_data(
            &target,
            &ImportConfig {
                format: DataFormat::Xml,
                database: "main".into(),
                table: Some("data".into()),
                truncate_before_import: false,
                use_transaction: true,
                ..Default::default()
            },
            &exported.output,
        )
        .await
        .expect("import");
    assert!(imported.success, "{:?}", imported.errors);
    verify_data(plugin, &target).await;
    target.disconnect().await.expect("disconnect target");
}

async fn assert_csv_and_json(plugin: &SqlitePlugin, path: PathBuf, source: &SqliteDbConnection) {
    let csv = export_text(plugin, source, DataFormat::Csv).await;
    let json = export_text(plugin, source, DataFormat::Json).await;
    let mut target = SqliteDbConnection::new(config("sqlite-table-target", &path));
    target.connect().await.expect("connect target");
    assert_no_errors(
        &target
            .execute(
                plugin,
                "CREATE TABLE data (id INTEGER PRIMARY KEY, text_value TEXT);",
                ExecOptions::default(),
            )
            .await
            .expect("target schema"),
        "target schema",
    );
    let imported_csv = plugin
        .import_data(
            &target,
            &ImportConfig {
                format: DataFormat::Csv,
                database: "main".into(),
                table: Some("data".into()),
                truncate_before_import: false,
                csv_config: Some(CsvImportConfig::default()),
                ..Default::default()
            },
            &csv.output,
        )
        .await
        .expect("CSV import");
    assert!(imported_csv.success, "{:?}", imported_csv.errors);
    assert_eq!(imported_csv.rows_imported, 2);

    assert_no_errors(
        &target
            .execute(plugin, "DELETE FROM data", ExecOptions::default())
            .await
            .expect("clear"),
        "clear",
    );
    let imported_json = plugin
        .import_data(
            &target,
            &ImportConfig {
                format: DataFormat::Json,
                database: "main".into(),
                table: Some("data".into()),
                ..Default::default()
            },
            &json.output,
        )
        .await
        .expect("JSON import");
    assert!(imported_json.success, "{:?}", imported_json.errors);
    assert_eq!(imported_json.rows_imported, 2);
    let result = target
        .query("SELECT id, text_value FROM data ORDER BY id")
        .await
        .expect("verify JSON");
    let SqlResult::Query(result) = result else {
        panic!("query")
    };
    assert_columns(&result, &["id", "text_value"]);
    assert_cell(&result, 0, 1, "中文 🚀");
    assert_null(&result, 1, 1);
    target.disconnect().await.expect("disconnect target");
}

async fn verify_data(plugin: &SqlitePlugin, connection: &SqliteDbConnection) {
    let result = connection
        .query("SELECT id, text_value, payload FROM data ORDER BY id")
        .await
        .expect("verify");
    let SqlResult::Query(result) = result else {
        panic!("query")
    };
    assert_eq!(result.rows.len(), 2);
    assert_cell(&result, 0, 1, "中文 🚀");
    assert_null(&result, 1, 1);
    assert_binary(&result, 0, 2, &[0, 1, 255]);
    assert_binary(&result, 1, 2, &[]);
    let _ = plugin;
}

/// 回归：事务型导入在行级失败时必须整批回滚，原表数据保持完整，
/// 且不能把驱动返回的 rows_affected 当成已提交行数上报。
#[tokio::test]
async fn sqlite_transactional_import_failure_keeps_original_rows() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let plugin = SqlitePlugin::new();
    let mut connection = SqliteDbConnection::new(config(
        "sqlite-import-rollback",
        &temp_dir.path().join("rollback.db"),
    ));
    connection.connect().await.expect("connect");
    assert_no_errors(
        &connection
            .execute(
                &plugin,
                "CREATE TABLE ledger (id INTEGER PRIMARY KEY, amount TEXT NOT NULL); \
                 INSERT INTO ledger VALUES (1, 'first');",
                ExecOptions::default(),
            )
            .await
            .expect("fixture"),
        "fixture",
    );

    let imported = plugin
        .import_data(
            &connection,
            &ImportConfig {
                format: DataFormat::Csv,
                database: "main".into(),
                table: Some("ledger".into()),
                stop_on_error: true,
                use_transaction: true,
                truncate_before_import: false,
                csv_config: Some(CsvImportConfig::default()),
                ..Default::default()
            },
            "id,amount\n1,dup\n2,second\n",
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
            .any(|error| error.contains("Record 2") && error.contains("UNIQUE constraint failed")),
        "错误必须定位到失败行并保留驱动原因：{:?}",
        imported.errors
    );

    let result = connection
        .query("SELECT id, amount FROM ledger ORDER BY id")
        .await
        .expect("verify");
    let SqlResult::Query(rows) = result else {
        panic!("query")
    };
    assert_eq!(1, rows.rows.len(), "失败导入不得留下部分数据");
    assert_cell(&rows, 0, 1, "first");
    connection.disconnect().await.expect("disconnect");
}

/// 回归：导入开始前已收到取消信号时，不得触碰目标表。
#[tokio::test]
async fn sqlite_cancelled_import_leaves_table_untouched() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let plugin = SqlitePlugin::new();
    let mut connection = SqliteDbConnection::new(config(
        "sqlite-import-cancel",
        &temp_dir.path().join("cancel.db"),
    ));
    connection.connect().await.expect("connect");
    assert_no_errors(
        &connection
            .execute(
                &plugin,
                "CREATE TABLE ledger (id INTEGER PRIMARY KEY, amount TEXT NOT NULL); \
                 INSERT INTO ledger VALUES (1, 'first');",
                ExecOptions::default(),
            )
            .await
            .expect("fixture"),
        "fixture",
    );

    let token = CancellationToken::new();
    token.cancel();
    let imported = plugin
        .import_data(
            &connection,
            &ImportConfig {
                format: DataFormat::Csv,
                database: "main".into(),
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

    let result = connection
        .query("SELECT id, amount FROM ledger ORDER BY id")
        .await
        .expect("verify");
    let SqlResult::Query(rows) = result else {
        panic!("query")
    };
    assert_eq!(1, rows.rows.len(), "取消后必须保留原数据");
    assert_cell(&rows, 0, 1, "first");
    connection.disconnect().await.expect("disconnect");
}
