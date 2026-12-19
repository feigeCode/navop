//! 云同步引擎
//!
//! 统一管理同步流程，将同步逻辑从 UI 层解耦。
//!
//! ## 设计原则
//!
//! - 参考 Dropbox Nucleus 架构的三棵树模型
//! - 支持冲突检测和多种解决策略
//! - 提供完整同步和增量同步两种模式

use super::connection_sync::ConnectionSyncHandler;
use super::generic_sync::generic_sync;
use super::sync_type::SyncTypeHandler;
use super::workspace_sync::WorkspaceSyncType;
use crate::cloud_sync::CloudAccountScope;
use crate::cloud_sync::client::{CloudApiClient, CloudApiError};
use crate::cloud_sync::models::{
    ConflictResolution, SyncResult, Team, TeamMember, TeamMemberWithEmail, TeamRole,
};
use crate::cloud_sync::queue::OperationQueue;
use crate::cloud_sync::service::{CloudSyncService, SyncError};
use crate::cloud_sync::team_admin::team_admin_error_message;
use crate::cloud_sync::team_key_envelope::TeamKeyKdfParams;
use crate::cloud_sync::team_key_manager::{TeamKeyError, TeamKeyLoadStatus, TeamKeyManager};
use crate::crypto;
use crate::storage::{StorageManager, TeamKeyCache, TeamKeyCacheRepository};
use crate::storage::{TeamMembershipCache, TeamMembershipCacheRepository, TeamMembershipState};
use futures_util::{StreamExt, stream};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub type SyncFuture<'a> = Pin<Box<dyn Future<Output = Result<SyncResult, SyncError>> + Send + 'a>>;

const TEAM_MEMBER_FETCH_CONCURRENCY: usize = 4;

type TeamRoleLookup = (Team, Result<Option<TeamRole>, CloudApiError>);

/// 团队管理接口错误 → `SyncError`
///
/// 服务端原文先在 `team_admin` 里映射成中文，这里用 `TeamAdmin` 承载，
/// 展示时不会再被加上「网络错误:」这类前缀。
fn team_admin_sync_error(error: CloudApiError) -> SyncError {
    SyncError::TeamAdmin(team_admin_error_message(&error))
}

fn sync_execution_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub trait SyncHandler: Send + Sync {
    fn name(&self) -> &'static str;
    fn sync<'a>(&'a self, engine: &'a SyncEngine) -> SyncFuture<'a>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamKeyRotationResult {
    pub re_encrypted: usize,
    pub key_version: u32,
}

/// 泛型桥接器：将 `SyncTypeHandler` 适配为 `SyncHandler`
///
/// 通过 `generic_sync` 通用流程执行同步，使新数据类型只需实现
/// `SyncTypeHandler` trait 即可接入同步引擎。
pub struct TypedSyncBridge<H: SyncTypeHandler> {
    handler: H,
}

impl<H: SyncTypeHandler> SyncHandler for TypedSyncBridge<H> {
    fn name(&self) -> &'static str {
        self.handler.display_name()
    }

    fn sync<'a>(&'a self, engine: &'a SyncEngine) -> SyncFuture<'a> {
        Box::pin(generic_sync(engine, &self.handler))
    }
}

/// 同步引擎
///
/// 核心职责：
/// 1. 协调本地存储和云端 API 的交互
/// 2. 计算同步计划，检测冲突
/// 3. 执行同步操作并更新状态
pub struct SyncEngine {
    /// 云端 API 客户端
    pub(crate) cloud_client: Arc<dyn CloudApiClient>,
    /// 加解密服务
    pub(crate) crypto_service: Arc<std::sync::RwLock<CloudSyncService>>,
    /// 本地存储管理器
    pub(crate) storage: StorageManager,
    /// 冲突解决策略
    pub(crate) conflict_strategy: ConflictResolution,
    handlers: Vec<Box<dyn SyncHandler>>,
    /// 当前用户所在团队列表（同步开始时获取）
    pub(crate) cached_teams: std::sync::RwLock<Vec<Team>>,
    /// 「数据范围」扩展处理器所需的环境标识；`None` 表示未装配
    pub(crate) scope_env: Option<String>,
    pub(crate) scope_user_id: Option<String>,
}

impl SyncEngine {
    /// 装配「用户自选同步数据范围」：注册新增类型的处理器。
    ///
    /// `enabled` 为空表示用户未勾选任何新增类型，此时不注册任何处理器。
    pub fn with_sync_scopes(
        mut self,
        scope_env: String,
        user_id: String,
        enabled: HashSet<String>,
        notes: Option<crate::cloud_sync::scope::notes::SharedNoteAdapter>,
    ) -> Self {
        if enabled.is_empty() {
            return self;
        }
        self.scope_env = Some(scope_env.clone());
        self.scope_user_id = Some(user_id.clone());

        let state = crate::cloud_sync::scope::state::SyncItemStateRepository::new(
            self.storage.connection(),
        );
        for descriptor in crate::settings::SYNC_SCOPE_DESCRIPTORS {
            if !enabled.contains(descriptor.data_type) {
                continue;
            }
            // 连接 / 工作空间由各自既有 handler 负责，避免重复注册。
            // 钥匙串（credential）已放开 NavopCloud 通道：走 ScopeSyncTypeHandler
            // 通用流程（载荷同样是主密钥端到端加密的 CredentialPlainData）。
            if matches!(
                descriptor.data_type,
                crate::cloud_sync::data_type::CONNECTION | crate::cloud_sync::data_type::WORKSPACE
            ) {
                continue;
            }
            self.handlers.push(Box::new(TypedSyncBridge {
                handler: crate::cloud_sync::scope::cloud::ScopeSyncTypeHandler::new(
                    descriptor.data_type,
                    state.clone(),
                    scope_env.clone(),
                    user_id.clone(),
                    notes.clone(),
                ),
            }));
        }
        self
    }
}

impl SyncEngine {
    /// 创建新的同步引擎
    pub fn new(
        cloud_client: Arc<dyn CloudApiClient>,
        crypto_service: Arc<std::sync::RwLock<CloudSyncService>>,
        storage: StorageManager,
    ) -> Self {
        Self {
            cloud_client,
            crypto_service,
            storage,
            conflict_strategy: ConflictResolution::UseCloud, // 默认使用云端版本
            handlers: vec![
                Box::new(TypedSyncBridge {
                    handler: WorkspaceSyncType,
                }),
                Box::new(ConnectionSyncHandler),
            ],
            cached_teams: std::sync::RwLock::new(Vec::new()),
            scope_env: None,
            scope_user_id: None,
        }
    }

    /// 设置冲突解决策略
    pub fn with_conflict_strategy(mut self, strategy: ConflictResolution) -> Self {
        self.conflict_strategy = strategy;
        self
    }

    pub fn register_handler(&mut self, handler: Box<dyn SyncHandler>) {
        self.handlers.push(handler);
    }

    /// 注册一个类型化同步处理器
    ///
    /// 通过 `TypedSyncBridge` 适配为 `SyncHandler`，自动接入 `generic_sync` 通用流程。
    pub fn register_type<H: SyncTypeHandler>(mut self, handler: H) -> Self {
        self.handlers.push(Box::new(TypedSyncBridge { handler }));
        self
    }

