use super::*;
use one_core::dock::ToolDockLayout;

struct ToolDockRenderState {
    sidebar_size: Pixels,
    right_width: Pixels,
    render_internal_dock: bool,
    left_panel: Option<AnyElement>,
    right_panel: Option<AnyElement>,
    bottom_panel: Option<AnyElement>,
    /// 原地放大的扩展面板：铺满内容区，替代终端视口与左右面板。
    maximized: Option<AnyElement>,
}

struct CenterRegionState {
    font_family: SharedString,
    bottom_panel: Option<AnyElement>,
    sidebar_size: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CenterPrimaryContent {
    WorkspaceEditor,
    EmbeddedWorkspaceTerminal,
    RemoteFileEditor,
    EmbeddedTerminal,
    Terminal,
}

pub(super) fn center_primary_content(
    workspace_editor_open: bool,
    workspace_terminal_active: bool,
    remote_editor_open: bool,
    remote_terminal_active: bool,
) -> CenterPrimaryContent {
    if workspace_editor_open {
        if workspace_terminal_active {
            CenterPrimaryContent::EmbeddedWorkspaceTerminal
        } else {
            CenterPrimaryContent::WorkspaceEditor
        }
    } else if remote_editor_open {
        if remote_terminal_active {
            CenterPrimaryContent::EmbeddedTerminal
        } else {
            CenterPrimaryContent::RemoteFileEditor
        }
    } else {
        CenterPrimaryContent::Terminal
    }
}

struct RightRegionState {
    panel: Option<AnyElement>,
    sidebar_size: Pixels,
    width: Pixels,
}

impl TerminalView {
    pub(super) fn prepare_render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SharedString {
        let font_metrics = self.terminal_font_metrics(window, cx);
        if self.cell_width != font_metrics.cell_width {
            self.cell_width = font_metrics.cell_width;
            self.last_size = None;
        }
        self.line_height = self.font_size * self.line_height_scale;
        self.apply_pending_terminal_selection_actions(cx);
        self.apply_pending_terminal_actions(window, cx);
        self.apply_pending_render_cache_reset(cx);
        self.apply_pending_vi_scroll(cx);
        self.apply_pending_scrollbar_offset(cx);
        self.sync_recording_ticker(cx);
        self.sync_recording_playback_ticker(cx);
        self.sync_recording_playback_slider(window, cx);

        let terminal_mode = self.terminal_frame_snapshot.mode;
        self.handle_alt_screen_transition(terminal_mode, cx);
        font_metrics.effective_family
    }

    fn apply_pending_scrollbar_offset(&mut self, cx: &mut Context<Self>) {
        let Some(new_display_offset) = self.scrollbar_handle.take_future_display_offset() else {
            return;
        };
        if !self
            .scrollbar_handle
            .try_set_display_offset(new_display_offset)
        {
            self.scrollbar_handle
                .put_back_future_display_offset(new_display_offset);
            self.schedule_terminal_render_retry(cx);
        }
    }

    fn handle_alt_screen_transition(&mut self, terminal_mode: TermMode, cx: &mut Context<Self>) {
        let alt_screen = terminal_mode.contains(TermMode::ALT_SCREEN);
        if alt_screen == self.last_alt_screen {
            return;
        }
        tracing::info!(
            target: "terminal_residue",
            from = self.last_alt_screen,
            to = alt_screen,
            last_size = ?self.last_size,
            "alt_screen mode transition"
        );
        self.last_alt_screen = alt_screen;
        if alt_screen && self.last_size.is_some() {
            tracing::info!(target: "terminal_residue", "nudge_resize fired on enter alt_screen");
            self.terminal
                .update(cx, |terminal, _| terminal.nudge_resize());
        }
    }

