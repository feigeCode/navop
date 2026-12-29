pub use connection_form::SshAuthOption as AuthMethodSelection;
use connection_form::credential::{
    CredentialCapabilities, CredentialField, CredentialPickerConfig, CredentialPickerEvent,
    CredentialReferencePicker, create_credential_picker, resolve_ssh_for_runtime,
};
use connection_form::team::{
    TeamSelectItem, connection_sync_controls_visible_in, create_team_select, refresh_team_options,
    refresh_teams_tooltip, resolve_team_assignment, selected_team_id, team_label,
    team_management_enabled,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, AsyncApp, ClickEvent, ClipboardEntry, ClipboardItem, Context, Div, Entity,
    ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement, Styled, Subscription,
    WeakEntity, Window, div, img, px, relative,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, Sizable, Size, WindowExt,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    notification::Notification,
    radio::Radio,
    scroll::ScrollableElement,
    select::{Select, SelectEvent, SelectItem, SelectState},
    tab::{Tab, TabBar},
    tooltip::Tooltip,
    v_flex,
};
use one_assets::IconName;
use one_core::cloud_sync::TeamOption;
use one_core::connection_notifier::{ConnectionDataEvent, get_notifier};
use one_core::gpui_tokio::Tokio;
use one_core::settings::AppSettings;
use one_core::storage::traits::Repository;
use one_core::storage::{
    BastionTarget, BastionUserFormat, FtpParams, JumpMode as StorageJumpMode, JumpServerConfig,
    PreferredOpenMode, ProxyConfig, ProxyType as StorageProxyType, RemoteFileParams,
    RemoteFileProtocol as StoredRemoteFileProtocol, SSH_ICON_IDS, SftpAccount, SshAccountExpect,
    SshAgentForwardKey, SshAuthMethod, SshElevationExpect, SshParams, StoredConnection,
    StoredTerminalEncoding, StoredTerminalType, Workspace, ssh_os_icon,
};
use otp::OtpSecret;
use rust_i18n::t;
use sftp_transfer::{jump_connect_config, proxy_connect_config, ssh_auth};
use ssh::{
    AgentIdentity, ChannelEvent, HostKeyDetails, HostKeyIdentity, HostKeyRejection,
    HostKeyVerifier, RusshClient, SshAuth, SshChannel, SshClient, SshConnectConfig,
    SshSessionManager,
};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use terminal::{SshBackend, terminal::HostKeyVerificationReason};
use tool_runtime::AiAccessLevel;

use crate::host_key_dialog::{
    host_key_dialog_presentation, render_host_key_details_card, verifier_with_confirmed_host_key,
};
use crate::otp_qr::{OtpQrError, decode_otp_secret};
use crate::ssh_form_mfa::{
    CapturedMfaRequest, FormMfaPrompt, FormMfaRequest, JumpServerMfaResponder,
    OtpAutoAnswerResponder, TestPasswordResponder, form_mfa_request_from_keyboard_interactive,
    is_jump_mfa_required_error,
};
use crate::x11_status::{X11ConnectionState, probe_connection_x11};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshFormPostSaveAction {
    Close,
    Continue,
}

pub type SshFormSavedCallback = Arc<
    dyn Fn(StoredConnection, SshFormPostSaveAction, &mut Window, &mut App) + Send + Sync + 'static,
>;

/// SSH 表单窗口配置
///
/// `Clone` 是复用窗口的前提：同一类弹窗按目标复用同一个原生窗口，重建 view 时要把
/// 配置按本次调用重新给一遍（见 `one_core::popup_window::open_reusable_popup_window`）。
#[derive(Clone)]
pub struct SshFormWindowConfig {
    pub editing_connection: Option<StoredConnection>,
    pub initial_connection: Option<StoredConnection>,
    /// 新建连接向导打开时指定的目标分组：仅新建（非编辑、非复制）时预选，用户仍可修改。
    pub initial_workspace_id: Option<i64>,
    pub on_saved: Option<SshFormSavedCallback>,
    pub workspaces: Vec<Workspace>,
    pub teams: Vec<TeamOption>,
}

impl SshFormWindowConfig {
    pub fn is_editing(&self) -> bool {
        self.editing_connection.is_some()
    }

    pub fn supports_save_and_continue(&self) -> bool {
        self.on_saved.is_some()
    }

