use crate::cloud_sync::{GlobalCloudUser, UserInfo, data_type};
use crate::sidebar_contribution::SidebarPlacement;
use crate::storage::{StoredTerminalEncoding, get_config_dir};
use crate::utils::auto_save_config::AutoSaveConfig;
use agent_runtime::{
    DEFAULT_AGENT_MAX_ITERATIONS, MAX_AGENT_MAX_ITERATIONS, MIN_AGENT_MAX_ITERATIONS,
};
use gpui::http_client::Url;
use gpui::{App, Font, FontFallbacks, Global, font, px};
use gpui_component::{Theme, ThemeMode};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use tracing::{error, info};

/// 本次运行是否从「无法解析」的 settings.json 起步。
///
/// 为 `true` 时禁止再写盘：坏文件已被隔离成 `.corrupt-*`，放任后续保存会用默认值
/// 重写 `settings.json`，把「哪一份才是好配置」彻底搅乱（2026-11-01 事故的翻版）。
static LOAD_DEGRADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
// 0 = 尚未加载；1 = 关闭；2 = 开启。后台 Notes 保存没有 GPUI App 上下文，
// 因此在设置加载/更新时同步这份轻量缓存，首次使用前再从磁盘补齐。
static NOTES_LOCAL_ENCRYPTION_STATE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

mod locale;
mod remote_file_editor;

pub use locale::{
    LOCALE_EN, LOCALE_SYSTEM, LOCALE_ZH_CN, LOCALE_ZH_HK, effective_locale_for_setting,
};
pub use remote_file_editor::{
    BuiltInEditorPresentation, RemoteFileEditorOverride, RemoteFileEditorUserSettings,
    RemoteFileOpenMode,
};

// ============================================================================
// 全局用户状态
// ============================================================================

/// 全局当前用户状态
///
/// 用于在设置面板中显示用户信息和执行登出操作。
#[derive(Clone, Default)]
pub struct GlobalCurrentUser {
    user: Arc<RwLock<Option<UserInfo>>>,
}

impl Global for GlobalCurrentUser {}

impl GlobalCurrentUser {
    /// 获取当前用户
    pub fn get_user(cx: &App) -> Option<UserInfo> {
        if let Some(state) = cx.try_global::<GlobalCurrentUser>() {
            state.user.read().ok().and_then(|u| u.clone())
        } else {
            None
        }
    }

    /// 设置当前用户
    pub fn set_user(user: Option<UserInfo>, cx: &mut App) {
        if !cx.has_global::<GlobalCurrentUser>() {
            cx.set_global(GlobalCurrentUser::default());
        }
        if let Some(state) = cx.try_global::<GlobalCurrentUser>() {
            if let Ok(mut guard) = state.user.write() {
                *guard = user.clone();
            }
        }
        GlobalCloudUser::set_user(user, cx);
    }
}

// ============================================================================
// 数据库配置
// ============================================================================

/// 数据库打开方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DatabaseOpenMode {
    /// 单库模式：每个数据库单独打开一个标签页
    #[default]
    Single,
    /// 工作区模式：按工作区分组打开，同一工作区的数据库在同一标签页
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LargeTextCellEditorOpenMode {
    #[default]
    SidebarPreview,
    Dialog,
}

/// 数据表格的显示方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableViewMode {
    /// 网格：行列平铺，可编辑、可排序
    #[default]
    Grid,
    /// 纵向：每条记录按「列名：值」逐行展开，宽表更易读
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupDefaultPage {
    #[default]
    Home,
    AiWorkbench,
    Monitor,
}

/// 「记住主密码」时主密钥的保存位置。
///
/// 系统凭据库由操作系统按当前用户隔离（macOS 钥匙串 / Windows 凭据管理器）；
/// 本机文件写在数据目录里，使用程序内置密钥加密，安全强度弱于系统凭据库，
/// 由用户显式选择。
pub use crate::key_storage::MasterKeyStorage;

/// 应用外壳与连接管理视图是两个独立维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppLayout {
    #[default]
    GlobalNavigation,
    HomeNavigation,
}

/// 界面密度只调整几何间距，不改变字体大小。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceDensity {
    Compact,
    #[default]
    Normal,
    Comfortable,
}

/// 仅影响连接管理页；Tree 仅在 HomeNavigation 下使用独立资源栏。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionManagementView {
    #[default]
    Card,
    List,
    Tree,
    Column,
}

fn legacy_management_view() -> ConnectionManagementView {
    ConnectionManagementView::Card
}

fn default_resource_widths() -> std::collections::HashMap<String, f32> {
    [
        ("connections".to_owned(), 260.0),
        ("settings.categories".to_owned(), 220.0),
        ("notes.directory".to_owned(), 260.0),
        ("ai.sessions".to_owned(), 260.0),
        ("db.objects".to_owned(), 260.0),
        ("redis.keys".to_owned(), 260.0),
        ("mongo.collections".to_owned(), 260.0),
    ]
    .into_iter()
    .collect()
}

impl From<HomeConnectionLayout> for ConnectionManagementView {
    fn from(value: HomeConnectionLayout) -> Self {
        match value {
            HomeConnectionLayout::List => Self::List,
            HomeConnectionLayout::Tree => Self::Tree,
            HomeConnectionLayout::Card | HomeConnectionLayout::Navigation => Self::Card,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeConnectionLayout {
    Card,
    List,
    Tree,
    /// 全局导航是默认布局：左侧固定连接树，右侧主页功能入口（issue #560）。
    #[default]
    Navigation,
}

pub use crate::sql_preferences::{SqlIndentStyle, SqlKeywordCase};

/// 笔记 Markdown 首次打开时的默认视图（#132）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkdownDefaultViewMode {
    /// 所见即所得：直接在渲染结果上编辑。
    #[default]
    Wysiwyg,
    /// 源码：纯文本 Markdown 编辑。
    Source,
}

impl MarkdownDefaultViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wysiwyg => "wysiwyg",
            Self::Source => "source",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "wysiwyg" | "rendered" => Some(Self::Wysiwyg),
            "source" => Some(Self::Source),
            _ => None,
        }
    }
}

/// SQL 美化 / 压缩相关的用户设置
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SqlFormatSettings {
    pub keyword_case: SqlKeywordCase,
    pub indent: SqlIndentStyle,
}

impl SqlKeywordCase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preserve => "preserve",
            Self::Upper => "upper",
            Self::Lower => "lower",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "upper" => Self::Upper,
            "lower" => Self::Lower,
            _ => Self::Preserve,
        }
    }
}

impl SqlIndentStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TwoSpaces => "two_spaces",
            Self::FourSpaces => "four_spaces",
            Self::Tabs => "tabs",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "four_spaces" => Self::FourSpaces,
            "tabs" => Self::Tabs,
            _ => Self::TwoSpaces,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionSortOrder {
    /// 名称自然排序：数字段按数值比较（对 IP 地址友好），其余部分忽略大小写
    #[default]
    Natural,
    /// 最近使用优先（LRU）：最近打开过的连接排在最前
    Lru,
    /// 手动排序：按用户拖拽后保存的 `sort_order`，同序时按名称自然排序
    Manual,
}

impl ConnectionSortOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Natural => "natural",
            Self::Lru => "lru",
            Self::Manual => "manual",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "lru" => Self::Lru,
            "manual" => Self::Manual,
            _ => Self::Natural,
        }
    }
}

impl HomeConnectionLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Card => "card",
            Self::List => "list",
            Self::Tree => "tree",
            Self::Navigation => "navigation",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "list" => Self::List,
            "tree" => Self::Tree,
            "navigation" => Self::Navigation,
            _ => Self::Card,
        }
    }
}

impl StartupDefaultPage {
    pub fn as_str(&self) -> &'static str {
        match self {
            StartupDefaultPage::Home => "home",
            StartupDefaultPage::AiWorkbench => "ai_workbench",
            StartupDefaultPage::Monitor => "monitor",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "home" => StartupDefaultPage::Home,
            "monitor" => StartupDefaultPage::Monitor,
            "ai_workbench" => StartupDefaultPage::AiWorkbench,
            _ => StartupDefaultPage::default(),
        }
    }
}

impl LargeTextCellEditorOpenMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            LargeTextCellEditorOpenMode::SidebarPreview => "sidebar_preview",
            LargeTextCellEditorOpenMode::Dialog => "dialog",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "dialog" => LargeTextCellEditorOpenMode::Dialog,
            _ => LargeTextCellEditorOpenMode::SidebarPreview,
        }
    }
}

impl TableViewMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            TableViewMode::Grid => "grid",
            TableViewMode::Vertical => "vertical",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "vertical" => TableViewMode::Vertical,
            _ => TableViewMode::Grid,
        }
    }

    /// 是否处于纵向「列：值」形态。
    pub fn is_vertical(&self) -> bool {
        matches!(self, TableViewMode::Vertical)
    }
}

impl DatabaseOpenMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            DatabaseOpenMode::Single => "single",
            DatabaseOpenMode::Workspace => "workspace",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "workspace" => DatabaseOpenMode::Workspace,
            _ => DatabaseOpenMode::Single,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyType {
    Http,
    Https,
    #[default]
    Socks5,
}

impl ProxyType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProxyType::Http => "http",
            ProxyType::Https => "https",
            ProxyType::Socks5 => "socks5",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalProxySettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub proxy_type: ProxyType,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_proxy_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

fn default_proxy_port() -> u16 {
    1080
}

impl Default for GlobalProxySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            proxy_type: ProxyType::default(),
            host: String::new(),
            port: default_proxy_port(),
            username: String::new(),
            password: String::new(),
        }
    }
}

impl GlobalProxySettings {
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }

        if self.host.trim().is_empty() {
            return Err("代理主机不能为空".to_string());
        }

        if self.port == 0 {
            return Err("代理端口不能为空".to_string());
        }

        if self.username.trim().is_empty() && !self.password.is_empty() {
            return Err("填写代理密码时必须同时填写用户名".to_string());
        }

        Ok(())
    }

    pub fn to_proxy_url(&self) -> Result<Option<Url>, String> {
        if !self.enabled {
            return Ok(None);
        }

        self.validate()?;

        let base = format!(
            "{}://{}:{}",
            self.proxy_type.as_str(),
            self.host.trim(),
            self.port
        );
        let mut url = Url::parse(&base).map_err(|err| format!("代理地址格式不正确: {}", err))?;

        if !self.username.trim().is_empty() {
            url.set_username(self.username.trim())
                .map_err(|_| "代理用户名格式不正确".to_string())?;
        }

        if !self.password.is_empty() {
            url.set_password(Some(&self.password))
                .map_err(|_| "代理密码格式不正确".to_string())?;
        }

        Ok(Some(url))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerMode {
    #[default]
    Temporary,
    Persistent,
}

impl McpServerMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            McpServerMode::Temporary => "temporary",
            McpServerMode::Persistent => "persistent",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "persistent" => McpServerMode::Persistent,
            _ => McpServerMode::Temporary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpPermissionMode {
    #[default]
    Deny,
    Ask,
    Allow,
}

impl McpPermissionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            McpPermissionMode::Deny => "deny",
            McpPermissionMode::Ask => "ask",
            McpPermissionMode::Allow => "allow",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "allow" => McpPermissionMode::Allow,
            "ask" => McpPermissionMode::Ask,
            _ => McpPermissionMode::Deny,
        }
    }

    pub fn profile_id(&self) -> &'static str {
        match self {
            McpPermissionMode::Deny => "safe",
            McpPermissionMode::Ask => "confirm",
            McpPermissionMode::Allow => "auto",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExposureToolsetSettings {
    #[serde(default = "default_true")]
    pub terminal: bool,
    #[serde(default = "default_true")]
    pub terminal_ssh_exec: bool,
    #[serde(default = "default_true")]
    pub terminal_exec: bool,
    #[serde(default = "default_true")]
    pub connections: bool,
    #[serde(default)]
    pub sftp: bool,
    #[serde(default)]
    pub database: bool,
    #[serde(default)]
    pub redis: bool,
    #[serde(default)]
    pub mongo: bool,
    /// 内置笔记工具（列表、读取、创建、写入）。
    #[serde(default)]
    pub notes: bool,
    #[serde(default)]
    pub internal_functions: bool,
    /// 扩展声明的 AI 工具（`contributes.tools`）。
    ///
    /// 默认关闭：扩展工具默认不进任何对话面，需要显式打开。
    #[serde(default)]
    pub extensions: bool,
}

impl ToolExposureToolsetSettings {
    /// 设置页枚举完整工具目录使用：临时打开所有模块，不读取/修改用户开关。
    pub fn all_enabled_for_catalog() -> Self {
        Self {
            terminal: true,
            terminal_ssh_exec: true,
            terminal_exec: true,
            connections: true,
            sftp: true,
            database: true,
            redis: true,
            mongo: true,
            notes: true,
            internal_functions: true,
            extensions: true,
        }
    }

    pub fn public_mcp_default() -> Self {
        Self {
            terminal: true,
            terminal_ssh_exec: true,
            terminal_exec: true,
            connections: true,
            sftp: false,
            database: false,
            redis: false,
            mongo: false,
            notes: false,
            internal_functions: false,
            extensions: false,
        }
    }

    pub fn agent_default() -> Self {
        Self {
            terminal: true,
            terminal_ssh_exec: true,
            terminal_exec: true,
            connections: true,
            sftp: true,
            database: true,
            redis: true,
            mongo: true,
            notes: true,
            internal_functions: true,
            extensions: false,
        }
    }
}

impl Default for ToolExposureToolsetSettings {
    fn default() -> Self {
        Self::public_mcp_default()
    }
}

pub type McpToolsetSettings = ToolExposureToolsetSettings;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExposureSettings {
    #[serde(default = "ToolExposureToolsetSettings::public_mcp_default")]
    pub mcp: ToolExposureToolsetSettings,
    #[serde(default = "ToolExposureToolsetSettings::agent_default")]
    pub agent: ToolExposureToolsetSettings,
    /// 内置/领域工具按 canonical tool id 禁用；扩展工具使用下一字段。
    #[serde(default)]
    pub disabled_tools: std::collections::BTreeSet<String>,
    /// 按扩展 id 禁用其全部工具，或按 `extension_id/tool_id` 禁用单个工具。
    /// 对 agent 与 mcp 两个面同时生效。
    #[serde(default)]
    pub disabled_extension_tools: std::collections::BTreeSet<String>,
}

impl Default for ToolExposureSettings {
    fn default() -> Self {
        Self {
            mcp: ToolExposureToolsetSettings::public_mcp_default(),
            agent: ToolExposureToolsetSettings::agent_default(),
            disabled_tools: std::collections::BTreeSet::new(),
            disabled_extension_tools: std::collections::BTreeSet::new(),
        }
    }
}

/// 单工具禁用键。扩展 id 与工具 id 都不允许 `/`，因此这个格式无歧义。
pub fn disabled_extension_tool_key(extension_id: &str, tool_id: &str) -> String {
    format!("{extension_id}/{tool_id}")
}

/// 扩展级禁用优先；单个工具键只影响该工具。旧配置只有扩展 id，天然兼容。
pub fn extension_tool_disabled(
    disabled: &std::collections::BTreeSet<String>,
    extension_id: &str,
    tool_id: &str,
) -> bool {
    disabled.contains(extension_id)
        || disabled.contains(&disabled_extension_tool_key(extension_id, tool_id))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSettings {
    #[serde(default)]
    pub server_enabled: bool,
    #[serde(default)]
    pub server_mode: McpServerMode,
    #[serde(default)]
    pub permission_mode: McpPermissionMode,
    #[serde(default = "default_mcp_approval_timeout_ms")]
    pub approval_timeout_ms: u64,
    /// 独立产品首次启动时是否已经把本产品的核心工具集写入设置。
    #[serde(default)]
    pub toolsets_initialized: bool,
    #[serde(default, rename = "toolsets", skip_serializing)]
    pub legacy_toolsets: Option<ToolExposureToolsetSettings>,
}

pub const DEFAULT_MCP_APPROVAL_TIMEOUT_MS: u64 = 300_000;
/// Upper bound exposed by the Settings UI for the MCP approval confirmation
/// window. Use 0 in settings to wait indefinitely instead.
pub const MAX_MCP_APPROVAL_TIMEOUT_MS: u64 = 3_600_000;

fn default_mcp_approval_timeout_ms() -> u64 {
    DEFAULT_MCP_APPROVAL_TIMEOUT_MS
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            server_enabled: false,
            server_mode: McpServerMode::Temporary,
            permission_mode: McpPermissionMode::Deny,
            approval_timeout_ms: default_mcp_approval_timeout_ms(),
            toolsets_initialized: false,
            legacy_toolsets: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiChatToolExecutionMode {
    Auto,
    ReadOnly,
    #[default]
    Manual,
    /// 问答模式：只回答，不向模型暴露工具（对应 `TaskKind::Ask`）。
    Ask,
}

/// 用户在对话里最后选择的驱动后端。
///
/// 与 [`AiChatSettings::last_acp_agent_id`] 的区别：后者只记「上次用过的 ACP
/// agent」，选回内置 One Agent 时无法表达；这个枚举把「内置」也当成一个明确的
/// 选择记下来，启动时照它恢复，而不是永远回到 One Agent。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AiChatBackendSelection {
    /// 内置 One Agent（navop 自研内核）。
    Builtin,
    /// 外部 ACP agent。
    Acp { id: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiChatSettings {
    #[serde(default)]
    pub tool_execution_mode: AiChatToolExecutionMode,
    #[serde(
        default = "default_agent_max_iterations",
        deserialize_with = "deserialize_agent_max_iterations"
    )]
    pub max_iterations: usize,
    /// 用户自定义系统提示词（追加在内置 Agent 系统提示词模板之后）。
    ///
    /// 空串表示不追加；旧配置缺少该字段时按空串回落。
    #[serde(default)]
    pub custom_system_prompt: String,
    /// 模型请求空闲超时（秒）。
    ///
    /// 仅在某次请求持续无数据超过该时长时中断，不限制总时长，避免长流式响应
    /// （思考/工具循环）被总超时中途掐断。旧配置缺少该字段时按默认值回落。
    #[serde(
        default = "default_ai_request_timeout_secs",
        deserialize_with = "deserialize_ai_request_timeout_secs"
    )]
    pub request_timeout_secs: u64,
    #[serde(default)]
    pub last_acp_agent_id: Option<String>,
    /// 上次在对话里明确选择的驱动后端（内置 One Agent 或某个 ACP agent）。
    ///
    /// `None` 表示旧配置里没有这条记录，启动时回落到 `last_acp_agent_id` 的
    /// 旧行为（有值就恢复 ACP，没有就停在 One Agent）。
    #[serde(default)]
    pub last_backend: Option<AiChatBackendSelection>,
    #[serde(default)]
    pub acp_models: HashMap<String, String>,
    /// 内置会话 uid → ACP agent id → 该 agent 上次实际在用的协议会话 id。
    ///
    /// 重连 / 重启后据此走 `session/load` 或 `session/resume`，而不是每回都 `session/new`：
    /// 后者会让外接 agent 那边凭空多一个空会话，用户看到的现象是「agent 全忘了」。
    #[serde(default)]
    pub acp_sessions: HashMap<String, HashMap<String, String>>,
    #[serde(default)]
    pub last_workspace_root: Option<PathBuf>,
    /// 最近使用的工作区根目录，最近在前。
    #[serde(default)]
    pub recent_workspace_roots: Vec<PathBuf>,
    /// AI 工作台外壳的布局（面板落位、会话栏折叠）。
    #[serde(default)]
    pub workbench_layout: WorkbenchLayoutSettings,
}

/// AI 工作台外壳的布局。
///
/// 面板用**稳定字符串 id** 记录，这样 `one_core` 不必反向依赖 `ai_chat_view`；
/// 悬空 id（面板已下线、或配置被手改坏）由消费方在还原时忽略，见
/// `ai_chat_view::workbench::WorkbenchState::from_settings`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkbenchLayoutSettings {
    /// 会话导航栏是否折叠；`None` 表示尚未保存过偏好，首次打开默认收起。
    #[serde(default)]
    pub nav_collapsed: Option<bool>,
    /// 中心区显示的面板 id。
    #[serde(default)]
    pub center: Option<String>,
    /// 左侧单槽的面板 id。
    #[serde(default)]
    pub left: Option<String>,
    /// 底部单槽的面板 id。
    #[serde(default)]
    pub bottom: Option<String>,
    /// 右侧标签组的面板 id，顺序即标签顺序。
    #[serde(default)]
    pub right: Vec<String>,
    /// 右侧标签组当前显示的面板 id。
    #[serde(default)]
    pub right_active: Option<String>,
    /// 会话导航栏宽度（像素）。`None` 用内置默认值。
    #[serde(default)]
    pub nav_width: Option<f32>,
    /// 右侧标签组宽度（像素）。`None` 用内置默认值。
    #[serde(default)]
    pub right_width: Option<f32>,
    /// 右侧标签组是否被顶栏开关收起（标签保留，仅隐藏）。
    #[serde(default)]
    pub right_collapsed: bool,
    /// 右侧标签组是否放大占满工作台行。
    #[serde(default)]
    pub right_maximized: bool,
    /// 侧栏里被用户「移除」的工作区根目录（绝对路径）。分组由此派生，
    /// 不记名单的话移除后下次渲染又会回来。用户显式切回该工作区时移出名单。
    #[serde(default)]
    pub hidden_workspaces: Vec<String>,
}

/// 自定义系统提示词的最大字符数（按 chars 计），防止拖垮上下文长度。
pub const MAX_CUSTOM_SYSTEM_PROMPT_CHARS: usize = 8000;

/// 模型请求空闲超时的默认值（秒）。
pub const DEFAULT_AI_REQUEST_TIMEOUT_SECS: u64 = 120;
/// 模型请求空闲超时允许的最小值（秒）。
pub const MIN_AI_REQUEST_TIMEOUT_SECS: u64 = 10;
/// 模型请求空闲超时允许的最大值（秒），1 小时。
pub const MAX_AI_REQUEST_TIMEOUT_SECS: u64 = 3600;

/// 最近工作区列表上限，避免设置文件无界增长。
pub const MAX_RECENT_WORKSPACE_ROOTS: usize = 8;

/// ACP 会话记忆的外层条目上限（按内置会话 uid 计）。
///
/// 不按 LRU 精确淘汰：这条信息是可重建的，丢掉一条的代价只是下次多开一个 ACP 会话，
/// 不值得为此在设置里再维护一份访问序。
pub const MAX_REMEMBERED_ACP_SESSIONS: usize = 32;

impl AiChatSettings {
    /// 记住「这个内置会话 + 这个 ACP agent」当前指向的协议会话。
    ///
    /// 空值一律忽略：写入空 id 会让下次重连试着 resume 到一个不存在的会话。
    pub fn remember_acp_session(
        &mut self,
        session_uid: &str,
        agent_id: &str,
        acp_session_id: &str,
    ) {
        if session_uid.is_empty() || agent_id.is_empty() || acp_session_id.is_empty() {
            return;
        }
        self.acp_sessions
            .entry(session_uid.to_string())
            .or_default()
            .insert(agent_id.to_string(), acp_session_id.to_string());
        while self.acp_sessions.len() > MAX_REMEMBERED_ACP_SESSIONS {
            let Some(victim) = self
                .acp_sessions
                .keys()
                .find(|uid| uid.as_str() != session_uid)
                .cloned()
            else {
                break;
            };
            self.acp_sessions.remove(&victim);
        }
    }

    /// 取回「这个内置会话 + 这个 ACP agent」上次用的协议会话 id。
    pub fn remembered_acp_session(&self, session_uid: &str, agent_id: &str) -> Option<&str> {
        self.acp_sessions
            .get(session_uid)?
            .get(agent_id)
            .map(String::as_str)
    }

    /// 找出**已经挂在某条内置会话上**的协议会话 id。
    ///
    /// 「打开历史会话」要判断这条是不是已经有一条本地会话指向它：是就切过去，
    /// 不是才另开一条新会话。`agent_id` 参与匹配：同一个协议 id 在不同 agent 下
    /// 互不相干。
    pub fn local_session_for_acp_session(
        &self,
        agent_id: &str,
        acp_session_id: &str,
    ) -> Option<&str> {
        if agent_id.is_empty() || acp_session_id.is_empty() {
            return None;
        }
        self.acp_sessions.iter().find_map(|(uid, agents)| {
            (agents.get(agent_id).map(String::as_str) == Some(acp_session_id))
                .then_some(uid.as_str())
        })
    }

    /// 记录一个工作区：去重、置顶、限长，并同步 `last_workspace_root`。
    pub fn remember_workspace_root(&mut self, root: &std::path::Path) {
        let root = root.to_path_buf();
        self.recent_workspace_roots
            .retain(|existing| existing != &root);
        self.recent_workspace_roots.insert(0, root);
        self.recent_workspace_roots
            .truncate(MAX_RECENT_WORKSPACE_ROOTS);
        self.last_workspace_root = self.recent_workspace_roots.first().cloned();
    }

    /// 返回规范化后的自定义系统提示词；空白内容返回 `None`。
    ///
    /// 超长内容按 [`MAX_CUSTOM_SYSTEM_PROMPT_CHARS`] 截断，避免配置文件里
    /// 的异常值直接拖垮每次请求的上下文。
    pub fn effective_custom_system_prompt(&self) -> Option<String> {
        let trimmed = self.custom_system_prompt.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.chars().count() <= MAX_CUSTOM_SYSTEM_PROMPT_CHARS {
            return Some(trimmed.to_string());
        }
        Some(
            trimmed
                .chars()
                .take(MAX_CUSTOM_SYSTEM_PROMPT_CHARS)
                .collect(),
        )
    }
}

fn default_agent_max_iterations() -> usize {
    DEFAULT_AGENT_MAX_ITERATIONS
}

fn deserialize_agent_max_iterations<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    let value = usize::deserialize(deserializer)?;
    Ok(value.clamp(MIN_AGENT_MAX_ITERATIONS, MAX_AGENT_MAX_ITERATIONS))
}

