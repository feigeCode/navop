//! 工作台外壳：会话导航 + 中心区 + 左右底三处停靠 + 工具条。
//!
//! 外壳不持有业务会话：面板以 [`WorkbenchPanelEntry`] 注入，外壳只负责切换、
//! 停靠、折叠与布局落盘；面板之间不互相持有。落位语义在 [`super::state`]，
//! 本模块只做渲染与状态编排。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{
    AnyView, AppContext as _, Context, Entity, FocusHandle, SharedString, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use one_core::settings::AppSettings;

use super::state::{WorkbenchPanelKind, WorkbenchPlacement, WorkbenchState, WorkbenchTab};
use crate::theme::AgentChatTheme;
use crate::{DefaultAgentChatPanel, DefaultAgentChatPanelEvent};

mod impls;
mod nav;
mod widgets;

/// 侧边停靠面板的默认宽度。
const DOCK_PANEL_WIDTH: f32 = 400.0;
/// 底部停靠面板的默认高度。
const DOCK_PANEL_HEIGHT: f32 = 260.0;
const PANEL_HEADER_HEIGHT: f32 = 36.0;
/// 未分组会话在折叠表里的键（与 `WorkspaceGroup` 的 `root: None` 对应）。
pub(super) const GROUP_KEY_UNGROUPED: &str = "ungrouped";

/// 面板视图的取得方式。
pub(super) enum WorkbenchPanelSource {
    /// 宿主直接给了实例。
    Ready(AnyView),
    /// 宿主只给了工厂：面板第一次真正显示时才建视图。
    ///
    /// 这条路径是给「建实例就有副作用」的面板用的（典型是终端：建 `TerminalView`
    /// 就会拉起 PTY 子进程）。宿主注入后外壳不预建，等到布局真的把该面板摆到
    /// 屏幕上才调用一次工厂。
    Lazy(Box<dyn Fn(&std::path::Path, &mut Window, &mut gpui::App) -> AnyView + 'static>),
}

/// 一次注入给外壳的面板。
pub struct WorkbenchPanelEntry {
    pub kind: WorkbenchPanelKind,
    pub(super) source: WorkbenchPanelSource,
}

impl WorkbenchPanelEntry {
    pub fn new(kind: WorkbenchPanelKind, view: impl Into<AnyView>) -> Self {
        Self {
            kind,
            source: WorkbenchPanelSource::Ready(view.into()),
        }
    }

    /// 懒注入：面板第一次被布局显示时才调用 `factory` 建视图。
    ///
    /// `factory` 的入参是当前工作区根目录，与 [`WorkbenchShell::set_panel_factory`]
    /// 一致；未设置工作区根目录时传入空路径。
    pub fn lazy(
        kind: WorkbenchPanelKind,
        factory: impl Fn(&std::path::Path, &mut Window, &mut gpui::App) -> AnyView + 'static,
    ) -> Self {
        Self {
            kind,
            source: WorkbenchPanelSource::Lazy(Box::new(factory)),
        }
    }
}

/// 外壳构造参数。
pub struct WorkbenchShellConfig {
    pub panels: Vec<WorkbenchPanelEntry>,
    /// 外部自绘会话导航；`None` 时改用 `session_source` 的内建列表。
    pub session_nav: Option<AnyView>,
    /// 会话来源面板；提供后外壳直接渲染会话列表并订阅其刷新。
    pub session_source: Option<Entity<DefaultAgentChatPanel>>,
    /// 初始布局（含面板落位与会话栏折叠）。宿主通常由持久化设置还原。
    pub initial_state: WorkbenchState,
    /// 主题覆盖；`None` 时取 `cx.theme()`。
    pub theme: Option<AgentChatTheme>,
    pub subscriptions: Vec<Subscription>,
    /// 当前工作区根目录；仅用于在顶部常显，切换由宿主驱动。
    pub workspace_root: Option<std::path::PathBuf>,
}

pub struct WorkbenchShell {
    pub(super) state: WorkbenchState,
    /// 面板视图，按标签实例身份存放。宿主注入的初始面板用 `seq = 0`；
    /// 多例面板（终端）的新实例由 `panel_factory` 创建后以新标签身份入表。
    pub(super) panels: HashMap<WorkbenchTab, AnyView>,
    /// 有稳定业务 id 的动态实例（子代理）→ 页签身份。
    pub(super) custom_tab_ids: HashMap<String, WorkbenchTab>,
    /// 动态实例的页签名，例如 researcher / reviewer。
    pub(super) custom_tab_titles: HashMap<WorkbenchTab, SharedString>,
    /// 尚未实体化的懒面板：标签身份 -> 工厂。首次显示时从这张表里取走并建视图。
    pub(super) lazy_panels: HashMap<
        WorkbenchTab,
        Box<dyn Fn(&std::path::Path, &mut Window, &mut gpui::App) -> AnyView + 'static>,
    >,
    pub(super) nav: Option<AnyView>,
    pub(super) session_source: Option<Entity<DefaultAgentChatPanel>>,
    /// 会话导航是否交由外壳之外的唯一宿主挂载。
    pub(super) external_session_nav: bool,
    pub(super) external_session_nav_toggle:
        Option<std::rc::Rc<dyn Fn(&gpui::Window, &mut gpui::App)>>,
    /// 会话搜索框；仅内建会话列表（`session_source`）存在时创建。
    pub(super) search_input: Option<Entity<InputState>>,
    /// 搜索串（已同步自 `search_input`）。
    pub(super) search_query: String,
    pub(super) theme: Option<AgentChatTheme>,
    pub(super) tab_closeable: bool,
    pub(super) focus_handle: FocusHandle,
    /// 当前工作区根目录；`None` 表示宿主未提供。
    pub(super) workspace_root: Option<std::path::PathBuf>,
    /// 宿主注入的工作区选择动作（弹目录选择器并切换根）。
    pub(super) workspace_picker: Option<Box<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    /// 宿主注入的工作区切换动作（把 explorer 等宿主侧视图切到指定根，
    /// 经 `RootChanged` 级联回外壳与聊天面板）。侧栏分组的新建/选择依赖它。
    pub(super) workspace_switcher: Option<Box<dyn Fn(&std::path::Path, &mut gpui::App) + 'static>>,
    /// 宿主注入的多例面板工厂：为「新建页签」创建新实例视图（如新终端）。
    /// 入参为当前工作区根目录。未注入时多例面板的新建页签退化为定位。
    pub(super) panel_factory:
        Option<Box<dyn Fn(&std::path::Path, &mut Window, &mut gpui::App) -> AnyView + 'static>>,
    /// 宽度拖拽时落盘的节流时间戳（拖拽每帧都会触发，不能每帧写盘）。
    pub(super) last_width_persist: Option<Instant>,
    /// 收起的工作区分组（键为组根目录或 `ungrouped`）。仅会话内记忆：
    /// 折叠是浏览姿势，不值得落盘，也不该跨工作区串味。
    pub(super) collapsed_groups: HashSet<String>,
    /// 「新建页签」选择面板是否打开。虚拟页签：不进 `WorkbenchState`、
    /// 不落盘，点选面板后即关闭。
    pub(super) picker_open: bool,
    pub(super) _subscriptions: Vec<Subscription>,
}

impl WorkbenchShell {
    /// 会话来源面板（内建会话列表的数据源）；外部自绘导航时可能是 `None`。
    pub fn session_source(&self) -> Option<&Entity<DefaultAgentChatPanel>> {
        self.session_source.as_ref()
    }

