use super::*;
#[cfg(feature = "shell")]
use one_core::tab_container::TabContainerEvent;
#[cfg(feature = "shell")]
use terminal_view::{TerminalWorkspace, TerminalWorkspaceEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StartupMasterKeyPolicy {
    pub(super) restore_from_storage: bool,
    pub(super) prompt_for_unlock: bool,
    pub(super) forget_persisted_key: bool,
}

pub(super) fn startup_master_key_policy(
    require_master_key_on_startup: bool,
    has_repo_password: bool,
) -> StartupMasterKeyPolicy {
    if require_master_key_on_startup {
        StartupMasterKeyPolicy {
            restore_from_storage: false,
            prompt_for_unlock: has_repo_password,
            forget_persisted_key: true,
        }
    } else {
        StartupMasterKeyPolicy {
            restore_from_storage: has_repo_password,
            prompt_for_unlock: false,
            forget_persisted_key: false,
        }
    }
}

impl HomePage {
    pub fn new(
        tab_container: Entity<TabContainer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_query = cx.new(|_| String::new());
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Home.search_placeholder"))
                .clean_on_escape()
        });
        let persisted_user_id = load_auth_data().map(|(_, _, user_id, _)| user_id);

        // 订阅搜索输入变化；回车时若是 ssh 命令则直接进入快速连接。
        let query_clone = search_query.clone();
        cx.subscribe_in(
            &search_input,
            window,
            move |this, input, event, window, cx| match event {
                InputEvent::Change => {
                    query_clone.update(cx, |q, cx| {
                        *q = input.read(cx).text().to_string();
                        cx.notify();
                    });
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let query = input.read(cx).text().to_string();
                    let default_encoding =
                        one_core::settings::AppSettings::global(cx).terminal_default_encoding;
                    if crate::home::home_connection_quick_open::
                        temporary_ssh_connection_with_encoding(&query, default_encoding)
                        .is_some()
                    {
                        this.show_connection_quick_open_with_query(query, window, cx);
                    }
                }
                _ => {}
            },
        )
        .detach();

        // 复制出的终端标签由 TabContainer 内部创建，需在此补上 OpenSftp / SaveAsConnection 的响应。
        // 独立数据产品不带 shell 领域，没有终端标签，这段订阅只在 shell 特性下编译。
        #[cfg(feature = "shell")]
        {
            cx.subscribe_in(
                &tab_container,
                window,
                |this, tab_container, event: &TabContainerEvent, window, cx| {
                    let TabContainerEvent::TabDuplicated { id } = event else {
                        return;
                    };
                    let duplicated = tab_container
                        .read(cx)
                        .tabs()
                        .iter()
                        .find(|tab| tab.id() == id.as_str())
                        .cloned();
                    let Some(duplicated) = duplicated else {
                        return;
                    };
                    let source = duplicated.source();
                    let terminal = duplicated
                        .content()
                        .view()
                        .downcast::<TerminalWorkspace>()
                        .ok();
                    if let Some(terminal) = terminal {
                        this.subscribe_terminal_workspace_events(&terminal, source, window, cx);
                    }
                },
            )
            .detach();
        }

        let mut page = Self {
            focus_handle: cx.focus_handle(),
            selected_filter: ConnectionFilter::All,
            connection_type_filter: Default::default(),
            connection_layout: AppSettings::current(cx).connection_management_view.into(),
            column_path: Default::default(),
            column_scroll_handle: ScrollHandle::new(),
            pending_column_reveal: None,
            navigation_connection_manager_open: false,
            search_placeholder: t!("Home.search_placeholder").to_string().into(),
            sidebar_collapsed: !AppSettings::global(cx).home_navigation_menu_expanded,
            collapsed_groups: HashSet::new(),
            recent_collapsed: false,
            workspaces: Vec::new(),
            connections: Vec::new(),
            tab_container,
            connection_sidebar: None,
            search_input,
            search_query,
            editing_connection_id: None,
            selected_connection_id: None,
            connection_selection: Default::default(),
            drag_selection: Default::default(),
            suppress_next_click: false,
            #[cfg(feature = "shell")]
            host_metrics: Default::default(),
            filtered_workspace_ids: HashSet::new(),
            workspace_filter_open: false,
            account_menu_open: false,
            workspace_filter_list: None,
            _subscriptions: Vec::new(),
            cloud_sync_service: Arc::new(std::sync::RwLock::new(CloudSyncService::new())),
            cloud_error: None,
            syncing: false,
            sync_requested: false,
            pending_conflicts: Vec::new(),
            auth_service: crate::auth::get_auth_service(cx),
            current_user: None,
            logging_in: false,
            auth_error: None,
            master_key_unlock_prompt_pending: false,
            tab_restore_installed: false,
            master_key_dialog_open: false,
            connection_double_click: Default::default(),
            team_permissions: TeamPermissionSnapshot::from_persisted_user_id(persisted_user_id),
        };

        // 使用持久化身份预载本地团队权限，不等待在线会话恢复。
        page.load_team_options(cx);
        // 异步加载工作区
        page.load_workspaces(cx);

        let has_repo_password = crypto::has_repo_password_set();
        let settings = AppSettings::current(cx);
        let master_key_policy =
            startup_master_key_policy(settings.master_key_on_startup_required(), has_repo_password);
        if master_key_policy.forget_persisted_key
            && let Err(error) = crypto::forget_persisted_master_key()
        {
            tracing::warn!("删除自动解锁主密钥失败: {error}");
        }

        // 仅在未启用启动锁时尝试从存储后端恢复主密钥
        let key_restored =
            master_key_policy.restore_from_storage && crypto::try_restore_master_key();
        if key_restored {
            tracing::info!("已恢复主密钥");
            // 恢复出的旧版验证信封在这里顺带迁到 Argon2id（失败不阻塞启动）
            crate::master_key_flow::run_kdf_upgrade_after_unlock(cx);
        } else if master_key_policy.prompt_for_unlock
            || master_key_policy.restore_from_storage && has_repo_password
        {
            tracing::warn!("启动时需要用户输入主密钥解锁");
            page.master_key_unlock_prompt_pending = true;
        } else {
            tracing::info!("首次使用，需要设置主密钥");
        }

        // 在恢复主密钥后再加载连接，避免解密阶段出现空密码
        page.load_connections(cx);

        // 尝试恢复登录会话
        page.try_restore_session(cx);

        // 订阅全局连接事件，当连接创建/更新时刷新列表并自动同步
        if let Some(notifier) = get_notifier(cx) {
            cx.subscribe(
                &notifier,
                |this, _, event: &ConnectionDataEvent, cx| match event {
                    ConnectionDataEvent::ConnectionCreated { connection } => {
                        // 立即将新连接添加到列表，避免异步加载的时序问题
                        this.connections.push(connection.clone());
                        cx.notify();
                        #[cfg(feature = "shell")]
                        this.sync_monitor_tab_connections(cx);
                        // 然后异步重新加载以确保数据一致性
                        this.load_connections(cx);
                        // 如果已登录且密钥已解锁，自动触发同步
                        if should_auto_navop_cloud_sync(cx, this.current_user.is_some()) {
                            tracing::info!("连接数据变化，自动触发云同步");
                            this.trigger_sync(cx);
                        }
                    }
                    ConnectionDataEvent::ConnectionUpdated { connection } => {
                        // 立即更新列表中的连接，避免异步加载的时序问题
                        if let Some(pos) =
                            this.connections.iter().position(|c| c.id == connection.id)
                        {
                            this.connections[pos] = connection.clone();
                        } else {
                            // 如果找不到，添加到列表
                            this.connections.push(connection.clone());
                        }
                        cx.notify();
                        #[cfg(feature = "shell")]
                        this.sync_monitor_tab_connections(cx);
                        // 然后异步重新加载以确保数据一致性
                        this.load_connections(cx);
                        // 如果已登录且密钥已解锁，自动触发同步
                        if should_auto_navop_cloud_sync(cx, this.current_user.is_some()) {
                            tracing::info!("连接数据变化，自动触发云同步");
                            this.trigger_sync(cx);
                        }
                    }
                    ConnectionDataEvent::ConnectionDeleted { connection_id, .. } => {
                        // 立即从列表中移除连接
                        this.connections.retain(|c| c.id != Some(*connection_id));
                        cx.notify();
                        #[cfg(feature = "shell")]
                        this.sync_monitor_tab_connections(cx);
                        // 然后异步重新加载以确保数据一致性
                        this.load_connections(cx);
                        // 如果已登录且密钥已解锁，自动触发同步
                        if should_auto_navop_cloud_sync(cx, this.current_user.is_some()) {
                            tracing::info!("连接数据变化，自动触发云同步");
                            this.trigger_sync(cx);
                        }
                    }
                    ConnectionDataEvent::WorkspaceCreated { .. }
                    | ConnectionDataEvent::WorkspaceUpdated { .. } => {
                        this.load_workspaces(cx);
                        // 如果已登录且密钥已解锁，自动触发同步
                        if should_auto_navop_cloud_sync(cx, this.current_user.is_some()) {
                            tracing::info!("工作区数据变化，自动触发云同步");
                            this.trigger_sync(cx);
                        }
                    }
                    ConnectionDataEvent::WorkspaceDeleted { .. } => {
                        // 分组删除会把直属连接提升一层，连接归属随之变化；只重载
                        // 分组会让连接继续指向已不存在的工作区，在树里凭空消失。
                        this.load_workspaces(cx);
                        this.load_connections(cx);
                        // 如果已登录且密钥已解锁，自动触发同步
                        if should_auto_navop_cloud_sync(cx, this.current_user.is_some()) {
                            tracing::info!("工作区数据变化，自动触发云同步");
                            this.trigger_sync(cx);
                        }
                    }
                    ConnectionDataEvent::CredentialCreated { .. }
                    | ConnectionDataEvent::CredentialUpdated { .. }
                    | ConnectionDataEvent::CredentialDeleted { .. }
                    | ConnectionDataEvent::SchemaChanged { .. }
                    | ConnectionDataEvent::TableDataCleared { .. } => {
                        // 钥匙串增量同步由 personal_sync_runtime 处理；
                        // SchemaChanged 由 db_tree_view 处理，此处无需操作。
                        // TableDataCleared 属于数据级事件，由表数据页签处理。
                    }
                    ConnectionDataEvent::CloudSyncRequested => {
                        this.trigger_sync(cx);
                    }
                    ConnectionDataEvent::TeamCacheUpdated => {
                        this.load_team_options(cx);
                    }
                },
            )
            .detach();
        }

        #[cfg(feature = "shell")]
        page.start_host_metrics_refresh(cx);

        page
    }

    /// 主密钥就绪后再恢复标签。
    ///
    /// 启动锁开启时，首帧不能先恢复数据库标签：连接仓库此时尚未解密，恢复出的
    /// 数据库会话会带着空密码注册并持续失败。解锁流程会在重新加载连接列表后
    /// 调用本方法；未启用启动锁时由应用构造阶段直接调用。
    pub(crate) fn install_tab_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_restore_installed || self.saved_connections_locked() {
            return;
        }
        app_kit::tabs::install(self.tab_container.clone(), window, cx);
        self.tab_restore_installed = true;
    }

    /// 复制出的终端标签由 TabContainer 内部克隆创建，需补上 OpenSftp / SaveAsConnection 的响应。
    #[cfg(feature = "shell")]
    pub(super) fn subscribe_terminal_workspace_events(
        &mut self,
        terminal: &Entity<TerminalWorkspace>,
        source: one_core::tab_source::TabSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription_source = source;
        let subscription = cx.subscribe_in(
            terminal,
            window,
            move |_, _, event: &TerminalWorkspaceEvent, window, cx| {
                let Some(host) = app_kit::shell_host() else {
                    return;
                };
                match event {
                    TerminalWorkspaceEvent::OpenSftp(connection) => {
                        host.open_sftp_with_source(
                            connection.clone(),
                            subscription_source.clone(),
                            window,
                            cx,
                        );
                    }
                    TerminalWorkspaceEvent::SaveAsConnection(connection) => {
                        host.save_temporary_connection(connection.clone(), window, cx);
                    }
                }
            },
        );
        self._subscriptions.push(subscription);
    }
}

