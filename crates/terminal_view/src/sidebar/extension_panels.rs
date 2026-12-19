//! 终端侧边栏的扩展面板注入点。
//!
//! terminal_view 不依赖扩展运行时（extension-runtime / universal-plugins），
//! 扩展面板由宿主（navop_app）在启动时经 [`TerminalExtensionPanelHost`]
//! 注入：宿主负责清单过滤（anchor/when）、图标解析与面板视图的创建；
//! 终端侧栏只拿到“已过滤的面板规格”负责渲染与停靠。
//!
//! 参照 `broadcast_registry` 的全局注册表模式。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AnyView, App, Entity, SharedString, WeakEntity};
use one_core::sidebar_contribution::SidebarPlacement;

use crate::TerminalColors;
use crate::sidebar::TerminalSidebar;

/// 扩展面板规格：宿主已按 anchor/when 过滤、按 order 排序后的条目。
#[derive(Clone, Debug)]
pub struct ExtensionPanelSpec {
    /// 面板全局唯一键，宿主用 `"{extension_id}:{panel_id}"` 形式。
    pub id: String,
    /// 工具栏与面板标题显示的标题。
    pub title: SharedString,
    /// 面板图标资产的绝对路径（可选）。
    pub icon_path: Option<PathBuf>,
    /// 排序权重（清单 `panels[].order`，越小越靠前）。
    pub order: i64,
    /// 默认停靠位置（清单 `panels[].placement`），只在面板首次出现时生效；
    /// 用户之后手动移动过的位置优先。
    pub placement: SidebarPlacement,
}

/// 面板所在的「当前连接」上下文。
///
/// 终端侧栏属于某一台终端（本地的或 SSH 的），扩展面板因此天然绑定
/// 那台终端的连接，而不是让用户在一个面板里再挑一次连接。侧栏在打开
/// 面板 / 过滤面板时把这份上下文交给宿主，宿主写进 `host.params.context`，
/// 页面从 `params.context` 读——切连接只发生在终端层，面板只跟随。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalPanelContext {
    /// 当前终端的会话 id（即 `Terminal.list()` 的 `sessionId`）。
    ///
    /// 终端尚未连上时为空；SSH 重连后会话 id 会变，所以页面还要用
    /// `connection_id` 兜底重新定位。
    pub session_id: Option<String>,
    /// 当前终端所属的连接 id；本地终端为空。
    pub connection_id: Option<i64>,
    /// 连接形态（`Local` / `Ssh`），与 `TerminalSession.kind` 同源。
    pub connection_kind: Option<String>,
    /// 连接标签（连接名或主机名），只在会话查询拿不到标题时兜底展示。
    pub label: Option<String>,
}

impl TerminalPanelContext {
    /// 写进 `host.params.context` 的启动上下文。
    ///
    /// 字段名与 `navop.terminal` 的 `TerminalSession` 对齐：`sessionId` 定位精确
    /// 会话，`connectionId` 在 SSH 重连换掉会话 id 后仍能找回同一台机器。
    /// 页面只认这一份上下文，不再自己挑连接。
    pub fn launch_context(&self) -> serde_json::Value {
        let mut payload = serde_json::Map::new();
        if let Some(session_id) = self.session_id.as_deref() {
            payload.insert("sessionId".into(), session_id.into());
        }
        if let Some(connection_id) = self.connection_id {
            payload.insert("connectionId".into(), connection_id.into());
        }
        if let Some(kind) = self.connection_kind.as_deref() {
            payload.insert("connectionKind".into(), kind.into());
        }
        if let Some(label) = self.label.as_deref() {
            payload.insert("label".into(), label.into());
        }
        serde_json::Value::Object(payload)
    }
}

/// 终端扩展面板宿主：由 navop_app 实现。
pub trait TerminalExtensionPanelHost: Send + Sync {
    /// 当前可用的扩展面板（已按 when 过滤、按 order 排序）。
    fn panels(&self, context: &TerminalPanelContext, cx: &App) -> Vec<ExtensionPanelSpec>;