    pub(super) fn render_tool_dock(
        &mut self,
        font_family: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.tool_dock_render_state(cx);
        let view = cx.entity().clone();
        let bounds_view = view.clone();
        let bg_color = self.current_theme.background;
        let center = CenterRegionState {
            font_family,
            bottom_panel: state.bottom_panel,
            sidebar_size: state.sidebar_size,
        };
        // 放大时右侧只留工具条：面板内容已经铺到内容区，不再重复画一份。
        let maximized_active = state.maximized.is_some();
        let right = RightRegionState {
            panel: if maximized_active {
                None
            } else {
                state.right_panel
            },
            sidebar_size: state.sidebar_size,
            width: if maximized_active {
                TOOLBAR_WIDTH
            } else {
                state.right_width
            },
        };

        h_flex()
            .debug_selector(|| "terminal-tool-dock-root".to_string())
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            // 拖动换算要用 dock 根元素的真实 bounds;事件监听元素自身是 0×0,
            // 而 window.bounds() 在嵌入面板里也不等于 dock 的位置。
            .on_prepaint(move |bounds, _, cx| {
                bounds_view.update(cx, |view, _| {
                    view.view_bounds = bounds;
                });
            })
            // 终端整块背景的唯一绘制点：窗口透明度只在这里按 alpha 合成一次。
            // surface 与 TerminalElement 不再重复铺同色底，否则多层叠加会让
            // 半透明背景接近不透明。
            .bg(bg_color)
            .key_context(TERMINAL_CONTEXT)
            .on_action(cx.listener(Self::start_recording_action))
            .on_action(cx.listener(Self::pause_recording_action))
            .on_action(cx.listener(Self::resume_recording_action))
            .on_action(cx.listener(Self::stop_recording_action))
            .when(state.maximized.is_none(), |this| {
                this.when_some(state.left_panel, |this, panel| {
                    this.child(self.render_left_region(panel, state.sidebar_size, cx))
                })
                .child(self.render_center_region(center, cx))
            })
            .when_some(state.maximized, |this, maximized| this.child(maximized))
            .when(state.render_internal_dock, |this| {
                this.child(self.render_right_region(right, cx))
            })
            .when(state.render_internal_dock, |this| {
                this.child(ResizeEventHandler { view })
            })
            .into_any_element()
    }

    fn tool_dock_render_state(&self, cx: &mut Context<Self>) -> ToolDockRenderState {
        let render_internal_dock = self.render_mode == TerminalRenderMode::Embedded;
        let layout = if render_internal_dock {
            self.terminal_tool_layout(cx)
        } else {
            TerminalToolDockLayout::default()
        };
        // 扩展面板与内建面板共用三边槽位：内建面板优先，扩展面板只补
        // 内建面板未占用的边。这里取“合并后每边最终显示的面板”。
        let extension_layout = if render_internal_dock {
            self.extension_tool_layout(cx)
        } else {
            ToolDockLayout::<SharedString>::default()
        };
        let sidebar_size = self.sidebar_panel_size;
        // 放大是侧栏级状态：面板还开着才生效（关闭/切换面板时自动失效）。
        let maximized_id = self
            .sidebar
            .read(cx)
            .maximized_extension_panel()
            .cloned()
            .filter(|id| self.sidebar.read(cx).is_extension_panel_open(id));
        let has_right = layout.has_right() || extension_layout.has_right();
        // 宽度按“合并后的右栏”算：内建面板优先，但只被扩展面板占用的边
        // 也要留出面板宽度，否则面板会被压进 44px 的工具条里（内容全部裁掉）。
        let right_width = if render_internal_dock && has_right {
            sidebar_size + TOOLBAR_WIDTH
        } else {
            px(0.0)
        };
        ToolDockRenderState {
            sidebar_size,
            right_width,
            render_internal_dock,
            left_panel: layout
                .left
                .map(|panel| self.render_internal_tool_panel(panel, SidebarPlacement::Left, cx))
                .or_else(|| {
                    extension_layout
                        .left
                        .map(|id| self.render_extension_tool_panel(id, SidebarPlacement::Left, cx))
                }),
            right_panel: layout
                .right
                .map(|panel| self.render_internal_tool_panel(panel, SidebarPlacement::Right, cx))
                .or_else(|| {
                    extension_layout
                        .right
                        .map(|id| self.render_extension_tool_panel(id, SidebarPlacement::Right, cx))
                }),
            bottom_panel: layout
                .bottom
                .map(|panel| self.render_internal_tool_panel(panel, SidebarPlacement::Bottom, cx))
                .or_else(|| {
                    extension_layout.bottom.map(|id| {
                        self.render_extension_tool_panel(id, SidebarPlacement::Bottom, cx)
                    })
                }),
            maximized: maximized_id.map(|id| {
                div()
                    .debug_selector(|| "terminal-tool-dock-maximized".to_string())
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.render_extension_tool_panel(id, SidebarPlacement::Right, cx))
                    .into_any_element()
            }),
        }
    }

    fn render_left_region(
        &mut self,
        panel: AnyElement,
        sidebar_size: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .debug_selector(|| "terminal-tool-dock-left".to_string())
            .relative()
            .h_full()
            .w(sidebar_size)
            .min_w(sidebar_size)
            .max_w(sidebar_size)
            .flex_shrink_0()
            .overflow_hidden()
            .child(self.render_sidebar_resize_handle(ResizingPanel::LeftSidebar, cx))
            .child(panel)
            .into_any_element()
    }

