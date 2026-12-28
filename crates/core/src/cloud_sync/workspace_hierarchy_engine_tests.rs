//! 工作空间层级同步的引擎级端到端测试
//!
//! 与单元测试不同，这里走完整链路：`list_local`（祖先优先）→ 同步计划 →
//! 操作队列 → 上传 / 下载 → 收尾对齐，即 `generic_sync` 的真实执行路径。
//!
//! 场景对齐 issue #356：在另一台设备上同步后，递归创建的分组必须仍是嵌套的。

use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use llm_connector::ChatRequest;

use crate::cloud_sync::client::{
    AuthResponse, CloudApiClient, CloudApiError, OAuthResponse, UserInfo,
};
use crate::cloud_sync::connection_sync::WorkspaceUploadLink;
use crate::cloud_sync::models::{
    CloudSyncData, CloudUserConfig, SyncResult, Team, TeamMember, TeamMemberWithEmail, TeamRole,
    WorkspaceParentLink, data_type,
};
use crate::cloud_sync::{CloudSyncService, SyncEngine};
use crate::llm::ChatStream;
use crate::storage::connection::SqliteConnection;
use crate::storage::migration::run_migrations;
use crate::storage::traits::Repository;
use crate::storage::{
    ConnectionRepository, ConnectionType, CredentialRepository, PendingCloudDeletionRepository,
    StorageManager, StoredConnection, TeamKeyCacheRepository, TeamMembershipCacheRepository,
    Workspace, WorkspaceRepository,
};

const TEST_MASTER_KEY: &str = "workspace-hierarchy-engine-test-master-key";
const TEST_USER_ID: &str = "user-1";

/// 假云端：内存里存一份 sync_data，模拟多设备共享同一份云端数据
#[derive(Default)]
struct FakeCloudStore {
    records: Mutex<Vec<CloudSyncData>>,
}

impl FakeCloudStore {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn records_of_type(&self, data_type: &str) -> Vec<CloudSyncData> {
        self.records
            .lock()
            .expect("cloud store lock")
            .iter()
            .filter(|record| record.data_type == data_type)
            .cloned()
            .collect()
    }

    fn upsert(&self, record: &CloudSyncData) {
        let mut records = self.records.lock().expect("cloud store lock");
        match records.iter_mut().find(|existing| existing.id == record.id) {
            Some(existing) => *existing = record.clone(),
            None => records.push(record.clone()),
        }
    }

    fn remove(&self, id: &str) {
        self.records
            .lock()
            .expect("cloud store lock")
            .retain(|record| record.id != id);
    }

    fn record(&self, id: &str) -> CloudSyncData {
        self.records
            .lock()
            .expect("cloud store lock")
            .iter()
            .find(|record| record.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("cloud record {id} not found"))
    }
}

struct FakeCloudClient {
    store: Arc<FakeCloudStore>,
}

fn not_used() -> CloudApiError {
    CloudApiError::Unknown("not used".to_string())
}

#[async_trait]
impl CloudApiClient for FakeCloudClient {
    fn environment_id(&self) -> &str {
        "test-environment"
    }

    async fn sign_in_with_password(
        &self,
        _email: &str,
        _password: &str,
    ) -> Result<AuthResponse, CloudApiError> {
        Err(not_used())
    }

    async fn sign_in_with_oauth(
        &self,
        _provider: &str,
        _redirect_url: &str,
    ) -> Result<OAuthResponse, CloudApiError> {
        Err(not_used())
    }

    async fn sign_up(&self, _email: &str, _password: &str) -> Result<AuthResponse, CloudApiError> {
        Err(not_used())
    }

    async fn sign_out(&self) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn get_current_user(&self) -> Result<Option<UserInfo>, CloudApiError> {
        Err(not_used())
    }

    async fn refresh_token(&self, _refresh_token: &str) -> Result<AuthResponse, CloudApiError> {
        Err(not_used())
    }

    async fn sign_in_with_otp(&self, _email: &str) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn verify_otp(&self, _email: &str, _token: &str) -> Result<AuthResponse, CloudApiError> {
        Err(not_used())
    }

    async fn get_user_config(&self) -> Result<Option<CloudUserConfig>, CloudApiError> {
        Err(not_used())
    }

