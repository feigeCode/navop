use crate::storage::traits::SharedString;
use anyhow::Result;
#[cfg(feature = "desktop")]
use gpui::App;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::crypto;
use crate::storage::connection::SqliteConnection;
use crate::storage::credential_vault::CredentialRepository;
#[cfg(feature = "desktop")]
use crate::storage::manager::GlobalStorageState;
use crate::storage::manager::now;
use crate::storage::models::{ExtensionConnectionParams, has_connection_decrypt_failure};
#[cfg(feature = "desktop")]
use crate::storage::quick_command::QuickCommandRepository;
use crate::storage::row_mapping::FromSqliteRow;
use crate::storage::traits::Repository;
use crate::storage::{ConnectionType, PreferredOpenMode, StoredConnection, Workspace};
#[cfg(feature = "desktop")]
use crate::storage::{
    SftpFavoritePathRepository, SqlExecutionHistoryRepository, TeamKeyCacheRepository,
    TeamMembershipCacheRepository, TerminalCommandHistoryRepository,
};

/// `preferred_open_mode` 列的序列化形态（与云同步 JSON 保持一致）。
fn serialize_preferred_open_mode(mode: Option<PreferredOpenMode>) -> Result<Option<String>> {
    mode.map(|mode| serde_json::to_string(&mode).map_err(Into::into))
        .transpose()
}

struct ConnectionRow {
    id: i64,
    credential_revision: i64,
    name: String,
    connection_type: String,
    params: String,
    workspace_id: Option<i64>,
    selected_databases: Option<String>,
    remark: Option<String>,
    sync_enabled: bool,
    cloud_id: Option<String>,
    last_synced_at: Option<i64>,
    last_used_at: Option<i64>,
    sort_order: Option<i32>,
    created_at: i64,
    updated_at: i64,
    team_id: Option<String>,
    owner_id: Option<String>,
    preferred_open_mode: Option<String>,
    ai_access_level: Option<String>,
}

impl FromSqliteRow for ConnectionRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(ConnectionRow {
            id: row.get("id")?,
            credential_revision: row.get("credential_revision")?,
            name: row.get("name")?,
            connection_type: row.get("connection_type")?,
            params: row.get("params")?,
            workspace_id: row.get("workspace_id")?,
            selected_databases: row.get("selected_databases")?,
            remark: row.get("remark")?,
            sync_enabled: row
                .get::<_, i64>("sync_enabled")
                .map(|v| v != 0)
                .unwrap_or(true),
            cloud_id: row.get("cloud_id")?,
            last_synced_at: row.get("last_synced_at")?,
            last_used_at: row.get("last_used_at")?,
            sort_order: row.get("sort_order").unwrap_or(Some(0)),
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            team_id: row.get("team_id").unwrap_or(None),
            owner_id: row.get("owner_id").unwrap_or(None),
            preferred_open_mode: row.get("preferred_open_mode").unwrap_or(None),
            ai_access_level: row.get("ai_access_level").unwrap_or(None),
        })
    }
}

impl From<ConnectionRow> for StoredConnection {
    fn from(row: ConnectionRow) -> Self {
        let mut conn = StoredConnection {
            id: Some(row.id),
            credential_revision: Some(row.credential_revision),
            name: row.name,
            connection_type: ConnectionType::from_str(&row.connection_type),
            params: row.params,
            workspace_id: row.workspace_id,
            selected_databases: row.selected_databases,
            remark: row.remark,
            sync_enabled: row.sync_enabled,
            cloud_id: row.cloud_id,
            last_synced_at: row.last_synced_at,
            last_used_at: row.last_used_at,
            sort_order: row.sort_order,
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
            team_id: row.team_id,
            owner_id: row.owner_id,
            preferred_open_mode: row
                .preferred_open_mode
                .as_deref()
                .and_then(|mode| serde_json::from_str::<Option<PreferredOpenMode>>(mode).ok())
                .flatten(),
            ai_access_level: tool_runtime::AiAccessLevel::from_storage(
                row.ai_access_level.as_deref(),
            ),
        };
        // 从数据库读取后自动解密敏感字段
        conn.params = conn.decrypt_params();
        conn
    }
}

struct WorkspaceRow {
    id: i64,
    name: String,
    color: Option<String>,
    icon: Option<String>,
    parent_id: Option<i64>,
    created_at: i64,
    updated_at: i64,
    cloud_id: Option<String>,
    last_synced_at: Option<i64>,
    sort_order: Option<i32>,
    sidebar_collapsed: bool,
}

impl FromSqliteRow for WorkspaceRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(WorkspaceRow {
            id: row.get("id")?,
            name: row.get("name")?,
            color: row.get("color")?,
            icon: row.get("icon")?,
            parent_id: row.get("parent_id")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            cloud_id: row.get("cloud_id")?,
            last_synced_at: row.get("last_synced_at").unwrap_or(None),
            sort_order: row.get("sort_order").unwrap_or(Some(0)),
            sidebar_collapsed: row.get("sidebar_collapsed").unwrap_or(false),
        })
    }
}

impl From<WorkspaceRow> for Workspace {
    fn from(row: WorkspaceRow) -> Self {
        Workspace {
            id: Some(row.id),
            name: row.name,
            color: row.color,
            icon: row.icon,
            parent_id: row.parent_id,
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
            cloud_id: row.cloud_id,
            last_synced_at: row.last_synced_at,
            sort_order: row.sort_order,
            sidebar_collapsed: row.sidebar_collapsed,
        }
    }
}

#[derive(Clone)]
pub struct ConnectionRepository {
    conn: SqliteConnection,
}

impl ConnectionRepository {
    pub fn new(conn: SqliteConnection) -> Self {
        Self { conn }
    }

    /// Returns a credential repository backed by the same local database.
    ///
    /// Runtime connection consumers use this to resolve vault references into
    /// temporary connection clones immediately before connecting.
    pub fn credential_repository(&self) -> CredentialRepository {
        CredentialRepository::new(self.conn.clone())
    }

    /// 连接级 AI 访问策略的读写入口（issue #437）。
    ///
    /// 策略是 `connections.ai_access_level` 列（`NULL` = 默认「允许」），随连接一起
    /// 云同步与导入导出。
    /// 读取连接的 AI 访问策略（`NULL` 按允许处理）。
    pub fn ai_access_level(&self, connection_id: i64) -> Result<tool_runtime::AiAccessLevel> {
        self.conn.with_connection(|conn| {
            let level: Option<Option<String>> = conn
                .query_row(
                    "SELECT ai_access_level FROM connections WHERE id = ?1",
                    params![connection_id],
                    |row| row.get(0),
                )
                .optional()?;
            let level =
                level.ok_or_else(|| anyhow::anyhow!("connection {connection_id} was not found"))?;
            Ok(tool_runtime::AiAccessLevel::from_storage(level.as_deref()))
        })
    }