    /// 打开（或创建）指定面板的视图。首次打开时创建，之后复用同一实体。
    ///
    /// `context` 是面板所属终端的当前连接：页面据此锁定连接，不再提供切换。
    /// `colors` 是终端自己的色板：面板要按它渲染，跟终端看起来是一体的。
    fn open_panel(
        &self,
        id: &str,
        context: &TerminalPanelContext,
        colors: &TerminalColors,
        cx: &mut App,
    ) -> Option<AnyView>;

    /// 终端配色变化（主题 / 窗口透明度）后，同步已打开面板的配色。
    ///
    /// 默认实现什么都不做：不依赖终端色板的面板无需关心。
    fn update_panel_theme(
        &self,
        _id: &str,
        _view: &AnyView,
        _colors: &TerminalColors,
        _cx: &mut App,
    ) {
    }
}

/// 活着的终端侧栏：放大请求按面板 id 找到面板所属的那个侧栏。
///
/// 面板页面（nsh）只能报“我是 {@code panel_id}”，宿主侧需要把请求落到
/// 持有这个面板的那份侧栏上；同一进程里可能同时开着多个终端侧栏。
#[derive(Default)]
struct LiveTerminalSidebars(Vec<WeakEntity<TerminalSidebar>>);

impl gpui::Global for LiveTerminalSidebars {}

/// 侧栏创建时登记自己（放大请求据此路由）。
pub fn register_terminal_sidebar(sidebar: Entity<TerminalSidebar>, cx: &mut App) {
    let mut live = cx
        .try_global::<LiveTerminalSidebars>()
        .map(|live| live.0.clone())
        .unwrap_or_default();
    live.retain(|existing| existing.upgrade().is_some());
    if !live
        .iter()
        .any(|existing| existing.upgrade().as_ref() == Some(&sidebar))
    {
        live.push(sidebar.downgrade());
    }
    cx.set_global(LiveTerminalSidebars(live));
}

/// 请求把某个扩展面板原地放大 / 还原。
///
/// 面板页面调 `App.maximize()`（`navop.app` 能力面）时走到这里：
/// 面板铺满终端内容区、复用同一个页面实例，不重连、不新开页签。
/// 指定扩展面板当前是否处于原地放大状态（页面按钮据此换图标）。
pub fn is_extension_panel_maximized(panel_id: &str, cx: &App) -> bool {
    cx.try_global::<LiveTerminalSidebars>()
        .map(|live| {
            live.0
                .iter()
                .filter_map(|weak| weak.upgrade())
                .find(|sidebar| sidebar.read(cx).is_extension_panel_open(panel_id))
                .is_some_and(|sidebar| {
                    sidebar
                        .read(cx)
                        .maximized_extension_panel()
                        .is_some_and(|maximized| maximized.as_ref() == panel_id)
                })
        })
        .unwrap_or(false)
}

pub fn request_extension_panel_maximize(panel_id: &str, cx: &mut App) {
    let sidebars: Vec<_> = cx
        .try_global::<LiveTerminalSidebars>()
        .map(|live| live.0.iter().filter_map(|weak| weak.upgrade()).collect())
        .unwrap_or_default();
    for sidebar in sidebars {
        if sidebar.read(cx).is_extension_panel_open(panel_id) {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.toggle_extension_panel_maximized(panel_id, cx);
            });
            return;
        }
    }
}

/// 全局注册表：持有宿主实现。
struct GlobalTerminalExtensionPanels(Arc<dyn TerminalExtensionPanelHost>);

impl gpui::Global for GlobalTerminalExtensionPanels {}

/// 注册终端扩展面板宿主（navop_app 启动时调用一次）。
pub fn init_terminal_extension_panels(host: Arc<dyn TerminalExtensionPanelHost>, cx: &mut App) {
    cx.set_global(GlobalTerminalExtensionPanels(host));
}

/// 读取当前注册的扩展面板规格（未注册返回空）。
pub fn terminal_extension_panel_specs(
    context: &TerminalPanelContext,
    cx: &App,
) -> Vec<ExtensionPanelSpec> {
    match cx.try_global::<GlobalTerminalExtensionPanels>() {
        Some(global) => global.0.panels(context, cx),
        None => Vec::new(),
    }
}

