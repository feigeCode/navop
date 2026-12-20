use gpui::{App, Context, EventEmitter, FocusHandle, Focusable, SharedString, Task, Window};
use gpui_component::Icon;
use one_core::tab_container::{TabContent, TabContentEvent, TabItem};

use super::RemoteDesktopWorkspace;

impl EventEmitter<TabContentEvent> for RemoteDesktopWorkspace {}

impl Focusable for RemoteDesktopWorkspace {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_pane().read(cx).focus_handle(cx)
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

    fn on_activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_active = true;
        for pane in self.panes.values().cloned().collect::<Vec<_>>() {
            pane.update(cx, |pane, cx| {
                pane.set_workspace_tab_active(true, window, cx)
            });
        }
    }

    fn on_deactivate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_active = false;
        for pane in self.panes.values().cloned().collect::<Vec<_>>() {
            pane.update(cx, |pane, cx| {
                pane.set_workspace_tab_active(false, window, cx)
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
        if !self.panes.is_empty()
            && self
                .panes
                .keys()
                .all(|pane_id| self.closing_panes.contains(pane_id))
        {
            // All remaining panes already own a close request. This path
            // only admits the whole-tab close without tearing them down twice.
            return Task::ready(true);
        }
        if self.panes.len() == 1 {
            let pane = self.active_pane();
            return pane.update(cx, |pane, cx| pane.try_close(tab_id, window, cx));
        }
        let close_tasks = self
            .panes
            .values()
            .map(|pane| pane.update(cx, |pane, cx| pane.try_close(tab_id, window, cx)))
            .collect::<Vec<_>>();
        cx.spawn(async move |_this, _cx| {
            for close_task in close_tasks {
                if !close_task.await {
                    return false;
                }
            }
            true
        })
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
