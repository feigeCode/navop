use super::{SidebarPanel, TerminalSidebar};
use crate::theme::TerminalColors;
use gpui::{
    Anchor, AnyElement, AnyView, App, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_component::{
    Sizable,
    button::ButtonVariants as _,
    h_flex,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use one_assets::IconName;
use one_core::dock::ToolDockLayout;
use one_core::sidebar_contribution::SidebarPlacement;
use one_ui::IconSize;
use one_ui::{IconButton, PanelHeader};
use rust_i18n::t;

/// 终端侧栏的三边停靠布局。模型与几何与工作台外壳共用 [`one_core::dock`]。
pub(crate) type TerminalToolDockLayout = ToolDockLayout<SidebarPanel>;

pub(crate) use one_core::dock::right_sidebar_width;

pub(crate) fn render_internal_tool_panel_frame(
    sidebar: Entity<TerminalSidebar>,
    panel: SidebarPanel,
    placement: SidebarPlacement,
    content: impl IntoElement,
    colors: TerminalColors,
    panel_header: Pixels,
    cx: &App,
) -> AnyElement {
    let needs_header = panel.needs_internal_tool_frame_header();

    v_flex()
        .debug_selector(move || format!("terminal-internal-tool-panel-{}", panel.local_id()))
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(colors.background)
        .border_1()
        .border_color(colors.border)
        .when(needs_header, |this| {
            this.child(render_internal_tool_panel_header(
                sidebar,
                panel,
                placement,
                colors,
                panel_header,
                cx,
            ))
        })
        .child(
            div()
                .debug_selector(|| "terminal-tool-panel-content".to_string())
                .flex_1()
                .when(needs_header, |this| this.pt(panel_header))
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(content),
        )
        .into_any_element()
}

fn render_internal_tool_panel_header(
    sidebar: Entity<TerminalSidebar>,
    panel: SidebarPanel,
    placement: SidebarPlacement,
    colors: TerminalColors,
    panel_header: Pixels,
    cx: &App,
) -> AnyElement {
    let title = panel.title();
    PanelHeader::new(SharedString::from(format!(
        "terminal-tool-header-{}",
        panel.local_id()
    )))
    .absolute()
    .top_0()
    .left_0()
    .right_0()
    .height(panel_header)
    .background(colors.muted)
    .border_color(colors.border)
    .leading(
        panel
            .icon()
            .with_size(IconSize::Micro)
            .flex_shrink_0()
            .text_color(colors.foreground),
    )
    .title(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_color(colors.foreground)
            .child(title),
    )
    .trailing(
        h_flex()
            .child(options_button(
                sidebar.clone(),
                panel,
                placement,
                &colors,
                cx,
            ))
            .child(close_button(sidebar, panel, &colors, cx)),
    )
    .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToolPanelMoveMenuOption {
    placement: SidebarPlacement,
    disabled: bool,
}

fn tool_panel_move_menu_options(current: SidebarPlacement) -> Vec<ToolPanelMoveMenuOption> {
    [
        SidebarPlacement::Left,
        SidebarPlacement::Right,
        SidebarPlacement::Bottom,
    ]
    .into_iter()
    .map(|placement| ToolPanelMoveMenuOption {
        placement,
        disabled: placement == current,
    })
    .collect()
}

fn placement_label(placement: SidebarPlacement) -> SharedString {
    match placement {
        SidebarPlacement::Left => t!("Sidebar.placement_left"),
        SidebarPlacement::Right => t!("Sidebar.placement_right"),
        SidebarPlacement::Bottom => t!("Sidebar.placement_bottom"),
    }
    .into()
}

fn placement_icon(placement: SidebarPlacement) -> IconName {
    match placement {
        SidebarPlacement::Left => IconName::PanelLeft,
        SidebarPlacement::Right => IconName::PanelRight,
        SidebarPlacement::Bottom => IconName::PanelBottom,
    }
}

fn options_button(
    sidebar: Entity<TerminalSidebar>,
    panel: SidebarPanel,
    placement: SidebarPlacement,
    colors: &TerminalColors,
    cx: &App,
) -> impl IntoElement {
    IconButton::new(
        SharedString::from(format!("terminal-tool-options-{}", panel.local_id())),
        IconName::Ellipsis,
    )
    .custom(colors.icon_button_variant(colors.foreground, cx))
    .tooltip(t!("Sidebar.panel_options").to_string())
    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
        build_options_menu(menu, sidebar.clone(), panel, placement, window, cx)
    })
}

fn close_button(
    sidebar: Entity<TerminalSidebar>,
    panel: SidebarPanel,
    colors: &TerminalColors,
    cx: &App,
) -> IconButton {
    IconButton::new(
        SharedString::from(format!("terminal-tool-close-{}", panel.local_id())),
        IconName::Close,
    )
    .custom(colors.icon_button_variant(colors.foreground, cx))
    .tooltip(t!("Sidebar.close_panel").to_string())
    .on_click(move |_, _window, cx| {
        sidebar.update(cx, |sidebar, cx| sidebar.close_tool(panel, cx));
    })
}

fn build_options_menu(
    menu: PopupMenu,
    sidebar: Entity<TerminalSidebar>,
    panel: SidebarPanel,
    placement: SidebarPlacement,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let move_sidebar = sidebar.clone();
    let remove_sidebar = sidebar.clone();

    menu.min_w(px(220.0))
        .submenu_with_icon(
            Some(IconName::PanelRight.into()),
            t!("Sidebar.move_to").to_string(),
            window,
            cx,
            move |submenu, _window, _cx| {
                tool_panel_move_menu_options(placement).into_iter().fold(
                    submenu,
                    |submenu, option| {
                        let sidebar = move_sidebar.clone();
                        submenu.item(
                            PopupMenuItem::new(placement_label(option.placement))
                                .icon(placement_icon(option.placement))
                                .checked(option.disabled)
                                .disabled(option.disabled)
                                .on_click(move |_, _, cx| {
                                    sidebar.update(cx, |sidebar, cx| {
                                        sidebar.move_tool(panel, option.placement, cx);
                                    });
                                }),
                        )
                    },
                )
            },
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("Sidebar.remove_from_sidebar").to_string())
                .icon(IconName::Close)
                .on_click(move |_, _, cx| {
                    remove_sidebar.update(cx, |sidebar, cx| {
                        sidebar.close_tool(panel, cx);
                    });
                }),
        )
}

