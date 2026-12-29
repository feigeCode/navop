use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point as AlacPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vi_mode::ViMotion;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::{DialogButtonProps, DialogFooter};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_component::notification::Notification;
use gpui_component::scroll::{Scrollbar, ScrollbarHandle, ScrollbarMode};
use gpui_component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_component::{
    ActiveTheme, Disableable, ElementExt, Icon, Selectable, Sizable, WindowExt, h_flex, kbd::Kbd,
    v_flex,
};
use one_assets::IconName;
use one_core::gpui_tokio::Tokio;
use one_core::keybindings::{
    action_id, keystroke_matches_shortcuts, rebind_keybindings, shortcuts_for,
};
use one_core::settings::{AppSettings, resolve_installed_grid_monospace_font_family};
use one_ui::IconSize;
use std::borrow::Cow;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc, Mutex as StdMutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod blink_cursor;
pub(crate) mod block_selection;
mod history_prompt_rules;
mod approval_notice;
mod keychain_prompt;
mod mouse_input;
mod paste_safety;
mod workspace_support;

use blink_cursor::BlinkCursor;
use workspace_support::TerminalRenderMode;
pub(crate) use workspace_support::{TerminalPaneEvent, TerminalWorkspaceSidebarSnapshot};

use crate::addon::{
    AddonManager, CustomHighlightAddon, SearchAddon, TerminalAddonFrameContext,
    TerminalAddonMouseContext, TerminalSearchDirection, TerminalSearchOptions,
    TerminalSearchToggle, find_terminal_search_match, register_default_addons,
};
use crate::broadcast_input::BroadcastClientId;
use crate::broadcast_registry::{broadcast_input_registry, init_broadcast_input_registry};
use crate::cd_completion::{
    CdCompletionCache, CdCompletionQuery, build_cd_completion_suggestions,
    parse_cd_completion_query,
};
use crate::history_prompt::{HistoryPromptAccept, HistoryPromptMode, HistoryPromptState};
use crate::public_mcp::TerminalPublicMcpRegistration;
use crate::quick_command_sync::{QuickCommandSyncEvent, QuickCommandSyncNotifier};
use crate::selection_highlight_addon::SelectionHighlightAddon;
use crate::session_settings::TerminalSessionOverrides;
use crate::settings::{
    GlobalTerminalLocalSettings, TerminalHighlightRule, TerminalSettings, TerminalSettingsEvent,
    current_settings, update_settings,
};
use crate::sidebar::tool_dock::{
    TerminalToolDockLayout, render_extension_tool_panel_frame, render_internal_tool_panel_frame,
};
use crate::sidebar::{
    LocalWorkspaceSidebar, SidebarPanel, TerminalSidebar, TerminalSidebarEvent,
    TerminalSidebarToolPanel, TerminalSidebarToolbar,
};
use crate::terminal_element::{LineMargin, RenderCache, TerminalElement};
use crate::theme::{
    MAX_FONT_SIZE, MIN_FONT_SIZE, TerminalTheme, default_font_fallbacks, default_monospace_font,
    normalize_terminal_primary_font, terminal_cell_width_from_advances,
};
use crate::view::block_selection::{
    BlockSelection, block_selection_text_from_rows, should_start_block_selection,
};
#[cfg(test)]
use history_prompt_rules::should_refresh_history_commands_for_terminal_event;
use history_prompt_rules::{
    HISTORY_PROMPT_DROPDOWN_BORDER_Y, HISTORY_PROMPT_DROPDOWN_CONTAINER_PADDING_Y,
    HISTORY_PROMPT_DROPDOWN_MAX_HEIGHT, HISTORY_PROMPT_DROPDOWN_MAX_WIDTH,
    HISTORY_PROMPT_DROPDOWN_MIN_WIDTH, HISTORY_PROMPT_DROPDOWN_ROW_GAP,
    HISTORY_PROMPT_DROPDOWN_SEARCH_HEADER_HEIGHT, history_prompt_active_background,
    history_prompt_available, history_prompt_dropdown_background, history_prompt_dropdown_origin,
    history_prompt_overlay_bounds, should_confirm_local_terminal_close,
    should_dismiss_history_prompt_for_keystroke, should_dismiss_history_prompt_for_mouse,
    should_dismiss_history_prompt_for_scroll, should_reset_history_prompt_for_terminal_event,
    terminal_history_scope,
};
use mouse_input::{
    encode_mouse_modifiers, is_link_click, mouse_button_code, mouse_button_report,
    mouse_motion_button_and_modifiers, mouse_motion_report, mouse_reporting_enabled,
    mouse_wheel_report, sgr_mouse_mode_enabled, should_defer_inline_history_prompt_input_to_text_system,
    should_defer_sgr_left_press, should_extend_selection_on_shift_click,
    should_report_mouse_motion, should_scroll_to_bottom_on_user_input,
    should_start_selection_from_pending_sgr_press, take_whole_scroll_lines,
    terminal_selection_autoscroll_delta_rows,
};
#[cfg(test)]
use mouse_input::{sgr_mouse_button_report, sgr_mouse_wheel_report};
use one_core::background_tasks::BackgroundTaskId;
use one_core::layout::{SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, TOOLBAR_WIDTH};
use one_core::sidebar_contribution::{SidebarContribution, SidebarPlacement};
use one_core::storage::models::{ActiveConnections, StoredConnection};
use one_core::storage::{
    ConnectionRepository, GlobalStorageState, stored_connection_icon, traits::Repository,
};
use one_core::tab_container::{TabContent, TabContentEvent, TabContentView};
use one_ui::resize_handle::{HandlePlacement, ResizePanel, resize_handle};
#[cfg(test)]
use paste_safety::has_unterminated_shell_quote;
use paste_safety::{
    UnbracketedPasteHazard, detect_unbracketed_paste_hazard, is_large_paste,
    multiline_non_empty_line_count, strip_dangerous_control_chars,
};
use remote_image_preview::image_from_local_path;
use rust_i18n::t;
use sftp::{RemoteFileClient, RusshSftpClient, SftpClient};
use ssh::SshSessionManager;
use ssh_form::host_key_dialog::{host_key_dialog_presentation, render_host_key_details_card};
use std::ops::Deref;
use terminal::GpuiEventProxy;
use terminal::LocalConfig;
use terminal::selection_text_from_term;
use terminal::terminal::{
    ConnectionState, HostKeyVerificationDecision, SshConnectionUpdate, Terminal,
    TerminalConnectionKind, TerminalMfaPrompt, TerminalMfaRequest, TerminalModelEvent,
    TerminalScrollProxy, TerminalScrollSnapshot, TerminalSshCredentials, TerminalTelnetCredentials,
    resolve_local_working_dir,
};
use terminal::{LocalWorkspaceSource, resolve_local_workspace_source};
use tokio::sync::Mutex;
use workspace_explorer::{WorkspaceBackend, WorkspaceEditor, WorkspaceEditorEvent};

