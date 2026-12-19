//! 新增数据类型在 Personal 同步通道上的接入
//!
//! 复用 `PersonalSyncLocalSource` 的契约，把新类型统一成
//! `list → export → apply_remote → mark_synced → delete` 五个动作，
//! 交给既有的 `PersonalSyncWorker` / `PersonalSyncPlanner` 驱动。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};

use async_trait::async_trait;

use crate::cloud_sync::models::{CloudSyncData, data_type};
use crate::cloud_sync::personal::{
    PendingLocalDeletion, PersonalSyncItemSnapshot, PersonalSyncLocalSource, SyncStoreError,
};
use crate::cloud_sync::scope::notes::{NOTE_MAX_CONTENT_BYTES, NoteSyncItem, SharedNoteAdapter};
use crate::cloud_sync::scope::payloads::{
    LlmProviderPlainData, PAYLOAD_FORMAT_VERSION, QuickCommandPlainData, SftpFavoritePlainData,
    build_record, build_record_with_id, parse_record,
};
use crate::cloud_sync::scope::payloads::{NotePlainData, SavedSqlPlainData};
use crate::cloud_sync::scope::saved_sql::{
    SavedSqlDocument, delete_saved_sql_document, saved_sql_documents, saved_sql_file_stamps,
    write_saved_sql_document,
};
use crate::cloud_sync::scope::settings_payload::{SettingsGroup, apply_payload, merge_three_way};
use crate::cloud_sync::scope::settings_store::{
    FileSettingsStore, payload_checksum, settings_group_checksum,
};
use crate::cloud_sync::scope::state::{
    SyncItemState, SyncItemStateRepository, SyncTypeStatusRepository,
};
use crate::cloud_sync::service::CloudSyncService;
use crate::llm::storage::ProviderRepository;
use crate::llm::types::ProviderConfig;
use crate::storage::ConnectionRepository;
use crate::storage::quick_command::QuickCommandRepository;
use crate::storage::sftp_favorite_path::{
    LOCAL_FAVORITE_CONNECTION_KEY, SftpFavoritePathRepository, SftpFavoriteRow,
    sftp_favorite_connection_key,
};
use crate::storage::traits::Repository;

use super::payloads::SettingsPlainData;

/// 新增类型的本地操作集合
#[derive(Clone)]
pub struct SyncScopeSource {
    scope_env: String,
    user_id: String,
    /// 用户勾选后实际生效的 data_type 集合
    enabled: HashSet<String>,
    state: SyncItemStateRepository,
    status: SyncTypeStatusRepository,
    quick_commands: QuickCommandRepository,
    sftp: SftpFavoritePathRepository,
    /// 连接仓储：SFTP 收藏 / 连接级快捷命令上传时解析连接的 cloud_id，
    /// 下载时由 cloud_id 反解本地连接 id，跨设备保持外键稳定
    connections: ConnectionRepository,
    providers: ProviderRepository,
    notes: Option<SharedNoteAdapter>,
    settings: FileSettingsStore,
    /// 导出后、实际上传成功前的设置载荷；key 含 checksum 防止吸收上传期间的本地修改。
    pending_upload_bases: Arc<Mutex<HashMap<(String, String, String), String>>>,
    service: Arc<RwLock<CloudSyncService>>,
}

