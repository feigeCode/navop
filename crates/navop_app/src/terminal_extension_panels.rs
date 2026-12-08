//! 终端侧边栏的扩展面板宿主实现。
//!
//! 把 extension-runtime catalog 里的 `panels`（anchor = `terminal-sidebar`）
//! 经 when 过滤后交给 terminal_view 渲染；面板视图由 nsh 宿主
//! （`NshHost::open_panel`）创建——面板是同一 nsh app 的第二 surface。
//!
//! 面板属于某台终端，所以创建时要把这台终端的“当前连接”写进
//! `host.params.context`：页面据此锁定连接（服务器容器、服务器日志等
//! 直接读当前终端），不再自己提供切换连接的入口。

use std::sync::Arc;

use gpui::{AnyView, App, SharedString};
use one_core::when_clause::{WhenContext, evaluate};
use terminal_view::{SidebarTerminalPanelContext, TerminalExtensionPanelHost};

/// 终端扩展面板的 when 上下文键（求值输入）。
///
/// 目前侧栏构造时可用的只有连接形态；后续接入 cwd、会话状态等再扩。
fn when_context(connection_kind: Option<&str>) -> WhenContext {
    let mut context = serde_json::Map::new();
    if let Some(kind) = connection_kind {
        context.insert(
            "connection.kind".into(),
            serde_json::Value::String(kind.to_string()),
        );
    }
    WhenContext::from_json(serde_json::Value::Object(context))
}

/// `navop.app` 的终端扩展面板宿主。
pub(crate) struct NavopTerminalExtensionPanels;

impl TerminalExtensionPanelHost for NavopTerminalExtensionPanels {
    fn panels(
        &self,
        context: &SidebarTerminalPanelContext,
        cx: &App,
    ) -> Vec<terminal_view::SidebarExtensionPanelSpec> {
        let Some(catalog) = extension_runtime::global_catalog(cx) else {
            return Vec::new();
        };
        let when = when_context(context.connection_kind.as_deref());
        catalog
            .panels_for_anchor("terminal-sidebar")
            .into_iter()
            .filter(|panel| match &panel.when_clause {
                Some(clause) => evaluate(clause, &when).unwrap_or(false),
                None => true,
            })
            .map(|panel| terminal_view::SidebarExtensionPanelSpec {
                id: format!("{}:{}", panel.extension_id, panel.id),
                title: SharedString::new(panel.title.clone()),
                icon_path: panel.icon_path.clone(),
                order: panel.order,
                placement: crate::extension_panels::sidebar_placement(panel.placement),
            })
            .collect()
    }

    fn open_panel(
        &self,
        id: &str,
        context: &SidebarTerminalPanelContext,
        colors: &terminal_view::TerminalColors,
        cx: &mut App,
    ) -> Option<AnyView> {
        // id 形如 "{extension_id}:{panel_id}"；extension_id 自带点号，
        // 用 rsplit 取最后一个冒号前的整段。
        let (extension_id, panel_id) = id.rsplit_once(':')?;
        let host = cx.try_global::<universal_plugins::NshHost>()?.clone();
        // 面板跟随终端配色，而不是应用主题：侧栏和面板看起来是一体的。
        let theme = universal_plugins::nsh_terminal_theme(colors, cx);
        // 页面 `App.maximize()` 的落点：把请求路由回持有这个面板的终端侧栏，
        // 由它原地放大（铺满内容区），不重开页面、不新开页签。
        let panel_key = id.to_string();
        let maximize: universal_plugins::PanelMaximizeHandler =
            Arc::new(move |cx: &mut gpui::App| {
                terminal_view::request_sidebar_extension_panel_maximize(&panel_key, cx);
                terminal_view::is_sidebar_extension_panel_maximized(&panel_key, cx)
            });
        let panel = host.open_panel_with_theme(
            extension_id,
            panel_id,
            Some(context.launch_context()),
            None,
            Some(theme),
            Some(maximize),
            cx,
        )?;
        Some(panel.into())
    }

    fn update_panel_theme(
        &self,
        _id: &str,
        view: &AnyView,
        colors: &terminal_view::TerminalColors,
        cx: &mut App,
    ) {
        let Ok(panel) = view.clone().downcast::<universal_plugins::NshPanel>() else {
            return;
        };
        let theme = universal_plugins::nsh_terminal_theme(colors, cx);
        panel.update(cx, |panel, cx| panel.set_surface_theme(Some(theme), cx));
    }
}

/// 注册终端扩展面板宿主（app init 时调用一次）。
pub(crate) fn init_terminal_extension_panels(cx: &mut App) {
    terminal_view::init_sidebar_extension_panels(Arc::new(NavopTerminalExtensionPanels), cx);
}
