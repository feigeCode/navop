use anyhow::Result;
use rusqlite::Connection;

// 测试需要逐条标记迁移版本以构造「未跑过目标迁移」的旧库，因此对 crate 内可见。
const FOREIGN_KEYS_OFF_MIGRATIONS: &[&str] = &["20260810000002"];
pub(crate) const MIGRATIONS: &[(&str, &str)] = &[
    (
        "20260225000001",
        include_str!("../../migrations/20260225000001_init.sql"),
    ),
    (
        "20260315000001",
        include_str!("../../migrations/20260315000001_team_sync.sql"),
    ),
    (
        "20260317000001",
        include_str!("../../migrations/20260317000001_connection_owner.sql"),
    ),
    (
        "20260610000001",
        include_str!("../../migrations/20260610000001_sftp_favorite_paths.sql"),
    ),
    (
        "20260618000001",
        include_str!("../../migrations/20260618000001_connection_last_used.sql"),
    ),
    (
        "20260623000001",
        include_str!("../../migrations/20260623000001_connection_sort_order.sql"),
    ),
    (
        "20260626000001",
        include_str!("../../migrations/20260626000001_personal_sync.sql"),
    ),
    (
        "20260630000001",
        include_str!("../../migrations/20260630000001_agent_sessions.sql"),
    ),
    (
        "20260630000002",
        include_str!("../../migrations/20260630000002_team_key_verification_cache.sql"),
    ),
    (
        "20260704000001",
        include_str!("../../migrations/20260704000001_workspace_sort_order.sql"),
    ),
    (
        "20260704000002",
        include_str!("../../migrations/20260704000002_workspace_last_synced_at.sql"),
    ),
    (
        "20260705000001",
        include_str!("../../migrations/20260705000001_terminal_command_history.sql"),
    ),
    (
        "20260707000001",
        include_str!("../../migrations/20260707000001_quick_command_grouping.sql"),
    ),
    (
        "20260711000001",
        include_str!("../../migrations/20260711000001_scoped_team_key_cache.sql"),
    ),
    (
        "20260714000001",
        include_str!("../../migrations/20260714000001_team_membership_cache.sql"),
    ),
    (
        "20260720000001",
        include_str!("../../migrations/20260720000001_default_quick_commands.sql"),
    ),
    (
        "20260721000001",
        include_str!("../../migrations/20260721000001_workspace_hierarchy.sql"),
    ),
    (
        "20260727000001",
        include_str!("../../migrations/20260727000001_connection_credential_revision.sql"),
    ),
    (
        "20260810000001",
        include_str!("../../migrations/20260810000001_workspace_sidebar_collapsed.sql"),
    ),
    (
        "20260810000002",
        include_str!("../../migrations/20260810000002_workspace_sibling_names.sql"),
    ),
    (
        "20260813000001",
        include_str!("../../migrations/20260813000001_credential_vault.sql"),
    ),
    (
        "20260814000001",
        include_str!("../../migrations/20260814000001_personal_sync_conflict_type_key.sql"),
    ),
    (
        "20260816000001",
        include_str!("../../migrations/20260816000001_credential_ssh_expect.sql"),
    ),
    (
        "20260817000001",
        include_str!("../../migrations/20260817000001_quick_command_shortcut.sql"),
    ),
    (
        "20260817000002",
        include_str!("../../migrations/20260817000002_sql_execution_history.sql"),
    ),
    (
        "20260818000001",
        include_str!("../../migrations/20260818000001_remove_credential_kind.sql"),
    ),
    (
        "20260827000001",
        include_str!("../../migrations/20260827000001_redis_empty_username.sql"),
    ),
    (
        "20260828000001",
        include_str!("../../migrations/20260828000001_middleware_extension_connections.sql"),
    ),
    (
        "20260915000001",
        include_str!("../../migrations/20260915000001_connection_preferred_open_mode.sql"),
    ),
    (
        "20260929000001",
        include_str!("../../migrations/20260929000001_credential_forward_to_agent.sql"),
    ),
    (
        "20260930000001",
        include_str!("../../migrations/20260930000001_agent_usage_samples.sql"),
    ),
    (
        "20261001000001",
        include_str!("../../migrations/20261001000001_agent_composer_drafts.sql"),
    ),
    (
        "20261013000001",
        include_str!("../../migrations/20261013000001_remove_builtin_navop_ai_provider.sql"),
    ),
    (
        "20261014000001",
        include_str!("../../migrations/20261014000001_quick_command_is_builtin.sql"),
    ),
    (
        "20261016000001",
        include_str!("../../migrations/20261016000001_sync_scope_state.sql"),
    ),
    (
        "20261022000001",
        include_str!("../../migrations/20261022000001_connection_ai_access.sql"),
    ),
    (
        "20261108000001",
        include_str!("../../migrations/20261108000001_llm_provider_extra_headers.sql"),
    ),
    (
        "20261118000001",
        include_str!("../../migrations/20261118000001_llm_provider_reasoning_effort.sql"),
    ),
    (
        "20261118000002",
        include_str!("../../migrations/20261118000002_llm_provider_proxy.sql"),
    ),
    (
        "20261118000003",
        include_str!("../../migrations/20261118000003_llm_provider_api_mode.sql"),
    ),
];