fn default_ai_request_timeout_secs() -> u64 {
    DEFAULT_AI_REQUEST_TIMEOUT_SECS
}

fn deserialize_ai_request_timeout_secs<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    Ok(value.clamp(MIN_AI_REQUEST_TIMEOUT_SECS, MAX_AI_REQUEST_TIMEOUT_SECS))
}

impl Default for AiChatSettings {
    fn default() -> Self {
        Self {
            tool_execution_mode: AiChatToolExecutionMode::default(),
            max_iterations: default_agent_max_iterations(),
            custom_system_prompt: String::new(),
            request_timeout_secs: default_ai_request_timeout_secs(),
            last_acp_agent_id: None,
            last_backend: None,
            acp_models: HashMap::new(),
            acp_sessions: HashMap::new(),
            last_workspace_root: None,
            recent_workspace_roots: Vec::new(),
            workbench_layout: WorkbenchLayoutSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFont {
    pub path: String,
    #[serde(default)]
    pub families: Vec<String>,
    #[serde(default)]
    pub monospace_families: Vec<String>,
}

fn deserialize_custom_fonts<'de, D>(deserializer: D) -> Result<Vec<CustomFont>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum CustomFontEntry {
        Path(String),
        Font(CustomFont),
    }

    let entries = Vec::<CustomFontEntry>::deserialize(deserializer)?;
    Ok(entries
        .into_iter()
        .map(|entry| match entry {
            CustomFontEntry::Path(path) => CustomFont {
                path,
                families: Vec::new(),
                monospace_families: Vec::new(),
            },
            CustomFontEntry::Font(font) => font,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonalSyncBackendKind {
    #[default]
    Folder,
    Git,
    Webdav,
}

impl PersonalSyncBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::Git => "git",
            Self::Webdav => "webdav",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "git" => Self::Git,
            "webdav" => Self::Webdav,
            _ => Self::Folder,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncProvider {
    #[default]
    /// Navop 云同步（历史上叫 OnetCloud，持久化值见 `as_str`/`from_str`）。
    #[serde(alias = "onet_cloud")]
    NavopCloud,
    Personal,
}

impl SyncProvider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NavopCloud => "navop_cloud",
            Self::Personal => "personal",
        }
    }

    /// 兼容历史配置：旧 settings.json 写的是 "onet_cloud"，升级后仍解析为 NavopCloud。
    pub fn from_str(value: &str) -> Self {
        match value {
            "personal" => Self::Personal,
            _ => Self::NavopCloud,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalGitSyncSettings {
    #[serde(default = "default_true")]
    pub auto_push: bool,
}

impl Default for PersonalGitSyncSettings {
    fn default() -> Self {
        Self {
            auto_push: default_true(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalSyncSettings {
    #[serde(default)]
    pub backend: PersonalSyncBackendKind,
    #[serde(default)]
    pub path: String,
    #[serde(default = "default_true")]
    pub auto_sync: bool,
    #[serde(default)]
    pub git: PersonalGitSyncSettings,
    #[serde(default)]
    pub webdav: PersonalWebdavSyncSettings,
}

impl Default for PersonalSyncSettings {
    fn default() -> Self {
        Self {
            backend: PersonalSyncBackendKind::Folder,
            path: String::new(),
            auto_sync: default_true(),
            git: PersonalGitSyncSettings::default(),
            webdav: PersonalWebdavSyncSettings::default(),
        }
    }
}

// ============================================================================
// 云同步数据范围：用户可自选同步哪些类型
// ============================================================================

/// `SyncScopeSettings` 的当前 schema 版本。
///
/// 0 表示「从未初始化」（存量用户升级后的首次读取），此时按
/// [`SyncScopeSettings::default()`] 填默认值并落盘。将来新增/移除类型时递增，
/// 以便区分「用户从未设置过」与「用户显式关掉了」。
pub const SYNC_SCOPE_SCHEMA_VERSION: u32 = 1;

/// 可同步数据类型的稳定标识
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncScopeKey {
    Connection,
    Workspace,
    Credential,
    Note,
    SavedSql,
    QuickCommand,
    SftpFavorite,
    SettingsGeneral,
    SettingsDatabase,
    SettingsTerminal,
    SettingsAgent,
    SettingsMcp,
    SettingsKeybindings,
    LlmProvider,
}

impl SyncScopeKey {
    pub const ALL: &'static [SyncScopeKey] = &[
        SyncScopeKey::Connection,
        SyncScopeKey::Workspace,
        SyncScopeKey::Credential,
        SyncScopeKey::Note,
        SyncScopeKey::SavedSql,
        SyncScopeKey::QuickCommand,
        SyncScopeKey::SftpFavorite,
        SyncScopeKey::SettingsGeneral,
        SyncScopeKey::SettingsDatabase,
        SyncScopeKey::SettingsTerminal,
        SyncScopeKey::SettingsAgent,
        SyncScopeKey::SettingsMcp,
        SyncScopeKey::SettingsKeybindings,
        SyncScopeKey::LlmProvider,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connection => "connection",
            Self::Workspace => "workspace",
            Self::Credential => "credential",
            Self::Note => "note",
            Self::SavedSql => "saved_sql",
            Self::QuickCommand => "quick_command",
            Self::SftpFavorite => "sftp_favorite",
            Self::SettingsGeneral => "settings_general",
            Self::SettingsDatabase => "settings_database",
            Self::SettingsTerminal => "settings_terminal",
            Self::SettingsAgent => "settings_agent",
            Self::SettingsMcp => "settings_mcp",
            Self::SettingsKeybindings => "settings_keybindings",
            Self::LlmProvider => "llm_provider",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|key| key.as_str() == value)
    }
}

/// 同步粒度
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    /// 逐条同步：每个实体一条云端记录，有独立 ID
    Item,
    /// 整包同步：整个分组只对应一条云端记录，`cloud_id` 由 `data_type` 派生，
    /// 变更检测只用 checksum（设置类没有 `updated_at`）
    Singleton,
}

/// 勾选框的锁定方式（决定 UI 是否置灰、是否允许取消）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// 始终启用、置灰不可取消（连接 / 工作空间）：
    /// 允许取消会出现「同步已开启但没有东西在同步」的无意义状态
    AlwaysOn,
    /// 正常可勾选
    ///
    /// 历史：钥匙串 / LLM 提供商曾为 `PersonalOnly`（仅个人同步可选），
    /// 后来确认两类数据在 NavopCloud 通道同样以用户主密钥端到端加密
    /// （与连接、凭据密钥一致），已放开为双通道可勾选。
    Optional,
}

/// 一种可同步数据类型的静态描述（UI 与同步引擎共用的唯一事实来源）
pub struct SyncScopeDescriptor {
    pub key: SyncScopeKey,
    /// 对应 `CloudSyncData.data_type`
    pub data_type: &'static str,
    /// `SyncOperationQueue` 的持久化 key
    pub queue_key: &'static str,
    pub kind: SyncKind,
    pub lock: LockMode,
    /// 首次初始化时的默认值
    pub default_enabled: bool,
    pub i18n_title: &'static str,
    pub i18n_desc: &'static str,
}

impl SyncScopeDescriptor {
    /// 是否仅 Personal 通道可用
    ///
    /// 历史遗留接口：`PersonalOnly` 锁定模式已移除（钥匙串 / LLM 提供商
    /// 现已双通道可勾选），恒为 `false`。保留方法避免外部调用点扩散改动。
    pub fn personal_only(&self) -> bool {
        false
    }

    /// 用户是否可以手动取消勾选
    pub fn user_editable(&self) -> bool {
        matches!(self.lock, LockMode::Optional)
    }
}

pub const SYNC_SCOPE_DESCRIPTORS: &[SyncScopeDescriptor] = &[
    SyncScopeDescriptor {
        key: SyncScopeKey::Connection,
        data_type: data_type::CONNECTION,
        queue_key: "sync:connection",
        kind: SyncKind::Item,
        lock: LockMode::AlwaysOn,
        default_enabled: true,
        i18n_title: "Settings.Sync.Scope.connection",
        i18n_desc: "Settings.Sync.Scope.connection_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::Workspace,
        data_type: data_type::WORKSPACE,
        queue_key: "sync:workspace",
        kind: SyncKind::Item,
        lock: LockMode::AlwaysOn,
        default_enabled: true,
        i18n_title: "Settings.Sync.Scope.workspace",
        i18n_desc: "Settings.Sync.Scope.workspace_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::Credential,
        data_type: data_type::CREDENTIAL,
        queue_key: "sync:credential",
        kind: SyncKind::Item,
        lock: LockMode::Optional,
        default_enabled: true,
        i18n_title: "Settings.Sync.Scope.credential",
        i18n_desc: "Settings.Sync.Scope.credential_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::Note,
        data_type: data_type::NOTE,
        queue_key: "sync:note",
        kind: SyncKind::Item,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.note",
        i18n_desc: "Settings.Sync.Scope.note_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SavedSql,
        data_type: data_type::SAVED_SQL,
        queue_key: "sync:saved_sql",
        kind: SyncKind::Item,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.saved_sql",
        i18n_desc: "Settings.Sync.Scope.saved_sql_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::QuickCommand,
        data_type: data_type::QUICK_COMMAND,
        queue_key: "sync:quick_command",
        kind: SyncKind::Item,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.quick_command",
        i18n_desc: "Settings.Sync.Scope.quick_command_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SftpFavorite,
        data_type: data_type::SFTP_FAVORITE,
        queue_key: "sync:sftp_favorite",
        kind: SyncKind::Item,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.sftp_favorite",
        i18n_desc: "Settings.Sync.Scope.sftp_favorite_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SettingsGeneral,
        data_type: data_type::SETTINGS_GENERAL,
        queue_key: "sync:settings_general",
        kind: SyncKind::Singleton,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.settings_general",
        i18n_desc: "Settings.Sync.Scope.settings_general_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SettingsDatabase,
        data_type: data_type::SETTINGS_DATABASE,
        queue_key: "sync:settings_database",
        kind: SyncKind::Singleton,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.settings_database",
        i18n_desc: "Settings.Sync.Scope.settings_database_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SettingsTerminal,
        data_type: data_type::SETTINGS_TERMINAL,
        queue_key: "sync:settings_terminal",
        kind: SyncKind::Singleton,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.settings_terminal",
        i18n_desc: "Settings.Sync.Scope.settings_terminal_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SettingsAgent,
        data_type: data_type::SETTINGS_AGENT,
        queue_key: "sync:settings_agent",
        kind: SyncKind::Singleton,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.settings_agent",
        i18n_desc: "Settings.Sync.Scope.settings_agent_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SettingsMcp,
        data_type: data_type::SETTINGS_MCP,
        queue_key: "sync:settings_mcp",
        kind: SyncKind::Singleton,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.settings_mcp",
        i18n_desc: "Settings.Sync.Scope.settings_mcp_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::SettingsKeybindings,
        data_type: data_type::SETTINGS_KEYBINDINGS,
        queue_key: "sync:settings_keybindings",
        kind: SyncKind::Singleton,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.settings_keybindings",
        i18n_desc: "Settings.Sync.Scope.settings_keybindings_desc",
    },
    SyncScopeDescriptor {
        key: SyncScopeKey::LlmProvider,
        data_type: data_type::LLM_PROVIDER,
        queue_key: "sync:llm_provider",
        kind: SyncKind::Item,
        lock: LockMode::Optional,
        default_enabled: false,
        i18n_title: "Settings.Sync.Scope.llm_provider",
        i18n_desc: "Settings.Sync.Scope.llm_provider_desc",
    },
];

/// 按 key 取静态描述
pub fn sync_scope_descriptor(key: SyncScopeKey) -> Option<&'static SyncScopeDescriptor> {
    SYNC_SCOPE_DESCRIPTORS.iter().find(|item| item.key == key)
}

/// 用户对「同步哪些数据类型」的选择，持久化在 `settings.json`。
///
/// **本身不参与同步**（见设计文档 R7 / Q9）：它是本机偏好，同步它会让两台设备
/// 的勾选互相覆盖。因此它也不能出现在任何设置类同步白名单里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncScopeSettings {
    /// 0 = 从未初始化；1 = 当前版本
    #[serde(default)]
    pub schema_version: u32,
    /// 曾经开启过的类型（存 `SyncScopeKey::as_str()`）。
    /// 用于判断「是否首次开启」，从而决定 Personal 下是否弹 R2 确认（Q1）。
    #[serde(default)]
    pub ever_enabled: Vec<String>,
    /// 用户勾选「不再提示」后，Personal 下开启新类型不再弹确认（Q1）
    #[serde(default)]
    pub suppress_personal_warning: bool,
    #[serde(default = "default_true")]
    pub connection: bool,
    #[serde(default = "default_true")]
    pub workspace: bool,
    #[serde(default = "default_true")]
    pub credential: bool,
    #[serde(default)]
    pub note: bool,
    #[serde(default)]
    pub saved_sql: bool,
    #[serde(default)]
    pub quick_command: bool,
    #[serde(default)]
    pub sftp_favorite: bool,
    #[serde(default)]
    pub settings_general: bool,
    #[serde(default)]
    pub settings_database: bool,
    #[serde(default)]
    pub settings_terminal: bool,
    #[serde(default)]
    pub settings_agent: bool,
    #[serde(default)]
    pub settings_mcp: bool,
    #[serde(default)]
    pub settings_keybindings: bool,
    #[serde(default)]
    pub llm_provider: bool,
}

impl Default for SyncScopeSettings {
    fn default() -> Self {
        // 存量用户升级后绝不能掉数据：连接 / 工作空间 / 钥匙串保持开启（Q1）。
        // 新增 11 项统一默认关闭，避免隐私意外与旧客户端兼容性问题（R2）。
        Self {
            schema_version: SYNC_SCOPE_SCHEMA_VERSION,
            ever_enabled: Vec::new(),
            suppress_personal_warning: false,
            connection: true,
            workspace: true,
            credential: true,
            note: false,
            saved_sql: false,
            quick_command: false,
            sftp_favorite: false,
            settings_general: false,
            settings_database: false,
            settings_terminal: false,
            settings_agent: false,
            settings_mcp: false,
            settings_keybindings: false,
            llm_provider: false,
        }
    }
}

impl SyncScopeSettings {
    /// 读取某个类型的勾选状态。`LockMode::AlwaysOn` 的类型恒为 true。
    pub fn get(&self, key: SyncScopeKey) -> bool {
        if let Some(descriptor) = sync_scope_descriptor(key) {
            if matches!(descriptor.lock, LockMode::AlwaysOn) {
                return true;
            }
        }
        match key {
            SyncScopeKey::Connection => self.connection,
            SyncScopeKey::Workspace => self.workspace,
            SyncScopeKey::Credential => self.credential,
            SyncScopeKey::Note => self.note,
            SyncScopeKey::SavedSql => self.saved_sql,
            SyncScopeKey::QuickCommand => self.quick_command,
            SyncScopeKey::SftpFavorite => self.sftp_favorite,
            SyncScopeKey::SettingsGeneral => self.settings_general,
            SyncScopeKey::SettingsDatabase => self.settings_database,
            SyncScopeKey::SettingsTerminal => self.settings_terminal,
            SyncScopeKey::SettingsAgent => self.settings_agent,
            SyncScopeKey::SettingsMcp => self.settings_mcp,
            SyncScopeKey::SettingsKeybindings => self.settings_keybindings,
            SyncScopeKey::LlmProvider => self.llm_provider,
        }
    }

    /// 写入某个类型的勾选状态。`LockMode::AlwaysOn` 的类型忽略写入。
    pub fn set(&mut self, key: SyncScopeKey, enabled: bool) {
        if let Some(descriptor) = sync_scope_descriptor(key) {
            if matches!(descriptor.lock, LockMode::AlwaysOn) {
                return;
            }
        }
        let target = match key {
            SyncScopeKey::Connection => &mut self.connection,
            SyncScopeKey::Workspace => &mut self.workspace,
            SyncScopeKey::Credential => &mut self.credential,
            SyncScopeKey::Note => &mut self.note,
            SyncScopeKey::SavedSql => &mut self.saved_sql,
            SyncScopeKey::QuickCommand => &mut self.quick_command,
            SyncScopeKey::SftpFavorite => &mut self.sftp_favorite,
            SyncScopeKey::SettingsGeneral => &mut self.settings_general,
            SyncScopeKey::SettingsDatabase => &mut self.settings_database,
            SyncScopeKey::SettingsTerminal => &mut self.settings_terminal,
            SyncScopeKey::SettingsAgent => &mut self.settings_agent,
            SyncScopeKey::SettingsMcp => &mut self.settings_mcp,
            SyncScopeKey::SettingsKeybindings => &mut self.settings_keybindings,
            SyncScopeKey::LlmProvider => &mut self.llm_provider,
        };
        *target = enabled;
    }

    /// 按当前同步方式计算**实际生效**的类型集合。
    ///
    /// 历史：NavopCloud 曾剔除 `personal_only` 项（钥匙串 / LLM 提供商）；
    /// 两类数据在云端同样是用户主密钥端到端加密的密文，已放开双通道勾选，
    /// 此处不再按 provider 过滤。
    pub fn effective(&self, _provider: SyncProvider) -> Vec<SyncScopeKey> {
        SYNC_SCOPE_DESCRIPTORS
            .iter()
            .filter(|descriptor| self.get(descriptor.key))
            .map(|descriptor| descriptor.key)
            .collect()
    }

    /// 某个类型当前是否真的会参与同步
    pub fn is_active(&self, key: SyncScopeKey, provider: SyncProvider) -> bool {
        self.effective(provider).contains(&key)
    }

    /// 历史：切到 NavopCloud 时把 personal_only 项写回 false。
    ///
    /// `PersonalOnly` 锁定已移除（钥匙串 / LLM 提供商双通道可勾选），
    /// 本方法保留为空操作以兼容旧调用点；新代码不应再调用。
    pub fn force_disable_personal_only(&mut self) {}

    /// 规范化：`AlwaysOn` 恒开；schema_version 补齐。
    pub fn normalize(&mut self) {
        if self.schema_version == 0 {
            self.schema_version = SYNC_SCOPE_SCHEMA_VERSION;
        }
        for descriptor in SYNC_SCOPE_DESCRIPTORS
            .iter()
            .filter(|descriptor| matches!(descriptor.lock, LockMode::AlwaysOn))
        {
            self.set(descriptor.key, true);
        }
    }

    /// 该类型此前是否从未开启过（用于决定 Personal 下是否弹首次确认）
    pub fn is_first_enable(&self, key: SyncScopeKey) -> bool {
        !self.ever_enabled.iter().any(|item| item == key.as_str())
    }

    /// 记录「曾经开启过」
    pub fn mark_enabled(&mut self, key: SyncScopeKey) {
        if self.is_first_enable(key) {
            self.ever_enabled.push(key.as_str().to_string());
        }
    }
}

/// WebDAV 个人同步后端的连接配置。
///
/// `password` 在落盘前由调用方经 `cloud_sync::personal::seal_webdav_password` 加密，
/// 这里保存的是 `ENC:` 前缀密文而非明文；读取时用 `open_webdav_password` 还原。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalWebdavSyncSettings {
    /// WebDAV 根目录地址，例如 `https://dav.jianguoyun.com/dav/navop/`
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    /// 加密后的密码（或历史遗留的明文，读取时自动兼容）。
    #[serde(default)]
    pub password: String,
}

impl Default for PersonalWebdavSyncSettings {
    fn default() -> Self {
        Self {
            url: String::new(),
            username: String::new(),
            password: String::new(),
        }
    }
}

impl PersonalWebdavSyncSettings {
    /// 三个字段都非空才算配置完整，此时 `test_connection` / `sync_now` 才可用。
    pub fn is_complete(&self) -> bool {
        !self.url.trim().is_empty() && !self.username.trim().is_empty() && !self.password.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalTerminalProfileKind {
    #[default]
    System,
    Zsh,
    Bash,
    Fish,
    Nushell,
    PowerShell,
    Cmd,
    Wsl,
    GitBash,
    Custom,
}

impl LocalTerminalProfileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::Fish => "fish",
            Self::Nushell => "nushell",
            Self::PowerShell => "powershell",
            Self::Cmd => "cmd",
            Self::Wsl => "wsl",
            Self::GitBash => "git_bash",
            Self::Custom => "custom",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "powershell" => Self::PowerShell,
            "zsh" => Self::Zsh,
            "bash" => Self::Bash,
            "fish" => Self::Fish,
            "nushell" => Self::Nushell,
            "cmd" => Self::Cmd,
            "wsl" => Self::Wsl,
            "git_bash" => Self::GitBash,
            "custom" => Self::Custom,
            _ => Self::System,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LocalTerminalCustomProfile {
    pub id: String,
    pub name: String,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LocalTerminalProfileSettings {
    #[serde(default)]
    pub kind: LocalTerminalProfileKind,
    #[serde(default)]
    pub custom_program: String,
    #[serde(default)]
    pub custom_arguments: String,
    #[serde(default)]
    pub custom_profiles: Vec<LocalTerminalCustomProfile>,
    #[serde(default)]
    pub default_custom_profile_id: Option<String>,
}

impl LocalTerminalProfileSettings {
    pub fn effective_custom_profiles(&self) -> Vec<LocalTerminalCustomProfile> {
        let profiles: Vec<_> = self
            .custom_profiles
            .iter()
            .filter(|profile| !profile.name.trim().is_empty() && !profile.command.trim().is_empty())
            .cloned()
            .collect();
        if !profiles.is_empty() {
            return profiles;
        }
        let program = self.custom_program.trim();
        if program.is_empty() {
            return Vec::new();
        }
        let command = format_legacy_custom_command(program, self.custom_arguments.trim());
        vec![LocalTerminalCustomProfile {
            id: "legacy-custom".to_string(),
            name: program.to_string(),
            command,
        }]
    }

    pub fn selected_custom_profile(&self) -> Option<LocalTerminalCustomProfile> {
        let profiles = self.effective_custom_profiles();
        self.default_custom_profile_id
            .as_deref()
            .and_then(|id| profiles.iter().find(|profile| profile.id == id).cloned())
            .or_else(|| profiles.into_iter().next())
    }
}

fn format_legacy_custom_command(program: &str, arguments: &str) -> String {
    if arguments.is_empty() {
        program.to_string()
    } else {
        format!("{program} {arguments}")
    }
}

/// 连接侧栏默认宽度（像素），与主题 `context_sidebar_default` 保持一致。
pub const DEFAULT_CONNECTION_SIDEBAR_TREE_WIDTH: u32 = 260;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionSidebarTreeState {
    #[serde(default)]
    pub hide_empty_workspaces: bool,
    #[serde(default)]
    pub auto_hide_tree: bool,
    #[serde(default = "default_connection_sidebar_tree_width")]
    pub tree_width: u32,
}

impl Default for ConnectionSidebarTreeState {
    fn default() -> Self {
        Self {
            hide_empty_workspaces: false,
            auto_hide_tree: false,
            tree_width: DEFAULT_CONNECTION_SIDEBAR_TREE_WIDTH,
        }
    }
}

fn default_connection_sidebar_tree_width() -> u32 {
    DEFAULT_CONNECTION_SIDEBAR_TREE_WIDTH
}

/// 点击主窗口关闭按钮时的行为。
///
/// 只在系统托盘可用时生效：托盘不可用时一律回退到退出确认，不制造无法恢复的隐藏窗口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseButtonBehavior {
    /// 弹窗询问：最小化到托盘，还是退出应用（弹窗内可记住选择）
    #[default]
    Ask,
    /// 直接最小化到托盘
    MinimizeToTray,
    /// 直接走退出确认
    Quit,
}

impl CloseButtonBehavior {
    pub fn as_str(&self) -> &'static str {
        match self {
            CloseButtonBehavior::Ask => "ask",
            CloseButtonBehavior::MinimizeToTray => "minimize_to_tray",
            CloseButtonBehavior::Quit => "quit",
        }
    }

    /// 未知取值回退到 [`CloseButtonBehavior::Ask`]：旧版本写下的值不能把新版本卡死。
    pub fn from_str(value: &str) -> Self {
        match value {
            "minimize_to_tray" => CloseButtonBehavior::MinimizeToTray,
            "quit" => CloseButtonBehavior::Quit,
            _ => CloseButtonBehavior::Ask,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabDoubleClickAction {
    #[default]
    None,
    DuplicateTab,
    RenameTab,
    CloseTab,
}

impl TabDoubleClickAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            TabDoubleClickAction::None => "none",
            TabDoubleClickAction::DuplicateTab => "duplicate_tab",
            TabDoubleClickAction::RenameTab => "rename_tab",
            TabDoubleClickAction::CloseTab => "close_tab",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "duplicate_tab" => TabDoubleClickAction::DuplicateTab,
            "rename_tab" => TabDoubleClickAction::RenameTab,
            "close_tab" => TabDoubleClickAction::CloseTab,
            _ => TabDoubleClickAction::None,
        }
    }
}

/// 终端桌面通知（OSC 9 / OSC 777，如 CLI 工具的审批与完成提示）的系统弹窗策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalDesktopNotificationMode {
    /// 仅当 Navop 窗口不在前台，或通知来自非当前活动标签页时弹出系统通知（默认）。
    #[default]
    UnfocusedOrInactiveTab,
    /// 仅当 Navop 主窗口不在前台（失焦 / 最小化 / 隐藏到托盘）时弹出系统通知。
    UnfocusedWindowOnly,
    /// 总是弹出系统通知（即使当前正在查看该标签页）。
    Always,
    /// 关闭系统桌面通知（仅保留标签页状态点与悬停详情）。
    Off,
}

impl TerminalDesktopNotificationMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnfocusedOrInactiveTab => "unfocused_or_inactive_tab",
            Self::UnfocusedWindowOnly => "unfocused_window_only",
            Self::Always => "always",
            Self::Off => "off",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "unfocused_window_only" => Self::UnfocusedWindowOnly,
            "always" => Self::Always,
            "off" => Self::Off,
            _ => Self::UnfocusedOrInactiveTab,
        }
    }
}