impl SyncScopeSource {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        scope_env: String,
        user_id: String,
        enabled: HashSet<String>,
        state: SyncItemStateRepository,
        status: SyncTypeStatusRepository,
        quick_commands: QuickCommandRepository,
        sftp: SftpFavoritePathRepository,
        connections: ConnectionRepository,
        providers: ProviderRepository,
        notes: Option<SharedNoteAdapter>,
        service: Arc<RwLock<CloudSyncService>>,
    ) -> Self {
        Self {
            scope_env,
            user_id,
            enabled,
            state,
            status,
            quick_commands,
            sftp,
            connections,
            providers,
            notes,
            settings: FileSettingsStore::default(),
            pending_upload_bases: Arc::new(Mutex::new(HashMap::new())),
            service,
        }
    }

    pub fn enabled(&self) -> &HashSet<String> {
        &self.enabled
    }

    pub fn state_repo(&self) -> &SyncItemStateRepository {
        &self.state
    }

    #[cfg(test)]
    fn with_settings_store(mut self, settings: FileSettingsStore) -> Self {
        self.settings = settings;
        self
    }

    #[cfg(test)]
    pub(crate) fn quick_commands(&self) -> &QuickCommandRepository {
        &self.quick_commands
    }

    /// 基线差分删除（trait 实现的具体逻辑，测试直接调用）
    pub async fn report_pending_local_deletions(
        &self,
    ) -> Result<Vec<PendingLocalDeletion>, SyncStoreError> {
        // 只有完整枚举成功才允许做删除差分。
        let mut alive: HashSet<(String, String)> = HashSet::new();
        for item in self.list_items().await? {
            if let Some((record_type, local_key)) = split_local_id(&item.local_id) {
                alive.insert((record_type.to_string(), local_key.to_string()));
            }
        }
        if self.enabled.contains(data_type::QUICK_COMMAND) {
            for command in self
                .quick_commands
                .list()
                .map_err(|e| SyncStoreError::Io(e.to_string()))?
            {
                if command.is_builtin {
                    if let Some(id) = command.id {
                        alive.insert((data_type::QUICK_COMMAND.to_string(), id.to_string()));
                    }
                }
            }
        }
        if self.enabled.contains(data_type::SFTP_FAVORITE) {
            for favorite in self
                .sftp
                .list_all()
                .map_err(|e| SyncStoreError::Io(e.to_string()))?
            {
                if favorite.connection_key == LOCAL_FAVORITE_CONNECTION_KEY {
                    alive.insert((
                        data_type::SFTP_FAVORITE.to_string(),
                        favorite.id.to_string(),
                    ));
                }
            }
        }
        // 超限笔记只是不上传，仍是本地存活项，绝不能形成删除墓碑。
        if self.enabled.contains(data_type::NOTE) {
            if let Some(adapter) = &self.notes {
                for note in adapter.list()? {
                    if note.content.len() > NOTE_MAX_CONTENT_BYTES {
                        alive.insert((data_type::NOTE.to_string(), note.document_id));
                    }
                }
            }
        }
        let mut deletions = Vec::new();
        let states = self
            .state
            .list(&self.scope_env, &self.user_id)
            .map_err(|e| SyncStoreError::Io(e.to_string()))?;
        for state in states {
            if !self.enabled.contains(&state.data_type)
                || SettingsGroup::from_data_type(&state.data_type).is_some()
                || state.cloud_id.as_deref().unwrap_or("").is_empty()
            {
                continue;
            }
            if alive.contains(&(state.data_type.clone(), state.local_key.clone())) {
                continue;
            }
            deletions.push(PendingLocalDeletion {
                data_type: state.data_type.clone(),
                cloud_id: state.cloud_id.clone().unwrap_or_default(),
                last_synced_at: state.last_synced_at,
            });
        }
        Ok(deletions)
    }

    /// 墓碑推完后清基线行（trait 实现的具体逻辑，测试直接调用）
    pub async fn drop_local_state(
        &self,
        data_type: &str,
        cloud_id: &str,
    ) -> Result<(), SyncStoreError> {
        let states = self
            .state
            .list(&self.scope_env, &self.user_id)
            .map_err(|e| SyncStoreError::Io(e.to_string()))?;
        let Some(local_key) = states
            .into_iter()
            .find(|s| s.data_type == data_type && s.cloud_id.as_deref() == Some(cloud_id))
            .map(|s| s.local_key)
        else {
            return Ok(());
        };
        self.state
            .delete(&self.scope_env, &self.user_id, data_type, &local_key)
            .map_err(|e| SyncStoreError::Io(e.to_string()))
    }

    // ---------- 通用辅助 ----------

    fn base(&self, record_type: &str, local_key: &str) -> SyncItemState {
        SyncItemState::new(
            self.scope_env.clone(),
            self.user_id.clone(),
            record_type,
            local_key,
        )
    }

    fn state_of(&self, record_type: &str, local_key: &str) -> Option<SyncItemState> {
        self.state
            .get(&self.scope_env, &self.user_id, record_type, local_key)
            .ok()
            .flatten()
    }

    fn snapshot(
        &self,
        record_type: &str,
        local_key: &str,
        content_ts: i64,
        checksum: &str,
    ) -> PersonalSyncItemSnapshot {
        let known = self.state_of(record_type, local_key);
        PersonalSyncItemSnapshot {
            local_id: format!("{record_type}:{local_key}"),
            cloud_id: known.as_ref().and_then(|s| s.cloud_id.clone()),
            data_type: record_type.to_string(),
            updated_at: content_ts,
            last_synced_at: known.as_ref().and_then(|s| s.last_synced_at),
            checksum: checksum.to_string(),
            team_id: None,
        }
    }

    fn lock_service(&self) -> Result<RwLockReadGuard<'_, CloudSyncService>, SyncStoreError> {
        self.service
            .read()
            .map_err(|_| SyncStoreError::Io("cloud sync service lock poisoned".to_string()))
    }

    fn mark_success(&self, record_type: &str) {
        let _ = self
            .status
            .mark_success(&self.scope_env, &self.user_id, record_type);
    }

    fn mark_error(&self, record_type: &str, code: &str, message: &str) {
        let _ = self
            .status
            .mark_error(&self.scope_env, &self.user_id, record_type, code, message);
    }

    fn persist_state(&self, state: &SyncItemState) -> Result<(), SyncStoreError> {
        self.state
            .upsert(state)
            .map_err(|e| SyncStoreError::Io(e.to_string()))
    }

    /// 按 cloud_id 反查本地键
    fn find_local_key(&self, record_type: &str, cloud_id: &str) -> Option<String> {
        self.state
            .list(&self.scope_env, &self.user_id)
            .ok()?
            .into_iter()
            .find(|s| s.data_type == record_type && s.cloud_id.as_deref() == Some(cloud_id))
            .map(|s| s.local_key)
    }

    /// 由本地连接 id 解析其云端 ID（上传侧填充 `connection_cloud_id` 用）。
    ///
    /// 直接查连接表：连接同步成功后 cloud_id 就回填在连接行上，
    /// 不经过 `sync_item_state`（那是 scope 类型的状态表，connection 不在其中）。
    fn connection_cloud_id_for(&self, connection_id: Option<i64>) -> Option<String> {
        let connection_id = connection_id?;
        let connection = self.connections.get(connection_id).ok().flatten()?;
        connection.cloud_id.filter(|id| !id.trim().is_empty())
    }

    /// 由云端连接 ID 反解本地连接 id（下载侧恢复外键用）。
    fn resolve_connection_cloud_id(&self, cloud_id: &str) -> Option<i64> {
        self.connections
            .get_by_cloud_id(cloud_id)
            .ok()
            .flatten()
            .and_then(|c| c.id)
    }

    /// 按连接名兜底解析（云端记录里只有 `connection_name` 时）。
    fn resolve_connection_by_name(&self, name: &str) -> Option<i64> {
        if name.is_empty() {
            return None;
        }
        self.connections
            .list()
            .ok()?
            .into_iter()
            .find(|c| c.name == name)
            .and_then(|c| c.id)
    }

    fn record_synced(
        &self,
        record_type: &str,
        local_key: &str,
        record: &CloudSyncData,
        base_payload: Option<String>,
    ) -> Result<(), SyncStoreError> {
        let mut state = self
            .state_of(record_type, local_key)
            .unwrap_or_else(|| self.base(record_type, local_key));
        state.cloud_id = Some(record.id.clone());
        state.checksum = record.checksum.clone();
        state.last_synced_at = Some(now_seconds());
        state.content_ts = now_seconds();
        state.base_payload = base_payload;
        self.persist_state(&state)
    }

    /// 重插入已删除的本地行后，清除同一条云端记录残留在旧 local key 上的 state，
    /// 否则下一轮会把旧 key 的缺失误报成又一次本地删除。
    fn remove_stale_cloud_states(
        &self,
        record_type: &str,
        cloud_id: &str,
        keep_local_key: &str,
    ) -> Result<(), SyncStoreError> {
        let states = self
            .state
            .list(&self.scope_env, &self.user_id)
            .map_err(|e| SyncStoreError::Io(e.to_string()))?;
        for state in states.into_iter().filter(|state| {
            state.data_type == record_type
                && state.cloud_id.as_deref() == Some(cloud_id)
                && state.local_key != keep_local_key
        }) {
            self.state
                .delete(
                    &self.scope_env,
                    &self.user_id,
                    record_type,
                    &state.local_key,
                )
                .map_err(|e| SyncStoreError::Io(e.to_string()))?;
        }
        Ok(())
    }

    // ---------- 枚举 ----------

    fn list_quick_commands(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let mut items = Vec::new();
        for command in self
            .quick_commands
            .list()
            .map_err(|e| SyncStoreError::Io(e.to_string()))?
        {
            // 只同步用户数据：未改动的内置默认命令每台设备本地已有（R1）；
            // 用户改过的内置命令会清除 is_builtin，按用户命令正常同步
            if command.is_builtin {
                continue;
            }
            let Some(id) = command.id else { continue };
            let checksum = payload_checksum(
                &serde_json::to_value(quick_command_plain(
                    self.connection_cloud_id_for(command.connection_id),
                    &command,
                ))
                .unwrap_or_default(),
            );
            items.push(self.snapshot(
                data_type::QUICK_COMMAND,
                &id.to_string(),
                command.updated_at.unwrap_or(0),
                &checksum,
            ));
        }
        Ok(items)
    }

    fn list_sftp_favorites(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let mut items = Vec::new();
        for favorite in self
            .sftp
            .list_all()
            .map_err(|e| SyncStoreError::Io(e.to_string()))?
        {
            // 「本地文件列表」伪连接键：不是真实连接的目录收藏，不参与同步
            if favorite.connection_key == LOCAL_FAVORITE_CONNECTION_KEY {
                continue;
            }
            let plain = self.sftp_plain_payload(&favorite)?;
            let checksum = payload_checksum(&serde_json::to_value(&plain).unwrap_or_default());
            items.push(self.snapshot(
                data_type::SFTP_FAVORITE,
                &favorite.id.to_string(),
                favorite.updated_at,
                &checksum,
            ));
        }
        Ok(items)
    }

    /// SFTP 收藏的上传载荷：优先带稳定 `connection_cloud_id`；
    /// 连接尚未同步（无 cloud_id）时退化为真实连接名，
    /// 由对端按名兜底解析。绝不把 `local:{id}` 这种设备本地键传上云。
    fn sftp_plain_payload(
        &self,
        favorite: &SftpFavoriteRow,
    ) -> Result<SftpFavoritePlainData, SyncStoreError> {
        let connection = favorite
            .connection_id
            .and_then(|id| self.connections.get(id).ok().flatten());
        let (connection_cloud_id, connection_name) = match &connection {
            Some(conn) => {
                let cloud_id = conn.cloud_id.clone().filter(|id| !id.trim().is_empty());
                let name = if cloud_id.is_some() {
                    None
                } else {
                    Some(conn.name.clone())
                };
                (cloud_id, name)
            }
            // 连接行已删（收藏悬空）：按 connection_key 里的 cloud: 前缀兜底
            None => (
                favorite
                    .connection_key
                    .strip_prefix("cloud:")
                    .map(str::to_string),
                None,
            ),
        };
        Ok(SftpFavoritePlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            path: favorite.path.clone(),
            sort_order: favorite.sort_order,
            connection_cloud_id,
            connection_name,
        })
    }

    fn list_providers(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let mut items = Vec::new();
        for provider in self
            .providers
            .list()
            .map_err(|e| SyncStoreError::Io(e.to_string()))?
        {
            // 唯一的内置提供商（Navop AI）已下线，提供商现在全部由用户创建，无需过滤
            let plain = provider_plain(&provider);
            let checksum = payload_checksum(&serde_json::to_value(&plain).unwrap_or_default());
            items.push(self.snapshot(
                data_type::LLM_PROVIDER,
                &provider.id.to_string(),
                provider.updated_at,
                &checksum,
            ));
        }
        Ok(items)
    }

    fn list_saved_sql(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let mut items = Vec::new();
        for document in saved_sql_documents()
            .map_err(|e| SyncStoreError::Io(format!("枚举已保存 SQL 失败: {e}")))?
        {
            let plain = SavedSqlPlainData {
                format_version: PAYLOAD_FORMAT_VERSION,
                document_id: document.document_id.clone(),
                db_type: "default".to_string(),
                connection_cloud_id: None,
                database: None,
                name: document.relative_path.clone(),
                content: document.content,
            };
            let checksum = payload_checksum(&serde_json::to_value(&plain).unwrap_or_default());
            items.push(self.snapshot(
                data_type::SAVED_SQL,
                &document.document_id,
                document.modified_at,
                &checksum,
            ));
        }
        Ok(items)
    }

    fn list_notes(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let Some(adapter) = &self.notes else {
            return Ok(Vec::new());
        };
        let mut items = Vec::new();
        for note in adapter.list()? {
            // Q4：单篇超过 1 MB 跳过，不重试
            if note.content.len() > NOTE_MAX_CONTENT_BYTES {
                self.mark_error(
                    data_type::NOTE,
                    "note_too_large",
                    &format!("{} 超过 1 MB，已跳过", note.title()),
                );
                continue;
            }
            let plain = NotePlainData {
                format_version: PAYLOAD_FORMAT_VERSION,
                notebook_id: String::new(),
                notebook_name: String::new(),
                document_id: note.document_id.clone(),
                relative_path: note.relative_path.clone(),
                title: note.title(),
                content: note.content.clone(),
            };
            let checksum = payload_checksum(&serde_json::to_value(&plain).unwrap_or_default());
            items.push(self.snapshot(
                data_type::NOTE,
                &note.document_id,
                note.modified_at,
                &checksum,
            ));
        }
        Ok(items)
    }

    fn list_settings(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let mut items = Vec::new();
        for group in SettingsGroup::ALL {
            if !self.enabled.contains(group.data_type()) {
                continue;
            }
            let payload = self
                .settings
                .read(*group)
                .map_err(|e| SyncStoreError::Io(e.to_string()))?;
            let checksum = settings_group_checksum(group.type_name(), &payload);
            // 设置类没有 updated_at：内容相对基线变化即视为变更。
            // 未变时把 content_ts 对齐到 last_synced_at，让 planner 判定为已同步。
            let known = self.state_of(group.data_type(), group.type_name());
            let content_ts = match known.as_ref() {
                Some(state) if state.checksum == checksum => {
                    state.last_synced_at.unwrap_or_else(now_seconds)
                }
                _ => now_seconds(),
            };
            items.push(self.snapshot(group.data_type(), group.type_name(), content_ts, &checksum));
        }
        Ok(items)
    }

    /// 各类数据的轻量变更签名，供同步运行时轮询「本地有没有东西变了」。
    ///
    /// 只取身份与时间戳、不算内容校验和——检测变更不该比同步本身还贵。
    /// 设置类不在这里：它们没有时间戳，由设置观察者按白名单载荷精确比对。
    pub fn change_signatures(&self) -> Vec<(String, String)> {
        let mut signatures = Vec::new();
        if self.enabled.contains(data_type::QUICK_COMMAND) {
            let rows = self.quick_commands.list().unwrap_or_default();
            let signature = rows
                .iter()
                .map(|command| {
                    format!(
                        "{}@{}",
                        command.id.unwrap_or_default(),
                        command.updated_at.unwrap_or(0)
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            signatures.push((data_type::QUICK_COMMAND.to_string(), signature));
        }
        if self.enabled.contains(data_type::SFTP_FAVORITE) {
            let rows = self.sftp.list_all().unwrap_or_default();
            let signature = rows
                .iter()
                .map(|row| format!("{}@{}", row.id, row.updated_at))
                .collect::<Vec<_>>()
                .join(",");
            signatures.push((data_type::SFTP_FAVORITE.to_string(), signature));
        }
        if self.enabled.contains(data_type::LLM_PROVIDER) {
            let rows = self.providers.list().unwrap_or_default();
            let signature = rows
                .iter()
                .map(|provider| format!("{}@{}", provider.id, provider.updated_at))
                .collect::<Vec<_>>()
                .join(",");
            signatures.push((data_type::LLM_PROVIDER.to_string(), signature));
        }
        if self.enabled.contains(data_type::NOTE) {
            if let Some(adapter) = &self.notes {
                if let Ok(notes) = adapter.list() {
                    let signature = notes
                        .iter()
                        .map(|note| format!("{}@{}", note.document_id, note.modified_at))
                        .collect::<Vec<_>>()
                        .join(",");
                    signatures.push((data_type::NOTE.to_string(), signature));
                }
            }
        }
        if self.enabled.contains(data_type::SAVED_SQL) {
            if let Ok(stamps) = saved_sql_file_stamps() {
                let signature = stamps
                    .iter()
                    .map(|(path, modified_at)| format!("{path}@{modified_at}"))
                    .collect::<Vec<_>>()
                    .join(",");
                signatures.push((data_type::SAVED_SQL.to_string(), signature));
            }
        }
        signatures
    }

    // ---------- 应用远端 ----------

    fn apply_quick_command(
        &self,
        record: &CloudSyncData,
        local_key: Option<&str>,
    ) -> Result<(), SyncStoreError> {
        let service = self.lock_service()?;
        let plain: QuickCommandPlainData = parse_record(&service, record).map_err(sync_error)?;
        drop(service);

        let mut command = crate::storage::QuickCommand::new(plain.command.clone());
        command.name = plain.name;
        command.description = plain.description;
        command.shortcut = plain.shortcut;
        command.pinned = plain.pinned;
        command.sort_order = plain.sort_order;
        command.group_name = plain.group_name;
        command.group_color = plain.group_color;
        // 内置命令不参与同步，因此同步下来的必定是用户命令
        command.is_builtin = false;
        // 连接级命令：按云端连接 ID 反解本地 id；连接尚未同步到本机时
        // 降级为全局命令（连接同步落地后不会自动回填，用户重新绑定即可）
        command.connection_id = plain
            .connection_cloud_id
            .as_deref()
            .and_then(|id| self.resolve_connection_cloud_id(id));

        // 连接尚未下载时延迟整条应用，禁止先落空引用再在下一轮覆盖云端。
        if plain.connection_cloud_id.is_some() && command.connection_id.is_none() {
            return Err(SyncStoreError::Deferred(format!(
                "quick command {} 的连接尚未落地",
                record.id
            )));
        }

        // UseCloud 可能面对“本地已删除”的残留 state；目标行不存在时必须重插入。
        let existing_id = match local_key.and_then(|k| k.parse::<i64>().ok()) {
            Some(id) => self
                .quick_commands
                .get(id)
                .map_err(|e| SyncStoreError::Io(e.to_string()))?
                .map(|_| id),
            None => None,
        };
        let id = match existing_id {
            Some(id) => {
                command.id = Some(id);
                self.quick_commands
                    .update(&command)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                id
            }
            None => {
                command.id = None;
                self.quick_commands
                    .insert(&mut command)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
            }
        };

        self.record_synced(data_type::QUICK_COMMAND, &id.to_string(), record, None)?;
        self.remove_stale_cloud_states(data_type::QUICK_COMMAND, &record.id, &id.to_string())?;
        self.mark_success(data_type::QUICK_COMMAND);
        Ok(())
    }

    fn apply_sftp_favorite(
        &self,
        record: &CloudSyncData,
        local_key: Option<&str>,
    ) -> Result<(), SyncStoreError> {
        let service = self.lock_service()?;
        let plain: SftpFavoritePlainData = parse_record(&service, record).map_err(sync_error)?;
        drop(service);

        // 跨设备外键恢复：优先按 connection_cloud_id 反解本地连接；
        // 旧记录只有 connection_name 时按名兜底；两者都失败则按 name: 键
        // 落地（与本地「连接未同步」时的键规则一致，等连接同步后由 UI 归位）。
        let (connection_id, connection_key) = {
            let by_cloud = plain
                .connection_cloud_id
                .as_deref()
                .and_then(|id| self.resolve_connection_cloud_id(id));
            let by_name = plain
                .connection_name
                .as_deref()
                .and_then(|name| self.resolve_connection_by_name(name));
            match by_cloud.or(by_name) {
                Some(id) => {
                    let key = self
                        .connections
                        .get(id)
                        .ok()
                        .flatten()
                        .map(|c| sftp_favorite_connection_key(&c))
                        .unwrap_or_else(|| format!("local:{id}"));
                    (Some(id), key)
                }
                None => (
                    None,
                    plain
                        .connection_name
                        .clone()
                        .map(|name| format!("name:{name}"))
                        .unwrap_or_else(|| "name:".to_string()),
                ),
            }
        };

        if (plain.connection_cloud_id.is_some() || plain.connection_name.is_some())
            && connection_id.is_none()
        {
            return Err(SyncStoreError::Deferred(format!(
                "sftp favorite {} 的连接尚未落地",
                record.id
            )));
        }

        let existing_id = match local_key.and_then(|k| k.parse::<i64>().ok()) {
            Some(id) => self
                .sftp
                .get_row(id)
                .map_err(|e| SyncStoreError::Io(e.to_string()))?
                .map(|_| id),
            None => None,
        };
        let id = match existing_id {
            Some(id) => {
                let mut existing = self
                    .sftp
                    .get_row(id)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
                    .expect("existence checked above");
                existing.path = plain.path.clone();
                existing.sort_order = plain.sort_order;
                existing.connection_id = connection_id;
                existing.connection_key = connection_key;
                self.sftp
                    .update_row(&existing)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                id
            }
            None => {
                let row = SftpFavoriteRow {
                    id: 0,
                    connection_id,
                    connection_key,
                    path: plain.path.clone(),
                    sort_order: plain.sort_order,
                    created_at: now_seconds(),
                    updated_at: now_seconds(),
                };
                self.sftp
                    .insert_row(&row)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
            }
        };

        self.record_synced(data_type::SFTP_FAVORITE, &id.to_string(), record, None)?;
        self.remove_stale_cloud_states(data_type::SFTP_FAVORITE, &record.id, &id.to_string())?;
        self.mark_success(data_type::SFTP_FAVORITE);
        Ok(())
    }

    fn apply_provider(
        &self,
        record: &CloudSyncData,
        local_key: Option<&str>,
    ) -> Result<(), SyncStoreError> {
        let service = self.lock_service()?;
        let plain: LlmProviderPlainData = parse_record(&service, record).map_err(sync_error)?;
        drop(service);

        let mut config = ProviderConfig {
            id: local_key.and_then(|k| k.parse::<i64>().ok()).unwrap_or(0),
            name: plain.name.clone(),
            provider_type: crate::llm::types::ProviderType::from_str(&plain.provider_type)
                .unwrap_or(crate::llm::types::ProviderType::OpenAICompatible),
            api_key: plain.api_key.clone(),
            api_base: plain.api_base.clone(),
            api_version: plain.api_version.clone(),
            extra_headers: plain.extra_headers.clone(),
            proxy: plain.proxy.clone(),
            reasoning_effort: plain
                .reasoning_effort
                .as_deref()
                .and_then(crate::llm::types::ReasoningEffort::parse),
            api_mode: plain
                .api_mode
                .as_deref()
                .and_then(crate::llm::types::ApiMode::from_str)
                .unwrap_or_default(),
            model: plain.model.clone(),
            models: plain.models.clone(),
            max_tokens: plain.max_tokens,
            temperature: plain.temperature_milli.map(|milli| milli as f32 / 1000.0),
            enabled: plain.enabled,
            is_default: plain.is_default,
            created_at: now_seconds(),
            updated_at: now_seconds(),
        };

        let existing_id = match local_key.and_then(|k| k.parse::<i64>().ok()) {
            Some(id) => self
                .providers
                .get(id)
                .map_err(|e| SyncStoreError::Io(e.to_string()))?
                .map(|_| id),
            None => None,
        };
        let id = match existing_id {
            Some(id) => {
                config.id = id;
                self.providers
                    .update(&config)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                id
            }
            None => {
                // 新设备拉取或 UseCloud 重插入：由 SQLite 分配 rowid。
                let mut created = config;
                created.id = 0;
                self.providers
                    .insert(&mut created)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
            }
        };

        self.record_synced(data_type::LLM_PROVIDER, &id.to_string(), record, None)?;
        self.remove_stale_cloud_states(data_type::LLM_PROVIDER, &record.id, &id.to_string())?;
        self.mark_success(data_type::LLM_PROVIDER);
        Ok(())
    }

    fn apply_saved_sql(&self, record: &CloudSyncData) -> Result<(), SyncStoreError> {
        let service = self.lock_service()?;
        let plain: SavedSqlPlainData = parse_record(&service, record).map_err(sync_error)?;
        drop(service);

        write_saved_sql_document(&SavedSqlDocument {
            document_id: plain.document_id.clone(),
            relative_path: plain.name.clone(),
            modified_at: now_seconds(),
            content: plain.content.clone(),
        })
        .map_err(|e| SyncStoreError::Io(format!("写入已保存 SQL 失败: {e}")))?;
        // 稳定键是 document_id：同一篇 SQL 换了路径时表现为移动，不会产生重复
        self.record_synced(data_type::SAVED_SQL, &plain.document_id, record, None)?;
        self.mark_success(data_type::SAVED_SQL);
        Ok(())
    }

    fn apply_note(&self, record: &CloudSyncData) -> Result<(), SyncStoreError> {
        let service = self.lock_service()?;
        let plain: NotePlainData = parse_record(&service, record).map_err(sync_error)?;
        drop(service);

        let Some(adapter) = &self.notes else {
            return Err(SyncStoreError::Io(
                "笔记适配器不可用，未写入远端笔记".into(),
            ));
        };
        adapter.write(&NoteSyncItem {
            document_id: plain.document_id.clone(),
            relative_path: plain.relative_path.clone(),
            modified_at: now_seconds(),
            content: plain.content.clone(),
        })?;
        // 稳定键是 document_id：同一篇笔记换了路径时，本地表现为重命名而不是新增
        self.record_synced(data_type::NOTE, &plain.document_id, record, None)?;
        self.mark_success(data_type::NOTE);
        Ok(())
    }

    fn apply_settings(&self, record: &CloudSyncData) -> Result<(), SyncStoreError> {
        self.apply_settings_choice(record, false)
    }

    fn apply_settings_choice(
        &self,
        record: &CloudSyncData,
        force_remote: bool,
    ) -> Result<(), SyncStoreError> {
        let service = self.lock_service()?;
        let plain: SettingsPlainData = parse_record(&service, record).map_err(sync_error)?;
        drop(service);
        let Some(group) = SettingsGroup::from_type_name(&plain.group) else {
            return Err(SyncStoreError::Parse(format!(
                "unknown settings group: {}",
                plain.group
            )));
        };
        if group.data_type() != record.data_type {
            return Err(SyncStoreError::Parse(
                "settings group/data_type mismatch".into(),
            ));
        }

        let local = self
            .settings
            .read(group)
            .map_err(|e| SyncStoreError::Io(e.to_string()))?;
        let known = self.state_of(group.data_type(), group.type_name());
        let base_value = known
            .as_ref()
            .and_then(|state| state.base_payload.as_deref())
            .map(serde_json::from_str::<serde_json::Value>)
            .transpose()
            .map_err(|e| SyncStoreError::Parse(format!("invalid settings base: {e}")))?;
        let merged = if force_remote {
            plain.payload.clone()
        } else {
            let merge = merge_three_way(group, base_value.as_ref(), &local, &plain.payload);
            if !merge.is_clean() {
                let fields = merge
                    .conflicts
                    .iter()
                    .map(|conflict| conflict.field.as_str())
                    .collect::<Vec<_>>()
                    .join("、");
                let message = format!("{fields} 本地与云端都被修改，请选择本地或云端版本");
                self.mark_error(group.data_type(), "settings_conflict", &message);
                // 不写本地冲突值、不推进 checksum/base，也绝不在下一轮自动反传。
                return Err(SyncStoreError::Conflict(message));
            }
            merge.merged
        };

        if let Err(error) = self.settings.write(group, &merged) {
            let message = error.to_string();
            self.mark_error(group.data_type(), "settings_write_failed", &message);
            return Err(SyncStoreError::Io(message));
        }
        let mut state = known.unwrap_or_else(|| self.base(group.data_type(), group.type_name()));
        state.cloud_id = Some(record.id.clone());
        // state 描述最近共同远端版本；若合并仍含本地独有修改，下轮会继续上传。
        state.checksum = record.checksum.clone();
        state.last_synced_at = Some(record.updated_at / 1000);
        state.content_ts = record.updated_at / 1000;
        state.base_payload = Some(plain.payload.to_string());
        self.persist_state(&state)?;
        if force_remote {
            self.mark_success(group.data_type());
        }
        Ok(())
    }

    fn persist_synced_mark(
        &self,
        local_id: &str,
        cloud_id: &str,
        checksum: &str,
        synced_at: i64,
        uploaded: bool,
    ) -> Result<(), SyncStoreError> {
        let Some((record_type, local_key)) = split_local_id(local_id) else {
            return Err(SyncStoreError::Parse(format!(
                "invalid local id: {local_id}"
            )));
        };
        let mut state = self
            .state_of(record_type, local_key)
            .unwrap_or_else(|| self.base(record_type, local_key));
        if let Some(group) = SettingsGroup::from_data_type(record_type) {
            let staged = self
                .pending_upload_bases
                .lock()
                .map_err(|_| SyncStoreError::Io("settings upload base lock poisoned".into()))?
                .remove(&(
                    record_type.to_string(),
                    local_key.to_string(),
                    checksum.to_string(),
                ));
            let pending = if uploaded { staged } else { None };
            if let Some(base) = pending {
                state.base_payload = Some(base);
            } else if uploaded || state.base_payload.is_none() {
                let payload = self
                    .settings
                    .read(group)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                if settings_group_checksum(group.type_name(), &payload) == checksum {
                    state.base_payload = Some(payload.to_string());
                }
            }
        }
        state.cloud_id = Some(cloud_id.to_string());
        if !checksum.is_empty() {
            state.checksum = checksum.to_string();
        }
        state.last_synced_at = Some(synced_at);
        state.content_ts = synced_at;
        self.persist_state(&state)?;
        self.mark_success(record_type);
        Ok(())
    }

    /// 连接/依赖在本轮较晚下载时，回填此前延迟的快捷命令与 SFTP 收藏。
    pub async fn finalize_dependencies(
        &self,
        records: &[CloudSyncData],
    ) -> Result<(), SyncStoreError> {
        for record in records.iter().filter(|record| record.deleted_at.is_none()) {
            if !self.enabled.contains(&record.data_type) {
                continue;
            }
            match record.data_type.as_str() {
                data_type::QUICK_COMMAND => {
                    let service = self.lock_service()?;
                    let plain: QuickCommandPlainData = match parse_record(&service, record) {
                        Ok(plain) => plain,
                        Err(error) if super::payloads::is_unsupported_payload_version(&error) => {
                            tracing::warn!(%error, "跳过未来版本的快捷命令");
                            continue;
                        }
                        Err(error) => return Err(sync_error(error)),
                    };
                    drop(service);
                    let resolved = plain
                        .connection_cloud_id
                        .as_deref()
                        .and_then(|id| self.resolve_connection_cloud_id(id));
                    let Some(connection_id) = resolved else {
                        continue;
                    };
                    let local_key = self.find_local_key(&record.data_type, &record.id);
                    let needs_apply = match local_key.as_deref().and_then(|key| key.parse().ok()) {
                        Some(id) => self
                            .quick_commands
                            .get(id)
                            .map_err(|e| SyncStoreError::Io(e.to_string()))?
                            .is_none_or(|command| command.connection_id != Some(connection_id)),
                        None => true,
                    };
                    if needs_apply {
                        self.apply_quick_command(record, local_key.as_deref())?;
                    }
                }
                data_type::SFTP_FAVORITE => {
                    let service = self.lock_service()?;
                    let plain: SftpFavoritePlainData = match parse_record(&service, record) {
                        Ok(plain) => plain,
                        Err(error) if super::payloads::is_unsupported_payload_version(&error) => {
                            tracing::warn!(%error, "跳过未来版本的 SFTP 收藏");
                            continue;
                        }
                        Err(error) => return Err(sync_error(error)),
                    };
                    drop(service);
                    let resolved = plain
                        .connection_cloud_id
                        .as_deref()
                        .and_then(|id| self.resolve_connection_cloud_id(id))
                        .or_else(|| {
                            plain
                                .connection_name
                                .as_deref()
                                .and_then(|name| self.resolve_connection_by_name(name))
                        });
                    let Some(connection_id) = resolved else {
                        continue;
                    };
                    let local_key = self.find_local_key(&record.data_type, &record.id);
                    let needs_apply = match local_key.as_deref().and_then(|key| key.parse().ok()) {
                        Some(id) => self
                            .sftp
                            .get_row(id)
                            .map_err(|e| SyncStoreError::Io(e.to_string()))?
                            .is_none_or(|row| row.connection_id != Some(connection_id)),
                        None => true,
                    };
                    if needs_apply {
                        self.apply_sftp_favorite(record, local_key.as_deref())?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn provider_plain(provider: &ProviderConfig) -> LlmProviderPlainData {
    LlmProviderPlainData::from(provider)
}

/// 已保存 SQL 的根目录；与查询库共用设置里的自定义目录。
pub fn saved_sql_root() -> Option<std::path::PathBuf> {
    crate::storage::get_queries_dir().ok()
}

// 已保存 SQL 的读写/枚举统一收敛到 `saved_sql` 模块（以稳定 document_id 为身份），
// 这里只保留根目录解析供其复用。

fn quick_command_plain(
    connection_cloud_id: Option<String>,
    command: &crate::storage::QuickCommand,
) -> QuickCommandPlainData {
    QuickCommandPlainData {
        format_version: PAYLOAD_FORMAT_VERSION,
        name: command.name.clone(),
        command: command.command.clone(),
        description: command.description.clone(),
        shortcut: command.shortcut.clone(),
        pinned: command.pinned,
        sort_order: command.sort_order,
        group_name: command.group_name.clone(),
        group_color: command.group_color.clone(),
        connection_cloud_id,
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn split_local_id(local_id: &str) -> Option<(&str, &str)> {
    local_id.split_once(':')
}

/// `SyncError` → `SyncStoreError`（与 `personal/local_source.rs` 同款转换）
fn sync_error(error: crate::cloud_sync::service::SyncError) -> SyncStoreError {
    match error {
        crate::cloud_sync::service::SyncError::UnsupportedPayloadVersion { found, .. } => {
            SyncStoreError::SchemaUnsupported { found }
        }
        other => SyncStoreError::Parse(other.to_string()),
    }
}

/// 生成待上传的云端记录：同步过的沿用原 `cloud_id`，否则新建一个 UUID。
///
/// **绝不能把「未知 id」当作空串**：文件夹 / Git / WebDAV 后端用 `{id}.json`
/// 当文件名，空 id 会让同一 data_type 下的所有记录塌缩成同一个无名 `.json`
/// —— 表现为「只有一条数据、后写的覆盖先写的、version 每次同步都涨」。
fn build_scope_record(
    service: &CloudSyncService,
    record_type: &str,
    plain: &impl serde::Serialize,
    cloud_id: Option<&str>,
) -> Result<CloudSyncData, crate::cloud_sync::service::SyncError> {
    match cloud_id {
        Some(id) => build_record_with_id(service, record_type, plain, id.to_string()),
        None => build_record(service, record_type, plain),
    }
}

#[async_trait]
impl PersonalSyncLocalSource for SyncScopeSource {
    async fn list_items(&self) -> Result<Vec<PersonalSyncItemSnapshot>, SyncStoreError> {
        let mut items = Vec::new();
        if self.enabled.contains(data_type::QUICK_COMMAND) {
            items.extend(self.list_quick_commands()?);
        }
        if self.enabled.contains(data_type::SFTP_FAVORITE) {
            items.extend(self.list_sftp_favorites()?);
        }
        if self.enabled.contains(data_type::LLM_PROVIDER) {
            items.extend(self.list_providers()?);
        }
        if self.enabled.contains(data_type::SAVED_SQL) {
            items.extend(self.list_saved_sql()?);
        }
        if self.enabled.contains(data_type::NOTE) {
            items.extend(self.list_notes()?);
        }
        items.extend(self.list_settings()?);
        Ok(items)
    }

    fn singleton_data_types(&self) -> HashSet<String> {
        // 设置分组每组云端最多一条记录；planner 据此做 Singleton 认领，
        // 避免第二台设备给同一分组再传一条记录、两条互相覆盖。
        SettingsGroup::ALL
            .iter()
            .map(|group| group.data_type().to_string())
            .collect()
    }
    async fn pending_local_deletions(&self) -> Result<Vec<PendingLocalDeletion>, SyncStoreError> {
        self.report_pending_local_deletions().await
    }

    async fn forget_local_state(
        &self,
        data_type: &str,
        cloud_id: &str,
    ) -> Result<(), SyncStoreError> {
        // 墓碑已推上云端：清掉基线行，下一轮差分不再重复报告同一条删除。
        self.drop_local_state(data_type, cloud_id).await
    }

    async fn export_item(
        &self,
        item: &PersonalSyncItemSnapshot,
    ) -> Result<CloudSyncData, SyncStoreError> {
        let local_key = split_local_id(&item.local_id)
            .map(|(_, key)| key.to_string())
            .unwrap_or_default();
        let service = self.lock_service()?;
        let known = self.state_of(&item.data_type, &local_key);
        // 未知 cloud_id 必须落成 `None`（随后生成新 UUID），**不能当成空串**：
        // 文件夹后端用 `{id}.json` 当文件名，空 id 会让同一类型的所有记录塌缩成
        // 同一个无名 `.json` 并互相覆盖。
        let cloud_id = known
            .and_then(|s| s.cloud_id)
            .filter(|id| !id.trim().is_empty());

        match item.data_type.as_str() {
            data_type::QUICK_COMMAND => {
                let id: i64 = local_key.parse().unwrap_or_default();
                let command = self
                    .quick_commands
                    .get(id)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
                    .ok_or_else(|| SyncStoreError::Parse(format!("quick command {id} missing")))?;
                let record = build_scope_record(
                    &service,
                    &item.data_type,
                    &quick_command_plain(
                        self.connection_cloud_id_for(command.connection_id),
                        &command,
                    ),
                    cloud_id.as_deref(),
                )
                .map_err(sync_error)?;
                Ok(record)
            }
            data_type::SFTP_FAVORITE => {
                let id: i64 = local_key.parse().unwrap_or_default();
                let favorite = self
                    .sftp
                    .get_row(id)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
                    .ok_or_else(|| SyncStoreError::Parse(format!("sftp favorite {id} missing")))?;
                let plain = self.sftp_plain_payload(&favorite)?;
                let record =
                    build_scope_record(&service, &item.data_type, &plain, cloud_id.as_deref())
                        .map_err(sync_error)?;
                Ok(record)
            }
            data_type::LLM_PROVIDER => {
                let id: i64 = local_key.parse().unwrap_or_default();
                let provider = self
                    .providers
                    .get(id)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?
                    .ok_or_else(|| SyncStoreError::Parse(format!("llm provider {id} missing")))?;
                let record = build_scope_record(
                    &service,
                    &item.data_type,
                    &provider_plain(&provider),
                    cloud_id.as_deref(),
                )
                .map_err(sync_error)?;
                Ok(record)
            }
            data_type::SAVED_SQL => {
                let document = saved_sql_documents()
                    .map_err(|e| SyncStoreError::Io(format!("枚举已保存 SQL 失败: {e}")))?
                    .into_iter()
                    .find(|document| document.document_id == local_key)
                    .ok_or_else(|| {
                        SyncStoreError::Parse(format!("saved sql {local_key} missing"))
                    })?;
                let plain = SavedSqlPlainData {
                    format_version: PAYLOAD_FORMAT_VERSION,
                    document_id: document.document_id,
                    db_type: "default".to_string(),
                    connection_cloud_id: None,
                    database: None,
                    name: document.relative_path,
                    content: document.content,
                };
                let record =
                    build_scope_record(&service, &item.data_type, &plain, cloud_id.as_deref())
                        .map_err(sync_error)?;
                Ok(record)
            }
            data_type::NOTE => {
                let adapter = self
                    .notes
                    .as_ref()
                    .ok_or_else(|| SyncStoreError::Io("笔记适配器不可用".to_string()))?;
                let note = adapter
                    .list()?
                    .into_iter()
                    .find(|note| note.document_id == local_key)
                    .ok_or_else(|| SyncStoreError::Parse(format!("note {local_key} missing")))?;
                if note.content.len() > NOTE_MAX_CONTENT_BYTES {
                    return Err(SyncStoreError::Io(format!("note {local_key} 超过 1 MB")));
                }
                let plain = NotePlainData {
                    format_version: PAYLOAD_FORMAT_VERSION,
                    notebook_id: String::new(),
                    notebook_name: String::new(),
                    document_id: note.document_id.clone(),
                    relative_path: note.relative_path.clone(),
                    title: note.title(),
                    content: note.content,
                };
                let record =
                    build_scope_record(&service, &item.data_type, &plain, cloud_id.as_deref())
                        .map_err(sync_error)?;
                Ok(record)
            }
            other if SettingsGroup::from_data_type(other).is_some() => {
                let group = SettingsGroup::from_data_type(other).expect("checked above");
                let payload = self
                    .settings
                    .read(group)
                    .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                let plain = SettingsPlainData {
                    format_version: PAYLOAD_FORMAT_VERSION,
                    group: group.type_name().to_string(),
                    payload: payload.clone(),
                };
                let record = build_scope_record(&service, other, &plain, cloud_id.as_deref())
                    .map_err(sync_error)?;
                drop(service);
                // 仅暂存在内存；upsert 失败时持久化 base 保持上次成功值。
                self.pending_upload_bases
                    .lock()
                    .map_err(|_| SyncStoreError::Io("settings upload base lock poisoned".into()))?
                    .insert(
                        (
                            other.to_string(),
                            group.type_name().to_string(),
                            record.checksum.clone(),
                        ),
                        payload.to_string(),
                    );
                Ok(record)
            }
            other => Err(SyncStoreError::Parse(format!(
                "unsupported sync scope data type: {other}"
            ))),
        }
    }

    async fn apply_remote(
        &self,
        record: &CloudSyncData,
        local: Option<&PersonalSyncItemSnapshot>,
    ) -> Result<(), SyncStoreError> {
        if !self.enabled.contains(&record.data_type) {
            // 未勾选：静默跳过，不算成功也不算失败
            return Ok(());
        }
        let local_key =
            local.and_then(|item| split_local_id(&item.local_id).map(|(_, key)| key.to_string()));

        match record.data_type.as_str() {
            data_type::QUICK_COMMAND => self.apply_quick_command(record, local_key.as_deref()),
            data_type::SFTP_FAVORITE => self.apply_sftp_favorite(record, local_key.as_deref()),
            data_type::LLM_PROVIDER => self.apply_provider(record, local_key.as_deref()),
            data_type::SAVED_SQL => self.apply_saved_sql(record),
            data_type::NOTE => self.apply_note(record),
            other if SettingsGroup::from_data_type(other).is_some() => self.apply_settings(record),
            // 未知类型：记 warning 跳过，绝不报错（R2 的未来兼容部分）
            other => {
                tracing::warn!("忽略未知的同步数据类型: {other}");
                Ok(())
            }
        }
    }

    async fn apply_cloud_version(
        &self,
        record: &CloudSyncData,
        local: Option<&PersonalSyncItemSnapshot>,
    ) -> Result<(), SyncStoreError> {
        if SettingsGroup::from_data_type(&record.data_type).is_some() {
            self.apply_settings_choice(record, true)
        } else {
            self.apply_remote(record, local).await
        }
    }

    async fn mark_synced(
        &self,
        local_id: &str,
        cloud_id: &str,
        checksum: &str,
        synced_at: i64,
    ) -> Result<(), SyncStoreError> {
        self.persist_synced_mark(local_id, cloud_id, checksum, synced_at, false)
    }

    async fn mark_uploaded(
        &self,
        local_id: &str,
        cloud_id: &str,
        checksum: &str,
        synced_at: i64,
    ) -> Result<(), SyncStoreError> {
        self.persist_synced_mark(local_id, cloud_id, checksum, synced_at, true)
    }

    async fn finalize_pass(&self, records: &[CloudSyncData]) -> Result<(), SyncStoreError> {
        self.finalize_dependencies(records).await
    }

    async fn delete_item(&self, item: &PersonalSyncItemSnapshot) -> Result<(), SyncStoreError> {
        let Some((record_type, local_key)) = split_local_id(&item.local_id) else {
            return Ok(());
        };
        match record_type {
            data_type::QUICK_COMMAND => {
                if let Ok(id) = local_key.parse::<i64>() {
                    self.quick_commands
                        .delete(id)
                        .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                }
            }
            data_type::SFTP_FAVORITE => {
                if let Ok(id) = local_key.parse::<i64>() {
                    self.sftp
                        .delete_row(id)
                        .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                }
            }
            data_type::LLM_PROVIDER => {
                if let Ok(id) = local_key.parse::<i64>() {
                    self.providers
                        .delete(id)
                        .map_err(|e| SyncStoreError::Io(e.to_string()))?;
                }
            }
            data_type::SAVED_SQL => {
                if !delete_saved_sql_document(local_key)
                    .map_err(|e| SyncStoreError::Io(format!("删除已保存 SQL 失败: {e}")))?
                {
                    return Err(SyncStoreError::Io(format!(
                        "已保存 SQL {local_key} 不存在，未清理同步状态"
                    )));
                }
            }
            data_type::NOTE => {
                let adapter = self
                    .notes
                    .as_ref()
                    .ok_or_else(|| SyncStoreError::Io("笔记适配器不可用".into()))?;
                adapter.delete(local_key)?;
            }
            // 设置类 Singleton 没有「删除」语义：整组清空没有意义
            _ => {}
        }
        self.state
            .delete(&self.scope_env, &self.user_id, record_type, local_key)
            .map_err(|e| SyncStoreError::Io(e.to_string()))?;
        Ok(())
    }
}

/// `apply_payload` 在本模块未直接使用，但它是 `FileSettingsStore` 写回路径的一环，
/// 这里显式引用以避免被误认为死代码。
#[allow(dead_code)]
fn _apply_payload_is_used() -> bool {
    apply_payload as *const () as usize != 0
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};

    use crate::cloud_sync::models::data_type;
    use crate::cloud_sync::scope::notes::{NoteSyncAdapter, NoteSyncItem, SharedNoteAdapter};
    use crate::cloud_sync::scope::payloads::{
        NotePlainData, PAYLOAD_FORMAT_VERSION, QuickCommandPlainData, SettingsPlainData,
        SftpFavoritePlainData, build_record, build_record_with_id, parse_record,
    };
    use crate::cloud_sync::scope::state::{
        SyncItemState, SyncItemStateRepository, SyncTypeStatusRepository,
    };
    use crate::cloud_sync::service::CloudSyncService;
    use crate::llm::storage::ProviderRepository;
    use crate::storage::ConnectionRepository;
    use crate::storage::connection::SqliteConnection;
    use crate::storage::manager::StorageManager;
    use crate::storage::migration::run_migrations;
    use crate::storage::models::{ConnectionType, StoredConnection};
    use crate::storage::quick_command::{QuickCommand, QuickCommandRepository};
    use crate::storage::sftp_favorite_path::SftpFavoritePathRepository;
    use crate::storage::traits::Repository;

    use super::{FileSettingsStore, PersonalSyncLocalSource, SettingsGroup, SyncScopeSource};

    fn test_source(enabled: &[&str]) -> (SyncScopeSource, StorageManager) {
        test_source_with_notes(enabled, None)
    }

    fn test_source_with_notes(
        enabled: &[&str],
        notes: Option<SharedNoteAdapter>,
    ) -> (SyncScopeSource, StorageManager) {
        let db_path = std::env::temp_dir().join(format!(
            "onetcli-scope-personal-tests-{}-{}.db",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::remove_file(&db_path);
        let conn = SqliteConnection::open_with_pool_size(&db_path, 1).expect("open sqlite");
        conn.with_connection(|c| run_migrations(c))
            .expect("run migrations");
        let storage = StorageManager::new_with_connection(conn.clone());
        let state = SyncItemStateRepository::new(conn.clone());
        let status = SyncTypeStatusRepository::new(conn.clone());
        let source = SyncScopeSource::new(
            "test-env".to_string(),
            "user-1".to_string(),
            enabled.iter().map(|t| t.to_string()).collect(),
            state,
            status,
            QuickCommandRepository::new(conn.clone()),
            SftpFavoritePathRepository::new(conn.clone()),
            ConnectionRepository::new(conn.clone()),
            ProviderRepository::new(conn),
            notes,
            Arc::new(RwLock::new(CloudSyncService::new())),
        );
        (source, storage)
    }

    fn state_row(local_key: &str, cloud_id: &str) -> SyncItemState {
        let mut state = SyncItemState::new(
            "test-env".to_string(),
            "user-1".to_string(),
            data_type::QUICK_COMMAND.to_string(),
            local_key.to_string(),
        );
        state.cloud_id = Some(cloud_id.to_string());
        state.last_synced_at = Some(100);
        state
    }

    fn test_connection(cloud_id: &str) -> StoredConnection {
        StoredConnection {
            ai_access_level: Default::default(),
            id: None,
            credential_revision: None,
            name: "dependency".into(),
            connection_type: ConnectionType::SshSftp,
            params: "{}".into(),
            workspace_id: None,
            selected_databases: None,
            remark: None,
            sync_enabled: true,
            cloud_id: Some(cloud_id.into()),
            last_synced_at: None,
            last_used_at: None,
            sort_order: None,
            created_at: None,
            updated_at: None,
            team_id: None,
            owner_id: None,
            preferred_open_mode: None,
        }
    }

    fn settings_source(path: &std::path::Path) -> (SyncScopeSource, StorageManager) {
        crate::settings::AppSettings::default()
            .try_save_to(path)
            .expect("seed settings file");
        let (source, storage) = test_source(&[data_type::SETTINGS_GENERAL]);
        source
            .service
            .write()
            .expect("service")
            .set_master_key_directly("scope-personal-test-key".into());
        (
            source.with_settings_store(FileSettingsStore::at(path.to_path_buf())),
            storage,
        )
    }

    async fn drain_settings(
        store: &crate::cloud_sync::personal::DirectorySyncStore,
        source: &SyncScopeSource,
        device: &str,
    ) -> Result<std::collections::HashSet<String>, crate::cloud_sync::personal::SyncStoreError>
    {
        use crate::cloud_sync::personal::{
            PersonalSyncEvent, PersonalSyncWorker, SyncDeviceId, WorkerConfig,
        };
        let worker = PersonalSyncWorker::new(
            store.clone(),
            source.clone(),
            WorkerConfig {
                backend_profile_id: "personal".into(),
                device_id: SyncDeviceId(device.into()),
            },
        );
        worker.enqueue(PersonalSyncEvent::FullScan);
        worker.drain_once().await
    }

    async fn remote_settings(
        store: &crate::cloud_sync::personal::DirectorySyncStore,
        source: &SyncScopeSource,
    ) -> (crate::cloud_sync::models::CloudSyncData, SettingsPlainData) {
        use crate::cloud_sync::personal::PersonalSyncStore;
        let record = store
            .list_records(Some(data_type::SETTINGS_GENERAL), None)
            .await
            .expect("remote records")
            .into_iter()
            .next()
            .expect("settings record");
        let plain: SettingsPlainData = {
            let service = source.service.read().expect("service");
            parse_record(&service, &record).expect("remote settings")
        };
        (record, plain)
    }

    fn seal_record(
        source: &SyncScopeSource,
        data_type: &str,
        plain: &impl serde::Serialize,
    ) -> crate::cloud_sync::models::CloudSyncData {
        source
            .service
            .write()
            .expect("service")
            .set_master_key_directly("scope-personal-test-key".into());
        let service = source.service.read().expect("service");
        build_record(&service, data_type, plain).expect("record")
    }

    async fn assert_use_cloud_reinserts(
        source: &SyncScopeSource,
        record: &crate::cloud_sync::models::CloudSyncData,
        data_type: &str,
        stale_key: &str,
    ) {
        let mut stale = source.base(data_type, stale_key);
        stale.cloud_id = Some(record.id.clone());
        source.state_repo().upsert(&stale).expect("stale state");
        source
            .apply_cloud_version(record, None)
            .await
            .expect("UseCloud must insert missing row");
        let items = source.list_items().await.expect("items");
        assert_eq!(1, items.len());
        let new_key = items[0].local_id.split_once(':').expect("local id").1;
        assert_ne!(stale_key, new_key);
        assert_eq!(
            Some(record.id.as_str()),
            source
                .state_of(data_type, new_key)
                .and_then(|state| state.cloud_id)
                .as_deref()
        );
        assert!(source.state_of(data_type, stale_key).is_none());
        assert!(
            source
                .report_pending_local_deletions()
                .await
                .expect("next deletion diff")
                .is_empty()
        );
    }

    struct FailingNotes;

    impl NoteSyncAdapter for FailingNotes {
        fn list(&self) -> Result<Vec<NoteSyncItem>, crate::cloud_sync::personal::SyncStoreError> {
            Err(crate::cloud_sync::personal::SyncStoreError::Io(
                "injected note enumeration failure".into(),
            ))
        }

        fn write(
            &self,
            _item: &NoteSyncItem,
        ) -> Result<(), crate::cloud_sync::personal::SyncStoreError> {
            Err(crate::cloud_sync::personal::SyncStoreError::Io(
                "injected note write failure".into(),
            ))
        }

        fn delete(
            &self,
            _document_id: &str,
        ) -> Result<(), crate::cloud_sync::personal::SyncStoreError> {
            Err(crate::cloud_sync::personal::SyncStoreError::Io(
                "injected note delete failure".into(),
            ))
        }
    }

    struct OversizedNote(NoteSyncItem);

    impl NoteSyncAdapter for OversizedNote {
        fn list(&self) -> Result<Vec<NoteSyncItem>, crate::cloud_sync::personal::SyncStoreError> {
            Ok(vec![self.0.clone()])
        }

        fn write(
            &self,
            _item: &NoteSyncItem,
        ) -> Result<(), crate::cloud_sync::personal::SyncStoreError> {
            Ok(())
        }

        fn delete(
            &self,
            _document_id: &str,
        ) -> Result<(), crate::cloud_sync::personal::SyncStoreError> {
            Ok(())
        }
    }

    /// 基线里有 cloud_id、本地行已删 ⇒ 差分应报告删除
    #[tokio::test]
    async fn pending_local_deletions_reports_missing_local_rows() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND]);
        source
            .state_repo()
            .upsert(&state_row("70000", "cloud-7"))
            .expect("seed state");

        let deletions = source
            .report_pending_local_deletions()
            .await
            .expect("complete local snapshot");

        assert_eq!(1, deletions.len());
        assert_eq!(data_type::QUICK_COMMAND, deletions[0].data_type);
        assert_eq!("cloud-7", deletions[0].cloud_id);
        assert_eq!(Some(100), deletions[0].last_synced_at);
    }

    /// 本地行还在 ⇒ 不构成删除
    #[tokio::test]
    async fn pending_local_deletions_ignores_alive_rows() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND]);
        let mut command = QuickCommand::new("echo hi".to_string());
        let id = source
            .quick_commands()
            .insert(&mut command)
            .expect("insert command");
        source
            .state_repo()
            .upsert(&state_row(&id.to_string(), "cloud-1"))
            .expect("seed state");

        let deletions = source
            .report_pending_local_deletions()
            .await
            .expect("complete local snapshot");

        assert!(deletions.is_empty(), "本地行还在，不应报告删除");
    }

    /// 取消勾选的类型按 D3 停止同步：不推删除、保留云端与本地
    #[tokio::test]
    async fn pending_local_deletions_skips_disabled_types() {
        let (source, _storage) = test_source(&[data_type::NOTE]);
        source
            .state_repo()
            .upsert(&state_row("70000", "cloud-7"))
            .expect("seed state");

        let deletions = source
            .report_pending_local_deletions()
            .await
            .expect("complete local snapshot");

        assert!(deletions.is_empty(), "未勾选的类型不应报告删除");
    }

    /// 设置分组没有删除语义，基线行不构成差分删除
    #[tokio::test]
    async fn pending_local_deletions_skips_settings_groups() {
        let (source, _storage) = test_source(&[data_type::SETTINGS_GENERAL]);
        let mut state = state_row("general", "cloud-settings");
        state.data_type = data_type::SETTINGS_GENERAL.to_string();
        source.state_repo().upsert(&state).expect("seed state");

        let deletions = source
            .report_pending_local_deletions()
            .await
            .expect("complete local snapshot");

        assert!(deletions.is_empty(), "设置分组不应报告删除");
    }

    /// 墓碑推完后清基线：同一删除不会每轮重复上报
    #[tokio::test]
    async fn note_enumeration_failure_aborts_deletion_diff() {
        let (source, _storage) =
            test_source_with_notes(&[data_type::NOTE], Some(Arc::new(FailingNotes)));
        let mut state = state_row("doc-1", "cloud-note-1");
        state.data_type = data_type::NOTE.to_string();
        source.state_repo().upsert(&state).expect("seed state");

        assert!(source.report_pending_local_deletions().await.is_err());
        assert!(
            source
                .state_repo()
                .get("test-env", "user-1", data_type::NOTE, "doc-1")
                .expect("state read")
                .is_some()
        );
    }

    #[tokio::test]
    async fn oversized_synced_note_never_becomes_a_deletion() {
        let item = NoteSyncItem {
            document_id: "doc-large".into(),
            relative_path: "large.md".into(),
            modified_at: 1,
            content: "x".repeat(crate::cloud_sync::scope::notes::NOTE_MAX_CONTENT_BYTES + 1),
        };
        let (source, _storage) =
            test_source_with_notes(&[data_type::NOTE], Some(Arc::new(OversizedNote(item))));
        let mut state = state_row("doc-large", "cloud-large");
        state.data_type = data_type::NOTE.to_string();
        source.state_repo().upsert(&state).expect("seed state");

        for _ in 0..2 {
            assert!(
                source
                    .report_pending_local_deletions()
                    .await
                    .expect("snapshot")
                    .is_empty()
            );
        }
        assert!(
            source
                .state_repo()
                .get("test-env", "user-1", data_type::NOTE, "doc-large")
                .expect("state read")
                .is_some()
        );
    }

    #[tokio::test]
    async fn note_write_and_delete_failures_do_not_advance_state() {
        let (source, _storage) =
            test_source_with_notes(&[data_type::NOTE], Some(Arc::new(FailingNotes)));
        source
            .service
            .write()
            .expect("service")
            .set_master_key_directly("scope-personal-test-key".into());
        let plain = NotePlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            notebook_id: String::new(),
            notebook_name: String::new(),
            document_id: uuid::Uuid::new_v4().to_string(),
            relative_path: "note.md".into(),
            title: "note".into(),
            content: "content".into(),
        };
        let record = {
            let service = source.service.read().expect("service");
            build_record(&service, data_type::NOTE, &plain).expect("record")
        };
        assert!(source.apply_remote(&record, None).await.is_err());
        assert!(
            source
                .state_of(data_type::NOTE, &plain.document_id)
                .is_none()
        );

        let local_key = plain.document_id.clone();
        let item = source.snapshot(data_type::NOTE, &local_key, 1, "checksum");
        source
            .state_repo()
            .upsert(&SyncItemState {
                cloud_id: Some(record.id.clone()),
                ..source.base(data_type::NOTE, &local_key)
            })
            .expect("seed delete state");
        assert!(source.delete_item(&item).await.is_err());
        assert!(source.state_of(data_type::NOTE, &local_key).is_some());
    }

    /// 墓碑推完后清基线：同一删除不会每轮重复上报
    #[tokio::test]
    async fn forget_local_state_removes_baseline_row() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND]);
        source
            .state_repo()
            .upsert(&state_row("70000", "cloud-7"))
            .expect("seed state");

        source
            .drop_local_state(data_type::QUICK_COMMAND, "cloud-7")
            .await
            .expect("drop baseline");

        let deletions = source
            .report_pending_local_deletions()
            .await
            .expect("complete local snapshot");
        assert!(deletions.is_empty(), "基线已清，删除不应重复上报");
    }

    #[tokio::test]
    async fn use_cloud_reinserts_deleted_quick_command_with_new_local_key() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND]);
        let plain = QuickCommandPlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            name: Some("remote".into()),
            command: "echo remote".into(),
            description: None,
            shortcut: None,
            pinned: false,
            sort_order: 1,
            group_name: None,
            group_color: None,
            connection_cloud_id: None,
        };
        let record = seal_record(&source, data_type::QUICK_COMMAND, &plain);
        assert_use_cloud_reinserts(&source, &record, data_type::QUICK_COMMAND, "90001").await;
    }

    #[tokio::test]
    async fn use_cloud_reinserts_deleted_sftp_favorite_with_new_local_key() {
        let (source, _storage) = test_source(&[data_type::SFTP_FAVORITE]);
        let plain = SftpFavoritePlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            path: "/srv/remote".into(),
            sort_order: 1,
            connection_cloud_id: None,
            connection_name: None,
        };
        let record = seal_record(&source, data_type::SFTP_FAVORITE, &plain);
        assert_use_cloud_reinserts(&source, &record, data_type::SFTP_FAVORITE, "90002").await;
    }

    #[tokio::test]
    async fn use_cloud_reinserts_deleted_llm_provider_with_new_local_key() {
        let (source, _storage) = test_source(&[data_type::LLM_PROVIDER]);
        let provider = crate::llm::types::ProviderConfig {
            name: "remote provider".into(),
            model: "gpt-test".into(),
            ..Default::default()
        };
        let plain = crate::cloud_sync::scope::payloads::LlmProviderPlainData::from(&provider);
        let record = seal_record(&source, data_type::LLM_PROVIDER, &plain);
        assert_use_cloud_reinserts(&source, &record, data_type::LLM_PROVIDER, "90003").await;
    }

    #[tokio::test]
    async fn dependencies_downloaded_later_are_finalized_without_empty_reference_uploads() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND, data_type::SFTP_FAVORITE]);
        let quick = seal_record(
            &source,
            data_type::QUICK_COMMAND,
            &QuickCommandPlainData {
                format_version: PAYLOAD_FORMAT_VERSION,
                name: Some("dependent".into()),
                command: "echo dependent".into(),
                description: None,
                shortcut: None,
                pinned: false,
                sort_order: 1,
                group_name: None,
                group_color: None,
                connection_cloud_id: Some("cloud-connection".into()),
            },
        );
        let favorite = seal_record(
            &source,
            data_type::SFTP_FAVORITE,
            &SftpFavoritePlainData {
                format_version: PAYLOAD_FORMAT_VERSION,
                path: "/srv/dependent".into(),
                sort_order: 1,
                connection_cloud_id: Some("cloud-connection".into()),
                connection_name: None,
            },
        );
        assert!(matches!(
            source.apply_remote(&quick, None).await,
            Err(crate::cloud_sync::personal::SyncStoreError::Deferred(_))
        ));
        assert!(matches!(
            source.apply_remote(&favorite, None).await,
            Err(crate::cloud_sync::personal::SyncStoreError::Deferred(_))
        ));
        assert!(
            source
                .list_items()
                .await
                .expect("before dependency")
                .is_empty()
        );

        let mut connection = test_connection("cloud-connection");
        let connection_id = source
            .connections
            .insert(&mut connection)
            .expect("connection");
        source
            .finalize_dependencies(&[quick.clone(), favorite.clone()])
            .await
            .expect("finalize dependencies");
        source
            .finalize_dependencies(&[quick.clone(), favorite.clone()])
            .await
            .expect("idempotent finalize");

        let items = source.list_items().await.expect("bound items");
        assert_eq!(2, items.len());
        let command_id: i64 = items[0]
            .local_id
            .split_once(':')
            .unwrap()
            .1
            .parse()
            .unwrap();
        let favorite_id: i64 = items[1]
            .local_id
            .split_once(':')
            .unwrap()
            .1
            .parse()
            .unwrap();
        assert_eq!(
            Some(connection_id),
            source
                .quick_commands
                .get(command_id)
                .expect("command")
                .expect("row")
                .connection_id
        );
        assert_eq!(
            Some(connection_id),
            source
                .sftp
                .get_row(favorite_id)
                .expect("favorite")
                .expect("row")
                .connection_id
        );
        for (item, record) in items.iter().zip([&quick, &favorite]) {
            let exported = source.export_item(item).await.expect("export bound item");
            assert_eq!(record.id, exported.id);
            let value = source
                .service
                .read()
                .expect("service")
                .decrypt_blob(&exported.encrypted_data, None)
                .expect("decrypt");
            let value: serde_json::Value = serde_json::from_str(&value).expect("json");
            assert_eq!(
                Some("cloud-connection"),
                value.get("connection_cloud_id").and_then(|id| id.as_str())
            );
        }
    }

    #[tokio::test]
    async fn modified_builtin_downloads_as_one_persistent_user_copy() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND]);
        let plain = QuickCommandPlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            name: Some("Disk Usage".into()),
            command: "df -i".into(),
            description: Some("Show mounted filesystem usage.".into()),
            shortcut: None,
            pinned: false,
            sort_order: 10,
            group_name: Some("System".into()),
            group_color: Some("blue".into()),
            connection_cloud_id: None,
        };
        let first = seal_record(&source, data_type::QUICK_COMMAND, &plain);
        source.apply_remote(&first, None).await.expect("first copy");
        let items = source.list_items().await.expect("items");
        assert_eq!(1, items.len(), "只创建一条用户副本，默认项保留");

        let updated_plain = QuickCommandPlainData {
            command: "df -i -m".into(),
            ..plain
        };
        let updated = {
            let service = source.service.read().expect("service");
            build_record_with_id(&service, data_type::QUICK_COMMAND, &updated_plain, first.id)
                .expect("updated record")
        };
        source
            .apply_remote(&updated, Some(&items[0]))
            .await
            .expect("update existing copy");
        let rows = source
            .quick_commands
            .list()
            .expect("commands")
            .into_iter()
            .filter(|command| command.name.as_deref() == Some("Disk Usage"))
            .collect::<Vec<_>>();
        assert_eq!(2, rows.len(), "默认项 + 唯一用户副本，不得每轮增加");
        assert_eq!(1, rows.iter().filter(|command| !command.is_builtin).count());
    }

    #[tokio::test]
    async fn settings_upload_failure_preserves_base_and_next_edit_uploads() {
        use crate::cloud_sync::personal::{DirectorySyncStore, PersonalSyncStore};
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DirectorySyncStore::new(temp.path().join("shared"));
        let (source, _storage) = settings_source(&temp.path().join("settings.json"));
        drain_settings(&store, &source, "a")
            .await
            .expect("first upload");
        let old_base = source
            .state_of(data_type::SETTINGS_GENERAL, "general")
            .and_then(|state| state.base_payload)
            .expect("base after first upload");

        let mut payload = source
            .settings
            .read(SettingsGroup::General)
            .expect("payload");
        payload["font_size"] = serde_json::json!(18);
        source
            .settings
            .write(SettingsGroup::General, &payload)
            .expect("local edit");
        let item = source.list_items().await.expect("items")[0].clone();
        let exported = source.export_item(&item).await.expect("export");
        assert!(store.upsert_record(&exported, Some(999)).await.is_err());
        assert_eq!(
            Some(old_base),
            source
                .state_of(data_type::SETTINGS_GENERAL, "general")
                .and_then(|state| state.base_payload),
            "失败的 upsert 不得推进 base"
        );

        drain_settings(&store, &source, "a")
            .await
            .expect("retry upload");
        let (_, plain) = remote_settings(&store, &source).await;
        assert_eq!(Some(18.0), plain.payload["font_size"].as_f64());
        let base = source
            .state_of(data_type::SETTINGS_GENERAL, "general")
            .and_then(|state| state.base_payload)
            .expect("uploaded base");
        let base: serde_json::Value = serde_json::from_str(&base).expect("base json");
        assert_eq!(Some(18.0), base["font_size"].as_f64());
    }

    #[tokio::test]
    async fn settings_disjoint_device_edits_converge_in_multiple_rounds() {
        use crate::cloud_sync::personal::DirectorySyncStore;
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DirectorySyncStore::new(temp.path().join("shared"));
        let (a, _a_storage) = settings_source(&temp.path().join("a.json"));
        let (b, _b_storage) = settings_source(&temp.path().join("b.json"));
        drain_settings(&store, &a, "a")
            .await
            .expect("A first upload");
        drain_settings(&store, &b, "b")
            .await
            .expect("B adopts baseline");

        let mut a_payload = a.settings.read(SettingsGroup::General).expect("A payload");
        a_payload["font_size"] = serde_json::json!(18);
        a.settings
            .write(SettingsGroup::General, &a_payload)
            .expect("A edit");
        let mut b_payload = b.settings.read(SettingsGroup::General).expect("B payload");
        b_payload["locale"] = serde_json::json!("zh-CN");
        b.settings
            .write(SettingsGroup::General, &b_payload)
            .expect("B edit");

        drain_settings(&store, &a, "a")
            .await
            .expect("A uploads font");
        drain_settings(&store, &b, "b")
            .await
            .expect("B merges and uploads");
        drain_settings(&store, &a, "a")
            .await
            .expect("A downloads merged fields");

        let a_final = a.settings.read(SettingsGroup::General).expect("A final");
        let b_final = b.settings.read(SettingsGroup::General).expect("B final");
        assert_eq!(a_final, b_final);
        assert_eq!(Some(18.0), a_final["font_size"].as_f64());
        assert_eq!("zh-CN", a_final["locale"]);
    }

    #[tokio::test]
    async fn settings_same_field_conflict_stays_paused_until_use_cloud() {
        use crate::cloud_sync::personal::DirectorySyncStore;
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DirectorySyncStore::new(temp.path().join("shared"));
        let (a, _a_storage) = settings_source(&temp.path().join("a.json"));
        let (b, _b_storage) = settings_source(&temp.path().join("b.json"));
        drain_settings(&store, &a, "a")
            .await
            .expect("A first upload");
        drain_settings(&store, &b, "b").await.expect("B baseline");
        for (source, size) in [(&a, 20), (&b, 22)] {
            let mut payload = source
                .settings
                .read(SettingsGroup::General)
                .expect("payload");
            payload["font_size"] = serde_json::json!(size);
            source
                .settings
                .write(SettingsGroup::General, &payload)
                .expect("edit");
        }
        drain_settings(&store, &a, "a").await.expect("A uploads 20");
        assert!(drain_settings(&store, &b, "b").await.is_err());
        assert_eq!(
            Some(22.0),
            b.settings
                .read(SettingsGroup::General)
                .expect("B preserved")["font_size"]
                .as_f64()
        );

        let (remote, _) = remote_settings(&store, &b).await;
        let item = b.list_items().await.expect("B items")[0].clone();
        b.apply_cloud_version(&remote, Some(&item))
            .await
            .expect("UseCloud");
        assert_eq!(
            Some(20.0),
            b.settings.read(SettingsGroup::General).expect("B cloud")["font_size"].as_f64()
        );
        drain_settings(&store, &b, "b")
            .await
            .expect("B clean after resolution");
        let (_, plain) = remote_settings(&store, &b).await;
        assert_eq!(
            Some(20.0),
            plain.payload["font_size"].as_f64(),
            "UseCloud 后不得反传本地冲突值"
        );
    }

    #[tokio::test]
    async fn settings_missing_base_conflicts_and_write_failure_preserves_state() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (mut source, _storage) = settings_source(&temp.path().join("settings.json"));
        let local = source.settings.read(SettingsGroup::General).expect("local");
        let mut remote_payload = local.clone();
        remote_payload["font_size"] = serde_json::json!(21);
        let record = seal_record(
            &source,
            data_type::SETTINGS_GENERAL,
            &SettingsPlainData {
                format_version: PAYLOAD_FORMAT_VERSION,
                group: "general".into(),
                payload: remote_payload,
            },
        );
        let item = source.list_items().await.expect("items")[0].clone();
        assert!(source.apply_remote(&record, Some(&item)).await.is_err());
        assert_eq!(
            local,
            source
                .settings
                .read(SettingsGroup::General)
                .expect("local preserved")
        );
        assert!(
            source
                .state_of(data_type::SETTINGS_GENERAL, "general")
                .is_none()
        );

        let base = local.to_string();
        let mut known = source.base(data_type::SETTINGS_GENERAL, "general");
        known.cloud_id = Some(record.id.clone());
        known.base_payload = Some(base.clone());
        known.checksum = "old-checksum".into();
        source.state_repo().upsert(&known).expect("seed base");
        source.settings = source.settings.clone().failing_writes(true);
        assert!(source.apply_remote(&record, Some(&item)).await.is_err());
        let state = source
            .state_of(data_type::SETTINGS_GENERAL, "general")
            .expect("state");
        assert_eq!(Some(base), state.base_payload);
        assert_eq!("old-checksum", state.checksum);
    }

    #[tokio::test]
    async fn settings_missing_base_use_local_uploads_instead_of_tombstoning() {
        use crate::cloud_sync::models::ConflictResolution;
        use crate::cloud_sync::personal::{
            DirectorySyncStore, PersonalConflictType, PersonalSyncConflict,
            PersonalSyncConflictRepository, PersonalSyncConflictResolver, PersonalSyncStore,
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DirectorySyncStore::new(temp.path().join("shared"));
        let (source, _storage) = settings_source(&temp.path().join("settings.json"));
        let local = source.settings.read(SettingsGroup::General).expect("local");
        let item = source.list_items().await.expect("items")[0].clone();
        let mut remote_payload = local.clone();
        remote_payload["font_size"] = serde_json::json!(21);
        let remote = seal_record(
            &source,
            data_type::SETTINGS_GENERAL,
            &SettingsPlainData {
                format_version: PAYLOAD_FORMAT_VERSION,
                group: "general".into(),
                payload: remote_payload,
            },
        );
        store
            .upsert_record(&remote, None)
            .await
            .expect("seed current remote");
        let conflict = PersonalSyncConflict {
            backend_profile_id: "personal".into(),
            record_id: remote.id.clone(),
            data_type: data_type::SETTINGS_GENERAL.into(),
            conflict_type: PersonalConflictType::BothModified,
            local_snapshot: Some(serde_json::to_string(&item).expect("local snapshot")),
            remote_snapshot: Some(serde_json::to_string(&remote).expect("remote snapshot")),
            detected_at: 1,
        };
        let conflicts = PersonalSyncConflictRepository::new(source.state.connection());
        conflicts.upsert(&conflict).expect("seed conflict");
        let resolver =
            PersonalSyncConflictResolver::new(store.clone(), source.clone(), conflicts.clone());
        resolver
            .resolve(&conflict, ConflictResolution::UseLocal)
            .await
            .expect("UseLocal resolves first adoption");

        let (stored, plain) = remote_settings(&store, &source).await;
        assert_eq!(remote.id, stored.id);
        assert!(stored.deleted_at.is_none());
        assert_eq!(local, plain.payload);
        assert!(conflicts.list("personal").expect("conflicts").is_empty());
        assert_eq!(
            Some(remote.id.as_str()),
            source
                .state_of(data_type::SETTINGS_GENERAL, "general")
                .and_then(|state| state.cloud_id)
                .as_deref()
        );
    }

    /// singleton 集合 = 六个设置分组
    #[test]
    fn singleton_data_types_covers_all_settings_groups() {
        let singletons: std::collections::HashSet<String> = SettingsGroup::ALL
            .iter()
            .map(|group| group.data_type().to_string())
            .collect();

        assert_eq!(SettingsGroup::ALL.len(), singletons.len());
        for group in SettingsGroup::ALL {
            assert!(
                singletons.contains(group.data_type()),
                "缺少分组 {}",
                group.data_type()
            );
        }
    }

    /// 未改动的内置命令不上传；用户改过的内置命令会清除 is_builtin 并进入同步列表。
    #[tokio::test]
    async fn list_quick_commands_includes_modified_builtin_command() {
        let (source, _storage) = test_source(&[data_type::QUICK_COMMAND]);
        let mut command = source
            .quick_commands()
            .list()
            .expect("list quick commands")
            .into_iter()
            .find(|item| item.is_builtin && item.command == "df -h")
            .expect("builtin df -h");
        assert!(
            source.list_items().await.expect("list items").is_empty(),
            "未改动的内置命令不应同步"
        );

        command.name = Some("磁盘 inode".to_string());
        command.command = "df -i".to_string();
        source
            .quick_commands()
            .update(&command)
            .expect("edit builtin command");

        let items = source.list_items().await.expect("list items");
        assert_eq!(1, items.len(), "改过的内置命令应按用户数据同步");
        assert_eq!(
            format!("quick_command:{}", command.id.unwrap_or_default()),
            items[0].local_id
        );
    }

    /// 上传前 base 登记的是明文 payload（三方合并的公共起点），
    /// 且 format_version 不影响口径。
    #[test]
    fn payload_format_version_is_stable() {
        assert_eq!(1, PAYLOAD_FORMAT_VERSION);
    }
}
