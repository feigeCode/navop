use db::connection::DbConnection;
use db::executor::{ExecOptions, SqlResult};
use db::oracle::OraclePlugin;
use db::plugin::DatabasePlugin;

use crate::real_databases::common::assertions::assert_no_sql_errors;
use crate::real_databases::common::env::{oracle_config, skip_database};

/// Oracle 真库查询、脚本事务与数据读写流程。
#[tokio::test]
async fn oracle_real_query_rollback_and_crud_flow() {
    let Some(config) = oracle_config() else {
        skip_database("Oracle", "ONETCLI_TEST_ORACLE_PASSWORD");
        return;
    };
    let plugin = OraclePlugin::new();
    let mut connection = plugin
        .create_connection(config)
        .await
        .expect("Oracle 应该能连接");
    let conn = connection.as_ref();
    let owner = conn
        .current_database()
        .await
        .expect("Oracle 当前 schema 应可读")
        .expect("Oracle 当前 schema 不应为空");
    let table = format!("NAVOP_QUERY_FLOW_{}", std::process::id());
    let qualified = format!("\"{}\".\"{}\"", owner, table);

    drop_fixture(&plugin, conn, &qualified).await;
    create_fixture(&plugin, conn, &qualified).await;

    let rows = query_rows(
        conn,
        &format!("SELECT \"ID\", \"NAME\" FROM {qualified} ORDER BY \"ID\""),
    )
    .await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0].as_deref(), Some("1"));
    assert_eq!(rows[0][1].as_deref(), Some("中文 O'Reilly"));
    assert_eq!(rows[1][0].as_deref(), Some("2"));
    assert!(rows[1][1].is_none(), "NULL 列应返回 None");

    let count = scalar_count(
        conn,
        &format!("SELECT COUNT(*) FROM {qualified} WHERE \"AMOUNT\" IS NOT NULL"),
    )
    .await;
    assert_eq!(count, 1, "NUMBER 值应被写入");

    let duplicate = conn
        .execute(
            &plugin,
            &format!("INSERT INTO {qualified} (\"ID\", \"NAME\") VALUES (1, 'dup')"),
            ExecOptions::default(),
        )
        .await
        .expect("重复主键脚本应返回结果");
    assert!(
        duplicate.iter().any(SqlResult::is_error),
        "重复主键应返回 SQL 错误"
    );

    let failing = conn
        .execute(
            &plugin,
            &format!(
                "INSERT INTO {qualified} (\"ID\", \"NAME\") VALUES (99, 'rollback');\
                 SELECT * FROM NAVOP_DEFINITELY_MISSING_{}",
                std::process::id()
            ),
            ExecOptions::default(),
        )
        .await
        .expect("失败脚本应返回结果");
    assert!(
        failing.iter().any(SqlResult::is_error),
        "脚本应报告错误并回滚"
    );
    let rolled_back = scalar_count(
        conn,
        &format!("SELECT COUNT(*) FROM {qualified} WHERE \"ID\" = 99"),
    )
    .await;
    assert_eq!(rolled_back, 0, "失败脚本应回滚已执行的 INSERT");

    execute_script(
        &plugin,
        conn,
        &format!(
            "UPDATE {qualified} SET \"NAME\" = 'updated' WHERE \"ID\" = 2;\
             DELETE FROM {qualified} WHERE \"ID\" = 1"
        ),
    )
    .await;
    let remaining = query_rows(conn, &format!("SELECT \"ID\", \"NAME\" FROM {qualified}")).await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0][0].as_deref(), Some("2"));
    assert_eq!(remaining[0][1].as_deref(), Some("updated"));

    drop_fixture(&plugin, conn, &qualified).await;
    connection.disconnect().await.expect("Oracle 应能断开");
}

async fn create_fixture(
    plugin: &OraclePlugin,
    conn: &(dyn DbConnection + Send + Sync),
    qualified: &str,
) {
    execute_script(
        plugin,
        conn,
        &format!(
            "CREATE TABLE {qualified} (\
                 \"ID\" NUMBER(10) PRIMARY KEY, \
                 \"NAME\" VARCHAR2(100) NULL, \
                 \"AMOUNT\" NUMBER(12,2) NULL, \
                 \"CREATED_AT\" TIMESTAMP NULL)"
        ),
    )
    .await;
    execute_script(
        plugin,
        conn,
        &format!(
            "INSERT INTO {qualified} (\"ID\", \"NAME\", \"AMOUNT\", \"CREATED_AT\") \
             VALUES (1, '中文 O''Reilly', 12.34, TIMESTAMP '2026-08-22 12:34:56.789');\
             INSERT INTO {qualified} (\"ID\", \"NAME\") VALUES (2, NULL)"
        ),
    )
    .await;
}

async fn drop_fixture(
    plugin: &OraclePlugin,
    conn: &(dyn DbConnection + Send + Sync),
    qualified: &str,
) {
    let _ = conn
        .execute(
            plugin,
            &format!("DROP TABLE {qualified} CASCADE CONSTRAINTS PURGE"),
            ExecOptions::default(),
        )
        .await;
}

async fn execute_script(plugin: &OraclePlugin, conn: &(dyn DbConnection + Send + Sync), sql: &str) {
    let results = conn
        .execute(plugin, sql, ExecOptions::default())
        .await
        .expect("Oracle 脚本应能执行");
    assert_no_sql_errors(&results, sql);
}

async fn query_rows(
    conn: &(dyn DbConnection + Send + Sync),
    sql: &str,
) -> Vec<Vec<Option<String>>> {
    match conn.query(sql).await.expect("查询应能执行") {
        SqlResult::Query(result) => result.rows,
        other => panic!("查询应返回结果集，实际为 {other:?}"),
    }
}

async fn scalar_count(conn: &(dyn DbConnection + Send + Sync), sql: &str) -> i64 {
    let rows = query_rows(conn, sql).await;
    rows[0][0]
        .as_deref()
        .expect("COUNT(*) 不应为空")
        .parse()
        .expect("COUNT(*) 应为整数")
}
