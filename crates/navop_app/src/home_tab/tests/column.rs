use super::column_model::{
    ColumnPath, ColumnPathEntry, ColumnProjection, ColumnProjectionInput, path_for_connection,
    project_columns,
};
use crate::persistent_connection_sidebar::tree_model::{ConnectionNodeInput, WorkspaceNodeInput};
use one_core::settings::ConnectionSortOrder;
use std::collections::HashSet;

fn workspace(id: i64, parent_id: Option<i64>, name: &str) -> WorkspaceNodeInput {
    WorkspaceNodeInput {
        id,
        parent_id,
        name: name.to_string(),
        sort_order: None,
    }
}

fn connection(id: i64, workspace_id: Option<i64>, name: &str) -> ConnectionNodeInput {
    ConnectionNodeInput {
        id,
        workspace_id,
        name: name.to_string(),
        sort_order: None,
        last_used_at: None,
        updated_at: None,
        created_at: None,
    }
}

fn project(
    workspaces: &[WorkspaceNodeInput],
    connections: &[ConnectionNodeInput],
    path: &ColumnPath,
) -> ColumnProjection {
    project_filtered(workspaces, connections, path, "", false)
}

fn project_filtered(
    workspaces: &[WorkspaceNodeInput],
    connections: &[ConnectionNodeInput],
    path: &ColumnPath,
    query: &str,
    filter_active: bool,
) -> ColumnProjection {
    let query_lower = query.to_lowercase();
    let matches = connections
        .iter()
        .filter(|item| query.is_empty() || item.name.to_lowercase().contains(&query_lower))
        .map(|item| item.id)
        .collect();
    let groups = HashSet::new();
    project_columns(
        ColumnProjectionInput {
            workspaces,
            connections,
            matching_connection_ids: &matches,
            group_filter: &groups,
            sort_order: ConnectionSortOrder::Natural,
            filter_active,
            query,
        },
        path,
    )
}

fn entry_ids(column: &super::column_model::ConnectionColumn) -> Vec<i64> {
    column
        .entries
        .iter()
        .map(|entry| match entry {
            super::column_model::ConnectionColumnEntry::Workspace { id, .. } => *id,
            super::column_model::ConnectionColumnEntry::Unassigned { .. } => -1,
            super::column_model::ConnectionColumnEntry::Connection { id, .. } => *id,
        })
        .collect()
}

#[test]
fn nested_projection_mixes_child_groups_and_direct_connections() {
    let workspaces = vec![
        workspace(1, None, "Root"),
        workspace(2, Some(1), "Child"),
        workspace(3, Some(2), "Leaf"),
    ];
    let connections = vec![
        connection(10, Some(1), "root-direct"),
        connection(20, Some(2), "child-direct"),
        connection(30, Some(3), "leaf-direct"),
    ];
    let mut path = ColumnPath::default();
    path.select_workspace(0, 1);
    path.select_workspace(1, 2);
    path.select_workspace(2, 3);
    path.select_connection(3, 30);

    let projection = project(&workspaces, &connections, &path);
    assert_eq!(&path, projection.path());
    assert_eq!(4, projection.columns.len());
    assert_eq!(vec![1], entry_ids(&projection.columns[0]));
    assert_eq!(vec![2, 10], entry_ids(&projection.columns[1]));
    assert_eq!(vec![3, 20], entry_ids(&projection.columns[2]));
    assert_eq!(vec![30], entry_ids(&projection.columns[3]));
    assert_eq!(Some(30), projection.path().selected_connection_id());
    assert_eq!(
        vec![
            Some("Root".to_string()),
            Some("Child".to_string()),
            Some("Leaf".to_string())
        ],
        projection.selected_group_names()
    );
}

#[test]
fn selecting_a_sibling_truncates_all_deeper_selection() {
    let mut path = ColumnPath::default();
    path.select_workspace(0, 1);
    path.select_workspace(1, 2);
    path.select_connection(2, 30);
    path.select_workspace(0, 9);

    assert_eq!(&[ColumnPathEntry::Workspace(9)], path.entries());
    assert_eq!(None, path.selected_connection_id());
    path.select_connection(3, 99);
    assert_eq!(&[ColumnPathEntry::Workspace(9)], path.entries());
}

