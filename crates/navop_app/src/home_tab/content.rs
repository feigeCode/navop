use super::*;
use crate::navigation_applications::NavigationApplication;
use one_ui::IconSize;

fn navigation_section_heading(title: String, count: usize, cx: &Context<HomePage>) -> AnyElement {
    h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(count.to_string()),
        )
        .into_any_element()
}

/// 非卡片布局下最近区固定容量（历史行为：最多 4 条）。
const RECENT_ROW_FALLBACK: usize = 4;

impl HomePage {
    pub(crate) fn set_connection_layout(
        &mut self,
        view: ConnectionManagementView,
        cx: &mut Context<Self>,
    ) {
        let next = ConnectionLayout::from(view);
        self.pending_column_reveal = None;
        if next == ConnectionLayout::Column && self.connection_layout != next {
            self.sync_column_path_to_selection();
        }
        self.connection_layout = next;

        self.sync_sidebar_home_embedded(cx);
        #[cfg(feature = "shell")]
        if self.connection_layout == ConnectionLayout::List {
            self.refresh_host_metrics(cx);
        }
        cx.notify();
    }

    /// 让常驻侧栏知道是否作为主页 Tree 布局嵌入渲染。
    pub(crate) fn sync_sidebar_home_embedded(&self, cx: &mut Context<Self>) {
        if let Some(sidebar) = &self.connection_sidebar {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.set_home_embedded(
                    AppSettings::global(cx).app_layout == AppLayout::HomeNavigation
                        && self.connection_layout == ConnectionLayout::Tree,
                    cx,
                )
            });
        }
    }

    pub(super) fn render_content_area(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = self.search_query.read(cx).to_lowercase();
        if self.connection_layout == ConnectionLayout::Tree
            && !HomePage::uses_global_navigation_layout(cx)
        {
            if let Some(sidebar) = self.connection_sidebar.clone() {
                // 作为子视图渲染侧栏实体：树在 Render 阶段自己 read(HomePage)，
                // 不在本页租约内重入读自身（修复布局切换瞬间 panic）。
                sidebar.update(cx, |sidebar, cx| sidebar.set_home_embedded(true, cx));
                let count = self.filtered_connection_count(&query);
                return v_flex()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_tree_content_heading(count, window, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .overflow_hidden()
                            .child(sidebar.into_any_element()),
                    )
                    .into_any_element();
            }
        }
        if HomePage::uses_global_navigation_layout(cx) {
            return self.render_navigation_home_content(window, cx);
        }
        self.render_workspace_view(
            &query,
            self.selected_connection_id,
            self.connection_layout,
            window,
            cx,
        )
    }

    pub(super) fn render_navigation_home_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.navigation_connection_manager_open {
            return self.render_navigation_connection_manager(window, cx);
        }
        let query = self.search_query.read(cx).trim().to_lowercase();
        let sessions = self.visible_navigation_sessions(&query, cx);
        let matching = self
            .home_groups_overview(&query, cx)
            .into_iter()
            .flat_map(|(_, _, connections)| connections)
            .collect::<Vec<_>>();
        let right_width = window.bounds().size.width - GLOBAL_NAV_TREE_WIDTH;
        let (_, card_width) = grid::card_grid_metrics(right_width, window.rem_size());
        let mut body = v_flex().w_full().min_w_0().gap_5();
        if !query.is_empty() {
            let no_results = sessions.is_empty() && matching.is_empty();
            body = body
                .child(self.render_navigation_search_heading(sessions.len() + matching.len(), cx));
            if !sessions.is_empty() {
                body = body.child(self.render_active_session_list(sessions, cx));
            }
            if !matching.is_empty() {
                body = body.child(self.render_connections_grid(
                    matching,
                    self.selected_connection_id,
                    ConnectionLayout::Card,
                    false,
                    card_width,
                    cx,
                ));
            }
            if no_results {
                body = body.child(self.render_navigation_empty_search(cx));
            }
        } else {
            body = body.child(self.render_navigation_home_heading(cx));
            body = body.child(self.render_navigation_quick_actions(cx));
            if !sessions.is_empty() {
                body = body.child(self.render_active_session_list(sessions, cx));
            }
            if AppSettings::global(cx).home_show_recent_connections {
                body = body.child(self.render_compact_recent_connections(cx));
            }
            if self.has_named_groups(cx) {
                body = body.child(self.render_navigation_groups(cx));
            }
            body = body.child(self.render_navigation_tips(cx));
        }
        div()
            .id("home-navigation-content")
            .debug_selector(|| "home-navigation-content".to_owned())
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .child(body)
            .into_any_element()
    }

    fn visible_navigation_sessions(
        &self,
        query: &str,
        cx: &App,
    ) -> Vec<(SharedString, SharedString, Option<Icon>)> {
        self.tab_container
            .read(cx)
            .tabs()
            .iter()
            .filter(|tab| tab.content().content_key(cx) != "Home")
            .filter(|tab| {
                query.is_empty() || tab.title(cx).to_string().to_lowercase().contains(query)
            })
            .take(6)
            .map(|tab| (tab.id(), tab.title(cx), tab.content().icon(cx)))
            .collect()
    }

    fn render_navigation_home_heading(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                v_flex()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("Home.continue_working").to_string()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("Home.continue_working_hint").to_string()),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "home-manage-all-connections".to_owned())
                    .child(
                        Button::new("home-manage-all-connections")
                            .outline()
                            .icon(Icon::new(IconName::Settings).with_size(IconSize::Small))
                            .label(t!("Home.manage_all_connections"))
                            .on_click(cx.listener(|home, _, _, cx| {
                                home.navigation_connection_manager_open = true;
                                cx.notify();
                                if let Some(app) = cx
                                    .try_global::<crate::navop_app::GlobalNavopApp>()
                                    .map(|global| global.app.clone())
                                {
                                    app.update(cx, |_, cx| cx.notify());
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    /// 主页首屏的快捷操作卡片：四个入口把空着的首屏填起来，
    /// 也把最常用的动作（新建连接 / 快速 SSH / 笔记 / AI）提到一屏可见。
    /// 主页首屏的快捷操作卡片：四个入口把空着的首屏填起来，
    /// 也把最常用的动作（新建连接 / 快速 SSH / 笔记 / AI）提到一屏可见。
    fn render_navigation_quick_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id("home-navigation-quick-actions")
            .w_full()
            .min_w_0()
            .gap_3()
            .child(self.quick_action_tile(
                "home-quick-new-connection",
                IconName::Plus,
                t!("Home.quick_new_connection").to_string(),
                t!("Home.quick_new_connection_hint").to_string(),
                cx,
                |home, _, window, cx| home.show_new_connection_dialog(None, window, cx),
            ))
            .child(self.quick_action_tile(
                "home-quick-ssh",
                IconName::SquareTerminal,
                t!("Home.quick_ssh").to_string(),
                t!("Home.quick_ssh_hint").to_string(),
                cx,
                |home, _, window, cx| {
                    // 不打对话框：直接把搜索框预填成 ssh 开头并聚焦，
                    // 用户接着敲 user@host 回车即可。
                    home.search_input.update(cx, |input, cx| {
                        input.set_value("ssh ", window, cx);
                        input.focus(window, cx);
                    });
                },
            ))
            .child(self.quick_action_tile(
                "home-quick-notes",
                IconName::NotesLine,
                t!("Home.quick_notes").to_string(),
                t!("Home.quick_notes_hint").to_string(),
                cx,
                |home, _, window, cx| {
                    home.activate_navigation_application(NavigationApplication::Notes, window, cx)
                },
            ))
            .child(self.quick_action_tile(
                "home-quick-ai-workbench",
                IconName::AILine,
                t!("Home.quick_ai_workbench").to_string(),
                t!("Home.quick_ai_workbench_hint").to_string(),
                cx,
                |home, _, window, cx| {
                    home.activate_navigation_application(
                        NavigationApplication::AiWorkbench,
                        window,
                        cx,
                    )
                },
            ))
            .into_any_element()
    }

    fn quick_action_tile(
        &self,
        id: &'static str,
        icon: IconName,
        title: String,
        hint: String,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut HomePage, &gpui::ClickEvent, &mut Window, &mut Context<HomePage>)
        + 'static,
    ) -> impl IntoElement {
        let hover_bg = cx.theme().list_hover;
        let border = cx.theme().border;
        let surface = cx.theme().muted;
        let inner_surface = cx.theme().background;
        let muted_foreground = cx.theme().muted_foreground;
        div()
            .id(id)
            .flex_1()
            .min_w_0()
            .rounded(px(10.0))
            .border_1()
            .border_color(border)
            .bg(surface)
            .hover(move |style| style.bg(hover_bg))
            .p_3()
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(move |home, event, window, cx| on_click(home, event, window, cx)))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(28.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(border)
                            .bg(inner_surface)
                            .child(Icon::new(icon).with_size(IconSize::Small)),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(div().text_xs().text_color(muted_foreground).child(hint)),
                    ),
            )
    }

    fn render_navigation_search_heading(&self, count: usize, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Home.search_results").to_string()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn render_active_session_list(
        &self,
        sessions: Vec<(SharedString, SharedString, Option<Icon>)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session_count = sessions.len();
        let tabs = self.tab_container.clone();
        let mut rows = v_flex().w_full().gap_1();
        for (id, title, icon) in sessions {
            let tabs = tabs.clone();
            rows = rows.child(
                h_flex()
                    .id(SharedString::from(format!("home-active-session-{id}")))
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .p_3()
                    .rounded_md()
                    .cursor_default()
                    .hover(|style| style.bg(cx.theme().list_hover))
                    .on_click(move |_, window, cx| {
                        tabs.update(cx, |tabs, cx| tabs.activate_tab_by_id(&id, window, cx));
                    })
                    .child(
                        icon.unwrap_or_else(|| Icon::new(IconName::PanelLeft))
                            .with_size(IconSize::Small),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .child(title),
                    )
                    .child(Icon::new(IconName::ArrowRight).with_size(IconSize::Small)),
            );
        }
        v_flex()
            .id("home-active-sessions")
            .w_full()
            .gap_2()
            .child(navigation_section_heading(
                t!("Home.active_sessions").to_string(),
                session_count,
                cx,
            ))
            .child(rows)
            .into_any_element()
    }

    fn render_compact_recent_connections(&self, cx: &mut Context<Self>) -> AnyElement {
        let recent = recent::recent_connections(&self.connections, &self.selected_filter, "", 8);
        let mut rows = v_flex().w_full().gap_1();
        for conn in &recent {
            rows = rows.child(self.render_connection_list_item(
                conn.clone(),
                self.selected_connection_id,
                0,
                true,
                cx,
            ));
        }
        if recent.is_empty() {
            rows = rows.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Home.no_recent_connections").to_string()),
            );
        }
        v_flex()
            .id("home-compact-recent-connections")
            .w_full()
            .gap_2()
            .child(navigation_section_heading(
                t!("Home.recent_connections").to_string(),
                recent.len(),
                cx,
            ))
            .child(rows)
            .into_any_element()
    }

    /// 有名字的分组才值得占首屏；「未分组」由最近连接兜底，不做成卡片。
    fn has_named_groups(&self, cx: &App) -> bool {
        self.home_groups_overview("", cx)
            .iter()
            .any(|(id, _, _)| id.is_some())
    }

    /// 分组概览：一眼看到有哪几组、每组多少条，点一下就进连接管理并只显示这一组。
    fn render_navigation_groups(&self, cx: &mut Context<Self>) -> AnyElement {
        let groups = self
            .home_groups_overview("", cx)
            .into_iter()
            .filter_map(|(id, name, connections)| id.map(|id| (id, name, connections.len())))
            .take(6)
            .collect::<Vec<_>>();
        if groups.is_empty() {
            return gpui::Empty.into_any_element();
        }
        let border = cx.theme().border;
        let surface = cx.theme().background;
        let hover_bg = cx.theme().list_hover;
        let muted_foreground = cx.theme().muted_foreground;
        let mut row = h_flex().w_full().min_w_0().gap_3();
        for (workspace_id, name, count) in groups {
            row = row.child(
                div()
                    .id(("home-navigation-group", workspace_id as usize))
                    .flex_1()
                    .min_w_0()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .hover(move |style| style.bg(hover_bg))
                    .p_3()
                    .gap_1()
                    .cursor_pointer()
                    .on_click(cx.listener(move |home, _, _, cx| {
                        home.filtered_workspace_ids.clear();
                        home.filtered_workspace_ids.insert(workspace_id);
                        home.navigation_connection_manager_open = true;
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                Icon::new(IconName::Folder)
                                    .with_size(IconSize::Small)
                                    .text_color(muted_foreground),
                            )
                            .child(div().min_w_0().flex_1().truncate().text_sm().child(name))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(muted_foreground)
                                    .child(count.to_string()),
                            ),
                    ),
            );
        }
        v_flex()
            .id("home-navigation-groups")
            .w_full()
            .gap_2()
            .child(navigation_section_heading(
                t!("Home.groups_section").to_string(),
                self.home_groups_overview("", cx)
                    .iter()
                    .filter(|(id, _, _)| id.is_some())
                    .count(),
                cx,
            ))
            .child(row)
            .into_any_element()
    }

    /// 首屏底部的用法提示：三条都是真实可用的入口，不写装饰性文案。
    fn render_navigation_tips(&self, cx: &Context<Self>) -> AnyElement {
        let quick_open = one_core::keybindings::shortcuts_for(
            cx,
            one_core::keybindings::action_id::HOME_QUICK_OPEN,
            &[if cfg!(target_os = "macos") {
                "cmd-o"
            } else {
                "alt-o"
            }],
        )
        .into_iter()
        .next()
        .unwrap_or_else(|| "cmd-o".to_string());
        let tips = [
            (IconName::SquareTerminal, t!("Home.tip_ssh").to_string()),
            (
                IconName::Info,
                t!("Home.tip_quick_open", shortcut = quick_open).to_string(),
            ),
            (IconName::Filter, t!("Home.tip_group_filter").to_string()),
        ];
        let surface = cx.theme().muted;
        let border = cx.theme().border;
        let muted_foreground = cx.theme().muted_foreground;
        let mut row = h_flex().w_full().min_w_0().gap_3();
        for (index, (icon, text)) in tips.into_iter().enumerate() {
            row = row.child(
                h_flex()
                    .id(("home-navigation-tip", index))
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .p_3()
                    .child(
                        Icon::new(icon)
                            .with_size(IconSize::Small)
                            .text_color(muted_foreground),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted_foreground)
                            .child(text),
                    ),
            );
        }
        v_flex()
            .id("home-navigation-tips")
            .w_full()
            .gap_2()
            .child(navigation_section_heading(
                t!("Home.tips_title").to_string(),
                0,
                cx,
            ))
            .child(row)
            .into_any_element()
    }

    fn render_navigation_empty_search(&self, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .items_center()
            .gap_2()
            .py_8()
            .child(Icon::new(IconName::Search).with_size(IconSize::Medium))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Home.global_search_empty").to_string()),
            )
            .into_any_element()
    }

    fn render_navigation_connection_manager(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.connection_layout == ConnectionLayout::Column {
            return self.render_navigation_column_view(window, cx);
        }
        let query = self.search_query.read(cx).trim().to_lowercase();
        let groups = self.home_groups(&query, cx);
        let count: usize = groups
            .iter()
            .map(|(_, _, connections)| connections.len())
            .sum();
        let right_width = window.bounds().size.width - GLOBAL_NAV_TREE_WIDTH;
        let (_, card_width) = grid::card_grid_metrics(right_width, window.rem_size());
        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap_5()
            .child(self.render_navigation_connection_manager_heading(count, window, cx));
        if count == 0 {
            body = body.child(self.render_empty_home(cx));
        } else {
            for (id, title, connections) in groups {
                body = body.child(self.render_home_group(
                    id,
                    title,
                    connections,
                    self.selected_connection_id,
                    self.connection_layout,
                    card_width,
                    cx,
                ));
            }
        }
        div()
            .id("home-navigation-connection-manager")
            .debug_selector(|| "home-navigation-connection-manager".to_owned())
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .child(body)
            .into_any_element()
    }

    pub(super) fn render_navigation_connection_manager_heading(
        &self,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "home-navigation-manager-back".to_owned())
                    .child(
                        IconButton::new(
                            "home-navigation-manager-back",
                            Icon::new(IconName::ArrowLeft).with_size(IconSize::Small),
                        )
                        .ghost()
                        .tooltip(t!("Home.back_to_home"))
                        .on_click(cx.listener(|home, _, _, cx| {
                            home.navigation_connection_manager_open = false;
                            cx.notify();
                            if let Some(app) = cx
                                .try_global::<crate::navop_app::GlobalNavopApp>()
                                .map(|global| global.app.clone())
                            {
                                app.update(cx, |_, cx| cx.notify());
                            }
                        })),
                    ),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Home.manage_all_connections").to_string()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Home.connection_count", count = count).to_string()),
            )
            .child(self.render_connection_type_filter_bar(window, cx))
            .children(self.render_group_filter_chip(cx))
            .into_any_element()
    }

    /// 首页（卡片 / 列表布局）的分组：跟随工具栏里的分组筛选。
    pub(super) fn home_groups(
        &self,
        query: &str,
        cx: &App,
    ) -> Vec<(Option<i64>, String, Vec<StoredConnection>)> {
        self.home_groups_with(query, Some(&self.filtered_workspace_ids), cx)
    }

    /// 首屏概览的分组：分组筛选只是「连接管理」视图里的临时收窄，概览一律按全部分组汇总。
    ///
    /// 否则从某个分组卡片点进连接管理、再返回首屏，概览就只剩那一组，看起来像其它分组
    /// 被删了——首屏根本没有能看见或清掉 `filtered_workspace_ids` 的入口。
    pub(super) fn home_groups_overview(
        &self,
        query: &str,
        cx: &App,
    ) -> Vec<(Option<i64>, String, Vec<StoredConnection>)> {
        self.home_groups_with(query, None, cx)
    }

    /// `workspace_filter` 为 `None` 表示不跟随分组筛选（首屏概览）。
    fn home_groups_with(
        &self,
        query: &str,
        workspace_filter: Option<&HashSet<i64>>,
        cx: &App,
    ) -> Vec<(Option<i64>, String, Vec<StoredConnection>)> {
        let no_filter = HashSet::new();
        // 概览走空集合：连接落桶与「是否处于筛选状态」都按未筛选处理。
        let filtered_workspace_ids = workspace_filter.unwrap_or(&no_filter);
        let known_workspace_ids: HashSet<i64> =
            self.workspaces.iter().filter_map(|ws| ws.id).collect();
        let mut groups: Vec<_> = self
            .workspaces
            .iter()
            .filter(|ws| workspace_passes_group_filter(ws.id, filtered_workspace_ids))
            .map(|ws| (ws.id, ws.name.clone(), Vec::new()))
            .collect();
        // 「未分组」不受分组过滤影响：它不对应任何分组，过滤掉它就等于让没有分组的
        // 连接（尤其是刚在过滤状态下新建的那些）从首页凭空消失，而侧栏仍在显示。
        groups.push((
            None,
            t!("Home.unassigned_workspace").to_string(),
            Vec::new(),
        ));
        for connection in &self.connections {
            if !(self.match_connection_type(connection) && self.match_connection(connection, query))
            {
                continue;
            }
            let Some(bucket) = crate::home_tab::connection_grouping::connection_bucket(
                connection.workspace_id,
                &known_workspace_ids,
                filtered_workspace_ids,
            ) else {
                continue;
            };
            if let Some((_, _, connections)) = groups.iter_mut().find(|(id, _, _)| *id == bucket) {
                connections.push(connection.clone());
            }
        }
        for (_, _, connections) in &mut groups {
            crate::connection_sort::sort_connections(
                connections,
                AppSettings::global(cx).connection_sort_order,
            );
        }
        // 空分组也要留在首页（#588）：新建分组后必须立刻看到同名分组，否则用户会
        // 误判「创建分组没生效」。一旦有搜索、类型或分组筛选，空分组就不再占位，
        // 否则每个分组都会顶着一个 0 结果的标题。
        let filtered =
            connections_are_filtered(query, &self.selected_filter, filtered_workspace_ids);
        groups
            .retain(|(id, _, connections)| keep_group_row(*id, !connections.is_empty(), filtered));
        groups
    }

    pub(super) fn render_workspace_view(
        &mut self,
        query: &str,
        selected: Option<i64>,
        layout: ConnectionLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if layout == ConnectionLayout::Column {
            return self.render_home_column_view(window, cx);
        }
        // 共享网格几何由内容区统一计算，所有分组使用同一组列边界（redesign §4.1）。
        let (columns, card_width) = match layout {
            ConnectionLayout::Card => grid::card_grid_metrics(
                window.bounds().size.width - self.home_sidebar_width(),
                window.rem_size(),
            ),
            _ => (RECENT_ROW_FALLBACK, px(0.0)),
        };
        let groups = self.home_groups(query, cx);
        // 最近区不参与搜索：有搜索词时隐藏，避免同一连接在最近区与分组中重复出现。
        let recent = if query.is_empty() {
            recent::recent_connections(&self.connections, &self.selected_filter, query, columns)
        } else {
            Vec::new()
        };
        let visible_count = groups
            .iter()
            .flat_map(|(_, _, connections)| connections.iter())
            .chain(recent.iter())
            .filter_map(|conn| conn.id)
            .collect::<HashSet<_>>()
            .len();
        // 分组间距 lg：小于页面边距、大于组头到内容的距离（redesign §9.1）。
        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap_5()
            .child(self.render_content_heading(visible_count, true, window, cx));
        if visible_count == 0 {
            body = body.child(self.render_empty_home(cx));
        }
        if !recent.is_empty() && AppSettings::global(cx).home_show_recent_connections {
            body = body.child(self.render_recent_group(recent, selected, layout, card_width, cx));
        }
        for (id, title, connections) in groups {
            body = body.child(self.render_home_group(
                id,
                title,
                connections,
                selected,
                layout,
                card_width,
                cx,
            ));
        }
        div()
            .id("home-content")
            .size_full()
            .min_w_0()
            .overflow_y_scroll()
            .p_5()
            .child(body)
            .into_any_element()
    }

    /// 页面标题行：连接标题、计数、横向类型筛选条，以及（分组布局下的）分组菜单。
    fn render_content_heading(
        &self,
        count: usize,
        show_group_menu: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_shrink_0()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Connection.title").to_string()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Home.connection_count", count = count).to_string()),
            )
            // 类型筛选平铺在标题右侧；空间不足时由筛选条自行收入「更多」。
            .child(self.render_connection_type_filter_bar(window, cx))
            .children(self.render_group_filter_chip(cx))
            .when(show_group_menu, |row| {
                // 展开/折叠命令归类进「分组」菜单，不再各占一个工具栏按钮（redesign §2.3/§4.3）。
                row.child(self.render_group_menu(cx))
            })
            .into_any_element()
    }

    /// Tree 布局的页面标题行：内容区顶部，与树列表共用同一标题、计数与筛选条。
    pub(super) fn render_tree_content_heading(
        &self,
        count: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px_5()
            .py_3()
            .bg(cx.theme().background)
            .child(self.render_content_heading(count, false, window, cx))
            .into_any_element()
    }

    /// Tree 布局标题行的连接计数：与树一致，按类型筛选、搜索词与分组筛选过滤。
    fn filtered_connection_count(&self, query: &str) -> usize {
        let known: HashSet<i64> = self.workspaces.iter().filter_map(|w| w.id).collect();
        self.connections
            .iter()
            .filter(|conn| self.match_connection_type(conn) && self.match_connection(conn, query))
            .filter(|conn| {
                self.filtered_workspace_ids.is_empty()
                    || conn.workspace_id.is_none_or(|id| {
                        !known.contains(&id) || self.filtered_workspace_ids.contains(&id)
                    })
            })
            .count()
    }

    /// 当前分组筛选的展示文案：单选显示分组名，多选显示数量。
    fn group_filter_label(&self) -> Option<String> {
        if self.filtered_workspace_ids.is_empty() {
            return None;
        }
        let names = self
            .workspaces
            .iter()
            .filter(|workspace| {
                workspace
                    .id
                    .is_some_and(|id| self.filtered_workspace_ids.contains(&id))
            })
            .map(|workspace| workspace.name.clone())
            .collect::<Vec<_>>();
        Some(match names.as_slice() {
            [name] => name.clone(),
            names => t!("Home.group_filter_multi", count = names.len()).to_string(),
        })
    }

    /// 分组筛选激活时常驻标题行的提示条：点明当前筛选范围，点击即清除。
    fn render_group_filter_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let label = self.group_filter_label()?;
        let view = cx.entity();
        Some(
            h_flex()
                .flex_shrink_0()
                .child(
                    Button::new("home-group-filter-chip")
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .label(t!("Home.group_filter_active", groups = label).to_string())
                        .tooltip(t!("Home.group_filter_clear_tooltip").to_string())
                        .on_click(move |_, _, cx| {
                            view.update(cx, |home, cx| home.clear_workspace_filter(cx));
                        }),
                )
                .into_any_element(),
        )
    }

    fn render_group_menu(&self, cx: &Context<Self>) -> AnyElement {
        let view = cx.entity();
        Button::new("home-group-menu")
            .ghost()
            .small()
            .label(t!("Home.group_menu"))
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let expand_view = view.clone();
                menu.item(
                    PopupMenuItem::new(t!("Home.expand_all").to_string())
                        .icon(IconName::ChevronDown)
                        .on_click(move |_, _, cx| {
                            expand_view.update(cx, |home, cx| {
                                home.collapsed_groups.clear();
                                home.recent_collapsed = false;
                                cx.notify();
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("Connection.collapse_all").to_string())
                        .icon(IconName::ChevronRight)
                        .on_click({
                            let view = view.clone();
                            move |_, _, cx| {
                                view.update(cx, |home, cx| {
                                    home.collapsed_groups = home
                                        .workspaces
                                        .iter()
                                        .map(|ws| ws.id)
                                        .chain([None])
                                        .collect();
                                    home.recent_collapsed = true;
                                    cx.notify();
                                });
                            }
                        }),
                )
            })
            .into_any_element()
    }

    fn render_empty_home(&self, cx: &mut Context<Self>) -> AnyElement {
        let initial = self.connections.is_empty();
        v_flex()
            .w_full()
            .py_8()
            .gap_3()
            .items_center()
            .child(Icon::new(IconName::Search).text_color(cx.theme().muted_foreground))
            .child(
                if initial {
                    t!("Home.empty_connections")
                } else {
                    t!("Home.no_filter_results")
                }
                .to_string(),
            )
            .child(
                Button::new("home-empty-action")
                    .primary()
                    .label(if initial {
                        t!("Home.new_connection")
                    } else {
                        t!("Home.clear_filters")
                    })
                    .on_click(cx.listener(move |home, _, window, cx| {
                        if initial {
                            home.show_new_connection_dialog(None, window, cx);
                        } else {
                            home.selected_filter = ConnectionFilter::All;
                            home.clear_workspace_filter(cx);
                            home.search_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            home.search_query.update(cx, |query, cx| {
                                query.clear();
                                cx.notify();
                            });
                            cx.notify();
                        }
                    })),
            )
            .into_any_element()
    }

    fn render_recent_group(
        &self,
        connections: Vec<StoredConnection>,
        selected: Option<i64>,
        layout: ConnectionLayout,
        card_width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = connections.len();
        v_flex()
            .id("home-recent-group")
            .w_full()
            .gap_2p5()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("home-recent-toggle")
                            .ghost()
                            .small()
                            .icon(if self.recent_collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .on_click(cx.listener(|home, _, _, cx| {
                                home.recent_collapsed = !home.recent_collapsed;
                                cx.notify();
                            })),
                    )
                    .child(
                        // 历史语义图标（redesign §6.1：避免与收藏星标混淆），
                        // 资源经应用 AssetSource 内嵌。
                        Icon::default()
                            .path(NAVOP_HISTORY_ICON)
                            .with_size(IconSize::Small)
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .child(t!("Home.recent_connections").to_string()),
                    )
                    .child(render_group_count_badge(count, cx))
                    // 分组筛选不作用于最近区；仅在筛选生效时就近提示（redesign §6.2）。
                    .when(!self.filtered_workspace_ids.is_empty(), |header| {
                        header.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("Home.recent_hint").to_string()),
                        )
                    }),
            )
            .when(!self.recent_collapsed, |group| {
                group.child(self.render_connections_grid(
                    connections,
                    selected,
                    layout,
                    true,
                    card_width,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn render_home_group(
        &self,
        id: Option<i64>,
        title: String,
        connections: Vec<StoredConnection>,
        selected: Option<i64>,
        layout: ConnectionLayout,
        card_width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = self.collapsed_groups.contains(&id);
        v_flex()
            .id(SharedString::from(format!("home-group-{id:?}")))
            .w_full()
            .min_w_0()
            .gap_2p5()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("group-toggle-{id:?}")))
                            .ghost()
                            .small()
                            .icon(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .label(title)
                            .on_click(cx.listener(move |home, _, _, cx| {
                                if !home.collapsed_groups.remove(&id) {
                                    home.collapsed_groups.insert(id);
                                }
                                cx.notify();
                            })),
                    )
                    .child(render_group_count_badge(connections.len(), cx)),
            )
            .when(!collapsed, |group| {
                group.child(self.render_connections_grid(
                    connections,
                    selected,
                    layout,
                    false,
                    card_width,
                    cx,
                ))
            })
            .into_any_element()
    }

    pub(super) fn render_connections_grid(
        &self,
        connections: Vec<StoredConnection>,
        selected: Option<i64>,
        layout: ConnectionLayout,
        recent: bool,
        card_width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut grid = div()
            .flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .when(layout != ConnectionLayout::Card, |grid| grid.flex_col());
        if layout == ConnectionLayout::Card {
            grid = grid.flex_wrap();
        }
        for (index, conn) in connections.into_iter().enumerate() {
            grid = grid.child(match layout {
                // Tree 布局在 render_content_area 拦截；这里兜底按列表渲染。
                ConnectionLayout::List | ConnectionLayout::Tree | ConnectionLayout::Navigation => {
                    self.render_connection_list_item(conn, selected, index, recent, cx)
                }
                // Column 在两个连接管理入口提前接管；此分支只用于保持穷尽匹配。
                ConnectionLayout::Column => gpui::Empty.into_any_element(),
                // 固定共享列宽：单项组与末行不拉宽（redesign §4.1）。
                ConnectionLayout::Card => div()
                    .w(card_width)
                    .flex_shrink_0()
                    .child(self.render_connection_card(conn, selected, index, recent, cx))
                    .into_any_element(),
            });
        }
        grid.into_any_element()
    }
}