#[cfg(test)]
mod tests {
    use super::{StartupMasterKeyPolicy, startup_master_key_policy};

    #[test]
    fn startup_lock_requires_unlock_without_restoring_the_saved_key() {
        assert_eq!(
            StartupMasterKeyPolicy {
                restore_from_storage: false,
                prompt_for_unlock: true,
                forget_persisted_key: true,
            },
            startup_master_key_policy(true, true)
        );
    }

    #[test]
    fn startup_lock_does_not_prompt_before_a_master_key_exists() {
        assert_eq!(
            StartupMasterKeyPolicy {
                restore_from_storage: false,
                prompt_for_unlock: false,
                forget_persisted_key: true,
            },
            startup_master_key_policy(true, false)
        );
    }

    #[test]
    fn default_startup_behavior_keeps_existing_auto_restore_flow() {
        assert_eq!(
            StartupMasterKeyPolicy {
                restore_from_storage: true,
                prompt_for_unlock: false,
                forget_persisted_key: false,
            },
            startup_master_key_policy(false, true)
        );
    }

    #[test]
    fn home_startup_applies_the_master_key_policy() {
        let source = include_str!("lifecycle.rs");
        let constructor = source
            .split("pub fn new(")
            .nth(1)
            .and_then(|source| source.split("\n        page\n").next())
            .expect("HomePage::new source");
        let normalized_constructor = constructor.split_whitespace().collect::<Vec<_>>().join(" ");

        assert!(
            normalized_constructor.contains("let master_key_policy = startup_master_key_policy(")
        );
        assert!(constructor.contains("master_key_policy.forget_persisted_key"));
        assert!(constructor.contains("master_key_policy.restore_from_storage"));
        assert!(constructor.contains("master_key_policy.prompt_for_unlock"));
    }

    #[test]
    fn tab_restore_waits_until_saved_connections_are_unlocked() {
        let source = include_str!("lifecycle.rs");
        let method = concat!("pub(crate) fn install_", "tab_restore(");
        let guard = concat!(
            "if self.tab_",
            "restore_installed || self.saved_connections_locked()"
        );
        let install = concat!(
            "app_kit::tabs::install(self.tab_",
            "container.clone(), window, cx)"
        );

        assert!(source.contains(method));
        assert!(
            source.contains(guard),
            "标签恢复必须先确认主密钥已解锁，并保证只安装一次"
        );
        assert!(source.contains(install));
    }
}
