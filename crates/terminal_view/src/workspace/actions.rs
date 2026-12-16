use gpui::{AppContext as _, Axis, Context, Entity, Focusable as _, Window, px};
use gpui_component::Placement;
use one_core::settings::AppSettings;
use one_core::tab_container::{TabContent as _, TabContentEvent, TabItem};

use super::pane_tab_transfer::TerminalPaneTabMetadata;
use super::render::{TERMINAL_PANE_MIN_HEIGHT, TERMINAL_PANE_MIN_WIDTH};
use super::split_sizing::TerminalSplitSizing;
use super::{TerminalPaneId, TerminalWorkspace, TerminalWorkspaceEvent};
use crate::view::{TerminalPaneEvent, TerminalView};

const SPLIT_RESIZE_STEP: gpui::Pixels = px(48.0);

impl TerminalWorkspace {
    pub(super) fn split_pane(
        &mut self,
        target: TerminalPaneId,
        placement: Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(source_pane) = self.panes.get(&target).cloned() else {
            return false;
        };
        if source_pane.update(cx, |pane, cx| pane.split_tmux_window(placement, window, cx)) {
            return true;
        }
        if !source_pane.read(cx).duplicate_supported(cx) {
            return false;
        }
        let Some(source) = source_pane.read(cx).duplicate_source_snapshot(cx) else {
            return false;
        };
        let profile_title = source_pane.read(cx).local_profile_title();
        let pane = cx.new(|cx| {
            TerminalView::new_from_duplicate_source(source, profile_title, window, cx)
                .with_workspace_pane()
        });
        self.insert_pane(
            target,
            placement,
            pane,
            TerminalPaneTabMetadata::generated(),
            window,
            cx,
        )
    }

    pub(super) fn subscribe_to_pane(
        &mut self,
        pane_id: TerminalPaneId,
        pane: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_subscription = cx.subscribe_in(
            &pane,
            window,
            move |this, pane, event: &TerminalPaneEvent, window, cx| match event {
                TerminalPaneEvent::Focused => this.activate_entity(pane.clone(), cx),
                TerminalPaneEvent::OpenSftp(connection) => {
                    cx.emit(TerminalWorkspaceEvent::OpenSftp(connection.clone()));
                }
                TerminalPaneEvent::SaveAsConnection(connection) => {
                    cx.emit(TerminalWorkspaceEvent::SaveAsConnection(connection.clone()));
                }
                // Ctrl+D 断开后再按一次：单 pane 标签关整个标签页，多 pane 只关当前 pane。
                TerminalPaneEvent::RecordingChanged => cx.notify(),
                TerminalPaneEvent::ClosePaneRequested => {
                    if this.panes.len() <= 1 {
                        cx.emit(TabContentEvent::CloseRequested);
                    } else {
                        this.request_close_pane(pane_id, window, cx);
                    }
                }
            },
        );
        let content_subscription = cx.subscribe_in(
            &pane,
            window,
            move |this, _pane, event: &TabContentEvent, _window, cx| {
                cx.emit(event.clone());
                if should_notify_workspace(this.active_pane_id, pane_id, event) {
                    cx.notify();
                }
            },
        );
        self.pane_subscriptions
            .insert(pane_id, vec![focus_subscription, content_subscription]);
    }

    pub(super) fn insert_pane(
        &mut self,
        target: TerminalPaneId,
        placement: Placement,
        pane: Entity<TerminalView>,
        tab_metadata: TerminalPaneTabMetadata,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let pane_id = TerminalPaneId::new(self.next_pane_id);
        if !self.split_tree.split(target, pane_id, placement) {
            return false;
        }

        self.next_pane_id += 1;
        self.panes.insert(pane_id, pane.clone());
        self.pane_tab_metadata.insert(pane_id, tab_metadata);
        self.subscribe_to_pane(pane_id, pane.clone(), window, cx);
        self.active_pane_id = pane_id;
        pane.update(cx, |pane, _cx| {
            pane.set_performance_tab_active(self.tab_active);
        });
        self.set_active_pane_metric_state(cx);
        pane.read(cx).focus_handle(cx).focus(window, cx);
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
        true
    }