    pub fn new(config: WorkbenchShellConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let WorkbenchShellConfig {
            panels,
            session_nav,
            session_source,
            initial_state,
            theme,
            subscriptions: mut external_subscriptions,
            workspace_root,
        } = config;
        let mut subscriptions = Vec::new();
        subscriptions.append(&mut external_subscriptions);
        if let Some(source) = session_source.as_ref() {
            subscriptions.push(cx.observe(source, |_this, _, cx| cx.notify()));
            // 面板把内层视图的事件转发成自己的事件，而 `emit` 不会触发
            // `observe`（那只跟 `notify` 走）。外挂会话栏的「执行中」指示依赖
            // 一轮开始/结束这两个事件，所以这里显式订阅一次。
            subscriptions.push(
                cx.subscribe(source, |_this, _, _: &DefaultAgentChatPanelEvent, cx| {
                    cx.notify()
                }),
            );
        }

        // 左右侧栏开关下沉到会话面板工具条（agent 切换器两侧），外壳不再有
        // 独立顶栏。动作经外壳弱引用回调，状态由外壳实时提供。
        if let Some(source) = session_source.as_ref() {
            let shell = cx.entity().downgrade();
            let shell_right_state = shell.clone();
            let shell_right_action = shell.clone();
            source.update(cx, |panel, cx| {
                panel.set_workbench_toggles(
                    crate::agent_view::WorkbenchSidebarToggles {
                        right_open: std::sync::Arc::new(move |cx| {
                            shell_right_state
                                .upgrade()
                                .map(|shell| shell.read(cx).state().right_sidebar_open())
                                .unwrap_or(false)
                        }),
                        toggle_right: std::sync::Arc::new(move |window, cx| {
                            if let Some(shell) = shell_right_action.upgrade() {
                                shell
                                    .update(cx, |shell, cx| shell.toggle_right_sidebar(window, cx));
                            }
                        }),
                    },
                    cx,
                );
            });
        }

        // 内建会话列表才有搜索：外部注入的导航视图自带交互，外壳不掺和。
        let (search_input, search_query) = match session_source.as_ref() {
            Some(_) => {
                let input = cx.new(|cx| InputState::new(window, cx));
                subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    |this, input, event: &InputEvent, _window, cx| {
                        if let InputEvent::Change = event {
                            this.search_query = input.read(cx).text().to_string();
                            cx.notify();
                        }
                    },
                ));
                (Some(input), String::new())
            }
            None => (None, String::new()),
        };

        // 懒面板只登记工厂，视图等真的显示时再建。
        let mut materialized: HashMap<WorkbenchTab, AnyView> = HashMap::new();
        let mut lazy_panels = HashMap::new();
        for entry in panels {
            let tab = WorkbenchTab::new(entry.kind);
            match entry.source {
                WorkbenchPanelSource::Ready(view) => {
                    materialized.insert(tab, view);
                }
                WorkbenchPanelSource::Lazy(factory) => {
                    lazy_panels.insert(tab, factory);
                }
            }
        }

