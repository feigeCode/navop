//! AI 工作台外壳的宿主组装。
//!
//! 外壳本身在 `ai_chat_view::workbench`，这里把四个面板接上：
//! 会话（内置 agent）、审阅（工作区编辑器）、文件（工作区浏览器）、终端。
//! 会话列表由外壳直接读会话面板，所以内建侧栏会被压制。

use ai_chat_view::{
    DefaultAgentChatPanel, DefaultAgentChatPanelEvent, MentionItem, SubagentDetailPanel,
    SubagentPanelTarget, WorkbenchPanelEntry, WorkbenchPanelKind, WorkbenchShell,
    WorkbenchShellConfig, WorkbenchState,
};
use gpui::{App, AppContext as _, Entity, Subscription, Window};
use gpui_component::ActiveTheme as _;
use workspace_explorer::{
    WorkspaceEditor, WorkspaceExplorer, WorkspaceExplorerConfig, WorkspaceExplorerEvent,
    WorkspaceTheme,
};

use super::ai_workbench_composer::{composer_context_source, refresh_composer_git};

/// 起手态的赞助商入口：只在工作台空态里出现，点开就是注册领额度页。
///
/// 文案与地址都从 [`crate::settings::sponsor_presets`] 取，和设置页的推荐卡片同源，
/// 避免两处各写一份链接。
fn infistar_promo() -> ai_chat_view::EmptyStatePromo {
    ai_chat_view::EmptyStatePromo {
        id: "infistar".into(),
        title: rust_i18n::t!("Home.workbench_sponsor_title")
            .to_string()
            .into(),
        description: rust_i18n::t!("Home.workbench_sponsor_description")
            .to_string()
            .into(),
        action_label: rust_i18n::t!("Home.workbench_sponsor_action")
            .to_string()
            .into(),
        url: crate::settings::sponsor_presets::INFISTAR
            .api_key_url
            .into(),
    }
}

/// 输入框还没有模型可选时的引导项：紧挨着「选择模型」的位置放合作方入口。
///
/// 和空态推广位同源（[`infistar_promo`]），只是位置更贴近用户真正去点模型的地方。
fn infistar_model_guide() -> ai_chat_view::ComposerModelGuide {
    ai_chat_view::ComposerModelGuide::new(
        "infistar",
        rust_i18n::t!("Home.workbench_sponsor_chip").to_string(),
        crate::settings::sponsor_presets::INFISTAR
            .api_key_url
            .to_string(),
    )
    .with_tooltip(rust_i18n::t!("Home.workbench_sponsor_chip_tooltip").to_string())
}

/// 工作区主题：面板背景、边框与强调色取应用主题，语义色同样取应用主题。
pub(crate) fn workspace_theme(cx: &App) -> WorkspaceTheme {
    let theme = cx.theme();
    WorkspaceTheme {
        background: theme.background,
        foreground: theme.foreground,
        muted: theme.muted,
        muted_foreground: theme.muted_foreground,
        border: theme.border,
        accent: theme.accent,
        accent_foreground: theme.accent_foreground,
        selection: theme.selection,
        caret: theme.caret,
        danger: theme.danger,
        warning: theme.warning,
        success: theme.success,
    }
}

/// 工作台初始工作区。
///
/// 顺序：上次保存的工作区 → 进程当前目录 → 用户主目录。绝不回退到 `/`：
/// 那会得到一个不是工作区的"工作区"，用户也无从判断当前上下文。
fn workspace_root(cx: &App) -> std::path::PathBuf {
    let saved = one_core::settings::AppSettings::current(cx)
        .ai_chat
        .last_workspace_root;
    saved
        .filter(|path| is_workspace_dir(path))
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .filter(|path| is_workspace_dir(path))
        })
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// 目录存在、且不是文件系统根。
///
/// 文件系统根也要挡：从 Finder 启动的应用当前目录就是 `/`，放它进来会立刻被
/// `remember_workspace_root` 存成"上次的工作区"，之后每次启动都停在一个没有仓库、
/// 也没有项目结构的地方——审阅这类依赖仓库的功能会静默退化成打开源文件。
fn is_workspace_dir(path: &std::path::Path) -> bool {
    path.is_dir() && path.parent().is_some()
}

pub(super) fn recent_workspace_roots(cx: &App) -> Vec<std::path::PathBuf> {
    one_core::settings::AppSettings::current(cx)
        .ai_chat
        .recent_workspace_roots
        .into_iter()
        .filter(|path| is_workspace_dir(path))
        .collect()
}

