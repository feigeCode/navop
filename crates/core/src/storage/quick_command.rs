//! 快捷命令存储模块

use anyhow::Result;
use gpui::SharedString;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::storage::connection::SqliteConnection;
use crate::storage::manager::now;
use crate::storage::row_mapping::FromSqliteRow;
use crate::storage::traits::{Entity, Repository};

/// 快捷命令
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickCommand {
    /// 记录 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// 命令名称（用于显示）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 分组名称
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    /// 分组颜色
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_color: Option<String>,
    /// 命令内容
    pub command: String,
    /// 可选快捷键规范字符串
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    /// 命令描述
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// 是否置顶
    pub pinned: bool,
    /// 排序顺序（越小越靠前）
    pub sort_order: i32,
    /// 连接 ID（可选，null 表示全局命令）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<i64>,
    /// 是否为内置默认命令
    ///
    /// 内置命令由迁移 `20260720000001_default_quick_commands.sql` 直接 INSERT 进本表，
    /// 与用户自建命令混在一起。云同步**只处理 `is_builtin = false` 的行**：否则每台
    /// 设备都会把各自的默认副本推上云端并拉回其他设备，造成「同步一次多 30 条」的
    /// 指数级重复。未改动的默认命令由迁移 `20261014000001_quick_command_is_builtin.sql`
    /// 回填为 `true`；内置命令一旦被用户修改就会被清回 `false`，作为用户数据参与同步。
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_builtin: bool,
    /// 创建时间
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// 更新时间
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Entity for QuickCommand {
    fn id(&self) -> Option<i64> {
        self.id
    }

    fn created_at(&self) -> i64 {
        self.created_at.unwrap_or(0)
    }

    fn updated_at(&self) -> i64 {
        self.updated_at.unwrap_or(0)
    }
}

impl QuickCommand {
    /// 创建新的快捷命令
    pub fn new(command: String) -> Self {
        let ts = now();
        Self {
            id: None,
            name: None,
            group_name: None,
            group_color: None,
            command,
            shortcut: None,
            description: None,
            pinned: false,
            sort_order: 0,
            connection_id: None,
            is_builtin: false,
            created_at: Some(ts),
            updated_at: Some(ts),
        }
    }

    /// 创建带名称的快捷命令
    pub fn with_name(command: String, name: String) -> Self {
        let mut cmd = Self::new(command);
        cmd.name = Some(name);
        cmd
    }

    /// 设置连接 ID
    pub fn for_connection(mut self, connection_id: i64) -> Self {
        self.connection_id = Some(connection_id);
        self
    }

    /// 设置为置顶
    pub fn pinned(mut self) -> Self {
        self.pinned = true;
        self
    }
}

/// 快捷命令行映射
struct QuickCommandRow {
    id: i64,
    name: Option<String>,
    group_name: Option<String>,
    group_color: Option<String>,
    command: String,
    shortcut: Option<String>,
    description: Option<String>,
    pinned: i32,
    sort_order: i32,
    connection_id: Option<i64>,
    is_builtin: i32,
    created_at: i64,
    updated_at: i64,
}

impl FromSqliteRow for QuickCommandRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(QuickCommandRow {
            id: row.get("id")?,
            name: row.get("name")?,
            group_name: row.get("group_name").unwrap_or(None),
            group_color: row.get("group_color").unwrap_or(None),
            command: row.get("command")?,
            shortcut: row.get("shortcut")?,
            description: row.get("description")?,
            pinned: row.get("pinned")?,
            sort_order: row.get("sort_order")?,
            connection_id: row.get("connection_id")?,
            // 兼容「列尚未迁移完成」的读取路径：缺列时按非内置处理，
            // 宁可少同步一条也不要把查询整个打挂。
            is_builtin: row.get("is_builtin").unwrap_or(0),
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }
}

impl From<QuickCommandRow> for QuickCommand {
    fn from(row: QuickCommandRow) -> Self {
        QuickCommand {
            id: Some(row.id),
            name: row.name,
            group_name: row.group_name,
            group_color: row.group_color,
            command: row.command,
            shortcut: row.shortcut,
            description: row.description,
            pinned: row.pinned != 0,
            sort_order: row.sort_order,
            connection_id: row.connection_id,
            is_builtin: row.is_builtin != 0,
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
        }
    }
}

/// 快捷命令仓库
#[derive(Clone)]
pub struct QuickCommandRepository {
    conn: SqliteConnection,
}

impl QuickCommandRepository {
    pub fn new(conn: SqliteConnection) -> Self {
        Self { conn }
    }

    /// 重命名分组；目标名称为空时移出分组
    pub fn rename_group(&self, from: &str, to: Option<&str>) -> Result<()> {
        let from = from.trim();
        if from.is_empty() {
            return Ok(());
        }
        let to = to.map(str::trim).filter(|value| !value.is_empty());
        let ts = now();
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE quick_commands
                 SET group_name = ?1, is_builtin = 0, updated_at = ?2
                 WHERE TRIM(COALESCE(group_name, '')) = ?3",
                params![to, ts, from],
            )?;
            Ok(())
        })
    }

    pub fn recolor_group(&self, group_name: &str, color: Option<&str>) -> Result<()> {
        let group_name = group_name.trim();
        if group_name.is_empty() {
            return Ok(());
        }
        let color = color.map(str::trim).filter(|value| !value.is_empty());
        let ts = now();
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE quick_commands
                 SET group_color = ?1, is_builtin = 0, updated_at = ?2
                 WHERE TRIM(COALESCE(group_name, '')) = ?3",
                params![color, ts, group_name],
            )?;
            Ok(())
        })
    }

    pub fn clear_group(&self, group_name: &str) -> Result<()> {
        let group_name = group_name.trim();
        if group_name.is_empty() {
            return Ok(());
        }
        let ts = now();
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE quick_commands
                 SET group_name = NULL,
                     group_color = NULL,
                     is_builtin = 0,
                     updated_at = ?1
                 WHERE TRIM(COALESCE(group_name, '')) = ?2",
                params![ts, group_name],
            )?;
            Ok(())
        })
    }

    /// 按连接 ID 获取快捷命令（置顶优先，然后按排序顺序）
    pub fn list_by_connection(&self, connection_id: Option<i64>) -> Result<Vec<QuickCommand>> {
        self.conn.with_connection(|conn| {
            let mut results = Vec::new();

            if let Some(cid) = connection_id {
                let mut stmt = conn.prepare(
                    "SELECT id, name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at
                     FROM quick_commands
                     WHERE connection_id = ?1 OR connection_id IS NULL
                     ORDER BY pinned DESC, sort_order ASC, created_at DESC"
                )?;
                let rows = stmt.query_map(params![cid], |row| QuickCommandRow::from_row(row))?;
                for row in rows {
                    results.push(row?.into());
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at
                     FROM quick_commands
                     WHERE connection_id IS NULL
                     ORDER BY pinned DESC, sort_order ASC, created_at DESC"
                )?;
                let rows = stmt.query_map([], |row| QuickCommandRow::from_row(row))?;
                for row in rows {
                    results.push(row?.into());
                }
            }

            Ok(results)
        })
    }

    /// 搜索快捷命令
    pub fn search(&self, query: &str, connection_id: Option<i64>) -> Result<Vec<QuickCommand>> {
        let pattern = format!("%{}%", query);
        self.conn.with_connection(|conn| {
            let mut results = Vec::new();

            if let Some(cid) = connection_id {
                let mut stmt = conn.prepare(
                    "SELECT id, name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at
                     FROM quick_commands
                     WHERE (command LIKE ?1 OR name LIKE ?1 OR description LIKE ?1)
                       AND (connection_id = ?2 OR connection_id IS NULL)
                     ORDER BY pinned DESC, sort_order ASC, created_at DESC"
                )?;
                let rows = stmt.query_map(params![pattern, cid], |row| QuickCommandRow::from_row(row))?;
                for row in rows {
                    results.push(row?.into());
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at
                     FROM quick_commands
                     WHERE (command LIKE ?1 OR name LIKE ?1 OR description LIKE ?1)
                       AND connection_id IS NULL
                     ORDER BY pinned DESC, sort_order ASC, created_at DESC"
                )?;
                let rows = stmt.query_map(params![pattern], |row| QuickCommandRow::from_row(row))?;
                for row in rows {
                    results.push(row?.into());
                }
            }

            Ok(results)
        })
    }

    /// 切换置顶状态
    pub fn toggle_pin(&self, id: i64) -> Result<bool> {
        self.conn.with_connection(|conn| {
            let current: i32 = conn.query_row(
                "SELECT pinned FROM quick_commands WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )?;
            let new_pinned = if current == 0 { 1 } else { 0 };
            let ts = now();
            conn.execute(
                "UPDATE quick_commands
                 SET pinned = ?1, is_builtin = 0, updated_at = ?2
                 WHERE id = ?3",
                params![new_pinned, ts, id],
            )?;
            Ok(new_pinned != 0)
        })
    }

    /// 更新排序顺序
    pub fn update_sort_order(&self, id: i64, sort_order: i32) -> Result<()> {
        let ts = now();
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE quick_commands
                 SET sort_order = ?1, is_builtin = 0, updated_at = ?2
                 WHERE id = ?3",
                params![sort_order, ts, id],
            )?;
            Ok(())
        })
    }

    /// 获取下一个排序顺序值
    pub fn next_sort_order(&self, connection_id: Option<i64>) -> Result<i32> {
        self.conn.with_connection(|conn| {
            let max: Option<i32> = if connection_id.is_some() {
                conn.query_row(
                    "SELECT MAX(sort_order) FROM quick_commands WHERE connection_id = ?1 OR connection_id IS NULL",
                    params![connection_id],
                    |row| row.get(0),
                )?
            } else {
                conn.query_row(
                    "SELECT MAX(sort_order) FROM quick_commands WHERE connection_id IS NULL",
                    [],
                    |row| row.get(0),
                )?
            };
            Ok(max.unwrap_or(0) + 1)
        })
    }
}