    /// 批量读取连接的 AI 访问策略，只返回非默认档位的连接。
    pub fn ai_access_levels(
        &self,
    ) -> Result<std::collections::HashMap<i64, tool_runtime::AiAccessLevel>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, ai_access_level FROM connections WHERE ai_access_level IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            let mut levels = std::collections::HashMap::new();
            for row in rows {
                let (id, level) = row?;
                levels.insert(
                    id,
                    tool_runtime::AiAccessLevel::from_storage(level.as_deref()),
                );
            }
            Ok(levels)
        })
    }

    /// 列出被限制（只读或禁止）AI 操作的连接，按策略从重到轻排序。
    pub fn ai_access_restricted(&self) -> Result<Vec<tool_runtime::RestrictedConnection>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, ai_access_level FROM connections WHERE ai_access_level IS NOT NULL AND ai_access_level != 'allowed'",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(tool_runtime::RestrictedConnection {
                    connection_id: row.get(0)?,
                    name: row.get(1)?,
                    level: tool_runtime::AiAccessLevel::from_storage(
                        row.get::<_, Option<String>>(2)?.as_deref(),
                    ),
                })
            })?;
            let mut restricted = Vec::new();
            for row in rows {
                restricted.push(row?);
            }
            Ok(restricted)
        })
    }

    pub fn set_ai_access_level(
        &self,
        connection_id: i64,
        level: tool_runtime::AiAccessLevel,
    ) -> Result<()> {
        // 「允许」写回 `NULL`，让默认值不落库（升级上来的旧行同样保持为空）。
        let stored = (level != tool_runtime::AiAccessLevel::Allowed).then(|| level.as_str());
        self.conn.with_connection(|conn| {
            let updated = conn.execute(
                "UPDATE connections SET ai_access_level = ?1 WHERE id = ?2",
                params![stored, connection_id],
            )?;
            anyhow::ensure!(updated == 1, "Connection {connection_id} not found");
            Ok(())
        })
    }

    /// Resolves local secrets and shared Auth passwords through a connection-scoped reference.
    pub fn resolve_extension_secret(&self, extension_id: &str, reference: &str) -> Result<Vec<u8>> {
        let (connection_id, field_id) = reference
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("extension secret reference must be <id>:<field>"))?;
        let connection_id = connection_id.parse::<i64>()?;
        let raw = self.conn.with_connection(|conn| {
            conn.query_row(
                "SELECT connection_type, params FROM connections WHERE id = ?1",
                [connection_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(Into::into)
        })?;
        let (connection_type, params) =
            raw.ok_or_else(|| anyhow::anyhow!("extension connection was not found"))?;
        anyhow::ensure!(
            ConnectionType::from_str(&connection_type) == ConnectionType::Extension,
            "connection is not an extension connection"
        );
        let params: ExtensionConnectionParams = serde_json::from_str(&params)?;
        params.validate()?;
        anyhow::ensure!(
            params.extension_id == extension_id,
            "extension does not own this connection"
        );
        let shared_auth_selected = field_id.rsplit_once('.').is_some_and(|(field, suffix)| {
            suffix == "password"
                && params
                    .config
                    .get(field)
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|auth| auth.contains_key("credential_reference"))
        });
        if shared_auth_selected {
            return self
                .resolve_shared_extension_secret(&params, field_id)
                .map(String::into_bytes);
        }
        let Some(encrypted) = params.secrets.get(field_id) else {
            return self
                .resolve_shared_extension_secret(&params, field_id)
                .map(String::into_bytes);
        };
        anyhow::ensure!(
            crypto::has_master_key() && crypto::is_encrypted(encrypted),
            "extension connection secret cannot be decrypted safely"
        );
        let secret = crypto::decrypt_password(encrypted);
        anyhow::ensure!(
            !secret.is_empty(),
            "extension connection secret decryption failed"
        );
        Ok(secret.into_bytes())
    }

    pub fn get_for_sensitive_export(
        &self,
        id: i64,
        expected_team_id: Option<&str>,
        expected_owner_id: Option<&str>,
    ) -> Result<Option<StoredConnection>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level
                 FROM connections
                 WHERE id = ?1
                   AND ((team_id = ?2) OR (team_id IS NULL AND ?2 IS NULL))
                   AND ((owner_id = ?3) OR (owner_id IS NULL AND ?3 IS NULL))",
            )?;
            let mut rows = stmt.query(params![id, expected_team_id, expected_owner_id])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let row = ConnectionRow::from_row(row)?;
            let params_are_valid_json =
                serde_json::from_str::<serde_json::Value>(&row.params).is_ok();
            let decrypt_failure = has_connection_decrypt_failure(
                ConnectionType::from_str(&row.connection_type),
                &row.params,
            );
            if !params_are_valid_json || decrypt_failure {
                anyhow::bail!("Sensitive connection information is unavailable");
            }
            Ok(Some(row.into()))
        })
    }

    pub fn upsert_cloud_connection(&self, item: &mut StoredConnection) -> Result<()> {
        // 云端下行可能携带旧版 Mqtt 形态,写入前归一为扩展连接
        item.try_migrate_legacy_middleware_connection();
        let cloud_id = item
            .cloud_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Cloud connection requires cloud_id"))?;
        let connection_type = item.connection_type.to_string();
        let encrypted_params = item.try_encrypt_params()?;
        let sync_enabled = i64::from(item.sync_enabled);
        let preferred_open_mode = serialize_preferred_open_mode(item.preferred_open_mode)?;
        // 默认「允许」写 `NULL`，与 `set_ai_access_level` 的语义保持一致。
        let ai_access_level = (item.ai_access_level != tool_runtime::AiAccessLevel::Allowed)
            .then(|| item.ai_access_level.as_str());
        let ts = now();
        let (id, credential_revision) = self.conn.with_connection(|conn| {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                TransactionBehavior::Immediate,
            )?;
            let existing_id = tx
                .query_row(
                    "SELECT id FROM connections WHERE cloud_id = ?1 ORDER BY id LIMIT 1",
                    params![cloud_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let id = if let Some(id) = existing_id {
                let updated = tx.execute(
                    "UPDATE connections SET name = ?1, connection_type = ?2, params = ?3, workspace_id = ?4, selected_databases = ?5, remark = ?6, sync_enabled = ?7, cloud_id = ?8, last_synced_at = ?9, team_id = ?10, owner_id = ?11, preferred_open_mode = ?12, ai_access_level = ?13, updated_at = ?14, credential_revision = credential_revision + 1 WHERE id = ?15 AND credential_revision < ?16",
                    params![item.name, connection_type, encrypted_params, item.workspace_id, item.selected_databases, item.remark, sync_enabled, cloud_id, item.last_synced_at, item.team_id, item.owner_id, preferred_open_mode, ai_access_level, ts, id, i64::MAX],
                )?;
                anyhow::ensure!(
                    updated == 1,
                    "Connection {id} credential revision is exhausted"
                );
                id
            } else {
                tx.execute(
                    "INSERT INTO connections (name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, team_id, owner_id, preferred_open_mode, ai_access_level, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    params![item.name, connection_type, encrypted_params, item.workspace_id, item.selected_databases, item.remark, sync_enabled, cloud_id, item.last_synced_at, item.team_id, item.owner_id, preferred_open_mode, ai_access_level, ts, ts],
                )?;
                tx.last_insert_rowid()
            };
            let credential_revision = tx.query_row(
                "SELECT credential_revision FROM connections WHERE id = ?1",
                params![id],
                |row| row.get::<_, i64>(0),
            )?;
            tx.commit()?;
            Ok((id, credential_revision))
        })?;
        item.id = Some(id);
        item.credential_revision = Some(credential_revision);
        item.created_at.get_or_insert(ts);
        item.updated_at = Some(ts);
        Ok(())
    }

    pub fn update_workspace(&self, id: i64, workspace_id: Option<i64>) -> Result<i64> {
        let ts = now();
        self.conn.with_connection(|conn| {
            let updated = conn.execute(
                "UPDATE connections SET workspace_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![workspace_id, ts, id],
            )?;
            anyhow::ensure!(updated == 1, "Connection {id} not found");
            Ok(ts)
        })
    }
}

impl Repository for ConnectionRepository {
    type Entity = StoredConnection;

    fn entity_type(&self) -> SharedString {
        SharedString::from("Connection")
    }

    fn insert(&self, item: &mut Self::Entity) -> Result<i64> {
        // 导入/恢复等路径可能落库旧版 Mqtt 形态,写入前归一为扩展连接
        item.try_migrate_legacy_middleware_connection();
        let name = item.name.clone();
        let connection_type = item.connection_type.to_string();
        let params_str = item.try_encrypt_params()?;
        let workspace_id = item.workspace_id;
        let selected_databases = item.selected_databases.clone();
        let remark = item.remark.clone();
        let sync_enabled = if item.sync_enabled { 1i64 } else { 0i64 };
        let cloud_id = item.cloud_id.clone();
        let last_synced_at = item.last_synced_at;
        let team_id = item.team_id.clone();
        let owner_id = item.owner_id.clone();
        // 默认「允许」写 `NULL`，与 `set_ai_access_level` 的语义保持一致。
        let ai_access_level = (item.ai_access_level != tool_runtime::AiAccessLevel::Allowed)
            .then(|| item.ai_access_level.as_str());
        let ts = now();

        let id = self.conn.with_connection(|conn| {
            conn.execute(
                "INSERT INTO connections (name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, team_id, owner_id, ai_access_level, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![name, connection_type, params_str, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, team_id, owner_id, ai_access_level, ts, ts],
            )?;
            Ok(conn.last_insert_rowid())
        })?;

        item.id = Some(id);
        item.credential_revision = Some(1);
        item.created_at = Some(ts);
        item.updated_at = Some(ts);

        Ok(id)
    }

    fn update(&self, item: &Self::Entity) -> Result<()> {
        let id = item
            .id
            .ok_or_else(|| anyhow::anyhow!("Cannot update without ID"))?;
        let name = item.name.clone();
        let connection_type = item.connection_type.to_string();
        let params_str = item.try_encrypt_params()?;
        let workspace_id = item.workspace_id;
        let selected_databases = item.selected_databases.clone();
        let remark = item.remark.clone();
        let sync_enabled = if item.sync_enabled { 1i64 } else { 0i64 };
        let team_id = item.team_id.clone();
        let owner_id = item.owner_id.clone();
        let preferred_open_mode = serialize_preferred_open_mode(item.preferred_open_mode)?;
        // 默认「允许」写 `NULL`，与 `set_ai_access_level` 的语义保持一致。
        let ai_access_level = (item.ai_access_level != tool_runtime::AiAccessLevel::Allowed)
            .then(|| item.ai_access_level.as_str());
        let ts = now();

        self.conn.with_connection(|conn| {
            // 同步元数据只能由同步路径写入，避免旧表单快照覆盖并发同步结果。
            let updated = conn.execute(
                "UPDATE connections SET name = ?1, connection_type = ?2, params = ?3, workspace_id = ?4, selected_databases = ?5, remark = ?6, sync_enabled = ?7, team_id = ?8, owner_id = ?9, preferred_open_mode = ?10, ai_access_level = ?11, updated_at = ?12, credential_revision = credential_revision + 1 WHERE id = ?13 AND credential_revision < ?14",
                params![name, connection_type, params_str, workspace_id, selected_databases, remark, sync_enabled, team_id, owner_id, preferred_open_mode, ai_access_level, ts, id, i64::MAX],
            )?;
            anyhow::ensure!(
                updated == 1,
                "Connection {id} not found or credential revision exhausted"
            );
            Ok(())
        })
    }

