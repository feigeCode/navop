#[cfg(feature = "desktop")]
use crate::cloud_sync::sync_type::SyncableItem;
use crate::crypto;
use crate::storage::credential_vault::CredentialReference;
use crate::storage::traits::Entity;
use connection_tunnel::SshTunnelConfig;
#[cfg(feature = "desktop")]
use gpui::Global;
#[cfg(feature = "desktop")]
use gpui_component::{Icon, Sizable, Size::Large};
#[cfg(feature = "desktop")]
use one_assets::IconName;
use otp::OtpSecret;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use super::rdp_settings::RdpSettings;
use tool_runtime::AiAccessLevel;

/// 活跃连接状态 - 用于跟踪哪些连接当前已打开
#[derive(Clone, Default)]
pub struct ActiveConnections {
    active_ids: Arc<Mutex<HashSet<i64>>>,
}

pub struct ActiveConnectionLease {
    active_ids: Arc<Mutex<HashSet<i64>>>,
    conn_id: i64,
}

#[cfg(feature = "desktop")]
impl Global for ActiveConnections {}

impl ActiveConnections {
    pub fn new() -> Self {
        Self {
            active_ids: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn add(&mut self, conn_id: i64) {
        self.active_ids
            .lock()
            .expect("active connections poisoned")
            .insert(conn_id);
    }

    pub fn remove(&mut self, conn_id: i64) {
        self.active_ids
            .lock()
            .expect("active connections poisoned")
            .remove(&conn_id);
    }

    pub fn is_active(&self, conn_id: i64) -> bool {
        self.active_ids
            .lock()
            .expect("active connections poisoned")
            .contains(&conn_id)
    }

    pub fn active_count(&self) -> usize {
        self.active_ids
            .lock()
            .expect("active connections poisoned")
            .len()
    }

    pub fn lease(&mut self, conn_id: i64) -> ActiveConnectionLease {
        self.add(conn_id);
        ActiveConnectionLease {
            active_ids: Arc::clone(&self.active_ids),
            conn_id,
        }
    }
}

impl Drop for ActiveConnectionLease {
    fn drop(&mut self) {
        if let Ok(mut active_ids) = self.active_ids.lock() {
            active_ids.remove(&self.conn_id);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ConnectionType {
    All,
    Database,
    SshSftp,
    Ftp,
    Redis,
    MongoDB,
    Mqtt,
    Serial,
    Telnet,
    PortForwarding,
    Rdp,
    Vnc,
    Extension,
}

impl fmt::Display for ConnectionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ConnectionType::All => "All",
            ConnectionType::Database => "Database",
            ConnectionType::SshSftp => "SshSftp",
            ConnectionType::Ftp => "Ftp",
            ConnectionType::Redis => "Redis",
            ConnectionType::MongoDB => "MongoDB",
            ConnectionType::Mqtt => "Mqtt",
            ConnectionType::Serial => "Serial",
            ConnectionType::Telnet => "Telnet",
            ConnectionType::PortForwarding => "PortForwarding",
            ConnectionType::Rdp => "Rdp",
            ConnectionType::Vnc => "Vnc",
            ConnectionType::Extension => "Extension",
        };
        write!(f, "{}", s)
    }
}

impl ConnectionType {
    pub fn all() -> Vec<ConnectionType> {
        vec![
            ConnectionType::All,
            ConnectionType::SshSftp,
            ConnectionType::Ftp,
            ConnectionType::Database,
            ConnectionType::Redis,
            ConnectionType::MongoDB,
            ConnectionType::Mqtt,
            ConnectionType::Serial,
            ConnectionType::Telnet,
            ConnectionType::PortForwarding,
            ConnectionType::Rdp,
            ConnectionType::Vnc,
            ConnectionType::Extension,
        ]
    }
    pub fn from_str(s: &str) -> Self {
        match s {
            "Database" => ConnectionType::Database,
            "SshSftp" => ConnectionType::SshSftp,
            "Ftp" => ConnectionType::Ftp,
            "Redis" => ConnectionType::Redis,
            "MongoDB" => ConnectionType::MongoDB,
            "Mqtt" => ConnectionType::Mqtt,
            "Serial" => ConnectionType::Serial,
            "Telnet" => ConnectionType::Telnet,
            "PortForwarding" => ConnectionType::PortForwarding,
            "Rdp" => ConnectionType::Rdp,
            "Vnc" => ConnectionType::Vnc,
            "Extension" => ConnectionType::Extension,
            _ => ConnectionType::Database,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ConnectionType::All => "All",
            ConnectionType::Database => "Database",
            ConnectionType::SshSftp => "SSH/SFTP",
            ConnectionType::Ftp => "FTP",
            ConnectionType::Redis => "Redis",
            ConnectionType::MongoDB => "MongoDB",
            ConnectionType::Mqtt => "MQTT",
            ConnectionType::Serial => "Serial",
            ConnectionType::Telnet => "Telnet",
            ConnectionType::PortForwarding => "Port Forwarding",
            ConnectionType::Rdp => "RDP",
            ConnectionType::Vnc => "VNC",
            ConnectionType::Extension => "Extension",
        }
    }

    #[cfg(feature = "desktop")]
    pub fn icon(&self) -> IconName {
        match self {
            ConnectionType::All => IconName::Server,
            ConnectionType::Database => IconName::Database,
            ConnectionType::SshSftp => IconName::TerminalColor,
            ConnectionType::Ftp => IconName::FtpColor,
            ConnectionType::Redis => IconName::Redis,
            ConnectionType::MongoDB => IconName::MongoDB,
            // 外部 gpui-component 未提供 MQTT 品牌图标,
            // 核心层回退通用网络图标;品牌图标经应用 AssetSource 提供
            ConnectionType::Mqtt => IconName::Network,
            ConnectionType::Serial => IconName::SerialPort,
            ConnectionType::Telnet => IconName::SquareTerminalColor,
            ConnectionType::PortForwarding => IconName::PortForwardingColor,
            ConnectionType::Rdp => IconName::Rdp,
            ConnectionType::Vnc => IconName::Vnc,
            ConnectionType::Extension => IconName::ExtensionsColor,
        }
    }
}

/// Navop 自带品牌图标的资源路径。
///
/// 外部 gpui-component 的 `IconName` 由其资产宏生成,无法在本仓库扩展变体;
/// TDengine/MQTT 品牌图标以 SVG 形式内嵌于应用(main 的 `AppAssets`),
/// 通过 `Icon::default().path(...)` 按路径引用。
pub const NAVOP_TDENGINE_COLOR_ICON: &str = "navop/tdengine-color.svg";
pub const NAVOP_TDENGINE_LINE_COLOR_ICON: &str = "navop/tdengine-line-color.svg";
pub const NAVOP_MQTT_COLOR_ICON: &str = "navop/mqtt-color.svg";
pub const NAVOP_MQTT_LINE_ICON: &str = "navop/mqtt-line.svg";
/// 后台任务入口的任务语义图标（待办清单 + 勾选），内嵌于应用 AssetSource。
pub const NAVOP_BACKGROUND_TASK_ICON: &str = "navop/background-task.svg";

/// Database type enumeration
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DatabaseType {
    MySQL,
    PostgreSQL,
    SQLite,
    DuckDB,
    MSSQL,
    Oracle,
    ClickHouse,
    /// TDengine 时序数据库(官方 taos ws 驱动,经 taosAdapter 连接)
    TDengine,
    External {
        driver_id: String,
    },
}

impl DatabaseType {
    pub fn all() -> &'static [DatabaseType] {
        Self::builtin_all()
    }

    pub fn builtin_all() -> &'static [DatabaseType] {
        &[
            DatabaseType::MySQL,
            DatabaseType::PostgreSQL,
            DatabaseType::SQLite,
            DatabaseType::DuckDB,
            DatabaseType::MSSQL,
            DatabaseType::Oracle,
            DatabaseType::ClickHouse,
            DatabaseType::TDengine,
        ]
    }

    pub fn external(driver_id: impl Into<String>) -> Self {
        Self::External {
            driver_id: driver_id.into(),
        }
    }

    pub fn is_external(&self) -> bool {
        matches!(self, Self::External { .. })
    }

    pub fn external_driver_id(&self) -> Option<&str> {
        match self {
            Self::External { driver_id } => Some(driver_id),
            // TDengine 自 v0.16 起由 tdengine IPC 驱动扩展提供,统一走外部驱动路径
            // (连接表单/打开守卫/树菜单/IPC 协议均据此路由到驱动扩展)
            Self::TDengine => Some("tdengine"),
            // ClickHouse 同样改由 clickhouse IPC 驱动扩展提供,历史内置连接照此路由
            Self::ClickHouse => Some("clickhouse"),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            DatabaseType::MySQL => "MySQL",
            DatabaseType::PostgreSQL => "PostgreSQL",
            DatabaseType::SQLite => "SQLite",
            DatabaseType::DuckDB => "DuckDB",
            DatabaseType::MSSQL => "MSSQL",
            DatabaseType::Oracle => "Oracle",
            DatabaseType::ClickHouse => "ClickHouse",
            DatabaseType::TDengine => "TDengine",
            DatabaseType::External { .. } => "External",
        }
    }

    pub fn storage_key(&self) -> String {
        match self {
            DatabaseType::External { driver_id } => format!("External:{driver_id}"),
            _ => self.as_str().to_string(),
        }
    }

    pub fn path_key(&self) -> String {
        self.storage_key()
            .replace([':', '/', '\\', '<', '>', '|', '?', '*', '.'], "_")
    }

    pub fn from_storage_key(s: &str) -> Option<Self> {
        if let Some(driver_id) = s.strip_prefix("External:") {
            if driver_id.is_empty() {
                return None;
            }
            return Some(DatabaseType::external(driver_id));
        }
        Self::from_str(s)
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "MySQL" => Some(DatabaseType::MySQL),
            "PostgreSQL" => Some(DatabaseType::PostgreSQL),
            "SQLite" => Some(DatabaseType::SQLite),
            "DuckDB" => Some(DatabaseType::DuckDB),
            "MSSQL" => Some(DatabaseType::MSSQL),
            "Oracle" => Some(DatabaseType::Oracle),
            "ClickHouse" => Some(DatabaseType::ClickHouse),
            "TDengine" => Some(DatabaseType::TDengine),
            _ => None,
        }
    }

    #[cfg(feature = "desktop")]
    pub fn as_icon(&self) -> Icon {
        match self {
            DatabaseType::MySQL => IconName::MySQLColor.color().with_size(Large),
            DatabaseType::PostgreSQL => IconName::PostgreSQLColor.color().with_size(Large),
            DatabaseType::SQLite => IconName::SQLiteColor.color().with_size(Large),
            DatabaseType::DuckDB => IconName::DuckDB.color().with_size(Large),
            DatabaseType::MSSQL => IconName::MSSQLColor.color().with_size(Large),
            DatabaseType::Oracle => IconName::OracleColor.color().with_size(Large),
            DatabaseType::ClickHouse => IconName::ClickHouseColor.color().with_size(Large),
            DatabaseType::TDengine => Icon::default()
                .path(NAVOP_TDENGINE_COLOR_ICON)
                .color()
                .with_size(Large),
            DatabaseType::External { .. } => IconName::Database.color().with_size(Large),
        }
    }
    #[cfg(feature = "desktop")]
    pub fn as_node_icon(&self) -> Icon {
        match self {
            DatabaseType::MySQL => IconName::MySQLLineColor.color().with_size(Large),
            DatabaseType::PostgreSQL => IconName::PostgreSQLLineColor.color().with_size(Large),
            DatabaseType::SQLite => IconName::SQLiteLineColor.color().with_size(Large),
            DatabaseType::DuckDB => IconName::DuckDB.color().with_size(Large),
            DatabaseType::MSSQL => IconName::MSSQLLineColor.color().with_size(Large),
            DatabaseType::Oracle => IconName::OracleLineColor.color().with_size(Large),
            DatabaseType::ClickHouse => IconName::ClickHouseLineColor.color().with_size(Large),
            DatabaseType::TDengine => Icon::default()
                .path(NAVOP_TDENGINE_LINE_COLOR_ICON)
                .color()
                .with_size(Large),
            DatabaseType::External { .. } => IconName::Database.color().with_size(Large),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredTerminalEncoding {
    #[default]
    Utf8,
    Gbk,
    Gb18030,
    Big5,
    ShiftJis,
    EucJp,
    EucKr,
    Windows1252,
}

impl StoredTerminalEncoding {
    pub const fn all() -> &'static [Self] {
        &[
            Self::Utf8,
            Self::Gbk,
            Self::Gb18030,
            Self::Big5,
            Self::ShiftJis,
            Self::EucJp,
            Self::EucKr,
            Self::Windows1252,
        ]
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Gbk => "GBK",
            Self::Gb18030 => "GB18030",
            Self::Big5 => "Big5",
            Self::ShiftJis => "Shift_JIS",
            Self::EucJp => "EUC-JP",
            Self::EucKr => "EUC-KR",
            Self::Windows1252 => "Windows-1252",
        }
    }

    fn is_utf8(value: &Self) -> bool {
        *value == Self::Utf8
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoredTerminalType {
    #[default]
    #[serde(rename = "xterm-256color")]
    Xterm256Color,
    #[serde(rename = "xterm")]
    Xterm,
}

impl StoredTerminalType {
    pub const fn all() -> &'static [Self] {
        &[Self::Xterm256Color, Self::Xterm]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xterm256Color => "xterm-256color",
            Self::Xterm => "xterm",
        }
    }

    pub const fn label(self) -> &'static str {
        self.as_str()
    }

    fn is_default(value: &Self) -> bool {
        *value == Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExpectSend {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expect: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub send: String,
}

impl TerminalExpectSend {
    pub fn is_empty(&self) -> bool {
        self.expect.is_empty() && self.send.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshAccountExpect {
    #[serde(default, skip_serializing_if = "TerminalExpectSend::is_empty")]
    pub username: TerminalExpectSend,
    #[serde(default, skip_serializing_if = "TerminalExpectSend::is_empty")]
    pub password: TerminalExpectSend,
    /// 会话内 `su` / `sudo` 密码提示的自动应答配置。
    #[serde(default, skip_serializing_if = "SshElevationExpect::is_empty")]
    pub elevation: SshElevationExpect,
}

impl SshAccountExpect {
    pub fn is_empty(&self) -> bool {
        self.username.is_empty() && self.password.is_empty() && self.elevation.is_empty()
    }
}

/// SSH 会话内提权（`su` / `sudo`）密码提示的自动应答配置。
///
/// 与 [`SshAccountExpect`] 的登录期望不同，提权提示会在会话中反复出现，
/// 因此这里只保留「是否自动应答」和可选的提权密码，判定交给终端后端。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshElevationExpect {
    /// 是否自动应答会话内的 `su` / `sudo` 密码提示。
    ///
    /// 默认关闭：`None` 与 `Some(false)` 都按关闭处理，只有用户在 SSH 表单里
    /// 手动勾选（落库为 `Some(true)`）才会自动填入，避免把密码交给远端伪造的提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fill: Option<bool>,
    /// 提权密码；为空时使用本次连接的登录密码。
    ///
    /// `su root` 要求输入 root 的密码，常与登录用户密码不同，因此单独保留一个字段。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl SshElevationExpect {
    pub fn is_empty(&self) -> bool {
        self.auto_fill.is_none() && self.password.is_empty()
    }

    /// 解析本次连接的生效配置：返回「是否自动应答」与「实际使用的密码」。
    ///
    /// 自动应答默认关闭，只有显式开启（`auto_fill == Some(true)`）才生效。
    /// `login_password` 仅是提权密码为空时的取值来源，不再影响开关。
    pub fn resolve(&self, login_password: Option<&str>) -> (bool, Option<String>) {
        let password = if self.password.is_empty() {
            login_password.map(str::to_string)
        } else {
            Some(self.password.clone())
        };
        let enabled = self.auto_fill.unwrap_or(false);
        (enabled && password.is_some(), password)
    }
}

/// 独立的 SFTP 账户凭据（可选）。
///
/// 配置后，SFTP 传输与远程文件编辑使用该账户连接远端，
/// SSH 终端仍使用主账户；未配置时 SFTP 与 SSH 共用主账户凭据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpAccount {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshParams {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_method: SshAuthMethod,
    /// 独立的 SFTP 账户（可选）；`None` 表示 SFTP 复用主账户。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sftp_account: Option<SftpAccount>,
    /// SFTP 面板连接成功后进入的初始目录；`None` 表示使用服务器登录目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sftp_default_directory: Option<String>,
    /// Optional field-level reference to the local credential vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    /// 不持久化用户名，每次建立连接前由用户输入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_username: Option<bool>,
    /// 不持久化密码，每次建立连接前由用户输入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_password: Option<bool>,
    /// 是否允许服务端发起 keyboard-interactive（常用于 OTP/2FA）认证。
    ///
    /// 旧连接没有该字段时保持历史行为：允许 keyboard-interactive。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyboard_interactive: Option<bool>,
    /// 主机的一次性验证码（TOTP）密钥。
    ///
    /// 配置后 keyboard-interactive 认证中 `Verification code:` 这类提示由客户端
    /// 本地生成验证码自动应答，不再弹输入框；`None` 表示该主机不需要 OTP。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otp: Option<OtpSecret>,
    /// SSH 终端文本编码；旧连接缺少此字段时保持 UTF-8。
    #[serde(default, skip_serializing_if = "StoredTerminalEncoding::is_utf8")]
    pub terminal_encoding: StoredTerminalEncoding,
    /// SSH PTY 终端类型；旧连接缺少此字段时保持 xterm-256color。
    #[serde(default, skip_serializing_if = "StoredTerminalType::is_default")]
    pub terminal_type: StoredTerminalType,
    /// SSH shell/channel 打开后，根据设备 CLI 输出自动应答用户名和密码提示。
    #[serde(default, skip_serializing_if = "SshAccountExpect::is_empty")]
    pub account_expect: SshAccountExpect,
    /// 连接超时（秒）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_timeout: Option<u64>,
    /// 心跳间隔（秒）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keepalive_interval: Option<u64>,
    /// 最大心跳失败次数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keepalive_max: Option<usize>,
    /// 默认工作目录
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_directory: Option<String>,
    /// 初始化脚本
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init_script: Option<String>,
    /// 关闭 shell integration 注入(走裸 request_shell,牺牲 prompt hook / 命令记录)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_shell_integration: Option<bool>,
    /// 启用 X11 转发（需要本机有可用 X server，如 macOS 的 XQuartz）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x11_forwarding: Option<bool>,
    /// 为旧版 SSH 服务器启用兼容算法；默认关闭
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_legacy_algorithms: Option<bool>,
    /// 启用 ForwardAgent：将本地 ssh-agent 转发给远端服务器，
    /// 并把选中的 keychain 私钥加入本地 ssh-agent。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_agent: Option<bool>,
    /// 每个终端标签使用独立 SSH 连接，不在标签之间共享底层 transport。
    ///
    /// 堡垒机（登录后由服务端菜单选择资产）把登录与资产绑定记在连接上：
    /// 共享连接时新标签只是同一连接上的新 channel，菜单只剩上一次选中的
    /// 资产（issue #717）。`None` 表示保持历史行为——同配置标签共享一条连
    /// 接以复用认证。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolate_session: Option<bool>,
    /// 要加入本地 ssh-agent 并转发的私钥（仅存在于运行时解析副本中）。
    ///
    /// 与 `auth_method` 无关：即使本连接用密码认证，只要引用的 keychain
    /// 凭据带私钥且标记了「转发到 agent」，resolver 就会在这里回填明文
    /// 私钥，供 ForwardAgent 使用。调用方必须不将其持久化到磁盘。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_forward_key: Option<SshAgentForwardKey>,
    /// 跳板机配置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jump_server: Option<JumpServerConfig>,
    /// 停用保留的跳板机配置：启用/停用只是切换 `jump_server`，已填信息保存在这里以便恢复。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_jump_server: Option<JumpServerConfig>,
    /// 代理配置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,
    /// OpenSSH 风格的 ProxyCommand（issue #540）。
    ///
    /// `%h`/`%p` 会替换成目标主机与端口；命令的 stdin/stdout 作为 SSH 传输层。
    /// 与跳板机、代理互斥，同时存在时优先使用本字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_command: Option<String>,
    /// 远端操作系统 ID（测试连接时从 /etc/os-release 探测，用于连接图标展示）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_id: Option<String>,
    /// 手动指定的连接图标 ID（None = 按探测到的 os_id 自动选择）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 本机自定义连接图标的绝对路径（优先于内置图标）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_file_path: Option<String>,
    /// 远程文件面板配置（协议选择 + FTP 参数）；旧配置缺失时默认使用 SFTP。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_file: Option<RemoteFileParams>,
}

impl SshParams {
    pub fn prompts_for_username(&self) -> bool {
        self.prompt_username.unwrap_or(false)
    }

    pub fn prompts_for_password(&self) -> bool {
        self.prompt_password.unwrap_or(false)
    }

    pub fn keyboard_interactive_enabled(&self) -> bool {
        self.keyboard_interactive.unwrap_or(true)
    }

    /// 是否禁止与其他终端标签共享底层 SSH 连接。
    pub fn isolate_session_enabled(&self) -> bool {
        self.isolate_session.unwrap_or(false)
    }

    /// 清除只应存在于当前连接尝试中的凭据，返回可安全持久化的参数。
    pub fn sanitize_for_storage(&mut self) {
        if self.prompts_for_username() {
            self.username.clear();
        }
        if self.prompts_for_password()
            && let SshAuthMethod::Password { password } = &mut self.auth_method
        {
            password.clear();
        }
        // 嵌套 FTP 参数的临时凭据同样不能持久化：
        // 当 FTP 配置了"连接时提示输入"时，已输入的用户名/密码必须清除。
        if let Some(ftp) = self
            .remote_file
            .as_mut()
            .and_then(|remote| remote.ftp.as_mut())
        {
            if ftp.prompts_for_username() {
                ftp.username.clear();
            }
            if ftp.prompts_for_password() {
                ftp.password.clear();
            }
        }
    }

    /// 选择连接图标：手动指定优先，其次按探测到的操作系统 ID，未识别时默认 Linux 企鹅。
    #[cfg(feature = "desktop")]
    pub fn os_icon(&self) -> IconName {
        ssh_os_icon(self.icon.as_deref().or(self.os_id.as_deref()))
    }

    /// 远程文件面板使用的协议；旧配置缺失时默认 SFTP。
    pub fn remote_file_protocol(&self) -> RemoteFileProtocol {
        self.remote_file
            .as_ref()
            .map(|params| params.protocol)
            .unwrap_or_default()
    }

    /// FTP 模式下的 FTP 参数；协议为 SFTP 或配置缺失时为 `None`。
    pub fn ftp_params(&self) -> Option<&FtpParams> {
        self.remote_file.as_ref()?.ftp.as_ref()
    }
}

/// SSH 连接可选的图标 ID 列表（"linux" 为默认企鹅）。
pub const SSH_ICON_IDS: &[&str] = &[
    "linux",
    "ubuntu",
    "debian",
    "redhat",
    "centos",
    "rocky",
    "fedora",
    "almalinux",
    "alpine",
    "arch",
    "opensuse",
    "kali",
    "amzn",
    "alinux",
    "openeuler",
    "freebsd",
    "cisco",
    "juniper",
    "huawei",
    "h3c",
    "hpe",
    "mikrotik",
    "fortinet",
    "paloalto",
    "zyxel",
    "macos",
    "windows",
    "docker",
];

/// 根据图标 ID（通常为 /etc/os-release 的 ID 或手动选择值）选择 SSH 连接图标，
/// 未识别时默认 Linux 企鹅。
#[cfg(feature = "desktop")]
pub fn ssh_os_icon(os_id: Option<&str>) -> IconName {
    match os_id {
        Some("ubuntu") => IconName::UbuntuColor,
        Some("debian") => IconName::DebianColor,
        Some("centos") => IconName::CentosColor,
        Some("rocky") => IconName::RockyColor,
        Some("fedora") => IconName::FedoraColor,
        Some("almalinux") => IconName::AlmalinuxColor,
        Some("alpine") => IconName::AlpineColor,
        Some("arch" | "archarm" | "manjaro") => IconName::ArchColor,
        Some("rhel" | "redhat" | "ol") => IconName::RedhatColor,
        Some("opensuse" | "opensuse-leap" | "opensuse-tumbleweed" | "sles" | "suse") => {
            IconName::OpensuseColor
        }
        Some("kali") => IconName::KaliColor,
        Some("amzn") => IconName::AmazonColor,
        Some("alinux") => IconName::AlinuxColor,
        Some("openeuler") => IconName::OpenEulerColor,
        Some("freebsd") => IconName::FreebsdColor,
        Some("cisco" | "ios" | "ios-xe") => IconName::CiscoColor,
        Some("juniper" | "junos") => IconName::JuniperColor,
        Some("huawei" | "vrp") => IconName::HuaweiColor,
        Some("h3c" | "comware") => IconName::H3cColor,
        Some("hpe") => IconName::HpeColor,
        Some("mikrotik" | "routeros") => IconName::MikrotikColor,
        Some("fortinet" | "fortios") => IconName::FortinetColor,
        Some("paloalto" | "palo-alto" | "panos") => IconName::PaloaltoColor,
        Some("zyxel") => IconName::ZyxelColor,
        Some("macos" | "darwin") => IconName::MacosColor,
        Some("windows") => IconName::WindowsColor,
        Some("docker") => IconName::DockerColor,
        _ => IconName::LinuxPenguinColor,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteDesktopProtocol {
    Rdp,
    Vnc,
}

impl RemoteDesktopProtocol {
    pub fn connection_type(self) -> ConnectionType {
        match self {
            Self::Rdp => ConnectionType::Rdp,
            Self::Vnc => ConnectionType::Vnc,
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Rdp => 3389,
            Self::Vnc => 5900,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rdp => "RDP",
            Self::Vnc => "VNC",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteDesktopBackendPreference {
    Auto,
    WindowsNative,
    #[default]
    Canvas,
}

impl RemoteDesktopBackendPreference {
    fn is_canvas(value: &Self) -> bool {
        *value == Self::Canvas
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteDesktopParams {
    pub protocol: RemoteDesktopProtocol,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    pub domain: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub audio_playback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,
    #[serde(
        default,
        skip_serializing_if = "RemoteDesktopBackendPreference::is_canvas"
    )]
    pub backend_preference: RemoteDesktopBackendPreference,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rdp: Option<RdpSettings>,
}

impl RemoteDesktopParams {
    pub fn effective_rdp_settings(&self) -> RdpSettings {
        self.rdp
            .clone()
            .unwrap_or_else(|| RdpSettings::from_legacy_audio_playback(self.audio_playback))
    }
}

/// 跳板机工作模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum JumpMode {
    /// 现有语义：在跳板机上开 direct-tcpip 通道连目标（ProxyJump 式）。
    #[default]
    ProxyJump,
    /// 直连型堡垒机：目标会话就是堡垒机会话，用户名按预设格式渲染
    /// （JumpServer 的 `{user}#{account}#{asset}`），不开端口转发通道。
    BastionDirect,
}

/// 堡垒机用户名格式预设
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BastionUserFormat {
    /// JumpServer：`{user}#{account}#{asset}`
    #[default]
    JumpServer,
    /// H3C SecPath 运维审计：`{user}/{asset}/{account}`（资产按地址填写）
    H3cSecPath,
}

/// 堡垒机直连目标（`JumpMode::BastionDirect` 时生效）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BastionTarget {
    /// 资产 IP / 名称 / UUID（JumpServer 支持资产 UUID）
    pub asset: String,
    /// 资产账号（如 root）
    pub account: String,
    /// 用户名格式预设
    pub user_format: BastionUserFormat,
}

/// 跳板机配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JumpServerConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_method: SshAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    /// 工作模式。存量数据无此字段，反序列化缺省为 ProxyJump。
    #[serde(default, skip_serializing_if = "is_default_jump_mode")]
    pub mode: JumpMode,
    /// 堡垒机直连目标。仅 `JumpMode::BastionDirect` 时有意义。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bastion: Option<BastionTarget>,
}

/// `mode` 为缺省值（ProxyJump）时序列化省略，保证旧数据可读、diff 干净。
fn is_default_jump_mode(mode: &JumpMode) -> bool {
    matches!(mode, JumpMode::ProxyJump)
}

impl JumpServerConfig {
    /// 渲染堡垒机直连登录用户名。
    ///
    /// 仅 `JumpMode::BastionDirect` 且已配置 `bastion` 时返回 `Some`；
    /// ProxyJump 或漏配目标时返回 `None`，由调用方沿用普通用户名。
    pub fn bastion_login_username(&self) -> Option<String> {
        let bastion = self.bastion.as_ref()?;
        match bastion.user_format {
            BastionUserFormat::JumpServer => Some(format!(
                "{}#{}#{}",
                self.username, bastion.account, bastion.asset
            )),
            BastionUserFormat::H3cSecPath => Some(format!(
                "{}/{}/{}",
                self.username, bastion.asset, bastion.account
            )),
        }
    }
}

/// 代理类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyType {
    Socks5,
    Http,
}

/// 代理配置
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub proxy_type: ProxyType,
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProxyConfig")
            .field("proxy_type", &self.proxy_type)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("credential_reference", &self.credential_reference)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub enum SshAuthMethod {
    Password {
        password: String,
    },
    PrivateKey {
        key_path: String,
        passphrase: Option<String>,
    },
    PrivateKeyContent {
        private_key: String,
        passphrase: Option<String>,
    },
    Agent {
        /// 本地 SSH agent 端点；`None` 沿用 `SSH_AUTH_SOCK` / 系统默认管道。
        endpoint: Option<String>,
    },
    Pageant,
    AutoPublicKey,
    /// 服务端允许无认证登录（RFC 4252 `none`）。
    None,
    /// 多因素认证：服务器要求依次通过多个因素（例如 `AuthenticationMethods password,publickey`）。
    ///
    /// 列表只声明「客户端持有哪些因素」，实际提交顺序由服务器返回的
    /// `remaining_methods` 决定。界面上的「密码 + 密钥」组合写入本变体。
    Chain(Vec<SshAuthMethod>),
}

#[derive(Serialize)]
enum SshAuthMethodOutputRef<'a> {
    Password {
        password: &'a str,
    },
    PrivateKey {
        key_path: &'a str,
        passphrase: &'a Option<String>,
    },
    PrivateKeyContent {
        private_key: &'a str,
        passphrase: &'a Option<String>,
    },
    Agent,
    Pageant,
    AutoPublicKey,
    None,
    Chain(&'a [SshAuthMethod]),
    #[serde(rename = "Agent")]
    ConfiguredAgent {
        endpoint: &'a str,
    },
}

impl<'a> From<&'a SshAuthMethod> for SshAuthMethodOutputRef<'a> {
    fn from(auth: &'a SshAuthMethod) -> Self {
        match auth {
            SshAuthMethod::Password { password } => Self::Password { password },
            SshAuthMethod::PrivateKey {
                key_path,
                passphrase,
            } => Self::PrivateKey {
                key_path,
                passphrase,
            },
            SshAuthMethod::PrivateKeyContent {
                private_key,
                passphrase,
            } => Self::PrivateKeyContent {
                private_key,
                passphrase,
            },
            SshAuthMethod::Agent { endpoint: None } => Self::Agent,
            SshAuthMethod::Agent {
                endpoint: Some(endpoint),
            } => Self::ConfiguredAgent { endpoint },
            SshAuthMethod::Pageant => Self::Pageant,
            SshAuthMethod::AutoPublicKey => Self::AutoPublicKey,
            SshAuthMethod::None => Self::None,
            SshAuthMethod::Chain(steps) => Self::Chain(steps),
        }
    }
}

impl Serialize for SshAuthMethod {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        SshAuthMethodOutputRef::from(self).serialize(serializer)
    }
}

