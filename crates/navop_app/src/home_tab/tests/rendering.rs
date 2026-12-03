use super::*;

#[test]
fn open_local_terminal_shortcut_defaults_are_conflict_free() {
    assert_eq!("cmd-alt-t", OPEN_LOCAL_TERMINAL_SHORTCUT_MACOS);
    assert_eq!("alt-t", OPEN_LOCAL_TERMINAL_SHORTCUT_OTHER);
    assert_ne!("ctrl-alt-t", OPEN_LOCAL_TERMINAL_SHORTCUT_OTHER);
}

#[test]
fn local_terminal_launcher_is_visible_in_home_toolbar() {
    let toolbar = include_str!("../toolbar.rs");
    let launcher = include_str!("../local_terminal.rs");

    assert!(toolbar.contains("local_terminal_button_element(window, cx)"));
    assert!(launcher.contains("DropdownButton::new(\"local-terminal-dropdown\")"));
    assert!(launcher.contains("IconName::SquareTerminal)"));
    assert!(launcher.contains(".mono()"));
    assert!(launcher.contains("launch_target_is_default"));
    assert!(launcher.contains("LocalTerminalLaunchTarget::Custom"));
}

#[test]
fn home_toolbar_exports_a_connection_bundle() {
    let toolbar = include_str!("../toolbar.rs");
    assert!(toolbar.contains("Home.export_connections"));
    assert!(toolbar.contains("Home.export_connections_password_title"));
    assert!(toolbar.contains("app_kit::import::export_bundle(cx, &password)"));
    assert!(toolbar.contains(".masked(true)"));
    assert!(toolbar.contains("save_export_bundle"));
    assert!(toolbar.contains("prompt_for_paths(PathPromptOptions"));
    assert!(toolbar.contains("navop-connections-"));
}

#[test]
fn home_toolbar_imports_connection_bundles_in_every_product() {
    let toolbar = include_str!("../toolbar.rs");
    assert!(toolbar.contains("Home.import_connections"));
    assert!(toolbar.contains("app_kit::import::open_import_dialog(window, cx)"));
    assert!(!toolbar.contains("crate::product::is_full_product()"));
}

#[test]
fn connection_team_badge_uses_cached_team_name() {
    let teams = vec![TeamOption {
        id: "team-1".to_string(),
        name: "Platform".to_string(),
        key_status: one_core::cloud_sync::TeamKeyCacheStatus::Cached,
        key_version: 1,
        key_verification: None,
        last_verified_at: None,
        role: Some("member".to_string()),
        membership_state: one_core::storage::TeamMembershipState::Active,
    }];

    assert_eq!(
        Some("Platform".to_string()),
        connection_team_badge(Some("team-1"), &teams).map(|badge| badge.name)
    );
    assert!(connection_team_badge(Some("missing"), &teams).is_none());
    assert!(connection_team_badge(None, &teams).is_none());
}

#[test]
fn list_and_card_layouts_render_cached_team_badges() {
    let list_item = include_str!("../connection_list.rs");
    let card = include_str!("../connection_card.rs");
    let card_content = include_str!("../connection_card_content.rs");
    let sidebar_rows = include_str!("../../persistent_connection_sidebar/rows.rs");
    let row_parts = include_str!("../../persistent_connection_sidebar/row_parts.rs");

    assert!(list_item.contains("connection_team_badge"));
    assert!(list_item.contains("render_team_badge"));
    assert!(card.contains("connection_team_badge"));
    // 卡片团队在名称行内渲染，与连接名同基线对齐
    assert!(card_content.contains("render_team_badge"));
    assert!(sidebar_rows.contains("connection_team_indicator"));
    // 常驻侧栏团队标识与主页卡片徽标同一中性样式（muted 底），且不带
    // 独立 hitbox（独立元素会截获行 hover）。
    assert!(row_parts.contains("cx.theme().muted"));
    assert!(!row_parts.contains("persistent-team-"));
    assert!(!row_parts.contains("cx.theme().primary"));
}

#[test]
fn connection_hover_actions_have_stable_ids() {
    let list_actions = include_str!("../connection_list_actions.rs");
    let card_actions = include_str!("../connection_card_actions.rs");

    assert!(list_actions.contains("conn-list-actions-{}"));
    assert!(card_actions.contains("{card_id}-actions"));
}

#[test]
fn connection_hover_actions_do_not_duplicate_connections() {
    let list_actions = include_str!("../connection_list_actions.rs");
    let card_actions = include_str!("../connection_card_actions.rs");

    for source in [list_actions, card_actions] {
        assert!(!source.contains("duplicate_connection"));
        assert!(!source.contains("Home.duplicate_connection"));
        assert!(!source.contains("IconName::Copy"));
    }
}

#[test]
fn connection_identity_and_hover_icons_share_a_consistent_scale() {
    let visuals = include_str!("../../connection_visuals.rs");
    let card_content = include_str!("../connection_card_content.rs");
    let list_item = include_str!("../connection_list.rs");
    let list_actions = include_str!("../connection_list_actions.rs");
    let card_actions = include_str!("../connection_card_actions.rs");

    assert!(visuals.contains("Self::Card => IconSize::Large"));
    for source in [card_content, list_item] {
        assert!(source.contains(".bg(cx.theme().muted)"));
        assert!(source.contains(".rounded(px(8.0))"));
    }
    // 图标槽只保留底色，外层卡片/列表才承载边界。
    assert!(!card_content.contains(".border_1()"));
    for source in [list_actions, card_actions] {
        assert!(source.contains(".with_size(IconSize::Small)"));
        assert!(source.contains(".mono()"));
    }
}

#[test]
fn home_redesign_layout_contracts() {
    let content = include_str!("../content.rs");
    let card = include_str!("../connection_card.rs");

    // 统一网格：卡片固定共享列宽，不再按组 grow/basis 自适应拉宽
    assert!(content.contains(".w(card_width)"));
    assert!(!content.contains("flex_grow_1()"));
    assert!(!content.contains("flex_basis"));
    // 共享几何由内容区统一计算一次
    assert!(content.contains("grid::card_grid_metrics"));
    // 最近区与普通区分组使用命名空间 ID，同一连接重复展示不冲突
    assert!(card.contains("conn-card-recent"));
    assert!(card.contains("conn-card\""));
    // 卡片不使用常驻或悬停阴影
    assert!(!card.contains("shadow_md"));
    assert!(!card.contains("shadow_sm"));
    // 最近区使用历史语义图标而非收藏星标，逐项「最近」角标已删除
    assert!(content.contains("NAVOP_HISTORY_ICON"));
    assert!(!content.contains("IconName::StarFill"));
    assert!(!card.contains("recent_badge"));
}