    async fn save_user_config(&self, _config: &CloudUserConfig) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn get_subscription(
        &self,
    ) -> Result<Option<crate::license::SubscriptionInfo>, CloudApiError> {
        Err(not_used())
    }

    async fn list_models(&self) -> Result<Vec<String>, CloudApiError> {
        Err(not_used())
    }

    async fn list_sync_data(
        &self,
        data_type: Option<&str>,
        team_id: Option<&str>,
        _since: Option<i64>,
    ) -> Result<Vec<CloudSyncData>, CloudApiError> {
        let records = self
            .records_locked()
            .iter()
            .filter(|record| data_type.is_none_or(|kind| record.data_type == kind))
            .filter(|record| record.team_id.as_deref() == team_id)
            .cloned()
            .collect();
        Ok(records)
    }

    async fn create_sync_data(&self, data: &CloudSyncData) -> Result<CloudSyncData, CloudApiError> {
        self.store.upsert(data);
        Ok(data.clone())
    }

    async fn update_sync_data(&self, data: &CloudSyncData) -> Result<CloudSyncData, CloudApiError> {
        self.store.upsert(data);
        Ok(data.clone())
    }

    async fn delete_sync_data(&self, id: &str) -> Result<(), CloudApiError> {
        self.store.remove(id);
        Ok(())
    }

    async fn list_teams(&self) -> Result<Vec<Team>, CloudApiError> {
        Ok(Vec::new())
    }

    async fn list_team_members(&self, _team_id: &str) -> Result<Vec<TeamMember>, CloudApiError> {
        Ok(Vec::new())
    }

    async fn list_current_user_team_members(&self) -> Result<Vec<TeamMember>, CloudApiError> {
        Ok(Vec::new())
    }

    async fn create_team_with_owner(
        &self,
        _name: &str,
        _description: Option<&str>,
    ) -> Result<String, CloudApiError> {
        Err(not_used())
    }

    async fn update_team_profile(
        &self,
        _team_id: &str,
        _name: &str,
        _description: Option<&str>,
    ) -> Result<Team, CloudApiError> {
        Err(not_used())
    }

    async fn add_team_member_by_email(
        &self,
        _team_id: &str,
        _email: &str,
        _role: TeamRole,
    ) -> Result<String, CloudApiError> {
        Err(not_used())
    }

    async fn list_team_members_with_email(
        &self,
        _team_id: &str,
    ) -> Result<Vec<TeamMemberWithEmail>, CloudApiError> {
        Err(not_used())
    }

    async fn set_team_member_role(
        &self,
        _team_id: &str,
        _member_id: &str,
        _role: TeamRole,
    ) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn remove_team_member(
        &self,
        _team_id: &str,
        _member_id: &str,
    ) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn leave_team(&self, _team_id: &str) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn initialize_team_key(&self, _team: &Team) -> Result<Team, CloudApiError> {
        Err(not_used())
    }

    async fn rotate_team_key(
        &self,
        _team: &Team,
        _records: &[CloudSyncData],
    ) -> Result<(), CloudApiError> {
        Err(not_used())
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<String, CloudApiError> {
        Err(not_used())
    }

    async fn chat_stream(&self, _request: &ChatRequest) -> Result<ChatStream, CloudApiError> {
        Err(not_used())
    }
}

impl FakeCloudClient {
    fn records_locked(&self) -> Vec<CloudSyncData> {
        self.store.records.lock().expect("cloud store lock").clone()
    }
}

/// 一台设备：独立本地库 + 独立同步引擎，共享同一份假云端数据
struct Device {
    _temp: tempfile::TempDir,
    engine: SyncEngine,
    workspaces: WorkspaceRepository,
    connections: ConnectionRepository,
    service: Arc<RwLock<CloudSyncService>>,
}

impl Device {
    fn new(store: Arc<FakeCloudStore>) -> Self {
        let temp = tempfile::tempdir().expect("temp directory");
        let connection =
            SqliteConnection::open(temp.path().join("device.db")).expect("open sqlite");
        connection
            .with_connection(run_migrations)
            .expect("migrations run");

        let storage = StorageManager::new_with_connection(connection.clone());
        let workspaces = WorkspaceRepository::new(connection.clone());
        storage.register(workspaces.clone());
        let connections = ConnectionRepository::new(connection.clone());
        storage.register(connections.clone());
        storage.register(CredentialRepository::new(connection.clone()));
        storage.register(PendingCloudDeletionRepository::new(connection.clone()));
        storage.register(TeamKeyCacheRepository::new(connection.clone()));
        storage.register(TeamMembershipCacheRepository::new(connection));

        let mut service = CloudSyncService::new();
        service.set_logged_in(TEST_USER_ID.to_string());
        service.set_master_key_directly(TEST_MASTER_KEY.to_string());
        let service = Arc::new(RwLock::new(service));

        let engine = SyncEngine::new(
            Arc::new(FakeCloudClient { store }),
            service.clone(),
            storage,
        );

        Self {
            _temp: temp,
            engine,
            workspaces,
            connections,
            service,
        }
    }

