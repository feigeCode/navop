use rusqlite::Connection;

use crate::storage::migration::run_migrations;

#[test]
fn migration_installs_grouped_global_quick_commands() {
    let connection = Connection::open_in_memory().expect("open memory sqlite");

    run_migrations(&connection).expect("run migrations");

    assert_eq!(30, count_commands(&connection));
    assert_eq!(0, count_unscoped_or_ungrouped_commands(&connection));
    assert_eq!(
        vec!["Docker", "Files", "Git", "Network", "System"],
        group_names(&connection)
    );
    for command in ["pwd", "df -h", "ip addr", "git status", "docker ps"] {
        assert_eq!(1, count_command(&connection, command), "missing {command}");
    }
}

#[test]
fn migration_is_idempotent() {
    let connection = Connection::open_in_memory().expect("open memory sqlite");

    run_migrations(&connection).expect("run initial migrations");
    run_migrations(&connection).expect("run migrations again");

    assert_eq!(30, count_commands(&connection));
    assert_eq!(30, count_distinct_commands(&connection));
}

#[test]
fn migration_preserves_an_existing_global_command() {
    let connection = Connection::open_in_memory().expect("open memory sqlite");
    run_migrations(&connection).expect("run initial migrations");
    connection
        .execute(
            "UPDATE quick_commands SET name = 'My PWD', command = ' PWD ' WHERE command = 'pwd'",
            [],
        )
        .expect("customize existing command");
    connection
        .execute(
            "DELETE FROM _migrations WHERE version = '20260720000001'",
            [],
        )
        .expect("make default migration runnable again");

    run_migrations(&connection).expect("rerun default migration");

    assert_eq!(30, count_commands(&connection));
    let name: String = connection
        .query_row(
            "SELECT name FROM quick_commands WHERE LOWER(TRIM(command)) = 'pwd'",
            [],
            |row| row.get(0),
        )
        .expect("read customized command");
    assert_eq!("My PWD", name);
}

#[test]
fn migration_adds_nullable_quick_command_shortcut_column() {
    let connection = Connection::open_in_memory().expect("open memory sqlite");

    run_migrations(&connection).expect("run migrations");

    assert_eq!(
        1,
        connection
            .query_row(
                "SELECT COUNT(*)
                 FROM pragma_table_info('quick_commands')
                 WHERE name = 'shortcut' AND type = 'TEXT'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count shortcut columns")
    );
    assert_eq!(
        0,
        connection
            .query_row(
                "SELECT COUNT(*) FROM quick_commands WHERE shortcut IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count default shortcuts")
    );
}

fn count_commands(connection: &Connection) -> i64 {
    connection
        .query_row("SELECT COUNT(*) FROM quick_commands", [], |row| row.get(0))
        .expect("count quick commands")
}

fn count_distinct_commands(connection: &Connection) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(DISTINCT command) FROM quick_commands",
            [],
            |row| row.get(0),
        )
        .expect("count distinct quick commands")
}

fn count_unscoped_or_ungrouped_commands(connection: &Connection) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(*) FROM quick_commands
             WHERE connection_id IS NOT NULL OR TRIM(COALESCE(group_name, '')) = ''",
            [],
            |row| row.get(0),
        )
        .expect("count invalid default commands")
}

fn group_names(connection: &Connection) -> Vec<String> {
    let mut statement = connection
        .prepare("SELECT DISTINCT group_name FROM quick_commands ORDER BY group_name")
        .expect("prepare group query");
    statement
        .query_map([], |row| row.get(0))
        .expect("query groups")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect groups")
}

fn count_command(connection: &Connection, command: &str) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(*) FROM quick_commands WHERE command = ?1",
            [command],
            |row| row.get(0),
        )
        .expect("count command")
}