/// 终端桌面通知在系统提示框中的停留时长。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalDesktopNotificationDuration {
    /// 较长停留（约 25 秒，对应 Windows Toast `duration="long"`，默认）。
    #[default]
    Long,
    /// 短暂提示（约 5 秒，对应 Windows Toast `duration="short"`）。
    Short,
}

impl TerminalDesktopNotificationDuration {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Short => "short",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "short" => Self::Short,
            _ => Self::Long,
        }
    }
}

/// 更新通道：稳定版 / 测试版（Beta）。
///
/// 通道只决定「去哪份更新清单里找新版本」，安装包本身仍是同一套。稳定通道读
/// `updates/latest.json`，测试通道读 `updates/beta/latest.json`，两边互不覆盖。
///
/// 设置里存的是 `Option<UpdateChannel>`：`None` 表示「跟随当前构建」——正式构建走
/// 稳定通道，带预发布后缀的构建（例如 `0.23.0-beta.2`）自动走测试通道。否则手动下载
/// 了测试版的人会因为默认值停在稳定清单上，永远收不到后续的 beta。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    /// 稳定版
    #[default]
    Stable,
    /// 测试版（Beta）
    Beta,
}

impl UpdateChannel {
    pub fn as_str(&self) -> &'static str {
        match self {
            UpdateChannel::Stable => "stable",
            UpdateChannel::Beta => "beta",
        }
    }

    /// 未知取值回退到 [`UpdateChannel::Stable`]：旧版本写下的值不能把新版本卡住。
    pub fn from_str(value: &str) -> Self {
        match value {
            "beta" => UpdateChannel::Beta,
            _ => UpdateChannel::Stable,
        }
    }

    /// 由当前版本号推断「跟随构建」时的通道：带预发布后缀即测试通道。
    pub fn from_version(version: &str) -> Self {
        if version.contains('-') {
            UpdateChannel::Beta
        } else {
            UpdateChannel::Stable
        }
    }

    /// 把「跟随构建」解析成实际通道。
    pub fn resolve(configured: Option<Self>, version: &str) -> Self {
        configured.unwrap_or_else(|| Self::from_version(version))
    }
}

/// 检查更新时优先使用的镜像源。
///
/// 选中的源只是「排在第一位」，不是「只用它」：连不上或清单缺失时仍会按内置顺序
/// 依次尝试其它源，避免用户手动选错一次就再也查不到更新。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMirror {
    /// 自动：使用内置顺序（R2 清单 → CNB 镜像 → GitHub Releases）
    #[default]
    Auto,
    /// Cloudflare 上的 JSON 清单（R2 公开域名）
    Cloudflare,
    /// GitHub Releases API
    Github,
    /// CNB 镜像
    Cnb,
}

impl UpdateMirror {
    /// 下拉框里的全部可选值，顺序即下拉展示顺序（自动排在第一位）。
    pub const ALL: [UpdateMirror; 4] = [
        UpdateMirror::Auto,
        UpdateMirror::Cloudflare,
        UpdateMirror::Cnb,
        UpdateMirror::Github,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            UpdateMirror::Auto => "auto",
            UpdateMirror::Cloudflare => "cloudflare",
            UpdateMirror::Github => "github",
            UpdateMirror::Cnb => "cnb",
        }
    }

    /// 未知取值回退到「自动」：旧版本写下的新枚举值不能让检查卡在某个不可用的源上。
    pub fn from_str(value: &str) -> Self {
        match value {
            "cloudflare" => UpdateMirror::Cloudflare,
            "github" => UpdateMirror::Github,
            "cnb" => UpdateMirror::Cnb,
            _ => UpdateMirror::Auto,
        }
    }
}

/// 日志级别，对应启动时给 tracing 装的全局过滤器。
///
/// 用户可在「设置 → 通用 → 日志」里随时切换，改完立即生效（不需要重启）；
/// 环境变量 `RUST_LOG` 仍然优先——它存在时启动阶段以环境变量为准，方便开发者
/// 临时抓一次 debug 日志而不必先进设置页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    /// 默认：只留告警与关键流程，日志文件不会涨得太快。
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    /// 写进 `EnvFilter` 的指令字符串。
    pub fn as_directive(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Trace => "trace",
        }
    }

    /// 未知取值回退到默认级别：旧版本写下的新级别不该让日志在启动时静默消失。
    pub fn from_directive(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "error" => LogLevel::Error,
            "warn" => LogLevel::Warn,
            "debug" => LogLevel::Debug,
            "trace" => LogLevel::Trace,
            _ => LogLevel::Info,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TabLight {
    Running,
    Approval,
    Completed,
    Failed,
    Activity,
    Info,
}

impl TabLight {
    pub const ALL: [Self; 6] = [
        Self::Running,
        Self::Approval,
        Self::Completed,
        Self::Failed,
        Self::Activity,
        Self::Info,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Approval => "approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Activity => "activity",
            Self::Info => "info",
        }
    }

    pub fn color(self, settings: Option<&AppSettings>, theme: &Theme) -> gpui::Hsla {
        if let Some(color) = settings
            .and_then(|s| s.tab_light_colors.get(self.key()))
            .and_then(|hex| gpui_component::try_parse_color(hex).ok())
        {
            return color;
        }
        match self {
            Self::Running => gpui::rgb(if theme.background.l < 0.5 {
                0x8197ff
            } else {
                0x4054dc
            })
            .into(),
            Self::Approval => theme.warning,
            Self::Completed => theme.success,
            Self::Failed => theme.danger,
            Self::Activity => theme.info,
            Self::Info => theme.accent,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub main_window_size: Option<MainWindowSize>,
    #[serde(default)]
    pub main_window_state: Option<MainWindowState>,
    #[serde(default)]
    pub close_button_behavior: CloseButtonBehavior,
    #[serde(default)]
    pub tab_double_click_action: TabDoubleClickAction,
    #[serde(default = "default_locale")]
    pub locale: String,
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,
    #[serde(default)]
    pub auto_switch_theme: bool,
    #[serde(default = "default_light_theme")]
    pub light_theme: String,
    #[serde(default = "default_dark_theme")]
    pub dark_theme: String,
    #[serde(default)]
    pub navop_theme_migrated: bool,
    /// 窗口背景不透明度；文字、图标和控件保持不透明。
    #[serde(default = "default_window_opacity")]
    pub window_opacity: f32,
    #[serde(default)]
    pub custom_accent_enabled: bool,
    #[serde(default = "default_custom_accent_color")]
    pub custom_accent_color: String,
    #[serde(default = "default_true")]
    pub tab_lights_enabled: bool,
    #[serde(default)]
    pub tab_light_colors: BTreeMap<String, String>,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    #[serde(default = "default_font_size")]
    pub font_size: f64,
    /// 界面缩放百分比（100 = 默认大小）。
    ///
    /// 该值会与 `font_size` 相乘作为 GPUI 的 rem 基准长度，从而整体缩放以 rem
    /// 表达的界面尺寸，效果等同于浏览器缩放，便于在 4K 等高分辨率屏幕上使用。
    #[serde(default = "default_ui_scale_percent")]
    pub ui_scale_percent: u32,
    #[serde(default = "default_monospace_font_family")]
    pub sql_editor_font_family: String,
    #[serde(default = "default_sql_editor_font_size")]
    pub sql_editor_font_size: f64,
    /// SQL 编辑器鼠标 hover 是否显示对象详情（需停留约 0.6s）。
    #[serde(default = "default_sql_editor_hover_enabled")]
    pub sql_editor_hover_enabled: bool,
    /// SQL 编辑器是否给光标所在语句描一圈 1px 边框（#589）。
    ///
    /// 默认关闭：gpui-kit 的 Frame 样式会把语句逐行文字的实际左右边界连成
    /// 一条闭合折线，多行 SQL 每行宽度参差时就变成阶梯状碎片，压住文字、
    /// 挡住光标；`#` 又只在 MySQL 方言下算注释，别的连接里 `####` 分段行会
    /// 被并进语句，一框就是一大片。需要时可在设置里单独打开。
    #[serde(default)]
    pub sql_editor_statement_frame_enabled: bool,
    #[serde(default = "default_monospace_font_family")]
    pub table_preview_font_family: String,
    /// Markdown 编辑器代码字体（行内代码、代码块、表格内代码）。
    #[serde(default = "default_monospace_font_family")]
    pub markdown_code_font_family: String,
    /// 笔记 Markdown 首次打开时的默认视图（#132）。
    #[serde(default)]
    pub notes_markdown_default_view_mode: MarkdownDefaultViewMode,
    /// 是否加密 Notes 管理的本地 Markdown/Text 文件（#212）。默认关闭。
    #[serde(default)]
    pub notes_local_encryption_enabled: bool,
    #[serde(default = "default_monospace_font_family")]
    pub terminal_font_family: String,
    #[serde(
        default,
        alias = "custom_font_paths",
        deserialize_with = "deserialize_custom_fonts"
    )]
    pub custom_fonts: Vec<CustomFont>,
    #[serde(default = "default_terminal_font_size")]
    pub terminal_font_size: f64,
    /// 终端行高相对字号的倍率，1.0 为紧凑，1.4 为默认值。
    #[serde(default = "default_terminal_line_height_scale")]
    pub terminal_line_height_scale: f32,
    #[serde(default = "default_terminal_scrollback_lines")]
    pub terminal_scrollback_lines: usize,
    #[serde(default = "default_true")]
    pub terminal_auto_copy: bool,
    #[serde(default = "default_true")]
    pub terminal_enable_autocomplete: bool,
    #[serde(default = "default_true")]
    pub terminal_show_suggestion_popup: bool,
    /// 是否在终端面板右上角显示包含分屏与录制按钮的悬浮工具条。
    #[serde(default = "default_true")]
    pub terminal_show_pane_toolbar: bool,
    /// 左右分屏时左侧窗格的默认占比百分比（10..=90，默认 50 表示 5:5 对等，30 表示 3:7）。
    #[serde(default = "default_terminal_split_ratio")]
    pub terminal_horizontal_split_ratio: u8,
    /// 上下分屏时上方窗格的默认占比百分比（10..=90，默认 50 表示 5:5 对等，30 表示 3:7）。
    #[serde(default = "default_terminal_split_ratio")]
    pub terminal_vertical_split_ratio: u8,
    /// 命令提示 / cd 补全 / 历史搜索下拉弹层的背景不透明度。
    ///
    /// 弹层背景画在终端内容之上，下层文字以 (1 - α) 的权重透进弹层：0.72
    /// 会透出 28%，与弹层自身文字的对比度同量级，亮色主题下几乎不可读
    /// （issue #73）；1.0 则完全遮挡终端内容（issue #5）。两个诉求相反，
    /// 因此暴露给用户自己定，默认 0.96（透出 4%）。
    #[serde(default = "default_terminal_suggestion_popup_opacity")]
    pub terminal_suggestion_popup_opacity: f32,
    #[serde(default = "default_true")]
    pub terminal_middle_click_paste: bool,
    #[serde(default)]
    pub terminal_right_click_paste: bool,
    #[serde(default = "default_true")]
    pub terminal_paste_image_upload: bool,
    #[serde(default = "default_true")]
    pub terminal_sync_path_with_terminal: bool,
    #[serde(default = "default_terminal_theme")]
    pub terminal_theme: String,
    #[serde(default)]
    pub terminal_cursor_blink: bool,
    /// 新建 SSH 连接与快速连接（`ssh user@host`）默认使用的终端编码（issue #345）
    #[serde(default)]
    pub terminal_default_encoding: StoredTerminalEncoding,
    /// 是否把用户键入的命令记入终端命令历史（issue #570）。
    ///
    /// 没有 shell 集成的设备（堡垒机、网络设备）上，命令历史面板只能靠键入内容补齐；
    /// 默认关闭，开启后键入的明文命令（**包括在密码提示处输入的内容**）都会入库。
    #[serde(default)]
    pub terminal_record_typed_history: bool,
    #[serde(default = "default_true")]
    pub terminal_confirm_multiline_paste: bool,
    #[serde(default = "default_true")]
    pub terminal_confirm_high_risk_command: bool,
    #[serde(default = "default_true")]
    pub terminal_auto_session_logging: bool,
    /// 选中文本后高亮可见区域内所有相同文本
    #[serde(default = "default_true")]
    pub terminal_selection_highlight: bool,
    /// 终端左边距展示每行到达时间
    #[serde(default)]
    pub terminal_show_timestamps: bool,
    /// 终端左边距展示行号
    #[serde(default)]
    pub terminal_show_line_numbers: bool,
    /// 终端桌面通知（OSC 9 / OSC 777）的系统弹窗触发策略
    #[serde(default)]
    pub terminal_desktop_notification_mode: TerminalDesktopNotificationMode,
    /// 终端桌面通知的停留时长（较长停留 / 短暂提示）
    #[serde(default)]
    pub terminal_desktop_notification_duration: TerminalDesktopNotificationDuration,
    /// 终端桌面通知弹出时是否播放系统提示音
    #[serde(default = "default_true")]
    pub terminal_desktop_notification_sound: bool,
    /// 终端侧栏各工具面板的停靠位置。
    ///
    /// 键是 `SidebarPanel::local_id()`（如 `terminal.ai-chat`），值是左 / 右 / 底。
    /// 用户从面板的「移动到」菜单改过位置后写回这里，之后新建或重启的终端侧栏沿用；
    /// 没有记录的面板保持默认右侧。
    #[serde(default)]
    pub terminal_tool_panel_placements: BTreeMap<String, SidebarPlacement>,
    /// 是否启用 tmux 控制通道集成；受连接的禁用 Shell Integration 设置约束。
    #[serde(default = "default_true")]
    pub terminal_tmux_integration: bool,
    /// 自定义 tmux socket 路径；空值表示使用 tmux 默认 socket。
    #[serde(default)]
    pub terminal_tmux_socket: String,
    #[serde(default)]
    pub local_terminal_profile: LocalTerminalProfileSettings,
    #[serde(default)]
    pub log_file_path: String,
    /// SQL 查询目录的根（issue #112 第 3 点）；留空使用配置目录下的 `queries`。
    #[serde(default)]
    pub sql_queries_dir: String,
    /// 日志级别（见 [`LogLevel`]）；空值/旧配置一律按 `info`。
    #[serde(default)]
    pub log_level: LogLevel,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
    /// 更新通道偏好；`None` 表示跟随当前构建（预发布构建自动进入测试通道）。
    #[serde(default)]
    pub update_channel: Option<UpdateChannel>,
    /// 更新镜像源偏好；`None` 表示自动选择（Cloudflare → CNB → GitHub）。
    ///
    /// 选中的镜像只排到第一位，失败时仍会依次回退到其余镜像。
    #[serde(default)]
    pub update_mirror: Option<UpdateMirror>,
    /// 插件更新提示最近一次通知的更新集合签名，用于避免每次启动都重复提示。
    #[serde(default)]
    pub plugin_update_notified_signature: Option<String>,
    /// Whether any configured synchronization provider is allowed to run.
    #[serde(default)]
    pub sync_enabled: bool,
    #[serde(default)]
    pub sync_provider: SyncProvider,
    /// 用户选择的同步数据范围。**本身不参与同步**（R7 / Q9）。
    #[serde(default)]
    pub sync_scope: SyncScopeSettings,
    #[serde(default)]
    pub global_proxy: GlobalProxySettings,
    #[serde(default)]
    pub mcp: McpSettings,
    #[serde(default)]
    pub tool_exposure: ToolExposureSettings,
    #[serde(default)]
    pub ai_chat: AiChatSettings,
    #[serde(default)]
    pub personal_sync: PersonalSyncSettings,
    #[serde(default)]
    pub remote_file_editor: RemoteFileEditorUserSettings,
    #[serde(default = "default_true")]
    pub direct_server_transfer_enabled: bool,
    /// 文件传输发生文件夹冲突时，默认把「合并」作为推荐选项（issue #176）。
    #[serde(default = "default_true")]
    pub transfer_prefer_merge_for_directories: bool,
    /// 文件传输发生同名文件冲突时，默认把「覆盖」作为推荐选项（issue #176）。
    #[serde(default = "default_true")]
    pub transfer_prefer_overwrite_for_files: bool,
    /// 文件传输面板默认打开的本地目录；为空时使用用户家目录（issue #176）。
    #[serde(default)]
    pub transfer_default_local_directory: String,
    #[serde(default)]
    pub database_open_mode: DatabaseOpenMode,
    #[serde(default)]
    pub large_text_cell_editor_open_mode: LargeTextCellEditorOpenMode,
    #[serde(default)]
    pub startup_default_page: StartupDefaultPage,
    /// 允许 Navop 接管的通用 URL scheme（`ssh://`、`sftp://` 等）。
    ///
    /// 空集合（默认）表示不接管任何通用 scheme。启用的 scheme 才会注册到系统，
    /// 避免默认抢走终端、文件管理器的既有 `ssh://`、`sftp://` 关联。
    #[serde(default)]
    pub deeplink_schemes: Vec<String>,
    /// 是否接管私有 `jms://` 深链接（JumpServer）。
    ///
    /// 这是 Navop 自有的协议，默认开启；用户可在「设置 → SSH → 链接协议」里
    /// 关掉，关掉后既不再注册系统关联，也会拒绝打开 `jms://` 链接。
    #[serde(default = "default_true")]
    pub jump_deeplink_enabled: bool,
    /// 是否要求每次启动时输入主密钥后才能访问已保存的连接
    #[serde(default)]
    pub require_master_key_on_startup: bool,
    /// 便携模式下是否在数据目录保存可自动恢复的主密钥副本
    #[serde(default)]
    pub portable_remember_master_key: bool,
    /// 自动解锁时主密钥的保存位置
    #[serde(default)]
    pub master_key_storage: MasterKeyStorage,
    /// 应用外壳与连接管理页是两个独立维度。
    #[serde(default)]
    pub app_layout: AppLayout,
    /// 界面密度只调整几何间距，不改变字体大小。
    #[serde(default)]
    pub interface_density: AppearanceDensity,
    /// Card/List/Tree 仅决定连接管理页，不决定应用外壳。
    #[serde(default = "legacy_management_view")]
    pub connection_management_view: ConnectionManagementView,
    #[serde(default)]
    pub home_connection_layout: HomeConnectionLayout,
    /// 资源宽度使用稳定资源键，避免 EntityId 变化后丢失偏好。
    #[serde(default = "default_resource_widths")]
    pub resource_widths: std::collections::HashMap<String, f32>,
    /// 首页是否显示「最近连接」分组
    #[serde(default = "default_true")]
    pub home_show_recent_connections: bool,
    /// 首页连接卡片是否在后台采集并显示远端 CPU/内存/磁盘占用（#279）。
    #[serde(default = "default_true")]
    pub home_show_host_metrics: bool,
    /// 已开启「资源监控」的连接 ID。
    ///
    /// 监控页与首页列表共用这份选择：只有在这里的连接才会建立后台采集会话，
    /// 默认空集合表示不为任何连接采集。
    #[serde(default)]
    pub monitored_connection_ids: BTreeSet<i64>,
    /// 监控页每张主机卡片的固定高度（像素），键为连接 ID；缺省时按内容自适应。
    #[serde(default)]
    pub monitor_card_heights: std::collections::HashMap<String, f32>,
    /// 连接列表排序方式
    #[serde(default)]
    pub connection_sort_order: ConnectionSortOrder,
    /// B 的应用菜单宽度独立持久化，不与连接资源栏折叠混用。
    #[serde(default = "default_true")]
    pub home_navigation_menu_expanded: bool,
    #[serde(default = "default_true")]
    pub connection_sidebar_expanded: bool,
    /// 每个资源栏各自的展开/收起偏好，键是资源栏的稳定键
    /// （`resource_mount::stable_resource_key`）。
    ///
    /// 连接树仍由 `connection_sidebar_expanded` 管：树的折叠状态归树控件自己，
    /// 这份表只管外壳托管的其它资源栏。分开存之后收起笔记目录不会顺带把数据库
    /// 对象树、AI 会话列表一起收掉。
    #[serde(default)]
    pub resource_sidebar_expanded: std::collections::HashMap<String, bool>,
    #[serde(default)]
    pub connection_sidebar_tree_state: ConnectionSidebarTreeState,
    /// 是否启用SQL查询的自动保存功能
    #[serde(default = "default_true")]
    pub enable_sql_auto_save: bool,
    /// SQL查询自动保存的间隔（秒），默认5秒
    #[serde(default = "default_auto_save_interval")]
    pub sql_auto_save_interval: f64,
    #[serde(default = "default_system_hotkey_macos")]
    pub system_hotkey_macos: String,
    #[serde(default = "default_system_hotkey_other")]
    pub system_hotkey_other: String,
    /// 表格行高（像素），默认44
    #[serde(default = "default_table_row_height")]
    pub table_row_height: u32,
    /// 数据表格的显示方式：网格（默认）或纵向「列：值」
    #[serde(default)]
    pub table_view_mode: TableViewMode,
    /// 在数据表格列头下方常驻显示字段注释，默认关闭
    #[serde(default)]
    pub table_show_column_comment: bool,
    /// SQL 查询默认最大返回行数，0 表示不限制
    #[serde(default = "default_sql_query_max_rows")]
    pub sql_query_max_rows: u32,
    /// 导出/转储 SQL 时每一条 INSERT 语句合并的数据行数，`1` 表示一行一条语句。
    ///
    /// 用作「导出 SQL 文件」窗口里该参数的初始值，并在每次导出时写回，默认与
    /// Navicat 的「每条语句的数据行数」一致（100）。
    #[serde(default = "default_sql_export_rows_per_statement")]
    pub sql_export_rows_per_statement: usize,
    /// 新建数据库对话框里记住的授权角色；留空表示不授权。
    ///
    /// 建库成功后用于在该库里执行 schema 级授权，下次打开对话框时回填。
    #[serde(default)]
    pub create_database_grant_role: String,

    /// 新建数据库对话框「建库后自动授权」开关的状态。
    ///
    /// 开启时建库成功后会把 public schema 的使用/建表权限授给与库同名的角色，
    /// 下次打开对话框时沿用上次的选择。
    #[serde(default = "default_create_database_grant_enabled")]
    pub create_database_grant_enabled: bool,
    /// SQL 美化格式化设置
    #[serde(default)]
    pub sql_format: SqlFormatSettings,
    #[serde(default)]
    pub custom_keybindings: HashMap<String, Vec<String>>,
}

pub(crate) const DEFAULT_SYSTEM_HOTKEY_MACOS: &str = "cmd-alt-m";
pub(crate) const DEFAULT_SYSTEM_HOTKEY_OTHER: &str = "ctrl-alt-m";
pub const DEFAULT_SQL_QUERY_MAX_ROWS: u32 = 1000;
/// SQL 导出每条语句默认合并的数据行数，与 Navicat 的默认值一致。
pub const DEFAULT_SQL_EXPORT_ROWS_PER_STATEMENT: usize = 100;
pub const DEFAULT_TERMINAL_THEME: &str = "application";

fn default_font_family() -> String {
    "Arial".to_string()
}

fn default_locale() -> String {
    LOCALE_SYSTEM.to_string()
}

fn default_theme_mode() -> String {
    "light".to_string()
}

fn default_light_theme() -> String {
    "Navop Light".to_string()
}

fn default_dark_theme() -> String {
    "Navop Dark".to_string()
}

fn default_window_opacity() -> f32 {
    1.0
}

fn default_custom_accent_color() -> String {
    "#3b82f6".to_string()
}

fn default_font_size() -> f64 {
    14.0
}

/// 界面缩放允许的最小百分比。
pub const UI_SCALE_PERCENT_MIN: u32 = 50;

/// 界面缩放允许的最大百分比。
pub const UI_SCALE_PERCENT_MAX: u32 = 300;

/// 界面缩放的默认值（百分比）。
fn default_ui_scale_percent() -> u32 {
    100
}

fn default_sql_editor_font_size() -> f64 {
    14.0
}

/// hover 默认关闭：用户此前反馈鼠标滑过即弹详情太吵，需在设置里显式开启。
fn default_sql_editor_hover_enabled() -> bool {
    false
}

fn default_monospace_font_family() -> String {
    default_grid_monospace_font_family().to_string()
}

pub fn default_grid_monospace_font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

fn grid_monospace_resolution_candidates() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &[
            "Menlo",
            "Monaco",
            "SF Mono",
            "Courier New",
            "Fira Code",
            "JetBrains Mono",
            "Source Code Pro",
            "Cascadia Code",
            "Hack",
            "IBM Plex Mono",
        ]
    } else if cfg!(target_os = "windows") {
        &[
            "Consolas",
            "Cascadia Mono",
            "Cascadia Code",
            "Courier New",
            "Lucida Console",
            "Fira Code",
            "JetBrains Mono",
            "Source Code Pro",
            "Hack",
            "IBM Plex Mono",
        ]
    } else {
        &[
            "DejaVu Sans Mono",
            "Ubuntu Mono",
            "Liberation Mono",
            "Courier New",
            "Fira Code",
            "JetBrains Mono",
            "Source Code Pro",
            "Cascadia Code",
            "Hack",
            "IBM Plex Mono",
        ]
    }
}

fn is_fallback_only_grid_font(font: &str) -> bool {
    [
        "Apple Color Emoji",
        "Apple Symbols",
        "Heiti SC",
        "Hiragino Sans GB",
        "Kaiti SC",
        "Microsoft YaHei",
        "Noto Color Emoji",
        "Noto Sans CJK SC",
        "Noto Sans Mono CJK SC",
        "Noto Sans SC",
        "Noto Serif CJK SC",
        "PingFang SC",
        "PingFang TC",
        "Segoe UI Emoji",
        "SimSun",
        "Songti SC",
        "Source Han Mono SC",
        "Source Han Sans SC",
        "WenQuanYi Micro Hei",
    ]
    .iter()
    .any(|fallback| fallback.eq_ignore_ascii_case(font.trim()))
}

pub fn is_supported_grid_monospace_font(font: &str) -> bool {
    let font = font.trim();
    !font.is_empty() && !is_fallback_only_grid_font(font)
}

pub fn normalize_grid_monospace_font_family(font: &str) -> String {
    let font = font.trim();
    if is_supported_grid_monospace_font(font) {
        return font.to_string();
    }
    default_grid_monospace_font_family().to_string()
}

