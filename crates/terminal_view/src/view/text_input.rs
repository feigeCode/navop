use super::*;
use crate::quick_command_parameters::prompt_for_quick_command_parameters;

/// 断开态 Ctrl+D 的关闭目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DisconnectedCtrlDCloseTarget {
    /// 关闭所在标签页：交给宿主 TabContainer 走正常关闭生命周期。
    Tab,
    /// 独立窗口内的终端没有标签容器，退化为关闭窗口。
    Window,
}

/// 纯 Ctrl+C 判定：仅 ctrl+c，不带 alt/shift/platform 修饰键。
pub(super) fn is_plain_ctrl_c(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && !modifiers.platform
        && keystroke.key.eq_ignore_ascii_case("c")
}

/// 当按键命中 `terminal.copy` 快捷键时，决定本次是执行复制还是退化透传（如无选区的 Ctrl+C 发 `\x03`）。
pub(super) fn should_copy_instead_of_interrupt(keystroke: &Keystroke, has_selection: bool) -> bool {
    if is_plain_ctrl_c(keystroke) {
        has_selection
    } else {
        true
    }
}

/// 断开态 Ctrl+D 判定：仅 ctrl+d，不带 alt/shift/platform 修饰键。
pub(super) fn is_disconnected_ctrl_d(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    modifiers.control
        && !modifiers.alt
        && !modifiers.shift
        && !modifiers.platform
        && keystroke.key == "d"
}

/// 按终端渲染模式决定断开态 Ctrl+D 关闭什么。
pub(super) fn disconnected_ctrl_d_close_target(
    render_mode: TerminalRenderMode,
) -> DisconnectedCtrlDCloseTarget {
    match render_mode {
        TerminalRenderMode::WorkspacePane => DisconnectedCtrlDCloseTarget::Tab,
        TerminalRenderMode::Embedded => DisconnectedCtrlDCloseTarget::Window,
    }
}

