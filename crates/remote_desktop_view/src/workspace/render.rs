use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Axis, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, Styled as _, Window, div, px,
};
use gpui_component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_component::{ActiveTheme as _, v_flex};
use one_core::tab_container::TabContent as _;

use super::{RemoteDesktopPaneId, RemoteDesktopSplitNode, RemoteDesktopWorkspace};

const REMOTE_DESKTOP_PANE_MIN_WIDTH: Pixels = px(240.0);
const REMOTE_DESKTOP_PANE_MIN_HEIGHT: Pixels = px(200.0);

impl RemoteDesktopWorkspace {
    fn render_node(&mut self, node: &RemoteDesktopSplitNode, cx: &mut Context<Self>) -> AnyElement {
        match node {
            RemoteDesktopSplitNode::Pane { pane_id } => self.render_pane(*pane_id, cx),
            RemoteDesktopSplitNode::Group {
                split_id,
                axis,
                children,
            } => {
                let split_id = *split_id;
                let state = self
                    .split_states
                    .entry(split_id)
                    .or_insert_with(|| cx.new(|_| ResizableState::default()))
                    .clone();
                let id =
                    SharedString::from(format!("remote-desktop-split-group-{}", split_id.value()));
                let mut group = (if *axis == Axis::Horizontal {
                    h_resizable(id)
                } else {
                    v_resizable(id)
                })
                .with_state(&state);
                for child in children {
                    let min_size = if *axis == Axis::Horizontal {
                        REMOTE_DESKTOP_PANE_MIN_WIDTH
                    } else {
                        REMOTE_DESKTOP_PANE_MIN_HEIGHT
                    };
                    group = group.child(
                        resizable_panel()
                            .size_range(min_size..Pixels::MAX)
                            .child(self.render_node(child, cx)),
                    );
                }
                group.into_any_element()
            }
        }
    }

    fn render_pane(&self, pane_id: RemoteDesktopPaneId, cx: &mut Context<Self>) -> AnyElement {
        let Some(pane) = self.panes.get(&pane_id).cloned() else {
            return div().into_any_element();
        };
        let active = self.active_pane_id == pane_id;
        let split = self.panes.len() > 1;
        let native_chrome = self.native_chrome_required(cx);
        let title = pane.read(cx).title(cx);
        let border = if active {
            cx.theme().drag_border
        } else {
            cx.theme().border
        };
        let header = self.render_pane_tool(pane_id, title, cx);
        let header = if native_chrome {
            self.render_tab_drop_target(pane_id, header, cx)
        } else {
            header
        };
        let content = v_flex()
            .id(("remote-desktop-workspace-pane", pane_id.value()))
            .debug_selector(move || format!("remote-desktop-pane-{}", pane_id.value()))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(split, |this| this.border_1().border_color(border))
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(pane),
            )
            .into_any_element();
        if native_chrome {
            content
        } else {
            self.render_tab_drop_target(pane_id, content, cx)
        }
    }
}

impl Render for RemoteDesktopWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prune_split_states();
        let root = self.split_tree.root().clone();
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(self.render_node(&root, cx))
    }
}