mod actions;
mod appearance;
mod background_tasks;
mod clipboard;
mod clipboard_image;
mod close;
mod command_bar;
mod command_bar_events;
mod command_bar_model;
mod constructors;
mod credential_capture;
mod helpers;
mod history_actions;
mod history_query;
mod history_render;
mod host_key_confirmation;
mod init_config;
mod initialization;
mod input_handler;
pub(crate) mod keybindings;
mod mouse_down;
mod mouse_selection;
mod paste_confirm_dialog;
mod paste_confirmation;
mod performance_diagnostics;
mod preferences;
mod recording_controls;
mod recording_footer;
mod recording_playback_config;
mod recording_playback_controls;
mod recording_playback_footer;
mod recording_playback_render;
mod registrations;
mod render;
mod render_layout;
mod render_surface;
mod resize_event_handler;
mod scroll;
mod scroll_keys;
mod search_bar;
mod selection_autoscroll;
mod selection_search;
mod session_log_config;
mod sidebar_events;
mod state;
mod tab_content;
mod terminal_events;
mod terminal_layout;
mod terminal_render;
mod text_input;
mod tool_dock;
mod vi_input;
mod x11_status;
mod zmodem_picker;

use actions::*;
pub(crate) use actions::{
    SplitClosePane, SplitDown, SplitFocusNext, SplitFocusPrevious, SplitResetRatio,
    SplitResizeDecrease, SplitResizeIncrease, SplitRight,
};
#[cfg(test)]
use clipboard_image::join_paste_as_single_line;
use command_bar::{TerminalCommandBar, TerminalCommandBarConfig, TerminalCommandBarEvent};
pub(crate) use command_bar_model::quick_command_executes_on_click;
use helpers::*;
use init_config::TerminalViewInit;
use keybindings::{
    TERMINAL_ACCEPT_NEXT_WORD_DEFAULTS, TERMINAL_CLEAR_SCREEN_SHORTCUT, TERMINAL_CONTEXT,
    TERMINAL_COPY_SHORTCUT, TERMINAL_HISTORY_SEARCH_SHORTCUT, TERMINAL_PASTE_SHORTCUT,
    TERMINAL_SEARCH_CONTEXT, TERMINAL_SELECT_ALL_SHORTCUT, TERMINAL_TOGGLE_VI_MODE_SHORTCUT,
    is_terminal_action_shortcut, terminal_paste_defaults, terminal_search_shortcut_label,
    terminal_shortcut_label,
};
pub use keybindings::{init, refresh_keybindings};
pub use recording_playback_config::RecordingPlaybackViewConfig;
use resize_event_handler::ResizeEventHandler;
pub use session_log_config::SessionLogViewConfig;
pub(crate) use state::TerminalDuplicateSource;
use state::*;
use tab_content::recording_playback_display_name;

