//! 终端侧边栏模块
//!
//! 提供终端视图的侧边栏功能，包括：
//! - 设置面板（搜索、字体、主题）
//! - 快捷命令面板
//! - AI 聊天面板
//! - 文件管理器面板（仅 SSH 终端）

mod broadcast_input_panel;
mod composer_context;
mod connection_notes_panel;
mod extension_panel_state;
pub mod extension_panels;
use extension_panel_state::ExtensionPanelEntry;
pub mod file_manager_panel;
mod history_command_panel;
mod quick_command_panel;
mod remote_path;
mod server_monitor_panel;
mod settings_panel;
pub(crate) mod terminal_input;
mod tmux_panes_panel;
pub(crate) mod tool_dock;

use broadcast_input_panel::{BroadcastInputPanel, BroadcastInputPanelConfig};
use connection_notes_panel::ConnectionNotesPanel;
pub use extension_panels::{
    ExtensionPanelSpec, TerminalExtensionPanelHost, TerminalPanelContext,
    init_terminal_extension_panels, is_extension_panel_maximized, request_extension_panel_maximize,
};
pub use file_manager_panel::{FileManagerPanel, FileManagerPanelEvent};
pub use history_command_panel::{HistoryCommandPanel, HistoryCommandPanelEvent};
pub use quick_command_panel::{QuickCommandPanel, QuickCommandPanelEvent};
pub use server_monitor_panel::{
    HostDiskUsage, HostMonitorSession, HostMonitorSnapshot, HostResourceUsage, ServerMonitorPanel,
    ServerMonitorPanelEvent, probe_host_resource_usage,
};
pub use settings_panel::SettingsPanel;
pub use tmux_panes_panel::{TmuxPanesPanel, TmuxPanesPanelEvent};

use crate::{
    TerminalHighlightRule,
    broadcast_registry::{broadcast_input_registry, init_broadcast_input_registry},
    theme::{TerminalColors, TerminalTheme},
};
use ai_chat_view::{
    AgentChatTheme, AgentChatThemeBase, CodeBlockAction, DefaultAgentChatPanel,
    DefaultAgentChatPanelEvent, LanguageMatcher, MentionItem, build_mentions_from_connections,
    build_resource_catalog, build_sidebar_resource_state,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, Subscription,
    Window, div, px,
};
use gpui_component::{
    ActiveTheme, Icon, Selectable, Sizable, Size, Theme,
    button::{ButtonCustomVariant, ButtonVariants},
    h_flex, v_flex,
};
use one_assets::IconName;
use one_core::layout::TOOLBAR_WIDTH;
use one_core::settings::AppSettings;
use one_core::sidebar_contribution::SidebarPlacement;
use one_core::storage::{
    ConnectionRepository, GlobalStorageState, TerminalHistoryScope, models::StoredConnection,
    traits::Repository,
};
use one_ui::IconSize;
use one_ui::{
    IconButton, IconButtonRole, IconSize as OneIconSize, PanelHeader, PanelHeaderVariant,
};
use rust_i18n::t;
use ssh::SshSessionManager;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use terminal::ReportedWorkingDir;
use terminal::resolve_reported_working_dir;
use terminal::terminal::{SshTerminalConfig, TerminalConnectionKind};
use terminal::tmux::TmuxSessionState;
use workspace_explorer::{
    ExplorerFramePlacement, WorkspaceEditor, WorkspaceExplorer, WorkspaceExplorerConfig,
    WorkspaceExplorerEvent, WorkspaceTheme,
};

pub(crate) fn workspace_theme_from_terminal_colors(
    colors: &TerminalColors,
    application_theme: &gpui_component::Theme,
) -> WorkspaceTheme {
    WorkspaceTheme {
        background: colors.background,
        foreground: colors.foreground,
        muted: colors.muted,
        muted_foreground: colors.muted_foreground,
        border: colors.border,
        accent: colors.accent,
        accent_foreground: colors.accent_foreground,
        // 终端配色没有「选区 / 光标」这两个概念，取应用主题的专用色兜底。
        // 关键是不能用 accent：它贴着终端背景，拿来当选区等于不可见。
        selection: application_theme.selection,
        caret: application_theme.caret,
        danger: application_theme.danger,
        warning: application_theme.warning,
        success: application_theme.success,
    }
}

pub(crate) struct LocalWorkspaceSidebar {
    pub(crate) root: PathBuf,
    pub(crate) editor: Entity<WorkspaceEditor>,
    /// 文件系统后端(本机或容器);与 `WorkspaceEditor` 共用同一个实例。
    pub(crate) backend: Arc<dyn workspace_explorer::WorkspaceBackend>,
}

fn explorer_frame_placement(placement: SidebarPlacement) -> ExplorerFramePlacement {
    match placement {
        SidebarPlacement::Left => ExplorerFramePlacement::Left,
        SidebarPlacement::Right => ExplorerFramePlacement::Right,
        SidebarPlacement::Bottom => ExplorerFramePlacement::Bottom,
    }
}

fn sidebar_placement_from_explorer(placement: ExplorerFramePlacement) -> SidebarPlacement {
    match placement {
        ExplorerFramePlacement::Left => SidebarPlacement::Left,
        ExplorerFramePlacement::Right => SidebarPlacement::Right,
        ExplorerFramePlacement::Bottom => SidebarPlacement::Bottom,
    }
}

fn terminal_ai_system_instruction(connection_kind: TerminalConnectionKind) -> String {
    let (environment, code_language) = match connection_kind {
        TerminalConnectionKind::Local => (
            format!(
                "运行 Navop 的本地 {} 终端；优先遵循当前 shell 与本机平台语法，不要默认假定为 Linux",
                std::env::consts::OS
            ),
            if cfg!(target_os = "windows") {
                "powershell"
            } else {
                "bash"
            },
        ),
        TerminalConnectionKind::Ssh => ("远程 Linux shell 环境".to_string(), "bash"),
        TerminalConnectionKind::Serial => ("串口终端环境".to_string(), "text"),
        TerminalConnectionKind::Telnet => ("Telnet 网络设备终端环境".to_string(), "text"),
    };
    format!(
        r#"你是终端侧边栏中的命令助手，当前目标是{environment}。
请严格遵循以下规则：
1. 当用户请求安装、配置、排查、运维或执行命令时，优先返回可以直接在当前目标终端执行的命令。
2. 所有命令都必须放在 Markdown 代码块中，代码块语言使用 {code_language}。
3. 每个代码块只能包含一条命令，不要在同一个代码块中放多条命令，不要使用 &&、; 或换行把多个命令塞进同一个代码块，除非用户明确要求组合命令。
4. 如果任务需要多步骤，请拆成多个独立代码块，每个代码块只对应一步的一条命令。
5. 解释、注意事项、风险提示、步骤标题必须写在代码块外面，保持简洁。
6. 如果命令依赖 sudo、包管理器或发行版差异，请先简短说明再给命令。
7. 如果用户明确要求其他平台、非命令答案或更详细的解释，再按用户要求调整。
8. 资源作用域里的 cwd / screen / selection 是这台终端此刻的现场：涉及路径或「当前目录」时直接使用，不要猜测，也不要默认 $HOME 或 /root。
9. 需要继承当前目录、已激活虚拟环境、alias/函数或临时环境变量时，用 terminal_exec（即 terminal.exec）；省略 target 时会落到当前终端，正在前台输入时可能返回 Busy，此时不要改用 ssh_exec 去猜目录。若进入 sudo -i / su 等嵌套 shell 后 terminal_exec 一直 Busy，而提示符空闲，可用 terminal_write_command（即 terminal.write_command）直接写入一条命令，再用 terminal_read 读取可见结果。
10. ssh_exec（即 ssh.exec）永远运行在目标终端所连接的那台 SSH 主机上：省略 cwd 会继承目标终端的当前目录。若用户在可见终端里又 ssh 登录了另一台机器（跳板机场景），ssh.exec 到不了那台机器，必须改用 terminal_exec 或 terminal_write_command + terminal_read 在当前可见终端里执行；ssh.exec 只在需要干净后台执行、且目标就是该终端所连主机时使用。
11. 作用域里没有 cwd 时不要假设任何目录：先用 terminal_read 确认现场，或直接询问用户。
12. 作用域里出现 tmux 时，cwd 属于 active pane；用 terminal_tmux_list_panes 查看 pane，用 terminal_tmux_send_keys 向指定 pane 写入。tmux 内 terminal_exec 可能 Busy，这是预期行为；copy-mode 下按键会被 tmux 消费。"#
    )
}

/// 终端侧边栏的对话主题：基础色（含浮层 / 内嵌两个表面层）用终端自有配色，
/// 语义槽（状态色 / 用量档位 / 图表色）仍取应用主题——终端可以有一套自己的底色，
/// 但「危险」到哪都该是那个红。
///
/// 表面层必须跟着终端配色走：终端是深色而应用主题是浅色时，浮层与输入框
/// 若取应用主题就会在深色侧边栏里白成一片。
fn agent_theme_from_terminal_theme(
    theme: &TerminalTheme,
    application_theme: &Theme,
) -> AgentChatTheme {
    let colors = theme.colors();
    AgentChatTheme::from_base_colors(
        AgentChatThemeBase {
            is_dark: theme.is_dark(),
            background: colors.background,
            foreground: colors.foreground,
            muted: colors.muted,
            muted_foreground: colors.muted_foreground,
            border: colors.border,
            panel: colors.muted,
            panel_hover: colors.muted.opacity(0.72),
            accent: colors.accent,
            accent_foreground: colors.accent_foreground,
            code_background: colors.muted,
            code_foreground: colors.foreground,
            table_header: colors.muted,
            table_row: colors.background,
            table_row_alt: colors.muted.opacity(0.35),
            quote_border: colors.border,
            link: colors.accent,
            // gpui-component 的 TextView 选区高亮绘制在文字字形上层（inline.rs
            // Inline::paint），不透明色会完全盖住选中文本；应用主题的选区色在
            // 组件内被钳制到 alpha<=0.3，而终端主题的选区色是不透明的，这里
            // 统一压到同样的半透明水平（暗色 0.3 / 亮色 0.4，保证高亮可见）。
            text_selection: if theme.is_dark() {
                theme.selection.alpha(0.3)
            } else {
                theme.selection.alpha(0.4)
            },
            surface_radius: application_theme.radius,
            // 终端配色里没有独立的浮层 / 输入框色：`muted` 就是这套调色板里
            // 「比底色亮一级」的那个表面，浮层与 inset 容器都用它。
            raised: colors.muted,
            inset: colors.muted,
        },
        application_theme,
    )
}

/// 侧边栏 AI 用连接资源建模的前提：连接有稳定 id，能被工具按资源 id 寻址。
///
/// 临时连接（主页快速连接、`jms://` 跳板机接管）没有 id，资源 id 会退化成
/// `unknown`；此时必须改用正在使用的终端资源，否则 AI 拿到的是一个不可寻址的
/// 连接，只能去资源池里读别的终端，把别人的机器当成当前机器。
fn sidebar_ai_saved_connection(
    stored_connection: Option<&StoredConnection>,
) -> Option<&StoredConnection> {
    stored_connection.filter(|connection| connection.id.is_some())
}

/// 侧边栏 AI 这一轮用哪种资源作为默认目标。分支顺序就是优先级，单独建模是为了
/// 让「临时连接优先用终端」这条规则能被测试钉住，而不是埋在 `if let` 链里。
#[derive(Debug)]
pub(crate) enum SidebarAiTarget<'a> {
    /// 有稳定 id 的保存连接：按连接建模，活动终端由刷新器挂到连接旁边。
    SavedConnection(&'a StoredConnection),
    /// 没有稳定 id 的临时连接、或本地终端：按正在使用的终端建模。
    LiveTerminal(agent_runtime::ResourceRef),
    /// 临时连接但终端资源缺失（终端已断开）：退回连接建模，至少保留连接信息。
    TemporaryConnection(&'a StoredConnection),
    /// 既没有连接也没有终端：空面板。
    Empty,
}

fn sidebar_ai_target<'a>(
    stored_connection: Option<&'a StoredConnection>,
    terminal_resource: Option<agent_runtime::ResourceRef>,
) -> SidebarAiTarget<'a> {
    match (
        sidebar_ai_saved_connection(stored_connection),
        terminal_resource,
        stored_connection,
    ) {
        (Some(connection), _, _) => SidebarAiTarget::SavedConnection(connection),
        (None, Some(resource), _) => SidebarAiTarget::LiveTerminal(resource),
        (None, None, Some(connection)) => SidebarAiTarget::TemporaryConnection(connection),
        (None, None, None) => SidebarAiTarget::Empty,
    }
}

fn build_terminal_ai_context(
    current_connection: &StoredConnection,
    all_connections: &[StoredConnection],
    ai_access_levels: &ai_chat_view::AiAccessLevels,
) -> (
    agent_runtime::AgentResourceScope,
    agent_runtime::ResourceCatalog,
    Vec<MentionItem>,
) {
    let catalog = terminal_ai_connection_catalog(current_connection, all_connections);
    build_sidebar_resource_state(
        current_connection,
        &catalog,
        agent_runtime::DefaultTargetReason::CurrentTerminal,
        ai_access_levels,
    )
}

fn build_live_terminal_ai_context(
    current_terminal: agent_runtime::ResourceRef,
    all_connections: &[StoredConnection],
    ai_access_levels: &ai_chat_view::AiAccessLevels,
) -> (
    agent_runtime::AgentResourceScope,
    agent_runtime::ResourceCatalog,
    Vec<MentionItem>,
) {
    let mut resources = vec![current_terminal.clone()];
    resources.extend(build_resource_catalog(all_connections, ai_access_levels));
    let catalog = agent_runtime::ResourceCatalog::new(resources);
    let scope = agent_runtime::AgentResourceScope::single_default(
        current_terminal.clone(),
        agent_runtime::DefaultTargetReason::CurrentTerminal,
    );
    let detail = std::iter::once("terminal".to_string())
        .chain(current_terminal.aliases.iter().cloned())
        .collect::<Vec<_>>()
        .join(" · ");
    let mut mentions = vec![MentionItem::new(
        current_terminal.id.as_str(),
        current_terminal.label.clone(),
        detail,
        current_terminal.kind.as_str(),
    )];
    mentions.extend(build_mentions_from_connections(
        all_connections,
        ai_access_levels,
    ));
    (scope, catalog, mentions)
}

/// 构造「每轮发送前重建资源上下文」的回调：把终端此刻的现场写进资源池。
///
/// 资源池只在侧边栏创建时构建一次，之后终端的当前目录、是否运行全屏程序、
/// 选中内容都会变；这个回调让每次发送都在主线程上重新读取一份最新状态，
/// 模型本轮就能看到终端现状，不必先调用一次读取工具。
pub(crate) fn live_terminal_resource_refresher(
    terminal: Entity<crate::Terminal>,
    current_terminal: agent_runtime::ResourceRef,
    current_connection: Option<String>,
) -> ai_chat_view::ResourceContextRefresher {
    let terminal = terminal.downgrade();
    Arc::new(move |cx: &App| {
        // 终端已释放时不再刷新，避免读取已释放实体。
        let terminal = terminal.upgrade()?;
        let connections = load_terminal_ai_connections(cx);
        let ai_access_levels = ai_chat_view::load_ai_access_levels(cx);
        let live_scopes = {
            let terminal_ref = terminal.read(cx);
            crate::ai_live_context::live_resource_scopes(terminal_ref)
        };
        let catalog = build_resource_catalog(&connections, &ai_access_levels);
        crate::ai_live_context::build_live_resource_context(
            crate::ai_live_context::LiveContextInputs {
                terminal: &current_terminal,
                live_scopes,
                catalog,
                current_connection: current_connection.as_deref(),
            },
        )
    })
}

