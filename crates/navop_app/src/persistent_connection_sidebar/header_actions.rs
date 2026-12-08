use gpui::{Anchor, AnyElement, Entity, IntoElement};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use one_assets::IconName;
use one_ui::{IconButton, IconButtonRole};
use rust_i18n::t;

use super::{PersistentConnectionSidebar, SidebarPalette};
use crate::home::home_workspace_filter::{WorkspaceDialogConfig, show_workspace_dialog};

impl PersistentConnectionSidebar {
    pub(super) fn header_new_connection_button(&self) -> AnyElement {
        let home = self.home_page.clone();
        IconButton::new("persistent-new-connection", IconName::Plus)
            .role(IconButtonRole::Compact)
            .tooltip(t!("Home.new_connection"))
            .on_click(move |_, window, cx| {
                home.update(cx, |home, cx| {
                    home.show_new_connection_dialog(None, window, cx);
                });
            })
            .into_any_element()
    }

    pub(super) fn header_new_workspace_button(&self) -> AnyElement {
        let home = self.home_page.clone();
        IconButton::new("persistent-new-root-group", IconName::NewFolder)
            .role(IconButtonRole::Compact)
            .tooltip(t!("Workspace.new"))
            .on_click(move |_, window, cx| {
                let sort_order = home.read(cx).workspaces.len() as i32;
                show_workspace_dialog(
                    home.clone(),
                    WorkspaceDialogConfig {
                        initial_sort_order: Some(sort_order),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
            })
            .into_any_element()
    }

    pub(super) fn header_refresh_button(&self) -> AnyElement {
        let home = self.home_page.clone();
        IconButton::new("persistent-refresh-connections", IconName::Refresh)
            .role(IconButtonRole::Compact)
            .tooltip(t!("Home.refresh"))
            .on_click(move |_, _, cx| {
                home.update(cx, |home, cx| home.refresh_local_home_data(cx));
            })
            .into_any_element()
    }

    pub(super) fn header_toggle_all_groups_button(
        &self,
        palette: SidebarPalette,
        cx: &gpui::Context<Self>,
    ) -> AnyElement {
        let expand = self.all_groups_collapsed(cx);
        let view = cx.entity();
        IconButton::new(
            "persistent-toggle-all-groups",
            if expand {
                IconName::ChevronDown
            } else {
                IconName::ChevronsUpDown
            },
        )
        .role(IconButtonRole::Compact)
        .text_color(palette.foreground)
        .tooltip(if expand {
            t!("Home.expand_all").to_string()
        } else {
            t!("Connection.collapse_all").to_string()
        })
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.toggle_all_groups_collapsed(cx));
        })
        .into_any_element()
    }

    pub(super) fn header_actions_menu(
        &self,
        view: Entity<Self>,
        palette: SidebarPalette,
        cx: &gpui::Context<Self>,
    ) -> AnyElement {
        let context = HeaderActionsContext {
            view,
            home: self.home_page.clone(),
            hide_empty_workspaces: self.hide_empty_workspaces,
            auto_hide_tree: self.auto_hide_tree,
            batch_active: self.home_page.read(cx).batch_mode_active(),
        };
        IconButton::new("persistent-header-actions-menu", IconName::Ellipsis)
            .role(IconButtonRole::Compact)
            .text_color(palette.foreground)
            .tooltip(t!("Common.more"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                build_header_actions_menu(menu, &context)
            })
            .into_any_element()
    }
}

struct HeaderActionsContext {
    view: Entity<PersistentConnectionSidebar>,
    home: Entity<crate::home_tab::HomePage>,
    hide_empty_workspaces: bool,
    auto_hide_tree: bool,
    batch_active: bool,
}

fn build_header_actions_menu(menu: PopupMenu, context: &HeaderActionsContext) -> PopupMenu {
    menu.item(auto_hide_tree_item(context))
        .item(batch_mode_item(context))
        .separator()
        .item(hide_empty_workspaces_item(context))
}

fn auto_hide_tree_item(context: &HeaderActionsContext) -> PopupMenuItem {
    let view = context.view.clone();
    let auto_hide_tree = context.auto_hide_tree;
    PopupMenuItem::new(t!("Connection.auto_hide_tree").to_string())
        .icon(IconName::Pin)
        .checked(auto_hide_tree)
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| {
                this.set_auto_hide_tree(!auto_hide_tree, cx);
            });
        })
}

fn batch_mode_item(context: &HeaderActionsContext) -> PopupMenuItem {
    let home = context.home.clone();
    let batch_active = context.batch_active;
    PopupMenuItem::new(t!("Connection.batch_operations").to_string())
        .icon(IconName::ListChecks)
        .checked(batch_active)
        .on_click(move |_, _, cx| {
            home.update(cx, |home, cx| {
                home.set_batch_mode(!batch_active, cx);
            });
        })
}

fn hide_empty_workspaces_item(context: &HeaderActionsContext) -> PopupMenuItem {
    let view = context.view.clone();
    let hide_empty_workspaces = context.hide_empty_workspaces;
    PopupMenuItem::new(t!("Connection.hide_empty_workspaces").to_string())
        .icon(IconName::EyeOff)
        .checked(hide_empty_workspaces)
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| {
                this.set_hide_empty_workspaces(!hide_empty_workspaces, cx);
            });
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn overflow_menu_contains_connection_header_actions() {
        let source = include_str!("header_actions.rs");
        let implementation = source.split("#[cfg(test)]").next().unwrap();
        let menu = implementation
            .split("fn build_header_actions_menu")
            .nth(1)
            .expect("更多菜单构建函数应存在");
        assert!(implementation.contains("persistent-header-actions-menu"));
        assert!(!implementation.contains("view.read(cx)"));
        assert!(menu.contains("Connection.auto_hide_tree"));
        assert!(menu.contains("Connection.batch_operations"));
        assert!(menu.contains("Connection.hide_empty_workspaces"));
        assert!(!menu.contains("Connection.collapse_all"));
        assert!(!menu.contains("Workspace.new"));
        assert!(!menu.contains("Home.refresh"));
    }
}