    fn delete(&self, id: i64) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute("DELETE FROM connections WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    fn get(&self, id: i64) -> Result<Option<Self::Entity>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level FROM connections WHERE id = ?1",
            )?;
            let mut rows = stmt.query(params![id])?;
            if let Some(row) = rows.next()? {
                Ok(Some(ConnectionRow::from_row(row)?.into()))
            } else {
                Ok(None)
            }
        })
    }

    fn list(&self) -> Result<Vec<Self::Entity>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level FROM connections ORDER BY COALESCE(last_used_at, updated_at, created_at) DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |row| ConnectionRow::from_row(row))?;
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
                conn.query_row("SELECT COUNT(*) FROM connections", [], |row| row.get(0))?;
            Ok(count)
        })
    }

    fn exists(&self, id: i64) -> Result<bool> {
        self.conn.with_connection(|conn| {
            let exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM connections WHERE id = ?1)",
                params![id],
                |row| row.get(0),
            )?;
            Ok(exists == 1)
        })
    }
}

impl ConnectionRepository {
    pub fn list_by_workspace(&self, workspace_id: Option<i64>) -> Result<Vec<StoredConnection>> {
        self.conn.with_connection(|conn| {
            let sql = if workspace_id.is_some() {
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level FROM connections WHERE workspace_id = ?1 ORDER BY COALESCE(last_used_at, updated_at, created_at) DESC, id DESC"
            } else {
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level FROM connections WHERE workspace_id IS NULL ORDER BY COALESCE(last_used_at, updated_at, created_at) DESC, id DESC"
            };
            let mut stmt = conn.prepare(sql)?;

            let mut results = Vec::new();
            if let Some(wid) = workspace_id {
                let rows = stmt.query_map(params![wid], |row| ConnectionRow::from_row(row))?;
                for row in rows {
                    results.push(row?.into());
                }
            } else {
                let rows = stmt.query_map([], |row| ConnectionRow::from_row(row))?;
                for row in rows {
                    results.push(row?.into());
                }
            }
            Ok(results)
        })
    }

    /// 更新连接的同步状态
    ///
    /// 同步成功后调用，设置 cloud_id 和 last_synced_at
    pub fn update_sync_status(
        &self,
        id: i64,
        cloud_id: Option<String>,
        last_synced_at: Option<i64>,
    ) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET cloud_id = ?1, last_synced_at = ?2 WHERE id = ?3",
                params![cloud_id, last_synced_at, id],
            )?;
            Ok(())
        })
    }

    pub fn update_sync_status_with_updated_at(
        &self,
        id: i64,
        cloud_id: Option<String>,
        last_synced_at: Option<i64>,
        updated_at: i64,
    ) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET cloud_id = ?1, last_synced_at = ?2, updated_at = ?3 WHERE id = ?4",
                params![cloud_id, last_synced_at, updated_at, id],
            )?;
            Ok(())
        })
    }

    /// 对齐连接所属的工作空间（同步时按云端记录解析结果写入）
    ///
    /// 与 [`Self::update_sync_status`] 不同，这里刻意不改动 `updated_at`：
    /// 归属对齐属于同步过程自身的收敛动作，不应该看起来像一次本地修改。
    pub fn update_workspace_id(&self, id: i64, workspace_id: Option<i64>) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET workspace_id = ?1 WHERE id = ?2",
                params![workspace_id, id],
            )?;
            Ok(())
        })
    }

    /// 记录连接最近一次被打开的时间，不影响内容更新时间和云同步判断。
    pub fn touch_last_used(&self, id: i64) -> Result<()> {
        let ts = now();
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET last_used_at = ?1 WHERE id = ?2",
                params![ts, id],
            )?;
            Ok(())
        })
    }

    /// 清除最近使用时间，使连接从"最近使用"列表中消失；同样不影响内容更新时间和云同步判断。
    pub fn clear_last_used(&self, id: i64) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET last_used_at = NULL WHERE id = ?1",
                params![id],
            )?;
            Ok(())
        })
    }

    /// 批量更新连接手动排序；仅 `ConnectionSortOrder::Manual` 模式会触发。
    pub fn update_sort_orders(&self, orders: &[(i64, i32)]) -> Result<()> {
        self.conn.with_connection(|conn| {
            for (id, sort_order) in orders {
                conn.execute(
                    "UPDATE connections SET sort_order = ?1 WHERE id = ?2",
                    params![sort_order, id],
                )?;
            }
            Ok(())
        })
    }

    /// 查询需要同步的连接（sync_enabled=true 且 cloud_id 为空或 updated_at > last_synced_at）
    pub fn list_pending_sync(&self) -> Result<Vec<StoredConnection>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level
                 FROM connections
                 WHERE sync_enabled = 1 AND (cloud_id IS NULL OR updated_at > COALESCE(last_synced_at, 0))
                 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], |row| ConnectionRow::from_row(row))?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?.into());
            }
            Ok(results)
        })
    }

    /// 根据 cloud_id 查询连接
    pub fn get_by_cloud_id(&self, cloud_id: &str) -> Result<Option<StoredConnection>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level
                 FROM connections WHERE cloud_id = ?1",
            )?;
            let mut rows = stmt.query(params![cloud_id])?;
            if let Some(row) = rows.next()? {
                Ok(Some(ConnectionRow::from_row(row)?.into()))
            } else {
                Ok(None)
            }
        })
    }

    /// 检测启用同步的连接中是否存在解密失败的数据。
    ///
    /// 返回值为 (id, name) 列表，便于上层记录日志与阻断同步。
    pub fn list_sync_decrypt_failures(&self) -> Result<Vec<(i64, String)>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, connection_type, params FROM connections WHERE sync_enabled = 1 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                let id: i64 = row.get("id")?;
                let name: String = row.get("name")?;
                let connection_type: String = row.get("connection_type")?;
                let params: String = row.get("params")?;
                Ok((id, name, connection_type, params))
            })?;

            let mut failures = Vec::new();
            for row in rows {
                let (id, name, connection_type, params) = row?;
                if has_connection_decrypt_failure(
                    ConnectionType::from_str(&connection_type),
                    &params,
                ) {
                    failures.push((id, name));
                }
            }
            Ok(failures)
        })
    }

    /// 按团队 ID 查询连接
    pub fn list_by_team(&self, team_id: &str) -> Result<Vec<StoredConnection>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level FROM connections WHERE team_id = ?1 ORDER BY COALESCE(last_used_at, updated_at, created_at) DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![team_id], |row| ConnectionRow::from_row(row))?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?.into());
            }
            Ok(results)
        })
    }

    /// 查询个人连接（team_id 为 NULL）
    pub fn list_personal(&self) -> Result<Vec<StoredConnection>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, credential_revision, name, connection_type, params, workspace_id, selected_databases, remark, sync_enabled, cloud_id, last_synced_at, last_used_at, sort_order, created_at, updated_at, team_id, owner_id, preferred_open_mode, ai_access_level FROM connections WHERE team_id IS NULL ORDER BY COALESCE(last_used_at, updated_at, created_at) DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |row| ConnectionRow::from_row(row))?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?.into());
            }
            Ok(results)
        })
    }
}

#[derive(Clone)]
pub struct WorkspaceRepository {
    conn: SqliteConnection,
}

impl WorkspaceRepository {
    pub fn new(conn: SqliteConnection) -> Self {
        Self { conn }
    }