#[derive(Deserialize)]
enum ConfiguredSshAuthMethod {
    Agent {
        #[serde(default)]
        endpoint: Option<String>,
    },
}

#[derive(Deserialize)]
enum LegacySshAuthMethod {
    Password {
        password: String,
    },
    PrivateKey {
        key_path: String,
        passphrase: Option<String>,
    },
    PrivateKeyContent {
        private_key: String,
        passphrase: Option<String>,
    },
    Agent,
    Pageant,
    AutoPublicKey,
    None,
    Chain(Vec<SshAuthMethod>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CompatibleSshAuthMethod {
    Configured(ConfiguredSshAuthMethod),
    Legacy(LegacySshAuthMethod),
}

impl From<LegacySshAuthMethod> for SshAuthMethod {
    fn from(auth: LegacySshAuthMethod) -> Self {
        match auth {
            LegacySshAuthMethod::Password { password } => Self::Password { password },
            LegacySshAuthMethod::PrivateKey {
                key_path,
                passphrase,
            } => Self::PrivateKey {
                key_path,
                passphrase,
            },
            LegacySshAuthMethod::PrivateKeyContent {
                private_key,
                passphrase,
            } => Self::PrivateKeyContent {
                private_key,
                passphrase,
            },
            LegacySshAuthMethod::Agent => Self::Agent { endpoint: None },
            LegacySshAuthMethod::Pageant => Self::Pageant,
            LegacySshAuthMethod::AutoPublicKey => Self::AutoPublicKey,
            LegacySshAuthMethod::None => Self::None,
            LegacySshAuthMethod::Chain(steps) => Self::Chain(steps),
        }
    }
}

impl<'de> Deserialize<'de> for SshAuthMethod {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match CompatibleSshAuthMethod::deserialize(deserializer)? {
            CompatibleSshAuthMethod::Configured(ConfiguredSshAuthMethod::Agent { endpoint }) => {
                Ok(Self::Agent { endpoint })
            }
            CompatibleSshAuthMethod::Legacy(auth) => Ok(auth.into()),
        }
    }
}

impl SshAuthMethod {
    pub fn agent_endpoint(&self) -> Option<&str> {
        match self {
            SshAuthMethod::Agent { endpoint } => endpoint.as_deref(),
            SshAuthMethod::Chain(steps) => steps.iter().find_map(SshAuthMethod::agent_endpoint),
            _ => None,
        }
    }

    /// 该认证方式是否包含密码因素。
    pub fn contains_password(&self) -> bool {
        match self {
            SshAuthMethod::Password { .. } => true,
            SshAuthMethod::Chain(steps) => steps.iter().any(SshAuthMethod::contains_password),
            _ => false,
        }
    }

    /// 该认证方式是否包含私钥因素。
    pub fn contains_private_key(&self) -> bool {
        match self {
            SshAuthMethod::PrivateKey { .. } | SshAuthMethod::PrivateKeyContent { .. } => true,
            SshAuthMethod::Chain(steps) => steps.iter().any(SshAuthMethod::contains_private_key),
            _ => false,
        }
    }
}

/// 认证方式在隧道配置里的扁平表示（`auth_type` + 各凭据字段）。
struct TunnelAuthFields {
    auth_type: &'static str,
    agent_endpoint: Option<String>,
    password: Option<String>,
    private_key_path: Option<String>,
    private_key_content: Option<String>,
    passphrase: Option<String>,
}

/// 把认证方式摊平成隧道配置字段。
///
/// 组合认证（密码 + 密钥）写成 `password_and_private_key`，密码与私钥字段同时填充；
/// 运行时由 SSH 层按服务器下发的 `remaining_methods` 依次提交两个因素。
fn tunnel_auth_fields(auth: &SshAuthMethod) -> TunnelAuthFields {
    fn empty(auth_type: &'static str) -> TunnelAuthFields {
        TunnelAuthFields {
            auth_type,
            agent_endpoint: None,
            password: None,
            private_key_path: None,
            private_key_content: None,
            passphrase: None,
        }
    }

    match auth {
        SshAuthMethod::Password { password } => TunnelAuthFields {
            password: Some(password.clone()),
            ..empty("password")
        },
        SshAuthMethod::PrivateKey {
            key_path,
            passphrase,
        } => TunnelAuthFields {
            private_key_path: Some(key_path.clone()),
            passphrase: passphrase.clone(),
            ..empty("private_key")
        },
        SshAuthMethod::PrivateKeyContent {
            private_key,
            passphrase,
        } => TunnelAuthFields {
            private_key_content: Some(private_key.clone()),
            passphrase: passphrase.clone(),
            ..empty("private_key_content")
        },
        SshAuthMethod::Agent { endpoint } => TunnelAuthFields {
            agent_endpoint: endpoint.clone(),
            ..empty("agent")
        },
        SshAuthMethod::Pageant => empty("pageant"),
        SshAuthMethod::AutoPublicKey => empty("auto_publickey"),
        SshAuthMethod::None => empty("none"),
        SshAuthMethod::Chain(steps) => {
            let mut fields = empty("password_and_private_key");
            for step in steps {
                let step_fields = tunnel_auth_fields(step);
                fields.agent_endpoint = fields.agent_endpoint.or(step_fields.agent_endpoint);
                fields.password = fields.password.or(step_fields.password);
                fields.private_key_path = fields.private_key_path.or(step_fields.private_key_path);
                fields.private_key_content = fields
                    .private_key_content
                    .or(step_fields.private_key_content);
                fields.passphrase = fields.passphrase.or(step_fields.passphrase);
            }
            // 只带一个因素的链退化成对应的单因素表示，避免存储层出现空头组合。
            if fields.password.is_none() {
                fields.auth_type = if fields.private_key_content.is_some() {
                    "private_key_content"
                } else {
                    "private_key"
                };
            } else if fields.private_key_path.is_none() && fields.private_key_content.is_none() {
                fields.auth_type = "password";
            }
            fields
        }
    }
}

/// 把引用 SSH 连接的 jump/proxy 继承进隧道配置（T1 隧道继承）。
///
/// 历史 bug：`apply_referenced_ssh_tunnel` 只回填 host/port/username/auth/timeout，
/// 引用带跳板机的 SSH 连接时跳板被静默丢弃，隧道直连内网地址导致连接失败。
/// 统一在各 `apply_referenced_ssh_tunnel` 末尾调用本函数，隧道随引用连接走跳板。
pub fn inherit_tunnel_jump_and_proxy(tunnel: &mut SshTunnelConfig, ssh_params: &SshParams) {
    if tunnel.jump.is_none() {
        tunnel.jump = ssh_params
            .jump_server
            .as_ref()
            .map(tunnel_jump_from_storage);
    }
    if tunnel.proxy.is_none() {
        tunnel.proxy = ssh_params.proxy.as_ref().map(tunnel_proxy_from_storage);
    }
}

/// 存储 `JumpServerConfig` → 隧道 `TunnelJumpConfig`（已解析凭据子集）。
fn tunnel_jump_from_storage(jump: &JumpServerConfig) -> connection_tunnel::TunnelJumpConfig {
    let fields = tunnel_auth_fields(&jump.auth_method);
    connection_tunnel::TunnelJumpConfig {
        host: jump.host.clone(),
        port: jump.port,
        username: jump.username.clone(),
        auth_type: fields.auth_type.to_string(),
        agent_endpoint: fields.agent_endpoint,
        password: fields.password,
        private_key_path: fields.private_key_path,
        private_key_content: fields.private_key_content,
        private_key_passphrase: fields.passphrase,
        mode: match jump.mode {
            JumpMode::ProxyJump => connection_tunnel::TunnelJumpMode::ProxyJump,
            JumpMode::BastionDirect => connection_tunnel::TunnelJumpMode::BastionDirect,
        },
        bastion_asset: jump.bastion.as_ref().map(|target| target.asset.clone()),
        bastion_account: jump.bastion.as_ref().map(|target| target.account.clone()),
        bastion_user_format: jump
            .bastion
            .as_ref()
            .map(|target| match target.user_format {
                BastionUserFormat::JumpServer => {
                    connection_tunnel::TunnelBastionUserFormat::JumpServer
                }
                BastionUserFormat::H3cSecPath => {
                    connection_tunnel::TunnelBastionUserFormat::H3cSecPath
                }
            })
            .unwrap_or_default(),
    }
}

/// 存储 `ProxyConfig` → 隧道 `TunnelProxyConfig`。
fn tunnel_proxy_from_storage(proxy: &ProxyConfig) -> connection_tunnel::TunnelProxyConfig {
    connection_tunnel::TunnelProxyConfig {
        proxy_type: match proxy.proxy_type {
            ProxyType::Socks5 => "socks5".to_string(),
            ProxyType::Http => "http".to_string(),
        },
        host: proxy.host.clone(),
        port: proxy.port,
        username: proxy.username.clone(),
        password: proxy.password.clone(),
    }
}

/// 需要加入本地 ssh-agent 并通过 ForwardAgent 转发的私钥。
///
/// 独立于 [`SshAuthMethod`]：这把密钥不用于本连接自身的认证，只是被加入
/// 本地 agent，随后转发给远端（如跳板机）供其向更内层主机认证。仅出现在
/// `resolve_ssh` 返回的运行时解析副本中，不应被持久化到磁盘。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshAgentForwardKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
}

/// Redis 连接模式
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RedisMode {
    /// 单机模式
    #[default]
    Standalone,
    /// 哨兵模式
    Sentinel,
    /// 集群模式
    Cluster,
}

/// Redis 哨兵配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedisSentinelConfig {
    /// 主节点名称
    pub master_name: String,
    /// 哨兵节点列表（host:port）
    pub sentinels: Vec<String>,
    /// 哨兵密码
    pub sentinel_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
}

/// Redis 集群节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedisClusterConfig {
    /// 集群节点列表（host:port）
    pub nodes: Vec<String>,
}

pub type RedisSshTunnelConfig = SshTunnelConfig;
pub type MongoSshTunnelConfig = SshTunnelConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedisParams {
    pub host: String,
    pub port: u16,
    pub password: Option<String>,
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    pub db_index: u8,
    /// 连接模式
    #[serde(default)]
    pub mode: RedisMode,
    /// 是否启用 TLS
    #[serde(default)]
    pub use_tls: bool,
    /// 连接超时（秒）
    #[serde(default)]
    pub connect_timeout: Option<u64>,
    /// 哨兵配置
    #[serde(default)]
    pub sentinel: Option<RedisSentinelConfig>,
    /// 集群配置
    #[serde(default)]
    pub cluster: Option<RedisClusterConfig>,
    /// SSH 隧道配置
    #[serde(default)]
    pub ssh_tunnel: Option<RedisSshTunnelConfig>,
}

