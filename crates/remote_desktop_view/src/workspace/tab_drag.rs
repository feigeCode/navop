use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, Window, div, relative,
};
use gpui_component::{ActiveTheme as _, Placement};
use one_core::tab_container::{DragTab, TabContainer, TabContentEvent, TabItem, TabOpenMode};

use super::pane_tab_transfer::RemoteDesktopPaneTabMetadata;
use super::view::RemoteDesktopPaneInsertion;
use super::{RemoteDesktopPaneId, RemoteDesktopWorkspace};
use crate::view::RemoteDesktopView;

struct RemoteDesktopTabSource {
    container: Entity<TabContainer>,
    workspace: Entity<RemoteDesktopWorkspace>,
    pane: Entity<RemoteDesktopView>,
}

impl RemoteDesktopWorkspace {
    pub(super) fn render_tab_drop_target(
        &self,
        pane_id: RemoteDesktopPaneId,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.split_supported(cx) {
            return content;
        }
        div()
            .id(("remote-desktop-tab-drop-region", pane_id.value()))
            .debug_selector(move || format!("remote-desktop-drop-region-{}", pane_id.value()))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(content)
            .children([
                self.render_tab_drop_zone(pane_id, Placement::Left, cx),
                self.render_tab_drop_zone(pane_id, Placement::Right, cx),
                self.render_tab_drop_zone(pane_id, Placement::Top, cx),
                self.render_tab_drop_zone(pane_id, Placement::Bottom, cx),
            ])
            .into_any_element()
    }

    fn render_tab_drop_zone(
        &self,
        pane_id: RemoteDesktopPaneId,
        placement: Placement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = SharedString::from(format!(
            "remote-desktop-tab-drop-zone-{}-{placement:?}",
            pane_id.value()
        ));
        div()
            .id(id)
            .invisible()
            .absolute()
            .bg(cx.theme().drop_target)
            .map(|zone| place_drop_zone(zone, placement))
            .drag_over::<DragTab>(move |zone, _, _, _| show_drop_highlight(zone, placement))
            .on_drop(cx.listener(move |this, drag: &DragTab, window, cx| {
                this.drop_remote_desktop_tab(pane_id, placement, drag, window, cx);
            }))
            .into_any_element()
    }

    pub(super) fn drop_remote_desktop_tab(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        placement: Placement,
        drag: &DragTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split_tree.contains(pane_id) || !self.split_supported(cx) {
            cx.notify();
            return;
        }
        let target_workspace = cx.entity();
        if drag.is_external() {
            if drag.external_content_key() != Some("RemoteDesktop")
                || drag.external_source_entity_id() == Some(target_workspace.entity_id())
            {
                cx.notify();
                return;
            }
            let drag = drag.clone();
            window.defer(cx, move |window, cx| {
                let Some(tab) = drag.take_external_tab(window, cx) else {
                    return;
                };
                target_workspace.update(cx, |workspace, cx| {
                    workspace.finish_external_tab_drop(pane_id, placement, tab, window, cx);
                });
            });
            cx.notify();
            return;
        }

        let Some(source) = remote_desktop_tab_source(drag, &target_workspace, cx) else {
            cx.notify();
            return;
        };
        let taken = source.container.update(cx, |container, cx| {
            tab_matches_workspace(container, drag.tab_index, &source.workspace)
                .then(|| container.take_tab(drag.tab_index, window, cx))
                .flatten()
        });
        let Some(tab) = taken else {
            cx.notify();
            return;
        };
        let insertion = RemoteDesktopPaneInsertion {
            target: pane_id,
            placement,
            pane: source.pane,
            metadata: RemoteDesktopPaneTabMetadata::from_tab(&tab),
        };
        if !self.insert_pane(insertion, window, cx) {
            restore_tab(source.container, tab, window, cx);
        }
        cx.notify();
    }