/// 把当前工作区记入最近列表；由 Explorer 的根目录变化驱动。
fn remember_workspace_root(root: &std::path::Path, cx: &mut App) {
    one_core::settings::AppSettings::update_and_save(cx, |settings| {
        settings.ai_chat.remember_workspace_root(root);
    });
}

/// 构建 AI 工作台标签页内容。
pub(crate) fn build_ai_workbench_shell(
    scope: agent_runtime::AgentResourceScope,
    catalog: agent_runtime::ResourceCatalog,
    mentions: Vec<MentionItem>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<WorkbenchShell> {
    let theme = workspace_theme(cx);
    let workspace_root = workspace_root(cx);
    // `@` 只负责连接资源；文件通过附件选择器引入，避免文件淹没连接列表。
    let editor = cx.new(|_| WorkspaceEditor::new(theme));
    let explorer = cx.new(|cx| {
        WorkspaceExplorer::new(
            WorkspaceExplorerConfig {
                root: workspace_root.clone(),
                editor: editor.clone(),
                theme,
                show_frame_controls: false,
                backend: None,
            },
            cx,
        )
    });
    let chat = cx.new(|cx| {
        DefaultAgentChatPanel::new_workbench_with_scope_and_catalog(
            scope, catalog, mentions, window, cx,
        )
        .with_tab_closeable(true)
        .with_workspace_root(workspace_root.clone())
        .with_empty_state_promo(infistar_promo())
        .with_empty_model_guide(infistar_model_guide())
    });
    let recents = recent_workspace_roots(cx);
    explorer.update(cx, |explorer, cx| explorer.set_recent_roots(recents, cx));
    // 初始工作区也要进入最近列表，否则第一次打开时菜单里是空的。
    remember_workspace_root(&workspace_root, cx);
    chat.update(cx, |panel, cx| panel.set_sidebar_suppressed(true, cx));
    // 终端面板由 shell 领域通过提供者注入；数据产品不注册，因此没有终端面板。
    //
    // 这里只取工厂，不建视图：建 `TerminalView` 会拉起本地 PTY 子进程，而工作台的
    // 布局里终端常常没被打开（甚至被收在侧栏里）。提前建等于「一进工作台就多开
    // 一个 shell」，还会在用户点击时把 fork 卷进 UI 线程。改成懒注入后，只有布局
    // 真的把终端面板摆上屏幕，外壳才调一次工厂。
    let terminal_factory =
        ai_chat_view::workbench_terminal_provider().and_then(|provider| provider.panel_factory());
    // 提供者只给了现成视图（没有工厂）时退回老路子：直接注入。
    let terminal_view = match terminal_factory {
        Some(_) => None,
        None => ai_chat_view::workbench_terminal_provider()
            .and_then(|provider| provider.terminal_panel(&workspace_root, window, cx)),
    };
    let shell = cx.new(|cx| {
        WorkbenchShell::new(
            WorkbenchShellConfig {
                panels: {
                    let mut panels = vec![
                        WorkbenchPanelEntry::new(WorkbenchPanelKind::Chat, chat.clone()),
                        WorkbenchPanelEntry::new(WorkbenchPanelKind::Review, editor.clone()),
                        WorkbenchPanelEntry::new(WorkbenchPanelKind::Files, explorer.clone()),
                    ];
                    if let Some(factory) = terminal_factory.clone() {
                        panels.push(WorkbenchPanelEntry::lazy(
                            WorkbenchPanelKind::Terminal,
                            move |root, window, cx| factory(root, window, cx),
                        ));
                    } else if let Some(view) = terminal_view.clone() {
                        panels.push(WorkbenchPanelEntry::new(WorkbenchPanelKind::Terminal, view));
                    }
                    panels
                },
                session_nav: None,
                session_source: Some(chat.clone()),
                // 布局从持久化设置还原；坏字段/空配置由 from_settings 容错。
                initial_state: WorkbenchState::from_settings(
                    &one_core::settings::AppSettings::current(cx)
                        .ai_chat
                        .workbench_layout,
                ),
                theme: None,
                subscriptions: Vec::new(),
                workspace_root: Some(workspace_root.clone()),
            },
            window,
            cx,
        )
    });

    // 外壳先于订阅存在：这里在构造之后再接线，根目录变化同时刷新外壳标题与聊天面板。
    // 另一条分支：Explorer 里点开文件/变更 → 审阅面板就地切到前台。
    let chat_for_root = chat.clone();
    let shell_for_root = shell.clone();
    // 轮末把当轮 diff 摆到审阅面板也要用 Explorer（打开文档需要窗口，得晚一帧再取），
    // 这里先克隆一份——它必须早于下面那个 `move` 闭包存在。
    let explorer_for_reviews = explorer.clone();
    let root_subscription: Subscription =
        cx.subscribe(&explorer, move |_, event: &WorkspaceExplorerEvent, cx| {
            match event {
                WorkspaceExplorerEvent::RootChanged(root) => {
                    remember_workspace_root(root, cx);
                    chat_for_root.update(cx, |panel, cx| {
                        panel.set_workspace_root(root.clone(), cx);
                    });
                    let root = root.clone();
                    shell_for_root.update(cx, |shell, cx| shell.set_workspace_root(root, cx));
                    // 根变了 → 分支 / worktree 缓存整体失效，底栏取一次新的。
                    refresh_composer_git(cx);
                    shell_for_root.update(cx, |shell, cx| shell.refresh_composer_context(cx));
                }
                // Explorer 的仓库句柄变了（首次认出仓库 / 换仓库）：底栏依赖它的
                // 分支与 worktree 入口要跟着重算，否则会一直停在装机那一帧的空状态。
                WorkspaceExplorerEvent::RepositoryChanged => {
                    refresh_composer_git(cx);
                    shell_for_root.update(cx, |shell, cx| shell.refresh_composer_context(cx));
                }
                WorkspaceExplorerEvent::DocumentRequested => {
                    shell_for_root.update(cx, |shell, cx| {
                        shell.reveal_panel(WorkbenchPanelKind::Review, cx);
                    });
                }
                WorkspaceExplorerEvent::FileRowClicked(_) => {}
                // 某一轮留下了整轮 diff：把「哪些轮有审阅入口」的全量列表转给聊天
                // 面板，它据此决定轮次页脚要不要摆「查看改动」。
                WorkspaceExplorerEvent::ReviewsChanged {
                    session_id,
                    turn_ids,
                } => {
                    let turn_ids = turn_ids.iter().cloned().collect();
                    chat_for_root.update(cx, |panel, cx| {
                        panel.set_reviewed_turns(session_id.clone(), turn_ids, cx);
                    });
                }
                // 刚才那一轮改完了，且真的算出了 diff：把它摆到审阅面板。
                //
                // 这里由宿主驱动而不是 Explorer 自己在 render 里打开：Explorer 只在它
                // 自己的面板被渲染时才有 render，用户把文件面板关掉时那一刻就永远不会
                // 发生。打开失败（该轮没快照）则不折腾面板，避免空开一下又没内容。
                WorkspaceExplorerEvent::TurnReviewCaptured {
                    session_id,
                    turn_id,
                } => {
                    let session_id = session_id.clone();
                    let turn_id = turn_id.clone();
                    let explorer = explorer_for_reviews.clone();
                    let shell = shell_for_root.clone();
                    cx.defer(move |cx| {
                        let Some(window) = crate::app_init::resolve_navop_window(cx) else {
                            tracing::warn!(turn = %turn_id, "no window for turn review open");
                            return;
                        };
                        let opened = window.update(cx, |_, window, cx| {
                            explorer.update(cx, |explorer, cx| {
                                explorer.open_turn_review(&session_id, &turn_id, window, cx)
                            })
                        });
                        if opened.unwrap_or(false) {
                            shell.update(cx, |shell, cx| {
                                shell.reveal_panel(WorkbenchPanelKind::Review, cx);
                            });
                        }
                    });
                }
                // 快照锚定成功 / 回滚截断后，Explorer 会送上该会话最新的可回滚轮次；
                // 转手灌进聊天面板，它据此决定轮次页脚要不要显示「回到这一轮」。
                WorkspaceExplorerEvent::RestorableTurnsChanged {
                    session_id,
                    turn_ids,
                } => {
                    let turn_ids = turn_ids.iter().cloned().collect();
                    chat_for_root.update(cx, |panel, cx| {
                        panel.set_restorable_turns(session_id.clone(), turn_ids, cx);
                    });
                }
                _ => {}
            }
        });
    let explorer_for_turns = explorer.clone();
    let shell_for_open = shell.clone();
    let explorer_for_files = explorer.clone();
    let chat_for_subagents = chat.clone();
    let turn_subscription: Subscription =
        cx.subscribe(&chat, move |_, event: &DefaultAgentChatPanelEvent, cx| {
            match event {
                DefaultAgentChatPanelEvent::TurnFinished {
                    session_id,
                    turn_id,
                    success,
                } => {
                    explorer_for_turns.update(cx, |explorer, cx| {
                        explorer.capture_turn_finished(
                            session_id.clone(),
                            turn_id.clone(),
                            *success,
                            cx,
                        );
                    });
                }
                // 用户在某一轮的页脚点了「回到这一轮」：把工作区退回那一刻的快照。
                DefaultAgentChatPanelEvent::RestoreTurn {
                    session_id,
                    turn_id,
                } => {
                    explorer_for_turns.update(cx, |explorer, cx| {
                        explorer.restore_turn(session_id.clone(), turn_id.clone(), cx);
                    });
                }
                // 用户点了改动摘要里的某个文件：先把审阅面板切到前台，再让
                // Explorer 打开它的**审阅 diff**（该轮快照里该文件那一段）。
                // 取哪一份 diff 是 Explorer 的事——它手里才有逐轮 checkpoint 与
                // Git 变更；宿主只负责把面板摆好，并把「哪一轮」原样转交。
                //
                // 用户点了子代理列表或「查看推理过程」：按子代理创建/定位独立页签。
                // 面板只订阅自己这只子代理，多个页签不会互相抢目标。
                DefaultAgentChatPanelEvent::SubagentPanelRequested {
                    session_id,
                    subagent_id,
                    title,
                } => {
                    reveal_subagent_panel(
                        &shell_for_open,
                        &chat_for_subagents,
                        SubagentPanelTarget::Running {
                            session_id: session_id.clone(),
                            subagent_id: subagent_id.clone(),
                            title: title.clone(),
                        },
                        cx,
                    );
                }
                DefaultAgentChatPanelEvent::SubagentDetailRequested {
                    session_id,
                    subagent_id,
                    acp_session_id,
                    title,
                } => {
                    reveal_subagent_panel(
                        &shell_for_open,
                        &chat_for_subagents,
                        SubagentPanelTarget::Detail(ai_chat_view::SubagentDetailTarget {
                            session_id: session_id.clone(),
                            subagent_id: subagent_id.clone(),
                            acp_session_id: acp_session_id.clone(),
                            title: title.clone(),
                        }),
                        cx,
                    );
                }
                // 打开文档需要窗口，而这里只有 `App`：推迟到下一帧再取窗口，
                // 避免在当前窗口的更新过程中重入。
                DefaultAgentChatPanelEvent::OpenFileInReview {
                    session_id,
                    path,
                    turn_id,
                } => {
                    shell_for_open.update(cx, |shell, cx| {
                        shell.reveal_panel(WorkbenchPanelKind::Review, cx);
                    });
                    let session_id = session_id.clone();
                    let path = path.clone();
                    let turn_id = turn_id.clone();
                    let explorer = explorer_for_files.clone();
                    cx.defer(move |cx| {
                        let Some(window) = crate::app_init::resolve_navop_window(cx) else {
                            tracing::warn!(path = %path, "no window for review open");
                            return;
                        };
                        let _ = window.update(cx, |_, window, cx| {
                            explorer.update(cx, |explorer, cx| {
                                explorer.open_review_file(
                                    &session_id,
                                    path.clone(),
                                    turn_id.as_deref(),
                                    window,
                                    cx,
                                )
                            });
                        });
                    });
                }
                // 用户在本轮页脚点了「查看改动」：把这一轮**所有文件**的 diff 摆到
                // 审阅面板（点单个文件名只开那一个文件那段）。
                // 与 `OpenFileInReview` 同理推迟到下一帧取窗口；区别是打开失败时
                // **不**把面板扯到前台——那一轮压根没有 diff，切过去只有一片空白。
                DefaultAgentChatPanelEvent::OpenTurnReview {
                    session_id,
                    turn_id,
                } => {
                    let session_id = session_id.clone();
                    let turn_id = turn_id.clone();
                    let explorer = explorer_for_files.clone();
                    let shell = shell_for_open.clone();
                    cx.defer(move |cx| {
                        let Some(window) = crate::app_init::resolve_navop_window(cx) else {
                            tracing::warn!(turn = %turn_id, "no window for turn review open");
                            return;
                        };
                        let opened = window.update(cx, |_, window, cx| {
                            explorer.update(cx, |explorer, cx| {
                                explorer.open_turn_review(&session_id, &turn_id, window, cx)
                            })
                        });
                        if opened.unwrap_or(false) {
                            shell.update(cx, |shell, cx| {
                                shell.reveal_panel(WorkbenchPanelKind::Review, cx);
                            });
                        }
                    });
                }
                _ => {}
            }
        });
    shell.update(cx, |shell, cx| {
        shell.add_subscription(turn_subscription, cx)
    });
    shell.update(cx, |shell, cx| {
        shell.add_subscription(root_subscription, cx)
    });
    // 应用主题/窗口透明度变化时，工作台的审阅编辑器与文件浏览器都持有
    // `WorkspaceTheme` 快照；不刷新会一直停在打开工作台那一刻的底色。
    let editor_for_theme = editor.downgrade();
    let explorer_for_theme = explorer.downgrade();
    let theme_subscription = cx.observe_global::<gpui_component::Theme>(move |cx| {
        let theme = workspace_theme(cx);
        if let Some(editor) = editor_for_theme.upgrade() {
            editor.update(cx, |editor, cx| editor.set_theme(theme, cx));
        }
        if let Some(explorer) = explorer_for_theme.upgrade() {
            explorer.update(cx, |explorer, cx| explorer.set_theme(theme, cx));
        }
    });
    shell.update(cx, |shell, cx| {
        shell.add_subscription(theme_subscription, cx)
    });

    // 顶部工作区标签点击 → 打开目录选择器（复用 Explorer 的最近列表与广播）。
    let explorer_for_picker = explorer.clone();
    shell.update(cx, |shell, cx| {
        shell.set_workspace_picker(
            move |window: &mut gpui::Window, cx: &mut gpui::App| {
                explorer_for_picker.update(cx, |explorer, cx| {
                    explorer.choose_root(window, cx);
                });
            },
            cx,
        );
    });

    // 侧栏跨工作区操作（分组 hover 新建 / 底部下拉新建 / 跨工作区选择会话）
    // → 把 explorer 切到指定根，RootChanged 级联回外壳与聊天面板。
    let explorer_for_switch = explorer.clone();
    shell.update(cx, |shell, cx| {
        shell.set_workspace_switcher(
            move |root: &std::path::Path, cx: &mut gpui::App| {
                explorer_for_switch.update(cx, |explorer, cx| {
                    explorer.set_root_manually(root.to_path_buf(), cx);
                });
            },
            cx,
        );
    });

    // 输入框下方上下文栏（工作区 / 分支 / Worktree）：数据与动作都在宿主侧，
    // 视图只做客后转发。必须在 shell 建好之后接线——动作闭包自持它的弱引用。
    let composer_source = composer_context_source(shell.downgrade(), explorer.clone(), None, cx);
    shell.update(cx, |shell, cx| {
        shell.set_composer_context_source(composer_source, cx)
    });

    // 多例面板工厂：「新建页签」选终端时创建一个全新终端实例（工作目录取
    // 外壳当前工作区根），而不是定位到已有终端。审查/文件是单例面板，
    // 重复打开只会定位，不走这里。
    if let Some(factory) =
        ai_chat_view::workbench_terminal_provider().and_then(|provider| provider.panel_factory())
    {
        shell.update(cx, |shell, cx| {
            shell.set_panel_factory(
                move |root: &std::path::Path, window: &mut gpui::Window, cx: &mut gpui::App| {
                    factory(root, window, cx)
                },
                cx,
            );
        });
    }

    // AI 提交信息：Explorer 发请求，这里取已配置 provider 生成后回填。
    let explorer_for_message = explorer.clone();
    let commit_message_subscription: Subscription =
        cx.subscribe(&explorer, move |_, _: &WorkspaceExplorerEvent, cx| {
            spawn_commit_message_generation(&explorer_for_message, cx);
        });
    shell.update(cx, |shell, cx| {
        shell.add_subscription(commit_message_subscription, cx)
    });
    shell
}

/// 打开或定位一个子代理的独立右侧页签。
fn reveal_subagent_panel(
    shell: &Entity<WorkbenchShell>,
    chat: &Entity<DefaultAgentChatPanel>,
    target: SubagentPanelTarget,
    cx: &mut App,
) {
    let instance_id = target.instance_key();
    let title: gpui::SharedString = target.title().to_string().into();
    let panel = cx.new(|cx| SubagentDetailPanel::new(chat.clone(), target, cx));
    shell.update(cx, |shell, cx| {
        shell.reveal_panel_instance_in_sidebar(instance_id, title, panel.into(), cx)
    });
}

/// 用已配置的默认 provider 生成提交信息并回填输入框。
fn spawn_commit_message_generation(explorer: &gpui::Entity<WorkspaceExplorer>, cx: &mut gpui::App) {
    use one_core::llm::storage::ProviderRepository;
    use one_core::llm::{LlmConnector, LlmProvider};
    use one_core::storage::GlobalStorageState;
    use one_core::storage::traits::Repository;

    let Some(storage_state) = cx.try_global::<GlobalStorageState>() else {
        return;
    };
    let Some(repo) = storage_state.storage.get::<ProviderRepository>() else {
        return;
    };
    let Some(config) = repo
        .list()
        .unwrap_or_default()
        .into_iter()
        .find(|config| config.enabled && config.is_default)
    else {
        return;
    };
    let Ok(provider) = LlmConnector::from_config(&config) else {
        return;
    };
    let model = config.model.clone();
    let window_handle = cx.active_window();
    // LLM 客户端（reqwest）的超时实现依赖 tokio reactor：必须把调用放到
    // 应用持有的 Tokio runtime 上执行，GPUI 前台 Future 里直接 await 会
    // panic（there is no reactor running）。
    let tokio_handle = one_core::gpui_tokio::Tokio::handle(cx);
    let explorer = explorer.clone();
    cx.spawn(async move |cx| {
        let fail = |cx: &mut gpui::AsyncApp| {
            let _ = explorer.update(cx, |explorer, cx| {
                explorer.commit_message_generation_failed(cx);
            });
        };
        let repository = explorer.update(cx, |explorer, _| explorer.repository().cloned());
        let Some(repository) = repository else {
            fail(cx);
            return;
        };
        // diff 摘要是 git 只读操作，放后台线程；LLM 调用走 Tokio runtime。
        let context = match cx
            .background_spawn(
                async move { workspace_explorer::commit_context(&repository, 16 * 1024) },
            )
            .await
        {
            Ok(context) => context,
            Err(error) => {
                tracing::warn!(%error, "Failed to collect commit context");
                fail(cx);
                return;
            }
        };
        let request = one_core::llm::ChatRequest {
            model,
            messages: vec![one_core::llm::Message::user(format!(
                "Write a concise conventional commit message (one line, imperative mood, \
                 no scope prefix, under 72 characters) for these changes. \
                 Reply with the message only.\n\n{context}"
            ))],
            temperature: Some(0.2),
            max_tokens: Some(100),
            ..Default::default()
        };
        let generated = match tokio_handle
            .spawn(async move { provider.chat(&request).await })
            .await
        {
            Ok(result) => result,
            Err(join_error) => {
                tracing::warn!(%join_error, "Commit message generation task aborted");
                fail(cx);
                return;
            }
        };
        let Some(window_handle) = window_handle else {
            return;
        };
        let _ = cx.update_window(window_handle, |_, window, cx| {
            explorer.update(cx, |explorer, cx| match generated {
                Ok(message) => {
                    let message = message.trim().trim_matches('`').to_string();
                    explorer.set_commit_message(message, window, cx);
                }
                Err(error) => {
                    tracing::warn!(%error, "Commit message generation failed");
                    explorer.commit_message_generation_failed(cx);
                }
            });
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::is_workspace_dir;
    use std::path::Path;

    /// 文件系统根不是工作区：Finder 启动的应用当前目录就是 `/`。
    #[test]
    fn filesystem_roots_are_not_workspaces() {
        assert!(!is_workspace_dir(Path::new("/")));
        // 不能写死 `/tmp`：Windows 上没有这个目录，用临时目录代表「普通目录」。
        assert!(is_workspace_dir(&std::env::temp_dir()));
    }

    #[test]
    fn missing_directories_are_not_workspaces() {
        assert!(!is_workspace_dir(Path::new(
            "/definitely-not-a-real-directory-9f3a"
        )));
    }

    /// 工作台的审阅编辑器与文件浏览器都持有 `WorkspaceTheme` 快照；
    /// 主题/窗口透明度变化必须重新推给它们，否则打开工作台后改透明度，
    /// 这两块会一直停在旧底色。
    #[test]
    fn workbench_theme_changes_refresh_editor_and_explorer() {
        let source = include_str!("ai_workbench.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("production source");

        assert!(production.contains("observe_global::<gpui_component::Theme>"));
        assert!(production.contains("editor.set_theme(theme, cx)"));
        assert!(production.contains("explorer.set_theme(theme, cx)"));
        assert!(production.contains("add_subscription(theme_subscription"));
    }
}
