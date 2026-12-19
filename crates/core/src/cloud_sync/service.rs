//! 云同步服务

use crate::cloud_sync::models::*;
use crate::cloud_sync::queue::{OperationQueue, SyncOperation};
use crate::crypto::{self, CryptoError};
use crate::storage::{ConnectionType, CredentialEntry, StoredConnection};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// 云同步错误类型
#[derive(Debug)]
pub enum SyncError {
    /// 未解锁（未输入主密钥）
    NotUnlocked,
    /// 主密钥错误
    InvalidMasterKey,
    /// 密钥版本不匹配
    KeyVersionMismatch,
    /// 云端主密钥已被其他设备更换，本机密钥已过期
    MasterKeyChangedOnCloud,
    /// 网络错误
    NetworkError(String),
    /// 加解密错误
    CryptoError(CryptoError),
    /// 数据格式错误
    DataFormatError(String),
    /// 单条载荷来自更新版本；调用方应警告并跳过该条，而非中断整轮。
    UnsupportedPayloadVersion { found: u32, supported: u32 },
    /// 存储错误
    StorageError(String),
    /// 未登录
    NotLoggedIn,
    /// 团队管理操作被服务端拒绝（文案已本地化，可直接展示）
    TeamAdmin(String),
}

impl SyncError {
    /// 是否意味着"本机主密钥已不是云端那一把"
    ///
    /// 既包括云端主动上报了更高的密钥版本（其他设备改过主密钥），也包括拉取
    /// 下来的密文用本机密钥解不开——本机密钥刚通过本地验证，所以后者只可能是
    /// 云端数据由另一把密钥加密。这两种情况都引导用户输入新的主密钥，而不是
    /// 让他怀疑自己输错了。
    pub fn is_master_key_mismatch(&self) -> bool {
        match self {
            SyncError::MasterKeyChangedOnCloud | SyncError::KeyVersionMismatch => true,
            SyncError::CryptoError(CryptoError::DecryptionFailed) => true,
            SyncError::CryptoError(CryptoError::NoPasswordSet)
            | SyncError::CryptoError(CryptoError::LoadVerificationFailed) => true,
            _ => false,
        }
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::NotUnlocked => write!(f, "请先输入主密钥解锁"),
            SyncError::InvalidMasterKey => write!(f, "主密钥错误"),
            SyncError::KeyVersionMismatch => write!(f, "密钥版本不匹配，请重新同步"),
            SyncError::MasterKeyChangedOnCloud => {
                write!(f, "云端主密钥已在其他设备上被修改，请输入新的主密钥")
            }
            SyncError::NetworkError(e) => write!(f, "网络错误: {}", e),
            SyncError::CryptoError(e) => write!(f, "加解密错误: {}", e),
            SyncError::DataFormatError(e) => write!(f, "数据格式错误: {}", e),
            SyncError::UnsupportedPayloadVersion { found, supported } => write!(
                f,
                "载荷格式版本过新: {found}（当前支持到 {supported}），已跳过该条"
            ),
            SyncError::StorageError(e) => write!(f, "存储错误: {}", e),
            SyncError::NotLoggedIn => write!(f, "请先登录云端账户"),
            SyncError::TeamAdmin(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<CryptoError> for SyncError {
    fn from(e: CryptoError) -> Self {
        SyncError::CryptoError(e)
    }
}

/// 获取当前时间戳（毫秒）
fn current_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 云同步服务
pub struct CloudSyncService {
    /// 主密钥（解锁后存储）
    master_key: Option<String>,
    /// 当前密钥版本
    key_version: u32,
    /// 是否已登录
    logged_in: bool,
    /// 用户 ID
    user_id: Option<String>,
    /// 同步状态缓存
    sync_states: HashMap<i64, SyncState>,
    /// 同步操作队列（按类型分组）
    operation_queues: HashMap<String, OperationQueue>,
    /// 团队密钥缓存：team_id -> team_key
    team_keys: HashMap<String, String>,
    /// 主密钥是否由调用方显式指定且应保持权威
    ///
    /// 应用内的共享服务不设置该标志，由同步引擎在每次同步前从本地 crypto
    /// 模块对齐；持有独立测试/迁移场景的密钥时置位，避免被进程级主密钥覆盖。
    master_key_pinned: bool,
}

impl CloudSyncService {
    /// 创建新的云同步服务
    pub fn new() -> Self {
        Self {
            master_key: None,
            key_version: 0,
            logged_in: false,
            user_id: None,
            sync_states: HashMap::new(),
            operation_queues: HashMap::new(),
            team_keys: HashMap::new(),
            master_key_pinned: false,
        }
    }

    /// 检查是否已解锁
    pub fn is_unlocked(&self) -> bool {
        self.master_key.is_some()
    }

    /// 检查是否已登录
    pub fn is_logged_in(&self) -> bool {
        self.logged_in
    }

    /// 获取当前密钥版本
    pub fn key_version(&self) -> u32 {
        self.key_version
    }

    /// 设置登录状态（由外部认证流程调用）
    pub fn set_logged_in(&mut self, user_id: String) {
        self.logged_in = true;
        self.user_id = Some(user_id);
    }

    /// 登出
    pub fn logout(&mut self) {
        self.logged_in = false;
        self.user_id = None;
        self.master_key = None;
        self.master_key_pinned = false;
        self.key_version = 0;
        self.sync_states.clear();
        self.operation_queues.clear();
        self.team_keys.clear();
    }

    pub fn take_operation_queue(&mut self, key: &str) -> OperationQueue {
        self.operation_queues.remove(key).unwrap_or_default()
    }

    pub fn store_operation_queue(&mut self, key: &str, queue: OperationQueue) {
        if queue.is_empty() {
            self.operation_queues.remove(key);
        } else {
            self.operation_queues.insert(key.to_string(), queue);
        }
    }

    pub fn enqueue_operations(
        &mut self,
        key: &str,
        operations: impl IntoIterator<Item = SyncOperation>,
    ) {
        let queue = self
            .operation_queues
            .entry(key.to_string())
            .or_insert_with(OperationQueue::new);
        queue.enqueue_all(operations);
    }

    /// 直接设置主密钥（不验证）
    ///
    /// 调用者显式声明该密钥为本服务实例的权威密钥：此后同步引擎不会再用
    /// 本地 crypto 模块的全局主密钥覆盖它。用于改主密钥后的迁移、测试等
    /// 场景；应用内的共享服务请交给引擎在同步前自动对齐。
    pub fn set_master_key_directly(&mut self, master_key: String) {
        self.master_key = Some(master_key);
        self.master_key_pinned = true;
        // key_version 保持默认或之前的值，实际同步时会从云端更新
    }

    /// 由同步引擎从本地 crypto 模块注入主密钥（不取得权威、不置位 pinned）
    pub fn set_master_key_from_local(&mut self, master_key: String) {
        self.master_key = Some(master_key);
    }

    /// 当前主密钥是否由调用方显式指定
    pub fn master_key_pinned(&self) -> bool {
        self.master_key_pinned
    }

    /// 服务内当前的主密钥是否与给定密钥一致
    ///
    /// 主密钥被修改后，持有旧密钥的同步服务必须被重新注入，否则会用旧密钥去
    /// 解已经换成新密文的云端数据。
    pub fn master_key_matches(&self, master_key: &str) -> bool {
        self.master_key.as_deref() == Some(master_key)
    }

    /// 解锁同步服务（验证主密钥）
    ///
    /// 需要先从云端获取 key_verification 数据进行验证
    pub fn unlock(
        &mut self,
        master_key: &str,
        cloud_config: &CloudUserConfig,
    ) -> Result<(), SyncError> {
        // 验证主密钥
        if !crypto::verify_master_key(master_key, &cloud_config.key_verification) {
            return Err(SyncError::InvalidMasterKey);
        }

        self.master_key = Some(master_key.to_string());
        self.key_version = cloud_config.key_version;
        Ok(())
    }

    /// 首次设置主密钥
    ///
    /// 返回需要上传到云端的配置数据
    pub fn setup_master_key(&mut self, master_key: &str) -> Result<CloudUserConfig, SyncError> {
        if !self.logged_in {
            return Err(SyncError::NotLoggedIn);
        }

        let verification = crypto::generate_key_verification(master_key);
        let user_id = self.user_id.clone().unwrap_or_default();

        let config = CloudUserConfig {
            user_id,
            key_verification: verification,
            key_version: 1,
            updated_at: current_timestamp(),
        };

        self.master_key = Some(master_key.to_string());
        self.key_version = 1;

        Ok(config)
    }

    /// 修改主密钥（重新加密所有云端同步数据）
    ///
    /// 返回新的用户配置和重新加密的同步数据列表
    pub fn change_master_key(
        &mut self,
        old_key: &str,
        new_key: &str,
        cloud_data_list: &[CloudSyncData],
    ) -> Result<(CloudUserConfig, Vec<CloudSyncData>), SyncError> {
        // 验证旧密钥
        if self.master_key.as_deref() != Some(old_key) {
            return Err(SyncError::InvalidMasterKey);
        }

        let new_version = self.key_version + 1;
        let mut re_encrypted_list = Vec::with_capacity(cloud_data_list.len());

        // 重新加密每条同步数据
        for data in cloud_data_list {
            let re_encrypted = self.re_encrypt_sync_data(data, old_key, new_key, new_version)?;
            re_encrypted_list.push(re_encrypted);
        }

        // 生成新的用户配置
        let new_verification = crypto::generate_key_verification(new_key);
        let user_id = self.user_id.clone().unwrap_or_default();

        let new_config = CloudUserConfig {
            user_id,
            key_verification: new_verification,
            key_version: new_version,
            updated_at: current_timestamp(),
        };

        // 更新本地状态
        self.master_key = Some(new_key.to_string());
        self.key_version = new_version;

        Ok((new_config, re_encrypted_list))
    }

    /// 获取同步状态
    pub fn get_sync_state(&self, connection_id: i64) -> Option<&SyncState> {
        self.sync_states.get(&connection_id)
    }

    /// 更新同步状态
    pub fn update_sync_state(&mut self, state: SyncState) {
        self.sync_states.insert(state.connection_id, state);
    }

    // ========================================================================
    // 团队密钥管理
    // ========================================================================

    /// 设置团队密钥
    pub fn set_team_key(&mut self, team_id: &str, team_key: String) {
        self.team_keys.insert(team_id.to_string(), team_key);
    }

    /// 获取团队密钥
    pub fn get_team_key(&self, team_id: &str) -> Option<&String> {
        self.team_keys.get(team_id)
    }

    /// 移除团队密钥
    pub fn remove_team_key(&mut self, team_id: &str) {
        self.team_keys.remove(team_id);
    }

    /// 检查团队密钥是否已解锁
    pub fn is_team_unlocked(&self, team_id: &str) -> bool {
        self.team_keys.contains_key(team_id)
    }

    /// 获取用户 ID
    pub fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    // ========================================================================
    // 统一 blob 加密/解密（新版 sync_data）
    // ========================================================================

    /// 选择加密密钥：个人数据用 master_key，团队数据用 team_key
    fn select_encrypt_key(&self, team_id: Option<&str>) -> Result<&str, SyncError> {
        match team_id {
            Some(tid) => self
                .team_keys
                .get(tid)
                .map(|s| s.as_str())
                .ok_or(SyncError::NotUnlocked),
            None => self.master_key.as_deref().ok_or(SyncError::NotUnlocked),
        }
    }

    /// 选择密钥版本
    fn select_key_version(&self, team_id: Option<&str>, teams: &[Team]) -> u32 {
        match team_id {
            Some(tid) => teams
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.key_version)
                .unwrap_or(1),
            None => self.key_version,
        }
    }

    /// 加密整体明文 JSON 为 blob
    pub fn encrypt_blob(
        &self,
        plaintext: &str,
        team_id: Option<&str>,
    ) -> Result<String, SyncError> {
        let key = self.select_encrypt_key(team_id)?;
        Ok(crypto::encrypt_with_key(plaintext, key))
    }

    /// 解密整体 blob 为明文 JSON
    pub fn decrypt_blob(
        &self,
        encrypted: &str,
        team_id: Option<&str>,
    ) -> Result<String, SyncError> {
        let key = self.select_encrypt_key(team_id)?;
        crypto::decrypt_with_key(encrypted, key).map_err(SyncError::CryptoError)
    }

    /// 计算明文数据的 SHA-256 校验和
    pub fn calculate_blob_checksum(plaintext: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(plaintext.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// 准备上传连接到 sync_data（整体 blob 加密）
    pub fn prepare_sync_data_upload(
        &self,
        conn: &StoredConnection,
        team_id: Option<&str>,
        teams: &[Team],
    ) -> Result<CloudSyncData, SyncError> {
        self.prepare_sync_data_upload_with_workspace_cloud_id(conn, team_id, teams, None)
    }

    /// 准备上传连接到 sync_data，并携带关联工作空间的云端 ID。
    pub fn prepare_sync_data_upload_with_workspace_cloud_id(
        &self,
        conn: &StoredConnection,
        team_id: Option<&str>,
        teams: &[Team],
        workspace_cloud_id: Option<String>,
    ) -> Result<CloudSyncData, SyncError> {
        let plain_data = ConnectionPlainData {
            name: conn.name.clone(),
            connection_type: conn.connection_type.to_string(),
            workspace_cloud_id,
            selected_databases: conn.selected_databases.clone(),
            remark: conn.remark.clone(),
            params: serde_json::from_str(&conn.params_for_storage())
                .unwrap_or(Value::Object(serde_json::Map::new())),
            owner_id: conn.owner_id.clone(),
            preferred_open_mode: conn.preferred_open_mode,
            ai_access_level: conn.ai_access_level,
        };

        let plaintext = serde_json::to_string(&plain_data)
            .map_err(|e| SyncError::DataFormatError(e.to_string()))?;

        let checksum = Self::calculate_blob_checksum(&plaintext);
        let encrypted_data = self.encrypt_blob(&plaintext, team_id)?;
        let key_version = self.select_key_version(team_id, teams);

        Ok(CloudSyncData {
            id: uuid::Uuid::new_v4().to_string(),
            owner_id: self.user_id.clone().unwrap_or_default(),
            team_id: team_id.map(|s| s.to_string()),
            data_type: data_type::CONNECTION.to_string(),
            encrypted_data,
            key_version,
            checksum,
            version: 1,
            updated_at: current_timestamp(),
            deleted_at: None,
        })
    }

    /// 准备上传工作空间到 sync_data（整体 blob 加密）
    ///
    /// `parent_link` 为父分组的云端引用，调用方负责把本地 `parent_id`
    /// 解析成云端 ID（用 `WorkspaceParentLink::for_upload`）；父分组尚未
    /// 取得云端 ID 时会得到 [`WorkspaceParentLink::Unknown`]，载荷按旧格式
    /// 上报，目标设备据此保留本地层级并且不做误删。
    pub fn prepare_workspace_sync_data_upload(
        &self,
        ws: &crate::storage::Workspace,
        parent_link: WorkspaceParentLink,
        team_id: Option<&str>,
        teams: &[Team],
    ) -> Result<CloudSyncData, SyncError> {
        let plain_data = WorkspacePlainData {
            format_version: parent_link.payload_format_version(),
            name: ws.name.clone(),
            color: ws.color.clone(),
            icon: ws.icon.clone(),
            sort_order: ws.sort_order,
            parent_cloud_id: parent_link.cloud_id().map(str::to_string),
        };

        let plaintext = serde_json::to_string(&plain_data)
            .map_err(|e| SyncError::DataFormatError(e.to_string()))?;

        let checksum = Self::calculate_blob_checksum(&plaintext);
        let encrypted_data = self.encrypt_blob(&plaintext, team_id)?;
        let key_version = self.select_key_version(team_id, teams);

        Ok(CloudSyncData {
            id: uuid::Uuid::new_v4().to_string(),
            owner_id: self.user_id.clone().unwrap_or_default(),
            team_id: team_id.map(|s| s.to_string()),
            data_type: data_type::WORKSPACE.to_string(),
            encrypted_data,
            key_version,
            checksum,
            version: 1,
            updated_at: current_timestamp(),
            deleted_at: None,
        })
    }

    /// 准备上传个人钥匙串条目。
    ///
    /// 密码、已导入的私钥内容和私钥口令会包含在整体加密 blob 中；
    /// 本机私钥路径永不进入同步载荷。
    pub fn prepare_credential_sync_data_upload(
        &self,
        credential: &CredentialEntry,
    ) -> Result<CloudSyncData, SyncError> {
        if credential.team_id.is_some() {
            return Err(SyncError::DataFormatError(
                "personal credential sync does not support team credentials".to_string(),
            ));
        }

        let plain_data = CredentialPlainData {
            format_version: 2,
            name: credential.name.clone(),
            username: credential.username.clone(),
            password: credential.password.clone(),
            private_key_content: credential.private_key_content.clone(),
            passphrase: credential.passphrase.clone(),
            ssh_expect: credential.ssh_expect.clone(),
            owner_id: credential.owner_id.clone(),
            forward_to_agent: credential.forward_to_agent,
        };
        let plaintext = serde_json::to_string(&plain_data)
            .map_err(|error| SyncError::DataFormatError(error.to_string()))?;
        let checksum = Self::calculate_blob_checksum(&plaintext);
        let encrypted_data = self.encrypt_blob(&plaintext, None)?;

        Ok(CloudSyncData {
            id: uuid::Uuid::new_v4().to_string(),
            owner_id: self.user_id.clone().unwrap_or_default(),
            team_id: None,
            data_type: data_type::CREDENTIAL.to_string(),
            encrypted_data,
            key_version: self.key_version,
            checksum,
            version: 1,
            updated_at: current_timestamp(),
            deleted_at: None,
        })
    }

    /// 解密 sync_data 中的连接数据
    pub fn decrypt_sync_data_connection(
        &self,
        cloud_data: &CloudSyncData,
    ) -> Result<StoredConnection, SyncError> {
        self.decrypt_sync_data_connection_with_workspace_cloud_id(cloud_data)
            .map(|(conn, _)| conn)
    }

    pub fn decrypt_sync_data_connection_with_workspace_cloud_id(
        &self,
        cloud_data: &CloudSyncData,
    ) -> Result<(StoredConnection, Option<String>), SyncError> {
        let plaintext =
            self.decrypt_blob(&cloud_data.encrypted_data, cloud_data.team_id.as_deref())?;
        let plain_data: ConnectionPlainData = serde_json::from_str(&plaintext)
            .map_err(|e| SyncError::DataFormatError(e.to_string()))?;

        let connection_type = ConnectionType::from_str(&plain_data.connection_type);
        let params = serde_json::to_string(&plain_data.params).unwrap_or_else(|_| "{}".to_string());

        let workspace_cloud_id = plain_data.workspace_cloud_id.clone();

        Ok((
            StoredConnection {
                id: None,
                credential_revision: None,
                name: plain_data.name,
                connection_type,
                workspace_id: None, // 由调用者根据 workspace_cloud_id 解析
                params,
                selected_databases: plain_data.selected_databases,
                remark: plain_data.remark,
                sync_enabled: true,
                cloud_id: Some(cloud_data.id.clone()),
                last_synced_at: Some(cloud_data.updated_at),
                last_used_at: None,
                sort_order: None,
                created_at: None,
                updated_at: None,
                team_id: cloud_data.team_id.clone(),
                owner_id: plain_data.owner_id,
                preferred_open_mode: plain_data.preferred_open_mode,
                ai_access_level: plain_data.ai_access_level,
            },
            workspace_cloud_id,
        ))
    }

    /// 解密 sync_data 中的工作空间数据
    pub fn decrypt_sync_data_workspace(
        &self,
        cloud_data: &CloudSyncData,
    ) -> Result<crate::storage::Workspace, SyncError> {
        self.decrypt_sync_data_workspace_with_parent_link(cloud_data)
            .map(|(workspace, _)| workspace)
    }

    /// 解密 sync_data 中的工作空间数据，并返回其父分组关系
    ///
    /// 返回的 `Workspace.parent_id` 始终为 `None`：本地父分组 ID 必须由调用方
    /// 根据 `WorkspaceParentLink` 在目标设备上重新解析。
    pub fn decrypt_sync_data_workspace_with_parent_link(
        &self,
        cloud_data: &CloudSyncData,
    ) -> Result<(crate::storage::Workspace, WorkspaceParentLink), SyncError> {
        let plaintext =
            self.decrypt_blob(&cloud_data.encrypted_data, cloud_data.team_id.as_deref())?;
        let plain_data: WorkspacePlainData = serde_json::from_str(&plaintext)
            .map_err(|e| SyncError::DataFormatError(e.to_string()))?;

        let parent_link = WorkspaceParentLink::from_payload(
            plain_data.format_version,
            plain_data.parent_cloud_id.clone(),
        );

        Ok((
            crate::storage::Workspace {
                id: None,
                name: plain_data.name,
                color: plain_data.color,
                icon: plain_data.icon,
                parent_id: None,
                created_at: None,
                updated_at: Some(cloud_data.updated_at / 1000),
                cloud_id: Some(cloud_data.id.clone()),
                last_synced_at: Some(cloud_data.updated_at / 1000),
                sort_order: plain_data.sort_order,
                sidebar_collapsed: false,
            },
            parent_link,
        ))
    }

    /// 解密个人钥匙串同步记录。
    pub fn decrypt_sync_data_credential(
        &self,
        cloud_data: &CloudSyncData,
    ) -> Result<CredentialEntry, SyncError> {
        if cloud_data.data_type != data_type::CREDENTIAL {
            return Err(SyncError::DataFormatError(format!(
                "expected credential data, got {}",
                cloud_data.data_type
            )));
        }
        if cloud_data.team_id.is_some() {
            return Err(SyncError::DataFormatError(
                "personal credential sync data must not have a team".to_string(),
            ));
        }

        let plaintext = self.decrypt_blob(&cloud_data.encrypted_data, None)?;
        let checksum = Self::calculate_blob_checksum(&plaintext);
        if checksum != cloud_data.checksum {
            return Err(SyncError::DataFormatError(
                "credential checksum mismatch".to_string(),
            ));
        }
        let plain_data: CredentialPlainData = serde_json::from_str(&plaintext)
            .map_err(|error| SyncError::DataFormatError(error.to_string()))?;
        if !matches!(plain_data.format_version, 1 | 2) {
            return Err(SyncError::DataFormatError(format!(
                "unsupported credential format version {}",
                plain_data.format_version
            )));
        }
        let synced_at = cloud_data.updated_at / 1000;

        Ok(CredentialEntry {
            id: None,
            name: plain_data.name,
            username: plain_data.username,
            password: plain_data.password,
            private_key_path: None,
            private_key_content: plain_data.private_key_content,
            passphrase: plain_data.passphrase,
            ssh_expect: plain_data.ssh_expect,
            sync_enabled: true,
            cloud_id: Some(cloud_data.id.clone()),
            last_synced_at: Some(synced_at),
            team_id: None,
            owner_id: plain_data.owner_id,
            created_at: None,
            updated_at: Some(synced_at),
            forward_to_agent: plain_data.forward_to_agent,
        })
    }

    /// 重新加密同步数据（密钥轮换时使用）
    pub fn re_encrypt_sync_data(
        &self,
        cloud_data: &CloudSyncData,
        old_key: &str,
        new_key: &str,
        new_key_version: u32,
    ) -> Result<CloudSyncData, SyncError> {
        let plaintext = crypto::decrypt_with_key(&cloud_data.encrypted_data, old_key)
            .map_err(SyncError::CryptoError)?;
        let encrypted_data = crypto::encrypt_with_key(&plaintext, new_key);

        Ok(CloudSyncData {
            id: cloud_data.id.clone(),
            owner_id: cloud_data.owner_id.clone(),
            team_id: cloud_data.team_id.clone(),
            data_type: cloud_data.data_type.clone(),
            encrypted_data,
            key_version: new_key_version,
            checksum: cloud_data.checksum.clone(),
            version: cloud_data.version,
            updated_at: current_timestamp(),
            deleted_at: cloud_data.deleted_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tool_runtime::AiAccessLevel;

    fn ai_access_connection(level: AiAccessLevel) -> StoredConnection {
        StoredConnection {
            ai_access_level: level,
            id: Some(1),
            credential_revision: Some(1),
            name: "prod".to_string(),
            connection_type: ConnectionType::Database,
            params: r#"{"host":"localhost","port":5432}"#.to_string(),
            workspace_id: None,
            selected_databases: None,
            remark: None,
            sync_enabled: true,
            cloud_id: None,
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

    #[test]
    fn connection_sync_payload_carries_ai_access_level() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());

        let cloud_data = service
            .prepare_sync_data_upload(&ai_access_connection(AiAccessLevel::Denied), None, &[])
            .unwrap();
        let plaintext = service
            .decrypt_blob(&cloud_data.encrypted_data, None)
            .unwrap();
        // 载荷必须带级别，否则换设备/换客户端后策略会丢。
        assert!(
            plaintext.contains(r#""ai_access_level":"denied""#),
            "payload should carry the level: {plaintext}"
        );

        let (decrypted, _) = service
            .decrypt_sync_data_connection_with_workspace_cloud_id(&cloud_data)
            .unwrap();
        assert_eq!(AiAccessLevel::Denied, decrypted.ai_access_level);
    }

    #[test]
    fn connection_sync_payload_defaults_missing_ai_access_level_to_allowed() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());

        // 老客户端上传的载荷没有该字段：必须按默认「允许」解析，而不是报错。
        let legacy_plain = r#"{"id":1,"name":"prod","connection_type":"Database","params":"{}"}"#;
        let data = service.encrypt_blob(legacy_plain, None).unwrap();
        let cloud_data = CloudSyncData {
            id: "cloud-1".to_string(),
            owner_id: "user-1".to_string(),
            team_id: None,
            data_type: data_type::CONNECTION.to_string(),
            encrypted_data: data,
            key_version: 1,
            checksum: String::new(),
            version: 1,
            updated_at: 1,
            deleted_at: None,
        };
        let (decrypted, _) = service
            .decrypt_sync_data_connection_with_workspace_cloud_id(&cloud_data)
            .unwrap();
        assert_eq!(AiAccessLevel::Allowed, decrypted.ai_access_level);
    }

    #[test]
    fn test_blob_encrypt_decrypt() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());

        let plaintext = r#"{"name":"test","params":{"host":"localhost","password":"secret"}}"#;
        let encrypted = service.encrypt_blob(plaintext, None).unwrap();
        assert!(encrypted.starts_with("ENC:"));

        let decrypted = service.decrypt_blob(&encrypted, None).unwrap();
        assert_eq!(plaintext, decrypted);
    }

    #[test]
    fn test_team_key_management() {
        let mut service = CloudSyncService::new();
        assert!(!service.is_team_unlocked("team-1"));

        service.set_team_key("team-1", "team_key_123".to_string());
        assert!(service.is_team_unlocked("team-1"));
        assert_eq!(service.get_team_key("team-1").unwrap(), "team_key_123");

        service.remove_team_key("team-1");
        assert!(!service.is_team_unlocked("team-1"));
    }

    #[test]
    fn test_blob_checksum() {
        let data = r#"{"name":"test","host":"localhost"}"#;
        let checksum1 = CloudSyncService::calculate_blob_checksum(data);
        let checksum2 = CloudSyncService::calculate_blob_checksum(data);
        assert_eq!(checksum1, checksum2);

        let different_data = r#"{"name":"test","host":"127.0.0.1"}"#;
        let checksum3 = CloudSyncService::calculate_blob_checksum(different_data);
        assert_ne!(checksum1, checksum3);
    }

    #[test]
    fn test_team_blob_encrypt_decrypt() {
        let mut service = CloudSyncService::new();
        service.set_team_key("team-1", "team_secret_key".to_string());

        let plaintext = r#"{"name":"team connection"}"#;
        let encrypted = service.encrypt_blob(plaintext, Some("team-1")).unwrap();
        let decrypted = service.decrypt_blob(&encrypted, Some("team-1")).unwrap();
        assert_eq!(plaintext, decrypted);
    }

    #[test]
    fn connection_sync_data_preserves_workspace_cloud_id() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());

        let conn = StoredConnection {
            ai_access_level: Default::default(),
            id: Some(1),
            credential_revision: Some(1),
            name: "db".to_string(),
            connection_type: ConnectionType::Database,
            params: r#"{"host":"localhost","port":5432}"#.to_string(),
            workspace_id: Some(7),
            selected_databases: None,
            remark: None,
            sync_enabled: true,
            cloud_id: None,
            last_synced_at: None,
            last_used_at: None,
            sort_order: None,
            created_at: None,
            updated_at: None,
            team_id: None,
            owner_id: None,
            preferred_open_mode: None,
        };

        let cloud_data = service
            .prepare_sync_data_upload_with_workspace_cloud_id(
                &conn,
                None,
                &[],
                Some("workspace-cloud-1".to_string()),
            )
            .unwrap();
        let (decrypted, workspace_cloud_id) = service
            .decrypt_sync_data_connection_with_workspace_cloud_id(&cloud_data)
            .unwrap();

        assert_eq!(Some("workspace-cloud-1".to_string()), workspace_cloud_id);
        assert_eq!("db", decrypted.name);
        assert_eq!(None, decrypted.workspace_id);
    }

    #[test]
    fn workspace_sync_data_preserves_sort_order() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());
        let mut workspace = crate::storage::Workspace::new("backend".to_string());
        workspace.sort_order = Some(7);

        let cloud_data = service
            .prepare_workspace_sync_data_upload(&workspace, WorkspaceParentLink::Root, None, &[])
            .unwrap();
        let plaintext = service
            .decrypt_blob(&cloud_data.encrypted_data, None)
            .unwrap();
        let plain_data: WorkspacePlainData = serde_json::from_str(&plaintext).unwrap();
        let decrypted = service.decrypt_sync_data_workspace(&cloud_data).unwrap();

        assert_eq!(Some(7), plain_data.sort_order);
        assert_eq!(Some(7), decrypted.sort_order);
    }