#[test]
fn group_expand_commands_live_in_a_menu() {
    let content = include_str!("../content.rs");
    // 展开全部/折叠全部归入「分组」菜单，不再各占一个标题栏按钮（redesign §4.3）
    assert!(content.contains("home-group-menu"));
    assert!(!content.contains("Button::new(\"home-expand-all\")"));
    assert!(!content.contains("Button::new(\"home-collapse-all\")"));
}

#[test]
fn home_sidebar_refinement_contracts() {
    let nav = include_str!("../sidebar_navigation.rs");
    let sidebar = include_str!("../sidebar.rs");
    let card = include_str!("../connection_card.rs");
    let account = include_str!("../account_menu.rs");
    let applications = include_str!("../../navigation_applications.rs");

    // 导航行本地 helper：hover 与选中分离，selected+hover 不被普通 hover 覆盖
    assert!(nav.contains("fn home_nav_row"));
    assert!(nav.contains("hover_bg"));
    assert!(nav.contains("active_bg"));
    assert!(nav.contains(".focus_visible("));
    assert!(nav.contains(".on_key_down("));
    assert!(nav.contains("GlobalHomePage"));
    assert!(nav.contains("home_tab_id"));
    assert!(nav.contains("window.defer(cx, move |window, cx|"));
    assert!(!nav.contains(".pinned_tabs()"));
    assert!(nav.contains("render_settings_entry("));
    assert!(nav.contains("active_key == Some(\"Settings\")"));
    assert!(!nav.contains(".active_content_snapshot()"));
    assert!(!nav.contains("SidebarMenuItem::new"));
    // 功能图标统一线性单色；Home 用自有线稿资源；会话日志用 SquareTerminal 线性资源
    assert!(nav.contains("NAVOP_HOME_LINE_ICON"));
    assert!(nav.contains(".mono()"));
    assert!(applications.contains("IconName::SquareTerminal"));
    assert!(!applications.contains("IconName::Terminal,"));
    // 应用导航跟随统一外壳调色板，不自行叠加右边线。
    assert!(sidebar.contains("chrome_palette.rail"));
    assert!(sidebar.contains("chrome_palette.menu"));
    assert!(!sidebar.contains("border_r_1()"));
    assert!(!sidebar.contains("sidebar_border"));
    assert!(!sidebar.contains("cx.theme().border"));
    // 卡片：非选中 hover 才生效，selected+hover 保留选中组合
    assert!(card.contains(".when(!is_selected, |this|"));
    assert!(!card.contains("hover_border"));
    // 账户 fallback 中性化：不用 Avatar hash 自动色
    assert!(account.contains("neutral_avatar_for_url"));
    assert!(account.contains("IconName::User"));
    assert!(account.contains("IconSize::Default"));
    assert!(account.contains(".bg(gpui::transparent_black().opacity(0.025))"));
    assert!(account.contains(".px_2()"));
    assert!(account.contains("None => Icon::new(IconName::User)"));
    assert!(!account.contains("Avatar::new()\n                .name("));
}

#[test]
fn home_blocking_work_is_dispatched_off_the_gpui_foreground() {
    let data = include_str!("../data.rs");
    let cloud_sync = include_str!("../cloud_sync.rs");

    assert!(data.contains("cx.background_spawn"));
    assert!(cloud_sync.contains("Tokio::spawn"));
    assert!(!cloud_sync.contains("self.log_sync_decrypt_health"));
}

#[test]
fn connection_render_uses_cached_team_permissions() {
    let list_item = include_str!("../connection_list.rs");
    let card = include_str!("../connection_card.rs");

    assert!(list_item.contains("team_permissions"));
    assert!(list_item.contains("can_edit_connection"));
    assert!(card.contains("team_permissions"));
    assert!(card.contains("can_edit_connection"));
    assert!(!list_item.contains("can_edit_connection(&conn, cx)"));
    assert!(!card.contains("can_edit_connection(&conn, cx)"));
}

#[test]
fn team_entry_uses_team_feature_gate() {
    assert!(
        include_str!("../account_menu.rs")
            .contains("is_feature_enabled(Feature::TeamManagement, cx)")
    );
}

#[test]
fn account_menu_groups_sync_keys_and_authentication() {
    let account = include_str!("../account_menu.rs");
    for key in [
        "Encryption.personal_key",
        "Home.unlock_state_unlocked",
        "Home.unlock_state_locked",
        "TeamManagement.title",
        "Auth.logout",
        "Auth.login",
    ] {
        assert!(account.contains(key));
    }
    assert!(account.contains("Anchor::TopLeft"));
}

#[test]
fn home_shortcuts_are_attached_to_their_actions() {
    let toolbar = include_str!("../toolbar.rs");
    let shortcuts = include_str!("../home_shortcuts.rs");
    assert!(toolbar.contains("new_connection_tooltip(cx)"));
    assert!(include_str!("../local_terminal.rs").contains("home_shortcuts::terminal_tooltip(cx)"));
    assert!(shortcuts.contains("shortcuts_for(cx, action, &[fallback])"));
}

#[test]
fn sidebar_search_aligns_with_home_toolbar_height() {
    let tree = include_str!("../../persistent_connection_sidebar/tree.rs");
    assert!(tree.contains("fn render_tree_search"));
    // 全局导航布局搜索区高 44px 与 Home toolbar 底边对齐；常驻侧栏 40px。
    assert!(tree.contains("let search_height = if self.home_navigation_layout {"));
    assert!(tree.contains("px(44.0)"));
    assert!(tree.contains("px(40.0)"));
}

#[test]
fn home_batch_mode_is_shared_across_card_list_and_tree_layouts() {
    let home = include_str!("../../home_tab.rs");
    let toolbar = include_str!("../toolbar.rs");
    let batch_bar = include_str!("../batch_bar.rs");
    let home_layout = include_str!("../home_layout.rs");
    let card = include_str!("../connection_card.rs");
    let list = include_str!("../connection_list.rs");
    let selection = include_str!("../connection_selection.rs");

    // 选择状态由 HomePage 持有，三布局共享；Tree 布局不再重复渲染主页批量条
    assert!(home.contains("connection_selection"));
    assert!(selection.contains("fn set_batch_mode"));
    assert!(toolbar.contains("home-batch-toggle"));
    assert!(toolbar.contains("IconName::ListChecks"));
    assert!(home_layout.contains("render_batch_bar"));
    assert!(home_layout.contains("ConnectionLayout::Tree"));
    // 卡片与列表在批量模式下渲染勾选框并按修饰键做范围/多选；
    // 最近区为不参与批量的快捷入口（同一连接可能在此与分组同时出现）
    for source in [card, list] {
        assert!(source.contains("connection_selection_checkbox"));
        assert!(source.contains("ConnectionSelectionMode::Range"));
        assert!(source.contains("ConnectionSelectionMode::Toggle"));
        assert!(source.contains("self.batch_mode_active() && !recent"));
    }
    // 批量条提供全选可见/移动/删除/退出
    assert!(batch_bar.contains("home-select-visible-connections"));
    assert!(batch_bar.contains("home-move-selected-connections"));
    assert!(batch_bar.contains("home-delete-selected-connections"));
    assert!(batch_bar.contains("home-exit-batch-connections"));
}

