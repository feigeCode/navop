use super::*;

impl TerminalView {
    pub(super) fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let accepts_live_input = self.accepts_live_terminal_input(cx);
        self.mouse_state.link_press_consumed = false;
        self.mouse_state.last_reported_mouse_motion = None;
        if !self.has_blocking_auth_prompt(cx) {
            window.focus(&self.focus_handle, cx);
        }
        if should_start_block_selection(event.button, event.modifiers) {
            let point = self.pixel_to_point(event.position, self.terminal_bounds, cx);
            self.block_selection = Some(BlockSelection::new(point));
            self.mouse_state.block_selecting = true;
            self.mouse_state.pending_sgr_left_press = None;
            self.mouse_state.selecting = false;
            self.apply_or_queue_terminal_selection_action(
                PendingTerminalSelectionAction::Clear,
                cx,
            );
            self.dismiss_history_prompt();
            cx.notify();
            return;
        }
        // 鼠标报告模式也可能在 TUI 退出时立刻翻转；渲染快照滞后会把
        // SGR press/release 当成普通输入发给 shell（表现为 `0;62;21M`）。
        let mode = self.live_term_mode(cx);
        if accepts_live_input && should_defer_sgr_left_press(event.button, event.modifiers, mode) {
            self.mouse_state.pending_sgr_left_press = Some(PendingSgrMousePress {
                point: self.pixel_to_point(event.position, self.terminal_bounds, cx),
                position: event.position,
                modifiers: event.modifiers,
            });
            return;
        }
        // 鼠标报告模式下，平台修饰键 + 单击留给终端自己打开链接/本地路径：这类点击
        // 否则会原样报给 tmux、vim 等程序，链接永远点不开。没命中链接时照常报告。
        if mouse_reporting_enabled(mode)
            && is_link_click(event.button, event.modifiers)
            && self.open_link_at(event.position, event.modifiers, cx)
        {
            self.mouse_state.link_press_consumed = true;
            return;
        }
        // 鼠标报告模式下把按钮按下事件交给 TUI，跳过 selection/URL/dismiss
        if self.try_report_mouse_button(event.button, event.position, event.modifiers, true, cx) {
            return;
        }
        tracing::debug!(
            target: "terminal.history_prompt",
            reason = "mouse_down",
            button = ?event.button,
            position = ?event.position,
            "terminal mouse down"
        );

        if should_dismiss_history_prompt_for_mouse(event.button) {
            self.dismiss_history_prompt();
        }

        if event.button != MouseButton::Left {
            return;
        }

        let bounds = self.terminal_bounds;
        let cleared_block_selection = self.block_selection.take().is_some();
        self.mouse_state.block_selecting = false;

        let point = self.pixel_to_point(event.position, bounds, cx);
        let has_selection = self.terminal_frame_snapshot.selection_present;
        if should_extend_selection_on_shift_click(event.button, event.modifiers, has_selection) {
            let side = self.pixel_to_side(event.position, bounds);
            self.apply_or_queue_terminal_selection_action(
                PendingTerminalSelectionAction::Update { point, side },
                cx,
            );
            self.mouse_state.selecting = true;
            cx.notify();
            return;
        }

        if self.open_link_at(event.position, event.modifiers, cx) {
            if cleared_block_selection {
                cx.notify();
            }
            return;
        }

        let now = std::time::Instant::now();
        let is_double_click = self.mouse_state.last_click_point == Some(point)
            && self
                .mouse_state
                .last_click_time
                .map_or(false, |t| now.duration_since(t).as_millis() < 500);

        if is_double_click {
            self.mouse_state.click_count += 1;
        } else {
            self.mouse_state.click_count = 1;
        }

        self.mouse_state.last_click_point = Some(point);
        self.mouse_state.last_click_time = Some(now);

        let selection_type = match self.mouse_state.click_count {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };

        self.apply_or_queue_terminal_selection_action(
            PendingTerminalSelectionAction::Start {
                selection_type,
                point,
                side: self.pixel_to_side(event.position, bounds),
            },
            cx,
        );

        self.mouse_state.selecting = true;
        cx.notify();
    }

    /// 把按下交给链接类 addon：平台修饰键 + 单击命中链接或本地路径时打开它，返回是否命中。
    fn open_link_at(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let point = self.pixel_to_point(position, self.terminal_bounds, cx);
        let screen_line = point.line.0 as usize;
        let column = point.column.0;
        let line_text = self.get_addon_line_text(screen_line, column, cx);
        let is_local =
            self.terminal.read(cx).live_connection_kind() == Some(TerminalConnectionKind::Local);
        let mut open_url = |url: &str| cx.open_url(url);
        let mut context = TerminalAddonMouseContext::new(
            line_text.screen_line,
            line_text.column,
            &line_text.text,
            modifiers,
            position,
            is_local,
            self.local_working_dir.as_deref(),
            &mut open_url,
        );
        self.addon_manager.dispatch_mouse_down(&mut context)
    }

    pub(super) fn handle_middle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        // 鼠标报告模式下中键按下走 TUI 报告而不是 middle-click paste
        if self.try_report_mouse_button(
            MouseButton::Middle,
            event.position,
            event.modifiers,
            true,
            cx,
        ) {
            return;
        }
        if !self.middle_click_paste {
            return;
        }
        // 中键粘贴也必须先识别剪贴板图片。直接读取 `clipboard.text()` 会在
        // 剪贴板同时包含图片和文件路径文本时，把本地临时路径当普通文本粘贴到
        // 远端，而不是走图片上传流程。
        self.paste(&Paste, window, cx);
    }

    pub(super) fn handle_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        if !should_direct_paste_on_right_click(self.right_click_paste, event.button) {
            return;
        }
        cx.stop_propagation();
        if !self.has_blocking_auth_prompt(cx) {
            window.focus(&self.focus_handle, cx);
        }
        self.dismiss_history_prompt();
        self.paste(&Paste, window, cx);
    }
}
