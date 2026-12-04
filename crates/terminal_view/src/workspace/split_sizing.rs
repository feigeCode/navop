use std::collections::HashMap;

use gpui::{AppContext as _, Axis, Context, Entity, Pixels, Window, px};
use gpui_component::resizable::ResizableState;

use super::split_model::{TerminalSplitChild, TerminalSplitId, TerminalSplitTree};

/// 分屏窗格尺寸的宿主。
///
/// gpui 的 `h_resizable` / `v_resizable` 在未显式传入 state 时,把分隔比例挂在
/// 窗口的元素缓存里。元素一旦不再渲染——切到别的标签页时就是如此——缓存被丢弃,
/// 切回来窗格尺寸便退回默认均分。这里让工作区自己持有每个分组的 `ResizableState`
/// 实体:标签页内容实体存活期间尺寸就存活,与 `DockArea` 由宿主持有布局的做法一致。
pub(super) struct TerminalSplitSizing {
    groups: HashMap<TerminalSplitId, GroupSizing>,
}

struct GroupSizing {
    state: Entity<ResizableState>,
    /// state 里各槽位对应的子节点,用来在结构变化时把尺寸搬到正确的槽位。
    children: Vec<TerminalSplitChild>,
    /// 首次创建 2 窗格分组时待应用的默认占比（10..=90）；应用或结构变更后清空。
    pending_initial_ratio: Option<u8>,
}

impl TerminalSplitSizing {
    pub(super) fn new() -> Self {
        Self {
            groups: HashMap::new(),
        }
    }