    fn insert_workspace(&self, name: &str, parent_id: Option<i64>) -> i64 {
        let mut workspace = Workspace::new(name.to_string());
        workspace.parent_id = parent_id;
        self.workspaces
            .insert(&mut workspace)
            .expect("workspace insert")
    }

    fn workspace(&self, local_id: i64) -> Workspace {
        self.workspaces
            .get(local_id)
            .expect("workspace query")
            .expect("workspace exists")
    }

    fn workspace_by_cloud_id(&self, cloud_id: &str) -> Workspace {
        self.workspaces
            .list()
            .expect("workspace list")
            .into_iter()
            .find(|workspace| workspace.cloud_id.as_deref() == Some(cloud_id))
            .unwrap_or_else(|| panic!("本地不存在云端 ID 为 {cloud_id} 的分组"))
    }

    fn cloud_id(&self, local_id: i64) -> String {
        self.workspace(local_id)
            .cloud_id
            .expect("分组同步后应已取得云端 ID")
    }

    fn decrypt_link(&self, record: &CloudSyncData) -> WorkspaceParentLink {
        self.service
            .read()
            .expect("service lock")
            .decrypt_sync_data_workspace_with_parent_link(record)
            .expect("decrypt workspace payload")
            .1
    }

    async fn sync(&self) -> SyncResult {
        // 持全局密钥测试锁：engine.ensure_unlocked 会读全局 RAW_MASTER_KEY，
        // 与其他 clear/set 全局密钥的测试并行会读到别人的钥匙
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = self.engine.sync().await.expect("同步成功");
        assert!(
            result.errors.is_empty(),
            "同步过程中不应出现错误: {:?}",
            result.errors
        );
        result
    }
}

/// 旧版本客户端上传的分组载荷：只有 name / color / icon，不含层级信息
fn legacy_workspace_record(
    device: &Device,
    cloud_id: &str,
    name: &str,
    updated_at_millis: i64,
) -> CloudSyncData {
    let payload = format!(r#"{{"name":"{name}","color":null,"icon":null}}"#);
    let encrypted_data = device
        .service
        .read()
        .expect("service lock")
        .encrypt_blob(&payload, None)
        .expect("legacy payload encryption");

    CloudSyncData {
        id: cloud_id.to_string(),
        owner_id: TEST_USER_ID.to_string(),
        team_id: None,
        data_type: data_type::WORKSPACE.to_string(),
        encrypted_data,
        key_version: 1,
        checksum: String::new(),
        version: 1,
        updated_at: updated_at_millis,
        deleted_at: None,
    }
}

/// 本地分组当前的更新时间戳（秒），用于构造与云端一致的旧记录
fn local_updated_seconds(device: &Device, local_id: i64) -> i64 {
    device.workspace(local_id).updated_at.unwrap_or(0)
}

/// 新版本格式的「明确根分组」载荷
fn root_payload(device: &Device, name: &str) -> String {
    let workspace = Workspace::new(name.to_string());
    device
        .service
        .read()
        .expect("service lock")
        .prepare_workspace_sync_data_upload(&workspace, WorkspaceParentLink::Root, None, &[])
        .expect("root payload")
        .encrypted_data
}

#[tokio::test]
async fn engine_upload_records_recursive_group_hierarchy_in_cloud() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let root = device.insert_workspace("A", None);
    let middle = device.insert_workspace("B", Some(root));
    let leaf = device.insert_workspace("C", Some(middle));

    let result = device.sync().await;

    assert_eq!(3, result.uploaded);
    let records = store.records_of_type(data_type::WORKSPACE);
    assert_eq!(3, records.len());
    // 父分组先上传并拿到云端 ID，子分组随后才能写入稳定引用
    assert_eq!(
        WorkspaceParentLink::Root,
        device.decrypt_link(&store.record(&device.cloud_id(root)))
    );
    assert_eq!(
        WorkspaceParentLink::Cloud(device.cloud_id(root)),
        device.decrypt_link(&store.record(&device.cloud_id(middle)))
    );
    assert_eq!(
        WorkspaceParentLink::Cloud(device.cloud_id(middle)),
        device.decrypt_link(&store.record(&device.cloud_id(leaf)))
    );
}

#[tokio::test]
async fn engine_download_restores_recursive_nesting_on_another_device() {
    let store = FakeCloudStore::new();
    let first = Device::new(store.clone());
    let first_root = first.insert_workspace("A", None);
    let first_middle = first.insert_workspace("B", Some(first_root));
    let first_leaf = first.insert_workspace("C", Some(first_middle));
    first.sync().await;
    let (root_cloud_id, middle_cloud_id, leaf_cloud_id) = (
        first.cloud_id(first_root),
        first.cloud_id(first_middle),
        first.cloud_id(first_leaf),
    );

    // 另一台电脑：全新本地库，同一把主密钥、同一份云端数据
    let second = Device::new(store.clone());
    let result = second.sync().await;

    assert_eq!(3, result.downloaded);
    let root = second.workspace_by_cloud_id(&root_cloud_id);
    let middle = second.workspace_by_cloud_id(&middle_cloud_id);
    let leaf = second.workspace_by_cloud_id(&leaf_cloud_id);
    assert_eq!(None, root.parent_id);
    assert_eq!(root.id, middle.parent_id);
    assert_eq!(middle.id, leaf.parent_id);
}

#[tokio::test]
async fn engine_sync_upgrades_legacy_cloud_payload_without_flattening_local_tree() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let root = device.insert_workspace("A", None);
    let leaf = device.insert_workspace("B", Some(root));
    device.sync().await;