impl Repository for QuickCommandRepository {
    type Entity = QuickCommand;

    fn entity_type(&self) -> SharedString {
        SharedString::from("QuickCommand")
    }

    fn insert(&self, item: &mut Self::Entity) -> Result<i64> {
        let ts = now();
        let pinned = if item.pinned { 1 } else { 0 };

        let id = self.conn.with_connection(|conn| {
            conn.execute(
                "INSERT INTO quick_commands (name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    item.name,
                    item.group_name,
                    item.group_color,
                    item.command,
                    item.shortcut,
                    item.description,
                    pinned,
                    item.sort_order,
                    item.connection_id,
                    if item.is_builtin { 1 } else { 0 },
                    ts,
                    ts
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })?;

        item.id = Some(id);
        item.created_at = Some(ts);
        item.updated_at = Some(ts);

        Ok(id)
    }

    fn update(&self, item: &Self::Entity) -> Result<()> {
        let id = item
            .id
            .ok_or_else(|| anyhow::anyhow!("Cannot update without ID"))?;
        let ts = now();
        let pinned = if item.pinned { 1 } else { 0 };

        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE quick_commands
                 SET name = ?1,
                     group_name = ?2,
                     group_color = ?3,
                     command = ?4,
                     shortcut = ?5,
                     description = ?6,
                     pinned = ?7,
                     sort_order = ?8,
                     connection_id = ?9,
                     is_builtin = 0,
                     updated_at = ?10
                 WHERE id = ?11",
                params![
                    item.name,
                    item.group_name,
                    item.group_color,
                    item.command,
                    item.shortcut,
                    item.description,
                    pinned,
                    item.sort_order,
                    item.connection_id,
                    ts,
                    id
                ],
            )?;
            Ok(())
        })
    }

    fn delete(&self, id: i64) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute("DELETE FROM quick_commands WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    fn get(&self, id: i64) -> Result<Option<Self::Entity>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at FROM quick_commands WHERE id = ?1",
            )?;
            let mut rows = stmt.query(params![id])?;
            if let Some(row) = rows.next()? {
                Ok(Some(QuickCommandRow::from_row(row)?.into()))
            } else {
                Ok(None)
            }
        })
    }

    fn list(&self) -> Result<Vec<Self::Entity>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, group_name, group_color, command, shortcut, description, pinned, sort_order, connection_id, is_builtin, created_at, updated_at FROM quick_commands ORDER BY pinned DESC, sort_order ASC, created_at DESC",
            )?;
            let rows = stmt.query_map([], |row| QuickCommandRow::from_row(row))?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?.into());
            }
            Ok(results)
        })
    }

    fn count(&self) -> Result<i64> {
        self.conn.with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM quick_commands", [], |row| row.get(0))?;
            Ok(count)
        })
    }

    fn exists(&self, id: i64) -> Result<bool> {
        self.conn.with_connection(|conn| {
            let exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM quick_commands WHERE id = ?1)",
                params![id],
                |row| row.get(0),
            )?;
            Ok(exists == 1)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{QuickCommand, QuickCommandRepository};
    use crate::storage::connection::SqliteConnection;
    use crate::storage::migration::run_migrations;
    use crate::storage::traits::Repository;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_repository() -> QuickCommandRepository {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let counter = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let db_path = std::env::temp_dir().join(format!(
            "navop-quick-command-group-{}-{unique}-{counter}.db",
            std::process::id(),
        ));
        let _ = std::fs::remove_file(&db_path);
        let connection = SqliteConnection::open_with_pool_size(&db_path, 1).expect("open sqlite");
        connection
            .with_connection(run_migrations)
            .expect("run migrations");
        QuickCommandRepository::new(connection)
    }

    fn insert_grouped_command(
        repository: &QuickCommandRepository,
        command: &str,
        group_name: &str,
        group_color: &str,
    ) -> i64 {
        let mut item = QuickCommand::new(command.to_string());
        item.group_name = Some(group_name.to_string());
        item.group_color = Some(group_color.to_string());
        repository.insert(&mut item).expect("insert command")
    }

    fn is_builtin(repository: &QuickCommandRepository, id: i64) -> bool {
        repository
            .conn
            .with_connection(|conn| {
                let flag: i64 = conn.query_row(
                    "SELECT is_builtin FROM quick_commands WHERE id = ?1",
                    rusqlite::params![id],
                    |row| row.get(0),
                )?;
                Ok(flag != 0)
            })
            .expect("read is_builtin")
    }

    fn count_builtin(repository: &QuickCommandRepository) -> i64 {
        repository
            .conn
            .with_connection(|conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM quick_commands WHERE is_builtin = 1",
                    [],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .expect("count builtin")
    }

    /// 迁移回填必须把 30 条内置默认命令全部标记为 `is_builtin = 1`。
    ///
    /// 这是 R1 的核心回归保护：少标一条，整表同步就会每次多推一条重复命令。
    #[test]
    fn migration_marks_all_builtin_default_commands() {
        let repository = test_repository();

        assert_eq!(
            30,
            count_builtin(&repository),
            "内置默认命令应全部被标记为 is_builtin"
        );
        for command in ["df -h", "ls -la", "git status", "docker ps", "uptime"] {
            let found = repository
                .list()
                .expect("list")
                .into_iter()
                .find(|item| item.command == command)
                .unwrap_or_else(|| panic!("内置命令缺失: {command}"));
            assert!(found.is_builtin, "内置命令 {command} 未被标记为 is_builtin");
        }
    }

    /// 用户自建命令必须保持 `is_builtin = 0`，否则会被误判为内置而不参与同步。
    #[test]
    fn user_created_commands_are_not_marked_builtin() {
        let repository = test_repository();
        let id = insert_grouped_command(&repository, "echo my-own-command", "mine", "blue");

        assert!(!is_builtin(&repository, id));
    }

    /// 回填必须幂等：重复执行不会把用户命令误标为内置，也不改变已标记的行。
    #[test]
    fn builtin_backfill_is_idempotent() {
        let repository = test_repository();
        let user_id = insert_grouped_command(&repository, "echo keep-me", "mine", "blue");
        let before = count_builtin(&repository);

        // 模拟迁移重复执行（同一条 UPDATE 再跑两遍）
        for _ in 0..2 {
            repository
                .conn
                .with_connection(|conn| {
                    conn.execute_batch(
                        "UPDATE quick_commands
                         SET is_builtin = 1
                         WHERE connection_id IS NULL
                           AND LOWER(TRIM(command)) IN ('df -h', 'ls -la', 'git status')",
                    )?;
                    Ok(())
                })
                .expect("re-run backfill");
        }

        assert_eq!(before, count_builtin(&repository), "重复回填改变了标记数量");
        assert!(!is_builtin(&repository, user_id), "用户命令被误标为内置");
    }

    fn find_builtin_id(repository: &QuickCommandRepository, command: &str) -> i64 {
        repository
            .list()
            .expect("list")
            .into_iter()
            .find(|item| item.is_builtin && item.command == command)
            .and_then(|item| item.id)
            .unwrap_or_else(|| panic!("missing builtin command {command}"))
    }

    /// 用户通过编辑保存改过的内置命令：清除 is_builtin，转为用户数据同步。
    #[test]
    fn updating_builtin_command_marks_it_as_user_data() {
        let repository = test_repository();
        let id = find_builtin_id(&repository, "df -h");
        let mut command = repository.get(id).expect("load").expect("command");
        assert!(command.is_builtin);

        command.command = "df -i".to_string();
        repository.update(&command).expect("update builtin command");

        let saved = repository.get(id).expect("load").expect("command");
        assert!(!saved.is_builtin, "编辑后的内置命令应按用户数据同步");
    }

    /// 置顶内置命令同样算用户修改。
    #[test]
    fn pinning_builtin_command_marks_it_as_user_data() {
        let repository = test_repository();
        let id = find_builtin_id(&repository, "git status");

        repository.toggle_pin(id).expect("pin builtin command");

        let saved = repository.get(id).expect("load").expect("command");
        assert!(saved.pinned);
        assert!(!saved.is_builtin, "置顶后的内置命令应按用户数据同步");
    }

    /// 分组、颜色、排序变更都会把受影响的内置命令转成用户数据。
    #[test]
    fn group_and_order_mutations_mark_builtin_commands_as_user_data() {
        let repository = test_repository();
        let df_id = find_builtin_id(&repository, "df -h");
        let git_id = find_builtin_id(&repository, "git status");
        let docker_id = find_builtin_id(&repository, "docker ps");
        let files_id = find_builtin_id(&repository, "ls -la");

        repository
            .update_sort_order(git_id, 9999)
            .expect("reorder builtin command");
        assert!(!repository.get(git_id).unwrap().unwrap().is_builtin);

        repository
            .rename_group("System", Some("System 2"))
            .expect("rename group");
        assert!(!repository.get(df_id).unwrap().unwrap().is_builtin);

        repository
            .recolor_group("Docker", Some("green"))
            .expect("recolor group");
        assert!(!repository.get(docker_id).unwrap().unwrap().is_builtin);

        repository.clear_group("Files").expect("clear group");
        assert!(!repository.get(files_id).unwrap().unwrap().is_builtin);
    }

    /// 新插入的命令默认 `is_builtin = 0` —— 依赖列上的 DEFAULT 约束。
    #[test]
    fn newly_inserted_commands_default_to_not_builtin() {
        let repository = test_repository();
        let mut item = QuickCommand::new("echo fresh".to_string());
        let id = repository.insert(&mut item).expect("insert");

        assert!(!is_builtin(&repository, id));
        assert!(!item.is_builtin);
    }

    fn insert_connection(repository: &QuickCommandRepository, id: i64) {
        repository
            .conn
            .with_connection(|conn| {
                conn.execute(
                    "INSERT INTO connections
                     (id, name, connection_type, params, created_at, updated_at)
                     VALUES (?1, ?2, 'ssh', '{}', 0, 0)",
                    rusqlite::params![id, format!("connection-{id}")],
                )?;
                Ok(())
            })
            .expect("insert connection");
    }

    #[test]
    fn group_management_updates_every_command_in_the_group() {
        let repository = test_repository();
        let first_id = insert_grouped_command(&repository, "echo first", "deploy", "blue");
        let second_id = insert_grouped_command(&repository, "echo second", "deploy", "blue");

        repository
            .rename_group(" deploy ", Some(" production "))
            .expect("rename group");
        repository
            .recolor_group(" production ", Some(" green "))
            .expect("recolor group");

        for id in [first_id, second_id] {
            let command = repository.get(id).expect("load command").expect("command");
            assert_eq!(Some("production"), command.group_name.as_deref());
            assert_eq!(Some("green"), command.group_color.as_deref());
        }
    }

    #[test]
    fn clearing_group_preserves_commands_and_clears_name_and_color() {
        let repository = test_repository();
        let id = insert_grouped_command(&repository, "echo keep", "deploy", "purple");

        repository.clear_group(" deploy ").expect("clear group");

        let command = repository.get(id).expect("load command").expect("command");
        assert_eq!("echo keep", command.command);
        assert_eq!(None, command.group_name);
        assert_eq!(None, command.group_color);
    }

    #[test]
    fn shortcut_round_trips_updates_and_can_be_cleared() {
        let repository = test_repository();
        let mut command = QuickCommand::new("cargo test".to_string());
        command.shortcut = Some("ctrl-alt-t".to_string());

        let id = repository.insert(&mut command).expect("insert command");
        assert_eq!(
            Some("ctrl-alt-t"),
            repository
                .get(id)
                .expect("load command")
                .expect("command")
                .shortcut
                .as_deref()
        );

        command.shortcut = Some("ctrl-shift-t".to_string());
        repository.update(&command).expect("update shortcut");
        assert_eq!(
            Some("ctrl-shift-t"),
            repository
                .get(id)
                .expect("load updated command")
                .expect("command")
                .shortcut
                .as_deref()
        );

        command.shortcut = None;
        repository.update(&command).expect("clear shortcut");
        assert_eq!(
            None,
            repository
                .get(id)
                .expect("load cleared command")
                .expect("command")
                .shortcut
        );
    }

    #[test]
    fn connection_listing_includes_global_commands_without_leaking_other_connections() {
        let repository = test_repository();
        insert_connection(&repository, 7);
        insert_connection(&repository, 8);
        let mut global = QuickCommand::new("echo global".to_string());
        global.shortcut = Some("ctrl-alt-g".to_string());
        repository.insert(&mut global).expect("insert global");

        let mut current = QuickCommand::new("echo current".to_string()).for_connection(7);
        current.shortcut = Some("ctrl-alt-c".to_string());
        repository.insert(&mut current).expect("insert current");

        let mut other = QuickCommand::new("echo other".to_string()).for_connection(8);
        other.shortcut = Some("ctrl-alt-o".to_string());
        repository.insert(&mut other).expect("insert other");

        let current_commands = repository
            .list_by_connection(Some(7))
            .expect("list current connection");
        assert!(
            current_commands
                .iter()
                .any(|command| command.command == "echo global")
        );
        assert!(
            current_commands
                .iter()
                .any(|command| command.command == "echo current")
        );
        assert!(
            current_commands
                .iter()
                .all(|command| command.command != "echo other")
        );

        let global_commands = repository
            .list_by_connection(None)
            .expect("list global commands");
        assert!(
            global_commands
                .iter()
                .any(|command| command.command == "echo global")
        );
        assert!(
            global_commands
                .iter()
                .all(|command| command.connection_id.is_none())
        );
    }
}