/// The server never migrates a desktop profile implicitly, in either direction.
pub fn check_schema(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT version FROM _migrations")?;
    let applied = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let latest = MIGRATIONS
        .iter()
        .map(|(version, _)| *version)
        .max()
        .expect("at least one migration");
    let has_current_schema = MIGRATIONS.iter().all(|(v, _)| applied.contains(*v));
    // Upgraded desktop profiles retain historical records that have since been
    // squashed into the baseline. Only records after our latest migration imply
    // a newer, incompatible schema.
    let has_future_schema = applied.iter().any(|version| version.as_str() > latest);
    anyhow::ensure!(
        has_current_schema && !has_future_schema,
        "profile schema differs from this Navop version; use a matching server"
    );
    Ok(())
}

pub fn run_migrations(conn: &Connection) -> Result<()> {
    anyhow::ensure!(
        conn.is_autocommit(),
        "run_migrations must not run inside a caller-managed transaction"
    );
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _migrations (
            version TEXT PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )?;

    for (version, sql) in MIGRATIONS {
        if !migration_applied(conn, version)? {
            run_migration(conn, version, sql)?;
        }
    }

    Ok(())
}

fn migration_applied(conn: &Connection, version: &str) -> Result<bool> {
    let applied: i64 = conn.query_row(
        "SELECT COUNT(*) FROM _migrations WHERE version = ?1",
        [version],
        |row| row.get(0),
    )?;
    Ok(applied > 0)
}

fn run_migration(conn: &Connection, version: &str, sql: &str) -> Result<()> {
    let restore_foreign_keys = if FOREIGN_KEYS_OFF_MIGRATIONS.contains(&version) {
        let initial = foreign_keys_enabled(conn)?;
        set_foreign_keys(conn, false)?;
        Some(initial)
    } else {
        None
    };
    let result = run_migration_transaction(conn, version, sql);
    if let Some(initial) = restore_foreign_keys {
        if let Err(restore_error) = set_foreign_keys(conn, initial) {
            return match result {
                Ok(()) => Err(restore_error),
                Err(error) => Err(error.context(format!(
                    "also failed to restore PRAGMA foreign_keys: {restore_error}"
                ))),
            };
        }
    }
    result
}

fn foreign_keys_enabled(conn: &Connection) -> Result<bool> {
    let enabled: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
    Ok(enabled != 0)
}

fn set_foreign_keys(conn: &Connection, enabled: bool) -> Result<()> {
    conn.execute_batch(if enabled {
        "PRAGMA foreign_keys = ON"
    } else {
        "PRAGMA foreign_keys = OFF"
    })?;
    Ok(())
}

fn run_migration_transaction(conn: &Connection, version: &str, sql: &str) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| {
        if migration_applied(conn, version)? {
            return Ok(());
        }
        execute_migration_statements(conn, version, sql)?;
        conn.execute(
            "INSERT INTO _migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![version, migration_timestamp()],
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT").map_err(|error| {
            rollback_migration(conn);
            error.into()
        }),
        Err(error) => {
            rollback_migration(conn);
            Err(error)
        }
    }
}

fn execute_migration_statements(conn: &Connection, version: &str, sql: &str) -> Result<()> {
    for statement in sqlite_statements(sql)? {
        if let Err(error) = conn.execute_batch(&statement) {
            if !error.to_string().contains("duplicate column name") {
                return Err(error.into());
            }
            recover_duplicate_column(conn, version, &statement, error)?;
        }
    }
    Ok(())
}

