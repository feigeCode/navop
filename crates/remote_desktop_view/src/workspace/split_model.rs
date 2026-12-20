use gpui::Axis;
use gpui_component::Placement;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RemoteDesktopPaneId(u64);

impl RemoteDesktopPaneId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RemoteDesktopSplitId(u64);

impl RemoteDesktopSplitId {
    const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteDesktopSplitNode {
    Pane {
        pane_id: RemoteDesktopPaneId,
    },
    Group {
        split_id: RemoteDesktopSplitId,
        axis: Axis,
        children: Vec<RemoteDesktopSplitNode>,
    },
}

impl RemoteDesktopSplitNode {
    fn contains(&self, pane_id: RemoteDesktopPaneId) -> bool {
        match self {
            Self::Pane { pane_id: current } => *current == pane_id,
            Self::Group { children, .. } => children.iter().any(|child| child.contains(pane_id)),
        }
    }

    fn collect_panes(&self, panes: &mut Vec<RemoteDesktopPaneId>) {
        match self {
            Self::Pane { pane_id } => panes.push(*pane_id),
            Self::Group { children, .. } => {
                for child in children {
                    child.collect_panes(panes);
                }
            }
        }
    }

    fn collect_split_ids(&self, split_ids: &mut Vec<RemoteDesktopSplitId>) {
        if let Self::Group {
            split_id, children, ..
        } = self
        {
            split_ids.push(*split_id);
            for child in children {
                child.collect_split_ids(split_ids);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct RemoteDesktopSplitTree {
    root: RemoteDesktopSplitNode,
    next_split_id: u64,
}

impl RemoteDesktopSplitTree {
    pub fn new(initial_pane_id: RemoteDesktopPaneId) -> Self {
        Self {
            root: RemoteDesktopSplitNode::Pane {
                pane_id: initial_pane_id,
            },
            next_split_id: 1,
        }
    }

    pub fn root(&self) -> &RemoteDesktopSplitNode {
        &self.root
    }

    pub fn contains(&self, pane_id: RemoteDesktopPaneId) -> bool {
        self.root.contains(pane_id)
    }

    pub fn panes(&self) -> Vec<RemoteDesktopPaneId> {
        let mut panes = Vec::new();
        self.root.collect_panes(&mut panes);
        panes
    }

    pub(crate) fn split_ids(&self) -> Vec<RemoteDesktopSplitId> {
        let mut split_ids = Vec::new();
        self.root.collect_split_ids(&mut split_ids);
        split_ids
    }

    pub fn split(
        &mut self,
        target: RemoteDesktopPaneId,
        new_pane: RemoteDesktopPaneId,
        placement: Placement,
    ) -> bool {
        if self.contains(new_pane) {
            return false;
        }
        Self::insert_split(
            &mut self.root,
            target,
            new_pane,
            placement,
            &mut self.next_split_id,
        )
    }

    pub fn remove(&mut self, pane_id: RemoteDesktopPaneId) -> Option<RemoteDesktopPaneId> {
        let panes = self.panes();
        if panes.len() <= 1 || !self.contains(pane_id) {
            return None;
        }
        let index = panes.iter().position(|current| *current == pane_id)?;
        let neighbor = panes
            .get(index + 1)
            .or_else(|| index.checked_sub(1).and_then(|index| panes.get(index)))
            .copied();
        self.root = Self::remove_from(self.root.clone(), pane_id)?;
        neighbor
    }

    pub fn transferable_pane(&self) -> Option<RemoteDesktopPaneId> {
        match self.root {
            RemoteDesktopSplitNode::Pane { pane_id } => Some(pane_id),
            RemoteDesktopSplitNode::Group { .. } => None,
        }
    }

    fn insert_split(
        node: &mut RemoteDesktopSplitNode,
        target: RemoteDesktopPaneId,
        new_pane: RemoteDesktopPaneId,
        placement: Placement,
        next_split_id: &mut u64,
    ) -> bool {
        match node {
            RemoteDesktopSplitNode::Pane { pane_id } if *pane_id == target => {
                let target_node = RemoteDesktopSplitNode::Pane { pane_id: target };
                let new_node = RemoteDesktopSplitNode::Pane { pane_id: new_pane };
                let children = match placement {
                    Placement::Right | Placement::Bottom => vec![target_node, new_node],
                    Placement::Left | Placement::Top => vec![new_node, target_node],
                };
                let split_id = RemoteDesktopSplitId::new(*next_split_id);
                *next_split_id += 1;
                *node = RemoteDesktopSplitNode::Group {
                    split_id,
                    axis: placement.axis(),
                    children,
                };
                true
            }
            RemoteDesktopSplitNode::Pane { .. } => false,
            RemoteDesktopSplitNode::Group { children, .. } => children
                .iter_mut()
                .any(|child| Self::insert_split(child, target, new_pane, placement, next_split_id)),
        }
    }

    fn remove_from(
        node: RemoteDesktopSplitNode,
        pane_id: RemoteDesktopPaneId,
    ) -> Option<RemoteDesktopSplitNode> {
        match node {
            RemoteDesktopSplitNode::Pane { pane_id: current } => {
                (current != pane_id).then_some(RemoteDesktopSplitNode::Pane { pane_id: current })
            }
            RemoteDesktopSplitNode::Group {
                split_id,
                axis,
                children,
            } => {
                let mut children = children
                    .into_iter()
                    .filter_map(|child| Self::remove_from(child, pane_id))
                    .collect::<Vec<_>>();
                match children.len() {
                    0 => None,
                    1 => children.pop(),
                    _ => Some(RemoteDesktopSplitNode::Group {
                        split_id,
                        axis,
                        children,
                    }),
                }
            }
        }
    }
}