/// 构造「终端选中内容随消息发送」的回调。
///
/// 与资源刷新回调分开：刷新回调决定模型「看到什么现场」，这个回调决定用户
/// 明确选中的正文「送进这一轮消息」。选区为空时不附加，消息与用户输入
/// 逐字一致，不会平白多出空块。
pub(crate) fn live_terminal_context_attachment_provider(
    terminal: Entity<crate::Terminal>,
    source_label: String,
) -> ai_chat_view::ContextAttachmentProvider {
    let terminal = terminal.downgrade();
    Arc::new(move |cx: &App| {
        let terminal = terminal.upgrade()?;
        let terminal_ref = terminal.read(cx);
        crate::ai_live_context::selection_attachment(terminal_ref, &source_label)
    })
}

fn terminal_ai_connection_catalog(
    current_connection: &StoredConnection,
    all_connections: &[StoredConnection],
) -> Vec<StoredConnection> {
    let mut catalog = Vec::with_capacity(all_connections.len().max(1));
    catalog.push(current_connection.clone());
    catalog.extend(
        all_connections
            .iter()
            .filter(|connection| !same_connection(connection, current_connection))
            .cloned(),
    );
    catalog
}

fn same_connection(left: &StoredConnection, right: &StoredConnection) -> bool {
    match (left.id, right.id) {
        (Some(left_id), Some(right_id)) => left_id == right_id,
        _ => {
            left.name == right.name
                && left.connection_type == right.connection_type
                && left.params == right.params
        }
    }
}

fn load_terminal_ai_connections(cx: &App) -> Vec<StoredConnection> {
    let Some(storage) = cx.try_global::<GlobalStorageState>() else {
        return Vec::new();
    };
    let Some(repo) = storage.storage.get::<ConnectionRepository>() else {
        return Vec::new();
    };
    repo.list().unwrap_or_else(|error| {
        tracing::warn!(%error, "Failed to load terminal AI connection catalog");
        Vec::new()
    })
}

/// 侧边栏面板类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarPanel {
    /// 本地工作区文件浏览器
    FileExplorer,
    /// 设置面板（搜索 + 字体 + 主题）
    Settings,
    /// 历史命令面板
    HistoryCommand,
    /// AI 聊天面板
    AiChat,
    /// SSH 广播输入面板
    BroadcastInput,
    /// 文件管理器面板（仅 SSH 终端）
    FileManager,
    /// 当前连接的备注与运维笔记
    ConnectionNotes,
    /// 服务器监控面板（仅 SSH 终端）
    ServerMonitor,
    /// tmux session / window / pane 树
    TmuxPanes,
}

impl SidebarPanel {
    pub const ALL: [SidebarPanel; 9] = [
        SidebarPanel::FileExplorer,
        SidebarPanel::Settings,
        SidebarPanel::HistoryCommand,
        SidebarPanel::AiChat,
        SidebarPanel::BroadcastInput,
        SidebarPanel::FileManager,
        SidebarPanel::ConnectionNotes,
        SidebarPanel::ServerMonitor,
        SidebarPanel::TmuxPanes,
    ];

    pub fn all() -> &'static [SidebarPanel] {
        &Self::ALL
    }

    pub fn local_id(&self) -> &'static str {
        match self {
            SidebarPanel::FileExplorer => "terminal.file-explorer",
            SidebarPanel::Settings => "terminal.settings",
            SidebarPanel::HistoryCommand => "terminal.history-command",
            SidebarPanel::AiChat => "terminal.ai-chat",
            SidebarPanel::BroadcastInput => "terminal.broadcast-input",
            SidebarPanel::FileManager => "terminal.file-manager",
            SidebarPanel::ConnectionNotes => "terminal.connection-notes",
            SidebarPanel::ServerMonitor => "terminal.server-monitor",
            SidebarPanel::TmuxPanes => "terminal.tmux-panes",
        }
    }

    /// Returns the semantic monochrome icon shared by rail and panel headers.
    pub fn icon(&self) -> Icon {
        match self {
            SidebarPanel::FileExplorer => Icon::new(IconName::FolderOpen),
            SidebarPanel::Settings => Icon::new(IconName::Settings),
            SidebarPanel::HistoryCommand => Icon::new(IconName::BookOpen),
            SidebarPanel::AiChat => Icon::new(IconName::AILine),
            SidebarPanel::BroadcastInput => Icon::new(IconName::Network),
            SidebarPanel::FileManager => Icon::new(IconName::Folder),
            SidebarPanel::ConnectionNotes => Icon::new(IconName::File),
            SidebarPanel::ServerMonitor => Icon::new(IconName::Monitor),
            SidebarPanel::TmuxPanes => Icon::new(IconName::Terminal),
        }
    }

    /// 获取面板标题
    pub fn title(&self) -> SharedString {
        match self {
            SidebarPanel::FileExplorer => t!("TerminalSidebar.file_explorer"),
            SidebarPanel::Settings => t!("TerminalSidebar.settings"),
            SidebarPanel::HistoryCommand => t!("TerminalSidebar.history_commands"),
            SidebarPanel::AiChat => t!("TerminalSidebar.ai_chat"),
            SidebarPanel::BroadcastInput => t!("TerminalSidebar.broadcast_input"),
            SidebarPanel::FileManager => t!("TerminalSidebar.file_manager"),
            SidebarPanel::ConnectionNotes => t!("TerminalSidebar.connection_notes"),
            SidebarPanel::ServerMonitor => t!("TerminalSidebar.server_monitor"),
            SidebarPanel::TmuxPanes => t!("TerminalSidebar.tmux_panes"),
        }
        .into()
    }

    pub(crate) fn needs_internal_tool_frame_header(&self) -> bool {
        !matches!(
            self,
            SidebarPanel::AiChat | SidebarPanel::FileExplorer | SidebarPanel::FileManager
        )
    }
}

fn terminal_toolbar_icon_button(
    id: SharedString,
    panel: SidebarPanel,
    selected: bool,
    item_size: Size,
    colors: &TerminalColors,
    cx: &App,
) -> IconButton {
    let style = if selected {
        ButtonCustomVariant::new(cx)
            .color(colors.accent)
            .foreground(colors.accent_foreground)
            .hover(colors.accent)
            .active(colors.accent)
    } else {
        ButtonCustomVariant::new(cx)
            .foreground(colors.foreground)
            .hover(colors.muted)
            .active(colors.muted)
    };

    IconButton::new(id, panel.icon())
        .hit_size(item_size)
        .glyph_size(OneIconSize::Small)
        .custom(style)
        .selected(selected)
        .tooltip(panel.title())
}

fn terminal_toolbar_save_as_connection_button(
    sidebar: Entity<TerminalSidebar>,
    colors: &TerminalColors,
    item_size: Size,
    cx: &App,
) -> IconButton {
    let style = ButtonCustomVariant::new(cx)
        .foreground(colors.foreground)
        .hover(colors.muted)
        .active(colors.muted);

    IconButton::new(
        SharedString::from("terminal-toolbar-save-as-connection"),
        IconName::Save,
    )
    .hit_size(item_size)
    .glyph_size(OneIconSize::Small)
    .custom(style)
    .tooltip(t!("TerminalSidebar.save_as_connection").to_string())
    .on_click(move |_, _window, cx| {
        sidebar.update(cx, |sidebar, cx| {
            sidebar.request_save_as_connection(cx);
        });
    })
}