impl RedisParams {
    pub fn apply_referenced_ssh_tunnel(
        &mut self,
        ssh_connection: &StoredConnection,
    ) -> Result<(), serde_json::Error> {
        let Some(tunnel) = self.ssh_tunnel.as_mut() else {
            return Ok(());
        };
        let Some(ssh_connection_id) = tunnel.connection_id else {
            return Ok(());
        };
        if ssh_connection.id != Some(ssh_connection_id) {
            return Ok(());
        }
        if ssh_connection.connection_type != ConnectionType::SshSftp {
            return Ok(());
        }

        let ssh_params = ssh_connection.to_ssh_params()?;
        inherit_tunnel_jump_and_proxy(tunnel, &ssh_params);
        tunnel.host = ssh_params.host;
        tunnel.port = ssh_params.port;
        tunnel.username = ssh_params.username;
        tunnel.timeout = ssh_params.connect_timeout;
        tunnel.target_host.get_or_insert_with(|| self.host.clone());
        tunnel.target_port.get_or_insert(self.port);

        let auth_fields = tunnel_auth_fields(&ssh_params.auth_method);
        tunnel.auth_type = auth_fields.auth_type.to_string();
        tunnel.agent_endpoint = auth_fields.agent_endpoint;
        tunnel.password = auth_fields.password;
        tunnel.private_key_path = auth_fields.private_key_path;
        tunnel.private_key_content = auth_fields.private_key_content;
        tunnel.private_key_passphrase = auth_fields.passphrase;

        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MongoDriverVariant {
    Modern,
    Legacy,
    Legacy32,
}

impl Default for MongoDriverVariant {
    fn default() -> Self {
        Self::Modern
    }
}

impl MongoDriverVariant {
    pub fn driver_id(&self) -> &'static str {
        match self {
            Self::Modern => "mongodb-modern",
            Self::Legacy => "mongodb-legacy",
            Self::Legacy32 => "mongodb-legacy-3-2",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MongoDBParams {
    #[serde(default)]
    pub driver_variant: MongoDriverVariant,
    #[serde(default)]
    pub connection_string: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    #[serde(default)]
    pub auth_source: Option<String>,
    #[serde(default)]
    pub replica_set: Option<String>,
    #[serde(default)]
    pub read_preference: Option<String>,
    #[serde(default)]
    pub use_srv_record: bool,
    #[serde(default)]
    pub direct_connection: bool,
    #[serde(default)]
    pub use_tls: bool,
    #[serde(default)]
    pub connect_timeout_seconds: Option<u64>,
    #[serde(default)]
    pub application_name: Option<String>,
    #[serde(default)]
    pub ssh_tunnel: Option<MongoSshTunnelConfig>,
}

impl MongoDBParams {
    pub fn apply_referenced_ssh_tunnel(
        &mut self,
        ssh_connection: &StoredConnection,
    ) -> Result<(), serde_json::Error> {
        let Some(tunnel) = self.ssh_tunnel.as_mut() else {
            return Ok(());
        };
        let Some(ssh_connection_id) = tunnel.connection_id else {
            return Ok(());
        };
        if ssh_connection.id != Some(ssh_connection_id) {
            return Ok(());
        }
        if ssh_connection.connection_type != ConnectionType::SshSftp {
            return Ok(());
        }

        let ssh_params = ssh_connection.to_ssh_params()?;
        inherit_tunnel_jump_and_proxy(tunnel, &ssh_params);
        tunnel.host = ssh_params.host;
        tunnel.port = ssh_params.port;
        tunnel.username = ssh_params.username;
        tunnel.timeout = ssh_params.connect_timeout;
        tunnel.target_host.get_or_insert_with(|| self.host.clone());
        tunnel.target_port.get_or_insert(self.port.unwrap_or(27017));

        let auth_fields = tunnel_auth_fields(&ssh_params.auth_method);
        tunnel.auth_type = auth_fields.auth_type.to_string();
        tunnel.agent_endpoint = auth_fields.agent_endpoint;
        tunnel.password = auth_fields.password;
        tunnel.private_key_path = auth_fields.private_key_path;
        tunnel.private_key_content = auth_fields.private_key_content;
        tunnel.private_key_passphrase = auth_fields.passphrase;

        Ok(())
    }
}

pub type MqttSshTunnelConfig = SshTunnelConfig;

/// MQTT 协议版本
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MqttVersion {
    /// MQTT 3.1.1
    #[default]
    V311,
    /// MQTT 5(rumqttc 暂不支持,预留)
    V5,
}

impl MqttVersion {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::V311 => "3.1.1",
            Self::V5 => "5.0",
        }
    }
}

/// MQTT 连接参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttParams {
    #[serde(default = "default_mqtt_host")]
    pub host: String,
    #[serde(default = "default_mqtt_port")]
    pub port: u16,
    /// 客户端 ID(空串表示连接时自动生成)
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    /// 是否启用 TLS(默认端口切换为 8883)
    #[serde(default)]
    pub use_tls: bool,
    /// 连接超时(秒)
    #[serde(default)]
    pub connect_timeout: Option<u64>,
    /// keep-alive 间隔(秒,默认 30)
    #[serde(default)]
    pub keep_alive: Option<u64>,
    /// MQTT 协议版本
    #[serde(default)]
    pub mqtt_version: MqttVersion,
    /// 清除会话
    #[serde(default = "default_true")]
    pub clean_session: bool,
    /// SSH 隧道配置
    #[serde(default)]
    pub ssh_tunnel: Option<MqttSshTunnelConfig>,
}

fn default_mqtt_host() -> String {
    "127.0.0.1".to_string()
}

fn default_mqtt_port() -> u16 {
    1883
}

fn default_true() -> bool {
    true
}

impl Default for MqttParams {
    fn default() -> Self {
        Self {
            host: default_mqtt_host(),
            port: default_mqtt_port(),
            client_id: String::new(),
            username: None,
            password: None,
            credential_reference: None,
            use_tls: false,
            connect_timeout: None,
            keep_alive: None,
            mqtt_version: MqttVersion::V311,
            clean_session: true,
            ssh_tunnel: None,
        }
    }
}

impl MqttParams {
    pub fn apply_referenced_ssh_tunnel(
        &mut self,
        ssh_connection: &StoredConnection,
    ) -> Result<(), serde_json::Error> {
        let Some(tunnel) = self.ssh_tunnel.as_mut() else {
            return Ok(());
        };
        let Some(ssh_connection_id) = tunnel.connection_id else {
            return Ok(());
        };
        if ssh_connection.id != Some(ssh_connection_id) {
            return Ok(());
        }
        if ssh_connection.connection_type != ConnectionType::SshSftp {
            return Ok(());
        }

        let ssh_params = ssh_connection.to_ssh_params()?;
        inherit_tunnel_jump_and_proxy(tunnel, &ssh_params);
        tunnel.host = ssh_params.host;
        tunnel.port = ssh_params.port;
        tunnel.username = ssh_params.username;
        tunnel.timeout = ssh_params.connect_timeout;
        tunnel.target_host.get_or_insert_with(|| self.host.clone());
        tunnel.target_port.get_or_insert(self.port);

        let auth_fields = tunnel_auth_fields(&ssh_params.auth_method);
        tunnel.auth_type = auth_fields.auth_type.to_string();
        tunnel.agent_endpoint = auth_fields.agent_endpoint;
        tunnel.password = auth_fields.password;
        tunnel.private_key_path = auth_fields.private_key_path;
        tunnel.private_key_content = auth_fields.private_key_content;
        tunnel.private_key_passphrase = auth_fields.passphrase;

        Ok(())
    }
}

/// MQTT 扩展标识(navop-extensions 子模块 com.navop.middleware.mqtt)
pub const MQTT_EXTENSION_ID: &str = "com.navop.middleware.mqtt";

/// 旧 MQTT 连接参数 → 扩展连接参数(com.navop.middleware.mqtt,贡献点 mqtt)。
///
/// 字段名与 navop-extensions 的 mqtt extension.json 的 contributes.connections
/// 表单声明一致;password 走 secrets。
/// 丢弃字段(扩展表单未提供):use_tls、connect_timeout、mqtt_version、clean_session。
fn mqtt_params_to_extension(params: MqttParams) -> Option<ExtensionConnectionParams> {
    let mut config = serde_json::Map::new();
    config.insert("host".into(), Value::String(params.host));
    config.insert("port".into(), Value::from(params.port));
    if let Some(username) = params.username.filter(|value| !value.is_empty()) {
        config.insert("username".into(), Value::String(username));
    }
    if !params.client_id.is_empty() {
        config.insert("client_id".into(), Value::String(params.client_id));
    }
    if let Some(keep_alive) = params.keep_alive {
        config.insert("keep_alive_secs".into(), Value::from(keep_alive));
    }
    if let Some(reference) = params.credential_reference {
        // 惰性保留:扩展路径不解析钥匙串引用,仅避免信息丢失
        if let Ok(value) = serde_json::to_value(reference) {
            config.insert("credential_reference".into(), value);
        }
    }
    insert_lazy_ssh_tunnel(&mut config, params.ssh_tunnel);

    let mut secrets = BTreeMap::new();
    if let Some(password) = params.password.filter(|value| !value.is_empty()) {
        // 历史 MqttParams.password 经 encrypt_json_passwords 加密(ENC: 前缀),
        // 与 Extension secrets 的解密路径格式一致,原样搬运即可。
        secrets.insert("password".to_string(), password);
    }
    ExtensionConnectionParams::new(MQTT_EXTENSION_ID, "mqtt", config, secrets).ok()
}

/// 把 SSH 隧道配置作为惰性字段保留进扩展 config。
///
/// 已知能力缺口:扩展连接当前不支持 SSH 隧道(connection_tunnel 无 Extension 分支),
/// provider 忽略该字段;隧道内的敏感字段先经幂等加密(已是 ENC: 密文则原样),
/// 避免明文随 config 落盘。
fn insert_lazy_ssh_tunnel(
    config: &mut serde_json::Map<String, Value>,
    tunnel: Option<SshTunnelConfig>,
) {
    let Some(mut tunnel) = tunnel else {
        return;
    };
    if let Some(password) = tunnel.password.take() {
        tunnel.password = Some(crypto::encrypt_password(&password));
    }
    if let Some(content) = tunnel.private_key_content.take() {
        tunnel.private_key_content = Some(crypto::encrypt_password(&content));
    }
    if let Some(passphrase) = tunnel.private_key_passphrase.take() {
        tunnel.private_key_passphrase = Some(crypto::encrypt_password(&passphrase));
    }
    if let Ok(value) = serde_json::to_value(tunnel) {
        config.insert("ssh_tunnel".into(), value);
    }
}

/// 串口校验位
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SerialParity {
    #[default]
    None,
    Odd,
    Even,
}

impl SerialParity {
    pub fn all() -> &'static [SerialParity] {
        &[SerialParity::None, SerialParity::Odd, SerialParity::Even]
    }

    pub fn label(&self) -> &'static str {
        match self {
            SerialParity::None => "None",
            SerialParity::Odd => "Odd",
            SerialParity::Even => "Even",
        }
    }
}

/// 串口流控
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SerialFlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

impl SerialFlowControl {
    pub fn all() -> &'static [SerialFlowControl] {
        &[
            SerialFlowControl::None,
            SerialFlowControl::Software,
            SerialFlowControl::Hardware,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            SerialFlowControl::None => "None",
            SerialFlowControl::Software => "XON/XOFF",
            SerialFlowControl::Hardware => "RTS/CTS",
        }
    }
}

/// 串口连接参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerialParams {
    /// 串口设备路径，如 /dev/ttyUSB0 或 COM1
    pub port_name: String,
    /// 波特率
    #[serde(default = "default_baud_rate")]
    pub baud_rate: u32,
    /// 数据位 (5/6/7/8)
    #[serde(default = "default_data_bits")]
    pub data_bits: u8,
    /// 停止位 (1/2)
    #[serde(default = "default_stop_bits")]
    pub stop_bits: u8,
    /// 校验位
    #[serde(default)]
    pub parity: SerialParity,
    /// 流控
    #[serde(default)]
    pub flow_control: SerialFlowControl,
}

fn default_baud_rate() -> u32 {
    115200
}

fn default_data_bits() -> u8 {
    8
}

fn default_stop_bits() -> u8 {
    1
}

impl Default for SerialParams {
    fn default() -> Self {
        Self {
            port_name: String::new(),
            baud_rate: 115200,
            data_bits: 8,
            stop_bits: 1,
            parity: SerialParity::None,
            flow_control: SerialFlowControl::None,
        }
    }
}

/// Telnet 登录脚本步骤：匹配到服务端输出后，自动发送配置的内容。
///
/// 对应 Xshell / SecureCRT 的 expect/send 登录脚本模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelnetLoginStep {
    /// 期望匹配的文本；支持 `\r`、`\n`、`\t`、`\xNN` 转义。
    pub expect: String,
    /// 匹配后发送的内容；支持与 `expect` 相同的转义，
    /// 且不以 `\r`/`\n` 结尾时自动补一个回车。
    #[serde(default)]
    pub send: String,
}

/// 按下退格键时发送给 Telnet 服务端的控制字符。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelnetBackspaceCode {
    /// BS（Backspace，0x08）。
    Backspace,
    /// DEL（Delete，0x7F），保持历史默认行为。
    #[default]
    Delete,
}

impl TelnetBackspaceCode {
    const ALL: [Self; 2] = [Self::Backspace, Self::Delete];

    pub const fn all() -> &'static [Self] {
        &Self::ALL
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Backspace => "BS (0x08)",
            Self::Delete => "DEL (0x7F)",
        }
    }

    fn is_default(value: &Self) -> bool {
        *value == Self::default()
    }
}

/// Telnet 连接参数
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelnetParams {
    /// 主机地址
    pub host: String,
    /// 端口（默认 23）
    #[serde(default = "default_telnet_port")]
    pub port: u16,
    /// Optional field-level reference to the local credential vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    /// 当前设备缺少引用的钥匙串时，仅本次连接提示输入用户名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_username: Option<bool>,
    /// 当前设备缺少引用的钥匙串时，仅本次连接提示输入密码。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_password: Option<bool>,
    /// 按下退格键时发送的控制字符；旧连接默认继续使用 DEL（0x7F）。
    #[serde(default, skip_serializing_if = "TelnetBackspaceCode::is_default")]
    pub backspace_code: TelnetBackspaceCode,
    /// 可选登录脚本；旧连接没有该字段时保持为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_script: Vec<TelnetLoginStep>,
}

impl TelnetParams {
    pub fn prompts_for_username(&self) -> bool {
        self.prompt_username.unwrap_or(false)
    }

    pub fn prompts_for_password(&self) -> bool {
        self.prompt_password.unwrap_or(false)
    }

    /// 返回登录脚本中仍需要由运行时凭据填充的字段。
    ///
    /// 只有 `send` 为空且 `expect` 能明确识别为用户名或密码提示时，
    /// 才会把该字段交给临时凭据输入框，避免把敏感信息发送到不明确的
    /// 自定义正则步骤中。
    pub fn login_credential_prompt_fields(&self) -> (bool, bool) {
        self.login_script
            .iter()
            .filter(|step| step.send.is_empty())
            .filter_map(|step| match telnet_expect_credential_kind(&step.expect) {
                Some(TelnetExpectCredentialKind::Username) => Some((true, false)),
                Some(TelnetExpectCredentialKind::Password) => Some((false, true)),
                None => None,
            })
            .fold(
                (false, false),
                |(username, password), (step_username, step_password)| {
                    (username || step_username, password || step_password)
                },
            )
    }

    /// 将临时用户名/密码填入 send 为空的对应 expect 步骤。
    ///
    /// 显式配置的 send 始终优先；无法明确识别为用户名或密码提示的步骤保持原样。
    pub fn apply_login_credentials(&mut self, username: Option<&str>, password: Option<&str>) {
        for step in &mut self.login_script {
            if !step.send.is_empty() {
                continue;
            }
            step.send = match telnet_expect_credential_kind(&step.expect) {
                Some(TelnetExpectCredentialKind::Username) => username
                    .filter(|value| !value.is_empty())
                    .unwrap_or_default(),
                Some(TelnetExpectCredentialKind::Password) => password
                    .filter(|value| !value.is_empty())
                    .unwrap_or_default(),
                None => "",
            }
            .to_string();
        }
    }
}

/// FTP 连接参数。
///
/// 支持显式 FTPS（FTP over TLS，AUTH TLS）；旧配置缺少字段时按默认值回落，
/// 与其他连接参数保持同一兼容策略。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FtpParams {
    /// 主机地址
    #[serde(default = "default_ftp_host")]
    pub host: String,
    /// 端口（FTP 默认 21）
    #[serde(default = "default_ftp_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// Optional field-level reference to the local credential vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    /// 当前设备缺少引用的钥匙串时，仅本次连接提示输入用户名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_username: Option<bool>,
    /// 当前设备缺少引用的钥匙串时，仅本次连接提示输入密码。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_password: Option<bool>,
    /// 被动模式（PASV/EPSV）；默认开启，主动模式在 NAT/防火墙后通常不可用。
    #[serde(default = "default_true")]
    pub passive_mode: bool,
    /// 显式 FTPS（AUTH TLS）；默认关闭即明文 FTP。
    #[serde(default)]
    pub use_tls: bool,
    /// 连接超时（秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout: Option<u64>,
}

fn default_ftp_host() -> String {
    "127.0.0.1".to_string()
}

fn default_ftp_port() -> u16 {
    21
}

impl FtpParams {
    pub fn prompts_for_username(&self) -> bool {
        self.prompt_username.unwrap_or(false)
    }

    pub fn prompts_for_password(&self) -> bool {
        self.prompt_password.unwrap_or(false)
    }

    /// 清除「连接时输入」的临时凭据，防止落库（与 SshParams 同一策略）。
    pub fn sanitize_for_storage(&mut self) {
        if self.prompts_for_username() {
            self.username = String::new();
        }
        if self.prompts_for_password() {
            self.password = String::new();
        }
    }
}

/// SSH/SFTP 连接记录上远程文件面板使用的协议。
///
/// 一条 `ConnectionType::SshSftp` 连接记录的 SSH terminal 始终走 SSH，
/// 远程文件面板可以在 SFTP、SCP 与 FTP/FTPS 之间选择；旧配置缺少该字段时默认 SFTP。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteFileProtocol {
    #[default]
    Sftp,
    /// SCP（rcp 协议）：复用 SSH 连接传文件，目录浏览靠远端 shell 命令。
    Scp,
    Ftp,
}

impl RemoteFileProtocol {
    pub fn is_sftp(self) -> bool {
        matches!(self, Self::Sftp)
    }

    pub fn is_scp(self) -> bool {
        matches!(self, Self::Scp)
    }

    pub fn is_ftp(self) -> bool {
        matches!(self, Self::Ftp)
    }
}

/// SSH/SFTP 连接记录的远程文件配置 envelope。
///
/// 独立于 SSH 连接本身：只影响远程文件面板使用的协议与 FTP 参数，
/// 不改变连接的顶层类型，FTP 不复用 SSH socket。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteFileParams {
    /// 远程文件面板使用的协议；旧配置缺失时默认 SFTP。
    #[serde(default)]
    pub protocol: RemoteFileProtocol,
    /// 协议为 FTP 时的 FTP 连接参数；协议为 SFTP 时应为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftp: Option<FtpParams>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelnetExpectCredentialKind {
    Username,
    Password,
}

/// 根据 expect 正则表达式中的提示词判断它需要用户名还是密码。
///
/// 这里识别的是正则源码，而真正的服务端输出匹配仍由 Telnet expect 引擎执行。
/// 同时包含用户名和密码提示词的宽泛规则视为不明确，避免发送错误的敏感信息。
pub fn telnet_expect_credential_kind(expect: &str) -> Option<TelnetExpectCredentialKind> {
    let expect = expect.to_ascii_lowercase();
    let username_markers = ["login", "username", "user name", "account"];
    let password_markers = ["password", "passwd", "passcode"];
    let username = username_markers
        .iter()
        .any(|marker| contains_telnet_marker(&expect, marker));
    let password = password_markers
        .iter()
        .any(|marker| contains_telnet_marker(&expect, marker));
    match (username, password) {
        (true, false)
            if username_markers
                .iter()
                .any(|marker| contains_telnet_prompt_marker(&expect, marker)) =>
        {
            Some(TelnetExpectCredentialKind::Username)
        }
        (false, true)
            if password_markers
                .iter()
                .any(|marker| contains_telnet_prompt_marker(&expect, marker)) =>
        {
            Some(TelnetExpectCredentialKind::Password)
        }
        _ => None,
    }
}

fn contains_telnet_marker(expect: &str, marker: &str) -> bool {
    telnet_marker_occurrences(expect, marker).next().is_some()
}

fn contains_telnet_prompt_marker(expect: &str, marker: &str) -> bool {
    telnet_marker_occurrences(expect, marker).any(|(_, end)| telnet_prompt_suffix(&expect[end..]))
}

fn telnet_marker_occurrences<'a>(
    expect: &'a str,
    marker: &'a str,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    expect.match_indices(marker).filter_map(move |(start, _)| {
        let end = start + marker.len();
        let has_word_boundary_before = start == 0
            || !expect[..start]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_alphanumeric() || character == '_');
        let has_word_boundary_after = end == expect.len()
            || !expect[end..]
                .chars()
                .next()
                .is_some_and(|character| character.is_alphanumeric() || character == '_');
        (has_word_boundary_before && has_word_boundary_after).then_some((start, end))
    })
}

fn telnet_prompt_suffix(mut suffix: &str) -> bool {
    loop {
        suffix = suffix.trim_start();
        let Some(first) = suffix.chars().next() else {
            return true;
        };
        if matches!(first, ':' | '>' | '#') {
            return true;
        }
        if first == '$' {
            return true;
        }
        if first == '\\' {
            let mut indices = suffix.char_indices();
            indices.next();
            indices.next();
            let next_index = indices
                .next()
                .map(|(index, _)| index)
                .unwrap_or(suffix.len());
            suffix = &suffix[next_index..];
            continue;
        }
        if first.is_ascii_punctuation() {
            suffix = &suffix[first.len_utf8()..];
            continue;
        }
        return false;
    }
}

fn default_telnet_port() -> u16 {
    23
}

impl Default for TelnetParams {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 23,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            backspace_code: TelnetBackspaceCode::default(),
            login_script: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PortForwardingKind {
    #[default]
    Local,
    Remote,
    Dynamic,
}

impl PortForwardingKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Dynamic => "Dynamic SOCKS",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortForwardingParams {
    pub ssh_connection_id: i64,
    #[serde(default)]
    pub kind: PortForwardingKind,
    #[serde(default = "default_forward_bind_host")]
    pub bind_host: String,
    #[serde(default)]
    pub bind_port: u16,
    #[serde(default)]
    pub target_host: String,
    #[serde(default)]
    pub target_port: u16,
}

fn default_forward_bind_host() -> String {
    "127.0.0.1".to_string()
}

/// 连接所处的环境标记（issue #30 第 5 点）。
///
/// 目前只用于在界面上给出「生产环境」提示，避免在正式库上误执行破坏性 SQL；
/// 值存放在 `DbConnectionConfig::extra_params` 的 `environment` 键里。
pub const ENVIRONMENT_PARAM: &str = "environment";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DbEnvironment {
    /// 未标记：不做任何提示，行为与旧版本一致。
    #[default]
    Unspecified,
    Development,
    Staging,
    Production,
}

impl DbEnvironment {
    pub fn from_param(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" => Self::Development,
            "staging" | "test" | "testing" => Self::Staging,
            "production" | "prod" => Self::Production,
            _ => Self::Unspecified,
        }
    }

    pub fn from_params(extra_params: &std::collections::HashMap<String, String>) -> Self {
        extra_params
            .get(ENVIRONMENT_PARAM)
            .map(|value| Self::from_param(value))
            .unwrap_or_default()
    }

    pub fn as_param(self) -> &'static str {
        match self {
            Self::Unspecified => "",
            Self::Development => "development",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }

    pub fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }
}

/// 连接时是否向用户询问凭据（issue #39 的延迟录入）。
pub const PROMPT_CREDENTIALS_PARAM: &str = "prompt_credentials";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DbCredentialPrompt {
    /// 直接使用已保存的凭据（旧行为）。
    #[default]
    Never,
    /// 每次连接都询问密码，用户名用连接里保存的。
    Password,
    /// 每次连接都询问用户名与密码。
    UsernameAndPassword,
}

impl DbCredentialPrompt {
    pub fn from_param(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "password" => Self::Password,
            "both" | "username_and_password" => Self::UsernameAndPassword,
            _ => Self::Never,
        }
    }

    pub fn from_params(extra_params: &std::collections::HashMap<String, String>) -> Self {
        extra_params
            .get(PROMPT_CREDENTIALS_PARAM)
            .map(|value| Self::from_param(value))
            .unwrap_or_default()
    }

    pub fn as_param(self) -> &'static str {
        match self {
            Self::Never => "",
            Self::Password => "password",
            Self::UsernameAndPassword => "both",
        }
    }

    pub fn prompts(self) -> bool {
        !matches!(self, Self::Never)
    }

    pub fn prompts_for_username(self) -> bool {
        matches!(self, Self::UsernameAndPassword)
    }

    pub fn prompts_for_password(self) -> bool {
        matches!(self, Self::Password | Self::UsernameAndPassword)
    }
}

/// Connection configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbConnectionConfig {
    #[serde(skip)]
    pub id: String,
    pub database_type: DatabaseType,
    #[serde(skip)]
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_reference: Option<CredentialReference>,
    pub database: Option<String>,
    pub service_name: Option<String>,
    pub sid: Option<String>,
    #[serde(skip)]
    pub workspace_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyConfig>,
    #[serde(default)]
    pub extra_params: std::collections::HashMap<String, String>,
}

/// 本次会话中由用户临时输入的凭据（issue #39）。
///
/// 只存在内存里，不写回连接配置；连接一旦关闭或应用退出即丢弃。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbSessionCredentials {
    pub username: Option<String>,
    pub password: Option<String>,
}

impl DbConnectionConfig {
    /// 该连接是否要求连接时询问凭据。
    pub fn credential_prompt(&self) -> DbCredentialPrompt {
        DbCredentialPrompt::from_params(&self.extra_params)
    }

    /// 把本次会话输入的凭据合并进配置：只有开启了对应提示的字段才会被覆盖，
    /// 未开启时仍以连接里保存的值为准（issue #39）。
    pub fn with_session_credentials(mut self, credentials: &DbSessionCredentials) -> Self {
        let prompt = self.credential_prompt();
        if prompt.prompts_for_username()
            && let Some(username) = credentials.username.as_deref()
            && !username.trim().is_empty()
        {
            self.username = username.to_string();
        }
        if prompt.prompts_for_password()
            && let Some(password) = credentials.password.as_deref()
        {
            self.password = password.to_string();
        }
        self
    }
}

impl DbConnectionConfig {
    pub fn get_param(&self, key: &str) -> Option<&String> {
        self.extra_params.get(key)
    }