fn recover_duplicate_column(
    conn: &Connection,
    version: &str,
    statement: &str,
    error: rusqlite::Error,
) -> Result<()> {
    let Some((table, column)) = migration_add_column(statement) else {
        return Err(error.into());
    };
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        rusqlite::params![table, column],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        exists == 1,
        "migration {version} target column {table}.{column} is missing after duplicate-column recovery"
    );
    tracing::warn!(
        "Migration {version} column {table}.{column} already exists; continuing its remaining statements"
    );
    Ok(())
}

fn migration_add_column(statement: &str) -> Option<(String, String)> {
    let tokens: Vec<&str> = statement
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .flat_map(str::split_whitespace)
        .collect();
    if !tokens
        .first()
        .is_some_and(|token| token.eq_ignore_ascii_case("ALTER"))
        || !tokens
            .get(1)
            .is_some_and(|token| token.eq_ignore_ascii_case("TABLE"))
    {
        return None;
    }
    let add = tokens[2..].windows(2).position(|pair| {
        pair[0].eq_ignore_ascii_case("ADD") && pair[1].eq_ignore_ascii_case("COLUMN")
    })? + 2;
    Some((
        clean_identifier(tokens.get(2)?),
        clean_identifier(tokens.get(add + 2)?),
    ))
}

fn clean_identifier(identifier: &str) -> String {
    identifier
        .trim_matches(|character| matches!(character, '"' | '`' | '[' | ']' | ','))
        .to_string()
}

fn sqlite_statements(sql: &str) -> Result<Vec<String>> {
    let mut statements = Vec::new();
    let mut start = 0usize;
    for (index, character) in sql.char_indices() {
        if character != ';' {
            continue;
        }
        let end = index + character.len_utf8();
        if sqlite_statement_complete(&sql[start..end])? {
            statements.push(sql[start..end].trim().to_string());
            start = end;
        }
    }
    let tail = sql[start..].trim();
    if !tail.is_empty() {
        statements.push(tail.to_string());
    }
    Ok(statements)
}

fn sqlite_statement_complete(sql: &str) -> Result<bool> {
    let sql = std::ffi::CString::new(sql)?;
    // SAFETY: CString supplies a live NUL-terminated string for the duration of the call.
    Ok(unsafe { rusqlite::ffi::sqlite3_complete(sql.as_ptr()) } != 0)
}

fn rollback_migration(conn: &Connection) {
    if conn.is_autocommit() {
        return;
    }
    if let Err(error) = conn.execute_batch("ROLLBACK") {
        tracing::warn!("failed to rollback migration: {error}");
    }
}

