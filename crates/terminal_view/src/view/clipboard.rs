use super::paste_confirm_dialog::PasteConfirmKind;
use super::*;

impl TerminalView {
    pub(super) fn copy(&mut self, _: &Copy, window: &mut Window, cx: &mut Context<Self>) {
        // 如果本次 Copy 是由纯 Ctrl+C 快捷键触发（用户将 terminal.copy 自定义为 ctrl-c），
        // 且终端当前没有选区：放行并透传 \x03 中断信号，兼容 Windows Terminal 习惯。
        if self.has_copyable_selection(cx) {
            if let Some(text) = self.block_selection_text(cx) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            } else if let Some(text) = self.selection_text(cx) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            // 复制后立刻清掉选中背景：留着高亮会让用户怀疑组合键没生效（issue #199）。
            self.clear_selection_after_copy(cx);
            self.focus_terminal(window, cx);
            return;
        }
        if self.should_propagate_empty_copy_as_ctrl_c(cx) {
            cx.propagate();
            return;
        }
        // 复制后立刻清掉选中背景：留着高亮会让用户怀疑组合键没生效（issue #199）。
        self.clear_selection_after_copy(cx);
        self.focus_terminal(window, cx);
    }

    pub(super) fn has_copyable_selection(&self, cx: &App) -> bool {
        self.block_selection_text(cx).is_some() || self.selection_text(cx).is_some()
    }

    /// 仅当用户把 `terminal.copy` 绑定包含纯 `ctrl-c`（且非只读/回放终端）时，
    /// 允许无选区的 Copy action 透传回 `handle_key_event` 发送 `\x03`。
    fn should_propagate_empty_copy_as_ctrl_c(&self, cx: &App) -> bool {
        if !self.accepts_live_terminal_input(cx) {
            return false;
        }
        let copy_shortcuts = shortcuts_for(cx, action_id::TERMINAL_COPY, &[TERMINAL_COPY_SHORTCUT]);
        let ctrl_c = Keystroke::parse_with_os("ctrl-c", one_core::keybindings::current_os()).ok();
        ctrl_c.is_some_and(|ks| keystroke_matches_shortcuts(&ks, &copy_shortcuts))
    }

    /// 复制完成后清空终端选区与块选区。
    ///
    /// 走 `PendingTerminalAction` 而不是直接改 `term`，这样 `try_lock_unfair`
    /// 失败时动作会进重试队列，不会在终端正忙时静默丢掉这次清理。
    fn clear_selection_after_copy(&mut self, cx: &mut Context<Self>) {
        let had_block_selection = self.block_selection.take().is_some();
        self.mouse_state.block_selecting = false;
        if had_block_selection {
            cx.notify();
        }
        self.apply_or_queue_terminal_action(
            PendingTerminalAction::ClearSelectionAfterCopy,
            None,
            cx,
        );
    }

    pub(super) fn block_selection_text(&self, cx: &App) -> Option<String> {
        let selection = self.block_selection?;
        if selection.is_empty() {
            return None;
        }

        let term = self.terminal.read(cx).term().clone();
        let selection_text = match term.try_lock_unfair() {
            Some(term) => block_selection_text_from_term(&term, Some(selection)),
            None => self.terminal_frame_snapshot.block_selection_text.clone(),
        };
        selection_text
    }

    pub(super) fn selection_text(&self, cx: &App) -> Option<String> {
        let term = self.terminal.read(cx).term().clone();
        let selection_text = match term.try_lock_unfair() {
            Some(term) => selection_text_from_term(&term),
            None => self.terminal_frame_snapshot.selection_text.clone(),
        };
        selection_text
    }

    pub(super) fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) {
            // 凭据/MFA 捕获期间（仅活会话会出现）粘贴直接进入内联输入缓冲。
            if self.credential_capture.is_some() {
                if let Some(clipboard) = cx.read_from_clipboard() {
                    if let Some(text) = clipboard.text() {
                        self.capture_append_text(&text, cx);
                    }
                }
            }
            return;
        }
        if let Some(clipboard) = cx.read_from_clipboard() {
            let live_connection_kind = self.terminal.read(cx).live_connection_kind();
            let mode = self.terminal_frame_snapshot.mode;
            let Some(connection_kind) = live_connection_kind else {
                return;
            };
            let should_upload_image = should_upload_clipboard_image_to_remote_cli(
                self.paste_image_upload,
                connection_kind,
                mode,
            );

            let mut clipboard_image = clipboard_image_from_item(&clipboard);

            if should_upload_image {
                if let Some(image) = clipboard_image.take() {
                    self.paste_clipboard_image_to_remote_cli(image, window, cx);
                    return;
                }
            }
            // SSH 终端关闭了图片上传：不把本地路径误发到远端 shell，
            // 但也不能静默丢弃——明确提示用户在设置里开了口子（#529）。
            if clipboard_image_upload_is_disabled(
                self.paste_image_upload,
                connection_kind,
                clipboard_image.is_some(),
            ) {
                window.push_notification(
                    Notification::info(t!("TerminalView.clipboard_image_upload_disabled"))
                        .autohide(true),
                    cx,
                );
                return;
            }
            // 本地/串口终端没有远端可上传：把图片存到临时目录再粘贴路径，
            // 避免像以前那样整段粘贴静默失败（#529）。
            if connection_kind != TerminalConnectionKind::Ssh {
                if let Some(image) = clipboard_image {
                    self.paste_clipboard_image_to_local_cli(image, window, cx);
                    return;
                }
            }
            if let Some(text) = clipboard.text() {
                self.paste_text(&text, window, cx);
            }
        }
    }

    pub(super) fn increase_font(
        &mut self,
        _: &IncreaseFont,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.increase_font_size(cx);
        self.sync_sidebar_theme(window, cx);
    }

    pub(super) fn decrease_font(
        &mut self,
        _: &DecreaseFont,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.decrease_font_size(cx);
        self.sync_sidebar_theme(window, cx);
    }

    pub(super) fn reset_font(
        &mut self,
        _: &ResetFont,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_font_size(cx);
        self.sync_sidebar_theme(window, cx);
        window.push_notification(
            Notification::info(t!("TerminalView.font_reset_triggered").to_string()).autohide(true),
            cx,
        );
    }

    /// 粘贴文本到终端
    ///
    /// 统一使用 bracketed paste 模式处理所有粘贴操作，确保：
    /// 1. 多行文本不会被立即执行（每一行都需要用户确认）
    /// 2. 保持文本的完整性，让用户可以检查后再执行
    /// 3. 避免意外执行危险命令
    pub(super) fn paste_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        let text = normalize_paste_line_endings(text);
        let text = text.as_ref();
        // 粘贴决策读实时模式：渲染快照可能滞后于远端 2004 翻转（issue #198）。
        let mode = self.live_term_mode(cx);

        // ALT_SCREEN（如 Vim、less）属于全屏交互程序，粘贴内容不会像 shell 那样直接执行。
        // 这里跳过高危/多行确认，避免编辑器场景误弹确认框。
        if mode.contains(TermMode::ALT_SCREEN) {
            self.paste_text_unchecked(text, window, cx);
            return;
        }

        if self.confirm_high_risk_command && Self::contains_high_risk_command(text) {
            self.show_paste_confirm_dialog(
                text.to_string(),
                PasteConfirmKind::HighRiskCommand,
                window,
                cx,
            );
            return;
        }

        let is_bracketed_paste = mode.contains(TermMode::BRACKETED_PASTE);

        if !is_bracketed_paste {
            if let Some(hazard) = detect_unbracketed_paste_hazard(text) {
                self.show_unbracketed_paste_block_dialog(text, hazard, window, cx);
                return;
            }
        }

        let is_multiline = multiline_non_empty_line_count(text) > 1;
        if self.confirm_multiline_paste && is_multiline && !is_bracketed_paste {
            self.show_paste_confirm_dialog(
                text.to_string(),
                PasteConfirmKind::MultilineUnbracketed,
                window,
                cx,
            );
            return;
        }

        // 大体量粘贴无论是否 bracketed 都确认：bracketed 只防意外执行，
        // 不防贴错内容；超阈值内容直接写入 PTY 也会造成前端卡顿。
        if is_large_paste(text) {
            self.show_paste_confirm_dialog(
                text.to_string(),
                PasteConfirmKind::LargePaste,
                window,
                cx,
            );
            return;
        }

        self.paste_text_unchecked(text, window, cx);
    }

    pub(super) fn paste_text_unchecked(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_live_terminal_input(cx) {
            return;
        }
        let text = normalize_paste_line_endings(text);
        let text = text.as_ref();
        // 仅在应用请求 bracketed paste 模式时才包装，避免把控制序列
        // 原样送进不支持的程序（例如 Vim 未开启时可能导致光标/位置异常）。
        // 与 paste_text 相同：这里也必须读实时模式，弹窗确认期间模式可能
        // 已被远端翻转（issue #198）。
        let mode = self.live_term_mode(cx);
        self.apply_paste_to_history_prompt(text, cx);
        self.write_to_pty(terminal_paste_bytes(text, mode), cx);
        self.focus_terminal(window, cx);
    }
}

pub(super) fn block_selection_text_from_term(
    term: &Term<GpuiEventProxy>,
    selection: Option<BlockSelection>,
) -> Option<String> {
    let selection = selection.filter(|selection| !selection.is_empty())?;
    let columns = term.columns();
    let screen_lines = term.screen_lines();
    let content = term.renderable_content();
    let display_offset = content.display_offset;
    let mut rows = vec![vec![' '; columns]; screen_lines];

    for cell in content.display_iter {
        let screen_line = cell.point.line.0 + display_offset as i32;
        let Ok(row) = usize::try_from(screen_line) else {
            continue;
        };
        if row >= rows.len() || cell.point.column.0 >= columns {
            continue;
        }
        rows[row][cell.point.column.0] = cell.c;
    }

    let rows = rows
        .into_iter()
        .map(|chars| chars.into_iter().collect::<String>())
        .collect::<Vec<_>>();
    block_selection_text_from_rows(&rows, selection.anchor, selection.active)
}