    /// 获取当前时间戳（秒）
    pub(crate) fn current_timestamp() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    /// 确保加密服务已解锁
    fn ensure_unlocked(&self) -> Result<(), SyncError> {
        // 以本地 crypto 模块为准：主密钥刚被修改过时，服务里可能还留着旧密钥，
        // 那样会用旧密钥去解已经换成新密文的云端数据。
        //
        // pinned 的密钥是调用方显式声明的权威密钥（改密迁移、测试自备密钥等），
        // 引擎不会用全局主密钥覆盖它，避免并行测试互踩全局密钥时注入错误密钥。
        if crypto::has_master_key() {
            if let Some(raw_key) = crypto::get_raw_master_key() {
                let mut service_write = self
                    .crypto_service
                    .write()
                    .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?;
                if !service_write.master_key_pinned() && !service_write.master_key_matches(&raw_key)
                {
                    tracing::info!("[同步引擎] 主密钥已变更，重新注入同步服务");
                    service_write.set_master_key_from_local(raw_key);
                }
            }
        }

        let service = self
            .crypto_service
            .read()
            .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?;

        if !service.is_unlocked() {
            return Err(SyncError::NotUnlocked);
        }

        Ok(())
    }

    /// 同步前比对云端上报的密钥版本
    ///
    /// 云端版本高于本机时，说明主密钥已在其他设备上更换。此时本机密钥一定能
    /// 通过本地验证（否则根本走不到同步），所以直接给出"请输入新的主密钥"，
    /// 而不是让用户面对一串解密失败。
    async fn ensure_cloud_key_version(&self) -> Result<(), SyncError> {
        if !crate::master_key_meta::exists() {
            // 本机没有版本记录（升级来的老安装），不做判定，避免误报
            return Ok(());
        }
        let local_version = crate::master_key_meta::key_version();
        let Ok(Some(config)) = self
            .cloud_client
            .get_user_config()
            .await
            .map_err(|error| SyncError::NetworkError(format!("{error:?}")))
        else {
            // 云端还没有配置（例如首次设置尚未上报），不阻塞同步
            return Ok(());
        };
        if config.key_verification.is_empty() {
            return Ok(());
        }
        if config.key_version > local_version {
            tracing::warn!(
                "[同步引擎] 云端密钥版本 {} 高于本机 {}，需要新的主密钥",
                config.key_version,
                local_version
            );
            return Err(SyncError::MasterKeyChangedOnCloud);
        }
        Ok(())
    }

    /// 执行完整同步
    ///
    /// ## 同步流程
    /// 1. 获取团队列表并缓存
    /// 2. 先同步工作空间（无外键依赖）
    /// 3. 再同步连接（依赖工作空间）
    pub async fn sync(&self) -> Result<SyncResult, SyncError> {
        let _execution_guard = sync_execution_lock().lock().await;
        self.sync_unlocked().await
    }

    async fn sync_unlocked(&self) -> Result<SyncResult, SyncError> {
        tracing::info!("========== 开始云同步 ==========");

        self.ensure_unlocked()?;
        self.ensure_cloud_key_version().await?;

        match self.refresh_team_key_cache_unlocked().await {
            Ok(count) => {
                tracing::info!("[同步] 已缓存 {} 个团队", count);
            }
            Err(e) => {
                tracing::warn!("[同步] 获取团队列表失败: {}（将仅同步个人数据）", e);
            }
        }

        let mut result = SyncResult::default();

        for handler in &self.handlers {
            match handler.sync(self).await {
                Ok(sync_result) => {
                    result.uploaded += sync_result.uploaded;
                    result.downloaded += sync_result.downloaded;
                    result.deleted += sync_result.deleted;
                    result.conflicts.extend(sync_result.conflicts);
                    result.errors.extend(sync_result.errors);
                }
                Err(e) => {
                    tracing::error!("[同步] {}同步失败: {}", handler.name(), e);
                    result
                        .errors
                        .push(format!("{}同步失败: {}", handler.name(), e));
                }
            }
        }

        tracing::info!(
            "========== 同步完成: 上传 {} 个, 下载 {} 个, 错误 {} 个 ==========",
            result.uploaded,
            result.downloaded,
            result.errors.len()
        );

        Ok(result)
    }

    pub(crate) fn take_operation_queue(&self, key: &str) -> Result<OperationQueue, SyncError> {
        let mut service = self
            .crypto_service
            .write()
            .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?;

        Ok(service.take_operation_queue(key))
    }

    pub(crate) fn store_operation_queue(
        &self,
        key: &str,
        queue: OperationQueue,
    ) -> Result<(), SyncError> {
        let mut service = self
            .crypto_service
            .write()
            .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?;

        service.store_operation_queue(key, queue);
        Ok(())
    }

    /// 获取缓存的团队列表
    pub(crate) fn get_cached_teams(&self) -> Vec<Team> {
        self.cached_teams
            .read()
            .map(|teams| teams.clone())
            .unwrap_or_default()
    }

    /// 检查团队密钥是否已解锁
    pub(crate) fn is_team_unlocked(&self, team_id: &str) -> bool {
        self.crypto_service
            .read()
            .map(|service| service.is_team_unlocked(team_id))
            .unwrap_or(false)
    }

    fn account_scope(&self) -> Result<CloudAccountScope, SyncError> {
        let user_id = self
            .crypto_service
            .read()
            .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?
            .user_id()
            .map(str::to_string)
            .ok_or(SyncError::NotLoggedIn)?;
        Ok(CloudAccountScope::new(
            self.cloud_client.environment_id(),
            user_id,
        ))
    }

    /// 刷新当前用户团队列表并写入本地团队密钥缓存。
    ///
    /// 只同步团队元数据和当前用户角色，不上传或下载连接/工作空间数据。
    pub async fn refresh_team_key_cache(&self) -> Result<usize, SyncError> {
        let _execution_guard = sync_execution_lock().lock().await;
        self.refresh_team_key_cache_unlocked().await
    }

    async fn refresh_team_key_cache_unlocked(&self) -> Result<usize, SyncError> {
        let scope = self.account_scope()?;
        let teams = self
            .cloud_client
            .list_teams()
            .await
            .map_err(|e| SyncError::NetworkError(e.to_string()))?;
        tracing::info!("[同步] 获取到 {} 个团队", teams.len());
        let cached_count = self.cache_team_roles(&teams, &scope).await;
        self.mark_departed_teams(&teams, &scope)?;
        self.restore_cached_team_keys(&teams, &scope);
        self.cached_teams
            .write()
            .map_err(|_| SyncError::StorageError("团队缓存锁获取失败".to_string()))?
            .clone_from(&teams);
        Ok(cached_count)
    }

