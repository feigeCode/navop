use super::*;
use crate::persistent_connection_sidebar::{DragConnection, build_workspace_context_menu};

pub(super) struct WorkspaceColumnRow<'a> {
    pub depth: usize,
    pub id: i64,
    pub name: &'a str,
    pub direct_count: usize,
    pub has_children: bool,
    pub selected: bool,
}

pub(super) struct UnassignedColumnRow {
    pub depth: usize,
    pub count: usize,
    pub selected: bool,
}

impl HomePage {
    pub(super) fn render_workspace_column_row(
        &self,
        input: WorkspaceColumnRow<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let depth = input.depth;
        let id = input.id;
        let home_for_menu = cx.entity();
        let drop_hover = cx.theme().list_hover;
        h_flex()
            .id(column_workspace_element_id(depth, id))
            .w_full()
            .h(one_ui::theme_geometry().tree.row_height)
            .px_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .when(!input.selected, |row| {
                row.hover(|row| row.bg(cx.theme().list_hover))
            })
            .when(input.selected, |row| row.bg(cx.theme().list_active))
            .drag_over::<DragConnection>(move |row, _, _, _| row.bg(drop_hover))
            .on_drop(cx.listener(move |home, drag: &DragConnection, _, cx| {
                home.move_connection_to_workspace(drag.connection_id, Some(id), cx);
                cx.notify();
            }))
            .on_click(cx.listener(move |home, _, _, cx| {
                home.column_path.select_workspace(depth, id);
                home.selected_connection_id = None;
                home.pending_column_reveal = Some(depth + 1);
                cx.notify();
            }))
            .context_menu(move |menu, window, cx| {
                build_workspace_context_menu(menu, &home_for_menu, id, None, window, cx)
            })
            .child(
                Icon::new(IconName::FolderOpen)
                    .with_size(one_ui::IconSize::Default)
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(input.name.to_string()),
            )
            .child(super::content::render_group_count_badge(
                input.direct_count,
                cx,
            ))
            .when(input.has_children, |row| {
                row.child(
                    Icon::new(IconName::ChevronRight)
                        .with_size(one_ui::IconSize::Small)
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_unassigned_column_row(
        &self,
        input: UnassignedColumnRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let depth = input.depth;
        h_flex()
            .id(format!("home-column-{depth}-unassigned"))
            .w_full()
            .h(one_ui::theme_geometry().tree.row_height)
            .px_2()
            .gap_2()
            .rounded(cx.theme().radius)
            .when(!input.selected, |row| {
                row.hover(|row| row.bg(cx.theme().list_hover))
            })
            .when(input.selected, |row| row.bg(cx.theme().list_active))
            .on_click(cx.listener(move |home, _, _, cx| {
                home.column_path.select_unassigned(depth);
                home.selected_connection_id = None;
                home.pending_column_reveal = Some(depth + 1);
                cx.notify();
            }))
            .child(
                Icon::new(IconName::Inbox)
                    .with_size(one_ui::IconSize::Default)
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(t!("Home.unassigned_workspace").to_string()),
            )
            .child(super::content::render_group_count_badge(input.count, cx))
            .child(
                Icon::new(IconName::ChevronRight)
                    .with_size(one_ui::IconSize::Small)
                    .text_color(cx.theme().muted_foreground),
            )
            .into_any_element()
    }
}

pub(crate) fn column_workspace_element_id(depth: usize, id: i64) -> String {
    format!("home-column-{depth}-workspace-{id}")
}