    /// 取分组对应的 state;首次出现时创建并登记它的子节点。
    #[cfg(test)]
    pub(super) fn state<T: 'static>(
        &mut self,
        split_id: TerminalSplitId,
        children: Vec<TerminalSplitChild>,
        cx: &mut Context<T>,
    ) -> Entity<ResizableState> {
        self.state_with_ratio(split_id, children, None, cx)
    }

    /// 取分组对应的 state；首次创建且为 2 窗格时记录默认比例，等首次布局算出总尺寸后应用。
    pub(super) fn state_with_ratio<T: 'static>(
        &mut self,
        split_id: TerminalSplitId,
        children: Vec<TerminalSplitChild>,
        initial_ratio: Option<u8>,
        cx: &mut Context<T>,
    ) -> Entity<ResizableState> {
        if let Some(group) = self.groups.get(&split_id) {
            return group.state.clone();
        }
        let pending_initial_ratio = initial_ratio.filter(|_| children.len() == 2);
        let state = cx.new(|_| ResizableState::default());
        self.groups.insert(
            split_id,
            GroupSizing {
                state: state.clone(),
                children,
                pending_initial_ratio,
            },
        );
        state
    }

    /// 取出待应用的首次默认比例（仅返回一次），用于在首次布局拿到真实尺寸后按比例重设。
    pub(super) fn take_pending_initial_ratio(&mut self, split_id: TerminalSplitId) -> Option<u8> {
        self.groups
            .get_mut(&split_id)
            .and_then(|group| group.pending_initial_ratio.take())
    }

    /// 查看某分组当前是否还有待应用的首次默认比例。
    pub(super) fn has_pending_initial_ratio(&self, split_id: TerminalSplitId) -> bool {
        self.groups
            .get(&split_id)
            .is_some_and(|group| group.pending_initial_ratio.is_some())
    }

    /// 查询已有分组的 state。
    pub(super) fn existing_state(
        &self,
        split_id: TerminalSplitId,
    ) -> Option<Entity<ResizableState>> {
        self.groups.get(&split_id).map(|group| group.state.clone())
    }

    /// 按比例调整 2 窗格分组（`ratio` 为第一窗格占比百分比 10..=90）。
    pub(super) fn apply_ratio(
        state: &Entity<ResizableState>,
        ratio: u8,
        min_size: Pixels,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        let sizes = state.read(cx).sizes().clone();
        if sizes.len() != 2 {
            return false;
        }
        let total = sizes[0] + sizes[1];
        if total <= px(0.0) {
            return false;
        }
        let clamped_ratio = one_core::settings::clamp_terminal_split_ratio(ratio) as f32 / 100.0;
        let max_first = (total - min_size).max(min_size);
        let target =
            px((total.as_f32() * clamped_ratio).clamp(min_size.as_f32(), max_first.as_f32()));
        state.update(cx, |state, cx| state.resize_panel(0, target, window, cx));
        true
    }

    /// 调整某分组内指定槽位的尺寸（`delta` > 0 放大，< 0 缩小）。
    pub(super) fn resize_child_by_delta(
        state: &Entity<ResizableState>,
        child_index: usize,
        delta: Pixels,
        min_size: Pixels,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        let sizes = state.read(cx).sizes().clone();
        if sizes.len() < 2 || child_index >= sizes.len() {
            return false;
        }
        // `ResizableState::resize_panel(ix, size)` 调整 `ix` 与 `ix + 1` 之间的分隔线。
        // 若目标是最后一个窗格，则反向调整 `ix - 1` 的尺寸。
        let (handle_index, target_size) = if child_index + 1 < sizes.len() {
            let pair_total = sizes[child_index] + sizes[child_index + 1];
            let max_size = (pair_total - min_size).max(min_size);
            let next = px((sizes[child_index] + delta)
                .as_f32()
                .clamp(min_size.as_f32(), max_size.as_f32()));
            (child_index, next)
        } else {
            let prev_index = child_index - 1;
            let pair_total = sizes[prev_index] + sizes[child_index];
            let max_size = (pair_total - min_size).max(min_size);
            let next_prev = px((sizes[prev_index] - delta)
                .as_f32()
                .clamp(min_size.as_f32(), max_size.as_f32()));
            (prev_index, next_prev)
        };
        state.update(cx, |state, cx| {
            state.resize_panel(handle_index, target_size, window, cx)
        });
        true
    }

    /// 将所有分组恢复为各自轴向的默认比例（2 窗格按设置比例，多窗格均分）。
    pub(super) fn reset_all_to_defaults(
        &mut self,
        tree: &TerminalSplitTree,
        horizontal_ratio: u8,
        vertical_ratio: u8,
        min_width: Pixels,
        min_height: Pixels,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        for (split_id, axis, children) in tree.groups_with_axis() {
            let Some(group) = self.groups.get_mut(&split_id) else {
                continue;
            };
            group.pending_initial_ratio = None;
            let state = group.state.clone();
            let sizes = state.read(cx).sizes().clone();
            if sizes.len() < 2 {
                continue;
            }
            let min_size = if axis == Axis::Horizontal {
                min_width
            } else {
                min_height
            };
            if children.len() == 2 {
                let ratio = if axis == Axis::Horizontal {
                    horizontal_ratio
                } else {
                    vertical_ratio
                };
                Self::apply_ratio(&state, ratio, min_size, window, cx);
            } else {
                let total: f32 = sizes.iter().map(|s| s.as_f32()).sum();
                if total <= 0.0 {
                    continue;
                }
                let each = px((total / sizes.len() as f32).max(min_size.as_f32()));
                for ix in 0..(sizes.len() - 1) {
                    state.update(cx, |state, cx| state.resize_panel(ix, each, window, cx));
                }
            }
        }
    }

    /// 按最新的拆分树对齐宿主记录的布局。
    ///
    /// 只处理结构确实变化的分组:新建分组拿一份空 state(交给首次渲染均分或默认比例),
    /// 存活分组按子节点增删精确搬运槽位尺寸,已删除分组连同 state 一并丢弃。
    pub(super) fn reconcile<T: 'static>(&mut self, tree: &TerminalSplitTree, cx: &mut Context<T>) {
        let live = tree.groups();
        self.groups
            .retain(|split_id, _| live.iter().any(|(live_id, _)| live_id == split_id));

        for (split_id, children) in live {
            match self.groups.get_mut(&split_id) {
                Some(group) if group.children == children => {}
                Some(group) => {
                    group.pending_initial_ratio = None;
                    let synced = group.state.read(cx).sizes().len() == group.children.len();
                    if synced {
                        reconcile_group(group, children, cx);
                    } else {
                        // 记录与实体对不上(例如分组还没渲染过就改了结构):
                        // 丢掉旧比例,交给下一次渲染重新均分。
                        group.state.update(cx, |state, _| state.clear());
                        group.children = children;
                    }
                }
                None => {}
            }
        }
    }
}

fn reconcile_group<T: 'static>(
    group: &mut GroupSizing,
    children: Vec<TerminalSplitChild>,
    cx: &mut Context<T>,
) {
    let state = group.state.clone();
    let mut current = group.children.clone();

    for index in (0..current.len()).rev() {
        if !children.contains(&current[index]) {
            state.update(cx, |state, cx| state.remove_panel(index, cx));
            current.remove(index);
        }
    }
    for (index, child) in children.iter().enumerate() {
        if !current.contains(child) {
            state.update(cx, |state, cx| state.insert_panel(None, Some(index), cx));
            current.insert(index, *child);
        }
    }

    group.children = children;
}
