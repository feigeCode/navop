use super::*;

struct TerminalViewportState {
    font_family: SharedString,
    has_selection: bool,
    selection_text: Option<String>,
    accepts_live_input: bool,
    right_click_paste: bool,
    show_scrollbar: bool,
    is_locked: bool,
    hide_output: bool,
}

pub(super) fn terminal_viewport_bounds(
    surface_bounds: Bounds<Pixels>,
    content_mask_bounds: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let intersection = surface_bounds.intersect(&content_mask_bounds);
    if intersection.size.width <= px(0.0) || intersection.size.height <= px(0.0) {
        return Bounds::new(surface_bounds.origin, size(px(0.0), px(0.0)));
    }

    Bounds::new(
        surface_bounds.origin,
        size(
            (intersection.right() - surface_bounds.origin.x).max(px(0.0)),
            (intersection.bottom() - surface_bounds.origin.y).max(px(0.0)),
        ),
    )
}

impl TerminalView {
    pub(super) fn render_terminal_viewport(
        &mut self,
        font_family: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.terminal_viewport_state(font_family, cx);
        let show_scrollbar = state.show_scrollbar;
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.render_terminal_core(state, cx))
            .when(self.search_open, |this| {
                this.child(self.render_terminal_search_bar(cx))
            })
            .when(show_scrollbar, |this| {
                this.child(self.render_terminal_scrollbar())
            })
            .into_any_element()
    }

    fn terminal_viewport_state(
        &self,
        font_family: SharedString,
        cx: &App,
    ) -> TerminalViewportState {
        let accepts_live_input = self.accepts_live_terminal_input(cx);
        let terminal = self.terminal.read(cx);
        let selection_text = self
            .terminal_frame_snapshot
            .block_selection_text
            .clone()
            .or_else(|| self.terminal_frame_snapshot.selection_text.clone());
        let has_selection =
            self.terminal_frame_snapshot.selection_present || selection_text.is_some();
        let terminal_mode = self.terminal_frame_snapshot.mode;
        let history_size = self.terminal_frame_snapshot.history_size;
        TerminalViewportState {
            font_family,
            has_selection,
            selection_text,
            accepts_live_input,
            right_click_paste: self.right_click_paste && accepts_live_input,
            show_scrollbar: (!accepts_live_input || !terminal_mode.contains(TermMode::ALT_SCREEN))
                && history_size > 0,
            is_locked: terminal.is_locked(),
            hide_output: terminal.hide_output(),
        }
    }

    fn render_terminal_core(
        &mut self,
        state: TerminalViewportState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus_handle = self.focus_handle.clone();
        div()
            .track_focus(&focus_handle)
            .key_context(TERMINAL_CONTEXT)
            .on_action(cx.listener(Self::send_tab))
            .on_action(cx.listener(Self::send_shift_tab))
            .on_action(cx.listener(Self::send_ctrl_b))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear_screen))
            .on_action(cx.listener(Self::clear_selection))
            .on_action(cx.listener(Self::search_forward))
            .on_action(cx.listener(Self::search_backward))
            .on_action(cx.listener(Self::toggle_vi_mode))
            .on_action(cx.listener(Self::increase_font))
            .on_action(cx.listener(Self::decrease_font))
            .on_action(cx.listener(Self::reset_font))
            .on_action(cx.listener(Self::scroll_line_up))
            .on_action(cx.listener(Self::scroll_line_down))
            .on_action(cx.listener(Self::scroll_page_up))
            .on_action(cx.listener(Self::scroll_page_down))
            .on_key_down(cx.listener(Self::handle_key_event))
            .flex_1()
            .relative()
            .overflow_hidden()
            .on_scroll(cx.listener(Self::handle_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(Self::handle_middle_mouse_down),
            )
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .child(self.render_input_canvas(cx))
            .when(!state.hide_output, |this| {
                this.child(self.render_terminal_surface(&state, cx))
            })
            .when(state.is_locked, |this| {
                this.child(self.render_session_lock_overlay(state.hide_output, cx))
            })
            .when_some(self.render_addon_tooltip(), |this, tooltip| {
                this.child(tooltip)
            })
            .into_any_element()
    }

    fn render_input_canvas(&self, cx: &mut Context<Self>) -> AnyElement {
        let focus_handle = self.focus_handle.clone();
        canvas(|_bounds, _window, _cx| {}, {
            let entity = cx.entity().downgrade();
            let focus_handle = focus_handle.clone();
            move |bounds, _state, window, cx| {
                if let Some(entity) = entity.upgrade() {
                    let input_handler = ElementInputHandler::new(bounds, entity);
                    window.handle_input(&focus_handle, input_handler, cx);
                }
            }
        })
        .absolute()
        .left(px(12.0))
        .right(px(12.0))
        .top(px(12.0))
        .bottom(px(12.0))
        .into_any_element()
    }

    fn render_terminal_surface(
        &mut self,
        state: &TerminalViewportState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity().clone();
        let bounds_view = cx.entity().downgrade();
        let sidebar = self.sidebar.clone();
        // 背景由 render_tool_dock 的根容器统一绘制一次：这里再铺一层同色底会让
        // 半透明背景在多图层叠后接近不透明（窗口透明度失效），见 render_layout.rs。
        let terminal_surface = div()
            .absolute()
            .left(px(12.0))
            .right(px(12.0))
            .top(px(12.0))
            .bottom(px(12.0))
            .overflow_hidden()
            .on_prepaint(move |bounds, window, cx| {
                let viewport_bounds =
                    terminal_viewport_bounds(bounds, window.content_mask().bounds);
                let _ = bounds_view.update(cx, |this, cx| {
                    this.terminal_bounds = viewport_bounds;
                    let mut metrics = this.scrollbar_metrics.borrow_mut();
                    metrics.viewport_size = viewport_bounds.size;
                    metrics.line_height = this.line_height;
                    metrics.cell_width = this.cell_width;
                    drop(metrics);
                    this.resize_if_needed(viewport_bounds, cx);
                });
            })
            .child(self.render_terminal(state.font_family.clone(), cx))
            .when_some(self.render_history_prompt_overlay(cx), |this, overlay| {
                this.child(overlay)
            })
            .when_some(self.render_keychain_prompt_overlay(cx), |this, overlay| {
                this.child(overlay)
            });
        if state.right_click_paste {
            return terminal_surface
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(Self::handle_right_mouse_down),
                )
                .into_any_element();
        }
        let has_selection = state.has_selection;
        let selection_text = state.selection_text.clone();
        let accepts_live_input = state.accepts_live_input;
        terminal_surface
            .context_menu(move |menu, window, cx| {
                Self::build_context_menu(
                    menu,
                    has_selection,
                    selection_text.clone(),
                    accepts_live_input,
                    &view,
                    &sidebar,
                    window,
                    cx,
                )
            })
            .into_any_element()
    }

    fn render_addon_tooltip(&self) -> Option<AnyElement> {
        let (tooltip, position) = self.addon_manager.tooltip().zip(self.mouse_position)?;
        let colors = self.current_theme.colors();
        let relative_x = position.x - self.terminal_bounds.origin.x;
        let relative_y = position.y - self.terminal_bounds.origin.y;
        Some(
            div()
                .absolute()
                .left(relative_x + px(10.0))
                .top(relative_y + px(20.0))
                .px_2()
                .py_1()
                .bg(colors.muted)
                .rounded_md()
                .shadow_md()
                .text_size(px(11.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .px_1()
                                .bg(colors.background)
                                .rounded_sm()
                                .text_color(colors.foreground)
                                .child(tooltip.action_hint),
                        )
                        .child(
                            div()
                                .text_color(colors.muted_foreground)
                                .child(tooltip.action_text),
                        ),
                )
                .child(
                    div()
                        .text_color(tooltip.display_color)
                        .overflow_hidden()
                        .max_w(px(400.0))
                        .text_ellipsis()
                        .child(tooltip.display_text),
                )
                .into_any_element(),
        )
    }

    fn render_terminal_scrollbar(&self) -> AnyElement {
        div()
            .absolute()
            .top(px(12.0))
            .right(px(4.0))
            .bottom(px(12.0))
            .w(px(12.0))
            .child(
                Scrollbar::vertical(&self.scrollbar_handle)
                    .viewport_from_layout()
                    .mode(ScrollbarMode::Always),
            )
            .into_any_element()
    }

    fn render_session_lock_overlay(&self, hide_output: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        if hide_output {
            return div()
                .absolute()
                .left(px(12.0))
                .right(px(12.0))
                .top(px(12.0))
                .bottom(px(12.0))
                .bg(self.current_theme.background)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Icon::new(IconName::Key).with_size(IconSize::Hero).color())
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .text_size(px(14.0))
                        .child(t!("SessionLock.hidden_notice")),
                )
                .into_any_element();
        }
        div()
            .absolute()
            .top(px(16.0))
            .left(px(16.0))
            .right(px(16.0))
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .min_w_0()
                    .max_w(px(760.0))
                    .gap_3()
                    .px_4()
                    .py_3()
                    .bg(theme.popover)
                    .border_1()
                    .border_color(theme.border)
                    .rounded_lg()
                    .shadow_lg()
                    .child(
                        div()
                            .text_color(theme.foreground)
                            .text_size(px(14.0))
                            .child(t!("SessionLock.locked_notice")),
                    ),
            )
            .into_any_element()
    }
}