pub fn is_installed_font_family(font: &str, installed_font_names: &[String]) -> bool {
    let font = font.trim();
    !font.is_empty()
        && installed_font_names
            .iter()
            .any(|installed| installed.trim().eq_ignore_ascii_case(font))
}

/// 等宽字体下拉选项：内置精选 + 用户导入的等宽家族 + 系统已装字体。
///
/// 设置中心里「SQL 编辑器字体」「表格预览字体」「终端字体」共用这一份逻辑，
/// 免得三处各自维护一套合并规则、选到不一样的字体。
///
/// 返回 `(家族名, 是否已安装)`；标签文案（尤其是「未安装」提示）交给调用方，
/// 因为设置页分属不同 crate，i18n 方式不一样。
pub fn monospace_font_options(
    builtin_families: &[&str],
    installed_font_names: &[String],
    custom_monospace_families: &[String],
) -> Vec<(String, bool)> {
    let mut options = Vec::new();

    for family in builtin_families {
        let family = family.trim();
        if is_supported_grid_monospace_font(family)
            && !options.iter().any(|(value, _)| value == family)
        {
            options.push((
                family.to_string(),
                is_installed_font_family(family, installed_font_names),
            ));
        }
    }

    for family in custom_monospace_families {
        let family = family.trim();
        if is_supported_grid_monospace_font(family)
            && !options.iter().any(|(value, _)| value == family)
        {
            options.push((
                family.to_string(),
                is_installed_font_family(family, installed_font_names),
            ));
        }
    }

    for family in installed_font_names {
        let family = family.trim();
        // 系统字体集合里混着 fallback-only 的 CJK 界面字体，选进去会被
        // `normalize_grid_monospace_font_family` 静默改回默认值，直接不列。
        if is_supported_grid_monospace_font(family)
            && !options
                .iter()
                .any(|(value, _)| value.eq_ignore_ascii_case(family))
        {
            options.push((family.to_string(), true));
        }
    }

    options
}

pub fn resolve_installed_grid_monospace_font_family(
    font_family: &str,
    installed_font_names: &[String],
) -> String {
    let normalized = normalize_grid_monospace_font_family(font_family);
    if is_installed_font_family(&normalized, installed_font_names) {
        return normalized;
    }

    grid_monospace_resolution_candidates()
        .iter()
        .copied()
        .find(|candidate| is_installed_font_family(candidate, installed_font_names))
        .unwrap_or(default_grid_monospace_font_family())
        .to_string()
}

pub fn default_grid_font_fallback_families() -> Vec<String> {
    if cfg!(target_os = "macos") {
        vec![
            "PingFang SC",
            "PingFang TC",
            "Hiragino Sans GB",
            "Noto Sans CJK SC",
            "Noto Sans Mono CJK SC",
            "Source Han Sans SC",
            "Source Han Mono SC",
            "Apple Color Emoji",
            "Apple Symbols",
        ]
    } else if cfg!(target_os = "windows") {
        vec![
            "Microsoft YaHei",
            "SimSun",
            "Noto Sans CJK SC",
            "Noto Sans Mono CJK SC",
            "Source Han Sans SC",
            "Source Han Mono SC",
            "Segoe UI Emoji",
        ]
    } else {
        vec![
            "Noto Sans CJK SC",
            "Noto Sans Mono CJK SC",
            "Source Han Sans SC",
            "Source Han Mono SC",
            "WenQuanYi Micro Hei",
            "Noto Color Emoji",
        ]
    }
    .into_iter()
    .map(str::to_string)
    .collect()
}

pub fn grid_monospace_font(font_family: &str) -> Font {
    let mut font = font(normalize_grid_monospace_font_family(font_family));
    font.fallbacks = Some(FontFallbacks::from_fonts(
        default_grid_font_fallback_families(),
    ));
    font
}

pub fn installed_grid_monospace_font(font_family: &str, installed_font_names: &[String]) -> Font {
    let mut font = font(resolve_installed_grid_monospace_font_family(
        font_family,
        installed_font_names,
    ));
    font.fallbacks = Some(FontFallbacks::from_fonts(
        default_grid_font_fallback_families(),
    ));
    font
}

fn default_terminal_font_size() -> f64 {
    15.0
}

fn default_terminal_line_height_scale() -> f32 {
    AppSettings::DEFAULT_TERMINAL_LINE_HEIGHT_SCALE
}

fn default_terminal_scrollback_lines() -> usize {
    AppSettings::DEFAULT_TERMINAL_SCROLLBACK_LINES
}

fn default_terminal_suggestion_popup_opacity() -> f32 {
    AppSettings::DEFAULT_TERMINAL_SUGGESTION_POPUP_OPACITY
}

fn default_terminal_theme() -> String {
    DEFAULT_TERMINAL_THEME.to_string()
}

fn default_true() -> bool {
    true
}

pub const MIN_TERMINAL_SPLIT_RATIO: u8 = 10;
pub const MAX_TERMINAL_SPLIT_RATIO: u8 = 90;
pub const DEFAULT_TERMINAL_SPLIT_RATIO: u8 = 50;

pub fn clamp_terminal_split_ratio(ratio: u8) -> u8 {
    ratio.clamp(MIN_TERMINAL_SPLIT_RATIO, MAX_TERMINAL_SPLIT_RATIO)
}

fn default_terminal_split_ratio() -> u8 {
    DEFAULT_TERMINAL_SPLIT_RATIO
}

fn default_auto_save_interval() -> f64 {
    5.0
}

fn default_system_hotkey_macos() -> String {
    DEFAULT_SYSTEM_HOTKEY_MACOS.to_string()
}

fn default_system_hotkey_other() -> String {
    DEFAULT_SYSTEM_HOTKEY_OTHER.to_string()
}

fn default_table_row_height() -> u32 {
    44
}

fn default_sql_query_max_rows() -> u32 {
    DEFAULT_SQL_QUERY_MAX_ROWS
}

fn default_sql_export_rows_per_statement() -> usize {
    DEFAULT_SQL_EXPORT_ROWS_PER_STATEMENT
}

fn default_create_database_grant_enabled() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            main_window_size: None,
            main_window_state: None,
            close_button_behavior: CloseButtonBehavior::default(),
            tab_double_click_action: TabDoubleClickAction::default(),
            locale: default_locale(),
            theme_mode: default_theme_mode(),
            auto_switch_theme: false,
            light_theme: default_light_theme(),
            dark_theme: default_dark_theme(),
            navop_theme_migrated: true,
            window_opacity: default_window_opacity(),
            custom_accent_enabled: false,
            custom_accent_color: default_custom_accent_color(),
            tab_lights_enabled: true,
            tab_light_colors: BTreeMap::new(),
            font_family: default_font_family(),
            font_size: default_font_size(),
            ui_scale_percent: default_ui_scale_percent(),
            sql_editor_font_family: default_monospace_font_family(),
            sql_editor_font_size: default_sql_editor_font_size(),
            sql_editor_hover_enabled: default_sql_editor_hover_enabled(),
            sql_editor_statement_frame_enabled: false,
            table_preview_font_family: default_monospace_font_family(),
            markdown_code_font_family: default_monospace_font_family(),
            notes_markdown_default_view_mode: MarkdownDefaultViewMode::default(),
            notes_local_encryption_enabled: false,
            terminal_font_family: default_monospace_font_family(),
            custom_fonts: Vec::new(),
            terminal_font_size: default_terminal_font_size(),
            terminal_line_height_scale: default_terminal_line_height_scale(),
            terminal_scrollback_lines: default_terminal_scrollback_lines(),
            terminal_auto_copy: default_true(),
            terminal_enable_autocomplete: default_true(),
            terminal_show_suggestion_popup: default_true(),
            terminal_show_pane_toolbar: default_true(),
            terminal_horizontal_split_ratio: default_terminal_split_ratio(),
            terminal_vertical_split_ratio: default_terminal_split_ratio(),
            terminal_suggestion_popup_opacity: default_terminal_suggestion_popup_opacity(),
            terminal_middle_click_paste: default_true(),
            terminal_right_click_paste: false,
            terminal_paste_image_upload: default_true(),
            terminal_sync_path_with_terminal: true,
            terminal_theme: default_terminal_theme(),
            terminal_cursor_blink: false,
            terminal_default_encoding: StoredTerminalEncoding::Utf8,
            terminal_record_typed_history: false,
            terminal_confirm_multiline_paste: default_true(),
            terminal_confirm_high_risk_command: default_true(),
            terminal_auto_session_logging: default_true(),
            terminal_selection_highlight: default_true(),
            terminal_show_timestamps: false,
            terminal_show_line_numbers: false,
            terminal_desktop_notification_mode: TerminalDesktopNotificationMode::default(),
            terminal_desktop_notification_duration: TerminalDesktopNotificationDuration::default(),
            terminal_desktop_notification_sound: default_true(),
            terminal_tool_panel_placements: BTreeMap::new(),
            terminal_tmux_integration: true,
            terminal_tmux_socket: String::new(),
            local_terminal_profile: LocalTerminalProfileSettings::default(),
            log_file_path: String::new(),
            sql_queries_dir: String::new(),
            log_level: LogLevel::default(),
            auto_update: true,
            skipped_update_version: None,
            update_channel: None,
            update_mirror: None,
            plugin_update_notified_signature: None,
            sync_enabled: false,
            sync_provider: SyncProvider::NavopCloud,
            sync_scope: SyncScopeSettings::default(),
            global_proxy: GlobalProxySettings::default(),
            mcp: McpSettings::default(),
            tool_exposure: ToolExposureSettings::default(),
            ai_chat: AiChatSettings::default(),
            personal_sync: PersonalSyncSettings::default(),
            remote_file_editor: RemoteFileEditorUserSettings::default(),
            direct_server_transfer_enabled: true,
            transfer_prefer_merge_for_directories: true,
            transfer_prefer_overwrite_for_files: true,
            transfer_default_local_directory: String::new(),
            database_open_mode: DatabaseOpenMode::default(),
            large_text_cell_editor_open_mode: LargeTextCellEditorOpenMode::default(),
            startup_default_page: StartupDefaultPage::default(),
            deeplink_schemes: Vec::new(),
            jump_deeplink_enabled: true,
            require_master_key_on_startup: false,
            portable_remember_master_key: false,
            master_key_storage: MasterKeyStorage::SystemCredentialStore,
            app_layout: AppLayout::default(),
            connection_management_view: ConnectionManagementView::default(),
            resource_widths: default_resource_widths(),
            home_connection_layout: HomeConnectionLayout::default(),
            interface_density: AppearanceDensity::default(),
            home_show_recent_connections: true,
            home_show_host_metrics: true,
            monitored_connection_ids: BTreeSet::new(),
            monitor_card_heights: std::collections::HashMap::new(),
            connection_sort_order: ConnectionSortOrder::default(),
            home_navigation_menu_expanded: true,
            connection_sidebar_expanded: true,
            resource_sidebar_expanded: std::collections::HashMap::new(),
            connection_sidebar_tree_state: ConnectionSidebarTreeState::default(),
            enable_sql_auto_save: true,
            sql_auto_save_interval: default_auto_save_interval(),
            system_hotkey_macos: default_system_hotkey_macos(),
            system_hotkey_other: default_system_hotkey_other(),
            table_row_height: default_table_row_height(),
            table_view_mode: TableViewMode::default(),
            table_show_column_comment: false,
            sql_query_max_rows: default_sql_query_max_rows(),
            sql_export_rows_per_statement: default_sql_export_rows_per_statement(),
            create_database_grant_role: String::new(),
            create_database_grant_enabled: default_create_database_grant_enabled(),
            sql_format: SqlFormatSettings::default(),
            custom_keybindings: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MainWindowSize {
    pub width: f32,
    pub height: f32,
}

impl MainWindowSize {
    pub fn new(width: f32, height: f32) -> Option<Self> {
        (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
            .then_some(Self { width, height })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MainWindowState {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub display_uuid: Option<String>,
}

impl MainWindowState {
    pub fn new(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        display_uuid: Option<String>,
    ) -> Option<Self> {
        (x.is_finite()
            && y.is_finite()
            && width.is_finite()
            && height.is_finite()
            && width > 0.0
            && height > 0.0)
            .then_some(Self {
                x,
                y,
                width,
                height,
                display_uuid,
            })
    }
}

impl Global for AppSettings {}

/// 后台 Notes 读写使用的主密钥加密开关。默认关闭，旧配置不受影响。
pub fn notes_local_encryption_enabled() -> bool {
    if NOTES_LOCAL_ENCRYPTION_STATE.load(std::sync::atomic::Ordering::Acquire) == 0 {
        let _ = AppSettings::load();
    }
    NOTES_LOCAL_ENCRYPTION_STATE.load(std::sync::atomic::Ordering::Acquire) == 2
}

fn sync_notes_local_encryption_cache(settings: &AppSettings) {
    NOTES_LOCAL_ENCRYPTION_STATE.store(
        if settings.notes_local_encryption_enabled {
            2
        } else {
            1
        },
        std::sync::atomic::Ordering::Release,
    );
}

impl AppSettings {
    pub const MIN_WINDOW_OPACITY: f32 = 0.5;
    pub const MAX_WINDOW_OPACITY: f32 = 1.0;
    pub const DEFAULT_TERMINAL_LINE_HEIGHT_SCALE: f32 = 1.4;
    pub const MIN_TERMINAL_LINE_HEIGHT_SCALE: f32 = 1.0;
    pub const MAX_TERMINAL_LINE_HEIGHT_SCALE: f32 = 2.5;
    pub const DEFAULT_TERMINAL_SCROLLBACK_LINES: usize = 100_000;
    pub const MIN_TERMINAL_SCROLLBACK_LINES: usize = 1_000;
    pub const MAX_TERMINAL_SCROLLBACK_LINES: usize = 1_000_000;
    /// 命令提示下拉弹层背景不透明度的默认值：透出权重 4%。
    pub const DEFAULT_TERMINAL_SUGGESTION_POPUP_OPACITY: f32 = 0.96;
    pub const MIN_TERMINAL_SUGGESTION_POPUP_OPACITY: f32 = 0.5;
    pub const MAX_TERMINAL_SUGGESTION_POPUP_OPACITY: f32 = 1.0;

    pub fn master_key_on_startup_required(&self) -> bool {
        crate::app_paths::master_key_on_startup_required(
            self.require_master_key_on_startup,
            self.portable_remember_master_key,
        )
    }

    /// Navop 私有深链接 scheme（JumpServer），默认启用。
    pub const PRIVATE_DEEPLINK_SCHEME: &'static str = "jms";

    /// 该 scheme 是否允许打开深链接；`jms://` 由用户开关控制，默认开启。
    pub fn deeplink_scheme_enabled(&self, scheme: &str) -> bool {
        if scheme.eq_ignore_ascii_case(Self::PRIVATE_DEEPLINK_SCHEME) {
            return self.jump_deeplink_enabled;
        }
        self.deeplink_schemes
            .iter()
            .any(|enabled| enabled.eq_ignore_ascii_case(scheme))
    }

    /// 需要注册到系统的全部 scheme：私有 scheme 启用时在最前，其余按用户启用。
    pub fn enabled_deeplink_schemes(&self) -> Vec<String> {
        let mut schemes = Vec::new();
        if self.jump_deeplink_enabled {
            schemes.push(Self::PRIVATE_DEEPLINK_SCHEME.to_string());
        }
        for scheme in &self.deeplink_schemes {
            let scheme = scheme.trim();
            if scheme.is_empty()
                || schemes
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(scheme))
            {
                continue;
            }
            schemes.push(scheme.to_string());
        }
        schemes
    }

    /// 启用/停用某个 scheme；私有 `jms://` 写进独立开关，默认开启。
    pub fn set_deeplink_scheme_enabled(&mut self, scheme: &str, enabled: bool) {
        let scheme = scheme.trim();
        if scheme.is_empty() {
            return;
        }
        if scheme.eq_ignore_ascii_case(Self::PRIVATE_DEEPLINK_SCHEME) {
            self.jump_deeplink_enabled = enabled;
            return;
        }
        self.deeplink_schemes
            .retain(|known| !known.eq_ignore_ascii_case(scheme));
        if enabled {
            self.deeplink_schemes.push(scheme.to_string());
        }
    }

    fn migrate_legacy_mcp_toolsets(&mut self) {
        let Some(toolsets) = self.mcp.legacy_toolsets.take() else {
            return;
        };
        if self.tool_exposure.mcp == ToolExposureToolsetSettings::public_mcp_default() {
            self.tool_exposure.mcp = toolsets;
        }
    }

    pub fn normalize_font_settings(&mut self) {
        self.sql_editor_font_family =
            normalize_grid_monospace_font_family(&self.sql_editor_font_family);
        self.table_preview_font_family =
            normalize_grid_monospace_font_family(&self.table_preview_font_family);
        self.markdown_code_font_family =
            normalize_grid_monospace_font_family(&self.markdown_code_font_family);
        self.terminal_font_family =
            normalize_grid_monospace_font_family(&self.terminal_font_family);
    }

    pub fn normalize_appearance_settings(&mut self) {
        if !self.navop_theme_migrated {
            if self.light_theme == "Default Light" && self.dark_theme == "Default Dark" {
                self.light_theme = default_light_theme();
                self.dark_theme = default_dark_theme();
            }
            self.navop_theme_migrated = true;
        }
        if self.auto_switch_theme {
            self.theme_mode = "system".to_string();
        } else if !matches!(self.theme_mode.as_str(), "light" | "system" | "dark") {
            self.theme_mode = default_theme_mode();
        }
        self.window_opacity = self
            .window_opacity
            .clamp(Self::MIN_WINDOW_OPACITY, Self::MAX_WINDOW_OPACITY);
        if self.custom_accent_color.trim().is_empty() {
            self.custom_accent_color = default_custom_accent_color();
        }
    }

    pub fn normalize_terminal_scrollback_lines(lines: usize) -> usize {
        lines.clamp(
            Self::MIN_TERMINAL_SCROLLBACK_LINES,
            Self::MAX_TERMINAL_SCROLLBACK_LINES,
        )
    }

    pub fn normalize_terminal_line_height_scale(scale: f32) -> f32 {
        if scale.is_finite() {
            scale.clamp(
                Self::MIN_TERMINAL_LINE_HEIGHT_SCALE,
                Self::MAX_TERMINAL_LINE_HEIGHT_SCALE,
            )
        } else {
            Self::DEFAULT_TERMINAL_LINE_HEIGHT_SCALE
        }
    }

    pub fn normalize_terminal_suggestion_popup_opacity(opacity: f32) -> f32 {
        if opacity.is_finite() {
            opacity.clamp(
                Self::MIN_TERMINAL_SUGGESTION_POPUP_OPACITY,
                Self::MAX_TERMINAL_SUGGESTION_POPUP_OPACITY,
            )
        } else {
            Self::DEFAULT_TERMINAL_SUGGESTION_POPUP_OPACITY
        }
    }

    pub fn normalize_terminal_settings(&mut self) {
        self.terminal_line_height_scale =
            Self::normalize_terminal_line_height_scale(self.terminal_line_height_scale);
        self.terminal_scrollback_lines =
            Self::normalize_terminal_scrollback_lines(self.terminal_scrollback_lines);
        self.terminal_suggestion_popup_opacity = Self::normalize_terminal_suggestion_popup_opacity(
            self.terminal_suggestion_popup_opacity,
        );
        let terminal_theme = self.terminal_theme.trim();
        self.terminal_theme = if terminal_theme.is_empty() {
            default_terminal_theme()
        } else {
            terminal_theme.to_string()
        };
    }

    pub fn effective_theme_mode(&self, system_mode: ThemeMode) -> ThemeMode {
        if self.auto_switch_theme || self.theme_mode == "system" {
            system_mode
        } else if self.theme_mode == "dark" {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        }
    }

    pub fn current(cx: &App) -> Self {
        cx.try_global::<AppSettings>().cloned().unwrap_or_default()
    }

    pub fn global(cx: &App) -> &AppSettings {
        cx.global::<AppSettings>()
    }

    pub fn global_mut(cx: &mut App) -> &mut AppSettings {
        cx.global_mut::<AppSettings>()
    }

    pub fn update(cx: &mut App, update: impl FnOnce(&mut AppSettings)) {
        let mut settings = Self::current(cx);
        update(&mut settings);
        settings.normalize_font_settings();
        settings.normalize_appearance_settings();
        settings.normalize_terminal_settings();
        sync_notes_local_encryption_cache(&settings);
        cx.set_global(settings);
    }

    /// 新设置先成功落盘再广播，避免多窗口拿到一份并未保存的状态。
    pub fn try_update_and_save(
        cx: &mut App,
        update: impl FnOnce(&mut AppSettings),
    ) -> Result<(), String> {
        let mut settings = Self::current(cx);
        update(&mut settings);
        settings.normalize_font_settings();
        settings.normalize_appearance_settings();
        settings.normalize_terminal_settings();
        settings.try_save()?;
        sync_notes_local_encryption_cache(&settings);
        cx.set_global(settings);
        Ok(())
    }

    pub fn try_save(&self) -> Result<(), String> {
        if crate::app_paths::initialized_paths().is_none() {
            return Err("应用路径尚未初始化，不能保存设置".to_owned());
        }
        if LOAD_DEGRADED.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("设置文件加载失败，本次运行拒绝覆盖原设置".to_owned());
        }
        let path = Self::config_path().ok_or_else(|| "无法确定设置路径".to_owned())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let content = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        write_settings_atomically(&path, &content).map_err(|error| error.to_string())
    }

    pub(crate) fn try_save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let content = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        write_settings_atomically(path, &content).map_err(|error| error.to_string())
    }

    pub fn update_and_save(cx: &mut App, update: impl FnOnce(&mut AppSettings)) {
        let mut settings = Self::current(cx);
        update(&mut settings);
        settings.normalize_font_settings();
        settings.normalize_appearance_settings();
        settings.normalize_terminal_settings();
        settings.save();
        sync_notes_local_encryption_cache(&settings);
        cx.set_global(settings);
    }

    /// 该连接是否已开启资源监控（监控页与首页列表共用同一份选择）。
    pub fn connection_monitoring_enabled(&self, connection_id: i64) -> bool {
        self.monitored_connection_ids.contains(&connection_id)
    }

    /// 开启或关闭某连接的资源监控；返回选择是否真的发生变化。
    pub fn set_connection_monitoring(&mut self, connection_id: i64, enabled: bool) -> bool {
        if enabled {
            self.monitored_connection_ids.insert(connection_id)
        } else {
            self.monitored_connection_ids.remove(&connection_id)
        }
    }

    pub fn current_system_hotkey(&self) -> &str {
        #[cfg(target_os = "macos")]
        {
            &self.system_hotkey_macos
        }

        #[cfg(not(target_os = "macos"))]
        {
            &self.system_hotkey_other
        }
    }

    /// settings.json 的路径。云同步写盘后需要按路径重载（见 personal_sync_runtime）。
    pub fn config_path() -> Option<PathBuf> {
        get_config_dir().ok().map(|dir| dir.join("settings.json"))
    }

    pub fn load() -> Self {
        let settings = Self::config_path()
            .filter(|path| path.exists())
            .map_or_else(Self::default, |path| Self::load_from(&path));
        sync_notes_local_encryption_cache(&settings);
        settings
    }

    /// 后台同步使用的严格读取：I/O 或 schema 错误直接返回，不隔离文件、不产出默认值。
    pub fn try_load() -> Result<Self, String> {
        let path = Self::config_path().ok_or_else(|| "无法确定设置路径".to_owned())?;
        if !path.exists() {
            let settings = Self::default();
            sync_notes_local_encryption_cache(&settings);
            return Ok(settings);
        }
        Self::try_load_from(&path)
    }

    pub(crate) fn try_load_from(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let value = serde_json::from_str::<serde_json::Value>(&content)
            .map_err(|error| error.to_string())?;
        let value = migrate_layout_settings(value).map_err(|error| error.to_string())?;
        let mut settings =
            serde_json::from_value::<Self>(value).map_err(|error| error.to_string())?;
        settings.migrate_legacy_mcp_toolsets();
        settings.normalize_font_settings();
        settings.normalize_appearance_settings();
        settings.normalize_terminal_settings();
        sync_notes_local_encryption_cache(&settings);
        Ok(settings)
    }

    /// 只把 settings.json 里的 `log_file_path` 取出来，不做整份反序列化。
    ///
    /// 启动期必须在 [`Self::load`] **之前**用它初始化 tracing：否则 `load()` 里的
    /// "Failed to parse settings" 会发生在 subscriber 安装之前，被直接丢掉，生产上就只剩
    /// 「设置被还原成默认值」这个结果，永远看不到原因。
    pub fn peek_log_file_path() -> String {
        let Some(path) = Self::config_path() else {
            return String::new();
        };

        Self::peek_log_file_path_from(&path)
    }

    /// 只把 settings.json 里的 `sql_queries_dir` 取出来。
    ///
    /// 查询目录由 `get_queries_dir()` 在没有 `App` 上下文的地方解析（保存 SQL、
    /// 列目录），所以这里走磁盘直读，与 [`Self::peek_log_file_path`] 同一思路。
    pub fn peek_sql_queries_dir() -> String {
        let Some(path) = Self::config_path() else {
            return String::new();
        };

        Self::peek_sql_queries_dir_from(&path)
    }

