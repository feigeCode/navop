use gpui::{App, Context, EventEmitter, FocusHandle, Focusable, SharedString, Task, Window};
use gpui_component::Icon;
use one_core::tab_container::{TabContent, TabContentEvent, TabItem};

use super::{RemoteDesktopPaneId, RemoteDesktopWorkspace};

impl EventEmitter<TabContentEvent> for RemoteDesktopWorkspace {}

impl Focusable for RemoteDesktopWorkspace {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_pane().read(cx).focus_handle(cx)
    }
}

impl RemoteDesktopWorkspace {
    fn close_all_panes(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let mut panes = self
            .panes
            .iter()
            .map(|(pane_id, pane)| (*pane_id, pane.clone()))
            .collect::<Vec<_>>();
        panes.sort_by_key(|(pane_id, _)| pane_id.value());
        self.close_all_in_progress = true;
        self.closing_panes
            .extend(panes.iter().map(|(pane_id, _)| *pane_id));
        self.closed_panes.clear();
        let tab_id = tab_id.to_string();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let mut closed_panes = Vec::new();
            let mut all_closed = true;
            for (pane_id, pane) in panes {
                let close_task = match window_handle.update(cx, |_, window, cx| {
                    pane.update(cx, |pane, cx| pane.try_close(&tab_id, window, cx))
                }) {
                    Ok(close_task) => close_task,
                    Err(_) => {
                        all_closed = false;
                        continue;
                    }
                };
                if close_task.await {
                    closed_panes.push(pane_id);
                } else {
                    all_closed = false;
                }
            }
            let _ = this.update(cx, |workspace, cx| {
                workspace.finish_close_all(closed_panes, all_closed, cx);
            });
            all_closed
        })
    }

    pub(super) fn finish_close_all(
        &mut self,
        closed_panes: Vec<RemoteDesktopPaneId>,
        all_closed: bool,
        cx: &mut Context<Self>,
    ) {
        self.close_all_in_progress = false;
        if all_closed {
            self.closed_panes.extend(closed_panes);
            return;
        }
        for pane_id in closed_panes {
            self.prune_closed_pane_after_failed_close_all(pane_id, cx);
        }
        self.closing_panes.clear();
        self.closed_panes.clear();
        cx.notify();
    }
}

impl TabContent for RemoteDesktopWorkspace {
    fn content_key(&self) -> &'static str {
        "RemoteDesktop"
    }

    fn title(&self, cx: &App) -> SharedString {
        self.active_pane().read(cx).title(cx)
    }

    fn icon(&self, cx: &App) -> Option<Icon> {
        self.active_pane().read(cx).icon(cx)
    }

    fn on_activate(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.tab_active = true;
        let active_pane_id = self.active_pane_id;
        for (pane_id, pane) in &self.panes {
            let pane_active = *pane_id == active_pane_id;
            pane.update(cx, |pane, _| {
                pane.set_workspace_presentation_activity(true, pane_active)
            });
        }
    }

    fn on_deactivate(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.tab_active = false;
        let active_pane_id = self.active_pane_id;
        for (pane_id, pane) in &self.panes {
            let pane_active = *pane_id == active_pane_id;
            pane.update(cx, |pane, _| {
                pane.set_workspace_presentation_activity(false, pane_active)
            });
        }
    }

    fn set_presentation_obscured(&mut self, obscured: bool, cx: &mut Context<Self>) {
        for pane in self.panes.values().cloned().collect::<Vec<_>>() {
            pane.update(cx, |pane, cx| pane.set_presentation_obscured(obscured, cx));
        }
    }

    fn try_close(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if self.close_all_in_progress {
            return Task::ready(false);
        }
        if !self.panes.is_empty()
            && self
                .panes
                .keys()
                .all(|pane_id| self.closed_panes.contains(pane_id))
        {
            return Task::ready(true);
        }
        if self
            .panes
            .keys()
            .any(|pane_id| self.closing_panes.contains(pane_id))
        {
            return Task::ready(false);
        }
        if self.panes.len() == 1 {
            let pane = self.active_pane();
            return pane.update(cx, |pane, cx| pane.try_close(tab_id, window, cx));
        }
        self.close_all_panes(tab_id, window, cx)
    }

    fn merge_on_tab_drop(&self, _cx: &App) -> bool {
        true
    }

    fn try_merge_tab_as_split(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), TabItem> {
        self.merge_tab_as_split(tab, window, cx)
    }
}