pub(crate) const TERMINAL_TOOLS_SIDEBAR_DEFAULT_WIDTH: Pixels = px(400.0);

/// Terminal view component - supports both Local and SSH backends.
pub struct TerminalView {
    /// Terminal model entity
    terminal: Entity<Terminal>,
    /// 连接自身保存的图标选择(SSH 自定义图标 / 扩展 `Icon` 字段);
    /// 标签页图标优先用它,没有时回退到连接类型图标。
    connection_icon: Option<Icon>,
    duplicate_source: Option<TerminalDuplicateSource>,
    recording_playback_name: Option<SharedString>,
    session_log_name: Option<SharedString>,
    /// 本地终端工作目录
    local_working_dir: Option<PathBuf>,
    /// 本地终端的简洁配置名（如 PowerShell / CMD / Ubuntu / 自定义配置名）。
    local_profile_title: Option<String>,
    /// 光标闪烁管理器
    blink_manager: Entity<BlinkCursor>,
    /// 侧边栏
    sidebar: Entity<TerminalSidebar>,
    /// SSH 工具面板（文件管理器 / 服务器监控）是否还没建好。
    ///
    /// 需要运行时输入凭据的 SSH 连接在构造时拿不到 `SshSessionManager`，
    /// 面板要等凭据提交后再补建，否则这类连接完全没有文件侧边栏。
    ssh_tool_panels_pending: bool,
    /// 本地工作区文件编辑器（仅本地终端）
    workspace_editor: Option<Entity<WorkspaceEditor>>,
    /// 远程文件嵌入式编辑器（SSH 终端侧栏，按需创建）
    remote_editor: Option<Entity<remote_file_editor::RemoteFileEditorWindow>>,
    /// 终端底部命令输入栏
    command_bar: Entity<TerminalCommandBar>,
    sidebar_toolbar: Entity<TerminalSidebarToolbar>,
    sidebar_tool_panels: HashMap<SidebarPanel, Entity<TerminalSidebarToolPanel>>,

    /// 只对当前会话生效的终端设置覆盖。
    ///
    /// 侧边栏里改字号、主题、粘贴行为时写这里，不动 `AppSettings` 也不落盘；
    /// 全局默认值在「设置 → 终端」维护。
    session_overrides: TerminalSessionOverrides,