#[test]
fn embedded_tree_reuses_home_search_and_filter_without_own_search_box() {
    let tree = include_str!("../../persistent_connection_sidebar/tree.rs");
    let implementation = tree.split("#[cfg(test)]").next().unwrap();

    // 树内搜索框与树头部都仅在非嵌入（停靠/浮动）时渲染
    for marker in [
        "tree.child(self.render_tree_search(palette, cx))",
        "tree.child(self.render_tree_header(palette, cx))",
    ] {
        let render_at = implementation.find(marker).expect("渲染点存在");
        let mut window_start = render_at.saturating_sub(160);
        while !implementation.is_char_boundary(window_start) {
            window_start -= 1;
        }
        assert!(
            implementation[window_start..render_at].contains("!self.home_embedded"),
            "{marker} 应由 !home_embedded 门控"
        );
    }
    // 嵌入时搜索词与类型筛选直接来自主页工具栏
    assert!(implementation.contains("home.search_query.read(cx)"));
    assert!(implementation.contains("home.selected_filter"));
}

#[test]
fn home_toolbar_uses_a_continuous_secondary_action_strip() {
    let toolbar = include_str!("../toolbar.rs");

    // 搜索框之后只有一条连续工具带，不再给筛选和视图各套一个输入框式外框。
    assert_eq!(
        toolbar
            .matches(".bg(cx.theme().input_background())")
            .count(),
        1
    );
    assert_eq!(toolbar.matches(".bg(cx.theme().muted)").count(), 0);
    assert!(toolbar.contains("render_sort_button(cx)"));
    assert!(toolbar.contains("render_layout_button(cx)"));
    assert!(toolbar.contains("render_batch_toggle(cx)"));
    // 类型筛选已平铺到「连接」标题行，工具栏不再保留下拉入口。
    assert!(!toolbar.contains("render_home_type_filter"));
    assert!(!toolbar.contains("build_filter_menu"));
}

#[test]
fn home_heading_hosts_the_horizontal_type_filter_bar() {
    let content = include_str!("../content.rs");
    let bar = include_str!("../connection_type_filter_bar.rs");
    let toolbar = include_str!("../toolbar.rs");

    // 平铺筛选条挂在「连接」标题右侧，Tree 布局也提供同一标题行；
    // 全局导航连接管理页的标题行同样复用筛选条（工具栏入口已移除）。
    assert!(
        content
            .matches("render_connection_type_filter_bar(window, cx)")
            .count()
            >= 2
    );
    assert!(content.contains("render_tree_content_heading"));
    assert!(content.contains("render_navigation_search_heading"));
    assert!(!toolbar.contains("render_home_type_filter"));
    // 筛选项来自共享清单（All + 内置类型 + 扩展贡献），保留图标与单色线稿风格。
    assert!(bar.contains("filter_targets"));
    assert!(bar.contains("ConnectionFilter::Builtin"));
    assert!(bar.contains("ConnectionFilter::Extension"));
    assert!(bar.contains("connection_type_navigation_icon"));
    assert!(bar.contains("IconName::Apps"));
    // 可见数量按容器实测宽度动态计算，溢出项只出现在「更多」菜单。
    assert!(bar.contains("on_prepaint"));
    assert!(bar.contains("on_children_prepainted"));
    assert!(bar.contains("resolve_visible_count"));
    assert!(bar.contains("home-type-filter-more"));
    // chip 使用低强调小圆角；选中态与侧栏一致，不抢占品牌蓝焦点。
    assert!(bar.contains(".rounded_md()"));
    assert!(bar.contains(".ghost()"));
    assert!(!bar.contains(".outline()"));
    assert!(!bar.contains(".primary()"));
    assert!(bar.contains("cx.theme().sidebar_accent"));
}

#[test]
fn home_toolbar_uses_monochrome_icons_and_visual_separators() {
    let toolbar = include_str!("../toolbar.rs");
    let workspace_filter = include_str!("../workspace_filter.rs");
    let local_terminal = include_str!("../local_terminal.rs");

    assert!(!toolbar.contains("toolbar_separator(cx)"));
    assert!(!toolbar.contains("ToolbarGroupExt"));
    assert!(toolbar.contains("Icon::new(IconName::Refresh)"));
    assert!(toolbar.contains("IconButton::new(\n            \"layout-toggle\""));
    assert!(toolbar.contains("Icon::new(IconName::ListChecks)"));
    assert!(workspace_filter.contains("Icon::new(IconName::Filter)"));
    assert!(local_terminal.contains("IconName::SquareTerminal)"));
    assert!(!local_terminal.contains("SquareTerminalColor"));
}

#[test]
fn new_connection_uses_a_quiet_outline_action() {
    let toolbar = include_str!("../toolbar.rs");
    let new_connection = toolbar
        .split("Button::new(\"new-connect-button\")")
        .nth(1)
        .expect("new connection button exists")
        .split(".when(window.bounds()")
        .next()
        .expect("new connection button has a responsive label");

    assert!(new_connection.contains(".outline()"));
    assert!(!new_connection.contains(".primary()"));
}

#[test]
fn home_search_does_not_impose_a_wide_desktop_minimum() {
    let toolbar = include_str!("../toolbar.rs");

    assert!(toolbar.contains(".flex_1()"));
    assert!(!toolbar.contains("search.min_w(gpui::rems(46.0))"));
    assert!(toolbar.contains(".min_w(gpui::rems(4.0))"));
}

#[test]
fn home_layout_switcher_uses_a_plain_icon_button() {
    let toolbar = include_str!("../toolbar.rs");
    let layout_switcher = toolbar
        .split("fn render_layout_button")
        .nth(1)
        .expect("layout switcher exists")
        .split("fn render_batch_toggle")
        .next()
        .expect("layout switcher has an end marker");

    assert!(layout_switcher.contains("IconButton::new"));
    assert!(layout_switcher.contains("dropdown_menu_with_anchor"));
    assert!(!layout_switcher.contains("dropdown_caret"));
    assert!(!layout_switcher.contains(".min_w(px(52.0))"));
}

#[test]
fn workspace_filter_exposes_its_active_state() {
    let workspace_filter = include_str!("../workspace_filter.rs");

    assert!(workspace_filter.contains(".selected(!self.filtered_workspace_ids.is_empty())"));
}

