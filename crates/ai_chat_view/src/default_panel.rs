//! 默认 Agent 聊天面板。
//!
//! 给侧边栏提供一个同步可创建的包装层:内部异步读取 provider 配置,
//! 构建 [`AgentChatView`],并暴露 close event 与外部消息入口。

use gpui::{
    AnyWindowHandle, App, AppContext, AsyncApp, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div, prelude::FluentBuilder,
};
use gpui_component::{ActiveTheme, Icon, Sizable, Size, v_flex};
use one_assets::IconName;
use one_core::{
    connection_notifier::{ConnectionDataEvent, get_notifier},
    llm::{
        GlobalProviderState, ProviderConfig,
        notifier::{ProviderConfigEvent, get_notifier as get_provider_notifier},
        storage::ProviderRepository,
    },
    sidebar_contribution::SidebarPlacement,
    storage::{ConnectionRepository, GlobalStorageState, StoredConnection, traits::Repository},
    tab_container::{TabContent, TabContentEvent},
};
use rust_i18n::t;

use crate::{
    AcpAgentEntry, AcpSessionListModel, AgentChatTheme, AgentChatView, AgentChatViewConfig,
    AgentChatViewEvent, CodeBlockAction, MentionItem, SessionSummary,
    agent_tool_config::{AgentToolConfigEvent, get_notifier as get_agent_tool_config_notifier},
    build_acp_agent_entries, build_plan_tool_registry,
};

