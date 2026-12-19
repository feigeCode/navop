use std::collections::HashSet;

use one_core::settings::ConnectionSortOrder;

use super::column_hierarchy::Hierarchy;
use crate::persistent_connection_sidebar::tree_model::{ConnectionNodeInput, WorkspaceNodeInput};

pub(crate) use super::column_hierarchy::{ColumnProjectionInput, ConnectionColumnEntry};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ColumnPathEntry {
    Workspace(i64),
    Unassigned,
    Connection(i64),
}

/// 会话内的期望路径；筛选只影响投影，不会改写这份选择。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColumnPath {
    entries: Vec<ColumnPathEntry>,
}

impl ColumnPath {
    pub fn entries(&self) -> &[ColumnPathEntry] {
        &self.entries
    }

    pub fn selected_connection_id(&self) -> Option<i64> {
        match self.entries.last() {
            Some(ColumnPathEntry::Connection(id)) => Some(*id),
            _ => None,
        }
    }

    pub fn select_workspace(&mut self, depth: usize, id: i64) {
        self.select(depth, ColumnPathEntry::Workspace(id));
    }

    pub fn select_unassigned(&mut self, depth: usize) {
        self.select(depth, ColumnPathEntry::Unassigned);
    }

    pub fn select_connection(&mut self, depth: usize, id: i64) {
        self.select(depth, ColumnPathEntry::Connection(id));
    }

    fn select(&mut self, depth: usize, entry: ColumnPathEntry) {
        if depth > self.entries.len() {
            return;
        }
        self.entries.truncate(depth);
        self.entries.push(entry);
    }

    /// 仅在真实数据变化后重写路径；连接仍存在但移动时跟随其最新位置。
    pub fn reconcile(
        &mut self,
        workspaces: &[WorkspaceNodeInput],
        connections: &[ConnectionNodeInput],
    ) -> bool {
        let next = if let Some(id) = self.selected_connection_id() {
            path_for_connection(id, workspaces, connections).unwrap_or_else(|| {
                let mut parent = self.clone();
                parent.entries.pop();
                visible_prefix(&parent, workspaces, connections)
            })
        } else {
            visible_prefix(self, workspaces, connections)
        };
        if next == *self {
            return false;
        }
        *self = next;
        true
    }

    /// 从其他布局进入 Column 时，共享连接选择优先；未选连接则保留缓存路径。
    pub fn sync_to_selection(
        &mut self,
        selected_connection_id: Option<i64>,
        workspaces: &[WorkspaceNodeInput],
        connections: &[ConnectionNodeInput],
    ) {
        self.reconcile(workspaces, connections);
        if selected_connection_id != self.selected_connection_id()
            && let Some(path) = selected_connection_id
                .and_then(|id| path_for_connection(id, workspaces, connections))
        {
            *self = path;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectionColumn {
    pub entries: Vec<ConnectionColumnEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ColumnProjection {
    pub columns: Vec<ConnectionColumn>,
    pub visible_connection_ids: Vec<i64>,
    path: ColumnPath,
}

impl ColumnProjection {
    pub fn path(&self) -> &ColumnPath {
        &self.path
    }

    pub fn selected_connection_id(&self) -> Option<i64> {
        self.path.selected_connection_id()
    }

    /// Shift 范围选择只使用当前列的直属连接，不跨层级或不可见列。
    pub fn direct_connection_ids(&self, depth: usize) -> Vec<i64> {
        self.columns
            .get(depth)
            .into_iter()
            .flat_map(|column| &column.entries)
            .filter_map(|entry| match entry {
                ConnectionColumnEntry::Connection { id, .. } => Some(*id),
                _ => None,
            })
            .collect()
    }

    /// 返回当前有效路径中的分组名；None 表示由视图本地化的“未分组”。
    pub fn selected_group_names(&self) -> Vec<Option<String>> {
        self.path
            .entries
            .iter()
            .enumerate()
            .filter_map(|(depth, path_entry)| {
                let entry = self
                    .columns
                    .get(depth)?
                    .entries
                    .iter()
                    .find(|entry| entry_matches_path(entry, path_entry))?;
                match entry {
                    ConnectionColumnEntry::Workspace { name, .. } => Some(Some(name.clone())),
                    ConnectionColumnEntry::Unassigned { .. } => Some(None),
                    ConnectionColumnEntry::Connection { .. } => None,
                }
            })
            .collect()
    }
}

pub(crate) fn project_columns(
    input: ColumnProjectionInput<'_>,
    desired_path: &ColumnPath,
) -> ColumnProjection {
    let hierarchy = Hierarchy::new(input);
    let visible_connection_ids = hierarchy.visible_connection_ids.clone();
    let mut projection = ColumnProjection {
        columns: vec![ConnectionColumn {
            entries: hierarchy.root_entries(),
        }],
        visible_connection_ids,
        path: ColumnPath::default(),
    };
    for path_entry in &desired_path.entries {
        let selected = projection
            .columns
            .last()
            .into_iter()
            .flat_map(|column| &column.entries)
            .any(|entry| entry_matches_path(entry, path_entry));
        if !selected {
            break;
        }
        projection.path.entries.push(path_entry.clone());
        match path_entry {
            ColumnPathEntry::Workspace(id) => projection.columns.push(ConnectionColumn {
                entries: hierarchy.workspace_entries(*id),
            }),
            ColumnPathEntry::Unassigned => projection.columns.push(ConnectionColumn {
                entries: hierarchy.unassigned_entries(),
            }),
            ColumnPathEntry::Connection(_) => break,
        }
    }
    projection
}

pub(crate) fn path_for_connection(
    connection_id: i64,
    workspaces: &[WorkspaceNodeInput],
    connections: &[ConnectionNodeInput],
) -> Option<ColumnPath> {
    let hierarchy = Hierarchy::unfiltered(workspaces, connections);
    let parent = hierarchy.connection_parent(connection_id)?;
    let mut entries = match parent {
        Some(workspace_id) => hierarchy
            .workspace_path(workspace_id)?
            .iter()
            .copied()
            .map(ColumnPathEntry::Workspace)
            .collect(),
        None => vec![ColumnPathEntry::Unassigned],
    };
    entries.push(ColumnPathEntry::Connection(connection_id));
    Some(ColumnPath { entries })
}

fn visible_prefix(
    path: &ColumnPath,
    workspaces: &[WorkspaceNodeInput],
    connections: &[ConnectionNodeInput],
) -> ColumnPath {
    let matches = connections.iter().map(|item| item.id).collect();
    let groups = HashSet::new();
    project_columns(
        ColumnProjectionInput {
            workspaces,
            connections,
            matching_connection_ids: &matches,
            group_filter: &groups,
            sort_order: ConnectionSortOrder::Natural,
            filter_active: false,
            query: "",
        },
        path,
    )
    .path
}

fn entry_matches_path(entry: &ConnectionColumnEntry, path: &ColumnPathEntry) -> bool {
    match (entry, path) {
        (ConnectionColumnEntry::Workspace { id, .. }, ColumnPathEntry::Workspace(path_id)) => {
            id == path_id
        }
        (ConnectionColumnEntry::Unassigned { .. }, ColumnPathEntry::Unassigned) => true,
        (ConnectionColumnEntry::Connection { id, .. }, ColumnPathEntry::Connection(path_id)) => {
            id == path_id
        }
        _ => false,
    }
}
