//! 单个子代理的实时运行视图：任务、状态与已上报的工具进度。

use gpui::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use one_assets::IconName;
use rust_i18n::t;

use crate::agent_cards::OpenSubagentDetail;
use crate::input::ComposerSubAgentItem;
use crate::theme::{AgentChatTheme, active_agent_chat_theme, themed_markdown};

struct MarkdownSection {
    id_suffix: &'static str,
    label: String,
    content: String,
}

pub(crate) fn render_subagent_progress(
    selected: Option<&ComposerSubAgentItem>,
    cx: &App,
) -> gpui::AnyElement {
    let Some(item) = selected else {
        return render_missing(cx);
    };
    let theme = active_agent_chat_theme(cx);
    v_flex()
        .id("subagent-progress")
        .debug_selector(|| "subagent-progress".to_string())
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .p_4()
        .gap_4()
        .child(render_status(item, &theme, cx))
        .child(render_markdown_section(
            item,
            MarkdownSection {
                id_suffix: "task",
                label: t!("AgentUi.subagent_task_label").to_string(),
                content: item.task.to_string(),
            },
            &theme,
        ))
        .child(render_progress(item, &theme))
        .when_some(item.acp_session_id.clone(), |this, session_id| {
            this.child(render_full_reasoning_entry(item, session_id))
        })
        .into_any_element()
}

fn render_full_reasoning_entry(
    item: &ComposerSubAgentItem,
    session_id: String,
) -> gpui::AnyElement {
    let title = item.name.to_string();
    let subagent_id = item.id.to_string();
    let selector_session_id = session_id.clone();
    div()
        .debug_selector(move || format!("subagent-open-detail-{selector_session_id}"))
        .child(
            Button::new(SharedString::from(format!(
                "subagent-open-detail-button-{subagent_id}"
            )))
            .ghost()
            .small()
            .label(t!("AgentUi.subagent_open_detail").to_string())
            .on_click(move |_, window, cx| {
                window.dispatch_action(
                    Box::new(OpenSubagentDetail {
                        subagent_id: subagent_id.clone(),
                        acp_session_id: session_id.clone(),
                        title: title.clone(),
                    }),
                    cx,
                );
            }),
        )
        .into_any_element()
}

fn render_status(
    item: &ComposerSubAgentItem,
    theme: &AgentChatTheme,
    cx: &App,
) -> gpui::AnyElement {
    let (icon, icon_color) = status_style(item.status.as_ref(), cx);
    let selector = item.id.to_string();
    h_flex()
        .debug_selector(move || format!("subagent-progress-item-{selector}"))
        .w_full()
        .min_w_0()
        .gap_2()
        .child(Icon::new(icon).text_color(icon_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_base()
                .font_semibold()
                .text_color(theme.foreground)
                .child(item.name.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(status_label(item.status.as_ref())),
        )
        .into_any_element()
}

fn render_markdown_section(
    item: &ComposerSubAgentItem,
    section: MarkdownSection,
    theme: &AgentChatTheme,
) -> gpui::AnyElement {
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(section.label),
        )
        .child(
            themed_markdown(
                SharedString::from(format!("subagent-{}-{}", item.id, section.id_suffix)),
                section.content,
                theme,
            )
            .text_sm()
            .selectable(true),
        )
        .into_any_element()
}

fn render_progress(item: &ComposerSubAgentItem, theme: &AgentChatTheme) -> gpui::AnyElement {
    if item.summary.is_empty() {
        return div()
            .w_full()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(t!("AgentUi.subagent_progress_waiting").to_string())
            .into_any_element();
    }
    render_markdown_section(
        item,
        MarkdownSection {
            id_suffix: "progress",
            label: t!("AgentUi.subagent_progress_label").to_string(),
            content: item.summary.to_string(),
        },
        theme,
    )
}

fn render_missing(cx: &App) -> gpui::AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_6()
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(t!("AgentUi.subagent_not_in_current_session").to_string()),
        )
        .into_any_element()
}

fn status_style(status: &str, cx: &App) -> (IconName, gpui::Hsla) {
    match status {
        "completed" => (IconName::CircleCheck, cx.theme().success),
        "failed" => (IconName::CircleX, cx.theme().danger),
        "running" | "in_progress" => (IconName::LoaderCircle, cx.theme().warning),
        _ => (IconName::Bot, cx.theme().muted_foreground),
    }
}

fn status_label(status: &str) -> String {
    match status {
        "completed" => t!("AgentUi.completed_state").to_string(),
        "running" | "in_progress" => t!("AgentUi.in_progress").to_string(),
        "failed" => t!("AgentUi.failed").to_string(),
        "cancelled" => t!("AgentUi.cancelled").to_string(),
        _ => t!("AgentUi.pending").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext, Window, px};

    struct ProgressRoot {
        item: ComposerSubAgentItem,
    }

    impl Render for ProgressRoot {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(400.0))
                .h(px(600.0))
                .child(render_subagent_progress(Some(&self.item), cx))
        }
    }

    #[gpui::test]
    fn completed_acp_subagent_exposes_the_full_reasoning_entry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let item = ComposerSubAgentItem::new("sub-1", "reviewer", "检查事件流", "completed")
            .with_acp_session_id("ses_child".to_string());
        let (_, cx) = cx.add_window_view(move |_window, _cx| ProgressRoot { item });

        assert!(
            cx.debug_bounds("subagent-open-detail-ses_child").is_some(),
            "运行面板完成后必须能按需打开完整推理"
        );
    }

    #[gpui::test]
    fn long_progress_stays_inside_the_sidebar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let item = ComposerSubAgentItem::new(
            "long-task",
            "reviewer",
            "很长的运行任务".repeat(200),
            "running",
        )
        .with_summary("仍在读取事件流".repeat(200));
        let (_, cx) = cx.add_window_view(move |_window, _cx| ProgressRoot { item });

        let panel = cx
            .debug_bounds("subagent-progress")
            .expect("子代理运行详情应该渲染");
        let status = cx
            .debug_bounds("subagent-progress-item-long-task")
            .expect("状态头应该渲染");
        assert!(status.origin.x >= panel.origin.x);
        assert!(
            status.origin.x + status.size.width <= panel.origin.x + panel.size.width + px(1.0),
            "长内容不能把详情撑出侧栏：status={status:?}, panel={panel:?}"
        );
    }
}