fn migration_timestamp() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Time went backwards")
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::{MIGRATIONS, check_schema, run_migration, run_migrations};
    use rusqlite::{Connection, params};

    fn mark_all_migrations_except(conn: &Connection, target_version: &str) {
        let mut found_target = false;
        for (version, _) in MIGRATIONS {
            if *version == target_version {
                found_target = true;
                continue;
            }
            conn.execute(
                "INSERT INTO _migrations (version, applied_at) VALUES (?1, ?2)",
                params![version, 1i64],
            )
            .expect("mark unrelated migration as applied");
        }
        assert!(
            found_target,
            "migration {target_version} must be registered"
        );
    }

    fn schema_with_current_migrations() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )
        .expect("create migration table");
        for (version, _) in MIGRATIONS {
            conn.execute(
                "INSERT INTO _migrations (version, applied_at) VALUES (?1, 1)",
                [version],
            )
            .expect("mark current migration as applied");
        }
        conn
    }

    #[test]
    fn schema_check_accepts_current_migrations() {
        let conn = schema_with_current_migrations();
        check_schema(&conn).expect("accept the current schema");
    }

    #[test]
    fn schema_check_accepts_legacy_migration_records() {
        let conn = schema_with_current_migrations();
        for version in ["20241219000001", "20260316000001", "20260608000002"] {
            conn.execute(
                "INSERT INTO _migrations (version, applied_at) VALUES (?1, 1)",
                [version],
            )
            .expect("mark legacy migration as applied");
        }
        check_schema(&conn).expect("accept legacy records with the current schema");
    }

    #[test]
    fn schema_check_rejects_missing_current_migration() {
        let conn = schema_with_current_migrations();
        conn.execute(
            "DELETE FROM _migrations WHERE version = ?1",
            [MIGRATIONS[0].0],
        )
        .expect("remove a current migration");
        assert!(check_schema(&conn).is_err());
    }

    #[test]
    fn schema_check_rejects_future_migration() {
        let conn = schema_with_current_migrations();
        conn.execute(
            "INSERT INTO _migrations (version, applied_at) VALUES ('99991231000001', 1)",
            [],
        )
        .expect("mark future migration as applied");
        assert!(check_schema(&conn).is_err());
    }

    #[test]
    fn credential_revision_migration_backfills_existing_connections() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE connections (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL
            );
            INSERT INTO connections (name) VALUES ('existing');",
        )
        .expect("create pre-migration schema");

        mark_all_migrations_except(&conn, "20260727000001");

        run_migrations(&conn).expect("run credential revision migration");

        let revision: i64 = conn
            .query_row(
                "SELECT credential_revision FROM connections WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("read backfilled revision");
        assert_eq!(1, revision);
        assert!(
            conn.execute(
                "UPDATE connections SET credential_revision = 0 WHERE id = 1",
                [],
            )
            .is_err(),
            "the positive revision invariant must be enforced by SQLite"
        );
    }

    #[test]
    fn workspace_sidebar_collapsed_migration_defaults_existing_rows_to_expanded() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE workspaces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL
            );
            INSERT INTO workspaces (name) VALUES ('existing');",
        )
        .expect("create pre-migration schema");

        mark_all_migrations_except(&conn, "20260810000001");
        run_migrations(&conn).expect("run workspace sidebar collapsed migration");

        let collapsed: i64 = conn
            .query_row(
                "SELECT sidebar_collapsed FROM workspaces WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("read workspace sidebar collapsed state");
        assert_eq!(0, collapsed);

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn workspace_sibling_name_migration_scopes_uniqueness_to_parent() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
            CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE workspaces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                color TEXT,
                icon TEXT,
                cloud_id TEXT,
                last_synced_at INTEGER,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                parent_id INTEGER REFERENCES workspaces(id) ON DELETE SET NULL,
                sidebar_collapsed INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX idx_workspaces_name ON workspaces(name);
            CREATE INDEX idx_workspaces_cloud_id ON workspaces(cloud_id);
            CREATE INDEX idx_workspaces_parent_id ON workspaces(parent_id);
            CREATE TABLE connections (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_id INTEGER REFERENCES workspaces(id) ON DELETE SET NULL
            );
            INSERT INTO workspaces
                (id, name, sort_order, created_at, updated_at, parent_id, sidebar_collapsed)
            VALUES
                (1, 'first parent', 0, 1, 1, NULL, 0),
                (2, 'second parent', 1, 1, 1, NULL, 0),
                (3, 'servers', 2, 1, 1, 1, 1);
            INSERT INTO connections (workspace_id) VALUES (3);",
        )
        .expect("create pre-migration schema");

        mark_all_migrations_except(&conn, "20260810000002");
        run_migrations(&conn).expect("run workspace sibling name migration");

        conn.execute(
            "INSERT INTO workspaces
                (name, sort_order, created_at, updated_at, parent_id)
             VALUES ('servers', 3, 1, 1, 2)",
            [],
        )
        .expect("allow the same name under a different parent");
        conn.execute(
            "INSERT INTO workspaces
                (name, sort_order, created_at, updated_at, parent_id)
             VALUES ('servers', 4, 1, 1, NULL)",
            [],
        )
        .expect("allow a root workspace to share a child workspace name");
        assert!(
            conn.execute(
                "INSERT INTO workspaces
                    (name, sort_order, created_at, updated_at, parent_id)
                 VALUES ('servers', 5, 1, 1, 1)",
                [],
            )
            .is_err(),
            "duplicate sibling names must remain rejected"
        );
        assert!(
            conn.execute(
                "INSERT INTO workspaces
                    (name, sort_order, created_at, updated_at, parent_id)
                 VALUES ('servers', 6, 1, 1, NULL)",
                [],
            )
            .is_err(),
            "duplicate root workspace names must remain rejected"
        );
        assert!(
            conn.execute("UPDATE workspaces SET parent_id = 1 WHERE id = 4", [],)
                .is_err(),
            "moving a workspace must enforce the target parent's name scope"
        );

        let connection_workspace_id: i64 = conn
            .query_row(
                "SELECT workspace_id FROM connections WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("read preserved connection workspace");
        assert_eq!(3, connection_workspace_id);
        assert_eq!(
            1,
            conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .expect("read foreign key mode")
        );
        assert_eq!(
            0,
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            },)
                .expect("check foreign keys")
        );
        assert_eq!(
            (Some(1), 1),
            conn.query_row(
                "SELECT parent_id, sidebar_collapsed FROM workspaces WHERE id = 3",
                [],
                |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)?)),
            )
            .expect("read preserved workspace hierarchy and collapsed state")
        );

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn personal_sync_conflict_migration_scopes_identity_to_data_type() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE personal_sync_conflicts (
                backend_profile_id TEXT NOT NULL,
                record_id TEXT NOT NULL,
                data_type TEXT NOT NULL,
                conflict_type TEXT NOT NULL,
                local_snapshot TEXT,
                remote_snapshot TEXT,
                detected_at INTEGER NOT NULL,
                PRIMARY KEY (backend_profile_id, record_id)
            );
            INSERT INTO personal_sync_conflicts
                (backend_profile_id, record_id, data_type, conflict_type, detected_at)
            VALUES
                ('personal', 'shared-cloud-id', 'connection', 'both_modified', 1);",
        )
        .expect("create pre-migration personal sync schema");

        mark_all_migrations_except(&conn, "20260814000001");
        run_migrations(&conn).expect("run personal sync conflict identity migration");

        conn.execute(
            "INSERT INTO personal_sync_conflicts
                (backend_profile_id, record_id, data_type, conflict_type, detected_at)
             VALUES
                ('personal', 'shared-cloud-id', 'credential', 'both_modified', 2)",
            [],
        )
        .expect("allow the same cloud id for a different data type");
        assert_eq!(
            2,
            conn.query_row(
                "SELECT COUNT(*) FROM personal_sync_conflicts
                 WHERE backend_profile_id = 'personal' AND record_id = 'shared-cloud-id'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count isolated conflicts")
        );
        assert!(
            conn.execute(
                "INSERT INTO personal_sync_conflicts
                    (backend_profile_id, record_id, data_type, conflict_type, detected_at)
                 VALUES
                    ('personal', 'shared-cloud-id', 'credential', 'both_modified', 3)",
                [],
            )
            .is_err(),
            "duplicate conflicts of the same data type must remain rejected"
        );

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn redis_empty_username_migration_normalizes_existing_null_usernames() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE connections (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                connection_type TEXT NOT NULL,
                params TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO connections (name, connection_type, params, created_at, updated_at) VALUES
                ('redis-null', 'Redis', '{\"host\":\"h\",\"username\":null,\"password\":\"p\"}', 1, 1),
                ('redis-empty', 'Redis', '{\"host\":\"h\",\"username\":\"\",\"password\":\"p\"}', 1, 1),
                ('redis-named', 'Redis', '{\"host\":\"h\",\"username\":\"alice\",\"password\":\"p\"}', 1, 1),
                ('mysql', 'MySQL', '{\"host\":\"h\",\"username\":null}', 1, 1);",
        )
        .expect("create pre-migration schema");

        mark_all_migrations_except(&conn, "20260827000001");
        run_migrations(&conn).expect("run redis empty username migration");

        // 仅 Redis 连接且 username 为 null 的记录被规范化为空字符串。
        assert_eq!(
            "",
            conn.query_row(
                "SELECT json_extract(params, '$.username') FROM connections WHERE name = 'redis-null'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read normalized username")
        );
        assert_eq!(
            "",
            conn.query_row(
                "SELECT json_extract(params, '$.username') FROM connections WHERE name = 'redis-empty'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read empty username")
        );
        assert_eq!(
            "alice",
            conn.query_row(
                "SELECT json_extract(params, '$.username') FROM connections WHERE name = 'redis-named'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read named username")
        );
        // 非 Redis 连接（此处为 MySQL）的 null username 不受影响。
        assert_eq!(
            "null",
            conn.query_row(
                "SELECT json_type(params, '$.username') FROM connections WHERE name = 'mysql'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("read untouched mysql username")
        );

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn credential_forward_to_agent_migration_defaults_existing_rows_to_disabled() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE credential_entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                username TEXT,
                password TEXT,
                private_key_path TEXT,
                private_key_content TEXT,
                passphrase TEXT,
                sync_enabled INTEGER NOT NULL DEFAULT 0,
                cloud_id TEXT,
                last_synced_at INTEGER,
                team_id TEXT,
                owner_id TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO credential_entries
                (name, kind, created_at, updated_at)
            VALUES ('existing', 'ssh', 1, 1);",
        )
        .expect("create pre-migration schema");

        mark_all_migrations_except(&conn, "20260929000001");
        run_migrations(&conn).expect("run credential forward-to-agent migration");

        let forward_to_agent: i64 = conn
            .query_row(
                "SELECT forward_to_agent FROM credential_entries WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("read forward_to_agent state");
        assert_eq!(0, forward_to_agent);

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn builtin_navop_ai_migration_removes_onet_cli_rows_and_promotes_default() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE llm_providers (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                provider_type TEXT NOT NULL,
                api_key TEXT,
                api_base TEXT,
                api_version TEXT,
                model TEXT NOT NULL,
                models TEXT,
                max_tokens INTEGER,
                temperature REAL,
                enabled INTEGER NOT NULL DEFAULT 1,
                is_default INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO llm_providers
                (id, name, provider_type, model, enabled, is_default, created_at, updated_at)
            VALUES
                (1, 'Navop AI', 'onet_cli', '', 1, 1, 100, 100),
                (2, 'my-openai', 'openai', 'gpt-4o-mini', 1, 0, 300, 300),
                (3, 'my-deepseek', 'deepseek', 'deepseek-chat', 1, 0, 200, 200);",
        )
        .expect("create pre-migration llm provider schema");

        mark_all_migrations_except(&conn, "20261013000001");
        run_migrations(&conn).expect("run builtin Navop AI removal migration");

        // 内置 provider 的历史行必须被清掉，否则读取时会因未知 provider_type 整表失败。
        let remaining: Vec<String> = conn
            .prepare("SELECT name FROM llm_providers ORDER BY id")
            .expect("prepare remaining provider query")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query remaining providers")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("read remaining providers");
        assert_eq!(vec!["my-openai", "my-deepseek"], remaining);

        // 被删除的行原本是默认 provider：必须由最早创建的剩余 provider 接管，且默认唯一。
        assert_eq!(
            1,
            conn.query_row(
                "SELECT COUNT(*) FROM llm_providers WHERE is_default = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count default providers")
        );
        assert_eq!(
            3,
            conn.query_row(
                "SELECT id FROM llm_providers WHERE is_default = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("read promoted default provider")
        );

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn builtin_navop_ai_migration_keeps_existing_default_when_present() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (
                version TEXT PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );
            CREATE TABLE llm_providers (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                provider_type TEXT NOT NULL,
                api_key TEXT,
                api_base TEXT,
                api_version TEXT,
                model TEXT NOT NULL,
                models TEXT,
                max_tokens INTEGER,
                temperature REAL,
                enabled INTEGER NOT NULL DEFAULT 1,
                is_default INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO llm_providers
                (id, name, provider_type, model, enabled, is_default, created_at, updated_at)
            VALUES
                (1, 'Navop AI', 'onet_cli', '', 1, 0, 100, 100),
                (2, 'my-openai', 'openai', 'gpt-4o-mini', 1, 1, 300, 300);",
        )
        .expect("create pre-migration llm provider schema");

        mark_all_migrations_except(&conn, "20261013000001");
        run_migrations(&conn).expect("run builtin Navop AI removal migration");

        // 已存在默认 provider 时不得被抢走默认标记。
        assert_eq!(
            2,
            conn.query_row(
                "SELECT id FROM llm_providers WHERE is_default = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("read preserved default provider")
        );

        run_migrations(&conn).expect("rerun migrations");
    }

    #[test]
    fn quick_command_builtin_migration_backfills_when_column_already_exists() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
             CREATE TABLE quick_commands (
                 id INTEGER PRIMARY KEY,
                 name TEXT, command TEXT NOT NULL, description TEXT,
                 group_name TEXT, group_color TEXT, sort_order INTEGER NOT NULL DEFAULT 0,
                 connection_id INTEGER, pinned INTEGER NOT NULL DEFAULT 0,
                 shortcut TEXT, is_builtin INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO quick_commands
                 (name, command, description, group_name, group_color, sort_order)
             VALUES
                 ('Disk Usage', 'df -h', 'Show mounted filesystem usage.', 'System', 'blue', 10),
                 ('Disk Usage', 'df -i', 'Show mounted filesystem usage.', 'System', 'blue', 10);",
        )
        .expect("schema after ALTER but before backfill");
        mark_all_migrations_except(&conn, "20261014000001");

        run_migrations(&conn).expect("retry migration after partial ALTER");
        run_migrations(&conn).expect("migration is reentrant");

        let flags: Vec<i64> = conn
            .prepare("SELECT is_builtin FROM quick_commands ORDER BY id")
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("flags");
        assert_eq!(vec![1, 0], flags, "只回填完全匹配的未修改内置命令");
        assert_eq!(
            1,
            conn.query_row(
                "SELECT COUNT(*) FROM _migrations WHERE version = '20261014000001'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("version recorded")
        );
    }

    #[test]
    fn migration_files_have_unique_registration() {
        let mut registered = std::collections::HashSet::new();
        for pair in MIGRATIONS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "migrations must be ordered");
        }
        for (version, sql) in MIGRATIONS {
            assert!(registered.insert(*version), "duplicate migration {version}");
            for line in sql.lines() {
                let statement = line.trim().trim_end_matches(';');
                assert!(
                    !statement.eq_ignore_ascii_case("BEGIN")
                        && !statement.eq_ignore_ascii_case("COMMIT")
                        && !statement
                            .to_ascii_uppercase()
                            .starts_with("PRAGMA FOREIGN_KEYS"),
                    "migration {version} must leave transaction and foreign-key control to the runner"
                );
            }
        }
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut files = std::collections::HashSet::new();
        for entry in std::fs::read_dir(directory).expect("read migrations directory") {
            let path = entry.expect("read migration entry").path();
            if path.extension().and_then(|value| value.to_str()) != Some("sql") {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .expect("migration name");
            let version = name.split('_').next().expect("migration version");
            assert!(
                files.insert(version.to_string()),
                "duplicate SQL file version {version}"
            );
            assert!(
                registered.contains(version),
                "unregistered migration {name}"
            );
        }
        assert_eq!(
            files.len(),
            MIGRATIONS.len(),
            "registered migration count must match SQL files"
        );
    }

    #[test]
    fn middleware_migration_converts_legacy_connections() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
            CREATE TABLE connections (
                id INTEGER PRIMARY KEY,
                connection_type TEXT NOT NULL,
                params TEXT NOT NULL
            );
            INSERT INTO connections VALUES
                (1, 'Mqtt', '{\"host\":\"mqtt.local\",\"port\":1884,\"password\":\"secret\"}'),
                (2, 'Rocketmq', '{\"namesrv_addrs\":[\"mq-a:9876\",\"mq-b:9876\"],\"secret_key\":\"key\"}');",
        )
        .expect("create legacy middleware rows");
        mark_all_migrations_except(&conn, "20260828000001");

        run_migrations(&conn).expect("run middleware migration");

        let rows: Vec<(String, String)> = conn
            .prepare("SELECT connection_type, json_extract(params, '$.extension_id') FROM connections ORDER BY id")
            .expect("prepare converted rows")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query converted rows")
            .collect::<rusqlite::Result<_>>()
            .expect("read converted rows");
        assert_eq!(
            vec![
                (
                    "Extension".to_string(),
                    "com.navop.middleware.mqtt".to_string()
                ),
                (
                    "Extension".to_string(),
                    "com.navop.middleware.rocketmq".to_string()
                ),
            ],
            rows
        );
    }

    #[test]
    fn failed_transactional_migration_rolls_back_schema_and_version() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL)",
        )
        .expect("create migration table");
        mark_all_migrations_except(&conn, "20260814000001");

        assert!(
            run_migrations(&conn).is_err(),
            "missing source table must fail"
        );

        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'personal_sync_conflicts_v2'",
                [],
                |row| row.get(0),
            )
            .expect("check rolled back table");
        assert_eq!(0, tables, "failed migration must not leave its new table");
        let versions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _migrations WHERE version = '20260814000001'",
                [],
                |row| row.get(0),
            )
            .expect("check migration version");
        assert_eq!(0, versions, "failed migration must not record its version");
    }

    #[test]
    fn failed_implicit_migration_rolls_back_schema_and_version() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL)",
        )
        .expect("create migration table");
        let sql = "CREATE TABLE rollback_probe (id INTEGER PRIMARY KEY);
                   INSERT INTO missing_table VALUES (1);";

        assert!(run_migration(&conn, "rollback_probe", sql).is_err());

        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'rollback_probe'",
                [],
                |row| row.get(0),
            )
            .expect("check rolled back table");
        assert_eq!(0, tables);
        let versions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _migrations WHERE version = 'rollback_probe'",
                [],
                |row| row.get(0),
            )
            .expect("check migration version");
        assert_eq!(0, versions);
    }

    #[test]
    fn duplicate_column_recovery_continues_remaining_statements() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
             CREATE TABLE connections (id INTEGER PRIMARY KEY, sort_order INTEGER NOT NULL DEFAULT 0);",
        )
        .expect("create schema with one existing column");
        let sql = "ALTER TABLE connections ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;
                   ALTER TABLE connections ADD COLUMN later_column TEXT;
                   CREATE INDEX idx_connections_later ON connections(later_column);";

        run_migration(&conn, "20260623000001", sql)
            .expect("complete the remaining statements after a duplicate ALTER");

        let later_columns: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('connections') WHERE name = 'later_column'",
                [],
                |row| row.get(0),
            )
            .expect("check completed schema");
        assert_eq!(1, later_columns);
        let indexes: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_connections_later'",
                [],
                |row| row.get(0),
            )
            .expect("check completed index");
        assert_eq!(1, indexes);
        let versions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _migrations WHERE version = '20260623000001'",
                [],
                |row| row.get(0),
            )
            .expect("check migration version");
        assert_eq!(1, versions);
    }

    #[test]
    fn duplicate_column_in_non_alter_statement_is_not_recovered() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL)",
        )
        .expect("create migration table");

        let error = run_migration(
            &conn,
            "duplicate_probe",
            "CREATE TABLE invalid_duplicate (id INTEGER, id TEXT);",
        )
        .expect_err("CREATE TABLE duplicate columns must remain an error");
        assert!(!error.to_string().is_empty());
        let versions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _migrations WHERE version = 'duplicate_probe'",
                [],
                |row| row.get(0),
            )
            .expect("check migration version");
        assert_eq!(0, versions);
    }

    #[test]
    fn already_applied_migration_is_not_reexecuted() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
             INSERT INTO _migrations VALUES ('applied_probe', 1);",
        )
        .expect("create applied migration");

        run_migration(
            &conn,
            "applied_probe",
            "CREATE TABLE must_not_be_created (id INTEGER);",
        )
        .expect("skip an already applied migration");

        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'must_not_be_created'",
                [],
                |row| row.get(0),
            )
            .expect("check skipped schema");
        assert_eq!(0, tables);
    }

    #[test]
    fn failed_workspace_migration_restores_foreign_key_enforcement() {
        let conn = Connection::open_in_memory().expect("open in-memory database");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE _migrations (version TEXT PRIMARY KEY, applied_at INTEGER NOT NULL);
             CREATE TABLE workspaces (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL,
                 color TEXT,
                 icon TEXT,
                 cloud_id TEXT,
                 last_synced_at INTEGER,
                 sort_order INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 parent_id INTEGER,
                 sidebar_collapsed INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO workspaces
                 (id, name, sort_order, created_at, updated_at, parent_id)
             VALUES
                 (1, 'duplicate', 0, 1, 1, NULL),
                 (2, 'duplicate', 1, 1, 1, NULL);",
        )
        .expect("create conflicting workspace rows");
        mark_all_migrations_except(&conn, "20260810000002");

        assert!(
            run_migrations(&conn).is_err(),
            "duplicate sibling names must fail"
        );

        let foreign_keys: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("read restored foreign key mode");
        assert_eq!(1, foreign_keys);
        let versions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM _migrations WHERE version = '20260810000002'",
                [],
                |row| row.get(0),
            )
            .expect("check migration version");
        assert_eq!(0, versions);
    }
}