    pub fn get_param_as<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.extra_params.get(key).and_then(|v| v.parse().ok())
    }

    pub fn get_param_bool(&self, key: &str) -> bool {
        self.extra_params
            .get(key)
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false)
    }

    pub fn server_info(&self) -> String {
        match self.database_type {
            DatabaseType::SQLite | DatabaseType::DuckDB => format!("{}", self.host),
            _ => format!("{}:{}", self.host, self.port),
        }
    }

    /// 去掉主机字段首尾的空白与不可见控制字符。
    ///
    /// 主机地址经常是从聊天工具、网页或终端里粘贴过来的，末尾可能夹带 NUL
    /// 之类的控制字符。这类字符会让地址解析（`getaddrinfo`）直接失败，并报出
    /// 与文件名相关的误导性错误 `file name contained an unexpected NUL byte`，
    /// 因此在保存连接与读取连接时都统一清洗一次。
    pub fn sanitize_host(&mut self) {
        let sanitized = self
            .host
            .trim_matches(|c: char| c.is_whitespace() || c.is_control())
            .to_string();
        if sanitized != self.host {
            self.host = sanitized;
        }
    }

    pub fn is_change(&self, other: &DbConnectionConfig) -> bool {
        self.host != other.host
            || self.port != other.port
            || self.username != other.username
            || self.password != other.password
            || self.database != other.database
            || self.service_name != other.service_name
            || self.sid != other.sid
            || self.proxy != other.proxy
            || self.extra_params != other.extra_params
    }

    pub fn apply_referenced_ssh_tunnel(
        &mut self,
        ssh_connection: &StoredConnection,
    ) -> Result<(), serde_json::Error> {
        let Some(ssh_connection_id) = self.extra_params.get("ssh_connection_id") else {
            return Ok(());
        };
        if ssh_connection.id.map(|id| id.to_string()).as_ref() != Some(ssh_connection_id) {
            return Ok(());
        }
        if ssh_connection.connection_type != ConnectionType::SshSftp {
            return Ok(());
        }

        let ssh_params = ssh_connection.to_ssh_params()?;
        if self.proxy.is_none() {
            self.proxy = ssh_params.proxy.clone();
        }
        self.extra_params
            .insert("ssh_host".to_string(), ssh_params.host);
        self.extra_params
            .insert("ssh_port".to_string(), ssh_params.port.to_string());
        self.extra_params
            .insert("ssh_username".to_string(), ssh_params.username);
        if let Some(timeout) = ssh_params.connect_timeout {
            self.extra_params
                .insert("ssh_timeout".to_string(), timeout.to_string());
        }

        let auth_fields = tunnel_auth_fields(&ssh_params.auth_method);
        self.extra_params.insert(
            "ssh_auth_type".to_string(),
            auth_fields.auth_type.to_string(),
        );
        if let Some(endpoint) = auth_fields.agent_endpoint {
            self.extra_params
                .insert("ssh_agent_endpoint".to_string(), endpoint);
        } else {
            self.extra_params.remove("ssh_agent_endpoint");
        }
        if let Some(password) = auth_fields.password {
            self.extra_params
                .insert("ssh_password".to_string(), password);
        }
        if let Some(key_path) = auth_fields.private_key_path {
            self.extra_params
                .insert("ssh_private_key_path".to_string(), key_path);
        }
        if let Some(private_key) = auth_fields.private_key_content {
            self.extra_params
                .insert("ssh_private_key_content".to_string(), private_key);
        }
        if let Some(passphrase) = auth_fields.passphrase {
            self.extra_params
                .insert("ssh_private_key_passphrase".to_string(), passphrase);
        }

        // T1 隧道继承：引用连接的 jump/proxy 经 extra_params 传递
        // （DbConnectionConfig 不持有 SshTunnelConfig 结构体，序列化进去）。
        if self.extra_params.get("ssh_jump_config").is_none() {
            if let Some(jump) = &ssh_params.jump_server {
                if let Ok(encoded) = serde_json::to_string(&tunnel_jump_from_storage(jump)) {
                    self.extra_params
                        .insert("ssh_jump_config".to_string(), encoded);
                }
            }
        }

        Ok(())
    }
}

/// Workspace for organizing connections
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// 父工作区 ID；为空时表示根分组。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    /// 云端 ID（用于同步）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_id: Option<String>,
    /// 最后同步时间戳
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<i64>,
    /// 手动排序位序，用于跨设备同步工作区列表顺序。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
    /// 本地侧栏中的折叠状态，不参与云同步。
    #[serde(skip)]
    pub sidebar_collapsed: bool,
}

impl Entity for Workspace {
    fn id(&self) -> Option<i64> {
        self.id
    }

    fn created_at(&self) -> i64 {
        self.created_at
            .expect("created_at 在从数据库读取后应该存在")
    }

    fn updated_at(&self) -> i64 {
        self.updated_at
            .expect("updated_at 在从数据库读取后应该存在")
    }
}

impl Workspace {
    pub fn new(name: String) -> Self {
        Self {
            id: None,
            name,
            color: None,
            icon: None,
            parent_id: None,
            created_at: None,
            updated_at: None,
            cloud_id: None,
            last_synced_at: None,
            sort_order: None,
            sidebar_collapsed: false,
        }
    }
}

#[cfg(feature = "desktop")]
impl SyncableItem for Workspace {
    fn local_id(&self) -> Option<i64> {
        self.id
    }

    fn set_local_id(&mut self, id: Option<i64>) {
        self.id = id;
    }

    fn item_name(&self) -> &str {
        &self.name
    }

    fn cloud_id(&self) -> Option<&str> {
        self.cloud_id.as_deref()
    }

    fn set_cloud_id(&mut self, cloud_id: Option<String>) {
        self.cloud_id = cloud_id;
    }

    fn updated_at(&self) -> Option<i64> {
        self.updated_at
    }

    fn last_synced_at(&self) -> Option<i64> {
        self.last_synced_at
    }
}

/// 连接的默认打开方式。
///
/// 仅对同时具备多种打开形态的类型有意义（当前为 SSH 终端 / 双栏文件视图）。
/// FTP 无终端形态，只能打开双栏文件视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferredOpenMode {
    /// 双击/后台打开时进终端
    Terminal,
    /// 双击/后台打开时进双栏文件视图（SFTP/FTP）
    DualPane,
}

/// Stored connection with ID
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredConnection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    /// Local, non-secret generation for authentication/session identity.
    ///
    /// The repository assigns this value and advances it on full connection
    /// record rewrites. It is intentionally excluded from cloud/export
    /// serialization because it is meaningful only together with the local
    /// database record ID. Unsaved or imported in-memory records therefore
    /// carry `None` until inserted.
    #[serde(skip)]
    pub credential_revision: Option<i64>,
    pub name: String,
    pub connection_type: ConnectionType,
    pub params: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<i64>,
    /// 已选中的数据库ID列表（JSON数组），None表示全选
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_databases: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remark: Option<String>,
    /// 是否启用云同步（默认 true）
    #[serde(default = "default_sync_enabled")]
    pub sync_enabled: bool,
    /// 云端记录 ID（同步成功后获得）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_id: Option<String>,
    /// 最后同步时间戳
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<i64>,
    /// 最近使用时间戳，仅用于本地列表排序，不参与云同步。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    /// 手动排序位序，仅用于本地列表排序，不参与云同步。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    /// 团队归属 ID（None = 个人数据）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    /// 连接创建者 ID（用户 UUID，用于权限判断）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// 打开方式偏好（None = 按类型默认：SSH 终端、FTP 双栏）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_open_mode: Option<PreferredOpenMode>,
    /// AI 访问策略（默认允许）：属于连接内容，随连接一起云同步、一起导入导出。
    #[serde(default)]
    pub ai_access_level: AiAccessLevel,
}

pub const EXTENSION_CONNECTION_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionConnectionParams {
    pub schema_version: u32,
    pub extension_id: String,
    pub contribution_id: String,
    #[serde(default)]
    pub config: serde_json::Map<String, Value>,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

impl ExtensionConnectionParams {
    pub fn new(
        extension_id: impl Into<String>,
        contribution_id: impl Into<String>,
        config: serde_json::Map<String, Value>,
        secrets: BTreeMap<String, String>,
    ) -> anyhow::Result<Self> {
        let params = Self {
            schema_version: EXTENSION_CONNECTION_SCHEMA_VERSION,
            extension_id: extension_id.into(),
            contribution_id: contribution_id.into(),
            config,
            secrets,
        };
        params.validate()?;
        Ok(params)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.schema_version == EXTENSION_CONNECTION_SCHEMA_VERSION,
            "unsupported extension connection schema version {}",
            self.schema_version
        );
        anyhow::ensure!(
            !self.extension_id.trim().is_empty(),
            "extension id is empty"
        );
        anyhow::ensure!(
            !self.contribution_id.trim().is_empty(),
            "connection contribution id is empty"
        );
        anyhow::ensure!(
            self.secrets
                .keys()
                .all(|key| !self.config.contains_key(key)),
            "extension connection config and secrets must not share keys"
        );
        Ok(())
    }
}

fn default_sync_enabled() -> bool {
    true
}

impl Entity for StoredConnection {
    fn id(&self) -> Option<i64> {
        self.id
    }

    fn created_at(&self) -> i64 {
        self.created_at
            .expect("created_at 在从数据库读取后应该存在")
    }

    fn updated_at(&self) -> i64 {
        self.updated_at
            .expect("updated_at 在从数据库读取后应该存在")
    }
}

#[cfg(feature = "desktop")]
impl SyncableItem for StoredConnection {
    fn local_id(&self) -> Option<i64> {
        self.id
    }

    fn set_local_id(&mut self, id: Option<i64>) {
        self.id = id;
    }

    fn item_name(&self) -> &str {
        &self.name
    }

    fn cloud_id(&self) -> Option<&str> {
        self.cloud_id.as_deref()
    }

    fn set_cloud_id(&mut self, cloud_id: Option<String>) {
        self.cloud_id = cloud_id;
    }

    fn updated_at(&self) -> Option<i64> {
        self.updated_at
    }

    fn is_sync_enabled(&self) -> bool {
        self.sync_enabled
    }

    fn last_synced_at(&self) -> Option<i64> {
        self.last_synced_at
    }

    fn team_id(&self) -> Option<&str> {
        self.team_id.as_deref()
    }
}

fn trimmed_or_default(name: String, default_name: String) -> String {
    if name.trim().is_empty() {
        default_name
    } else {
        name
    }
}

fn host_port_name(host: &str, port: u16) -> String {
    let host = host.trim();
    if host.is_empty() {
        port.to_string()
    } else {
        format!("{host}:{port}")
    }
}

fn optional_host_port_name(host: &str, port: Option<u16>) -> String {
    match port {
        Some(port) => host_port_name(host, port),
        None => host.trim().to_string(),
    }
}

fn default_database_name(name: String, params: &DbConnectionConfig) -> String {
    trimmed_or_default(name, params.server_info())
}

fn default_ssh_name(name: String, params: &SshParams) -> String {
    let username = params.username.trim();
    let destination = host_port_name(&params.host, params.port);
    let default_name = if username.is_empty() {
        destination
    } else {
        format!("{username}@{destination}")
    };
    trimmed_or_default(name, default_name)
}

fn default_ftp_name(name: String, params: &FtpParams) -> String {
    let username = params.username.trim();
    let destination = host_port_name(&params.host, params.port);
    let default_name = if username.is_empty() {
        destination
    } else {
        format!("{username}@{destination}")
    };
    trimmed_or_default(name, default_name)
}

fn default_remote_desktop_name(name: String, params: &RemoteDesktopParams) -> String {
    trimmed_or_default(name, host_port_name(&params.host, params.port))
}

fn default_redis_name(name: String, params: &RedisParams) -> String {
    trimmed_or_default(name, host_port_name(&params.host, params.port))
}

fn default_mongodb_name(name: String, params: &MongoDBParams) -> String {
    let default_name = optional_host_port_name(&params.host, params.port);
    let default_name = if default_name.is_empty() {
        params.connection_string.trim().to_string()
    } else {
        default_name
    };
    trimmed_or_default(name, default_name)
}

fn default_mqtt_name(name: String, params: &MqttParams) -> String {
    trimmed_or_default(name, host_port_name(&params.host, params.port))
}

fn default_serial_name(name: String, params: &SerialParams) -> String {
    trimmed_or_default(name, params.port_name.trim().to_string())
}

fn default_telnet_name(name: String, params: &TelnetParams) -> String {
    trimmed_or_default(name, host_port_name(&params.host, params.port))
}

fn default_port_forwarding_name(name: String, params: &PortForwardingParams) -> String {
    let default_name = match params.kind {
        PortForwardingKind::Local => format!(
            "{}:{} -> {}:{}",
            params.bind_host, params.bind_port, params.target_host, params.target_port
        ),
        PortForwardingKind::Remote => format!(
            "{}:{} <- {}:{}",
            params.bind_host, params.bind_port, params.target_host, params.target_port
        ),
        PortForwardingKind::Dynamic => {
            format!("SOCKS {}:{}", params.bind_host, params.bind_port)
        }
    };
    trimmed_or_default(name, default_name)
}

impl StoredConnection {
    /// 生效的打开方式：显式偏好优先，否则按类型默认。
    ///
    /// SSH/SFTP 默认终端、独立 FTP 默认双栏文件视图；其余类型一律按终端
    /// 默认返回（调用方本就按类型分流，不会用到该值）。
    pub fn effective_open_mode(&self) -> PreferredOpenMode {
        self.preferred_open_mode
            .unwrap_or(match self.connection_type {
                ConnectionType::Ftp => PreferredOpenMode::DualPane,
                _ => PreferredOpenMode::Terminal,
            })
    }

    pub fn new_extension(
        name: String,
        params: ExtensionConnectionParams,
        workspace_id: Option<i64>,
    ) -> Self {
        let name = trimmed_or_default(name, params.contribution_id.clone());
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Extension,
            params: serde_json::to_string(&params)
                .expect("ExtensionConnectionParams serialization must succeed"),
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
        }
    }

    pub fn to_extension_params(&self) -> anyhow::Result<ExtensionConnectionParams> {
        anyhow::ensure!(
            self.connection_type == ConnectionType::Extension,
            "connection is not an extension connection"
        );
        let params: ExtensionConnectionParams = serde_json::from_str(&self.params)?;
        params.validate()?;
        Ok(params)
    }

    /// 旧版内置 MQTT 连接一次性迁移为扩展连接。
    ///
    /// 背景:MQTT 内置实现已整体移植到 navop-extensions 扩展子模块
    /// (`com.navop.middleware.mqtt`),历史连接需要转换成
    /// `ConnectionType::Extension` 才能在扩展路径打开与编辑。
    ///
    /// 转换规则(字段名以扩展 extension.json 的 contributes.connections 为准):
    /// - MQTT:config = {host, port, username, client_id, keep_alive_secs};
    ///   password 进入 secrets(历史 ENC: 密文与 Extension 解密路径格式一致,原样搬运)。
    /// - SSH 隧道:扩展连接暂不支持隧道(已知能力缺口),原样保留在 config 的
    ///   `ssh_tunnel` 惰性字段,provider 忽略;敏感字段经幂等加密后落盘。
    /// - credential_reference 同样惰性保留在 config,扩展路径不解析。
    ///
    /// 幂等:仅当 connection_type 为旧 Mqtt 时转换;解析失败时保留原始数据并
    /// 返回 false(不丢数据,等待下次尝试)。
    pub fn try_migrate_legacy_middleware_connection(&mut self) -> bool {
        let extension_params = match self.connection_type {
            ConnectionType::Mqtt => serde_json::from_str::<MqttParams>(&self.params)
                .ok()
                .and_then(mqtt_params_to_extension),
            _ => return false,
        };
        let Some(extension_params) = extension_params else {
            tracing::warn!(
                "旧中间件连接 {} 参数解析失败,保留原始数据等待下次迁移",
                self.name
            );
            return false;
        };
        self.params = serde_json::to_string(&extension_params)
            .expect("ExtensionConnectionParams 序列化不应失败");
        self.connection_type = ConnectionType::Extension;
        true
    }

    pub fn new_database(
        name: String,
        mut params: DbConnectionConfig,
        workspace_id: Option<i64>,
    ) -> Self {
        params.sanitize_host();
        let name = default_database_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Database,
            params: serde_json::to_string(&params).expect("DbConnectionConfig 序列化不应失败"),
            workspace_id,
            selected_databases: if let Some(database) = &params.database {
                Some(format!("[\"{}\"]", database))
            } else {
                None
            },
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

    pub fn new_ssh(name: String, mut params: SshParams, workspace_id: Option<i64>) -> Self {
        params.sanitize_for_storage();
        let name = default_ssh_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::SshSftp,
            params: serde_json::to_string(&params).expect("SshParams 序列化不应失败"),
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
        }
    }

    /// 新建独立 FTP/FTPS 连接（无 SSH 主机）。
    ///
    /// 连接时输入用户名/密码的记录会清除对应字段，防止临时凭据落库。
    pub fn new_ftp(name: String, mut params: FtpParams, workspace_id: Option<i64>) -> Self {
        params.sanitize_for_storage();
        let name = default_ftp_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Ftp,
            params: serde_json::to_string(&params).expect("FtpParams 序列化不应失败"),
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
        }
    }

    pub fn new_remote_desktop(
        name: String,
        params: RemoteDesktopParams,
        workspace_id: Option<i64>,
    ) -> Self {
        let name = default_remote_desktop_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: params.protocol.connection_type(),
            params: serde_json::to_string(&params).expect("RemoteDesktopParams 序列化不应失败"),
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
        }
    }

    pub fn new_redis(name: String, params: RedisParams, workspace_id: Option<i64>) -> Self {
        let name = default_redis_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Redis,
            params: serde_json::to_string(&params).expect("RedisParams 序列化不应失败"),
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
        }
    }

    pub fn new_mongodb(name: String, params: MongoDBParams, workspace_id: Option<i64>) -> Self {
        let name = default_mongodb_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::MongoDB,
            params: serde_json::to_string(&params).expect("MongoDBParams 序列化不应失败"),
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
        }
    }

    pub fn new_mqtt(name: String, params: MqttParams, workspace_id: Option<i64>) -> Self {
        let name = default_mqtt_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Mqtt,
            params: serde_json::to_string(&params).expect("MqttParams 序列化不应失败"),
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
        }
    }

    pub fn to_ssh_params(&self) -> Result<SshParams, serde_json::Error> {
        let mut params: SshParams = serde_json::from_str(&self.params)?;
        params.sanitize_for_storage();
        Ok(params)
    }

    /// 独立 FTP/FTPS 连接的参数（仅对 `ConnectionType::Ftp` 有意义）。
    pub fn to_ftp_params(&self) -> Result<FtpParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    /// 远程文件面板使用的协议（仅对 `ConnectionType::SshSftp` 有意义）。
    ///
    /// 旧配置缺失 `remote_file` 时默认 SFTP。
    pub fn remote_file_protocol(&self) -> Result<RemoteFileProtocol, serde_json::Error> {
        Ok(self.to_ssh_params()?.remote_file_protocol())
    }

    /// 远程文件配置 envelope（仅对 `ConnectionType::SshSftp` 有意义）。
    ///
    /// 旧配置缺失时返回默认值（SFTP 协议、无 FTP 参数）。
    pub fn remote_file_params(&self) -> Result<RemoteFileParams, serde_json::Error> {
        Ok(self.to_ssh_params()?.remote_file.unwrap_or_default())
    }

    pub fn to_remote_desktop_params(&self) -> Result<RemoteDesktopParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn to_redis_params(&self) -> Result<RedisParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn to_mongodb_params(&self) -> Result<MongoDBParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn to_mqtt_params(&self) -> Result<MqttParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn new_serial(name: String, params: SerialParams, workspace_id: Option<i64>) -> Self {
        let name = default_serial_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Serial,
            params: serde_json::to_string(&params).expect("SerialParams 序列化不应失败"),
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
        }
    }

    pub fn new_telnet(name: String, params: TelnetParams, workspace_id: Option<i64>) -> Self {
        let name = default_telnet_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::Telnet,
            params: serde_json::to_string(&params).expect("TelnetParams 序列化不应失败"),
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
        }
    }

    pub fn new_port_forwarding(
        name: String,
        params: PortForwardingParams,
        workspace_id: Option<i64>,
    ) -> Self {
        let name = default_port_forwarding_name(name, &params);
        Self {
            ai_access_level: AiAccessLevel::Allowed,
            id: None,
            credential_revision: None,
            name,
            connection_type: ConnectionType::PortForwarding,
            params: serde_json::to_string(&params).expect("PortForwardingParams 序列化不应失败"),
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
        }
    }

    pub fn to_serial_params(&self) -> Result<SerialParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn to_telnet_params(&self) -> Result<TelnetParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn to_port_forwarding_params(&self) -> Result<PortForwardingParams, serde_json::Error> {
        serde_json::from_str(&self.params)
    }

    pub fn to_db_connection(&self) -> Result<DbConnectionConfig, serde_json::Error> {
        let mut params: DbConnectionConfig = serde_json::from_str(&self.params)?;
        params.sanitize_host();
        params.name = self.name.clone();
        params.workspace_id = self.workspace_id;
        params.id = self.id.unwrap_or(0).to_string();
        Ok(params)
    }

    pub fn from_db_connection(connection: DbConnectionConfig) -> Self {
        let name = connection.name.clone();
        let workspace_id = connection.workspace_id.clone();
        Self::new_database(name, connection, workspace_id)
    }

    /// 获取已选中的数据库列表，None表示全选
    pub fn get_selected_databases(&self) -> Option<Vec<String>> {
        self.selected_databases
            .as_ref()
            .and_then(|json| serde_json::from_str(json).ok())
    }

    /// 设置已选中的数据库列表，None表示全选
    pub fn set_selected_databases(&mut self, databases: Option<Vec<String>>) {
        self.selected_databases =
            databases.map(|dbs| serde_json::to_string(&dbs).unwrap_or_default());
    }

    /// 对 params 中的敏感字段进行加密，返回加密后的 params 字符串。
    ///
    /// 敏感字段包括：password、passphrase、private_key、private_key_content、
    /// Telnet 登录脚本的 send 值，以及嵌套结构中的同类字段。
    pub fn try_encrypt_params(&self) -> anyhow::Result<String> {
        if self.connection_type != ConnectionType::Extension {
            return Ok(encrypt_json_passwords(&self.params_for_storage()));
        }
        let mut params = self.to_extension_params()?;
        for secret in params.secrets.values_mut() {
            if secret.is_empty() || crypto::is_encrypted(secret) {
                continue;
            }
            anyhow::ensure!(
                crypto::has_master_key(),
                "Cannot persist extension connection secrets without a master key"
            );
            let encrypted = crypto::encrypt_password(secret);
            anyhow::ensure!(
                encrypted != *secret && crypto::is_encrypted(&encrypted),
                "extension connection secret encryption failed"
            );
            *secret = encrypted;
        }
        Ok(serde_json::to_string(&params)?)
    }

    /// 返回适合持久化、同步、分享或导出的参数 JSON。
    ///
    /// SSH 连接若配置为连接时输入用户名或密码，会在此处再次清除对应字段，
    /// 防止绕过 `StoredConnection::new_ssh` 的调用路径意外泄漏临时凭据。
    pub fn params_for_storage(&self) -> String {
        match self.connection_type {
            ConnectionType::SshSftp => {
                let Ok(mut params) = serde_json::from_str::<SshParams>(&self.params) else {
                    return self.params.clone();
                };
                params.sanitize_for_storage();
                serde_json::to_string(&params).unwrap_or_else(|_| self.params.clone())
            }
            ConnectionType::Ftp => {
                let Ok(mut params) = serde_json::from_str::<FtpParams>(&self.params) else {
                    return self.params.clone();
                };
                params.sanitize_for_storage();
                serde_json::to_string(&params).unwrap_or_else(|_| self.params.clone())
            }
            _ => self.params.clone(),
        }
    }

    /// 对 params 中的加密字段进行解密，返回解密后的 params 字符串。
    pub fn decrypt_params(&self) -> String {
        if self.connection_type == ConnectionType::Extension {
            let Ok(mut params) = self.to_extension_params() else {
                return self.params.clone();
            };
            for secret in params.secrets.values_mut() {
                if crypto::is_encrypted(secret) {
                    *secret = crypto::decrypt_password(secret);
                }
            }
            return serde_json::to_string(&params).unwrap_or_else(|_| self.params.clone());
        }
        decrypt_json_passwords(&self.params)
    }

    /// 返回一个新的 StoredConnection，其 params 中的密码字段已解密
    pub fn with_decrypted_params(&self) -> Self {
        let mut cloned = self.clone();
        cloned.params = cloned.decrypt_params();
        cloned
    }
}