#[test]
fn is_builtin_backfill_marks_only_unmodified_defaults() {
    use crate::storage::migration::MIGRATIONS;
    use rusqlite::params;

    let connection = Connection::open_in_memory().expect("open memory sqlite");
    connection
        .execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE quick_commands (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT,
                command TEXT NOT NULL,
                description TEXT,
                pinned INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0,
                connection_id INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                group_name TEXT,
                group_color TEXT,
                shortcut TEXT
            );",
        )
        .expect("create pre-migration schema");

    for (version, sql) in MIGRATIONS {
        if *version == "20260720000001" {
            connection.execute_batch(sql).expect("seed default quick commands");
            connection
                .execute(
                    "INSERT INTO _migrations (version, applied_at) VALUES (?1, ?2)",
                    params![version, 1i64],
                )
                .expect("record default migration");
        } else if *version != "20261014000001" {
            connection
                .execute(
                    "INSERT INTO _migrations (version, applied_at) VALUES (?1, ?2)",
                    params![version, 1i64],
                )
                .expect("mark unrelated migration as applied");
        }
    }

    // 30 条默认命令里，逐字段改掉 9 条模拟升级前的用户修改（每个可变字段各一条）。
    let modified_commands = [
        ("df -h", "UPDATE quick_commands SET name = '我的磁盘' WHERE command = 'df -h'"),
        ("free -h", "UPDATE quick_commands SET command = 'free -m' WHERE command = 'free -h'"),
        ("uptime", "UPDATE quick_commands SET pinned = 1 WHERE command = 'uptime'"),
        ("whoami", "UPDATE quick_commands SET connection_id = 7 WHERE command = 'whoami'"),
        ("uname -a", "UPDATE quick_commands SET description = '自定义描述' WHERE command = 'uname -a'"),
        ("ps aux", "UPDATE quick_commands SET group_name = 'Custom' WHERE command = 'ps aux'"),
        ("env | sort", "UPDATE quick_commands SET group_color = 'red' WHERE command = 'env | sort'"),
        ("journalctl -xe --no-pager", "UPDATE quick_commands SET shortcut = 'ctrl-alt-j' WHERE command = 'journalctl -xe --no-pager'"),
        ("ip addr", "UPDATE quick_commands SET sort_order = 999 WHERE command = 'ip addr'"),
    ];
    let mut modified_ids = Vec::new();
    for (command, update_sql) in modified_commands {
        let id: i64 = connection
            .query_row(
                "SELECT id FROM quick_commands WHERE command = ?1",
                [command],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| panic!("missing seeded command {command}"));
        connection.execute(update_sql, []).expect("apply user edit");
        modified_ids.push((command, id));
    }

    // 用户自建的、与默认命令同名同文本但排序不同的命令不能被误标为内置。
    connection
        .execute(
            "INSERT INTO quick_commands
             (name, command, description, pinned, sort_order, connection_id,
              created_at, updated_at, group_name, group_color)
             VALUES ('Disk Usage', 'df -h', 'Show mounted filesystem usage.', 0, 999,
                     NULL, 2, 2, 'System', 'blue')",
            [],
        )
        .expect("insert user command duplicating default content");
    let user_id = connection.last_insert_rowid();

    run_migrations(&connection).expect("run is_builtin migration");

    let builtin_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM quick_commands WHERE is_builtin = 1",
            [],
            |row| row.get(0),
        )
        .expect("count builtin commands");
    assert_eq!(builtin_count, 21, "只有 21 条未改动的默认命令应标记为内置");

    for (command, id) in &modified_ids {
        let is_builtin: i64 = connection
            .query_row(
                "SELECT is_builtin FROM quick_commands WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .expect("read is_builtin");
        assert_eq!(0, is_builtin, "改过的内置命令 {command} 应按用户数据同步");
    }
    let user_is_builtin: i64 = connection
        .query_row(
            "SELECT is_builtin FROM quick_commands WHERE id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .expect("read user command flag");
    assert_eq!(0, user_is_builtin, "用户自建命令不能被误标为内置");

    // 未改动的默认命令仍应保持内置，不参与同步。
    let untouched: i64 = connection
        .query_row(
            "SELECT is_builtin FROM quick_commands WHERE command = 'ls -la'",
            [],
            |row| row.get(0),
        )
        .expect("read untouched default flag");
    assert_eq!(1, untouched, "未改动的默认命令应标记为内置");
}
