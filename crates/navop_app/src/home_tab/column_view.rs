use super::column_model::{ColumnProjection, ColumnProjectionInput, project_columns};
use super::*;
use crate::persistent_connection_sidebar::tree_model::{ConnectionNodeInput, WorkspaceNodeInput};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};

const CONNECTION_COLUMN_WIDTH_REMS: f32 = 16.0;

impl HomePage {
    pub(super) fn render_home_column_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let projection = self.column_projection(cx);
        let count = projection.visible_connection_ids.len();
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(self.render_tree_content_heading(count, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_column_columns(&projection, cx)),
            )
            .into_any_element()
    }

    pub(super) fn render_navigation_column_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let projection = self.column_projection(cx);
        let count = projection.visible_connection_ids.len();
        v_flex()
            .id("home-navigation-connection-manager")
            .debug_selector(|| "home-navigation-connection-manager".to_owned())
            .size_full()
            .min_w_0()
            .min_h_0()
            .gap_5()
            .p_5()
            .child(self.render_navigation_connection_manager_heading(count, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_column_columns(&projection, cx)),
            )
            .into_any_element()
    }

    pub(super) fn column_projection(&self, cx: &App) -> ColumnProjection {
        let (workspaces, mut connections) = self.column_model_inputs();
        let query = self.search_query.read(cx).trim().to_lowercase();
        let type_matches = self
            .connections
            .iter()
            .filter(|connection| self.match_connection_type(connection))
            .filter_map(|connection| connection.id)
            .collect::<HashSet<_>>();
        connections.retain(|connection| type_matches.contains(&connection.id));
        let matching_connection_ids = self
            .connections
            .iter()
            .filter(|connection| {
                self.match_connection_type(connection) && self.match_connection(connection, &query)
            })
            .filter_map(|connection| connection.id)
            .collect::<HashSet<_>>();
        let filter_active = !query.is_empty()
            || self.selected_filter != ConnectionFilter::All
            || !self.filtered_workspace_ids.is_empty();
        project_columns(
            ColumnProjectionInput {
                workspaces: &workspaces,
                connections: &connections,
                matching_connection_ids: &matching_connection_ids,
                group_filter: &self.filtered_workspace_ids,
                sort_order: AppSettings::global(cx).connection_sort_order,
                filter_active,
                query: &query,
            },
            &self.column_path,
        )
    }

    pub(super) fn reconcile_column_path(&mut self) {
        if self.column_path.entries().is_empty() {
            return;
        }
        let previous = self.column_path.selected_connection_id();
        let (workspaces, connections) = self.column_model_inputs();
        self.column_path.reconcile(&workspaces, &connections);
        if previous != self.column_path.selected_connection_id()
            && self.selected_connection_id == previous
        {
            self.selected_connection_id = None;
        }
    }

    pub(super) fn sync_column_path_to_selection(&mut self) {
        let (workspaces, connections) = self.column_model_inputs();
        self.column_path
            .sync_to_selection(self.selected_connection_id, &workspaces, &connections);
        self.pending_column_reveal = Some(self.column_path.entries().len());
    }

    fn column_model_inputs(&self) -> (Vec<WorkspaceNodeInput>, Vec<ConnectionNodeInput>) {
        let workspaces = self
            .workspaces
            .iter()
            .enumerate()
            .filter_map(|(position, workspace)| {
                Some(WorkspaceNodeInput {
                    id: workspace.id?,
                    parent_id: workspace.parent_id,
                    name: if cfg!(feature = "screenshot-safe") {
                        crate::screenshot_safe::workspace_name(position)
                    } else {
                        workspace.name.clone()
                    },
                    sort_order: workspace.sort_order,
                })
            })
            .collect();
        let connections = self
            .connections
            .iter()
            .filter_map(|connection| {
                let id = connection.id?;
                Some(ConnectionNodeInput {
                    id,
                    workspace_id: connection.workspace_id,
                    name: if cfg!(feature = "screenshot-safe") {
                        crate::screenshot_safe::connection_name(
                            connection.connection_type,
                            Some(id),
                        )
                    } else {
                        connection.name.clone()
                    },
                    sort_order: connection.sort_order,
                    last_used_at: connection.last_used_at,
                    updated_at: connection.updated_at,
                    created_at: connection.created_at,
                })
            })
            .collect();
        (workspaces, connections)
    }

    fn render_column_columns(
        &mut self,
        projection: &ColumnProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut columns = projection
            .columns
            .iter()
            .enumerate()
            .map(|(depth, column)| self.render_column_list(depth, column, projection.path(), cx))
            .collect::<Vec<_>>();
        if let Some(connection_id) = projection.selected_connection_id() {
            let connection = self
                .connections
                .iter()
                .find(|connection| connection.id == Some(connection_id));
            columns.push(self.render_column_preview(
                columns.len(),
                connection,
                projection.selected_group_names(),
                cx,
            ));
        }
        let column_count = columns.len();
        let pending_reveal = self.pending_column_reveal.take();
        let scroll = h_flex().items_start().size_full().min_w_0().min_h_0();
        let scroll = if let Some(target) = pending_reveal {
            let target = target.min(column_count.saturating_sub(1));
            let handle = self.column_scroll_handle.clone();
            scroll.on_children_prepainted(move |children, _, _| {
                reveal_column(&handle, &children, target);
            })
        } else {
            scroll
        };
        scroll
            .id("home-connection-columns-scroll")
            .debug_selector(|| "home-connection-columns".to_owned())
            .pb(Scrollbar::width())
            .overflow_x_scroll()
            .track_scroll(&self.column_scroll_handle)
            .children(columns)
            .child(
                Scrollbar::horizontal(&self.column_scroll_handle)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            )
            .into_any_element()
    }
}

fn reveal_column(handle: &ScrollHandle, children: &[gpui::Bounds<Pixels>], target: usize) {
    if target >= children.len() {
        return;
    }
    if target == 0 {
        handle.scroll_to_item(0);
        return;
    }
    let parent = target - 1;
    let pair_width = children[target].right() - children[parent].left();
    if pair_width <= handle.bounds().size.width {
        handle.scroll_to_top_of_item(parent);
    } else {
        handle.scroll_to_item(target);
    }
}

pub(super) fn connection_column_width() -> gpui::Rems {
    gpui::rems(CONNECTION_COLUMN_WIDTH_REMS)
}