/// 扩展面板的外框：标题 + 移动菜单 + 关闭。
///
/// 内嵌模式的 `TerminalView` 与工作区模式（`WorkspacePane`）共用这一份，
/// 后者没有 `TerminalView` 可借，所以只依赖 `sidebar` 实体。
pub(crate) fn render_extension_tool_panel_frame(
    sidebar: Entity<TerminalSidebar>,
    id: SharedString,
    placement: SidebarPlacement,
    content: AnyView,
    colors: TerminalColors,
    cx: &App,
) -> AnyElement {
    let title = sidebar
        .read(cx)
        .extension_panel_title(&id)
        .unwrap_or_else(|| id.clone());
    let panel_header = one_ui::theme_geometry().layout.panel_header;
    // 放大是侧栏级状态：同一个页面实例铺满内容区，不换 surface。
    let maximized = sidebar
        .read(cx)
        .maximized_extension_panel()
        .is_some_and(|maximized| maximized == &id);

    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        // 和内建面板同一个外框：没有边线时面板与终端是两片同色区域，
        // 拖动分隔条找不到着力点（分隔条本身只有一条细带）。
        .bg(colors.background)
        .border_1()
        .border_color(colors.border)
        .child(
            h_flex()
                .flex_shrink_0()
                .h(panel_header)
                .items_center()
                .justify_between()
                .px_2()
                .bg(colors.muted)
                .border_b_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .truncate()
                        .child(title),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(extension_maximize_button(
                            sidebar.clone(),
                            id.clone(),
                            maximized,
                            &colors,
                            cx,
                        ))
                        .child(extension_options_button(
                            sidebar.clone(),
                            id.clone(),
                            placement,
                            &colors,
                            cx,
                        ))
                        .child(extension_close_button(sidebar, id, &colors, cx)),
                ),
        )
        .child(div().flex_1().min_h_0().overflow_hidden().child(content))
        .into_any_element()
}

