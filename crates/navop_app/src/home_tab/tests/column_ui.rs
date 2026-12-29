use super::column_group_rows::column_workspace_element_id;
use super::column_preview::{column_preview_element_id, safe_preview_info, safe_preview_remark};
use super::column_rows::column_connection_element_id;
use crate::home_tab::ConnectionLayout;
use one_core::settings::ConnectionManagementView;
use one_core::storage::{MongoDBParams, StoredConnection};

#[test]
fn column_layout_uses_active_persisted_conversion() {
    assert_eq!(
        ConnectionManagementView::Column,
        ConnectionManagementView::from(ConnectionLayout::Column)
    );
    assert_eq!(
        ConnectionLayout::Column,
        ConnectionLayout::from(ConnectionManagementView::Column)
    );
}

#[test]
fn toolbar_persists_column_without_obsolete_layout_or_manager_close() {
    let toolbar = include_str!("../toolbar.rs");
    let layout = toolbar.split("fn render_layout_button").nth(1).unwrap();
    assert!(layout.contains("ConnectionLayout::Column => IconName::MillerColumns"));
    assert!(layout.contains("(ConnectionLayout::Column, t!(\"Home.column_view\"))"));
    assert!(layout.contains("ConnectionManagementView::from(layout)"));
    assert!(layout.contains("settings.connection_management_view = management_view"));
    assert!(layout.contains("home.set_connection_layout(management_view, cx)"));

    let content = include_str!("../content.rs");
    let setter = content.split("fn set_connection_layout").nth(1).unwrap();
    let setter = setter
        .split("pub(crate) fn sync_sidebar_home_embedded")
        .next()
        .unwrap();
    assert!(!setter.contains("navigation_connection_manager_open = false"));
}

#[test]
fn both_app_shells_dispatch_column_before_flat_group_rendering() {
    let content = include_str!("../content.rs");
    let workspace = content.split("fn render_workspace_view").nth(1).unwrap();
    let workspace = workspace.split("fn render_content_heading").next().unwrap();
    assert!(workspace.contains("return self.render_home_column_view(window, cx)"));
    let dispatch = workspace.find("render_home_column_view").unwrap();
    assert!(dispatch < workspace.find("self.home_groups(query, cx)").unwrap());

    let navigation = content
        .split("fn render_navigation_connection_manager")
        .nth(1)
        .unwrap();
    let navigation = navigation
        .split("pub(super) fn render_navigation_connection_manager_heading")
        .next()
        .unwrap();
    assert!(navigation.contains("return self.render_navigation_column_view(window, cx)"));
    let dispatch = navigation.find("render_navigation_column_view").unwrap();
    assert!(dispatch < navigation.find("self.home_groups(&query, cx)").unwrap());
    assert!(content.contains("ConnectionLayout::Column => gpui::Empty.into_any_element()"));
}

#[test]
fn connection_single_click_and_double_click_have_one_distinct_open_path() {
    let rows = include_str!("../column_rows.rs");
    let double_click = rows.split(".on_double_click").nth(1).unwrap();
    let click = double_click.split(".on_click").nth(1).unwrap();
    let click_body = click.split(".child(").next().unwrap();
    assert!(double_click.contains("is_double_click(Some(id), Instant::now())"));
    assert!(double_click.contains("open_connection_from_quick"));
    assert!(!click_body.contains("open_connection_from_quick"));
    assert!(click_body.contains("home.column_path.select_connection(depth, id)"));
    assert_eq!(1, rows.matches("open_connection_from_quick").count());

    let preview = include_str!("../column_preview.rs");
    assert_eq!(1, preview.matches("open_connection_from_quick").count());
    assert!(!preview.contains("connection_full_info_text"));
    assert!(!preview.contains("params_for_storage"));
}

#[test]
fn element_ids_are_namespaced_by_kind_depth_and_domain_id() {
    assert_eq!(
        "home-column-2-workspace-9",
        column_workspace_element_id(2, 9)
    );
    assert_eq!(
        "home-column-2-connection-9",
        column_connection_element_id(2, 9)
    );
    assert_eq!(
        "home-column-2-preview-9",
        column_preview_element_id(2, Some(9))
    );
    assert_ne!(
        column_connection_element_id(1, 9),
        column_connection_element_id(2, 9)
    );
    assert_ne!(
        column_workspace_element_id(2, 9),
        column_connection_element_id(2, 9)
    );
    assert_ne!(
        column_preview_element_id(2, Some(9)),
        column_preview_element_id(2, None)
    );
}

