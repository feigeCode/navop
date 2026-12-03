use super::*;
use one_core::settings::AppSettings;

impl TerminalView {
    /// 获取连接类型（本地 / SSH）
    pub fn connection_kind(&self, cx: &App) -> TerminalConnectionKind {
        self.terminal.read(cx).connection_kind()
    }

    /// 获取 SSH 连接 ID（本地终端返回 None）
    pub fn connection_id(&self, cx: &App) -> Option<i64> {
        self.terminal.read(cx).connection_id()
    }

    pub(crate) fn stored_connection(&self, cx: &App) -> Option<StoredConnection> {
        self.sidebar.read(cx).stored_connection()
    }

    /// 获取本地终端的工作目录
    pub fn local_working_dir(&self) -> Option<&std::path::Path> {
        self.local_working_dir.as_deref()
    }

    /// 设置字体大小。
    ///
    /// 只影响当前会话：写进会话覆盖并立刻重排，不落盘。全局默认字号在
    /// 「设置 → 终端」里改。
    pub fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let clamped = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        let current = f32::from(self.font_size);
        if (current - clamped).abs() < f32::EPSILON {
            return;
        }
        self.session_overrides.font_size = Some(clamped);
        self.font_size = px(clamped);
        self.line_height = self.font_size * self.line_height_scale;
        self.font_metrics = None;
        self.last_size = None;
        cx.notify();
    }

    pub fn apply_terminal_settings(
        &mut self,
        font_size: f32,
        line_height_scale: f32,
        font_family: String,
        auto_copy: bool,
        autocomplete_enabled: bool,
        suggestion_popup_enabled: bool,
        suggestion_popup_opacity: f32,
        middle_click_paste: bool,
        right_click_paste: bool,
        paste_image_upload: bool,
        sync_path: bool,
        vim_scroll_to_arrow_keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line_height_scale =
            AppSettings::normalize_terminal_line_height_scale(line_height_scale);
        if (self.line_height_scale - line_height_scale).abs() >= f32::EPSILON {
            self.line_height_scale = line_height_scale;
            self.line_height = self.font_size * self.line_height_scale;
            self.last_size = None;
        }

        // 字体大小
        let clamped = font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        let current = f32::from(self.font_size);
        if (current - clamped).abs() >= f32::EPSILON {
            self.font_size = px(clamped);
            self.line_height = self.font_size * self.line_height_scale;
            self.font_metrics = None;
            self.last_size = None;
        }
        let font_family = SharedString::from(normalize_terminal_primary_font(&font_family));
        if self.font_family != font_family {
            self.font_family = font_family.clone();
            self.font_metrics = None;
            self.last_size = None;
        }

        self.auto_copy_on_select = auto_copy;
        self.apply_autocomplete_enabled(autocomplete_enabled, cx);
        self.apply_suggestion_popup_enabled(suggestion_popup_enabled, cx);
        self.suggestion_popup_opacity =
            AppSettings::normalize_terminal_suggestion_popup_opacity(suggestion_popup_opacity);
        if !self.history_prompt_enabled(cx) {
            self.suggestion_debounce.take();
            self.hide_history_prompt_dropdown();
            self.dismiss_history_prompt_matches();
        }
        self.middle_click_paste = middle_click_paste;
        self.right_click_paste = right_click_paste;
        self.paste_image_upload = paste_image_upload;
        self.vim_scroll_to_arrow_keys = vim_scroll_to_arrow_keys;

        self.terminal.update(cx, |terminal, _cx| {
            terminal.set_sync_path_with_terminal(sync_path);
        });

        let theme = self.current_theme.clone();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.update_current_theme(&theme, window, cx);
            sidebar.set_font_size(clamped, window, cx);
            sidebar.set_line_height_scale(line_height_scale, window, cx);
            sidebar.set_font_family(font_family, window, cx);
            sidebar.set_auto_copy(auto_copy, cx);
            sidebar.set_middle_click_paste(middle_click_paste, cx);
            sidebar.set_right_click_paste(right_click_paste, cx);
            sidebar.set_paste_image_upload(paste_image_upload, cx);
            sidebar.set_vim_scroll_to_arrow_keys(vim_scroll_to_arrow_keys, cx);
            sidebar.set_sync_path_enabled(sync_path, cx);
            sidebar.set_suggestion_popup_opacity(suggestion_popup_opacity, window, cx);
        });

        cx.notify();
    }

    pub(super) fn apply_settings_snapshot(
        &mut self,
        settings: &TerminalSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_terminal_settings(
            settings.font_size,
            settings.line_height_scale,
            settings.font_family.clone(),
            settings.auto_copy,
            settings.enable_autocomplete,
            settings.show_suggestion_popup,
            settings.suggestion_popup_opacity,
            settings.middle_click_paste,
            settings.right_click_paste,
            settings.paste_image_upload,
            settings.sync_path_with_terminal,
            settings.vim_scroll_to_arrow_keys,
            window,
            cx,
        );
        self.terminal.update(cx, |terminal, _cx| {
            terminal.set_scrollback_lines(settings.scrollback_lines);
        });
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_scrollback_lines(settings.scrollback_lines, window, cx);
        });
        self.apply_cursor_blink(settings.cursor_blink, window, cx);
        self.apply_confirm_multiline_paste(settings.confirm_multiline_paste, cx);
        self.apply_confirm_high_risk_command(settings.confirm_high_risk_command, cx);
        self.apply_custom_highlight_rules(&settings.custom_highlights, cx);
        self.apply_selection_highlight(settings.selection_highlight, cx);
        self.apply_line_margin(settings, cx);
        let tmux_integration = settings.tmux_integration;
        let tmux_socket = settings.tmux_socket.clone();
        self.terminal.update(cx, |terminal, cx| {
            terminal.configure_tmux_integration(tmux_integration, tmux_socket, cx);
        });
        let tmux_socket = settings.tmux_socket.clone();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_tmux_integration(tmux_integration, cx);
            sidebar.set_tmux_socket(&tmux_socket, window, cx);
        });
        let theme = TerminalTheme::resolve(&settings.theme, cx.theme());
        self.apply_theme(&theme, window, cx);
    }

    pub(super) fn apply_custom_highlight_rules(
        &mut self,
        rules: &[TerminalHighlightRule],
        cx: &mut Context<Self>,
    ) {
        if let Some(addon) = self
            .addon_manager
            .get_as_mut::<CustomHighlightAddon>("custom_highlights")
        {
            addon.set_rules(rules);
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_custom_highlights(rules.to_vec(), cx);
        });
        cx.notify();
    }

    /// 应用“选中文本高亮相同内容”开关
    pub(super) fn apply_selection_highlight(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if let Some(addon) = self
            .addon_manager
            .get_as_mut::<SelectionHighlightAddon>("selection_highlight")
        {
            addon.set_enabled(enabled);
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_selection_highlight(enabled, cx);
        });
        cx.notify();
    }

    /// 应用终端左边距（时间戳 / 行号）开关
    pub(super) fn apply_line_margin(
        &mut self,
        settings: &TerminalSettings,
        cx: &mut Context<Self>,
    ) {
        // 行号列宽由当前最大行号驱动（见 render_terminal），这里只管两个开关。
        let changed = self.show_line_timestamps != settings.show_line_timestamps
            || self.show_line_numbers != settings.show_line_numbers;
        self.show_line_timestamps = settings.show_line_timestamps;
        self.show_line_numbers = settings.show_line_numbers;
        if changed {
            // 边距宽度变了，必须重新计算网格列数并通知 PTY。
            self.last_size = None;
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_show_line_timestamps(settings.show_line_timestamps, cx);
            sidebar.set_show_line_numbers(settings.show_line_numbers, cx);
        });
        cx.notify();
    }

    /// 应用主题（不 emit 事件，用于跨 tab 同步）
    pub fn apply_theme(
        &mut self,
        theme: &TerminalTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme = theme
            .clone()
            .with_window_opacity(AppSettings::global(cx).window_opacity);
        if self.current_theme == theme {
            return;
        }
        self.current_theme = theme;
        self.sync_sidebar_theme(window, cx);
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
    }

    /// 应用光标闪烁（不 emit 事件，用于跨 tab 同步）
    pub fn apply_cursor_blink(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cursor_blink_enabled = enabled;
        if enabled {
            if self.focus_handle.is_focused(window) {
                self.blink_manager.update(cx, BlinkCursor::start);
            }
        } else {
            self.blink_manager.update(cx, BlinkCursor::stop);
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_cursor_blink(enabled, cx);
        });
        cx.notify();
    }

    /// 应用多行粘贴确认（不 emit 事件，用于跨 tab 同步）
    pub fn apply_confirm_multiline_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.confirm_multiline_paste = enabled;
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_confirm_multiline_paste(enabled, cx);
        });
        cx.notify();
    }

    /// 应用高危命令确认（不 emit 事件，用于跨 tab 同步）
    pub fn apply_confirm_high_risk_command(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.confirm_high_risk_command = enabled;
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_confirm_high_risk_command(enabled, cx);
        });
        cx.notify();
    }
}