/// 放大 / 还原按钮：放大后面板铺满终端内容区。
///
/// 提示框没走 `IconButton::tooltip`：那条路的弹层底色来自应用主题（浅色主题
/// 是白底），悬在终端的深色面板上很刺眼；这里按终端配色自己画，并挂在
/// 外层 `div` 的 `tooltip` 上（`Container` 的样式不会影响内部按钮）。
fn extension_maximize_button(
    sidebar: Entity<TerminalSidebar>,
    id: SharedString,
    maximized: bool,
    colors: &TerminalColors,
    cx: &App,
) -> AnyElement {
    let tooltip = if maximized {
        t!("Sidebar.restore_panel")
    } else {
        t!("Sidebar.maximize_panel")
    }
    .to_string();
    let tooltip_background = colors.background;
    let tooltip_foreground = colors.foreground;
    let tooltip_border = colors.border;
    let wrapper_id = SharedString::from(format!("terminal-ext-maximize-wrap-{id}"));
    let button = IconButton::new(
        SharedString::from(format!("terminal-ext-maximize-{id}")),
        if maximized {
            // 还原：两个箭头向里收（lucide minimize-2），和放大时向外展开成对。
            IconName::Minimize
        } else {
            // 放大用“面板展开”的方框箭头：maximize-2 的两支斜箭头和还原用的
            // minimize-2 在 16px 下几乎同形，用户分不出哪个是放大。
            IconName::PanelRightOpen
        },
    )
    .custom(colors.icon_button_variant(colors.foreground, cx))
    .on_click(move |_, _, cx| {
        let id = id.clone();
        sidebar.update(cx, |sidebar, cx| {
            sidebar.toggle_extension_panel_maximized(&id, cx);
        });
    });
    div()
        .id(wrapper_id)
        .debug_selector(|| "terminal-ext-maximize".to_string())
        .child(button)
        .tooltip(move |window, cx| {
            Tooltip::new(tooltip.clone())
                .bg(tooltip_background)
                .text_color(tooltip_foreground)
                .border_color(tooltip_border)
                .build(window, cx)
        })
        .into_any_element()
}

fn extension_options_button(
    sidebar: Entity<TerminalSidebar>,
    id: SharedString,
    placement: SidebarPlacement,
    colors: &TerminalColors,
    cx: &App,
) -> impl IntoElement {
    IconButton::new(
        SharedString::from(format!("terminal-ext-options-{id}")),
        IconName::Ellipsis,
    )
    .custom(colors.icon_button_variant(colors.foreground, cx))
    .tooltip(t!("Sidebar.panel_options").to_string())
    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
        build_extension_options_menu(menu, sidebar.clone(), id.clone(), placement, window, cx)
    })
}

fn extension_close_button(
    sidebar: Entity<TerminalSidebar>,
    id: SharedString,
    colors: &TerminalColors,
    cx: &App,
) -> IconButton {
    IconButton::new(
        SharedString::from(format!("terminal-ext-close-{id}")),
        IconName::Close,
    )
    .custom(colors.icon_button_variant(colors.foreground, cx))
    .tooltip(t!("Sidebar.close_panel").to_string())
    .on_click(move |_, _window, cx| {
        sidebar.update(cx, |sidebar, cx| {
            sidebar.close_extension_panel(&id, cx);
        });
    })
}