/// 累积用户键入的字符，返回新的缓冲与（按下回车时）提交的命令行。
///
/// 只保留可打印 ASCII 与退格：转义序列、方向键、粘贴的换行等都不进入缓冲，
/// 避免把光标移动指令拼进命令文本。
pub(super) fn typed_history_line_after_input(
    buffer: &str,
    data: &[u8],
) -> (String, Option<String>) {
    let mut line = buffer.to_string();
    let mut submitted = None;
    let mut escape_state = EscapeState::Text;
    for byte in data {
        match escape_state {
            EscapeState::Text => match byte {
                b'\r' | b'\n' => {
                    let command = line.trim().to_string();
                    if !command.is_empty() {
                        submitted = Some(command);
                    }
                    line.clear();
                }
                0x7f | 0x08 => {
                    line.pop();
                }
                0x1b => escape_state = EscapeState::Escape,
                0x20..=0x7e => line.push(*byte as char),
                _ => {}
            },
            EscapeState::Escape => match byte {
                b'[' => escape_state = EscapeState::Csi,
                b'O' => escape_state = EscapeState::Sss3,
                // 其他单字节转义序列（如 ESC c）直接结束。
                _ => escape_state = EscapeState::Text,
            },
            EscapeState::Csi => {
                // CSI 的参数/中间字节是 0x20..=0x3f，最终字节是 0x40..=0x7e。
                if (0x40..=0x7e).contains(byte) {
                    escape_state = EscapeState::Text;
                }
            }
            EscapeState::Sss3 => escape_state = EscapeState::Text,
        }
    }
    (line, submitted)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscapeState {
    Text,
    Escape,
    Csi,
    Sss3,
}

impl TerminalView {
    pub(super) fn write_to_pty(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        self.write_input_to_terminal(&data, cx);
        if !self.sensitive_input() {
            self.broadcast_user_input(&data, cx);
        }
    }

    pub(super) fn write_broadcast_input(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        if self.sensitive_input() { return; }
        if !self.is_live_ssh_terminal(cx) {
            return;
        }
        self.write_input_to_terminal(&data, cx);
    }

    pub(super) fn sensitive_input(&self) -> bool {
        self.credential_capture.is_some() || self.keychain_prompt.sensitive
            || self.keychain_prompt.active_prompt.is_some()
    }

    pub(super) fn write_input_to_terminal(&mut self, data: &[u8], cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        self.keychain_prompt.manual_input(data);
        self.dismiss_keychain_prompt(cx);
        // issue #570：没有 shell 集成的设备只能靠键入内容补历史。这里先记住
        // 候选行，等终端把同一行回显出来再入库（见 handle_terminal_event）。
        if !self.sensitive_input() && one_core::settings::AppSettings::global(cx).terminal_record_typed_history {
            let buffer = self.typed_history_pending.take().unwrap_or_default();
            let (buffer, submitted) = typed_history_line_after_input(&buffer, data);
            self.typed_history_pending = (!buffer.is_empty()).then_some(buffer);
            if let Some(command) = submitted {
                self.typed_history_awaiting = Some(command);
            }
        }
        // 用户输入时自动滚动到底部
        let display_offset = self.terminal_frame_snapshot.display_offset;
        if should_scroll_to_bottom_on_user_input(
            display_offset,
            &self.scrollbar_handle.future_display_offset,
        ) {
            if !self.scrollbar_handle.try_set_display_offset(0) {
                self.scrollbar_handle.put_back_future_display_offset(0);
                self.schedule_terminal_render_retry(cx);
            }
        }
        self.terminal.read(cx).write(data);
    }

    pub(super) fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) {
            if self.credential_capture.is_some() {
                self.capture_append_text(text, cx);
            }
            return;
        }
        if !text.is_empty() {
            self.apply_inline_input_to_history_prompt(text, cx);
            self.write_to_pty(text.as_bytes().to_vec(), cx);
        }
    }

    /// 断开状态下按 Enter 立即重连；返回是否已消费该按键。
    fn try_reconnect_on_enter(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let reconnectable = {
            let terminal = self.terminal.read(cx);
            matches!(
                terminal.connection_state(),
                ConnectionState::Disconnected { .. }
            ) && terminal.can_reconnect()
        };
        if !reconnectable {
            return false;
        }
        let modifiers = &keystroke.modifiers;
        if keystroke.key != "enter" || modifiers.control || modifiers.alt || modifiers.platform {
            return false;
        }
        self.reconnect(window, cx);
        true
    }

    pub(super) fn set_marked_text(
        &mut self,
        _text: String,
        range: Option<std::ops::Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        self.ime_state = Some(ImeState {
            marked_range: range,
        });
        cx.notify();
    }

    pub(super) fn clear_marked_text(&mut self, cx: &mut Context<Self>) {
        if self.ime_state.is_some() {
            self.ime_state = None;
            cx.notify();
        }
    }

    pub(super) fn marked_text_range(&self) -> Option<std::ops::Range<usize>> {
        self.ime_state
            .as_ref()
            .and_then(|state| state.marked_range.clone())
    }

    pub(super) fn handle_key_event(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matches_copy_shortcut = keystroke_matches_shortcuts(
            &event.keystroke,
            &shortcuts_for(cx, action_id::TERMINAL_COPY, &[TERMINAL_COPY_SHORTCUT]),
        );
        if matches_copy_shortcut
            && should_copy_instead_of_interrupt(&event.keystroke, self.has_copyable_selection(cx))
        {
            self.copy(&Copy, _window, cx);
            return;
        }
        let allow_ctrl_c_interrupt_passthrough =
            matches_copy_shortcut && is_plain_ctrl_c(&event.keystroke);

        // 凭据/MFA 等待期间按键进入终端内联捕获，不透传 PTY。
        if self.credential_capture.is_some() {
            self.handle_credential_capture_key_event(event, _window, cx);
            return;
        }

        if self.handle_keychain_key(event, _window, cx) {
            return;
        }

        // 断开状态下 Enter 直接触发重连（提示已写入终端网格）。
        if self.try_reconnect_on_enter(&event.keystroke, _window, cx) {
            return;
        }

        // Xshell / MobaXterm 风格：会话已断开（SSH/串口断开、shell 已退出）时，Ctrl+D
        // 关闭当前标签页；会话存活时 Ctrl+D 照常透传为 EOF（\x04）结束 shell，第二次
        // Ctrl+D 才命中这里。锁定会话不关闭标签页，仅拦截输入。
        //
        // 注意：`accepts_live_terminal_input` 只判断"终端类型是否支持实时输入"，SSH 会话
        // 断开后它仍然为 true，因此必须叠加 `terminal_is_disconnected` 才覆盖断开态。
        let is_locked = self.terminal.read(cx).is_locked();
        let session_inactive =
            self.terminal_is_disconnected(cx) || !self.accepts_live_terminal_input(cx);
        if !is_locked && session_inactive && is_disconnected_ctrl_d(&event.keystroke) {
            match disconnected_ctrl_d_close_target(self.render_mode) {
                // 工作区标签内：由 TerminalWorkspace 决定关当前 pane 还是整个标签页。
                DisconnectedCtrlDCloseTarget::Tab => {
                    cx.emit(TerminalPaneEvent::ClosePaneRequested);
                }
                // 独立窗口里的终端没有标签容器，保持关闭窗口的兜底行为。
                DisconnectedCtrlDCloseTarget::Window => {
                    one_core::window_close::request_close_window(_window.window_handle(), cx);
                }
            }
            return;
        }

        // 不支持实时输入的终端（只读/录像回放）其余按键一律不透传。
        if !self.accepts_live_terminal_input(cx) {
            return;
        }

        // 输入时暂停闪烁
        if self.cursor_blink_enabled {
            self.blink_manager.update(cx, BlinkCursor::pause);
        }

        if keystroke_matches_shortcuts(
            &event.keystroke,
            &shortcuts_for(cx, action_id::TERMINAL_PASTE, &terminal_paste_defaults()),
        ) {
            self.paste(&Paste, _window, cx);
            return;
        }

        let mode = self.terminal_frame_snapshot.mode;

        if mode.contains(TermMode::VI) {
            self.hide_history_prompt_dropdown();
            self.handle_vi_key_event(event, cx);
            return;
        }

        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        // 历史命令搜索浮层：走快捷键配置（默认 ctrl-alt-r，不与 shell 原生 Ctrl+R 冲突；
        // 用户可在快捷键设置里改成 Ctrl+R 或其它任意按键，也可以清空禁用）。
        let history_search_shortcuts = shortcuts_for(
            cx,
            action_id::TERMINAL_HISTORY_SEARCH,
            &[TERMINAL_HISTORY_SEARCH_SHORTCUT],
        );
        if keystroke_matches_shortcuts(&event.keystroke, &history_search_shortcuts) {
            if self.start_history_search(cx) {
                return;
            }
        } else if modifiers.control && !modifiers.alt && !modifiers.platform && key == "r" {
            self.dismiss_history_prompt();
        }

        if self.history_prompt.mode() == HistoryPromptMode::Search {
            if !modifiers.control && !modifiers.alt && !modifiers.platform {
                match key {
                    "up" if self.try_navigate_history_prompt(false, cx) => return,
                    "down" if self.try_navigate_history_prompt(true, cx) => return,
                    "right" | "enter" if self.try_accept_history_prompt(cx) => return,
                    "backspace" => {
                        self.history_prompt.backspace();
                        self.refresh_history_prompt_matches(cx);
                        cx.notify();
                        return;
                    }
                    "escape" => {
                        self.exit_history_search(cx);
                        return;
                    }
                    "space" => {
                        self.history_prompt.append_text(" ");
                        self.refresh_history_prompt_matches(cx);
                        cx.notify();
                        return;
                    }
                    _ if key.len() == 1 => {
                        self.history_prompt.append_text(key);
                        self.history_prompt.show_dropdown();
                        self.refresh_history_prompt_matches(cx);
                        cx.notify();
                        return;
                    }
                    _ => {
                        self.hide_history_prompt_dropdown();
                    }
                }
            } else {
                self.hide_history_prompt_dropdown();
            }
        }

        let accept_next_word_shortcuts = shortcuts_for(
            cx,
            action_id::TERMINAL_ACCEPT_NEXT_WORD,
            TERMINAL_ACCEPT_NEXT_WORD_DEFAULTS,
        );
        if keystroke_matches_shortcuts(&event.keystroke, &accept_next_word_shortcuts)
            && self.try_accept_next_word_history_prompt(cx)
        {
            return;
        }

        if modifiers.control && !modifiers.alt && !modifiers.platform {
            match key {
                "u" | "c" => self.clear_history_prompt(),
                _ if should_dismiss_history_prompt_for_keystroke(&event.keystroke) => {
                    self.dismiss_history_prompt();
                }
                _ => self.hide_history_prompt_dropdown(),
            }
        }

        if !modifiers.control && !modifiers.alt && !modifiers.platform {
            match key {
                "up" if self.try_navigate_history_prompt(false, cx) => return,
                "down" if self.try_navigate_history_prompt(true, cx) => return,
                "right" if self.try_accept_history_prompt(cx) => return,
                "backspace" => {
                    if self.history_prompt_enabled(cx) {
                        self.history_prompt.backspace();
                        if self.history_prompt.query_input().is_empty() {
                            self.suggestion_debounce.take();
                            cx.notify();
                        } else {
                            self.schedule_debounced_refresh(cx);
                        }
                    }
                }
                "enter" => {
                    let _ = self.try_accept_explicit_history_prompt(cx);
                    self.clear_history_prompt();
                }
                "left" | "home" | "end" | "delete" => {
                    self.dismiss_history_prompt();
                }
                "pageup" | "pagedown" => {
                    self.dismiss_history_prompt();
                }
                "escape" => {
                    self.dismiss_history_prompt();
                }
                _ => {
                    if should_defer_inline_history_prompt_input_to_text_system(&event.keystroke) {
                        // 普通文本输入统一走 EntityInputHandler::replace_text_in_range -> commit_text，
                        // 避免 keydown 与文本系统各自追加一次，导致 history_prompt 双写。
                    } else if should_dismiss_history_prompt_for_keystroke(&event.keystroke) {
                        self.dismiss_history_prompt();
                    }
                }
            }
        } else if modifiers.alt && !modifiers.control && !modifiers.platform {
            self.dismiss_history_prompt();
        } else {
            self.dismiss_history_prompt();
        }

        if !allow_ctrl_c_interrupt_passthrough && is_terminal_action_shortcut(&event.keystroke, cx)
        {
            return;
        }

        if let Some(command) = self
            .command_bar
            .read(cx)
            .command_for_shortcut(&event.keystroke)
        {
            let terminal = cx.entity();
            if prompt_for_quick_command_parameters(
                &command,
                cx.theme().muted_foreground,
                _window,
                cx,
                move |command, window, cx| {
                    terminal.update(cx, |terminal, cx| {
                        terminal.write_to_pty(command.into_bytes(), cx);
                        terminal.focus_terminal(window, cx);
                    });
                },
            ) {
                return;
            }
            self.write_to_pty(command.into_bytes(), cx);
            return;
        }

        let backspace_code = self.terminal.read(cx).telnet_backspace_code();
        if let Some(esc_str) =
            crate::keys::to_esc_str_with_backspace(&event.keystroke, &mode, false, backspace_code)
        {
            let bytes = match esc_str {
                Cow::Borrowed(s) => s.as_bytes().to_vec(),
                Cow::Owned(s) => s.into_bytes(),
            };
            self.write_to_pty(bytes, cx);
            return;
        }

        // 普通可打印字符由终端自己消费并停止传播：否则按键会继续进入 macOS
        // 的 NSTextInputContext，长按被系统截获为 Press-and-Hold 重音候选浮窗，
        // 同时抑制自动重复（vim 中长按 h/j/k/l 光标无法连续移动）。
        if let Some(text) = crate::keys::direct_input_text(&event.keystroke) {
            self.commit_text(text, cx);
            cx.stop_propagation();
        }
    }
}