    fn mark_departed_teams(
        &self,
        teams: &[Team],
        scope: &CloudAccountScope,
    ) -> Result<(), SyncError> {
        let Some(repo) = self.storage.get::<TeamMembershipCacheRepository>() else {
            return Ok(());
        };
        let remote_ids = teams
            .iter()
            .map(|team| team.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        for cache in repo
            .list(scope)
            .map_err(|error| SyncError::StorageError(error.to_string()))?
        {
            if remote_ids.contains(cache.team_id.as_str()) {
                continue;
            }
            let departed = TeamMembershipCache {
                role: None,
                state: TeamMembershipState::Departed,
                ..cache
            };
            repo.upsert(&departed)
                .map_err(|error| SyncError::StorageError(error.to_string()))?;
            self.clear_team_key(scope, &departed.team_id)?;
        }
        Ok(())
    }

    /// 缓存团队成员关系，并为确认有效的成员更新团队密钥元数据。
    async fn cache_team_roles(&self, teams: &[Team], scope: &CloudAccountScope) -> usize {
        let key_repo = match self.storage.get::<TeamKeyCacheRepository>() {
            Some(repo) => repo,
            None => return 0,
        };
        let membership_repo = match self.storage.get::<TeamMembershipCacheRepository>() {
            Some(repo) => repo,
            None => return 0,
        };
        let role_results = self.load_team_role_results(teams, scope).await;
        let mut cached_count = 0;
        for (team, role) in role_results {
            match role {
                Ok(Some(role)) => {
                    let membership = team_membership_for_cloud_team(
                        scope,
                        &team,
                        Some(role),
                        TeamMembershipState::Active,
                        membership_repo.get(scope, &team.id).ok().flatten(),
                    );
                    let membership_saved = membership_repo.upsert(&membership).is_ok();
                    if membership_saved
                        && self.cache_active_team_key(key_repo.as_ref(), &team, scope, role)
                    {
                        cached_count += 1;
                    }
                }
                Ok(None) => {
                    self.mark_team_membership(
                        membership_repo.as_ref(),
                        scope,
                        &team,
                        TeamMembershipState::Departed,
                    );
                    if let Err(error) = self.clear_team_key(scope, &team.id) {
                        tracing::warn!("[同步] 清除已退出团队 {} 密钥失败: {}", team.id, error);
                    }
                }
                Err(error) => {
                    tracing::warn!("[同步] 获取团队 {} 成员列表失败: {}", team.id, error);
                    self.mark_team_membership(
                        membership_repo.as_ref(),
                        scope,
                        &team,
                        TeamMembershipState::Unknown,
                    );
                }
            }
        }
        cached_count
    }

    async fn load_team_role_results(
        &self,
        teams: &[Team],
        scope: &CloudAccountScope,
    ) -> Vec<TeamRoleLookup> {
        if teams.is_empty() {
            return Vec::new();
        }
        match self.cloud_client.list_current_user_team_members().await {
            Ok(members) if !members.is_empty() => {
                tracing::info!("[同步] 使用聚合接口获取到 {} 个团队角色", members.len());
                Self::match_team_roles(teams, &members, &scope.user_id)
            }
            Ok(_) => {
                tracing::warn!("[同步] 聚合团队角色为空，回退逐团队查询");
                self.load_team_role_results_fallback(teams, &scope.user_id)
                    .await
            }
            Err(error) => {
                tracing::info!("[同步] 聚合团队角色不可用，回退逐团队查询: {}", error);
                self.load_team_role_results_fallback(teams, &scope.user_id)
                    .await
            }
        }
    }

    fn match_team_roles(
        teams: &[Team],
        members: &[TeamMember],
        user_id: &str,
    ) -> Vec<TeamRoleLookup> {
        let roles = members
            .iter()
            .filter(|member| member.user_id == user_id)
            .map(|member| (member.team_id.as_str(), member.role))
            .collect::<HashMap<_, _>>();
        teams
            .iter()
            .cloned()
            .map(|team| {
                let role = roles.get(team.id.as_str()).copied();
                (team, Ok(role))
            })
            .collect()
    }

    async fn load_team_role_results_fallback(
        &self,
        teams: &[Team],
        user_id: &str,
    ) -> Vec<TeamRoleLookup> {
        stream::iter(teams.iter().cloned())
            .map(|team| async move {
                let role = self
                    .cloud_client
                    .list_team_members(&team.id)
                    .await
                    .map(|members| {
                        members
                            .into_iter()
                            .find(|member| member.user_id == user_id)
                            .map(|member| member.role)
                    });
                (team, role)
            })
            .buffer_unordered(TEAM_MEMBER_FETCH_CONCURRENCY)
            .collect()
            .await
    }

    fn cache_active_team_key(
        &self,
        repo: &TeamKeyCacheRepository,
        team: &Team,
        scope: &CloudAccountScope,
        role: TeamRole,
    ) -> bool {
        let existing_cache = match repo.get(scope, &team.id) {
            Ok(cache) => cache,
            Err(e) => {
                tracing::warn!("[同步] 读取团队 {} 缓存失败: {}", team.id, e);
                None
            }
        };
        let cache = team_key_cache_for_cloud_team(scope, team, role, existing_cache);
        match repo.upsert(&cache) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("[同步] 更新团队 {} 缓存失败: {}", team.id, e);
                false
            }
        }
    }

    fn mark_team_membership(
        &self,
        repo: &TeamMembershipCacheRepository,
        scope: &CloudAccountScope,
        team: &Team,
        state: TeamMembershipState,
    ) {
        let membership = team_membership_for_cloud_team(
            scope,
            team,
            None,
            state,
            repo.get(scope, &team.id).ok().flatten(),
        );
        if let Err(error) = repo.upsert(&membership) {
            tracing::warn!("[同步] 更新团队 {} 成员状态失败: {}", team.id, error);
        }
    }

    fn clear_team_key(&self, scope: &CloudAccountScope, team_id: &str) -> Result<(), SyncError> {
        if let Some(repo) = self.storage.get::<TeamKeyCacheRepository>() {
            repo.delete(scope, team_id)
                .map_err(|error| SyncError::StorageError(error.to_string()))?;
        }
        self.crypto_service
            .write()
            .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?
            .remove_team_key(team_id);
        Ok(())
    }

    fn restore_cached_team_keys(&self, teams: &[Team], scope: &CloudAccountScope) {
        let Some(personal_key) = crypto::get_raw_master_key() else {
            return;
        };
        let Some(repo) = self.storage.get::<TeamKeyCacheRepository>() else {
            return;
        };
        let manager =
            TeamKeyManager::new((*repo).clone(), self.crypto_service.clone(), scope.clone());
        for (team_id, status) in manager.load_cached_team_keys(teams, &personal_key) {
            match status {
                Ok(TeamKeyLoadStatus::Unlocked) => {
                    tracing::info!("[同步] 已从本地缓存解锁团队 {}", team_id);
                }
                Ok(TeamKeyLoadStatus::Missing) => {}
                Ok(TeamKeyLoadStatus::VersionMismatch) => {
                    tracing::warn!("[同步] 团队 {} 的本地密钥版本已过期", team_id);
                }
                Ok(TeamKeyLoadStatus::Invalid) => {
                    tracing::warn!("[同步] 团队 {} 的密钥格式无效", team_id);
                }
                Err(error) => {
                    tracing::warn!("[同步] 恢复团队 {} 密钥失败: {}", team_id, error);
                }
            }
        }
    }

    pub async fn rotate_team_key(
        &self,
        team_id: &str,
        old_key: &str,
        new_key: &str,
    ) -> Result<TeamKeyRotationResult, SyncError> {
        let _execution_guard = sync_execution_lock().lock().await;
        self.rotate_team_key_unlocked(team_id, old_key, new_key)
            .await
    }

    async fn rotate_team_key_unlocked(
        &self,
        team_id: &str,
        old_key: &str,
        new_key: &str,
    ) -> Result<TeamKeyRotationResult, SyncError> {
        self.ensure_unlocked()?;
        let teams = self
            .cloud_client
            .list_teams()
            .await
            .map_err(|e| SyncError::NetworkError(e.to_string()))?;
        let team = teams
            .iter()
            .find(|team| team.id == team_id)
            .cloned()
            .ok_or_else(|| SyncError::StorageError("团队不存在或无权限".to_string()))?;
        let records = self
            .cloud_client
            .list_sync_data(None, Some(team_id), None)
            .await
            .map_err(|e| SyncError::NetworkError(e.to_string()))?;
        let records_to_rotate = records
            .into_iter()
            .filter(|record| !record.encrypted_data.is_empty())
            .collect::<Vec<_>>();
        let rotation = TeamKeyManager::rotate_team_key_records(
            &team,
            old_key,
            new_key,
            &records_to_rotate,
            TeamKeyKdfParams::production(),
        )
        .map_err(|e| SyncError::DataFormatError(e.to_string()))?;
        self.cloud_client
            .rotate_team_key(&rotation.team, &rotation.records)
            .await
            .map_err(|e| SyncError::NetworkError(e.to_string()))?;
        self.save_rotated_team_key(&rotation.team, new_key)?;
        Ok(TeamKeyRotationResult {
            re_encrypted: rotation.records.len(),
            key_version: rotation.team.key_version,
        })
    }

    pub async fn save_or_initialize_team_key_for_cached_team(
        &self,
        team_id: &str,
        team_key: &str,
        personal_key: &str,
    ) -> Result<TeamKeyLoadStatus, SyncError> {
        let _execution_guard = sync_execution_lock().lock().await;
        self.save_or_initialize_team_key_for_cached_team_unlocked(team_id, team_key, personal_key)
            .await
    }

    async fn save_or_initialize_team_key_for_cached_team_unlocked(
        &self,
        team_id: &str,
        team_key: &str,
        personal_key: &str,
    ) -> Result<TeamKeyLoadStatus, SyncError> {
        let scope = self.account_scope()?;
        let repo = self
            .storage
            .get::<TeamKeyCacheRepository>()
            .ok_or_else(|| {
                SyncError::StorageError("TeamKeyCacheRepository not found".to_string())
            })?;
        let cache = repo
            .get(&scope, team_id)
            .map_err(|e| SyncError::StorageError(e.to_string()))?
            .ok_or_else(|| SyncError::StorageError("团队缓存不存在".to_string()))?;
        let manager = TeamKeyManager::new((*repo).clone(), self.crypto_service.clone(), scope);
        if cache.key_verification.is_some() {
            return manager
                .save_key_for_cached_team(team_id, team_key, personal_key)
                .map_err(team_key_error_to_sync_error);
        }

        let team = initial_team_key_team_from_cache(&cache);
        let prepared = TeamKeyManager::prepare_initial_team_key(
            &team,
            team_key,
            TeamKeyKdfParams::production(),
        )
        .map_err(team_key_error_to_sync_error)?;
        let initialized = self
            .cloud_client
            .initialize_team_key(&prepared.team)
            .await
            .map_err(|e| SyncError::NetworkError(e.to_string()))?;
        let status = manager
            .save_verified_team_key(&initialized, team_key, personal_key)
            .map_err(team_key_error_to_sync_error)?;
        self.update_cached_team(initialized)?;
        Ok(status)
    }

    pub async fn forget_team_key_for_cached_team(&self, team_id: &str) -> Result<(), SyncError> {
        let _execution_guard = sync_execution_lock().lock().await;
        let scope = self.account_scope()?;
        let repo = self
            .storage
            .get::<TeamKeyCacheRepository>()
            .ok_or_else(|| {
                SyncError::StorageError("TeamKeyCacheRepository not found".to_string())
            })?;
        TeamKeyManager::new((*repo).clone(), self.crypto_service.clone(), scope)
            .forget_team_key(team_id)
            .map_err(team_key_error_to_sync_error)
    }

    fn save_rotated_team_key(&self, team: &Team, new_key: &str) -> Result<(), SyncError> {
        let scope = self.account_scope()?;
        let personal_key = crypto::get_raw_master_key().ok_or(SyncError::NotUnlocked)?;
        let repo = self
            .storage
            .get::<TeamKeyCacheRepository>()
            .ok_or_else(|| {
                SyncError::StorageError("TeamKeyCacheRepository not found".to_string())
            })?;
        TeamKeyManager::new((*repo).clone(), self.crypto_service.clone(), scope)
            .save_verified_team_key(team, new_key, &personal_key)
            .map_err(|e| SyncError::StorageError(e.to_string()))?;
        self.update_cached_team(team.clone())
    }

    fn update_cached_team(&self, team: Team) -> Result<(), SyncError> {
        let mut cache = self
            .cached_teams
            .write()
            .map_err(|_| SyncError::StorageError("团队缓存锁获取失败".to_string()))?;
        if let Some(existing) = cache.iter_mut().find(|cached| cached.id == team.id) {
            *existing = team;
        } else {
            cache.push(team);
        }
        Ok(())
    }

    // ========================================================================
    // 团队管理（写操作）
    // ========================================================================

    /// 创建团队并把当前用户设为 owner，返回新团队 ID。
    pub async fn create_team(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<String, SyncError> {
        let team_id = self
            .cloud_client
            .create_team_with_owner(name, description)
            .await
            .map_err(team_admin_sync_error)?;
        self.refresh_team_cache_best_effort("创建团队").await;
        Ok(team_id)
    }

    /// 更新团队资料（名称 / 描述）。
    pub async fn update_team_profile(
        &self,
        team_id: &str,
        name: &str,
        description: Option<&str>,
    ) -> Result<(), SyncError> {
        let team = self
            .cloud_client
            .update_team_profile(team_id, name, description)
            .await
            .map_err(team_admin_sync_error)?;
        // 服务端已经回传完整团队记录，直接更新缓存，省掉一次列表请求
        self.update_cached_team(team)?;
        Ok(())
    }

    /// 按邮箱把已注册用户加入团队。
    pub async fn add_team_member(
        &self,
        team_id: &str,
        email: &str,
        role: TeamRole,
    ) -> Result<(), SyncError> {
        self.cloud_client
            .add_team_member_by_email(team_id, email, role)
            .await
            .map_err(team_admin_sync_error)?;
        self.refresh_team_cache_best_effort("添加团队成员").await;
        Ok(())
    }

    /// 获取带邮箱的团队成员列表。
    pub async fn list_team_members_with_email(
        &self,
        team_id: &str,
    ) -> Result<Vec<TeamMemberWithEmail>, SyncError> {
        self.cloud_client
            .list_team_members_with_email(team_id)
            .await
            .map_err(team_admin_sync_error)
    }

    /// 修改成员角色。
    pub async fn set_team_member_role(
        &self,
        team_id: &str,
        member_id: &str,
        role: TeamRole,
    ) -> Result<(), SyncError> {
        self.cloud_client
            .set_team_member_role(team_id, member_id, role)
            .await
            .map_err(team_admin_sync_error)?;
        self.refresh_team_cache_best_effort("修改成员角色").await;
        Ok(())
    }

    /// 管理员移除成员（owner 与 admin 都不可被直接移除；RPC 不支持成员自助退出）。
    pub async fn remove_team_member(
        &self,
        team_id: &str,
        member_id: &str,
    ) -> Result<(), SyncError> {
        self.cloud_client
            .remove_team_member(team_id, member_id)
            .await
            .map_err(team_admin_sync_error)?;
        self.refresh_team_cache_best_effort("移除团队成员").await;
        Ok(())
    }

    /// 当前用户退出团队。
    ///
    /// owner 不能直接退出；服务端 RLS 和触发器会拒绝越权删除。
    pub async fn leave_team(&self, team_id: &str) -> Result<(), SyncError> {
        self.cloud_client
            .leave_team(team_id)
            .await
            .map_err(team_admin_sync_error)?;
        self.refresh_team_cache_best_effort("退出团队").await;
        Ok(())
    }

    /// 刷新本地团队缓存，失败只记日志，不影响已经成功的写操作。
    async fn refresh_team_cache_best_effort(&self, action: &str) {
        if let Err(error) = self.refresh_team_key_cache().await {
            tracing::warn!(
                "[团队管理] {}后刷新团队缓存失败（不影响主操作）: {}",
                action,
                error
            );
        }
    }

    /// 使用指定的策略映射应用冲突解决方案
    ///
    /// 允许为每个冲突单独指定解决策略，而不是使用全局策略
    pub async fn apply_conflict_resolutions(
        &self,
        conflicts: Vec<crate::cloud_sync::models::SyncConflict>,
        strategies: std::collections::HashMap<String, ConflictResolution>,
    ) -> Result<SyncResult, SyncError> {
        self.ensure_unlocked()?;

        let mut result = SyncResult::default();
        result.conflicts = conflicts.clone();

        // 为每个冲突应用指定的策略
        for conflict in &conflicts {
            let cloud_id = &conflict.cloud.id;
            let strategy = strategies
                .get(cloud_id)
                .copied()
                .unwrap_or(self.conflict_strategy);

            let resolved_action = self.create_resolved_action(conflict, strategy);

            if let Err(e) = self.apply_single_conflict(&resolved_action).await {
                result.errors.push(format!("应用冲突解决失败: {}", e));
            }
        }

        Ok(result)
    }

    /// 创建冲突解决操作
    fn create_resolved_action(
        &self,
        conflict: &crate::cloud_sync::models::SyncConflict,
        strategy: ConflictResolution,
    ) -> crate::cloud_sync::connection_sync::ResolvedConflictAction {
        use crate::cloud_sync::connection_sync::ResolvedConflictAction;

        match strategy {
            ConflictResolution::UseCloud => ResolvedConflictAction {
                conflict: conflict.clone(),
                resolution: ConflictResolution::UseCloud,
                result_connection: None,
            },
            ConflictResolution::UseLocal => ResolvedConflictAction {
                conflict: conflict.clone(),
                resolution: ConflictResolution::UseLocal,
                result_connection: Some(conflict.local.clone()),
            },
            ConflictResolution::KeepBoth => {
                let mut copy = conflict.local.clone();
                copy.id = None;
                copy.cloud_id = None;
                copy.last_synced_at = None;
                let timestamp = Self::current_timestamp();
                copy.name = format!("{} (冲突副本 {})", copy.name, timestamp);

                ResolvedConflictAction {
                    conflict: conflict.clone(),
                    resolution: ConflictResolution::KeepBoth,
                    result_connection: Some(copy),
                }
            }
        }
    }

    /// 应用单个冲突解决方案
    async fn apply_single_conflict(
        &self,
        resolved: &crate::cloud_sync::connection_sync::ResolvedConflictAction,
    ) -> Result<(), SyncError> {
        use crate::storage::ConnectionRepository;
        use crate::storage::traits::Repository;

        match resolved.resolution {
            ConflictResolution::UseCloud => {
                if resolved.conflict.conflict_type
                    == crate::cloud_sync::models::ConflictType::LocalModifiedCloudDeleted
                {
                    return self.apply_cloud_deleted_connection_conflict(&resolved.conflict, false);
                }
                // 更新本地连接
                let service = self
                    .crypto_service
                    .read()
                    .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?;

                let (mut updated, workspace_cloud_id) = service
                    .decrypt_sync_data_connection_with_workspace_cloud_id(
                        &resolved.conflict.cloud,
                    )?;
                drop(service);
                updated.id = resolved.conflict.local.id;
                updated.cloud_id = Some(resolved.conflict.cloud.id.clone());
                let connection_name = updated.name.clone();
                updated.workspace_id = self.resolve_download_workspace_id(
                    &resolved.conflict.cloud,
                    workspace_cloud_id.as_deref(),
                    resolved.conflict.local.workspace_id,
                    &connection_name,
                )?;
                updated.last_synced_at = Some(Self::current_timestamp());

                let repo = self.storage.get::<ConnectionRepository>().ok_or_else(|| {
                    SyncError::StorageError("ConnectionRepository not found".to_string())
                })?;

                repo.update(&updated)
                    .map_err(|e| SyncError::StorageError(e.to_string()))?;

                Ok(())
            }
            ConflictResolution::UseLocal => {
                self.apply_use_local_connection_conflict(&resolved.conflict)
                    .await
            }
            ConflictResolution::KeepBoth => {
                if resolved.conflict.conflict_type
                    == crate::cloud_sync::models::ConflictType::LocalModifiedCloudDeleted
                {
                    return self.apply_cloud_deleted_connection_conflict(&resolved.conflict, true);
                }
                // 创建本地副本
                if let Some(copy) = &resolved.result_connection {
                    let repo = self.storage.get::<ConnectionRepository>().ok_or_else(|| {
                        SyncError::StorageError("ConnectionRepository not found".to_string())
                    })?;

                    let mut new_conn = copy.clone();
                    repo.insert(&mut new_conn)
                        .map_err(|e| SyncError::StorageError(e.to_string()))?;
                }

                // 同时更新本地连接为云端版本
                let service = self
                    .crypto_service
                    .read()
                    .map_err(|_| SyncError::StorageError("同步服务锁获取失败".to_string()))?;

                let (mut updated, workspace_cloud_id) = service
                    .decrypt_sync_data_connection_with_workspace_cloud_id(
                        &resolved.conflict.cloud,
                    )?;
                drop(service);
                updated.id = resolved.conflict.local.id;
                updated.cloud_id = Some(resolved.conflict.cloud.id.clone());
                let connection_name = updated.name.clone();
                updated.workspace_id = self.resolve_download_workspace_id(
                    &resolved.conflict.cloud,
                    workspace_cloud_id.as_deref(),
                    resolved.conflict.local.workspace_id,
                    &connection_name,
                )?;
                updated.last_synced_at = Some(Self::current_timestamp());

                let repo = self.storage.get::<ConnectionRepository>().ok_or_else(|| {
                    SyncError::StorageError("ConnectionRepository not found".to_string())
                })?;

                repo.update(&updated)
                    .map_err(|e| SyncError::StorageError(e.to_string()))?;

                Ok(())
            }
        }
    }
}