    fn finish_external_tab_drop(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        placement: Placement,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source_pane) = single_split_pane(&tab, cx) else {
            cx.emit(TabContentEvent::OpenTab {
                tab,
                mode: TabOpenMode::Background,
            });
            return;
        };
        let insertion = RemoteDesktopPaneInsertion {
            target: pane_id,
            placement,
            pane: source_pane,
            metadata: RemoteDesktopPaneTabMetadata::from_tab(&tab),
        };
        if !self.insert_pane(insertion, window, cx) {
            cx.emit(TabContentEvent::OpenTab {
                tab,
                mode: TabOpenMode::Background,
            });
        }
    }

    pub(super) fn merge_tab_as_split(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), TabItem> {
        if tab
            .content()
            .view()
            .downcast::<RemoteDesktopWorkspace>()
            .is_ok_and(|source| source == cx.entity())
        {
            return Err(tab);
        }
        let Some(source_pane) = single_split_pane(&tab, cx) else {
            return Err(tab);
        };
        let insertion = RemoteDesktopPaneInsertion {
            target: self.active_pane_id,
            placement: Placement::Right,
            pane: source_pane,
            metadata: RemoteDesktopPaneTabMetadata::from_tab(&tab),
        };
        if self.insert_pane(insertion, window, cx) {
            Ok(())
        } else {
            Err(tab)
        }
    }
}

fn single_split_pane(tab: &TabItem, cx: &App) -> Option<Entity<RemoteDesktopView>> {
    let source_workspace = tab
        .content()
        .view()
        .downcast::<RemoteDesktopWorkspace>()
        .ok()?;
    let source_state = source_workspace.read(cx);
    if !source_state.split_supported(cx) {
        return None;
    }
    let pane_id = source_state.split_tree.transferable_pane()?;
    source_state.panes.get(&pane_id).cloned()
}

fn remote_desktop_tab_source(
    drag: &DragTab,
    target_workspace: &Entity<RemoteDesktopWorkspace>,
    cx: &App,
) -> Option<RemoteDesktopTabSource> {
    let container = drag.source_pane.clone()?;
    let workspace = container
        .read(cx)
        .tabs()
        .get(drag.tab_index)?
        .content()
        .view()
        .downcast::<RemoteDesktopWorkspace>()
        .ok()?;
    if workspace == *target_workspace {
        return None;
    }
    let source_state = workspace.read(cx);
    if !source_state.split_supported(cx) {
        return None;
    }
    let pane_id = source_state.split_tree.transferable_pane()?;
    let pane = source_state.panes.get(&pane_id)?.clone();
    Some(RemoteDesktopTabSource {
        container,
        workspace,
        pane,
    })
}

fn tab_matches_workspace(
    container: &TabContainer,
    tab_index: usize,
    workspace: &Entity<RemoteDesktopWorkspace>,
) -> bool {
    container
        .tabs()
        .get(tab_index)
        .and_then(|tab| {
            tab.content()
                .view()
                .downcast::<RemoteDesktopWorkspace>()
                .ok()
        })
        .is_some_and(|candidate| candidate == *workspace)
}

fn restore_tab(
    container: Entity<TabContainer>,
    tab: TabItem,
    window: &mut Window,
    cx: &mut Context<RemoteDesktopWorkspace>,
) {
    container.update(cx, |container, cx| {
        container.insert_tab_at_end_and_activate(tab, window, cx);
    });
}

fn place_drop_zone(
    zone: gpui::Stateful<gpui::Div>,
    placement: Placement,
) -> gpui::Stateful<gpui::Div> {
    match placement {
        Placement::Left => zone.left_0().top_0().bottom_0().w(relative(0.25)),
        Placement::Right => zone.right_0().top_0().bottom_0().w(relative(0.25)),
        Placement::Top => zone
            .top_0()
            .left(relative(0.25))
            .w(relative(0.5))
            .h(relative(0.5)),
        Placement::Bottom => zone
            .bottom_0()
            .left(relative(0.25))
            .w(relative(0.5))
            .h(relative(0.5)),
    }
}

fn show_drop_highlight(zone: gpui::StyleRefinement, placement: Placement) -> gpui::StyleRefinement {
    match placement {
        Placement::Left | Placement::Right => zone.visible().w(relative(0.5)),
        Placement::Top | Placement::Bottom => {
            zone.visible().left_0().right_0().w_full().h(relative(0.5))
        }
    }
}