#[test]
fn preview_never_exposes_credentialed_mongodb_connection_string() {
    let connection = StoredConnection::new_mongodb(
        "MongoDB".to_string(),
        MongoDBParams {
            driver_variant: Default::default(),
            connection_string: "mongodb://admin:super-secret@mongo.test:27017/app".to_string(),
            host: String::new(),
            port: None,
            database: Some("app".to_string()),
            username: Some("admin".to_string()),
            password: Some("super-secret".to_string()),
            credential_reference: None,
            auth_source: Some("admin".to_string()),
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        },
        None,
    );
    assert_eq!(
        Some("MongoDB"),
        safe_preview_info(&connection, None).as_deref()
    );
    assert!(
        !safe_preview_info(&connection, None)
            .unwrap()
            .contains("super-secret")
    );
    let mut params = connection.to_mongodb_params().unwrap();
    params.host = "mongodb://admin:super-secret@mongo.test".to_string();
    let connection = StoredConnection::new_mongodb("MongoDB".to_string(), params, None);
    assert_eq!(
        Some("MongoDB"),
        safe_preview_info(&connection, None).as_deref()
    );
}

#[test]
fn preview_remark_is_optional_and_trimmed_empty_values_are_hidden() {
    let mut connection = StoredConnection::new_mongodb(
        "MongoDB".to_string(),
        MongoDBParams {
            driver_variant: Default::default(),
            connection_string: String::new(),
            host: "mongo.test".to_string(),
            port: Some(27017),
            database: None,
            username: None,
            password: Some("never-render-me".to_string()),
            credential_reference: None,
            auth_source: None,
            replica_set: None,
            read_preference: None,
            use_srv_record: false,
            direct_connection: false,
            use_tls: false,
            connect_timeout_seconds: None,
            application_name: None,
            ssh_tunnel: None,
        },
        None,
    );
    connection.remark = Some("  ".to_string());
    assert_eq!(None, safe_preview_remark(&connection));
    connection.remark = Some("safe remark".to_string());
    if cfg!(feature = "screenshot-safe") {
        assert_eq!(None, safe_preview_remark(&connection));
    } else {
        assert_eq!(Some("safe remark"), safe_preview_remark(&connection));
    }
    assert_eq!(
        Some("mongo.test:27017"),
        safe_preview_info(&connection, None).as_deref()
    );
}

#[test]
fn column_scrolling_is_owned_by_one_horizontal_viewport_and_independent_columns() {
    let view = include_str!("../column_view.rs");
    assert!(view.contains("pending_column_reveal.take()"));
    assert!(view.contains(".on_children_prepainted("));
    assert_eq!(
        1,
        view.matches(".track_scroll(&self.column_scroll_handle)")
            .count()
    );
    assert!(view.contains(".overflow_x_scroll()"));
    assert!(view.contains("scroll_to_top_of_item(parent)"));
    assert!(view.contains("scroll_to_item(target)"));

    let rows = include_str!("../column_rows.rs");
    assert!(rows.contains(".overflow_y_scroll()"));
    let preview = include_str!("../column_preview.rs");
    assert!(preview.contains(".overflow_y_scroll()"));
}

#[test]
fn column_horizontal_scrollbar_is_visible_and_does_not_cover_rows() {
    let view = include_str!("../column_view.rs");
    assert!(view.contains("Scrollbar::horizontal(&self.column_scroll_handle)"));
    assert!(view.contains(".mode(ScrollbarMode::Always)"));
    assert!(view.contains(".pb(Scrollbar::width())"));
}

#[test]
fn column_workspace_rows_reuse_the_shared_group_context_menu() {
    let rows = include_str!("../column_group_rows.rs");
    assert!(rows.contains(".context_menu("));
    assert!(rows.contains("build_workspace_context_menu("));

    let menu = include_str!("../../persistent_connection_sidebar/workspace_context_menu.rs");
    assert!(menu.contains("append_move_to_parent_submenu"));
}

#[test]
fn column_connections_support_manual_drag_reorder_and_workspace_drop() {
    let rows = include_str!("../column_rows.rs");
    for expected in [
        ".on_drag(",
        ".drag_over::<DragConnection>",
        ".on_drop(",
        "ConnectionSortOrder::Manual",
        "reorder_connection_before(",
        "move_connection_to_workspace(",
    ] {
        assert!(
            rows.contains(expected),
            "missing column drag behavior: {expected}"
        );
    }

    let groups = include_str!("../column_group_rows.rs");
    assert!(groups.contains(".drag_over::<DragConnection>"));
    assert!(groups.contains("move_connection_to_workspace("));
}