fn team_key_cache_for_cloud_team(
    scope: &CloudAccountScope,
    team: &Team,
    role: TeamRole,
    existing: Option<TeamKeyCache>,
) -> TeamKeyCache {
    let (cached_key_version, encrypted_team_key, last_verified_at) = existing
        .map(|cache| {
            if cache.cached_key_version == Some(team.key_version) {
                (
                    cache.cached_key_version,
                    cache.encrypted_team_key,
                    cache.last_verified_at,
                )
            } else {
                (cache.cached_key_version, None, None)
            }
        })
        .unwrap_or((None, None, None));

    TeamKeyCache {
        scope: scope.clone(),
        team_id: team.id.clone(),
        team_name: team.name.clone(),
        key_version: team.key_version,
        cached_key_version,
        key_verification: team.key_verification.clone(),
        encrypted_team_key,
        last_verified_at,
        updated_at: team.updated_at,
        role: Some(role.to_string()),
    }
}

fn team_membership_for_cloud_team(
    scope: &CloudAccountScope,
    team: &Team,
    role: Option<TeamRole>,
    state: TeamMembershipState,
    existing: Option<TeamMembershipCache>,
) -> TeamMembershipCache {
    let last_seen_at = if state == TeamMembershipState::Active {
        Some(SyncEngine::current_timestamp())
    } else {
        existing.and_then(|cache| cache.last_seen_at)
    };
    TeamMembershipCache {
        scope: scope.clone(),
        team_id: team.id.clone(),
        team_name: team.name.clone(),
        role: role.map(|role| role.to_string()),
        state,
        last_seen_at,
        updated_at: team.updated_at,
    }
}