#[test]
fn global_navigation_home_prioritizes_work_and_separates_connection_management() {
    let settings = include_str!("../../../../../crates/core/src/settings.rs");
    let home = include_str!("../home_layout.rs");
    let content = include_str!("../content.rs");
    let tree = include_str!("../../persistent_connection_sidebar/tree.rs");
    let app = include_str!("../../navop_app.rs");

    assert!(settings.contains("Navigation"));
    assert!(home.contains("render_navigation_content"));
    assert!(app.contains("plan_mount_with_navigation_width("));
    assert!(app.contains("render_global_navigation"));
    assert!(content.contains("render_navigation_home_content"));
    assert!(content.contains("render_active_session_list"));
    assert!(content.contains("render_compact_recent_connections"));
    assert!(content.contains("render_navigation_connection_manager"));
    assert!(content.contains("self.navigation_connection_manager_open"));
    let navigation_home = content
        .split("fn render_navigation_home_content")
        .nth(1)
        .expect("navigation home exists")
        .split("fn visible_navigation_sessions")
        .next()
        .expect("navigation home has an end marker");
    assert!(!navigation_home.contains("render_application_workbench"));
    assert!(!navigation_home.contains("render_navigation_status_panel"));
    assert!(tree.contains("self.home_navigation_layout"));
}

#[test]
fn feedback_preserves_native_home_and_settings_sidebars() {
    let home = include_str!("../home_layout.rs");
    let app = include_str!("../../navop_app.rs");
    let sidebar = include_str!("../sidebar.rs");
    assert!(!home.contains("render_sidebar_for_active("));
    assert!(app.contains("render_sidebar_for_active(active_key, window, cx)"));
    let render = app.split("impl Render for NavopApp {").nth(1).unwrap();
    assert!(
        render.contains("|| active_key == Some(\"Home\")"),
        "B 的应用菜单只在主页显示，A 保留跨页图标导航"
    );
    assert!(app.contains("settings.set_external_categories(false)"));
    assert!(app.contains(".id(\"application-tab-bar\")"));
    assert!(
        app.contains("gpui_component::v_flex()\n            .size_full()\n            .relative()"),
        "贯通 Tab 槽位必须由纵向根布局分配真实高度，不能靠裸绝对定位子元素撑开"
    );
    assert!(app.contains("workspace.top(one_ui::theme_geometry().layout.tab_bar)"));
    assert!(
        app.contains(".children(full_width_tab_bar)"),
        "主页导航模式必须把完整 Tab 栏挂到外壳顶部"
    );
    assert!(app.contains("layout == AppLayout::HomeNavigation || global_navigation.is_none()"));
    assert!(!sidebar.contains("macos-navigation-traffic-light-inset"));
    assert!(!sidebar.contains(".mt(one_ui::theme_geometry().layout.tab_bar)"));
    assert!(app.contains(
        "MountVisibility::Visible | MountVisibility::Collapsed | MountVisibility::Overlay"
    ));
    assert!(!app.contains("let has_resource = plan.width.is_some()"));
    assert!(app.contains("home.read(cx).navigation_connection_manager_open"));
    assert!(app.contains(".when(layout == AppLayout::HomeNavigation, |menu| menu.h_full())"));
    assert!(app.contains(".when_some(home_menu, |host, menu| host.child(menu))"));
    let resource_mount = include_str!("../../resource_mount.rs");
    assert!(
        resource_mount
            .contains("ResourceKind::Connections => active.is_ssh_workspace && !active.is_local")
    );
    assert!(app.contains("if plan.width.is_some() {"));
    assert!(app.contains("tabs.set_tab_bar_bg_color(chrome_palette.tab_bar, cx)"));
    assert!(app.contains("tabs.set_active_tab_bg_color(chrome_palette.content, cx)"));
    assert!(app.contains("macos-navigation-traffic-light-inset"));
    assert!(
        !app.contains("home-navigation-traffic-light-inset"),
        "主页布局的 Tab 栏已经贯通顶部并自带红绿灯避让区，侧栏里再留一层 title_bar 高度只是空白"
    );
    assert!(app.contains("chrome_palette.rail"));
    assert!(app.contains("chrome_palette.menu"));
    assert!(sidebar.contains("chrome_palette.rail"));
    assert!(sidebar.contains("chrome_palette.menu"));
    let sidebar = include_str!("../sidebar.rs");
    let implementation = sidebar.split("impl HomePage {").nth(1).unwrap();
    assert!(implementation.starts_with("\n    /// 首页导航侧栏"));
    assert!(implementation.contains("v_flex()"));
    assert!(implementation.contains(".h_full()"));
    assert!(!sidebar.contains("h_flex()\n            .h_full()"));
    let content = include_str!("../content.rs");
    assert_eq!(
        content.matches("crate::navop_app::GlobalNavopApp").count(),
        2
    );
    let toolbar = include_str!("../toolbar.rs");
    assert!(toolbar.contains("self.search_placeholder != placeholder"));
}

#[test]
fn recent_section_does_not_participate_in_search() {
    let content = include_str!("../content.rs");
    // 有搜索词时最近区整体隐藏，同一连接只出现在下方分组中
    assert!(content.contains("最近区不参与搜索"));
    // 分组内容区:有搜索词时最近区直接清空。
    assert!(content.contains("let recent = if query.is_empty() {"));
    // 导航主页：紧凑最近区只在无搜索词时渲染，且始终按空搜索词取值。
    let navigation = content
        .split("fn render_navigation_home_content")
        .nth(1)
        .expect("navigation home content exists");
    assert!(
        navigation.contains("recent_connections(&self.connections, &self.selected_filter, \"\",")
    );
    assert!(navigation.contains("if !query.is_empty()"));
}

