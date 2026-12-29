use super::*;

const PREVIEW_COLUMN_WIDTH_REMS: f32 = 20.0;

impl HomePage {
    pub(super) fn render_column_preview(
        &self,
        depth: usize,
        connection: Option<&StoredConnection>,
        group_names: Vec<Option<String>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let connection_id = connection.and_then(|connection| connection.id);
        let mut panel = v_flex()
            .id(column_preview_element_id(depth, connection_id))
            .debug_selector(|| "home-column-preview".to_owned())
            .w(gpui::rems(PREVIEW_COLUMN_WIDTH_REMS))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .gap_4()
            .p_4()
            .overflow_y_scroll()
            .bg(cx.theme().background)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Home.column_preview_title").to_string()),
            );
        let Some(connection) = connection else {
            return panel
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("Home.column_preview_empty").to_string()),
                )
                .into_any_element();
        };

        let display_name = connection_display_name(connection);
        let name_tooltip = display_name.clone();
        let team_badge =
            connection_team_badge(connection.team_id.as_deref(), self.team_permissions.teams());
        let mut heading = h_flex().w_full().min_w_0().gap_3().child(
            div().size_10().flex_shrink_0().child(self.connection_icon(
                connection,
                ConnectionVisualSize::Card,
                cx,
            )),
        );
        heading = heading.child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .id("home-column-preview-name")
                        .truncate()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .tooltip(move |window, cx| {
                            Tooltip::new(name_tooltip.clone()).build(window, cx)
                        })
                        .child(display_name),
                )
                .when_some(team_badge, |row, badge| {
                    row.child(render_team_badge(
                        "home-column-preview-team",
                        connection,
                        badge,
                        cx,
                    ))
                }),
        );
        panel = panel.child(heading);
        let catalog = extension_runtime::global_catalog(cx);
        if let Some(info) = safe_preview_info(connection, catalog.as_deref()) {
            let info_tooltip = info.clone();
            panel = panel.child(
                div()
                    .id("home-column-preview-info")
                    .w_full()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .tooltip(move |window, cx| Tooltip::new(info_tooltip.clone()).build(window, cx))
                    .child(info),
            );
        }
        if !group_names.is_empty() {
            let path = group_names
                .into_iter()
                .map(|name| name.unwrap_or_else(|| t!("Home.unassigned_workspace").to_string()))
                .collect::<Vec<_>>()
                .join(" / ");
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(path),
            );
        }
        if let Some(remark) = safe_preview_remark(connection) {
            panel = panel.child(div().text_sm().child(remark.to_string()));
        }
        let open_connection = connection.to_owned();
        panel
            .child(
                Button::new(column_preview_element_id(depth, connection_id) + "-open")
                    .outline()
                    .icon(Icon::new(IconName::ArrowRight))
                    .label(t!("Home.open_connection").to_string())
                    .on_click(cx.listener(move |home, _, window, cx| {
                        home.open_connection_from_quick(&open_connection, window, cx);
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Home.column_open_hint").to_string()),
            )
            .into_any_element()
    }
}

pub(crate) fn safe_preview_info(
    connection: &StoredConnection,
    catalog: Option<&extension_runtime::ExtensionRuntimeCatalog>,
) -> Option<String> {
    if cfg!(feature = "screenshot-safe") {
        return card_connection_info(connection, catalog);
    }
    if connection.connection_type == ConnectionType::MongoDB {
        let params = connection.to_mongodb_params().ok()?;
        return Some(
            if params.host.is_empty() || params.host.contains("://") || params.host.contains('@') {
                // connection_string 可能包含 mongodb://user:password@host，预览不展示该字段。
                "MongoDB".to_string()
            } else if let Some(port) = params.port {
                format!("{}:{port}", params.host)
            } else {
                params.host
            },
        );
    }
    card_connection_info(connection, catalog)
}

pub(crate) fn safe_preview_remark(connection: &StoredConnection) -> Option<&str> {
    if cfg!(feature = "screenshot-safe") {
        return None;
    }
    connection
        .remark
        .as_deref()
        .filter(|remark| !remark.trim().is_empty())
}

pub(crate) fn column_preview_element_id(depth: usize, connection_id: Option<i64>) -> String {
    format!("home-column-{depth}-preview-{}", connection_id.unwrap_or(0))
}