    fn connection_to_load(&self) -> Option<&StoredConnection> {
        self.editing_connection
            .as_ref()
            .or(self.initial_connection.as_ref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveAction {
    Close,
    Continue,
}

fn post_save_action(action: SaveAction) -> SshFormPostSaveAction {
    match action {
        SaveAction::Close => SshFormPostSaveAction::Close,
        SaveAction::Continue => SshFormPostSaveAction::Continue,
    }
}

#[derive(Clone, Default, PartialEq)]
struct WorkspaceSelectItem {
    id: Option<i64>,
    name: String,
}

impl WorkspaceSelectItem {
    fn none() -> Self {
        Self {
            id: None,
            name: t!("Common.none").to_string(),
        }
    }

    fn from_workspace(ws: &Workspace) -> Self {
        Self {
            id: ws.id,
            name: ws.name.clone(),
        }
    }
}

impl SelectItem for WorkspaceSelectItem {
    type Value = Option<i64>;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TerminalEncodingSelectItem {
    encoding: StoredTerminalEncoding,
}

impl SelectItem for TerminalEncodingSelectItem {
    type Value = StoredTerminalEncoding;

    fn title(&self) -> SharedString {
        self.encoding.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.encoding
    }
}

/// 远程文件协议选择（同一连接记录内切换 SFTP / SCP / FTP）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RemoteFileProtocolSelection {
    #[default]
    Sftp,
    Scp,
    Ftp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RemoteFileProtocolSelectItem {
    protocol: RemoteFileProtocolSelection,
}

impl SelectItem for RemoteFileProtocolSelectItem {
    type Value = RemoteFileProtocolSelection;

    fn title(&self) -> SharedString {
        match self.protocol {
            RemoteFileProtocolSelection::Sftp => t!("SSH.sftp").to_string().into(),
            RemoteFileProtocolSelection::Scp => t!("SSH.scp").to_string().into(),
            RemoteFileProtocolSelection::Ftp => t!("SSH.ftp").to_string().into(),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.protocol
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TerminalTypeSelectItem {
    terminal_type: StoredTerminalType,
}

impl SelectItem for TerminalTypeSelectItem {
    type Value = StoredTerminalType;

    fn title(&self) -> SharedString {
        self.terminal_type.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.terminal_type
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AgentEndpointSelection {
    #[default]
    SystemDefault,
    #[cfg(not(windows))]
    OnePassword,
    #[cfg(not(windows))]
    Bitwarden,
    Custom,
}

#[cfg(target_os = "macos")]
const ONE_PASSWORD_AGENT_ENDPOINT: &str =
    "~/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock";
#[cfg(all(not(target_os = "macos"), not(windows)))]
const ONE_PASSWORD_AGENT_ENDPOINT: &str = "~/.1password/agent.sock";
#[cfg(not(windows))]
const BITWARDEN_AGENT_ENDPOINT: &str = "~/.bitwarden-ssh-agent.sock";

impl AgentEndpointSelection {
    #[cfg(not(windows))]
    fn preset_endpoint(self) -> Option<&'static str> {
        match self {
            Self::SystemDefault | Self::Custom => None,
            #[cfg(not(windows))]
            Self::OnePassword => Some(ONE_PASSWORD_AGENT_ENDPOINT),
            #[cfg(not(windows))]
            Self::Bitwarden => Some(BITWARDEN_AGENT_ENDPOINT),
        }
    }

    #[cfg(not(windows))]
    fn from_endpoint(endpoint: Option<&str>) -> Self {
        let Some(endpoint) = endpoint.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::SystemDefault;
        };
        if endpoint == ONE_PASSWORD_AGENT_ENDPOINT {
            return Self::OnePassword;
        }
        if endpoint == BITWARDEN_AGENT_ENDPOINT {
            return Self::Bitwarden;
        }
        Self::Custom
    }

    #[cfg(windows)]
    fn from_endpoint(endpoint: Option<&str>) -> Self {
        endpoint
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map_or(Self::SystemDefault, |_| Self::Custom)
    }

    fn endpoint(self, custom_path: &str) -> Option<String> {
        match self {
            Self::SystemDefault => None,
            Self::Custom => Some(custom_path.trim().to_string()).filter(|path| !path.is_empty()),
            #[cfg(not(windows))]
            Self::OnePassword | Self::Bitwarden => self.preset_endpoint().map(str::to_string),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AgentEndpointSelectItem {
    endpoint: AgentEndpointSelection,
}

impl SelectItem for AgentEndpointSelectItem {
    type Value = AgentEndpointSelection;

    fn title(&self) -> SharedString {
        match self.endpoint {
            AgentEndpointSelection::SystemDefault => t!("SSH.agent_endpoint_default"),
            #[cfg(not(windows))]
            AgentEndpointSelection::OnePassword => "1Password".into(),
            #[cfg(not(windows))]
            AgentEndpointSelection::Bitwarden => "Bitwarden".into(),
            AgentEndpointSelection::Custom => t!("SSH.agent_endpoint_custom"),
        }
        .to_string()
        .into()
    }

    fn value(&self) -> &Self::Value {
        &self.endpoint
    }
}

fn agent_endpoint_items() -> Vec<AgentEndpointSelectItem> {
    #[cfg(not(windows))]
    let endpoints = [
        AgentEndpointSelection::SystemDefault,
        AgentEndpointSelection::OnePassword,
        AgentEndpointSelection::Bitwarden,
        AgentEndpointSelection::Custom,
    ];
    #[cfg(windows)]
    let endpoints = [
        AgentEndpointSelection::SystemDefault,
        AgentEndpointSelection::Custom,
    ];
    endpoints
        .into_iter()
        .map(|endpoint| AgentEndpointSelectItem { endpoint })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AuthMethodSelectItem {
    method: AuthMethodSelection,
}

impl SelectItem for AuthMethodSelectItem {
    type Value = AuthMethodSelection;

    fn title(&self) -> SharedString {
        self.method.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.method
    }
}

/// 认证方式下拉的全部选项：目标主机与跳板机共用同一套顺序。
fn auth_method_items() -> Vec<AuthMethodSelectItem> {
    [
        AuthMethodSelection::Password,
        AuthMethodSelection::PrivateKey,
        AuthMethodSelection::PasswordAndPrivateKey,
        AuthMethodSelection::PrivateKeyContent,
        AuthMethodSelection::Agent,
        AuthMethodSelection::Pageant,
        AuthMethodSelection::AutoPublicKey,
        AuthMethodSelection::None,
    ]
    .into_iter()
    .map(|method| AuthMethodSelectItem { method })
    .collect()
}

/// 基础信息里的连接方式单选：决定这条连接走哪条链路。
///
/// 三者互斥：
/// - `Direct`：直接连目标主机；
/// - `Jump`：经跳板机转发（ProxyJump 语义，跳板机设置见「跳板机」页）；
/// - `BastionDirect`：基础信息里的地址/端口/用户名/认证即堡垒机登录信息，
///   由堡垒机把会话代理到资产（登录名渲染为 `用户#账号#资产`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ConnectionMode {
    #[default]
    Direct,
    Jump,
    BastionDirect,
}

pub struct SshFormWindow {
    focus_handle: FocusHandle,
    is_editing: bool,
    editing_id: Option<i64>,
    editing_cloud_id: Option<String>,
    editing_last_synced_at: Option<i64>,
    editing_owner_id: Option<String>,

    // 当前活动标签页索引
    active_tab: usize,

    // 基本信息
    name_input: Entity<InputState>,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    username_input: Entity<InputState>,
    password_input: Entity<InputState>,
    key_path_input: Entity<InputState>,
    private_key_content_input: Entity<TextareaState>,
    passphrase_input: Entity<InputState>,
    credential_picker: Entity<CredentialReferencePicker>,

    auth_method: AuthMethodSelection,
    /// 认证方式下拉框；比原来一整排单选按钮窄，默认停在「密码」。
    auth_method_select: Entity<SelectState<Vec<AuthMethodSelectItem>>>,
    agent_endpoint: AgentEndpointSelection,
    agent_endpoint_select: Entity<SelectState<Vec<AgentEndpointSelectItem>>>,
    agent_endpoint_input: Entity<InputState>,
    save_username: bool,
    save_password: bool,
    keyboard_interactive: bool,
    /// 一次性验证码（TOTP）密钥输入框：`otpauth://` 链接或裸 base32 密钥。
    otp_input: Entity<InputState>,
    /// 已解析的 TOTP 密钥；`None` 表示该主机不需要一次性验证码。
    otp_secret: Option<OtpSecret>,
    /// 密钥解析失败时的提示（输入框旁的红字）。
    otp_error: Option<SharedString>,
    /// 是否自动应答会话内 `su` / `sudo` 的密码提示。
    ///
    /// 默认关闭：`None` 与 `Some(false)` 都不应答，只有用户手动勾选（`Some(true)`）才开启。
    sudo_password_auto_fill: Option<bool>,
    /// 提权密码输入框；留空时终端后端使用本次连接的登录密码。
    sudo_password_input: Entity<InputState>,
    terminal_encoding_select: Entity<SelectState<Vec<TerminalEncodingSelectItem>>>,
    terminal_type_select: Entity<SelectState<Vec<TerminalTypeSelectItem>>>,
    workspace_select: Entity<SelectState<Vec<WorkspaceSelectItem>>>,
    team_select: Entity<SelectState<Vec<TeamSelectItem>>>,

    // 连接方式：直连 / 跳板机 / 堡垒机直连（基础信息里单选决定）
    connection_mode: ConnectionMode,
    jump_auth_method: AuthMethodSelection,
    /// 跳板机认证方式下拉框；与目标主机认证方式共用同一套选项，避免一整排单选把表单撑宽。
    jump_auth_method_select: Entity<SelectState<Vec<AuthMethodSelectItem>>>,
    /// 跳板机 Agent 端点暂不提供独立预设 UI，但编辑保存时必须保留。
    jump_agent_endpoint: Option<String>,
    /// 堡垒机直连模式下的目标资产 ID（如 JumpServer 的资产 UUID）。
    bastion_asset_input: Entity<InputState>,
    /// 堡垒机直连模式下的资产登录账号（如 root）。
    bastion_account_input: Entity<InputState>,
    /// 堡垒机直连的登录名格式预设（JumpServer / H3C SecPath）。
    bastion_user_format: BastionUserFormat,
    jump_host_input: Entity<InputState>,
    jump_port_input: Entity<InputState>,
    jump_username_input: Entity<InputState>,
    jump_password_input: Entity<InputState>,
    jump_key_path_input: Entity<InputState>,
    jump_private_key_content_input: Entity<TextareaState>,
    jump_passphrase_input: Entity<InputState>,
    jump_credential_picker: Entity<CredentialReferencePicker>,
    jump_mfa_request: Option<FormMfaRequest>,
    jump_mfa_inputs: Vec<JumpMfaInput>,
    jump_mfa_signature: Option<String>,

    // 远程文件协议（SFTP / FTP）
    remote_file_protocol_select: Entity<SelectState<Vec<RemoteFileProtocolSelectItem>>>,
    ftp_host_input: Entity<InputState>,
    ftp_port_input: Entity<InputState>,
    ftp_username_input: Entity<InputState>,
    ftp_password_input: Entity<InputState>,
    ftp_passive_mode: bool,
    ftp_use_tls: bool,
    ftp_credential_picker: Entity<CredentialReferencePicker>,

    // 独立 SFTP 账户设置
    sftp_account_use_custom: bool,
    sftp_username_input: Entity<InputState>,
    sftp_password_input: Entity<InputState>,

    // 打开方式偏好：双击/后台打开时默认进入双栏文件视图（而非终端）
    open_dual_pane_by_default: bool,

    // 代理设置
    enable_proxy: bool,
    proxy_type: ProxyTypeSelection,
    proxy_host_input: Entity<InputState>,
    proxy_port_input: Entity<InputState>,
    proxy_username_input: Entity<InputState>,
    proxy_password_input: Entity<InputState>,
    proxy_credential_picker: Entity<CredentialReferencePicker>,
    proxy_command_input: Entity<InputState>,

    // 高级设置
    connect_timeout_input: Entity<InputState>,
    keepalive_interval_input: Entity<InputState>,
    keepalive_max_input: Entity<InputState>,
    allow_legacy_algorithms: bool,
    disable_shell_integration: bool,
    /// 每个标签使用独立 SSH 连接；堡垒机资产列表不会被上一个标签复用。
    isolate_session: bool,

    // 初始化
    init_script_input: Entity<TextareaState>,
    default_directory_input: Entity<InputState>,
    sftp_default_directory_input: Entity<InputState>,

    // 其他设置
    remark_input: Entity<TextareaState>,

    last_tested_signature: Option<String>,
    /// 测试连接成功时探测到的远端操作系统 ID（/etc/os-release 的 ID 字段）
    detected_os_id: Option<String>,
    /// 手动指定的连接图标 ID（None = 自动跟随探测结果）
    manual_icon: Option<String>,
    /// 本机自定义连接图标路径（优先于内置图标）
    custom_icon_file_path: Option<String>,

    // 云同步开关
    sync_enabled: bool,

    // 连接级 AI 访问策略（issue #437）：允许 / 只读 / 禁止。
    /// 连接级 AI 访问策略（issue #437）：级别保存在 `StoredConnection::ai_access_level`
    /// 上，随连接一起保存与同步；表单只持有待写入的级别。
    ai_access_level: Entity<AiAccessLevel>,

    // 启用 X11 转发(需要本机有可用 X server,如 macOS 的 XQuartz)
    x11_forwarding: bool,

    // 启用 ForwardAgent：将本地 ssh-agent 转发给远端；选中带
    // forward_to_agent 标记的 keychain 私钥时会被 resolver 自动置为开启。
    forward_agent: bool,

    is_testing: bool,
    is_uninstalling_shell_integration: bool,
    test_result: Option<Result<Option<String>, String>>,
    /// 本次测试连接实际协商出的 X11 状态，不依赖日志文本。
    x11_test_status: Option<X11ConnectionState>,
    x11_retest_message: Option<String>,
    shell_integration_uninstall_result: Option<Result<(), String>>,
    on_saved: Option<SshFormSavedCallback>,
    save_action: SaveAction,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
struct JumpMfaInput {
    prompt: FormMfaPrompt,
    input: Entity<InputState>,
}

fn credential_capabilities_for_auth(auth_method: AuthMethodSelection) -> CredentialCapabilities {
    match auth_method {
        AuthMethodSelection::Password => CredentialCapabilities::ssh_password(),
        AuthMethodSelection::PasswordAndPrivateKey => {
            CredentialCapabilities::ssh_password_and_private_key()
        }
        AuthMethodSelection::PrivateKey | AuthMethodSelection::PrivateKeyContent => {
            CredentialCapabilities::ssh_private_key()
        }
        AuthMethodSelection::None
        | AuthMethodSelection::Agent
        | AuthMethodSelection::Pageant
        | AuthMethodSelection::AutoPublicKey => CredentialCapabilities::username_only(),
    }
}

fn build_connection_test_signature(params: &SshParams) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash as _, Hasher as _};

    let mut hasher = DefaultHasher::new();
    format!("{:?}", params).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// 从存储层的 SSH 认证方式推导需要加入本地 ssh-agent 的私钥身份。
///
/// 仅当连接开启了 ForwardAgent 时这些身份才会被加载进 agent 并转发给远端；
/// 这里只负责“有哪些私钥该进 agent”，不负责判断是否启用转发。
fn agent_identities_from_auth(auth: &SshAuthMethod) -> Vec<AgentIdentity> {
    match auth {
        SshAuthMethod::PrivateKey {
            key_path,
            passphrase,
        } => vec![AgentIdentity::PrivateKeyPath {
            key_path: key_path.clone(),
            passphrase: passphrase.clone(),
        }],
        SshAuthMethod::PrivateKeyContent {
            private_key,
            passphrase,
        } => vec![AgentIdentity::PrivateKeyContent {
            private_key: private_key.clone(),
            passphrase: passphrase.clone(),
        }],
        SshAuthMethod::Chain(steps) => steps.iter().flat_map(agent_identities_from_auth).collect(),
        SshAuthMethod::Password { .. }
        | SshAuthMethod::Agent { .. }
        | SshAuthMethod::Pageant
        | SshAuthMethod::AutoPublicKey
        | SshAuthMethod::None => Vec::new(),
    }
}

/// 推导需要加入本地 ssh-agent 的私钥身份。
///
/// 优先使用 resolver 回填的 `agent_forward_key`（keychain 私钥标记了
/// 「转发到 agent」，与本连接自身的认证方式无关，即便该连接用密码认证）；
/// 没有回填时（例如连接本身就是用私钥认证）退回从 `auth_method` 推导。
fn agent_identities_for_params(
    auth: &SshAuthMethod,
    agent_forward_key: Option<&SshAgentForwardKey>,
) -> Vec<AgentIdentity> {
    if let Some(key) = agent_forward_key {
        if let Some(private_key) = key
            .private_key_content
            .clone()
            .filter(|value| !value.is_empty())
        {
            return vec![AgentIdentity::PrivateKeyContent {
                private_key,
                passphrase: key.passphrase.clone(),
            }];
        }
        if let Some(key_path) = key
            .private_key_path
            .clone()
            .filter(|value| !value.is_empty())
        {
            return vec![AgentIdentity::PrivateKeyPath {
                key_path,
                passphrase: key.passphrase.clone(),
            }];
        }
    }
    agent_identities_from_auth(auth)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConnectionTestHostKeyRequest {
    identity: HostKeyIdentity,
    presented: HostKeyDetails,
    reason: HostKeyVerificationReason,
}

fn connection_test_host_key_request(error: &anyhow::Error) -> Option<ConnectionTestHostKeyRequest> {
    error
        .chain()
        .find_map(|cause| match cause.downcast_ref::<HostKeyRejection>()? {
            HostKeyRejection::Unknown {
                identity,
                presented,
            } => Some(ConnectionTestHostKeyRequest {
                identity: identity.clone(),
                presented: presented.clone(),
                reason: HostKeyVerificationReason::Unknown,
            }),
            HostKeyRejection::Changed {
                identity,
                presented,
                expected,
            } => Some(ConnectionTestHostKeyRequest {
                identity: identity.clone(),
                presented: presented.clone(),
                reason: HostKeyVerificationReason::Changed {
                    expected: expected.clone(),
                },
            }),
            HostKeyRejection::Revoked { .. } | HostKeyRejection::StoreUnavailable { .. } => None,
        })
}

fn xquartz_installation_warning_required(
    is_macos: bool,
    enabling_x11: bool,
    xquartz_installed: bool,
) -> bool {
    is_macos && enabling_x11 && !xquartz_installed
}

fn connection_test_needs_xquartz_warning(
    is_macos: bool,
    x11_requested: bool,
    x11_available: bool,
) -> bool {
    is_macos && x11_requested && !x11_available
}

fn xquartz_is_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        const XQUARTZ_PATHS: [&str; 2] = [
            "/Applications/Utilities/XQuartz.app",
            "/opt/X11/bin/Xquartz",
        ];
        XQUARTZ_PATHS
            .iter()
            .any(|path| std::path::Path::new(path).exists())
    }

    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

fn format_connection_error(error: &anyhow::Error, host: &str) -> String {
    format_connection_error_for_platform(error, host, cfg!(target_os = "macos"))
}

/// 测试连接成功后尽力探测远端操作系统 ID（/etc/os-release 的 ID 字段）。
/// 任何失败都返回 None，不影响连接测试结果。
async fn detect_remote_os_id(client: &mut RusshClient) -> Option<String> {
    const DETECT_COMMAND: &str =
        "cat /etc/os-release 2>/dev/null || cat /usr/lib/os-release 2>/dev/null || uname -s";

    let output = tokio::time::timeout(Duration::from_secs(5), async {
        let mut channel = client.open_channel().await.ok()?;
        channel.exec(DETECT_COMMAND).await.ok()?;

        let mut stdout = Vec::new();
        while let Some(event) = channel.recv().await {
            match event {
                ChannelEvent::Data(data) => stdout.extend(data),
                ChannelEvent::Eof | ChannelEvent::Close => break,
                _ => {}
            }
        }
        let _ = channel.close().await;
        String::from_utf8(stdout).ok()
    })
    .await
    .ok()??;

    parse_os_release_id(&output).or_else(|| parse_uname_os_id(&output))
}

/// 无 os-release 时按 `uname -s` 输出识别操作系统 ID（如 macOS、FreeBSD）。
fn parse_uname_os_id(output: &str) -> Option<String> {
    match output.trim() {
        "Darwin" => Some("macos".to_string()),
        "FreeBSD" => Some("freebsd".to_string()),
        _ => None,
    }
}

/// 从 /etc/os-release 内容中解析 ID 字段（统一小写）。
fn parse_os_release_id(content: &str) -> Option<String> {
    content
        .lines()
        .find_map(|line| {
            line.strip_prefix("ID=").map(|value| {
                value
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_lowercase()
            })
        })
        .filter(|id| !id.is_empty())
}

fn format_connection_error_for_platform(
    error: &anyhow::Error,
    host: &str,
    is_macos: bool,
) -> String {
    let detail = format!("{error:#}");
    if is_macos && is_private_network_host(host) && is_host_unreachable(error) {
        return format!("{detail}\n\n{}", t!("SSH.local_network_route_hint"));
    }
    detail
}

fn is_private_network_host(host: &str) -> bool {
    match host.trim().parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => address.is_private() || address.is_link_local(),
        Ok(IpAddr::V6(address)) => address.is_unique_local() || address.is_unicast_link_local(),
        Err(_) => false,
    }
}

fn is_host_unreachable(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::HostUnreachable)
    })
}

fn validate_save_state(
    is_testing: bool,
    is_uninstalling_shell_integration: bool,
) -> Result<(), &'static str> {
    if is_testing {
        Err("testing")
    } else if is_uninstalling_shell_integration {
        Err("uninstalling_shell_integration")
    } else {
        Ok(())
    }
}

fn save_block_message(reason: &str) -> String {
    match reason {
        "testing" => t!("SSH.save_while_testing").to_string(),
        "uninstalling_shell_integration" => {
            t!("SSH.save_while_uninstalling_shell_integration").to_string()
        }
        _ => t!("SSH.validation_error").to_string(),
    }
}

/// 勾选时显式保存双栏偏好；取消勾选时清空偏好，回落到连接类型默认打开方式。
fn preferred_open_mode_from_form(open_dual_pane_by_default: bool) -> Option<PreferredOpenMode> {
    open_dual_pane_by_default.then_some(PreferredOpenMode::DualPane)
}

/// 备注按当前输入全量写回；空内容或纯空白必须真正清除旧值。
fn apply_connection_remark(connection: &mut StoredConnection, remark: String) {
    connection.remark = (!remark.trim().is_empty()).then_some(remark);
}

/// 将跳板机配置回填到表单输入框；`enabled` 输出该配置是否处于启用状态。
#[allow(clippy::too_many_arguments)]
fn load_jump_server_into_form(
    jump: &JumpServerConfig,
    jump_auth_method: &mut AuthMethodSelection,
    connection_mode: &mut ConnectionMode,
    bastion_asset_input: &Entity<InputState>,
    bastion_account_input: &Entity<InputState>,
    bastion_user_format: &mut BastionUserFormat,
    jump_credential_reference: &mut Option<one_core::storage::CredentialReference>,
    jump_host_input: &Entity<InputState>,
    jump_port_input: &Entity<InputState>,
    jump_username_input: &Entity<InputState>,
    jump_password_input: &Entity<InputState>,
    jump_key_path_input: &Entity<InputState>,
    jump_private_key_content_input: &Entity<TextareaState>,
    jump_passphrase_input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut App,
) {
    *jump_credential_reference = jump.credential_reference.clone();
    *connection_mode = match jump.mode {
        StorageJumpMode::BastionDirect => ConnectionMode::BastionDirect,
        StorageJumpMode::ProxyJump => ConnectionMode::Jump,
    };
    if let Some(ref bastion) = jump.bastion {
        bastion_asset_input.update(cx, |s, cx| s.set_value(&bastion.asset, window, cx));
        bastion_account_input.update(cx, |s, cx| s.set_value(&bastion.account, window, cx));
        *bastion_user_format = bastion.user_format;
    }
    jump_host_input.update(cx, |s, cx| s.set_value(&jump.host, window, cx));
    jump_port_input.update(cx, |s, cx| s.set_value(&jump.port.to_string(), window, cx));
    jump_username_input.update(cx, |s, cx| s.set_value(&jump.username, window, cx));
    match jump.auth_method {
        SshAuthMethod::Password { ref password } => {
            *jump_auth_method = AuthMethodSelection::Password;
            jump_password_input.update(cx, |s, cx| s.set_value(password, window, cx));
        }
        SshAuthMethod::PrivateKey {
            ref key_path,
            ref passphrase,
        } => {
            *jump_auth_method = AuthMethodSelection::PrivateKey;
            jump_key_path_input.update(cx, |s, cx| s.set_value(key_path, window, cx));
            if let Some(ref pass) = passphrase {
                jump_passphrase_input.update(cx, |s, cx| s.set_value(pass, window, cx));
            }
        }
        SshAuthMethod::PrivateKeyContent {
            ref private_key,
            ref passphrase,
        } => {
            *jump_auth_method = AuthMethodSelection::PrivateKeyContent;
            jump_private_key_content_input.update(cx, |s, cx| s.set_value(private_key, window, cx));
            if let Some(ref pass) = passphrase {
                jump_passphrase_input.update(cx, |s, cx| s.set_value(pass, window, cx));
            }
        }
        SshAuthMethod::Chain(_) => {
            *jump_auth_method = AuthMethodSelection::PasswordAndPrivateKey;
            let (chain_password, chain_key_path, chain_private_key, chain_passphrase) =
                combined_auth_fields(&jump.auth_method);
            jump_password_input.update(cx, |s, cx| s.set_value(&chain_password, window, cx));
            jump_key_path_input.update(cx, |s, cx| s.set_value(&chain_key_path, window, cx));
            jump_private_key_content_input
                .update(cx, |s, cx| s.set_value(&chain_private_key, window, cx));
            jump_passphrase_input.update(cx, |s, cx| s.set_value(&chain_passphrase, window, cx));
        }
        SshAuthMethod::Agent { .. } => {
            *jump_auth_method = AuthMethodSelection::Agent;
        }
        SshAuthMethod::Pageant => {
            *jump_auth_method = AuthMethodSelection::Pageant;
        }
        SshAuthMethod::AutoPublicKey => {
            *jump_auth_method = AuthMethodSelection::AutoPublicKey;
        }
        SshAuthMethod::None => {
            *jump_auth_method = AuthMethodSelection::None;
        }
    }
}

fn build_jump_auth_method(
    auth_method: AuthMethodSelection,
    password: String,
    key_path: String,
    private_key: String,
    passphrase: String,
) -> SshAuthMethod {
    match auth_method {
        AuthMethodSelection::None => SshAuthMethod::None,
        AuthMethodSelection::Password => SshAuthMethod::Password { password },
        AuthMethodSelection::PasswordAndPrivateKey => SshAuthMethod::Chain(vec![
            SshAuthMethod::Password { password },
            combined_key_factor(key_path, private_key, passphrase),
        ]),
        AuthMethodSelection::PrivateKey => SshAuthMethod::PrivateKey {
            key_path,
            passphrase: if passphrase.is_empty() {
                None
            } else {
                Some(passphrase)
            },
        },
        AuthMethodSelection::PrivateKeyContent => SshAuthMethod::PrivateKeyContent {
            private_key,
            passphrase: if passphrase.is_empty() {
                None
            } else {
                Some(passphrase)
            },
        },
        AuthMethodSelection::Agent => SshAuthMethod::Agent { endpoint: None },
        AuthMethodSelection::Pageant => SshAuthMethod::Pageant,
        AuthMethodSelection::AutoPublicKey => SshAuthMethod::AutoPublicKey,
    }
}

/// 组合认证里的密钥因素：优先使用密钥路径，路径为空时才退回私钥内容。
fn combined_key_factor(key_path: String, private_key: String, passphrase: String) -> SshAuthMethod {
    let passphrase = if passphrase.is_empty() {
        None
    } else {
        Some(passphrase)
    };
    if key_path.is_empty() && !private_key.is_empty() {
        SshAuthMethod::PrivateKeyContent {
            private_key,
            passphrase,
        }
    } else {
        SshAuthMethod::PrivateKey {
            key_path,
            passphrase,
        }
    }
}

/// 把「密码 + 密钥」认证链拆成各输入框的回填值。
fn combined_auth_fields(auth: &SshAuthMethod) -> (String, String, String, String) {
    let mut password = String::new();
    let mut key_path = String::new();
    let mut private_key = String::new();
    let mut passphrase = String::new();
    if let SshAuthMethod::Chain(steps) = auth {
        for step in steps {
            match step {
                SshAuthMethod::Password { password: value } => password.clone_from(value),
                SshAuthMethod::PrivateKey {
                    key_path: path,
                    passphrase: pass,
                } => {
                    key_path.clone_from(path);
                    if let Some(pass) = pass {
                        passphrase.clone_from(pass);
                    }
                }
                SshAuthMethod::PrivateKeyContent {
                    private_key: content,
                    passphrase: pass,
                } => {
                    private_key.clone_from(content);
                    if let Some(pass) = pass {
                        passphrase.clone_from(pass);
                    }
                }
                _ => {}
            }
        }
    }
    (password, key_path, private_key, passphrase)
}

/// 存储层认证方式 → 运行时认证方式（组合认证递归展开）。

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum ProxyTypeSelection {
    #[default]
    Socks5,
    Http,
}

/// 私钥路径输入框的位置：主连接与跳板机各有一个，都需要能选文件。
#[derive(Clone, Copy)]
enum KeyPathTarget {
    Primary,
    Jump,
}

impl KeyPathTarget {
    fn button_id(self) -> &'static str {
        match self {
            Self::Primary => "browse-key-path",
            Self::Jump => "browse-jump-key-path",
        }
    }

    fn copy_button_id(self) -> &'static str {
        match self {
            Self::Primary => "copy-public-key",
            Self::Jump => "copy-jump-public-key",
        }
    }

    /// 拖放目标 id：同一行既是输入框容器也是私钥文件落点。
    fn drop_id(self) -> &'static str {
        match self {
            Self::Primary => "key-path-drop",
            Self::Jump => "jump-key-path-drop",
        }
    }

    fn input(self, form: &SshFormWindow) -> &Entity<InputState> {
        match self {
            Self::Primary => &form.key_path_input,
            Self::Jump => &form.jump_key_path_input,
        }
    }

    /// 与私钥配套的口令输入框：`.ppk` 的公钥不需要口令，但 OpenSSH 私钥需要。
    fn passphrase_input(self, form: &SshFormWindow) -> &Entity<InputState> {
        match self {
            Self::Primary => &form.passphrase_input,
            Self::Jump => &form.jump_passphrase_input,
        }
    }
}

impl SshFormWindow {
    pub fn new(config: SshFormWindowConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let is_editing = config.is_editing();
        let on_saved = config.on_saved.clone();
        let editing_id = config.editing_connection.as_ref().and_then(|c| c.id);
        let editing_cloud_id = config
            .editing_connection
            .as_ref()
            .and_then(|c| c.cloud_id.clone());
        let editing_last_synced_at = config
            .editing_connection
            .as_ref()
            .and_then(|c| c.last_synced_at);
        let editing_owner_id = config
            .editing_connection
            .as_ref()
            .and_then(|c| c.owner_id.clone());

        // 基本信息
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.name_placeholder")));
        let host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.host_placeholder")));
        let port_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("22");
            state.set_value("22", window, cx);
            state
        });
        let username_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.username_placeholder")));
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.password_placeholder"))
                .masked(true)
        });
        let otp_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.otp_placeholder")));
        let sudo_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.sudo_password_placeholder"))
                .masked(true)
        });
        let key_path_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.key_path_placeholder")));
        let private_key_content_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("SSH.private_key_content_placeholder"))
                .auto_grow(6, 12)
        });
        let passphrase_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.passphrase_placeholder"))
                .masked(true)
        });
        let agent_endpoint_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("SSH.agent_endpoint_placeholder"))
        });

        // 跳板机设置
        let jump_host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.host_placeholder")));
        let jump_port_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("22");
            state.set_value("22", window, cx);
            state
        });
        let bastion_asset_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("SSH.bastion_asset_placeholder")));
        let bastion_account_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("SSH.bastion_account_placeholder"))
        });
        let jump_username_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.username_placeholder")));
        let jump_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.password_placeholder"))
                .masked(true)
        });
        let jump_key_path_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.key_path_placeholder")));
        let jump_private_key_content_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("SSH.private_key_content_placeholder"))
                .auto_grow(6, 12)
        });
        let jump_passphrase_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.passphrase_placeholder"))
                .masked(true)
        });

        // 独立 SFTP 账户设置
        let sftp_username_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.username_placeholder")));
        let sftp_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.password_placeholder"))
                .masked(true)
        });

        // 代理设置
        let proxy_host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.proxy_host")));
        let proxy_port_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("1080");
            state.set_value("1080", window, cx);
            state
        });
        let proxy_username_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.proxy_username")));
        let proxy_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.proxy_password"))
                .masked(true)
        });
        let proxy_command_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("SSH.proxy_command_placeholder")));

        // 高级设置
        let connect_timeout_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("30");
            state.set_value("30", window, cx);
            state
        });
        let keepalive_interval_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("20");
            state.set_value("20", window, cx);
            state
        });
        let keepalive_max_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("3");
            state.set_value("3", window, cx);
            state
        });

        // 初始化
        let init_script_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("SSH.init_script_placeholder"))
                .auto_grow(3, 8)
        });
        let default_directory_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("SSH.default_directory_placeholder"))
        });
        let sftp_default_directory_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("SSH.sftp_default_directory_placeholder"))
        });

        // 其他设置
        let remark_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("SSH.remark_placeholder"))
                .auto_grow(3, 10)
        });

        let mut workspace_items = vec![WorkspaceSelectItem::none()];
        workspace_items.extend(
            config
                .workspaces
                .iter()
                .map(WorkspaceSelectItem::from_workspace),
        );
        let workspace_select =
            cx.new(|cx| SelectState::new(workspace_items, Some(Default::default()), window, cx));
        let terminal_encoding_items = StoredTerminalEncoding::all()
            .iter()
            .copied()
            .map(|encoding| TerminalEncodingSelectItem { encoding })
            .collect::<Vec<_>>();
        // 新连接默认用设置里的终端编码（issue #345），编辑已有连接时下面会回填真实值。
        let default_terminal_encoding = AppSettings::global(cx).terminal_default_encoding;
        let terminal_encoding_select = cx.new(|cx| {
            let mut state = SelectState::new(terminal_encoding_items, None, window, cx);
            state = state.searchable(true);
            state.set_selected_value(&default_terminal_encoding, window, cx);
            state
        });
        let terminal_type_items = StoredTerminalType::all()
            .iter()
            .copied()
            .map(|terminal_type| TerminalTypeSelectItem { terminal_type })
            .collect::<Vec<_>>();
        let terminal_type_select = cx.new(|cx| {
            let mut state = SelectState::new(terminal_type_items, None, window, cx);
            state.set_selected_value(&StoredTerminalType::default(), window, cx);
            state
        });

        let remote_file_protocol_items = [
            RemoteFileProtocolSelection::Sftp,
            RemoteFileProtocolSelection::Scp,
            RemoteFileProtocolSelection::Ftp,
        ]
        .iter()
        .copied()
        .map(|protocol| RemoteFileProtocolSelectItem { protocol })
        .collect::<Vec<_>>();
        let remote_file_protocol_select = cx.new(|cx| {
            let mut state = SelectState::new(remote_file_protocol_items, None, window, cx);
            state.set_selected_value(&RemoteFileProtocolSelection::Sftp, window, cx);
            state
        });
        let ftp_host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.ftp_host_placeholder")));
        let ftp_port_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("SSH.ftp_port_placeholder")));
        let ftp_username_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("SSH.ftp_username_placeholder")));
        let ftp_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("SSH.ftp_password_placeholder"))
                .masked(true)
        });

        let team_select = create_team_select(&config.teams, None, window, cx);

        let mut ftp_passive_mode = true;
        let mut ftp_use_tls = false;
        let mut ftp_credential_reference = None;

        let mut auth_method = AuthMethodSelection::Password;
        let mut agent_endpoint = AgentEndpointSelection::default();
        let mut jump_agent_endpoint = None;
        let mut save_username = true;
        let mut save_password = true;
        let mut keyboard_interactive = true;
        let mut otp_secret: Option<OtpSecret> = None;
        let mut sudo_password_auto_fill: Option<bool> = None;
        let mut jump_auth_method = AuthMethodSelection::Password;
        let mut connection_mode = ConnectionMode::Direct;
        let mut bastion_user_format = BastionUserFormat::default();
        // 新建连接向导指定了目标分组时预选该分组（编辑 / 复制连接走下面的回填逻辑）。
        let mut workspace_id: Option<i64> = if is_editing || config.initial_connection.is_some() {
            None
        } else {
            config.initial_workspace_id
        };
        let mut enable_proxy = false;
        let mut proxy_type = ProxyTypeSelection::default();
        let mut sync_enabled = true; // 默认启用云同步
        let mut ai_access_level = AiAccessLevel::Allowed; // 默认允许 AI 访问
        let mut x11_forwarding = false;
        let mut forward_agent = false;
        let mut allow_legacy_algorithms = false;
        let mut disable_shell_integration = false;
        let mut isolate_session = false;
        let mut sftp_account_use_custom = false;
        let mut open_dual_pane_by_default = false;
        let mut detected_os_id: Option<String> = None;
        let mut manual_icon: Option<String> = None;
        let mut custom_icon_file_path: Option<String> = None;
        let mut credential_reference = None;
        let mut jump_credential_reference = None;
        let mut proxy_credential_reference = None;

        if let Some(conn) = config.connection_to_load() {
            // 加载同步状态
            sync_enabled = conn.sync_enabled;

            // 回填连接级 AI 访问策略（连接字段，缺省即「允许」）。
            ai_access_level = connection_form::ai_access::stored_level(conn.id, cx);

            // 加载打开方式偏好
            open_dual_pane_by_default =
                conn.preferred_open_mode == Some(PreferredOpenMode::DualPane);

            if let Ok(params) = conn.to_ssh_params() {
                credential_reference = params.credential_reference.clone();
                save_username = !params.prompts_for_username();
                save_password = !params.prompts_for_password();
                keyboard_interactive = params.keyboard_interactive_enabled();
                if let Some(secret) = params.otp.clone() {
                    otp_input.update(cx, |s, cx| {
                        s.set_value(&secret.otpauth_uri(), window, cx);
                    });
                    otp_secret = Some(secret);
                }
                sudo_password_auto_fill = params.account_expect.elevation.auto_fill;
                if !params.account_expect.elevation.password.is_empty() {
                    let elevation_password = params.account_expect.elevation.password.clone();
                    sudo_password_input.update(cx, |s, cx| {
                        s.set_value(&elevation_password, window, cx);
                    });
                }
                detected_os_id = params.os_id.clone();
                manual_icon = params.icon.clone();
                custom_icon_file_path = params.icon_file_path.clone();
                name_input.update(cx, |s, cx| s.set_value(&conn.name, window, cx));
                host_input.update(cx, |s, cx| s.set_value(&params.host, window, cx));
                port_input.update(cx, |s, cx| {
                    s.set_value(&params.port.to_string(), window, cx)
                });
                username_input.update(cx, |s, cx| s.set_value(&params.username, window, cx));

                match params.auth_method {
                    SshAuthMethod::Password { ref password } => {
                        auth_method = AuthMethodSelection::Password;
                        password_input.update(cx, |s, cx| s.set_value(password, window, cx));
                    }
                    SshAuthMethod::PrivateKey {
                        ref key_path,
                        ref passphrase,
                    } => {
                        auth_method = AuthMethodSelection::PrivateKey;
                        key_path_input.update(cx, |s, cx| s.set_value(key_path, window, cx));
                        if let Some(ref pass) = passphrase {
                            passphrase_input.update(cx, |s, cx| s.set_value(pass, window, cx));
                        }
                    }
                    SshAuthMethod::PrivateKeyContent {
                        ref private_key,
                        ref passphrase,
                    } => {
                        auth_method = AuthMethodSelection::PrivateKeyContent;
                        private_key_content_input
                            .update(cx, |s, cx| s.set_value(private_key, window, cx));
                        if let Some(ref pass) = passphrase {
                            passphrase_input.update(cx, |s, cx| s.set_value(pass, window, cx));
                        }
                    }
                    SshAuthMethod::Chain(_) => {
                        auth_method = AuthMethodSelection::PasswordAndPrivateKey;
                        let (chain_password, chain_key_path, chain_private_key, chain_passphrase) =
                            combined_auth_fields(&params.auth_method);
                        password_input.update(cx, |s, cx| s.set_value(&chain_password, window, cx));
                        key_path_input.update(cx, |s, cx| s.set_value(&chain_key_path, window, cx));
                        private_key_content_input
                            .update(cx, |s, cx| s.set_value(&chain_private_key, window, cx));
                        passphrase_input
                            .update(cx, |s, cx| s.set_value(&chain_passphrase, window, cx));
                    }
                    SshAuthMethod::Agent { ref endpoint } => {
                        auth_method = AuthMethodSelection::Agent;
                        agent_endpoint = AgentEndpointSelection::from_endpoint(endpoint.as_deref());
                        if let Some(endpoint) = endpoint {
                            agent_endpoint_input.update(cx, |state, cx| {
                                state.set_value(endpoint, window, cx);
                            });
                        }
                    }
                    SshAuthMethod::Pageant => {
                        auth_method = AuthMethodSelection::Pageant;
                    }
                    SshAuthMethod::AutoPublicKey => {
                        auth_method = AuthMethodSelection::AutoPublicKey;
                    }
                    SshAuthMethod::None => {
                        auth_method = AuthMethodSelection::None;
                    }
                }

                // 加载高级设置
                if let Some(timeout) = params.connect_timeout {
                    connect_timeout_input
                        .update(cx, |s, cx| s.set_value(&timeout.to_string(), window, cx));
                }
                if let Some(interval) = params.keepalive_interval {
                    keepalive_interval_input
                        .update(cx, |s, cx| s.set_value(&interval.to_string(), window, cx));
                }
                if let Some(max) = params.keepalive_max {
                    keepalive_max_input
                        .update(cx, |s, cx| s.set_value(&max.to_string(), window, cx));
                }

                // 加载初始化设置
                if let Some(ref dir) = params.default_directory {
                    default_directory_input.update(cx, |s, cx| s.set_value(dir, window, cx));
                }
                if let Some(ref dir) = params.sftp_default_directory {
                    sftp_default_directory_input.update(cx, |s, cx| s.set_value(dir, window, cx));
                }
                if let Some(ref script) = params.init_script {
                    init_script_input.update(cx, |s, cx| s.set_value(script, window, cx));
                }
                x11_forwarding = params.x11_forwarding.unwrap_or(false);
                forward_agent = params.forward_agent.unwrap_or(false);
                allow_legacy_algorithms = params.allow_legacy_algorithms.unwrap_or(false);
                disable_shell_integration = params.disable_shell_integration.unwrap_or(false);
                isolate_session = params.isolate_session_enabled();
                terminal_encoding_select.update(cx, |select, cx| {
                    select.set_selected_value(&params.terminal_encoding, window, cx);
                });
                terminal_type_select.update(cx, |select, cx| {
                    select.set_selected_value(&params.terminal_type, window, cx);
                });

                // 加载跳板机设置：启用与停用保留的配置都回填表单，仅启用状态不同
                if let Some(ref jump) = params.jump_server {
                    jump_agent_endpoint = jump.auth_method.agent_endpoint().map(str::to_string);
                    load_jump_server_into_form(
                        jump,
                        &mut jump_auth_method,
                        &mut connection_mode,
                        &bastion_asset_input,
                        &bastion_account_input,
                        &mut bastion_user_format,
                        &mut jump_credential_reference,
                        &jump_host_input,
                        &jump_port_input,
                        &jump_username_input,
                        &jump_password_input,
                        &jump_key_path_input,
                        &jump_private_key_content_input,
                        &jump_passphrase_input,
                        window,
                        cx,
                    );
                }
                if let Some(ref jump) = params.disabled_jump_server {
                    jump_agent_endpoint = jump.auth_method.agent_endpoint().map(str::to_string);
                    // 停用保留的配置只回填输入框，不改变连接方式（保持直连）。
                    let mut ignored_mode = ConnectionMode::Direct;
                    load_jump_server_into_form(
                        jump,
                        &mut jump_auth_method,
                        &mut ignored_mode,
                        &bastion_asset_input,
                        &bastion_account_input,
                        &mut bastion_user_format,
                        &mut jump_credential_reference,
                        &jump_host_input,
                        &jump_port_input,
                        &jump_username_input,
                        &jump_password_input,
                        &jump_key_path_input,
                        &jump_private_key_content_input,
                        &jump_passphrase_input,
                        window,
                        cx,
                    );
                }

                // 加载远程文件协议与 FTP 参数
                if let Some(remote_file) = params.remote_file.as_ref() {
                    if remote_file.protocol == one_core::storage::models::RemoteFileProtocol::Ftp {
                        remote_file_protocol_select.update(cx, |select, cx| {
                            select.set_selected_value(
                                &RemoteFileProtocolSelection::Ftp,
                                window,
                                cx,
                            );
                        });
                        if let Some(ref ftp) = remote_file.ftp {
                            ftp_host_input.update(cx, |s, cx| s.set_value(&ftp.host, window, cx));
                            ftp_port_input
                                .update(cx, |s, cx| s.set_value(&ftp.port.to_string(), window, cx));
                            ftp_username_input
                                .update(cx, |s, cx| s.set_value(&ftp.username, window, cx));
                            ftp_password_input
                                .update(cx, |s, cx| s.set_value(&ftp.password, window, cx));
                            ftp_passive_mode = ftp.passive_mode;
                            ftp_use_tls = ftp.use_tls;
                            ftp_credential_reference = ftp.credential_reference.clone();
                        }
                    } else if remote_file.protocol
                        == one_core::storage::models::RemoteFileProtocol::Scp
                    {
                        remote_file_protocol_select.update(cx, |select, cx| {
                            select.set_selected_value(
                                &RemoteFileProtocolSelection::Scp,
                                window,
                                cx,
                            );
                        });
                    }
                }

                // 加载独立 SFTP 账户设置
                if let Some(ref sftp_account) = params.sftp_account {
                    sftp_account_use_custom = true;
                    sftp_username_input
                        .update(cx, |s, cx| s.set_value(&sftp_account.username, window, cx));
                    sftp_password_input
                        .update(cx, |s, cx| s.set_value(&sftp_account.password, window, cx));
                }

                // 加载代理设置
                if let Some(ref proxy) = params.proxy {
                    proxy_credential_reference = proxy.credential_reference.clone();
                    enable_proxy = true;
                    proxy_type = match proxy.proxy_type {
                        StorageProxyType::Socks5 => ProxyTypeSelection::Socks5,
                        StorageProxyType::Http => ProxyTypeSelection::Http,
                    };
                    proxy_host_input.update(cx, |s, cx| s.set_value(&proxy.host, window, cx));
                    proxy_port_input
                        .update(cx, |s, cx| s.set_value(&proxy.port.to_string(), window, cx));
                    if let Some(ref username) = proxy.username {
                        proxy_username_input.update(cx, |s, cx| s.set_value(username, window, cx));
                    }
                    if let Some(ref password) = proxy.password {
                        proxy_password_input.update(cx, |s, cx| s.set_value(password, window, cx));
                    }
                }

                // 加载 ProxyCommand（issue #540）
                if let Some(ref command) = params.proxy_command {
                    proxy_command_input.update(cx, |s, cx| s.set_value(command, window, cx));
                }
            }
            workspace_id = conn.workspace_id;

            // 加载团队归属
            if let Some(ref team_id) = conn.team_id {
                team_select.update(cx, |select, cx| {
                    select.set_selected_value(&Some(team_id.clone()), window, cx);
                });
            }

            // 加载备注
            if let Some(ref remark) = conn.remark {
                remark_input.update(cx, |s, cx| s.set_value(remark, window, cx));
            }
        }

        if let Some(ws_id) = workspace_id {
            workspace_select.update(cx, |select, cx| {
                select.set_selected_value(&Some(ws_id), window, cx);
            });
        }

        // 认证方式用下拉框呈现：一整排单选按钮在窄窗口 / 多语言长标签下会换行撑宽表单，
        // 而它本质上只是一个单选项。默认停在「密码」，与 `SshAuthOption::default()` 一致。
        let auth_method_select = cx.new(|cx| {
            let mut state = SelectState::new(auth_method_items(), None, window, cx);
            state.set_selected_value(&auth_method, window, cx);
            state
        });
        let agent_endpoint_select = cx.new(|cx| {
            let mut state = SelectState::new(agent_endpoint_items(), None, window, cx);
            state.set_selected_value(&agent_endpoint, window, cx);
            state
        });
        // 跳板机认证方式与目标主机同构，也用下拉框，省掉一整排单选按钮。
        let jump_auth_method_select = cx.new(|cx| {
            let mut state = SelectState::new(auth_method_items(), None, window, cx);
            state.set_selected_value(&jump_auth_method, window, cx);
            state
        });

        let credential_picker = create_credential_picker(
            CredentialPickerConfig::new(
                "ssh-credential",
                credential_capabilities_for_auth(auth_method),
            )
            .reference(credential_reference),
            window,
            cx,
        );
        let jump_credential_picker = create_credential_picker(
            CredentialPickerConfig::new(
                "ssh-jump-credential",
                credential_capabilities_for_auth(jump_auth_method),
            )
            .reference(jump_credential_reference),
            window,
            cx,
        );
        let proxy_credential_picker = create_credential_picker(
            CredentialPickerConfig::new("ssh-proxy-credential", CredentialCapabilities::login())
                .reference(proxy_credential_reference),
            window,
            cx,
        );
        let ftp_credential_picker = create_credential_picker(
            CredentialPickerConfig::new("ssh-ftp-credential", CredentialCapabilities::login())
                .reference(ftp_credential_reference),
            window,
            cx,
        );
        let subscriptions = vec![
            cx.subscribe(&credential_picker, |_, _, _: &CredentialPickerEvent, cx| {
                cx.notify()
            }),
            cx.subscribe(
                &jump_credential_picker,
                |_, _, _: &CredentialPickerEvent, cx| cx.notify(),
            ),
            cx.subscribe(
                &proxy_credential_picker,
                |_, _, _: &CredentialPickerEvent, cx| cx.notify(),
            ),
            cx.subscribe(
                &ftp_credential_picker,
                |_, _, _: &CredentialPickerEvent, cx| cx.notify(),
            ),
            cx.subscribe_in(
                &otp_input,
                window,
                |this, input, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        let value = input.read(cx).text().to_string();
                        this.apply_otp_input(&value, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &auth_method_select,
                window,
                |this, _, event: &SelectEvent<Vec<AuthMethodSelectItem>>, window, cx| {
                    if let SelectEvent::Confirm(Some(method)) = event {
                        this.set_auth_method(*method, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &agent_endpoint_select,
                window,
                |this, _, event: &SelectEvent<Vec<AgentEndpointSelectItem>>, window, cx| {
                    if let SelectEvent::Confirm(Some(endpoint)) = event {
                        this.set_agent_endpoint(*endpoint, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &jump_auth_method_select,
                window,
                |this, _, event: &SelectEvent<Vec<AuthMethodSelectItem>>, window, cx| {
                    if let SelectEvent::Confirm(Some(method)) = event {
                        this.set_jump_auth_method(*method, window, cx);
                    }
                },
            ),
        ];
        // 验证码按时间窗口滚动，配置了密钥时每秒刷新一次，让预览里的验证码与剩余秒数保持准确。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.otp_secret.is_some() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let ai_access_level = cx.new(|_| ai_access_level);

        Self {
            focus_handle: cx.focus_handle(),
            is_editing,
            editing_id,
            editing_cloud_id,
            editing_last_synced_at,
            editing_owner_id,
            active_tab: 0,
            name_input,
            host_input,
            port_input,
            username_input,
            password_input,
            key_path_input,
            private_key_content_input,
            passphrase_input,
            credential_picker,
            auth_method_select,
            auth_method,
            agent_endpoint,
            agent_endpoint_select,
            agent_endpoint_input,
            jump_auth_method_select,
            save_username,
            save_password,
            keyboard_interactive,
            otp_input,
            otp_secret,
            otp_error: None,
            sudo_password_auto_fill,
            sudo_password_input,
            terminal_encoding_select,
            terminal_type_select,
            workspace_select,
            team_select,
            connection_mode,
            jump_auth_method,
            jump_agent_endpoint,
            bastion_asset_input,
            bastion_account_input,
            bastion_user_format,
            jump_host_input,
            jump_port_input,
            jump_username_input,
            jump_password_input,
            jump_key_path_input,
            jump_private_key_content_input,
            jump_passphrase_input,
            jump_credential_picker,
            jump_mfa_request: None,
            jump_mfa_inputs: Vec::new(),
            jump_mfa_signature: None,
            remote_file_protocol_select,
            ftp_host_input,
            ftp_port_input,
            ftp_username_input,
            ftp_password_input,
            ftp_passive_mode,
            ftp_use_tls,
            ftp_credential_picker,
            sftp_account_use_custom,
            sftp_username_input,
            sftp_password_input,
            open_dual_pane_by_default,
            enable_proxy,
            proxy_type,
            proxy_host_input,
            proxy_port_input,
            proxy_username_input,
            proxy_password_input,
            proxy_credential_picker,
            proxy_command_input,
            connect_timeout_input,
            keepalive_interval_input,
            keepalive_max_input,
            allow_legacy_algorithms,
            disable_shell_integration,
            isolate_session,
            init_script_input,
            default_directory_input,
            sftp_default_directory_input,
            remark_input,
            last_tested_signature: None,
            detected_os_id,
            manual_icon,
            custom_icon_file_path,
            sync_enabled,
            ai_access_level,
            x11_forwarding,
            forward_agent,
            is_testing: false,
            is_uninstalling_shell_integration: false,
            test_result: None,
            x11_test_status: None,
            x11_retest_message: None,
            shell_integration_uninstall_result: None,
            on_saved,
            save_action: SaveAction::Close,
            _subscriptions: subscriptions,
        }
    }

    fn get_workspace_id(&self, cx: &App) -> Option<i64> {
        self.workspace_select
            .read(cx)
            .selected_value()
            .cloned()
            .flatten()
    }

    fn get_team_id(&self, cx: &App) -> Option<String> {
        selected_team_id(&self.team_select, cx)
    }

    fn request_team_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        refresh_team_options(&self.team_select, window, cx);
    }

    fn set_auth_method(
        &mut self,
        auth_method: AuthMethodSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.auth_method = auth_method;
        self.auth_method_select.update(cx, |select, cx| {
            select.set_selected_value(&auth_method, window, cx);
        });
        self.credential_picker.update(cx, |picker, cx| {
            picker.set_capabilities(credential_capabilities_for_auth(auth_method), window, cx);
        });
        cx.notify();
    }

    fn set_agent_endpoint(
        &mut self,
        endpoint: AgentEndpointSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_endpoint = endpoint;
        self.agent_endpoint_select.update(cx, |select, cx| {
            select.set_selected_value(&endpoint, window, cx);
        });
        cx.notify();
    }

    /// 切换连接方式：离开「跳板机」时清掉该页的 MFA 状态，避免带着上一次的交互残留。
    fn set_connection_mode(&mut self, mode: ConnectionMode, cx: &mut Context<Self>) {
        if self.connection_mode == mode {
            return;
        }
        self.connection_mode = mode;
        if mode != ConnectionMode::Jump {
            self.clear_jump_mfa_fields();
        }
        cx.notify();
    }

    /// 切换堡垒机直连的登录名格式：只改变用户名渲染规则，保留已填的资产/账号。
    fn set_bastion_user_format(&mut self, format: BastionUserFormat, cx: &mut Context<Self>) {
        if self.bastion_user_format == format {
            return;
        }
        self.bastion_user_format = format;
        cx.notify();
    }

    fn set_jump_auth_method(
        &mut self,
        auth_method: AuthMethodSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_auth_method = auth_method;
        self.jump_auth_method_select.update(cx, |select, cx| {
            select.set_selected_value(&auth_method, window, cx);
        });
        self.jump_credential_picker.update(cx, |picker, cx| {
            picker.set_capabilities(credential_capabilities_for_auth(auth_method), window, cx);
        });
        cx.notify();
    }

    /// 读取跳板机表单当前配置；主机为空或缺少用户名时返回 `None`。
    ///
    /// 启用与停用状态共用本方法，保证停用时已填信息仍可完整持久化。
    fn collect_jump_server_config(&self, cx: &App) -> Option<JumpServerConfig> {
        let jump_host = self.jump_host_input.read(cx).text().to_string();
        let jump_username = self.jump_username_input.read(cx).text().to_string();
        let jump_picker = self.jump_credential_picker.read(cx);
        // 钥匙串条目自带用户名时以记录为准；没有用户名时用这里保存的值（表单会把
        // 这一栏放出来）。两边都空说明配置还不完整。
        let jump_username_from_keychain = jump_picker.field_referenced(CredentialField::Username);
        // 钥匙串没有用户名时这一栏必须填，两边都空就算配置不完整。
        let jump_needs_username = !jump_username_from_keychain && jump_username.trim().is_empty();
        if jump_host.is_empty() || jump_needs_username {
            return None;
        }
        let jump_port: u16 = self
            .jump_port_input
            .read(cx)
            .text()
            .to_string()
            .parse()
            .unwrap_or(22);
        let jump_password = self.jump_password_input.read(cx).text().to_string();
        let jump_key_path = self.jump_key_path_input.read(cx).text().to_string();
        let jump_private_key = self
            .jump_private_key_content_input
            .read(cx)
            .text()
            .to_string();
        let jump_passphrase = self.jump_passphrase_input.read(cx).text().to_string();
        let mut auth_method = build_jump_auth_method(
            self.jump_auth_method,
            jump_password,
            jump_key_path,
            jump_private_key,
            jump_passphrase,
        );
        if let SshAuthMethod::Agent { endpoint } = &mut auth_method {
            endpoint.clone_from(&self.jump_agent_endpoint);
        }
        Some(JumpServerConfig {
            host: jump_host,
            port: jump_port,
            username: jump_username,
            credential_reference: jump_picker.selected_reference(),
            auth_method,
            mode: StorageJumpMode::ProxyJump,
            bastion: None,
        })
    }

    /// 堡垒机直连的资产账号；两栏任一为空都返回 `None`（保存时会被校验拦住）。
    fn collect_bastion_target(&self, cx: &App) -> Option<BastionTarget> {
        let asset = self
            .bastion_asset_input
            .read(cx)
            .text()
            .to_string()
            .trim()
            .to_string();
        let account = self
            .bastion_account_input
            .read(cx)
            .text()
            .to_string()
            .trim()
            .to_string();
        if asset.is_empty() || account.is_empty() {
            return None;
        }
        Some(BastionTarget {
            asset,
            account,
            user_format: self.bastion_user_format,
        })
    }

    /// 堡垒机直连模式下的「跳板机配置」：地址/端口/用户名/认证直接取基础信息，
    /// 只额外挂上资产与账号。登录名按所选的堡垒机格式渲染
    /// （JumpServer `用户#账号#资产` / H3C `用户/资产地址/资产账号`）。
    fn build_bastion_direct_jump_config(
        &self,
        cx: &App,
        host: String,
        port: u16,
        username: String,
        credential_reference: Option<one_core::storage::CredentialReference>,
        auth_method: SshAuthMethod,
    ) -> Option<JumpServerConfig> {
        Some(JumpServerConfig {
            host,
            port,
            username,
            credential_reference,
            auth_method,
            mode: StorageJumpMode::BastionDirect,
            bastion: self.collect_bastion_target(cx),
        })
    }

    fn build_ssh_params(&self, cx: &App) -> Option<SshParams> {
        let host = self.host_input.read(cx).text().to_string();
        let port: u16 = self
            .port_input
            .read(cx)
            .text()
            .to_string()
            .parse()
            .unwrap_or(22);
        let username = self.username_input.read(cx).text().to_string();
        let credential_picker = self.credential_picker.read(cx);
        let credential_reference = credential_picker.selected_reference();
        // 认证方式与「连接时输入」由钥匙串记录决定；用户名在记录里没有时回退到
        // 这里保存的值（表单在这种情况下会把用户名一栏放出来）。
        let keychain_selected = credential_reference.is_some();
        let username_from_keychain = credential_picker.field_referenced(CredentialField::Username);
        let needs_username = !username_from_keychain
            && username.trim().is_empty()
            && (keychain_selected || self.save_username);

        if host.is_empty() || needs_username {
            return None;
        }
        if credential_reference.is_none()
            && self.auth_method == AuthMethodSelection::Agent
            && self.agent_endpoint == AgentEndpointSelection::Custom
            && self
                .agent_endpoint_input
                .read(cx)
                .text()
                .to_string()
                .trim()
                .is_empty()
        {
            return None;
        }
        // 堡垒机直连没有资产或账号就渲染不出「用户#账号#资产」登录名，拦住半成品配置。
        if self.connection_mode == ConnectionMode::BastionDirect
            && self.collect_bastion_target(cx).is_none()
        {
            return None;
        }

        let auth_method = match self.auth_method {
            AuthMethodSelection::None => SshAuthMethod::None,
            AuthMethodSelection::Password => {
                let password = self.password_input.read(cx).text().to_string();
                SshAuthMethod::Password { password }
            }
            AuthMethodSelection::PrivateKey => {
                let key_path = self.key_path_input.read(cx).text().to_string();
                let passphrase = {
                    let p = self.passphrase_input.read(cx).text().to_string();
                    if p.is_empty() { None } else { Some(p) }
                };
                SshAuthMethod::PrivateKey {
                    key_path,
                    passphrase,
                }
            }
            AuthMethodSelection::PrivateKeyContent => {
                let private_key = self.private_key_content_input.read(cx).text().to_string();
                let passphrase = {
                    let p = self.passphrase_input.read(cx).text().to_string();
                    if p.is_empty() { None } else { Some(p) }
                };
                SshAuthMethod::PrivateKeyContent {
                    private_key,
                    passphrase,
                }
            }
            AuthMethodSelection::PasswordAndPrivateKey => {
                let password = self.password_input.read(cx).text().to_string();
                let key_path = self.key_path_input.read(cx).text().to_string();
                let private_key = self.private_key_content_input.read(cx).text().to_string();
                let passphrase = self.passphrase_input.read(cx).text().to_string();
                SshAuthMethod::Chain(vec![
                    SshAuthMethod::Password { password },
                    combined_key_factor(key_path, private_key, passphrase),
                ])
            }
            AuthMethodSelection::Agent => SshAuthMethod::Agent {
                endpoint: self
                    .agent_endpoint
                    .endpoint(&self.agent_endpoint_input.read(cx).text().to_string()),
            },
            AuthMethodSelection::Pageant => SshAuthMethod::Pageant,
            AuthMethodSelection::AutoPublicKey => SshAuthMethod::AutoPublicKey,
        };

        // 高级设置
        let connect_timeout: Option<u64> = self
            .connect_timeout_input
            .read(cx)
            .text()
            .to_string()
            .parse()
            .ok();
        let keepalive_interval: Option<u64> = self
            .keepalive_interval_input
            .read(cx)
            .text()
            .to_string()
            .parse()
            .ok();
        let keepalive_max: Option<usize> = self
            .keepalive_max_input
            .read(cx)
            .text()
            .to_string()
            .parse()
            .ok();

        // 初始化设置
        let default_directory = {
            let d = self.default_directory_input.read(cx).text().to_string();
            if d.is_empty() { None } else { Some(d) }
        };
        let init_script = {
            let s = self.init_script_input.read(cx).text().to_string();
            if s.is_empty() { None } else { Some(s) }
        };
        let sftp_default_directory = {
            let s = self
                .sftp_default_directory_input
                .read(cx)
                .text()
                .to_string();
            if s.is_empty() { None } else { Some(s) }
        };
        // 连接方式决定 jump_server 的来源：
        // - 跳板机：读「跳板机」页的表单；
        // - 堡垒机直连：基础信息即堡垒机登录信息，资产/账号来自专用两栏；
        // - 直连：不生效，但把「跳板机」页已填内容留在 disabled_jump_server 里以便下次恢复。
        let (jump_server, disabled_jump_server) = match self.connection_mode {
            ConnectionMode::Jump => {
                let jump = self.collect_jump_server_config(cx);
                if jump.is_none() {
                    // 启用跳板机后配置不完整必须阻止保存，不能悄悄落成直连。
                    return None;
                }
                (jump, None)
            }
            ConnectionMode::Direct => (None, self.collect_jump_server_config(cx)),
            ConnectionMode::BastionDirect => (
                self.build_bastion_direct_jump_config(
                    cx,
                    host.clone(),
                    port,
                    username.clone(),
                    credential_reference.clone(),
                    auth_method.clone(),
                ),
                None,
            ),
        };

        // 代理配置
        let proxy = if self.enable_proxy {
            let proxy_host = self.proxy_host_input.read(cx).text().to_string();
            if !proxy_host.is_empty() {
                let proxy_port: u16 = self
                    .proxy_port_input
                    .read(cx)
                    .text()
                    .to_string()
                    .parse()
                    .unwrap_or(1080);
                let proxy_username = {
                    let u = self.proxy_username_input.read(cx).text().to_string();
                    if u.is_empty() { None } else { Some(u) }
                };
                let proxy_password = {
                    let p = self.proxy_password_input.read(cx).text().to_string();
                    if p.is_empty() { None } else { Some(p) }
                };
                let proxy_type = match self.proxy_type {
                    ProxyTypeSelection::Socks5 => StorageProxyType::Socks5,
                    ProxyTypeSelection::Http => StorageProxyType::Http,
                };
                Some(ProxyConfig {
                    proxy_type,
                    host: proxy_host,
                    port: proxy_port,
                    username: proxy_username,
                    password: proxy_password,
                    credential_reference: self
                        .proxy_credential_picker
                        .read(cx)
                        .selected_reference(),
                })
            } else {
                None
            }
        } else {
            None
        };

        // 独立 SFTP 账户：仅在启用且至少填了一项凭据时生效，否则回退到主账户
        let sftp_account = if self.sftp_account_use_custom {
            let sftp_username = self.sftp_username_input.read(cx).text().to_string();
            let sftp_password = self.sftp_password_input.read(cx).text().to_string();
            if sftp_username.trim().is_empty() && sftp_password.is_empty() {
                None
            } else {
                Some(SftpAccount {
                    username: sftp_username,
                    password: sftp_password,
                })
            }
        } else {
            None
        };

        // 远程文件协议：SFTP 保持旧行为（不写 remote_file）；FTP 写入独立 envelope。
        let remote_file = {
            let protocol = self
                .remote_file_protocol_select
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or(RemoteFileProtocolSelection::Sftp);
            match protocol {
                RemoteFileProtocolSelection::Sftp => None,
                // SCP 复用 SSH 连接的认证信息，不需要额外的连接参数。
                RemoteFileProtocolSelection::Scp => Some(RemoteFileParams {
                    protocol: StoredRemoteFileProtocol::Scp,
                    ftp: None,
                }),
                RemoteFileProtocolSelection::Ftp => {
                    let ftp_host = self
                        .ftp_host_input
                        .read(cx)
                        .text()
                        .to_string()
                        .trim()
                        .to_string();
                    let ftp_username = self
                        .ftp_username_input
                        .read(cx)
                        .text()
                        .to_string()
                        .trim()
                        .to_string();
                    let ftp_username_referenced = self
                        .ftp_credential_picker
                        .read(cx)
                        .field_referenced(CredentialField::Username);
                    let ftp_password_referenced = self
                        .ftp_credential_picker
                        .read(cx)
                        .field_referenced(CredentialField::Password);
                    if ftp_host.is_empty() || (ftp_username.is_empty() && !ftp_username_referenced)
                    {
                        // FTP 主机/用户名缺失视为无效参数，交给上层提示校验失败。
                        return None;
                    }
                    let ftp_port: u16 = self
                        .ftp_port_input
                        .read(cx)
                        .text()
                        .to_string()
                        .parse()
                        .unwrap_or(21);
                    Some(RemoteFileParams {
                        protocol: StoredRemoteFileProtocol::Ftp,
                        ftp: Some(FtpParams {
                            host: ftp_host,
                            port: ftp_port,
                            // 被引用的字段以钥匙串为准，手填值不落库。
                            username: if ftp_username_referenced {
                                String::new()
                            } else {
                                ftp_username
                            },
                            password: if ftp_password_referenced {
                                String::new()
                            } else {
                                self.ftp_password_input.read(cx).text().to_string()
                            },
                            credential_reference: self
                                .ftp_credential_picker
                                .read(cx)
                                .selected_reference(),
                            prompt_username: None,
                            prompt_password: None,
                            passive_mode: self.ftp_passive_mode,
                            use_tls: self.ftp_use_tls,
                            connect_timeout: None,
                        }),
                    })
                }
            }
        };

        Some(SshParams {
            otp: self.otp_secret.clone(),
            remote_file,
            sftp_account,
            host,
            port,
            username,
            auth_method,
            credential_reference,
            prompt_username: (!self.save_username && !keychain_selected).then_some(true),
            prompt_password: (!self.save_password
                && self.auth_method.requires_password()
                && !keychain_selected)
                .then_some(true),
            keyboard_interactive: (!self.keyboard_interactive).then_some(false),
            terminal_encoding: self
                .terminal_encoding_select
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or_default(),
            terminal_type: self
                .terminal_type_select
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or_default(),
            connect_timeout,
            keepalive_interval,
            keepalive_max,
            default_directory,
            init_script,
            sftp_default_directory,
            disable_shell_integration: if self.disable_shell_integration {
                Some(true)
            } else {
                None
            },
            isolate_session: self.isolate_session.then_some(true),
            x11_forwarding: if self.x11_forwarding {
                Some(true)
            } else {
                None
            },
            forward_agent: if self.forward_agent { Some(true) } else { None },
            // 明文私钥只存在于运行时解析副本中，UI 表单不持有也不落库；
            // 由 resolve_ssh 在连接前根据 keychain 的 forward_to_agent 回填。
            agent_forward_key: None,
            allow_legacy_algorithms: if self.allow_legacy_algorithms {
                Some(true)
            } else {
                None
            },
            jump_server,
            disabled_jump_server,
            proxy,
            proxy_command: {
                let command = self.proxy_command_input.read(cx).text().to_string();
                let command = command.trim().to_string();
                (!command.is_empty()).then_some(command)
            },
            os_id: self.detected_os_id.clone(),
            icon: self.manual_icon.clone(),
            icon_file_path: self.custom_icon_file_path.clone(),
            account_expect: SshAccountExpect {
                elevation: SshElevationExpect {
                    // 只有用户显式切换过开关时才落库；`None` 表示默认关闭。
                    auto_fill: self.sudo_password_auto_fill,
                    password: self
                        .sudo_password_input
                        .read(cx)
                        .text()
                        .to_string()
                        .trim()
                        .to_string(),
                },
                ..SshAccountExpect::default()
            },
        })
    }

    fn build_ssh_connect_config(&self, params: &SshParams) -> SshConnectConfig {
        let auth = ssh_auth(params.auth_method.clone());

        // 构建跳板机配置（统一映射入口，与终端/端口转发/SFTP 工具一致）
        let jump_server = params.jump_server.as_ref().map(jump_connect_config);
        // 构建代理配置
        let proxy = params.proxy.as_ref().map(proxy_connect_config);

        SshConnectConfig {
            host: params.host.clone(),
            port: params.port,
            username: params.username.clone(),
            auth,
            timeout: params.connect_timeout.map(Duration::from_secs),
            keepalive_interval: params.keepalive_interval.map(Duration::from_secs),
            keepalive_max: params.keepalive_max,
            jump_server,
            proxy,
            proxy_command: params.proxy_command.clone(),
            keyboard_interactive_responder: None,
            host_key_verifier: HostKeyVerifier::default(),
            x11_forwarding: params.x11_forwarding.unwrap_or(false),
            allow_legacy_algorithms: params.allow_legacy_algorithms.unwrap_or(false),
            forward_agent: params.forward_agent.unwrap_or(false),
            agent_identities: agent_identities_for_params(
                &params.auth_method,
                params.agent_forward_key.as_ref(),
            ),
        }
    }

    fn collect_jump_mfa_responses(&self, cx: &App, signature: &str) -> Vec<String> {
        if self.jump_mfa_signature.as_deref() != Some(signature) {
            return Vec::new();
        }

        self.jump_mfa_inputs
            .iter()
            .map(|input| input.input.read(cx).text().to_string())
            .collect()
    }

    fn clear_jump_mfa_fields(&mut self) {
        self.jump_mfa_request = None;
        self.jump_mfa_inputs.clear();
        self.jump_mfa_signature = None;
    }

    fn apply_jump_mfa_request(
        &mut self,
        request: ssh::KeyboardInteractiveRequest,
        signature: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form_request) = form_mfa_request_from_keyboard_interactive(&request) else {
            return;
        };
        let existing_values = self
            .jump_mfa_inputs
            .iter()
            .map(|input| input.input.read(cx).text().to_string())
            .collect::<Vec<_>>();

        self.jump_mfa_inputs = form_request
            .prompts
            .iter()
            .enumerate()
            .map(|(index, prompt)| {
                let existing_value = existing_values.get(index).cloned().unwrap_or_default();
                let input = cx.new(|cx| {
                    let mut state =
                        InputState::new(window, cx).placeholder(mfa_prompt_label(&prompt.prompt));
                    if !prompt.echo {
                        state = state.masked(true);
                    }
                    if !existing_value.is_empty() {
                        state.set_value(&existing_value, window, cx);
                    }
                    state
                });
                JumpMfaInput {
                    prompt: prompt.clone(),
                    input,
                }
            })
            .collect();
        self.jump_mfa_request = Some(form_request);
        self.jump_mfa_signature = Some(signature);
        self.active_tab = 2;
    }

    fn on_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.build_ssh_params(cx) else {
            self.last_tested_signature = None;
            self.test_result = Some(Err(t!("SSH.validation_error").to_string()));
            cx.notify();
            return;
        };
        let params = match resolve_ssh_for_runtime(params, cx) {
            Ok(params) => params,
            Err(error) => {
                self.last_tested_signature = None;
                self.test_result = Some(Err(error));
                cx.notify();
                return;
            }
        };

        self.is_testing = true;
        self.last_tested_signature = None;
        self.test_result = None;
        cx.notify();

        let signature = build_connection_test_signature(&params);
        self.start_connection_test(params, signature, HostKeyVerifier::default(), window, cx);
    }

    fn start_connection_test(
        &mut self,
        params: SshParams,
        signature: String,
        host_key_verifier: HostKeyVerifier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_testing = true;
        self.x11_test_status = None;
        self.x11_retest_message = None;
        let target_host = params.host.clone();
        let mut config = self.build_ssh_connect_config(&params);
        config.host_key_verifier = host_key_verifier.clone();
        let x11_requested = config.x11_forwarding;
        let jump_mfa_capture = CapturedMfaRequest::default();
        let jump_mfa_responses = self.collect_jump_mfa_responses(cx, &signature);
        let jump_password = config
            .jump_server
            .as_ref()
            .and_then(|jump_server| match &jump_server.auth {
                SshAuth::Password(password) => Some(password.clone()),
                _ => None,
            });
        let target_password = match &config.auth {
            SshAuth::Password(password) => Some(password.clone()),
            _ => None,
        };
        let jump_fallback = config.jump_server.as_ref().map(|_| {
            JumpServerMfaResponder::new(
                jump_mfa_responses,
                jump_password.clone(),
                jump_mfa_capture.clone(),
            )
        });
        // 配置了 TOTP 密钥时用验证码应答器；跳板机其它二次认证提示仍回到表单输入。
        if let Some(otp) = params.otp.clone() {
            config.keyboard_interactive_responder = Some(Arc::new(OtpAutoAnswerResponder::new(
                otp,
                jump_password,
                target_password,
                jump_fallback,
            )));
        } else if let Some(jump_fallback) = jump_fallback {
            config.keyboard_interactive_responder = Some(Arc::new(jump_fallback));
        } else {
            // 没有 TOTP 也没有跳板机时，仍有主机把密码放在 keyboard-interactive 里；
            // 用当次表单里的密码应答，避免测试连接直接失败。
            config.keyboard_interactive_responder =
                Some(Arc::new(TestPasswordResponder::new(None, target_password)));
        }
        let window_handle = window.window_handle();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let spawn_result = Tokio::spawn_result(cx, async move {
                let mut client = RusshClient::connect(config).await?;
                let os_id = detect_remote_os_id(&mut client).await;
                let x11_probe = probe_connection_x11(&mut client).await;
                client.disconnect().await?;
                Ok::<_, anyhow::Error>((os_id, x11_probe))
            })
            .await;

            let x11_state = match &spawn_result {
                Ok((_, probe)) => X11ConnectionState::from_test(x11_requested, probe),
                _ => None,
            };
            let jump_mfa_request = match &spawn_result {
                Err(error) if is_jump_mfa_required_error(error.as_ref()) => jump_mfa_capture.take(),
                _ => None,
            };
            let host_key_request = match &spawn_result {
                Err(error) => connection_test_host_key_request(error),
                Ok(_) => None,
            };
            let (test_result, x11_unavailable): (Result<Option<String>, String>, bool) =
                match spawn_result {
                    Ok((os_id, x11_probe)) => (
                        Ok(os_id),
                        connection_test_needs_xquartz_warning(
                            cfg!(target_os = "macos"),
                            x11_requested,
                            x11_probe.accepted(),
                        ),
                    ),
                    Err(error) => (Err(format_connection_error(&error, &target_host)), false),
                };

            let _ = cx.update_window(window_handle, |_, window, cx| {
                if x11_unavailable {
                    window.push_notification(
                        Notification::warning(t!("SSH.xquartz_unavailable")),
                        cx,
                    );
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some(request) = host_key_request {
                        this.show_connection_test_host_key_dialog(
                            params,
                            signature,
                            host_key_verifier,
                            request,
                            window,
                            cx,
                        );
                        return;
                    }

                    this.is_testing = false;
                    if let Some(request) = jump_mfa_request {
                        this.apply_jump_mfa_request(request, signature.clone(), window, cx);
                        this.last_tested_signature = None;
                        this.test_result = Some(Err(t!("SSH.jump_mfa_required").to_string()));
                    } else {
                        this.last_tested_signature =
                            test_result.as_ref().ok().map(|_| signature.clone());
                        if let Ok(os_id) = &test_result {
                            this.detected_os_id = os_id.clone();
                        }
                        if let Some(x11_state) = x11_state {
                            this.x11_test_status = Some(x11_state);
                        }
                        this.test_result = Some(test_result);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn show_connection_test_host_key_dialog(
        &mut self,
        params: SshParams,
        signature: String,
        host_key_verifier: HostKeyVerifier,
        request: ConnectionTestHostKeyRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = cx.entity().downgrade();
        let identity = request.identity.to_string();
        let presentation = host_key_dialog_presentation(&request.reason);

        window.open_dialog(cx, move |dialog, _window, cx| {
            let reject_form = form.clone();
            let accept_once_form = form.clone();
            let accept_save_form = form.clone();

            let reject_message = t!("SshSession.host_key_rejected").to_string();
            let accept_once_params = params.clone();
            let accept_once_signature = signature.clone();
            let accept_once_identity = request.identity.clone();
            let accept_once_details = request.presented.clone();
            let accept_once_reason = request.reason.clone();
            let accept_once_verifier = host_key_verifier.clone();
            let accept_save_params = params.clone();
            let accept_save_signature = signature.clone();
            let accept_save_identity = request.identity.clone();
            let accept_save_details = request.presented.clone();
            let accept_save_reason = request.reason.clone();
            let accept_save_verifier = host_key_verifier.clone();

            dialog
                .title(t!(presentation.title_key).to_string())
                .w(px(520.))
                .child(
                    v_flex()
                        .gap_3()
                        .child(t!(presentation.message_key).to_string())
                        .child(render_host_key_details_card(
                            identity.clone(),
                            request.presented.clone(),
                            &presentation,
                            cx,
                        )),
                )
                .footer(DialogFooter::new().children({
                    let reject_form = reject_form.clone();
                    let accept_once_form = accept_once_form.clone();
                    let accept_save_form = accept_save_form.clone();
                    let reject_message = reject_message.clone();
                    let accept_once_params = accept_once_params.clone();
                    let accept_once_signature = accept_once_signature.clone();
                    let accept_once_identity = accept_once_identity.clone();
                    let accept_once_details = accept_once_details.clone();
                    let accept_once_reason = accept_once_reason.clone();
                    let accept_once_verifier = accept_once_verifier.clone();
                    let accept_save_params = accept_save_params.clone();
                    let accept_save_signature = accept_save_signature.clone();
                    let accept_save_identity = accept_save_identity.clone();
                    let accept_save_details = accept_save_details.clone();
                    let accept_save_reason = accept_save_reason.clone();
                    let accept_save_verifier = accept_save_verifier.clone();

                    vec![
                        Button::new("ssh-test-host-key-reject")
                            .label(t!("SshSession.host_key_reject").to_string())
                            .danger()
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let reject_message = reject_message.clone();
                                let _ = reject_form.update(cx, |this, cx| {
                                    this.is_testing = false;
                                    this.last_tested_signature = None;
                                    this.test_result = Some(Err(reject_message));
                                    cx.notify();
                                });
                            })
                            .into_any_element(),
                        Button::new("ssh-test-host-key-accept-once")
                            .label(t!("SshSession.host_key_accept_once").to_string())
                            .ghost()
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let verifier = verifier_with_confirmed_host_key(
                                    accept_once_verifier.clone(),
                                    accept_once_identity.clone(),
                                    accept_once_details.clone(),
                                    &accept_once_reason,
                                    false,
                                );
                                let params = accept_once_params.clone();
                                let signature = accept_once_signature.clone();
                                let _ = accept_once_form.update(cx, |this, cx| {
                                    this.start_connection_test(
                                        params, signature, verifier, window, cx,
                                    );
                                });
                            })
                            .into_any_element(),
                        Button::new("ssh-test-host-key-accept-save")
                            .label(t!(presentation.save_label_key).to_string())
                            .primary()
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let verifier = verifier_with_confirmed_host_key(
                                    accept_save_verifier.clone(),
                                    accept_save_identity.clone(),
                                    accept_save_details.clone(),
                                    &accept_save_reason,
                                    true,
                                );
                                let params = accept_save_params.clone();
                                let signature = accept_save_signature.clone();
                                let _ = accept_save_form.update(cx, |this, cx| {
                                    this.start_connection_test(
                                        params, signature, verifier, window, cx,
                                    );
                                });
                            })
                            .into_any_element(),
                    ]
                }))
                .overlay_closable(false)
                .close_button(false)
                .keyboard(false)
        });
    }

    fn on_uninstall_shell_integration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.build_ssh_params(cx) else {
            self.shell_integration_uninstall_result =
                Some(Err(t!("SSH.validation_error").to_string()));
            cx.notify();
            return;
        };
        let params = match resolve_ssh_for_runtime(params, cx) {
            Ok(params) => params,
            Err(error) => {
                self.shell_integration_uninstall_result = Some(Err(error));
                cx.notify();
                return;
            }
        };

        self.is_uninstalling_shell_integration = true;
        self.shell_integration_uninstall_result = None;
        cx.notify();

        let signature = build_connection_test_signature(&params);
        let mut config = self.build_ssh_connect_config(&params);
        let jump_mfa_capture = CapturedMfaRequest::default();
        let jump_mfa_responses = self.collect_jump_mfa_responses(cx, &signature);
        if let Some(jump_server) = &config.jump_server {
            let jump_password = match &jump_server.auth {
                SshAuth::Password(password) => Some(password.clone()),
                _ => None,
            };
            config.keyboard_interactive_responder = Some(Arc::new(JumpServerMfaResponder::new(
                jump_mfa_responses,
                jump_password,
                jump_mfa_capture.clone(),
            )));
        }
        let window_handle = window.window_handle();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let spawn_result = Tokio::spawn_result(cx, async move {
                let session_manager = Arc::new(SshSessionManager::new(config));
                SshBackend::uninstall_shell_integration(session_manager).await
            })
            .await;

            let jump_mfa_request = match &spawn_result {
                Err(error) if is_jump_mfa_required_error(error.as_ref()) => jump_mfa_capture.take(),
                _ => None,
            };
            let uninstall_result = spawn_result.map_err(|error| error.to_string());

            let _ = cx.update_window(window_handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.is_uninstalling_shell_integration = false;
                    if let Some(request) = jump_mfa_request {
                        this.apply_jump_mfa_request(request, signature, window, cx);
                        this.shell_integration_uninstall_result =
                            Some(Err(t!("SSH.jump_mfa_required").to_string()));
                    } else {
                        this.shell_integration_uninstall_result = Some(uninstall_result);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn on_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_action = SaveAction::Close;
        self.save(window, cx);
    }

    fn on_save_and_continue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_action = SaveAction::Continue;
        self.save(window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(reason) =
            validate_save_state(self.is_testing, self.is_uninstalling_shell_integration)
        {
            self.test_result = Some(Err(save_block_message(reason)));
            cx.notify();
            return;
        }

        // 密钥填了但解析失败时必须拦住，否则用户以为已配置、保存后却悄悄丢掉了。
        if self.otp_error.is_some() {
            self.last_tested_signature = None;
            self.test_result = Some(Err(t!("SSH.otp_save_blocked").to_string()));
            cx.notify();
            return;
        }

        let Some(params) = self.build_ssh_params(cx) else {
            self.last_tested_signature = None;
            self.test_result = Some(Err(t!("SSH.validation_error").to_string()));
            cx.notify();
            return;
        };

        let name = self.name_input.read(cx).text().to_string();
        let name = if name.is_empty() && self.save_username {
            format!("{}@{}:{}", params.username, params.host, params.port)
        } else if name.is_empty() {
            format!("{}:{}", params.host, params.port)
        } else {
            name
        };

        let workspace_id = self.get_workspace_id(cx);
        let mut conn = StoredConnection::new_ssh(name, params, workspace_id);
        conn.sync_enabled = self.sync_enabled; // 设置同步状态
        conn.preferred_open_mode = preferred_open_mode_from_form(self.open_dual_pane_by_default);
        let assignment = match resolve_team_assignment(
            self.get_team_id(cx),
            self.is_editing,
            self.editing_owner_id.clone(),
            cx,
        ) {
            Ok(assignment) => assignment,
            Err(error) => {
                self.test_result = Some(Err(error.to_string()));
                cx.notify();
                return;
            }
        };
        conn.team_id = assignment.team_id;
        conn.owner_id = assignment.owner_id;
        if self.is_editing {
            conn.id = self.editing_id;
            conn.cloud_id = self.editing_cloud_id.clone();
            conn.last_synced_at = self.editing_last_synced_at;
        }

        // 备注全量写回，支持用户清空已有备注。
        let remark = self.remark_input.read(cx).text().to_string();
        apply_connection_remark(&mut conn, remark);

        let storage = cx
            .global::<one_core::storage::GlobalStorageState>()
            .storage
            .clone();
        let is_editing = self.is_editing;
        let ai_access_level = *self.ai_access_level.read(cx);
        // 连接本身落库成功后的 id：AI 访问策略写失败时靠它把表单切到「已保存」，
        // 否则用户重试「保存」会按「新建」再插一条连接。
        let mut persisted_id: Option<i64> = None;

        let result: Result<StoredConnection, anyhow::Error> = (|| {
            let repo = storage
                .get::<one_core::storage::ConnectionRepository>()
                .ok_or_else(|| anyhow::anyhow!("ConnectionRepository not found"))?;

            // 策略是连接自己的字段，改动一次就随连接一起写入。
            conn.ai_access_level = ai_access_level;
            if is_editing {
                repo.update(&mut conn)?;
            } else {
                repo.insert(&mut conn)?;
            }
            persisted_id = conn.id;
            // 连接先落库拿到 id；再写一次是兜底：万一保存路径漏带 `ai_access_level`，
            // 这里补上并把失败抛给表单，而不是让「限制没生效」被静默放宽。
            let connection_id = conn
                .id
                .ok_or_else(|| anyhow::anyhow!("connection id missing after save"))?;
            repo.set_ai_access_level(connection_id, ai_access_level)?;
            Ok(conn)
        })();

        match result {
            Ok(saved_conn) => {
                // 保存已经落地：先把表单切到「已保存」（编辑）状态，再关窗。
                // 关窗返回 `Retained` 时窗口会留在屏幕上（隐藏失败），没有这一步用户再点
                // 一次「保存」就会按「新建」再插一条连接。
                self.mark_saved(&saved_conn, cx);
                if let Some(notifier) = get_notifier(cx) {
                    let event = if is_editing {
                        ConnectionDataEvent::ConnectionUpdated {
                            connection: saved_conn.clone(),
                        }
                    } else {
                        ConnectionDataEvent::ConnectionCreated {
                            connection: saved_conn.clone(),
                        }
                    };
                    notifier.update(cx, |_, cx| {
                        cx.emit(event);
                    });
                }
                if let Some(callback) = self.on_saved.as_ref() {
                    callback(saved_conn, post_save_action(self.save_action), window, cx);
                }
                let _ = one_core::window_close::close_window_after_save(window, cx);
            }
            Err(e) => {
                // 连接已经落库、只是策略没写成功时，文案要说清这一点，并让表单保持可重试。
                let error_msg = if let Some(id) = persisted_id {
                    self.is_editing = true;
                    self.editing_id = Some(id);
                    connection_form::ai_access::ai_access_save_failed(&e)
                } else {
                    t!("SSH.save_failed", error = e).to_string()
                };
                tracing::error!("{}", error_msg);
                self.test_result = Some(Err(error_msg));
                cx.notify();
            }
        }
    }

    /// 保存已经落地：把表单切到「已保存」（编辑）状态。
    ///
    /// 不能依赖「窗口反正会消失」来结束这轮操作：关闭漏斗返回 `Retained` 时窗口会留在
    /// 屏幕上（隐藏失败），没有这一步用户再点一次「保存」会按「新建」再插一条。
    fn mark_saved(&mut self, saved: &StoredConnection, cx: &mut Context<Self>) {
        self.is_editing = true;
        self.editing_id = saved.id;
        self.editing_cloud_id = saved.cloud_id.clone();
        self.editing_last_synced_at = saved.last_synced_at;
        self.editing_owner_id = saved.owner_id.clone();
        cx.notify();
    }

    fn on_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = one_core::window_close::close_window_for_reuse(window, cx);
    }

    fn render_form_row(&self, label: &str, child: impl IntoElement) -> Div {
        h_flex()
            .gap_3()
            .items_center()
            .child(
                div()
                    .w(px(100.0))
                    .flex_shrink_0()
                    .text_sm()
                    .text_right()
                    .child(label.to_string()),
            )
            .child(div().w_full().flex_1().min_w_0().child(child))
    }

    fn render_form_input(&self, input: &Entity<InputState>) -> Input {
        Input::new(input).w_full()
    }

    fn render_form_textarea(&self, input: &Entity<TextareaState>) -> Textarea {
        Textarea::new(input).w_full()
    }

    /// 渲染「一次性验证码密钥」表单行。
    ///
    /// 输入框接受 `otpauth://` 链接或裸 base32 密钥，右侧提供二维码图片识别入口；
    /// 配置成功后行下方展示位数/周期/算法与当前验证码，便于用户确认密钥正确。
    fn render_otp_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut hints: Vec<Div> = Vec::new();
        if let Some(error) = &self.otp_error {
            hints.push(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        } else if let Some(secret) = &self.otp_secret {
            let now = otp::current_unix_seconds();
            hints.push(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        t!(
                            "SSH.otp_summary",
                            digits = secret.digits,
                            period = secret.period,
                            algorithm = secret.algorithm.as_str()
                        )
                        .to_string()
                            + " · "
                            + &t!(
                                "SSH.otp_current_code",
                                code = secret.generate(now).unwrap_or_default(),
                                remaining = secret.remaining_seconds(now)
                            )
                            .to_string(),
                    ),
            );
            // 关掉双因素认证时验证码不会被自动应答，这里明确提示，避免用户以为密钥没生效。
            if !self.keyboard_interactive {
                hints.push(
                    div()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(t!("SSH.otp_keyboard_interactive_required").to_string()),
                );
            }
        }

        v_flex()
            .w_full()
            .gap_1()
            .child(
                self.render_form_row(
                    &t!("SSH.otp_secret"),
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(self.render_form_input(&self.otp_input))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("otp-scan-image")
                                        .icon(IconName::Search)
                                        .small()
                                        .label(t!("SSH.otp_scan_image").to_string())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.pick_otp_image(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("otp-paste-image")
                                        .icon(IconName::Paste)
                                        .small()
                                        .label(t!("SSH.otp_paste_image").to_string())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.paste_otp_image(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("otp-secret-help")
                                        .icon(IconName::Info)
                                        .ghost()
                                        .xsmall()
                                        .tooltip(t!("SSH.otp_secret_desc").to_string()),
                                ),
                        ),
                ),
            )
            .children(hints)
    }

    /// 提权密码自动应答的生效值：默认关闭，只有用户手动勾选才开启。
    ///
    /// `None`（历史连接或用户没动过开关）与 `Some(false)` 都按关闭处理；
    /// 提权密码只提供取值，不再隐式开启自动填入。
    fn sudo_password_auto_fill_enabled(&self) -> bool {
        self.sudo_password_auto_fill.unwrap_or(false)
    }

    fn render_sudo_password_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.sudo_password_auto_fill_enabled();
        v_flex()
            .w_full()
            .gap_1()
            .child(
                self.render_form_row(
                    &t!("SSH.sudo_auto_fill"),
                    h_flex()
                        .w_full()
                        .gap_1()
                        .items_center()
                        .child(
                            Checkbox::new("sudo-password-auto-fill")
                                .label(t!("SSH.enable").to_string())
                                .checked(enabled)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let next = !this.sudo_password_auto_fill_enabled();
                                    this.sudo_password_auto_fill = Some(next);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("sudo-password-auto-fill-help")
                                .icon(IconName::Info)
                                .ghost()
                                .xsmall()
                                .tooltip(t!("SSH.sudo_auto_fill_desc").to_string()),
                        ),
                ),
            )
            .when(enabled, |form| {
                form.child(self.render_form_row(
                    &t!("SSH.sudo_password"),
                    self.render_form_input(&self.sudo_password_input),
                ))
            })
    }

    /// 解析输入框内容：空输入表示不需要 OTP，解析失败时清空已解析密钥并保留错误提示。
    fn apply_otp_input(&mut self, value: &str, cx: &mut Context<Self>) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            self.otp_secret = None;
            self.otp_error = None;
            cx.notify();
            return;
        }

        match OtpSecret::parse(trimmed) {
            Ok(secret) => {
                self.otp_secret = Some(secret);
                self.otp_error = None;
            }
            Err(error) => {
                self.otp_secret = None;
                self.otp_error = Some(otp_error_message(&error).into());
            }
        }
        cx.notify();
    }

    /// 二维码解码成功后，把归一化后的密钥回填到输入框。
    ///
    /// `InputState::set_value` 不会触发 `InputEvent::Change`，所以这里同时更新
    /// `otp_secret`，避免回填后状态不一致。
    fn apply_otp_image_bytes(&mut self, bytes: &[u8], window: &mut Window, cx: &mut Context<Self>) {
        match decode_otp_secret(bytes) {
            Ok(secret) => {
                let uri = secret.otpauth_uri();
                self.otp_input.update(cx, |input, cx| {
                    input.set_value(uri, window, cx);
                });
                self.otp_secret = Some(secret);
                self.otp_error = None;
                cx.notify();
            }
            Err(error) => {
                window.push_notification(
                    Notification::error(otp_qr_error_message(&error)).autohide(true),
                    cx,
                );
            }
        }
    }

    /// 从文件选择器读取二维码图片并识别密钥。
    fn pick_otp_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let future = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("SSH.otp_image_select_file").to_string().into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = future.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            // 二维码图片体积很小，直接同步读取，避免为此引入额外的异步拷贝。
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "读取二维码图片失败");
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.apply_otp_image_bytes(&bytes, window, cx);
            });
        })
        .detach();
    }

    /// 从剪贴板读取图片并识别密钥；剪贴板里是文件路径时读取文件内容。
    fn paste_otp_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match clipboard_otp_image_bytes(cx) {
            Some(bytes) => self.apply_otp_image_bytes(&bytes, window, cx),
            None => window.push_notification(
                Notification::warning(t!("SSH.otp_clipboard_no_image").to_string()).autohide(true),
                cx,
            ),
        }
    }

    fn prompt_for_custom_icon(&mut self, cx: &mut Context<Self>) {
        let future = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("SSH.icon_select_file").to_string().into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = future.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.custom_icon_file_path = Some(path.to_string_lossy().into_owned());
                this.manual_icon = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// 私钥路径一行：输入框 + 选择本机文件按钮（路径只在本机使用，选文件比手输可靠）。
    fn render_key_path_row(
        &self,
        label: &str,
        input: &Entity<InputState>,
        target: KeyPathTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.render_form_row(
            label,
            h_flex()
                .id(target.drop_id())
                .w_full()
                .gap_2()
                .on_drop(cx.listener(move |form, paths: &ExternalPaths, window, cx| {
                    form.drop_key_path(target, paths, window, cx);
                }))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(self.render_form_input(input)),
                )
                .child(
                    Button::new(target.button_id())
                        .icon(IconName::FolderOpen)
                        .ghost()
                        .on_click(cx.listener(move |form, _, window, cx| {
                            form.browse_key_path(target, window, cx);
                        }))
                        .tooltip(t!("SSH.key_path_select_file").to_string()),
                )
                .child(
                    Button::new(target.copy_button_id())
                        .icon(IconName::Copy)
                        .ghost()
                        .on_click(cx.listener(move |form, _, window, cx| {
                            form.copy_public_key_line(target, window, cx);
                        }))
                        .tooltip(t!("SSH.export_public_key").to_string()),
                ),
        )
    }

    /// 把当前私钥文件对应的公钥写进剪贴板，方便粘贴到服务器的 `authorized_keys`。
    fn copy_public_key_line(
        &mut self,
        target: KeyPathTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = target.input(self).read(cx).text().to_string();
        if path.trim().is_empty() {
            window.push_notification(
                Notification::warning(t!("SSH.export_public_key_need_path").to_string()),
                cx,
            );
            return;
        }
        let passphrase = {
            let text = target.passphrase_input(self).read(cx).text().to_string();
            (!text.is_empty()).then_some(text)
        };
        let path = path.trim().to_string();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    ssh::public_key_line_for_file(
                        std::path::Path::new(&path),
                        passphrase.as_deref(),
                    )
                })
                .await;
            let _ = this.update_in(cx, |_, window, cx| match result {
                Ok(public_key) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(public_key));
                    window.push_notification(
                        Notification::info(t!("SSH.export_public_key_copied").to_string()),
                        cx,
                    );
                }
                Err(error) => window.push_notification(
                    Notification::error(
                        t!("SSH.export_public_key_failed", error = format!("{error:#}"))
                            .to_string(),
                    ),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// 打开系统文件选择器挑一个本机私钥文件，选中后写回对应输入框。
    fn browse_key_path(
        &mut self,
        target: KeyPathTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = target.input(self).clone();
        let future = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("SSH.key_path_select_file").to_string().into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = future.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.to_string_lossy().to_string();
            let _ = this.update_in(cx, |_, window, cx| {
                input.update(cx, |state, cx| {
                    state.set_value(path, window, cx);
                });
            });
        })
        .detach();
    }

    /// 把拖进窗口的私钥文件路径写进对应输入框。
    fn drop_key_path(
        &mut self,
        target: KeyPathTarget,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = paths.paths().first() else {
            return;
        };
        let path = path.to_string_lossy().to_string();
        let input = target.input(self).clone();
        input.update(cx, |state, cx| {
            state.set_value(path, window, cx);
        });
        cx.notify();
    }

    fn render_icon_selection_indicator(
        &self,
        id: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let indicator_background = cx.theme().button_primary;
        let indicator_foreground = cx.theme().button_primary_foreground;

        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .absolute()
            .top(px(-5.0))
            .right(px(-5.0))
            .size(px(14.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(indicator_background)
            .border_1()
            .border_color(indicator_foreground)
            .child(
                Icon::new(IconName::Check)
                    .with_size(px(9.0))
                    .text_color(indicator_foreground),
            )
    }

    fn render_builtin_icon_tile(
        &self,
        id: &str,
        selected: bool,
        icon: Option<IconName>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id_string = (!id.is_empty()).then(|| id.to_string());
        let tile_id = format!("ssh-icon-{}", if id.is_empty() { "auto" } else { id });
        let tile_selector = tile_id.clone();
        div()
            .id(SharedString::from(tile_id.clone()))
            .debug_selector(move || tile_selector.clone())
            .w(px(36.0))
            .h(px(36.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .relative()
            .cursor_pointer()
            .when(selected, |tile| {
                tile.border_2()
                    .border_color(cx.theme().list_active_border)
                    .bg(cx.theme().list_active)
            })
            .when(!selected, |tile| {
                tile.border_1()
                    .border_color(cx.theme().border)
                    .hover(|style| style.bg(cx.theme().list_hover))
            })
            .when_some(icon, |tile, icon| {
                tile.child(icon.color().with_size(px(22.0)))
            })
            .when(icon.is_none(), |tile| {
                tile.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("SSH.icon_auto").to_string()),
                )
            })
            .when(selected, |tile| {
                tile.child(self.render_icon_selection_indicator(format!("{tile_id}-selected"), cx))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.manual_icon = id_string.clone();
                this.custom_icon_file_path = None;
                cx.notify();
            }))
    }

    fn render_custom_icon_tile(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.custom_icon_file_path.is_some();
        // gpui 没有 Icon::file_path，直接用 img 从文件系统渲染用户上传的图标
        let icon = self
            .custom_icon_file_path
            .as_ref()
            .map(|path| img(path.clone()).size_5().into_any_element())
            .unwrap_or_else(|| {
                Icon::new(IconName::Upload)
                    .with_size(px(18.0))
                    .into_any_element()
            });

        div()
            .id("ssh-icon-local")
            .debug_selector(|| "ssh-icon-local".to_string())
            .w(px(36.0))
            .h(px(36.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .relative()
            .cursor_pointer()
            .when(selected, |tile| {
                tile.border_2()
                    .border_color(cx.theme().list_active_border)
                    .bg(cx.theme().list_active)
                    .child(
                        self.render_icon_selection_indicator(
                            "ssh-icon-local-selected".to_string(),
                            cx,
                        ),
                    )
            })
            .when(!selected, |tile| {
                tile.border_1()
                    .border_color(cx.theme().border)
                    .hover(|style| style.bg(cx.theme().list_hover))
            })
            .child(icon)
            .tooltip(|window, cx| Tooltip::new(t!("SSH.icon_local").to_string()).build(window, cx))
            .on_click(cx.listener(|this, _, _, cx| {
                this.prompt_for_custom_icon(cx);
            }))
    }

    /// 渲染连接图标选择器：自动、内置图标或本地图片。
    fn render_icon_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().gap_2().flex_wrap().items_center();
        row = row.child(self.render_builtin_icon_tile(
            "",
            self.manual_icon.is_none() && self.custom_icon_file_path.is_none(),
            None,
            cx,
        ));
        for id in SSH_ICON_IDS {
            row = row.child(self.render_builtin_icon_tile(
                id,
                self.custom_icon_file_path.is_none() && self.manual_icon.as_deref() == Some(*id),
                Some(ssh_os_icon(Some(id))),
                cx,
            ));
        }
        row.child(self.render_custom_icon_tile(cx)).child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(t!("SSH.icon_hint").to_string()),
        )
    }

    /// 渲染基本信息标签页
    fn render_basic_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let auth_method = self.auth_method;
        let agent_endpoint = self.agent_endpoint;
        let connection_mode = self.connection_mode;
        let credential_is_manual = self
            .credential_picker
            .read(cx)
            .selected_reference()
            .is_none();
        // 钥匙串条目自带用户名时用户名一栏保持隐藏；没有用户名时放出来让用户填，
        // 解析时会回退到这个值，否则连接必然因为缺用户名失败。
        let username_from_keychain = self
            .credential_picker
            .read(cx)
            .field_referenced(CredentialField::Username);
        // 堡垒机直连时，基础信息的地址/端口/用户名/认证就是堡垒机登录信息。
        let host_label = match connection_mode {
            ConnectionMode::BastionDirect => t!("SSH.bastion_host"),
            _ => t!("SSH.host"),
        };
        let port_label = match connection_mode {
            ConnectionMode::BastionDirect => t!("SSH.bastion_port"),
            _ => t!("SSH.port"),
        };
        // 堡垒机直连按所选格式切换资产字段语义与登录名提示：
        // JumpServer 是 `用户#账号#资产`，H3C SecPath 是 `用户/资产地址/资产账号`。
        let bastion_user_format = self.bastion_user_format;
        let (bastion_hint, bastion_asset_label, bastion_account_label) = match bastion_user_format {
            BastionUserFormat::JumpServer => (
                t!("SSH.bastion_direct_hint").to_string(),
                t!("SSH.bastion_asset").to_string(),
                t!("SSH.bastion_account").to_string(),
            ),
            BastionUserFormat::H3cSecPath => (
                t!("SSH.bastion_direct_hint_h3c").to_string(),
                t!("SSH.bastion_asset_address").to_string(),
                t!("SSH.bastion_account_h3c").to_string(),
            ),
        };
        let username_label = match connection_mode {
            ConnectionMode::BastionDirect => t!("SSH.bastion_username"),
            _ => t!("SSH.username"),
        };
        let password_label = match connection_mode {
            ConnectionMode::BastionDirect => t!("SSH.bastion_password"),
            _ => t!("SSH.password"),
        };

        v_flex()
            .w_full()
            .gap_2()
            .child(self.render_form_row(&t!("SSH.name"), self.render_form_input(&self.name_input)))
            .child(self.render_form_row(&t!("SSH.icon"), self.render_icon_picker(cx)))
            .child(
                self.render_form_row(
                    &t!("SSH.connection_mode"),
                    h_flex()
                        .gap_4()
                        .flex_wrap()
                        .child(
                            Radio::new("connection-mode-direct")
                                .label(t!("SSH.connection_mode_direct").to_string())
                                .checked(connection_mode == ConnectionMode::Direct)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_connection_mode(ConnectionMode::Direct, cx);
                                })),
                        )
                        .child(
                            Radio::new("connection-mode-jump")
                                .label(t!("SSH.connection_mode_jump").to_string())
                                .checked(connection_mode == ConnectionMode::Jump)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_connection_mode(ConnectionMode::Jump, cx);
                                })),
                        )
                        .child(
                            Radio::new("connection-mode-bastion")
                                .label(t!("SSH.connection_mode_bastion").to_string())
                                .checked(connection_mode == ConnectionMode::BastionDirect)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_connection_mode(ConnectionMode::BastionDirect, cx);
                                })),
                        ),
                ),
            )
            .child(self.render_form_row(&host_label, self.render_form_input(&self.host_input)))
            .child(self.render_form_row(&port_label, self.render_form_input(&self.port_input)))
            .when(connection_mode == ConnectionMode::BastionDirect, |this| {
                this.child(
                    self.render_form_row(
                        &t!("SSH.bastion_type"),
                        h_flex()
                            .gap_4()
                            .flex_wrap()
                            .child(
                                Radio::new("bastion-format-jumpserver")
                                    .label(t!("SSH.bastion_type_jumpserver").to_string())
                                    .checked(bastion_user_format == BastionUserFormat::JumpServer)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_bastion_user_format(
                                            BastionUserFormat::JumpServer,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Radio::new("bastion-format-h3c")
                                    .label(t!("SSH.bastion_type_h3c").to_string())
                                    .checked(bastion_user_format == BastionUserFormat::H3cSecPath)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_bastion_user_format(
                                            BastionUserFormat::H3cSecPath,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
                )
                .child(
                    h_flex().justify_center().child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(bastion_hint),
                    ),
                )
                .child(self.render_form_row(
                    &bastion_asset_label,
                    self.render_form_input(&self.bastion_asset_input),
                ))
                .child(self.render_form_row(
                    &bastion_account_label,
                    self.render_form_input(&self.bastion_account_input),
                ))
            })
            .child(self.render_form_row(&t!("SSH.keychain"), self.credential_picker.clone()))
            .when(credential_is_manual, |form| {
                form.child(self.render_form_row(
                    &t!("SSH.auth_method"),
                    Select::new(&self.auth_method_select).w_full(),
                ))
            })
            .when(
                credential_is_manual && auth_method == AuthMethodSelection::Agent,
                |form| {
                    form.child(
                        self.render_form_row(
                            &t!("SSH.agent_endpoint"),
                            Select::new(&self.agent_endpoint_select).w_full(),
                        )
                        .debug_selector(|| "ssh-agent-endpoint-row".to_string()),
                    )
                    .when(
                        agent_endpoint == AgentEndpointSelection::Custom,
                        |form| {
                            form.child(
                                self.render_form_row(
                                    &t!("SSH.agent_endpoint_path"),
                                    self.render_form_input(&self.agent_endpoint_input),
                                )
                                .debug_selector(|| "ssh-agent-custom-path-row".to_string()),
                            )
                        },
                    )
                },
            )
            .when(!username_from_keychain, |form| {
                form.child(
                    self.render_form_row(
                        &username_label,
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(self.render_form_input(&self.username_input)),
                            )
                            .when(credential_is_manual, |row| {
                                row.child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(
                                            Checkbox::new("save-username")
                                                .label(t!("SSH.save_username_desc").to_string())
                                                .checked(self.save_username)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_username = !this.save_username;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("save-username-help")
                                                .icon(IconName::Info)
                                                .ghost()
                                                .xsmall()
                                                .tooltip(t!("SSH.save_username_hint").to_string()),
                                        ),
                                )
                            })
                            .when(!credential_is_manual, |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t!("SSH.username_missing_in_keychain").to_string()),
                                )
                            }),
                    ),
                )
            })
            .when(
                credential_is_manual && auth_method == AuthMethodSelection::Password,
                |this| {
                    this.child(
                        self.render_form_row(
                            &password_label,
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(div().min_w_0().flex_1().child(
                                    self.render_form_input(&self.password_input).mask_toggle(),
                                ))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(
                                            Checkbox::new("save-password")
                                                .label(t!("SSH.save_password_desc").to_string())
                                                .checked(self.save_password)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_password = !this.save_password;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("save-password-help")
                                                .icon(IconName::Info)
                                                .ghost()
                                                .xsmall()
                                                .tooltip(
                                                    if self.save_password {
                                                        t!("SSH.save_password_enabled_hint")
                                                    } else {
                                                        t!("SSH.save_password_disabled_hint")
                                                    }
                                                    .to_string(),
                                                ),
                                        ),
                                ),
                        ),
                    )
                },
            )
            .when(
                credential_is_manual && auth_method == AuthMethodSelection::PasswordAndPrivateKey,
                |this| {
                    this.child(
                        self.render_form_row(
                            &password_label,
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(div().min_w_0().flex_1().child(
                                    self.render_form_input(&self.password_input).mask_toggle(),
                                ))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(
                                            Checkbox::new("save-password")
                                                .label(t!("SSH.save_password_desc").to_string())
                                                .checked(self.save_password)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_password = !this.save_password;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("save-password-help")
                                                .icon(IconName::Info)
                                                .ghost()
                                                .xsmall()
                                                .tooltip(
                                                    if self.save_password {
                                                        t!("SSH.save_password_enabled_hint")
                                                    } else {
                                                        t!("SSH.save_password_disabled_hint")
                                                    }
                                                    .to_string(),
                                                ),
                                        ),
                                ),
                        ),
                    )
                    .child(self.render_key_path_row(
                        &t!("SSH.key_path"),
                        &self.key_path_input,
                        KeyPathTarget::Primary,
                        cx,
                    ))
                    .child(self.render_form_row(
                        &t!("SSH.passphrase"),
                        self.render_form_input(&self.passphrase_input).mask_toggle(),
                    ))
                    .child(
                        h_flex().justify_center().child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.password_and_private_key_hint").to_string()),
                        ),
                    )
                },
            )
            .when(
                credential_is_manual && auth_method == AuthMethodSelection::PrivateKey,
                |this| {
                    this.child(self.render_key_path_row(
                        &t!("SSH.key_path"),
                        &self.key_path_input,
                        KeyPathTarget::Primary,
                        cx,
                    ))
                    .child(self.render_form_row(
                        &t!("SSH.passphrase"),
                        self.render_form_input(&self.passphrase_input).mask_toggle(),
                    ))
                },
            )
            .when(
                credential_is_manual && auth_method == AuthMethodSelection::PrivateKeyContent,
                |this| {
                    this.child(self.render_form_row(
                        &t!("SSH.private_key_content"),
                        self.render_form_textarea(&self.private_key_content_input),
                    ))
                    .child(self.render_form_row(
                        &t!("SSH.passphrase"),
                        self.render_form_input(&self.passphrase_input).mask_toggle(),
                    ))
                    .child(
                        h_flex().justify_center().child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.private_key_content_sync_hint").to_string()),
                        ),
                    )
                },
            )
            .when(
                credential_is_manual && auth_method == AuthMethodSelection::AutoPublicKey,
                |this| {
                    this.child(
                        h_flex().justify_center().child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.auto_publickey_hint").to_string()),
                        ),
                    )
                },
            )
            .child(self.render_form_row(
                &t!("SSH.terminal_encoding"),
                Select::new(&self.terminal_encoding_select).w_full(),
            ))
            .child(self.render_form_row(
                &t!("SSH.workspace"),
                Select::new(&self.workspace_select).w_full(),
            ))
            .when(
                connection_sync_controls_visible_in(cx) && team_management_enabled(cx),
                |form| {
                    form.child(
                        self.render_form_row(
                            &team_label(),
                            h_flex()
                                .gap_2()
                                .child(Select::new(&self.team_select).w_full())
                                .child(
                                    Button::new("sync-ssh-teams")
                                        .icon(IconName::Refresh)
                                        .ghost()
                                        .tooltip(refresh_teams_tooltip())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.request_team_sync(window, cx);
                                        })),
                                ),
                        ),
                    )
                },
            )
            .when(connection_sync_controls_visible_in(cx), |form| {
                form.child(
                    self.render_form_row(
                        &t!("ConnectionForm.cloud_sync"),
                        h_flex()
                            .gap_2()
                            .child(
                                Checkbox::new("sync-enabled")
                                    .checked(self.sync_enabled)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sync_enabled = !this.sync_enabled;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("ConnectionForm.cloud_sync_desc").to_string()),
                            ),
                    ),
                )
            })
            // 连接级 AI 访问策略（issue #437）：布局与选项由通用组件统一渲染。
            .child(self.render_form_row(
                &connection_form::ai_access::ai_access_label(),
                connection_form::ai_access::ai_access_selector(&self.ai_access_level, cx),
            ))
    }

    /// 渲染初始化标签页：仅保留会话初始化本身。
    ///
    /// 远程文件相关（协议、SFTP 初始目录、FTP 参数）已收敛到「远程文件」页签，
    /// X11 转发已移到「高级设置」，Shell 集成清理卡片已移到「其他设置」。
    fn render_init_tab(&self) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "ssh-init-tab".to_string())
            .w_full()
            .gap_2()
            .child(
                self.render_form_row(
                    &t!("SSH.default_directory"),
                    self.render_form_input(&self.default_directory_input),
                )
                .debug_selector(|| "ssh-default-directory-row".to_string()),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.init_script"),
                    self.render_form_textarea(&self.init_script_input),
                )
                .debug_selector(|| "ssh-init-script-row".to_string()),
            )
    }

    /// 渲染跳板机标签页
    fn render_jump_server_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let connection_mode = self.connection_mode;
        let jump_auth_method = self.jump_auth_method;
        let jump_tab_hint = match connection_mode {
            ConnectionMode::Jump => t!("SSH.jump_tab_enabled_hint").to_string(),
            ConnectionMode::BastionDirect => t!("SSH.jump_tab_bastion_hint").to_string(),
            ConnectionMode::Direct => t!("SSH.jump_tab_disabled_hint").to_string(),
        };
        let jump_credential_is_manual = self
            .jump_credential_picker
            .read(cx)
            .selected_reference()
            .is_none();
        // 与主连接一致：钥匙串条目没有用户名时把这一栏放出来。
        let jump_username_from_keychain = self
            .jump_credential_picker
            .read(cx)
            .field_referenced(CredentialField::Username);

        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex().justify_center().child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(jump_tab_hint),
                ),
            )
            .when(connection_mode == ConnectionMode::Jump, |this| {
                this.child(self.render_form_row(
                    &t!("SSH.jump_host"),
                    self.render_form_input(&self.jump_host_input),
                ))
                .child(self.render_form_row(
                    &t!("SSH.jump_port"),
                    self.render_form_input(&self.jump_port_input),
                ))
                .child(
                    self.render_form_row(&t!("SSH.keychain"), self.jump_credential_picker.clone()),
                )
                .when(!jump_username_from_keychain, |form| {
                    form.child(
                        self.render_form_row(
                            &t!("SSH.jump_username"),
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .child(self.render_form_input(&self.jump_username_input)),
                                )
                                .when(!jump_credential_is_manual, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(
                                                t!("SSH.username_missing_in_keychain").to_string(),
                                            ),
                                    )
                                }),
                        ),
                    )
                })
                .child(self.render_form_row(
                    &t!("SSH.jump_auth_method"),
                    Select::new(&self.jump_auth_method_select).w_full(),
                ))
                .when(
                    jump_credential_is_manual && jump_auth_method == AuthMethodSelection::Password,
                    |this| {
                        this.child(
                            self.render_form_row(
                                &t!("SSH.jump_password"),
                                self.render_form_input(&self.jump_password_input)
                                    .mask_toggle(),
                            ),
                        )
                    },
                )
                .when(
                    jump_credential_is_manual
                        && jump_auth_method == AuthMethodSelection::PasswordAndPrivateKey,
                    |this| {
                        this.child(
                            self.render_form_row(
                                &t!("SSH.jump_password"),
                                self.render_form_input(&self.jump_password_input)
                                    .mask_toggle(),
                            ),
                        )
                        .child(self.render_key_path_row(
                            &t!("SSH.jump_key_path"),
                            &self.jump_key_path_input,
                            KeyPathTarget::Jump,
                            cx,
                        ))
                        .child(
                            self.render_form_row(
                                &t!("SSH.jump_passphrase"),
                                self.render_form_input(&self.jump_passphrase_input)
                                    .mask_toggle(),
                            ),
                        )
                        .child(
                            h_flex().justify_center().child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SSH.password_and_private_key_hint").to_string()),
                            ),
                        )
                    },
                )
                .when(
                    jump_credential_is_manual
                        && jump_auth_method == AuthMethodSelection::PrivateKey,
                    |this| {
                        this.child(self.render_key_path_row(
                            &t!("SSH.jump_key_path"),
                            &self.jump_key_path_input,
                            KeyPathTarget::Jump,
                            cx,
                        ))
                        .child(
                            self.render_form_row(
                                &t!("SSH.jump_passphrase"),
                                self.render_form_input(&self.jump_passphrase_input)
                                    .mask_toggle(),
                            ),
                        )
                    },
                )
                .when(
                    jump_credential_is_manual
                        && jump_auth_method == AuthMethodSelection::PrivateKeyContent,
                    |this| {
                        this.child(self.render_form_row(
                            &t!("SSH.private_key_content"),
                            self.render_form_textarea(&self.jump_private_key_content_input),
                        ))
                        .child(
                            self.render_form_row(
                                &t!("SSH.jump_passphrase"),
                                self.render_form_input(&self.jump_passphrase_input)
                                    .mask_toggle(),
                            ),
                        )
                        .child(
                            h_flex().justify_center().child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SSH.private_key_content_sync_hint").to_string()),
                            ),
                        )
                    },
                )
                .when(
                    jump_auth_method == AuthMethodSelection::AutoPublicKey,
                    |this| {
                        this.child(
                            h_flex().justify_center().child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SSH.auto_publickey_hint").to_string()),
                            ),
                        )
                    },
                )
                .when_some(self.jump_mfa_request.as_ref(), |this, request| {
                    this.child(
                        v_flex()
                            .gap_2()
                            .pt_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SSH.jump_mfa_required_hint").to_string()),
                            )
                            .when(!request.name.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(request.name.clone()),
                                )
                            })
                            .when(!request.instructions.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(request.instructions.clone()),
                                )
                            })
                            .children(self.jump_mfa_inputs.iter().map(|input| {
                                let input_element = if input.prompt.echo {
                                    Input::new(&input.input).into_any_element()
                                } else {
                                    Input::new(&input.input).mask_toggle().into_any_element()
                                };
                                self.render_form_row(
                                    &mfa_prompt_label(&input.prompt.prompt),
                                    input_element,
                                )
                                .into_any_element()
                            })),
                    )
                })
            })
    }

    /// 渲染远程文件标签页：协议选择 + 该协议下的地址与凭据。
    ///
    /// SFTP 与 FTP 两个分支互斥渲染；切换协议只改变可见性，不会清空另一侧已填内容。
    fn render_remote_files_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let protocol = self
            .remote_file_protocol_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_default();
        let is_scp = protocol == RemoteFileProtocolSelection::Scp;
        let is_ftp = protocol == RemoteFileProtocolSelection::Ftp;
        let use_custom = self.sftp_account_use_custom;

        let sftp_branch = v_flex()
            .debug_selector(|| "ssh-remote-files-sftp-branch".to_string())
            .w_full()
            .gap_2()
            .child(
                self.render_form_row(
                    &t!("SSH.sftp_default_directory"),
                    self.render_form_input(&self.sftp_default_directory_input),
                )
                .debug_selector(|| "ssh-sftp-default-directory-row".to_string()),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.sftp_account"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("enable-sftp-account")
                                    .checked(use_custom)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.sftp_account_use_custom =
                                            !this.sftp_account_use_custom;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.sftp_account_desc").to_string()),
                        ),
                )
                .debug_selector(|| "ssh-sftp-account-row".to_string()),
            )
            .when(use_custom, |this| {
                this.child(self.render_form_row(
                    &t!("SSH.sftp_username"),
                    self.render_form_input(&self.sftp_username_input),
                ))
                .child(
                    self.render_form_row(
                        &t!("SSH.sftp_password"),
                        self.render_form_input(&self.sftp_password_input)
                            .mask_toggle(),
                    ),
                )
            });

        // SCP 复用 SSH 连接的认证信息，只需说明它的能力边界。
        let scp_branch = v_flex()
            .debug_selector(|| "ssh-remote-files-scp-branch".to_string())
            .w_full()
            .gap_2()
            .child(
                self.render_form_row(
                    &t!("SSH.sftp_default_directory"),
                    self.render_form_input(&self.sftp_default_directory_input),
                )
                .debug_selector(|| "ssh-scp-default-directory-row".to_string()),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("SSH.scp_desc").to_string()),
            );

        let ftp_username_referenced = self
            .ftp_credential_picker
            .read(cx)
            .field_referenced(CredentialField::Username);
        let ftp_password_referenced = self
            .ftp_credential_picker
            .read(cx)
            .field_referenced(CredentialField::Password);

        let ftp_branch = v_flex()
            .debug_selector(|| "ssh-remote-files-ftp-branch".to_string())
            .w_full()
            .gap_2()
            .child(
                self.render_form_row(
                    &t!("SSH.ftp_host"),
                    self.render_form_input(&self.ftp_host_input),
                )
                .debug_selector(|| "ssh-ftp-host-row".to_string()),
            )
            .child(self.render_form_row(
                &t!("SSH.ftp_port"),
                self.render_form_input(&self.ftp_port_input),
            ))
            .when(!ftp_username_referenced, |this| {
                this.child(
                    self.render_form_row(
                        &t!("SSH.ftp_username"),
                        self.render_form_input(&self.ftp_username_input),
                    )
                    .debug_selector(|| "ssh-ftp-username-row".to_string()),
                )
            })
            .when(!ftp_password_referenced, |this| {
                this.child(
                    self.render_form_row(
                        &t!("SSH.ftp_password"),
                        self.render_form_input(&self.ftp_password_input),
                    )
                    .debug_selector(|| "ssh-ftp-password-row".to_string()),
                )
            })
            .child(
                self.render_form_row(
                    &t!("SSH.ftp_passive_mode"),
                    h_flex().w_full().gap_2().items_start().child(
                        div().flex_shrink_0().child(
                            Checkbox::new("ftp-passive-mode")
                                .checked(self.ftp_passive_mode)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ftp_passive_mode = !this.ftp_passive_mode;
                                    cx.notify();
                                })),
                        ),
                    ),
                ),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.ftp_tls"),
                    h_flex().w_full().gap_2().items_start().child(
                        div().flex_shrink_0().child(
                            Checkbox::new("ftp-use-tls")
                                .checked(self.ftp_use_tls)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ftp_use_tls = !this.ftp_use_tls;
                                    cx.notify();
                                })),
                        ),
                    ),
                ),
            )
            .child(self.render_form_row(
                &t!("SSH.ftp_credential"),
                self.ftp_credential_picker.clone(),
            ));

        v_flex()
            .debug_selector(|| "ssh-remote-files-tab".to_string())
            .w_full()
            .gap_2()
            .child(
                self.render_form_row(
                    &t!("SSH.remote_file_protocol"),
                    Select::new(&self.remote_file_protocol_select).w_full(),
                )
                .debug_selector(|| "ssh-remote-file-protocol-row".to_string()),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.open_mode_dual_pane"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("open-dual-pane-by-default")
                                    .checked(self.open_dual_pane_by_default)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_dual_pane_by_default =
                                            !this.open_dual_pane_by_default;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.open_mode_dual_pane_desc").to_string()),
                        ),
                )
                .debug_selector(|| "ssh-open-mode-row".to_string()),
            )
            .when(protocol == RemoteFileProtocolSelection::Sftp, move |this| {
                this.child(sftp_branch)
            })
            .when(is_scp, move |this| this.child(scp_branch))
            .when(is_ftp, move |this| this.child(ftp_branch))
    }

    /// 渲染代理标签页
    fn render_proxy_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enable_proxy = self.enable_proxy;
        let proxy_type = self.proxy_type;
        let proxy_credential_is_manual = self
            .proxy_credential_picker
            .read(cx)
            .selected_reference()
            .is_none();

        v_flex()
            .w_full()
            .gap_2()
            .child(
                self.render_form_row(
                    &t!("SSH.enable_proxy"),
                    Checkbox::new("enable-proxy")
                        .checked(enable_proxy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.enable_proxy = !this.enable_proxy;
                            cx.notify();
                        })),
                ),
            )
            .child(self.render_form_row(
                &t!("SSH.proxy_command"),
                self.render_form_input(&self.proxy_command_input),
            ))
            .child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("SSH.proxy_command_desc").to_string()),
            )
            .when(enable_proxy, |this| {
                this.child(
                    self.render_form_row(
                        &t!("SSH.proxy_type"),
                        h_flex()
                            .gap_4()
                            .child(
                                Radio::new("socks5")
                                    .label("SOCKS5")
                                    .checked(proxy_type == ProxyTypeSelection::Socks5)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.proxy_type = ProxyTypeSelection::Socks5;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Radio::new("http")
                                    .label("HTTP")
                                    .checked(proxy_type == ProxyTypeSelection::Http)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.proxy_type = ProxyTypeSelection::Http;
                                        cx.notify();
                                    })),
                            ),
                    ),
                )
                .child(self.render_form_row(
                    &t!("SSH.proxy_host"),
                    self.render_form_input(&self.proxy_host_input),
                ))
                .child(self.render_form_row(
                    &t!("SSH.proxy_port"),
                    self.render_form_input(&self.proxy_port_input),
                ))
                .child(
                    self.render_form_row(&t!("SSH.keychain"), self.proxy_credential_picker.clone()),
                )
                .when(proxy_credential_is_manual, |form| {
                    form.child(self.render_form_row(
                        &t!("SSH.proxy_username"),
                        self.render_form_input(&self.proxy_username_input),
                    ))
                    .child(
                        self.render_form_row(
                            &t!("SSH.proxy_password"),
                            self.render_form_input(&self.proxy_password_input)
                                .mask_toggle(),
                        ),
                    )
                })
            })
    }

    /// 渲染高级设置标签页
    fn render_advanced_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_2()
            // 认证相关的进阶设置（双因素认证、一次性验证码、提权密码）统一放在这里，
            // 避免基本页被二次认证的细节挤满。
            .child(
                self.render_form_row(
                    &t!("SSH.keyboard_interactive"),
                    h_flex()
                        .w_full()
                        .gap_1()
                        .items_center()
                        .child(
                            Checkbox::new("keyboard-interactive")
                                .label(t!("SSH.enable").to_string())
                                .checked(self.keyboard_interactive)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.keyboard_interactive = !this.keyboard_interactive;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("keyboard-interactive-help")
                                .icon(IconName::Info)
                                .ghost()
                                .xsmall()
                                .tooltip(t!("SSH.keyboard_interactive_desc").to_string()),
                        ),
                ),
            )
            .child(self.render_otp_row(cx))
            .child(self.render_sudo_password_row(cx))
            .child(self.render_form_row(
                &t!("SSH.terminal_type"),
                Select::new(&self.terminal_type_select).w_full(),
            ))
            .child(self.render_form_row(
                &t!("SSH.connect_timeout"),
                self.render_form_input(&self.connect_timeout_input),
            ))
            .child(self.render_form_row(
                &t!("SSH.keepalive_interval"),
                self.render_form_input(&self.keepalive_interval_input),
            ))
            .child(self.render_form_row(
                &t!("SSH.keepalive_max"),
                self.render_form_input(&self.keepalive_max_input),
            ))
            .child(
                self.render_form_row(
                    &t!("SSH.allow_legacy_algorithms"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("allow-legacy-algorithms")
                                    .checked(self.allow_legacy_algorithms)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.allow_legacy_algorithms =
                                            !this.allow_legacy_algorithms;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.allow_legacy_algorithms_desc").to_string()),
                        ),
                ),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.disable_shell_integration"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("disable-shell-integration")
                                    .checked(self.disable_shell_integration)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.disable_shell_integration =
                                            !this.disable_shell_integration;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.disable_shell_integration_desc").to_string()),
                        ),
                ),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.isolate_session"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("isolate-session")
                                    .checked(self.isolate_session)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.isolate_session = !this.isolate_session;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.isolate_session_desc").to_string()),
                        ),
                )
                .debug_selector(|| "ssh-isolate-session-row".to_string()),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.x11_forwarding"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("x11-forwarding")
                                    .checked(self.x11_forwarding)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let enabling_x11 = !this.x11_forwarding;
                                        this.x11_forwarding = enabling_x11;
                                        if xquartz_installation_warning_required(
                                            cfg!(target_os = "macos"),
                                            enabling_x11,
                                            xquartz_is_installed(),
                                        ) {
                                            window.push_notification(
                                                Notification::warning(t!(
                                                    "SSH.xquartz_not_installed"
                                                )),
                                                cx,
                                            );
                                        }
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.x11_forwarding_desc").to_string()),
                        ),
                )
                .debug_selector(|| "ssh-x11-forwarding-row".to_string()),
            )
            .child(
                self.render_form_row(
                    &t!("SSH.forward_agent"),
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_start()
                        .child(
                            div().flex_shrink_0().child(
                                Checkbox::new("forward-agent")
                                    .checked(self.forward_agent)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.forward_agent = !this.forward_agent;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SSH.forward_agent_desc").to_string()),
                        ),
                )
                .debug_selector(|| "ssh-forward-agent-row".to_string()),
            )
    }

    /// 渲染其他设置标签页
    fn render_other_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_2()
            .child(self.render_form_row(
                &t!("SSH.remark"),
                self.render_form_textarea(&self.remark_input),
            ))
            .child(
                // 说明性区块不占表单 label 列，通栏卡片避免长标题挤压换行。
                div()
                    .id("ssh-shell-integration-card")
                    .debug_selector(|| "ssh-shell-integration-card".to_string())
                    .w_full()
                    .flex()
                    .items_start()
                    .gap_3()
                    .px_3()
                    .py_2p5()
                    .rounded_md()
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .flex_shrink_0()
                            .pt(px(1.0))
                            .child(IconName::Info.color().with_size(px(14.0))),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .child(t!("SSH.remote_shell_integration").to_string()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(relative(1.5))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SSH.uninstall_shell_integration_desc").to_string()),
                            ),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Button::new("uninstall-shell-integration")
                                .icon(IconName::Remove)
                                .ghost()
                                .small()
                                .label(if self.is_uninstalling_shell_integration {
                                    t!("SSH.uninstalling_shell_integration").to_string()
                                } else {
                                    t!("SSH.uninstall_shell_integration").to_string()
                                })
                                .disabled(self.is_testing || self.is_uninstalling_shell_integration)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_uninstall_shell_integration(window, cx);
                                })),
                        ),
                    ),
            )
    }
}

