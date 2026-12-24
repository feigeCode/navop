use ai_chat_view::{
    AskAiEvent, DefaultAgentChatPanel, DefaultAgentChatPanelEvent, DefaultTargetReason,
    build_sidebar_resource_state, get_ask_ai_notifier,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement, Render, Styled, Subscription, Window, div,
};
use gpui_component::{ActiveTheme, Icon, Selectable, Size, h_flex, v_flex};
use one_assets::IconName;
use one_core::layout::TOOLBAR_WIDTH;
use one_core::storage::StoredConnection;
use one_ui::{IconButton, IconSize};
use rust_i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarPanel {
    AiChat,
}

#[derive(Clone, Debug)]
pub enum MongoSidebarEvent {
    PanelChanged,
    AskAi,
}

pub struct MongoSidebar {
    active_panel: Option<SidebarPanel>,
    ai_chat_panel: Entity<DefaultAgentChatPanel>,
    focus_handle: FocusHandle,
    is_active: bool,
    _subs: Vec<Subscription>,
}

impl MongoSidebar {
    pub fn new(
        connections: Vec<StoredConnection>,
        active_conn_id: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_connection = active_conn_id
            .and_then(|id| connections.iter().find(|conn| conn.id == Some(id)))
            .or_else(|| connections.first());
        let ai_access_levels = ai_chat_view::load_ai_access_levels(cx);
        let ai_chat_panel = if let Some(connection) = active_connection {
            let (scope, catalog, mentions) = build_sidebar_resource_state(
                connection,
                &connections,
                DefaultTargetReason::CurrentConnection,
                &ai_access_levels,
            );
            cx.new(|cx| {
                DefaultAgentChatPanel::new_sidebar_with_scope_and_catalog(
                    scope, catalog, mentions, window, cx,
                )
            })
        } else {
            cx.new(|cx| DefaultAgentChatPanel::new(window, cx))
        };

        let mut subs = Vec::new();

        // 面板除了「关闭」还会发 TurnStarted / TurnFinished / 子代理详情等事件，那些由
        // 工作台外壳处理。这里以前对任何事件都收起侧栏，用户一发消息（TurnStarted）AI
        // 面板就自己消失了。
        subs.push(cx.subscribe(
            &ai_chat_panel,
            |this, _, event: &DefaultAgentChatPanelEvent, cx| match event {
                DefaultAgentChatPanelEvent::Close => {
                    this.set_active_panel(None, cx);
                }
                // MongoDB 侧栏固定在页签内，没有「移动到另一侧」的去处。
                DefaultAgentChatPanelEvent::MoveTo(_)
                | DefaultAgentChatPanelEvent::TurnStarted { .. }
                | DefaultAgentChatPanelEvent::TurnFinished { .. }
                | DefaultAgentChatPanelEvent::RestoreTurn { .. }
                | DefaultAgentChatPanelEvent::OpenFileInReview { .. }
                | DefaultAgentChatPanelEvent::OpenTurnReview { .. }
                | DefaultAgentChatPanelEvent::SubagentPanelRequested { .. }
                | DefaultAgentChatPanelEvent::SubagentDetailRequested { .. }
                | DefaultAgentChatPanelEvent::SubagentDetailUpdated { .. } => {}
            },
        ));

        if let Some(notifier) = get_ask_ai_notifier(cx) {
            subs.push(
                cx.subscribe(&notifier, move |this, _, event: &AskAiEvent, cx| {
                    if this.is_active {
                        let AskAiEvent::Request(message) = event;
                        this.ask_ai(message.clone(), cx);
                    }
                }),
            );
        }

        Self {
            active_panel: None,
            ai_chat_panel,
            focus_handle: cx.focus_handle(),
            is_active: false,
            _subs: subs,
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let became_active = active && !self.is_active;
        let became_inactive = !active && self.is_active;
        self.is_active = active;
        if became_active && self.active_panel == Some(SidebarPanel::AiChat) {
            self.ai_chat_panel.update(cx, |panel, cx| {
                panel.on_sidebar_shown(cx);
            });
        }
        // 整个侧栏隐藏时 AI 面板也不可见了，释放它持有的 ACP 连接。
        if became_inactive && self.active_panel == Some(SidebarPanel::AiChat) {
            self.ai_chat_panel.update(cx, |panel, cx| {
                panel.deactivate(cx);
            });
        }
        cx.notify();
    }

    pub fn set_active_panel(&mut self, panel: Option<SidebarPanel>, cx: &mut Context<Self>) {
        if self.active_panel != panel {
            let was_ai_chat = self.active_panel == Some(SidebarPanel::AiChat);
            self.active_panel = panel;
            // 离开 AI 面板时释放内层视图，连带关闭它持有的 ACP 连接与 agent 进程。
            if was_ai_chat && panel != Some(SidebarPanel::AiChat) {
                self.ai_chat_panel.update(cx, |panel, cx| {
                    panel.deactivate(cx);
                });
            }
            if self.is_active && panel == Some(SidebarPanel::AiChat) {
                self.ai_chat_panel.update(cx, |panel, cx| {
                    panel.on_sidebar_shown(cx);
                });
            }
            cx.emit(MongoSidebarEvent::PanelChanged);
            cx.notify();
        }
    }

    pub fn toggle_panel(&mut self, panel: SidebarPanel, cx: &mut Context<Self>) {
        if self.active_panel == Some(panel) {
            self.set_active_panel(None, cx);
        } else {
            self.set_active_panel(Some(panel), cx);
        }
    }

    pub fn is_panel_visible(&self) -> bool {
        self.active_panel.is_some()
    }

    pub fn ask_ai(&mut self, message: String, cx: &mut Context<Self>) {
        if self.active_panel != Some(SidebarPanel::AiChat) {
            self.active_panel = Some(SidebarPanel::AiChat);
        }

        // 面板可能刚被关闭过（视图已释放），先让它进入展示态：视图为 None
        // 时会触发重建，消息暂存到 pending_message 后再送达。
        self.ai_chat_panel.update(cx, |panel, cx| {
            panel.on_sidebar_shown(cx);
        });
        self.ai_chat_panel.update(cx, |panel, cx| {
            panel.send_external_message(message, cx);
        });

        cx.emit(MongoSidebarEvent::AskAi);
        cx.notify();
    }

    fn render_toolbar_button(
        &self,
        panel: SidebarPanel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_active = self.active_panel == Some(panel);
        let item_size = Size::Size(one_ui::theme_geometry().layout.global_rail_item);

        IconButton::new(
            format!("mongodb-sidebar-btn-{panel:?}"),
            Icon::new(IconName::AILine),
        )
        .hit_size(item_size)
        .glyph_size(IconSize::Medium)
        .selected(is_active)
        .tooltip(t!("MongoSidebar.ai_chat").to_string())
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.toggle_panel(panel, cx);
        }))
    }

    pub fn render_toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let border_color = cx.theme().border;
        let muted_bg = cx.theme().muted;

        v_flex()
            .flex_shrink_0()
            .w(TOOLBAR_WIDTH)
            .h_full()
            .bg(muted_bg)
            .border_l_1()
            .border_color(border_color)
            .items_center()
            .py_2()
            .gap_1()
            .child(self.render_toolbar_button(SidebarPanel::AiChat, window, cx))
            .into_any_element()
    }

    pub fn render_panel_content(
        &self,
        panel: SidebarPanel,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        match panel {
            SidebarPanel::AiChat => self.ai_chat_panel.clone().into_any_element(),
        }
    }
}

impl EventEmitter<MongoSidebarEvent> for MongoSidebar {}

impl Focusable for MongoSidebar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MongoSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg_color = cx.theme().background;
        let active_panel = self.active_panel;

        h_flex()
            .h_full()
            .flex_shrink_0()
            .bg(bg_color)
            .when(active_panel.is_some(), |this| this.w_full())
            .when(active_panel.is_none(), |this| this.w(TOOLBAR_WIDTH))
            .when_some(active_panel, |this, panel| {
                this.child(
                    div()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .overflow_hidden()
                        .bg(bg_color)
                        .child(self.render_panel_content(panel, window, cx)),
                )
            })
            .child(self.render_toolbar(window, cx))
    }
}