fn terminal_sidebar_available_panels(
    has_file_explorer: bool,
    has_file_manager: bool,
    has_server_monitor: bool,
    has_connection_notes: bool,
    has_tmux_panes: bool,
    history_supported: bool,
    broadcast_supported: bool,
) -> Vec<SidebarPanel> {
    let mut panels = Vec::new();
    if has_file_explorer {
        panels.push(SidebarPanel::FileExplorer);
    }
    // 原始终端侧栏保留 AI 面板；只有 AI 工作台里的终端（WorkspacePane，无内建侧栏）
    // 不出现它。
    panels.extend([SidebarPanel::Settings, SidebarPanel::AiChat]);
    if broadcast_supported {
        panels.push(SidebarPanel::BroadcastInput);
    }
    if has_file_manager {
        panels.push(SidebarPanel::FileManager);
    }
    if has_connection_notes {
        panels.push(SidebarPanel::ConnectionNotes);
    }
    if has_tmux_panes {
        panels.push(SidebarPanel::TmuxPanes);
    }
    if has_server_monitor {
        panels.push(SidebarPanel::ServerMonitor);
    }
    if history_supported {
        panels.push(SidebarPanel::HistoryCommand);
    }
    panels
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolPanelState {
    pub open: bool,
    pub placement: SidebarPlacement,
}

impl Default for ToolPanelState {
    fn default() -> Self {
        Self {
            open: false,
            placement: SidebarPlacement::Right,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TerminalToolDockState {
    panels: Vec<SidebarPanel>,
    states: HashMap<SidebarPanel, ToolPanelState>,
}

impl TerminalToolDockState {
    pub fn new(panels: impl IntoIterator<Item = SidebarPanel>) -> Self {
        let mut seen = HashSet::new();
        let panels = panels
            .into_iter()
            .filter(|panel| seen.insert(*panel))
            .collect::<Vec<_>>();
        let states = panels
            .iter()
            .copied()
            .map(|panel| (panel, ToolPanelState::default()))
            .collect();
        Self { panels, states }
    }

    /// 重算可用面板集合，保留已有面板的展开状态与位置。
    ///
    /// 需要运行时输入凭据的 SSH 连接（临时连接等）在构造侧边栏时还没有
    /// `SshSessionManager`，文件管理器与服务器监控面板只能在凭据就绪后补建，
    /// 因此可用面板集合必须允许在生命周期内变化。
    pub fn update_available_panels(
        &mut self,
        panels: impl IntoIterator<Item = SidebarPanel>,
    ) -> bool {
        let mut seen = HashSet::new();
        let next = panels
            .into_iter()
            .filter(|panel| seen.insert(*panel))
            .collect::<Vec<_>>();
        if next == self.panels {
            return false;
        }
        self.states.retain(|panel, _| next.contains(panel));
        for panel in &next {
            self.states
                .entry(*panel)
                .or_insert_with(ToolPanelState::default);
        }
        self.panels = next;
        true
    }

    pub fn toolbar_visible(&self) -> bool {
        true
    }

    fn close_open_tools_at_placement(
        &mut self,
        placement: SidebarPlacement,
        except: Option<SidebarPanel>,
    ) -> bool {
        let mut changed = false;
        for (panel, state) in self.states.iter_mut() {
            if Some(*panel) != except && state.open && state.placement == placement {
                state.open = false;
                changed = true;
            }
        }
        changed
    }

    pub fn open_tool(&mut self, panel: SidebarPanel) -> bool {
        let Some(placement) = self.states.get(&panel).map(|state| state.placement) else {
            return false;
        };
        let changed = self.close_open_tools_at_placement(placement, Some(panel));
        let Some(state) = self.states.get_mut(&panel) else {
            return changed;
        };
        if state.open {
            return changed;
        }
        state.open = true;
        true
    }

    pub fn close_tool(&mut self, panel: SidebarPanel) -> bool {
        let Some(state) = self.states.get_mut(&panel) else {
            return false;
        };
        if !state.open {
            return false;
        }
        state.open = false;
        true
    }

    pub fn close_all(&mut self) -> bool {
        let mut changed = false;
        for state in self.states.values_mut() {
            if state.open {
                state.open = false;
                changed = true;
            }
        }
        changed
    }

    pub fn toggle_tool(&mut self, panel: SidebarPanel) -> bool {
        if self.is_tool_open(panel) {
            self.close_tool(panel)
        } else {
            self.open_tool(panel)
        }
    }

    pub fn move_tool(&mut self, panel: SidebarPanel, placement: SidebarPlacement) -> bool {
        let Some(is_open) = self.states.get(&panel).map(|state| state.open) else {
            return false;
        };
        let changed = if is_open {
            self.close_open_tools_at_placement(placement, Some(panel))
        } else {
            false
        };
        let Some(state) = self.states.get_mut(&panel) else {
            return changed;
        };
        if state.placement == placement {
            return changed;
        }
        state.placement = placement;
        true
    }

    pub fn is_tool_open(&self, panel: SidebarPanel) -> bool {
        self.states
            .get(&panel)
            .map(|state| state.open)
            .unwrap_or(false)
    }

    pub fn panel_placement(&self, panel: SidebarPanel) -> SidebarPlacement {
        self.states
            .get(&panel)
            .map(|state| state.placement)
            .unwrap_or(SidebarPlacement::Right)
    }

    pub fn open_panels(&self) -> Vec<(SidebarPanel, SidebarPlacement)> {
        self.panels
            .iter()
            .filter_map(|panel| {
                let state = self.states.get(panel)?;
                state.open.then_some((*panel, state.placement))
            })
            .collect()
    }

    pub fn first_open_panel(&self) -> Option<SidebarPanel> {
        self.open_panels().first().map(|(panel, _)| *panel)
    }

    /// 当前可用面板的停靠位置快照（含未展开的面板），用于写回设置。
    pub fn panel_placements(&self) -> Vec<(SidebarPanel, SidebarPlacement)> {
        self.panels
            .iter()
            .map(|panel| (*panel, self.panel_placement(*panel)))
            .collect()
    }

    /// 按持久化的停靠位置复位各面板，返回真正被改动位置的面板。
    ///
    /// 只看已经存在的面板：设置里其它会话的面板（例如 SSH 的文件管理器）
    /// 在这台终端上还没建出来，留给 `update_available_panels` 之后的那次复位。
    pub fn apply_persisted_placements(
        &mut self,
        persisted: &BTreeMap<String, SidebarPlacement>,
    ) -> Vec<SidebarPanel> {
        let mut moved = Vec::new();
        for panel in self.panels.clone() {
            let Some(placement) = persisted.get(panel.local_id()).copied() else {
                continue;
            };
            if self.panel_placement(panel) != placement && self.move_tool(panel, placement) {
                moved.push(panel);
            }
        }
        moved
    }
}

/// 让扩展面板占用 `placement` 这一边：关闭同边其它扩展面板，并让同边内建面板让位。
///
/// 侧边栏遵循「每一边只展示一个面板」（内建与扩展共用一个停靠边），
/// 因此扩展面板打开/移动到这个边时必须先做互斥，否则同一停靠边会有多个
/// `open` 条目而渲染层只取一个，按钮高亮与实际展示内容脱节，
/// 用户点击其它扩展时会表现为「无法切换」。
fn take_placement_for_extension(
    dock: &mut TerminalToolDockState,
    entries: &mut [ExtensionPanelEntry],
    placement: SidebarPlacement,
    except: Option<&str>,
) -> bool {
    let extensions =
        extension_panel_state::close_open_panels_at_placement(entries, placement, except);
    let builtin = dock.close_open_tools_at_placement(placement, None);
    extensions || builtin
}

/// 激活扩展面板并让它独占所属停靠边；返回状态是否发生变化。
fn activate_extension_panel(
    dock: &mut TerminalToolDockState,
    entries: &mut [ExtensionPanelEntry],
    id: &str,
) -> bool {
    let Some(placement) = entries
        .iter()
        .find(|entry| entry.id.as_ref() == id)
        .map(|entry| entry.placement)
    else {
        return false;
    };
    let mut changed = take_placement_for_extension(dock, entries, placement, Some(id));
    if let Some(entry) = entries.iter_mut().find(|entry| entry.id.as_ref() == id) {
        if !entry.open {
            entry.open = true;
            changed = true;
        }
    }
    changed
}

/// 终端侧边栏事件
#[derive(Clone, Debug)]
pub enum TerminalSidebarEvent {
    /// 面板切换
    PanelChanged(Option<SidebarPanel>),
    /// 字体大小变更
    FontSizeChanged(f32),
    /// 行高倍率变更
    LineHeightScaleChanged(f32),
    /// 字体变更
    FontFamilyChanged(String),
    /// 主题变更
    ThemeChanged(TerminalTheme),
    /// 丢弃当前会话的临时覆盖，回到全局默认
    ResetSessionDefaults,
    /// 滚屏历史保留行数变更
    ScrollbackLinesChanged(usize),
    /// 粘贴命令到终端输入区（不自动回车）
    ExecuteCommand(String),
    /// 请求询问 AI
    AskAi,
    /// 粘贴代码到终端（用于AI生成的代码块）
    PasteCodeToTerminal(String),
    /// 光标闪烁变更
    CursorBlinkChanged(bool),
    /// 非 bracketed 模式下，多行粘贴确认开关
    ConfirmMultilinePasteChanged(bool),
    /// 高危命令确认开关
    ConfirmHighRiskCommandChanged(bool),
    /// 选中自动复制开关
    AutoCopyChanged(bool),
    /// 自动补全开关
    AutocompleteChanged(bool),
    /// 弹框候选词开关
    SuggestionPopupChanged(bool),
    /// 弹框候选词背景不透明度（0.5–1.0）
    SuggestionPopupOpacityChanged(f32),
    /// 中键粘贴开关
    MiddleClickPasteChanged(bool),
    /// 右键快速粘贴开关
    RightClickPasteChanged(bool),
    /// SSH 粘贴图片上传开关
    PasteImageUploadChanged(bool),
    /// vim/TUI 滚轮转方向键开关
    VimScrollToArrowKeysChanged(bool),
    /// 选中文本高亮相同内容开关
    SelectionHighlightChanged(bool),
    /// 左边距显示每行到达时间开关
    ShowLineTimestampsChanged(bool),
    /// 左边距显示行号开关
    ShowLineNumbersChanged(bool),
    /// 路径与终端同步开关
    SyncPathChanged(bool),
    /// tmux 控制通道集成开关
    TmuxIntegrationChanged(bool),
    /// 自定义 tmux socket 路径
    TmuxSocketChanged(String),
    /// 自定义高亮规则变更
    CustomHighlightsChanged(Vec<TerminalHighlightRule>),
    /// 在独立页签中打开当前 SSH 连接的 SFTP 文件管理器
    OpenSftp(StoredConnection),
    /// 在终端中 cd 到指定路径
    CdToTerminal(String),
    /// 把当前临时连接保存为正式连接
    SaveAsConnection,
    /// 请求将终端当前工作目录同步到文件管理器
    SyncWorkingDir,
    /// 选择 tmux window
    TmuxSelectWindow(String),
    /// 选择 tmux window 下的 pane
    TmuxSelectPane { window_id: String, pane_id: String },
    /// 在终端标签页的嵌入式远程编辑器中打开或关闭（再次点击）远程文件
    ToggleEmbeddedRemoteEditor(file_manager_panel::EmbeddedRemoteFileRequest),
    /// 本地资源管理栏点击了文件行，由宿主按内置编辑器展示设置决定嵌入式切换或独立浮窗
    LocalFileRowClicked(PathBuf),
}

/// 需要等凭据就绪才能补建的 SSH 工具面板所需的构造输入。
///
/// 临时连接这类“运行时输入凭据”的 SSH 会话在构造侧边栏时还没有
/// `SshSessionManager`，文件管理器与服务器监控面板只能在凭据提交后创建。
#[derive(Clone)]
struct PendingSshToolPanels {
    connection_id: Option<i64>,
    auto_show_server_monitor: bool,
    /// 服务器监控依赖 SSH 会话配置，非 SSH 会话不创建
    ssh_session: bool,
    /// 文件管理器需要完整连接信息（含 host/端口/用户名）
    stored_connection: Option<StoredConnection>,
}

impl PendingSshToolPanels {
    fn is_empty(&self) -> bool {
        self.stored_connection.is_none() && !self.ssh_session
    }
}

/// 扩展面板在设置里的存档键。
///
/// 用 `ext:` 前缀把扩展面板与内建 `SidebarPanel::local_id`（`terminal.settings`
/// 之类）隔开，两类 id 都带点号，不加前缀会撞。
fn extension_panel_placement_key(id: &str) -> String {
    format!("ext:{id}")
}

/// 终端侧边栏组件
pub struct TerminalSidebar {
    /// 终端工具面板 dock 状态
    tool_dock: TerminalToolDockState,
    /// 设置面板
    settings_panel: Entity<SettingsPanel>,
    /// tmux pane 树面板
    tmux_panes_panel: Entity<TmuxPanesPanel>,
    /// 当前是否存在可展示的 tmux session
    tmux_panes_available: bool,
    /// 历史命令面板
    history_command_panel: Option<Entity<HistoryCommandPanel>>,
    /// AI 聊天面板
    ai_chat_panel: Entity<DefaultAgentChatPanel>,
    /// 连接模式下 AI 的默认连接资源 id（本地终端为 `None`）
    ai_connection_resource: Option<String>,
    /// SSH 广播输入面板
    broadcast_input_panel: Option<Entity<BroadcastInputPanel>>,
    /// 文件管理器面板（仅 SSH 终端时创建）
    file_manager_panel: Option<Entity<FileManagerPanel>>,
    /// 当前连接的备注与运维笔记
    connection_notes_panel: Option<Entity<ConnectionNotesPanel>>,
    /// 本地工作区文件浏览器（仅本地终端时创建）
    file_explorer_panel: Option<Entity<WorkspaceExplorer>>,
    /// 服务器监控面板（仅 SSH 终端时创建）
    server_monitor_panel: Option<Entity<ServerMonitorPanel>>,
    /// 路径与终端同步开关（默认开启）
    sync_path_enabled: bool,
    /// 当前终端对应的连接；临时连接的 `id` 为空，可用于“保存为连接”
    stored_connection: Option<StoredConnection>,
    /// 尚未创建的 SSH 工具面板（凭据就绪后补建）
    pending_ssh_tool_panels: Option<PendingSshToolPanels>,
    /// 扩展面板条目（宿主注入的 nsh 面板；view 惰性创建）
    extension_panels: Vec<ExtensionPanelEntry>,
    /// 侧栏所属终端的“当前连接”，随面板一起交给宿主（页面据此锁定连接）
    extension_panel_context: TerminalPanelContext,
    /// 已原地放大的扩展面板：铺满终端内容区，不新开页签、不换 surface。
    maximized_extension_panel: Option<SharedString>,
    /// 焦点句柄
    focus_handle: FocusHandle,
    /// 终端主题配色（用于侧边栏工具栏）
    colors: TerminalColors,
    /// 订阅句柄
    _subs: Vec<Subscription>,
}

fn subscribe_file_manager_panel(
    cx: &mut Context<TerminalSidebar>,
    panel: &Entity<FileManagerPanel>,
) -> Subscription {
    cx.subscribe(panel, |this, _, event: &FileManagerPanelEvent, cx| {
        this.handle_file_manager_event(event, cx);
    })
}

fn subscribe_server_monitor_panel(
    cx: &mut Context<TerminalSidebar>,
    panel: &Entity<ServerMonitorPanel>,
) -> Subscription {
    cx.subscribe(panel, |this, _, event: &ServerMonitorPanelEvent, cx| {
        this.handle_server_monitor_event(event, cx);
    })
}

impl TerminalSidebar {
    fn handle_file_manager_event(&mut self, event: &FileManagerPanelEvent, cx: &mut Context<Self>) {
        match event {
            FileManagerPanelEvent::Close => {
                self.close_tool(SidebarPanel::FileManager, cx);
            }
            FileManagerPanelEvent::MoveTo(placement) => {
                self.move_tool(SidebarPanel::FileManager, *placement, cx);
            }
            FileManagerPanelEvent::OpenSftp(connection) => {
                cx.emit(TerminalSidebarEvent::OpenSftp(connection.clone()));
            }
            FileManagerPanelEvent::CdToTerminal(path) => {
                cx.emit(TerminalSidebarEvent::CdToTerminal(path.clone()));
            }
            FileManagerPanelEvent::SyncWorkingDir => {
                cx.emit(TerminalSidebarEvent::SyncWorkingDir);
            }
            FileManagerPanelEvent::ToggleFollowTerminalCwd => {
                let enabled = !self.sync_path_enabled;
                self.set_sync_path_enabled(enabled, cx);
                if let Some(fm_panel) = &self.file_manager_panel {
                    fm_panel.update(cx, |panel, cx| {
                        panel.set_follow_terminal_cwd(enabled, cx);
                    });
                }
                cx.emit(TerminalSidebarEvent::SyncPathChanged(enabled));
            }
            FileManagerPanelEvent::ToggleEmbeddedEditor(request) => {
                cx.emit(TerminalSidebarEvent::ToggleEmbeddedRemoteEditor(
                    request.clone(),
                ));
            }
        }
    }

    fn handle_server_monitor_event(
        &mut self,
        event: &ServerMonitorPanelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ServerMonitorPanelEvent::Close => {
                self.close_tool(SidebarPanel::ServerMonitor, cx);
            }
        }
    }

    /// 当前终端是否为需要保存的临时连接（无数据库 ID）。
    pub(crate) fn save_as_connection_available(&self) -> bool {
        self.stored_connection
            .as_ref()
            .is_some_and(|connection| connection.id.is_none())
    }

    /// 临时连接的连接信息；已是正式连接时返回 `None`。
    pub(crate) fn temporary_connection(&self) -> Option<StoredConnection> {
        self.stored_connection
            .as_ref()
            .filter(|connection| connection.id.is_none())
            .cloned()
    }

    /// 当前终端对应的连接；本地终端返回 `None`。
    pub(crate) fn stored_connection(&self) -> Option<StoredConnection> {
        self.stored_connection.clone()
    }

    /// 请求把当前临时连接保存为正式连接。
    pub(crate) fn request_save_as_connection(&self, cx: &mut Context<Self>) {
        if !self.save_as_connection_available() {
            return;
        }
        cx.emit(TerminalSidebarEvent::SaveAsConnection);
    }

    /// AI 面板里的默认连接资源 id（本地终端为 `None`）。
    pub(crate) fn ai_connection_resource(&self) -> Option<String> {
        self.ai_connection_resource.clone()
    }

    /// 注入「每轮发送前重建资源上下文」的回调。
    ///
    /// 让 AI 面板每轮都能看到终端实时状态（当前目录、是否运行全屏程序、
    /// 选中内容），而不是使用面板创建时的快照。
    pub(crate) fn set_ai_resource_context_refresher(
        &mut self,
        refresher: ai_chat_view::ResourceContextRefresher,
        cx: &mut Context<Self>,
    ) {
        self.ai_chat_panel.update(cx, |panel, cx| {
            panel.set_resource_context_refresher(Some(refresher), cx);
        });
    }

    /// 接入「选中正文随消息发送」，AI 面板建好之前也能设置。
    pub(crate) fn set_ai_context_attachment_provider(
        &mut self,
        provider: ai_chat_view::ContextAttachmentProvider,
        cx: &mut Context<Self>,
    ) {
        self.ai_chat_panel.update(cx, |panel, cx| {
            panel.set_context_attachment_provider(Some(provider), cx);
        });
    }

    /// 文件管理器 / 服务器监控面板是否都已可用（或本来就不适用）。
    pub(crate) fn ssh_tool_panels_ready(&self) -> bool {
        let Some(pending) = self.pending_ssh_tool_panels.as_ref() else {
            return true;
        };
        let file_manager_ready =
            pending.stored_connection.is_none() || self.file_manager_panel.is_some();
        let server_monitor_ready = !pending.ssh_session || self.server_monitor_panel.is_some();
        file_manager_ready && server_monitor_ready
    }

    /// 凭据就绪后补建 SSH 工具面板。
    ///
    /// 只补建缺失的面板，重复调用是幂等的；新面板会重新计算工具栏可用项。
    pub(crate) fn install_ssh_tool_panels(
        &mut self,
        session_manager: Arc<SshSessionManager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_ssh_tool_panels.clone() else {
            return;
        };
        let colors = self.colors.clone();
        let mut installed = false;

        let file_manager_connection = pending
            .stored_connection
            .clone()
            .filter(|_| self.file_manager_panel.is_none());
        if let Some(connection) = file_manager_connection {
            let panel = cx.new(|cx| {
                FileManagerPanel::new(
                    connection,
                    session_manager.clone(),
                    colors.clone(),
                    window,
                    cx,
                )
            });
            let sync_path_enabled = self.sync_path_enabled;
            panel.update(cx, |panel, cx| {
                panel.set_follow_terminal_cwd(sync_path_enabled, cx);
            });
            self._subs.push(subscribe_file_manager_panel(cx, &panel));
            self.file_manager_panel = Some(panel);
            installed = true;
        }

        if self.server_monitor_panel.is_none() && pending.ssh_session {
            let panel = cx.new(|cx| {
                ServerMonitorPanel::new(
                    pending.connection_id,
                    session_manager,
                    pending.auto_show_server_monitor,
                    colors,
                    window,
                    cx,
                )
            });
            self._subs.push(subscribe_server_monitor_panel(cx, &panel));
            self.server_monitor_panel = Some(panel);
            installed = true;
        }

        if installed {
            self.refresh_available_panels(cx);
        }
    }

    /// 按当前实际存在的面板刷新工具栏可用项。
    fn refresh_available_panels(&mut self, cx: &mut Context<Self>) -> bool {
        let changed = self
            .tool_dock
            .update_available_panels(terminal_sidebar_available_panels(
                self.file_explorer_panel.is_some(),
                self.file_manager_panel.is_some(),
                self.server_monitor_panel.is_some(),
                self.connection_notes_panel.is_some(),
                self.tmux_panes_available,
                self.history_command_panel.is_some(),
                self.broadcast_input_panel.is_some(),
            ));
        // 扩展面板规格可能随扩展启用/停用变化，一并同步（保留状态）。
        let extension_changed = {
            let specs =
                extension_panels::terminal_extension_panel_specs(&self.extension_panel_context, cx);
            let next = extension_panel_state::sync_extension_panels(
                std::mem::take(&mut self.extension_panels),
                specs,
            );
            let differs = next.len() != self.extension_panels.len()
                || next
                    .iter()
                    .zip(self.extension_panels.iter())
                    .any(|(a, b)| *a.id != *b.id);
            self.extension_panels = next;
            differs
        };
        if changed || extension_changed {
            cx.notify();
        }
        // 后补建的面板（SSH 文件管理器 / 服务器监控）落在默认右侧，
        // 这里再套一次用户上次选好的位置。
        self.restore_tool_panel_placements(cx);
        changed || extension_changed
    }

    pub(crate) fn new(
        connection_id: Option<i64>,
        connection_kind: TerminalConnectionKind,
        stored_connection: Option<StoredConnection>,
        terminal_ai_resource: Option<agent_runtime::ResourceRef>,
        ssh_config: Option<SshTerminalConfig>,
        ssh_session_manager: Option<Arc<SshSessionManager>>,
        local_workspace: Option<LocalWorkspaceSidebar>,
        initial_theme: &TerminalTheme,
        initial_font_size: Pixels,
        initial_font_family: SharedString,
        sync_path_enabled: bool,
        history_scope: Option<TerminalHistoryScope>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let colors = initial_theme.colors();
        let has_file_manager = stored_connection.is_some();
        // 保留一份连接信息：临时连接（`id` 为空）据此支持“保存为连接”。
        let sidebar_connection = stored_connection.clone();
        // 扩展面板绑定这台终端自己的连接：面板里不再提供“切换连接”。
        let extension_panel_context = TerminalPanelContext {
            session_id: terminal_ai_resource
                .as_ref()
                .map(|resource| resource.id.to_string()),
            connection_id: connection_id.or(sidebar_connection.as_ref().and_then(|c| c.id)),
            connection_kind: Some(format!("{connection_kind:?}")),
            label: sidebar_connection
                .as_ref()
                .map(|connection| connection.name.trim().to_string())
                .filter(|name| !name.is_empty()),
        };
        let broadcast_supported = ssh_config.is_some();
        if broadcast_supported {
            init_broadcast_input_registry(cx);
        }
        let history_user = ssh_config
            .as_ref()
            .map(|config| config.ssh_config.username.clone())
            .or_else(|| std::env::var("USER").ok());
        let auto_show_server_monitor = ServerMonitorPanel::load_monitor_enabled(connection_id);
        // 临时连接等需要运行时输入凭据的 SSH 会话在这里还拿不到
        // `SshSessionManager`，文件管理器 / 服务器监控面板要等凭据提交后补建。
        let pending_ssh_tool_panels = PendingSshToolPanels {
            connection_id,
            auto_show_server_monitor,
            ssh_session: ssh_config.is_some(),
            stored_connection: stored_connection.clone(),
        };
        let settings_panel = cx.new(|cx| {
            SettingsPanel::new(
                initial_theme,
                initial_font_size,
                initial_font_family,
                has_file_manager,
                true,
                true,
                true,
                true,
                false,
                true,
                sync_path_enabled,
                true,
                window,
                cx,
            )
        });
        let tmux_panes_panel = cx.new(|cx| TmuxPanesPanel::new(colors.clone(), cx));
        let broadcast_input_panel = broadcast_supported
            .then(|| broadcast_input_registry(cx))
            .flatten()
            .map(|registry| {
                let config = BroadcastInputPanelConfig {
                    registry,
                    colors: colors.clone(),
                };
                cx.new(|cx| BroadcastInputPanel::new(config, window, cx))
            });
        let connection_notes_panel = sidebar_connection
            .as_ref()
            .filter(|connection| connection.id.is_some())
            .map(|connection| {
                cx.new(|cx| {
                    ConnectionNotesPanel::new(connection.clone(), colors.clone(), window, cx)
                })
            });
        let history_command_panel = history_scope.map(|scope| {
            cx.new(|cx| {
                HistoryCommandPanel::new(scope, history_user.clone(), colors.clone(), window, cx)
            })
        });
        // 连接模式下 AI 的默认目标是连接；记下它的资源 id，刷新器据此把
        // 正在使用的这台终端挂到连接旁边（见 `live_terminal_resource_refresher`）。
        let mut ai_connection_resource: Option<String> = None;
        let ai_chat_panel =
            match sidebar_ai_target(stored_connection.as_ref(), terminal_ai_resource.clone()) {
                // 保存连接与临时连接的兜底都按连接建模；活动终端由刷新器补上。
                SidebarAiTarget::SavedConnection(connection)
                | SidebarAiTarget::TemporaryConnection(connection) => {
                    let connections = load_terminal_ai_connections(cx);
                    let ai_access_levels = ai_chat_view::load_ai_access_levels(cx);
                    let (scope, catalog, mentions) =
                        build_terminal_ai_context(connection, &connections, &ai_access_levels);
                    ai_connection_resource = scope
                        .default_target
                        .as_ref()
                        .map(|target| target.resource_id.as_str().to_string());
                    cx.new(|cx| {
                        DefaultAgentChatPanel::new_sidebar_with_scope_and_catalog(
                            scope, catalog, mentions, window, cx,
                        )
                    })
                }
                SidebarAiTarget::LiveTerminal(terminal_resource) => {
                    let connections = load_terminal_ai_connections(cx);
                    let ai_access_levels = ai_chat_view::load_ai_access_levels(cx);
                    let (scope, catalog, mentions) = build_live_terminal_ai_context(
                        terminal_resource,
                        &connections,
                        &ai_access_levels,
                    );
                    cx.new(|cx| {
                        DefaultAgentChatPanel::new_sidebar_with_scope_and_catalog(
                            scope, catalog, mentions, window, cx,
                        )
                    })
                }
                SidebarAiTarget::Empty => cx.new(|cx| DefaultAgentChatPanel::new(window, cx)),
            };

        // 终端侧栏拿不到 AI 工作台那份宿主数据源（它长在 `WorkbenchShell` 上），
        // 不注入的话底栏只剩一颗空的「选择工作区」，分支与 Worktree 永远不出现。
        // 这里按当前工作区自己算一份，口径与工作台一致。
        let composer_context_source =
            composer_context::composer_context_source(ai_chat_panel.downgrade(), cx);
        ai_chat_panel.update(cx, |panel, cx| {
            panel.set_composer_context_source(composer_context_source, cx);
            panel.set_workspace_root(composer_context::current_workspace_root(cx), cx);
        });

        // 仅 SSH 终端（有 StoredConnection）时创建文件管理器面板
        let file_manager_panel =
            stored_connection
                .zip(ssh_session_manager.clone())
                .map(|(conn, manager)| {
                    cx.new(|cx| FileManagerPanel::new(conn, manager, colors.clone(), window, cx))
                });
        if let Some(fm_panel) = &file_manager_panel {
            fm_panel.update(cx, |panel, cx| {
                panel.set_follow_terminal_cwd(sync_path_enabled, cx);
            });
        }
        let file_explorer_panel = local_workspace.map(|workspace| {
            let LocalWorkspaceSidebar {
                root,
                editor,
                backend,
            } = workspace;
            let theme = workspace_theme_from_terminal_colors(&colors, cx.theme());
            cx.new(|cx| {
                WorkspaceExplorer::new(
                    WorkspaceExplorerConfig {
                        root,
                        editor,
                        theme,
                        show_frame_controls: true,
                        backend: Some(backend),
                    },
                    cx,
                )
            })
        });
        let server_monitor_panel = ssh_config
            .zip(ssh_session_manager)
            .map(|(_config, manager)| {
                cx.new(|cx| {
                    ServerMonitorPanel::new(
                        connection_id,
                        manager,
                        auto_show_server_monitor,
                        colors.clone(),
                        window,
                        cx,
                    )
                })
            });

        // 注册 bash/sh 代码块操作，并注入终端专属提示词
        let sidebar_entity = cx.entity();
        let ai_theme = agent_theme_from_terminal_theme(initial_theme, cx.theme());
        ai_chat_panel.update(cx, |panel, cx| {
            panel.set_theme(Some(ai_theme), cx);
            panel.set_sidebar_header_visible(true, cx);
            panel.set_sidebar_frame_controls(true, SidebarPlacement::Right, cx);
            panel.set_system_instruction(Some(terminal_ai_system_instruction(connection_kind)), cx);
            // 注册复制操作（默认已有，这里只是确保）
            // 注册粘贴到终端操作
            if let Some(paste_action) = CodeBlockAction::new("paste-to-terminal")
                .icon(IconName::SquareTerminal)
                .label(t!("TerminalSidebar.paste_to_terminal").to_string())
                .matcher(LanguageMatcher::shell())
                .on_click({
                    let sidebar = sidebar_entity.clone();
                    move |code, _lang, _window, cx| {
                        sidebar.update(cx, |_this, cx| {
                            cx.emit(TerminalSidebarEvent::PasteCodeToTerminal(code.clone()));
                        });
                    }
                })
                .build()
            {
                panel.register_code_block_action(paste_action, cx);
            }
        });

        // 订阅设置面板事件
        let set_sub = cx.subscribe(
            &settings_panel,
            |this, _, event: &settings_panel::SettingsPanelEvent, cx| match event {
                settings_panel::SettingsPanelEvent::Close => {
                    this.close_tool(SidebarPanel::Settings, cx);
                }
                settings_panel::SettingsPanelEvent::ResetSessionDefaults => {
                    cx.emit(TerminalSidebarEvent::ResetSessionDefaults);
                }
                settings_panel::SettingsPanelEvent::FontSizeChanged(size) => {
                    cx.emit(TerminalSidebarEvent::FontSizeChanged(*size));
                }
                settings_panel::SettingsPanelEvent::LineHeightScaleChanged(scale) => {
                    cx.emit(TerminalSidebarEvent::LineHeightScaleChanged(*scale));
                }
                settings_panel::SettingsPanelEvent::FontFamilyChanged(family) => {
                    cx.emit(TerminalSidebarEvent::FontFamilyChanged(family.clone()));
                }
                settings_panel::SettingsPanelEvent::ThemeChanged(theme) => {
                    this.colors = theme.colors();
                    cx.emit(TerminalSidebarEvent::ThemeChanged(theme.clone()));
                }
                settings_panel::SettingsPanelEvent::ScrollbackLinesChanged(lines) => {
                    cx.emit(TerminalSidebarEvent::ScrollbackLinesChanged(*lines));
                }
                settings_panel::SettingsPanelEvent::CursorBlinkChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::CursorBlinkChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::ConfirmMultilinePasteChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::ConfirmMultilinePasteChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::ConfirmHighRiskCommandChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::ConfirmHighRiskCommandChanged(
                        *enabled,
                    ));
                }
                settings_panel::SettingsPanelEvent::AutoCopyChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::AutoCopyChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::AutocompleteChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::AutocompleteChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::SuggestionPopupChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::SuggestionPopupChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::SuggestionPopupOpacityChanged(opacity) => {
                    cx.emit(TerminalSidebarEvent::SuggestionPopupOpacityChanged(
                        *opacity,
                    ));
                }
                settings_panel::SettingsPanelEvent::MiddleClickPasteChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::MiddleClickPasteChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::RightClickPasteChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::RightClickPasteChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::PasteImageUploadChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::PasteImageUploadChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::VimScrollToArrowKeysChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::VimScrollToArrowKeysChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::SelectionHighlightChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::SelectionHighlightChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::ShowLineTimestampsChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::ShowLineTimestampsChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::ShowLineNumbersChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::ShowLineNumbersChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::SyncPathChanged(enabled) => {
                    this.sync_path_enabled = *enabled;
                    if let Some(fm_panel) = &this.file_manager_panel {
                        fm_panel.update(cx, |panel, cx| {
                            panel.set_follow_terminal_cwd(*enabled, cx);
                        });
                    }
                    cx.emit(TerminalSidebarEvent::SyncPathChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::TmuxIntegrationChanged(enabled) => {
                    cx.emit(TerminalSidebarEvent::TmuxIntegrationChanged(*enabled));
                }
                settings_panel::SettingsPanelEvent::TmuxSocketChanged(socket) => {
                    cx.emit(TerminalSidebarEvent::TmuxSocketChanged(socket.clone()));
                }
                settings_panel::SettingsPanelEvent::CustomHighlightsChanged(rules) => {
                    cx.emit(TerminalSidebarEvent::CustomHighlightsChanged(rules.clone()));
                }
            },
        );

        let history_sub = history_command_panel.as_ref().map(|panel| {
            cx.subscribe(
                panel,
                |_this, _, event: &HistoryCommandPanelEvent, cx| match event {
                    HistoryCommandPanelEvent::ExecuteCommand(command) => {
                        cx.emit(TerminalSidebarEvent::ExecuteCommand(command.clone()));
                    }
                },
            )
        });

        // 订阅 AI 聊天面板关闭事件
        let ai_chat_sub = cx.subscribe(
            &ai_chat_panel,
            |this, _, event: &DefaultAgentChatPanelEvent, cx| match event {
                DefaultAgentChatPanelEvent::Close => {
                    this.close_tool(SidebarPanel::AiChat, cx);
                }
                DefaultAgentChatPanelEvent::MoveTo(placement) => {
                    this.move_tool(SidebarPanel::AiChat, *placement, cx);
                }
                // 终端侧栏不承载 AI 工作台，轮次边界、「回到这一轮」、「在 Review 中打开」
                // 与子代理详情面板都由工作台外壳处理。
                DefaultAgentChatPanelEvent::TurnStarted { .. }
                | DefaultAgentChatPanelEvent::TurnFinished { .. }
                | DefaultAgentChatPanelEvent::RestoreTurn { .. }
                | DefaultAgentChatPanelEvent::OpenFileInReview { .. }
                | DefaultAgentChatPanelEvent::OpenTurnReview { .. }
                | DefaultAgentChatPanelEvent::SubagentPanelRequested { .. }
                | DefaultAgentChatPanelEvent::SubagentDetailRequested { .. }
                | DefaultAgentChatPanelEvent::SubagentDetailUpdated { .. } => {}
            },
        );

        let tmux_panes_sub = cx.subscribe(
            &tmux_panes_panel,
            |_this, _, event: &TmuxPanesPanelEvent, cx| match event {
                TmuxPanesPanelEvent::Close => {}
                TmuxPanesPanelEvent::SelectWindow { window_id } => {
                    cx.emit(TerminalSidebarEvent::TmuxSelectWindow(window_id.clone()));
                }
                TmuxPanesPanelEvent::SelectPane { window_id, pane_id } => {
                    cx.emit(TerminalSidebarEvent::TmuxSelectPane {
                        window_id: window_id.clone(),
                        pane_id: pane_id.clone(),
                    });
                }
            },
        );

        let mut subs = vec![set_sub, ai_chat_sub, tmux_panes_sub];
        if let Some(sub) = history_sub {
            subs.push(sub);
        }

        // 订阅文件管理器面板事件
        if let Some(ref fm_panel) = file_manager_panel {
            subs.push(subscribe_file_manager_panel(cx, fm_panel));
        }

        if let Some(ref explorer) = file_explorer_panel {
            let explorer_sub = cx.subscribe(
                explorer,
                |this, _, event: &WorkspaceExplorerEvent, cx| match event {
                    WorkspaceExplorerEvent::Close => {
                        this.close_tool(SidebarPanel::FileExplorer, cx);
                    }
                    WorkspaceExplorerEvent::MoveTo(placement) => {
                        this.move_tool(
                            SidebarPanel::FileExplorer,
                            sidebar_placement_from_explorer(*placement),
                            cx,
                        );
                    }
                    WorkspaceExplorerEvent::SyncTerminalCwd => {
                        cx.emit(TerminalSidebarEvent::SyncWorkingDir);
                    }
                    WorkspaceExplorerEvent::RootChanged(_) => {}
                    // 终端侧栏不消费仓库句柄（它只转发工作目录），无需处理。
                    WorkspaceExplorerEvent::RepositoryChanged => {}
                    WorkspaceExplorerEvent::CommitMessageRequested => {}
                    // 终端侧栏没有独立审阅面板，文档切换事件无需处理。
                    WorkspaceExplorerEvent::DocumentRequested => {}
                    WorkspaceExplorerEvent::FileRowClicked(path) => {
                        cx.emit(TerminalSidebarEvent::LocalFileRowClicked(path.clone()));
                    }
                    // 回滚入口只出现在 AI 工作台的轮次页脚，终端侧栏不渲染它。
                    WorkspaceExplorerEvent::RestorableTurnsChanged { .. } => {}
                    // 「查看改动」入口与轮末自动摆 diff 同理：只有工作台外壳接得住。
                    WorkspaceExplorerEvent::ReviewsChanged { .. }
                    | WorkspaceExplorerEvent::TurnReviewCaptured { .. } => {}
                },
            );
            subs.push(explorer_sub);
        }

        if let Some(ref monitor_panel) = server_monitor_panel {
            subs.push(subscribe_server_monitor_panel(cx, monitor_panel));
        }

        let available_panels = terminal_sidebar_available_panels(
            file_explorer_panel.is_some(),
            file_manager_panel.is_some(),
            server_monitor_panel.is_some(),
            connection_notes_panel.is_some(),
            false,
            history_command_panel.is_some(),
            broadcast_input_panel.is_some(),
        );
        let mut sidebar = Self {
            tool_dock: TerminalToolDockState::new(available_panels),
            settings_panel,
            tmux_panes_panel,
            tmux_panes_available: false,
            history_command_panel,
            ai_chat_panel,
            ai_connection_resource,
            broadcast_input_panel,
            file_manager_panel,
            connection_notes_panel,
            file_explorer_panel,
            server_monitor_panel,
            sync_path_enabled,
            stored_connection: sidebar_connection,
            pending_ssh_tool_panels: (!pending_ssh_tool_panels.is_empty())
                .then_some(pending_ssh_tool_panels),
            extension_panels: extension_panel_state::sync_extension_panels(
                Vec::new(),
                extension_panels::terminal_extension_panel_specs(&extension_panel_context, cx),
            ),
            extension_panel_context,
            maximized_extension_panel: None,
            focus_handle: cx.focus_handle(),
            colors,
            _subs: subs,
        };
        // 放大请求按面板 id 路由，登记这份侧栏（面板页面 `App.maximize()`）。
        extension_panels::register_terminal_sidebar(cx.entity(), cx);
        // 上次用「移动到」选好的停靠位置在设置里，构造时就复位，
        // 否则新建终端会把面板全部拉回默认的右侧。
        sidebar.restore_tool_panel_placements(cx);
        sidebar
    }

    /// 获取当前激活的面板
    pub fn active_panel(&self) -> Option<SidebarPanel> {
        self.tool_dock.first_open_panel()
    }

    /// 设置激活的面板
    pub fn set_active_panel(&mut self, panel: Option<SidebarPanel>, cx: &mut Context<Self>) {
        let ai_chat_was_open = self.tool_dock.is_tool_open(SidebarPanel::AiChat);
        let changed = match panel {
            Some(panel) => self.open_tool_internal(panel, cx),
            None => self.tool_dock.close_all(),
        };
        // 关闭 AI 面板（或整个侧栏）时释放内层视图，连带关闭 ACP 连接与 agent 进程。
        self.release_ai_chat_if_closed(ai_chat_was_open, cx);
        if changed {
            cx.emit(TerminalSidebarEvent::PanelChanged(panel));
            cx.notify();
        }
    }

    /// 切换面板
    pub fn toggle_panel(&mut self, panel: SidebarPanel, cx: &mut Context<Self>) {
        if self.tool_dock.is_tool_open(panel) {
            self.close_tool(panel, cx);
        } else {
            self.open_tool(panel, cx);
        }
    }

    /// 是否显示侧边栏
    pub fn is_visible(&self) -> bool {
        !self.tool_dock.open_panels().is_empty() || self.extension_panels.iter().any(|p| p.open)
    }

    pub fn toolbar_visible(&self) -> bool {
        self.tool_dock.toolbar_visible()
    }

    pub fn is_tool_open(&self, panel: SidebarPanel) -> bool {
        self.tool_dock.is_tool_open(panel)
    }

    pub fn open_tool_panels(&self) -> Vec<(SidebarPanel, SidebarPlacement)> {
        self.tool_dock.open_panels()
    }

    /// 扩展面板当前打开的（键，停靠位置）列表。
    pub fn open_extension_panels(&self) -> Vec<(SharedString, SidebarPlacement)> {
        self.extension_panels
            .iter()
            .filter(|p| p.open)
            .map(|p| (p.id.clone(), p.placement))
            .collect()
    }

    /// 指定扩展面板是否打开。
    pub fn is_extension_panel_open(&self, id: &str) -> bool {
        self.extension_panels
            .iter()
            .any(|p| p.id.as_ref() == id && p.open)
    }

    /// 打开扩展面板（首次打开时经宿主创建视图）。
    pub fn open_extension_panel(&mut self, id: &str, cx: &mut Context<Self>) {
        let ai_chat_was_open = self.tool_dock.is_tool_open(SidebarPanel::AiChat);
        if !self.ensure_extension_panel_view(id, cx) {
            return;
        }
        // 放大的是“某一个面板的视图”，换面板就还原：不把新面板塞进放大的
        // 内容区里（两套 UI 会互相挤）。
        if self.maximized_extension_panel.as_deref() != Some(id) {
            self.maximized_extension_panel = None;
        }
        if self.maximized_extension_panel.as_deref() != Some(id) {
            self.maximized_extension_panel = None;
        }
        if activate_extension_panel(&mut self.tool_dock, &mut self.extension_panels, id) {
            // 扩展面板独占停靠边时会顶掉同边的 AI 面板。
            self.release_ai_chat_if_closed(ai_chat_was_open, cx);
            cx.emit(TerminalSidebarEvent::PanelChanged(None));
            cx.notify();
        }
    }

    /// 关闭扩展面板（不销毁视图，再次打开复用）。
    pub fn close_extension_panel(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(entry) = self
            .extension_panels
            .iter_mut()
            .find(|p| p.id.as_ref() == id)
        {
            if entry.open {
                entry.open = false;
                if self.maximized_extension_panel.as_deref() == Some(id) {
                    self.maximized_extension_panel = None;
                }
                cx.emit(TerminalSidebarEvent::PanelChanged(None));
                cx.notify();
            }
        }
    }

    /// 已原地放大的扩展面板 id（未放大为 `None`）。
    pub fn maximized_extension_panel(&self) -> Option<&SharedString> {
        self.maximized_extension_panel.as_ref()
    }

    /// 切换扩展面板的原地放大状态。
    ///
    /// 放大后面板铺满终端内容区，复用同一个页面实例：不重连、不新开页签，
    /// 再点一次（或关掉这个面板）就还原。
    pub fn toggle_extension_panel_maximized(&mut self, id: &str, cx: &mut Context<Self>) {
        let target = SharedString::from(id);
        if self.maximized_extension_panel.as_ref() == Some(&target) {
            self.restore_extension_panel_maximized(cx);
            return;
        }
        if !self.is_extension_panel_open(&target) {
            return;
        }
        self.maximized_extension_panel = Some(target);
        cx.emit(TerminalSidebarEvent::PanelChanged(None));
        cx.notify();
    }

    /// 退出原地放大（面板回到原来的停靠边）。
    pub fn restore_extension_panel_maximized(&mut self, cx: &mut Context<Self>) {
        if self.maximized_extension_panel.take().is_some() {
            cx.emit(TerminalSidebarEvent::PanelChanged(None));
            cx.notify();
        }
    }

    /// 切换扩展面板。
    pub fn toggle_extension_panel(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.is_extension_panel_open(id) {
            self.close_extension_panel(id, cx);
        } else {
            self.open_extension_panel(id, cx);
        }
    }

    /// 移动扩展面板停靠边。
    pub fn move_extension_panel(
        &mut self,
        id: &str,
        placement: SidebarPlacement,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .extension_panels
            .iter()
            .position(|p| p.id.as_ref() == id)
        else {
            return;
        };
        if self.extension_panels[index].placement == placement {
            return;
        }
        let moved_open = self.extension_panels[index].open;
        let ai_chat_was_open = self.tool_dock.is_tool_open(SidebarPanel::AiChat);
        let freed = if moved_open {
            take_placement_for_extension(
                &mut self.tool_dock,
                &mut self.extension_panels,
                placement,
                Some(id),
            )
        } else {
            false
        };
        self.extension_panels[index].placement = placement;
        if moved_open || freed {
            self.release_ai_chat_if_closed(ai_chat_was_open, cx);
            cx.emit(TerminalSidebarEvent::PanelChanged(None));
            cx.notify();
        }
    }

    /// 确保扩展面板视图存在（不存在时经宿主创建），返回是否可用。
    fn ensure_extension_panel_view(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let has_view = self
            .extension_panels
            .iter()
            .any(|p| p.id.as_ref() == id && p.view.is_some());
        if has_view {
            return true;
        }
        let colors = self.colors.clone();
        let context = self.extension_panel_context.clone();
        let Some(view) = extension_panels::open_terminal_extension_panel(id, &context, &colors, cx)
        else {
            return false;
        };
        match self
            .extension_panels
            .iter_mut()
            .find(|p| p.id.as_ref() == id)
        {
            Some(entry) => {
                entry.view = Some(view);
                true
            }
            None => false,
        }
    }

    /// 扩展面板视图（未创建时 None）。
    pub fn extension_panel_view(&self, id: &str) -> Option<AnyView> {
        self.extension_panels
            .iter()
            .find(|p| p.id.as_ref() == id)
            .and_then(|p| p.view.clone())
    }

    /// 扩展面板标题。
    pub fn extension_panel_title(&self, id: &str) -> Option<SharedString> {
        self.extension_panels
            .iter()
            .find(|p| p.id.as_ref() == id)
            .map(|p| p.title.clone())
    }

    pub fn on_host_activated(&mut self, cx: &mut Context<Self>) {
        if self.tool_dock.is_tool_open(SidebarPanel::AiChat) {
            self.ai_chat_panel.update(cx, |panel, cx| {
                panel.on_sidebar_shown(cx);
            });
        }
    }

    pub fn panel_placement(&self, panel: SidebarPanel) -> SidebarPlacement {
        self.tool_dock.panel_placement(panel)
    }

    /// 各工具面板当前的停靠位置，键与设置里的存档一致（`SidebarPanel::local_id`；
    /// 扩展面板用 `ext:{extension_id}:{panel_id}` 前缀，避免与内建 id 相撞）。
    pub fn tool_panel_placements(&self) -> BTreeMap<String, SidebarPlacement> {
        let mut placements = self
            .tool_dock
            .panel_placements()
            .into_iter()
            .map(|(panel, placement)| (panel.local_id().to_string(), placement))
            .collect::<BTreeMap<_, _>>();
        for (key, placement) in self.extension_panel_placements() {
            placements.insert(key, placement);
        }
        placements
    }

    /// 扩展面板的（存档键，停靠位置）列表。
    pub fn extension_panel_placements(&self) -> BTreeMap<String, SidebarPlacement> {
        self.extension_panels
            .iter()
            .map(|entry| (extension_panel_placement_key(&entry.id), entry.placement))
            .collect()
    }

    /// 扩展面板当前的停靠位置。
    pub fn extension_panel_placement(&self, id: &str) -> Option<SidebarPlacement> {
        self.extension_panels
            .iter()
            .find(|entry| entry.id.as_ref() == id)
            .map(|entry| entry.placement)
    }

    /// 按设置里记录的停靠位置复位扩展面板，返回被移动的面板 id。
    ///
    /// 与内建面板不同，扩展面板可能还没创建视图也能恢复位置（位置是纯状态），
    /// 所以这里不要求 `view` 已存在。
    pub(crate) fn apply_persisted_extension_placements(
        &mut self,
        persisted: &BTreeMap<String, SidebarPlacement>,
    ) -> Vec<SharedString> {
        let mut moved = Vec::new();
        for entry in &mut self.extension_panels {
            let key = extension_panel_placement_key(&entry.id);
            let Some(placement) = persisted.get(&key) else {
                continue;
            };
            if entry.placement != *placement {
                entry.placement = *placement;
                moved.push(entry.id.clone());
            }
        }
        moved
    }

    /// 按设置里记录的停靠位置复位面板（只改位置，不动展开状态）。
    ///
    /// 侧栏构造、补建 SSH 面板、以及设置变更后都会走这里。
    pub(crate) fn restore_tool_panel_placements(&mut self, cx: &mut Context<Self>) {
        let persisted = AppSettings::current(cx).terminal_tool_panel_placements;
        if persisted.is_empty() {
            return;
        }
        let moved = self.tool_dock.apply_persisted_placements(&persisted);
        for panel in &moved {
            let placement = self.tool_dock.panel_placement(*panel);
            self.update_panel_frame_placement(*panel, placement, cx);
            cx.emit(TerminalSidebarEvent::PanelChanged(Some(*panel)));
        }
        let moved_extensions = self.apply_persisted_extension_placements(&persisted);
        if !moved_extensions.is_empty() {
            cx.emit(TerminalSidebarEvent::PanelChanged(None));
        }
        if !moved.is_empty() || !moved_extensions.is_empty() {
            cx.notify();
        }
    }

    pub(crate) fn colors(&self) -> TerminalColors {
        self.colors.clone()
    }

    pub fn panel_view(&self, panel: SidebarPanel) -> Option<AnyView> {
        match panel {
            SidebarPanel::FileExplorer => self
                .file_explorer_panel
                .as_ref()
                .map(|panel| panel.clone().into()),
            SidebarPanel::Settings => Some(self.settings_panel.clone().into()),
            SidebarPanel::HistoryCommand => self
                .history_command_panel
                .as_ref()
                .map(|panel| panel.clone().into()),
            SidebarPanel::AiChat => Some(self.ai_chat_panel.clone().into()),
            SidebarPanel::BroadcastInput => self
                .broadcast_input_panel
                .as_ref()
                .map(|panel| panel.clone().into()),
            SidebarPanel::FileManager => self
                .file_manager_panel
                .as_ref()
                .map(|panel| panel.clone().into()),
            SidebarPanel::ConnectionNotes => self
                .connection_notes_panel
                .as_ref()
                .map(|panel| panel.clone().into()),
            SidebarPanel::ServerMonitor => self
                .server_monitor_panel
                .as_ref()
                .map(|panel| panel.clone().into()),
            SidebarPanel::TmuxPanes => self
                .tmux_panes_available
                .then(|| self.tmux_panes_panel.clone().into()),
        }
    }

    /// 扩展面板当前激活（第一个打开的）键。
    pub fn active_extension_panel(&self) -> Option<SharedString> {
        self.extension_panels
            .iter()
            .find(|p| p.open)
            .map(|p| p.id.clone())
    }

    /// 渲染扩展面板内容（内嵌头部 + 视图）。
    pub fn render_extension_panel_content(
        &self,
        id: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.extension_panels.iter().find(|p| p.id == id) else {
            return div().into_any_element();
        };
        let Some(view) = entry.view.clone() else {
            return div().into_any_element();
        };

        let border = self.colors.border;
        let header_bg = self.colors.muted;
        let text = self.colors.foreground;
        let title = entry.title.clone();
        let icon = entry
            .icon
            .clone()
            .with_size(IconSize::Small)
            .text_color(text);
        let close_id = entry.id.clone();

        let header = PanelHeader::new(SharedString::from(format!(
            "terminal-embedded-ext-panel-header-{id}"
        )))
        .variant(PanelHeaderVariant::Embedded)
        .border_color(border)
        .background(header_bg)
        .leading(icon)
        .title(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(self.colors.foreground)
                .child(title),
        )
        .trailing(
            IconButton::new(
                SharedString::from(format!("close-terminal-sidebar-ext-panel-{id}")),
                IconName::Close,
            )
            .role(IconButtonRole::Compact)
            .custom(self.colors.icon_button_variant(text, cx))
            .tooltip(t!("Common.close").to_string())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.close_extension_panel(&close_id, cx);
            })),
        )
        .into_any_element();

        v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_hidden().child(view))
            .into_any_element()
    }

    fn toolbar_snapshot(&self) -> TerminalToolbarSnapshot {
        TerminalToolbarSnapshot {
            colors: self.colors.clone(),
            buttons: self
                .tool_dock
                .panels
                .iter()
                .copied()
                .map(|panel| TerminalToolbarButtonSnapshot {
                    panel,
                    open: self.tool_dock.is_tool_open(panel),
                })
                .collect(),
            extension_buttons: self
                .extension_panels
                .iter()
                .map(|entry| ExtensionToolbarButtonSnapshot {
                    id: entry.id.clone(),
                    title: entry.title.clone(),
                    icon: entry.icon.clone(),
                    open: entry.open,
                })
                .collect(),
            save_as_connection: self.save_as_connection_available(),
        }
    }

    /// AI 面板在本次操作里由「开着」变成「关掉」时，释放它的内层视图，
    /// 连带关闭它持有的 ACP 连接与 agent 子进程。
    fn release_ai_chat_if_closed(&mut self, was_open: bool, cx: &mut Context<Self>) {
        if was_open && !self.tool_dock.is_tool_open(SidebarPanel::AiChat) {
            self.ai_chat_panel.update(cx, |panel, cx| {
                panel.deactivate(cx);
            });
        }
    }

    pub fn open_tool(&mut self, panel: SidebarPanel, cx: &mut Context<Self>) {
        let ai_chat_was_open = self.tool_dock.is_tool_open(SidebarPanel::AiChat);
        if self.open_tool_internal(panel, cx) {
            // 打开别的工具把 AI 面板顶掉时，同样要释放它持有的 ACP 连接。
            self.release_ai_chat_if_closed(ai_chat_was_open, cx);
            cx.emit(TerminalSidebarEvent::PanelChanged(Some(panel)));
            cx.notify();
        }
    }

    pub fn close_tool(&mut self, panel: SidebarPanel, cx: &mut Context<Self>) {
        let ai_chat_was_open = self.tool_dock.is_tool_open(SidebarPanel::AiChat);
        if self.tool_dock.close_tool(panel) {
            self.release_ai_chat_if_closed(ai_chat_was_open, cx);
            cx.emit(TerminalSidebarEvent::PanelChanged(self.active_panel()));
            cx.notify();
        }
    }

    pub fn move_tool(
        &mut self,
        panel: SidebarPanel,
        placement: SidebarPlacement,
        cx: &mut Context<Self>,
    ) {
        if self.tool_dock.move_tool(panel, placement) {
            self.update_panel_frame_placement(panel, placement, cx);
            if self.tool_dock.is_tool_open(panel) {
                extension_panel_state::close_open_panels_at_placement(
                    &mut self.extension_panels,
                    placement,
                    None,
                );
            }
            cx.emit(TerminalSidebarEvent::PanelChanged(Some(panel)));
            cx.notify();
        }
    }

    fn open_tool_internal(&mut self, panel: SidebarPanel, cx: &mut Context<Self>) -> bool {
        self.prepare_panel_open(panel, cx);
        let placement = self.panel_placement(panel);
        self.update_panel_frame_placement(panel, placement, cx);
        let panel_changed = self.tool_dock.open_tool(panel);
        // 内建面板优先占用停靠边：同边的扩展面板需要让位，保持「每边一个面板」。
        let extension_closed = extension_panel_state::close_open_panels_at_placement(
            &mut self.extension_panels,
            placement,
            None,
        );
        if panel_changed && panel == SidebarPanel::AiChat {
            self.ai_chat_panel.update(cx, |panel, cx| {
                panel.on_sidebar_shown(cx);
            });
        }
        panel_changed || extension_closed
    }

    fn update_panel_frame_placement(
        &self,
        panel: SidebarPanel,
        placement: SidebarPlacement,
        cx: &mut Context<Self>,
    ) {
        match panel {
            SidebarPanel::AiChat => {
                self.ai_chat_panel.update(cx, |panel, cx| {
                    panel.set_sidebar_frame_controls(true, placement, cx);
                });
            }
            SidebarPanel::FileManager => {
                if let Some(ref fm_panel) = self.file_manager_panel {
                    fm_panel.update(cx, |panel, cx| {
                        panel.set_frame_placement(placement, cx);
                    });
                }
            }
            SidebarPanel::FileExplorer => {
                if let Some(ref explorer) = self.file_explorer_panel {
                    explorer.update(cx, |explorer, cx| {
                        explorer.set_frame_placement(explorer_frame_placement(placement), cx);
                    });
                }
            }
            _ => {}
        }
    }

    fn prepare_panel_open(&self, panel: SidebarPanel, cx: &mut Context<Self>) {
        if panel == SidebarPanel::FileManager {
            if let Some(ref fm_panel) = self.file_manager_panel {
                fm_panel.update(cx, |panel, cx| {
                    panel.connect_if_idle(cx);
                });
            }
        }
        if panel == SidebarPanel::ServerMonitor {
            if let Some(ref monitor_panel) = self.server_monitor_panel {
                monitor_panel.update(cx, |panel, cx| {
                    panel.restore_monitoring(cx);
                });
            }
        }
    }

    /// 更新设置面板的当前主题
    pub fn update_current_theme(
        &mut self,
        theme: &TerminalTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.colors = theme.colors();
        // 更新设置面板（会同时更新颜色和主题）
        let theme_clone = theme.clone();
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_current_theme(theme_clone, window, cx);
        });
        let colors = self.colors.clone();
        self.tmux_panes_panel.update(cx, |panel, cx| {
            panel.set_colors(colors, cx);
        });
        if let Some(ref history_panel) = self.history_command_panel {
            history_panel.update(cx, |panel, cx| {
                panel.set_colors(self.colors.clone(), cx);
            });
        }
        self.ai_chat_panel.update(cx, |panel, cx| {
            panel.set_theme(Some(agent_theme_from_terminal_theme(theme, cx.theme())), cx);
        });
        if let Some(ref broadcast_panel) = self.broadcast_input_panel {
            broadcast_panel.update(cx, |panel, cx| {
                panel.set_colors(self.colors.clone(), cx);
            });
        }
        if let Some(ref fm_panel) = self.file_manager_panel {
            fm_panel.update(cx, |panel, cx| {
                panel.set_colors(self.colors.clone(), cx);
            });
        }
        if let Some(ref explorer) = self.file_explorer_panel {
            let theme = workspace_theme_from_terminal_colors(&self.colors, cx.theme());
            explorer.update(cx, |explorer, cx| explorer.set_theme(theme, cx));
        }
        if let Some(ref monitor_panel) = self.server_monitor_panel {
            monitor_panel.update(cx, |panel, cx| {
                panel.set_colors(self.colors.clone(), cx);
            });
        }
        let extension_views: Vec<(SharedString, AnyView)> = self
            .extension_panels
            .iter()
            .filter_map(|panel| panel.view.clone().map(|view| (panel.id.clone(), view)))
            .collect();
        for (id, view) in extension_views {
            extension_panels::update_terminal_extension_panel_theme(&id, &view, &self.colors, cx);
        }

        cx.notify();
    }

    /// 标记「本会话读不到 shell 历史」，让历史面板空状态给出原因（issue #570）。
    pub fn set_remote_history_unavailable(&mut self, unavailable: bool, cx: &mut Context<Self>) {
        if let Some(ref history_panel) = self.history_command_panel {
            history_panel.update(cx, |panel, cx| {
                panel.set_remote_history_unavailable(unavailable, cx);
            });
        }
    }

    pub fn refresh_history_commands(&mut self, cx: &mut Context<Self>) {
        if let Some(ref history_panel) = self.history_command_panel {
            history_panel.update(cx, |panel, cx| {
                panel.refresh_commands(cx);
            });
        }
    }

    pub fn set_font_size(&mut self, font_size: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_font_size(font_size, window, cx);
        });
    }

    pub fn set_line_height_scale(
        &mut self,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_line_height_scale(scale, window, cx);
        });
    }

    pub fn set_font_family(
        &mut self,
        font_family: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_font_family(font_family, window, cx);
        });
    }

    pub fn set_scrollback_lines(
        &mut self,
        lines: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_scrollback_lines(lines, window, cx);
        });
    }

    pub fn set_auto_copy(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_auto_copy(enabled, cx);
        });
    }

    pub fn set_autocomplete_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_autocomplete_enabled(enabled, cx);
        });
    }

    pub fn set_suggestion_popup_opacity(
        &mut self,
        opacity: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_suggestion_popup_opacity(opacity, window, cx);
        });
    }

    pub fn set_middle_click_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_middle_click_paste(enabled, cx);
        });
    }

    pub fn set_right_click_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_right_click_paste(enabled, cx);
        });
    }

    pub fn set_paste_image_upload(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_paste_image_upload(enabled, cx);
        });
    }

    pub fn set_vim_scroll_to_arrow_keys(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_vim_scroll_to_arrow_keys(enabled, cx);
        });
    }

    pub fn set_sync_path_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.sync_path_enabled = enabled;
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_sync_path(enabled, cx);
        });
    }

    pub fn set_cursor_blink(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_cursor_blink(enabled, cx);
        });
    }

    pub fn set_selection_highlight(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_selection_highlight(enabled, cx);
        });
    }

    pub fn set_show_line_timestamps(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_show_line_timestamps(enabled, cx);
        });
    }

    pub fn set_show_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_show_line_numbers(enabled, cx);
        });
    }

    pub fn set_tmux_integration(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_tmux_integration(enabled, cx);
        });
    }

    pub fn set_tmux_socket(&mut self, socket: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_tmux_socket(socket, window, cx);
        });
    }

    pub(crate) fn sync_tmux_panes_state(
        &mut self,
        state: Option<TmuxSessionState>,
        cx: &mut Context<Self>,
    ) {
        let available = state.as_ref().is_some_and(|state| state.attached);
        let should_open = available && !self.tmux_panes_available;
        self.tmux_panes_available = available;
        self.tmux_panes_panel.update(cx, |panel, cx| {
            panel.set_state(state, cx);
        });
        self.refresh_available_panels(cx);
        if should_open {
            self.open_tool_internal(SidebarPanel::TmuxPanes, cx);
        } else if !available && self.tool_dock.is_tool_open(SidebarPanel::TmuxPanes) {
            self.close_tool(SidebarPanel::TmuxPanes, cx);
        }
    }

    pub fn set_confirm_multiline_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_confirm_multiline_paste(enabled, cx);
        });
    }

    pub fn set_confirm_high_risk_command(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_confirm_high_risk_command(enabled, cx);
        });
    }

    pub fn set_custom_highlights(
        &mut self,
        rules: Vec<TerminalHighlightRule>,
        cx: &mut Context<Self>,
    ) {
        self.settings_panel.update(cx, |panel, cx| {
            panel.set_custom_highlights(rules, cx);
        });
    }

    /// 询问 AI
    pub fn ask_ai(&mut self, message: String, cx: &mut Context<Self>) {
        self.open_tool_internal(SidebarPanel::AiChat, cx);

        // 发送消息到 AI 聊天面板
        self.ai_chat_panel.update(cx, |panel, cx| {
            panel.send_external_message(message, cx);
        });

        cx.emit(TerminalSidebarEvent::AskAi);
        cx.notify();
    }

    /// 从终端 OSC 7 同步路径到文件管理器
    ///
    /// 检查 `sync_path_enabled` 且存在文件管理器面板时，导航到指定路径。
    pub fn sync_file_manager_path(&mut self, reported: ReportedWorkingDir, cx: &mut Context<Self>) {
        if !self.sync_path_enabled {
            return;
        }
        if let Some(ref fm_panel) = self.file_manager_panel {
            fm_panel.update(cx, |panel, cx| {
                panel.sync_navigate_to(reported, cx);
            });
        }
    }

    /// 设置文件管理器的初始工作目录（连接前调用）
    ///
    /// 当终端收到 OSC 7 但文件管理器尚未连接时，缓存路径供首次连接使用。
    pub fn set_file_manager_initial_dir(
        &mut self,
        reported: ReportedWorkingDir,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref fm_panel) = self.file_manager_panel {
            fm_panel.update(cx, |panel, _cx| {
                panel.set_initial_working_dir(reported);
            });
        }
    }

    /// 在终端重连时同步重建文件管理器连接
    pub fn reconnect_file_manager(&mut self, working_dir: Option<String>, cx: &mut Context<Self>) {
        if let Some(ref fm_panel) = self.file_manager_panel {
            fm_panel.update(cx, |panel, cx| {
                panel.reconnect_with_working_dir(working_dir.clone(), cx);
            });
        }
    }

    pub fn reconnect_server_monitor(&mut self, cx: &mut Context<Self>) {
        if let Some(ref monitor_panel) = self.server_monitor_panel {
            monitor_panel.update(cx, |panel, cx| {
                panel.reconnect(cx);
            });
        }
    }

    pub fn sync_workspace_explorer_path(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(explorer) = self.file_explorer_panel.as_ref() else {
            return;
        };
        // WSL 会话上报的是发行版内的 Linux 路径，需要先映射回 `\\wsl$\<发行版>`，
        // 否则会被当成 Windows 路径而把文件树指到错误目录。
        let current_root = explorer.read(cx).root().to_path_buf();
        let Some(root) = resolve_reported_working_dir(&current_root, &path) else {
            return;
        };
        explorer.update(cx, move |explorer, cx| {
            explorer.set_root_from_terminal(root, cx);
        });
    }

    /// 渲染工具栏按钮
    fn render_toolbar_button(
        &self,
        panel: SidebarPanel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_active = self.tool_dock.is_tool_open(panel);
        let item_size = Size::Size(one_ui::theme_geometry().layout.global_rail_item);

        terminal_toolbar_icon_button(
            SharedString::from(format!("terminal-sidebar-toolbar-btn-{panel:?}")),
            panel,
            is_active,
            item_size,
            &self.colors,
            cx,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.toggle_panel(panel, cx);
        }))
    }

    /// 渲染扩展面板的工具栏按钮
    fn render_extension_toolbar_button(
        &self,
        entry: &ExtensionPanelEntry,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_active = entry.open;
        let item_size = Size::Size(one_ui::theme_geometry().layout.global_rail_item);
        let id = entry.id.clone();
        let title = entry.title.clone();
        let style = ButtonCustomVariant::new(cx)
            .foreground(self.colors.foreground)
            .hover(self.colors.muted)
            .active(self.colors.muted);

        IconButton::new(
            SharedString::from(format!("terminal-sidebar-ext-btn-{}", entry.id)),
            entry.icon.clone(),
        )
        .hit_size(item_size)
        .glyph_size(OneIconSize::Small)
        .custom(style)
        .selected(is_active)
        .tooltip(title)
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.toggle_extension_panel(&id, cx);
        }))
    }

    /// 「+」：打开扩展市场的复合扩展列表，让用户发现可挂进侧栏的面板。
    fn render_marketplace_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let style = ButtonCustomVariant::new(cx)
            .foreground(self.colors.foreground)
            .hover(self.colors.muted)
            .active(self.colors.muted);
        IconButton::new("terminal-sidebar-add-extension", IconName::Plus)
            .hit_size(Size::Size(one_ui::theme_geometry().layout.global_rail_item))
            .glyph_size(OneIconSize::Small)
            .custom(style)
            .tooltip(t!("Sidebar.add_extension_panel").to_string())
            .on_click(|_, window, cx| {
                one_core::extension_marketplace::open_composite(window, cx);
            })
    }

    /// 渲染工具栏
    pub fn render_toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let border_color = self.colors.border;
        let muted_bg = self.colors.background;

        v_flex()
            .flex_shrink_0()
            .w(TOOLBAR_WIDTH)
            .h_full()
            .bg(muted_bg)
            .border_l_1()
            .border_color(border_color)
            .justify_between()
            .child(
                v_flex()
                    .items_center()
                    .py_2()
                    .gap_1()
                    .children(
                        self.tool_dock
                            .panels
                            .iter()
                            .copied()
                            .map(|panel| self.render_toolbar_button(panel, window, cx)),
                    )
                    .when(!self.extension_panels.is_empty(), |this| {
                        this.child(div().w(px(16.0)).h(px(1.0)).my_1().bg(self.colors.border))
                    })
                    .children(
                        self.extension_panels
                            .iter()
                            .map(|entry| self.render_extension_toolbar_button(entry, window, cx))
                            .collect::<Vec<_>>(),
                    )
                    .when(one_core::extension_marketplace::is_available(cx), |this| {
                        this.child(div().w(px(16.0)).h(px(1.0)).my_1().bg(self.colors.border))
                            .child(self.render_marketplace_button(cx))
                    }),
            )
            .into_any_element()
    }

    /// 渲染面板内容
    pub fn render_panel_content(
        &self,
        panel: SidebarPanel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.panel_view(panel) else {
            return div().into_any_element();
        };
        let needs_embedded_header = matches!(
            panel,
            SidebarPanel::Settings
                | SidebarPanel::HistoryCommand
                | SidebarPanel::BroadcastInput
                | SidebarPanel::ConnectionNotes
                | SidebarPanel::ServerMonitor
        );
        if !needs_embedded_header {
            return view.into_any_element();
        }

        v_flex()
            .size_full()
            .child(self.render_embedded_panel_header(panel, cx))
            .child(div().flex_1().min_h_0().overflow_hidden().child(view))
            .into_any_element()
    }

    fn render_embedded_panel_header(
        &self,
        panel: SidebarPanel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = self.colors.border;
        let header_bg = self.colors.muted;
        let text = self.colors.foreground;
        let title = panel.title();

        PanelHeader::new(SharedString::from(format!(
            "terminal-embedded-panel-header-{}",
            panel.local_id()
        )))
        .variant(PanelHeaderVariant::Embedded)
        .border_color(border)
        .background(header_bg)
        .leading(panel.icon().with_size(IconSize::Small).text_color(text))
        .title(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(text)
                .child(title),
        )
        .trailing(
            IconButton::new(
                SharedString::from(format!("close-terminal-sidebar-panel-{}", panel.local_id())),
                IconName::Close,
            )
            .role(IconButtonRole::Compact)
            .custom(self.colors.icon_button_variant(text, cx))
            .tooltip(t!("Common.close").to_string())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.close_tool(panel, cx);
            })),
        )
        .into_any_element()
    }
}