fn mfa_prompt_label(prompt: &str) -> String {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        t!("SSH.mfa_prompt_placeholder").to_string()
    } else {
        prompt.to_string()
    }
}

impl SshFormWindow {
    fn retest_x11_server(&mut self, _: &ClickEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.x11_retest_message = Some(t!("SSH.x11_retesting").to_string());
        cx.notify();
        let task = Tokio::spawn_result(cx, async move { Ok(ssh::resolve_external().await) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let status = match task.await {
                Ok(resolution) => resolution.status,
                Err(error) => ssh::X11ForwardingStatus::Disabled {
                    reason: error.to_string(),
                },
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(state) = this.x11_test_status.as_mut() {
                    state.refresh_external(status);
                }
                this.x11_retest_message = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn render_x11_status(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let state = self.x11_test_status.as_ref()?;
        let disabled = matches!(state.status, ssh::X11ForwardingStatus::Disabled { .. });
        let color = if disabled {
            cx.theme().danger
        } else {
            cx.theme().success
        };
        let retest_button = Some(
            Button::new("ssh-x11-retest")
                .label(t!("SSH.x11_retest").to_string())
                .small()
                .on_click(cx.listener(Self::retest_x11_server)),
        );
        Some(
            v_flex()
                .mx_6()
                .pb_2()
                .gap_1()
                .child(div().text_sm().text_color(color).child(state.label()))
                .children(
                    state
                        .guidance_keys()
                        .iter()
                        .map(|key| div().child(t!(*key).to_string())),
                )
                .when(cfg!(target_os = "macos"), |this| {
                    this.child(t!("SSH.x11_macos_xquartz_guidance").to_string())
                })
                .when_some(retest_button, |this, button| this.child(button))
                .when_some(self.x11_retest_message.clone(), |this, message| {
                    this.child(div().text_color(cx.theme().muted_foreground).child(message))
                })
                .text_xs()
                .into_any_element(),
        )
    }
}

impl Focusable for SshFormWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SshFormWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_testing = self.is_testing;
        let is_uninstalling_shell_integration = self.is_uninstalling_shell_integration;
        let is_busy = is_testing || is_uninstalling_shell_integration;
        let active_tab = self.active_tab;

        let x11_status_element = self.render_x11_status(cx);
        let test_result_element = match &self.test_result {
            Some(Ok(os_id)) => Some(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(ssh_os_icon(os_id.as_deref()).color().with_size(px(16.0)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().success)
                            .child(t!("SSH.test_success").to_string()),
                    )
                    .into_any_element(),
            ),
            Some(Err(e)) => Some(
                div()
                    .mx_6()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(cx.theme().danger.opacity(0.12))
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .max_h(px(120.0))
                    .overflow_y_scrollbar()
                    .child(e.clone())
                    .into_any_element(),
            ),
            None => None,
        };

        let uninstall_result_element = match &self.shell_integration_uninstall_result {
            Some(Ok(())) => Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().success)
                    .child(t!("SSH.uninstall_shell_integration_success").to_string())
                    .into_any_element(),
            ),
            Some(Err(e)) => Some(
                div()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(cx.theme().danger.opacity(0.12))
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .max_h(px(120.0))
                    .overflow_scrollbar()
                    .whitespace_normal()
                    .child(
                        t!("SSH.uninstall_shell_integration_failed", error = e.as_str())
                            .to_string(),
                    )
                    .into_any_element(),
            ),
            None => None,
        };

        v_flex()
            .justify_center()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            // TabBar
            .child(
                div().flex().justify_center().px_3().pt_2().child(
                    TabBar::new("ssh-form-tabs")
                        .with_size(Size::Small)
                        .underline()
                        .selected_index(active_tab)
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.active_tab = *ix;
                            cx.notify();
                        }))
                        .child(Tab::new().label(t!("SSH.tab_basic").to_string()))
                        .child(Tab::new().label(t!("SSH.tab_init").to_string()))
                        .child(Tab::new().label(t!("SSH.tab_jump_server").to_string()))
                        .child(Tab::new().label(t!("SSH.tab_remote_files").to_string()))
                        .child(Tab::new().label(t!("SSH.tab_proxy").to_string()))
                        .child(Tab::new().label(t!("SSH.tab_advanced").to_string()))
                        .child(Tab::new().label(t!("SSH.tab_other").to_string())),
                ),
            )
            // 标签页内容
            .child(
                div()
                    .id("ssh-form-content")
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(div().size_full().p_3().overflow_y_scrollbar().child(
                        match active_tab {
                            0 => self.render_basic_tab(cx).into_any_element(),
                            1 => self.render_init_tab().into_any_element(),
                            2 => self.render_jump_server_tab(cx).into_any_element(),
                            3 => self.render_remote_files_tab(cx).into_any_element(),
                            4 => self.render_proxy_tab(cx).into_any_element(),
                            5 => self.render_advanced_tab(cx).into_any_element(),
                            6 => self.render_other_tab(cx).into_any_element(),
                            _ => div().into_any_element(),
                        },
                    )),
            )
            // 测试结果
            .when_some(test_result_element, |this, elem| {
                this.child(h_flex().justify_center().pb_2().child(elem))
            })
            .when_some(x11_status_element, |this, elem| this.child(elem))
            .when_some(uninstall_result_element, |this, elem| {
                this.child(div().w_full().min_w_0().px_6().pb_2().child(elem))
            })
            // 底部按钮
            .child(
                h_flex()
                    .flex_shrink_0()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .py_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("cancel")
                            .small()
                            .label(t!("Common.cancel").to_string())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_cancel(window, cx);
                            })),
                    )
                    .child(
                        Button::new("test")
                            .small()
                            .outline()
                            .label(if is_testing {
                                t!("Connection.testing").to_string()
                            } else {
                                t!("Connection.test").to_string()
                            })
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_test(window, cx);
                            })),
                    )
                    .when(self.on_saved.is_some(), |this| {
                        this.child(
                            Button::new("save-continue")
                                .small()
                                .outline()
                                .label(t!("ConnectionForm.save_and_continue").to_string())
                                .disabled(is_busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.on_save_and_continue(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("ok")
                            .small()
                            .primary()
                            .label(t!("Common.ok").to_string())
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_save(window, cx);
                            })),
                    ),
            )
    }
}