        Self {
            state: initial_state,
            panels: materialized,
            custom_tab_ids: HashMap::new(),
            custom_tab_titles: HashMap::new(),
            lazy_panels,
            nav: session_nav,
            session_source,
            external_session_nav: false,
            external_session_nav_toggle: None,
            search_input,
            search_query,
            theme,
            tab_closeable: true,
            focus_handle: cx.focus_handle(),
            workspace_root,
            workspace_picker: None,
            workspace_switcher: None,
            panel_factory: None,
            last_width_persist: None,
            collapsed_groups: HashSet::new(),
            picker_open: false,
            _subscriptions: subscriptions,
        }
    }

    /// 宿主在根目录变化后同步显示；不参与任何面板状态。
    pub fn set_workspace_root(&mut self, root: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.workspace_root.as_ref() == Some(&root) {
            return;
        }
        self.workspace_root = Some(root.clone());
        // 用户显式切回该工作区 = 想看到它；从「已移除」名单里恢复。
        if self.state.unhide_workspace(&root.to_string_lossy()) {
            self.persist_layout(cx);
        }
        cx.notify();
    }

    /// 注入「选择工作区」动作；点击顶部工作区标签时触发。
    pub fn set_workspace_picker(
        &mut self,
        picker: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.workspace_picker = Some(Box::new(picker));
        cx.notify();
    }

    /// 当前工作区根目录；宿主未提供时为 `None`。
    pub fn workspace_root(&self) -> Option<&std::path::Path> {
        self.workspace_root.as_deref()
    }

    /// 上下文栏的工作区选择：会话已有消息就在目标工作区新建对话，否则切换根。
    ///
    /// 与侧栏分组菜单的语义保持一致（见 [`Self::create_session_in_workspace`]），
    /// 区别只是入口从左侧导航搬到了输入框下方。
    pub fn open_workspace_from_composer(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        let has_messages = self
            .session_source
            .as_ref()
            .is_some_and(|panel| panel.read(cx).current_session_has_messages(cx));
        if has_messages {
            self.create_session_in_workspace(root, cx);
        } else {
            self.switch_to_workspace(root, cx);
        }
    }

    /// 注入输入框下方上下文栏的数据源（工作区 / 分支 / Worktree）。
    ///
    /// 外壳只做转发：真实语义（切根、切分支、建 worktree）在宿主侧，与
    /// [`Self::set_workspace_picker`] / [`Self::set_workspace_switcher`] 的分工一致。
    /// `source` 里的动作闭包通常自持外壳弱引用，所以宿主应在拿到外壳实体后调用。
    pub fn set_composer_context_source(
        &mut self,
        source: crate::agent_view::ComposerContextSource,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.session_source.clone() {
            panel.update(cx, |panel, cx| {
                panel.set_composer_context_source(source, cx)
            });
        }
        cx.notify();
    }

    /// 让会话面板重新向宿主取一次上下文栏快照（分支 / worktree 改动后调用）。
    ///
    /// 调用点无一例外是 `shell.update(cx, |shell, cx| shell.refresh_composer_context(cx))`
    /// —— 调用期间外壳已被租借，因此宿主注入的快照闭包（[`ComposerContextSource::snapshot`]）
    /// 不得反过来读外壳实体，否则就是 GPUI 的双重租借。
    pub fn refresh_composer_context(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = self.session_source.clone() {
            panel.update(cx, |panel, cx| panel.refresh_composer_context(cx));
        }
    }

    /// 打开宿主注入的目录选择器。
    ///
    /// 回调借用 `&mut Context` 自持（原实现用 `Vec` 里的 `take`/回填），
    /// 便于在菜单项回调里安全调用：那里拿到的是 `&mut App`，
    /// 只有经 `Entity::update` 才能在借用窗口的同时改动外壳状态。
    pub fn open_workspace_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picker) = self.workspace_picker.take() {
            (picker)(window, cx);
            self.workspace_picker = Some(picker);
        }
    }

    /// 注入「切换到指定工作区」动作。侧栏分组的新建对话 / 选择跨工作区会话
    /// 时调用；宿主应把 explorer 等切到该根（`RootChanged` 会级联回外壳）。
    pub fn set_workspace_switcher(
        &mut self,
        switcher: impl Fn(&std::path::Path, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.workspace_switcher = Some(Box::new(switcher));
        cx.notify();
    }

    /// 切换到指定工作区（经宿主级联）。返回是否发出了切换。
    pub fn switch_to_workspace(&mut self, root: &std::path::Path, cx: &mut Context<Self>) -> bool {
        if self.workspace_root.as_deref() == Some(root) {
            return false;
        }
        match self.workspace_switcher.as_ref() {
            Some(switcher) => {
                switcher(root, cx);
                true
            }
            None => false,
        }
    }

    /// 在指定工作区新建对话：先经宿主切根（级联同步），再开新会话。
    /// 新会话的归属在首次落盘时定格为该工作区。
    pub fn create_session_in_workspace(&mut self, root: &std::path::Path, cx: &mut Context<Self>) {
        self.switch_to_workspace(root, cx);
        if let Some(panel) = self.session_source.clone() {
            panel.update(cx, |panel, cx| panel.create_session(cx));
        }
    }

    /// 打开侧栏列表里的会话；若它属于另一个工作区，先经宿主切根。
    pub fn open_session_from_list(
        &mut self,
        uid: &str,
        workspace_root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(root) = workspace_root
            && self.workspace_root.as_deref() != Some(std::path::Path::new(root))
        {
            self.switch_to_workspace(std::path::Path::new(root), cx);
        }
        if let Some(panel) = self.session_source.clone() {
            panel.update(cx, |panel, cx| panel.select_session(uid, cx));
        }
        self.restore_composer_focus(window, cx);
    }

    /// 侧栏分组「...」菜单：把该工作区从侧栏移除。
    ///
    /// 分组由会话归属派生，隐藏必须记名单落盘；用户显式切回该工作区时恢复
    /// （见 [`Self::set_workspace_root`]）。
    pub fn hide_workspace_group(
        &mut self,
        root: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.state.hide_workspace(root);
        self.commit(changed, cx);
        if changed {
            self.restore_composer_focus(window, cx);
        }
    }

    /// 侧栏分组「...」菜单：归档该工作区里超过 `days` 天没动静的会话。
    pub fn archive_inactive_sessions(&mut self, root: &str, days: u64, cx: &mut Context<Self>) {
        let Some(panel) = self.session_source.clone() else {
            return;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_secs() as i64)
            .unwrap_or(0);
        let cutoff = now.saturating_sub((days.saturating_mul(24 * 3600)) as i64);
        panel.update(cx, |panel, cx| {
            let stale: Vec<String> = panel
                .session_summaries(cx)
                .into_iter()
                .filter(|summary| {
                    summary.workspace_root.as_deref() == Some(root) && summary.updated_at < cutoff
                })
                .map(|summary| summary.id.to_string())
                .collect();
            for uid in stale {
                panel.archive_session(&uid, cx);
            }
        });
    }

    /// 顶栏右侧栏开关：无标签时展开即打开第一个可用面板；有标签时在
    /// 收起/展开间切换；放大中先退出放大。
    pub fn toggle_right_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let right_was_open = self.state.right_sidebar_open();
        if self.state.right_maximized() {
            let changed = self.state.toggle_right_maximized();
            self.commit(changed, cx);
        } else if self.state.right_tabs().is_empty() && !self.state.right_collapsed() {
            let kind = WorkbenchPanelKind::DOCKABLE
                .into_iter()
                .find(|kind| self.has_panel(*kind));
            if let Some(kind) = kind {
                self.open_panel(kind, WorkbenchPlacement::Right, cx);
            }
        } else {
            let collapsed = !self.state.right_collapsed();
            let changed = self.state.set_right_collapsed(collapsed);
            self.commit(changed, cx);
        }
        if right_was_open && !self.state.right_sidebar_open() {
            self.restore_composer_focus(window, cx);
        }
    }

    /// 右侧标签组「放大占满」开关。
    pub fn toggle_right_maximized(&mut self, cx: &mut Context<Self>) {
        let changed = self.state.toggle_right_maximized();
        self.commit(changed, cx);
    }

    /// 追加一个由宿主在构造之后创建的订阅（外壳创建早于其依赖时使用）。
    pub fn add_subscription(&mut self, subscription: Subscription, cx: &mut Context<Self>) {
        self._subscriptions.push(subscription);
        cx.notify();
    }

    /// 作为标签页内容时是否允许关闭。
    pub fn with_tab_closeable(mut self, closeable: bool) -> Self {
        self.tab_closeable = closeable;
        self
    }

    fn has_nav(&self) -> bool {
        self.nav.is_some() || self.session_source.is_some()
    }

    pub fn state(&self) -> &WorkbenchState {
        &self.state
    }

    pub fn has_panel(&self, kind: WorkbenchPanelKind) -> bool {
        self.panels
            .keys()
            .chain(self.lazy_panels.keys())
            .any(|tab| tab.kind == kind)
    }

    pub fn has_session_nav(&self) -> bool {
        self.nav.is_some()
    }

    /// 将会话导航借给外部宿主；切换宿主时保留导航及其全部会话状态。
    pub fn set_external_session_nav(&mut self, external: bool, cx: &mut Context<Self>) {
        if self.external_session_nav == external {
            return;
        }
        self.external_session_nav = external;
        cx.notify();
    }

    pub fn set_external_session_nav_toggle_handler(
        &mut self,
        handler: Option<std::rc::Rc<dyn Fn(&gpui::Window, &mut gpui::App)>>,
    ) {
        self.external_session_nav_toggle = handler;
    }

    pub fn set_panel(&mut self, kind: WorkbenchPanelKind, view: AnyView, cx: &mut Context<Self>) {
        let tab = WorkbenchTab::new(kind);
        // 宿主显式给了实例，懒工厂就没用了。
        self.lazy_panels.remove(&tab);
        self.panels.insert(tab, view);
        cx.notify();
    }

    /// 把「当前布局真正会显示」的懒面板实体化。
    ///
    /// 在渲染开头调用：只有落在中心/左/底单槽或右侧激活标签上的面板才算显示，
    /// 藏在标签组未激活位置、或在收起侧栏里的面板一律不建实例。
    pub(super) fn materialize_visible_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.visible_lazy_tab() else {
            return;
        };
        let Some(factory) = self.lazy_panels.remove(&tab) else {
            return;
        };
        let root = self.workspace_root.clone().unwrap_or_default();
        let view = factory(&root, window, cx);
        self.panels.insert(tab, view);
    }

    /// 当前布局里可见、但还没有实例的懒面板（至多一个：每帧只实体化一个，
    /// 避免一帧里建多个重面板）。
    pub(super) fn visible_lazy_tab(&self) -> Option<WorkbenchTab> {
        if self.lazy_panels.is_empty() {
            return None;
        }
        self.state
            .visible_tabs()
            .into_iter()
            .find(|tab| self.lazy_panels.contains_key(tab))
    }

    /// 注入多例面板工厂：为「新建页签」创建新实例视图（如新终端）。
    /// 入参为外壳当前的工作区根目录。
    pub fn set_panel_factory(
        &mut self,
        factory: impl Fn(&std::path::Path, &mut Window, &mut gpui::App) -> AnyView + 'static,
        cx: &mut Context<Self>,
    ) {
        self.panel_factory = Some(Box::new(factory));
        cx.notify();
    }

    /// 工具条与面板头共用的唯一入口。
    ///
    /// 页签模型：rail / 工具条打开的面板一律进右侧标签组并激活；已在其他
    /// 落位（左/底/中心）的面板会被摘下来放进标签组。单例面板重复打开
    /// 只会定位；多例面板走定位语义（新建实例见 [`Self::pick_panel`]）。
    pub fn activate_panel(&mut self, kind: WorkbenchPanelKind, cx: &mut Context<Self>) {
        let changed = if self.state.placement_of(kind) == Some(WorkbenchPlacement::Right)
            && self.state.right_active().map(|tab| tab.kind) == Some(kind)
        {
            false
        } else {
            self.state.open(kind, WorkbenchPlacement::Right)
        };
        self.commit(changed, cx);
    }

    /// 就地把面板带到前台，不改变它的落位。
    ///
    /// 与 [`Self::activate_panel`]（一律收进右侧标签组）不同：已打开的面板
    /// 保持原落位——右侧选它的页签，左/底/中心单槽本就可见；未打开才打开
    /// 到右侧标签组。右侧组若处于收起态则顺带展开。
    pub fn reveal_panel(&mut self, kind: WorkbenchPanelKind, cx: &mut Context<Self>) {
        if self.state.is_open(kind) {
            let mut changed = false;
            if self.state.placement_of(kind) == Some(WorkbenchPlacement::Right) {
                changed |= self.state.set_right_active(kind);
            }
            if self.state.right_collapsed() {
                changed |= self.state.set_right_collapsed(false);
            }
            self.commit(changed, cx);
        } else {
            self.activate_panel(kind, cx);
        }
    }

    /// 在普通右侧栏里显示面板，不继承此前的「放大占满」状态。
    ///
    /// 用于子代理这类从对话里打开、需要与对话并排阅读的内容。显式的放大按钮
    /// 仍然可以再次占满；这里只保证入口本身不会把对话区突然遮掉。
    pub fn reveal_panel_in_sidebar(&mut self, kind: WorkbenchPanelKind, cx: &mut Context<Self>) {
        if self.state.right_maximized() {
            let changed = self.state.toggle_right_maximized();
            self.commit(changed, cx);
        }
        self.reveal_panel(kind, cx);
    }

    /// 按稳定实例 id 打开或定位右侧页签，并强制展开普通侧栏。
    ///
    /// 子代理以 `会话 id + 子代理 id` 作为实例 id：多个子代理并存独立页签，
    /// 重复点击同一个只更新内容并定位过去，不会无限新增同名页签。
    pub fn reveal_panel_instance_in_sidebar(
        &mut self,
        instance_id: String,
        title: SharedString,
        view: AnyView,
        cx: &mut Context<Self>,
    ) {
        self.custom_tab_ids
            .retain(|_, tab| self.state.right_tabs().contains(tab));
        self.custom_tab_titles
            .retain(|tab, _| self.state.right_tabs().contains(tab));
        let existing = self.custom_tab_ids.get(&instance_id).copied();
        let tab = existing.unwrap_or_else(|| {
            self.state
                .open_new_tab(WorkbenchPanelKind::Subagent)
                .expect("子代理页签可停靠")
        });
        self.custom_tab_ids.insert(instance_id, tab);
        self.custom_tab_titles.insert(tab, title);
        self.panels.insert(tab, view);

        let mut changed = true; // 新视图已插入，即使页签身份没变也要重绘。
        changed |= self.state.set_right_active_tab(tab);
        if self.state.right_collapsed() {
            changed |= self.state.set_right_collapsed(false);
        }
        if self.state.right_maximized() {
            changed |= self.state.toggle_right_maximized();
        }
        self.commit(changed, cx);
    }

    /// 把面板打开到指定落位（右侧即为加入标签组）。
    pub fn open_panel(
        &mut self,
        kind: WorkbenchPanelKind,
        placement: WorkbenchPlacement,
        cx: &mut Context<Self>,
    ) {
        let changed = self.state.open(kind, placement);
        self.commit(changed, cx);
    }

    /// 从所有落位关闭面板。
    pub fn close_panel(
        &mut self,
        kind: WorkbenchPanelKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.state.close(kind);
        self.commit(changed, cx);
        if changed {
            self.restore_composer_focus(window, cx);
        }
    }

    /// 选中右侧标签组里的某个面板（定位到它的第一个实例）。
    pub fn select_right_tab(&mut self, kind: WorkbenchPanelKind, cx: &mut Context<Self>) {
        let changed = self.state.set_right_active(kind);
        self.commit(changed, cx);
    }

    /// 选中右侧标签组里的某个具体实例（点击标签时用）。
    pub fn select_right_tab_instance(&mut self, tab: WorkbenchTab, cx: &mut Context<Self>) {
        let changed = self.state.set_right_active_tab(tab);
        self.commit(changed, cx);
    }

    /// 关闭右侧标签组里的一个具体实例（标签上的 X）。
    pub fn close_right_tab_instance(
        &mut self,
        tab: WorkbenchTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.state.close_tab(tab);
        self.commit(changed, cx);
        if changed {
            self.restore_composer_focus(window, cx);
        }
    }

    /// 把面板移到下一个落位；顺序与 [`WorkbenchPlacement::CYCLE`] 一致。
    pub fn cycle_panel_placement(&mut self, kind: WorkbenchPanelKind, cx: &mut Context<Self>) {
        let changed = self.state.cycle_placement(kind);
        self.commit(changed, cx);
    }

    /// 会话导航栏当前的折叠状态；外部托管时导航栏不在工作台里，恒为展开。
    pub fn session_nav_collapsed(&self) -> bool {
        !self.external_session_nav && self.state.nav_collapsed()
    }

    /// 按宿主外壳的开关状态设置会话导航栏折叠，返回是否真的变了。
    pub fn set_session_nav_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.external_session_nav {
            return;
        }
        let changed = self.state.set_nav_collapsed(collapsed);
        self.commit(changed, cx);
    }

    pub fn toggle_session_nav(&mut self, window: &gpui::Window, cx: &mut Context<Self>) {
        tracing::info!(
            target: "navop_app::ai_nav",
            external = self.external_session_nav,
            has_handler = self.external_session_nav_toggle.is_some(),
            has_nav = self.has_nav(),
            collapsed = self.state.nav_collapsed(),
            "切换 AI 会话侧栏"
        );
        if self.external_session_nav {
            if let Some(handler) = &self.external_session_nav_toggle {
                handler(window, cx);
            }
            return;
        }
        let changed = self.state.toggle_nav();
        self.commit(changed, cx);
    }

    /// 切换工作区分组的展开/收起。`key` 为组根目录字符串，未分组传
    /// [`GROUP_KEY_UNGROUPED`]。
    pub fn toggle_workspace_group(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed_groups.remove(key) {
            self.collapsed_groups.insert(key.to_string());
        }
        cx.notify();
    }

    /// 该工作区分组当前是否被收起。
    pub fn group_collapsed(&self, key: &str) -> bool {
        self.collapsed_groups.contains(key)
    }

    /// 打开/关闭「新建页签」选择面板（虚拟页签）。
    pub fn toggle_tab_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_open = !self.picker_open;
        if self.picker_open && self.state.right_collapsed() {
            // 从收起态点 +：先展开右侧组，否则选择面板看不见。
            let changed = self.state.set_right_collapsed(false);
            self.commit(changed, cx);
        }
        if !self.picker_open {
            self.restore_composer_focus(window, cx);
        }
        cx.notify();
    }

    /// 关闭「新建页签」选择面板（点选面板 / 点 X 时调用）。
    pub fn close_tab_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.picker_open {
            return;
        }
        self.picker_open = false;
        self.restore_composer_focus(window, cx);
        cx.notify();
    }

    /// 从选择面板打开一个面板：当前页签即变为该功能，选择面板随之关闭。
    ///
    /// 多例面板（终端等）不走定位：每次点选都经工厂创建一个新实例并作为
    /// 新标签打开。工厂未注入时退化为定位语义。
    pub fn pick_panel(
        &mut self,
        kind: WorkbenchPanelKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker_open = false;
        if kind.multi_instance() {
            self.open_new_instance_tab(kind, window, cx);
        } else {
            self.activate_panel(kind, cx);
        }
        // 标签选择器只是导航入口；关闭它不能把焦点从刚打开的终端等面板抢走。
    }

    /// 为多例面板创建一个新实例标签。
    fn open_new_instance_tab(
        &mut self,
        kind: WorkbenchPanelKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(factory) = self.panel_factory.as_ref() else {
            self.activate_panel(kind, cx);
            return;
        };
        let root = self
            .workspace_root
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let Some(tab) = self.state.open_new_tab(kind) else {
            return;
        };
        let view = factory(&root, window, cx);
        self.panels.insert(tab, view);
        self.commit(true, cx);
    }

    /// 拖拽调宽：立即重绘；落盘按 [`WIDTH_PERSIST_THROTTLE`] 节流，
    /// 拖拽中的中间值不值得每帧写盘。
    pub fn set_nav_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.state.set_nav_width(width) {
            self.persist_width_throttled(cx);
            cx.notify();
        }
    }

    pub fn set_right_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.state.set_right_width(width) {
            self.persist_width_throttled(cx);
            cx.notify();
        }
    }

    const fn width_persist_throttle() -> Duration {
        Duration::from_millis(250)
    }

    fn persist_width_throttled(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let due = self
            .last_width_persist
            .is_none_or(|last| now.duration_since(last) >= Self::width_persist_throttle());
        if due {
            self.last_width_persist = Some(now);
            self.persist_layout(cx);
        }
    }

    /// 关闭临时界面后优先回到当前会话输入框；尚未创建聊天视图时退回外壳。
    fn restore_composer_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let composer_focused = self
            .session_source
            .clone()
            .is_some_and(|panel| panel.update(cx, |panel, cx| panel.focus_composer(window, cx)));
        if !composer_focused {
            self.focus_handle.focus(window, cx);
        }
    }

    /// 状态变更的统一出口：落盘 + 重绘。
    fn commit(&mut self, changed: bool, cx: &mut Context<Self>) {
        if !changed {
            return;
        }
        self.persist_layout(cx);
        // 工具条上的侧栏开关图标由外壳状态驱动，面板得跟着重绘一次，
        // 否则点外壳侧的「放大」后工具条图标会停在旧状态。
        if let Some(panel) = self.session_source.clone() {
            panel.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// 布局变化立刻落盘。
    ///
    /// 没有全局设置时直接跳过：单元测试不会因为一次点击就去改用户真实的配置文件。
    fn persist_layout(&self, cx: &mut Context<Self>) {
        if cx.try_global::<AppSettings>().is_none() {
            return;
        }
        let layout = self.state.to_settings();
        AppSettings::update_and_save(cx, |settings| {
            settings.ai_chat.workbench_layout = layout;
        });
    }

    fn snapshot(&self, cx: &gpui::App) -> AgentChatTheme {
        self.theme
            .clone()
            .unwrap_or_else(|| AgentChatTheme::from_app(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Render, TestAppContext, WindowOptions, div};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 测试用最薄视图：只用来占住 `AnyView` 的位置。
    struct DummyPanel;

    impl Render for DummyPanel {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> impl gpui::IntoElement {
            div()
        }
    }

    fn config(panels: Vec<WorkbenchPanelEntry>) -> WorkbenchShellConfig {
        WorkbenchShellConfig {
            panels,
            session_nav: None,
            session_source: None,
            initial_state: WorkbenchState::new(WorkbenchPanelKind::Chat),
            theme: None,
            subscriptions: Vec::new(),
            workspace_root: Some(std::path::PathBuf::from("/tmp/navop-workbench-test")),
        }
    }

    #[gpui::test]
    fn lazy_panel_is_built_only_when_the_layout_shows_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let builds = Arc::new(AtomicUsize::new(0));
                let counter = builds.clone();
                let chat = cx.new(|_| DummyPanel);
                let shell = cx.new(|cx| {
                    WorkbenchShell::new(
                        config(vec![
                            WorkbenchPanelEntry::new(WorkbenchPanelKind::Chat, chat),
                            WorkbenchPanelEntry::lazy(
                                WorkbenchPanelKind::Terminal,
                                move |_root, _window, cx| {
                                    counter.fetch_add(1, Ordering::Relaxed);
                                    cx.new(|_| DummyPanel).into()
                                },
                            ),
                        ]),
                        window,
                        cx,
                    )
                });

                let terminal = WorkbenchTab::new(WorkbenchPanelKind::Terminal);
                assert_eq!(0, builds.load(Ordering::Relaxed), "没显示就不该建视图");
                assert!(!shell.read(cx).panels.contains_key(&terminal));
                assert!(shell.read(cx).lazy_panels.contains_key(&terminal));

                // 布局里终端不可见时，实体化入口什么都不做。
                shell.update(cx, |shell, cx| shell.materialize_visible_panel(window, cx));
                assert_eq!(0, builds.load(Ordering::Relaxed));
                assert!(!shell.read(cx).panels.contains_key(&terminal));

                // 把它摆到右侧并激活：下一次渲染开头实体化，且只建一次。
                shell.update(cx, |shell, cx| {
                    shell.reveal_panel(WorkbenchPanelKind::Terminal, cx)
                });
                shell.update(cx, |shell, cx| shell.materialize_visible_panel(window, cx));
                assert_eq!(1, builds.load(Ordering::Relaxed));
                assert!(shell.read(cx).panels.contains_key(&terminal));
                assert!(!shell.read(cx).lazy_panels.contains_key(&terminal));

                shell.update(cx, |shell, cx| shell.materialize_visible_panel(window, cx));
                assert_eq!(1, builds.load(Ordering::Relaxed), "重复渲染不应重复建视图");

                shell
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn session_nav_toggle_hands_off_to_the_host_when_external(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let chat = cx.new(|_| DummyPanel);
                let shell = cx.new(|cx| {
                    WorkbenchShell::new(
                        config(vec![WorkbenchPanelEntry::new(
                            WorkbenchPanelKind::Chat,
                            chat,
                        )]),
                        window,
                        cx,
                    )
                });

                // 宿主接管会话栏时，开关只转手给宿主，不动自己的状态。
                let toggles = Arc::new(AtomicUsize::new(0));
                let counter = toggles.clone();
                shell.update(cx, |shell, cx| {
                    shell.set_external_session_nav_toggle_handler(Some(std::rc::Rc::new(
                        move |_: &gpui::Window, _: &mut gpui::App| {
                            counter.fetch_add(1, Ordering::Relaxed);
                        },
                    )));
                    shell.set_external_session_nav(true, cx);
                    shell.toggle_session_nav(window, cx);
                });
                assert_eq!(1, toggles.load(Ordering::Relaxed));
                assert!(shell.read(cx).state().nav_collapsed());

                // 没人接管时开关回到本地：从默认收起展开，再收起。
                shell.update(cx, |shell, cx| {
                    shell.set_external_session_nav(false, cx);
                    shell.toggle_session_nav(window, cx);
                });
                assert!(!shell.read(cx).state().nav_collapsed());
                shell.update(cx, |shell, cx| shell.toggle_session_nav(window, cx));
                assert!(shell.read(cx).state().nav_collapsed());
                shell
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn closing_right_surfaces_returns_focus_to_shell_without_composer(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let chat = cx.new(|_| DummyPanel);
                let terminal = WorkbenchTab::new(WorkbenchPanelKind::Terminal);
                let mut shell_config = config(vec![
                    WorkbenchPanelEntry::new(WorkbenchPanelKind::Chat, chat),
                    WorkbenchPanelEntry::new(WorkbenchPanelKind::Terminal, cx.new(|_| DummyPanel)),
                    WorkbenchPanelEntry::new(WorkbenchPanelKind::Files, cx.new(|_| DummyPanel)),
                ]);
                shell_config
                    .initial_state
                    .open(WorkbenchPanelKind::Terminal, WorkbenchPlacement::Right);
                let shell = cx.new(|cx| WorkbenchShell::new(shell_config, window, cx));
                let other_focus = cx.focus_handle();

                shell.update(cx, |shell, cx| {
                    shell.close_right_tab_instance(terminal, window, cx)
                });
                assert!(
                    shell.read(cx).focus_handle.is_focused(window),
                    "关闭右侧标签后应退回外壳焦点"
                );

                other_focus.focus(window, cx);
                shell.update(cx, |shell, cx| {
                    shell.open_panel(WorkbenchPanelKind::Files, WorkbenchPlacement::Right, cx);
                    shell.close_panel(WorkbenchPanelKind::Files, window, cx)
                });
                assert!(
                    shell.read(cx).focus_handle.is_focused(window),
                    "关闭面板后应退回外壳焦点"
                );

                other_focus.focus(window, cx);
                shell.update(cx, |shell, cx| {
                    shell.open_panel(WorkbenchPanelKind::Files, WorkbenchPlacement::Right, cx);
                    shell.toggle_right_sidebar(window, cx)
                });
                assert!(
                    !shell.read(cx).state.right_sidebar_open(),
                    "测试应先展开再收起右侧栏"
                );
                assert!(
                    shell.read(cx).focus_handle.is_focused(window),
                    "收起右侧栏后应退回外壳焦点"
                );

                other_focus.focus(window, cx);
                shell.update(cx, |shell, cx| {
                    shell.toggle_tab_picker(window, cx);
                    assert!(shell.picker_open);
                    shell.close_tab_picker(window, cx);
                });
                assert!(
                    shell.read(cx).focus_handle.is_focused(window),
                    "关闭标签选择器后应退回外壳焦点"
                );

                other_focus.focus(window, cx);
                shell.update(cx, |shell, cx| {
                    shell.hide_workspace_group("/tmp/hidden-workspace", window, cx)
                });
                assert!(
                    shell.read(cx).focus_handle.is_focused(window),
                    "隐藏工作区分组后应退回外壳焦点"
                );

                shell
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn revealing_subagent_restores_the_normal_right_sidebar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let chat = cx.new(|_| DummyPanel);
                let subagent = cx.new(|_| DummyPanel);
                let shell = cx.new(|cx| {
                    WorkbenchShell::new(
                        config(vec![
                            WorkbenchPanelEntry::new(WorkbenchPanelKind::Chat, chat),
                            WorkbenchPanelEntry::new(WorkbenchPanelKind::Subagent, subagent),
                        ]),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    shell.open_panel(WorkbenchPanelKind::Subagent, WorkbenchPlacement::Right, cx);
                    shell.toggle_right_maximized(cx);
                    assert!(shell.state.right_maximized());

                    shell.reveal_panel_in_sidebar(WorkbenchPanelKind::Subagent, cx);

                    assert!(!shell.state.right_maximized());
                    assert!(!shell.state.right_collapsed());
                    assert_eq!(
                        Some(WorkbenchPanelKind::Subagent),
                        shell.state.right_active().map(|tab| tab.kind)
                    );
                    assert_eq!(1, shell.state.right_tabs().len());
                });
                shell
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn subagent_instances_open_named_tabs_and_expand_the_sidebar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let shell = cx.new(|cx| {
                    WorkbenchShell::new(
                        config(vec![WorkbenchPanelEntry::new(
                            WorkbenchPanelKind::Chat,
                            cx.new(|_| DummyPanel),
                        )]),
                        window,
                        cx,
                    )
                });
                shell.update(cx, |shell, cx| {
                    shell.state.set_right_collapsed(true);
                    for (id, title) in [("sub-1", "researcher"), ("sub-2", "reviewer")] {
                        shell.reveal_panel_instance_in_sidebar(
                            format!("session:{id}"),
                            title.into(),
                            cx.new(|_| DummyPanel).into(),
                            cx,
                        );
                    }

                    assert!(!shell.state.right_collapsed(), "点击后必须自动展开");
                    assert_eq!(2, shell.state.right_tabs().len());
                    let reviewer = shell.state.right_active().expect("reviewer active");
                    assert_eq!(
                        Some("reviewer"),
                        shell
                            .custom_tab_titles
                            .get(&reviewer)
                            .map(|title| title.as_ref())
                    );

                    shell.reveal_panel_instance_in_sidebar(
                        "session:sub-1".to_string(),
                        "researcher".into(),
                        cx.new(|_| DummyPanel).into(),
                        cx,
                    );
                    assert_eq!(2, shell.state.right_tabs().len(), "重复点击不新增页签");
                    let researcher = shell.state.right_active().expect("researcher active");
                    assert_eq!(0, researcher.seq());
                    assert_eq!(
                        Some("researcher"),
                        shell
                            .custom_tab_titles
                            .get(&researcher)
                            .map(|title| title.as_ref())
                    );
                });
                shell
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn collapsed_sidebar_keeps_lazy_panel_unbuilt(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let builds = Arc::new(AtomicUsize::new(0));
                let counter = builds.clone();
                let chat = cx.new(|_| DummyPanel);
                let shell = cx.new(|cx| {
                    WorkbenchShell::new(
                        config(vec![
                            WorkbenchPanelEntry::new(WorkbenchPanelKind::Chat, chat),
                            WorkbenchPanelEntry::lazy(
                                WorkbenchPanelKind::Terminal,
                                move |_root, _window, cx| {
                                    counter.fetch_add(1, Ordering::Relaxed);
                                    cx.new(|_| DummyPanel).into()
                                },
                            ),
                        ]),
                        window,
                        cx,
                    )
                });

                // 打开到右侧再收起：标签还在，但用户在屏幕上看不到它。
                shell.update(cx, |shell, cx| {
                    shell
                        .state
                        .open(WorkbenchPanelKind::Terminal, WorkbenchPlacement::Right);
                    shell.state.set_right_collapsed(true);
                    cx.notify();
                });
                shell.update(cx, |shell, cx| shell.materialize_visible_panel(window, cx));

                assert_eq!(
                    0,
                    builds.load(Ordering::Relaxed),
                    "收起侧栏里的面板不该建视图"
                );
                shell
            })
            .expect("window opens");
        });
    }
}
