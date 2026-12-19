use std::collections::{HashMap, HashSet};

use one_core::settings::ConnectionSortOrder;

use crate::persistent_connection_sidebar::tree_model::{
    ConnectionNodeInput, ConnectionTreeRow, TreeSectionOptions, WorkspaceNodeInput,
    build_connection_tree_rows, filter_connection_tree_inputs, hide_empty_workspace_inputs,
    sort_connection_tree_inputs,
};

pub(crate) struct ColumnProjectionInput<'a> {
    pub workspaces: &'a [WorkspaceNodeInput],
    pub connections: &'a [ConnectionNodeInput],
    pub matching_connection_ids: &'a HashSet<i64>,
    pub group_filter: &'a HashSet<i64>,
    pub sort_order: ConnectionSortOrder,
    pub filter_active: bool,
    pub query: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionColumnEntry {
    Workspace {
        id: i64,
        name: String,
        direct_connection_count: usize,
        has_children: bool,
    },
    Unassigned {
        count: usize,
    },
    Connection {
        id: i64,
        name: String,
    },
}

/// 由现有 Tree 行模型恢复出的有限森林；环状 parent 已由 Tree 的 visited 规则截断。
pub(super) struct Hierarchy {
    children: HashMap<Option<i64>, Vec<i64>>,
    workspaces: HashMap<i64, ConnectionColumnEntry>,
    connections: HashMap<Option<i64>, Vec<ConnectionColumnEntry>>,
    workspace_paths: HashMap<i64, Vec<i64>>,
    connection_parents: HashMap<i64, Option<i64>>,
    pub visible_connection_ids: Vec<i64>,
}

impl Hierarchy {
    pub fn new(input: ColumnProjectionInput<'_>) -> Self {
        let mut workspaces = input.workspaces.to_vec();
        let mut connections = input.connections.to_vec();
        let mut seen_workspaces = HashSet::new();
        workspaces.retain(|item| seen_workspaces.insert(item.id));
        let known_workspace_ids = workspaces
            .iter()
            .map(|item| item.id)
            .collect::<HashSet<_>>();
        workspaces
            .retain(|item| input.group_filter.is_empty() || input.group_filter.contains(&item.id));
        connections.retain(|connection| {
            input.group_filter.is_empty()
                || connection.workspace_id.is_none_or(|id| {
                    !known_workspace_ids.contains(&id) || input.group_filter.contains(&id)
                })
        });
        filter_connection_tree_inputs(
            &mut workspaces,
            &mut connections,
            input.query,
            |connection| input.matching_connection_ids.contains(&connection.id),
        );
        if input.filter_active {
            hide_empty_workspace_inputs(&mut workspaces, &connections);
        }
        sort_connection_tree_inputs(&mut connections, input.sort_order);
        let mut seen_connections = HashSet::new();
        connections.retain(|item| seen_connections.insert(item.id));
        let rows = build_connection_tree_rows(
            &workspaces,
            &connections,
            &HashSet::new(),
            TreeSectionOptions {
                show_groups_header: false,
                show_unassigned_header: true,
                unassigned_expanded: true,
            },
        );
        Self::from_rows(rows)
    }

    pub fn unfiltered(
        workspaces: &[WorkspaceNodeInput],
        connections: &[ConnectionNodeInput],
    ) -> Self {
        let matches = connections.iter().map(|item| item.id).collect();
        let groups = HashSet::new();
        Self::new(ColumnProjectionInput {
            workspaces,
            connections,
            matching_connection_ids: &matches,
            group_filter: &groups,
            sort_order: ConnectionSortOrder::Natural,
            filter_active: false,
            query: "",
        })
    }

    fn from_rows(rows: Vec<ConnectionTreeRow>) -> Self {
        let mut hierarchy = Self {
            children: HashMap::new(),
            workspaces: HashMap::new(),
            connections: HashMap::new(),
            workspace_paths: HashMap::new(),
            connection_parents: HashMap::new(),
            visible_connection_ids: Vec::new(),
        };
        let mut ancestors: Vec<i64> = Vec::new();
        for row in rows {
            match row {
                ConnectionTreeRow::Workspace {
                    id,
                    name,
                    depth,
                    direct_connection_count,
                    has_children,
                    ..
                } => {
                    let parent =
                        (depth > 0 && depth <= ancestors.len()).then(|| ancestors[depth - 1]);
                    hierarchy.children.entry(parent).or_default().push(id);
                    let mut path = parent
                        .and_then(|id| hierarchy.workspace_paths.get(&id).cloned())
                        .unwrap_or_default();
                    path.push(id);
                    hierarchy.workspace_paths.insert(id, path);
                    hierarchy.workspaces.insert(
                        id,
                        ConnectionColumnEntry::Workspace {
                            id,
                            name,
                            direct_connection_count,
                            has_children,
                        },
                    );
                    ancestors.truncate(depth);
                    ancestors.push(id);
                }
                ConnectionTreeRow::Connection {
                    id,
                    name,
                    workspace_id,
                    ..
                } => {
                    hierarchy.connection_parents.insert(id, workspace_id);
                    hierarchy
                        .connections
                        .entry(workspace_id)
                        .or_default()
                        .push(ConnectionColumnEntry::Connection { id, name });
                    hierarchy.visible_connection_ids.push(id);
                }
                _ => {}
            }
        }
        hierarchy
    }

    pub fn root_entries(&self) -> Vec<ConnectionColumnEntry> {
        let mut entries = self.child_workspace_entries(None);
        let unassigned_count = self.connections.get(&None).map_or(0, Vec::len);
        if unassigned_count > 0 {
            entries.push(ConnectionColumnEntry::Unassigned {
                count: unassigned_count,
            });
        }
        entries
    }

    pub fn workspace_entries(&self, id: i64) -> Vec<ConnectionColumnEntry> {
        let mut entries = self.child_workspace_entries(Some(id));
        if let Some(connections) = self.connections.get(&Some(id)) {
            entries.extend(connections.iter().cloned());
        }
        entries
    }

    pub fn unassigned_entries(&self) -> Vec<ConnectionColumnEntry> {
        self.connections.get(&None).cloned().unwrap_or_default()
    }

    fn child_workspace_entries(&self, id: Option<i64>) -> Vec<ConnectionColumnEntry> {
        self.children
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|id| self.workspaces.get(id).cloned())
            .collect()
    }

    pub fn workspace_path(&self, id: i64) -> Option<&[i64]> {
        self.workspace_paths.get(&id).map(Vec::as_slice)
    }

    pub fn connection_parent(&self, id: i64) -> Option<Option<i64>> {
        self.connection_parents.get(&id).copied()
    }
}