/// 把 OTP 密钥解析错误翻译成表单提示文案。
fn otp_error_message(error: &otp::OtpError) -> String {
    use otp::OtpError;
    match error {
        OtpError::EmptyInput => t!("SSH.otp_error_missing_secret").to_string(),
        OtpError::UnsupportedScheme(scheme) => {
            t!("SSH.otp_error_scheme", scheme = scheme).to_string()
        }
        OtpError::UnsupportedType(kind) => t!("SSH.otp_error_hotp", kind = kind).to_string(),
        OtpError::MissingSecret => t!("SSH.otp_error_missing_secret").to_string(),
        OtpError::InvalidBase32 => t!("SSH.otp_error_base32").to_string(),
        OtpError::InvalidDigits => t!("SSH.otp_error_digits").to_string(),
        OtpError::InvalidPeriod => t!("SSH.otp_error_period").to_string(),
        OtpError::InvalidAlgorithm => t!("SSH.otp_error_algorithm").to_string(),
        OtpError::MalformedUri => t!("SSH.otp_error_malformed").to_string(),
    }
}

/// 把二维码识别错误翻译成提示文案。
fn otp_qr_error_message(error: &OtpQrError) -> String {
    match error {
        OtpQrError::ImageDecode => t!("SSH.otp_qr_image_decode").to_string(),
        OtpQrError::NoQrCodeFound => t!("SSH.otp_qr_no_qr_code").to_string(),
        OtpQrError::NotOtpSecret(inner) => {
            t!("SSH.otp_qr_not_otp").to_string() + ": " + &otp_error_message(inner)
        }
    }
}