/// 某个分组是否参与渲染：没有分组筛选时全部参与，有筛选时只留下被选中的分组。
///
/// 首屏概览传空集合进来，因此永远走「全部参与」这一支。
pub(super) fn workspace_passes_group_filter(id: Option<i64>, filter: &HashSet<i64>) -> bool {
    filter.is_empty() || id.is_some_and(|id| filter.contains(&id))
}

/// 当前首页视图是否处于搜索、连接类型或分组筛选状态。
fn connections_are_filtered(
    query: &str,
    filter: &ConnectionFilter,
    workspace_ids: &HashSet<i64>,
) -> bool {
    !query.trim().is_empty() || filter != &ConnectionFilter::All || !workspace_ids.is_empty()
}

/// 首页分组是否参与渲染。
///
/// 命名分组即使一条连接都没有也要显示（#588）；「未分组」桶没有 id，只在确有未分组
/// 连接时出现。处于筛选状态时空分组全部让位，避免刷出一屏 0 结果的分组标题。
pub(super) fn keep_group_row(id: Option<i64>, has_connections: bool, filtered: bool) -> bool {
    has_connections || (id.is_some() && !filtered)
}

/// 分组头数量徽标（demo：11px、muted、--hover 底、圆角 8px、tabular-nums）。
pub(super) fn render_group_count_badge(count: usize, cx: &App) -> AnyElement {
    div()
        .px_1p5()
        .py_0p5()
        .rounded(px(8.0))
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(count.to_string())
        .into_any_element()
}
