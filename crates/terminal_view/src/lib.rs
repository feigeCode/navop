rust_i18n::i18n!("locales", fallback = "en");

pub mod addon;
mod ai_live_context;
pub mod broadcast_input;
mod broadcast_registry;
pub mod cd_completion;
pub mod ftp_form_window;
pub mod highlight_presets;
pub mod history_prompt;

pub mod keys;
pub mod public_mcp;
pub mod public_mcp_remote_ops;
mod quick_command_parameters;
mod quick_command_sync;
pub mod selection_highlight_addon;
pub mod serial_form_window;
pub mod session_settings;
pub mod settings;
pub(crate) mod shell_command_hints;
pub mod sidebar;

pub mod telnet_form_window;
pub mod terminal_element;
mod theme;
mod transfer_notice;
pub mod view;
pub mod workspace;

pub use addon::{AddonManager, HoveredLink, SearchAddon, TerminalAddon, WebLinksAddon};
pub use ftp_form_window::{FtpFormWindow, FtpFormWindowConfig};
pub use one_core::layout::{
    SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, TOOLBAR_WIDTH,
};
pub use serial_form_window::{SerialFormWindow, SerialFormWindowConfig};
pub use session_settings::TerminalSessionOverrides;
pub use settings::{
    TerminalHighlightRule, TerminalSettings, current_settings, init_settings, update_settings,
    update_vim_scroll_to_arrow_keys,
};
pub use sidebar::{
    ExtensionPanelSpec as SidebarExtensionPanelSpec, TerminalExtensionPanelHost,
    TerminalPanelContext as SidebarTerminalPanelContext,
    init_terminal_extension_panels as init_sidebar_extension_panels,
    is_extension_panel_maximized as is_sidebar_extension_panel_maximized,
    request_extension_panel_maximize as request_sidebar_extension_panel_maximize,
};
pub use sidebar::{
    HostDiskUsage, HostMonitorSession, HostMonitorSnapshot, HostResourceUsage, SettingsPanel,
    SidebarPanel, TerminalSidebar, TerminalSidebarEvent, probe_host_resource_usage,
};
pub use ssh_form::{SshFormPostSaveAction, SshFormWindow, SshFormWindowConfig};
pub use telnet_form_window::{TelnetFormWindow, TelnetFormWindowConfig};
pub use terminal::terminal::{
    ConnectionState, SshTerminalConfig, Terminal, TerminalConnectionKind, TerminalModelEvent,
};
pub use theme::{
    DEFAULT_LINE_HEIGHT_SCALE, MAX_FONT_SIZE, MIN_FONT_SIZE, TerminalColors, TerminalTheme,
    available_monospace_fonts, default_font_fallbacks,
};
pub use view::{
    RecordingPlaybackViewConfig, SessionLogViewConfig, TerminalView, init, refresh_keybindings,
};
pub use workspace::{TerminalWorkspace, TerminalWorkspaceEvent};