    font_size: Pixels,
    line_height: Pixels,
    font_family: SharedString,
    font_fallbacks: Vec<SharedString>,
    line_height_scale: f32,
    cell_width: Pixels,
    font_metrics: Option<TerminalFontMetrics>,

    last_size: Option<(usize, usize)>,
    /// 上一帧 alacritty 是否处于 alt screen 模式。
    ///
    /// 用于检测主屏与备用屏切换:进入 alt screen 时主动调用 nudge_resize
    /// 重发当前尺寸给 PTY,触发 SIGWINCH,让 TUI 应用刷新整屏画面,
    /// 避免出现底部残留上一次渲染内容的问题。
    last_alt_screen: bool,
    scroll_lines_accumulated: f32,
    pending_vi_scroll_lines: i32,

    mouse_state: MouseState,
    pending_terminal_actions: VecDeque<PendingTerminalAction>,
    pending_terminal_selection_actions: VecDeque<PendingTerminalSelectionAction>,
    pending_terminal_searches: VecDeque<PendingTerminalSearch>,
    terminal_search_task: Option<Task<()>>,
    terminal_search_generation: Arc<AtomicU64>,
    pending_selection_auto_copy: bool,
    pending_render_cache_reset: bool,
    block_selection: Option<BlockSelection>,
    addon_manager: AddonManager,
    /// 独立于设置侧栏的终端搜索浮层。
    search_input: Entity<InputState>,
    search_open: bool,

    _subscriptions: Vec<Subscription>,

    mouse_position: Option<Point<Pixels>>,

    render_cache: RenderCache,
    /// Last terminal metadata/text captured while the render path successfully
    /// held the terminal lock. GPUI render/layout code reads this snapshot and
    /// never waits for the parser.
    terminal_frame_snapshot: TerminalFrameSnapshot,
    /// Deduplicated delayed retry used when a non-blocking terminal lock misses.
    terminal_render_retry: Option<Task<()>>,
    selection_autoscroll_position: Option<Point<Pixels>>,
    selection_autoscroll_display_offset: Option<usize>,
    selection_autoscroll_task: Option<Task<()>>,
    focus_handle: FocusHandle,
    /// 最近一次向终端上报的 DECSET 1004（`FOCUS_IN_OUT`）焦点状态，用于边沿去重。
    last_reported_terminal_focus: Option<bool>,
    /// Present only when the developer performance diagnostics switch was
    /// enabled when this terminal was created.
    performance_metrics: Option<Arc<terminal::TerminalPerformanceMetrics>>,

    terminal_bounds: Bounds<Pixels>,