#[derive(Clone)]
struct TerminalToolbarSnapshot {
    colors: TerminalColors,
    buttons: Vec<TerminalToolbarButtonSnapshot>,
    /// 扩展面板按钮（分离式工具栏 / workspace 模式也显示）。
    extension_buttons: Vec<ExtensionToolbarButtonSnapshot>,
    /// 当前是临时连接（无数据库 ID）时展示“保存为连接”
    save_as_connection: bool,
}

#[derive(Clone, Copy)]
struct TerminalToolbarButtonSnapshot {
    panel: SidebarPanel,
    open: bool,
}

#[derive(Clone)]
struct ExtensionToolbarButtonSnapshot {
    id: SharedString,
    title: SharedString,
    icon: Icon,
    open: bool,
}

pub(crate) struct TerminalSidebarToolbar {
    sidebar: Entity<TerminalSidebar>,
}

impl TerminalSidebarToolbar {
    pub(crate) fn new(sidebar: Entity<TerminalSidebar>) -> Self {
        Self { sidebar }
    }

    fn render_extension_button(
        &self,
        button: ExtensionToolbarButtonSnapshot,
        item_size: Size,
        colors: &TerminalColors,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let sidebar = self.sidebar.clone();
        let id = button.id;
        let style = ButtonCustomVariant::new(cx)
            .foreground(colors.foreground)
            .hover(colors.muted)
            .active(colors.muted);

        IconButton::new(
            SharedString::from(format!("terminal-detached-toolbar-ext-btn-{id}")),
            button.icon,
        )
        .hit_size(item_size)
        .glyph_size(OneIconSize::Small)
        .custom(style)
        .selected(button.open)
        .tooltip(button.title)
        .on_click(move |_, _window, cx| {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.toggle_extension_panel(&id, cx);
            });
        })
    }

    fn render_marketplace_button(
        &self,
        item_size: Size,
        colors: &TerminalColors,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let style = ButtonCustomVariant::new(cx)
            .foreground(colors.foreground)
            .hover(colors.muted)
            .active(colors.muted);
        IconButton::new("terminal-detached-toolbar-add-extension", IconName::Plus)
            .hit_size(item_size)
            .glyph_size(OneIconSize::Small)
            .custom(style)
            .tooltip(t!("Sidebar.add_extension_panel").to_string())
            .on_click(|_, window, cx| {
                one_core::extension_marketplace::open_composite(window, cx);
            })
    }

    fn render_button(
        &self,
        button: TerminalToolbarButtonSnapshot,
        item_size: Size,
        colors: &TerminalColors,
        cx: &App,
    ) -> impl IntoElement {
        let sidebar = self.sidebar.clone();
        let panel = button.panel;

        terminal_toolbar_icon_button(
            SharedString::from(format!("terminal-detached-toolbar-btn-{panel:?}")),
            panel,
            button.open,
            item_size,
            colors,
            cx,
        )
        .on_click(move |_, _window, cx| {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.toggle_panel(panel, cx);
            });
        })
    }
}