    fn render_center_region(
        &mut self,
        state: CenterRegionState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_command_bar = self.accepts_live_terminal_input(cx);
        let workspace_editor = self
            .workspace_editor
            .as_ref()
            .filter(|editor| editor.read(cx).has_open_tabs())
            .cloned();
        let remote_editor = self
            .remote_editor
            .as_ref()
            .filter(|editor| editor.read(cx).has_open_tabs())
            .cloned();
        let primary_kind = center_primary_content(
            workspace_editor.is_some(),
            workspace_editor
                .as_ref()
                .is_some_and(|editor| editor.read(cx).is_terminal_active()),
            remote_editor.is_some(),
            remote_editor
                .as_ref()
                .is_some_and(|editor| editor.read(cx).is_terminal_active()),
        );
        let primary_content = match primary_kind {
            CenterPrimaryContent::WorkspaceEditor
            | CenterPrimaryContent::EmbeddedWorkspaceTerminal => {
                let terminal_active =
                    primary_kind == CenterPrimaryContent::EmbeddedWorkspaceTerminal;
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(workspace_editor.expect("workspace editor is present"))
                    .when(terminal_active, |this| {
                        this.child(self.render_terminal_viewport(state.font_family.clone(), cx))
                            .when(show_command_bar, |this| {
                                this.child(self.command_bar.clone())
                            })
                    })
                    .into_any_element()
            }
            CenterPrimaryContent::RemoteFileEditor | CenterPrimaryContent::EmbeddedTerminal => {
                let terminal_active = primary_kind == CenterPrimaryContent::EmbeddedTerminal;
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(remote_editor.expect("remote editor is present"))
                    .when(terminal_active, |this| {
                        this.child(self.render_terminal_viewport(state.font_family, cx))
                            .when(show_command_bar, |this| {
                                this.child(self.command_bar.clone())
                            })
                    })
                    .into_any_element()
            }
            CenterPrimaryContent::Terminal => v_flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(self.render_terminal_viewport(state.font_family, cx))
                .when(show_command_bar, |this| {
                    this.child(self.command_bar.clone())
                })
                .into_any_element(),
        };
        v_flex()
            .debug_selector(|| "terminal-tool-dock-center".to_string())
            .flex_1()
            .h_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(primary_content)
            .child(self.render_terminal_session_footer(cx))
            .when_some(state.bottom_panel, |this, panel| {
                this.child(self.render_bottom_region(panel, state.sidebar_size, cx))
            })
            .into_any_element()
    }

    fn render_bottom_region(
        &mut self,
        panel: AnyElement,
        sidebar_size: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .debug_selector(|| "terminal-tool-dock-bottom".to_string())
            .relative()
            .w_full()
            .h(sidebar_size)
            .min_h(sidebar_size)
            .max_h(sidebar_size)
            .flex_shrink_0()
            .overflow_hidden()
            .child(self.render_sidebar_resize_handle(ResizingPanel::BottomSidebar, cx))
            .child(panel)
            .into_any_element()
    }

    fn render_right_region(
        &mut self,
        state: RightRegionState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .debug_selector(|| "terminal-tool-dock-right".to_string())
            .h_full()
            .w(state.width)
            .min_w(state.width)
            .max_w(state.width)
            .flex_shrink_0()
            .overflow_hidden()
            .when_some(state.panel, |this, panel| {
                this.child(self.render_right_panel(panel, state.sidebar_size, cx))
            })
            .child(
                div()
                    .debug_selector(|| "terminal-tool-dock-toolbar".to_string())
                    .h_full()
                    .w(TOOLBAR_WIDTH)
                    .min_w(TOOLBAR_WIDTH)
                    .max_w(TOOLBAR_WIDTH)
                    .flex_shrink_0()
                    .child(self.sidebar_toolbar.clone()),
            )
            .into_any_element()
    }

    fn render_right_panel(
        &mut self,
        panel: AnyElement,
        sidebar_size: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .relative()
            .h_full()
            .w(sidebar_size)
            .min_w(sidebar_size)
            .max_w(sidebar_size)
            .flex_shrink_0()
            .overflow_hidden()
            .child(self.render_sidebar_resize_handle(ResizingPanel::RightSidebar, cx))
            .child(panel)
            .into_any_element()
    }
}