#[test]
fn unassigned_contains_real_and_orphan_connections_once() {
    let workspaces = vec![workspace(1, None, "Root")];
    let connections = vec![
        connection(1, None, "loose"),
        connection(2, Some(999), "orphan"),
        connection(2, Some(999), "orphan-duplicate"),
    ];
    let mut path = ColumnPath::default();
    path.select_unassigned(0);
    path.select_connection(1, 2);

    let projection = project(&workspaces, &connections, &path);
    assert_eq!(vec![1, -1], entry_ids(&projection.columns[0]));
    assert_eq!(vec![1, 2], projection.direct_connection_ids(1));
    assert_eq!(2, projection.visible_connection_ids.len());
}

#[test]
fn missing_parents_and_cycles_remain_finite_and_reachable() {
    let workspaces = vec![
        workspace(1, Some(2), "Cycle A"),
        workspace(2, Some(1), "Cycle B"),
        workspace(3, Some(999), "Missing parent"),
    ];
    let connections = vec![connection(21, Some(2), "cycle connection")];
    let path = path_for_connection(21, &workspaces, &connections).expect("connection path");
    let projection = project(&workspaces, &connections, &path);

    assert_eq!(
        &[
            ColumnPathEntry::Workspace(1),
            ColumnPathEntry::Workspace(2),
            ColumnPathEntry::Connection(21),
        ],
        projection.path().entries()
    );
    assert_eq!(3, projection.columns.len());
    let mut roots = entry_ids(&projection.columns[0]);
    roots.sort_unstable();
    assert_eq!(vec![1, 3], roots);
}

#[test]
fn filtering_hides_invalid_descendants_and_clearing_restores_cached_path() {
    let workspaces = vec![
        workspace(1, None, "Root"),
        workspace(2, Some(1), "Child"),
        workspace(9, None, "Other"),
    ];
    let connections = vec![
        connection(10, Some(2), "needle"),
        connection(20, Some(9), "other"),
    ];
    let mut path = ColumnPath::default();
    path.select_workspace(0, 1);
    path.select_workspace(1, 2);
    path.select_connection(2, 10);

    let filtered = project_filtered(&workspaces, &connections, &path, "other", true);
    assert!(filtered.path().entries().is_empty());
    assert!(filtered.selected_connection_id().is_none());
    assert_eq!(Some(10), path.selected_connection_id());

    let restored = project(&workspaces, &connections, &path);
    assert_eq!(&path, restored.path());
    assert_eq!(Some(10), restored.selected_connection_id());
}

#[test]
fn empty_groups_follow_filter_visibility() {
    let workspaces = vec![workspace(1, None, "Empty"), workspace(2, None, "Filled")];
    let connections = vec![connection(20, Some(2), "match")];
    let empty_path = ColumnPath::default();
    assert_eq!(
        vec![1, 2],
        entry_ids(&project(&workspaces, &connections, &empty_path).columns[0])
    );
    assert_eq!(
        vec![2],
        entry_ids(
            &project_filtered(&workspaces, &connections, &empty_path, "match", true).columns[0]
        )
    );
}

#[test]
fn reconciliation_follows_moves_and_prunes_deleted_nodes() {
    let workspaces = vec![
        workspace(1, None, "Root"),
        workspace(2, Some(1), "Child"),
        workspace(9, None, "Other"),
    ];
    let mut connections = vec![connection(10, Some(2), "connection")];
    let mut path = ColumnPath::default();
    path.select_workspace(0, 1);
    path.select_workspace(1, 2);
    path.select_connection(2, 10);

    connections[0].workspace_id = Some(9);
    assert!(path.reconcile(&workspaces, &connections));
    assert_eq!(
        &[
            ColumnPathEntry::Workspace(9),
            ColumnPathEntry::Connection(10)
        ],
        path.entries()
    );

    connections[0].workspace_id = Some(999);
    path.reconcile(&workspaces, &connections);
    assert_eq!(
        &[ColumnPathEntry::Unassigned, ColumnPathEntry::Connection(10)],
        path.entries()
    );
    connections.clear();
    path.reconcile(&workspaces, &connections);
    assert!(path.selected_connection_id().is_none());
    assert!(path.entries().is_empty());

    let mut group_path = ColumnPath::default();
    group_path.select_workspace(0, 1);
    group_path.select_workspace(1, 2);
    group_path.reconcile(&workspaces[..1], &[]);
    assert_eq!(&[ColumnPathEntry::Workspace(1)], group_path.entries());
}
