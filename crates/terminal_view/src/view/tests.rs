use super::block_selection::BlockSelection;
use super::recording_footer::{format_recording_elapsed, recording_output_path};
use super::render_surface::terminal_viewport_bounds;
use super::tab_content::recording_playback_tab_title;
use super::terminal_layout::terminal_grid_size;
use super::workspace_support::map_connection_status;
use super::{
    TERMINAL_RESET_FONT_SIZE, TERMINAL_TOOLS_SIDEBAR_DEFAULT_WIDTH, TerminalDuplicateSource,
    UnbracketedPasteHazard, WrappedLineSegment, block_selection_text_from_rows,
    clipboard_image_from_item, clipboard_image_upload_is_disabled, detect_unbracketed_paste_hazard,
    encode_mouse_modifiers, has_unterminated_shell_quote, history_prompt_available,
    history_prompt_dropdown_origin, history_prompt_overlay_bounds, is_large_paste, is_link_click,
    join_paste_as_single_line, live_ssh_feature_supported, live_terminal_input_supported,
    mouse_button_code, mouse_button_report, mouse_motion_report, mouse_reporting_enabled,
    mouse_wheel_report, multiline_non_empty_line_count, recording_playback_display_name,
    remote_clipboard_image_path, resolve_live_term_mode, resolve_ssh_reconnect_source,
    sgr_mouse_button_report, sgr_mouse_mode_enabled, sgr_mouse_wheel_report,
    should_confirm_local_terminal_close, should_defer_inline_history_prompt_input_to_text_system,
    should_defer_sgr_left_press, should_direct_paste_on_right_click,
    should_dismiss_history_prompt_for_keystroke, should_dismiss_history_prompt_for_mouse,
    should_dismiss_history_prompt_for_scroll, should_extend_selection_on_shift_click,
    should_refresh_history_commands_for_terminal_event, should_report_mouse_motion,
    should_reset_history_prompt_for_terminal_event, should_scroll_to_bottom_on_user_input,
    should_start_block_selection, should_start_selection_from_pending_sgr_press,
    should_upload_clipboard_image_to_remote_cli, strip_dangerous_control_chars,
    take_whole_scroll_lines, terminal_duplicate_source_with_cwd, terminal_history_scope,
    terminal_paste_bytes, terminal_selection_autoscroll_delta_rows,
    terminal_tab_duplicate_supported, wrapped_addon_line_text,
};
use crate::history_prompt::{HistoryPromptAccept, HistoryPromptState};
use alacritty_terminal::index::{Column, Line, Point as AlacPoint};
use alacritty_terminal::term::TermMode;
use gpui::{
    Bounds, ClipboardEntry, ClipboardItem, Image, ImageFormat, Keystroke, Modifiers, MouseButton,
    Point, px, size,
};
use one_core::storage::models::{SerialParams, SshAuthMethod, SshParams, StoredConnection};
use std::cell::Cell as StdCell;
use terminal::LocalConfig;
use terminal::terminal::{ConnectionState, TerminalConnectionKind, TerminalModelEvent};

mod capabilities;
mod center_layout;
mod connection_status;
mod core;
mod ctrl_c;
mod ctrl_d;
mod history_availability;
mod history_interaction;
mod layout;
mod mouse;
mod paste;
mod scroll_keys;