fn initial_team_key_team_from_cache(cache: &TeamKeyCache) -> Team {
    Team {
        id: cache.team_id.clone(),
        name: cache.team_name.clone(),
        owner_id: String::new(),
        description: None,
        key_verification: None,
        key_version: cache.key_version.max(1),
        created_at: 0,
        updated_at: cache.updated_at,
    }
}

fn team_key_error_to_sync_error(error: TeamKeyError) -> SyncError {
    match error {
        TeamKeyError::Storage(message) => SyncError::StorageError(message),
        TeamKeyError::ServiceLock => SyncError::StorageError(error.to_string()),
        _ => SyncError::DataFormatError(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        TEAM_MEMBER_FETCH_CONCURRENCY, sync_execution_lock, team_key_cache_for_cloud_team,
    };
    use crate::cloud_sync::client::{
        AuthResponse, CloudApiClient, CloudApiError, OAuthResponse, UserInfo,
    };
    use crate::cloud_sync::models::{
        CloudSyncData, CloudUserConfig, Team, TeamMember, TeamMemberWithEmail, TeamRole,
    };
    use crate::cloud_sync::{CloudAccountScope, CloudSyncService, SyncEngine, TeamKeyLoadStatus};
    use crate::storage::connection::SqliteConnection;
    use crate::storage::migration::run_migrations;
    use crate::storage::{
        StorageManager, TeamKeyCache, TeamKeyCacheRepository, TeamMembershipCache,
        TeamMembershipCacheRepository, TeamMembershipState,
    };
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, RwLock};

    static NEXT_TEST_DB_ID: AtomicU64 = AtomicU64::new(0);

    #[tokio::test]
    async fn full_sync_execution_lock_is_process_wide() {
        let first = sync_execution_lock().lock().await;

        assert!(sync_execution_lock().try_lock().is_err());

        drop(first);
        assert!(sync_execution_lock().try_lock().is_ok());
    }

    fn team() -> Team {
        Team {
            id: "team-1".to_string(),
            name: "Platform".to_string(),
            owner_id: "owner-1".to_string(),
            description: None,
            key_verification: None,
            key_version: 7,
            created_at: 100,
            updated_at: 200,
        }
    }

    fn test_scope() -> CloudAccountScope {
        CloudAccountScope::new("default", "user-1")
    }

    fn member(role: TeamRole) -> TeamMember {
        TeamMember {
            id: "member-1".to_string(),
            team_id: "team-1".to_string(),
            user_id: "user-1".to_string(),
            role,
            joined_at: 300,
        }
    }

    fn test_storage() -> (
        StorageManager,
        TeamKeyCacheRepository,
        TeamMembershipCacheRepository,
    ) {
        let db_path = std::env::temp_dir().join(format!(
            "onetcli-refresh-team-key-cache-{}-{}-{}.db",
            std::process::id(),
            unique_suffix(),
            NEXT_TEST_DB_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&db_path);
        let conn = SqliteConnection::open_with_pool_size(&db_path, 1).expect("open sqlite");
        conn.with_connection(|conn| run_migrations(conn))
            .expect("run migrations");
        let storage = StorageManager::new_with_connection(conn.clone());
        let key_repo = TeamKeyCacheRepository::new(conn.clone());
        let membership_repo = TeamMembershipCacheRepository::new(conn);
        storage.register(key_repo.clone());
        storage.register(membership_repo.clone());
        (storage, key_repo, membership_repo)
    }

    fn unique_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    }

    struct FakeCloudClient {
        teams: Vec<Team>,
        members: Vec<TeamMember>,
        aggregated_members: Option<Vec<TeamMember>>,
        fail_member_requests: bool,
        initialized_team: Arc<Mutex<Option<Team>>>,
        member_request_probe: Option<Arc<MemberRequestProbe>>,
    }

    #[derive(Default)]
    struct MemberRequestProbe {
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    #[async_trait]
    impl CloudApiClient for FakeCloudClient {
        async fn sign_in_with_password(
            &self,
            _email: &str,
            _password: &str,
        ) -> Result<AuthResponse, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn sign_in_with_oauth(
            &self,
            _provider: &str,
            _redirect_url: &str,
        ) -> Result<OAuthResponse, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn sign_up(
            &self,
            _email: &str,
            _password: &str,
        ) -> Result<AuthResponse, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn sign_out(&self) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn get_current_user(&self) -> Result<Option<UserInfo>, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn refresh_token(&self, _refresh_token: &str) -> Result<AuthResponse, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn sign_in_with_otp(&self, _email: &str) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn verify_otp(
            &self,
            _email: &str,
            _token: &str,
        ) -> Result<AuthResponse, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn get_user_config(&self) -> Result<Option<CloudUserConfig>, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn save_user_config(&self, _config: &CloudUserConfig) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn get_subscription(
            &self,
        ) -> Result<Option<crate::license::SubscriptionInfo>, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn list_models(&self) -> Result<Vec<String>, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn list_sync_data(
            &self,
            _data_type: Option<&str>,
            _team_id: Option<&str>,
            _since: Option<i64>,
        ) -> Result<Vec<CloudSyncData>, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn create_sync_data(
            &self,
            _data: &CloudSyncData,
        ) -> Result<CloudSyncData, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn update_sync_data(
            &self,
            _data: &CloudSyncData,
        ) -> Result<CloudSyncData, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn delete_sync_data(&self, _id: &str) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn list_teams(&self) -> Result<Vec<Team>, CloudApiError> {
            Ok(self.teams.clone())
        }

        async fn list_team_members(
            &self,
            _team_id: &str,
        ) -> Result<Vec<TeamMember>, CloudApiError> {
            if self.fail_member_requests {
                return Err(CloudApiError::NetworkError(
                    "team members unavailable".to_string(),
                ));
            }
            if let Some(probe) = &self.member_request_probe {
                let in_flight = probe.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                probe.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                probe.in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(self.members.clone())
        }

        async fn list_current_user_team_members(&self) -> Result<Vec<TeamMember>, CloudApiError> {
            self.aggregated_members.clone().ok_or_else(|| {
                CloudApiError::NotFound("aggregate members not configured".to_string())
            })
        }

        async fn rotate_team_key(
            &self,
            _team: &Team,
            _records: &[CloudSyncData],
        ) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn initialize_team_key(&self, team: &Team) -> Result<Team, CloudApiError> {
            *self.initialized_team.lock().expect("init lock") = Some(team.clone());
            Ok(team.clone())
        }

        async fn create_team_with_owner(
            &self,
            _name: &str,
            _description: Option<&str>,
        ) -> Result<String, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn update_team_profile(
            &self,
            _team_id: &str,
            _name: &str,
            _description: Option<&str>,
        ) -> Result<Team, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn add_team_member_by_email(
            &self,
            _team_id: &str,
            _email: &str,
            _role: TeamRole,
        ) -> Result<String, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn list_team_members_with_email(
            &self,
            _team_id: &str,
        ) -> Result<Vec<TeamMemberWithEmail>, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn set_team_member_role(
            &self,
            _team_id: &str,
            _member_id: &str,
            _role: TeamRole,
        ) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn remove_team_member(
            &self,
            _team_id: &str,
            _member_id: &str,
        ) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn leave_team(&self, _team_id: &str) -> Result<(), CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn chat(
            &self,
            _request: &llm_connector::ChatRequest,
        ) -> Result<String, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }

        async fn chat_stream(
            &self,
            _request: &llm_connector::ChatRequest,
        ) -> Result<crate::llm::ChatStream, CloudApiError> {
            Err(CloudApiError::Unknown("not used".to_string()))
        }
    }

    #[test]
    fn builds_team_cache_for_cloud_team_without_existing_key() {
        let cache = team_key_cache_for_cloud_team(&test_scope(), &team(), TeamRole::Admin, None);

        assert_eq!("team-1", cache.team_id);
        assert_eq!("Platform", cache.team_name);
        assert_eq!(7, cache.key_version);
        assert_eq!(None, cache.encrypted_team_key);
        assert_eq!(None, cache.last_verified_at);
        assert_eq!(Some("admin".to_string()), cache.role);
    }

    #[test]
    fn remote_key_version_change_invalidates_existing_team_key() {
        let existing = TeamKeyCache {
            scope: test_scope(),
            team_id: "team-1".to_string(),
            team_name: "Old name".to_string(),
            key_version: 3,
            cached_key_version: Some(3),
            key_verification: Some("old-verification".to_string()),
            encrypted_team_key: Some("encrypted-key".to_string()),
            last_verified_at: Some(1234),
            updated_at: 5678,
            role: Some("member".to_string()),
        };

        let cache =
            team_key_cache_for_cloud_team(&test_scope(), &team(), TeamRole::Owner, Some(existing));

        assert_eq!("Platform", cache.team_name);
        assert_eq!(7, cache.key_version);
        assert_eq!(None, cache.encrypted_team_key);
        assert_eq!(team().key_verification, cache.key_verification);
        assert_eq!(None, cache.last_verified_at);
        assert_eq!(Some("owner".to_string()), cache.role);
    }

    #[tokio::test]
    async fn refresh_team_key_cache_loads_cloud_team_metadata() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, repo, membership_repo) = test_storage();
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams: vec![Team {
                    key_verification: Some("verification".to_string()),
                    ..team()
                }],
                members: vec![member(TeamRole::Owner)],
                aggregated_members: None,
                fail_member_requests: false,
                initialized_team: Arc::new(Mutex::new(None)),
                member_request_probe: None,
            }),
            service,
            storage,
        );

        let refreshed = engine.refresh_team_key_cache().await.unwrap();

        let cache = repo
            .get(&test_scope(), "team-1")
            .expect("cache read")
            .expect("team cache exists");
        assert_eq!(1, refreshed);
        assert_eq!("Platform", cache.team_name);
        assert_eq!(Some("verification".to_string()), cache.key_verification);
        assert_eq!(Some("owner".to_string()), cache.role);
        let membership = membership_repo
            .get(&test_scope(), "team-1")
            .expect("membership read")
            .expect("membership exists");
        assert_eq!(TeamMembershipState::Active, membership.state);
        assert_eq!(Some("owner".to_string()), membership.role);
    }

    #[tokio::test]
    async fn refresh_team_roles_uses_bounded_concurrency() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, _, _) = test_storage();
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        let teams = (1..=6)
            .map(|index| Team {
                id: format!("team-{index}"),
                name: format!("Team {index}"),
                ..team()
            })
            .collect();
        let probe = Arc::new(MemberRequestProbe::default());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams,
                members: vec![member(TeamRole::Member)],
                aggregated_members: None,
                fail_member_requests: false,
                initialized_team: Arc::new(Mutex::new(None)),
                member_request_probe: Some(probe.clone()),
            }),
            service,
            storage,
        );

        let refreshed = engine.refresh_team_key_cache().await.expect("refresh");
        let max_in_flight = probe.max_in_flight.load(Ordering::SeqCst);

        assert_eq!(6, refreshed);
        assert!(max_in_flight > 1);
        assert!(max_in_flight <= TEAM_MEMBER_FETCH_CONCURRENCY);
    }

    #[tokio::test]
    async fn refresh_team_roles_prefers_aggregate_membership_query() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, _, _) = test_storage();
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        let teams = (1..=3)
            .map(|index| Team {
                id: format!("team-{index}"),
                name: format!("Team {index}"),
                ..team()
            })
            .collect::<Vec<_>>();
        let aggregated_members = teams
            .iter()
            .map(|team| TeamMember {
                team_id: team.id.clone(),
                ..member(TeamRole::Admin)
            })
            .collect();
        let probe = Arc::new(MemberRequestProbe::default());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams,
                members: Vec::new(),
                aggregated_members: Some(aggregated_members),
                fail_member_requests: false,
                initialized_team: Arc::new(Mutex::new(None)),
                member_request_probe: Some(probe.clone()),
            }),
            service,
            storage,
        );

        let refreshed = engine.refresh_team_key_cache().await.expect("refresh");

        assert_eq!(3, refreshed);
        assert_eq!(0, probe.max_in_flight.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn refresh_removes_departed_team_cache_and_runtime_key() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, repo, membership_repo) = test_storage();
        membership_repo
            .upsert(&TeamMembershipCache {
                scope: test_scope(),
                team_id: "departed-team".to_string(),
                team_name: "Departed".to_string(),
                role: Some("admin".to_string()),
                state: TeamMembershipState::Active,
                last_seen_at: Some(123),
                updated_at: 200,
            })
            .expect("seed departed membership");
        repo.upsert(&TeamKeyCache {
            scope: test_scope(),
            team_id: "departed-team".to_string(),
            team_name: "Departed".to_string(),
            key_version: 1,
            cached_key_version: Some(1),
            key_verification: Some("TEAMKEY2:cached".to_string()),
            encrypted_team_key: Some("encrypted".to_string()),
            last_verified_at: Some(123),
            updated_at: 200,
            role: Some("admin".to_string()),
        })
        .expect("seed departed team");
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        service
            .write()
            .expect("service lock")
            .set_team_key("departed-team", "runtime-key".to_string());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams: Vec::new(),
                members: Vec::new(),
                aggregated_members: None,
                fail_member_requests: false,
                initialized_team: Arc::new(Mutex::new(None)),
                member_request_probe: None,
            }),
            service.clone(),
            storage,
        );

        engine.refresh_team_key_cache().await.expect("refresh");

        assert!(
            repo.get(&test_scope(), "departed-team")
                .expect("read departed team")
                .is_none()
        );
        let membership = membership_repo
            .get(&test_scope(), "departed-team")
            .expect("read departed membership")
            .expect("departed membership retained");
        assert_eq!(TeamMembershipState::Departed, membership.state);
        assert_eq!("Departed", membership.team_name);
        assert_eq!(None, membership.role);
        assert!(
            !service
                .read()
                .expect("service lock")
                .is_team_unlocked("departed-team")
        );
    }

    #[tokio::test]
    async fn refresh_removes_team_when_membership_is_confirmed_absent() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, repo, membership_repo) = test_storage();
        repo.upsert(&TeamKeyCache {
            scope: test_scope(),
            team_id: "team-1".to_string(),
            team_name: "Platform".to_string(),
            key_version: 7,
            cached_key_version: Some(7),
            key_verification: Some("TEAMKEY2:cached".to_string()),
            encrypted_team_key: Some("encrypted".to_string()),
            last_verified_at: Some(123),
            updated_at: 200,
            role: Some("admin".to_string()),
        })
        .expect("seed membership");
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        service
            .write()
            .expect("service lock")
            .set_team_key("team-1", "runtime-key".to_string());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams: vec![team()],
                members: Vec::new(),
                aggregated_members: None,
                fail_member_requests: false,
                initialized_team: Arc::new(Mutex::new(None)),
                member_request_probe: None,
            }),
            service.clone(),
            storage,
        );

        engine.refresh_team_key_cache().await.expect("refresh");

        assert!(
            repo.get(&test_scope(), "team-1")
                .expect("read team")
                .is_none()
        );
        let membership = membership_repo
            .get(&test_scope(), "team-1")
            .expect("read membership")
            .expect("membership retained");
        assert_eq!(TeamMembershipState::Departed, membership.state);
        assert_eq!(None, membership.role);
        assert!(
            !service
                .read()
                .expect("service lock")
                .is_team_unlocked("team-1")
        );
    }

    #[tokio::test]
    async fn refresh_failure_marks_membership_unknown_without_clearing_key() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, repo, membership_repo) = test_storage();
        membership_repo
            .upsert(&TeamMembershipCache {
                scope: test_scope(),
                team_id: "team-1".to_string(),
                team_name: "Platform".to_string(),
                role: Some("admin".to_string()),
                state: TeamMembershipState::Active,
                last_seen_at: Some(123),
                updated_at: 200,
            })
            .expect("seed membership");
        repo.upsert(&TeamKeyCache {
            scope: test_scope(),
            team_id: "team-1".to_string(),
            team_name: "Platform".to_string(),
            key_version: 7,
            cached_key_version: Some(7),
            key_verification: Some("TEAMKEY2:cached".to_string()),
            encrypted_team_key: Some("encrypted".to_string()),
            last_verified_at: Some(123),
            updated_at: 200,
            role: Some("admin".to_string()),
        })
        .expect("seed key");
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        service
            .write()
            .expect("service lock")
            .set_team_key("team-1", "runtime-key".to_string());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams: vec![team()],
                members: Vec::new(),
                aggregated_members: None,
                fail_member_requests: true,
                initialized_team: Arc::new(Mutex::new(None)),
                member_request_probe: None,
            }),
            service.clone(),
            storage,
        );

        let refreshed = engine.refresh_team_key_cache().await.expect("refresh");
        let membership = membership_repo
            .get(&test_scope(), "team-1")
            .expect("read membership")
            .expect("membership retained");

        assert_eq!(0, refreshed);
        assert_eq!(TeamMembershipState::Unknown, membership.state);
        assert_eq!(None, membership.role);
        assert!(
            repo.get(&test_scope(), "team-1")
                .expect("read key")
                .is_some()
        );
        assert!(
            service
                .read()
                .expect("service lock")
                .is_team_unlocked("team-1")
        );
    }

    #[tokio::test]
    async fn save_or_initialize_team_key_initializes_missing_verification() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (storage, repo, _) = test_storage();
        repo.upsert(&TeamKeyCache {
            scope: test_scope(),
            team_id: "team-1".to_string(),
            team_name: "Platform".to_string(),
            key_version: 0,
            cached_key_version: None,
            key_verification: None,
            encrypted_team_key: None,
            last_verified_at: None,
            updated_at: 200,
            role: Some("owner".to_string()),
        })
        .expect("cache seed");
        let initialized_team = Arc::new(Mutex::new(None));
        let service = Arc::new(RwLock::new(CloudSyncService::new()));
        service
            .write()
            .expect("service lock")
            .set_logged_in("user-1".to_string());
        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient {
                teams: Vec::new(),
                members: Vec::new(),
                aggregated_members: None,
                fail_member_requests: false,
                initialized_team: initialized_team.clone(),
                member_request_probe: None,
            }),
            service.clone(),
            storage,
        );

        let status = engine
            .save_or_initialize_team_key_for_cached_team(
                "team-1",
                "team-secret-key",
                "personal-secret",
            )
            .await
            .unwrap();

        let initialized = initialized_team
            .lock()
            .expect("init lock")
            .clone()
            .expect("team initialized");
        let cache = repo
            .get(&test_scope(), "team-1")
            .expect("cache read")
            .expect("cache exists");
        assert_eq!(TeamKeyLoadStatus::Unlocked, status);
        assert_eq!(1, initialized.key_version);
        assert!(
            initialized
                .key_verification
                .as_deref()
                .unwrap()
                .starts_with("TEAMKEY2:")
        );
        assert!(cache.key_verification.is_some());
        assert!(cache.encrypted_team_key.is_some());
        assert!(
            service
                .read()
                .expect("service lock")
                .is_team_unlocked("team-1")
        );
    }
}
