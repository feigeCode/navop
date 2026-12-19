//! 真实 PostgreSQL 验证：关闭数据库后 Navop 自己持有的会话被断开，
//! 裸 `DROP DATABASE` 不再因为 SQLSTATE 55006 失败。

use std::time::Duration;

use db::connection::DbConnection;
use db::executor::{ExecOptions, SqlResult};
use db::manager::{ConnectionManager, DbManager};
use db::plugin::DatabasePlugin;
use db::postgresql::PostgresPlugin;

use crate::real_databases::common::assertions::assert_no_sql_errors;
use crate::real_databases::common::env::{optional_database, postgres_config, skip_database};

const ACTIVITY_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const ACTIVITY_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[tokio::test]
async fn postgres_real_close_sessions_for_database_releases_server_sessions() {
    let Some(config) = postgres_config() else {
        skip_database(
            "PostgreSQL",
            "ONETCLI_TEST_POSTGRES_PASSWORD (empty string is valid)",
        );
        return;
    };
    let admin_config = optional_database(&config, "postgres");
    let plugin = PostgresPlugin::new();

    // 控制连接：建库、查 pg_stat_activity、删库，不进 Navop 会话池。
    let mut admin = plugin
        .create_connection(admin_config)
        .await
        .expect("admin connection should be created");
    admin.connect().await.expect("admin should connect");

    // 固定库名：测试开始时 WITH (FORCE) 自清理，失败残留会在下次运行时被清掉。
    // 该测试假定同一时刻只有一个实例在跑（手动 / 串行 CI）。
    let db_name = "navop_close_probe".to_string();
    let quoted = format!("\"{db_name}\"");
    assert_no_sql_errors(
        &admin
            .execute(
                &plugin,
                &format!("DROP DATABASE IF EXISTS {quoted} WITH (FORCE)"),
                ExecOptions::default(),
            )
            .await
            .expect("stale probe database should be dropped"),
        "清理残留探测库",
    );
    assert_no_sql_errors(
        &admin
            .execute(
                &plugin,
                &format!("CREATE DATABASE {quoted}"),
                ExecOptions::default(),
            )
            .await
            .expect("probe database should be created"),
        "创建探测库",
    );

    let manager = ConnectionManager::new();
    let db_manager = DbManager::new();
    let mut target = config.clone();
    target.id = "navop-close-probe".to_string();
    target.database = Some(db_name.clone());

    // 两个 in-use 会话 = Navop 会话池里的两条物理连接；不释放才能确保各建一条。
    let _first = manager
        .create_session(target.clone(), &db_manager)
        .await
        .expect("first probe session");
    let _second = manager
        .create_session(target.clone(), &db_manager)
        .await
        .expect("second probe session");
    assert_eq!(2, manager.list_sessions(&target.id).await.len());
    assert_eq!(2, activity_rows(&*admin, &plugin, &db_name).await.len());

    // 修复前：Navop 自己的会话挡住 DROP DATABASE（SQLSTATE 55006）。
    let blocked = admin
        .execute(
            &plugin,
            &format!("DROP DATABASE {quoted}"),
            ExecOptions::default(),
        )
        .await
        .expect("blocked drop should return a result");
    let blocked_message = blocked.iter().find_map(|result| match result {
        SqlResult::Error(error) => Some(error.message.clone()),
        _ => None,
    });
    assert!(
        blocked_message
            .as_deref()
            .unwrap_or_default()
            .contains("is being accessed by other users"),
        "expected SQLSTATE 55006, got {blocked_message:?}"
    );

    // 修复后：关闭数据库按库摘除并断开 Navop 持有的会话。
    let closed = manager
        .close_sessions_for_database(&target.id, &db_name)
        .await;
    assert_eq!(2, closed);
    assert!(manager.list_sessions(&target.id).await.is_empty());
    // 服务端断开是异步的：backend 退出前 pg_stat_activity 可能短暂保留空 state 行，
    // 这里轮询到清空，随后裸 DROP DATABASE 才不会偶尔撞上 55006。
    let leftover = wait_until_no_activity(&*admin, &plugin, &db_name, ACTIVITY_WAIT_TIMEOUT).await;
    assert!(leftover.is_empty(), "sessions still open: {leftover:?}");

    // 服务端已无连接，裸 DROP DATABASE 成功。
    assert_no_sql_errors(
        &admin
            .execute(
                &plugin,
                &format!("DROP DATABASE {quoted}"),
                ExecOptions::default(),
            )
            .await
            .expect("drop should return a result"),
        "关闭会话后删库",
    );

    manager.remove_all_sessions(&target.id).await;
    let _ = admin.disconnect().await;
}

async fn wait_until_no_activity(
    admin: &dyn DbConnection,
    plugin: &dyn DatabasePlugin,
    database: &str,
    timeout: Duration,
) -> Vec<String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let rows = activity_rows(admin, plugin, database).await;
        if rows.is_empty() || std::time::Instant::now() >= deadline {
            return rows;
        }
        tokio::time::sleep(ACTIVITY_POLL_INTERVAL).await;
    }
}

async fn activity_rows(
    admin: &dyn DbConnection,
    plugin: &dyn DatabasePlugin,
    database: &str,
) -> Vec<String> {
    let escaped = database.replace('\'', "''");
    let sql = format!(
        "SELECT pid::text || ':' || coalesce(state, '?') || ':' || coalesce(query, '') \
         FROM pg_stat_activity WHERE datname = '{escaped}' AND pid <> pg_backend_pid()"
    );
    let results = admin
        .execute(plugin, &sql, ExecOptions::default())
        .await
        .expect("session count query should run");
    let query = results
        .into_iter()
        .find_map(|result| match result {
            SqlResult::Query(query) => Some(query),
            SqlResult::Error(error) => panic!("session count query failed: {}", error.message),
            _ => None,
        })
        .expect("session count query should return a result");
    query
        .rows
        .into_iter()
        .map(|row| row.into_iter().flatten().collect::<Vec<_>>().join("|"))
        .collect()
}
