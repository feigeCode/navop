//! Built-in tools use a registry so contributions do not change the home menu.
//! Extension tools (`contributes.shellViews` with `surface: "toolbox"`) are
//! appended under their categories; connection-style extensions never appear
//! here — they belong to `contributes.connections`.
use crate::{home_tab::HomePage, navigation_applications::NavigationApplication};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::{
    ActiveTheme, Sizable, h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, PopupMenuItem},
    v_flex,
};
use one_assets::IconName;
use one_core::tab_container::{TabContent, TabContentEvent};
use rust_i18n::t;

pub(crate) mod shortcuts;
use shortcuts::ToolShortcutTarget;
pub(crate) use shortcuts::open_from_shortcut;

#[derive(Clone)]
pub(crate) struct ToolEntry {
    pub id: &'static str,
    pub title: SharedString,
    pub description: SharedString,
    pub icon: IconName,
    pub launch: ToolLaunch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolLaunch {
    OpenTab(NavigationApplication),
}

/// 扩展贡献的 toolbox shell 视图（surface: "toolbox"）。
pub(crate) struct ExtensionTool {
    pub extension_id: String,
    pub title: String,
    /// `contributes.shellApp.icon` 在扩展目录里的绝对路径。
    /// `None`/文件缺失时卡片退回内置占位图标。
    pub icon_path: Option<std::path::PathBuf>,
    pub description: Option<String>,
    pub category: String,
    pub keywords: Vec<String>,
}

impl ExtensionTool {
    /// title/description/keywords 对搜索词的大小写不敏感匹配。
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        self.title.to_lowercase().contains(&query)
            || self
                .description
                .as_deref()
                .is_some_and(|description| description.to_lowercase().contains(&query))
            || self
                .keywords
                .iter()
                .any(|keyword| keyword.to_lowercase().contains(&query))
    }
}

/// 从全局 runtime catalog 读取工具箱里的扩展 app（无连接、无面板的才有卡片）。
pub(crate) fn extension_tools(cx: &App) -> Vec<ExtensionTool> {
    // 没有 nsh 宿主时扩展 app 打不开，不展示只会弹警告的卡片。
    if !crate::nsh_ui_available() {
        return Vec::new();
    }
    let Some(catalog) = extension_runtime::global_catalog(cx) else {
        return Vec::new();
    };
    catalog
        .toolbox_apps()
        .into_iter()
        .map(|app| ExtensionTool {
            extension_id: app.extension_id.clone(),
            icon_path: app.icon_path.clone(),
            title: app.title.clone(),
            description: app.description.clone(),
            category: app.category.clone().unwrap_or_else(|| "general".into()),
            keywords: app.keywords.clone(),
        })
        .collect()
}

pub(crate) fn registered_tools(_cx: &App) -> Vec<ToolEntry> {
    builtin_tools()
}

fn builtin_tools() -> Vec<ToolEntry> {
    vec![ToolEntry {
        id: "json-formatter",
        title: t!("Home.json_formatter").into(),
        description: t!("Home.toolbox_json_description").into(),
        icon: IconName::Json,
        launch: ToolLaunch::OpenTab(NavigationApplication::JsonFormatter),
    }]
}

