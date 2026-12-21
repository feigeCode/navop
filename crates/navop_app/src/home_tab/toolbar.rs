use super::*;
use chrono::Local;
use gpui::PathPromptOptions;
use gpui_component::Selectable as _;
use one_core::settings::ConnectionSortOrder;
use one_ui::IconSize;

impl HomePage {
    pub(super) fn render_toolbar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let navigation = Self::uses_global_navigation_layout(cx);
        let managing_connections = navigation && self.navigation_connection_manager_open;
        let group_filter =
            self.render_workspace_filter_popover(self.workspace_filter_open, window, cx);
        let placeholder = if navigation && !managing_connections {
            t!("Home.global_search_placeholder").to_string()
        } else {
            t!("Home.search_placeholder").to_string()
        };
        let placeholder: SharedString = placeholder.into();
        if self.search_placeholder != placeholder {
            self.search_placeholder = placeholder.clone();
            self.search_input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
        h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .gap_2()
            // 与内容区 p_5 同一左边线（redesign：统一左右内缩）。
            .px_5()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                div()
                    .flex_1()
                    // 搜索框独占剩余空间；其余工具栏控件 flex_shrink_0，
                    // 防止窄窗口时按钮收缩把 dropdown caret 裁掉。
                    .min_w(gpui::rems(4.0))
                    .child(
                        Input::new(&self.search_input)
                            .cleanable(true)
                            .w_full()
                            .bg(cx.theme().input_background()),
                    ),
            )
            .child(
                // 次要工具保持为一条连续操作带，只由按钮自身表达 hover/selected。
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .when(!navigation || managing_connections, |tools| {
                        tools.child(group_filter)
                    })
                    .when(!navigation || managing_connections, |tools| {
                        tools.child(self.render_sort_button(cx))
                    })
                    .when(!navigation || managing_connections, |tools| {
                        tools.child(self.render_layout_button(cx))
                    })
                    .when(!navigation || managing_connections, |tools| {
                        tools.child(
                            IconButton::new(
                                "refresh-button",
                                Icon::new(IconName::Refresh)
                                    .mono()
                                    .with_size(IconSize::Small),
                            )
                            .ghost()
                            .flex_shrink_0()
                            .tooltip(t!("Home.refresh"))
                            .on_click(
                                cx.listener(|home, _, _, cx| home.refresh_local_home_data(cx)),
                            ),
                        )
                    })
                    .when(!navigation || managing_connections, |tools| {
                        tools.child(self.render_batch_toggle(cx))
                    }),
            )
            .child(
                // 主操作区分隔线（demo：1×18px --border）
                div()
                    .flex_shrink_0()
                    .w(px(1.0))
                    .h(px(18.0))
                    .mx_1()
                    .bg(cx.theme().border),
            )
            .child(self.render_new_connection_button(window, cx))
            .when(crate::product::supports_shell_domain(), |toolbar| {
                toolbar.child(self.local_terminal_button_element(window, cx))
            })
            .into_any_element()
    }

    fn render_sort_button(&self, cx: &Context<Self>) -> AnyElement {
        let selected = AppSettings::global(cx).connection_sort_order;
        IconButton::new(
            "home-sort",
            Icon::new(match selected {
                ConnectionSortOrder::Natural => IconName::SortAscending,
                ConnectionSortOrder::Lru => IconName::SortDescending,
                ConnectionSortOrder::Manual => IconName::ListChecks,
            })
            .mono()
            .with_size(IconSize::Small),
        )
        .ghost()
        .flex_shrink_0()
        .tooltip(t!("Settings.General.ConnectionDisplay.connection_sort"))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            [
                (
                    ConnectionSortOrder::Natural,
                    t!("Settings.General.ConnectionDisplay.connection_sort_natural"),
                ),
                (
                    ConnectionSortOrder::Lru,
                    t!("Settings.General.ConnectionDisplay.connection_sort_lru"),
                ),
                (
                    ConnectionSortOrder::Manual,
                    t!("Settings.General.ConnectionDisplay.connection_sort_manual"),
                ),
            ]
            .into_iter()
            .fold(menu, |menu, (order, label)| {
                menu.item(
                    PopupMenuItem::new(label.to_string())
                        .checked(selected == order)
                        .on_click(move |_, _, cx| {
                            AppSettings::update_and_save(cx, |settings| {
                                settings.connection_sort_order = order
                            });
                        }),
                )
            })
        })
        .into_any_element()
    }

    /// 视图切换：图标反映当前布局，菜单内三项带勾选态（redesign §7.2：当前视图可发现）。
    fn render_layout_button(&self, cx: &Context<Self>) -> AnyElement {
        let current = self.connection_layout;
        let view = cx.entity();
        let icon = match current {
            ConnectionLayout::Card => IconName::LayoutDashboard,
            ConnectionLayout::List => IconName::Menu,
            ConnectionLayout::Tree => IconName::Network,
            ConnectionLayout::Column => IconName::MillerColumns,
            ConnectionLayout::Navigation => IconName::PanelLeft,
        };
        IconButton::new(
            "layout-toggle",
            Icon::new(icon).mono().with_size(IconSize::Small),
        )
        .ghost()
        .flex_shrink_0()
        .tooltip(t!("Settings.General.ConnectionDisplay.connection_layout"))
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            [
                (ConnectionLayout::Card, t!("Home.card_view")),
                (ConnectionLayout::List, t!("Home.list_view")),
                (ConnectionLayout::Tree, t!("Home.tree_view")),
                (ConnectionLayout::Column, t!("Home.column_view")),
            ]
            .into_iter()
            .fold(menu, |menu, (layout, label)| {
                let view = view.clone();
                menu.item(
                    PopupMenuItem::new(label.to_string())
                        .checked(layout == current)
                        .on_click(move |_, _, cx| {
                            let management_view = ConnectionManagementView::from(layout);
                            if AppSettings::try_update_and_save(cx, |settings| {
                                settings.connection_management_view = management_view;
                            })
                            .is_ok()
                            {
                                view.update(cx, |home, cx| {
                                    home.set_connection_layout(management_view, cx);
                                });
                            }
                        }),
                )
            })
        })
        .into_any_element()
    }

    /// 批量操作入口：选中态保持高亮；卡片/列表/树共享同一批量选择状态。
    fn render_batch_toggle(&self, cx: &Context<Self>) -> AnyElement {
        Button::new("home-batch-toggle")
            .ghost()
            .flex_shrink_0()
            .icon(
                Icon::new(IconName::ListChecks)
                    .mono()
                    .with_size(IconSize::Small),
            )
            .selected(self.batch_mode_active())
            .tooltip(t!("Connection.batch_operations"))
            .on_click(cx.listener(|home, _, _, cx| {
                let next = !home.batch_mode_active();
                home.set_batch_mode(next, cx);
            }))
            .into_any_element()
    }

    fn render_new_connection_button(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let home = cx.entity();
        DropdownButton::new("home-new-dropdown")
            .flex_shrink_0()
            .button(
                Button::new("new-connect-button")
                    .outline()
                    .icon(Icon::new(IconName::Plus).mono().with_size(IconSize::Small))
                    .when(window.bounds().size.width > px(1000.0), |button| {
                        button.label(t!("Home.new_connection"))
                    })
                    .tooltip(home_shortcuts::new_connection_tooltip(cx))
                    .on_click(cx.listener(|home, _, window, cx| {
                        home.show_new_connection_dialog(None, window, cx)
                    })),
            )
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let group_home = home.clone();
                menu.item(
                    PopupMenuItem::new(t!("Workspace.new").to_string())
                        .icon(IconName::FolderOpen)
                        .on_click(move |_, window, cx| {
                            let sort_order = group_home.read(cx).workspaces.len() as i32;
                            show_workspace_dialog(
                                group_home.clone(),
                                WorkspaceDialogConfig {
                                    initial_sort_order: Some(sort_order),
                                    ..Default::default()
                                },
                                window,
                                cx,
                            );
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new(t!("Home.export_connections").to_string())
                        .icon(IconName::File)
                        .on_click(move |_, window, cx| {
                            prompt_export_connections(window, cx);
                        }),
                )
                // 所有产品共用同一个导入入口：迁移包或全量产品数据库。
                .item(
                    PopupMenuItem::new(t!("Home.import_connections").to_string())
                        .icon(IconName::Inbox)
                        .on_click(move |_, window, cx| {
                            app_kit::import::open_import_dialog(window, cx)
                        }),
                )
                .item(
                    PopupMenuItem::new(t!("Home.other_app_import").to_string())
                        .icon(IconName::Upload)
                        .on_click(move |_, window, cx| show_connection_import_window(window, cx)),
                )
            })
            .into_any_element()
    }
}