pub fn has_connection_decrypt_failure(connection_type: ConnectionType, params: &str) -> bool {
    if connection_type != ConnectionType::Extension {
        return has_decrypt_failure_in_sensitive_fields(params);
    }
    let Ok(params) = serde_json::from_str::<ExtensionConnectionParams>(params) else {
        return true;
    };
    params.validate().is_err()
        || params.secrets.values().any(|secret| {
            crypto::is_encrypted(secret) && crypto::decrypt_password(secret).is_empty()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn active_connection_lease_cleans_up_on_drop() {
        let mut active = ActiveConnections::new();
        let lease = active.lease(42);

        assert!(active.is_active(42));
        drop(lease);
        assert!(!active.is_active(42));
    }

    #[test]
    fn extension_connection_encrypts_arbitrary_secret_fields() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crypto::set_master_key_for_session("extension-connection-test-key").unwrap();
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::from_iter([("url".into(), Value::String("https://example".into()))]),
            BTreeMap::from([("api_key".into(), "secret-value".into())]),
        )
        .unwrap();
        let connection = StoredConnection::new_extension("Search".into(), params, Some(7));

        let encrypted = connection.try_encrypt_params().unwrap();
        assert!(!encrypted.contains("secret-value"));
        let encrypted: ExtensionConnectionParams = serde_json::from_str(&encrypted).unwrap();
        assert!(crypto::is_encrypted(&encrypted.secrets["api_key"]));
    }

    #[test]
    fn legacy_mqtt_connection_migrates_to_extension() {
        let mut params = MqttParams::default();
        params.host = "test.local".into();
        params.port = 1883;
        params.username = Some("user".into());
        params.password = Some("pass".into());
        params.client_id = "client-1".into();
        params.keep_alive = Some(45);
        let mut connection = StoredConnection::new_mqtt("旧 MQTT".into(), params, Some(1));

        assert!(connection.try_migrate_legacy_middleware_connection());
        assert_eq!(ConnectionType::Extension, connection.connection_type);

        let migrated = connection.to_extension_params().unwrap();
        assert_eq!(MQTT_EXTENSION_ID, migrated.extension_id);
        assert_eq!("mqtt", migrated.contribution_id);
        assert_eq!("test.local", migrated.config["host"].as_str().unwrap());
        assert_eq!(1883, migrated.config["port"].as_u64().unwrap());
        assert_eq!("user", migrated.config["username"].as_str().unwrap());
        assert_eq!("client-1", migrated.config["client_id"].as_str().unwrap());
        assert_eq!(
            Some("45"),
            migrated.config["keep_alive_secs"]
                .as_u64()
                .map(|v| v.to_string())
                .as_deref()
        );
        assert_eq!(
            Some("pass"),
            migrated.secrets.get("password").map(String::as_str)
        );

        // 幂等:迁移后不再是 Mqtt 类型,再次调用不再迁移
        assert!(!connection.try_migrate_legacy_middleware_connection());
    }

    #[test]
    fn tdengine_routes_to_external_driver() {
        assert_eq!(
            Some("tdengine"),
            DatabaseType::TDengine.external_driver_id()
        );
        assert!(DatabaseType::TDengine.is_external() == false);
        assert_eq!(None, DatabaseType::MySQL.external_driver_id());
    }

    #[test]
    fn clickhouse_routes_to_external_driver() {
        assert_eq!(
            Some("clickhouse"),
            DatabaseType::ClickHouse.external_driver_id()
        );
        assert!(!DatabaseType::ClickHouse.is_external());
        assert_eq!(None, DatabaseType::PostgreSQL.external_driver_id());
    }

    fn ssh_connection_with_id(id: i64, auth_method: SshAuthMethod) -> StoredConnection {
        let mut connection = StoredConnection::new_ssh(
            "prod-bastion".to_string(),
            SshParams {
                isolate_session: None,
                otp: None,
                remote_file: None,
                disabled_jump_server: None,
                sftp_default_directory: None,
                sftp_account: None,
                host: "bastion.example.com".to_string(),
                port: 2222,
                username: "deploy".to_string(),
                auth_method,
                credential_reference: None,
                prompt_username: None,
                prompt_password: None,
                keyboard_interactive: None,
                terminal_encoding: Default::default(),
                terminal_type: Default::default(),
                connect_timeout: Some(15),
                keepalive_interval: Some(30),
                keepalive_max: Some(3),
                default_directory: None,
                init_script: None,
                disable_shell_integration: None,
                x11_forwarding: None,
                allow_legacy_algorithms: None,
                forward_agent: None,
                agent_forward_key: None,
                jump_server: None,
                proxy: None,
                os_id: None,
                icon: None,
                icon_file_path: None,
                account_expect: Default::default(),
                proxy_command: None,
            },
            Some(7),
        );
        connection.id = Some(id);
        connection
    }

    #[test]
    fn stored_connection_credential_revision_is_local_only() {
        let mut connection = ssh_connection_with_id(42, SshAuthMethod::Agent { endpoint: None });
        connection.credential_revision = Some(7);

        let serialized = serde_json::to_string(&connection).expect("serialize connection");
        assert!(!serialized.contains("credential_revision"));

        let restored: StoredConnection =
            serde_json::from_str(&serialized).expect("deserialize connection");
        assert_eq!(Some(42), restored.id);
        assert_eq!(None, restored.credential_revision);
    }

    fn database_config_with_ssh_ref(ssh_connection_id: i64) -> DbConnectionConfig {
        let mut extra_params = HashMap::new();
        extra_params.insert("ssh_tunnel_enabled".to_string(), "true".to_string());
        extra_params.insert(
            "ssh_connection_id".to_string(),
            ssh_connection_id.to_string(),
        );

        DbConnectionConfig {
            id: "db-1".to_string(),
            database_type: DatabaseType::MySQL,
            name: "prod mysql".to_string(),
            host: "mysql.internal".to_string(),
            port: 3306,
            username: "root".to_string(),
            password: "secret".to_string(),
            database: None,
            service_name: None,
            sid: None,
            workspace_id: Some(7),
            proxy: None,
            extra_params,
            credential_reference: None,
        }
    }

    #[test]
    fn database_config_deserializes_legacy_json_without_proxy() {
        let json = r#"{
            "database_type":"MySQL",
            "host":"db.internal",
            "port":3306,
            "username":"root",
            "password":"secret",
            "database":null,
            "service_name":null,
            "sid":null,
            "extra_params":{}
        }"#;

        let config: DbConnectionConfig = serde_json::from_str(json).unwrap();

        assert!(config.proxy.is_none());
    }

    #[test]
    fn sanitize_host_trims_whitespace_and_control_characters() {
        let mut config = database_config_with_ssh_ref(7);
        config.host = "\t 172.31.1.8\r\n\u{0}".to_string();
        config.sanitize_host();
        assert_eq!("172.31.1.8", config.host);

        // 正常主机不受影响
        config.host = "mysql.internal".to_string();
        config.sanitize_host();
        assert_eq!("mysql.internal", config.host);
    }

    #[test]
    fn database_connection_host_is_sanitized_on_save_and_load() {
        let mut config = database_config_with_ssh_ref(7);
        config.host = "172.31.1.8\u{0}".to_string();

        // 保存：落库的参数里不能留下 NUL
        let stored = StoredConnection::new_database("prod".into(), config.clone(), None);
        assert!(
            !stored.params.contains("\\u0000"),
            "保存的连接参数不应包含 NUL: {}",
            stored.params
        );

        // 读取：旧版本已经落库的脏数据同样要清洗，避免地址解析报
        // `file name contained an unexpected NUL byte`
        let mut legacy = stored.clone();
        legacy.params = serde_json::to_string(&config).expect("序列化脏参数");
        assert!(legacy.params.contains("\\u0000"));
        let loaded = legacy.to_db_connection().expect("to_db_connection");
        assert_eq!("172.31.1.8", loaded.host);
    }

    #[test]
    fn database_config_round_trip_preserves_proxy() {
        let mut config = database_config_with_ssh_ref(42);
        config.proxy = Some(ProxyConfig {
            proxy_type: ProxyType::Http,
            host: "proxy.example.com".to_string(),
            port: 8080,
            username: Some("alice".to_string()),
            password: Some("secret".to_string()),
            credential_reference: None,
        });

        let json = serde_json::to_string(&config).unwrap();
        let restored: DbConnectionConfig = serde_json::from_str(&json).unwrap();

        let proxy = restored.proxy.expect("proxy should round trip");
        assert_eq!(ProxyType::Http, proxy.proxy_type);
        assert_eq!("proxy.example.com", proxy.host);
        assert_eq!(Some("alice".to_string()), proxy.username);
    }

    #[test]
    fn database_config_change_detection_includes_proxy() {
        let original = database_config_with_ssh_ref(42);
        let mut proxied = original.clone();
        proxied.proxy = Some(ProxyConfig {
            proxy_type: ProxyType::Socks5,
            host: "proxy.example.com".to_string(),
            port: 1080,
            username: None,
            password: None,
            credential_reference: None,
        });

        assert!(original.is_change(&proxied));
    }

    #[test]
    fn referenced_ssh_tunnel_inherits_proxy_when_database_has_none() {
        let mut ssh = ssh_connection_with_id(42, SshAuthMethod::Agent { endpoint: None });
        let mut ssh_params = ssh.to_ssh_params().unwrap();
        ssh_params.proxy = Some(ProxyConfig {
            proxy_type: ProxyType::Socks5,
            host: "proxy.example.com".to_string(),
            port: 1080,
            username: Some("alice".to_string()),
            password: Some("secret".to_string()),
            credential_reference: None,
        });
        ssh.params = serde_json::to_string(&ssh_params).unwrap();
        let mut database = database_config_with_ssh_ref(42);

        database.apply_referenced_ssh_tunnel(&ssh).unwrap();

        assert_eq!(
            Some("proxy.example.com"),
            database.proxy.as_ref().map(|proxy| proxy.host.as_str())
        );
    }

    #[test]
    fn proxy_config_debug_redacts_password() {
        let proxy = ProxyConfig {
            proxy_type: ProxyType::Http,
            host: "proxy.example.com".to_string(),
            port: 8080,
            username: Some("alice".to_string()),
            password: Some("proxy-secret".to_string()),
            credential_reference: None,
        };

        let debug = format!("{proxy:?}");

        assert!(debug.contains("proxy.example.com"));
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("proxy-secret"));
    }

    #[test]
    fn empty_connection_names_default_to_target_address() {
        let db = DbConnectionConfig {
            id: String::new(),
            database_type: DatabaseType::MySQL,
            name: String::new(),
            host: "127.0.0.1".to_string(),
            port: 3306,
            username: "root".to_string(),
            password: String::new(),
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: HashMap::new(),
            credential_reference: None,
        };
        assert_eq!(
            "127.0.0.1:3306",
            StoredConnection::new_database(String::new(), db, None).name
        );

        let ssh = SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            disabled_jump_server: None,
            sftp_default_directory: None,
            sftp_account: None,
            host: "localhost".to_string(),
            port: 22,
            username: "root".to_string(),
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
            forward_agent: None,
            agent_forward_key: None,
            jump_server: None,
            proxy: None,
            os_id: None,
            icon: None,
            icon_file_path: None,
            account_expect: Default::default(),
            proxy_command: None,
        };
        assert_eq!(
            "root@localhost:22",
            StoredConnection::new_ssh(String::new(), ssh, None).name
        );

        let redis = RedisParams {
            host: "10.0.0.5".to_string(),
            port: 6379,
            password: None,
            username: None,
            db_index: 0,
            mode: RedisMode::Standalone,
            use_tls: false,
            connect_timeout: None,
            sentinel: None,
            cluster: None,
            ssh_tunnel: None,
            credential_reference: None,
        };
        assert_eq!(
            "10.0.0.5:6379",
            StoredConnection::new_redis(String::new(), redis, None).name
        );

        let mongo = MongoDBParams {
            driver_variant: MongoDriverVariant::Modern,
            connection_string: String::new(),
            host: "mongo.internal".to_string(),
            port: Some(27017),
            database: None,
            username: None,
            password: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
            credential_reference: None,
        };
        assert_eq!(
            "mongo.internal:27017",
            StoredConnection::new_mongodb(String::new(), mongo, None).name
        );

        let remote = RemoteDesktopParams {
            protocol: RemoteDesktopProtocol::Rdp,
            host: "winhost".to_string(),
            port: 3389,
            username: None,
            password: None,
            domain: None,
            read_only: false,
            audio_playback: false,
            proxy: None,
            credential_reference: None,
            backend_preference: RemoteDesktopBackendPreference::Auto,
            rdp: None,
        };
        assert_eq!(
            "winhost:3389",
            StoredConnection::new_remote_desktop(String::new(), remote, None).name
        );

        let serial = SerialParams {
            port_name: "/dev/tty.usbserial".to_string(),
            baud_rate: 115200,
            data_bits: 8,
            stop_bits: 1,
            parity: SerialParity::None,
            flow_control: SerialFlowControl::None,
        };
        assert_eq!(
            "/dev/tty.usbserial",
            StoredConnection::new_serial(String::new(), serial, None).name
        );

        let forward = PortForwardingParams {
            ssh_connection_id: 42,
            kind: PortForwardingKind::Local,
            bind_host: "127.0.0.1".to_string(),
            bind_port: 15432,
            target_host: "db.internal".to_string(),
            target_port: 5432,
        };
        assert_eq!(
            "127.0.0.1:15432 -> db.internal:5432",
            StoredConnection::new_port_forwarding(String::new(), forward, None).name
        );
    }

    #[test]
    fn explicit_connection_names_are_preserved() {
        let db = database_config_with_ssh_ref(42);
        assert_eq!(
            "  keep spaces  ",
            StoredConnection::new_database("  keep spaces  ".to_string(), db, None).name
        );
    }

    #[test]
    fn db_connection_can_apply_referenced_password_ssh_connection() {
        let ssh = ssh_connection_with_id(
            42,
            SshAuthMethod::Password {
                password: "ssh-secret".to_string(),
            },
        );
        let mut db = database_config_with_ssh_ref(42);

        db.apply_referenced_ssh_tunnel(&ssh)
            .expect("referenced ssh connection should be applied");

        assert_eq!(
            Some(&"bastion.example.com".to_string()),
            db.extra_params.get("ssh_host")
        );
        assert_eq!(Some(&"2222".to_string()), db.extra_params.get("ssh_port"));
        assert_eq!(
            Some(&"deploy".to_string()),
            db.extra_params.get("ssh_username")
        );
        assert_eq!(
            Some(&"password".to_string()),
            db.extra_params.get("ssh_auth_type")
        );
        assert_eq!(
            Some(&"ssh-secret".to_string()),
            db.extra_params.get("ssh_password")
        );
        assert_eq!(Some(&"15".to_string()), db.extra_params.get("ssh_timeout"));
    }

    #[test]
    fn ssh_connection_round_trips_private_key_content() {
        let connection = ssh_connection_with_id(
            42,
            SshAuthMethod::PrivateKeyContent {
                private_key: "-----BEGIN OPENSSH PRIVATE KEY-----\nfixture\n".to_string(),
                passphrase: Some("secret".to_string()),
            },
        );

        let params = connection
            .to_ssh_params()
            .expect("ssh params should decode");

        assert!(matches!(
            params.auth_method,
            SshAuthMethod::PrivateKeyContent {
                private_key,
                passphrase: Some(passphrase),
            } if private_key.contains("OPENSSH PRIVATE KEY") && passphrase == "secret"
        ));
    }

    #[test]
    fn private_key_content_fields_are_sensitive() {
        assert!(is_sensitive_field("private_key"));
        assert!(is_sensitive_field("private_key_content"));
        assert!(is_sensitive_field("ssh_private_key_content"));
        assert!(is_sensitive_field("http_tunnel_password"));
    }

    #[test]
    fn stored_db_connection_keeps_only_ssh_reference_before_runtime_resolution() {
        let db = database_config_with_ssh_ref(42);
        let stored = StoredConnection::from_db_connection(db);

        let parsed = stored
            .to_db_connection()
            .expect("stored db connection should parse");

        assert_eq!(
            Some(&"42".to_string()),
            parsed.extra_params.get("ssh_connection_id")
        );
        assert_eq!(None, parsed.extra_params.get("ssh_password"));
        assert_eq!(None, parsed.extra_params.get("ssh_host"));
    }

    #[test]
    fn db_connection_applies_referenced_auto_publickey_ssh_connection() {
        let ssh = ssh_connection_with_id(42, SshAuthMethod::AutoPublicKey);
        let mut db = database_config_with_ssh_ref(42);

        db.apply_referenced_ssh_tunnel(&ssh)
            .expect("auto public key ssh connection should be reusable by db tunnel");

        assert_eq!(
            Some(&"auto_publickey".to_string()),
            db.extra_params.get("ssh_auth_type")
        );
        assert_eq!(None, db.extra_params.get("ssh_password"));
        assert_eq!(None, db.extra_params.get("ssh_private_key_path"));
    }

    #[test]
    fn db_connection_applies_referenced_combined_ssh_connection() {
        let ssh = ssh_connection_with_id(
            42,
            SshAuthMethod::Chain(vec![
                SshAuthMethod::Password {
                    password: "ssh-secret".to_string(),
                },
                SshAuthMethod::PrivateKey {
                    key_path: "/home/deploy/.ssh/id_ed25519".to_string(),
                    passphrase: Some("key-secret".to_string()),
                },
            ]),
        );
        let mut db = database_config_with_ssh_ref(42);

        db.apply_referenced_ssh_tunnel(&ssh)
            .expect("combined ssh connection should be reusable by db tunnel");

        assert_eq!(
            Some(&"password_and_private_key".to_string()),
            db.extra_params.get("ssh_auth_type")
        );
        assert_eq!(
            Some(&"ssh-secret".to_string()),
            db.extra_params.get("ssh_password")
        );
        assert_eq!(
            Some(&"/home/deploy/.ssh/id_ed25519".to_string()),
            db.extra_params.get("ssh_private_key_path")
        );
    }

    #[test]
    fn ssh_auth_method_chain_round_trips_through_json() {
        let auth = SshAuthMethod::Chain(vec![
            SshAuthMethod::Password {
                password: "ssh-secret".to_string(),
            },
            SshAuthMethod::PrivateKeyContent {
                private_key: "-----BEGIN OPENSSH PRIVATE KEY-----".to_string(),
                passphrase: None,
            },
        ]);

        let json = serde_json::to_value(&auth).expect("chain auth should serialize");
        assert!(json.get("Chain").is_some(), "组合认证应序列化为 Chain 变体");

        let parsed: SshAuthMethod =
            serde_json::from_value(json.clone()).expect("chain auth should deserialize");
        assert_eq!(
            json,
            serde_json::to_value(&parsed).expect("parsed chain auth should serialize again")
        );

        // 旧数据（单因素）不受影响。
        let legacy: SshAuthMethod = serde_json::from_value(serde_json::json!({
            "Password": { "password": "legacy" }
        }))
        .expect("legacy single-factor json should still parse");
        assert!(matches!(legacy, SshAuthMethod::Password { .. }));
    }

    #[test]
    fn redis_params_can_apply_referenced_password_ssh_connection() {
        let ssh = ssh_connection_with_id(
            42,
            SshAuthMethod::Password {
                password: "ssh-secret".to_string(),
            },
        );
        let mut redis = RedisParams {
            host: "redis.internal".to_string(),
            port: 6379,
            password: None,
            username: None,
            db_index: 0,
            mode: RedisMode::Standalone,
            use_tls: false,
            connect_timeout: Some(10),
            sentinel: None,
            cluster: None,
            ssh_tunnel: Some(RedisSshTunnelConfig {
                enabled: true,
                connection_id: Some(42),
                ..Default::default()
            }),
            credential_reference: None,
        };

        redis
            .apply_referenced_ssh_tunnel(&ssh)
            .expect("referenced ssh connection should be applied");

        let tunnel = redis
            .ssh_tunnel
            .as_ref()
            .expect("ssh tunnel config should remain present");
        assert_eq!("bastion.example.com", tunnel.host);
        assert_eq!(2222, tunnel.port);
        assert_eq!("deploy", tunnel.username);
        assert_eq!("password", tunnel.auth_type);
        assert_eq!(Some("ssh-secret".to_string()), tunnel.password);
        assert_eq!(Some(15), tunnel.timeout);
        assert_eq!(Some("redis.internal".to_string()), tunnel.target_host);
        assert_eq!(Some(6379), tunnel.target_port);
    }

    #[test]
    fn referenced_agent_endpoint_is_preserved_by_tunnels() {
        let endpoint = "~/.1password/agent.sock".to_string();
        let ssh = ssh_connection_with_id(
            42,
            SshAuthMethod::Agent {
                endpoint: Some(endpoint.clone()),
            },
        );
        let mut redis = RedisParams {
            host: "redis.internal".to_string(),
            port: 6379,
            password: None,
            username: None,
            db_index: 0,
            mode: RedisMode::Standalone,
            use_tls: false,
            connect_timeout: None,
            sentinel: None,
            cluster: None,
            ssh_tunnel: Some(RedisSshTunnelConfig {
                enabled: true,
                connection_id: Some(42),
                ..Default::default()
            }),
            credential_reference: None,
        };
        redis
            .apply_referenced_ssh_tunnel(&ssh)
            .expect("Agent 端点应回填到 Redis 隧道");
        assert_eq!(
            redis
                .ssh_tunnel
                .as_ref()
                .and_then(|tunnel| tunnel.agent_endpoint.as_deref()),
            Some(endpoint.as_str())
        );

        let mut db = database_config_with_ssh_ref(42);
        db.apply_referenced_ssh_tunnel(&ssh)
            .expect("Agent 端点应回填到数据库隧道");
        assert_eq!(
            db.extra_params.get("ssh_agent_endpoint").map(String::as_str),
            Some(endpoint.as_str())
        );

        let jump = JumpServerConfig {
            host: "jump.example.com".to_string(),
            port: 22,
            username: "jump".to_string(),
            auth_method: SshAuthMethod::Agent {
                endpoint: Some(endpoint.clone()),
            },
            credential_reference: None,
            mode: JumpMode::ProxyJump,
            bastion: None,
        };
        assert_eq!(
            tunnel_jump_from_storage(&jump).agent_endpoint.as_deref(),
            Some(endpoint.as_str())
        );
    }

    #[test]
    fn mongodb_params_deserializes_legacy_json_without_ssh_tunnel() {
        let params: MongoDBParams = serde_json::from_value(serde_json::json!({
            "host": "mongo.internal",
            "port": 27017,
            "database": "app"
        }))
        .expect("legacy mongodb params should parse without ssh_tunnel");

        assert_eq!("mongo.internal", params.host);
        assert_eq!(Some(27017), params.port);
        assert!(matches!(params.driver_variant, MongoDriverVariant::Modern));
        assert_eq!(None, params.ssh_tunnel);
    }

    #[test]
    fn mongodb_params_can_apply_referenced_password_ssh_connection() {
        let ssh = ssh_connection_with_id(
            42,
            SshAuthMethod::Password {
                password: "ssh-secret".to_string(),
            },
        );
        let mut mongo = MongoDBParams {
            driver_variant: MongoDriverVariant::Modern,
            connection_string: String::new(),
            host: "mongo.internal".to_string(),
            port: Some(27018),
            database: Some("app".to_string()),
            username: None,
            password: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: Some(10),
            application_name: None,
            ssh_tunnel: Some(MongoSshTunnelConfig {
                enabled: true,
                connection_id: Some(42),
                ..Default::default()
            }),
            credential_reference: None,
        };

        mongo
            .apply_referenced_ssh_tunnel(&ssh)
            .expect("referenced ssh connection should be applied");

        let tunnel = mongo
            .ssh_tunnel
            .as_ref()
            .expect("ssh tunnel config should remain present");
        assert_eq!("bastion.example.com", tunnel.host);
        assert_eq!(2222, tunnel.port);
        assert_eq!("deploy", tunnel.username);
        assert_eq!("password", tunnel.auth_type);
        assert_eq!(Some("ssh-secret".to_string()), tunnel.password);
        assert_eq!(Some(15), tunnel.timeout);
        assert_eq!(Some("mongo.internal".to_string()), tunnel.target_host);
        assert_eq!(Some(27018), tunnel.target_port);
    }

    #[test]
    fn external_database_type_carries_driver_identity() {
        let database_type = DatabaseType::external("iotdb");

        assert_eq!("External", database_type.as_str());
        assert_eq!("iotdb", database_type.external_driver_id().unwrap());
        assert_eq!("External:iotdb", database_type.storage_key());
        assert_eq!("External_iotdb", database_type.path_key());
        assert_eq!(
            Some(DatabaseType::external("iotdb")),
            DatabaseType::from_storage_key("External:iotdb")
        );
        assert_eq!(None, DatabaseType::from_str("External"));
        assert!(database_type.is_external());
    }

    #[test]
    fn duckdb_database_type_stays_compatible_with_historical_storage() {
        let json = r#"{
            "database_type": "DuckDB",
            "host": "/tmp/history.duckdb",
            "port": 0,
            "username": "",
            "password": "",
            "database": null,
            "service_name": null,
            "sid": null,
            "extra_params": {}
        }"#;

        let config: DbConnectionConfig =
            serde_json::from_str(json).expect("historical DuckDB config should deserialize");

        assert_eq!(DatabaseType::DuckDB, config.database_type);
        assert_eq!(Some(DatabaseType::DuckDB), DatabaseType::from_str("DuckDB"));
        assert_eq!(
            Some(DatabaseType::DuckDB),
            DatabaseType::from_storage_key("DuckDB")
        );
        assert_eq!("/tmp/history.duckdb", config.server_info());
    }
}

