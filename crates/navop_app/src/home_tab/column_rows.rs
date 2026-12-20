use std::time::Instant;

use super::column_group_rows::{UnassignedColumnRow, WorkspaceColumnRow};
use super::column_model::{ColumnPath, ColumnPathEntry, ConnectionColumn, ConnectionColumnEntry};
use super::column_view::connection_column_width;
use super::*;
use crate::persistent_connection_sidebar::DragConnection;
use one_core::settings::ConnectionSortOrder;

struct ConnectionColumnRow<'a> {
    depth: usize,
    id: i64,
    name: &'a str,
    workspace_id: Option<i64>,
    selected: bool,
}

impl HomePage {
    pub(super) fn render_column_list(
        &self,
        depth: usize,
        column: &ConnectionColumn,
        path: &ColumnPath,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = v_flex()
            .id(format!("home-connection-column-{depth}"))
            .w(connection_column_width())
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .gap_1()
            .p_2()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background);
        if column.entries.is_empty() {
            let filtered = depth == 0
                && (!self.search_query.read(cx).trim().is_empty()
                    || self.selected_filter != ConnectionFilter::All
                    || !self.filtered_workspace_ids.is_empty());
            body = body.child(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if depth == 0 {
                        if filtered {
                            t!("Home.no_filter_results").to_string()
                        } else {
                            t!("Home.empty_connections").to_string()
                        }
                    } else {
                        t!("Home.column_empty_group").to_string()
                    }),
            );
        }
        let workspace_id = match depth
            .checked_sub(1)
            .and_then(|parent_depth| path.entries().get(parent_depth))
        {
            Some(ColumnPathEntry::Workspace(id)) => Some(*id),
            _ => None,
        };
        for entry in &column.entries {
            let selected = path
                .entries()
                .get(depth)
                .is_some_and(|selected| entry_matches_selection(entry, selected));
            body = body.child(match entry {
                ConnectionColumnEntry::Workspace {
                    id,
                    name,
                    direct_connection_count,
                    has_children,
                } => self.render_workspace_column_row(
                    WorkspaceColumnRow {
                        depth,
                        id: *id,
                        name,
                        direct_count: *direct_connection_count,
                        has_children: *has_children,
                        selected,
                    },
                    cx,
                ),
                ConnectionColumnEntry::Unassigned { count } => self.render_unassigned_column_row(
                    UnassignedColumnRow {
                        depth,
                        count: *count,
                        selected,
                    },
                    cx,
                ),
                ConnectionColumnEntry::Connection { id, name } => self
                    .render_connection_column_row(
                        ConnectionColumnRow {
                            depth,
                            id: *id,
                            name,
                            workspace_id,
                            selected,
                        },
                        cx,
                    ),
            });
        }
        body.into_any_element()
    }

    fn render_connection_column_row(
        &self,
        input: ConnectionColumnRow<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let depth = input.depth;
        let id = input.id;
        let workspace_id = input.workspace_id;
        let Some(connection) = self
            .connections
            .iter()
            .find(|connection| connection.id == Some(id))
            .cloned()
        else {
            return gpui::Empty.into_any_element();
        };
        let open_connection = connection.clone();
        let home_for_menu = cx.entity();
        let batch_mode = self.batch_mode_active();
        let can_manage = self.can_move_connection(id);
        let selected = if batch_mode && can_manage {
            self.connection_selection.contains(id)
        } else {
            input.selected
        };
        let is_active = cx.global::<ActiveConnections>().is_active(id);
        let team_badge =
            connection_team_badge(connection.team_id.as_deref(), self.team_permissions.teams());
        let row_id = column_connection_element_id(depth, id);
        let drag = DragConnection {
            connection_id: id,
            name: input.name.to_string(),
        };
        let drop_hover = cx.theme().list_hover;
        let mut row = h_flex()
            .id(row_id.clone())
            .group("")
            .w_full()
            .h(one_ui::theme_geometry().tree.row_height)
            .px_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .when(!selected, |row| {
                row.hover(|row| row.bg(cx.theme().list_hover))
            })
            .when(selected, |row| row.bg(cx.theme().list_active))
            .drag_over::<DragConnection>(move |row, _, _, _| row.bg(drop_hover))
            .on_drop(cx.listener(move |home, drag: &DragConnection, _, cx| {
                let manual_reorder =
                    AppSettings::global(cx).connection_sort_order == ConnectionSortOrder::Manual;
                if manual_reorder && drag.connection_id != id {
                    home.reorder_connection_before(drag.connection_id, id, workspace_id, cx);
                } else {
                    home.move_connection_to_workspace(drag.connection_id, workspace_id, cx);
                }
                cx.notify();
            }))
            .when(can_manage, |row| {
                row.on_drag(drag, |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| drag.clone())
                })
            })
            .on_double_click(cx.listener(move |home, _, window, cx| {
                if home
                    .connection_double_click
                    .is_double_click(Some(id), Instant::now())
                {
                    home.open_connection_from_quick(&open_connection, window, cx);
                }
            }))
            .on_click(cx.listener(move |home, event: &gpui::ClickEvent, _, cx| {
                home.connection_double_click
                    .record_click(Some(id), Instant::now());
                if batch_mode && can_manage {
                    let mode = if event.modifiers().shift {
                        connection_selection::ConnectionSelectionMode::Range
                    } else if event.modifiers().secondary(cx) {
                        connection_selection::ConnectionSelectionMode::Toggle
                    } else {
                        connection_selection::ConnectionSelectionMode::Replace
                    };
                    let visible_ids = home
                        .column_projection(cx)
                        .direct_connection_ids(depth)
                        .into_iter()
                        .filter(|id| home.can_move_connection(*id))
                        .collect::<Vec<_>>();
                    home.select_connection_in_batch(
                        connection_selection::ConnectionSelectionRequest {
                            connection_id: id,
                            mode,
                            manageable: true,
                        },
                        &visible_ids,
                        cx,
                    );
                }
                home.column_path.select_connection(depth, id);
                home.selected_connection_id = Some(id);
                home.pending_column_reveal = Some(depth + 1);
                cx.notify();
            }))
            .child(div().size_6().flex_shrink_0().child(self.connection_icon(
                &connection,
                ConnectionVisualSize::Tree,
                cx,
            )))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(input.name.to_string()),
            )
            .when_some(team_badge, |row, badge| {
                row.child(render_team_badge(&row_id, &connection, badge, cx))
            })
            .when(is_active, |row| {
                row.child(
                    div()
                        .size_2()
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(cx.theme().success),
                )
            });
        if batch_mode && can_manage {
            row = row.child(connection_selection::connection_selection_checkbox(
                &cx.entity(),
                connection_selection::ConnectionCheckProps {
                    element_id: format!("{row_id}-check").into(),
                    connection_id: id,
                    checked: self.connection_selection.contains(id),
                },
            ));
        }
        row.context_menu(move |menu, window, cx| {
            crate::persistent_connection_sidebar::build_connection_context_menu(
                menu,
                &home_for_menu,
                id,
                window,
                cx,
            )
        })
        .into_any_element()
    }
}

fn entry_matches_selection(entry: &ConnectionColumnEntry, selected: &ColumnPathEntry) -> bool {
    match (entry, selected) {
        (ConnectionColumnEntry::Workspace { id, .. }, ColumnPathEntry::Workspace(selected_id)) => {
            id == selected_id
        }
        (ConnectionColumnEntry::Unassigned { .. }, ColumnPathEntry::Unassigned) => true,
        (
            ConnectionColumnEntry::Connection { id, .. },
            ColumnPathEntry::Connection(selected_id),
        ) => id == selected_id,
        _ => false,
    }
}

pub(crate) fn column_connection_element_id(depth: usize, id: i64) -> String {
    format!("home-column-{depth}-connection-{id}")
}