fn prompt_export_connections(window: &mut Window, cx: &mut App) {
    // 导出密码只用于加密迁移包里的连接凭据，不与主密钥混用；用户必须在导入端
    // 输入同一密码才能还原本机加密库中的密码/密钥。
    let password_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t!("Home.export_connections_password_label").to_string())
            .masked(true)
    });
    let confirm_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(t!("Home.export_connections_password_confirm_label").to_string())
            .masked(true)
    });
    let error_message = cx.new(|_| Option::<String>::None);

    let password_for_ok = password_input.clone();
    let confirm_for_ok = confirm_input.clone();
    let error_for_ok = error_message.clone();
    let password_for_render = password_input.clone();
    let confirm_for_render = confirm_input.clone();
    let error_for_render = error_message.clone();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let password_ok = password_for_ok.clone();
        let confirm_ok = confirm_for_ok.clone();
        let error_ok = error_for_ok.clone();

        dialog
            .title(t!("Home.export_connections_password_title").to_string())
            .width(px(520.))
            .confirm()
            .on_ok(move |_, window, cx: &mut App| -> bool {
                let password = password_ok.read(cx).value().trim().to_string();
                let confirm = confirm_ok.read(cx).value().trim().to_string();

                if password.is_empty() {
                    error_ok.update(cx, |message, cx| {
                        *message = Some(t!("Home.export_connections_password_empty").to_string());
                        cx.notify();
                    });
                    return false;
                }
                if password != confirm {
                    error_ok.update(cx, |message, cx| {
                        *message =
                            Some(t!("Home.export_connections_password_mismatch").to_string());
                        cx.notify();
                    });
                    return false;
                }

                match app_kit::import::export_bundle(cx, &password) {
                    Ok(json) => {
                        save_export_bundle(json, window, cx);
                        true
                    }
                    Err(error) => {
                        error_ok.update(cx, |message, cx| {
                            *message = Some(
                                t!("Home.export_connections_failed", error = error).to_string(),
                            );
                            cx.notify();
                        });
                        false
                    }
                }
            })
            .child(
                v_flex()
                    .gap_4()
                    .p_4()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("Home.export_connections_password_hint").to_string()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div().text_sm().flex_shrink_0().w(px(96.)).child(
                                    t!("Home.export_connections_password_label").to_string(),
                                ),
                            )
                            .child(Input::new(&password_for_render).mask_toggle().w_full()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(div().text_sm().flex_shrink_0().w(px(96.)).child(
                                t!("Home.export_connections_password_confirm_label").to_string(),
                            ))
                            .child(Input::new(&confirm_for_render).mask_toggle().w_full()),
                    )
                    .when_some(error_for_render.read(cx).clone(), |this, message| {
                        this.child(div().text_sm().text_color(cx.theme().danger).child(message))
                    }),
            )
    });
    password_input.update(cx, |input, cx| input.focus(window, cx));
}

/// 让用户选目录并写入迁移包；密码已经在弹窗里校验过。
fn save_export_bundle(json: String, window: &mut Window, cx: &mut App) {
    let future = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(
            t!("Home.export_connections_select_directory")
                .to_string()
                .into(),
        ),
    });
    window
        .spawn(cx, async move |cx| {
            let result = if let Ok(Ok(Some(paths))) = future.await {
                paths.into_iter().next().map(|directory| {
                    let path = directory.join(format!(
                        "navop-connections-{}.json",
                        Local::now().format("%Y%m%d-%H%M%S")
                    ));
                    std::fs::write(&path, json).map(|_| path)
                })
            } else {
                None
            };
            if let Some(result) = result {
                let _ = cx.update(|window, cx: &mut App| match result {
                    Ok(path) => window.push_notification(
                        t!("Home.export_connections_success", path = path.display()).to_string(),
                        cx,
                    ),
                    Err(error) => window.push_notification(
                        t!("Home.export_connections_failed", error = error).to_string(),
                        cx,
                    ),
                });
            }
        })
        .detach();
}
