//! 单个子代理的右侧详情：运行中显示实时上报的进度，完成后回放完整推理。
//!
//! 外部 ACP agent 把子代理跑在独立子会话里，子会话地址通常只在结束时随工具结果
//! 送达。因此运行中先展示已有的任务与进度摘要；拿到地址后再按需 `session/load`，
//! 不为了自动切换而反复重放整段历史。
//!
//! 面板不持有转录，而是从 [`DefaultAgentChatPanel`] 取快照。详情转录用修订号去重，
//! 运行中的摘要列表则是有界的小数据，跟随当前会话的通知刷新。

use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    ScrollHandle, SharedString, Styled as _, Subscription, Window, div,
};
use gpui_component::{ActiveTheme as _, Icon, Sizable as _, v_flex};
use one_assets::IconName;
use rust_i18n::t;

use crate::acp::detail_session_id_for;
use crate::default_panel::{DefaultAgentChatPanel, DefaultAgentChatPanelEvent};
use crate::message::ChatMessageUI;
use crate::message_view::render_messages;
use crate::subagent_progress::render_subagent_progress;

/// 已完成子代理的回放目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentDetailTarget {
    /// 发起详情的会话。
    pub session_id: String,
    /// 子会话的协议 id。
    pub acp_session_id: String,
    /// 卡片标题；面板头部展示。
    pub title: String,
}

impl SubagentDetailTarget {
    /// 详情会话的内置 id（转录的键）。
    pub fn detail_session_id(&self) -> String {
        detail_session_id_for(&self.acp_session_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SubagentPanelTarget {
    Running {
        session_id: String,
        subagent_id: String,
        title: String,
    },
    Detail(SubagentDetailTarget),
}

impl SubagentPanelTarget {
    fn session_id(&self) -> &str {
        match self {
            Self::Running { session_id, .. } => session_id,
            Self::Detail(target) => &target.session_id,
        }
    }

    fn title(&self) -> &str {
        match self {
            Self::Running { title, .. } => title,
            Self::Detail(target) => &target.title,
        }
    }
}

fn target_matches_session(target: &SubagentPanelTarget, session_id: &str) -> bool {
    target.session_id() == session_id
}

/// 子代理详情页签。
pub struct SubagentDetailPanel {
    /// 内层聊天面板；运行列表与转录的权威副本都在它那里。
    chat: Entity<DefaultAgentChatPanel>,
    target: Option<SubagentPanelTarget>,
    /// 上次取详情快照时的状态令牌（转录修订号, 是否有失败文案）。
    cached_token: Option<(u64, bool)>,
    cached_messages: Vec<ChatMessageUI>,
    cached_error: Option<String>,
    scroll_handle: ScrollHandle,
    _chat_events: Subscription,
    _chat_observation: Subscription,
}

impl SubagentDetailPanel {
    pub fn new(chat: Entity<DefaultAgentChatPanel>, cx: &mut Context<Self>) -> Self {
        let chat_events = cx.subscribe(&chat, |this, _, event: &DefaultAgentChatPanelEvent, cx| {
            match event {
                DefaultAgentChatPanelEvent::SubagentPanelRequested {
                    session_id,
                    subagent_id,
                    title,
                } => {
                    this.select_target(SubagentPanelTarget::Running {
                        session_id: session_id.clone(),
                        subagent_id: subagent_id.clone(),
                        title: title.clone(),
                    });
                    cx.notify();
                }
                DefaultAgentChatPanelEvent::SubagentDetailRequested {
                    session_id,
                    acp_session_id,
                    title,
                } => {
                    this.select_target(SubagentPanelTarget::Detail(SubagentDetailTarget {
                        session_id: session_id.clone(),
                        acp_session_id: acp_session_id.clone(),
                        title: title.clone(),
                    }));
                    cx.notify();
                }
                DefaultAgentChatPanelEvent::SubagentDetailUpdated { detail_session_id } => {
                    if matches!(&this.target, Some(SubagentPanelTarget::Detail(target)) if target.detail_session_id() == *detail_session_id)
                    {
                        cx.notify();
                    }
                }
                _ => {}
            }
        });
        let chat_observation = cx.observe(&chat, |this, chat, cx| {
            let session_changed = this.target.as_ref().is_some_and(|target| {
                chat.read(cx)
                    .current_session_id(cx)
                    .is_some_and(|session_id| !target_matches_session(target, &session_id))
            });
            if session_changed {
                // 工具调用 id 只在自己的会话里有意义，不能拿去匹配下一条会话。
                this.clear_target();
                cx.notify();
            } else if matches!(this.target, Some(SubagentPanelTarget::Running { .. })) {
                // 只有运行摘要跟随主会话通知；详情不随主会话每个 token 重绘。
                cx.notify();
            }
        });
        Self {
            chat,
            target: None,
            cached_token: None,
            cached_messages: Vec::new(),
            cached_error: None,
            scroll_handle: ScrollHandle::new(),
            _chat_events: chat_events,
            _chat_observation: chat_observation,
        }
    }

    fn select_target(&mut self, target: SubagentPanelTarget) {
        self.clear_target();
        self.target = Some(target);
    }

    fn clear_target(&mut self) {
        self.target = None;
        self.cached_token = None;
        self.cached_messages.clear();
        self.cached_error = None;
        self.scroll_handle
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
    }

    fn refresh_snapshot(&mut self, cx: &App) {
        let Some(SubagentPanelTarget::Detail(target)) = self.target.as_ref() else {
            return;
        };
        let detail_session_id = target.detail_session_id();
        let Some((revision, has_error, messages, error)) = self
            .chat
            .read(cx)
            .subagent_detail_snapshot(&detail_session_id, cx)
        else {
            return;
        };
        let token = (revision, has_error);
        if self.cached_token == Some(token) {
            return;
        }
        self.cached_token = Some(token);
        self.cached_messages = messages;
        self.cached_error = error;
    }

    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let title: SharedString = self
            .target
            .as_ref()
            .map(|target| SharedString::from(target.title().to_string()))
            .unwrap_or_else(|| t!("Workbench.panel_subagent").into());
        let subtitle = match self.target.as_ref() {
            Some(SubagentPanelTarget::Running { .. }) => {
                t!("AgentUi.subagent_running_hint").to_string()
            }
            Some(SubagentPanelTarget::Detail(_)) => t!("AgentUi.subagent_detail_hint").to_string(),
            None => t!("AgentUi.subagent_detail_empty").to_string(),
        };
        div()
            .debug_selector(|| "subagent-detail-header".to_string())
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(subtitle),
                    ),
            )
    }