#[derive(Clone, Debug)]
pub enum DefaultAgentChatPanelEvent {
    Close,
    MoveTo(SidebarPlacement),
    TurnStarted {
        session_id: String,
        turn_id: String,
    },
    TurnFinished {
        session_id: String,
        turn_id: String,
        success: bool,
    },
    /// 用户点了某轮页脚的「回到这一轮」。宿主据此让工作区浏览器回滚。
    RestoreTurn {
        session_id: String,
        turn_id: String,
    },
    /// 用户点了改动摘要里的某个文件。宿主据此在审阅面板里打开**这个文件的 diff**。
    ///
    /// `turn_id` 指明裁哪一轮的快照：点历史轮的文件时要的是那一刻的 diff，
    /// 而不是最近一轮的。`None` 表示给不出轮次，由 Explorer 退到最近一轮。
    OpenFileInReview {
        session_id: String,
        path: String,
        turn_id: Option<String>,
    },
    /// 用户点了「查看改动」。宿主据此把**这一轮所有文件**的 diff 摆到审阅面板。
    OpenTurnReview {
        session_id: String,
        turn_id: String,
    },
    /// 用户点了并行子代理列表中的某一项。宿主据此打开或定位右侧详情。
    SubagentPanelRequested {
        session_id: String,
        subagent_id: String,
        title: String,
    },
    /// 用户点了子代理卡片上的「查看推理过程」。宿主据此把子代理详情面板切到前台。
    SubagentDetailRequested {
        session_id: String,
        subagent_id: String,
        acp_session_id: String,
        title: String,
    },
    /// 某条子代理详情的转录有了新内容。详情面板据此重绘。
    SubagentDetailUpdated {
        detail_session_id: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DefaultAgentChatPanelMode {
    Sidebar,
    Workbench,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderRefreshAction {
    RebuildView,
    RefreshModels,
}

pub(crate) fn provider_refresh_action(has_view: bool) -> ProviderRefreshAction {
    if has_view {
        ProviderRefreshAction::RefreshModels
    } else {
        ProviderRefreshAction::RebuildView
    }
}

pub(crate) fn should_refresh_resource_catalog(event: &ConnectionDataEvent) -> bool {
    matches!(
        event,
        ConnectionDataEvent::ConnectionCreated { .. }
            | ConnectionDataEvent::ConnectionUpdated { .. }
            | ConnectionDataEvent::ConnectionDeleted { .. }
    )
}

fn list_connections(cx: &mut Context<DefaultAgentChatPanel>) -> Option<Vec<StoredConnection>> {
    let storage_state = cx.try_global::<GlobalStorageState>()?;
    Some(
        storage_state
            .storage
            .get::<ConnectionRepository>()
            .and_then(|repo| repo.list().ok())
            .unwrap_or_default(),
    )
}

pub struct DefaultAgentChatPanel {
    focus_handle: FocusHandle,
    mode: DefaultAgentChatPanelMode,
    view: Option<Entity<AgentChatView>>,
    view_subscription: Option<Subscription>,
    /// 内层视图的重绘转发：宿主的会话栏观察本面板，事件订阅覆盖不到
    /// 「后台会话开始/结束」这类只 `notify` 不发事件的变化。
    view_notify_subscription: Option<Subscription>,
    pending_message: Option<String>,
    pending_system_instruction: Option<String>,
    pending_resource_context: Option<(
        agent_runtime::ResourceContext,
        Vec<MentionItem>,
        Vec<agent_runtime::ResourceRef>,
    )>,
    pending_resource_catalog: Option<(Vec<MentionItem>, Vec<agent_runtime::ResourceRef>)>,
    /// 每轮发送前重建资源上下文的回调（侧边栏用它注入终端等实时状态）。
    resource_context_refresher: Option<crate::ResourceContextRefresher>,
    context_attachment_provider: Option<crate::ContextAttachmentProvider>,
    pending_code_block_actions: Vec<CodeBlockAction>,
    pending_sidebar_shown: bool,
    connection_subscription: Option<Subscription>,
    provider_subscription: Option<Subscription>,
    agent_tool_config_subscription: Option<Subscription>,
    provider_refresh_generation: u64,
    window_handle: AnyWindowHandle,
    theme: Option<AgentChatTheme>,
    show_sidebar_header: bool,
    /// 工作台外壳接管会话栏时隐藏内建侧栏。
    sidebar_suppressed: bool,
    show_sidebar_frame_controls: bool,
    sidebar_frame_placement: SidebarPlacement,
    tab_closeable: bool,
    workspace_root: Option<std::path::PathBuf>,
    /// 宿主注入的起手态推广位。与 `workbench_toggles` 同理：内层视图是异步建的，
    /// 注入可能早于视图存在，所以先暂存、建视图时统一应用。
    empty_state_promo: Option<crate::empty_state::EmptyStatePromo>,
    empty_model_guide: Option<crate::input::ComposerModelGuide>,
    /// 工作台外壳注入的侧栏开关。内层视图是异步构建的，注入可能早于视图
    /// 存在——这里暂存，视图建好（含 provider 事件触发的重建）时统一应用。
    workbench_toggles: Option<crate::agent_view::WorkbenchSidebarToggles>,
    /// 外壳 / 宿主注入的输入框下方上下文栏数据源。同样需要暂存并重放。
    composer_context_source: Option<crate::agent_view::ComposerContextSource>,
    /// 各会话当前可回滚的轮次。与 `workbench_toggles` 同理：内层视图可能还不存在，
    /// 或者被 provider 事件整块重建过，所以这里留一份权威副本，建视图时重放。
    restorable_turns: std::collections::HashMap<String, std::collections::HashSet<String>>,
    /// 每个会话留下了整轮 diff 的轮次；与 `restorable_turns` 一样由宿主推送。
    reviewed_turns: std::collections::HashMap<String, std::collections::HashSet<String>>,
    /// 内层视图是否已经恢复过「上次用的 ACP 后端」。侧栏面板只在宿主真正
    /// 展示它之后才恢复，避免后台标签页一构造就拉起 agent 进程。
    acp_restored: bool,
    /// 面板是否被宿主真正展示过（侧栏走 `on_sidebar_shown`，工作台天生可见）。
    shown: bool,
    /// 内层视图是否正在异步构建，避免重复触发。
    building: bool,
    error: Option<String>,
}

impl DefaultAgentChatPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_context(
            agent_runtime::ResourceContext::new(),
            Vec::new(),
            window,
            cx,
        )
    }

    pub fn new_with_context(
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let available_resources = resources.resources.clone();
        Self::new_with_context_and_catalog(resources, mentions, available_resources, window, cx)
    }

    pub fn new_with_context_and_catalog(
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        available_resources: Vec<agent_runtime::ResourceRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_context_and_catalog_for_mode(
            resources,
            mentions,
            available_resources,
            DefaultAgentChatPanelMode::Sidebar,
            window,
            cx,
        )
    }

    pub fn new_sidebar_with_scope_and_catalog(
        scope: agent_runtime::AgentResourceScope,
        catalog: agent_runtime::ResourceCatalog,
        mentions: Vec<MentionItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_context_and_catalog(
            scope.to_resource_context(),
            mentions,
            catalog.resources,
            window,
            cx,
        )
    }

    pub fn new_workbench(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_workbench_with_context(
            agent_runtime::ResourceContext::new(),
            Vec::new(),
            window,
            cx,
        )
    }

    pub fn new_workbench_with_context(
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let available_resources = resources.resources.clone();
        Self::new_workbench_with_context_and_catalog(
            resources,
            mentions,
            available_resources,
            window,
            cx,
        )
    }

    pub fn new_workbench_with_context_and_catalog(
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        available_resources: Vec<agent_runtime::ResourceRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_context_and_catalog_for_mode(
            resources,
            mentions,
            available_resources,
            DefaultAgentChatPanelMode::Workbench,
            window,
            cx,
        )
    }

    pub fn new_workbench_with_scope_and_catalog(
        scope: agent_runtime::AgentResourceScope,
        catalog: agent_runtime::ResourceCatalog,
        mentions: Vec<MentionItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_workbench_with_context_and_catalog(
            scope.to_resource_context(),
            mentions,
            catalog.resources,
            window,
            cx,
        )
    }

    fn new_with_context_and_catalog_for_mode(
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        available_resources: Vec<agent_runtime::ResourceRef>,
        mode: DefaultAgentChatPanelMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            mode,
            view: None,
            view_subscription: None,
            view_notify_subscription: None,
            pending_message: None,
            pending_system_instruction: None,
            pending_resource_context: Some((
                resources.clone(),
                mentions.clone(),
                available_resources.clone(),
            )),
            pending_resource_catalog: None,
            resource_context_refresher: None,
            context_attachment_provider: None,
            pending_code_block_actions: Vec::new(),
            pending_sidebar_shown: false,
            connection_subscription: None,
            provider_subscription: None,
            agent_tool_config_subscription: None,
            provider_refresh_generation: 0,
            window_handle: window.window_handle(),
            theme: None,
            show_sidebar_header: true,
            sidebar_suppressed: false,
            show_sidebar_frame_controls: false,
            sidebar_frame_placement: SidebarPlacement::Right,
            tab_closeable: false,
            workspace_root: None,
            empty_state_promo: None,
            empty_model_guide: None,
            workbench_toggles: None,
            composer_context_source: None,
            restorable_turns: std::collections::HashMap::new(),
            reviewed_turns: std::collections::HashMap::new(),
            acp_restored: false,
            shown: false,
            building: false,
            error: None,
        };
        panel.subscribe_connection_events(cx);
        panel.subscribe_provider_events(cx);
        panel.subscribe_agent_tool_config_events(cx);
        panel.spawn_build_view(cx);
        panel
    }

