use gpui::{Context, Entity, FocusHandle, Focusable as _, Window};
use one_core::tab_container::{TabContent as _, TabContentEvent};

use super::view::RemoteDesktopPaneInsertion;
use super::{RemoteDesktopPaneId, RemoteDesktopWorkspace};
use crate::view::RemoteDesktopView;

impl RemoteDesktopWorkspace {
    pub(super) fn insert_pane(
        &mut self,
        insertion: RemoteDesktopPaneInsertion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let RemoteDesktopPaneInsertion {
            target,
            placement,
            pane,
            metadata,
        } = insertion;
        if self.close_all_in_progress
            || !self.split_supported(cx)
            || !pane.read(cx).is_split_supported()
        {
            return false;
        }
        let pane_id = RemoteDesktopPaneId::new(self.next_pane_id);
        if !self.split_tree.split(target, pane_id, placement) {
            return false;
        }

        self.next_pane_id += 1;
        self.panes.insert(pane_id, pane.clone());
        self.pane_tab_metadata.insert(pane_id, metadata);
        self.subscribe_to_pane(pane_id, pane.clone(), window, cx);
        self.active_pane_id = pane_id;
        for (existing_id, existing) in &self.panes {
            if *existing_id != pane_id {
                existing.update(cx, |pane, _| pane.set_workspace_pane_inactive());
            }
        }
        let tab_active = self.tab_active;
        pane.update(cx, |pane, _| {
            pane.set_workspace_presentation_activity(tab_active, true)
        });
        pane.read(cx).focus_handle(cx).focus(window, cx);
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
        true
    }

    pub(super) fn activate_entity(
        &mut self,
        pane: Entity<RemoteDesktopView>,
        cx: &mut Context<Self>,
    ) {
        let Some(pane_id) = self
            .panes
            .iter()
            .find_map(|(id, candidate)| (candidate == &pane).then_some(*id))
        else {
            return;
        };
        if self.active_pane_id == pane_id {
            return;
        }
        self.active_pane_id = pane_id;
        for (other_id, other) in &self.panes {
            if *other_id != pane_id {
                other.update(cx, |pane, _| pane.set_workspace_pane_inactive());
            }
        }
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
    }

    pub(super) fn request_close_pane(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panes.is_empty()
            || self.close_all_in_progress
            || self.closing_panes.contains(&pane_id)
        {
            return;
        }
        let Some(pane) = self.panes.get(&pane_id).cloned() else {
            return;
        };
        self.closing_panes.insert(pane_id);
        let window_handle = window.window_handle();
        let close_task = pane.update(cx, |pane, cx| pane.try_close("", window, cx));
        let workspace = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            let closed = close_task.await;
            let focus_handle = workspace
                .update(cx, |workspace, cx| {
                    if closed {
                        workspace.finish_close_pane(pane_id, cx)
                    } else {
                        workspace.closing_panes.remove(&pane_id);
                        workspace.closed_panes.remove(&pane_id);
                        cx.notify();
                        None
                    }
                })
                .ok()
                .flatten();
            if let Some(focus_handle) = focus_handle {
                let _ = window_handle.update(cx, |_, window, cx| {
                    window.focus(&focus_handle, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn defer_close_pane(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.request_close_pane(pane_id, window, cx);
            });
        });
    }

    fn finish_close_pane(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        self.remove_closed_pane(pane_id, true, cx)
    }

    pub(super) fn prune_closed_pane_after_failed_close_all(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        cx: &mut Context<Self>,
    ) {
        self.remove_closed_pane(pane_id, false, cx);
    }

    fn remove_closed_pane(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        close_tab_when_last: bool,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        if self.panes.len() == 1 && self.panes.contains_key(&pane_id) {
            if close_tab_when_last {
                // Mark completion before the synchronous whole-tab close callback.
                self.closed_panes.insert(pane_id);
                cx.emit(TabContentEvent::CloseRequested);
            }
            return None;
        }
        self.closing_panes.remove(&pane_id);
        self.closed_panes.remove(&pane_id);
        let was_active = self.active_pane_id == pane_id;
        let fallback = self.split_tree.remove(pane_id)?;
        self.panes.remove(&pane_id);
        self.pane_tab_metadata.remove(&pane_id);
        self.pane_subscriptions.remove(&pane_id);
        if was_active {
            self.active_pane_id = fallback;
        }
        self.prune_split_states();
        if was_active {
            let tab_active = self.tab_active;
            let active = self.active_pane();
            active.update(cx, |pane, _| {
                pane.set_workspace_presentation_activity(tab_active, true)
            });
        }
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
        (was_active && self.tab_active).then(|| self.active_pane().read(cx).focus_handle(cx))
    }
}
