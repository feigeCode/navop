use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex};
use one_assets::IconName;
use one_core::tab_container::{DragTab, ExternalTabDragSource};
use rust_i18n::t;

use super::{RemoteDesktopPaneId, RemoteDesktopWorkspace};

impl RemoteDesktopWorkspace {
    pub(super) fn render_pane_tool(
        &self,
        pane_id: RemoteDesktopPaneId,
        title: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let split = self.panes.len() > 1;
        if !split && !self.native_chrome_required(cx) {
            return gpui::Empty.into_any_element();
        }
        let active = self.active_pane_id == pane_id;
        let workspace = cx.entity().downgrade();
        let drag_source = split
            .then(|| self.external_tab_drag_source(pane_id, workspace.clone()))
            .flatten();
        let background = if active {
            cx.theme().tab_active.opacity(0.94)
        } else {
            cx.theme().tab_bar.opacity(0.86)
        };
        let border = if active {
            cx.theme().drag_border
        } else {
            cx.theme().border
        };

        h_flex()
            .id(("remote-desktop-pane-floating-tool", pane_id.value()))
            .w_full()
            .h_8()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_2()
            .border_b_1()
            .border_color(border)
            .bg(background)
            .text_color(cx.theme().foreground)
            .child(Self::render_drag_title(pane_id, title, drag_source))
            .when(split, |this| {
                this.child(Self::render_cancel_split_button(pane_id, workspace.clone()))
                    .child(Self::render_close_button(pane_id, workspace.clone()))
            })
            .into_any_element()
    }

    fn render_drag_title(
        pane_id: RemoteDesktopPaneId,
        title: SharedString,
        drag_source: Option<Arc<dyn ExternalTabDragSource>>,
    ) -> AnyElement {
        let drag_title = title.clone();
        let tooltip_title = title.clone();
        div()
            .id(("remote-desktop-pane-drag-title", pane_id.value()))
            .flex_1()
            .min_w(px(60.0))
            .truncate()
            .text_xs()
            .tooltip(move |window, cx| Tooltip::new(tooltip_title.clone()).build(window, cx))
            .when_some(drag_source, |this, source| {
                this.cursor_grab()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_mouse_move(|_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_drag(
                        DragTab::from_external(drag_title, source),
                        |drag, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            cx.new(|_| drag.clone())
                        },
                    )
            })
            .child(title)
            .into_any_element()
    }

    fn render_cancel_split_button(
        pane_id: RemoteDesktopPaneId,
        workspace: gpui::WeakEntity<Self>,
    ) -> Button {
        Button::new(("remote-desktop-pane-cancel-split", pane_id.value()))
            .ghost()
            .xsmall()
            .icon(IconName::Undo2)
            .tooltip(t!("RemoteDesktopWorkspace.cancel_split").to_string())
            .on_click(move |_, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.restore_pane_to_tab(pane_id, window, cx);
                });
            })
    }

    fn render_close_button(
        pane_id: RemoteDesktopPaneId,
        workspace: gpui::WeakEntity<Self>,
    ) -> Button {
        Button::new(("remote-desktop-pane-close", pane_id.value()))
            .ghost()
            .xsmall()
            .icon(IconName::Close)
            .tooltip(t!("RemoteDesktopWorkspace.close_pane").to_string())
            .on_click(move |_, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.request_close_pane(pane_id, window, cx);
                });
            })
    }
}
