use crate::home_tab::HomePage;
use domain_api::{HomeContext, NotifyLevel, TabHost, TabOpenOptions};
use gpui::{App, Subscription, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use one_core::storage::{StoredConnection, Workspace};
use one_core::tab_container::{TabItem, TabOpenMode};
use one_core::tab_source::{TAB_SOURCE_METADATA_KEY, TabSource};
use std::sync::Arc;

fn with_default_source(item: TabItem, source: TabSource) -> TabItem {
    if item.metadata().contains_key(TAB_SOURCE_METADATA_KEY) {
        item
    } else {
        item.with_source(source)
    }
}

fn with_open_options(item: TabItem, options: &TabOpenOptions) -> TabItem {
    let item = with_default_source(item, options.source.clone());
    if let Some(title) = options.source_title.as_deref() {
        item.with_source_title(title)
    } else {
        item
    }
}

impl TabHost for HomePage {
    fn open_tab(
        &mut self,
        item: TabItem,
        mode: TabOpenMode,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_tab_with_options(item, TabOpenOptions::manual(mode), window, cx)
    }

    fn open_tab_with_options(
        &mut self,
        item: TabItem,
        options: TabOpenOptions,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let item = with_open_options(item, &options);
        let tab_container = self.tab_container.clone();
        let tab_id = item.id();
        window.defer(cx, move |window, cx| {
            tab_container.update(cx, |container, cx| {
                if options.mode == TabOpenMode::Activate {
                    if !container.activate_tab_by_id(tab_id.as_ref(), window, cx) {
                        container.add_tab_with_mode(item, options.mode, window, cx);
                    }
                    return;
                }
                let exists = container
                    .tabs()
                    .iter()
                    .any(|tab| tab.id() == tab_id.as_ref());
                if !exists {
                    container.add_tab_with_mode(item, options.mode, window, cx);
                }
            });
        });
        true
    }

    fn open_tab_with_focus(&mut self, item: TabItem, window: &mut Window, cx: &mut App) -> bool {
        self.open_tab_with_focus_options(
            item,
            TabOpenOptions::manual(TabOpenMode::Activate),
            window,
            cx,
        )
    }

    fn open_tab_with_focus_options(
        &mut self,
        item: TabItem,
        options: TabOpenOptions,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if options.mode == TabOpenMode::Background {
            return self.open_tab_with_options(item, options, window, cx);
        }
        let item = with_open_options(item, &options);
        let tab_container = self.tab_container.clone();
        window.defer(cx, move |window, cx| {
            tab_container.update(cx, |container, cx| {
                container.add_and_activate_tab_with_focus(item, window, cx)
            });
        });
        true
    }

    fn open_tab_lazy(
        &mut self,
        id: String,
        mode: TabOpenMode,
        window: &mut Window,
        cx: &mut App,
        build: Box<dyn FnOnce(&mut Window, &mut App) -> TabItem>,
    ) -> bool {
        self.open_tab_lazy_with_options(id, TabOpenOptions::manual(mode), window, cx, build)
    }

    fn open_tab_lazy_with_options(
        &mut self,
        id: String,
        options: TabOpenOptions,
        window: &mut Window,
        cx: &mut App,
        build: Box<dyn FnOnce(&mut Window, &mut App) -> TabItem>,
    ) -> bool {
        let tab_container = self.tab_container.clone();
        let mode = options.mode;
        window.defer(cx, move |window, cx| {
            tab_container.update(cx, |container, cx| {
                container.activate_or_add_tab_lazy_with_mode(
                    id,
                    mode,
                    move |window, cx| with_open_options(build(window, cx), &options),
                    window,
                    cx,
                );
            });
        });
        true
    }
}

impl HomeContext for HomePage {
    fn connections(&self) -> &[StoredConnection] {
        &self.connections
    }

    fn workspace(&self, id: i64) -> Option<Workspace> {
        self.workspaces
            .iter()
            .find(|workspace| workspace.id == Some(id))
            .cloned()
    }

    fn sort_connections(&self, connections: &mut [StoredConnection], cx: &App) {
        let sort_order = if cx.has_global::<crate::setting_tab::AppSettings>() {
            crate::setting_tab::AppSettings::global(cx).connection_sort_order
        } else {
            Default::default()
        };
        crate::connection_sort::sort_connections(connections, sort_order);
    }

    fn database_open_mode(&self, cx: &App) -> domain_api::DatabaseTabMode {
        let mode = if cx.has_global::<crate::setting_tab::AppSettings>() {
            crate::setting_tab::AppSettings::global(cx).database_open_mode
        } else {
            one_core::settings::DatabaseOpenMode::default()
        };
        match mode {
            one_core::settings::DatabaseOpenMode::Single => domain_api::DatabaseTabMode::Single,
            one_core::settings::DatabaseOpenMode::Workspace => {
                domain_api::DatabaseTabMode::Workspace
            }
        }
    }

    fn next_tab_index(&self, base_title: &str, cx: &App) -> Option<usize> {
        self.next_available_tab_index(base_title, cx)
    }

    fn keep_subscription(&mut self, subscription: Subscription) {
        self._subscriptions.push(subscription);
    }

    fn resolve_connection_credentials(
        &mut self,
        connection: &StoredConnection,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<StoredConnection> {
        crate::home_tab::connection_open::resolve_connection_credentials(connection, window, cx)
    }

    fn port_forwarding_runtime(
        &self,
    ) -> Option<Arc<tokio::sync::Mutex<domain_api::PortForwardingRuntime>>> {
        // 运行时由 shell 领域持有，公共壳只向注册表询问。
        app_kit::registry()
            .shell_extras()
            .and_then(|extras| extras.port_forwarding_runtime())
    }

    fn notify(&mut self, level: NotifyLevel, message: &str, window: &mut Window, cx: &mut App) {
        let notification = match level {
            NotifyLevel::Info => Notification::info(message.to_string()),
            NotifyLevel::Warning => Notification::warning(message.to_string()),
            NotifyLevel::Error => Notification::error(message.to_string()),
        };
        window.push_notification(notification, cx);
    }
}

/// 全量产品的 shell 宿主：领域事件回到当前 `HomePage`。
#[cfg(feature = "shell")]
pub(crate) struct NavopShellHost;

#[cfg(feature = "shell")]
impl app_kit::ShellHost for NavopShellHost {
    fn open_sftp(&self, connection: StoredConnection, window: &mut Window, cx: &mut App) {
        self.open_sftp_with_source(connection, TabSource::Manual, window, cx);
    }

    fn open_sftp_with_source(
        &self,
        connection: StoredConnection,
        source: TabSource,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(home) = cx
            .try_global::<crate::navop_app::GlobalHomePage>()
            .map(|global| global.home_page.clone())
        else {
            return;
        };
        home.update(cx, |home, cx| {
            home.open_sftp_view_with_source(connection, source, window, cx);
        });
    }

    fn save_temporary_connection(
        &self,
        connection: StoredConnection,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(home) = cx
            .try_global::<crate::navop_app::GlobalHomePage>()
            .map(|global| global.home_page.clone())
        else {
            return;
        };
        home.update(cx, |home, cx| {
            home.show_save_temporary_connection_form(connection, window, cx);
        });
    }

    fn open_local_terminal(&self, working_dir: String, window: &mut Window, cx: &mut App) {
        self.open_local_terminal_with_source(working_dir, TabSource::Manual, window, cx);
    }

    fn open_local_terminal_with_source(
        &self,
        working_dir: String,
        source: TabSource,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(home) = cx
            .try_global::<crate::navop_app::GlobalHomePage>()
            .map(|global| global.home_page.clone())
        else {
            return;
        };
        home.update(cx, |home, cx| {
            home.open_sftp_local_terminal_with_source(working_dir, source, window, cx);
        });
    }

    fn open_ssh_terminal(
        &self,
        connection: StoredConnection,
        working_dir: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.open_ssh_terminal_with_source(connection, working_dir, TabSource::Manual, window, cx);
    }

    fn open_ssh_terminal_with_source(
        &self,
        connection: StoredConnection,
        working_dir: String,
        source: TabSource,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(home) = cx
            .try_global::<crate::navop_app::GlobalHomePage>()
            .map(|global| global.home_page.clone())
        else {
            return;
        };
        home.update(cx, |home, cx| {
            home.open_sftp_ssh_terminal_with_source(connection, working_dir, source, window, cx);
        });
    }

    fn open_session_log_file(&self, path: std::path::PathBuf, window: &mut Window, cx: &mut App) {
        if let Some(extras) = app_kit::registry().shell_extras() {
            extras.open_session_log(path, window, cx);
        }
    }
}