    ime_state: Option<ImeState>,
    history_prompt: HistoryPromptState,
    /// 键入命令的待确认缓冲（issue #570）：按下回车后先生成候选，
    /// 等终端输出里回显出同一行文本才记入历史，密码输入因此不会被记录。
    typed_history_pending: Option<String>,
    /// 最近的候选行，收到回显后据此确认。
    typed_history_awaiting: Option<String>,
    /// 补全/历史浮层列表滚动句柄：键盘切换选中项时 scroll_to_item 跟随。
    history_prompt_scroll_handle: ScrollHandle,
    /// shell prompt 当前是否处于可输入阶段，由 OSC 133 生命周期维护。
    shell_prompt_input_active: bool,
    /// 本地 shell 命令是否处于执行阶段，由 OSC 133;C 到下一次 prompt/input 维护。
    local_command_running: bool,
    approval_notice: approval_notice::ApprovalNotice,
    /// 上一次已向 TabContainer 广播的连接状态，用于在变化时刷新标签页徽标。
    last_connection_status: Option<one_core::tab_container::TabConnectionStatus>,
    /// X11 成功只在每次状态跃迁时轻提示一次，不占用终端底部空间。
    x11_ready_notified: bool,
    /// InlineSuggest 防抖任务（30ms 延迟刷新建议）
    suggestion_debounce: Option<Task<()>>,
    /// 当前 pane 是否正在等待用户选择录制文件保存目录。
    recording_path_prompt_pending: bool,
    /// 当前 pane 最近一次录制控制错误；在录制弹层中直接展示。
    recording_control_error: Option<String>,
    /// 仅在录制时间持续增长时存在，用于每秒刷新录制按钮。
    recording_ticker: Option<Task<()>>,
    /// 录制控制弹层是否打开；按钮位于 pane 右上角悬浮工具条。
    recording_controls_open: bool,
    /// 当前 pane 独占的 Playback seek 控件状态。
    recording_playback_slider: Entity<SliderState>,
    /// 用户拖动期间只预览位置，Release 后才重建 Playback grid。
    recording_playback_slider_dragging: bool,
    /// 最近一次 Playback 控制错误；成功控制后清除。
    recording_playback_control_error: Option<String>,
    /// 仅在 Playback 正在播放时存在，drop 即取消。
    recording_playback_ticker: Option<Task<()>>,
    /// `cd` 目录补全的独立 SFTP 连接
    cd_completion_client: Option<Arc<Mutex<RusshSftpClient>>>,
    /// 缓存所属的 SSH session；使用 Weak 避免延长旧连接生命周期。
    cd_completion_session_manager: Option<Weak<SshSessionManager>>,
    /// 按父目录缓存远端子目录名，减少重复 SFTP 请求
    cd_completion_cache: CdCompletionCache,
    /// 当前正在加载目录候选的父目录
    cd_completion_loading_parent: Option<String>,
    credential_capture: Option<credential_capture::CredentialCapture>,
    /// 终端交互凭据提示的自动填写与钥匙串选择浮窗状态。
    keychain_prompt: keychain_prompt::KeychainPromptState,
    /// 当前已打开系统选择器的 ZMODEM 请求 ID，用于去重和拒绝过期结果。
    zmodem_picker_request_id: Option<u64>,
    /// 已桥接到全局后台任务面板、尚未收到终态的 ZMODEM 传输任务。
    zmodem_background_tasks: HashMap<terminal::zmodem::ZmodemTransferId, BackgroundTaskId>,
    focus_terminal_after_connect: bool,

    current_theme: TerminalTheme,

    /// 标签页序号（用于多实例显示）
    tab_index: Option<usize>,

    /// 是否启用光标闪烁
    cursor_blink_enabled: bool,
    /// 非 bracketed 模式下，多行粘贴是否弹确认
    confirm_multiline_paste: bool,
    /// 高危命令是否弹确认
    confirm_high_risk_command: bool,
    /// 选中自动复制
    auto_copy_on_select: bool,
    /// 是否启用历史自动补全
    autocomplete_enabled: bool,
    /// 是否显示弹框候选词
    suggestion_popup_enabled: bool,
    /// 命令提示 / cd 补全 / 历史搜索下拉弹层的背景不透明度
    suggestion_popup_opacity: f32,
    /// 中键粘贴
    middle_click_paste: bool,
    /// 右键快速粘贴
    right_click_paste: bool,
    /// SSH 粘贴图片上传
    paste_image_upload: bool,
    /// 在 vim/less/man 等 alt-screen TUI 中,把鼠标滚轮转为方向键发送到 PTY
    vim_scroll_to_arrow_keys: bool,
    /// 左边距显示每行到达时间
    show_line_timestamps: bool,
    /// 左边距显示行号
    show_line_numbers: bool,
    /// 行号列宽，按滚屏历史量级定宽，避免行号进位引发网格 reflow
    line_number_digits: usize,
    /// 当前帧的左边距内容（时间戳 / 行号）
    line_margin: LineMargin,
    broadcast_client_id: Option<BroadcastClientId>,

    /// 侧边栏面板大小
    sidebar_panel_size: Pixels,
    /// 正在调整大小的面板
    resizing: Option<ResizingPanel>,
    /// 视图边界
    view_bounds: Bounds<Pixels>,

    scrollbar_metrics: Rc<RefCell<TerminalScrollbarMetrics>>,
    scrollbar_handle: TerminalScrollbarHandle,
    public_mcp_registration: Option<TerminalPublicMcpRegistration>,
    render_mode: TerminalRenderMode,
}

#[cfg(test)]
mod tests;