    fn peek_sql_queries_dir_from(path: &Path) -> String {
        let Ok(content) = std::fs::read_to_string(path) else {
            return String::new();
        };

        serde_json::from_str::<serde_json::Value>(&content)
            .ok()
            .and_then(|value| {
                value
                    .get("sql_queries_dir")
                    .and_then(|dir| dir.as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    }

    /// 启动阶段只读一句配置：日志级别要在 `load()` 之前装好过滤器。
    pub fn peek_log_level() -> LogLevel {
        let Some(path) = Self::config_path() else {
            return LogLevel::default();
        };

        Self::peek_log_level_from(&path)
    }

    fn peek_log_level_from(path: &Path) -> LogLevel {
        let Ok(content) = std::fs::read_to_string(path) else {
            return LogLevel::default();
        };

        serde_json::from_str::<serde_json::Value>(&content)
            .ok()
            .and_then(|value| value.get("log_level").cloned())
            .and_then(|value| serde_json::from_value::<LogLevel>(value).ok())
            .unwrap_or_default()
    }

    fn peek_log_file_path_from(path: &Path) -> String {
        let Ok(content) = std::fs::read_to_string(path) else {
            return String::new();
        };

        serde_json::from_str::<serde_json::Value>(&content)
            .ok()
            .and_then(|value| {
                value
                    .get("log_file_path")
                    .and_then(|path| path.as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    }

    fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(content) => match serde_json::from_str::<serde_json::Value>(&content)
                .map_err(serde_json::Error::into)
                .and_then(|value| migrate_layout_settings(value).map_err(serde_json::Error::into))
                .and_then(|value| serde_json::from_value::<Self>(value))
            {
                Ok(mut settings) => {
                    info!("Settings loaded from {:?}", path);
                    settings.migrate_legacy_mcp_toolsets();
                    settings.normalize_font_settings();
                    settings.normalize_appearance_settings();
                    settings.normalize_terminal_settings();
                    settings
                }
                Err(parse_error) => {
                    // 解析失败绝不能静默回落默认值：里层是整份 `Default`，紧接着启动期任意
                    // 一次 save() 就会把用户设置全量覆盖掉，现象就是「启动后被还原成默认值」。
                    // 先把坏文件改名留作现场证据，再用 eprintln 兜底（此时 tracing 未必装好）。
                    let quarantined = quarantine_corrupt_settings(path);
                    let message = match &quarantined {
                        Some(path) => format!(
                            "Failed to parse settings: {parse_error} (坏文件已保留: {})",
                            path.display()
                        ),
                        None => format!("Failed to parse settings: {parse_error}"),
                    };
                    error!("{message}");
                    eprintln!("[settings] {message}");
                    LOAD_DEGRADED.store(true, std::sync::atomic::Ordering::Relaxed);
                    Self::default()
                }
            },
            Err(read_error) => {
                // 读不出来不等于内容坏了（可能是权限或文件被占用），保留原文件不动。
                let message = format!("Failed to read settings file: {read_error}");
                error!("{message}");
                eprintln!("[settings] {message}");
                LOAD_DEGRADED.store(true, std::sync::atomic::Ordering::Relaxed);
                Self::default()
            }
        }
    }

    /// 把整份设置写回 `settings.json`。
    ///
    /// 两道硬闸，都是为了「设置不能被静默还原」：
    ///
    /// 1. 应用路径未初始化时拒绝落盘。测试进程、命令行辅助路径、以及任何在
    ///    `initialize_app_paths` 之前触发的保存，目录都会经 `app_dirs::config_dir()`
    ///    回落成正式安装目录，一次整份原子写就把用户真实设置覆盖成默认值
    ///    （2026-11-01：`cargo test -p db_view` 的用例把 `~/.config/navop/settings.json`
    ///    写成了 `AppSettings::default()`）。
    /// 2. 本次运行是从读不出/解析不了的 settings.json 起步时拒绝落盘，避免默认值
    ///    覆盖已经被隔离成 `.corrupt-*` 的现场（下次启动会正常加载/重建）。
    pub fn save(&self) {
        if crate::app_paths::initialized_paths().is_none() {
            let message = "Refusing to save settings: application paths are not initialized, \
                 so the write target would fall back to the installed config directory";
            error!("{message}");
            eprintln!("[settings] {message}");
            return;
        }
        if LOAD_DEGRADED.load(std::sync::atomic::Ordering::Relaxed) {
            let message = "Refusing to save settings: this run started from a settings.json \
                 that could not be loaded (it has been quarantined); saving defaults would \
                 hide the cause";
            error!("{message}");
            eprintln!("[settings] {message}");
            return;
        }

        let Some(path) = Self::config_path() else {
            error!("Could not determine config path");
            return;
        };

        self.save_to(&path);
    }

    fn save_to(&self, path: &Path) {
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            error!("Failed to create config directory: {}", e);
            return;
        }

        let content = match serde_json::to_string_pretty(self) {
            Ok(content) => content,
            Err(e) => {
                error!("Failed to serialize settings: {}", e);
                return;
            }
        };

        match write_settings_atomically(path, &content) {
            Ok(()) => info!("Settings saved to {:?}", path),
            Err(write_error) => {
                let message = format!("Failed to write settings file: {write_error}");
                error!("{message}");
                eprintln!("[settings] {message}");
            }
        }
    }

    pub fn apply(&self, cx: &mut App) {
        gpui_component::set_locale(effective_locale_for_setting(&self.locale));
        crate::themes::apply_appearance(self, cx);

        // 同步自动保存配置
        self.sync_auto_save_config(cx);
    }

    /// 将通用字体设置（字号 + 字体族）应用到主题，并同步 GPUI 的 Base 层。
    ///
    /// 直接修改 `Theme` 的公共字段不会自动刷新 Base 层副本（滚动条、文本视图
    /// 默认样式等都从 Base 层读取），因此必须调用 [`Theme::sync_base`] 重建。
    fn apply_font_settings(&self, cx: &mut App) {
        let family = self.font_family.trim();
        // 自定义导入字体（通过 add_fonts 注册）在启动早期尚未进入字体列表，
        // 因此需额外从 custom_fonts 配置中判定，避免被误判为未安装。
        let is_custom_font = self.custom_fonts.iter().any(|font| {
            font.families
                .iter()
                .any(|candidate| candidate.trim().eq_ignore_ascii_case(family))
        });
        let installed = cx.text_system().all_font_names();
        let resolved = if family.is_empty()
            || (!is_custom_font && !is_installed_font_family(family, &installed))
        {
            // 未安装的字体族回退到系统 UI 字体，避免渲染异常
            ".SystemUIFont".to_string()
        } else {
            family.to_string()
        };

        let theme = Theme::global_mut(cx);
        theme.font_family = resolved.into();
        // GPUI 的 rem 基准长度取自主题字号（gpui-component 的 `Root::render` 会调用
        // `window.set_rem_size(cx.theme().font_size)`），因此把界面缩放倍率乘进字号，
        // 即可整体缩放所有以 rem 表达的字体、间距与控件尺寸。
        theme.font_size = px(self.font_size as f32 * self.ui_scale());
        Theme::sync_base(cx);
    }

    pub fn apply_font_size(&self, cx: &mut App) {
        self.apply_font_settings(cx);
    }

    /// 界面缩放倍率（1.0 表示 100%）。
    ///
    /// 超出允许范围的值会被收敛到 [`UI_SCALE_PERCENT_MIN`] /
    /// [`UI_SCALE_PERCENT_MAX`] 之间，避免产生不可用的界面尺寸。
    pub fn ui_scale(&self) -> f32 {
        self.ui_scale_percent
            .clamp(UI_SCALE_PERCENT_MIN, UI_SCALE_PERCENT_MAX) as f32
            / 100.0
    }

    /// 应用通用字体族设置到主题（设置面板修改"字体"后调用）。
    pub fn apply_font_family(&self, cx: &mut App) {
        self.apply_font_settings(cx);
    }

    /// 同步自动保存配置到全局状态
    pub fn sync_auto_save_config(&self, cx: &mut App) {
        Self::update_auto_save_config(self.enable_sql_auto_save, self.sql_auto_save_interval, cx);
    }

    /// 更新自动保存配置（静态方法，避免借用冲突）
    pub fn update_auto_save_config(enabled: bool, interval_seconds: f64, cx: &mut App) {
        if let Some(config) = cx.try_global::<AutoSaveConfig>() {
            config.set_enabled(enabled);
            config.set_interval_seconds(interval_seconds);
        }
    }
}

/// 原子写 settings.json，并在覆盖前把上一份滚进多代备份。
///
/// 直接 `fs::write` 覆盖有两个老问题：写到一半崩溃会留下半截 JSON，而半截 JSON 会让
/// [`AppSettings::load`] 走进 `Err` 分支、把整份设置回落成默认值；覆盖前也没有任何可回滚的副本。
///
/// 备份保留多代（`settings.json.bak`、`.bak.1`、`.bak.2`）：只留一代时，坏掉的默认值
/// 被启动期连续 save 两次就会把仅有的好配置顶掉，之后再无回滚可能。
/// 只在字段缺失时迁移，避免覆盖用户已经显式保存的新设置。
fn migrate_layout_settings(
    mut value: serde_json::Value,
) -> Result<serde_json::Value, serde_json::Error> {
    let Some(object) = value.as_object_mut() else {
        return Ok(value);
    };
    let legacy = object
        .get("home_connection_layout")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if !matches!(
        object.get("app_layout").and_then(serde_json::Value::as_str),
        Some("global_navigation" | "home_navigation")
    ) {
        object.insert(
            "app_layout".to_owned(),
            serde_json::Value::String("global_navigation".to_owned()),
        );
    }
    if !matches!(
        object
            .get("connection_management_view")
            .and_then(serde_json::Value::as_str),
        Some("card" | "list" | "tree" | "column")
    ) {
        let management = match legacy.as_str() {
            Some("list") => "list",
            Some("tree") => "tree",
            _ => "card",
        };
        object.insert(
            "connection_management_view".to_owned(),
            serde_json::Value::String(management.to_owned()),
        );
    }
    Ok(value)
}

fn write_settings_atomically(path: &Path, content: &str) -> std::io::Result<()> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    // 临时文件名必须每次唯一：设置会同时被 UI 线程和云同步工作线程写入，
    // 固定 `.tmp` 名的两个写入者会互相截断对方的半截内容再竞速 rename，
    // 轻则丢一次保存，重则留下半截 JSON 触发 quarantine 回默认。
    let unique = format!("{}-{:x}", std::process::id(), now_millis());
    let tmp_path = path.with_file_name(format!("{file_name}.{unique}.tmp"));
    write_settings_atomically_with_temp_path(path, &tmp_path, content)
}

fn write_settings_atomically_with_temp_path(
    path: &Path,
    tmp_path: &Path,
    content: &str,
) -> std::io::Result<()> {
    std::fs::write(tmp_path, content)?;

    if path.exists() {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("settings.json");
        rotate_settings_backups(path, file_name);
    }

    std::fs::rename(tmp_path, path)
}

/// 当前毫秒时间戳：用于生成互不冲突的临时文件名。
fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

/// 备份代数上限：`.bak`、`.bak.1`、`.bak.2`。
const SETTINGS_BACKUP_GENERATIONS: usize = 3;

fn rotate_settings_backups(path: &Path, file_name: &str) {
    let generation_path = |generation: usize| {
        if generation == 0 {
            path.with_file_name(format!("{file_name}.bak"))
        } else {
            path.with_file_name(format!("{file_name}.bak.{generation}"))
        }
    };

    let oldest = generation_path(SETTINGS_BACKUP_GENERATIONS - 1);
    if oldest.exists() {
        let _ = std::fs::remove_file(&oldest);
    }
    for generation in (0..SETTINGS_BACKUP_GENERATIONS - 1).rev() {
        let from = generation_path(generation);
        if from.exists() {
            let to = generation_path(generation + 1);
            if let Err(error) = std::fs::rename(&from, &to) {
                error!("Failed to rotate settings backup: {}", error);
            }
        }
    }

    // 备份失败不阻断主写入：保住用户这次的改动比保住旧副本更重要。
    let backup_path = generation_path(0);
    if let Err(error) = std::fs::copy(path, &backup_path) {
        error!("Failed to back up settings file: {}", error);
    }
}

/// 把无法解析的 settings.json 改名保留为 `settings.json.corrupt-<时间戳>`。
///
/// 只改名不删除：坏文件是「设置为什么被还原」的唯一现场证据。返回 `None` 表示改名失败
/// （例如目录只读），调用方此时仍按默认值启动，但下一次保存会覆盖掉原文件。
fn quarantine_corrupt_settings(path: &Path) -> Option<PathBuf> {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S");
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    let quarantined = path.with_file_name(format!("{file_name}.corrupt-{stamp}"));

    match std::fs::rename(path, &quarantined) {
        Ok(()) => Some(quarantined),
        Err(e) => {
            error!("Failed to quarantine corrupt settings file: {}", e);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::storage::StoredTerminalEncoding;
    use gpui::px;
    use gpui_component::{Theme, ThemeMode};
    use std::path::PathBuf;

    use super::{
        AiChatBackendSelection, AiChatSettings, AiChatToolExecutionMode, AppLayout, AppSettings,
        AppearanceDensity, CloseButtonBehavior, ConnectionManagementView, ConnectionSortOrder,
        CustomFont, DEFAULT_AI_REQUEST_TIMEOUT_SECS, DEFAULT_MCP_APPROVAL_TIMEOUT_MS,
        DEFAULT_SQL_EXPORT_ROWS_PER_STATEMENT, DEFAULT_TERMINAL_THEME, HomeConnectionLayout,
        LOCALE_SYSTEM, LargeTextCellEditorOpenMode, LocalTerminalProfileKind,
        LocalTerminalProfileSettings, LogLevel, MAX_AI_REQUEST_TIMEOUT_SECS,
        MAX_CUSTOM_SYSTEM_PROMPT_CHARS, MAX_RECENT_WORKSPACE_ROOTS, MAX_REMEMBERED_ACP_SESSIONS,
        MIN_AI_REQUEST_TIMEOUT_SECS, MainWindowState, MarkdownDefaultViewMode, MasterKeyStorage,
        McpPermissionMode, McpServerMode, PersonalSyncBackendKind, RemoteFileOpenMode,
        SidebarPlacement, SqlFormatSettings, SqlIndentStyle, SqlKeywordCase, StartupDefaultPage,
        SyncProvider, TabDoubleClickAction, TableViewMode, TerminalDesktopNotificationDuration,
        TerminalDesktopNotificationMode, UpdateChannel, UpdateMirror,
        default_grid_font_fallback_families, default_grid_monospace_font_family,
        grid_monospace_font, installed_grid_monospace_font, is_installed_font_family,
        migrate_layout_settings, monospace_font_options,
        resolve_installed_grid_monospace_font_family, write_settings_atomically_with_temp_path,
    };

    use super::{
        SYNC_SCOPE_DESCRIPTORS, SYNC_SCOPE_SCHEMA_VERSION, SyncScopeKey, SyncScopeSettings,
    };

    #[test]
    fn terminal_default_encoding_defaults_to_utf8() {
        assert_eq!(
            AppSettings::default().terminal_default_encoding,
            StoredTerminalEncoding::Utf8
        );
    }

    #[test]
    fn terminal_default_encoding_deserializes_from_settings_json() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"terminal_default_encoding":"gbk"}"#).expect("settings json");
        assert_eq!(
            settings.terminal_default_encoding,
            StoredTerminalEncoding::Gbk
        );

        let legacy: AppSettings = serde_json::from_str("{}").expect("legacy settings json");
        assert_eq!(
            legacy.terminal_default_encoding,
            StoredTerminalEncoding::Utf8
        );
    }

    #[test]
    fn typed_history_recording_is_opt_in() {
        assert!(!AppSettings::default().terminal_record_typed_history);
        let settings: AppSettings =
            serde_json::from_str(r#"{"terminal_record_typed_history":true}"#)
                .expect("settings json");
        assert!(settings.terminal_record_typed_history);
        let legacy: AppSettings = serde_json::from_str("{}").expect("legacy settings json");
        assert!(!legacy.terminal_record_typed_history);
    }

    #[test]
    fn app_settings_disables_sync_by_default() {
        assert!(!AppSettings::default().sync_enabled);
    }

    // ---- 同步数据范围（SyncScopeSettings） ----

    #[test]
    fn default_scope_keeps_legacy_types_on_and_new_types_off() {
        let scope = SyncScopeSettings::default();

        assert_eq!(SYNC_SCOPE_SCHEMA_VERSION, scope.schema_version);
        // 存量用户升级后绝不能掉数据
        assert!(scope.get(SyncScopeKey::Connection));
        assert!(scope.get(SyncScopeKey::Workspace));
        assert!(scope.get(SyncScopeKey::Credential));
        // 新增项统一默认关闭（Q1）
        assert!(!scope.get(SyncScopeKey::Note));
        assert!(!scope.get(SyncScopeKey::SavedSql));
        assert!(!scope.get(SyncScopeKey::QuickCommand));
        assert!(!scope.get(SyncScopeKey::SftpFavorite));
        assert!(!scope.get(SyncScopeKey::LlmProvider));
        assert!(!scope.get(SyncScopeKey::SettingsGeneral));
        assert!(!scope.get(SyncScopeKey::SettingsKeybindings));
    }

    #[test]
    fn always_on_types_cannot_be_disabled() {
        let mut scope = SyncScopeSettings::default();

        scope.set(SyncScopeKey::Connection, false);
        scope.set(SyncScopeKey::Workspace, false);

        assert!(scope.get(SyncScopeKey::Connection));
        assert!(scope.get(SyncScopeKey::Workspace));
    }

    #[test]
    fn effective_keeps_credential_and_llm_provider_for_both_providers() {
        let mut scope = SyncScopeSettings::default();
        scope.set(SyncScopeKey::LlmProvider, true);

        let personal = scope.effective(SyncProvider::Personal);
        assert!(personal.contains(&SyncScopeKey::LlmProvider));
        assert!(personal.contains(&SyncScopeKey::Credential));

        // 钥匙串 / LLM 提供商已放开双通道：NavopCloud 下同样生效
        let cloud = scope.effective(SyncProvider::NavopCloud);
        assert!(cloud.contains(&SyncScopeKey::LlmProvider));
        assert!(cloud.contains(&SyncScopeKey::Credential));
        // 其它类型不受影响
        assert!(cloud.contains(&SyncScopeKey::Connection));
    }

    #[test]
    fn force_disable_personal_only_is_now_a_noop() {
        let mut scope = SyncScopeSettings::default();
        scope.set(SyncScopeKey::Credential, true);
        scope.set(SyncScopeKey::LlmProvider, true);

        // PersonalOnly 锁定移除后为空操作：勾选状态原样保留
        scope.force_disable_personal_only();
        assert!(scope.credential);
        assert!(scope.llm_provider);
        assert!(scope.get(SyncScopeKey::Connection));
    }

    #[test]
    fn every_scope_key_has_a_descriptor_and_round_trips_through_str() {
        for key in SyncScopeKey::ALL {
            let descriptor = super::sync_scope_descriptor(*key)
                .unwrap_or_else(|| panic!("缺少 descriptor: {}", key.as_str()));
            assert_eq!(key.as_str(), descriptor.data_type);
            assert_eq!(Some(*key), SyncScopeKey::from_str(key.as_str()));
        }
        assert_eq!(SyncScopeKey::ALL.len(), SYNC_SCOPE_DESCRIPTORS.len());
    }

    #[test]
    fn legacy_settings_json_deserializes_to_default_scope() {
        // 旧版 settings.json 没有 sync_scope 字段
        let parsed: SyncScopeSettings = serde_json::from_str("{}").expect("parse empty scope");
        assert_eq!(0, parsed.schema_version);
        assert!(parsed.get(SyncScopeKey::Connection));
        assert!(!parsed.get(SyncScopeKey::Note));

        // 缺失部分字段时按 default 兜底
        let partial: SyncScopeSettings =
            serde_json::from_str(r#"{"note":true}"#).expect("parse partial scope");
        assert!(partial.get(SyncScopeKey::Note));
        assert!(partial.get(SyncScopeKey::Connection));
    }

    #[test]
    fn first_enable_tracking_drives_the_personal_confirmation() {
        let mut scope = SyncScopeSettings::default();
        assert!(scope.is_first_enable(SyncScopeKey::Note));

        scope.mark_enabled(SyncScopeKey::Note);
        assert!(!scope.is_first_enable(SyncScopeKey::Note));
        // 只影响被标记的那一项
        assert!(scope.is_first_enable(SyncScopeKey::SavedSql));
    }

    #[test]
    fn interface_density_defaults_to_normal_and_round_trips() {
        let legacy: AppSettings = serde_json::from_str("{}").expect("旧配置应保持兼容");
        assert_eq!(legacy.interface_density, AppearanceDensity::Normal);
        assert_eq!(
            AppSettings::default().interface_density,
            AppearanceDensity::Normal
        );

        for (density, serialized) in [
            (AppearanceDensity::Compact, "compact"),
            (AppearanceDensity::Normal, "normal"),
            (AppearanceDensity::Comfortable, "comfortable"),
        ] {
            assert_eq!(
                serde_json::to_value(density).expect("序列化密度"),
                serde_json::json!(serialized)
            );
            let settings: AppSettings = serde_json::from_value(serde_json::json!({
                "interface_density": serialized,
            }))
            .expect("反序列化密度");
            assert_eq!(settings.interface_density, density);
        }
    }

    #[test]
    fn deeplink_schemes_default_to_jms_only() {
        let settings = AppSettings::default();
        assert!(settings.deeplink_schemes.is_empty());
        assert!(settings.jump_deeplink_enabled);
        assert!(settings.deeplink_scheme_enabled("jms"));
        assert!(!settings.deeplink_scheme_enabled("ssh"));
        assert!(!settings.deeplink_scheme_enabled("sftp"));
        assert_eq!(vec!["jms".to_string()], settings.enabled_deeplink_schemes());
    }

    #[test]
    fn deeplink_scheme_toggles_are_case_insensitive_and_deduplicated() {
        let mut settings = AppSettings::default();
        settings.set_deeplink_scheme_enabled("SSH", true);
        settings.set_deeplink_scheme_enabled("sftp", true);
        settings.set_deeplink_scheme_enabled("ssh", true);
        assert!(settings.deeplink_scheme_enabled("ssh"));
        assert!(settings.deeplink_scheme_enabled("SFTP"));
        // 重新启用只是刷新位置，不会重复；私有 scheme 启用时在最前。
        assert_eq!(
            vec!["jms".to_string(), "sftp".to_string(), "ssh".to_string()],
            settings.enabled_deeplink_schemes()
        );

        settings.set_deeplink_scheme_enabled("ssh", false);
        assert!(!settings.deeplink_scheme_enabled("ssh"));
        assert_eq!(
            vec!["jms".to_string(), "sftp".to_string()],
            settings.enabled_deeplink_schemes()
        );

        // 私有 scheme 也能被设置关掉，并从注册清单里消失。
        settings.set_deeplink_scheme_enabled("jms", false);
        assert!(!settings.deeplink_scheme_enabled("jms"));
        assert_eq!(
            vec!["sftp".to_string()],
            settings.enabled_deeplink_schemes()
        );

        settings.set_deeplink_scheme_enabled("JMS", true);
        assert!(settings.deeplink_scheme_enabled("jms"));
        assert_eq!(
            vec!["jms".to_string(), "sftp".to_string()],
            settings.enabled_deeplink_schemes()
        );
    }

    #[test]
    fn deeplink_schemes_round_trip_through_json() {
        let mut settings = AppSettings::default();
        settings.set_deeplink_scheme_enabled("sftp", true);
        settings.set_deeplink_scheme_enabled("jms", false);
        let json = serde_json::to_string(&settings).expect("serialize");
        let restored: AppSettings = serde_json::from_str(&json).expect("deserialize");
        assert!(restored.deeplink_scheme_enabled("sftp"));
        assert!(!restored.deeplink_scheme_enabled("ssh"));
        assert!(!restored.deeplink_scheme_enabled("jms"));

        let legacy: AppSettings =
            serde_json::from_str("{}").expect("missing field falls back to the default");
        assert!(legacy.deeplink_schemes.is_empty());
        assert!(legacy.deeplink_scheme_enabled("jms"));
    }

    #[test]
    fn corrupt_settings_file_is_quarantined_instead_of_silently_reset() {
        // 回归保护：解析失败若直接回落 Default、再被启动期任意一次 save() 全量覆盖，
        // 用户的设置就永久丢失且不留任何现场证据（现象就是「启动后设置被还原」）。
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"font_size":"不是数字"}"#).expect("write corrupt settings");

        let settings = AppSettings::load_from(&path);

        assert!(
            (settings.font_size - AppSettings::default().font_size).abs() < f64::EPSILON,
            "解析失败应回落默认值"
        );
        assert!(!path.exists(), "坏文件应被改名挪走，避免下一次保存直接覆盖");

        let names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1, "临时目录里应只剩坏文件副本: {names:?}");
        assert!(
            names[0].starts_with("settings.json.corrupt-"),
            "坏文件应带 .corrupt- 前缀: {names:?}"
        );
    }

    #[test]
    fn save_writes_atomically_and_keeps_previous_file_as_backup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"font_size":21.0}"#).expect("write previous settings");

        let settings = AppSettings {
            font_size: 13.0,
            ..AppSettings::default()
        };
        settings.save_to(&path);

        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read saved settings"))
                .expect("saved settings is json");
        assert_eq!(saved["font_size"], serde_json::json!(13.0));
        let leftover_tmp: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .map(|name| name.contains(".tmp"))
                    .unwrap_or(false)
            })
            .collect();
        assert!(
            leftover_tmp.is_empty(),
            "临时文件应在 rename 后消失: {leftover_tmp:?}"
        );

        let backup: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("settings.json.bak")).expect("read backup"),
        )
        .expect("backup is json");
        assert_eq!(
            backup["font_size"],
            serde_json::json!(21.0),
            "备份应保留覆盖前的上一份内容"
        );
    }

    #[test]
    fn peek_sql_queries_dir_reads_the_configured_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"sql_queries_dir":"/tmp/navop-queries","font_size":"坏值"}"#,
        )
        .expect("write settings");

        assert_eq!(
            AppSettings::peek_sql_queries_dir_from(&path),
            "/tmp/navop-queries"
        );
    }

    #[test]
    fn peek_sql_queries_dir_is_empty_when_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"log_file_path":"/tmp/navop.log"}"#).expect("write settings");

        assert_eq!(AppSettings::peek_sql_queries_dir_from(&path), "");
    }

    #[test]
    fn peek_log_file_path_works_even_if_full_deserialize_fails() {
        // 启动期要先靠它装好 tracing，才可能看见随后 load() 的解析错误。
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"log_file_path":"/tmp/navop.log","font_size":"坏值"}"#,
        )
        .expect("write settings");

        assert_eq!(
            AppSettings::peek_log_file_path_from(&path),
            "/tmp/navop.log"
        );
        assert!(
            serde_json::from_str::<AppSettings>(
                &std::fs::read_to_string(&path).expect("read settings")
            )
            .is_err(),
            "整份反序列化应当失败，而 peek 仍要能取到日志路径"
        );
    }

    #[test]
    fn log_level_round_trips_and_degrades_to_info() {
        assert_eq!(AppSettings::default().log_level, LogLevel::Info);
        assert_eq!(LogLevel::Info.as_directive(), "info");
        assert_eq!(LogLevel::from_directive("DEBUG"), LogLevel::Debug);
        // 未知取值回退到 info：宁可多写一点日志，也不要让日志静默消失。
        assert_eq!(LogLevel::from_directive("verbose-ish"), LogLevel::Info);

        let settings: AppSettings =
            serde_json::from_str(r#"{"log_level":"trace"}"#).expect("只写日志级别的旧配置应能解析");
        assert_eq!(settings.log_level, LogLevel::Trace);

        // 启动期 peek 不能依赖整份配置解析成功，否则坏配置会把级别悄悄打回默认。
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"log_level":"debug","font_size":"坏值"}"#)
            .expect("write settings");
        assert_eq!(AppSettings::peek_log_level_from(&path), LogLevel::Debug);
        assert!(
            serde_json::from_str::<AppSettings>(
                &std::fs::read_to_string(&path).expect("read settings")
            )
            .is_err(),
            "整份反序列化应当失败，而 peek 仍要能取到日志级别"
        );
    }

    #[test]
    fn legacy_settings_with_nested_objects_still_deserialize() {
        // 回归保护：下面这些嵌套对象里存在没有 #[serde(default)] 的字段。一旦给它们新增必填
        // 字段或改类型，旧配置文件会在加载时整份回落成默认值（「设置被还原」的真凶之一）。
        let legacy = serde_json::json!({
            "font_size": 13.0,
            "main_window_state": {"x": 10.0, "y": 20.0, "width": 1200.0, "height": 800.0},
            "sql_format": {"keyword_case": "upper", "indent": "tabs"},
            "local_terminal_profile": {"kind": "system"},
            "ai_chat": {"tool_execution_mode": "manual", "max_iterations": 32},
            "unknown_field_from_a_newer_version": {"whatever": true}
        });

        let settings: AppSettings = serde_json::from_value(legacy).expect("历史配置应能解析");
        assert!((settings.font_size - 13.0).abs() < f64::EPSILON);
        assert_eq!(settings.sql_format.keyword_case, SqlKeywordCase::Upper);
        assert_eq!(settings.sql_format.indent, SqlIndentStyle::Tabs);
    }

    #[test]
    fn notes_markdown_default_view_mode_defaults_to_wysiwyg_and_round_trips() {
        assert_eq!(
            MarkdownDefaultViewMode::default(),
            MarkdownDefaultViewMode::Wysiwyg
        );
        let settings = AppSettings {
            notes_markdown_default_view_mode: MarkdownDefaultViewMode::Source,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize app settings");
        assert!(json.contains(r#""notes_markdown_default_view_mode":"source""#));
        let restored: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert_eq!(
            restored.notes_markdown_default_view_mode,
            MarkdownDefaultViewMode::Source
        );

        let legacy: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("empty deserialize");
        assert_eq!(
            legacy.notes_markdown_default_view_mode,
            MarkdownDefaultViewMode::Wysiwyg
        );
    }

    #[test]
    fn notes_local_encryption_defaults_off_and_round_trips() {
        assert!(!AppSettings::default().notes_local_encryption_enabled);
        let settings = AppSettings {
            notes_local_encryption_enabled: true,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize app settings");
        assert!(json.contains(r#""notes_local_encryption_enabled":true"#));
        let restored: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert!(restored.notes_local_encryption_enabled);

        let legacy: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("empty deserialize");
        assert!(!legacy.notes_local_encryption_enabled);
    }

    #[test]
    fn home_show_host_metrics_defaults_on_and_survives_legacy_configs() {
        // 默认开启：用户升级后无需手动打开就能在卡片上看到资源占用。
        assert!(AppSettings::default().home_show_host_metrics);

        let settings = AppSettings {
            home_show_host_metrics: false,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize app settings");
        assert!(json.contains(r#""home_show_host_metrics":false"#));
        let restored: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert!(!restored.home_show_host_metrics);

        // 旧配置缺省该字段时回退到默认开启（向后兼容）。
        let legacy_settings: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("empty deserialize");
        assert!(legacy_settings.home_show_host_metrics);
    }

    #[test]
    fn connection_monitoring_defaults_off_and_round_trips() {
        // 监控页与首页共用这份选择；默认空集合表示不为任何连接采集数据。
        let settings = AppSettings::default();
        assert!(settings.monitored_connection_ids.is_empty());
        assert!(!settings.connection_monitoring_enabled(7));

        let mut settings = AppSettings::default();
        assert!(settings.set_connection_monitoring(7, true));
        // 重复开启不产生状态变化，避免无意义的设置写盘。
        assert!(!settings.set_connection_monitoring(7, true));
        assert!(settings.connection_monitoring_enabled(7));

        let json = serde_json::to_string(&settings).expect("serialize app settings");
        assert!(json.contains(r#""monitored_connection_ids":[7]"#));
        let restored: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert!(restored.connection_monitoring_enabled(7));

        let mut disabled = restored.clone();
        assert!(disabled.set_connection_monitoring(7, false));
        assert!(!disabled.connection_monitoring_enabled(7));

        // 旧配置缺省该字段时默认不采集。
        let legacy: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("empty deserialize");
        assert!(legacy.monitored_connection_ids.is_empty());
    }

    #[test]
    fn monitor_card_heights_round_trip_and_default_empty() {
        let mut settings = AppSettings::default();
        assert!(settings.monitor_card_heights.is_empty());
        settings.monitor_card_heights.insert("7".to_string(), 320.0);

        let json = serde_json::to_string(&settings).expect("serialize app settings");
        let restored: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert_eq!(Some(&320.0), restored.monitor_card_heights.get("7"));

        let legacy: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("legacy settings");
        assert!(legacy.monitor_card_heights.is_empty());
    }

    #[test]
    fn home_show_recent_connections_defaults_on_and_round_trips() {
        // 默认开启(与历史行为一致)。
        assert!(AppSettings::default().home_show_recent_connections);

        // 关闭后序列化往返保持关闭。
        let settings = AppSettings {
            home_show_recent_connections: false,
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize app settings");
        assert!(json.contains(r#""home_show_recent_connections":false"#));
        let restored: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert!(!restored.home_show_recent_connections);

        // 旧配置文件缺省该字段时,反序列化回退到默认开启(向后兼容)。
        let legacy_settings: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("empty deserialize");
        assert!(legacy_settings.home_show_recent_connections);
    }

    #[test]
    fn sql_format_settings_default_preserves_keyword_case() {
        let settings = AppSettings::default().sql_format;
        assert_eq!(SqlKeywordCase::Preserve, settings.keyword_case);
        assert_eq!(SqlIndentStyle::TwoSpaces, settings.indent);
    }

    #[test]
    fn sql_format_settings_round_trips_and_tolerates_missing_fields() {
        let settings = SqlFormatSettings {
            keyword_case: SqlKeywordCase::Upper,
            indent: SqlIndentStyle::Tabs,
            ..SqlFormatSettings::default()
        };
        let json = serde_json::to_string(&settings).expect("serialize sql format settings");
        assert_eq!(r#"{"keyword_case":"upper","indent":"tabs"}"#, json.as_str());
        assert_eq!(settings, serde_json::from_str(&json).expect("roundtrip"));

        let partial: SqlFormatSettings =
            serde_json::from_str(r#"{"keyword_case":"lower"}"#).expect("partial deserialize");
        assert_eq!(
            SqlFormatSettings {
                keyword_case: SqlKeywordCase::Lower,
                indent: SqlIndentStyle::TwoSpaces,
                ..SqlFormatSettings::default()
            },
            partial
        );
    }

    #[test]
    fn main_window_state_accepts_valid_values() {
        let state = MainWindowState::new(100.0, -200.0, 1200.0, 800.0, Some("display-1".into()))
            .expect("valid window state");

        assert_eq!(100.0, state.x);
        assert_eq!(-200.0, state.y);
        assert_eq!(1200.0, state.width);
        assert_eq!(800.0, state.height);
        assert_eq!(Some("display-1"), state.display_uuid.as_deref());
    }

    #[test]
    fn main_window_state_rejects_non_finite_or_non_positive_values() {
        assert!(MainWindowState::new(f32::NAN, 0.0, 1200.0, 800.0, None).is_none());
        assert!(MainWindowState::new(0.0, f32::INFINITY, 1200.0, 800.0, None).is_none());
        assert!(MainWindowState::new(0.0, 0.0, 0.0, 800.0, None).is_none());
        assert!(MainWindowState::new(0.0, 0.0, 1200.0, -1.0, None).is_none());
    }

    #[test]
    fn main_window_state_round_trips_through_settings_json() {
        let mut settings = AppSettings::default();
        settings.main_window_state =
            MainWindowState::new(-1920.0, 80.0, 1200.0, 800.0, Some("display-2".into()));

        let json = serde_json::to_value(&settings).expect("serialize settings");
        let restored: AppSettings = serde_json::from_value(json).expect("deserialize settings");

        assert_eq!(settings.main_window_state, restored.main_window_state);
    }

    #[test]
    fn legacy_app_settings_default_main_window_state_to_none() {
        let settings: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("旧版设置应能反序列化");

        assert!(settings.main_window_state.is_none());
    }

    #[test]
    fn close_button_behavior_defaults_to_asking_every_time() {
        assert_eq!(
            CloseButtonBehavior::Ask,
            AppSettings::default().close_button_behavior
        );
    }

    #[test]
    fn legacy_app_settings_without_close_button_behavior_ask_every_time() {
        let settings: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("旧版设置应能反序列化");

        assert_eq!(CloseButtonBehavior::Ask, settings.close_button_behavior);
    }

    #[test]
    fn close_button_behavior_round_trips_through_settings_json() {
        for behavior in [
            CloseButtonBehavior::Ask,
            CloseButtonBehavior::MinimizeToTray,
            CloseButtonBehavior::Quit,
        ] {
            let mut settings = AppSettings::default();
            settings.close_button_behavior = behavior;

            let json = serde_json::to_value(&settings).expect("serialize settings");
            let restored: AppSettings = serde_json::from_value(json).expect("deserialize settings");

            assert_eq!(behavior, restored.close_button_behavior);
        }
    }

    #[test]
    fn close_button_behavior_strings_are_closed_and_fall_back_to_asking() {
        for behavior in [
            CloseButtonBehavior::Ask,
            CloseButtonBehavior::MinimizeToTray,
            CloseButtonBehavior::Quit,
        ] {
            assert_eq!(behavior, CloseButtonBehavior::from_str(behavior.as_str()));
        }

        // 未知取值必须回退到询问，而不是静默变成「退出应用」。
        assert_eq!(
            CloseButtonBehavior::Ask,
            CloseButtonBehavior::from_str("something_else")
        );
        assert_eq!(CloseButtonBehavior::Ask, CloseButtonBehavior::from_str(""));
    }

    #[test]
    fn tab_double_click_action_defaults_round_trips_and_falls_back() {
        assert_eq!(
            TabDoubleClickAction::None,
            AppSettings::default().tab_double_click_action
        );

        let legacy: AppSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(TabDoubleClickAction::None, legacy.tab_double_click_action);

        for action in [
            TabDoubleClickAction::None,
            TabDoubleClickAction::DuplicateTab,
            TabDoubleClickAction::RenameTab,
            TabDoubleClickAction::CloseTab,
        ] {
            let mut settings = AppSettings::default();
            settings.tab_double_click_action = action;
            let json = serde_json::to_value(&settings).unwrap();
            let restored: AppSettings = serde_json::from_value(json).unwrap();
            assert_eq!(action, restored.tab_double_click_action);
            assert_eq!(action, TabDoubleClickAction::from_str(action.as_str()));
        }

        assert_eq!(
            TabDoubleClickAction::None,
            TabDoubleClickAction::from_str("unknown_action")
        );
    }

    #[test]
    fn app_settings_enables_direct_server_transfer_by_default() {
        assert!(AppSettings::default().direct_server_transfer_enabled);
    }

    #[test]
    fn transfer_conflicts_default_to_merge_for_directories_and_overwrite_for_files() {
        let settings = AppSettings::default();

        assert!(settings.transfer_prefer_merge_for_directories);
        assert!(settings.transfer_prefer_overwrite_for_files);
    }

    #[test]
    fn transfer_default_local_directory_is_empty_by_default() {
        assert!(
            AppSettings::default()
                .transfer_default_local_directory
                .is_empty()
        );
    }

    #[test]
    fn legacy_app_settings_keep_transfer_conflict_defaults() {
        let mut value = serde_json::to_value(AppSettings::default()).expect("serialize settings");
        let object = value.as_object_mut().expect("settings object");
        object.remove("transfer_prefer_merge_for_directories");
        object.remove("transfer_prefer_overwrite_for_files");

        let settings: AppSettings = serde_json::from_value(value).expect("deserialize settings");

        assert!(settings.transfer_prefer_merge_for_directories);
        assert!(settings.transfer_prefer_overwrite_for_files);
    }

    #[test]
    fn legacy_app_settings_keep_direct_server_transfer_enabled() {
        let settings: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("旧版设置应能反序列化");

        assert!(settings.direct_server_transfer_enabled);
    }

    #[test]
    fn app_settings_deserializes_direct_server_transfer_choice() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "direct_server_transfer_enabled": false
        }))
        .expect("服务器间直接传输设置应能反序列化");

        assert!(!settings.direct_server_transfer_enabled);
    }

    #[test]
    fn legacy_app_settings_keep_sync_disabled_until_explicitly_enabled() {
        let settings: AppSettings =
            serde_json::from_value(serde_json::json!({})).expect("旧版设置应能反序列化");

        assert!(!settings.sync_enabled);
    }

    #[test]
    fn app_settings_round_trip_preserves_sync_enabled() {
        let mut settings = AppSettings::default();
        settings.sync_enabled = true;

        let json = serde_json::to_string(&settings).expect("应序列化同步总开关");
        let restored: AppSettings = serde_json::from_str(&json).expect("应反序列化同步总开关");

        assert!(restored.sync_enabled);
    }

    #[test]
    fn remote_file_editor_settings_default_to_builtin_with_conflict_check() {
        let settings = AppSettings::default();

        assert_eq!(
            RemoteFileOpenMode::BuiltIn,
            settings.remote_file_editor.open_mode
        );
        assert!(
            settings
                .remote_file_editor
                .check_remote_modified_before_upload
        );
        assert!(settings.remote_file_editor.auto_upload_external_changes);
        assert!(
            settings
                .remote_file_editor
                .default_external_editor
                .is_none()
        );
        assert!(settings.remote_file_editor.overrides.is_empty());
    }

    #[test]
    fn app_settings_deserializes_remote_file_editor_defaults() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("legacy settings should deserialize");

        assert_eq!(
            RemoteFileOpenMode::BuiltIn,
            settings.remote_file_editor.open_mode
        );
        assert!(
            settings
                .remote_file_editor
                .check_remote_modified_before_upload
        );
        assert!(settings.remote_file_editor.auto_upload_external_changes);
    }

    #[test]
    fn appearance_settings_migrate_with_safe_defaults() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "auto_switch_theme": false
        }))
        .expect("legacy appearance settings should deserialize");

        assert_eq!("light", settings.theme_mode);
        assert_eq!("Navop Light", settings.light_theme);
        assert_eq!("Navop Dark", settings.dark_theme);
        assert_eq!(1.0, settings.window_opacity);
        assert!(!settings.custom_accent_enabled);
        assert_eq!("#3b82f6", settings.custom_accent_color);
    }

    #[test]
    fn tab_lights_preserve_preferences_across_restarts() {
        let mut settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert!(settings.tab_lights_enabled);
        assert!(settings.tab_light_colors.is_empty());
        settings.tab_lights_enabled = false;
        for kind in super::TabLight::ALL {
            settings
                .tab_light_colors
                .insert(kind.key().into(), "#5500ff".into());
        }
        let saved = serde_json::to_string(&settings).unwrap();
        let restored: AppSettings = serde_json::from_str(&saved).unwrap();
        assert!(!restored.tab_lights_enabled);
        assert_eq!(restored.tab_light_colors.len(), 6);
        assert_eq!(restored.tab_light_colors, settings.tab_light_colors);
    }

    #[test]
    fn appearance_settings_normalize_opacity_and_mode() {
        let mut settings = AppSettings {
            theme_mode: "unknown".to_string(),
            window_opacity: 2.0,
            custom_accent_color: String::new(),
            ..AppSettings::default()
        };

        settings.normalize_appearance_settings();

        assert_eq!("light", settings.theme_mode);
        assert_eq!(1.0, settings.window_opacity);
        assert_eq!("#3b82f6", settings.custom_accent_color);

        settings.window_opacity = 0.1;
        settings.normalize_appearance_settings();
        assert_eq!(AppSettings::MIN_WINDOW_OPACITY, settings.window_opacity);

        settings.auto_switch_theme = true;
        settings.normalize_appearance_settings();
        assert_eq!("system", settings.theme_mode);
    }

    #[test]
    fn legacy_default_theme_pair_migrates_to_navop_once() {
        let mut settings = AppSettings {
            light_theme: "Default Light".to_string(),
            dark_theme: "Default Dark".to_string(),
            navop_theme_migrated: false,
            ..AppSettings::default()
        };

        settings.normalize_appearance_settings();
        assert_eq!("Navop Light", settings.light_theme);
        assert_eq!("Navop Dark", settings.dark_theme);

        settings.light_theme = "Default Light".to_string();
        settings.dark_theme = "Default Dark".to_string();
        settings.normalize_appearance_settings();
        assert_eq!("Default Light", settings.light_theme);
        assert_eq!("Default Dark", settings.dark_theme);
    }

    #[test]
    fn appearance_settings_resolve_light_dark_and_system_modes() {
        let mut settings = AppSettings::default();

        assert_eq!(
            ThemeMode::Light,
            settings.effective_theme_mode(ThemeMode::Dark)
        );

        settings.theme_mode = "dark".to_string();
        assert_eq!(
            ThemeMode::Dark,
            settings.effective_theme_mode(ThemeMode::Light)
        );

        settings.theme_mode = "system".to_string();
        assert_eq!(
            ThemeMode::Dark,
            settings.effective_theme_mode(ThemeMode::Dark)
        );

        settings.theme_mode = "light".to_string();
        settings.auto_switch_theme = true;
        assert_eq!(
            ThemeMode::Dark,
            settings.effective_theme_mode(ThemeMode::Dark)
        );
    }

    #[test]
    fn app_settings_deserializes_disabled_external_auto_upload() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark",
            "remote_file_editor": {
                "auto_upload_external_changes": false
            }
        }))
        .expect("settings should deserialize");

        assert!(!settings.remote_file_editor.auto_upload_external_changes);
    }

    #[test]
    fn large_text_editor_open_mode_defaults_to_sidebar_preview() {
        assert_eq!(
            LargeTextCellEditorOpenMode::from_str("unknown"),
            LargeTextCellEditorOpenMode::SidebarPreview
        );
    }

    #[test]
    fn large_text_editor_open_mode_parses_dialog() {
        assert_eq!(
            LargeTextCellEditorOpenMode::from_str("dialog"),
            LargeTextCellEditorOpenMode::Dialog
        );
    }

    #[test]
    fn app_settings_default_keeps_mcp_server_disabled() {
        let settings = AppSettings::default();

        assert!(!settings.mcp.server_enabled);
        assert_eq!(settings.mcp.server_mode, McpServerMode::Temporary);
        assert_eq!(settings.mcp.permission_mode, McpPermissionMode::Deny);
        assert_eq!(
            DEFAULT_MCP_APPROVAL_TIMEOUT_MS,
            settings.mcp.approval_timeout_ms
        );
        assert!(settings.tool_exposure.mcp.terminal);
        assert!(settings.tool_exposure.mcp.terminal_ssh_exec);
        assert!(settings.tool_exposure.mcp.terminal_exec);
        assert!(settings.tool_exposure.mcp.connections);
        assert!(!settings.tool_exposure.mcp.database);
        assert!(!settings.tool_exposure.mcp.redis);
        assert!(!settings.tool_exposure.mcp.sftp);
        assert!(!settings.tool_exposure.mcp.notes);
        assert!(settings.tool_exposure.agent.terminal);
        assert!(settings.tool_exposure.agent.terminal_ssh_exec);
        assert!(settings.tool_exposure.agent.terminal_exec);
        assert!(settings.tool_exposure.agent.connections);
        assert!(settings.tool_exposure.agent.database);
        assert!(settings.tool_exposure.agent.redis);
        assert!(settings.tool_exposure.agent.sftp);
        assert!(settings.tool_exposure.agent.notes);
    }

    #[test]
    fn mcp_permission_modes_expose_unified_profile_ids() {
        assert_eq!("safe", McpPermissionMode::Deny.profile_id());
        assert_eq!("confirm", McpPermissionMode::Ask.profile_id());
        assert_eq!("auto", McpPermissionMode::Allow.profile_id());
    }

    #[test]
    fn app_settings_default_sets_sql_query_max_rows() {
        let settings = AppSettings::default();

        assert_eq!(1000, settings.sql_query_max_rows);
    }

    #[test]
    fn app_settings_default_batches_sql_export_statements() {
        let settings = AppSettings::default();

        assert_eq!(DEFAULT_SQL_EXPORT_ROWS_PER_STATEMENT, 100);
        assert_eq!(
            DEFAULT_SQL_EXPORT_ROWS_PER_STATEMENT,
            settings.sql_export_rows_per_statement
        );
    }

    #[test]
    fn table_view_mode_round_trips_between_str_and_enum() {
        // 设置页下拉用字符串读写，枚举与字符串必须一一对应；
        // 认不出的值一律退回网格，避免坏掉的配置把表格渲成空白。
        assert_eq!("grid", TableViewMode::Grid.as_str());
        assert_eq!("vertical", TableViewMode::Vertical.as_str());
        assert_eq!(TableViewMode::Grid, TableViewMode::from_str("grid"));
        assert_eq!(TableViewMode::Vertical, TableViewMode::from_str("vertical"));
        assert_eq!(TableViewMode::Grid, TableViewMode::from_str("unknown"));
        assert!(!TableViewMode::Grid.is_vertical());
        assert!(TableViewMode::Vertical.is_vertical());
    }

    #[test]
    fn app_settings_defaults_to_the_grid_view() {
        let settings = AppSettings::default();

        assert_eq!(TableViewMode::Grid, settings.table_view_mode);
    }

    #[test]
    fn app_settings_deserializes_missing_table_view_mode_as_grid() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("缺少 table_view_mode 的旧版 settings.json 应能读取");

        assert_eq!(TableViewMode::Grid, settings.table_view_mode);
    }

    #[test]
    fn app_settings_deserializes_the_vertical_table_view_mode() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "table_view_mode": "vertical"
        }))
        .expect("table_view_mode 应能从 settings.json 读回");

        assert_eq!(TableViewMode::Vertical, settings.table_view_mode);
    }

    #[test]
    fn table_column_comment_is_off_by_default_and_round_trips() {
        assert!(
            !AppSettings::default().table_show_column_comment,
            "列头注释行默认关闭"
        );

        let legacy: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "table_row_height": 44
        }))
        .expect("缺少 table_show_column_comment 的旧版 settings.json 应能读取");
        assert!(!legacy.table_show_column_comment);

        let enabled: AppSettings = serde_json::from_value(serde_json::json!({
            "table_show_column_comment": true
        }))
        .expect("table_show_column_comment 应能从 settings.json 读回");
        assert!(enabled.table_show_column_comment);
    }

    #[test]
    fn app_settings_default_enables_terminal_file_manager_path_sync() {
        let settings = AppSettings::default();

        assert!(settings.terminal_sync_path_with_terminal);
    }

    #[test]
    fn app_settings_deserializes_terminal_file_manager_path_sync_enabled_by_default() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert!(settings.terminal_sync_path_with_terminal);
    }

    #[test]
    fn app_settings_disables_terminal_right_click_paste_by_default() {
        let settings = AppSettings::default();

        assert!(!settings.terminal_right_click_paste);
    }

    #[test]
    fn app_settings_enables_terminal_paste_image_upload_by_default() {
        let settings = AppSettings::default();

        assert!(settings.terminal_paste_image_upload);
    }

    #[test]
    fn app_settings_default_opens_home_on_startup() {
        let settings = AppSettings::default();

        assert_eq!(StartupDefaultPage::Home, settings.startup_default_page);
    }

    #[test]
    fn ui_scale_defaults_to_identity_and_clamps_out_of_range_values() {
        let mut settings = AppSettings::default();
        assert_eq!(100, settings.ui_scale_percent);
        assert!((settings.ui_scale() - 1.0).abs() < f32::EPSILON);

        settings.ui_scale_percent = 150;
        assert!((settings.ui_scale() - 1.5).abs() < f32::EPSILON);

        settings.ui_scale_percent = 10;
        let min_scale = super::UI_SCALE_PERCENT_MIN as f32 / 100.0;
        assert!((settings.ui_scale() - min_scale).abs() < f32::EPSILON);

        settings.ui_scale_percent = 10_000;
        let max_scale = super::UI_SCALE_PERCENT_MAX as f32 / 100.0;
        assert!((settings.ui_scale() - max_scale).abs() < f32::EPSILON);
    }

    #[test]
    fn ui_scale_percent_is_read_from_persisted_settings() {
        let settings: AppSettings = serde_json::from_str(r#"{ "ui_scale_percent": 175 }"#)
            .expect("ui_scale_percent 应能读取");
        assert_eq!(175, settings.ui_scale_percent);
        assert!((settings.ui_scale() - 1.75).abs() < f32::EPSILON);

        // 旧配置文件缺少该字段时应回落到 100%。
        let legacy: AppSettings = serde_json::from_str("{}").expect("旧配置应能读取");
        assert_eq!(100, legacy.ui_scale_percent);
    }

    #[test]
    fn ai_chat_custom_system_prompt_defaults_to_empty_for_legacy_configs() {
        let settings: AiChatSettings =
            serde_json::from_str(r#"{ "max_iterations": 32 }"#).expect("旧配置应能读取");
        assert_eq!(String::new(), settings.custom_system_prompt);
        assert_eq!(None, settings.effective_custom_system_prompt());
    }

    #[test]
    fn ai_chat_custom_system_prompt_trims_blank_values_to_none() {
        let mut settings = AiChatSettings::default();
        settings.custom_system_prompt = "   ".to_string();
        assert_eq!(None, settings.effective_custom_system_prompt());

        settings.custom_system_prompt = "  始终用 DBA 视角回答。\n".to_string();
        assert_eq!(
            Some("始终用 DBA 视角回答。".to_string()),
            settings.effective_custom_system_prompt()
        );
    }

    #[test]
    fn ai_chat_custom_system_prompt_clamps_overlong_values() {
        let mut settings = AiChatSettings::default();
        settings.custom_system_prompt = "好".repeat(MAX_CUSTOM_SYSTEM_PROMPT_CHARS + 100);
        let effective = settings
            .effective_custom_system_prompt()
            .expect("非空内容应返回 Some");
        assert_eq!(MAX_CUSTOM_SYSTEM_PROMPT_CHARS, effective.chars().count());

        // 边界长度不截断。
        settings.custom_system_prompt = "x".repeat(MAX_CUSTOM_SYSTEM_PROMPT_CHARS);
        assert_eq!(
            MAX_CUSTOM_SYSTEM_PROMPT_CHARS,
            settings
                .effective_custom_system_prompt()
                .expect("边界长度应返回 Some")
                .chars()
                .count()
        );
    }

    #[test]
    fn app_settings_does_not_require_master_key_on_startup_by_default() {
        assert!(!AppSettings::default().require_master_key_on_startup);
    }

    #[test]
    fn app_settings_deserializes_master_key_startup_lock() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "require_master_key_on_startup": true
        }))
        .expect("require_master_key_on_startup 应能读取");

        assert!(settings.require_master_key_on_startup);
    }

    #[test]
    fn app_settings_does_not_remember_portable_master_key_by_default() {
        assert!(!AppSettings::default().portable_remember_master_key);
    }

    #[test]
    fn legacy_settings_keep_portable_master_key_persistence_disabled() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "require_master_key_on_startup": false
        }))
        .expect("旧设置应能安全迁移");

        assert!(!settings.portable_remember_master_key);
    }

    #[test]
    fn app_settings_deserializes_portable_master_key_persistence_choice() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "portable_remember_master_key": true
        }))
        .expect("portable_remember_master_key 应能读取");

        assert!(settings.portable_remember_master_key);
    }

    #[test]
    fn app_settings_defaults_to_system_credential_store() {
        assert_eq!(
            MasterKeyStorage::SystemCredentialStore,
            AppSettings::default().master_key_storage
        );
    }

    #[test]
    fn legacy_settings_default_to_system_credential_store() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "require_master_key_on_startup": true
        }))
        .expect("旧设置应能安全迁移");

        assert_eq!(
            MasterKeyStorage::SystemCredentialStore,
            settings.master_key_storage
        );
    }

    #[test]
    fn app_settings_deserializes_local_file_master_key_storage() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "master_key_storage": "local_file"
        }))
        .expect("master_key_storage 应能读取");

        assert_eq!(MasterKeyStorage::LocalFile, settings.master_key_storage);
    }

    #[test]
    fn app_settings_defaults_to_global_navigation_and_expanded_sidebar() {
        let settings = AppSettings::default();

        assert_eq!(
            HomeConnectionLayout::Navigation,
            settings.home_connection_layout
        );
        assert_eq!(ConnectionSortOrder::Natural, settings.connection_sort_order);
        assert!(settings.connection_sidebar_expanded);
    }

    #[test]
    fn connection_sort_order_round_trips_via_value() {
        assert_eq!("natural", ConnectionSortOrder::Natural.as_str());
        assert_eq!("lru", ConnectionSortOrder::Lru.as_str());
        assert_eq!("manual", ConnectionSortOrder::Manual.as_str());
        assert_eq!(
            ConnectionSortOrder::Lru,
            ConnectionSortOrder::from_value("lru")
        );
        assert_eq!(
            ConnectionSortOrder::Manual,
            ConnectionSortOrder::from_value("manual")
        );
        assert_eq!(
            ConnectionSortOrder::Natural,
            ConnectionSortOrder::from_value("natural")
        );
        assert_eq!(
            ConnectionSortOrder::Natural,
            ConnectionSortOrder::from_value("unknown")
        );
    }

    #[test]
    fn resource_sidebar_expanded_state_is_per_resource() {
        // 老配置里没有这张表：读出来是空的，由外壳按「默认展开」兜底。
        let legacy: AppSettings = serde_json::from_value(serde_json::json!({
            "connection_sidebar_expanded": false
        }))
        .expect("旧配置应能读");
        assert!(legacy.resource_sidebar_expanded.is_empty());

        let mut settings = AppSettings::default();
        // 连接树收起、笔记目录仍然收起自己那份，两者互不覆盖。
        settings.connection_sidebar_expanded = false;
        settings
            .resource_sidebar_expanded
            .insert("notes".to_owned(), false);
        let saved = serde_json::to_value(&settings).unwrap();
        let restored: AppSettings = serde_json::from_value(saved).unwrap();
        assert_eq!(
            Some(&false),
            restored.resource_sidebar_expanded.get("notes")
        );
        assert!(
            restored
                .resource_sidebar_expanded
                .get("db_objects")
                .is_none(),
            "只收起的笔记目录不能顺带把数据库对象树也写成收起"
        );
        assert!(
            !restored.connection_sidebar_expanded,
            "连接树的折叠位仍然只由 connection_sidebar_expanded 表达"
        );
    }

    #[test]
    fn app_settings_deserializes_connection_sort_order() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "connection_sort_order": "lru"
        }))
        .expect("connection_sort_order 应能读取");

        assert_eq!(ConnectionSortOrder::Lru, settings.connection_sort_order);
    }

    #[test]
    fn app_settings_deserializes_connection_display_preferences() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "home_connection_layout": "list",
            "home_page_style": "legacy",
            "connection_sidebar_expanded": false
        }))
        .expect("connection display preferences should deserialize");

        assert_eq!(HomeConnectionLayout::List, settings.home_connection_layout);
        assert!(!settings.connection_sidebar_expanded);
        assert!(!settings.connection_sidebar_tree_state.hide_empty_workspaces);
    }

    #[test]
    fn retired_home_styles_preserve_sidebar_preferences() {
        for style in [None, Some("legacy"), Some("modern")] {
            let mut json = serde_json::json!({
                "connection_sidebar_expanded": false,
                "connection_sidebar_tree_state": {
                    "tree_width": 348, "auto_hide_tree": false,
                    "hide_empty_workspaces": true
                }
            });
            if let Some(style) = style {
                json["home_page_style"] = style.into();
            }
            let settings: AppSettings = serde_json::from_value(json).unwrap();
            let saved = serde_json::to_value(&settings).unwrap();
            assert!(saved.get("home_page_style").is_none());
            assert!(!settings.connection_sidebar_expanded);
            assert_eq!(348, settings.connection_sidebar_tree_state.tree_width);
            assert!(!settings.connection_sidebar_tree_state.auto_hide_tree);
            assert!(settings.connection_sidebar_tree_state.hide_empty_workspaces);
        }
    }

    #[test]
    fn app_settings_defaults_to_showing_empty_workspaces() {
        let settings = AppSettings::default();

        assert!(!settings.connection_sidebar_tree_state.hide_empty_workspaces);
    }

    #[test]
    fn app_settings_deserializes_connection_sidebar_tree_state() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "connection_sidebar_tree_state": {
                "hide_empty_workspaces": true
            }
        }))
        .expect("connection sidebar tree state should deserialize");

        assert!(settings.connection_sidebar_tree_state.hide_empty_workspaces);
    }

    #[test]
    fn app_settings_defaults_to_no_terminal_tool_panel_placements() {
        let settings = AppSettings::default();

        assert!(settings.terminal_tool_panel_placements.is_empty());
    }

    #[test]
    fn app_settings_round_trips_terminal_tool_panel_placements() {
        let mut settings = AppSettings::default();
        settings
            .terminal_tool_panel_placements
            .insert("terminal.ai-chat".to_string(), SidebarPlacement::Left);
        settings.terminal_tool_panel_placements.insert(
            "terminal.file-manager".to_string(),
            SidebarPlacement::Bottom,
        );

        let saved = serde_json::to_value(&settings).expect("settings should serialize");
        assert_eq!(
            saved["terminal_tool_panel_placements"]["terminal.ai-chat"],
            "left"
        );
        assert_eq!(
            saved["terminal_tool_panel_placements"]["terminal.file-manager"],
            "bottom"
        );

        let restored: AppSettings =
            serde_json::from_value(saved).expect("settings should round trip");
        assert_eq!(
            restored.terminal_tool_panel_placements,
            settings.terminal_tool_panel_placements
        );
    }

    #[test]
    fn app_settings_without_terminal_tool_panel_placements_keeps_defaults() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "terminal_theme": "Default Dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert!(settings.terminal_tool_panel_placements.is_empty());
    }

    #[test]
    fn app_settings_deserializes_home_startup_default_page_from_legacy_json() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert_eq!(StartupDefaultPage::Home, settings.startup_default_page);
    }

    #[test]
    fn app_settings_deserializes_home_startup_default_page() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "startup_default_page": "home"
        }))
        .expect("startup_default_page 应能读取");

        assert_eq!(StartupDefaultPage::Home, settings.startup_default_page);
    }

    #[test]
    fn startup_default_page_round_trips_monitor() {
        for page in [
            StartupDefaultPage::Home,
            StartupDefaultPage::AiWorkbench,
            StartupDefaultPage::Monitor,
        ] {
            assert_eq!(page, StartupDefaultPage::from_str(page.as_str()));
        }

        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "startup_default_page": "monitor"
        }))
        .expect("monitor startup page should deserialize");

        assert_eq!(StartupDefaultPage::Monitor, settings.startup_default_page);
    }

    #[test]
    fn app_settings_default_follows_system_locale() {
        let settings = AppSettings::default();

        assert_eq!(LOCALE_SYSTEM, settings.locale);
    }

    #[test]
    fn app_settings_deserializes_sql_query_max_rows_from_legacy_json() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert_eq!(1000, settings.sql_query_max_rows);
    }

    #[test]
    fn app_settings_deserializes_missing_sql_export_rows_per_statement() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert_eq!(
            DEFAULT_SQL_EXPORT_ROWS_PER_STATEMENT,
            settings.sql_export_rows_per_statement
        );
    }

    #[test]
    fn app_settings_deserializes_missing_locale_as_system_mode() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "theme_mode": "dark"
        }))
        .expect("缺少 locale 的旧版 settings.json 应能读取");

        assert_eq!(LOCALE_SYSTEM, settings.locale);
    }

    #[test]
    fn app_settings_default_disables_personal_sync() {
        let settings = AppSettings::default();

        assert_eq!(
            PersonalSyncBackendKind::Folder,
            settings.personal_sync.backend
        );
        assert!(settings.personal_sync.path.is_empty());
        assert!(settings.personal_sync.auto_sync);
        assert!(settings.personal_sync.git.auto_push);
    }

    #[test]
    fn app_settings_deserializes_personal_sync_defaults_from_legacy_json() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert!(settings.personal_sync.auto_sync);
    }

    /// 旧配置文件里 sync_provider 写的是 "onet_cloud"，升级后必须仍解析为 NavopCloud
    #[test]
    fn legacy_onet_cloud_provider_value_still_deserializes() {
        let provider: SyncProvider = serde_json::from_str("\"onet_cloud\"").expect("旧值应可解析");
        assert_eq!(provider, SyncProvider::NavopCloud);
        assert_eq!(
            SyncProvider::from_str("onet_cloud"),
            SyncProvider::NavopCloud
        );
        // 新值序列化/反序列化往返
        let text = serde_json::to_string(&SyncProvider::NavopCloud).expect("序列化");
        assert_eq!(text, "\"navop_cloud\"");
        let back: SyncProvider = serde_json::from_str(&text).expect("新值应可解析");
        assert_eq!(back, SyncProvider::NavopCloud);
    }

    #[test]
    fn app_settings_default_uses_navop_cloud_sync_provider() {
        let settings = AppSettings::default();

        assert_eq!(SyncProvider::NavopCloud, settings.sync_provider);
    }

    #[test]
    fn app_settings_deserializes_personal_sync_provider() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "sync_provider": "personal"
        }))
        .expect("应能读取个人同步模式");

        assert_eq!(SyncProvider::Personal, settings.sync_provider);
    }

    #[test]
    fn app_settings_round_trip_preserves_personal_sync() {
        let mut settings = AppSettings::default();
        settings.personal_sync.backend = PersonalSyncBackendKind::Git;
        settings.personal_sync.path = "/tmp/repo".to_string();
        settings.personal_sync.git.auto_push = false;

        let json = serde_json::to_string(&settings).expect("应序列化 AppSettings");
        let loaded: AppSettings = serde_json::from_str(&json).expect("应反序列化 AppSettings");

        assert_eq!(settings.personal_sync, loaded.personal_sync);
    }

    #[test]
    fn app_settings_deserializes_mcp_defaults_from_legacy_json() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert_eq!("en", settings.locale);
        assert!(!settings.mcp.server_enabled);
        assert_eq!(settings.mcp.permission_mode, McpPermissionMode::Deny);
        assert_eq!(
            DEFAULT_MCP_APPROVAL_TIMEOUT_MS,
            settings.mcp.approval_timeout_ms
        );
        assert!(settings.tool_exposure.mcp.terminal);
        assert!(settings.tool_exposure.mcp.terminal_ssh_exec);
        assert!(settings.tool_exposure.mcp.terminal_exec);
        assert!(settings.tool_exposure.mcp.connections);
        assert!(!settings.tool_exposure.mcp.notes);
        assert!(settings.tool_exposure.agent.database);
        assert!(settings.tool_exposure.agent.notes);
    }

    #[test]
    fn app_settings_parses_explicit_mcp_approval_timeout() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "mcp": {
                "approval_timeout_ms": 0
            }
        }))
        .expect("approval_timeout_ms 应能被解析");

        assert_eq!(0, settings.mcp.approval_timeout_ms);
    }

    #[test]
    fn app_settings_migrates_legacy_mcp_toolsets_to_tool_exposure() {
        let mut settings: AppSettings = serde_json::from_value(serde_json::json!({
            "mcp": {
                "toolsets": {
                    "terminal": false,
                    "connections": false,
                    "database": true,
                    "redis": true
                }
            }
        }))
        .expect("旧版 mcp.toolsets 应能读取");

        assert!(settings.mcp.legacy_toolsets.is_some());
        settings.migrate_legacy_mcp_toolsets();

        assert!(settings.mcp.legacy_toolsets.is_none());
        assert!(!settings.tool_exposure.mcp.terminal);
        assert!(!settings.tool_exposure.mcp.connections);
        assert!(settings.tool_exposure.mcp.database);
        assert!(settings.tool_exposure.mcp.redis);
    }

    #[test]
    fn app_settings_default_system_hotkey_other_avoids_input_method_shortcut() {
        let settings = AppSettings::default();

        assert_eq!("ctrl-alt-m", settings.system_hotkey_other);
    }

    #[test]
    fn app_settings_deserializes_font_defaults_from_legacy_json() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "locale": "en",
            "theme_mode": "dark"
        }))
        .expect("旧版 settings.json 应能读取");

        assert!(!settings.sql_editor_font_family.is_empty());
        assert_eq!(
            AppSettings::default().sql_editor_font_size,
            settings.sql_editor_font_size
        );
        assert_eq!(
            settings.sql_editor_font_family,
            settings.table_preview_font_family
        );
        assert_eq!(
            settings.sql_editor_font_family,
            settings.terminal_font_family
        );
        assert!(settings.custom_fonts.is_empty());
    }

    #[gpui::test]
    fn app_settings_apply_updates_theme_font_size(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());

            let mut settings = AppSettings::default();
            settings.font_size = 18.0;

            settings.apply(cx);

            assert_eq!(px(18.0), Theme::global(cx).font_size);
        });
    }

    #[gpui::test]
    fn app_settings_apply_scales_theme_font_size_by_ui_scale(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());

            let mut settings = AppSettings::default();
            settings.font_size = 14.0;
            settings.ui_scale_percent = 150;

            settings.apply(cx);

            // 界面缩放会与字号相乘后写入主题字号，而 gpui-component 的 Root 会用它
            // 作为窗口 rem 基准长度，从而整体缩放界面。
            assert_eq!(px(21.0), Theme::global(cx).font_size);
        });
    }

    #[gpui::test]
    fn app_settings_apply_keeps_theme_font_size_at_identity_for_default_ui_scale(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());

            let settings = AppSettings::default();

            settings.apply(cx);

            // 默认缩放为 100% 时行为与改动前一致。
            assert_eq!(px(14.0), Theme::global(cx).font_size);
        });
    }

    #[test]
    fn app_settings_normalizes_grid_font_settings() {
        let mut settings = AppSettings {
            sql_editor_font_family: "Noto Sans Mono CJK SC".to_string(),
            table_preview_font_family: "PingFang SC".to_string(),
            terminal_font_family: "Microsoft YaHei".to_string(),
            ..AppSettings::default()
        };

        settings.normalize_font_settings();

        let default = default_grid_monospace_font_family();
        assert_eq!(default, settings.sql_editor_font_family);
        assert_eq!(default, settings.table_preview_font_family);
        assert_eq!(default, settings.terminal_font_family);
    }

    #[test]
    fn app_settings_keeps_grid_safe_custom_monospace_fonts() {
        let mut settings = AppSettings {
            sql_editor_font_family: "JetBrains Mono".to_string(),
            table_preview_font_family: "Table Safe Mono".to_string(),
            terminal_font_family: "Custom Mono".to_string(),
            ..AppSettings::default()
        };

        settings.normalize_font_settings();

        assert_eq!("JetBrains Mono", settings.sql_editor_font_family);
        assert_eq!("Table Safe Mono", settings.table_preview_font_family);
        assert_eq!("Custom Mono", settings.terminal_font_family);
    }

    #[test]
    fn default_grid_font_fallbacks_include_cjk_before_symbol_fonts() {
        let fallbacks = default_grid_font_fallback_families();
        let cjk_index = fallbacks
            .iter()
            .position(|font| font == "Noto Sans CJK SC" || font == "Microsoft YaHei")
            .expect("grid font fallback should include a CJK font");

        for symbol_font in ["Apple Color Emoji", "Apple Symbols", "Noto Color Emoji"] {
            if let Some(symbol_index) = fallbacks.iter().position(|font| font == symbol_font) {
                assert!(cjk_index < symbol_index);
            }
        }
    }

    #[test]
    fn grid_monospace_font_normalizes_family_and_sets_fallbacks() {
        let font = grid_monospace_font("PingFang SC");

        assert_eq!(default_grid_monospace_font_family(), font.family.as_ref());
        assert!(font.fallbacks.as_ref().is_some_and(|fallbacks| {
            fallbacks.fallback_list().iter().any(|family| {
                family == "Noto Sans CJK SC"
                    || family == "Microsoft YaHei"
                    || family == "PingFang SC"
            })
        }));
    }

    #[test]
    fn installed_font_family_matches_case_insensitively() {
        let installed = vec!["Menlo".to_string(), "JetBrains Mono".to_string()];

        assert!(is_installed_font_family(" jetbrains mono ", &installed));
        assert!(!is_installed_font_family("Fira Code", &installed));
    }

    #[test]
    fn monospace_font_options_skip_fallback_only_cjk_fonts() {
        let options = monospace_font_options(
            &["Menlo", "Noto Sans Mono CJK SC", "PingFang SC", "SimSun"],
            &[],
            &[],
        );
        let values = options
            .into_iter()
            .map(|(value, _)| value)
            .collect::<Vec<_>>();

        assert_eq!(values, vec!["Menlo".to_string()]);
    }

    #[test]
    fn monospace_font_options_append_custom_and_installed_families() {
        let options = monospace_font_options(
            &["Menlo"],
            &["menlo".to_string(), "Sarasa Mono SC".to_string()],
            &[
                "Custom Mono".to_string(),
                "Noto Sans Mono CJK SC".to_string(),
                "Custom Mono".to_string(),
            ],
        );

        assert_eq!(
            options,
            vec![
                ("Menlo".to_string(), true),
                ("Custom Mono".to_string(), false),
                // 系统里已装的字体不再标未安装；内置项大小写不同也不重复列。
                ("Sarasa Mono SC".to_string(), true),
            ]
        );
    }

    #[test]
    fn monospace_font_options_report_installed_state_for_builtins() {
        let installed = vec!["Menlo".to_string()];
        let options = monospace_font_options(&["Menlo", "Fira Code"], &installed, &[]);

        assert_eq!(
            options,
            vec![
                ("Menlo".to_string(), true),
                ("Fira Code".to_string(), false),
            ]
        );
    }

    #[test]
    fn resolve_installed_grid_font_rejects_missing_requested_family() {
        let default = default_grid_monospace_font_family();
        let installed = vec![default.to_string(), "PingFang SC".to_string()];

        assert_eq!(
            default,
            resolve_installed_grid_monospace_font_family("Fira Code", &installed)
        );
        assert_eq!(
            default,
            resolve_installed_grid_monospace_font_family("PingFang SC", &installed)
        );
    }

    #[test]
    fn resolve_installed_grid_font_keeps_installed_requested_family() {
        let installed = vec!["Menlo".to_string(), "JetBrains Mono".to_string()];

        assert_eq!(
            "JetBrains Mono",
            resolve_installed_grid_monospace_font_family("JetBrains Mono", &installed)
        );
    }

    #[test]
    fn installed_grid_monospace_font_uses_effective_installed_family() {
        let default = default_grid_monospace_font_family();
        let installed = vec![default.to_string()];
        let font = installed_grid_monospace_font("Fira Code", &installed);

        assert_eq!(default, font.family.as_ref());
        assert!(font.fallbacks.is_some());
    }

    #[test]
    fn app_settings_round_trip_preserves_custom_fonts() {
        let mut settings = AppSettings::default();
        settings.custom_fonts = vec![CustomFont {
            path: "/tmp/NotoSansCJK-Regular.ttc".to_string(),
            families: vec!["Noto Sans Mono CJK SC".to_string()],
            monospace_families: vec!["Noto Sans Mono CJK SC".to_string()],
        }];

        let json = serde_json::to_string(&settings).expect("应序列化 AppSettings");
        let restored: AppSettings = serde_json::from_str(&json).expect("应反序列化 AppSettings");

        assert_eq!(
            vec![CustomFont {
                path: "/tmp/NotoSansCJK-Regular.ttc".to_string(),
                families: vec!["Noto Sans Mono CJK SC".to_string()],
                monospace_families: vec!["Noto Sans Mono CJK SC".to_string()],
            }],
            restored.custom_fonts
        );
    }

    #[test]
    fn app_settings_reads_legacy_custom_font_paths() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({
            "custom_font_paths": ["/tmp/NotoSansCJK-Regular.ttc"]
        }))
        .expect("旧版自定义字体路径应能读取");

        assert_eq!(
            vec![CustomFont {
                path: "/tmp/NotoSansCJK-Regular.ttc".to_string(),
                families: Vec::new(),
                monospace_families: Vec::new(),
            }],
            settings.custom_fonts
        );
    }

    #[test]
    fn app_settings_round_trip_preserves_mcp_settings() {
        let mut settings = AppSettings::default();
        settings.mcp.server_enabled = true;
        settings.mcp.server_mode = McpServerMode::Persistent;
        settings.mcp.permission_mode = McpPermissionMode::Ask;
        settings.mcp.approval_timeout_ms = 0;
        settings.tool_exposure.mcp.connections = false;
        settings.tool_exposure.mcp.database = true;
        settings.tool_exposure.mcp.redis = true;
        settings.tool_exposure.mcp.notes = true;
        settings.tool_exposure.agent.terminal_exec = false;

        let json = serde_json::to_string(&settings).expect("应序列化 AppSettings");
        let loaded: AppSettings = serde_json::from_str(&json).expect("应反序列化 AppSettings");

        assert!(loaded.mcp.server_enabled);
        assert_eq!(loaded.mcp.server_mode, McpServerMode::Persistent);
        assert_eq!(loaded.mcp.permission_mode, McpPermissionMode::Ask);
        assert_eq!(0, loaded.mcp.approval_timeout_ms);
        assert!(loaded.tool_exposure.mcp.terminal);
        assert!(loaded.tool_exposure.mcp.terminal_ssh_exec);
        assert!(loaded.tool_exposure.mcp.terminal_exec);
        assert!(!loaded.tool_exposure.mcp.connections);
        assert!(loaded.tool_exposure.mcp.database);
        assert!(loaded.tool_exposure.mcp.redis);
        assert!(loaded.tool_exposure.mcp.notes);
        assert!(!loaded.tool_exposure.agent.terminal_exec);
    }

    #[test]
    fn ai_chat_tool_execution_mode_defaults_to_manual() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(
            AiChatToolExecutionMode::Manual,
            settings.ai_chat.tool_execution_mode
        );
    }

    #[test]
    fn ai_chat_tool_execution_mode_round_trip_is_preserved() {
        let mut settings = AppSettings::default();
        settings.ai_chat.tool_execution_mode = AiChatToolExecutionMode::ReadOnly;

        let json = serde_json::to_string(&settings).expect("应序列化 AI Chat 设置");
        let restored: AppSettings = serde_json::from_str(&json).expect("应反序列化 AI Chat 设置");

        assert_eq!(
            AiChatToolExecutionMode::ReadOnly,
            restored.ai_chat.tool_execution_mode
        );
    }

    #[test]
    fn ai_chat_acp_workspace_selection_round_trip_is_preserved() {
        let mut settings = AppSettings::default();
        settings.ai_chat.last_acp_agent_id = Some("builtin.codex".to_string());
        settings
            .ai_chat
            .acp_models
            .insert("builtin.codex".to_string(), "gpt-5".to_string());
        settings.ai_chat.last_workspace_root = Some(PathBuf::from("/tmp/project"));

        let json = serde_json::to_string(&settings).expect("serialize AI ACP settings");
        let restored: AppSettings =
            serde_json::from_str(&json).expect("deserialize AI ACP settings");

        assert_eq!(
            settings.ai_chat.last_acp_agent_id,
            restored.ai_chat.last_acp_agent_id
        );
        assert_eq!(settings.ai_chat.acp_models, restored.ai_chat.acp_models);
        assert_eq!(
            settings.ai_chat.last_workspace_root,
            restored.ai_chat.last_workspace_root
        );
    }

    #[test]
    fn ai_chat_backend_selection_round_trips_and_legacy_config_falls_back() {
        let mut settings = AppSettings::default();
        settings.ai_chat.last_backend = Some(AiChatBackendSelection::Acp {
            id: "builtin.codex".to_string(),
        });

        let json = serde_json::to_string(&settings).expect("serialize AI backend selection");
        let restored: AppSettings =
            serde_json::from_str(&json).expect("deserialize AI backend selection");
        assert_eq!(settings.ai_chat.last_backend, restored.ai_chat.last_backend);

        settings.ai_chat.last_backend = Some(AiChatBackendSelection::Builtin);
        let json = serde_json::to_string(&settings).expect("serialize builtin selection");
        let restored: AppSettings =
            serde_json::from_str(&json).expect("deserialize builtin selection");
        assert_eq!(
            Some(AiChatBackendSelection::Builtin),
            restored.ai_chat.last_backend
        );

        // 旧配置没有这条记录：保持 None，启动时回落到 last_acp_agent_id 的旧恢复路径。
        let legacy: AiChatSettings =
            serde_json::from_str("{}").expect("deserialize legacy ai_chat settings");
        assert_eq!(None, legacy.last_backend);
    }

    #[test]
    fn acp_session_memory_round_trips_per_session_and_agent() {
        let mut settings = AppSettings::default();
        settings
            .ai_chat
            .remember_acp_session("session-a", "agent-1", "acp-session-a1");
        settings
            .ai_chat
            .remember_acp_session("session-a", "agent-2", "acp-session-a2");
        settings
            .ai_chat
            .remember_acp_session("session-b", "agent-1", "acp-session-b1");

        let json = serde_json::to_string(&settings).expect("serialize ACP session memory");
        let restored: AppSettings =
            serde_json::from_str(&json).expect("deserialize ACP session memory");

        assert_eq!(
            Some("acp-session-a1"),
            restored
                .ai_chat
                .remembered_acp_session("session-a", "agent-1")
        );
        assert_eq!(
            Some("acp-session-a2"),
            restored
                .ai_chat
                .remembered_acp_session("session-a", "agent-2")
        );
        assert_eq!(
            Some("acp-session-b1"),
            restored
                .ai_chat
                .remembered_acp_session("session-b", "agent-1")
        );
        // 没记过的组合必须是 None，而不是退回到别的 agent 的会话。
        assert_eq!(
            None,
            restored
                .ai_chat
                .remembered_acp_session("session-b", "agent-2")
        );
    }

    #[test]
    fn remembering_an_acp_session_overwrites_the_previous_target() {
        let mut settings = AiChatSettings::default();
        settings.remember_acp_session("session-a", "agent", "old");
        settings.remember_acp_session("session-a", "agent", "new");

        assert_eq!(
            Some("new"),
            settings.remembered_acp_session("session-a", "agent")
        );
    }

    #[test]
    fn finds_the_local_session_that_already_owns_a_protocol_session() {
        let mut settings = AiChatSettings::default();
        settings.remember_acp_session("session-a", "agent-1", "acp-session-1");
        settings.remember_acp_session("session-b", "agent-1", "acp-session-2");
        settings.remember_acp_session("session-c", "agent-2", "acp-session-1");

        // 同一条协议会话只认自己 agent 下那条内置会话：两个 agent 的 id 空间
        // 是分开的。
        assert_eq!(
            Some("session-a"),
            settings.local_session_for_acp_session("agent-1", "acp-session-1")
        );
        assert_eq!(
            Some("session-b"),
            settings.local_session_for_acp_session("agent-1", "acp-session-2")
        );
        assert_eq!(
            Some("session-c"),
            settings.local_session_for_acp_session("agent-2", "acp-session-1")
        );
        // 没记过 / 空值都不该命中。
        assert_eq!(
            None,
            settings.local_session_for_acp_session("agent-1", "acp-session-9")
        );
        assert_eq!(
            None,
            settings.local_session_for_acp_session("agent-2", "acp-session-2")
        );
        assert_eq!(
            None,
            settings.local_session_for_acp_session("", "acp-session-1")
        );
        assert_eq!(None, settings.local_session_for_acp_session("agent-1", ""));
    }

    #[test]
    fn remembering_an_acp_session_ignores_blank_values() {
        let mut settings = AiChatSettings::default();
        settings.remember_acp_session("", "agent", "acp");
        settings.remember_acp_session("session-a", "", "acp");
        settings.remember_acp_session("session-a", "agent", "");

        assert!(settings.acp_sessions.is_empty());
    }

    #[test]
    fn remembered_acp_sessions_are_capped_without_dropping_the_latest() {
        let mut settings = AiChatSettings::default();
        for index in 0..(MAX_REMEMBERED_ACP_SESSIONS + 4) {
            settings.remember_acp_session(&format!("session-{index}"), "agent", "acp");
        }

        assert_eq!(MAX_REMEMBERED_ACP_SESSIONS, settings.acp_sessions.len());
        let latest = format!("session-{}", MAX_REMEMBERED_ACP_SESSIONS + 3);
        assert_eq!(
            Some("acp"),
            settings.remembered_acp_session(&latest, "agent")
        );
    }

    #[test]
    fn remembering_a_workspace_dedupes_moves_to_front_and_caps() {
        let mut settings = AiChatSettings::default();
        settings.remember_workspace_root(PathBuf::from("/a").as_path());
        settings.remember_workspace_root(PathBuf::from("/b").as_path());
        settings.remember_workspace_root(PathBuf::from("/a").as_path());

        assert_eq!(
            vec![PathBuf::from("/a"), PathBuf::from("/b")],
            settings.recent_workspace_roots
        );
        assert_eq!(Some(PathBuf::from("/a")), settings.last_workspace_root);

        for index in 0..(MAX_RECENT_WORKSPACE_ROOTS + 4) {
            settings.remember_workspace_root(PathBuf::from(format!("/extra/{index}")).as_path());
        }
        assert_eq!(
            MAX_RECENT_WORKSPACE_ROOTS,
            settings.recent_workspace_roots.len()
        );
        assert_eq!(
            Some(PathBuf::from(format!(
                "/extra/{}",
                MAX_RECENT_WORKSPACE_ROOTS + 3
            ))),
            settings.last_workspace_root
        );
    }

    #[test]
    fn ai_chat_max_iterations_defaults_for_legacy_settings() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(
            agent_runtime::DEFAULT_AGENT_MAX_ITERATIONS,
            settings.ai_chat.max_iterations
        );
    }

    #[test]
    fn ai_chat_max_iterations_round_trip_is_preserved() {
        let mut settings = AppSettings::default();
        settings.ai_chat.max_iterations = 128;

        let json = serde_json::to_string(&settings).expect("应序列化 Agent 设置");
        let restored: AppSettings = serde_json::from_str(&json).expect("应反序列化 Agent 设置");

        assert_eq!(128, restored.ai_chat.max_iterations);
    }

    #[test]
    fn ai_chat_max_iterations_are_clamped_when_deserialized() {
        let below_minimum: AiChatSettings =
            serde_json::from_value(serde_json::json!({"max_iterations": 0}))
                .expect("应读取低于下限的 Agent 设置");
        let above_maximum: AiChatSettings =
            serde_json::from_value(serde_json::json!({"max_iterations": 999}))
                .expect("应读取高于上限的 Agent 设置");

        assert_eq!(
            agent_runtime::MIN_AGENT_MAX_ITERATIONS,
            below_minimum.max_iterations
        );
        assert_eq!(
            agent_runtime::MAX_AGENT_MAX_ITERATIONS,
            above_maximum.max_iterations
        );
    }

    #[test]
    fn ai_request_timeout_defaults_for_legacy_settings() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(
            DEFAULT_AI_REQUEST_TIMEOUT_SECS,
            settings.ai_chat.request_timeout_secs
        );
    }

    #[test]
    fn ai_request_timeout_round_trip_is_preserved() {
        let mut settings = AppSettings::default();
        settings.ai_chat.request_timeout_secs = 600;

        let json = serde_json::to_string(&settings).expect("应序列化 Agent 设置");
        let restored: AppSettings = serde_json::from_str(&json).expect("应反序列化 Agent 设置");

        assert_eq!(600, restored.ai_chat.request_timeout_secs);
    }

    #[test]
    fn ai_request_timeout_is_clamped_when_deserialized() {
        let below_minimum: AiChatSettings =
            serde_json::from_value(serde_json::json!({"request_timeout_secs": 0}))
                .expect("应读取低于下限的 Agent 设置");
        let above_maximum: AiChatSettings =
            serde_json::from_value(serde_json::json!({"request_timeout_secs": 999_999}))
                .expect("应读取高于上限的 Agent 设置");

        assert_eq!(
            MIN_AI_REQUEST_TIMEOUT_SECS,
            below_minimum.request_timeout_secs
        );
        assert_eq!(
            MAX_AI_REQUEST_TIMEOUT_SECS,
            above_maximum.request_timeout_secs
        );
    }

    #[test]
    fn local_terminal_profile_defaults_to_system() {
        let settings = AppSettings::default();

        assert_eq!(
            LocalTerminalProfileKind::System,
            settings.local_terminal_profile.kind
        );
        assert!(settings.local_terminal_profile.custom_program.is_empty());
        assert!(settings.local_terminal_profile.custom_arguments.is_empty());
    }

    #[test]
    fn terminal_scrollback_lines_default_and_normalization_are_safe() {
        let mut settings = AppSettings::default();

        assert_eq!(100_000, settings.terminal_scrollback_lines);

        settings.terminal_scrollback_lines = 10;
        settings.normalize_terminal_settings();
        assert_eq!(1_000, settings.terminal_scrollback_lines);

        settings.terminal_scrollback_lines = 2_000_000;
        settings.normalize_terminal_settings();
        assert_eq!(1_000_000, settings.terminal_scrollback_lines);
    }

    #[test]
    fn terminal_suggestion_popup_opacity_default_and_normalization_are_safe() {
        let mut settings = AppSettings::default();

        assert_eq!(0.96, settings.terminal_suggestion_popup_opacity);

        settings.terminal_suggestion_popup_opacity = 0.05;
        settings.normalize_terminal_settings();
        assert_eq!(0.5, settings.terminal_suggestion_popup_opacity);

        settings.terminal_suggestion_popup_opacity = 3.0;
        settings.normalize_terminal_settings();
        assert_eq!(1.0, settings.terminal_suggestion_popup_opacity);
    }

    #[test]
    fn terminal_line_height_scale_defaults_and_normalizes() {
        let settings = AppSettings::default();

        assert_eq!(
            AppSettings::DEFAULT_TERMINAL_LINE_HEIGHT_SCALE,
            settings.terminal_line_height_scale
        );

        let mut settings = AppSettings {
            terminal_line_height_scale: 0.5,
            ..AppSettings::default()
        };
        settings.normalize_terminal_settings();
        assert_eq!(
            AppSettings::MIN_TERMINAL_LINE_HEIGHT_SCALE,
            settings.terminal_line_height_scale
        );

        let mut settings = AppSettings {
            terminal_line_height_scale: 3.0,
            ..AppSettings::default()
        };
        settings.normalize_terminal_settings();
        assert_eq!(
            AppSettings::MAX_TERMINAL_LINE_HEIGHT_SCALE,
            settings.terminal_line_height_scale
        );

        let mut settings = AppSettings {
            terminal_line_height_scale: f32::NAN,
            ..AppSettings::default()
        };
        settings.normalize_terminal_settings();
        assert_eq!(
            AppSettings::DEFAULT_TERMINAL_LINE_HEIGHT_SCALE,
            settings.terminal_line_height_scale
        );
    }

    #[test]
    fn legacy_app_settings_receive_default_terminal_line_height_scale() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(
            AppSettings::DEFAULT_TERMINAL_LINE_HEIGHT_SCALE,
            settings.terminal_line_height_scale
        );
    }

    #[test]
    fn legacy_app_settings_receive_default_terminal_suggestion_popup_opacity() {
        // issue #73：弹层不透明度是后加的字段，旧配置里没有，反序列化必须
        // 落到 0.96（透出 4%）而不是 f32 的 0.0（弹层全透明、完全读不了）。
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(0.96, settings.terminal_suggestion_popup_opacity);
    }

    #[test]
    fn legacy_app_settings_receive_default_terminal_theme() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(DEFAULT_TERMINAL_THEME, settings.terminal_theme);
    }

    #[test]
    fn terminal_desktop_notification_mode_defaults_round_trips_and_falls_back() {
        assert_eq!(
            TerminalDesktopNotificationMode::UnfocusedOrInactiveTab,
            AppSettings::default().terminal_desktop_notification_mode
        );
        let legacy: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");
        assert_eq!(
            TerminalDesktopNotificationMode::UnfocusedOrInactiveTab,
            legacy.terminal_desktop_notification_mode
        );

        for mode in [
            TerminalDesktopNotificationMode::UnfocusedOrInactiveTab,
            TerminalDesktopNotificationMode::UnfocusedWindowOnly,
            TerminalDesktopNotificationMode::Always,
            TerminalDesktopNotificationMode::Off,
        ] {
            let settings = AppSettings {
                terminal_desktop_notification_mode: mode,
                ..AppSettings::default()
            };
            let json = serde_json::to_string(&settings).expect("应序列化终端桌面通知策略");
            let restored: AppSettings =
                serde_json::from_str(&json).expect("应反序列化终端桌面通知策略");
            assert_eq!(mode, restored.terminal_desktop_notification_mode);
            assert_eq!(
                mode,
                TerminalDesktopNotificationMode::from_str(mode.as_str())
            );
        }

        assert_eq!(
            TerminalDesktopNotificationMode::UnfocusedOrInactiveTab,
            TerminalDesktopNotificationMode::from_str("unknown_mode")
        );
    }

    #[test]
    fn terminal_desktop_notification_duration_and_sound_defaults_round_trip() {
        let defaults = AppSettings::default();
        assert_eq!(
            TerminalDesktopNotificationDuration::Long,
            defaults.terminal_desktop_notification_duration
        );
        assert!(defaults.terminal_desktop_notification_sound);

        let legacy: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");
        assert_eq!(
            TerminalDesktopNotificationDuration::Long,
            legacy.terminal_desktop_notification_duration
        );
        assert!(legacy.terminal_desktop_notification_sound);

        for (duration, sound) in [
            (TerminalDesktopNotificationDuration::Long, true),
            (TerminalDesktopNotificationDuration::Short, false),
        ] {
            let settings = AppSettings {
                terminal_desktop_notification_duration: duration,
                terminal_desktop_notification_sound: sound,
                ..AppSettings::default()
            };
            let json =
                serde_json::to_string(&settings).expect("应序列化终端桌面通知时长与声音设置");
            let restored: AppSettings =
                serde_json::from_str(&json).expect("应反序列化终端桌面通知时长与声音设置");
            assert_eq!(duration, restored.terminal_desktop_notification_duration);
            assert_eq!(sound, restored.terminal_desktop_notification_sound);
            assert_eq!(
                duration,
                TerminalDesktopNotificationDuration::from_str(duration.as_str())
            );
        }

        assert_eq!(
            TerminalDesktopNotificationDuration::Long,
            TerminalDesktopNotificationDuration::from_str("unknown_duration")
        );
    }

    #[test]
    fn terminal_theme_round_trip_preserves_independent_selection() {
        let settings = AppSettings {
            terminal_theme: "ocean".to_string(),
            ..AppSettings::default()
        };

        let json = serde_json::to_string(&settings).expect("应序列化终端主题");
        let restored: AppSettings = serde_json::from_str(&json).expect("应反序列化终端主题");

        assert_eq!("ocean", restored.terminal_theme);
    }

    #[test]
    fn terminal_theme_normalization_trims_and_defaults_empty_values() {
        let mut settings = AppSettings {
            terminal_theme: "  ocean  ".to_string(),
            ..AppSettings::default()
        };

        settings.normalize_terminal_settings();
        assert_eq!("ocean", settings.terminal_theme);

        settings.terminal_theme = "   ".to_string();
        settings.normalize_terminal_settings();
        assert_eq!(DEFAULT_TERMINAL_THEME, settings.terminal_theme);
    }

    #[test]
    fn legacy_app_settings_receive_default_terminal_scrollback_lines() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert_eq!(100_000, settings.terminal_scrollback_lines);
    }

    #[test]
    fn legacy_app_settings_enable_automatic_session_logging() {
        let settings: AppSettings = serde_json::from_value(serde_json::json!({"locale": "zh-CN"}))
            .expect("旧版设置应能反序列化");

        assert!(settings.terminal_auto_session_logging);
    }

    #[test]
    fn automatic_session_logging_round_trip_preserves_selection() {
        let settings = AppSettings {
            terminal_auto_session_logging: false,
            ..AppSettings::default()
        };

        let json = serde_json::to_string(&settings).expect("应序列化自动会话日志设置");
        let restored: AppSettings =
            serde_json::from_str(&json).expect("应反序列化自动会话日志设置");

        assert!(!restored.terminal_auto_session_logging);
    }

    #[test]
    fn local_terminal_profile_round_trip_preserves_custom_command() {
        let mut settings = AppSettings::default();
        settings.local_terminal_profile = LocalTerminalProfileSettings {
            kind: LocalTerminalProfileKind::Custom,
            custom_program: "/opt/homebrew/bin/fish".to_string(),
            custom_arguments: "--login -C 'echo ready'".to_string(),
            ..Default::default()
        };

        let json = serde_json::to_string(&settings).unwrap();
        let restored: AppSettings = serde_json::from_str(&json).unwrap();

        assert_eq!(
            LocalTerminalProfileKind::Custom,
            restored.local_terminal_profile.kind
        );
        assert_eq!(
            "/opt/homebrew/bin/fish",
            restored.local_terminal_profile.custom_program
        );
        assert_eq!(
            "--login -C 'echo ready'",
            restored.local_terminal_profile.custom_arguments
        );
        let profile = restored
            .local_terminal_profile
            .selected_custom_profile()
            .unwrap();
        assert_eq!("/opt/homebrew/bin/fish", profile.name);
        assert_eq!(
            "/opt/homebrew/bin/fish --login -C 'echo ready'",
            profile.command
        );
    }

    #[test]
    fn update_channel_values_match_the_persisted_snake_case_values() {
        assert_eq!("stable", UpdateChannel::Stable.as_str());
        assert_eq!("beta", UpdateChannel::Beta.as_str());
        assert_eq!(UpdateChannel::Stable, UpdateChannel::from_str("stable"));
        assert_eq!(UpdateChannel::Beta, UpdateChannel::from_str("beta"));
        // 未知取值必须回退到稳定通道，不能把用户卡在收不到更新的状态。
        assert_eq!(UpdateChannel::Stable, UpdateChannel::from_str(""));
        assert_eq!(UpdateChannel::Stable, UpdateChannel::from_str("canary"));
    }

    #[test]
    fn update_channel_follows_the_build_unless_the_user_overrides_it() {
        assert_eq!(
            UpdateChannel::Stable,
            UpdateChannel::resolve(None, "0.22.0")
        );
        assert_eq!(
            UpdateChannel::Beta,
            UpdateChannel::resolve(None, "0.23.0-beta.2")
        );
        // 显式选择优先于构建后缀：手动装过测试版的人也能主动留在稳定通道。
        assert_eq!(
            UpdateChannel::Stable,
            UpdateChannel::resolve(Some(UpdateChannel::Stable), "0.23.0-beta.2")
        );
        assert_eq!(
            UpdateChannel::Beta,
            UpdateChannel::resolve(Some(UpdateChannel::Beta), "0.22.0")
        );
    }

    #[test]
    fn update_channel_round_trips_through_settings_json_and_tolerates_missing_fields() {
        let mut settings = AppSettings::default();
        assert_eq!(None, settings.update_channel);

        settings.update_channel = Some(UpdateChannel::Beta);
        let json = serde_json::to_string(&settings).expect("序列化设置失败");
        let restored: AppSettings = serde_json::from_str(&json).expect("反序列化设置失败");
        assert_eq!(Some(UpdateChannel::Beta), restored.update_channel);

        // 老版本的 settings.json 没有这个字段，必须照常读出来并落到「跟随构建」。
        let legacy: AppSettings = serde_json::from_str("{}").expect("空对象也应可解析");
        assert_eq!(None, legacy.update_channel);
    }

    #[test]
    fn update_mirror_values_match_the_persisted_snake_case_values() {
        assert_eq!("auto", UpdateMirror::Auto.as_str());
        assert_eq!("cloudflare", UpdateMirror::Cloudflare.as_str());
        assert_eq!("github", UpdateMirror::Github.as_str());
        assert_eq!("cnb", UpdateMirror::Cnb.as_str());
        assert_eq!(
            UpdateMirror::Cloudflare,
            UpdateMirror::from_str("cloudflare")
        );
        assert_eq!(UpdateMirror::Github, UpdateMirror::from_str("github"));
        assert_eq!(UpdateMirror::Cnb, UpdateMirror::from_str("cnb"));
        // 未知取值回退到「自动」，否则用户会被一个已删除的源永久卡住。
        assert_eq!(UpdateMirror::Auto, UpdateMirror::from_str(""));
        assert_eq!(UpdateMirror::Auto, UpdateMirror::from_str("gitee"));
    }

    #[test]
    fn update_mirror_round_trips_through_settings_json_and_tolerates_missing_fields() {
        let mut settings = AppSettings::default();
        assert_eq!(None, settings.update_mirror);

        settings.update_mirror = Some(UpdateMirror::Cnb);
        let json = serde_json::to_string(&settings).expect("序列化设置失败");
        let restored: AppSettings = serde_json::from_str(&json).expect("反序列化设置失败");
        assert_eq!(Some(UpdateMirror::Cnb), restored.update_mirror);

        let legacy: AppSettings = serde_json::from_str("{}").expect("空对象也应可解析");
        assert_eq!(None, legacy.update_mirror);
    }

    #[test]
    fn column_management_view_round_trips_and_survives_layout_migration() {
        let migrated = migrate_layout_settings(serde_json::json!({
            "home_connection_layout": "navigation",
            "app_layout": "home_navigation",
            "connection_management_view": "column"
        }))
        .expect("迁移失败");
        assert_eq!(migrated["connection_management_view"], "column");

        let settings: AppSettings = serde_json::from_value(migrated).expect("解析失败");
        assert_eq!(
            ConnectionManagementView::Column,
            settings.connection_management_view
        );
        assert_eq!(AppLayout::HomeNavigation, settings.app_layout);
        assert_eq!(
            HomeConnectionLayout::Navigation,
            settings.home_connection_layout
        );
        assert_eq!(
            "column",
            serde_json::to_value(&settings).expect("序列化失败")["connection_management_view"]
        );
        assert_eq!(
            ConnectionManagementView::Card,
            ConnectionManagementView::default()
        );
    }

    #[test]
    fn legacy_layout_migrates_once_to_global_navigation() {
        for (legacy, expected) in [
            ("card", ConnectionManagementView::Card),
            ("list", ConnectionManagementView::List),
            ("tree", ConnectionManagementView::Tree),
            ("navigation", ConnectionManagementView::Card),
        ] {
            let value = serde_json::json!({"home_connection_layout": legacy});
            let migrated = migrate_layout_settings(value).expect("迁移失败");
            let settings: AppSettings = serde_json::from_value(migrated).expect("解析失败");
            assert_eq!(AppLayout::GlobalNavigation, settings.app_layout);
            assert_eq!(expected, settings.connection_management_view);
        }
    }

    #[test]
    fn unknown_layout_values_fall_back_without_resetting_management_view() {
        let migrated = migrate_layout_settings(serde_json::json!({
            "app_layout": "unknown",
            "connection_management_view": "list"
        }))
        .unwrap();
        assert_eq!(migrated["app_layout"], "global_navigation");
        assert_eq!(migrated["connection_management_view"], "list");
    }

    #[test]
    fn failed_settings_write_preserves_existing_file() {
        let root = std::env::temp_dir().join(format!(
            "navop-settings-failed-write-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("settings.json");
        std::fs::write(&path, "original-settings").unwrap();
        let tmp_path = root.join("settings.json.injected-failure.tmp");
        std::fs::create_dir(&tmp_path).unwrap();

        assert!(
            write_settings_atomically_with_temp_path(&path, &tmp_path, "new-settings").is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original-settings");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn new_layout_does_not_change_when_management_view_changes() {
        let value = serde_json::json!({
            "home_connection_layout": "navigation",
            "app_layout": "home_navigation",
            "connection_management_view": "list"
        });
        let migrated = migrate_layout_settings(value).expect("迁移失败");
        let settings: AppSettings = serde_json::from_value(migrated).expect("解析失败");
        assert_eq!(AppLayout::HomeNavigation, settings.app_layout);
        assert_eq!(
            ConnectionManagementView::List,
            settings.connection_management_view
        );
        assert_eq!(260.0, settings.resource_widths["connections"]);
    }
}