/// 递归加密 JSON 中所有敏感字符串字段
fn encrypt_json_passwords(json_str: &str) -> String {
    match serde_json::from_str::<Value>(json_str) {
        Ok(mut value) => {
            encrypt_value(&mut value);
            serde_json::to_string(&value).unwrap_or_else(|_| json_str.to_string())
        }
        Err(_) => json_str.to_string(),
    }
}

/// 递归解密 JSON 中所有敏感字符串字段
fn decrypt_json_passwords(json_str: &str) -> String {
    match serde_json::from_str::<Value>(json_str) {
        Ok(mut value) => {
            decrypt_value(&mut value);
            serde_json::to_string(&value).unwrap_or_else(|_| json_str.to_string())
        }
        Err(_) => json_str.to_string(),
    }
}

/// 导出迁移包时脱敏 `params`：把敏感字段的值替换为空串。
///
/// 迁移包里的可见参数只用于展示与排重，真正的密码/密钥会另行用导出密码加密
/// 后放在包内的独立密文里。扩展连接的敏感字段名由扩展自定义，统一收敛在
/// `secrets` 对象里，因此整组脱敏；其余连接按 [`is_sensitive_field`] 递归处理。
/// 只替换字符串值，布尔/数字等普通配置保持原样。
pub fn redact_sensitive_params(json_str: &str) -> String {
    match serde_json::from_str::<Value>(json_str) {
        Ok(mut value) => {
            redact_sensitive_value(&mut value);
            serde_json::to_string(&value).unwrap_or_else(|_| json_str.to_string())
        }
        Err(_) => json_str.to_string(),
    }
}

fn redact_sensitive_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_sensitive_field(key) {
                    if matches!(val, Value::String(_)) {
                        *val = Value::String(String::new());
                    }
                } else if key == "secrets" && val.is_object() {
                    if let Value::Object(secrets) = val {
                        for secret in secrets.values_mut() {
                            if matches!(secret, Value::String(_)) {
                                *secret = Value::String(String::new());
                            }
                        }
                    }
                } else {
                    redact_sensitive_value(val);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                redact_sensitive_value(value);
            }
        }
        _ => {}
    }
}

/// 判断 `params` 里是否还有用主密钥加密的敏感字段。
///
/// 全量产品数据库直读时用它决定是否需要向用户索取源环境主密钥；扩展连接的
/// 敏感字段统一在 `secrets` 对象里，因此整组检查。
pub fn has_encrypted_sensitive_fields(json_str: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(json_str) else {
        return false;
    };
    encrypted_sensitive_value(&value)
}

fn encrypted_sensitive_value(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, value)| {
            if key == "secrets" && value.is_object() {
                value
                    .as_object()
                    .is_some_and(|secrets| secrets.values().any(encrypted_sensitive_string))
            } else if is_sensitive_field(key) {
                encrypted_sensitive_string(value)
            } else {
                encrypted_sensitive_value(value)
            }
        }),
        Value::Array(values) => values.iter().any(encrypted_sensitive_value),
        _ => false,
    }
}

fn encrypted_sensitive_string(value: &Value) -> bool {
    value.as_str().is_some_and(|text| text.starts_with("ENC:"))
}

/// 用显式主密钥解密 `params` 里的敏感字段，供全量产品环境迁移使用。
///
/// 与 [`StoredConnection::decrypt_params`] 不同，这里不依赖当前会话的主密钥，
/// 因此可以解开从另一套环境拷贝过来的数据库；普通字段原样保留。
pub fn decrypt_sensitive_params_with_key(
    json_str: &str,
    master_key: &str,
) -> anyhow::Result<String> {
    let mut value: Value = serde_json::from_str(json_str)?;
    decrypt_sensitive_value_with_key(&mut value, master_key)?;
    Ok(serde_json::to_string(&value)?)
}

fn decrypt_sensitive_value_with_key(value: &mut Value, master_key: &str) -> anyhow::Result<()> {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if key == "secrets" && value.is_object() {
                    if let Some(secrets) = value.as_object_mut() {
                        for secret in secrets.values_mut() {
                            decrypt_sensitive_string_with_key(secret, master_key)?;
                        }
                    }
                } else if is_sensitive_field(key) {
                    decrypt_sensitive_string_with_key(value, master_key)?;
                } else {
                    decrypt_sensitive_value_with_key(value, master_key)?;
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                decrypt_sensitive_value_with_key(value, master_key)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn decrypt_sensitive_string_with_key(value: &mut Value, master_key: &str) -> anyhow::Result<()> {
    let Value::String(secret) = value else {
        return Ok(());
    };
    if !secret.starts_with("ENC:") {
        return Ok(());
    }
    *secret = crypto::decrypt_with_key(secret, master_key)
        .map_err(|error| anyhow::anyhow!("敏感字段解密失败：{error}"))?;
    Ok(())
}

pub(crate) fn re_encrypt_sensitive_json(
    json_str: &str,
    old_key: &str,
    new_key: &str,
) -> anyhow::Result<String> {
    let mut value: Value = serde_json::from_str(json_str)?;
    if value.get("schema_version").and_then(Value::as_u64)
        == Some(u64::from(EXTENSION_CONNECTION_SCHEMA_VERSION))
        && value.get("extension_id").is_some()
        && value.get("contribution_id").is_some()
    {
        if let Some(secrets) = value.get_mut("secrets").and_then(Value::as_object_mut) {
            for secret in secrets.values_mut() {
                re_encrypt_string(secret, old_key, new_key)?;
            }
        }
    } else {
        re_encrypt_value(&mut value, old_key, new_key)?;
    }
    Ok(serde_json::to_string(&value)?)
}

/// 判断字段名是否为敏感字段
fn is_sensitive_field(key: &str) -> bool {
    key == "password"
        || key == "passphrase"
        || key == "private_key"
        || key == "private_key_content"
        // Telnet 登录脚本的自动发送内容通常包含密码/enable 密码/token。
        || key == "send"
        || key.ends_with("_password")
        || key.ends_with("_passphrase")
        || key.ends_with("_private_key")
        || key.ends_with("_private_key_content")
}

fn re_encrypt_value(
    value: &mut Value,
    old_key: &str,
    new_key: &str,
) -> Result<(), crypto::CryptoError> {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if is_sensitive_field(key) {
                    re_encrypt_string(value, old_key, new_key)?;
                } else {
                    re_encrypt_value(value, old_key, new_key)?;
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                re_encrypt_value(value, old_key, new_key)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn re_encrypt_string(
    value: &mut Value,
    old_key: &str,
    new_key: &str,
) -> Result<(), crypto::CryptoError> {
    let Value::String(secret) = value else {
        return Ok(());
    };
    if !secret.is_empty() {
        *secret = crypto::re_encrypt_data(secret, old_key, new_key)?;
    }
    Ok(())
}

/// 递归遍历 JSON Value，加密敏感字段
fn encrypt_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_sensitive_field(key) {
                    if let Value::String(s) = val {
                        *s = crypto::encrypt_password(s);
                    }
                } else {
                    encrypt_value(val);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                encrypt_value(item);
            }
        }
        _ => {}
    }
}

/// 递归遍历 JSON Value，解密敏感字段
fn decrypt_value(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if is_sensitive_field(key) {
                    if let Value::String(s) = val {
                        *s = crypto::decrypt_password(s);
                    }
                } else {
                    decrypt_value(val);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                decrypt_value(item);
            }
        }
        _ => {}
    }
}

/// 检测 params 中是否存在“已加密字段解密失败”的情况。
///
/// 规则：敏感字段（password/passphrase）若以 ENC: 开头，且解密结果为空，视为失败。
pub fn has_decrypt_failure_in_sensitive_fields(json_str: &str) -> bool {
    match serde_json::from_str::<Value>(json_str) {
        Ok(value) => has_decrypt_failure_in_value(&value),
        Err(_) => false,
    }
}

fn has_decrypt_failure_in_value(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, val)| {
            if is_sensitive_field(key) {
                if let Value::String(s) = val {
                    return crypto::is_encrypted(s) && crypto::decrypt_password(s).is_empty();
                }
                false
            } else {
                has_decrypt_failure_in_value(val)
            }
        }),
        Value::Array(arr) => arr.iter().any(has_decrypt_failure_in_value),
        _ => false,
    }
}

/// Generic key-value storage model
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub key: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

impl KeyValue {
    pub fn new(key: String, value: String) -> Self {
        Self {
            id: None,
            key,
            value,
            created_at: None,
            updated_at: None,
        }
    }
}

pub fn parse_db_type(s: &str) -> DatabaseType {
    match s {
        "MySQL" => DatabaseType::MySQL,
        "PostgreSQL" => DatabaseType::PostgreSQL,
        "SQLite" => DatabaseType::SQLite,
        "DuckDB" => DatabaseType::DuckDB,
        _ => DatabaseType::MySQL,
    }
}

#[cfg(test)]
mod serial_tests {
    use super::*;

    #[test]
    fn serial_params_serialize_deserialize() {
        let params = SerialParams {
            port_name: "/dev/ttyUSB0".to_string(),
            baud_rate: 115200,
            data_bits: 8,
            stop_bits: 1,
            parity: SerialParity::None,
            flow_control: SerialFlowControl::None,
        };
        let json = serde_json::to_string(&params).unwrap();
        let p2: SerialParams = serde_json::from_str(&json).unwrap();
        assert_eq!(p2.port_name, "/dev/ttyUSB0");
        assert_eq!(p2.baud_rate, 115200);
        assert_eq!(p2.data_bits, 8);
        assert_eq!(p2.stop_bits, 1);
        assert_eq!(p2.parity, SerialParity::None);
        assert_eq!(p2.flow_control, SerialFlowControl::None);
    }

    #[test]
    fn serial_params_defaults_from_minimal_json() {
        let json = r#"{"port_name":"/dev/tty0"}"#;
        let p: SerialParams = serde_json::from_str(json).unwrap();
        assert_eq!(p.port_name, "/dev/tty0");
        assert_eq!(p.baud_rate, 115200);
        assert_eq!(p.data_bits, 8);
        assert_eq!(p.stop_bits, 1);
        assert_eq!(p.parity, SerialParity::None);
        assert_eq!(p.flow_control, SerialFlowControl::None);
    }

    #[test]
    fn stored_connection_serial_roundtrip() {
        let params = SerialParams {
            port_name: "/dev/cu.usbserial-1420".to_string(),
            baud_rate: 9600,
            data_bits: 7,
            stop_bits: 2,
            parity: SerialParity::Even,
            flow_control: SerialFlowControl::Hardware,
        };
        let conn = StoredConnection::new_serial("我的串口".to_string(), params, Some(42));
        assert_eq!(conn.connection_type, ConnectionType::Serial);
        assert_eq!(conn.name, "我的串口");
        assert_eq!(conn.workspace_id, Some(42));

        let rt = conn.to_serial_params().unwrap();
        assert_eq!(rt.port_name, "/dev/cu.usbserial-1420");
        assert_eq!(rt.baud_rate, 9600);
        assert_eq!(rt.data_bits, 7);
        assert_eq!(rt.stop_bits, 2);
        assert_eq!(rt.parity, SerialParity::Even);
        assert_eq!(rt.flow_control, SerialFlowControl::Hardware);
    }

    #[test]
    fn connection_type_serial_methods() {
        assert_eq!(ConnectionType::Serial.label(), "Serial");
        assert_eq!(ConnectionType::from_str("Serial"), ConnectionType::Serial);
        assert_eq!(format!("{}", ConnectionType::Serial), "Serial");
        assert!(ConnectionType::all().contains(&ConnectionType::Serial));
    }

    #[test]
    fn stored_connection_port_forwarding_roundtrip() {
        let params = PortForwardingParams {
            ssh_connection_id: 7,
            kind: PortForwardingKind::Local,
            bind_host: "127.0.0.1".to_string(),
            bind_port: 15432,
            target_host: "db.internal".to_string(),
            target_port: 5432,
        };
        let conn =
            StoredConnection::new_port_forwarding("postgres tunnel".to_string(), params, Some(42));
        assert_eq!(conn.connection_type, ConnectionType::PortForwarding);
        assert_eq!(conn.name, "postgres tunnel");
        assert_eq!(conn.workspace_id, Some(42));

        let rt = conn.to_port_forwarding_params().unwrap();
        assert_eq!(rt.ssh_connection_id, 7);
        assert_eq!(rt.kind, PortForwardingKind::Local);
        assert_eq!(rt.bind_host, "127.0.0.1");
        assert_eq!(rt.bind_port, 15432);
        assert_eq!(rt.target_host, "db.internal");
        assert_eq!(rt.target_port, 5432);
    }

    #[test]
    fn stored_connection_remote_forwarding_roundtrip() {
        let params = PortForwardingParams {
            ssh_connection_id: 7,
            kind: PortForwardingKind::Remote,
            bind_host: "127.0.0.1".to_string(),
            bind_port: 18080,
            target_host: "127.0.0.1".to_string(),
            target_port: 3000,
        };
        let conn = StoredConnection::new_port_forwarding(String::new(), params, Some(42));

        assert_eq!(conn.name, "127.0.0.1:18080 <- 127.0.0.1:3000");
        let rt = conn.to_port_forwarding_params().unwrap();
        assert_eq!(rt.kind, PortForwardingKind::Remote);
        assert_eq!(rt.bind_port, 18080);
        assert_eq!(rt.target_port, 3000);
    }

    #[test]
    fn connection_type_port_forwarding_methods() {
        assert_eq!(ConnectionType::PortForwarding.label(), "Port Forwarding");
        assert_eq!(
            ConnectionType::from_str("PortForwarding"),
            ConnectionType::PortForwarding
        );
        assert_eq!(
            format!("{}", ConnectionType::PortForwarding),
            "PortForwarding"
        );
        assert!(ConnectionType::all().contains(&ConnectionType::PortForwarding));
    }

    #[test]
    fn connection_type_remote_desktop_methods() {
        assert_eq!(ConnectionType::Rdp.label(), "RDP");
        assert_eq!(ConnectionType::Vnc.label(), "VNC");
        assert_eq!(ConnectionType::from_str("Rdp"), ConnectionType::Rdp);
        assert_eq!(ConnectionType::from_str("Vnc"), ConnectionType::Vnc);
        assert_eq!(format!("{}", ConnectionType::Rdp), "Rdp");
        assert_eq!(format!("{}", ConnectionType::Vnc), "Vnc");
        assert!(ConnectionType::all().contains(&ConnectionType::Rdp));
        assert!(ConnectionType::all().contains(&ConnectionType::Vnc));
    }

    #[test]
    fn stored_connection_remote_desktop_uses_remote_desktop_params_shape() {
        let params = RemoteDesktopParams {
            protocol: RemoteDesktopProtocol::Rdp,
            host: "10.2.178.12".to_string(),
            port: 3389,
            username: Some("administrator".to_string()),
            password: Some("secret".to_string()),
            domain: Some("corp".to_string()),
            read_only: false,
            audio_playback: false,
            proxy: None,
            credential_reference: None,
            backend_preference: RemoteDesktopBackendPreference::Canvas,
            rdp: None,
        };

        let conn = StoredConnection::new_remote_desktop("win-rdp".to_string(), params, Some(42));

        assert_eq!(conn.connection_type, ConnectionType::Rdp);
        assert_eq!(conn.workspace_id, Some(42));
        let parsed = conn
            .to_remote_desktop_params()
            .expect("RDP params parse as RemoteDesktopParams");
        assert_eq!(parsed.protocol, RemoteDesktopProtocol::Rdp);
        assert_eq!(parsed.host, "10.2.178.12");
        assert_eq!(parsed.port, 3389);
        assert_eq!(parsed.username.as_deref(), Some("administrator"));
        assert_eq!(parsed.domain.as_deref(), Some("corp"));
        let raw_params =
            serde_json::from_str::<Value>(&conn.params).expect("RDP params parse as JSON");
        assert!(raw_params.get("width").is_none());
        assert!(raw_params.get("height").is_none());
        assert!(raw_params.get("backend_preference").is_none());
        assert_eq!(RemoteDesktopProtocol::Vnc.default_port(), 5900);
    }

    #[test]
    fn remote_desktop_params_deserialize_legacy_json_without_proxy() {
        let json = r#"{
            "protocol":"Rdp",
            "host":"10.0.0.8",
            "port":3389,
            "username":null,
            "password":null,
            "domain":null,
            "read_only":false
        }"#;

        let params: RemoteDesktopParams = serde_json::from_str(json).unwrap();