impl Render for TerminalSidebarToolbar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.sidebar.read(cx).toolbar_snapshot();
        let item_size = Size::Size(one_ui::theme_geometry().layout.global_rail_item);
        let save_button = snapshot.save_as_connection.then(|| {
            terminal_toolbar_save_as_connection_button(
                self.sidebar.clone(),
                &snapshot.colors,
                item_size,
                cx,
            )
        });

        v_flex()
            .flex_shrink_0()
            .w(TOOLBAR_WIDTH)
            .h_full()
            .bg(snapshot.colors.background)
            .border_l_1()
            .border_color(snapshot.colors.border)
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .py_2()
                    .gap_1()
                    .children(
                        snapshot.buttons.iter().copied().map(|button| {
                            self.render_button(button, item_size, &snapshot.colors, cx)
                        }),
                    )
                    .when(!snapshot.extension_buttons.is_empty(), |this| {
                        this.child(
                            div()
                                .w(px(16.0))
                                .h(px(1.0))
                                .my_1()
                                .bg(snapshot.colors.border),
                        )
                    })
                    .children(snapshot.extension_buttons.iter().cloned().map(|button| {
                        self.render_extension_button(button, item_size, &snapshot.colors, cx)
                    }))
                    .when(one_core::extension_marketplace::is_available(cx), |this| {
                        this.child(
                            div()
                                .w(px(16.0))
                                .h(px(1.0))
                                .my_1()
                                .bg(snapshot.colors.border),
                        )
                        .child(self.render_marketplace_button(item_size, &snapshot.colors, cx))
                    }),
            )
            .when_some(save_button, |this, button| {
                this.child(v_flex().w_full().items_center().pb_2().child(button))
            })
    }
}

