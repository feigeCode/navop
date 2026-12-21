use std::collections::{HashMap, HashSet};

use gpui::{App, AppContext as _, Context, Entity, Focusable as _, Subscription, Window};
use gpui_component::Placement;
use gpui_component::resizable::ResizableState;
use one_core::tab_container::TabContentEvent;

use super::pane_tab_transfer::RemoteDesktopPaneTabMetadata;
use super::{RemoteDesktopPaneId, RemoteDesktopSplitId, RemoteDesktopSplitTree};
use crate::view::{RemoteDesktopPaneEvent, RemoteDesktopView, RemoteDesktopViewConfig};

pub struct RemoteDesktopWorkspaceConfig {
    pub view: RemoteDesktopViewConfig,
    pub tab_id: String,
    pub tab_from: String,
    pub tab_metadata: HashMap<String, String>,
}

pub(super) struct RemoteDesktopPaneInsertion {
    pub(super) target: RemoteDesktopPaneId,
    pub(super) placement: Placement,
    pub(super) pane: Entity<RemoteDesktopView>,
    pub(super) metadata: RemoteDesktopPaneTabMetadata,
}

pub struct RemoteDesktopWorkspace {
    pub(super) active_pane_id: RemoteDesktopPaneId,
    pub(super) workspace_tab_id: String,
    pub(super) tab_active: bool,
    pub(super) next_pane_id: u64,
    pub(super) panes: HashMap<RemoteDesktopPaneId, Entity<RemoteDesktopView>>,
    pub(super) split_tree: RemoteDesktopSplitTree,
    pub(super) pane_tab_metadata: HashMap<RemoteDesktopPaneId, RemoteDesktopPaneTabMetadata>,
    pub(super) pane_subscriptions: HashMap<RemoteDesktopPaneId, Vec<Subscription>>,
    pub(super) split_states: HashMap<RemoteDesktopSplitId, Entity<ResizableState>>,
    pub(super) closing_panes: HashSet<RemoteDesktopPaneId>,
    pub(super) closed_panes: HashSet<RemoteDesktopPaneId>,
    pub(super) close_all_in_progress: bool,
}

impl RemoteDesktopWorkspace {
    pub fn new(
        config: RemoteDesktopWorkspaceConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let metadata =
            RemoteDesktopPaneTabMetadata::new(config.tab_id, config.tab_from, config.tab_metadata);
        let window_handle = window.window_handle();
        let pane = cx.new(|cx| RemoteDesktopView::new(config.view, window_handle, cx));
        Self::from_pane(pane, metadata, window, cx)
    }

    pub(super) fn from_pane(
        pane: Entity<RemoteDesktopView>,
        metadata: RemoteDesktopPaneTabMetadata,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_pane_id = RemoteDesktopPaneId::new(1);
        let mut panes = HashMap::new();
        panes.insert(initial_pane_id, pane.clone());
        let mut pane_tab_metadata = HashMap::new();
        let workspace_tab_id = metadata.id().to_string();
        pane_tab_metadata.insert(initial_pane_id, metadata);
        let mut this = Self {
            active_pane_id: initial_pane_id,
            workspace_tab_id,
            tab_active: false,
            next_pane_id: 2,
            panes,
            split_tree: RemoteDesktopSplitTree::new(initial_pane_id),
            pane_tab_metadata,
            pane_subscriptions: HashMap::new(),
            split_states: HashMap::new(),
            closing_panes: HashSet::new(),
            closed_panes: HashSet::new(),
            close_all_in_progress: false,
        };
        this.subscribe_to_pane(initial_pane_id, pane, window, cx);
        this
    }

    pub(super) fn subscribe_to_pane(
        &mut self,
        pane_id: RemoteDesktopPaneId,
        pane: Entity<RemoteDesktopView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_subscription =
            cx.subscribe(&pane, |this, pane, _: &RemoteDesktopPaneEvent, cx| {
                this.activate_entity(pane, cx);
            });
        let content_subscription = cx.subscribe_in(
            &pane,
            window,
            move |this, _pane, event: &TabContentEvent, window, cx| {
                if matches!(event, TabContentEvent::CloseRequested) && this.panes.len() > 1 {
                    this.defer_close_pane(pane_id, window, cx);
                    return;
                }
                cx.emit(event.clone());
                cx.notify();
            },
        );
        self.pane_subscriptions
            .insert(pane_id, vec![focus_subscription, content_subscription]);
    }

    pub(super) fn active_pane(&self) -> Entity<RemoteDesktopView> {
        self.panes
            .get(&self.active_pane_id)
            .cloned()
            .or_else(|| self.panes.values().next().cloned())
            .expect("remote desktop workspace must contain one pane")
    }

    pub(super) fn split_supported(&self, cx: &App) -> bool {
        self.panes
            .values()
            .all(|pane| pane.read(cx).is_split_supported())
    }

    pub(super) fn native_chrome_required(&self, cx: &App) -> bool {
        self.panes
            .values()
            .any(|pane| pane.read(cx).is_native_presentation())
    }

    pub(super) fn focus_active_pane(&self, window: &mut Window, cx: &mut App) {
        if self.tab_active {
            self.active_pane()
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
    }

    pub(super) fn prune_split_states(&mut self) {
        let live = self.split_tree.split_ids();
        self.split_states.retain(|id, _| live.contains(id));
    }
}