    pub(super) fn request_close_pane(
        &mut self,
        pane_id: TerminalPaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panes.len() <= 1 {
            return;
        }
        let Some(pane) = self.panes.get(&pane_id).cloned() else {
            return;
        };
        let close_task = pane.update(cx, |pane, cx| pane.try_close("", window, cx));
        let workspace = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            if !close_task.await {
                return;
            }
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.finish_close_pane(pane_id, cx);
            });
        })
        .detach();
    }

    fn activate_entity(&mut self, pane: Entity<TerminalView>, cx: &mut Context<Self>) {
        let Some(pane_id) = self.pane_id_for_entity(&pane) else {
            return;
        };
        if self.active_pane_id != pane_id {
            self.active_pane_id = pane_id;
            self.set_active_pane_metric_state(cx);
            cx.emit(TabContentEvent::StateChanged);
            cx.notify();
        }
    }

    fn pane_id_for_entity(&self, pane: &Entity<TerminalView>) -> Option<TerminalPaneId> {
        self.panes
            .iter()
            .find_map(|(pane_id, candidate)| (candidate == pane).then_some(*pane_id))
    }

    fn finish_close_pane(&mut self, pane_id: TerminalPaneId, cx: &mut Context<Self>) {
        let Some(fallback) = self.split_tree.remove(pane_id) else {
            return;
        };
        if let Some(removed) = self.panes.remove(&pane_id) {
            cx.emit(TabContentEvent::Command(
                removed.entity_id(),
                one_core::tab_container::CommandPhase::Idle,
            ));
        }
        self.pane_tab_metadata.remove(&pane_id);
        self.pane_subscriptions.remove(&pane_id);
        if self.active_pane_id == pane_id {
            self.active_pane_id = fallback;
        }
        self.set_active_pane_metric_state(cx);
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
    }

    /// 供标签栏拖拽合并调用：将源终端标签中的单个窗格以左右分屏方式并入当前工作区。
    pub(super) fn merge_tab_as_split(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), TabItem> {
        let source_pane = tab
            .content()
            .view()
            .downcast::<TerminalWorkspace>()
            .ok()
            .and_then(|source_workspace| {
                if source_workspace == cx.entity() {
                    return None;
                }
                let source_state = source_workspace.read(cx);
                if source_state.panes.len() != 1 {
                    return None;
                }
                let source_pane_id = source_state.split_tree.transferable_pane()?;
                source_state.panes.get(&source_pane_id).cloned()
            });
        let Some(source_pane) = source_pane else {
            return Err(tab);
        };
        let tab_metadata = TerminalPaneTabMetadata::from_tab(&tab);
        let target = self.active_pane_id;
        if self.insert_pane(
            target,
            Placement::Right,
            source_pane,
            tab_metadata,
            window,
            cx,
        ) {
            Ok(())
        } else {
            Err(tab)
        }
    }

    /// 切换焦点到下一个/上一个分屏窗格。
    pub(super) fn focus_adjacent_pane(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panes = self.split_tree.panes();
        if panes.len() <= 1 {
            return;
        }
        let current_idx = panes
            .iter()
            .position(|id| *id == self.active_pane_id)
            .unwrap_or(0);
        let next_idx = if forward {
            (current_idx + 1) % panes.len()
        } else if current_idx == 0 {
            panes.len() - 1
        } else {
            current_idx - 1
        };
        let next_id = panes[next_idx];
        self.active_pane_id = next_id;
        self.set_active_pane_metric_state(cx);
        if let Some(pane) = self.panes.get(&next_id) {
            pane.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.emit(TabContentEvent::StateChanged);
        cx.notify();
    }

    /// 键盘调整当前激活分屏窗格的尺寸（正值放大，负值缩小）。
    pub(super) fn resize_active_pane_by(
        &mut self,
        grow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((split_id, axis, child_index)) = self
            .split_tree
            .parent_group_for_pane(self.active_pane_id, None)
        else {
            return;
        };
        let Some(state) = self.split_sizing.existing_state(split_id) else {
            return;
        };
        let min_size = if axis == Axis::Horizontal {
            TERMINAL_PANE_MIN_WIDTH
        } else {
            TERMINAL_PANE_MIN_HEIGHT
        };
        let delta = if grow {
            SPLIT_RESIZE_STEP
        } else {
            -SPLIT_RESIZE_STEP
        };
        if TerminalSplitSizing::resize_child_by_delta(
            &state,
            child_index,
            delta,
            min_size,
            window,
            cx,
        ) {
            cx.notify();
        }
    }

    /// 将当前工作区所有分屏恢复为设置的默认比例（2 窗格按设置比例，多窗格均分）。
    pub(super) fn reset_split_ratios(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panes.len() <= 1 {
            return;
        }
        let settings = AppSettings::global(cx);
        let horizontal_ratio = settings.terminal_horizontal_split_ratio;
        let vertical_ratio = settings.terminal_vertical_split_ratio;
        self.split_sizing.reset_all_to_defaults(
            &self.split_tree,
            horizontal_ratio,
            vertical_ratio,
            TERMINAL_PANE_MIN_WIDTH,
            TERMINAL_PANE_MIN_HEIGHT,
            window,
            cx,
        );
        cx.notify();
    }
}

fn should_notify_workspace(
    active_pane_id: TerminalPaneId,
    source_pane_id: TerminalPaneId,
    event: &TabContentEvent,
) -> bool {
    active_pane_id == source_pane_id || !matches!(event, TabContentEvent::ContentChanged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_pane_content_changes_notify_workspace() {
        let pane_id = TerminalPaneId::new(1);

        assert!(should_notify_workspace(
            pane_id,
            pane_id,
            &TabContentEvent::ContentChanged,
        ));
    }

    #[test]
    fn inactive_pane_content_changes_do_not_notify_workspace() {
        assert!(!should_notify_workspace(
            TerminalPaneId::new(1),
            TerminalPaneId::new(2),
            &TabContentEvent::ContentChanged,
        ));
    }

    #[test]
    fn inactive_pane_state_changes_still_notify_workspace() {
        assert!(should_notify_workspace(
            TerminalPaneId::new(1),
            TerminalPaneId::new(2),
            &TabContentEvent::StateChanged,
        ));
    }

    #[test]
    fn workspace_split_proxies_tmux_before_creating_a_navop_pane() {
        let source = include_str!("actions.rs");
        let tmux_split = source
            .find("pane.split_tmux_window(placement, window, cx)")
            .expect("tmux split route");
        let duplicate_source = source
            .find("duplicate_source_snapshot(cx)")
            .expect("duplicate fallback");
        assert!(
            tmux_split < duplicate_source,
            "tmux split must be attempted before duplicating a Navop pane"
        );
    }
}