fn build_extension_options_menu(
    menu: PopupMenu,
    sidebar: Entity<TerminalSidebar>,
    id: SharedString,
    placement: SidebarPlacement,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let move_sidebar = sidebar.clone();
    let move_id = id.clone();
    let remove_sidebar = sidebar.clone();
    let remove_id = id.clone();

    menu.min_w(px(220.0))
        .submenu_with_icon(
            Some(IconName::PanelRight.into()),
            t!("Sidebar.move_to").to_string(),
            window,
            cx,
            move |submenu, _window, _cx| {
                [
                    SidebarPlacement::Left,
                    SidebarPlacement::Right,
                    SidebarPlacement::Bottom,
                ]
                .into_iter()
                .fold(submenu, |submenu, target| {
                    let sidebar = move_sidebar.clone();
                    let id = move_id.clone();
                    submenu.item(
                        PopupMenuItem::new(placement_label(target))
                            .icon(placement_icon(target))
                            .checked(target == placement)
                            .disabled(target == placement)
                            .on_click(move |_, _, cx| {
                                sidebar.update(cx, |sidebar, cx| {
                                    sidebar.move_extension_panel(&id, target, cx);
                                });
                            }),
                    )
                })
            },
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("Sidebar.remove_from_sidebar").to_string())
                .icon(IconName::Close)
                .on_click(move |_, _, cx| {
                    remove_sidebar.update(cx, |sidebar, cx| {
                        sidebar.close_extension_panel(&remove_id, cx);
                    });
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;
    use one_core::layout::TOOLBAR_WIDTH;

    #[test]
    fn layout_maps_open_panels_to_edges() {
        let layout = TerminalToolDockLayout::from_open_panels([
            (SidebarPanel::Settings, SidebarPlacement::Left),
            (SidebarPanel::AiChat, SidebarPlacement::Bottom),
            (SidebarPanel::FileManager, SidebarPlacement::Right),
        ]);

        assert_eq!(Some(SidebarPanel::Settings), layout.left);
        assert_eq!(Some(SidebarPanel::FileManager), layout.right);
        assert_eq!(Some(SidebarPanel::AiChat), layout.bottom);
    }

    #[test]
    fn right_region_keeps_toolbar_width_without_right_panel() {
        let layout = TerminalToolDockLayout::from_open_panels([(
            SidebarPanel::Settings,
            SidebarPlacement::Left,
        )]);

        assert_eq!(
            TOOLBAR_WIDTH,
            one_core::dock::dock_region_width(&layout, px(420.0))
        );
    }

    #[test]
    fn right_region_includes_panel_and_toolbar_when_right_panel_is_open() {
        let layout = TerminalToolDockLayout::from_open_panels([(
            SidebarPanel::AiChat,
            SidebarPlacement::Right,
        )]);

        assert_eq!(
            px(420.0) + TOOLBAR_WIDTH,
            one_core::dock::dock_region_width(&layout, px(420.0))
        );
    }

    #[test]
    fn right_sidebar_resize_excludes_toolbar_width() {
        assert_eq!(px(256.0), right_sidebar_width(px(1000.0), px(700.0)));
    }

    #[test]
    fn layout_preserves_all_three_edges() {
        let layout = TerminalToolDockLayout::from_open_panels([
            (SidebarPanel::Settings, SidebarPlacement::Left),
            (SidebarPanel::AiChat, SidebarPlacement::Right),
            (SidebarPanel::HistoryCommand, SidebarPlacement::Bottom),
        ]);

        assert_eq!(Some(SidebarPanel::Settings), layout.left);
        assert_eq!(Some(SidebarPanel::AiChat), layout.right);
        assert_eq!(Some(SidebarPanel::HistoryCommand), layout.bottom);
    }

    #[test]
    fn move_menu_options_disable_current_placement() {
        let options = tool_panel_move_menu_options(SidebarPlacement::Right);

        assert_eq!(
            vec![
                (SidebarPlacement::Left, false),
                (SidebarPlacement::Right, true),
                (SidebarPlacement::Bottom, false),
            ],
            options
                .iter()
                .map(|option| (option.placement, option.disabled))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn internal_tool_panel_title_claims_remaining_header_width() {
        let source = include_str!("tool_dock.rs").replace("\r\n", "\n");
        let header_start = source
            .find("fn render_internal_tool_panel_header")
            .expect("internal tool panel header renderer");
        let options_start = source[header_start..]
            .find("fn options_button")
            .map(|offset| header_start + offset)
            .expect("tool panel options button");
        let header_source = &source[header_start..options_start];

        assert!(
            header_source.contains(
                ".title(\n        div()\n            .flex_1()\n            .min_w_0()\n            .truncate()"
            ),
            "rich panel titles must claim the remaining header width before truncating"
        );
    }
}