    /// Configure whether this panel can be closed when hosted in a regular tab.
    pub fn with_tab_closeable(mut self, closeable: bool) -> Self {
        self.tab_closeable = closeable;
        self
    }

    pub fn with_workspace_root(mut self, root: std::path::PathBuf) -> Self {
        self.workspace_root = Some(root);
        self
    }

    /// 注入起手态推广位（工作台空态里的合作方入口）。
    ///
    /// 与 `with_tab_closeable` 一样是构造期注入：内层视图还在异步构建，这次注入会在
    /// 建视图那一帧被应用。
    pub fn with_empty_state_promo(mut self, promo: crate::empty_state::EmptyStatePromo) -> Self {
        self.empty_state_promo = Some(promo);
        self
    }

    /// 输入框还没有模型可选时，摆一条宿主给的引导项（点开外部链接）。
    pub fn with_empty_model_guide(mut self, guide: crate::input::ComposerModelGuide) -> Self {
        self.empty_model_guide = Some(guide);
        self
    }

    pub fn set_workspace_root(&mut self, root: std::path::PathBuf, cx: &mut Context<Self>) {
        self.workspace_root = Some(root.clone());
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_workspace_root(root, cx));
        }
    }

    /// 宿主（工作区浏览器）同步「某会话里哪些轮次可以回滚」。
    ///
    /// 先记进本层副本：内层视图还没建好、或刚被 provider 事件重建过时，这次推送不会丢，
    /// 建视图时统一重放。
    pub fn set_restorable_turns(
        &mut self,
        session_id: String,
        turn_ids: std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        if turn_ids.is_empty() {
            self.restorable_turns.remove(&session_id);
        } else {
            self.restorable_turns
                .insert(session_id.clone(), turn_ids.clone());
        }
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_restorable_turns(session_id, turn_ids, cx);
            });
        }
    }

    /// 宿主（工作区浏览器）同步「某会话里哪些轮次留下了整轮 diff」。
    ///
    /// 与 [`Self::set_restorable_turns`] 同样的两道存储：本层副本 + 内层视图。
    pub fn set_reviewed_turns(
        &mut self,
        session_id: String,
        turn_ids: std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        if turn_ids.is_empty() {
            self.reviewed_turns.remove(&session_id);
        } else {
            self.reviewed_turns
                .insert(session_id.clone(), turn_ids.clone());
        }
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_reviewed_turns(session_id, turn_ids, cx);
            });
        }
    }

    /// 当前会话的子代理运行列表。内层视图尚未建好时是空列表。
    pub fn subagent_items(&self, cx: &App) -> Vec<crate::input::ComposerSubAgentItem> {
        self.view
            .as_ref()
            .map(|view| view.read(cx).subagent_items())
            .unwrap_or_default()
    }

    /// 取一份子代理详情转录的快照：`(修订号, 是否有失败文案, 消息, 失败文案)`。
    ///
    /// 返回**owned** 数据是刻意的，不是图省事：详情面板要在自己的 `render` 里同时
    /// 拿到消息与 `cx`，而 `entity.read(cx)` 借出的切片会一直占着 `cx`，没法再交给
    /// 需要 `&mut App` 的 `render_messages`。面板侧用修订号做去重，所以这份克隆只在
    /// 转录真的变了时才发生。
    ///
    /// 内层视图还没建好时返回 `None`（provider 事件会整块重建它）。
    pub fn subagent_detail_snapshot(
        &self,
        detail_session_id: &str,
        cx: &App,
    ) -> Option<(u64, bool, Vec<crate::ChatMessageUI>, Option<String>)> {
        let view = self.view.as_ref()?.read(cx);
        let (revision, has_error) = view.subagent_detail_token(detail_session_id);
        Some((
            revision,
            has_error,
            view.subagent_detail_messages(detail_session_id)
                .map(<[crate::ChatMessageUI]>::to_vec)
                .unwrap_or_default(),
            view.subagent_detail_error(detail_session_id)
                .map(str::to_owned),
        ))
    }

    fn subscribe_provider_events(&mut self, cx: &mut Context<Self>) {
        let Some(notifier) = get_provider_notifier(cx) else {
            return;
        };
        self.provider_subscription = Some(
            cx.subscribe(&notifier, |this, _, _: &ProviderConfigEvent, cx| {
                this.refresh_provider_models(cx)
            }),
        );
    }

    fn subscribe_agent_tool_config_events(&mut self, cx: &mut Context<Self>) {
        let Some(notifier) = get_agent_tool_config_notifier(cx) else {
            return;
        };
        self.agent_tool_config_subscription = Some(
            cx.subscribe(&notifier, |this, _, _: &AgentToolConfigEvent, cx| {
                this.refresh_provider_models(cx)
            }),
        );
    }

    fn refresh_provider_models(&mut self, cx: &mut Context<Self>) {
        self.provider_refresh_generation = self.provider_refresh_generation.wrapping_add(1);
        match provider_refresh_action(self.view.is_some()) {
            ProviderRefreshAction::RebuildView => {
                self.spawn_build_view(cx);
                return;
            }
            ProviderRefreshAction::RefreshModels => {}
        }
        let view = self.view.clone().expect("view checked above");
        let generation = self.provider_refresh_generation;
        let storage = cx.global::<GlobalStorageState>().storage.clone();
        let provider_state = cx.global::<GlobalProviderState>().clone();
        let registry = build_plan_tool_registry(cx).unwrap_or_else(|error| {
            tracing::warn!(%error, "Failed to rebuild plan tool registry");
            agent_runtime::ToolRegistry::new()
        });
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let configs = load_enabled_provider_configs(&storage);
            let result = AgentChatViewConfig::from_provider_state(
                agent_runtime::ResourceContext::new(),
                Vec::new(),
                configs,
                registry,
                provider_state,
            )
            .await;
            let Some(panel) = this.upgrade() else {
                return;
            };
            if cx.read_entity(&panel, |panel, _| panel.provider_refresh_generation) != generation {
                return;
            }
            let _ = view.update(cx, |view, cx| match result {
                Ok(config) => {
                    let tool_registry = config.runtime.services().tools.registry();
                    view.refresh_models(
                        config.model_options,
                        config.selected_model_id,
                        config.runtime_factory,
                        tool_registry,
                        cx,
                    )
                }
                Err(error) => tracing::warn!(%error, "Failed to refresh provider models"),
            });
        })
        .detach();
    }

    fn subscribe_connection_events(&mut self, cx: &mut Context<Self>) {
        let Some(notifier) = get_notifier(cx) else {
            return;
        };
        self.connection_subscription = Some(cx.subscribe(
            &notifier,
            |this, _, event: &ConnectionDataEvent, cx| {
                if should_refresh_resource_catalog(event) {
                    this.refresh_resource_catalog(cx);
                }
            },
        ));
    }

    fn refresh_resource_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(connections) = list_connections(cx) else {
            return;
        };
        let ai_access_levels = crate::load_ai_access_levels(cx);
        let (_, catalog, mentions) =
            crate::build_workbench_resource_state(&connections, &ai_access_levels);
        self.set_resource_catalog(mentions, catalog.resources, cx);
    }

    pub fn send_external_message(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.send_external_message(message, cx));
        } else {
            self.pending_message = Some(message);
            cx.notify();
        }
    }

    pub fn set_system_instruction(&mut self, instruction: Option<String>, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_system_instruction(instruction, cx));
        } else {
            self.pending_system_instruction = instruction;
            cx.notify();
        }
    }

    pub fn set_resource_context(
        &mut self,
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        cx: &mut Context<Self>,
    ) {
        let available_resources = resources.resources.clone();
        self.set_resource_context_with_catalog(resources, mentions, available_resources, cx);
    }

    /// 注册「每轮发送前重建资源上下文」的回调。
    ///
    /// 视图尚未建好时先存下来，建好视图后立刻生效。
    pub fn set_resource_context_refresher(
        &mut self,
        refresher: Option<crate::ResourceContextRefresher>,
        cx: &mut Context<Self>,
    ) {
        self.resource_context_refresher = refresher.clone();
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_resource_context_refresher(refresher, cx);
            });
        }
    }

    /// 设置「随消息附加正文」的回调（如终端选中内容）。
    pub fn set_context_attachment_provider(
        &mut self,
        provider: Option<crate::ContextAttachmentProvider>,
        cx: &mut Context<Self>,
    ) {
        self.context_attachment_provider = provider.clone();
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_context_attachment_provider(provider, cx);
            });
        }
    }

    pub fn set_resource_context_with_catalog(
        &mut self,
        resources: agent_runtime::ResourceContext,
        mentions: Vec<MentionItem>,
        available_resources: Vec<agent_runtime::ResourceRef>,
        cx: &mut Context<Self>,
    ) {
        // 始终留一份最新副本：视图被关闭后重建时要拿回同一份上下文。
        self.pending_resource_context = Some((
            resources.clone(),
            mentions.clone(),
            available_resources.clone(),
        ));
        self.pending_resource_catalog = None;
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_resource_context_with_catalog(
                    resources,
                    mentions,
                    available_resources,
                    cx,
                );
            });
        } else if self.shown && !self.building {
            // 面板已经展示过、视图只是被释放了：上下文就绪后立刻补建视图。
            self.spawn_build_view(cx);
        }
        cx.notify();
    }

    pub fn set_resource_catalog(
        &mut self,
        mentions: Vec<MentionItem>,
        available_resources: Vec<agent_runtime::ResourceRef>,
        cx: &mut Context<Self>,
    ) {
        // 与 `set_resource_context_with_catalog` 同理：留最新副本供视图重建。
        if let Some((_, pending_mentions, pending_available_resources)) =
            self.pending_resource_context.as_mut()
        {
            *pending_mentions = mentions.clone();
            *pending_available_resources = available_resources.clone();
        } else {
            self.pending_resource_catalog = Some((mentions.clone(), available_resources.clone()));
        }
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_resource_catalog(mentions, available_resources, cx);
            });
        }
        cx.notify();
    }

    pub fn register_code_block_action(&mut self, action: CodeBlockAction, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.register_code_block_action(action, cx));
        } else {
            self.pending_code_block_actions.push(action);
            cx.notify();
        }
    }

    pub fn on_sidebar_shown(&mut self, cx: &mut Context<Self>) {
        if self.mode != DefaultAgentChatPanelMode::Sidebar {
            return;
        }
        self.shown = true;
        let Some(view) = self.view.clone() else {
            // 面板被关闭过（`deactivate` 释放了内层视图），重新展示时重建它；
            // 建好之后会在构建回调里恢复上次的 ACP 后端。
            self.pending_sidebar_shown = true;
            if !self.building {
                self.spawn_build_view(cx);
            }
            cx.notify();
            return;
        };
        view.update(cx, |view, cx| view.on_sidebar_shown(cx));
        if !self.acp_restored {
            self.acp_restored = true;
            view.update(cx, |view, cx| view.restore_persisted_acp(cx));
        }
    }

    /// 宿主关闭了 AI 面板：释放内层视图，连带关闭它持有的 ACP 连接与 agent
    /// 子进程。面板重新展示时由 [`Self::on_sidebar_shown`] 重建视图。
    pub fn deactivate(&mut self, cx: &mut Context<Self>) {
        self.acp_restored = false;
        self.shown = false;
        self.pending_sidebar_shown = false;
        self.building = false;
        // 让在途的异步构建失效，避免它在面板关闭后把视图或连接又装回来。
        self.provider_refresh_generation = self.provider_refresh_generation.wrapping_add(1);
        if self.view.is_none()
            && self.view_subscription.is_none()
            && self.view_notify_subscription.is_none()
        {
            return;
        }
        self.view = None;
        self.view_subscription = None;
        self.view_notify_subscription = None;
        cx.notify();
    }

    pub fn set_sidebar_header_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.show_sidebar_header = visible;
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_sidebar_header_visible(visible, cx);
            });
        }
        cx.notify();
    }

    pub fn set_sidebar_frame_controls(
        &mut self,
        visible: bool,
        placement: SidebarPlacement,
        cx: &mut Context<Self>,
    ) {
        self.show_sidebar_frame_controls = visible;
        self.sidebar_frame_placement = placement;
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| {
                view.set_sidebar_frame_controls(visible, placement, cx);
            });
        }
        cx.notify();
    }

    /// 隐藏内建会话侧栏，把会话列表交给工作台外壳渲染。
    pub fn set_sidebar_suppressed(&mut self, suppressed: bool, cx: &mut Context<Self>) {
        if self.sidebar_suppressed == suppressed {
            return;
        }
        self.sidebar_suppressed = suppressed;
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_sidebar_suppressed(suppressed, cx));
        }
        cx.notify();
    }

    pub fn sidebar_suppressed(&self) -> bool {
        self.sidebar_suppressed
    }

    /// 注入工作台外壳的侧栏开关；由外壳在构造时调用一次。
    pub fn set_workbench_toggles(
        &mut self,
        toggles: crate::agent_view::WorkbenchSidebarToggles,
        cx: &mut Context<Self>,
    ) {
        // 先暂存：内层视图是异步构建的，外壳构造早于视图存在；
        // 视图（重）建好时会从这里取值应用。
        self.workbench_toggles = Some(toggles.clone());
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_workbench_toggles(toggles, cx));
        }
    }

    /// 注入输入框下方上下文栏的数据源（工作区 / 分支 / Worktree）。
    ///
    /// 同 [`Self::set_workbench_toggles`]：先暂存再应用，视图（重）建时重放。
    pub fn set_composer_context_source(
        &mut self,
        source: crate::agent_view::ComposerContextSource,
        cx: &mut Context<Self>,
    ) {
        self.composer_context_source = Some(source.clone());
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_composer_context_source(source, cx));
        }
    }

    /// 让内层视图重新向宿主取一次上下文栏快照（分支 / worktree 变化后调用）。
    pub fn refresh_composer_context(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.refresh_composer_context(cx));
        }
    }

    /// 把焦点交给当前后端的会话输入框；内层视图尚未建好时返回 `false`。
    pub fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.view.clone() else {
            return false;
        };
        view.update(cx, |view, cx| view.focus_composer(window, cx));
        true
    }

    /// 当前可见会话列表；视图尚未建好时为空。
    pub fn session_summaries(&self, cx: &App) -> Vec<SessionSummary> {
        self.view
            .as_ref()
            .map(|view| view.read(cx).session_summaries())
            .unwrap_or_default()
    }

    /// 该会话此刻是否有一轮在跑；视图尚未建好时为 `false`。
    pub fn is_session_running(&self, uid: &str, cx: &App) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.read(cx).is_session_running(uid))
    }

    /// 标记某个会话「一轮在跑」。会话状态归内层视图，面板只做转发——
    /// 测试与宿主都可能需要在没有真实轮次时同步这个状态。
    pub fn set_session_running(&mut self, uid: &str, running: bool, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            let uid = uid.to_string();
            view.update(cx, |view, cx| view.set_session_running(&uid, running, cx));
        }
    }

    pub fn current_session_id(&self, cx: &App) -> Option<String> {
        self.view
            .as_ref()
            .map(|view| view.read(cx).current_session_id().to_string())
    }

    /// 当前会话是否已经产生对话内容。
    pub fn current_session_has_messages(&self, cx: &App) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.read(cx).current_session_has_messages())
    }

    pub fn select_session(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            let id = id.to_string();
            view.update(cx, |view, cx| view.select_session(&id, cx));
        }
    }

    /// ACP 历史会话列表；不在 ACP 后端或 agent 不支持时是 `None`。
    pub(crate) fn acp_session_list_model(&self, cx: &App) -> Option<AcpSessionListModel> {
        self.view
            .as_ref()
            .and_then(|view| view.read(cx).acp_session_list_model())
    }

    /// 当前会话后端是否是 ACP（会话由外接 agent 管理）。
    ///
    /// 与 [`Self::acp_session_list_model`] 的区别：那个在 agent 没声明
    /// `session/list` 时是 `None`，这个仍为真 —— 侧栏据此显示兜底说明。
    pub(crate) fn backend_is_acp(&self, cx: &App) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.read(cx).backend_is_acp())
    }

    /// 当前连接指向的 ACP 会话 id。
    pub(crate) fn acp_session_id(&self, cx: &App) -> Option<String> {
        self.view
            .as_ref()
            .and_then(|view| view.read(cx).acp_session_id_snapshot())
    }

    pub(crate) fn open_acp_session(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            let id = id.to_string();
            view.update(cx, |view, cx| view.open_acp_session(&id, cx));
        }
    }

    pub(crate) fn refresh_acp_sessions(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.reload_acp_sessions(cx));
        }
    }

    pub fn create_session(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.create_session(cx));
        }
    }

    /// 归档（软删除）一个内置会话。
    pub fn archive_session(&mut self, uid: &str, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.apply_archive(uid, cx));
        }
    }

    /// 切换「活跃 / 已归档」会话视图。
    pub fn toggle_archived_sessions(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.toggle_archived(cx));
        }
    }

    /// 这条会话有没有没发出去的草稿（会话列表行上的标记）。
    pub fn session_has_draft(&self, uid: &str, cx: &App) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.read(cx).session_has_draft(uid))
    }

    pub fn showing_archived_sessions(&self, cx: &App) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.read(cx).showing_archived_sessions())
    }

    pub fn set_theme(&mut self, theme: Option<AgentChatTheme>, cx: &mut Context<Self>) {
        self.theme = theme.clone();
        if let Some(view) = &self.view {
            view.update(cx, |view, cx| view.set_theme(theme, cx));
        }
        cx.notify();
    }

    fn spawn_build_view(&mut self, cx: &mut Context<Self>) {
        let Some((resources, mentions, available_resources)) =
            self.pending_resource_context.clone()
        else {
            return;
        };
        self.building = true;
        let mode = self.mode;
        let generation = self.provider_refresh_generation;
        let storage = cx.global::<GlobalStorageState>().storage.clone();
        let provider_state = cx.global::<GlobalProviderState>().clone();
        let registry = build_plan_tool_registry(cx).unwrap_or_else(|error| {
            tracing::warn!(%error, "Failed to build plan tool registry");
            agent_runtime::ToolRegistry::new()
        });
        let acp_agents = build_acp_agent_entries(cx).unwrap_or_else(|error| {
            tracing::warn!(%error, "Failed to build ACP agent configs");
            Vec::new()
        });
        let window_handle = self.window_handle.clone();

        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let provider_configs = load_enabled_provider_configs(&storage);
            let config = AgentChatViewConfig::from_provider_state(
                resources,
                mentions,
                provider_configs,
                registry,
                provider_state,
            )
            .await
            .map(|config| {
                let config = config.with_available_resources(available_resources);
                match mode {
                    DefaultAgentChatPanelMode::Sidebar => build_sidebar_config(config, acp_agents),
                    DefaultAgentChatPanelMode::Workbench => {
                        build_workbench_config(config, acp_agents)
                    }
                }
            });

            let _ = cx.update_window(window_handle, |_, window, cx| {
                if let Some(panel) = this.upgrade() {
                    if panel.read(cx).provider_refresh_generation != generation {
                        return;
                    }
                    panel.update(cx, |panel, cx| match config {
                        Ok(mut config) => {
                            if let Some(theme) = panel.theme.clone() {
                                config = config.with_theme(theme);
                            }
                            config = config.show_sidebar_header(panel.show_sidebar_header);
                            config = config.show_sidebar_frame_controls(
                                panel.show_sidebar_frame_controls,
                                panel.sidebar_frame_placement,
                            );
                            if let Some(root) = panel.workspace_root.clone() {
                                config = config.with_workspace_root(root);
                            }
                            if let Some(promo) = panel.empty_state_promo.clone() {
                                config = config.with_empty_state_promo(promo);
                            }
                            if let Some(guide) = panel.empty_model_guide.clone() {
                                config = config.with_empty_model_guide(guide);
                            }
                            let view = AgentChatView::view_with_config(config, window, cx);
                            let view_subscription =
                                cx.subscribe(&view, |_, _, event: &AgentChatViewEvent, cx| {
                                    match event {
                                        AgentChatViewEvent::Close => {
                                            cx.emit(DefaultAgentChatPanelEvent::Close);
                                        }
                                        AgentChatViewEvent::MoveTo(placement) => {
                                            cx.emit(DefaultAgentChatPanelEvent::MoveTo(*placement));
                                        }
                                        AgentChatViewEvent::TurnStarted { session_id, turn_id } => {
                                            cx.emit(DefaultAgentChatPanelEvent::TurnStarted {
                                                session_id: session_id.clone(),
                                                turn_id: turn_id.clone(),
                                            });
                                        }
                                        AgentChatViewEvent::TurnFinished { session_id, turn_id, success } => {
                                            cx.emit(DefaultAgentChatPanelEvent::TurnFinished {
                                                session_id: session_id.clone(),
                                                turn_id: turn_id.clone(),
                                                success: *success,
                                            });
                                        }
                                        AgentChatViewEvent::RestoreTurn { session_id, turn_id } => {
                                            cx.emit(DefaultAgentChatPanelEvent::RestoreTurn {
                                                session_id: session_id.clone(),
                                                turn_id: turn_id.clone(),
                                            });
                                        }
                                        AgentChatViewEvent::OpenFileInReview {
                                            session_id,
                                            path,
                                            turn_id,
                                        } => {
                                            cx.emit(DefaultAgentChatPanelEvent::OpenFileInReview {
                                                session_id: session_id.clone(),
                                                path: path.clone(),
                                                turn_id: turn_id.clone(),
                                            });
                                        }
                                        AgentChatViewEvent::OpenTurnReview {
                                            session_id,
                                            turn_id,
                                        } => {
                                            cx.emit(DefaultAgentChatPanelEvent::OpenTurnReview {
                                                session_id: session_id.clone(),
                                                turn_id: turn_id.clone(),
                                            });
                                        }
                                        AgentChatViewEvent::SubagentPanelRequested { session_id, subagent_id, title } => {
                                            cx.emit(DefaultAgentChatPanelEvent::SubagentPanelRequested {
                                                session_id: session_id.clone(),
                                                subagent_id: subagent_id.clone(),
                                                title: title.clone(),
                                            });
                                        }
                                        AgentChatViewEvent::SubagentDetailRequested { session_id, subagent_id, acp_session_id, title } => {
                                            cx.emit(
                                                DefaultAgentChatPanelEvent::SubagentDetailRequested {
                                                    session_id: session_id.clone(),
                                                    subagent_id: subagent_id.clone(),
                                                    acp_session_id: acp_session_id.clone(),
                                                    title: title.clone(),
                                                },
                                            );
                                        }
                                        AgentChatViewEvent::SubagentDetailUpdated { detail_session_id } => {
                                            cx.emit(
                                                DefaultAgentChatPanelEvent::SubagentDetailUpdated {
                                                    detail_session_id: detail_session_id.clone(),
                                                },
                                            );
                                        }
                                    }
                                });
                            if let Some(instruction) = panel.pending_system_instruction.clone() {
                                view.update(cx, |view, cx| {
                                    view.set_system_instruction(Some(instruction), cx);
                                });
                            }
                            // 用 clone 而不是 take：视图可能因为关闭面板被释放后
                            // 再重建，重建时要拿回同一份上下文。
                            if let Some((resources, mentions, available_resources)) =
                                panel.pending_resource_context.clone()
                            {
                                view.update(cx, |view, cx| {
                                    view.set_resource_context_with_catalog(
                                        resources,
                                        mentions,
                                        available_resources,
                                        cx,
                                    );
                                });
                            }
                            if let Some((mentions, available_resources)) =
                                panel.pending_resource_catalog.clone()
                            {
                                view.update(cx, |view, cx| {
                                    view.set_resource_catalog(mentions, available_resources, cx);
                                });
                            }
                            for action in panel.pending_code_block_actions.drain(..) {
                                view.update(cx, |view, cx| {
                                    view.register_code_block_action(action, cx);
                                });
                            }
                            if let Some(message) = panel.pending_message.take() {
                                view.update(cx, |view, cx| {
                                    view.send_external_message(message, cx);
                                });
                            }
                            if panel.sidebar_suppressed {
                                view.update(cx, |view, cx| {
                                    view.set_sidebar_suppressed(true, cx);
                                });
                            }
                            if let Some(toggles) = panel.workbench_toggles.clone() {
                                view.update(cx, |view, cx| view.set_workbench_toggles(toggles, cx));
                            }
                            if let Some(source) = panel.composer_context_source.clone() {
                                view.update(cx, |view, cx| {
                                    view.set_composer_context_source(source, cx)
                                });
                            }
                            // 重建后重放回滚入口，否则 provider 刷新一次按钮就没了。
                            for (session_id, turn_ids) in panel.restorable_turns.clone() {
                                view.update(cx, |view, cx| {
                                    view.set_restorable_turns(session_id.clone(), turn_ids.clone(), cx);
                                });
                            }
                            // 「查看改动」入口同理，重建一次就丢的话页脚会静悄悄地少一栏。
                            for (session_id, turn_ids) in panel.reviewed_turns.clone() {
                                view.update(cx, |view, cx| {
                                    view.set_reviewed_turns(session_id.clone(), turn_ids.clone(), cx);
                                });
                            }
                            if std::mem::take(&mut panel.pending_sidebar_shown) {
                                view.update(cx, |view, cx| view.on_sidebar_shown(cx));
                            }
                            // 只有「宿主已经展示过这个面板」才恢复上次的 ACP 后端：
                            // 后台标签页的侧栏在构造时就会建内层视图，无条件恢复会让
                            // 每个标签页都悄悄拉起一条 `codex-acp` 进程。视图重建
                            // （provider 刷新等）时这里必须再恢复一次，否则新的内层
                            // 视图会退回内置后端。
                            let restore_acp = panel.mode != DefaultAgentChatPanelMode::Sidebar
                                || panel.shown;
                            if restore_acp {
                                view.update(cx, |view, cx| view.restore_persisted_acp(cx));
                                panel.acp_restored = true;
                            }
                            if let Some(refresher) = panel.resource_context_refresher.clone() {
                                view.update(cx, |view, cx| {
                                    view.set_resource_context_refresher(Some(refresher), cx);
                                });
                            }
                            if let Some(provider) = panel.context_attachment_provider.clone() {
                                view.update(cx, |view, cx| {
                                    view.set_context_attachment_provider(Some(provider), cx);
                                });
                            }
                            let view_notify_subscription =
                                cx.observe(&view, |_, _, cx| cx.notify());
                            panel.view = Some(view);
                            panel.view_subscription = Some(view_subscription);
                            panel.view_notify_subscription = Some(view_notify_subscription);
                            panel.building = false;
                            panel.error = None;
                            cx.notify();
                        }
                        Err(error) => {
                            tracing::warn!(%error, mode = ?panel.mode, "AI chat panel view build failed");
                            panel.building = false;
                            panel.error = Some(error.to_string());
                            cx.notify();
                        }
                    });
                }
            });
        })
        .detach();
    }
}