    pub fn update_from_cloud(&self, item: &Workspace) -> Result<()> {
        let id = item
            .id
            .ok_or_else(|| anyhow::anyhow!("Cannot update without ID"))?;
        let name = item.name.clone();
        let color = item.color.clone();
        let icon = item.icon.clone();
        let cloud_id = item.cloud_id.clone();
        let last_synced_at = item.last_synced_at;
        let sort_order = item.sort_order;
        let updated_at = item.updated_at.unwrap_or_else(now);

        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET name = ?1, color = ?2, icon = ?3, cloud_id = ?4, last_synced_at = ?5, sort_order = COALESCE(?6, sort_order), updated_at = ?7 WHERE id = ?8",
                params![name, color, icon, cloud_id, last_synced_at, sort_order, updated_at, id],
            )?;
            Ok(())
        })
    }

    /// 更新工作空间的云端同步状态
    pub fn update_cloud_id(&self, local_id: i64, cloud_id: Option<String>) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET cloud_id = ?1 WHERE id = ?2",
                params![cloud_id, local_id],
            )?;
            Ok(())
        })
    }

    /// 对齐工作空间的父分组（同步时按云端记录解析结果写入）
    ///
    /// 刻意不改动 `updated_at`：层级对齐属于同步过程自身的收敛动作，
    /// 不应该看起来像一次本地修改。
    pub fn update_parent_id(&self, local_id: i64, parent_id: Option<i64>) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET parent_id = ?1 WHERE id = ?2",
                params![parent_id, local_id],
            )?;
            Ok(())
        })
    }

    /// 更新工作空间的云端同步状态和最后同步时间。
    pub fn update_sync_status(
        &self,
        local_id: i64,
        cloud_id: Option<String>,
        last_synced_at: Option<i64>,
    ) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET cloud_id = ?1, last_synced_at = ?2 WHERE id = ?3",
                params![cloud_id, last_synced_at, local_id],
            )?;
            Ok(())
        })
    }

    pub fn update_sort_orders(&self, orders: &[(i64, i32)]) -> Result<()> {
        self.conn.with_connection(|conn| {
            let tx = conn.unchecked_transaction()?;
            let ts = now();
            for (id, sort_order) in orders {
                tx.execute(
                    "UPDATE workspaces SET sort_order = ?1, updated_at = ?2 WHERE id = ?3",
                    params![sort_order, ts, id],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn update_sidebar_collapsed(&self, workspace_id: i64, collapsed: bool) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET sidebar_collapsed = ?1 WHERE id = ?2",
                params![collapsed, workspace_id],
            )?;
            Ok(())
        })
    }

    pub fn set_all_sidebar_collapsed(&self, collapsed: bool) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET sidebar_collapsed = ?1",
                params![collapsed],
            )?;
            Ok(())
        })
    }

    fn next_sort_order(&self) -> Result<i32> {
        self.conn.with_connection(|conn| {
            let max_order: Option<i32> =
                conn.query_row("SELECT MAX(sort_order) FROM workspaces", [], |row| {
                    row.get(0)
                })?;
            Ok(max_order.unwrap_or(-1) + 1)
        })
    }
}

impl Repository for WorkspaceRepository {
    type Entity = Workspace;

    fn entity_type(&self) -> SharedString {
        SharedString::from("Workspace")
    }

    fn insert(&self, item: &mut Self::Entity) -> Result<i64> {
        let name = item.name.clone();
        let color = item.color.clone();
        let icon = item.icon.clone();
        let parent_id = item.parent_id;
        let cloud_id = item.cloud_id.clone();
        let last_synced_at = item.last_synced_at;
        let sort_order = item.sort_order.unwrap_or(self.next_sort_order()?);
        let sidebar_collapsed = item.sidebar_collapsed;
        let ts = now();

        let id = self.conn.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workspaces (name, color, icon, parent_id, cloud_id, last_synced_at, sort_order, sidebar_collapsed, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![name, color, icon, parent_id, cloud_id, last_synced_at, sort_order, sidebar_collapsed, ts, ts],
            )?;
            Ok(conn.last_insert_rowid())
        })?;

        item.id = Some(id);
        item.sort_order = Some(sort_order);
        item.created_at = Some(ts);
        item.updated_at = Some(ts);

        Ok(id)
    }

    fn update(&self, item: &Self::Entity) -> Result<()> {
        let id = item
            .id
            .ok_or_else(|| anyhow::anyhow!("Cannot update without ID"))?;
        let name = item.name.clone();
        let color = item.color.clone();
        let icon = item.icon.clone();
        let parent_id = item.parent_id;
        let cloud_id = item.cloud_id.clone();
        let last_synced_at = item.last_synced_at;
        let sort_order = item.sort_order;
        let sidebar_collapsed = item.sidebar_collapsed;
        let ts = now();

        self.conn.with_connection(|conn| {
            conn.execute(
                "UPDATE workspaces SET name = ?1, color = ?2, icon = ?3, parent_id = ?4, cloud_id = ?5, last_synced_at = ?6, sort_order = COALESCE(?7, sort_order), sidebar_collapsed = ?8, updated_at = ?9 WHERE id = ?10",
                params![name, color, icon, parent_id, cloud_id, last_synced_at, sort_order, sidebar_collapsed, ts, id],
            )?;
            Ok(())
        })
    }

    fn delete(&self, id: i64) -> Result<()> {
        self.conn.with_connection(|conn| {
            let transaction = conn.unchecked_transaction()?;
            // 删除分组时把子分组和直属连接「提升一层」到被删分组的父级；
            // 直接置 NULL 会让它们在连接树里跳到根级或随分组一起消失。
            let Some(parent_id) = transaction
                .query_row(
                    "SELECT parent_id FROM workspaces WHERE id = ?1",
                    params![id],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?
            else {
                return Ok(());
            };
            let ts = now();
            // 提升属于真实的本地归属变更，需要刷新 updated_at 让云同步把它当作
            // 待上传修改，否则下载端会把连接/子分组重新指回已删除的分组。
            transaction.execute(
                "UPDATE workspaces SET parent_id = ?1, updated_at = ?2 WHERE parent_id = ?3",
                params![parent_id, ts, id],
            )?;
            transaction.execute(
                "UPDATE connections SET workspace_id = ?1, updated_at = ?2 WHERE workspace_id = ?3",
                params![parent_id, ts, id],
            )?;
            transaction.execute("DELETE FROM workspaces WHERE id = ?1", params![id])?;
            transaction.commit()?;
            Ok(())
        })
    }

    fn get(&self, id: i64) -> Result<Option<Self::Entity>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare("SELECT id, name, color, icon, parent_id, created_at, updated_at, cloud_id, last_synced_at, sort_order, sidebar_collapsed FROM workspaces WHERE id = ?1")?;
            let mut rows = stmt.query(params![id])?;
            if let Some(row) = rows.next()? {
                Ok(Some(WorkspaceRow::from_row(row)?.into()))
            } else {
                Ok(None)
            }
        })
    }

    fn list(&self) -> Result<Vec<Self::Entity>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare("SELECT id, name, color, icon, parent_id, created_at, updated_at, cloud_id, last_synced_at, sort_order, sidebar_collapsed FROM workspaces ORDER BY sort_order ASC, updated_at DESC, id DESC")?;
            let rows = stmt.query_map([], |row| WorkspaceRow::from_row(row))?;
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
                conn.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row.get(0))?;
            Ok(count)
        })
    }

    fn exists(&self, id: i64) -> Result<bool> {
        self.conn.with_connection(|conn| {
            let exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id = ?1)",
                params![id],
                |row| row.get(0),
            )?;
            Ok(exists == 1)
        })
    }
}

/// 待删除云端记录
#[derive(Debug, Clone)]
pub struct PendingCloudDeletion {
    pub id: Option<i64>,
    pub cloud_id: String,
    pub entity_type: String,
    pub created_at: i64,
}

/// 待删除云端记录仓库
#[derive(Clone)]
pub struct PendingCloudDeletionRepository {
    conn: SqliteConnection,
}

impl PendingCloudDeletionRepository {
    pub fn new(conn: SqliteConnection) -> Self {
        Self { conn }
    }