    fn render_placeholder(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let (icon, text) = if self.target.is_none() {
            (
                IconName::Bot,
                t!("AgentUi.subagent_detail_empty").to_string(),
            )
        } else if let Some(error) = self.cached_error.clone() {
            (IconName::TriangleAlert, error)
        } else {
            (
                IconName::LoaderCircle,
                t!("AgentUi.subagent_detail_loading").to_string(),
            )
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .p_6()
            .child(
                Icon::new(icon)
                    .text_color(theme.muted_foreground)
                    .with_size(gpui_component::Size::Large),
            )
            .child(
                div()
                    .max_w_full()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(text),
            )
            .into_any_element()
    }
}

impl Render for SubagentDetailPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_snapshot(cx);
        let background = cx.theme().background;
        let body = match self.target.as_ref() {
            Some(SubagentPanelTarget::Running { subagent_id, .. }) => {
                let subagents = self.chat.read(cx).subagent_items(cx);
                let selected = subagents
                    .iter()
                    .find(|item| item.id.as_ref() == subagent_id.as_str());
                render_subagent_progress(selected, cx)
            }
            Some(SubagentPanelTarget::Detail(_)) if !self.cached_messages.is_empty() => {
                render_messages(&self.cached_messages, &self.scroll_handle, window, cx)
            }
            _ => self.render_placeholder(cx),
        };

        v_flex()
            .debug_selector(|| "subagent-detail-panel".to_string())
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(background)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().min_w_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_targets_cannot_cross_session_boundaries() {
        let running = SubagentPanelTarget::Running {
            session_id: "session-a".to_string(),
            subagent_id: "shared-call-id".to_string(),
            title: "reviewer".to_string(),
        };
        let detail = SubagentPanelTarget::Detail(SubagentDetailTarget {
            session_id: "session-a".to_string(),
            acp_session_id: "ses_child".to_string(),
            title: "reviewer".to_string(),
        });

        for target in [running, detail] {
            assert!(target_matches_session(&target, "session-a"));
            assert!(
                !target_matches_session(&target, "session-b"),
                "即使工具调用 id 相同，也不能把旧目标渲染到新会话"
            );
        }
    }
}