pub(crate) struct TerminalSidebarToolPanel {
    sidebar: Entity<TerminalSidebar>,
    panel: SidebarPanel,
}

impl TerminalSidebarToolPanel {
    pub(crate) fn new(sidebar: Entity<TerminalSidebar>, panel: SidebarPanel) -> Self {
        Self { sidebar, panel }
    }
}

impl Render for TerminalSidebarToolPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel_view = self.sidebar.read(cx).panel_view(self.panel);

        div()
            .size_full()
            .overflow_hidden()
            .when_some(panel_view, |this, view| this.child(view))
    }
}

impl EventEmitter<TerminalSidebarEvent> for TerminalSidebar {}

impl Focusable for TerminalSidebar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg_color = self.colors.background;
        let active_panel = self.active_panel();
        let active_extension = self.active_extension_panel();

        h_flex()
            .h_full()
            .flex_shrink_0()
            .bg(bg_color)
            .when(
                active_panel.is_some() || active_extension.is_some(),
                |this| this.w_full(),
            )
            .when(
                active_panel.is_none() && active_extension.is_none(),
                |this| this.w(TOOLBAR_WIDTH),
            )
            .when_some(active_panel, |this, panel| {
                this.child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .overflow_hidden()
                        .bg(bg_color)
                        .child(self.render_panel_content(panel, window, cx)),
                )
            })
            .when_some(active_extension, |this, id| {
                // 内建面板未打开时才显示扩展面板（内嵌模式每侧一个面板）。
                if active_panel.is_some() {
                    return this;
                }
                this.child(
                    v_flex()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .overflow_hidden()
                        .bg(bg_color)
                        .child(self.render_extension_panel_content(&id, window, cx)),
                )
            })
            .child(self.render_toolbar(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SidebarAiTarget, SidebarPanel, TerminalToolDockState, activate_extension_panel,
        agent_theme_from_terminal_theme, build_live_terminal_ai_context, build_terminal_ai_context,
        extension_panel_placement_key, sidebar_ai_saved_connection, sidebar_ai_target,
        take_placement_for_extension, terminal_ai_system_instruction,
        terminal_sidebar_available_panels, workspace_theme_from_terminal_colors,
    };
    use crate::sidebar::extension_panel_state::ExtensionPanelEntry;
    use crate::sidebar::extension_panels::ExtensionPanelSpec;
    use crate::theme::{TerminalColors, TerminalTheme};
    use agent_runtime::{ResourceCapability, ResourceKind, ResourceRef};
    use gpui::rgb;
    use gpui_component::{Theme, ThemeColor};
    use one_core::sidebar_contribution::SidebarPlacement;
    use one_core::storage::{ConnectionType, StoredConnection};
    use std::collections::BTreeMap;
    use terminal::terminal::TerminalConnectionKind;

    #[test]
    fn marketplace_plus_button_opens_composite_extensions() {
        let source = include_str!("mod.rs");
        assert!(source.contains("terminal-sidebar-add-extension"));
        assert!(
            source.contains("terminal-detached-toolbar-add-extension"),
            "工作区使用分离式工具栏，也必须渲染市场入口"
        );
        assert!(source.contains("one_core::extension_marketplace::open_composite(window, cx)"));
        assert!(source.contains("Sidebar.add_extension_panel"));
    }

    fn stored_connection(id: i64, name: &str, connection_type: ConnectionType) -> StoredConnection {
        StoredConnection {
            ai_access_level: Default::default(),
            id: Some(id),
            credential_revision: None,
            name: name.to_string(),
            connection_type,
            params: "{}".to_string(),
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
    fn available_panels_can_grow_and_shrink_after_construction() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);
        assert!(!dock.panels.contains(&SidebarPanel::FileManager));

        // 临时连接提交凭据后补建文件管理器面板
        assert!(dock.update_available_panels([
            SidebarPanel::Settings,
            SidebarPanel::AiChat,
            SidebarPanel::FileManager,
        ]));
        assert_eq!(
            vec![
                SidebarPanel::Settings,
                SidebarPanel::AiChat,
                SidebarPanel::FileManager
            ],
            dock.panels
        );

        // 重复调用等价，不重复添加面板
        assert!(!dock.update_available_panels([
            SidebarPanel::Settings,
            SidebarPanel::AiChat,
            SidebarPanel::FileManager,
        ]));

        // 收缩时移除不再可用的面板
        assert!(dock.update_available_panels([SidebarPanel::Settings]));
        assert_eq!(vec![SidebarPanel::Settings], dock.panels);
    }

    #[test]
    fn temporary_connection_is_not_used_as_a_sidebar_ai_connection_target() {
        let mut temporary =
            stored_connection(0, "comi-Harbor-10.241.4.160", ConnectionType::SshSftp);
        temporary.id = None;
        let saved = stored_connection(42, "prod", ConnectionType::SshSftp);

        assert!(
            sidebar_ai_saved_connection(Some(&temporary)).is_none(),
            "临时连接没有稳定 id，不能作为侧边栏 AI 的默认目标"
        );
        assert_eq!(
            Some(42),
            sidebar_ai_saved_connection(Some(&saved)).and_then(|connection| connection.id)
        );
        assert!(sidebar_ai_saved_connection(None).is_none());
    }

    #[test]
    fn sidebar_ai_prefers_the_live_terminal_over_a_temporary_connection() {
        let mut temporary =
            stored_connection(0, "comi-Harbor-10.241.4.160", ConnectionType::SshSftp);
        temporary.id = None;
        let saved = stored_connection(42, "prod", ConnectionType::SshSftp);
        let live_terminal = || {
            ResourceRef::new(
                "ssh-terminal-temp-1",
                ResourceKind::Terminal,
                "comi-Harbor-10.241.4.160",
            )
        };

        // 临时连接没有稳定 id，按连接建模只会得到不可寻址的 `unknown` 目标；
        // 必须把正在使用的终端作为默认目标，AI 才会读这台机器。
        assert!(
            matches!(
                sidebar_ai_target(Some(&temporary), Some(live_terminal())),
                SidebarAiTarget::LiveTerminal(resource)
                    if resource.id.as_str() == "ssh-terminal-temp-1"
            ),
            "临时连接必须走实时终端上下文"
        );
        // 保存连接仍按连接建模，活动终端由刷新器挂到连接旁边。
        assert!(
            matches!(
                sidebar_ai_target(Some(&saved), Some(live_terminal())),
                SidebarAiTarget::SavedConnection(connection) if connection.id == Some(42)
            ),
            "保存连接仍以连接为默认目标"
        );
        // 终端资源没注册成功（已断开）时才退回临时连接的连接资源。
        assert!(
            matches!(
                sidebar_ai_target(Some(&temporary), None),
                SidebarAiTarget::TemporaryConnection(_)
            ),
            "终端缺失时回退到连接资源"
        );
        assert!(matches!(
            sidebar_ai_target(None, None),
            SidebarAiTarget::Empty
        ));
    }

    #[test]
    fn local_terminal_ai_context_uses_the_live_session_as_current_target() {
        let live_terminal =
            ResourceRef::new("local-terminal-1", ResourceKind::Terminal, "local terminal")
                .with_capability(ResourceCapability::TerminalExec)
                .with_capability(ResourceCapability::TerminalControl);
        let saved = stored_connection(42, "prod", ConnectionType::SshSftp);

        let (scope, catalog, mentions) = build_live_terminal_ai_context(
            live_terminal.clone(),
            &[saved],
            &ai_chat_view::AiAccessLevels::new(),
        );
        let resources = scope.to_resource_context();

        assert_eq!(
            Some(live_terminal.id.clone()),
            resources.current,
            "the local visible terminal must be the AI default target"
        );
        assert_eq!(Some(&live_terminal), resources.current());
        assert!(catalog.resources.iter().any(|resource| {
            resource.id == live_terminal.id
                && resource
                    .capabilities
                    .contains(&ResourceCapability::TerminalExec)
        }));
        assert!(
            mentions
                .iter()
                .any(|mention| mention.id == "local-terminal-1")
        );
    }

    #[test]
    fn local_terminal_ai_instruction_uses_the_host_platform() {
        let instruction = terminal_ai_system_instruction(TerminalConnectionKind::Local);

        assert!(instruction.contains(std::env::consts::OS));
        assert!(instruction.contains("不要默认假定为 Linux"));
    }

    #[test]
    fn terminal_ai_instruction_points_path_work_at_the_live_scope() {
        for kind in [TerminalConnectionKind::Local, TerminalConnectionKind::Ssh] {
            let instruction = terminal_ai_system_instruction(kind);

            assert!(instruction.contains("cwd"), "{kind:?}: {instruction}");
            assert!(instruction.contains("terminal_exec"));
            assert!(instruction.contains("terminal_write_command"));
            assert!(instruction.contains("ssh_exec"));
            assert!(
                instruction.contains("不要猜测"),
                "{kind:?} 应明确禁止猜当前目录"
            );
            assert!(
                instruction.contains("没有 cwd"),
                "{kind:?} 应说明 cwd 缺失时先确认"
            );
        }
    }

    #[test]
    fn tool_dock_keeps_toolbar_visible_when_no_panel_is_open() {
        let dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);

        assert!(dock.toolbar_visible());
        assert!(dock.open_panels().is_empty());
    }

    #[test]
    fn terminal_toolbar_only_renders_top_level_tools() {
        let source = include_str!("mod.rs");
        let toolbar_render = source
            .split_once("impl Render for TerminalSidebarToolbar")
            .expect("terminal toolbar render implementation")
            .1
            .split_once("pub(crate) struct TerminalSidebarToolPanel")
            .expect("terminal toolbar render boundary")
            .0;

        assert!(!toolbar_render.contains("quick_command_group"));
        assert!(!toolbar_render.contains("render_group_button"));
    }

    #[test]
    fn sidebar_default_panels_do_not_include_rich_input() {
        assert_eq!(9, SidebarPanel::all().len());
        assert!(
            SidebarPanel::all()
                .iter()
                .all(|panel| panel.local_id() != "terminal.rich-input")
        );
    }

    #[test]
    fn every_sidebar_panel_has_a_valid_semantic_icon() {
        for panel in SidebarPanel::all() {
            let _ = panel.icon();
        }
    }

    #[test]
    fn history_command_panel_is_available_for_local_terminals() {
        let panels =
            terminal_sidebar_available_panels(true, false, false, false, false, true, false);

        assert!(panels.contains(&SidebarPanel::FileExplorer));
        assert!(panels.contains(&SidebarPanel::HistoryCommand));
        assert!(!panels.contains(&SidebarPanel::BroadcastInput));
        assert!(!panels.contains(&SidebarPanel::FileManager));
        assert!(!panels.contains(&SidebarPanel::ConnectionNotes));
        assert!(!panels.contains(&SidebarPanel::ServerMonitor));
        assert!(!panels.contains(&SidebarPanel::TmuxPanes));
    }

    #[test]
    fn history_command_panel_is_available_for_ssh_terminals() {
        let panels = terminal_sidebar_available_panels(false, true, true, true, true, true, true);

        assert!(!panels.contains(&SidebarPanel::FileExplorer));
        assert!(panels.contains(&SidebarPanel::HistoryCommand));
        assert!(panels.contains(&SidebarPanel::BroadcastInput));
        assert!(panels.contains(&SidebarPanel::FileManager));
        assert!(panels.contains(&SidebarPanel::ConnectionNotes));
        assert!(panels.contains(&SidebarPanel::ServerMonitor));
        assert!(panels.contains(&SidebarPanel::TmuxPanes));
    }

    #[test]
    fn ai_chat_is_available_in_the_terminal_sidebar() {
        for (explorer, manager, monitor, notes, tmux, history, broadcast) in [
            (true, false, false, false, false, true, false),
            (false, true, true, true, true, true, true),
            (false, false, false, false, false, false, false),
        ] {
            let panels = terminal_sidebar_available_panels(
                explorer, manager, monitor, notes, tmux, history, broadcast,
            );
            assert!(
                panels.contains(&SidebarPanel::AiChat),
                "原始终端侧栏应保留 AI 面板: {panels:?}"
            );
        }
    }

    #[test]
    fn history_command_panel_is_not_available_for_serial_terminals() {
        let panels =
            terminal_sidebar_available_panels(false, false, false, false, false, false, false);

        assert!(!panels.contains(&SidebarPanel::FileExplorer));
        assert!(!panels.contains(&SidebarPanel::HistoryCommand));
        assert!(!panels.contains(&SidebarPanel::BroadcastInput));
        assert!(!panels.contains(&SidebarPanel::FileManager));
        assert!(!panels.contains(&SidebarPanel::ConnectionNotes));
        assert!(!panels.contains(&SidebarPanel::ServerMonitor));
        assert!(!panels.contains(&SidebarPanel::TmuxPanes));
    }

    #[test]
    fn self_header_panels_skip_the_internal_tool_frame_header() {
        assert!(!SidebarPanel::FileManager.needs_internal_tool_frame_header());
        assert!(!SidebarPanel::FileExplorer.needs_internal_tool_frame_header());
        assert!(SidebarPanel::Settings.needs_internal_tool_frame_header());
        assert!(!SidebarPanel::AiChat.needs_internal_tool_frame_header());
        assert!(SidebarPanel::ConnectionNotes.needs_internal_tool_frame_header());
        assert!(SidebarPanel::ServerMonitor.needs_internal_tool_frame_header());
    }

    #[test]
    fn agent_theme_preserves_terminal_dark_mode_for_markdown() {
        let application_theme = Theme::from(ThemeColor::dark().as_ref());
        let terminal_theme = TerminalTheme::from_application_theme(&application_theme);
        let agent_theme = agent_theme_from_terminal_theme(&terminal_theme, &application_theme);
        let markdown_style = agent_theme.markdown_style();

        assert!(terminal_theme.is_dark());
        assert!(agent_theme.is_dark);
        assert!(markdown_style.is_dark());
        assert_eq!(markdown_style.foreground(), agent_theme.foreground);
        assert_eq!(
            markdown_style.muted_foreground(),
            agent_theme.muted_foreground
        );
        assert_eq!(markdown_style.link(), agent_theme.link);
        // 回归保护：gpui-component TextView 的选区高亮绘制在文字字形上层，
        // 选区色一旦不透明就会盖住选中文本（终端预设主题的选区色是不透明的）。
        assert_eq!(markdown_style.selection(), agent_theme.text_selection);
        assert_eq!(markdown_style.selection().a, 0.3);
        assert!(markdown_style.code_block().background.is_some());
        assert!(markdown_style.table_head().background.is_some());
    }

    #[test]
    fn workspace_theme_maps_terminal_palette_and_application_semantic_colors() {
        let colors = TerminalColors {
            background: rgb(0x101010).into(),
            foreground: rgb(0xf0f0f0).into(),
            muted: rgb(0x202020).into(),
            muted_foreground: rgb(0x909090).into(),
            border: rgb(0x303030).into(),
            accent: rgb(0x3366ff).into(),
            accent_foreground: rgb(0xffffff).into(),
        };
        let application_theme = Theme::from(ThemeColor::dark().as_ref());

        let theme = workspace_theme_from_terminal_colors(&colors, &application_theme);

        assert_eq!(theme.background, colors.background);
        assert_eq!(theme.foreground, colors.foreground);
        assert_eq!(theme.muted, colors.muted);
        assert_eq!(theme.muted_foreground, colors.muted_foreground);
        assert_eq!(theme.border, colors.border);
        assert_eq!(theme.accent, colors.accent);
        assert_eq!(theme.accent_foreground, colors.accent_foreground);
        assert_eq!(theme.danger, application_theme.danger);
        assert_eq!(theme.warning, application_theme.warning);
        assert_eq!(theme.success, application_theme.success);
    }

    #[test]
    fn toolbar_icons_use_standard_glyph_size() {
        let source = include_str!("mod.rs");
        let renderer = source
            .split("fn terminal_toolbar_icon_button")
            .nth(1)
            .and_then(|source| source.split("fn terminal_sidebar_available_panels").next())
            .expect("terminal toolbar button renderer");

        assert!(renderer.contains(".glyph_size(OneIconSize::Small)"));
        assert!(!renderer.contains(".glyph_size(OneIconSize::Default)"));
    }

    #[test]
    fn terminal_ai_context_keeps_current_connection_default_and_mentions_all_connections() {
        let current = stored_connection(2, "current-terminal", ConnectionType::SshSftp);
        let connections = vec![
            stored_connection(1, "app-db", ConnectionType::Database),
            current.clone(),
            stored_connection(3, "cache", ConnectionType::Redis),
        ];

        let (scope, catalog, mentions) =
            build_terminal_ai_context(&current, &connections, &ai_chat_view::AiAccessLevels::new());

        assert_eq!(1, scope.selected.len());
        assert_eq!(
            Some("current-terminal"),
            scope
                .to_resource_context()
                .current()
                .map(|resource| resource.label.as_str())
        );
        assert_eq!(
            vec!["current-terminal", "app-db", "cache"],
            mentions
                .iter()
                .map(|mention| mention.label.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            vec!["current-terminal", "app-db", "cache"],
            catalog
                .resources
                .iter()
                .map(|resource| resource.label.as_str())
                .collect::<Vec<_>>()
        );
    }

    fn extension_entry(id: &str, placement: SidebarPlacement) -> ExtensionPanelEntry {
        let mut entry = ExtensionPanelEntry::from_spec(ExtensionPanelSpec {
            id: id.to_string(),
            title: gpui::SharedString::new(id),
            icon_path: None,
            order: 0,
            placement,
        });
        entry.placement = placement;
        entry
    }

    #[test]
    fn tool_dock_can_keep_multiple_tools_open_at_different_edges() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);

        dock.open_tool(SidebarPanel::Settings);
        dock.move_tool(SidebarPanel::Settings, SidebarPlacement::Left);
        dock.open_tool(SidebarPanel::AiChat);
        dock.move_tool(SidebarPanel::AiChat, SidebarPlacement::Bottom);

        assert_eq!(
            dock.open_panels(),
            vec![
                (SidebarPanel::Settings, SidebarPlacement::Left),
                (SidebarPanel::AiChat, SidebarPlacement::Bottom),
            ],
        );
        assert!(dock.toolbar_visible());
    }

    #[test]
    fn opening_extension_frees_its_placement_from_builtin_and_sibling_extension() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::AiChat]);
        dock.open_tool(SidebarPanel::AiChat);

        let mut entries = vec![
            extension_entry("ext.a:p", SidebarPlacement::Right),
            extension_entry("ext.b:q", SidebarPlacement::Right),
        ];
        entries[0].open = true;

        assert!(activate_extension_panel(&mut dock, &mut entries, "ext.b:q"));

        assert!(
            !dock.is_tool_open(SidebarPanel::AiChat),
            "同边的内建面板应让位"
        );
        assert!(!entries[0].open, "同边的其它扩展面板应关闭");
        assert!(entries[1].open, "被激活的扩展面板应打开");
        assert_eq!(
            dock.open_panels().len(),
            0,
            "扩展面板打开时同边的内建面板不再计入打开列表"
        );
    }

    #[test]
    fn extension_panels_on_different_placements_stay_open() {
        let mut dock = TerminalToolDockState::new([]);
        let mut entries = vec![
            extension_entry("ext.a:p", SidebarPlacement::Right),
            extension_entry("ext.b:q", SidebarPlacement::Bottom),
            extension_entry("ext.c:r", SidebarPlacement::Left),
        ];

        for id in ["ext.a:p", "ext.b:q", "ext.c:r"] {
            assert!(activate_extension_panel(&mut dock, &mut entries, id));
        }

        assert!(dock.open_panels().is_empty());
        assert!(entries.iter().all(|entry| entry.open));
    }

    #[test]
    fn moving_open_extension_to_occupied_placement_closes_incumbents() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::AiChat, SidebarPanel::Settings]);
        dock.open_tool(SidebarPanel::AiChat);
        dock.move_tool(SidebarPanel::Settings, SidebarPlacement::Right);

        let mut entries = vec![
            extension_entry("ext.a:p", SidebarPlacement::Bottom),
            extension_entry("ext.b:q", SidebarPlacement::Right),
        ];
        entries[0].open = true;
        entries[1].open = true;

        assert!(take_placement_for_extension(
            &mut dock,
            &mut entries,
            SidebarPlacement::Right,
            Some("ext.a:p"),
        ));

        assert!(entries[0].open, "被移动的面板保持打开");
        assert!(!entries[1].open, "目标边原有扩展面板让位");
        assert_eq!(dock.open_panels().len(), 0, "目标边原有内建面板让位");
    }

    #[test]
    fn tool_dock_opening_tool_closes_existing_tool_at_same_edge() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);

        dock.open_tool(SidebarPanel::Settings);
        dock.open_tool(SidebarPanel::AiChat);

        assert_eq!(
            dock.open_panels(),
            vec![(SidebarPanel::AiChat, SidebarPlacement::Right)],
        );
        assert!(dock.toolbar_visible());
    }

    #[test]
    fn tool_dock_moving_tool_to_occupied_edge_closes_existing_tool() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);

        dock.open_tool(SidebarPanel::Settings);
        dock.move_tool(SidebarPanel::Settings, SidebarPlacement::Left);
        dock.open_tool(SidebarPanel::AiChat);
        dock.move_tool(SidebarPanel::Settings, SidebarPlacement::Right);

        assert_eq!(
            dock.open_panels(),
            vec![(SidebarPanel::Settings, SidebarPlacement::Right)],
        );
        assert!(dock.toolbar_visible());
    }

    #[test]
    fn tool_dock_moving_open_panel_keeps_it_open() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);

        dock.open_tool(SidebarPanel::AiChat);
        assert!(dock.move_tool(SidebarPanel::AiChat, SidebarPlacement::Bottom));

        assert_eq!(
            dock.open_panels(),
            vec![(SidebarPanel::AiChat, SidebarPlacement::Bottom)],
        );
        assert!(dock.toolbar_visible());
    }

    #[test]
    fn tool_dock_restores_persisted_placements_for_available_panels() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);
        let mut persisted = BTreeMap::new();
        persisted.insert(
            SidebarPanel::AiChat.local_id().to_string(),
            SidebarPlacement::Left,
        );
        // 只在别的会话里存在的面板（SSH 文件管理器）这里忽略，不能凭空建出来。
        persisted.insert(
            SidebarPanel::FileManager.local_id().to_string(),
            SidebarPlacement::Bottom,
        );

        let moved = dock.apply_persisted_placements(&persisted);

        assert_eq!(moved, vec![SidebarPanel::AiChat]);
        assert_eq!(
            dock.panel_placement(SidebarPanel::AiChat),
            SidebarPlacement::Left
        );
        assert_eq!(
            dock.panel_placement(SidebarPanel::Settings),
            SidebarPlacement::Right
        );
    }

    #[test]
    fn tool_dock_reapplies_persisted_placement_to_late_added_panels() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings]);
        let mut persisted = BTreeMap::new();
        persisted.insert(
            SidebarPanel::ServerMonitor.local_id().to_string(),
            SidebarPlacement::Bottom,
        );

        assert!(dock.apply_persisted_placements(&persisted).is_empty());

        assert!(
            dock.update_available_panels([SidebarPanel::Settings, SidebarPanel::ServerMonitor,])
        );
        assert_eq!(
            dock.apply_persisted_placements(&persisted),
            vec![SidebarPanel::ServerMonitor]
        );
        assert_eq!(
            dock.panel_placement(SidebarPanel::ServerMonitor),
            SidebarPlacement::Bottom
        );
    }

    #[test]
    fn tool_dock_placement_snapshot_keeps_one_entry_per_available_panel() {
        let mut dock =
            TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::HistoryCommand]);
        dock.move_tool(SidebarPanel::Settings, SidebarPlacement::Bottom);

        let snapshot = dock
            .panel_placements()
            .into_iter()
            .map(|(panel, placement)| (panel.local_id().to_string(), placement))
            .collect::<BTreeMap<_, _>>();

        assert_eq!(snapshot.len(), 2);
        assert_eq!(
            snapshot.get(SidebarPanel::Settings.local_id()),
            Some(&SidebarPlacement::Bottom)
        );
        assert_eq!(
            snapshot.get(SidebarPanel::HistoryCommand.local_id()),
            Some(&SidebarPlacement::Right)
        );
    }

    #[test]
    fn tool_dock_closes_one_panel_without_hiding_toolbar_or_other_panels() {
        let mut dock = TerminalToolDockState::new([SidebarPanel::Settings, SidebarPanel::AiChat]);

        dock.open_tool(SidebarPanel::Settings);
        dock.open_tool(SidebarPanel::AiChat);
        dock.close_tool(SidebarPanel::Settings);

        assert_eq!(
            dock.open_panels(),
            vec![(SidebarPanel::AiChat, SidebarPlacement::Right)],
        );
        assert!(dock.toolbar_visible());
    }

    #[test]
    fn extension_placement_keys_do_not_collide_with_builtin_panel_ids() {
        let key = extension_panel_placement_key("com.example.tools:demo");
        assert_eq!(key, "ext:com.example.tools:demo");
        for panel in SidebarPanel::ALL {
            assert!(panel.local_id().starts_with("terminal."));
            assert_ne!(panel.local_id(), key.as_str());
        }
    }
}