    /// 添加待删除记录
    pub fn add(&self, cloud_id: &str, entity_type: &str) -> Result<()> {
        let ts = now();
        self.conn.with_connection(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO pending_cloud_deletions (cloud_id, entity_type, created_at) VALUES (?1, ?2, ?3)",
                params![cloud_id, entity_type, ts],
            )?;
            Ok(())
        })
    }

    /// 获取所有待删除的连接
    pub fn list_connections(&self) -> Result<Vec<PendingCloudDeletion>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, cloud_id, entity_type, created_at FROM pending_cloud_deletions WHERE entity_type = 'connection'"
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(PendingCloudDeletion {
                    id: row.get(0)?,
                    cloud_id: row.get(1)?,
                    entity_type: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            Ok(results)
        })
    }

    /// 获取所有待删除的工作空间
    pub fn list_workspaces(&self) -> Result<Vec<PendingCloudDeletion>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, cloud_id, entity_type, created_at FROM pending_cloud_deletions WHERE entity_type = 'workspace'"
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(PendingCloudDeletion {
                    id: row.get(0)?,
                    cloud_id: row.get(1)?,
                    entity_type: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            Ok(results)
        })
    }

    /// 按实体类型列出待删除记录（新增同步类型的通用入口）
    ///
    /// 表结构自始支持任意 entity_type（init 迁移即有该列与索引），
    /// 这里补上通用查询，无需结构迁移。
    pub fn list_by_entity_type(&self, entity_type: &str) -> Result<Vec<PendingCloudDeletion>> {
        self.conn.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, cloud_id, entity_type, created_at
                 FROM pending_cloud_deletions
                 WHERE entity_type = ?1
                 ORDER BY created_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![entity_type], |row| {
                Ok(PendingCloudDeletion {
                    id: row.get(0)?,
                    cloud_id: row.get(1)?,
                    entity_type: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })?;
            let mut results = Vec::new();
            for row in rows {
                results.push(row?);
            }
            Ok(results)
        })
    }

    /// 按实体类型删除一条待删除记录（防止误删其他类型的同 cloud_id 记录）
    pub fn remove_by_entity_type(&self, entity_type: &str, cloud_id: &str) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "DELETE FROM pending_cloud_deletions
                 WHERE entity_type = ?1 AND cloud_id = ?2",
                params![entity_type, cloud_id],
            )?;
            Ok(())
        })
    }

    /// 删除记录（同步成功后调用）
    pub fn remove(&self, cloud_id: &str) -> Result<()> {
        self.conn.with_connection(|conn| {
            conn.execute(
                "DELETE FROM pending_cloud_deletions WHERE cloud_id = ?1",
                params![cloud_id],
            )?;
            Ok(())
        })
    }

    /// 检查 cloud_id 是否在待删除列表中
    pub fn is_pending(&self, cloud_id: &str) -> Result<bool> {
        self.conn.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pending_cloud_deletions WHERE cloud_id = ?1",
                params![cloud_id],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ConnectionRepository, WorkspaceRepository};
    use crate::storage::connection::SqliteConnection;
    use crate::storage::migration::run_migrations;
    use crate::storage::models::{ExtensionConnectionParams, SshAuthMethod, SshParams};
    use crate::storage::traits::Repository;
    use crate::storage::{StoredConnection, Workspace};
    use rusqlite::params;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};

    fn ai_access_test_repository() -> (SqliteConnection, ConnectionRepository) {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::crypto::set_master_key_for_session("ai-access-test-key").unwrap();
        test_repository()
    }

    #[test]
    fn ai_access_level_roundtrips_through_the_connection_row() {
        let (conn, repo) = ai_access_test_repository();
        let mut connection = ssh_connection("prod-db");
        repo.insert(&mut connection).unwrap();
        let id = connection.id.unwrap();

        // 默认（NULL）按「允许」处理，且不出现批量映射里。
        assert_eq!(
            tool_runtime::AiAccessLevel::Allowed,
            repo.ai_access_level(id).unwrap()
        );
        assert!(!repo.ai_access_levels().unwrap().contains_key(&id));

        repo.set_ai_access_level(id, tool_runtime::AiAccessLevel::Denied)
            .unwrap();
        assert_eq!(
            tool_runtime::AiAccessLevel::Denied,
            repo.ai_access_level(id).unwrap()
        );
        assert_eq!(
            Some(tool_runtime::AiAccessLevel::Denied),
            repo.ai_access_levels().unwrap().get(&id).copied()
        );
        let stored: Option<String> = conn
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT ai_access_level FROM connections WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(Some("denied".to_string()), stored);

        // 「允许」等价于默认值：列回到 NULL，批量映射里也不再出现。
        repo.set_ai_access_level(id, tool_runtime::AiAccessLevel::Allowed)
            .unwrap();
        let stored: Option<String> = conn
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT ai_access_level FROM connections WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(None, stored);
        assert!(!repo.ai_access_levels().unwrap().contains_key(&id));
        assert_eq!(
            tool_runtime::AiAccessLevel::Allowed,
            repo.ai_access_level(id).unwrap()
        );
    }

    #[test]
    fn ai_access_level_survives_loading_and_updating_the_connection() {
        let (_conn, repo) = ai_access_test_repository();
        let mut connection = ssh_connection("prod-db");
        repo.insert(&mut connection).unwrap();
        let id = connection.id.unwrap();
        repo.set_ai_access_level(id, tool_runtime::AiAccessLevel::ReadOnly)
            .unwrap();

        // SELECT 列清单漏了该列时这里会读到默认值，测试即失败。
        let mut loaded = repo.get(id).unwrap().expect("connection");
        assert_eq!(
            tool_runtime::AiAccessLevel::ReadOnly,
            loaded.ai_access_level
        );

        // 表单整体更新（改备注）不应把策略重置回默认。
        loaded.remark = Some("touched".to_string());
        repo.update(&loaded).unwrap();
        assert_eq!(
            tool_runtime::AiAccessLevel::ReadOnly,
            repo.ai_access_level(id).unwrap()
        );

        // 通过结构体写回策略同样生效（表单/侧栏统一走这条路）。
        loaded.ai_access_level = tool_runtime::AiAccessLevel::Denied;
        repo.update(&loaded).unwrap();
        assert_eq!(
            tool_runtime::AiAccessLevel::Denied,
            repo.ai_access_level(id).unwrap()
        );
    }

    #[test]
    fn ai_access_restricted_joins_connection_names() {
        let (_conn, repo) = ai_access_test_repository();
        let mut connection = ssh_connection("prod-bastion");
        repo.insert(&mut connection).unwrap();
        let id = connection.id.unwrap();
        repo.set_ai_access_level(id, tool_runtime::AiAccessLevel::Denied)
            .unwrap();

        let restricted = repo.ai_access_restricted().unwrap();
        assert_eq!(1, restricted.len());
        assert_eq!(id, restricted[0].connection_id);
        assert_eq!("prod-bastion", restricted[0].name);
        assert_eq!(tool_runtime::AiAccessLevel::Denied, restricted[0].level);

        repo.set_ai_access_level(id, tool_runtime::AiAccessLevel::Allowed)
            .unwrap();
        assert!(repo.ai_access_restricted().unwrap().is_empty());
    }

    #[test]
    fn cloud_down_sync_applies_and_keeps_ai_access_level() {
        let (_conn, repo) = ai_access_test_repository();
        let mut from_cloud = ssh_connection("prod-db");
        from_cloud.cloud_id = Some("cloud-prod".to_string());
        from_cloud.ai_access_level = tool_runtime::AiAccessLevel::Denied;
        repo.upsert_cloud_connection(&mut from_cloud).unwrap();

        let local_id = from_cloud.id.expect("upsert assigns the local id");
        assert_eq!(
            tool_runtime::AiAccessLevel::Denied,
            repo.ai_access_level(local_id).unwrap()
        );

        // 再次下行时本地 id 不变（云端 upsert 按 cloud_id 就地更新），策略随之更新。
        let mut refresh = ssh_connection("prod-db");
        refresh.cloud_id = Some("cloud-prod".to_string());
        refresh.ai_access_level = tool_runtime::AiAccessLevel::ReadOnly;
        repo.upsert_cloud_connection(&mut refresh).unwrap();
        assert_eq!(local_id, refresh.id.expect("local id is preserved"));
        assert_eq!(
            tool_runtime::AiAccessLevel::ReadOnly,
            repo.ai_access_level(local_id).unwrap()
        );
    }

    #[test]
    fn ai_access_level_reports_missing_connections() {
        let (_conn, repo) = ai_access_test_repository();
        assert!(repo.ai_access_level(424242).is_err());
        assert!(
            repo.set_ai_access_level(424242, tool_runtime::AiAccessLevel::Denied)
                .is_err()
        );
    }

    #[test]
    fn extension_connections_use_standard_repository_and_scoped_secrets() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::crypto::set_master_key_for_session("extension-connection-test-key").unwrap();
        let (conn, repo) = test_repository();
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::from_iter([(
                "url".into(),
                serde_json::Value::String("https://example.test".into()),
            )]),
            std::collections::BTreeMap::from([("api_key".into(), "secret-value".into())]),
        )
        .unwrap();
        let mut connection = StoredConnection::new_extension("Search".into(), params, None);

        repo.insert(&mut connection).unwrap();

        let raw: String = conn
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT params FROM connections WHERE id = ?1",
                    [connection.id.unwrap()],
                    |row| row.get(0),
                )
                .map_err(Into::into)
            })
            .unwrap();
        assert!(!raw.contains("secret-value"));
        assert_eq!(
            b"secret-value",
            repo.resolve_extension_secret(
                "com.example.search",
                &format!("{}:api_key", connection.id.unwrap()),
            )
            .unwrap()
            .as_slice()
        );
        assert!(
            repo.resolve_extension_secret(
                "com.example.other",
                &format!("{}:api_key", connection.id.unwrap()),
            )
            .is_err()
        );
    }

    static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_repository() -> (SqliteConnection, ConnectionRepository) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let counter = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let db_path = std::env::temp_dir().join(format!(
            "onetcli-connection-repository-{}-{unique}-{counter}.db",
            std::process::id(),
        ));
        let _ = std::fs::remove_file(&db_path);
        let conn = SqliteConnection::open_with_pool_size(&db_path, 1).expect("open sqlite");
        conn.with_connection(|conn| run_migrations(conn))
            .expect("run migrations");
        let repo = ConnectionRepository::new(conn.clone());
        (conn, repo)
    }

    fn ssh_connection(name: &str) -> StoredConnection {
        StoredConnection::new_ssh(
            name.to_string(),
            SshParams {
                isolate_session: None,
                otp: None,
                remote_file: None,
                sftp_default_directory: None,
                disabled_jump_server: None,
                sftp_account: None,
                host: format!("{name}.example.com"),
                port: 22,
                username: "deploy".to_string(),
                auth_method: SshAuthMethod::Agent { endpoint: None },
                credential_reference: None,
                prompt_username: None,
                prompt_password: None,
                keyboard_interactive: None,
                terminal_encoding: Default::default(),
                terminal_type: Default::default(),
                connect_timeout: None,
                keepalive_interval: None,
                keepalive_max: None,
                default_directory: None,
                init_script: None,
                disable_shell_integration: None,
                x11_forwarding: None,
                allow_legacy_algorithms: None,
                jump_server: None,
                proxy: None,
                os_id: None,
                icon: None,
                icon_file_path: None,
                account_expect: Default::default(),
                forward_agent: None,
                agent_forward_key: None,
                proxy_command: None,
            },
            None,
        )
    }

    fn workspace(name: &str) -> Workspace {
        Workspace::new(name.to_string())
    }

    #[test]
    fn workspace_list_uses_manual_sort_order() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut first = workspace("first");
        let mut second = workspace("second");
        let mut third = workspace("third");
        let first_id = repo.insert(&mut first).unwrap();
        let second_id = repo.insert(&mut second).unwrap();
        let third_id = repo.insert(&mut third).unwrap();

        repo.update_sort_orders(&[(third_id, 0), (first_id, 1), (second_id, 2)])
            .unwrap();

        let listed_ids = repo
            .list()
            .unwrap()
            .into_iter()
            .map(|workspace| workspace.id)
            .collect::<Vec<_>>();

        assert_eq!(
            vec![Some(third_id), Some(first_id), Some(second_id)],
            listed_ids
        );
    }

    #[test]
    fn workspace_repository_preserves_parent_hierarchy() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut parent = workspace("parent");
        let parent_id = repo.insert(&mut parent).unwrap();
        let mut child = workspace("child");
        child.parent_id = Some(parent_id);
        let child_id = repo.insert(&mut child).unwrap();

        assert_eq!(
            Some(parent_id),
            repo.get(child_id).unwrap().unwrap().parent_id
        );

        repo.delete(parent_id).unwrap();

        assert_eq!(None, repo.get(child_id).unwrap().unwrap().parent_id);
    }

    #[test]
    fn workspace_delete_promotes_children_and_connections_one_level() {
        let (conn, connections) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut root = workspace("root");
        let root_id = repo.insert(&mut root).unwrap();
        let mut middle = workspace("middle");
        middle.parent_id = Some(root_id);
        let middle_id = repo.insert(&mut middle).unwrap();
        let mut leaf = workspace("leaf");
        leaf.parent_id = Some(middle_id);
        let leaf_id = repo.insert(&mut leaf).unwrap();

        let mut direct = ssh_connection("direct");
        direct.workspace_id = Some(middle_id);
        let direct_id = connections.insert(&mut direct).unwrap();
        let mut nested = ssh_connection("nested");
        nested.workspace_id = Some(leaf_id);
        let nested_id = connections.insert(&mut nested).unwrap();

        repo.delete(middle_id).unwrap();

        assert!(repo.get(middle_id).unwrap().is_none());
        assert_eq!(Some(root_id), repo.get(leaf_id).unwrap().unwrap().parent_id);
        assert_eq!(
            Some(root_id),
            connections.get(direct_id).unwrap().unwrap().workspace_id
        );
        assert_eq!(
            Some(leaf_id),
            connections.get(nested_id).unwrap().unwrap().workspace_id
        );
    }

    #[test]
    fn workspace_delete_of_root_detaches_children_and_connections() {
        let (conn, connections) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut root = workspace("root");
        let root_id = repo.insert(&mut root).unwrap();
        let mut child = workspace("child");
        child.parent_id = Some(root_id);
        let child_id = repo.insert(&mut child).unwrap();

        let mut attached = ssh_connection("attached");
        attached.workspace_id = Some(root_id);
        let attached_id = connections.insert(&mut attached).unwrap();

        repo.delete(root_id).unwrap();

        assert_eq!(None, repo.get(child_id).unwrap().unwrap().parent_id);
        assert_eq!(
            None,
            connections.get(attached_id).unwrap().unwrap().workspace_id
        );
    }

    #[test]
    fn workspace_names_are_unique_within_each_parent() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut first_parent = workspace("first parent");
        let first_parent_id = repo.insert(&mut first_parent).unwrap();
        let mut second_parent = workspace("second parent");
        let second_parent_id = repo.insert(&mut second_parent).unwrap();

        let mut first_child = workspace("servers");
        first_child.parent_id = Some(first_parent_id);
        repo.insert(&mut first_child).unwrap();

        let mut second_child = workspace("servers");
        second_child.parent_id = Some(second_parent_id);
        repo.insert(&mut second_child).unwrap();

        let mut root = workspace("servers");
        repo.insert(&mut root).unwrap();

        let mut duplicate_sibling = workspace("servers");
        duplicate_sibling.parent_id = Some(first_parent_id);
        assert!(repo.insert(&mut duplicate_sibling).is_err());

        let mut duplicate_root = workspace("servers");
        assert!(repo.insert(&mut duplicate_root).is_err());

        second_child.parent_id = Some(first_parent_id);
        assert!(repo.update(&second_child).is_err());
        assert_eq!(
            Some(second_parent_id),
            repo.get(second_child.id.unwrap())
                .unwrap()
                .unwrap()
                .parent_id
        );

        repo.update(&first_child)
            .expect("updating a workspace without changing its scoped name");
    }

    #[test]
    fn workspace_cloud_update_does_not_flatten_local_hierarchy() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut parent = workspace("parent");
        let parent_id = repo.insert(&mut parent).unwrap();
        let mut child = workspace("child");
        child.parent_id = Some(parent_id);
        let child_id = repo.insert(&mut child).unwrap();

        let mut cloud_child = repo.get(child_id).unwrap().unwrap();
        cloud_child.parent_id = None;
        cloud_child.name = "cloud child".to_string();
        repo.update_from_cloud(&cloud_child).unwrap();

        let stored = repo.get(child_id).unwrap().unwrap();
        assert_eq!("cloud child", stored.name);
        assert_eq!(Some(parent_id), stored.parent_id);
    }

    #[test]
    fn workspace_update_persists_sort_order() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut first = workspace("first");
        first.sort_order = Some(0);
        let first_id = repo.insert(&mut first).unwrap();
        let mut second = workspace("second");
        second.sort_order = Some(1);
        let second_id = repo.insert(&mut second).unwrap();

        second.sort_order = Some(-1);
        repo.update(&second).unwrap();

        let listed_ids = repo
            .list()
            .unwrap()
            .into_iter()
            .map(|workspace| workspace.id)
            .collect::<Vec<_>>();

        assert_eq!(vec![Some(second_id), Some(first_id)], listed_ids);
    }

    #[test]
    fn workspace_repository_persists_sidebar_collapsed_without_touching_updated_at() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut item = workspace("collapsed");
        let id = repo.insert(&mut item).unwrap();
        let initial_updated_at = item.updated_at;

        repo.update_sidebar_collapsed(id, true).unwrap();

        let stored = repo.get(id).unwrap().unwrap();
        assert!(stored.sidebar_collapsed);
        assert_eq!(initial_updated_at, stored.updated_at);
    }

    #[test]
    fn workspace_cloud_update_preserves_local_sidebar_collapsed_state() {
        let (conn, _) = test_repository();
        let repo = WorkspaceRepository::new(conn);
        let mut item = workspace("local");
        let id = repo.insert(&mut item).unwrap();
        repo.update_sidebar_collapsed(id, true).unwrap();

        let mut cloud_item = repo.get(id).unwrap().unwrap();
        cloud_item.name = "cloud".to_string();
        cloud_item.sidebar_collapsed = false;
        repo.update_from_cloud(&cloud_item).unwrap();

        let stored = repo.get(id).unwrap().unwrap();
        assert_eq!("cloud", stored.name);
        assert!(stored.sidebar_collapsed);
    }

    #[test]
    fn workspace_sidebar_collapsed_is_excluded_from_serialized_sync_data() {
        let mut item = workspace("local");
        item.sidebar_collapsed = true;

        let serialized = serde_json::to_value(&item).unwrap();

        assert!(
            serialized
                .as_object()
                .is_some_and(|fields| !fields.contains_key("sidebar_collapsed"))
        );
    }

    #[test]
    fn list_orders_by_recent_use_without_touching_updated_at() {
        let (conn, repo) = test_repository();
        let mut old_connection = ssh_connection("old");
        let old_id = repo.insert(&mut old_connection).unwrap();
        let mut new_connection = ssh_connection("new");
        let new_id = repo.insert(&mut new_connection).unwrap();

        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET created_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![1000i64, old_id],
            )?;
            conn.execute(
                "UPDATE connections SET created_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![2000i64, new_id],
            )?;
            Ok(())
        })
        .unwrap();

        assert_eq!(
            Some(new_id),
            repo.list().unwrap().first().and_then(|c| c.id)
        );

        repo.touch_last_used(old_id).unwrap();
        let listed = repo.list().unwrap();

        assert_eq!(Some(old_id), listed.first().and_then(|c| c.id));
        let (updated_at, last_used_at): (i64, Option<i64>) = conn
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT updated_at, last_used_at FROM connections WHERE id = ?1",
                    params![old_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(1000, updated_at);
        assert!(last_used_at.is_some());
    }

    #[test]
    fn list_ignores_legacy_sort_order_for_recent_use() {
        let (conn, repo) = test_repository();
        let mut old_connection = ssh_connection("old");
        let old_id = repo.insert(&mut old_connection).unwrap();
        let mut new_connection = ssh_connection("new");
        let new_id = repo.insert(&mut new_connection).unwrap();

        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET created_at = ?1, updated_at = ?1, sort_order = ?2 WHERE id = ?3",
                params![1000i64, 0i32, old_id],
            )?;
            conn.execute(
                "UPDATE connections SET created_at = ?1, updated_at = ?1, sort_order = ?2 WHERE id = ?3",
                params![2000i64, 100i32, new_id],
            )?;
            Ok(())
        })
        .unwrap();

        assert_eq!(
            Some(new_id),
            repo.list().unwrap().first().and_then(|c| c.id)
        );
    }

    #[test]
    fn clear_last_used_removes_recent_use_timestamp_without_touching_updated_at() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("recent");
        let id = repo.insert(&mut connection).unwrap();

        repo.touch_last_used(id).unwrap();
        let (updated_at, last_used_at): (i64, Option<i64>) = conn
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT updated_at, last_used_at FROM connections WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap();
        // 触摸最近使用只更新 last_used_at，不改变内容更新时间。
        assert!(last_used_at.is_some());
        assert!(updated_at > 0);

        repo.clear_last_used(id).unwrap();
        let (_, last_used_at): (i64, Option<i64>) = conn
            .with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT updated_at, last_used_at FROM connections WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .unwrap();
        assert!(last_used_at.is_none());
    }

    #[test]
    fn connection_workspace_update_preserves_connection_params() {
        let (conn, repo) = test_repository();
        let workspace_repo = WorkspaceRepository::new(conn.clone());
        let mut workspace = workspace("production");
        let workspace_id = workspace_repo.insert(&mut workspace).expect("workspace");
        let mut connection = ssh_connection("primary");
        let connection_id = repo.insert(&mut connection).expect("connection");
        let params_before = raw_connection_params(&conn, connection_id);

        repo.update_workspace(connection_id, Some(workspace_id))
            .expect("assign workspace");

        let assigned = repo.get(connection_id).expect("read").expect("connection");
        assert_eq!(Some(workspace_id), assigned.workspace_id);
        assert_eq!(params_before, raw_connection_params(&conn, connection_id));

        repo.update_workspace(connection_id, None)
            .expect("clear workspace");
        let unassigned = repo.get(connection_id).expect("read").expect("connection");
        assert_eq!(None, unassigned.workspace_id);
    }

    #[test]
    fn connection_update_preserves_sync_metadata_from_stale_snapshots() {
        let (_, repo) = test_repository();
        let mut connection = ssh_connection("A (副本)");
        let connection_id = repo
            .insert(&mut connection)
            .expect("insert cloned connection");
        let mut stale_form_snapshot = repo
            .get(connection_id)
            .expect("read connection before opening form")
            .expect("cloned connection");
        assert_eq!(None, stale_form_snapshot.cloud_id);
        assert_eq!(None, stale_form_snapshot.last_synced_at);

        repo.update_sync_status(connection_id, Some("cloud-clone".to_string()), Some(100))
            .expect("finish the clone's first upload while the form is open");

        stale_form_snapshot.name = "B".to_string();
        repo.update(&stale_form_snapshot)
            .expect("rename from the stale form snapshot");

        let stored = repo
            .get(connection_id)
            .expect("read renamed connection")
            .expect("renamed connection");
        assert_eq!("B", stored.name);
        assert_eq!(Some("cloud-clone".to_string()), stored.cloud_id);
        assert_eq!(Some(100), stored.last_synced_at);
        assert_eq!(1, repo.count().expect("rename must not add a connection"));
    }

    #[test]
    fn connection_revision_advances_only_for_full_record_rewrites() {
        let (_, repo) = test_repository();
        let mut connection = ssh_connection("revisioned");
        assert_eq!(None, connection.credential_revision);

        let connection_id = repo.insert(&mut connection).expect("insert connection");
        assert_eq!(Some(1), connection.credential_revision);
        assert_eq!(
            Some(1),
            repo.get(connection_id)
                .expect("read inserted connection")
                .expect("inserted connection")
                .credential_revision
        );

        repo.update_workspace(connection_id, None)
            .expect("metadata-only workspace update");
        repo.touch_last_used(connection_id)
            .expect("metadata-only last-used update");
        repo.update_sync_status(
            connection_id,
            Some("cloud-revisioned".to_string()),
            Some(100),
        )
        .expect("metadata-only sync update");
        repo.update_sync_status_with_updated_at(
            connection_id,
            Some("cloud-revisioned".to_string()),
            Some(101),
            101,
        )
        .expect("metadata-only sync bookkeeping update");
        repo.update_sort_orders(&[(connection_id, 9)])
            .expect("metadata-only sort update");

        let mut first_rewrite = repo
            .get(connection_id)
            .expect("read before first rewrite")
            .expect("connection before first rewrite");
        assert_eq!(Some(1), first_rewrite.credential_revision);
        first_rewrite.name = "revisioned-v2".to_string();
        repo.update(&first_rewrite).expect("first full rewrite");
        assert_eq!(
            Some(2),
            repo.get(connection_id)
                .expect("read after first rewrite")
                .expect("connection after first rewrite")
                .credential_revision
        );

        let mut second_rewrite = repo
            .get(connection_id)
            .expect("read before second rewrite")
            .expect("connection before second rewrite");
        second_rewrite.name = "revisioned-v3".to_string();
        repo.update(&second_rewrite).expect("second full rewrite");
        let stored = repo
            .get(connection_id)
            .expect("read after second rewrite")
            .expect("connection after second rewrite");
        assert_eq!(Some(3), stored.credential_revision);
        assert_eq!("revisioned-v3", stored.name);
    }

    #[test]
    fn cloud_upsert_advances_connection_revision_on_existing_record() {
        let (_, repo) = test_repository();
        let mut initial = ssh_connection("cloud-initial");
        initial.cloud_id = Some("cloud-revision".to_string());
        repo.upsert_cloud_connection(&mut initial)
            .expect("insert cloud connection");
        let connection_id = initial.id.expect("inserted cloud connection ID");
        assert_eq!(Some(1), initial.credential_revision);

        let mut replacement = ssh_connection("cloud-replacement");
        replacement.cloud_id = Some("cloud-revision".to_string());
        replacement.last_synced_at = Some(200);
        repo.upsert_cloud_connection(&mut replacement)
            .expect("rewrite existing cloud connection");

        assert_eq!(Some(connection_id), replacement.id);
        assert_eq!(Some(2), replacement.credential_revision);
        let stored = repo
            .get(connection_id)
            .expect("read cloud replacement")
            .expect("cloud replacement");
        assert_eq!(Some(2), stored.credential_revision);
        assert_eq!("cloud-replacement", stored.name);
    }

    #[test]
    fn exhausted_connection_revision_fails_without_rewriting_record() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("revision-exhausted");
        let connection_id = repo.insert(&mut connection).expect("insert connection");
        let original_params = raw_connection_params(&conn, connection_id);

        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections
                 SET credential_revision = ?1, updated_at = ?2
                 WHERE id = ?3",
                params![i64::MAX, 4242i64, connection_id],
            )?;
            Ok(())
        })
        .expect("exhaust revision");

        let mut attempted_rewrite = repo
            .get(connection_id)
            .expect("read exhausted connection")
            .expect("exhausted connection");
        assert_eq!(Some(i64::MAX), attempted_rewrite.credential_revision);
        attempted_rewrite.name = "must-not-be-written".to_string();

        let error = repo
            .update(&attempted_rewrite)
            .expect_err("exhausted revision must fail closed")
            .to_string();
        assert!(error.contains("credential revision exhausted"));

        let stored = repo
            .get(connection_id)
            .expect("read after rejected rewrite")
            .expect("connection after rejected rewrite");
        assert_eq!("revision-exhausted", stored.name);
        assert_eq!(Some(i64::MAX), stored.credential_revision);
        assert_eq!(Some(4242), stored.updated_at);
        assert_eq!(original_params, raw_connection_params(&conn, connection_id));
    }

    #[test]
    fn sensitive_export_returns_plaintext_credentials_when_params_are_readable() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("sensitive-readable");
        let connection_id = repo.insert(&mut connection).expect("connection");
        let plaintext_params = serde_json::to_string(&SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            sftp_default_directory: None,
            disabled_jump_server: None,
            sftp_account: None,
            host: "sensitive-readable.example.com".to_string(),
            port: 22,
            username: "deploy".to_string(),
            auth_method: SshAuthMethod::Password {
                password: "plaintext-secret".to_string(),
            },
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            keyboard_interactive: None,
            terminal_encoding: Default::default(),
            terminal_type: Default::default(),
            connect_timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            default_directory: None,
            init_script: None,
            disable_shell_integration: None,
            x11_forwarding: None,
            allow_legacy_algorithms: None,
            jump_server: None,
            proxy: None,
            os_id: None,
            icon: None,
            icon_file_path: None,
            account_expect: Default::default(),
            forward_agent: None,
            agent_forward_key: None,
            proxy_command: None,
        })
        .expect("serialize SSH params");
        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET params = ?1 WHERE id = ?2",
                params![plaintext_params, connection_id],
            )?;
            Ok(())
        })
        .expect("store plaintext params");
        let raw_params_before = raw_connection_params(&conn, connection_id);

        let exported = repo
            .get_for_sensitive_export(connection_id, None, None)
            .expect("sensitive export read")
            .expect("connection");
        let params = exported.to_ssh_params().expect("SSH params");
        assert!(matches!(
            params.auth_method,
            SshAuthMethod::Password { ref password } if password == "plaintext-secret"
        ));
        assert_eq!(
            raw_params_before,
            raw_connection_params(&conn, connection_id)
        );
    }

    #[test]
    fn sensitive_export_fails_closed_when_an_encrypted_field_cannot_be_decrypted() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("sensitive-unreadable");
        let connection_id = repo.insert(&mut connection).expect("connection");
        let invalid_encrypted_value = "ENC:not-valid-sensitive-ciphertext";
        let unreadable_params = serde_json::json!({
            "host": "sensitive-unreadable.example.com",
            "port": 22,
            "username": "deploy",
            "auth_method": {
                "Password": {
                    "password": invalid_encrypted_value
                }
            }
        })
        .to_string();
        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET params = ?1 WHERE id = ?2",
                params![unreadable_params, connection_id],
            )?;
            Ok(())
        })
        .expect("store unreadable params");

        let error = repo
            .get_for_sensitive_export(connection_id, None, None)
            .expect_err("unreadable credentials must fail closed")
            .to_string();
        assert!(!error.contains(invalid_encrypted_value));
        assert!(!error.contains("sensitive-unreadable.example.com"));
        assert!(!error.contains("\"params\""));
    }

    #[test]
    fn sensitive_export_fails_closed_for_nested_unreadable_private_key_content() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("nested-sensitive-unreadable");
        let connection_id = repo.insert(&mut connection).expect("connection");
        let invalid_encrypted_value = "ENC:not-valid-private-key-ciphertext";
        let unreadable_params = serde_json::json!({
            "host": "nested-sensitive-unreadable.example.com",
            "tunnels": [{
                "ssh_private_key_content": invalid_encrypted_value
            }]
        })
        .to_string();
        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET params = ?1 WHERE id = ?2",
                params![unreadable_params, connection_id],
            )?;
            Ok(())
        })
        .expect("store unreadable params");

        let error = repo
            .get_for_sensitive_export(connection_id, None, None)
            .expect_err("nested unreadable credentials must fail closed")
            .to_string();
        assert!(!error.contains(invalid_encrypted_value));
        assert!(!error.contains("nested-sensitive-unreadable.example.com"));
        assert!(!error.contains("\"params\""));
    }

    #[test]
    fn sensitive_export_fails_closed_for_malformed_params_without_leaking_them() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("malformed-sensitive");
        let connection_id = repo.insert(&mut connection).expect("connection");
        let malformed_params = r#"{"host":"malformed-sensitive.example.com","password":"secret""#;
        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET params = ?1 WHERE id = ?2",
                params![malformed_params, connection_id],
            )?;
            Ok(())
        })
        .expect("store malformed params");

        let error = repo
            .get_for_sensitive_export(connection_id, None, None)
            .expect_err("malformed params must fail closed")
            .to_string();
        assert!(!error.contains(malformed_params));
        assert!(!error.contains("malformed-sensitive.example.com"));
        assert!(!error.contains("secret"));
        assert!(!error.contains("\"params\""));
    }

    #[test]
    fn sensitive_export_requires_the_authorized_record_identity() {
        let (conn, repo) = test_repository();
        let mut connection = ssh_connection("identity-bound");
        connection.team_id = Some("team-a".to_string());
        connection.owner_id = Some("owner-a".to_string());
        let connection_id = repo.insert(&mut connection).expect("connection");

        let exported = repo
            .get_for_sensitive_export(connection_id, Some("team-a"), Some("owner-a"))
            .expect("matching identity should be readable")
            .expect("connection");
        assert_eq!(Some("team-a"), exported.team_id.as_deref());
        assert_eq!(Some("owner-a"), exported.owner_id.as_deref());

        for (team_id, owner_id) in [
            (Some("team-b"), Some("owner-a")),
            (Some("team-a"), Some("owner-b")),
            (None, None),
        ] {
            assert!(
                repo.get_for_sensitive_export(connection_id, team_id, owner_id)
                    .expect("identity mismatch should fail closed")
                    .is_none()
            );
        }

        conn.with_connection(|conn| {
            conn.execute(
                "UPDATE connections SET team_id = ?1, owner_id = ?2 WHERE id = ?3",
                params!["team-b", "owner-b", connection_id],
            )?;
            Ok(())
        })
        .expect("move connection to another identity");

        assert!(
            repo.get_for_sensitive_export(connection_id, Some("team-a"), Some("owner-a"))
                .expect("stale identity should fail closed")
                .is_none()
        );
    }

    fn raw_connection_params(conn: &SqliteConnection, connection_id: i64) -> String {
        conn.with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT params FROM connections WHERE id = ?1",
                params![connection_id],
                |row| row.get(0),
            )?)
        })
        .expect("raw connection params")
    }

    #[test]
    fn cloud_download_upsert_serializes_duplicate_inserts() {
        let (_, repo) = test_repository();
        let barrier = Arc::new(Barrier::new(3));
        let handles = ["first", "second"].map(|name| {
            let repo = repo.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut connection = ssh_connection(name);
                connection.cloud_id = Some("shared-cloud-id".to_string());
                barrier.wait();
                repo.upsert_cloud_connection(&mut connection)
                    .expect("cloud download persists");
            })
        });

        barrier.wait();
        for handle in handles {
            handle.join().expect("download thread joins");
        }

        assert_eq!(1, repo.count().expect("connection count"));
        assert!(
            repo.get_by_cloud_id("shared-cloud-id")
                .expect("connection read")
                .is_some()
        );
    }
}