/// 请求宿主打开指定扩展面板视图（未注册返回 None）。
pub fn open_terminal_extension_panel(
    id: &str,
    context: &TerminalPanelContext,
    colors: &TerminalColors,
    cx: &mut App,
) -> Option<AnyView> {
    let host = cx
        .try_global::<GlobalTerminalExtensionPanels>()
        .map(|global| global.0.clone())?;
    host.open_panel(id, context, colors, cx)
}

/// 通知宿主刷新已打开扩展面板的主题（终端色板变化时调用）。
pub fn update_terminal_extension_panel_theme(
    id: &str,
    view: &AnyView,
    colors: &TerminalColors,
    cx: &mut App,
) {
    let host = cx
        .try_global::<GlobalTerminalExtensionPanels>()
        .map(|global| global.0.clone());
    if let Some(host) = host {
        host.update_panel_theme(id, view, colors, cx);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use gpui::{
        AnyView, App, AppContext as _, Context, IntoElement, Render, TestAppContext, Window, div,
        hsla,
    };

    use super::{
        ExtensionPanelSpec, TerminalExtensionPanelHost, TerminalPanelContext,
        init_terminal_extension_panels, update_terminal_extension_panel_theme,
    };
    use crate::TerminalColors;

    struct DummyView;

    impl Render for DummyView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct RecordingHost {
        updates: Arc<AtomicUsize>,
    }

    impl TerminalExtensionPanelHost for RecordingHost {
        fn panels(&self, _: &TerminalPanelContext, _: &App) -> Vec<ExtensionPanelSpec> {
            Vec::new()
        }

        fn open_panel(
            &self,
            _: &str,
            _: &TerminalPanelContext,
            _: &TerminalColors,
            _: &mut App,
        ) -> Option<AnyView> {
            None
        }

        fn update_panel_theme(&self, _: &str, _: &AnyView, _: &TerminalColors, _: &mut App) {
            self.updates.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[gpui::test]
    fn theme_updates_are_forwarded_to_open_panels(cx: &mut TestAppContext) {
        let updates = Arc::new(AtomicUsize::new(0));
        cx.update(|cx| {
            init_terminal_extension_panels(
                Arc::new(RecordingHost {
                    updates: updates.clone(),
                }),
                cx,
            );
            let view: AnyView = cx.new(|_| DummyView).into();
            let color = hsla(0., 0., 0.5, 0.6);
            let colors = TerminalColors {
                background: color,
                foreground: color,
                muted: color,
                muted_foreground: color,
                border: color,
                accent: color,
                accent_foreground: color,
            };
            update_terminal_extension_panel_theme("ext:panel", &view, &colors, cx);
        });

        assert_eq!(1, updates.load(Ordering::Relaxed));
    }

    #[test]
    fn launch_context_carries_the_terminal_connection() {
        let context = TerminalPanelContext {
            session_id: Some("ssh-terminal-7-abc".into()),
            connection_id: Some(7),
            connection_kind: Some("Ssh".into()),
            label: Some("prod".into()),
        };
        assert_eq!(
            context.launch_context(),
            serde_json::json!({
                "sessionId": "ssh-terminal-7-abc",
                "connectionId": 7,
                "connectionKind": "Ssh",
                "label": "prod",
            })
        );
    }

    #[test]
    fn launch_context_omits_missing_fields() {
        // 本地终端没有连接 id；终端还没连上时连会话 id 也没有。
        let local = TerminalPanelContext {
            session_id: Some("local-terminal-abc".into()),
            connection_id: None,
            connection_kind: Some("Local".into()),
            label: Some("本地终端".into()),
        };
        assert_eq!(
            local.launch_context(),
            serde_json::json!({
                "sessionId": "local-terminal-abc",
                "connectionKind": "Local",
                "label": "本地终端",
            })
        );
        assert_eq!(
            TerminalPanelContext::default().launch_context(),
            serde_json::json!({})
        );
    }
}