impl EventEmitter<DefaultAgentChatPanelEvent> for DefaultAgentChatPanel {}
impl EventEmitter<TabContentEvent> for DefaultAgentChatPanel {}

impl Focusable for DefaultAgentChatPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DefaultAgentChatPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted_foreground = self
            .theme
            .as_ref()
            .map(|theme| theme.muted_foreground)
            .unwrap_or(cx.theme().muted_foreground);
        let background = self
            .theme
            .as_ref()
            .map(|theme| theme.background)
            .unwrap_or(cx.theme().background);
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(background)
            .when_some(self.view.clone(), |this, view| this.child(view))
            .when(self.view.is_none(), |this| {
                this.child(
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .text_color(muted_foreground)
                        .child(
                            self.error
                                .clone()
                                .unwrap_or_else(|| "Loading AI chat...".to_string()),
                        ),
                )
            })
    }
}

impl TabContent for DefaultAgentChatPanel {
    fn content_key(&self) -> &'static str {
        "DefaultAgentChat"
    }

    fn title(&self, _cx: &App) -> SharedString {
        SharedString::from(panel_title_for_mode(self.mode))
    }

    fn icon(&self, _cx: &App) -> Option<Icon> {
        Some(IconName::AI.color().with_size(Size::Medium))
    }

    fn closeable(&self, _cx: &App) -> bool {
        self.tab_closeable
    }

    fn dump(&self, _cx: &App) -> serde_json::Value {
        serde_json::json!({
            "version": 1,
        })
    }
}