#[cfg(feature = "desktop")]
pub fn init(cx: &mut App) {
    let storage_state = cx.global::<GlobalStorageState>();
    let storage = storage_state.storage.clone();

    let conn = storage.connection();
    let conn_repo = ConnectionRepository::new(conn.clone());
    let credential_repo = CredentialRepository::new(conn.clone());
    let workspace_repo = WorkspaceRepository::new(conn.clone());
    let quick_cmd_repo = QuickCommandRepository::new(conn.clone());
    let sftp_favorite_path_repo = SftpFavoritePathRepository::new(conn.clone());
    let sql_execution_history_repo = SqlExecutionHistoryRepository::new(conn.clone());
    let terminal_command_history_repo = TerminalCommandHistoryRepository::new(conn.clone());
    let pending_deletion_repo = PendingCloudDeletionRepository::new(conn.clone());
    let team_key_cache_repo = TeamKeyCacheRepository::new(conn.clone());
    let team_membership_cache_repo = TeamMembershipCacheRepository::new(conn.clone());
    let personal_conflict_repo =
        crate::cloud_sync::personal::PersonalSyncConflictRepository::new(conn.clone());
    let personal_status_repo =
        crate::cloud_sync::personal::PersonalSyncStatusRepository::new(conn.clone());

    storage.register(workspace_repo);
    storage.register(conn_repo);
    storage.register(credential_repo);
    storage.register(quick_cmd_repo);
    storage.register(sftp_favorite_path_repo);
    storage.register(sql_execution_history_repo);
    storage.register(terminal_command_history_repo);
    storage.register(pending_deletion_repo);
    storage.register(team_key_cache_repo);
    storage.register(team_membership_cache_repo);
    storage.register(personal_conflict_repo);
    storage.register(personal_status_repo);
}