    // 模拟旧版本客户端留下的云端记录：无层级信息，且更新时间与本地一致
    let root_cloud_id = device.cloud_id(root);
    let leaf_cloud_id = device.cloud_id(leaf);
    store.upsert(&legacy_workspace_record(
        &device,
        &root_cloud_id,
        "A",
        local_updated_seconds(&device, root) * 1000,
    ));
    store.upsert(&legacy_workspace_record(
        &device,
        &leaf_cloud_id,
        "B",
        local_updated_seconds(&device, leaf) * 1000,
    ));

    let result = device.sync().await;

    // 旧载荷没有层级信息 → 本地嵌套保持不动；子分组补一次带层级的上传
    // （根分组本来就没有父分组，无需补传）
    assert_eq!(1, result.uploaded);
    assert_eq!(Some(root), device.workspace(leaf).parent_id);
    assert_eq!(
        WorkspaceParentLink::Cloud(root_cloud_id.clone()),
        device.decrypt_link(&store.record(&leaf_cloud_id))
    );
    assert_eq!(
        WorkspaceParentLink::Unknown,
        device.decrypt_link(&store.record(&root_cloud_id))
    );
}

#[tokio::test]
async fn engine_sync_keeps_local_nesting_when_legacy_cloud_payload_is_newer() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let root = device.insert_workspace("A", None);
    let leaf = device.insert_workspace("B", Some(root));
    device.sync().await;

    // 云端更新时间更晚 → 走「更新本地」分支，旧载荷必须保留本地父子关系
    let root_cloud_id = device.cloud_id(root);
    let leaf_cloud_id = device.cloud_id(leaf);
    let newer = (local_updated_seconds(&device, leaf) + 3_600) * 1000;
    store.upsert(&legacy_workspace_record(
        &device,
        &root_cloud_id,
        "A",
        newer,
    ));
    store.upsert(&legacy_workspace_record(
        &device,
        &leaf_cloud_id,
        "B",
        newer,
    ));

    let result = device.sync().await;

    assert_eq!(2, result.downloaded);
    assert_eq!(Some(root), device.workspace(leaf).parent_id);
}

