use super::column_model::{
    ColumnPath, ColumnPathEntry, ColumnProjection, ColumnProjectionInput, ConnectionColumn,
    ConnectionColumnEntry, path_for_connection, project_columns,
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
}

fn entry_ids(column: &ConnectionColumn) -> Vec<i64> {
    column
        .entries
        .iter()
        .map(|entry| match entry {
            ConnectionColumnEntry::Workspace { id, .. } => *id,
            ConnectionColumnEntry::Unassigned { .. } => -1,
            ConnectionColumnEntry::Connection { id, .. } => *id,
        })
        .collect()
}

#[test]
fn workspace_and_connection_sorting_match_tree_rules() {
    let mut workspaces = vec![
        workspace(10, None, "Group-10"),
        workspace(2, None, "Group-2"),
    ];
    workspaces[0].sort_order = Some(1);
    workspaces[1].sort_order = Some(0);
    let mut connections = vec![
        connection(1, Some(2), "host-10"),
        connection(2, Some(2), "host-2"),
    ];
    let path = ColumnPath::default();
    assert_eq!(
        vec![2, 10],
        entry_ids(&project(&workspaces, &connections, &path).columns[0])
    );

    let mut selected = ColumnPath::default();
    selected.select_workspace(0, 2);
    let projected = project(&workspaces, &connections, &selected);
    assert_eq!(vec![2, 1], projected.direct_connection_ids(1));

    connections[0].last_used_at = Some(100);
    connections[1].last_used_at = Some(200);
    let matches = connections.iter().map(|item| item.id).collect();
    let groups = HashSet::new();
    let projected = project_columns(
        ColumnProjectionInput {
            workspaces: &workspaces,
            connections: &connections,
            matching_connection_ids: &matches,
            group_filter: &groups,
            sort_order: ConnectionSortOrder::Lru,
            filter_active: false,
            query: "",
        },
        &selected,
    );
    assert_eq!(vec![2, 1], projected.direct_connection_ids(1));

    connections[0].sort_order = Some(0);
    connections[1].sort_order = Some(1);
    let projected = project_columns(
        ColumnProjectionInput {
            workspaces: &workspaces,
            connections: &connections,
            matching_connection_ids: &matches,
            group_filter: &groups,
            sort_order: ConnectionSortOrder::Manual,
            filter_active: false,
            query: "",
        },
        &selected,
    );
    assert_eq!(vec![1, 2], projected.direct_connection_ids(1));
}

#[test]
fn entering_column_synchronizes_another_layouts_connection_selection() {
    let workspaces = vec![workspace(1, None, "Root"), workspace(9, None, "Other")];
    let connections = vec![
        connection(10, Some(1), "old"),
        connection(20, Some(9), "new"),
    ];
    let mut path = ColumnPath::default();
    path.select_workspace(0, 1);
    path.select_connection(1, 10);

    path.sync_to_selection(Some(20), &workspaces, &connections);
    assert_eq!(
        &[
            ColumnPathEntry::Workspace(9),
            ColumnPathEntry::Connection(20)
        ],
        path.entries()
    );
    path.select_workspace(0, 1);
    path.sync_to_selection(None, &workspaces, &connections);
    assert_eq!(&[ColumnPathEntry::Workspace(1)], path.entries());
}

#[test]
fn bulk_ids_are_limited_to_direct_connections_in_the_current_column() {
    let workspaces = vec![workspace(1, None, "Root"), workspace(2, Some(1), "Child")];
    let connections = vec![
        connection(10, Some(1), "direct"),
        connection(20, Some(2), "nested"),
        connection(30, None, "loose"),
    ];
    let mut path = ColumnPath::default();
    path.select_workspace(0, 1);
    let projection = project(&workspaces, &connections, &path);

    assert!(projection.direct_connection_ids(0).is_empty());
    assert_eq!(vec![10], projection.direct_connection_ids(1));
}

#[test]
fn group_filter_preserves_unassigned_and_orphans_without_deleting_cached_path() {
    let workspaces = vec![workspace(1, None, "Root"), workspace(2, None, "Other")];
    let connections = vec![
        connection(10, Some(1), "direct"),
        connection(20, Some(2), "filtered"),
        connection(30, None, "loose"),
        connection(40, Some(999), "orphan"),
    ];
    let mut path = ColumnPath::default();
    path.select_workspace(0, 2);
    path.select_connection(1, 20);
    let matches = connections.iter().map(|item| item.id).collect();
    let groups = [1].into_iter().collect();
    let filtered = project_columns(
        ColumnProjectionInput {
            workspaces: &workspaces,
            connections: &connections,
            matching_connection_ids: &matches,
            group_filter: &groups,
            sort_order: ConnectionSortOrder::Natural,
            filter_active: true,
            query: "",
        },
        &path,
    );

    assert!(filtered.path().entries().is_empty());
    assert_eq!(Some(20), path.selected_connection_id());
    assert_eq!(vec![10, 30, 40], filtered.visible_connection_ids);
    assert_eq!(vec![30, 40], {
        let mut path = ColumnPath::default();
        path.select_unassigned(0);
        project_columns(
            ColumnProjectionInput {
                workspaces: &workspaces,
                connections: &connections,
                matching_connection_ids: &matches,
                group_filter: &groups,
                sort_order: ConnectionSortOrder::Natural,
                filter_active: true,
                query: "",
            },
            &path,
        )
        .direct_connection_ids(1)
    });
    assert_eq!(&path, project(&workspaces, &connections, &path).path());
}

#[test]
fn seventy_four_connections_survive_three_levels_without_duplicates() {
    let workspaces = vec![
        workspace(1, None, "Root"),
        workspace(2, Some(1), "Child"),
        workspace(3, Some(2), "Leaf"),
    ];
    let mut connections = (1..=74)
        .map(|id| {
            let workspace_id = match id % 4 {
                0 => Some(1),
                1 => Some(2),
                2 => Some(3),
                _ => None,
            };
            connection(id, workspace_id, &format!("connection-{id:02}"))
        })
        .collect::<Vec<_>>();
    connections.push(connections[0].clone());
    let path = path_for_connection(2, &workspaces, &connections).expect("deep path");
    let projection = project(&workspaces, &connections, &path);

    assert_eq!(74, projection.visible_connection_ids.len());
    let unique = projection
        .visible_connection_ids
        .iter()
        .copied()
        .collect::<HashSet<_>>();
    assert_eq!(74, unique.len());
    assert_eq!(4, projection.columns.len());
    assert_eq!(Some(2), projection.selected_connection_id());
    assert!(projection.direct_connection_ids(3).contains(&2));
    assert!(
        projection
            .direct_connection_ids(3)
            .iter()
            .all(|id| id % 4 == 2)
    );
}