#[test]
fn recent_group_respects_home_show_recent_connections_setting() {
    let settings = include_str!("../../../../../crates/core/src/settings.rs");
    let content = include_str!("../content.rs");
    let display_group = include_str!("../../settings/connection_display_settings.rs");

    // 设置字段默认开启,旧配置缺省字段时回退开启(向后兼容)。
    assert!(settings.contains("home_show_recent_connections"));
    assert!(settings.contains(r#"#[serde(default = "default_true")]"#));

    // 分组内容区与导航主页两处最近连接渲染都被设置短路。
    assert!(
        content.contains(
            "if !recent.is_empty() && AppSettings::global(cx).home_show_recent_connections"
        )
    );
    let navigation = content
        .split("fn render_navigation_home_content")
        .nth(1)
        .expect("navigation home content exists");
    assert!(navigation.contains("home_show_recent_connections"));

    // 设置页提供「连接显示」分组的开关,修改后立即持久化。
    assert!(display_group.contains("home_show_recent_connections"));
    assert!(display_group.contains("update_and_save"));
}

#[test]
fn persistent_sidebar_supports_connection_group_drag_and_drop() {
    let rows = include_str!("../../persistent_connection_sidebar/rows.rs");
    let grouping = include_str!("../connection_grouping.rs");

    assert!(rows.contains(".on_drag("));
    assert!(rows.contains(".drag_over::<DragConnection>"));
    assert!(rows.contains("move_connection_to_workspace"));
    assert!(rows.contains("home.reorder_connection_before("));
    assert!(rows.contains("ConnectionSortOrder::Manual"));
    assert!(rows.contains("Some(id)"));
    assert!(grouping.contains("repo.update_workspace("));
    assert!(grouping.contains("repo.update_sort_orders("));
    assert!(grouping.contains("ConnectionDataEvent::ConnectionUpdated"));
}

#[test]
fn persistent_sidebar_groups_expose_a_rename_interaction() {
    let rows = include_str!("../../persistent_connection_sidebar/rows.rs");
    let row_parts = include_str!("../../persistent_connection_sidebar/row_parts.rs");

    assert!(row_parts.contains("Workspace.rename"));
    assert!(rows.contains(".on_double_click("));
    assert!(rows.contains("show_workspace_dialog"));
}

#[test]
fn both_settings_entries_use_the_existing_tab_opener() {
    assert!(include_str!("../sidebar_navigation.rs").contains("home.add_settings_tab(window, cx)"));
    assert!(include_str!("../../navop_app.rs").contains("home.add_settings_tab(window, cx)"));
}

#[test]
fn ai_provider_entry_opens_the_llm_providers_settings_page() {
    let home_tabs = include_str!("../../home/home_tabs.rs");
    assert!(home_tabs.contains("fn add_llm_providers_settings_tab"));
    assert!(home_tabs.contains("SettingsPanel::new_llm_providers(win, cx)"));
    assert!(home_tabs.contains("TabItem::new(\"settings-llm-providers\", \"home\", settings)"));

    let app = include_str!("../../navop_app.rs");
    assert!(app.contains("ai_chat_view::OpenLlmProviderSettings"));
    assert!(app.contains("hp.add_llm_providers_settings_tab(window, cx)"));
}

#[test]
fn team_tab_has_feature_guard() {
    let source = include_str!("../../home/home_tabs.rs");
    let entry = source
        .split("pub(crate) fn add_team_tab(")
        .nth(1)
        .expect("team tab entry exists")
        .split("pub(crate) fn add_extensions_tab(")
        .next()
        .expect("team tab entry has an end marker");

    // 团队入口仍受 TeamManagement 特性开关控制，且必须落到原生 tab 而不是浏览器。
    assert!(entry.contains("is_feature_enabled(Feature::TeamManagement, cx)"));
    assert!(entry.contains("TabItem::new(\"team\", \"home\", team_tab)"));
    assert!(!entry.contains("open_url"));
}

#[test]
fn home_render_uses_cached_external_driver_registry() {
    let home = include_str!("../../home_tab.rs");
    let icon = include_str!("../connection_icon.rs");
    let visuals = include_str!("../../connection_visuals.rs");
    let list_item = include_str!("../connection_list.rs");
    let card = include_str!("../connection_card_content.rs");
    let quick_open = include_str!("../../home/home_connection_quick_open.rs");

    assert!(!home.contains("external_driver_registry: IpcDriverRegistry"));
    assert!(icon.contains("stored_connection_icon_with_catalog"));
    assert!(icon.contains("extension_catalog_from_cx"));
    assert!(visuals.contains("external_driver_icon_for_config"));
    assert!(visuals.contains("extension_connection_icon"));
    assert!(list_item.contains("connection_icon"));
    assert!(card.contains("connection_icon"));
    assert!(quick_open.contains("stored_connection_icon_with_catalog"));
    assert!(!quick_open.contains("external_driver_registry: IpcDriverRegistry"));
    assert!(!icon.contains("IpcDriverRegistry::load_default()"));
    assert!(!quick_open.contains("IpcDriverRegistry::load_default()"));
}

/// 分组过滤只能筛分组，不能把「未分组」桶一起筛掉。
///
/// 否则在过滤状态下新建的连接（没有分组）会从首页列表里凭空消失，而侧栏还在显示它；
/// 这条用例守住 `home_groups` 里「未分组桶无条件参与渲染」的接线。
#[test]
fn home_groups_keep_the_unassigned_bucket_under_a_workspace_filter() {
    let content = include_str!("../content.rs");
    let production = content.split("#[cfg(test)]").next().expect("production");

    assert!(
        production.contains("connection_bucket("),
        "连接落桶必须走 connection_bucket，才能把孤儿连接兜回未分组"
    );
    let home_groups = production
        .split("fn home_groups_with(")
        .nth(1)
        .and_then(|rest| rest.split("\n    fn ").next())
        .expect("home_groups_with 实现");
    assert_eq!(
        1,
        home_groups
            .matches("workspace_passes_group_filter(")
            .count(),
        "只剩「哪些分组参与渲染」这一处过滤；未分组桶不能再被过滤条件包住"
    );
    assert!(
        !home_groups.contains("filtered_workspace_ids.is_empty()"),
        "渲染哪一组由 workspace_passes_group_filter 统一判定，别再内联一份过滤条件"
    );
}

/// 空分组必须留在首页（#588）。
///
/// 用户新建分组后，首页要立刻出现这个分组，否则会误判「创建分组没生效」；只有「未分组」
/// 桶在没有连接时不占位，处于筛选状态时空分组也整体让位。
#[test]
fn home_groups_keep_empty_named_workspaces_visible() {
    use super::super::content::keep_group_row;

    assert!(
        keep_group_row(Some(7), false, false),
        "未筛选时空分组必须渲染"
    );
    assert!(
        !keep_group_row(None, false, false),
        "空「未分组」桶不该占位"
    );
    assert!(
        !keep_group_row(Some(7), false, true),
        "筛选状态下空分组让位，避免刷出一屏 0 结果的分组标题"
    );
    assert!(
        keep_group_row(Some(7), true, true),
        "有连接的分组不因筛选被隐藏"
    );

    let content = include_str!("../content.rs");
    let home_groups = content
        .split("fn home_groups_with(")
        .nth(1)
        .and_then(|rest| rest.split("\n    fn ").next())
        .expect("home_groups_with 实现");
    assert!(
        home_groups.contains("keep_group_row("),
        "home_groups 必须用 keep_group_row 判定分组可见性，否则空分组又会被丢掉"
    );
}

/// 从分组卡片进连接管理、再按返回回到首屏，概览不能只剩被点的那一组。
///
/// 用户反馈「选了分组再出来，就看不到其它分组了」：分组卡片的点击把
/// `filtered_workspace_ids` 收成了单组，而首屏「分组」概览当时也读同一份状态，
/// 首屏却没有任何能看见或清掉它的入口，于是其余分组像被删了一样消失。
/// 分组筛选只属于连接管理视图，首屏概览必须按全部分组汇总。
#[test]
fn navigation_overview_ignores_the_connection_manager_group_filter() {
    use super::super::content::workspace_passes_group_filter;
    use std::collections::HashSet;

    let filter = [7_i64].into_iter().collect::<HashSet<_>>();
    assert!(
        workspace_passes_group_filter(Some(7), &filter),
        "被选中的分组要留下"
    );
    assert!(
        !workspace_passes_group_filter(Some(8), &filter),
        "连接管理视图仍按分组筛选收窄"
    );
    assert!(
        workspace_passes_group_filter(Some(8), &HashSet::new()),
        "首屏概览传空集合，任何分组都要参与渲染"
    );

    let content = include_str!("../content.rs");
    let production = content.split("#[cfg(test)]").next().expect("production");
    let overview = production
        .split("fn render_navigation_home_content(")
        .nth(1)
        .and_then(|rest| rest.split("\n    fn ").next())
        .expect("首屏概览");
    assert!(
        overview.contains("home_groups_overview("),
        "首屏概览的搜索结果与分组都必须走不带筛选的版本"
    );
    let groups = production
        .split("fn render_navigation_groups(")
        .nth(1)
        .and_then(|rest| rest.split("\n    fn ").next())
        .expect("分组概览");
    assert!(
        groups.contains("home_groups_overview("),
        "分组概览必须列出全部分组，否则返回首屏后只剩点过的那一组"
    );
    let manager = production
        .split("fn render_navigation_connection_manager(")
        .nth(1)
        .and_then(|rest| rest.split("\n    fn ").next())
        .expect("连接管理视图");
    assert!(
        manager.contains("self.home_groups("),
        "连接管理视图仍要跟随分组筛选，分组卡片的「只显示这一组」才成立"
    );
}

/// 分组右键菜单必须能改父级：没有这个入口，子分组永远回不到顶层。
#[test]
fn workspace_context_menu_offers_move_to_parent() {
    let menu = include_str!("../../persistent_connection_sidebar/workspace_context_menu.rs");
    let production = menu.split("#[cfg(test)]").next().expect("production");

    assert!(production.contains("append_move_to_parent_submenu("));
    assert!(production.contains("move_workspace_to_parent("));
    assert!(
        production.contains("move_target_menu_excluding("),
        "移动目标必须排除分组自己那颗子树，否则菜单里会出现必然成环的目标"
    );
}

#[test]
fn connection_card_and_row_require_the_first_click_for_double_click_open() {
    for (name, source) in [
        ("connection_list.rs", include_str!("../connection_list.rs")),
        ("connection_card.rs", include_str!("../connection_card.rs")),
    ] {
        let double_click = source
            .split(".on_double_click(")
            .nth(1)
            .unwrap_or_else(|| panic!("{name} 的连接卡片/行缺少 on_double_click"))
            .split(".on_click(")
            .next()
            .expect("on_double_click 之后应注册 on_click");
        assert!(
            double_click.contains("is_double_click("),
            "{name} 的双击打开必须先确认第一次点击落在本项上，否则快捷打开对话框关闭时的第二次点击会重复打开连接"
        );

        let single_click = source
            .split(".on_click(")
            .nth(1)
            .unwrap_or_else(|| panic!("{name} 的连接卡片/行缺少 on_click"));
        assert!(
            single_click.contains("record_click("),
            "{name} 的主键点击必须记录，供双击判定使用"
        );
    }
}

#[test]
fn host_metrics_are_wired_only_to_the_list_view() {
    let host_metrics = include_str!("../host_metrics.rs");
    let card = include_str!("../connection_card_content.rs");
    let list = include_str!("../connection_list.rs");
    let tree_rows = include_str!("../../persistent_connection_sidebar/rows.rs");

    assert!(
        !card.contains("render_host_metrics_card"),
        "卡片不应显示远端资源条，避免与无资源卡片产生高度和内容差异"
    );
    let card_layout = include_str!("../connection_card.rs");
    assert!(
        card_layout.contains("const CONNECTION_CARD_HEIGHT_REMS: f32 = 4.5")
            && card_layout.contains("CONNECTION_CARD_HEIGHT_REMS")
            && card_layout.contains(".h(gpui::rems(CONNECTION_CARD_HEIGHT_REMS))"),
        "卡片布局必须使用统一紧凑高度"
    );
    assert!(
        !card_layout.contains("let card_height = if shows_host_metrics"),
        "卡片高度不得再依赖资源条是否显示"
    );
    assert!(
        list.contains("render_host_metrics_detail"),
        "列表布局必须显示同一份资源信息"
    );
    assert!(
        list.contains(".flex_wrap()"),
        "列表中的地址与资源标签应共用一行并在窄宽度下自然换行"
    );
    assert!(
        !tree_rows.contains("render_host_metrics_compact"),
        "树形布局应保留类型标签，不再用资源仪表替换它"
    );
    assert!(
        host_metrics.contains("home_show_host_metrics"),
        "列表资源信息必须尊重显示开关"
    );
    assert!(
        host_metrics.contains("self.connection_layout != ConnectionLayout::List")
            && host_metrics.contains("self.connection_layout == ConnectionLayout::List"),
        "资源探测必须只在列表布局启用，卡片和树形不得建立隐藏的后台 SSH 会话"
    );
    assert!(
        host_metrics.contains("Progress::new"),
        "资源占用应使用进度条表达，不能退回纯文字摘要"
    );
    assert!(
        host_metrics.contains("render_host_metric_track")
            && host_metrics.contains("HOST_METRIC_TRACK_WIDTH_REMS")
            && host_metrics.contains(".w_10()")
            && host_metrics.contains(".text_right()"),
        "列表资源项必须使用固定宽度的标签、右对齐百分比和进度轨道，保证跨行对齐"
    );
    assert!(
        host_metrics.contains("accessibility_label(accessibility_label)"),
        "进度条必须为辅助技术提供带标签与数值的完整描述"
    );
    assert!(
        host_metrics.contains("HOST_METRIC_BAR_WIDTH_REMS")
            && host_metrics.contains("HOST_NETWORK_TRACK_WIDTH_REMS")
            && !host_metrics.contains("v_flex()"),
        "资源条必须单行紧凑：比例条与上下行网速都并排展示，不再纵向堆叠撑高连接行"
    );
    assert!(
        host_metrics.contains("render_host_network_track")
            && host_metrics.contains("network_rx_bytes_per_sec")
            && host_metrics.contains("network_tx_bytes_per_sec"),
        "列表与卡片必须显示远端上下行网络速率"
    );
    assert!(
        host_metrics.contains("Tooltip::new"),
        "树形紧凑仪表必须能通过 tooltip 展开具体数值"
    );
    assert!(
        host_metrics.contains("resolve_runtime_connection"),
        "后台探测前必须解析钥匙串凭据，否则引用凭据的 SSH 连接永远采不到数据"
    );
    assert!(
        host_metrics.contains("Tokio::spawn_result"),
        "SSH 探测必须进入应用 Tokio runtime，不能直接放在 GPUI background executor"
    );
    assert!(
        host_metrics.contains("refresh_host_metrics(cx)"),
        "一个探测槽释放后必须继续排队剩余连接"
    );
}

#[test]
fn home_menu_toggle_reuses_the_tab_bar_toggle_slot() {
    let app = include_str!("../../navop_app.rs");
    let tabs = include_str!("../../../../core/src/tab_container.rs");

    assert!(
        app.contains("tabs.set_home_menu_toggle(home_menu_expanded, cx)"),
        "主页标签要把标签栏那个开关位交给应用菜单"
    );
    assert!(
        app.contains("TabContainerEvent::HomeMenuToggled { expanded }"),
        "标签栏开关的点击要回到应用层去折叠/展开应用菜单"
    );
    assert!(
        app.contains("home.set_sidebar_expanded(expanded, cx)"),
        "事件回传后按目标状态落地，不能自己再取反一次"
    );
    assert!(
        tabs.contains("home_menu_expanded") && tabs.contains("TabContainerEvent::HomeMenuToggled"),
        "开关仍由 TabContainer 统一渲染在红绿灯右侧、Home 按钮左侧"
    );
    assert!(
        !app.contains("home-navigation-sidebar-toggle")
            && !include_str!("../toolbar.rs").contains("home-toolbar-sidebar-toggle"),
        "开关只保留标签栏一处，避让带和工具栏都不再重复"
    );
}

/// 外壳托管资源面板时，拖动条要压在面板右缘上（不占布局宽度、不留缝），
/// 面板底色也不能被终端主题的侧栏色顶掉，否则又和图标栏、标签栏不一致。
#[test]
fn shell_resource_resize_gutter_matches_the_panel_surface() {
    let app = include_str!("../../navop_app.rs");

    assert!(
        app.contains(".placement(one_ui::resize_handle::HandlePlacement::Left)"),
        "外壳资源列的抓取区要贴在面板右缘，不再占一条 13px 的布局宽度"
    );
    // 缩进会随外壳结构微调，比较时压掉空白，只认代码形状。
    let compact = app.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        compact.contains("gpui::div() .relative() .flex_shrink_0() .h_full() .w(px(width)) .child(rendered) .child(resize)"),
        "面板与抓取区要放进同一个相对定位容器"
    );
    assert!(
        !app.contains("column_background"),
        "抓取区不再单独铺底：它压在面板边框上，面板和内容直接相接"
    );

    let sync = app
        .split("fn sync_connection_sidebar_theme(")
        .nth(1)
        .expect("连接面板主题同步");
    assert!(
        sync.contains("if AppSettings::global(cx).app_layout == AppLayout::HomeNavigation {"),
        "应用菜单布局下连接面板属于外壳，不跟终端主题换色"
    );
    assert!(sync.contains("sidebar.set_terminal_palette(None, cx)"));
}

#[test]
fn 数据库类对象树由外壳托管并复用同一套折叠与底色() {
    let app = include_str!("../../navop_app.rs");

    // 宿主模式每帧先同步，数据库页不能自己再画一份内嵌树。
    assert!(
        app.contains("let external = self.external_primary_sidebar(cx);"),
        "外壳要按资源算宿主模式，而不是只看布局"
    );
    assert!(
        app.contains("tabs.set_external_primary_sidebar(external, cx)"),
        "读 sidebar_contributions 之前必须先切宿主模式"
    );
    let helper = app
        .split("fn hosts_database_tree(&self, cx: &App) -> bool {")
        .nth(1)
        .expect("数据库树宿主判定");
    assert!(helper.contains(
        "ResourceKind::DbObjects | ResourceKind::RedisKeys | ResourceKind::MongoCollections"
    ));

    // 折叠只让外壳不画，不能把宿主切回业务内部，否则折叠后树又冒出来。
    let toggle = app
        .split("pub(crate) fn toggle_application_resource(")
        .nth(1)
        .expect("资源栏开关");
    assert!(toggle.contains("let external = self.external_primary_sidebar(cx);"));
    assert!(!toggle.contains("external && expanded"));

    // 面板右缘不再自己描边，底色与连接面板一致；抓取区也跟着铺面板底色。
    let resource = app
        .split("ResourceKind::DbObjects | ResourceKind::RedisKeys | ResourceKind::MongoCollections => {")
        .nth(1)
        .expect("数据库资源容器");
    assert!(resource.contains(".bg(cx.theme().sidebar)"));
    assert!(
        !resource.contains(".border_r_1()"),
        "数据库面板右缘会和外层分隔线叠成双重接缝"
    );
}

/// 主页首屏只有「继续工作 + 最近连接」时会显得空，快捷操作卡片负责补第一屏，
/// 四条入口都必须能真的把人送到对应位置，而不只是装饰。
#[test]
fn home_navigation_offers_quick_action_tiles() {
    let content = include_str!("../content.rs");
    assert!(content.contains("body = body.child(self.render_navigation_quick_actions(cx));"));
    assert!(content.contains("fn render_navigation_quick_actions("));
    assert!(content.contains(".id(\"home-navigation-quick-actions\")"));

    for (id, icon) in [
        ("home-quick-new-connection", "IconName::Plus"),
        ("home-quick-ssh", "IconName::SquareTerminal"),
        ("home-quick-notes", "IconName::NotesLine"),
        ("home-quick-ai-workbench", "IconName::AILine"),
    ] {
        assert!(content.contains(id), "缺少快捷操作 {id}");
        assert!(content.contains(icon), "缺少图标 {icon}");
    }

    // 新建连接走既有对话框；快速 SSH 直接预填搜索框；笔记与 AI 走应用导航。
    assert!(content.contains("home.show_new_connection_dialog(None, window, cx)"));
    assert!(content.contains("input.set_value(\"ssh \", window, cx);"));
    assert!(content.contains("input.focus(window, cx);"));
    assert!(content.contains("NavigationApplication::Notes"));
    assert!(content.contains("NavigationApplication::AiWorkbench"));

    // 文案走本地化键，不能在渲染代码里写死中文。
    for key in [
        "Home.quick_new_connection",
        "Home.quick_new_connection_hint",
        "Home.quick_ssh",
        "Home.quick_ssh_hint",
        "Home.quick_notes",
        "Home.quick_notes_hint",
        "Home.quick_ai_workbench",
    ] {
        assert!(content.contains(key), "缺少文案键 {key}");
    }
}

/// 用户反馈首屏「还是太空」：最近连接放宽，再补分组概览与用法提示，
/// 且这些区块都必须能点进真实入口，不能只是装饰。
#[test]
fn home_navigation_fills_the_first_screen_below_recent_connections() {
    let content = include_str!("../content.rs");

    // 最近连接从 4 条放宽到 8 条。
    assert!(
        content.contains(
            "recent::recent_connections(&self.connections, &self.selected_filter, \"\", 8)"
        )
    );

    // 分组概览：点一下带分组过滤进连接管理。
    assert!(content.contains("if self.has_named_groups(cx) {"));
    assert!(content.contains("fn render_navigation_groups("));
    assert!(content.contains("home.filtered_workspace_ids.insert(workspace_id);"));
    assert!(content.contains("home.navigation_connection_manager_open = true;"));
    assert!(content.contains("\"home-navigation-groups\""));

    // 用法提示：快捷键文案取自真实键位绑定，不写死。
    assert!(content.contains("body = body.child(self.render_navigation_tips(cx));"));
    assert!(content.contains("fn render_navigation_tips("));
    assert!(content.contains("action_id::HOME_QUICK_OPEN"));
    assert!(content.contains("\"home-navigation-tips\""));
}

/// 「浮动侧边栏」开关：打开后连接树浮在内容之上（不占宽度），
/// 点内容区或打开连接后收起。新外壳曾经把这个开关的浮动语义丢了。
#[gpui::test]
fn floating_connection_tree_overlays_the_content(cx: &mut gpui::TestAppContext) {
    let shell = include_str!("../../navop_app.rs");
    assert!(
        shell.contains("let floating_connection = resource == ResourceKind::Connections"),
        "浮动开关不能只对主页布局生效，图标栏布局也要走同一条路径"
    );
    assert!(shell.contains("self.connection_sidebar.read(cx).is_auto_hide_tree()"));
    assert!(
        shell.contains("sidebar.render_floating_tree(px(navigation_width), window, cx)"),
        "浮动连接树应由 render_floating_tree 画成圆角卡片"
    );
    assert!(
        shell.contains("this.set_connection_sidebar_expanded(false, cx);"),
        "点内容区应把浮动树收回"
    );

    let sidebar = include_str!("../../persistent_connection_sidebar/mod.rs");
    assert!(
        sidebar.contains("is_auto_hide_tree"),
        "浮动开关必须仍由连接树状态驱动"
    );
    assert!(
        sidebar.contains("left: Pixels,"),
        "浮动卡片的位置由外壳传入，不能写死贴左边缘"
    );
    let _ = cx;
}

/// AI 工作台会话导航栏的开关：工具条里那个与标签栏同图标的按钮已经去掉，
/// 标签栏开关在 AI 标签下改驱动工作台的会话导航栏，避免两个入口抢同一件事。
#[gpui::test]
fn ai_workbench_reuses_the_tab_bar_nav_toggle(cx: &mut gpui::TestAppContext) {
    let shell = include_str!("../../navop_app.rs");
    assert!(
        shell.contains("active_key == Some(\"AiWorkbench\")"),
        "只有 AI 工作台标签才把开关位转给工作台"
    );
    assert!(
        shell.contains("tabs.set_workbench_nav_toggle(workbench_nav, cx);"),
        "工作台折叠状态要下传给标签栏"
    );
    assert!(
        shell.contains("TabContainerEvent::WorkbenchNavToggled { expanded } =>"),
        "标签栏的点击要能回到工作台"
    );
    assert!(
        shell.contains("ai.set_session_nav_collapsed(!expanded, cx)"),
        "事件回来时要按目标状态设置而不是再翻一次"
    );

    let tabs = include_str!("../../../../core/src/tab_container.rs");
    assert!(
        tabs.contains("workbench_nav\n                    .or(home_menu_expanded)")
            || tabs.contains("workbench_nav.or(home_menu_expanded)"),
        "工作台导航栏优先表达开关状态"
    );
    assert!(
        tabs.contains("pub fn set_workbench_nav_toggle"),
        "要有下传入口"
    );

    let agent_view = include_str!("../../../../ai_chat_view/src/agent_view.rs");
    assert!(
        !agent_view.contains("workbench-toolbar-nav-toggle"),
        "聊天工具条里的导航栏开关已移除，不再有重复入口"
    );
    let _ = cx;
}

/// 侧栏顶部品牌区不能只有一行文字：展开时是 logo + 字标，折叠时只留居中 logo。
#[test]
fn home_sidebar_brand_area_renders_the_navop_logo() {
    let sidebar = include_str!("../sidebar.rs");
    assert!(
        sidebar.contains("home-sidebar-brand"),
        "品牌区要有稳定 id，方便调试与定位"
    );
    assert!(
        sidebar.contains("gpui::img(crate::NAVOP_LOGO_ASSET_PATH)"),
        "品牌区要渲染内嵌的 Navop logo，而不是只有文字"
    );
    assert!(
        sidebar.contains(".child(\"Navop\")"),
        "展开态保留 Navop 字标，logo 不能把品牌名顶掉"
    );
    assert!(
        sidebar.contains("justify_center()"),
        "折叠态只有 58px，logo 必须居中，否则会被裁掉"
    );

    let source = include_str!("../../lib.rs");
    assert!(
        source.contains("NAVOP_LOGO_ASSET_PATH")
            && source.contains("resources/branding/navop-logo.png"),
        "logo 资源要真正注册进 AppAssets，否则运行时只会渲染空白"
    );
}

/// 分组筛选生效时必须在标题行点明筛选范围并可一键清除。
///
/// 否则从「连接管理」页点分组卡片进来、再切到卡片/列表布局时，列表会只剩一个分组，
/// 而工具栏只把漏斗按钮高亮，用户无法判断「分组去哪了」。
#[test]
fn home_heading_surfaces_and_clears_the_active_group_filter() {
    let content = include_str!("../content.rs");

    assert!(
        content
            .matches(".children(self.render_group_filter_chip(cx))")
            .count()
            >= 2,
        "内容标题行与连接管理页标题行都要挂分组筛选提示条"
    );
    assert!(content.contains("home-group-filter-chip"));
    assert!(content.contains("Home.group_filter_active"));
    assert!(
        content.contains("home.clear_workspace_filter(cx)"),
        "提示条点击必须直接清除筛选，而不是跳走"
    );
    assert!(
        content.contains("fn group_filter_label"),
        "单选显示分组名、多选显示数量，避免提示条刷屏"
    );
}

/// 树形布局跟随卡片/列表的分组筛选，首屏概览与停靠树保持全量。
#[test]
fn home_tree_layout_follows_the_group_filter() {
    let tree = include_str!("../../persistent_connection_sidebar/tree.rs");
    assert!(
        tree.contains("let group_filter = if self.home_embedded && !self.home_navigation_layout"),
        "只有首页树形布局跟随分组筛选"
    );
    assert!(tree.contains("home.filtered_workspace_ids.clone()"));
    assert!(
        tree.contains("group_filter.contains(&id)"),
        "被筛掉的分组连同其连接一起隐藏，不能落进「未分组」桶"
    );

    let content = include_str!("../content.rs");
    let count = content
        .split("fn filtered_connection_count")
        .nth(1)
        .expect("tree heading count exists")
        .split("fn group_filter_label")
        .next()
        .expect("count has an end marker");
    assert!(
        count.contains("self.filtered_workspace_ids"),
        "标题计数要与树里实际渲染的分组一致"
    );
}