    #[test]
    fn workspace_sync_data_roundtrips_parent_cloud_id() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());
        let workspace = crate::storage::Workspace::new("backend".to_string());

        let cloud_data = service
            .prepare_workspace_sync_data_upload(
                &workspace,
                WorkspaceParentLink::Cloud("parent-cloud-1".to_string()),
                None,
                &[],
            )
            .unwrap();
        let plaintext = service
            .decrypt_blob(&cloud_data.encrypted_data, None)
            .unwrap();
        let plain_data: WorkspacePlainData = serde_json::from_str(&plaintext).unwrap();
        let (decrypted, link) = service
            .decrypt_sync_data_workspace_with_parent_link(&cloud_data)
            .unwrap();

        assert_eq!(WORKSPACE_PAYLOAD_FORMAT_VERSION, plain_data.format_version);
        assert_eq!(
            Some("parent-cloud-1".to_string()),
            plain_data.parent_cloud_id
        );
        assert_eq!("backend", decrypted.name);
        assert_eq!(
            WorkspaceParentLink::Cloud("parent-cloud-1".to_string()),
            link
        );
    }

    #[test]
    fn workspace_sync_data_marks_uploaded_root_group_as_root() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());
        let workspace = crate::storage::Workspace::new("root".to_string());

        let cloud_data = service
            .prepare_workspace_sync_data_upload(&workspace, WorkspaceParentLink::Root, None, &[])
            .unwrap();
        let (_, link) = service
            .decrypt_sync_data_workspace_with_parent_link(&cloud_data)
            .unwrap();

        assert_eq!(WorkspaceParentLink::Root, link);
    }

    #[test]
    fn workspace_sync_data_reports_unknown_hierarchy_when_parent_has_no_cloud_id() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());
        let workspace = crate::storage::Workspace::new("child".to_string());
        let parent_link = WorkspaceParentLink::for_upload(Some(3), None);

        let cloud_data = service
            .prepare_workspace_sync_data_upload(&workspace, parent_link, None, &[])
            .unwrap();
        let plaintext = service
            .decrypt_blob(&cloud_data.encrypted_data, None)
            .unwrap();
        let plain_data: WorkspacePlainData = serde_json::from_str(&plaintext).unwrap();
        let (_, link) = service
            .decrypt_sync_data_workspace_with_parent_link(&cloud_data)
            .unwrap();

        // 父分组云端 ID 未知时不能谎称根分组，否则目标设备会永久丢失层级。
        assert_eq!(0, plain_data.format_version);
        assert_eq!(None, plain_data.parent_cloud_id);
        assert_eq!(WorkspaceParentLink::Unknown, link);
    }

    #[test]
    fn workspace_sync_data_accepts_legacy_payload_without_sort_order() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("test_blob_key".to_string());
        let encrypted_data = service
            .encrypt_blob(r#"{"name":"legacy","color":null,"icon":null}"#, None)
            .unwrap();
        let cloud_data = CloudSyncData {
            id: "workspace-cloud-legacy".to_string(),
            owner_id: "owner".to_string(),
            team_id: None,
            data_type: data_type::WORKSPACE.to_string(),
            encrypted_data,
            key_version: 1,
            checksum: String::new(),
            version: 1,
            updated_at: current_timestamp(),
            deleted_at: None,
        };

        let decrypted = service.decrypt_sync_data_workspace(&cloud_data).unwrap();
        let (_, link) = service
            .decrypt_sync_data_workspace_with_parent_link(&cloud_data)
            .unwrap();

        assert_eq!("legacy", decrypted.name);
        assert_eq!(None, decrypted.sort_order);
        // 旧载荷没有层级信息，应用时必须保留本地已有的父子关系。
        assert_eq!(WorkspaceParentLink::Unknown, link);
    }

    #[test]
    fn credential_sync_data_roundtrips_secrets_without_local_private_key_path() {
        let mut service = CloudSyncService::new();
        service.set_logged_in("personal-user".to_string());
        service.set_master_key_directly("credential-sync-test-key".to_string());
        let mut credential = CredentialEntry::new("production");
        credential.username = Some("deploy".to_string());
        credential.password = Some("credential-password-unique".to_string());
        credential.private_key_path = Some("/private/local-only/id_ed25519".to_string());
        credential.private_key_content = Some("credential-private-key-unique".to_string());
        credential.passphrase = Some("credential-passphrase-unique".to_string());
        credential.sync_enabled = true;
        credential.owner_id = Some("personal-user".to_string());

        let record = service
            .prepare_credential_sync_data_upload(&credential)
            .expect("credential prepares");
        let serialized = serde_json::to_string(&record).expect("record serializes");
        let plaintext = service
            .decrypt_blob(&record.encrypted_data, None)
            .expect("credential blob decrypts");
        let plaintext_value: Value =
            serde_json::from_str(&plaintext).expect("credential plaintext parses");
        let decrypted = service
            .decrypt_sync_data_credential(&record)
            .expect("credential record decrypts");

        assert_eq!(data_type::CREDENTIAL, record.data_type);
        assert_eq!("personal-user", record.owner_id);
        assert_eq!("production", decrypted.name);
        assert_eq!(Some("deploy".to_string()), decrypted.username);
        assert_eq!(
            Some("credential-password-unique".to_string()),
            decrypted.password
        );
        assert_eq!(
            Some("credential-private-key-unique".to_string()),
            decrypted.private_key_content
        );
        assert_eq!(
            Some("credential-passphrase-unique".to_string()),
            decrypted.passphrase
        );
        assert_eq!(None, decrypted.private_key_path);
        assert!(plaintext_value.get("private_key_path").is_none());
        for secret in [
            "credential-password-unique",
            "credential-private-key-unique",
            "credential-passphrase-unique",
            "/private/local-only/id_ed25519",
        ] {
            assert!(!serialized.contains(secret));
        }
    }

    #[test]
    fn credential_sync_data_rejects_wrong_type_team_and_checksum_tampering() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("credential-sync-test-key".to_string());
        let credential = CredentialEntry::new("production");
        let record = service
            .prepare_credential_sync_data_upload(&credential)
            .expect("credential prepares");

        let mut wrong_type = record.clone();
        wrong_type.data_type = data_type::CONNECTION.to_string();
        assert!(matches!(
            service.decrypt_sync_data_credential(&wrong_type),
            Err(SyncError::DataFormatError(message))
                if message.contains("expected credential data")
        ));

        let mut team_record = record.clone();
        team_record.team_id = Some("team-1".to_string());
        assert!(matches!(
            service.decrypt_sync_data_credential(&team_record),
            Err(SyncError::DataFormatError(message))
                if message.contains("must not have a team")
        ));

        let mut tampered_checksum = record;
        tampered_checksum.checksum = "not-the-plaintext-checksum".to_string();
        assert!(matches!(
            service.decrypt_sync_data_credential(&tampered_checksum),
            Err(SyncError::DataFormatError(message))
                if message.contains("checksum mismatch")
        ));
    }

    #[test]
    fn credential_sync_data_rejects_unknown_format_and_team_uploads() {
        let mut service = CloudSyncService::new();
        service.set_master_key_directly("credential-sync-test-key".to_string());
        let credential = CredentialEntry::new("production");
        let mut record = service
            .prepare_credential_sync_data_upload(&credential)
            .expect("credential prepares");
        let plaintext = service
            .decrypt_blob(&record.encrypted_data, None)
            .expect("credential blob decrypts");
        let mut plaintext_value: Value =
            serde_json::from_str(&plaintext).expect("credential plaintext parses");
        plaintext_value["format_version"] = Value::from(3);
        let unsupported_plaintext =
            serde_json::to_string(&plaintext_value).expect("credential plaintext serializes");
        record.checksum = CloudSyncService::calculate_blob_checksum(&unsupported_plaintext);
        record.encrypted_data = service
            .encrypt_blob(&unsupported_plaintext, None)
            .expect("credential blob encrypts");

        assert!(matches!(
            service.decrypt_sync_data_credential(&record),
            Err(SyncError::DataFormatError(message))
                if message.contains("unsupported credential format version 3")
        ));

        let mut team_credential = CredentialEntry::new("team production");
        team_credential.team_id = Some("team-1".to_string());
        assert!(matches!(
            service.prepare_credential_sync_data_upload(&team_credential),
            Err(SyncError::DataFormatError(message))
                if message.contains("does not support team credentials")
        ));
    }

    #[test]
    fn credential_sync_data_requires_unlocked_personal_master_key() {
        let service = CloudSyncService::new();
        let credential = CredentialEntry::new("production");

        assert!(matches!(
            service.prepare_credential_sync_data_upload(&credential),
            Err(SyncError::NotUnlocked)
        ));
    }
}
