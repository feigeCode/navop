use std::collections::HashMap;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, WeakEntity, Window};
use one_core::tab_container::{ExternalTabDragSource, TabContentEvent, TabItem, TabOpenMode};

use super::{RemoteDesktopPaneId, RemoteDesktopWorkspace};

#[derive(Clone)]
pub(super) struct RemoteDesktopPaneTabMetadata {
    id: String,
    from: String,
    metadata: HashMap<String, String>,
}

impl RemoteDesktopPaneTabMetadata {
    pub(super) fn new(id: String, from: String, metadata: HashMap<String, String>) -> Self {
        Self { id, from, metadata }
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn from_tab(tab: &TabItem) -> Self {
        Self {
            id: tab.id().to_string(),
            from: tab.from().to_string(),
            metadata: tab.metadata().clone(),
        }
    }

    fn detached(&self) -> Self {
        Self {
            id: format!("{}-pane-{}", self.id, uuid::Uuid::new_v4()),
            from: self.from.clone(),
            metadata: self.metadata.clone(),
        }
    }
}

struct RemoteDesktopPaneExternalTabSource {
    workspace: WeakEntity<RemoteDesktopWorkspace>,
    pane_id: RemoteDesktopPaneId,
}

impl ExternalTabDragSource for RemoteDesktopPaneExternalTabSource {
    fn take_tab(&self, window: &mut Window, cx: &mut App) -> Option<TabItem> {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.detach_pane_as_tab(self.pane_id, window, cx)
            })
            .ok()
            .flatten()
    }

    fn content_key(&self) -> Option<&'static str> {
        Some("RemoteDesktop")
    }

    fn source_entity_id(&self) -> Option<gpui::EntityId> {
        self.workspace
            .upgrade()
            .map(|workspace| workspace.entity_id())
    }
}

impl RemoteDesktopWorkspace {
    pub(super) fn external_tab_drag_source(
        &self,
        pane_id: RemoteDesktopPaneId,
        workspace: WeakEntity<Self>,
    ) -> Option<Arc<dyn ExternalTabDragSource>> {
        self.pane_tab_metadata.contains_key(&pane_id).then(|| {
            Arc::new(RemoteDesktopPaneExternalTabSource { workspace, pane_id })
                as Arc<dyn ExternalTabDragSource>
        })
    }

    pub(super) fn restore_pane_to_tab(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panes.len() <= 1 {
            return;
        }
        let Some(tab) = self.detach_pane_as_tab(pane_id, window, cx) else {
            return;
        };
        cx.emit(TabContentEvent::OpenTab {
            tab,
            mode: TabOpenMode::Background,
        });
    }

    pub(super) fn detach_pane_as_tab(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabItem> {
        if self.close_all_in_progress || !self.closing_panes.is_empty() {
            return None;
        }
        let pane = self.panes.get(&pane_id)?.clone();
        let metadata = self.pane_tab_metadata.get(&pane_id)?.clone();
        let was_active = self.active_pane_id == pane_id;
        let fallback = self.split_tree.remove(pane_id)?;

        self.panes.remove(&pane_id);
        self.pane_tab_metadata.remove(&pane_id);
        self.pane_subscriptions.remove(&pane_id);
        pane.update(cx, |pane, _| {
            pane.set_workspace_presentation_activity(false, false)
        });
        if was_active {
            self.active_pane_id = fallback;
            let tab_active = self.tab_active;
            let active = self.active_pane();
            active.update(cx, |pane, _| {
                pane.set_workspace_presentation_activity(tab_active, true)
            });
            self.focus_active_pane(window, cx);
        }
        self.prune_split_states();
        // 宿主 Tab 仍占用原 id；非宿主 pane 的原 Tab 已在合并时移除，可以安全复用。
        let metadata = if metadata.id == self.workspace_tab_id {
            metadata.detached()
        } else {
            metadata
        };
        let workspace =
            cx.new(|cx| RemoteDesktopWorkspace::from_pane(pane, metadata.clone(), window, cx));
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
        Some(TabItem::new(metadata.id, metadata.from, workspace).with_metadata(metadata.metadata))
    }
}