#[tokio::test]
async fn engine_sync_clears_local_parent_when_cloud_group_was_moved_to_root() {
    let store = FakeCloudStore::new();
    let first = Device::new(store.clone());
    let first_root = first.insert_workspace("A", None);
    let first_leaf = first.insert_workspace("B", Some(first_root));
    first.sync().await;
    let (root_cloud_id, leaf_cloud_id) = (first.cloud_id(first_root), first.cloud_id(first_leaf));

    // 第二台设备拉取到嵌套结构
    let second = Device::new(store.clone());
    second.sync().await;
    let leaf_local_id = second
        .workspace_by_cloud_id(&leaf_cloud_id)
        .id
        .expect("本地分组 ID");
    assert!(second.workspace(leaf_local_id).parent_id.is_some());

    // 别处把子分组移出父分组：云端记录变成「明确的根分组」且更新更晚
    let mut moved = store.record(&leaf_cloud_id);
    moved.version += 1;
    moved.updated_at = (local_updated_seconds(&second, leaf_local_id) + 3_600) * 1000;
    moved.encrypted_data = root_payload(&second, "B");
    store.upsert(&moved);

    second.sync().await;

    assert_eq!(None, second.workspace_by_cloud_id(&leaf_cloud_id).parent_id);
    assert_eq!(None, second.workspace_by_cloud_id(&root_cloud_id).parent_id);
}

#[tokio::test]
async fn engine_upload_follows_ancestor_order_not_sidebar_order() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let root = device.insert_workspace("A", None);
    let child = device.insert_workspace("B", None);
    // 用户把 B 拖进 A，而侧边栏顺序里 B 排在 A 前面
    device
        .workspaces
        .update_parent_id(child, Some(root))
        .expect("move group into parent");
    device
        .workspaces
        .update_sort_orders(&[(root, 5), (child, 0)])
        .expect("reorder sidebar");

    let result = device.sync().await;

    // 父分组必须先上传，否则子分组拿不到父分组的云端 ID
    assert_eq!(2, result.uploaded);
    assert_eq!(
        WorkspaceParentLink::Cloud(device.cloud_id(root)),
        device.decrypt_link(&store.record(&device.cloud_id(child)))
    );
}

impl Device {
    fn insert_connection(&self, name: &str, workspace_id: Option<i64>) -> i64 {
        let mut connection = StoredConnection {
            ai_access_level: Default::default(),
            id: None,
            credential_revision: None,
            name: name.to_string(),
            connection_type: ConnectionType::Database,
            params: "{}".to_string(),
            workspace_id,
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
        self.connections
            .insert(&mut connection)
            .expect("connection insert")
    }

    fn connection(&self, local_id: i64) -> StoredConnection {
        self.connections
            .get(local_id)
            .expect("connection query")
            .expect("connection exists")
    }

    fn decrypt_connection_link(&self, record: &CloudSyncData) -> Option<String> {
        self.service
            .read()
            .expect("service lock")
            .decrypt_sync_data_connection_with_workspace_cloud_id(record)
            .expect("decrypt connection payload")
            .1
    }
}

#[tokio::test]
async fn engine_upload_defers_connection_until_its_group_reaches_cloud() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let group = device.insert_workspace("G", None);
    let connection = device.insert_connection("C1", Some(group));

    // 分组还没有云端 ID：此刻上传只能带「无分组」，会永久污染云端记录
    let local = device.connection(connection);
    assert!(matches!(
        device
            .engine
            .workspace_upload_link_for_connection(&local)
            .expect("解析上传分组"),
        WorkspaceUploadLink::Pending(name) if name == "G"
    ));

    device.sync().await;

    let synced = device.connection(connection);
    let cloud_id = synced.cloud_id.clone().expect("连接应已上传");
    let group_cloud_id = device.cloud_id(group);
    assert_eq!(
        Some(group_cloud_id.clone()),
        device.decrypt_connection_link(&store.record(&cloud_id)),
        "连接上传时就必须带上所属分组的云端引用"
    );
    assert!(matches!(
        device
            .engine
            .workspace_upload_link_for_connection(&synced)
            .expect("解析上传分组"),
        WorkspaceUploadLink::Group(id) if id == group_cloud_id
    ));
}