fn load_enabled_provider_configs(
    storage: &one_core::storage::StorageManager,
) -> Vec<ProviderConfig> {
    let Some(repo) = storage.get::<ProviderRepository>() else {
        return Vec::new();
    };
    match repo.list() {
        Ok(configs) => enabled_provider_configs(configs),
        Err(error) => {
            tracing::warn!(%error, "Failed to load AI provider configs");
            Vec::new()
        }
    }
}

pub(crate) fn enabled_provider_configs(configs: Vec<ProviderConfig>) -> Vec<ProviderConfig> {
    configs
        .into_iter()
        .filter(|config| config.enabled)
        .collect()
}

pub(crate) fn build_sidebar_config(
    config: AgentChatViewConfig,
    acp_agents: Vec<AcpAgentEntry>,
) -> AgentChatViewConfig {
    config.sidebar_mode(true).with_acp_agents(acp_agents)
}

pub(crate) fn build_workbench_config(
    config: AgentChatViewConfig,
    acp_agents: Vec<AcpAgentEntry>,
) -> AgentChatViewConfig {
    config.sidebar_mode(false).with_acp_agents(acp_agents)
}

pub(crate) fn panel_title_for_mode(mode: DefaultAgentChatPanelMode) -> String {
    match mode {
        DefaultAgentChatPanelMode::Sidebar => t!("AgentUi.ai_chat").to_string(),
        DefaultAgentChatPanelMode::Workbench => t!("AgentUi.workbench").to_string(),
    }
}
