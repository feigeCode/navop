//! 领域事件需要回到应用壳时使用的全局宿主桥。
//!
//! `App::subscribe` 的回调只能拿到 `&mut App`，拿不到 `Context<HomePage>`；
//! 领域把事件交给这里注册的应用壳实现，由具体产品决定怎么打开 SFTP、
//! 保存临时连接等。没有注册宿主时（例如领域单元测试）调用会被忽略。

use domain_api::{ConnectionFormRequest, ConnectionKindDescriptor};
use gpui::{AnyView, AnyWindowHandle, App, Window};
use one_core::storage::StoredConnection;
use one_core::tab_source::TabSource;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// `nativeModule("navop").Connections` 的可信调用方。身份只能来自 `SurfaceApi`，
/// 不能接受页面在参数里自报扩展 id。
#[derive(Debug, Clone)]
pub struct ConnectionHostCaller {
    pub extension_id: String,
    pub permissions: Vec<String>,
}

impl ConnectionHostCaller {
    pub fn has_permission(&self, permission: &str) -> bool {
        self.permissions.iter().any(|item| item == permission)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionHostOpenMode {
    Activate,
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionHostEditorMode {
    New,
    Edit,
    Duplicate,
}

#[derive(Debug, Clone)]
pub struct ConnectionHostOpenRequest {
    pub caller: ConnectionHostCaller,
    pub connection_id: Option<String>,
    pub connection: Option<Value>,
    pub mode: ConnectionHostOpenMode,
    pub source: TabSource,
}

#[derive(Debug, Clone)]
pub struct ConnectionHostEditorRequest {
    pub caller: ConnectionHostCaller,
    pub connection_id: Option<String>,
    pub connection: Option<Value>,
    pub mode: ConnectionHostEditorMode,
    pub workspace_id: Option<i64>,
}

/// 公开连接信息；刻意没有 params/values/secrets 字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionPublicInfo {
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone)]
pub struct ConnectionHostResult {
    pub accepted: bool,
    pub connection: ConnectionPublicInfo,
    pub editor_mode: Option<ConnectionHostEditorMode>,
}

impl ConnectionHostResult {
    pub fn into_json(self) -> Value {
        let mode = self.editor_mode.map(|mode| match mode {
            ConnectionHostEditorMode::New => "new",
            ConnectionHostEditorMode::Edit => "edit",
            ConnectionHostEditorMode::Duplicate => "duplicate",
        });
        json!({
            "accepted": self.accepted,
            "connection": {
                "id": self.connection.id,
                "name": self.connection.name,
                "kind": self.connection.kind,
            },
            "editorMode": mode,
        })
    }
}

/// 应用壳注册的通用连接宿主。nsh 只传纯数据，由产品实现复用各自的打开策略。
pub trait ConnectionHost: Send + Sync {
    fn open_connection(
        &self,
        request: ConnectionHostOpenRequest,
        cx: &mut App,
    ) -> Result<ConnectionHostResult, String>;

    fn open_connection_editor(
        &self,
        request: ConnectionHostEditorRequest,
        cx: &mut App,
    ) -> Result<ConnectionHostResult, String>;
}

static CONNECTION_HOST: OnceLock<Arc<dyn ConnectionHost>> = OnceLock::new();

pub fn set_connection_host(host: Arc<dyn ConnectionHost>) {
    let _ = CONNECTION_HOST.set(host);
}

pub fn connection_host() -> Option<Arc<dyn ConnectionHost>> {
    CONNECTION_HOST.get().cloned()
}

/// 应用壳为 shell 领域提供的事件出口。
pub trait ShellHost: Send + Sync {
    fn open_sftp(&self, connection: StoredConnection, window: &mut Window, cx: &mut App);

    /// 带来源打开 SFTP；衍生标签需要继承父标签来源。
    fn open_sftp_with_source(
        &self,
        connection: StoredConnection,
        _source: TabSource,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.open_sftp(connection, window, cx);
    }

    fn save_temporary_connection(
        &self,
        connection: StoredConnection,
        window: &mut Window,
        cx: &mut App,
    );

    /// SFTP 双栏视图请求在指定目录打开本地终端。
    fn open_local_terminal(&self, working_dir: String, window: &mut Window, cx: &mut App);

    /// 带来源打开本地终端。
    fn open_local_terminal_with_source(
        &self,
        working_dir: String,
        _source: TabSource,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.open_local_terminal(working_dir, window, cx);
    }

    /// SFTP 双栏视图请求在指定目录打开该连接的 SSH 终端。
    fn open_ssh_terminal(
        &self,
        connection: StoredConnection,
        working_dir: String,
        window: &mut Window,
        cx: &mut App,
    );

    /// 带来源打开 SSH 终端。
    fn open_ssh_terminal_with_source(
        &self,
        connection: StoredConnection,
        working_dir: String,
        _source: TabSource,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.open_ssh_terminal(connection, working_dir, window, cx);
    }

    /// 会话日志列表请求打开一条 `.cast` 记录。
    fn open_session_log_file(&self, path: PathBuf, window: &mut Window, cx: &mut App);
}

static SHELL_HOST: OnceLock<Arc<dyn ShellHost>> = OnceLock::new();

/// 注册当前产品的 shell 宿主；重复注册会被忽略。
pub fn set_shell_host(host: Arc<dyn ShellHost>) {
    let _ = SHELL_HOST.set(host);
}

pub fn shell_host() -> Option<Arc<dyn ShellHost>> {
    SHELL_HOST.get().cloned()
}

/// 应用壳打开「扩展管理」页的出口。
///
/// 新建连接向导里的「更多连接 / 安装扩展」入口属于壳层能力：`app_kit`
/// 不依赖扩展运行时，只把父窗口交给产品注册的实现去打开对应 tab。
pub trait ExtensionsHost: Send + Sync {
    /// `parent` 是向导弹窗的父窗口（应用主窗口）；返回 `false` 表示无法打开。
    fn open_extensions(&self, parent: AnyWindowHandle, window: &mut Window, cx: &mut App) -> bool;

    /// 已安装扩展贡献的连接种类。
    ///
    /// 新建连接向导把它们归入「中间件」类目；没有任何扩展贡献时返回空。
    fn connection_kinds(&self, _cx: &App) -> Vec<ConnectionKindDescriptor> {
        Vec::new()
    }

    /// 构造扩展连接的新建 / 编辑表单。
    ///
    /// `request.kind_id` 不属于扩展种类时返回 `None`，由领域注册表继续兜底。
    fn build_connection_form(
        &self,
        _request: ConnectionFormRequest,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<AnyView> {
        None
    }

    /// 扩展连接对应的通用表单 kind；历史 MQTT 由产品实现先迁移再解析。
    fn kind_for_connection(
        &self,
        _connection: &StoredConnection,
        _cx: &App,
    ) -> Option<gpui::SharedString> {
        None
    }
}

static EXTENSIONS_HOST: OnceLock<Arc<dyn ExtensionsHost>> = OnceLock::new();

/// 注册扩展管理页入口；重复注册会被忽略。
pub fn set_extensions_host(host: Arc<dyn ExtensionsHost>) {
    let _ = EXTENSIONS_HOST.set(host);
}

/// 扩展管理器是否可用：应用壳注册了宿主才展示「安装扩展 / 更多连接」入口。
pub fn extensions_available() -> bool {
    EXTENSIONS_HOST.get().is_some()
}

pub fn extensions_host() -> Option<Arc<dyn ExtensionsHost>> {
    EXTENSIONS_HOST.get().cloned()
}