#[tokio::test]
async fn engine_keeps_local_group_when_cloud_connection_has_no_group_link() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let group = device.insert_workspace("G", None);
    let connection = device.insert_connection("C1", Some(group));
    device.sync().await;

    let local = device.connection(connection);
    let cloud_id = local.cloud_id.clone().expect("连接应已上传");
    assert_eq!(
        Some(device.cloud_id(group)),
        device.decrypt_connection_link(&store.record(&cloud_id))
    );

    // 模拟旧版本客户端（或分组尚未上传时的历史记录）：云端连接记录没有分组引用，
    // 且更新时间更晚，于是本轮会走「以云端为准」的下载分支。
    let mut detached = local.clone();
    detached.workspace_id = None;
    let payload = {
        let service = device.service.read().expect("service lock");
        service
            .prepare_sync_data_upload_with_workspace_cloud_id(&detached, None, &[], None)
            .expect("旧载荷")
    };
    let mut record = store.record(&cloud_id);
    record.version += 1;
    record.updated_at = (local.updated_at.unwrap_or(0) + 3_600) * 1000;
    record.encrypted_data = payload.encrypted_data;
    store.upsert(&record);

    device.sync().await;

    // 云端没有分组引用时不能把本地分组清掉，这正是用户反馈的「连接跑出文件夹」
    assert_eq!(
        Some(group),
        device.connection(connection).workspace_id,
        "云端记录缺少分组引用不等于「用户把它移到了根目录」"
    );
}

#[tokio::test]
async fn engine_aligns_connection_group_when_local_link_drifted() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let group = device.insert_workspace("G", None);
    let connection = device.insert_connection("C1", Some(group));
    device.sync().await;

    let cloud_id = device
        .connection(connection)
        .cloud_id
        .clone()
        .expect("已上传");
    // 归属漂移但本轮没有本地改动：收尾阶段必须按云端引用收敛回来
    device
        .connections
        .update_workspace_id(connection, None)
        .expect("detach");
    assert_eq!(None, device.connection(connection).workspace_id);

    device.sync().await;

    assert_eq!(
        Some(group),
        device.connection(connection).workspace_id,
        "未改动过的连接应按云端引用对齐分组"
    );
    assert_eq!(
        Some(device.cloud_id(group)),
        device.decrypt_connection_link(&store.record(&cloud_id)),
        "对齐不能改动云端记录"
    );
}

fn connection_cloud_record(
    device: &Device,
    connection: &StoredConnection,
    cloud_id: &str,
    deleted_at: Option<i64>,
) -> CloudSyncData {
    let mut record = device
        .service
        .read()
        .expect("service lock")
        .prepare_sync_data_upload_with_workspace_cloud_id(connection, None, &[], None)
        .expect("connection payload");
    record.id = cloud_id.to_string();
    record.deleted_at = deleted_at;
    record
}

#[tokio::test]
async fn engine_uploads_new_connection_when_only_deleted_cloud_record_has_same_name() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let local_id = device.insert_connection("shared-name", None);
    let local = device.connection(local_id);
    store.upsert(&connection_cloud_record(
        &device,
        &local,
        "deleted-cloud",
        Some(100_000),
    ));

    let result = device.sync().await;

    assert_eq!(1, result.uploaded);
    let cloud_id = device
        .connection(local_id)
        .cloud_id
        .expect("new connection should be uploaded");
    assert_ne!("deleted-cloud", cloud_id);
    assert_eq!(2, store.records_of_type(data_type::CONNECTION).len());
}

#[tokio::test]
async fn engine_still_claims_active_cloud_connection_with_same_name() {
    let store = FakeCloudStore::new();
    let device = Device::new(store.clone());
    let local_id = device.insert_connection("shared-name", None);
    let local = device.connection(local_id);
    store.upsert(&connection_cloud_record(
        &device,
        &local,
        "active-cloud",
        None,
    ));

    let result = device.sync().await;

    assert_eq!(0, result.uploaded);
    assert_eq!(1, result.downloaded);
    assert_eq!(
        Some("active-cloud"),
        device.connection(local_id).cloud_id.as_deref()
    );
    assert_eq!(1, store.records_of_type(data_type::CONNECTION).len());
}