        assert!(params.proxy.is_none());
        assert!(!params.audio_playback);
        assert_eq!(
            RemoteDesktopBackendPreference::Canvas,
            params.backend_preference
        );
    }

    #[test]
    fn remote_desktop_params_round_trip_preserves_audio_playback() {
        let json = r#"{
            "protocol":"Rdp",
            "host":"10.0.0.8",
            "port":3389,
            "username":null,
            "password":null,
            "domain":null,
            "read_only":false,
            "audio_playback":true
        }"#;

        let params: RemoteDesktopParams = serde_json::from_str(json).unwrap();
        assert!(params.audio_playback);

        let restored: RemoteDesktopParams =
            serde_json::from_str(&serde_json::to_string(&params).unwrap()).unwrap();
        assert!(restored.audio_playback);
    }

    #[test]
    fn remote_desktop_params_round_trip_preserves_backend_preference() {
        let json = r#"{
            "protocol":"Rdp",
            "host":"10.0.0.8",
            "port":3389,
            "username":null,
            "password":null,
            "domain":null,
            "read_only":false,
            "backend_preference":"windows_native"
        }"#;

        let params: RemoteDesktopParams = serde_json::from_str(json).unwrap();
        assert_eq!(
            RemoteDesktopBackendPreference::WindowsNative,
            params.backend_preference
        );

        let restored: RemoteDesktopParams =
            serde_json::from_str(&serde_json::to_string(&params).unwrap()).unwrap();
        assert_eq!(
            RemoteDesktopBackendPreference::WindowsNative,
            restored.backend_preference
        );
    }

    #[test]
    fn remote_desktop_params_round_trip_preserves_explicit_auto_backend() {
        let json = r#"{
            "protocol":"Rdp",
            "host":"10.0.0.8",
            "port":3389,
            "username":null,
            "password":null,
            "domain":null,
            "read_only":false,
            "backend_preference":"auto"
        }"#;

        let params: RemoteDesktopParams = serde_json::from_str(json).unwrap();
        let serialized = serde_json::to_value(&params).unwrap();
        assert_eq!(Some("auto"), serialized["backend_preference"].as_str());

        let restored: RemoteDesktopParams = serde_json::from_value(serialized).unwrap();
        assert_eq!(
            RemoteDesktopBackendPreference::Auto,
            restored.backend_preference
        );
    }

    #[test]
    fn remote_desktop_params_round_trip_preserves_proxy() {
        let params = RemoteDesktopParams {
            protocol: RemoteDesktopProtocol::Vnc,
            host: "10.0.0.9".to_string(),
            port: 5900,
            username: None,
            password: Some("vnc-secret".to_string()),
            domain: None,
            read_only: true,
            audio_playback: false,
            proxy: Some(ProxyConfig {
                proxy_type: ProxyType::Socks5,
                host: "proxy.example.com".to_string(),
                port: 1080,
                username: Some("alice".to_string()),
                password: Some("proxy-secret".to_string()),
                credential_reference: None,
            }),
            credential_reference: None,
            backend_preference: RemoteDesktopBackendPreference::Auto,
            rdp: None,
        };

        let json = serde_json::to_string(&params).unwrap();
        let restored: RemoteDesktopParams = serde_json::from_str(&json).unwrap();

        assert_eq!(
            Some("proxy.example.com"),
            restored.proxy.as_ref().map(|proxy| proxy.host.as_str())
        );
    }

    #[test]
    fn serial_enums_defaults_and_labels() {
        assert_eq!(SerialParity::default(), SerialParity::None);
        assert_eq!(SerialFlowControl::default(), SerialFlowControl::None);
        assert_eq!(SerialParity::all().len(), 3);
        assert_eq!(SerialFlowControl::all().len(), 3);
        assert_eq!(SerialParity::Odd.label(), "Odd");
        assert_eq!(SerialParity::Even.label(), "Even");
        assert_eq!(SerialFlowControl::Software.label(), "XON/XOFF");
        assert_eq!(SerialFlowControl::Hardware.label(), "RTS/CTS");
    }

    #[test]
    fn ssh_auth_method_agent_serialize_deserialize() {
        let auth = SshAuthMethod::Agent { endpoint: None };
        let json = serde_json::to_string(&auth).expect("Agent 认证方式应可序列化");
        assert_eq!(json, "\"Agent\"", "默认配置应保持旧序列化格式");

        let parsed: SshAuthMethod =
            serde_json::from_str(&json).expect("旧版 Agent 认证方式应可反序列化");
        assert!(matches!(parsed, SshAuthMethod::Agent { endpoint: None }));
    }

    #[test]
    fn ssh_auth_method_agent_endpoint_round_trips() {
        let endpoint = "~/.1password/agent.sock".to_string();
        let auth = SshAuthMethod::Agent {
            endpoint: Some(endpoint.clone()),
        };

        let json = serde_json::to_string(&auth).expect("自定义 Agent 端点应可序列化");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({ "Agent": { "endpoint": endpoint.clone() } })
        );
        let parsed: SshAuthMethod =
            serde_json::from_str(&json).expect("自定义 Agent 端点应可反序列化");

        assert!(matches!(
            parsed,
            SshAuthMethod::Agent {
                endpoint: Some(ref saved)
            } if saved == &endpoint
        ));

        let chain = SshAuthMethod::Chain(vec![auth]);
        let chain_json = serde_json::to_string(&chain).expect("认证链应可序列化");
        let parsed_chain: SshAuthMethod =
            serde_json::from_str(&chain_json).expect("含自定义 Agent 的认证链应可反序列化");
        assert_eq!(parsed_chain.agent_endpoint(), Some(endpoint.as_str()));
    }

    #[test]
    fn ssh_auth_method_pageant_serialize_deserialize() {
        let auth = SshAuthMethod::Pageant;
        let json = serde_json::to_string(&auth).expect("Pageant 认证方式应可序列化");
        assert_eq!(json, "\"Pageant\"");

        let parsed: SshAuthMethod =
            serde_json::from_str(&json).expect("Pageant 认证方式应可反序列化");
        assert!(matches!(parsed, SshAuthMethod::Pageant));
    }

    #[test]
    fn ssh_auth_method_auto_publickey_serialize_deserialize() {
        let auth = SshAuthMethod::AutoPublicKey;
        let json = serde_json::to_string(&auth).expect("自动公钥认证方式应可序列化");
        let parsed: SshAuthMethod =
            serde_json::from_str(&json).expect("自动公钥认证方式应可反序列化");
        assert!(matches!(parsed, SshAuthMethod::AutoPublicKey));
    }

    #[test]
    fn ssh_auth_method_none_serialize_deserialize() {
        let auth = SshAuthMethod::None;
        let json = serde_json::to_string(&auth).expect("无认证方式应可序列化");
        assert_eq!(json, "\"None\"");
        let parsed: SshAuthMethod = serde_json::from_str(&json).expect("无认证方式应可反序列化");
        assert!(matches!(parsed, SshAuthMethod::None));
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn ssh_os_icon_maps_known_distros_and_defaults_to_penguin() {
        use super::ssh_os_icon;

        assert!(matches!(ssh_os_icon(Some("ubuntu")), IconName::UbuntuColor));
        assert!(matches!(ssh_os_icon(Some("centos")), IconName::CentosColor));
        assert!(matches!(ssh_os_icon(Some("debian")), IconName::DebianColor));
        assert!(matches!(
            ssh_os_icon(Some("almalinux")),
            IconName::AlmalinuxColor
        ));
        assert!(matches!(
            ssh_os_icon(Some("opensuse-leap")),
            IconName::OpensuseColor
        ));
        assert!(matches!(ssh_os_icon(Some("macos")), IconName::MacosColor));
        assert!(matches!(
            ssh_os_icon(Some("windows")),
            IconName::WindowsColor
        ));
        assert!(matches!(ssh_os_icon(Some("docker")), IconName::DockerColor));
        for (id, expected) in [
            ("rhel", IconName::RedhatColor),
            ("redhat", IconName::RedhatColor),
            ("rocky", IconName::RockyColor),
            ("fedora", IconName::FedoraColor),
            ("alpine", IconName::AlpineColor),
            ("arch", IconName::ArchColor),
            ("kali", IconName::KaliColor),
            ("amzn", IconName::AmazonColor),
            ("alinux", IconName::AlinuxColor),
            ("openeuler", IconName::OpenEulerColor),
            ("freebsd", IconName::FreebsdColor),
            ("cisco", IconName::CiscoColor),
            ("juniper", IconName::JuniperColor),
            ("huawei", IconName::HuaweiColor),
            ("h3c", IconName::H3cColor),
            ("hpe", IconName::HpeColor),
            ("mikrotik", IconName::MikrotikColor),
            ("fortinet", IconName::FortinetColor),
            ("paloalto", IconName::PaloaltoColor),
            ("zyxel", IconName::ZyxelColor),
        ] {
            assert!(
                matches!(ssh_os_icon(Some(id)), x if x == expected),
                "{id} 应映射到 {expected:?} 图标"
            );
        }
        assert!(matches!(
            ssh_os_icon(Some("kylin")),
            IconName::LinuxPenguinColor
        ));
        assert!(matches!(ssh_os_icon(None), IconName::LinuxPenguinColor));
    }

    #[test]
    fn ssh_params_os_id_round_trips_through_json() {
        let mut params = SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            disabled_jump_server: None,
            sftp_default_directory: None,
            sftp_account: None,
            host: "example.com".to_string(),
            port: 22,
            username: "root".to_string(),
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
            forward_agent: None,
            agent_forward_key: None,
            jump_server: None,
            proxy: None,
            os_id: Some("ubuntu".to_string()),
            icon: None,
            icon_file_path: None,
            account_expect: Default::default(),
            proxy_command: None,
        };
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(json.contains("\"os_id\":\"ubuntu\""));
        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");
        assert_eq!(Some("ubuntu".to_string()), parsed.os_id);

        params.os_id = None;
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(!json.contains("os_id"));
    }

    #[test]
    fn ssh_params_custom_icon_path_round_trips_and_defaults_to_none() {
        let mut params: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧连接缺少自定义图标路径时应可反序列化");
        assert_eq!(params.icon_file_path, None);

        params.icon = Some("ubuntu".to_string());
        params.icon_file_path = Some("/tmp/custom-ssh-icon.svg".to_string());
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");

        assert_eq!(parsed.icon, Some("ubuntu".to_string()));
        assert_eq!(
            parsed.icon_file_path,
            Some("/tmp/custom-ssh-icon.svg".to_string())
        );
    }

    #[test]
    fn ssh_params_legacy_algorithms_are_opt_in_and_round_trip() {
        let mut params: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧连接缺少兼容算法字段时应可反序列化");
        assert_eq!(params.allow_legacy_algorithms, None);
        assert_eq!(params.terminal_encoding, StoredTerminalEncoding::Utf8);

        params.allow_legacy_algorithms = Some(true);
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(json.contains("\"allow_legacy_algorithms\":true"));

        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");
        assert_eq!(parsed.allow_legacy_algorithms, Some(true));
    }

    #[test]
    fn ssh_params_proxy_command_round_trips_and_legacy_json_defaults_none() {
        let legacy: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧连接缺少 ProxyCommand 字段时应可反序列化");
        assert!(legacy.proxy_command.is_none());
        let legacy_json = serde_json::to_string(&legacy).expect("SshParams 应可序列化");
        assert!(!legacy_json.contains("proxy_command"));

        let mut params = legacy;
        params.proxy_command = Some("cloudflared access tcp -T %h:%p".to_string());
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(json.contains("proxy_command"));

        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");
        assert_eq!(
            parsed.proxy_command.as_deref(),
            Some("cloudflared access tcp -T %h:%p")
        );
    }

    #[test]
    fn ssh_account_expect_round_trips_and_legacy_json_defaults_empty() {
        let params: SshParams = serde_json::from_value(serde_json::json!({
            "host": "example.com",
            "port": 22,
            "username": "root",
            "auth_method": "Agent",
            "account_expect": {
                "username": {
                    "expect": "(?i)login:",
                    "send": "admin"
                },
                "password": {
                    "expect": "(?i)password:",
                    "send": "secret"
                }
            }
        }))
        .expect("SSH expect 配置应可反序列化");

        let json = serde_json::to_string(&params).expect("SSH expect 配置应可序列化");
        let parsed: SshParams =
            serde_json::from_str(&json).expect("SSH expect 配置应可再次反序列化");
        assert_eq!(parsed.account_expect, params.account_expect);
        assert!(json.contains("\"account_expect\""));

        let legacy: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧 SSH 配置应可反序列化");
        assert!(legacy.account_expect.is_empty());
        let legacy_json = serde_json::to_string(&legacy).expect("旧 SSH 配置应可序列化");
        assert!(!legacy_json.contains("account_expect"));
    }

    #[test]
    fn ssh_params_sftp_account_round_trips_and_legacy_json_defaults_none() {
        let params: SshParams = serde_json::from_value(serde_json::json!({
            "host": "example.com",
            "port": 22,
            "username": "root",
            "auth_method": "Agent",
            "sftp_account": {
                "username": "sftp-user",
                "password": "sftp-secret"
            }
        }))
        .expect("带独立 SFTP 账户的配置应可反序列化");
        assert_eq!(
            params.sftp_account,
            Some(SftpAccount {
                username: "sftp-user".to_string(),
                password: "sftp-secret".to_string(),
            })
        );

        let json = serde_json::to_string(&params).expect("SSH 配置应可序列化");
        assert!(json.contains("\"sftp_account\""));
        let parsed: SshParams = serde_json::from_str(&json).expect("SSH 配置应可再次反序列化");
        assert_eq!(parsed.sftp_account, params.sftp_account);

        let legacy: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧 SSH 配置应可反序列化");
        assert_eq!(legacy.sftp_account, None);
        let legacy_json = serde_json::to_string(&legacy).expect("旧 SSH 配置应可序列化");
        assert!(!legacy_json.contains("sftp_account"));
    }

    #[test]
    fn ssh_params_sftp_default_directory_round_trips_and_legacy_json_defaults_none() {
        let params: SshParams = serde_json::from_value(serde_json::json!({
            "host": "example.com",
            "port": 22,
            "username": "root",
            "auth_method": "Agent",
            "sftp_default_directory": "/data/upload"
        }))
        .expect("带 SFTP 初始目录的配置应可反序列化");
        assert_eq!(
            params.sftp_default_directory,
            Some("/data/upload".to_string())
        );

        let json = serde_json::to_string(&params).expect("SSH 配置应可序列化");
        assert!(json.contains("\"sftp_default_directory\""));

        let parsed: SshParams = serde_json::from_str(&json).expect("SSH 配置应可再次反序列化");
        assert_eq!(parsed.sftp_default_directory, params.sftp_default_directory);

        let legacy: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧 SSH 配置应可反序列化");
        assert_eq!(legacy.sftp_default_directory, None);
        let legacy_json = serde_json::to_string(&legacy).expect("旧 SSH 配置应可序列化");
        assert!(!legacy_json.contains("sftp_default_directory"));
    }

    #[test]
    fn ssh_params_disabled_jump_server_round_trips_and_legacy_json_defaults_none() {
        let params: SshParams = serde_json::from_value(serde_json::json!({
            "host": "example.com",
            "port": 22,
            "username": "root",
            "auth_method": "Agent",
            "disabled_jump_server": {
                "host": "jump.example.com",
                "port": 2222,
                "username": "jump",
                "auth_method": {"Password": {"password": "secret"}}
            }
        }))
        .expect("带停用跳板机配置的参数应可反序列化");
        let stash = params
            .disabled_jump_server
            .as_ref()
            .expect("停用跳板机配置应存在");
        assert_eq!(stash.host, "jump.example.com");
        assert_eq!(stash.port, 2222);

        let json = serde_json::to_string(&params).expect("SSH 配置应可序列化");
        assert!(json.contains("\"disabled_jump_server\""));

        let parsed: SshParams = serde_json::from_str(&json).expect("SSH 配置应可再次反序列化");
        let parsed_stash = parsed
            .disabled_jump_server
            .as_ref()
            .expect("序列化往返后停用跳板机配置应保留");
        assert_eq!(parsed_stash.host, stash.host);
        assert_eq!(parsed_stash.port, stash.port);
        assert_eq!(parsed_stash.username, stash.username);

        let legacy: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧 SSH 配置应可反序列化");
        assert!(legacy.disabled_jump_server.is_none());
        let legacy_json = serde_json::to_string(&legacy).expect("旧 SSH 配置应可序列化");
        assert!(!legacy_json.contains("disabled_jump_server"));
    }

    #[test]
    fn ssh_params_isolate_session_defaults_to_shared_and_round_trips() {
        let legacy: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧 SSH 配置缺少独立会话字段时应可反序列化");
        assert!(
            !legacy.isolate_session_enabled(),
            "旧连接默认仍与其他标签共享 SSH 连接"
        );
        let legacy_json = serde_json::to_string(&legacy).expect("旧 SSH 配置应可序列化");
        assert!(
            !legacy_json.contains("isolate_session"),
            "未开启独立会话时不应落库该字段"
        );

        let mut params = legacy;
        params.isolate_session = Some(true);
        let json = serde_json::to_string(&params).expect("SSH 配置应可序列化");
        assert!(json.contains("\"isolate_session\":true"));

        let parsed: SshParams = serde_json::from_str(&json).expect("SSH 配置应可再次反序列化");
        assert!(parsed.isolate_session_enabled(), "开启后应保持独立会话");
    }

    #[test]
    fn ssh_params_credential_prompt_policy_is_backward_compatible() {
        let mut params: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":{"Password":{"password":"secret"}}}"#,
        )
        .expect("旧连接缺少凭据策略字段时应可反序列化");
        assert!(!params.prompts_for_username());
        assert!(!params.prompts_for_password());
        assert!(params.keyboard_interactive_enabled());

        params.prompt_username = Some(true);
        params.prompt_password = Some(false);
        params.keyboard_interactive = Some(false);
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(json.contains("\"prompt_username\":true"));
        assert!(json.contains("\"prompt_password\":false"));
        assert!(json.contains("\"keyboard_interactive\":false"));

        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");
        assert!(parsed.prompts_for_username());
        assert!(!parsed.prompts_for_password());
        assert!(!parsed.keyboard_interactive_enabled());
    }

    #[test]
    fn stored_ssh_connection_clears_prompted_credentials() {
        let params: SshParams = serde_json::from_value(serde_json::json!({
            "host": "example.com",
            "port": 22,
            "username": "temporary-user",
            "auth_method": {
                "Password": {
                    "password": "temporary-password"
                }
            },
            "prompt_username": true,
            "prompt_password": true,
            "keyboard_interactive": true
        }))
        .expect("测试 SSH 参数应有效");

        let connection = StoredConnection::new_ssh(String::new(), params, None);
        assert_eq!(connection.name, "example.com:22");
        assert!(!connection.params.contains("temporary-user"));
        assert!(!connection.params.contains("temporary-password"));

        let stored = connection.to_ssh_params().expect("持久化参数应可读取");
        assert!(stored.username.is_empty());
        assert!(matches!(
            stored.auth_method,
            SshAuthMethod::Password { ref password } if password.is_empty()
        ));
        assert!(stored.prompts_for_username());
        assert!(stored.prompts_for_password());
        assert!(stored.keyboard_interactive_enabled());
    }

    #[test]
    fn ssh_storage_boundary_clears_prompted_credentials_from_raw_params() {
        let mut connection = StoredConnection::new_ssh(
            "example".to_string(),
            SshParams {
                isolate_session: None,
                otp: None,
                remote_file: None,
                disabled_jump_server: None,
                sftp_default_directory: None,
                sftp_account: None,
                host: "example.com".to_string(),
                port: 22,
                username: "stored-user".to_string(),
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
                forward_agent: None,
                agent_forward_key: None,
                jump_server: None,
                proxy: None,
                os_id: None,
                icon: None,
                icon_file_path: None,
                account_expect: Default::default(),
                proxy_command: None,
            },
            None,
        );
        connection.params = serde_json::json!({
            "host": "example.com",
            "port": 22,
            "username": "temporary-user",
            "auth_method": {
                "Password": {
                    "password": "temporary-password"
                }
            },
            "prompt_username": true,
            "prompt_password": true
        })
        .to_string();

        let sanitized = connection.params_for_storage();
        assert!(!sanitized.contains("temporary-user"));
        assert!(!sanitized.contains("temporary-password"));

        let parsed = connection
            .to_ssh_params()
            .expect("读取 SSH 参数时也应清除临时凭据");
        assert!(parsed.username.is_empty());
        assert!(matches!(
            parsed.auth_method,
            SshAuthMethod::Password { ref password } if password.is_empty()
        ));
    }

    #[test]
    fn ssh_terminal_encoding_round_trips_through_json() {
        let mut params: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧连接缺少终端字符集字段时应可反序列化");
        assert_eq!(params.terminal_encoding, StoredTerminalEncoding::Utf8);

        params.terminal_encoding = StoredTerminalEncoding::EucJp;
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(json.contains("\"terminal_encoding\":\"euc_jp\""));

        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");
        assert_eq!(parsed.terminal_encoding, StoredTerminalEncoding::EucJp);
        assert!(StoredTerminalEncoding::all().contains(&StoredTerminalEncoding::EucJp));
        assert_eq!(StoredTerminalEncoding::EucJp.label(), "EUC-JP");
    }

    #[test]
    fn ssh_terminal_type_defaults_and_round_trips_through_json() {
        let mut params: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent"}"#,
        )
        .expect("旧连接缺少终端类型字段时应可反序列化");
        assert_eq!(params.terminal_type, StoredTerminalType::Xterm256Color);

        let default_json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(!default_json.contains("terminal_type"));

        params.terminal_type = StoredTerminalType::Xterm;
        let json = serde_json::to_string(&params).expect("SshParams 应可序列化");
        assert!(json.contains("\"terminal_type\":\"xterm\""));

        let parsed: SshParams = serde_json::from_str(&json).expect("SshParams 应可反序列化");
        assert_eq!(parsed.terminal_type, StoredTerminalType::Xterm);
        assert_eq!(StoredTerminalType::Xterm.as_str(), "xterm");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn ssh_params_manual_icon_overrides_detected_os() {
        let mut params: SshParams = serde_json::from_str(
            r#"{"host":"example.com","port":22,"username":"root","auth_method":"Agent","os_id":"ubuntu"}"#,
        )
        .expect("SshParams 应可反序列化");
        assert!(matches!(params.os_icon(), IconName::UbuntuColor));

        params.icon = Some("docker".to_string());
        assert!(matches!(params.os_icon(), IconName::DockerColor));

        params.icon = None;
        params.os_id = None;
        assert!(matches!(params.os_icon(), IconName::LinuxPenguinColor));
    }

    #[test]
    fn telnet_params_roundtrip_with_login_script() {
        let params = TelnetParams {
            host: "192.168.1.1".to_string(),
            port: 2323,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            backspace_code: Default::default(),
            login_script: vec![
                TelnetLoginStep {
                    expect: "login:".to_string(),
                    send: "admin".to_string(),
                },
                TelnetLoginStep {
                    expect: "Password:".to_string(),
                    send: "secret".to_string(),
                },
            ],
        };
        let json = serde_json::to_string(&params).expect("TelnetParams 应可序列化");
        let parsed: TelnetParams = serde_json::from_str(&json).expect("TelnetParams 应可反序列化");
        assert_eq!(parsed, params);
    }

    #[test]
    fn telnet_params_defaults_login_script_for_legacy_json() {
        let params: TelnetParams = serde_json::from_str(r#"{"host":"10.0.0.1"}"#)
            .expect("旧 Telnet 连接缺少 login_script 时应可反序列化");
        assert_eq!(params.host, "10.0.0.1");
        assert_eq!(params.port, 23);
        assert_eq!(params.backspace_code, TelnetBackspaceCode::Delete);
        assert!(params.login_script.is_empty());

        let json = serde_json::to_string(&params).expect("TelnetParams 应可序列化");
        assert!(!json.contains("backspace_code"));
        assert!(!json.contains("login_script"));
    }

    #[test]
    fn telnet_params_roundtrip_with_backspace_code() {
        let mut params = TelnetParams::default();
        params.host = "switch.example.com".to_string();
        params.backspace_code = TelnetBackspaceCode::Backspace;

        let json = serde_json::to_string(&params).expect("TelnetParams 应可序列化");
        assert!(json.contains(r#""backspace_code":"backspace""#));

        let parsed: TelnetParams = serde_json::from_str(&json).expect("TelnetParams 应可反序列化");
        assert_eq!(parsed.backspace_code, TelnetBackspaceCode::Backspace);
    }

    #[test]
    fn stored_connection_telnet_roundtrip() {
        let params = TelnetParams {
            host: "switch.example.com".to_string(),
            port: 23,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            backspace_code: Default::default(),
            login_script: vec![TelnetLoginStep {
                expect: "Username:".to_string(),
                send: "admin".to_string(),
            }],
        };
        let conn = StoredConnection::new_telnet(String::new(), params, Some(7));
        assert_eq!(conn.connection_type, ConnectionType::Telnet);
        assert_eq!(conn.name, "switch.example.com:23");
        assert_eq!(conn.workspace_id, Some(7));

        let parsed = conn.to_telnet_params().expect("Telnet 参数应可反序列化");
        assert_eq!(parsed.host, "switch.example.com");
        assert_eq!(parsed.port, 23);
        assert_eq!(parsed.login_script.len(), 1);
        assert_eq!(parsed.login_script[0].expect, "Username:");
        assert_eq!(parsed.login_script[0].send, "admin");
    }

    #[test]
    fn telnet_params_credential_reference_and_prompt_policy_roundtrip() {
        let params = TelnetParams {
            host: "switch.example.com".to_string(),
            port: 23,
            credential_reference: Some(CredentialReference {
                credential_id: 42,
                credential_cloud_id: Some("credential-cloud-id".to_string()),
                username: true,
                password: true,
                private_key: false,
                passphrase: false,
            }),
            prompt_username: Some(true),
            prompt_password: Some(true),
            backspace_code: Default::default(),
            login_script: Vec::new(),
        };

        let json = serde_json::to_string(&params).expect("TelnetParams 应可序列化");
        let parsed: TelnetParams = serde_json::from_str(&json).expect("TelnetParams 应可反序列化");
        assert_eq!(parsed, params);
        assert!(parsed.prompts_for_username());
        assert!(parsed.prompts_for_password());
    }

    #[test]
    fn telnet_login_credentials_fill_only_unambiguous_empty_send_steps() {
        let mut params = TelnetParams {
            host: "switch.example.com".to_string(),
            port: 23,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            backspace_code: Default::default(),
            login_script: vec![
                TelnetLoginStep {
                    expect: r"(?i)(?:login|username)\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: r"(?i)password\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: r"(?i)(?:username|password)\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: "token:".to_string(),
                    send: "explicit".to_string(),
                },
            ],
        };

        params.apply_login_credentials(Some("admin"), Some("secret"));

        assert_eq!(params.login_script[0].send, "admin");
        assert_eq!(params.login_script[1].send, "secret");
        assert!(params.login_script[2].send.is_empty());
        assert_eq!(params.login_script[3].send, "explicit");
    }

    #[test]
    fn telnet_login_credential_prompt_fields_only_include_injectable_empty_steps() {
        let params = TelnetParams {
            host: "switch.example.com".to_string(),
            port: 23,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            backspace_code: Default::default(),
            login_script: vec![
                TelnetLoginStep {
                    expect: r"(?i)(?:login|username)\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: r"(?i)(?:password|passwd|passcode)\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: r"(?i)(?:username|password)\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: r"(?i)login\s*:".to_string(),
                    send: "explicit-user".to_string(),
                },
                TelnetLoginStep {
                    expect: "token:".to_string(),
                    send: String::new(),
                },
            ],
        };

        assert_eq!(params.login_credential_prompt_fields(), (true, true));

        let ambiguous_or_explicit_only = TelnetParams {
            login_script: params.login_script[2..].to_vec(),
            ..params
        };
        assert_eq!(
            ambiguous_or_explicit_only.login_credential_prompt_fields(),
            (false, false)
        );
    }

    #[test]
    fn telnet_expect_credential_kind_requires_a_prompt_shaped_expression() {
        assert_eq!(
            telnet_expect_credential_kind(r"(?i)(?:login|username)\s*[:>]\s*$"),
            Some(TelnetExpectCredentialKind::Username)
        );
        assert_eq!(
            telnet_expect_credential_kind(r"(?i)(?:password|passwd)\s*[:>]\s*$"),
            Some(TelnetExpectCredentialKind::Password)
        );
        assert_eq!(telnet_expect_credential_kind(r"(?i)password expired"), None);
        assert_eq!(
            telnet_expect_credential_kind(r"(?i)username and password are required"),
            None
        );
        assert_eq!(telnet_expect_credential_kind("not_a_password_prompt"), None);
    }

    #[test]
    fn telnet_login_script_send_is_a_sensitive_field() {
        // 参数加解密依赖该字段名识别 Telnet 登录脚本中的
        // 自动发送凭据；不要退回到只识别 password/passphrase/private_key。
        assert!(is_sensitive_field("send"));
        assert!(is_sensitive_field("password"));
        assert!(is_sensitive_field("passphrase"));
    }

    #[test]
    fn connection_type_telnet_methods() {
        assert_eq!(ConnectionType::Telnet.label(), "Telnet");
        assert_eq!(ConnectionType::from_str("Telnet"), ConnectionType::Telnet);
        assert_eq!(format!("{}", ConnectionType::Telnet), "Telnet");
        assert!(ConnectionType::all().contains(&ConnectionType::Telnet));
    }

    fn ssh_params_for_remote_file_tests() -> SshParams {
        SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            host: "ssh.example.com".to_string(),
            port: 22,
            username: "deploy".to_string(),
            auth_method: SshAuthMethod::Password {
                password: "secret".to_string(),
            },
            sftp_account: None,
            sftp_default_directory: None,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            keyboard_interactive: None,
            terminal_encoding: Default::default(),
            terminal_type: Default::default(),
            account_expect: Default::default(),
            connect_timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            default_directory: None,
            init_script: None,
            disable_shell_integration: None,
            x11_forwarding: None,
            allow_legacy_algorithms: None,
            forward_agent: None,
            agent_forward_key: None,
            jump_server: None,
            disabled_jump_server: None,
            proxy: None,
            os_id: None,
            icon: None,
            icon_file_path: None,
            proxy_command: None,
        }
    }

    #[test]
    fn old_ssh_params_default_to_sftp() {
        let params = ssh_params_for_remote_file_tests();
        assert!(params.remote_file.is_none());
        assert_eq!(params.remote_file_protocol(), RemoteFileProtocol::Sftp);
        assert!(params.remote_file_protocol().is_sftp());
        assert!(params.ftp_params().is_none());

        // 连接 JSON 顶层缺少 remote_file 时反序列化也应默认 SFTP。
        let json = serde_json::to_string(&params).expect("serialize SshParams");
        assert!(!json.contains("remote_file"));
        let parsed: SshParams = serde_json::from_str(&json).expect("deserialize SshParams");
        assert_eq!(parsed.remote_file_protocol(), RemoteFileProtocol::Sftp);
    }

    #[test]
    fn ftp_remote_file_params_roundtrip() {
        let mut params = ssh_params_for_remote_file_tests();
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Ftp,
            ftp: Some(FtpParams {
                host: "ftp.example.com".to_string(),
                port: 2121,
                username: "deploy".to_string(),
                password: String::new(),
                credential_reference: None,
                prompt_username: None,
                prompt_password: None,
                passive_mode: true,
                use_tls: false,
                connect_timeout: Some(10),
            }),
        });

        let json = serde_json::to_string(&params).expect("serialize SshParams");
        let parsed: SshParams = serde_json::from_str(&json).expect("deserialize SshParams");
        assert_eq!(parsed.remote_file_protocol(), RemoteFileProtocol::Ftp);
        let ftp = parsed.ftp_params().expect("ftp params present");
        assert_eq!(ftp.host, "ftp.example.com");
        assert_eq!(ftp.port, 2121);
        assert_eq!(ftp.username, "deploy");
        assert!(ftp.passive_mode);
        assert!(!ftp.use_tls);

        // StoredConnection 层的便捷读取。
        let connection = StoredConnection::new_ssh("ftp-host".to_string(), parsed, None);
        assert_eq!(connection.connection_type, ConnectionType::SshSftp);
        assert_eq!(
            connection.remote_file_protocol().expect("protocol"),
            RemoteFileProtocol::Ftp
        );
        let envelope = connection.remote_file_params().expect("params");
        assert_eq!(envelope.protocol, RemoteFileProtocol::Ftp);
        assert!(envelope.ftp.is_some());
    }

    #[test]
    fn scp_remote_file_params_roundtrip() {
        let mut params = ssh_params_for_remote_file_tests();
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Scp,
            ftp: None,
        });

        let json = serde_json::to_string(&params).expect("serialize SshParams");
        assert!(
            json.contains("\"protocol\":\"Scp\""),
            "SCP 协议必须以 Scp 字符串落库：{json}"
        );
        let parsed: SshParams = serde_json::from_str(&json).expect("deserialize SshParams");
        assert_eq!(parsed.remote_file_protocol(), RemoteFileProtocol::Scp);
        assert!(parsed.remote_file_protocol().is_scp());
        assert!(!parsed.remote_file_protocol().is_ftp());
        assert!(parsed.ftp_params().is_none());

        let connection = StoredConnection::new_ssh("scp-host".to_string(), parsed, None);
        assert_eq!(
            connection.remote_file_protocol().expect("protocol"),
            RemoteFileProtocol::Scp
        );
        let envelope = connection.remote_file_params().expect("params");
        assert_eq!(envelope.protocol, RemoteFileProtocol::Scp);
        assert!(envelope.ftp.is_none());
    }

    #[test]
    fn ftp_protocol_requires_ftp_params() {
        // 协议声明为 FTP 但缺 ftp 参数：模型层可见 ftp_params() 为 None，
        // 上层必须返回明确错误而不是静默回退 SFTP。
        let mut params = ssh_params_for_remote_file_tests();
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Ftp,
            ftp: None,
        });
        assert_eq!(params.remote_file_protocol(), RemoteFileProtocol::Ftp);
        assert!(params.ftp_params().is_none());

        // SFTP 协议默认不携带 ftp 参数。
        let mut sftp_params = ssh_params_for_remote_file_tests();
        sftp_params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Sftp,
            ftp: None,
        });
        assert_eq!(sftp_params.remote_file_protocol(), RemoteFileProtocol::Sftp);
        assert!(sftp_params.ftp_params().is_none());
    }

    fn ftp_params_for_storage_tests() -> FtpParams {
        FtpParams {
            host: "ftp.example".to_string(),
            port: 21,
            username: "ftp-user".to_string(),
            password: "ftp-secret".to_string(),
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            passive_mode: true,
            use_tls: false,
            connect_timeout: None,
        }
    }

    #[test]
    fn sanitize_for_storage_clears_nested_ftp_prompt_credentials() {
        let mut params = ssh_params_for_remote_file_tests();
        let mut ftp = ftp_params_for_storage_tests();
        ftp.prompt_username = Some(true);
        ftp.prompt_password = Some(true);
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Ftp,
            ftp: Some(ftp),
        });

        params.sanitize_for_storage();

        let ftp = params.ftp_params().expect("ftp params");
        assert_eq!(ftp.username, "", "FTP prompt 用户名不应持久化");
        assert_eq!(ftp.password, "", "FTP prompt 密码不应持久化");
        // SSH 顶层凭据不受嵌套 FTP prompt 标志影响。
        assert_eq!(params.username, "deploy");
    }

    #[test]
    fn sanitize_for_storage_keeps_nested_ftp_credentials_without_prompt_flags() {
        let mut params = ssh_params_for_remote_file_tests();
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Ftp,
            ftp: Some(ftp_params_for_storage_tests()),
        });

        params.sanitize_for_storage();

        let ftp = params.ftp_params().expect("ftp params");
        assert_eq!(ftp.username, "ftp-user");
        assert_eq!(ftp.password, "ftp-secret");
    }

    #[test]
    fn params_for_storage_clears_nested_ftp_prompt_credentials() {
        let mut params = ssh_params_for_remote_file_tests();
        let mut ftp = ftp_params_for_storage_tests();
        ftp.prompt_password = Some(true);
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Ftp,
            ftp: Some(ftp),
        });
        let connection = StoredConnection::new_ssh("ftp-over-ssh".to_string(), params, None);

        let stored = connection.params_for_storage();
        let params: SshParams = serde_json::from_str(&stored).unwrap();
        let ftp = params.ftp_params().expect("ftp params");
        assert_eq!(ftp.username, "ftp-user", "未启用 prompt 的字段保留");
        assert_eq!(ftp.password, "", "启用了 prompt 的密码应被清除");
    }

    #[test]
    fn ftp_connection_type_round_trips_and_defaults_name() {
        let connection =
            StoredConnection::new_ftp(String::new(), ftp_params_for_storage_tests(), None);
        assert_eq!(connection.connection_type, ConnectionType::Ftp);
        assert_eq!(connection.name, "ftp-user@ftp.example:21");

        let parsed = connection.to_ftp_params().expect("ftp params");
        assert_eq!(parsed.host, "ftp.example");
        assert_eq!(parsed.port, 21);
        assert_eq!(parsed.username, "ftp-user");
        assert_eq!(parsed.password, "ftp-secret");
        assert!(parsed.passive_mode);
        assert!(!parsed.use_tls);
    }

    #[test]
    fn ftp_connection_for_storage_clears_prompt_credentials() {
        let mut ftp = ftp_params_for_storage_tests();
        ftp.prompt_password = Some(true);
        let connection = StoredConnection::new_ftp("测试 FTP".to_string(), ftp, None);

        let params: FtpParams = serde_json::from_str(&connection.params_for_storage()).unwrap();
        assert_eq!(params.username, "ftp-user", "未启用 prompt 的字段保留");
        assert_eq!(params.password, "", "启用了 prompt 的密码应被清除");
    }

    #[test]
    fn ftp_connection_encrypt_and_decrypt_params_round_trips() {
        let _crypto_guard = crate::crypto::crypto_test_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crypto::set_master_key_for_session("ftp-connection-test-key").unwrap();
        let connection = StoredConnection::new_ftp(
            "测试 FTPS".to_string(),
            ftp_params_for_storage_tests(),
            None,
        );

        let encrypted = connection.try_encrypt_params().expect("encrypt params");
        let value: Value = serde_json::from_str(&encrypted).unwrap();
        assert_eq!(
            value["password"].as_str().map(|p| p.starts_with("ENC:")),
            Some(true)
        );

        let mut stored = connection.clone();
        stored.params = encrypted;
        let decrypted: FtpParams = serde_json::from_str(&stored.decrypt_params()).unwrap();
        assert_eq!(decrypted.password, "ftp-secret");
    }

    #[test]
    fn effective_open_mode_defaults_by_connection_type() {
        let ssh = StoredConnection::new_ssh(
            "ssh".to_string(),
            SshParams {
                isolate_session: None,
                otp: None,
                remote_file: None,
                sftp_default_directory: None,
                disabled_jump_server: None,
                sftp_account: None,
                host: "h".to_string(),
                port: 22,
                username: "u".to_string(),
                auth_method: SshAuthMethod::Password {
                    password: "p".to_string(),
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
                forward_agent: None,
                agent_forward_key: None,
                jump_server: None,
                proxy: None,
                os_id: None,
                icon: None,
                icon_file_path: None,
                account_expect: Default::default(),
                proxy_command: None,
            },
            None,
        );
        assert_eq!(ssh.effective_open_mode(), PreferredOpenMode::Terminal);

        let ftp =
            StoredConnection::new_ftp("ftp".to_string(), ftp_params_for_storage_tests(), None);
        assert_eq!(ftp.effective_open_mode(), PreferredOpenMode::DualPane);
    }

    #[test]
    fn preferred_open_mode_round_trips_through_serde() {
        let mut connection =
            StoredConnection::new_ftp("ftp".to_string(), ftp_params_for_storage_tests(), None);
        connection.preferred_open_mode = Some(PreferredOpenMode::Terminal);

        let json = serde_json::to_string(&connection).expect("serialize connection");
        assert!(json.contains("preferred_open_mode"));
        let restored: StoredConnection = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            restored.preferred_open_mode,
            Some(PreferredOpenMode::Terminal)
        );
        assert_eq!(restored.effective_open_mode(), PreferredOpenMode::Terminal);
    }

    #[test]
    fn preferred_open_mode_absent_keeps_type_default() {
        let connection =
            StoredConnection::new_ftp("ftp".to_string(), ftp_params_for_storage_tests(), None);
        assert_eq!(connection.preferred_open_mode, None);
        // 旧版云同步/数据库 JSON 不携带该字段时反序列化为 None
        let legacy = serde_json::to_string(&connection).expect("serialize");
        let value: Value = serde_json::from_str(&legacy).unwrap();
        assert!(value.get("preferred_open_mode").is_none());
        let restored: StoredConnection = serde_json::from_str(&legacy).expect("deserialize");
        assert_eq!(restored.effective_open_mode(), PreferredOpenMode::DualPane);
    }

    #[test]
    fn elevation_expect_is_disabled_by_default() {
        let default = SshElevationExpect::default();
        assert!(default.is_empty(), "默认配置不携带任何信息");
        // 默认关闭：即使登录方式本身知道密码，也要用户显式开启才会自动应答。
        assert_eq!(
            default.resolve(Some("login-pass")),
            (false, Some("login-pass".into()))
        );
        assert_eq!(default.resolve(None), (false, None));
        assert_eq!(default.resolve(Some("")), (false, Some(String::new())));
    }

    #[test]
    fn elevation_expect_password_alone_does_not_enable_auto_fill() {
        let elevation = SshElevationExpect {
            auto_fill: None,
            password: "root-pass".into(),
        };
        assert_eq!(
            elevation.resolve(Some("login-pass")),
            (false, Some("root-pass".into()))
        );
    }

    #[test]
    fn elevation_expect_prefers_its_own_password() {
        let elevation = SshElevationExpect {
            auto_fill: Some(true),
            password: "root-pass".into(),
        };
        assert_eq!(
            elevation.resolve(Some("login-pass")),
            (true, Some("root-pass".into()))
        );
        assert_eq!(elevation.resolve(None), (true, Some("root-pass".into())));
    }

    #[test]
    fn elevation_expect_respects_an_explicit_opt_out() {
        let elevation = SshElevationExpect {
            auto_fill: Some(false),
            password: String::new(),
        };
        assert_eq!(
            elevation.resolve(Some("login-pass")),
            (false, Some("login-pass".into()))
        );
        assert!(
            !SshAccountExpect {
                elevation,
                ..SshAccountExpect::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn elevation_expect_keeps_the_stored_json_compact() {
        let default = SshAccountExpect::default();
        assert_eq!(
            serde_json::to_value(&default).unwrap(),
            serde_json::json!({})
        );

        let elevation = SshAccountExpect {
            elevation: SshElevationExpect {
                auto_fill: Some(true),
                password: "root-pass".into(),
            },
            ..SshAccountExpect::default()
        };
        assert_eq!(
            serde_json::to_value(&elevation).unwrap(),
            serde_json::json!({
                "elevation": { "auto_fill": true, "password": "root-pass" }
            })
        );
    }

    #[test]
    fn redact_sensitive_params_hides_secrets_but_keeps_readable_fields() {
        let params = serde_json::json!({
            "host": "db.internal",
            "port": 5432,
            "password": "p@ss",
            "nested": { "private_key": "key", "passphrase": "phrase" },
            "login_script": [{ "send": "enable-pass" }],
            "api_password": "token",
            "extra_params": {
                "http_tunnel_password": "basic-secret",
                "http_tunnel_url": "https://db.internal/ntunnel_sqlite.php"
            },
            "secrets": { "api_key": "extension-secret", "region": "cn" },
            "save_password": true
        })
        .to_string();

        let redacted = redact_sensitive_params(&params);
        let value: Value = serde_json::from_str(&redacted).unwrap();

        assert_eq!(value["host"], "db.internal");
        assert_eq!(value["port"], 5432);
        assert_eq!(value["save_password"], true, "非字符串配置不应被改写");
        assert_eq!(value["extra_params"]["http_tunnel_password"], "");
        assert_eq!(
            value["extra_params"]["http_tunnel_url"],
            "https://db.internal/ntunnel_sqlite.php"
        );
        for (pointer, expected) in [
            ("/password", ""),
            ("/nested/private_key", ""),
            ("/nested/passphrase", ""),
            ("/login_script/0/send", ""),
            ("/api_password", ""),
            ("/secrets/api_key", ""),
            ("/secrets/region", ""),
        ] {
            assert_eq!(
                value.pointer(pointer).and_then(Value::as_str),
                Some(expected)
            );
        }
    }

    #[test]
    fn redact_sensitive_params_keeps_invalid_json_unchanged() {
        assert_eq!(redact_sensitive_params("{not json"), "{not json");
    }

    #[test]
    fn decrypt_sensitive_params_with_explicit_key_restores_only_secrets() {
        let params = serde_json::json!({
            "host": "db.internal",
            "password": crypto::encrypt_with_key("p@ss", "source-master"),
            "nested": {"private_key_content": crypto::encrypt_with_key("key", "source-master")},
            "extra_params": {"http_tunnel_password": crypto::encrypt_with_key("basic-secret", "source-master")},
            "save_password": true
        })
        .to_string();
        assert!(has_encrypted_sensitive_fields(&params));

        let decrypted =
            decrypt_sensitive_params_with_key(&params, "source-master").expect("应能解密");
        let value: Value = serde_json::from_str(&decrypted).unwrap();
        assert_eq!(value["host"], "db.internal");
        assert_eq!(value["password"], "p@ss");
        assert_eq!(value["nested"]["private_key_content"], "key");
        assert_eq!(
            value["extra_params"]["http_tunnel_password"],
            "basic-secret"
        );
        assert_eq!(value["save_password"], true);
        assert!(!has_encrypted_sensitive_fields(&decrypted));

        let error = decrypt_sensitive_params_with_key(&params, "wrong-master").unwrap_err();
        assert!(error.to_string().contains("解密失败"), "{error}");
    }

    #[test]
    fn decrypt_sensitive_params_keeps_plaintext_and_invalid_json() {
        let params = r#"{"host":"127.0.0.1","password":"plain"}"#;
        assert!(!has_encrypted_sensitive_fields(params));
        assert_eq!(
            decrypt_sensitive_params_with_key(params, "unused").unwrap(),
            params
        );
        assert!(decrypt_sensitive_params_with_key("{not json", "unused").is_err());
    }
}

#[cfg(test)]
mod environment_tests {
    use super::*;

    #[test]
    fn environment_parses_known_aliases_and_defaults_to_unspecified() {
        assert_eq!(
            DbEnvironment::Production,
            DbEnvironment::from_param("production")
        );
        assert_eq!(
            DbEnvironment::Production,
            DbEnvironment::from_param(" PROD ")
        );
        assert_eq!(DbEnvironment::Staging, DbEnvironment::from_param("test"));
        assert_eq!(DbEnvironment::Development, DbEnvironment::from_param("dev"));
        assert_eq!(DbEnvironment::Unspecified, DbEnvironment::from_param(""));
        assert_eq!(
            DbEnvironment::Unspecified,
            DbEnvironment::from_param("eu-west-1")
        );
    }

    #[test]
    fn environment_reads_the_extra_params_key_and_round_trips() {
        let mut params = std::collections::HashMap::new();
        params.insert(ENVIRONMENT_PARAM.to_string(), "production".to_string());

        let environment = DbEnvironment::from_params(&params);
        assert!(environment.is_production());
        assert_eq!("production", environment.as_param());
        assert_eq!("", DbEnvironment::Unspecified.as_param());
    }

    fn config_with_prompt(prompt: DbCredentialPrompt) -> DbConnectionConfig {
        let mut params = std::collections::HashMap::new();
        if !prompt.as_param().is_empty() {
            params.insert(
                PROMPT_CREDENTIALS_PARAM.to_string(),
                prompt.as_param().to_string(),
            );
        }
        DbConnectionConfig {
            id: "1".to_string(),
            database_type: DatabaseType::MySQL,
            name: "local".to_string(),
            host: "127.0.0.1".to_string(),
            port: 3306,
            username: "saved-user".to_string(),
            password: "saved-password".to_string(),
            credential_reference: None,
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: params,
        }
    }

    #[test]
    fn credential_prompt_parses_known_values() {
        assert_eq!(
            DbCredentialPrompt::Password,
            DbCredentialPrompt::from_param("password")
        );
        assert_eq!(
            DbCredentialPrompt::UsernameAndPassword,
            DbCredentialPrompt::from_param(" BOTH ")
        );
        assert_eq!(
            DbCredentialPrompt::Never,
            DbCredentialPrompt::from_param("something-else")
        );
        assert!(!DbCredentialPrompt::Never.prompts());
        assert!(DbCredentialPrompt::Password.prompts_for_password());
        assert!(!DbCredentialPrompt::Password.prompts_for_username());
        assert!(DbCredentialPrompt::UsernameAndPassword.prompts_for_username());
    }

    #[test]
    fn session_credentials_only_override_the_fields_being_prompted() {
        // 只提示密码：用户名仍用连接里保存的。
        let password_only = config_with_prompt(DbCredentialPrompt::Password)
            .with_session_credentials(&DbSessionCredentials {
                username: Some("typed-user".to_string()),
                password: Some("typed-password".to_string()),
            });
        assert_eq!("saved-user", password_only.username);
        assert_eq!("typed-password", password_only.password);

        // 用户名 + 密码都提示：两个字段都用本次输入。
        let both = config_with_prompt(DbCredentialPrompt::UsernameAndPassword)
            .with_session_credentials(&DbSessionCredentials {
                username: Some("typed-user".to_string()),
                password: Some("typed-password".to_string()),
            });
        assert_eq!("typed-user", both.username);
        assert_eq!("typed-password", both.password);

        // 没开提示：本次输入一律忽略。
        let never = config_with_prompt(DbCredentialPrompt::Never).with_session_credentials(
            &DbSessionCredentials {
                username: Some("typed-user".to_string()),
                password: Some("typed-password".to_string()),
            },
        );
        assert_eq!("saved-user", never.username);
        assert_eq!("saved-password", never.password);
    }
}