/// 从剪贴板取出图片字节；剪贴板里是图片文件路径时读取文件内容。
fn clipboard_otp_image_bytes(cx: &App) -> Option<Vec<u8>> {
    let clipboard = cx.read_from_clipboard()?;
    clipboard.entries().iter().find_map(|entry| match entry {
        ClipboardEntry::Image(image) => Some(image.bytes.clone()),
        ClipboardEntry::ExternalPaths(paths) => paths
            .paths()
            .iter()
            .find_map(|path| std::fs::read(path).ok()),
        ClipboardEntry::String(_) => None,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        AgentEndpointSelection, AuthMethodSelection, build_connection_test_signature,
        build_jump_auth_method, connection_test_host_key_request,
        connection_test_needs_xquartz_warning, credential_capabilities_for_auth,
        format_connection_error, format_connection_error_for_platform, parse_os_release_id,
        parse_uname_os_id, preferred_open_mode_from_form, validate_save_state,
        xquartz_installation_warning_required,
    };
    use anyhow::Context as _;
    use connection_form::credential::CredentialCapabilities;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use one_core::settings::AppSettings;
    use one_core::storage::{
        BastionTarget, BastionUserFormat, ConnectionType, CredentialReference, FtpParams,
        JumpMode as StorageJumpMode, JumpServerConfig, PreferredOpenMode, RemoteFileParams,
        RemoteFileProtocol as StoredRemoteFileProtocol, SftpAccount, SshAuthMethod,
        SshElevationExpect, SshParams, StoredConnection, StoredTerminalEncoding,
        StoredTerminalType,
    };
    use rust_i18n::t;
    use ssh::{HostKeyDetails, HostKeyIdentity, HostKeyRejection, HostKeyRoute};
    use std::sync::Arc;
    use terminal::terminal::HostKeyVerificationReason;

    fn sample_params() -> SshParams {
        SshParams {
            otp: None,
            remote_file: None,
            sftp_account: None,
            sftp_default_directory: None,
            disabled_jump_server: None,
            host: "127.0.0.1".to_string(),
            port: 22,
            username: "root".to_string(),
            auth_method: SshAuthMethod::Agent { endpoint: None },
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            keyboard_interactive: None,
            terminal_encoding: Default::default(),
            terminal_type: Default::default(),
            connect_timeout: Some(30),
            keepalive_interval: Some(60),
            keepalive_max: Some(3),
            default_directory: Some("/tmp".to_string()),
            init_script: Some("pwd".to_string()),
            disable_shell_integration: None,
            isolate_session: None,
            jump_server: None,
            proxy: None,
            os_id: None,
            icon: None,
            icon_file_path: None,
            x11_forwarding: None,
            allow_legacy_algorithms: None,
            forward_agent: None,
            agent_forward_key: None,
            account_expect: Default::default(),
            proxy_command: None,
        }
    }

    #[test]
    fn combined_authentication_builds_a_password_then_key_chain() {
        let chain = build_jump_auth_method(
            AuthMethodSelection::PasswordAndPrivateKey,
            "secret".to_string(),
            "/keys/id_ed25519".to_string(),
            String::new(),
            "key-pass".to_string(),
        );
        match chain {
            SshAuthMethod::Chain(steps) => assert!(
                matches!(
                    steps.as_slice(),
                    [
                        SshAuthMethod::Password { password },
                        SshAuthMethod::PrivateKey {
                            key_path,
                            passphrase
                        }
                    ] if password == "secret"
                        && key_path == "/keys/id_ed25519"
                        && passphrase.as_deref() == Some("key-pass")
                ),
                "组合认证应先密码后密钥，实际：{steps:?}"
            ),
            other => panic!("期望认证链，实际：{other:?}"),
        }

        // 只有私钥内容时退回私钥内容因素，保证组合认证不会缺密钥。
        let content_chain = build_jump_auth_method(
            AuthMethodSelection::PasswordAndPrivateKey,
            "secret".to_string(),
            String::new(),
            "-----BEGIN OPENSSH PRIVATE KEY-----".to_string(),
            String::new(),
        );
        match content_chain {
            SshAuthMethod::Chain(steps) => assert!(
                matches!(
                    steps.as_slice(),
                    [
                        SshAuthMethod::Password { .. },
                        SshAuthMethod::PrivateKeyContent { .. }
                    ]
                ),
                "缺少密钥路径时应使用私钥内容，实际：{steps:?}"
            ),
            other => panic!("期望认证链，实际：{other:?}"),
        }
    }

    #[test]
    fn combined_authentication_round_trips_through_form_fields() {
        let chain = build_jump_auth_method(
            AuthMethodSelection::PasswordAndPrivateKey,
            "secret".to_string(),
            "/keys/id_ed25519".to_string(),
            String::new(),
            String::new(),
        );

        let (password, key_path, private_key, passphrase) = super::combined_auth_fields(&chain);

        assert_eq!("secret", password);
        assert_eq!("/keys/id_ed25519", key_path);
        assert!(private_key.is_empty());
        assert!(passphrase.is_empty());

        // 非组合认证不应被拆出任何因素。
        let (password, key_path, _, _) = super::combined_auth_fields(&SshAuthMethod::Password {
            password: "other".to_string(),
        });
        assert!(password.is_empty());
        assert!(key_path.is_empty());
    }

    #[test]
    fn ssh_auth_method_limits_credential_fields() {
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::Password),
            CredentialCapabilities::ssh_password()
        );
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::PrivateKey),
            CredentialCapabilities::ssh_private_key()
        );
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::PasswordAndPrivateKey),
            CredentialCapabilities::ssh_password_and_private_key()
        );
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::PrivateKeyContent),
            CredentialCapabilities::ssh_private_key()
        );
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::Agent),
            CredentialCapabilities::username_only()
        );
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::Pageant),
            CredentialCapabilities::username_only()
        );
        assert_eq!(
            credential_capabilities_for_auth(AuthMethodSelection::AutoPublicKey),
            CredentialCapabilities::username_only()
        );
    }

    #[test]
    fn ssh_manual_authentication_controls_are_hidden_only_for_keychain_references() {
        let source = include_str!("ssh_form_window.rs");
        let basic_tab = source
            .split_once("fn render_basic_tab")
            .expect("SSH basic tab renderer should exist")
            .1
            .split_once("fn render_init_tab")
            .expect("SSH basic tab renderer should end before the init tab")
            .0;

        let auth_method = basic_tab
            .split_once("&t!(\"SSH.auth_method\")")
            .expect("manual SSH authentication method controls should be rendered")
            .0;
        assert!(
            auth_method.contains(".when(credential_is_manual, |form|"),
            "authentication methods must only be rendered without a keychain reference"
        );
        assert!(
            basic_tab
                .contains("credential_is_manual && auth_method == AuthMethodSelection::PrivateKey")
        );
        assert!(basic_tab.contains(
            "credential_is_manual && auth_method == AuthMethodSelection::PrivateKeyContent"
        ));
        assert!(
            basic_tab.contains(
                "credential_is_manual && auth_method == AuthMethodSelection::AutoPublicKey"
            )
        );
    }

    #[gpui::test]
    fn ssh_keychain_without_username_requires_the_connection_username(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.username = String::new();
        params.credential_reference = Some(CredentialReference {
            credential_id: 9,
            username: false,
            password: true,
            ..Default::default()
        });
        let initial_connection = StoredConnection::new_ssh("no-username".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        // 钥匙串条目没有用户名时，表单必须要求在这里补一个，不能带着空用户名保存。
        assert!(
            form.read_with(cx, |form, cx| form.build_ssh_params(cx))
                .is_none(),
            "empty username with a username-less keychain entry must block saving"
        );

        form.update_in(cx, |form, window, cx| {
            form.username_input.update(cx, |state, cx| {
                state.set_value("vault-fallback", window, cx)
            });
        });
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("填写用户名后应能构建参数");
        assert_eq!(built.username, "vault-fallback");
        assert!(built.credential_reference.is_some());
    }

    #[gpui::test]
    fn ssh_keychain_with_username_keeps_the_username_optional(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.username = String::new();
        params.credential_reference = Some(CredentialReference {
            credential_id: 9,
            username: true,
            password: true,
            ..Default::default()
        });
        let initial_connection =
            StoredConnection::new_ssh("has-username".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        // 钥匙串条目自带用户名时，连接表单里的用户名仍然可以不填。
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("钥匙串自带用户名时应能构建参数");
        assert_eq!(built.username, "");
        assert!(built.credential_reference.is_some());
    }

    #[test]
    fn ssh_second_factor_controls_live_in_the_advanced_tab() {
        let source = include_str!("ssh_form_window.rs");
        let basic_tab = source
            .split_once("fn render_basic_tab")
            .expect("SSH basic tab renderer should exist")
            .1
            .split_once("fn render_init_tab")
            .expect("SSH basic tab renderer should end before the init tab")
            .0;
        let advanced_tab = source
            .split_once("fn render_advanced_tab")
            .expect("SSH advanced tab renderer should exist")
            .1
            .split_once("fn render_other_tab")
            .expect("SSH advanced tab renderer should end before the other tab")
            .0;

        // 二次认证相关的行不应再出现在基本页，否则用户会被两处开关绕晕。
        assert!(!basic_tab.contains("Checkbox::new(\"keyboard-interactive\")"));
        assert!(!basic_tab.contains("self.render_otp_row(cx)"));
        assert!(!basic_tab.contains("self.render_sudo_password_row(cx)"));

        let keyboard_interactive = advanced_tab
            .find("Checkbox::new(\"keyboard-interactive\")")
            .expect("advanced tab should render the two-factor authentication switch");
        let otp_row = advanced_tab
            .find("self.render_otp_row(cx)")
            .expect("advanced tab should render the one-time password row");
        let sudo_row = advanced_tab
            .find("self.render_sudo_password_row(cx)")
            .expect("advanced tab should render the su/sudo password row");
        assert!(
            keyboard_interactive < otp_row && otp_row < sudo_row,
            "two-factor, OTP and su/sudo rows should keep their logical order"
        );
    }

    #[test]
    fn ssh_form_content_uses_bounded_scroll_container() {
        let source = include_str!("ssh_form_window.rs");
        let render = source
            .split_once("impl Render for SshFormWindow")
            .expect("SSH form render implementation should exist")
            .1
            .split_once("#[cfg(test)]")
            .expect("SSH form render implementation should end before tests")
            .0;

        let content = render
            .split_once(".id(\"ssh-form-content\")")
            .expect("SSH form content container should exist")
            .1
            .split_once("// 测试结果")
            .expect("SSH form content should end before test results")
            .0;
        assert!(content.contains(".min_w_0()"));
        assert!(content.contains(".min_h_0()"));
        assert!(content.contains(".flex_1()"));
        assert!(content.contains(".overflow_hidden()"));
        assert!(content.contains(".size_full()"));
        assert!(content.contains(".overflow_y_scrollbar()"));

        let root = render
            .split_once("v_flex()")
            .expect("SSH form root should exist")
            .1
            .split_once("// TabBar")
            .expect("SSH form root should end before the tab bar")
            .0;
        assert!(root.contains(".size_full()"));
        assert!(root.contains(".min_h_0()"));
        assert!(root.contains(".overflow_hidden()"));

        let footer = render
            .split_once("// 底部按钮")
            .expect("SSH form footer should exist")
            .1;
        assert!(footer.contains(".flex_shrink_0()"));
    }

    #[test]
    fn ssh_form_prefill_does_not_enter_edit_mode() {
        let initial_connection =
            StoredConnection::new_ssh("imported".to_string(), sample_params(), None);
        let config = super::SshFormWindowConfig {
            initial_workspace_id: None,
            editing_connection: None,
            initial_connection: Some(initial_connection),
            on_saved: None,
            workspaces: Vec::new(),
            teams: Vec::new(),
        };

        assert!(!config.is_editing());
        assert!(config.initial_connection.is_some());
    }

    #[test]
    fn ssh_form_prefill_can_enable_save_and_continue() {
        let initial_connection =
            StoredConnection::new_ssh("imported".to_string(), sample_params(), None);
        let config = super::SshFormWindowConfig {
            initial_workspace_id: None,
            editing_connection: None,
            initial_connection: Some(initial_connection),
            on_saved: Some(Arc::new(|_, _, _, _| {})),
            workspaces: Vec::new(),
            teams: Vec::new(),
        };

        assert!(config.supports_save_and_continue());
        assert!(!config.is_editing());
    }

    #[gpui::test]
    fn ssh_form_prefills_and_builds_terminal_settings(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.terminal_encoding = StoredTerminalEncoding::EucJp;
        params.terminal_type = StoredTerminalType::Xterm;
        let initial_connection = StoredConnection::new_ssh("imported".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("预填 SSH 表单应能构建参数");
        assert_eq!(built.terminal_encoding, StoredTerminalEncoding::EucJp);
        assert_eq!(built.terminal_type, StoredTerminalType::Xterm);
    }

    fn otp_test_secret() -> otp::OtpSecret {
        // RFC 6238 的 SHA1 测试种子（ASCII "12345678901234567890"）。
        otp::OtpSecret::from_base32("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").expect("测试密钥应有效")
    }

    #[gpui::test]
    fn ssh_form_prefills_and_builds_otp_secret(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        let secret = otp_test_secret();
        params.otp = Some(secret.clone());
        let initial_connection = StoredConnection::new_ssh("totp".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("带 OTP 的表单应能构建参数");
        let built_secret = built.otp.expect("保存参数里应保留 OTP 密钥");
        assert_eq!(secret, built_secret);

        // 输入框回填的是可再次解析的 otpauth URI，便于用户核对/复制。
        let expected_uri = secret.otpauth_uri();
        form.read_with(cx, |form, cx| {
            assert_eq!(expected_uri, form.otp_input.read(cx).text().to_string());
            assert!(form.otp_error.is_none());
        });
    }

    #[gpui::test]
    fn ssh_form_rejects_invalid_otp_secret(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let initial_connection =
            StoredConnection::new_ssh("totp".to_string(), sample_params(), None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.update(cx, |form, cx| {
            form.apply_otp_input("not*a*valid*secret", cx);
            assert!(form.otp_error.is_some(), "非法 base32 应给出提示");
            assert!(form.otp_secret.is_none(), "非法密钥不能进入保存参数");

            form.apply_otp_input(
                "otpauth://totp/Navop:root?secret=GEZDGNBVGY3TQOJQ&period=60&digits=8",
                cx,
            );
            let secret = form
                .otp_secret
                .as_ref()
                .expect("合法 otpauth URI 应解析成功");
            assert_eq!(60, secret.period);
            assert_eq!(8, secret.digits);
            assert!(form.otp_error.is_none());

            form.apply_otp_input("", cx);
            assert!(form.otp_secret.is_none());
            assert!(form.otp_error.is_none());
        });
    }

    #[gpui::test]
    fn ssh_auth_method_is_a_select_defaulting_to_password(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        // 新建主机默认「密码」认证，下拉框初始选中项要与字段一致。
        form.read_with(cx, |form, cx| {
            assert_eq!(AuthMethodSelection::Password, form.auth_method);
            assert_eq!(
                Some(&AuthMethodSelection::Password),
                form.auth_method_select.read(cx).selected_value()
            );
        });

        form.update_in(cx, |form, window, cx| {
            form.set_auth_method(AuthMethodSelection::PrivateKey, window, cx);
        });
        form.read_with(cx, |form, cx| {
            assert_eq!(AuthMethodSelection::PrivateKey, form.auth_method);
            assert_eq!(
                Some(&AuthMethodSelection::PrivateKey),
                form.auth_method_select.read(cx).selected_value(),
                "程序化切换认证方式时下拉框要跟着动"
            );
        });

        // 编辑已有连接时按保存的认证方式回填，而不是显示默认值。
        let mut params = sample_params();
        params.auth_method = SshAuthMethod::PrivateKey {
            key_path: "/tmp/id_ed25519".to_string(),
            passphrase: None,
        };
        let initial_connection = StoredConnection::new_ssh("key".to_string(), params, None);
        let (restored, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });
        restored.read_with(cx, |form, cx| {
            assert_eq!(
                Some(&AuthMethodSelection::PrivateKey),
                form.auth_method_select.read(cx).selected_value()
            );
        });
    }

    #[gpui::test]
    fn ssh_agent_endpoint_controls_follow_auth_selection(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.update_in(cx, |form, window, cx| {
            form.set_auth_method(AuthMethodSelection::Agent, window, cx);
            form.set_agent_endpoint(AgentEndpointSelection::Custom, window, cx);
        });
        assert!(cx.debug_bounds("ssh-agent-endpoint-row").is_some());
        assert!(cx.debug_bounds("ssh-agent-custom-path-row").is_some());

        #[cfg(not(windows))]
        form.update_in(cx, |form, window, cx| {
            form.set_agent_endpoint(AgentEndpointSelection::Bitwarden, window, cx);
        });
        #[cfg(not(windows))]
        assert!(cx.debug_bounds("ssh-agent-custom-path-row").is_none());

        form.update_in(cx, |form, window, cx| {
            form.set_auth_method(AuthMethodSelection::Password, window, cx);
        });
        assert!(cx.debug_bounds("ssh-agent-endpoint-row").is_none());
    }

    #[test]
    fn agent_endpoint_presets_normalize_and_classify_paths() {
        assert_eq!(AgentEndpointSelection::SystemDefault.endpoint(""), None);
        assert_eq!(
            AgentEndpointSelection::Custom.endpoint("  ~/custom-agent.sock  "),
            Some("~/custom-agent.sock".to_string())
        );
        assert_eq!(AgentEndpointSelection::Custom.endpoint("  "), None);
        assert_eq!(
            AgentEndpointSelection::from_endpoint(Some("/tmp/agent.sock")),
            AgentEndpointSelection::Custom
        );
        #[cfg(not(windows))]
        {
            assert_eq!(
                AgentEndpointSelection::from_endpoint(Some(super::ONE_PASSWORD_AGENT_ENDPOINT)),
                AgentEndpointSelection::OnePassword
            );
            assert_eq!(
                AgentEndpointSelection::from_endpoint(Some(super::BITWARDEN_AGENT_ENDPOINT)),
                AgentEndpointSelection::Bitwarden
            );
        }
    }

    #[gpui::test]
    fn ssh_form_saves_and_restores_custom_agent_endpoint(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.auth_method = SshAuthMethod::Agent {
            endpoint: Some("~/custom-agent.sock".to_string()),
        };
        let initial_connection = StoredConnection::new_ssh("agent".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.read_with(cx, |form, cx| {
            assert_eq!(form.agent_endpoint, AgentEndpointSelection::Custom);
            assert_eq!(
                form.agent_endpoint_input.read(cx).text(),
                "~/custom-agent.sock"
            );
        });
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("自定义 Agent 端点应能保存");
        assert_eq!(
            built.auth_method.agent_endpoint(),
            Some("~/custom-agent.sock")
        );

        #[cfg(not(windows))]
        form.update_in(cx, |form, window, cx| {
            form.set_agent_endpoint(AgentEndpointSelection::OnePassword, window, cx);
        });
        #[cfg(not(windows))]
        {
            let built = form
                .read_with(cx, |form, cx| form.build_ssh_params(cx))
                .expect("1Password 预设应能保存");
            assert_eq!(
                built.auth_method.agent_endpoint(),
                Some(super::ONE_PASSWORD_AGENT_ENDPOINT)
            );
        }

        form.update_in(cx, |form, window, cx| {
            form.set_agent_endpoint(AgentEndpointSelection::Custom, window, cx);
            form.agent_endpoint_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        });
        assert!(
            form.read_with(cx, |form, cx| form.build_ssh_params(cx))
                .is_none(),
            "自定义端点为空时不能保存"
        );
    }

    #[gpui::test]
    fn ssh_form_prefills_and_builds_elevation_password(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.account_expect.elevation = SshElevationExpect {
            auto_fill: Some(true),
            password: "  spaced-pass  ".to_string(),
        };
        let initial_connection = StoredConnection::new_ssh("sudo".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        // 编辑已有连接时把开关和提权密码回填到表单。
        form.read_with(cx, |form, cx| {
            assert_eq!(Some(true), form.sudo_password_auto_fill);
            assert_eq!(
                "  spaced-pass  ",
                form.sudo_password_input.read(cx).text().to_string()
            );
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("带提权密码的表单应能构建参数");
        assert_eq!(
            SshElevationExpect {
                auto_fill: Some(true),
                password: "spaced-pass".to_string(),
            },
            built.account_expect.elevation
        );
        // 保存时去掉用户误输入的首尾空白。
        assert_eq!("spaced-pass", built.account_expect.elevation.password);
    }

    #[gpui::test]
    fn ssh_form_elevation_auto_fill_is_off_until_enabled(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.auth_method = SshAuthMethod::Password {
            password: "login-pass".to_string(),
        };
        let initial_connection = StoredConnection::new_ssh("sudo".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("表单应能构建参数");
        // 用户没动过开关时保持 None，终端后端按默认关闭处理。
        assert_eq!(None, built.account_expect.elevation.auto_fill);
        assert!(built.account_expect.elevation.password.is_empty());
        // 默认关闭：密码登录也要用户手动勾选才会自动填入。
        form.read_with(cx, |form, _| {
            assert!(!form.sudo_password_auto_fill_enabled());
        });
        form.update(cx, |form, cx| {
            form.sudo_password_auto_fill = Some(true);
            cx.notify();
        });
        form.read_with(cx, |form, _| {
            assert!(form.sudo_password_auto_fill_enabled());
        });
    }

    #[gpui::test]
    fn ssh_form_loads_and_builds_credential_prompt_policy(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.auth_method = SshAuthMethod::Password {
            password: "must-not-be-stored".to_string(),
        };
        params.prompt_username = Some(true);
        params.prompt_password = Some(true);
        params.keyboard_interactive = Some(false);
        let initial_connection = StoredConnection::new_ssh("prompted".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.read_with(cx, |form, _| {
            assert!(!form.save_username);
            assert!(!form.save_password);
            assert!(!form.keyboard_interactive);
        });
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("不保存用户名时，空用户名应允许构建");

        assert_eq!(Some(true), built.prompt_username);
        assert_eq!(Some(true), built.prompt_password);
        assert_eq!(Some(false), built.keyboard_interactive);
        assert!(built.username.is_empty());
        assert!(matches!(
            built.auth_method,
            SshAuthMethod::Password { ref password } if password.is_empty()
        ));
    }

    #[gpui::test]
    fn ssh_form_loads_and_builds_separate_sftp_account(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.sftp_account = Some(SftpAccount {
            username: "sftp-user".to_string(),
            password: "sftp-secret".to_string(),
        });
        let initial_connection =
            StoredConnection::new_ssh("sftp-account".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.read_with(cx, |form, _| {
            assert!(form.sftp_account_use_custom);
        });
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("预填独立 SFTP 账户的表单应能构建参数");
        assert_eq!(
            built.sftp_account,
            Some(SftpAccount {
                username: "sftp-user".to_string(),
                password: "sftp-secret".to_string(),
            })
        );
    }

    #[gpui::test]
    fn ssh_form_loads_and_builds_sftp_default_directory(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.sftp_default_directory = Some("/data/upload".to_string());
        let initial_connection = StoredConnection::new_ssh("sftp-dir".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("预填 SFTP 初始目录的表单应能构建参数");
        assert_eq!(
            built.sftp_default_directory,
            Some("/data/upload".to_string())
        );
    }

    #[gpui::test]
    fn ssh_form_loads_open_mode_preference(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });

        // 默认连接：未设置偏好，表单保持未勾选
        let default_connection =
            StoredConnection::new_ssh("default-mode".to_string(), sample_params(), None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(default_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });
        form.read_with(cx, |form, _| {
            assert!(!form.open_dual_pane_by_default);
        });

        // 已设置 DualPane 偏好的连接：表单回填勾选
        let mut dual_pane_connection =
            StoredConnection::new_ssh("dual-pane".to_string(), sample_params(), None);
        dual_pane_connection.preferred_open_mode = Some(PreferredOpenMode::DualPane);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(dual_pane_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });
        form.read_with(cx, |form, _| {
            assert!(form.open_dual_pane_by_default);
        });
    }

    #[test]
    fn saved_open_mode_preference_follows_the_checkbox() {
        assert_eq!(
            Some(PreferredOpenMode::DualPane),
            preferred_open_mode_from_form(true)
        );
        assert_eq!(None, preferred_open_mode_from_form(false));
    }

    #[test]
    fn ssh_form_save_persists_open_mode_preference() {
        let source = include_str!("ssh_form_window.rs");
        let save = source
            .split_once("fn save(&mut self")
            .expect("SSH form save function should exist")
            .1
            .split_once("fn mark_saved(")
            .expect("SSH form save function should end before mark_saved")
            .0;

        assert!(save.contains(
            "conn.preferred_open_mode = preferred_open_mode_from_form(self.open_dual_pane_by_default)"
        ));
    }

    #[gpui::test]
    fn ssh_form_preserves_disabled_jump_server_for_restore(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.disabled_jump_server = Some(JumpServerConfig {
            host: "jump.example.com".to_string(),
            port: 2222,
            username: "jump-user".to_string(),
            credential_reference: None,
            auth_method: SshAuthMethod::Password {
                password: "jump-secret".to_string(),
            },
            mode: Default::default(),
            bastion: None,
        });
        let initial_connection =
            StoredConnection::new_ssh("disabled-jump".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.read_with(cx, |form, _| {
            assert_eq!(
                form.connection_mode,
                super::ConnectionMode::Direct,
                "停用的跳板机不应自动启用"
            );
        });
        form.read_with(cx, |form, cx| {
            assert_eq!(form.jump_host_input.read(cx).text(), "jump.example.com");
            assert_eq!(form.jump_username_input.read(cx).text(), "jump-user");
            assert_eq!(form.jump_password_input.read(cx).text(), "jump-secret");
        });

        // 保持停用保存：配置继续保留在 disabled_jump_server，不进入生效的 jump_server
        let disabled = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("停用跳板机的表单应能构建参数");
        assert!(disabled.jump_server.is_none());
        let stash = disabled
            .disabled_jump_server
            .expect("停用的跳板机配置应被保留");
        assert_eq!(stash.host, "jump.example.com");
        assert!(matches!(
            stash.auth_method,
            SshAuthMethod::Password { ref password } if password == "jump-secret"
        ));

        // 重新启用保存：同一份数据切换到生效的 jump_server
        form.update(cx, |form, cx| {
            form.connection_mode = super::ConnectionMode::Jump;
            cx.notify();
        });
        let enabled = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("启用跳板机的表单应能构建参数");
        let active = enabled.jump_server.expect("启用的跳板机配置应生效");
        assert_eq!(active.host, "jump.example.com");
        assert_eq!(active.username, "jump-user");
        assert!(enabled.disabled_jump_server.is_none());
    }

    #[gpui::test]
    fn ssh_form_ignores_both_jump_sources_when_jump_fields_absent(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let params = sample_params();
        let initial_connection = StoredConnection::new_ssh("no-jump".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("无跳板机的表单应能构建参数");
        assert!(built.jump_server.is_none());
        assert!(built.disabled_jump_server.is_none());
    }

    #[gpui::test]
    fn ssh_form_without_sftp_account_shares_ssh_credentials(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            let form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.host_input
                .update(cx, |state, cx| state.set_value("share.example", window, cx));
            form.username_input
                .update(cx, |state, cx| state.set_value("main-user", window, cx));
            form
        });

        form.read_with(cx, |form, _| {
            assert!(!form.sftp_account_use_custom);
        });
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("未启用独立 SFTP 账户时应能构建参数");
        assert_eq!(built.sftp_account, None);
    }

    #[gpui::test]
    fn ssh_form_does_not_prompt_for_password_with_non_password_auth(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.host_input
                .update(cx, |state, cx| state.set_value("agent.example", window, cx));
            form.username_input
                .update(cx, |state, cx| state.set_value("agent-user", window, cx));
            form.auth_method = AuthMethodSelection::Agent;
            form.save_password = false;
            form
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("Agent 认证表单应能构建");

        assert_eq!(None, built.prompt_password);
        assert!(matches!(
            built.auth_method,
            SshAuthMethod::Agent { endpoint: None }
        ));
    }

    #[gpui::test]
    fn ssh_init_inputs_fill_the_available_form_width(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (_form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.active_tab = 1;
            form
        });
        let cx: &mut VisualTestContext = cx;

        let init_tab = cx
            .debug_bounds("ssh-init-tab")
            .expect("initialization tab should be rendered");
        let default_directory_row = cx
            .debug_bounds("ssh-default-directory-row")
            .expect("default directory row should be rendered");
        let init_script_row = cx
            .debug_bounds("ssh-init-script-row")
            .expect("initialization script row should be rendered");

        assert!(
            default_directory_row.size.width >= init_tab.size.width - gpui::px(1.0),
            "default directory row should fill the initialization tab: tab={init_tab:?}, row={default_directory_row:?}"
        );
        assert!(
            init_script_row.size.width >= init_tab.size.width - gpui::px(1.0),
            "initialization script row should fill the initialization tab: tab={init_tab:?}, row={init_script_row:?}"
        );
    }

    #[gpui::test]
    fn ssh_remote_files_tab_shows_only_the_sftp_branch_by_default(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (_form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.active_tab = 3;
            form
        });
        let cx: &mut VisualTestContext = cx;

        assert!(
            cx.debug_bounds("ssh-remote-files-sftp-branch").is_some(),
            "SFTP branch should be rendered while the protocol is SFTP"
        );
        assert!(
            cx.debug_bounds("ssh-remote-files-ftp-branch").is_none(),
            "FTP branch must stay hidden while the protocol is SFTP"
        );
        assert!(
            cx.debug_bounds("ssh-remote-file-protocol-row").is_some(),
            "remote file protocol selector should live in the remote files tab"
        );
    }

    #[gpui::test]
    fn ssh_remote_files_tab_swaps_to_the_ftp_branch_when_protocol_is_ftp(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (_form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.remote_file_protocol_select.update(cx, |select, cx| {
                select.set_selected_value(&super::RemoteFileProtocolSelection::Ftp, window, cx);
            });
            form.active_tab = 3;
            form
        });
        let cx: &mut VisualTestContext = cx;

        assert!(
            cx.debug_bounds("ssh-remote-files-ftp-branch").is_some(),
            "FTP branch should be rendered while the protocol is FTP"
        );
        assert!(
            cx.debug_bounds("ssh-remote-files-sftp-branch").is_none(),
            "SFTP branch must stay hidden while the protocol is FTP"
        );
        assert!(
            cx.debug_bounds("ssh-ftp-username-row").is_some(),
            "FTP username input should be visible in manual credential mode"
        );
        assert!(
            cx.debug_bounds("ssh-ftp-password-row").is_some(),
            "FTP password input should be visible in manual credential mode"
        );
    }

    #[gpui::test]
    fn ssh_remote_files_tab_hides_ftp_username_and_password_when_referenced(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.remote_file = Some(RemoteFileParams {
            protocol: StoredRemoteFileProtocol::Ftp,
            ftp: Some(FtpParams {
                host: "ftp.example.com".to_string(),
                port: 21,
                username: "ftp-user".to_string(),
                password: "ftp-secret".to_string(),
                credential_reference: Some(CredentialReference {
                    credential_id: 1,
                    username: true,
                    password: true,
                    ..Default::default()
                }),
                prompt_username: None,
                prompt_password: None,
                passive_mode: true,
                use_tls: false,
                connect_timeout: None,
            }),
        });
        let initial_connection =
            StoredConnection::new_ssh("ftp-referenced".to_string(), params, None);
        let (_form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.active_tab = 3;
            form
        });
        let cx: &mut VisualTestContext = cx;

        assert!(
            cx.debug_bounds("ssh-remote-files-ftp-branch").is_some(),
            "FTP branch should be rendered when the connection carries FTP params"
        );
        assert!(
            cx.debug_bounds("ssh-ftp-username-row").is_none(),
            "FTP username input must be hidden while the username is referenced"
        );
        assert!(
            cx.debug_bounds("ssh-ftp-password-row").is_none(),
            "FTP password input must be hidden while the password is referenced"
        );
    }

    #[gpui::test]
    fn ssh_init_tab_only_keeps_session_initialization(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.active_tab = 1;
            form
        });
        let cx: &mut VisualTestContext = cx;

        form.read_with(cx, |form, _| {
            assert_eq!(form.active_tab, 1);
        });
        assert!(
            cx.debug_bounds("ssh-default-directory-row").is_some(),
            "default directory row stays in the initialization tab"
        );
        assert!(
            cx.debug_bounds("ssh-init-script-row").is_some(),
            "init script row stays in the initialization tab"
        );
        assert!(
            cx.debug_bounds("ssh-remote-file-protocol-row").is_none(),
            "remote file protocol selector must leave the initialization tab"
        );
        assert!(
            cx.debug_bounds("ssh-x11-forwarding-row").is_none(),
            "X11 forwarding must leave the initialization tab"
        );
    }

    #[gpui::test]
    fn ssh_advanced_tab_hosts_x11_forwarding(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (_form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.active_tab = 5;
            form
        });
        let cx: &mut VisualTestContext = cx;

        assert!(
            cx.debug_bounds("ssh-x11-forwarding-row").is_some(),
            "X11 forwarding row should live in the advanced tab"
        );
    }

    #[gpui::test]
    fn ssh_other_tab_hosts_shell_integration_cleanup(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (_form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.active_tab = 6;
            form
        });
        let cx: &mut VisualTestContext = cx;

        assert!(
            cx.debug_bounds("ssh-shell-integration-card").is_some(),
            "shell integration cleanup card should live in the other tab"
        );
    }

    #[gpui::test]
    fn icon_picker_click_selects_icon_and_shows_feedback(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });
        let cx: &mut VisualTestContext = cx;

        let ubuntu = cx
            .debug_bounds("ssh-icon-ubuntu")
            .expect("Ubuntu icon tile should be rendered");
        cx.simulate_click(ubuntu.center(), Modifiers::default());

        assert_eq!(
            Some("ubuntu".to_string()),
            form.read_with(cx, |form, _| form.manual_icon.clone()),
            "clicking an icon tile should update the selected icon"
        );
        assert!(
            cx.debug_bounds("ssh-icon-ubuntu-selected").is_some(),
            "the selected icon should render an unambiguous selection indicator"
        );
    }

    #[gpui::test]
    fn ssh_form_preserves_custom_icon_path_and_builtin_selection_clears_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.icon_file_path = Some("/tmp/custom-ssh-icon.svg".to_string());
        let initial_connection = StoredConnection::new_ssh("custom-icon".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });
        let cx: &mut VisualTestContext = cx;

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("预填自定义图标路径的表单应能构建参数");
        assert_eq!(
            built.icon_file_path,
            Some("/tmp/custom-ssh-icon.svg".to_string())
        );
        assert!(cx.debug_bounds("ssh-icon-local-selected").is_some());

        let ubuntu = cx
            .debug_bounds("ssh-icon-ubuntu")
            .expect("Ubuntu icon tile should be rendered");
        cx.simulate_click(ubuntu.center(), Modifiers::default());
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("选择内置图标后表单应能构建参数");

        assert_eq!(built.icon, Some("ubuntu".to_string()));
        assert_eq!(built.icon_file_path, None);
    }

    #[test]
    fn connection_test_signature_changes_when_auth_related_fields_change() {
        let params = sample_params();
        let original = build_connection_test_signature(&params);

        let mut changed = sample_params();
        changed.auth_method = SshAuthMethod::AutoPublicKey;
        assert_ne!(original, build_connection_test_signature(&changed));

        let mut changed_host = sample_params();
        changed_host.host = "example.com".to_string();
        assert_ne!(original, build_connection_test_signature(&changed_host));
    }

    #[test]
    fn connection_test_signature_does_not_expose_private_key_content() {
        let mut params = sample_params();
        params.auth_method = SshAuthMethod::PrivateKeyContent {
            private_key: "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n".to_string(),
            passphrase: Some("secret-passphrase".to_string()),
        };
        let signature = build_connection_test_signature(&params);

        assert!(!signature.contains("OPENSSH PRIVATE KEY"));
        assert!(!signature.contains("secret-passphrase"));
    }

    #[test]
    fn macos_x11_enable_warns_when_xquartz_is_not_installed() {
        assert!(xquartz_installation_warning_required(true, true, false));
        assert!(!xquartz_installation_warning_required(true, false, false));
        assert!(!xquartz_installation_warning_required(true, true, true));
        assert!(!xquartz_installation_warning_required(false, true, false));
    }

    #[test]
    fn macos_connection_test_warns_when_requested_x11_is_unavailable() {
        assert!(connection_test_needs_xquartz_warning(true, true, false));
        assert!(!connection_test_needs_xquartz_warning(true, true, true));
        assert!(!connection_test_needs_xquartz_warning(true, false, false));
        assert!(!connection_test_needs_xquartz_warning(false, true, false));
    }

    #[test]
    fn connection_test_error_keeps_context_chain() {
        let error = Err::<(), _>(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ))
        .context("SSH connection failed")
        .unwrap_err();
        let message = format_connection_error(&error, "example.com");

        assert!(message.contains("SSH connection failed"));
        assert!(message.contains("denied"));
    }

    #[test]
    fn connection_test_unknown_host_key_requests_confirmation_through_context() {
        let identity = HostKeyIdentity::new("host.example", 22, HostKeyRoute::Direct);
        let presented = HostKeyDetails {
            algorithm: "ssh-ed25519".to_string(),
            fingerprint: "SHA256:test".to_string(),
        };
        let error = anyhow::Error::new(HostKeyRejection::Unknown {
            identity: identity.clone(),
            presented: presented.clone(),
        })
        .context("SSH connection failed");

        let request = connection_test_host_key_request(&error)
            .expect("an unknown host key should open the confirmation dialog");

        assert_eq!(request.identity, identity);
        assert_eq!(request.presented, presented);
        assert_eq!(request.reason, HostKeyVerificationReason::Unknown);
    }

    #[test]
    fn connection_test_changed_host_key_requests_explicit_replacement_confirmation() {
        let identity = HostKeyIdentity::new("host.example", 22, HostKeyRoute::Direct);
        let presented = HostKeyDetails {
            algorithm: "ssh-ed25519".to_string(),
            fingerprint: "SHA256:new".to_string(),
        };
        let expected = vec![
            HostKeyDetails {
                algorithm: "ssh-ed25519".to_string(),
                fingerprint: "SHA256:old".to_string(),
            },
            HostKeyDetails {
                algorithm: "ecdsa-sha2-nistp256".to_string(),
                fingerprint: "SHA256:older".to_string(),
            },
        ];
        let error = anyhow::Error::new(HostKeyRejection::Changed {
            identity: identity.clone(),
            presented: presented.clone(),
            expected: expected.clone(),
        });

        let request = connection_test_host_key_request(&error)
            .expect("changed host key should open the replacement confirmation dialog");

        assert_eq!(request.identity, identity);
        assert_eq!(request.presented, presented);
        assert_eq!(
            request.reason,
            HostKeyVerificationReason::Changed { expected }
        );
    }

    #[test]
    fn macos_private_network_route_error_includes_recovery_hint() {
        let error = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::HostUnreachable));
        let detail = error.to_string();
        let message = format_connection_error_for_platform(&error, "192.168.9.19", true);

        assert!(message.contains(&detail));
        assert!(message.contains(t!("SSH.local_network_route_hint").as_ref()));
    }

    #[test]
    fn public_host_route_error_keeps_original_message() {
        let error = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::HostUnreachable));
        let detail = error.to_string();
        let message = format_connection_error_for_platform(&error, "203.0.113.10", true);

        assert_eq!(detail, message);
    }

    #[test]
    fn save_gate_allows_saving_without_successful_connection_test() {
        assert_eq!(validate_save_state(false, false), Ok(()));
    }

    #[test]
    fn os_release_id_parsing_handles_common_distros() {
        assert_eq!(
            Some("ubuntu".to_string()),
            parse_os_release_id("NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n")
        );
        assert_eq!(
            Some("rhel".to_string()),
            parse_os_release_id("NAME=\"Red Hat Enterprise Linux\"\nID=\"rhel\"\n")
        );
        assert_eq!(
            Some("centos".to_string()),
            parse_os_release_id("NAME=\"CentOS Stream\"\nID=centos\nID_LIKE=\"rhel fedora\"\n")
        );
    }

    #[test]
    fn os_release_id_parsing_ignores_id_like_and_empty_values() {
        assert_eq!(None, parse_os_release_id("ID_LIKE=debian\n"));
        assert_eq!(None, parse_os_release_id("ID=\n"));
        assert_eq!(None, parse_os_release_id("Linux\n"));
    }

    #[test]
    fn uname_fallback_maps_darwin_and_freebsd_only() {
        assert_eq!(Some("macos".to_string()), parse_uname_os_id("Darwin\n"));
        assert_eq!(Some("freebsd".to_string()), parse_uname_os_id("FreeBSD\n"));
        assert_eq!(None, parse_uname_os_id("Linux\n"));
        assert_eq!(None, parse_uname_os_id(""));
    }

    #[test]
    fn save_gate_keeps_blocking_while_connection_test_is_running() {
        assert_eq!(validate_save_state(true, false), Err("testing"));
    }

    #[test]
    fn save_gate_keeps_blocking_while_shell_integration_uninstall_is_running() {
        assert_eq!(
            validate_save_state(false, true),
            Err("uninstalling_shell_integration")
        );
    }

    #[test]
    fn jump_auth_builder_supports_private_key() {
        let auth = build_jump_auth_method(
            AuthMethodSelection::PrivateKey,
            "ignored".to_string(),
            "/home/me/.ssh/bastion".to_string(),
            "ignored-key".to_string(),
            "secret".to_string(),
        );

        assert!(matches!(
            auth,
            SshAuthMethod::PrivateKey {
                key_path,
                passphrase: Some(passphrase),
            } if key_path == "/home/me/.ssh/bastion" && passphrase == "secret"
        ));
    }

    #[test]
    fn jump_auth_builder_supports_pageant() {
        let auth = build_jump_auth_method(
            AuthMethodSelection::Pageant,
            "ignored".to_string(),
            "ignored-path".to_string(),
            "ignored-key".to_string(),
            "ignored-passphrase".to_string(),
        );

        assert!(matches!(auth, SshAuthMethod::Pageant));
    }

    #[test]
    fn jump_auth_builder_supports_no_authentication() {
        let auth = build_jump_auth_method(
            AuthMethodSelection::None,
            "ignored".to_string(),
            "ignored-path".to_string(),
            "ignored-key".to_string(),
            "ignored-passphrase".to_string(),
        );

        assert!(matches!(auth, SshAuthMethod::None));
    }

    #[test]
    fn jump_auth_builder_omits_empty_private_key_passphrase() {
        let auth = build_jump_auth_method(
            AuthMethodSelection::PrivateKey,
            "ignored".to_string(),
            "/home/me/.ssh/bastion".to_string(),
            "ignored-key".to_string(),
            String::new(),
        );

        assert!(matches!(
            auth,
            SshAuthMethod::PrivateKey {
                key_path,
                passphrase: None,
            } if key_path == "/home/me/.ssh/bastion"
        ));
    }

    #[test]
    fn jump_auth_builder_supports_private_key_content() {
        let auth = build_jump_auth_method(
            AuthMethodSelection::PrivateKeyContent,
            "ignored".to_string(),
            "ignored-path".to_string(),
            "-----BEGIN OPENSSH PRIVATE KEY-----\nfixture\n".to_string(),
            "secret".to_string(),
        );

        assert!(matches!(
            auth,
            SshAuthMethod::PrivateKeyContent {
                private_key,
                passphrase: Some(passphrase),
            } if private_key.contains("OPENSSH PRIVATE KEY") && passphrase == "secret"
        ));
    }

    #[gpui::test]
    fn ssh_form_saves_ftp_protocol_inside_same_connection_type(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.remote_file = Some(RemoteFileParams {
            protocol: StoredRemoteFileProtocol::Ftp,
            ftp: Some(FtpParams {
                host: "ftp.example.com".to_string(),
                port: 2121,
                username: "deploy".to_string(),
                password: "secret".to_string(),
                credential_reference: None,
                prompt_username: None,
                prompt_password: None,
                passive_mode: true,
                use_tls: false,
                connect_timeout: None,
            }),
        });
        let initial_connection = StoredConnection::new_ssh("ftp-file".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: Some(initial_connection.clone()),
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("FTP 连接应能构建参数");
        assert_eq!(built.remote_file_protocol(), StoredRemoteFileProtocol::Ftp);
        let ftp = built.ftp_params().expect("ftp params preserved");
        assert_eq!(ftp.host, "ftp.example.com");
        assert_eq!(ftp.port, 2121);
        assert_eq!(ftp.username, "deploy");

        // 仍保存为 SshSftp 连接类型，不产生独立的 FTP 连接类型。
        let conn = StoredConnection::new_ssh("same-record".to_string(), built, None);
        assert_eq!(conn.connection_type, ConnectionType::SshSftp);
    }

    #[gpui::test]
    fn ssh_form_saves_scp_protocol_without_extra_params(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.remote_file = Some(RemoteFileParams {
            protocol: StoredRemoteFileProtocol::Scp,
            ftp: None,
        });
        let initial_connection = StoredConnection::new_ssh("scp-file".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: Some(initial_connection.clone()),
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        // 编辑已有 SCP 连接：回填后原样保存，且不写入 FTP 参数。
        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("SCP 连接应能构建参数");
        assert_eq!(built.remote_file_protocol(), StoredRemoteFileProtocol::Scp);
        assert!(built.ftp_params().is_none());
        let envelope = built.remote_file.as_ref().expect("SCP 协议应写入 envelope");
        assert_eq!(envelope.protocol, StoredRemoteFileProtocol::Scp);
        assert!(envelope.ftp.is_none());

        let conn = StoredConnection::new_ssh("same-record".to_string(), built, None);
        assert_eq!(conn.connection_type, ConnectionType::SshSftp);
    }

    /// 堡垒机直连：基础信息就是堡垒机登录信息，保存时由它派生 jump_server。
    #[gpui::test]
    fn ssh_form_bastion_direct_derives_jump_config_from_basic_info(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.host = "10.2.5.220".to_string();
        params.port = 2222;
        params.username = "hufei".to_string();
        params.auth_method = SshAuthMethod::Password {
            password: "bastion-secret".to_string(),
        };
        params.jump_server = Some(JumpServerConfig {
            host: "10.2.5.220".to_string(),
            port: 2222,
            username: "hufei".to_string(),
            credential_reference: None,
            auth_method: SshAuthMethod::Password {
                password: "bastion-secret".to_string(),
            },
            mode: StorageJumpMode::BastionDirect,
            bastion: Some(BastionTarget {
                asset: "0e85eca7-422a-4cdb-8e4c-8e3ff68eee39".to_string(),
                account: "root".to_string(),
                user_format: BastionUserFormat::JumpServer,
            }),
        });
        let initial_connection =
            StoredConnection::new_ssh("bastion-direct".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.read_with(cx, |form, _| {
            assert_eq!(
                form.connection_mode,
                super::ConnectionMode::BastionDirect,
                "已保存的堡垒机直连应在基础信息里回显为对应单选"
            );
        });

        let built = form
            .read_with(cx, |form, cx| form.build_ssh_params(cx))
            .expect("堡垒机直连表单应能构建参数");
        assert_eq!(built.host, "10.2.5.220");
        assert_eq!(built.port, 2222);
        assert_eq!(built.username, "hufei");
        let jump = built
            .jump_server
            .expect("堡垒机直连应把基础信息写成 jump_server");
        assert_eq!(jump.mode, StorageJumpMode::BastionDirect);
        assert_eq!(jump.host, "10.2.5.220");
        assert_eq!(jump.port, 2222);
        assert_eq!(
            jump.bastion_login_username().as_deref(),
            Some("hufei#root#0e85eca7-422a-4cdb-8e4c-8e3ff68eee39")
        );
        assert!(
            built.disabled_jump_server.is_none(),
            "堡垒机直连是生效模式，不应落到停用暂存里"
        );
    }

    /// 堡垒机直连缺资产或账号时渲染不出登录名，保存必须被拦住。
    #[gpui::test]
    fn ssh_form_bastion_direct_requires_asset_and_account(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let mut params = sample_params();
        params.host = "10.2.5.220".to_string();
        params.port = 2222;
        params.username = "hufei".to_string();
        params.auth_method = SshAuthMethod::Password {
            password: "bastion-secret".to_string(),
        };
        params.jump_server = Some(JumpServerConfig {
            host: "10.2.5.220".to_string(),
            port: 2222,
            username: "hufei".to_string(),
            credential_reference: None,
            auth_method: SshAuthMethod::Password {
                password: "bastion-secret".to_string(),
            },
            mode: StorageJumpMode::BastionDirect,
            bastion: None,
        });
        let initial_connection =
            StoredConnection::new_ssh("bastion-incomplete".to_string(), params, None);
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: Some(initial_connection),
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        assert!(
            form.read_with(cx, |form, cx| form.build_ssh_params(cx))
                .is_none(),
            "缺资产/账号的堡垒机直连不应通过保存校验"
        );
    }

    #[test]
    fn connection_remark_update_preserves_text_and_clears_blank_values() {
        let mut connection = StoredConnection::new_ssh("remark".to_string(), sample_params(), None);
        super::apply_connection_remark(&mut connection, "  keep this note  ".to_string());
        assert_eq!(connection.remark.as_deref(), Some("  keep this note  "));
        super::apply_connection_remark(&mut connection, "  \n\t ".to_string());
        assert_eq!(connection.remark, None);
    }

    #[gpui::test]
    fn ssh_jump_mode_rejects_incomplete_jump_configuration(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let (form, cx) = cx.add_window_view(|window, cx| {
            let mut form = super::SshFormWindow::new(
                super::SshFormWindowConfig {
                    initial_workspace_id: None,
                    editing_connection: None,
                    initial_connection: None,
                    on_saved: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            );
            form.connection_mode = super::ConnectionMode::Jump;
            form
        });

        assert!(
            form.read_with(cx, |form, cx| form.build_ssh_params(cx))
                .is_none(),
            "启用跳板机但配置不完整时不能静默降级为直连"
        );
    }
}