pub(crate) struct ToolboxTab {
    home: Entity<HomePage>,
    focus_handle: FocusHandle,
    search_input: Entity<InputState>,
    tool_search: String,
    shortcut_capture: Entity<shortcuts::ToolShortcutCaptureState>,
}
impl ToolboxTab {
    pub(crate) fn new(home: Entity<HomePage>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索工具…")
                .clean_on_escape()
        });
        cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.tool_search = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        let shortcut_capture = cx.new(|cx| shortcuts::ToolShortcutCaptureState::new(cx));
        cx.observe(&shortcut_capture, |_, _, cx| cx.notify())
            .detach();
        Self {
            home,
            focus_handle: cx.focus_handle(),
            search_input,
            tool_search: String::new(),
            shortcut_capture,
        }
    }
}
impl Focusable for ToolboxTab {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl EventEmitter<TabContentEvent> for ToolboxTab {}
impl TabContent for ToolboxTab {
    fn content_key(&self) -> &'static str {
        "Toolbox"
    }
    fn title(&self, _cx: &App) -> SharedString {
        t!("Home.toolbox").into()
    }
    fn icon(&self, _cx: &App) -> Option<gpui_component::Icon> {
        Some(IconName::LayoutDashboard.into())
    }
}
impl ToolboxTab {
    /// 内置工具卡片。
    fn render_tool_card(&self, tool: ToolEntry, cx: &Context<Self>) -> impl IntoElement {
        let home = self.home.clone();
        let menu_home = self.home.clone();
        let menu_tool = tool.clone();
        let target = ToolShortcutTarget::Builtin(tool.id.to_string());
        let shortcut_state = self.shortcut_capture.clone();
        let shortcut_badges = shortcuts::render_current_shortcuts(cx, &target);
        let has_shortcut = !shortcuts::current_shortcuts(cx, &target).is_empty();
        let accent = cx.theme().accent;
        let accent_soft = cx.theme().accent.opacity(0.12);
        v_flex()
            .id(SharedString::from(format!("tool-{}", tool.id)))
            .w(gpui::rems(18.0))
            .min_h(gpui::rems(7.5))
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .rounded(px(8.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .cursor_pointer()
            .hover(move |style| style.border_color(accent))
            .child(
                div()
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded(px(8.0))
                    .bg(accent_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui_component::Icon::new(tool.icon)
                            .with_size(one_ui::IconSize::Large)
                            .text_color(accent),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tool.title),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tool.description),
            )
            .when_some(shortcut_badges, |this, badges| this.child(badges))
            .on_click(move |_, window, cx| {
                let ToolLaunch::OpenTab(application) = tool.launch;
                home.update(cx, |home, cx| {
                    home.activate_navigation_application(application, window, cx)
                });
            })
            .context_menu(move |menu, _window, _cx| {
                let mut menu = menu
                    .item(
                        PopupMenuItem::new(t!("Home.toolbox_open").to_string()).on_click({
                            let home = menu_home.clone();
                            let tool = menu_tool.clone();
                            move |_, window, cx| {
                                let ToolLaunch::OpenTab(application) = tool.launch;
                                home.update(cx, |home, cx| {
                                    home.activate_navigation_application(application, window, cx)
                                });
                            }
                        }),
                    )
                    .item(
                        PopupMenuItem::new(t!("Home.toolbox_open_new_tab").to_string()).on_click({
                            let home = menu_home.clone();
                            let tool = menu_tool.clone();
                            move |_, window, cx| {
                                let ToolLaunch::OpenTab(application) = tool.launch;
                                home.update(cx, |home, cx| {
                                    home.open_navigation_application_in_new_tab(
                                        application,
                                        window,
                                        cx,
                                    )
                                });
                            }
                        }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(t!("Home.toolbox_bind_shortcut").to_string()).on_click(
                            {
                                let state = shortcut_state.clone();
                                let target = target.clone();
                                move |_, window, cx| {
                                    shortcuts::begin_capture(&state, target.clone(), window, cx)
                                }
                            },
                        ),
                    );
                if has_shortcut {
                    menu = menu.item(
                        PopupMenuItem::new(t!("Home.toolbox_clear_shortcut").to_string()).on_click(
                            {
                                let target = target.clone();
                                move |_, _, cx| shortcuts::clear_shortcut(&target, cx)
                            },
                        ),
                    );
                }
                menu
            })
    }

    /// 扩展工具卡片的图标：声明了且文件存在就用扩展自己的图标（原色），
    /// 否则退回内置占位图标。
    fn extension_tool_icon(
        icon_path: Option<&std::path::Path>,
        accent: gpui::Hsla,
    ) -> gpui_component::Icon {
        match icon_path {
            Some(path) if path.is_file() => gpui_component::Icon::default()
                .path(one_core::storage::connection_icon::local_icon_asset_path(
                    path,
                ))
                .color()
                .with_size(one_ui::IconSize::Large),
            _ => gpui_component::Icon::new(IconName::TableDesignTool)
                .with_size(one_ui::IconSize::Large)
                .text_color(accent),
        }
    }

    /// 扩展工具卡片（没有连接的 shell app）。
    fn render_extension_tool_card(
        &self,
        tool: &ExtensionTool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let accent = cx.theme().accent;
        let accent_soft = cx.theme().accent.opacity(0.12);
        let extension_id = tool.extension_id.clone();
        let menu_extension_id = tool.extension_id.clone();
        let target = ToolShortcutTarget::Extension(tool.extension_id.clone());
        let shortcut_state = self.shortcut_capture.clone();
        let shortcut_badges = shortcuts::render_current_shortcuts(cx, &target);
        let has_shortcut = !shortcuts::current_shortcuts(cx, &target).is_empty();
        v_flex()
            .id(SharedString::from(format!(
                "ext-tool-{}",
                tool.extension_id
            )))
            .w(gpui::rems(18.0))
            .min_h(gpui::rems(7.5))
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .rounded(px(8.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .cursor_pointer()
            .hover(move |style| style.border_color(accent))
            .child(
                div()
                    .w(px(32.0))
                    .h(px(32.0))
                    .rounded(px(8.0))
                    .bg(accent_soft)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Self::extension_tool_icon(tool.icon_path.as_deref(), accent)),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tool.title.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{}  ·  {}",
                        tool.category,
                        tool.description.clone().unwrap_or_default()
                    )),
            )
            .when_some(shortcut_badges, |this, badges| this.child(badges))
            .on_click(move |_, window, cx| {
                extension_view::open_shell_app(&extension_id, None, window, cx);
            })
            .context_menu(move |menu, _window, _cx| {
                let mut menu = menu
                    .item(
                        PopupMenuItem::new(t!("Home.toolbox_open").to_string()).on_click({
                            let id = menu_extension_id.clone();
                            move |_, window, cx| {
                                extension_view::open_shell_app(&id, None, window, cx);
                            }
                        }),
                    )
                    .item(
                        PopupMenuItem::new(t!("Home.toolbox_open_new_tab").to_string()).on_click({
                            let id = menu_extension_id.clone();
                            move |_, window, cx| {
                                extension_view::open_shell_app_in_new_tab(&id, None, window, cx);
                            }
                        }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new(t!("Home.toolbox_bind_shortcut").to_string()).on_click(
                            {
                                let state = shortcut_state.clone();
                                let target = target.clone();
                                move |_, window, cx| {
                                    shortcuts::begin_capture(&state, target.clone(), window, cx)
                                }
                            },
                        ),
                    );
                if has_shortcut {
                    menu = menu.item(
                        PopupMenuItem::new(t!("Home.toolbox_clear_shortcut").to_string()).on_click(
                            {
                                let target = target.clone();
                                move |_, _, cx| shortcuts::clear_shortcut(&target, cx)
                            },
                        ),
                    );
                }
                menu
            })
    }

    fn filtered_extension_tools(&self, cx: &Context<Self>) -> Vec<ExtensionTool> {
        extension_tools(cx)
            .into_iter()
            .filter(|tool| tool.matches(&self.tool_search))
            .collect()
    }

    /// 「更多工具」直接进入复合扩展市场。
    fn render_ghost_card(&self, cx: &Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        v_flex()
            .id("toolbox-more-tools")
            .w(gpui::rems(18.0))
            .min_h(gpui::rems(7.5))
            .flex_shrink_0()
            .p_4()
            .gap_2p5()
            .rounded(px(8.0))
            .border_1()
            .border_dashed()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .hover(move |style| style.border_color(accent))
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(38.0))
                    .h(px(38.0))
                    .rounded(px(10.0))
                    .bg(cx.theme().muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui_component::Icon::new(IconName::Plus)
                            .with_size(one_ui::IconSize::Large)
                            .text_color(muted),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(t!("Home.toolbox_more_tools").to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(t!("Home.toolbox_more_hint").to_string()),
            )
            .on_click(|_, window, cx| {
                crate::extension_panels::open_composite_marketplace(window, cx)
            })
    }
}

impl Render for ToolboxTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.tool_search.trim().to_lowercase();
        let builtin_tools = registered_tools(cx)
            .into_iter()
            .filter(|tool| {
                query.is_empty()
                    || tool.title.to_lowercase().contains(&query)
                    || tool.description.to_lowercase().contains(&query)
                    || tool.id.contains(&query)
            })
            .collect::<Vec<_>>();
        let extension_tools = self.filtered_extension_tools(cx);
        let has_results = !builtin_tools.is_empty() || !extension_tools.is_empty();
        let mut tools = h_flex().w_full().flex_wrap().gap_3();
        for tool in builtin_tools {
            tools = tools.child(self.render_tool_card(tool, cx));
        }
        for tool in &extension_tools {
            tools = tools.child(self.render_extension_tool_card(tool, cx));
        }
        if query.is_empty() {
            tools = tools.child(self.render_ghost_card(cx));
        }
        v_flex()
            .id("toolbox-content")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .px_8()
            .py_7()
            .bg(cx.theme().background)
            .child(
                div()
                    .text_xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .mb_2()
                    .child(t!("Home.toolbox").to_string()),
            )
            .child(
                h_flex()
                    .w_full()
                    .mb_6()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("Home.toolbox_description").to_string()),
                    )
                    .child(Input::new(&self.search_input).w(gpui::rems(18.0)).small()),
            )
            .when_some(
                shortcuts::render_capture(&self.shortcut_capture, cx),
                |container, capture| container.child(capture),
            )
            .when(has_results || query.is_empty(), |container| {
                container.child(tools)
            })
            .when(!has_results && !query.is_empty(), |container| {
                container.child(
                    v_flex()
                        .w_full()
                        .py_12()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("未找到工具"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("尝试搜索名称、描述、分类或关键词。"),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn builtin_registry_routes_json_to_the_existing_deduplicated_application() {
        let tools = builtin_tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].id, "json-formatter");
        assert_eq!(
            tools[0].launch,
            ToolLaunch::OpenTab(NavigationApplication::JsonFormatter)
        );
    }

    #[test]
    fn shortcut_action_ids_keep_builtin_and_extension_tools_separate() {
        assert_eq!(
            shortcuts::action_id(&shortcuts::ToolShortcutTarget::Builtin(
                "json-formatter".into()
            )),
            "toolbox.open.builtin.json-formatter"
        );
        assert_eq!(
            shortcuts::action_id(&shortcuts::ToolShortcutTarget::Extension(
                "com.example.hosts".into()
            )),
            "toolbox.open.extension.com.example.hosts"
        );
    }

    #[test]
    fn shortcut_capture_keeps_modifiers_and_ignores_modifier_only_keys() {
        let keystroke =
            gpui::Keystroke::parse_with_os("cmd-shift-j", one_core::keybindings::current_os())
                .unwrap();
        assert_eq!(
            shortcuts::shortcut_spec(&keystroke).as_deref(),
            Some("shift-cmd-j")
        );
        for modifier in ["shift", "ctrl", "alt", "cmd", "fn"] {
            let keystroke =
                gpui::Keystroke::parse_with_os(modifier, one_core::keybindings::current_os())
                    .unwrap();
            assert_eq!(
                shortcuts::shortcut_spec(&keystroke),
                None,
                "不能保存单独的修饰键 {modifier}"
            );
        }
        let control =
            gpui::Keystroke::parse_with_os("ctrl-alt-delete", one_core::keybindings::current_os())
                .unwrap();
        assert_eq!(
            shortcuts::shortcut_spec(&control).as_deref(),
            Some("ctrl-alt-delete")
        );
    }

    #[test]
    fn extension_tool_matches_searches_title_description_and_keywords() {
        let tool = ExtensionTool {
            extension_id: "com.example".into(),
            title: "Hosts Editor".into(),
            description: Some("Edit /etc/hosts".into()),
            category: "system".into(),
            keywords: vec!["dns".into(), "resolve".into()],
            icon_path: None,
        };
        assert!(tool.matches(""));
        assert!(tool.matches("HOSTS"));
        assert!(tool.matches("etc"));
        assert!(tool.matches("DNS"));
        assert!(!tool.matches("docker"));
    }

    #[test]
    fn extension_tool_shortcut_uses_unavailable_global_binding() {
        let target = shortcuts::ToolShortcutTarget::Extension("com.example.hosts".into());
        let keystroke = gpui::Keystroke::parse("ctrl-h").unwrap();
        let mut settings = one_core::settings::AppSettings::default();
        settings
            .custom_keybindings
            .insert("test.toggle".into(), vec!["ctrl-h".into()]);
        assert!(!shortcuts::is_shortcut_available(
            &settings, &target, &keystroke,
        ));
        settings.custom_keybindings.remove("test.toggle");
        settings
            .custom_keybindings
            .insert(shortcuts::action_id(&target), vec!["ctrl-h".into()]);
        assert!(shortcuts::is_shortcut_available(
            &settings, &target, &keystroke,
        ));
    }

    #[test]
    fn tool_shortcut_rejects_reserved_window_shortcuts() {
        let target = shortcuts::ToolShortcutTarget::Builtin("json-formatter".into());
        let settings = one_core::settings::AppSettings::default();
        for spec in if cfg!(target_os = "macos") {
            vec!["shift-escape", "cmd-w", "cmd-shift-w"]
        } else {
            vec!["shift-escape", "ctrl-shift-w", "ctrl-f4", "alt-shift-w"]
        } {
            let keystroke =
                gpui::Keystroke::parse_with_os(spec, one_core::keybindings::current_os()).unwrap();
            assert!(!shortcuts::is_shortcut_available(
                &settings, &target, &keystroke
            ));
        }
    }
}
