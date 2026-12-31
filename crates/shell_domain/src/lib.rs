//! `navopShell` 的领域实现。
//!
//! 当前覆盖 KnownHosts 与本地终端；SSH/SFTP/端口转发等较重的域
//! 后续按同样方式加入。

rust_i18n::i18n!("locales", fallback = "en");

mod connection_forms;
mod connection_openers;
mod lifecycle;
mod local_profile;

/// 应用级 SSH 会话共享服务获取口（见 [`lifecycle`]）。
pub use lifecycle::ssh_session_service;
#[cfg(feature = "nsh-host")]
mod native_terminal;
mod recording;
mod remote_desktop_window;
pub(crate) mod runtime_mcp;
mod session_logs;
mod settings;
mod shell_extras;
mod tab_restore;
mod terminal_theme_section;
mod terminals;
mod workbench_terminal;

use connection_forms::ShellConnectionFormProvider;
use connection_openers::{FtpConnectionOpener, SerialConnectionOpener, TelnetConnectionOpener};
use session_logs::SessionLogsPage;
use settings::ShellSettingsProvider;

use domain_api::{
    ConnectionOpener, Domain, DomainId, DomainRegistry, HomeContext, NotifyLevel, TabIntent,
    TabOpenOptions, TabOpener, TerminalProfileKind,
};
use gpui::{App, AppContext, Window};
use known_hosts_view::KnownHostsPage;
use one_core::settings::{AppSettings, LocalTerminalProfileKind};
use one_core::storage::{
    ConnectionType, RemoteDesktopProtocol as StoredRemoteDesktopProtocol, StoredConnection,
};
use one_core::tab_container::{TabItem, TabOpenMode};
use port_forwarding_view::{PortForwardingTab, PortForwardingTabConfig};
use remote_desktop::{RemoteDesktopConnectionOptions, RemoteDesktopProtocol};
use remote_desktop_view::{
    RemoteDesktopViewConfig, RemoteDesktopWorkspace, RemoteDesktopWorkspaceConfig,
};
use std::sync::Arc;
use terminal::{local_config_from_settings, local_config_from_settings_with_profile};
use terminal_view::{TerminalWorkspace, TerminalWorkspaceEvent};

pub struct ShellDomain;

fn register_mcp_toolsets() {
    mcp_host::register_toolset(
        mcp_host::McpToolset::Terminal,
        Arc::new(|cx: &App| {
            let Some(registry) = terminal_view::public_mcp::registry(cx) else {
                return Vec::new();
            };
            vec![
                mcp_host::runtime_provider(public_mcp::tools::terminal_exec_tool_registry(
                    registry.clone(),
                )),
                mcp_host::runtime_provider(public_mcp::tools::terminal_read_tool_registry(
                    registry.clone(),
                )),
                mcp_host::runtime_provider(public_mcp::tools::terminal_control_tool_registry(
                    registry.clone(),
                )),
                mcp_host::runtime_provider(
                    public_mcp::tools::terminal_write_command_tool_registry(registry.clone()),
                ),
                mcp_host::runtime_provider(public_mcp::tools::terminal_write_keys_tool_registry(
                    registry.clone(),
                )),
                mcp_host::runtime_provider(public_mcp::tools::remote_ops_tool_registry(registry)),
            ]
        }),
    );
    mcp_host::register_toolset(
        mcp_host::McpToolset::Sftp,
        Arc::new(|cx: &App| {
            let Some(repo) = mcp_host::connection_repository(cx) else {
                return Vec::new();
            };
            vec![mcp_host::runtime_provider(
                runtime_sftp::sftp_tools::sftp_tool_registry(repo),
            )]
        }),
    );

    mcp_host::register_toolset(
        mcp_host::McpToolset::Connections,
        Arc::new(|cx: &App| {
            let Some(repo) = mcp_host::connection_repository(cx) else {
                return Vec::new();
            };
            let workspaces = mcp_host::workspace_repository(cx);
            vec![mcp_host::runtime_provider(
                navop_runtime::connections::connection_tool_registry_with_workspaces(
                    repo, workspaces,
                ),
            )]
        }),
    );

    // 扩展声明的 AI 工具（plugin-ai-tools.md §11）：catalog 快照 → MCP handler
    // registry → provider。默认关闭（settings.tool_exposure.mcp.extensions）。
    mcp_host::register_toolset(
        mcp_host::McpToolset::Extensions,
        Arc::new(|cx: &App| {
            let Some(global) = cx.try_global::<universal_plugins::GlobalUniversalPluginService>()
            else {
                return Vec::new();
            };
            let service = global.service();
            let connections = mcp_host::connection_repository(cx).map(|repo| {
                Arc::new(universal_plugins::extension_tools::RepositoryConnectionSource::new(repo))
                    as universal_plugins::extension_tools::ConnectionStore
            });
            let disabled = one_core::settings::AppSettings::current(cx)
                .tool_exposure
                .disabled_extension_tools
                .clone();
            let (registry, changes) = universal_plugins::extension_tools::extension_mcp_tool_source(
                service,
                connections,
                disabled,
                universal_plugins::extension_tools::connection_session_opener(cx),
            );
            vec![Arc::new(
                public_mcp::tools::DynamicToolRuntimeMcpProvider::new(registry, changes),
            )]
        }),
    );
}

impl Domain for ShellDomain {
    fn id(&self) -> DomainId {
        DomainId::SHELL
    }

    fn register(&self, registry: &mut DomainRegistry) {
        domain_api::register_runtime_mcp_provider(std::sync::Arc::new(
            runtime_mcp::ShellRuntimeMcp,
        ));
        registry.register_tab_opener(Arc::new(KnownHostsTabOpener));
        registry.register_tab_opener(Arc::new(TerminalTabOpener));
        registry.register_tab_opener(Arc::new(SessionLogsTabOpener));
        registry.register_connection_opener(ConnectionType::SshSftp, Arc::new(SshConnectionOpener));
        registry.register_connection_opener(ConnectionType::Ftp, Arc::new(FtpConnectionOpener));
        registry
            .register_connection_opener(ConnectionType::Serial, Arc::new(SerialConnectionOpener));
        registry
            .register_connection_opener(ConnectionType::Telnet, Arc::new(TelnetConnectionOpener));
        registry.register_connection_opener(
            ConnectionType::PortForwarding,
            Arc::new(PortForwardingConnectionOpener),
        );
        registry.register_connection_opener(
            ConnectionType::Rdp,
            Arc::new(RemoteDesktopConnectionOpener),
        );
        registry.register_connection_opener(
            ConnectionType::Vnc,
            Arc::new(RemoteDesktopConnectionOpener),
        );
        registry.register_form_provider(Arc::new(ShellConnectionFormProvider));
        registry.register_settings_provider(Arc::new(ShellSettingsProvider));
        registry.register_shell_extras(Arc::new(shell_extras::ShellExtrasImpl));
        registry.register_file_open_handler(Arc::new(recording::RecordingFileOpenHandler));
        // Tab 会话恢复：把上次关闭时的终端 / SFTP / 远程桌面等标签重建出来。
        registry.register_tab_restorer(Arc::new(tab_restore::ShellTabRestorer));
        register_mcp_toolsets();
    }

    /// 终端领域的子系统初始化：SSH 会话服务、终端视图与远程桌面视图。
    fn refresh_keybindings(&self, cx: &mut App) {
        terminal_view::refresh_keybindings(cx);
        remote_desktop_view::refresh_keybindings(cx);
    }

    fn init(&self, cx: &mut App) -> anyhow::Result<()> {
        lifecycle::init(cx);
        shell_extras::init(cx);
        terminal_view::init(cx);
        remote_desktop_view::init(cx);
        #[cfg(feature = "nsh-host")]
        native_terminal::install(cx);
        workbench_terminal::install_workbench_terminal_provider();
        Ok(())
    }

    /// 先排空原生 RDP 宿主，再关停 SSH 传输。
    fn keybindings(&self, _cx: &App) -> Vec<gpui::KeyBinding> {
        let keystrokes = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        vec![gpui::KeyBinding::new(
            keystrokes,
            sftp_view::PasteUpload,
            Some(sftp_view::SFTP_VIEW_CONTEXT),
        )]
    }

    fn shutdown(&self, cx: &mut App) -> Option<gpui::Task<()>> {
        Some(lifecycle::shutdown(cx, "application shutdown".into()))
    }
}

struct SessionLogsTabOpener;

impl SessionLogsTabOpener {
    fn supports(intent: &TabIntent) -> bool {
        matches!(intent, TabIntent::SessionLogs)
    }
}

impl TabOpener for SessionLogsTabOpener {
    fn open(
        &self,
        intent: &TabIntent,
        mode: TabOpenMode,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_with_options(intent, TabOpenOptions::manual(mode), home, window, cx)
    }

    fn open_with_options(
        &self,
        intent: &TabIntent,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !Self::supports(intent) {
            return false;
        }
        let source = options.source.clone();
        home.open_tab_lazy_with_options(
            "session-logs".to_string(),
            options,
            window,
            cx,
            Box::new(move |window, cx| {
                let page = cx.new(|cx| SessionLogsPage::new(window, cx));
                TabItem::new("session-logs", "home", page).with_source(source)
            }),
        )
    }
}

struct KnownHostsTabOpener;

impl KnownHostsTabOpener {
    fn supports(intent: &TabIntent) -> bool {
        matches!(intent, TabIntent::KnownHosts)
    }
}

impl TabOpener for KnownHostsTabOpener {
    fn open(
        &self,
        intent: &TabIntent,
        mode: TabOpenMode,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_with_options(intent, TabOpenOptions::manual(mode), home, window, cx)
    }

    fn open_with_options(
        &self,
        intent: &TabIntent,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !Self::supports(intent) {
            return false;
        }
        let page = cx.new(|cx| KnownHostsPage::new(window, cx));
        let item = TabItem::from_dyn("known-hosts", "home", Arc::new(page))
            .with_source(options.source.clone());
        home.open_tab_with_options(item, options, window, cx)
    }
}

struct TerminalTabOpener;

impl TerminalTabOpener {
    fn supports(intent: &TabIntent) -> bool {
        matches!(intent, TabIntent::Terminal { .. })
    }
}

impl TabOpener for TerminalTabOpener {
    fn open(
        &self,
        intent: &TabIntent,
        mode: TabOpenMode,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_with_options(intent, TabOpenOptions::manual(mode), home, window, cx)
    }

    fn open_with_options(
        &self,
        intent: &TabIntent,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !Self::supports(intent) {
            return false;
        }
        let TabIntent::Terminal { profile } = intent else {
            return false;
        };
        let settings = AppSettings::global(cx);
        let kind = profile
            .as_ref()
            .map(|p| local_profile_kind(p.kind))
            .unwrap_or(settings.local_terminal_profile.kind);
        let (config, profile_title) = match profile.as_ref() {
            None => (
                local_config_from_settings(settings, None),
                local_terminal_profile_title_from_settings(settings),
            ),
            Some(descriptor) => match descriptor.kind {
                domain_api::TerminalProfileKind::Custom => {
                    let custom = descriptor.id.as_deref().and_then(|id| {
                        settings
                            .local_terminal_profile
                            .custom_profiles
                            .iter()
                            .find(|profile| profile.id == id)
                    });
                    let Some(custom) = custom else {
                        home.notify(NotifyLevel::Error, "自定义本地终端配置不存在", window, cx);
                        return false;
                    };
                    let title =
                        (!custom.name.trim().is_empty()).then(|| custom.name.trim().to_string());
                    (
                        terminal::local_config_from_custom_profile(custom, None),
                        title,
                    )
                }
                domain_api::TerminalProfileKind::Wsl => match descriptor.id.as_deref() {
                    Some(distro) if cfg!(target_os = "windows") => (
                        terminal::local_config_for_wsl_distro(distro),
                        Some(distro.trim().to_string()).filter(|s| !s.is_empty()),
                    ),
                    _ => (
                        local_config_from_settings_with_profile(
                            settings,
                            local_profile_kind(descriptor.kind),
                            None,
                        ),
                        local_terminal_kind_title(local_profile_kind(descriptor.kind)),
                    ),
                },
                kind => {
                    let local_kind = local_profile_kind(kind);
                    (
                        local_config_from_settings_with_profile(settings, local_kind, None),
                        local_terminal_kind_title(local_kind),
                    )
                }
            },
        };
        let config = match config {
            Ok(config) => config,
            Err(error) => {
                home.notify(
                    NotifyLevel::Error,
                    &format!("本地终端配置无效：{error}"),
                    window,
                    cx,
                );
                return false;
            }
        };
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let tab_id = format!("terminal-{timestamp}");
        let base_title = profile_title.as_deref().unwrap_or("Terminal");
        let tab_index = home.next_tab_index(base_title, cx);
        let restore_metadata = local_profile::snapshot_metadata(kind, profile.as_ref(), settings);
        let view = cx.new(|cx| {
            TerminalWorkspace::new_local_with_profile_title(
                config,
                profile_title,
                tab_index,
                window,
                cx,
            )
        });
        let item = TabItem::from_dyn(tab_id, "home", Arc::new(view))
            .with_metadata(restore_metadata)
            .with_source(options.source.clone());
        home.open_tab_with_focus_options(item, options, window, cx)
    }
}

fn local_terminal_profile_title_from_settings(settings: &AppSettings) -> Option<String> {
    match settings.local_terminal_profile.kind {
        one_core::settings::LocalTerminalProfileKind::Custom => settings
            .local_terminal_profile
            .selected_custom_profile()
            .map(|profile| profile.name.trim().to_string())
            .filter(|name| !name.is_empty()),
        kind => local_terminal_kind_title(kind),
    }
}

fn local_terminal_kind_title(kind: one_core::settings::LocalTerminalProfileKind) -> Option<String> {
    use one_core::settings::LocalTerminalProfileKind;
    match kind {
        LocalTerminalProfileKind::System => None,
        LocalTerminalProfileKind::PowerShell => Some("PowerShell".to_string()),
        LocalTerminalProfileKind::Cmd => Some("CMD".to_string()),
        LocalTerminalProfileKind::Wsl => Some("WSL".to_string()),
        LocalTerminalProfileKind::GitBash => Some("Git Bash".to_string()),
        LocalTerminalProfileKind::Zsh => Some("Zsh".to_string()),
        LocalTerminalProfileKind::Bash => Some("Bash".to_string()),
        LocalTerminalProfileKind::Fish => Some("Fish".to_string()),
        LocalTerminalProfileKind::Nushell => Some("Nushell".to_string()),
        LocalTerminalProfileKind::Custom => None,
    }
}

struct SshConnectionOpener;

impl ConnectionOpener for SshConnectionOpener {
    fn open(
        &self,
        connection: &StoredConnection,
        mode: TabOpenMode,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_with_options(connection, TabOpenOptions::manual(mode), home, window, cx)
    }

    fn open_with_options(
        &self,
        connection: &StoredConnection,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if connection.connection_type != ConnectionType::SshSftp {
            return false;
        }
        // SSH 条目同时具备终端与双栏文件视图两种形态，按打开方式偏好分流。
        if connection.effective_open_mode() == one_core::storage::PreferredOpenMode::DualPane {
            return self.open_sftp_with_options(connection, options, home, window, cx);
        }
        self.open_ssh_terminal(connection, None, options, home, window, cx)
    }

    fn open_sftp(
        &self,
        connection: &StoredConnection,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_sftp_with_options(
            connection,
            TabOpenOptions::manual(TabOpenMode::Activate),
            home,
            window,
            cx,
        )
    }

    fn open_sftp_with_options(
        &self,
        connection: &StoredConnection,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_sftp_impl(connection, options, home, window, cx)
    }
}

impl SshConnectionOpener {
    /// 打开 SSH 终端；`working_dir` 用于「SFTP 在某目录下开终端」这类入口。
    pub(crate) fn open_ssh_terminal(
        &self,
        connection: &StoredConnection,
        working_dir: Option<String>,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if connection.connection_type != ConnectionType::SshSftp {
            return false;
        }
        let connection_id = connection.id.unwrap_or(0);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let tab_id = format!("ssh-terminal-{connection_id}-{timestamp}");
        let tab_index = home.next_tab_index(&connection.name, cx);
        let sync_path = AppSettings::global(cx).terminal_sync_path_with_terminal;
        let terminal = cx.new(|cx| {
            TerminalWorkspace::new_ssh_with_index(
                connection.clone(),
                tab_index,
                window,
                cx,
                working_dir.as_deref(),
                sync_path,
            )
        });
        let window_handle = window.window_handle();
        let subscription_source = options.source.clone();
        let subscription = cx.subscribe(&terminal, move |_, event: &TerminalWorkspaceEvent, cx| {
            let Some(host) = app_kit::shell_host() else {
                return;
            };
            match event {
                TerminalWorkspaceEvent::OpenSftp(connection) => {
                    let connection = connection.clone();
                    let source = subscription_source.clone();
                    let _ = window_handle.update(cx, move |_, window, cx| {
                        host.open_sftp_with_source(connection, source, window, cx);
                    });
                }
                TerminalWorkspaceEvent::SaveAsConnection(connection) => {
                    let connection = connection.clone();
                    let _ = window_handle.update(cx, move |_, window, cx| {
                        host.save_temporary_connection(connection, window, cx);
                    });
                }
            }
        });
        home.keep_subscription(subscription);
        let item = TabItem::new(tab_id, "ssh", terminal).with_source(options.source.clone());
        home.open_tab_with_options(item, options, window, cx)
    }

    fn open_sftp_impl(
        &self,
        connection: &StoredConnection,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !matches!(
            connection.connection_type,
            ConnectionType::SshSftp | ConnectionType::Ftp
        ) {
            return false;
        }
        connection_openers::TabEnvironment {
            options,
            home,
            window,
            cx,
        }
        .open_sftp_view(connection)
    }
}

struct PortForwardingConnectionOpener;

impl ConnectionOpener for PortForwardingConnectionOpener {
    fn open(
        &self,
        connection: &StoredConnection,
        mode: TabOpenMode,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_with_options(connection, TabOpenOptions::manual(mode), home, window, cx)
    }

    fn open_with_options(
        &self,
        connection: &StoredConnection,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if connection.connection_type != ConnectionType::PortForwarding {
            return false;
        }
        let Ok(config) = port_forwarding_config(connection, home) else {
            return false;
        };
        let connection_id = connection.id.unwrap_or(0);
        let tab_id = format!("port-forwarding-{connection_id}");
        let source = options.source.clone();
        home.open_tab_lazy_with_options(
            tab_id.clone(),
            options,
            window,
            cx,
            Box::new(move |_window, cx| {
                let tab = cx.new(|cx| PortForwardingTab::new(config, cx));
                TabItem::new(tab_id, "home", tab).with_source(source)
            }),
        )
    }
}

struct RemoteDesktopConnectionOpener;

impl ConnectionOpener for RemoteDesktopConnectionOpener {
    fn open(
        &self,
        connection: &StoredConnection,
        mode: TabOpenMode,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.open_with_options(connection, TabOpenOptions::manual(mode), home, window, cx)
    }

    fn open_with_options(
        &self,
        connection: &StoredConnection,
        options: TabOpenOptions,
        home: &mut dyn HomeContext,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let protocol = match connection.connection_type {
            ConnectionType::Rdp => RemoteDesktopProtocol::Rdp,
            ConnectionType::Vnc => RemoteDesktopProtocol::Vnc,
            _ => return false,
        };
        // 已注册的 RDP/VNC 域不再回退到 main 的旧实现；失败提示由宿主完成。
        let Some(connection) = home.resolve_connection_credentials(connection, window, cx) else {
            return true;
        };
        let Some(options_remote) = remote_desktop_options(&connection, protocol) else {
            return true;
        };
        let tab_id = remote_desktop_tab_id(protocol, connection.id);
        let tab_index = home.next_tab_index(&connection.name, cx);
        let title = connection.name.clone();
        let tab_kind = remote_desktop_tab_kind(protocol);
        let source = options.source.clone();
        home.open_tab_lazy_with_options(
            tab_id.clone(),
            options,
            window,
            cx,
            Box::new(move |window, cx| {
                let pane_tab_id = tab_id.clone();
                let pane_tab_from = tab_kind.to_string();
                let workspace = cx.new(move |cx| {
                    RemoteDesktopWorkspace::new(
                        RemoteDesktopWorkspaceConfig {
                            view: RemoteDesktopViewConfig {
                                options: options_remote,
                                title,
                                tab_index,
                                standalone_window: false,
                            },
                            tab_id: pane_tab_id,
                            tab_from: pane_tab_from,
                            tab_metadata: Default::default(),
                        },
                        window,
                        cx,
                    )
                });
                TabItem::new(tab_id, tab_kind, workspace).with_source(source)
            }),
        )
    }
}

fn remote_desktop_options(
    connection: &StoredConnection,
    protocol: RemoteDesktopProtocol,
) -> Option<RemoteDesktopConnectionOptions> {
    let mut params = connection.to_remote_desktop_params().ok()?;
    params.protocol = match protocol {
        RemoteDesktopProtocol::Rdp => StoredRemoteDesktopProtocol::Rdp,
        RemoteDesktopProtocol::Vnc => StoredRemoteDesktopProtocol::Vnc,
    };
    Some(RemoteDesktopConnectionOptions::from_storage_params(params))
}

fn remote_desktop_tab_kind(protocol: RemoteDesktopProtocol) -> &'static str {
    match protocol {
        RemoteDesktopProtocol::Rdp => "rdp",
        RemoteDesktopProtocol::Vnc => "vnc",
    }
}

/// 已保存的连接按 id 复用同一个标签页；JumpServer 深链接这类临时会话没有 id，
/// 必须每次开新标签页，否则第二个资产会命中已有的 `rdp-0` 被并进第一条会话。
fn remote_desktop_tab_id(protocol: RemoteDesktopProtocol, connection_id: Option<i64>) -> String {
    let kind = remote_desktop_tab_kind(protocol);
    match connection_id {
        Some(connection_id) => format!("{kind}-{connection_id}"),
        // 同一毫秒里连续点两个链接也会撞车，所以再叠一个进程内自增序号。
        None => format!(
            "{kind}-ephemeral-{}-{}",
            unix_millis(),
            next_ephemeral_seq()
        ),
    }
}

fn unix_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn next_ephemeral_seq() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn port_forwarding_config(
    connection: &StoredConnection,
    home: &mut dyn HomeContext,
) -> anyhow::Result<PortForwardingTabConfig> {
    connection
        .id
        .ok_or_else(|| anyhow::anyhow!("missing connection id"))?;
    let params = connection.to_port_forwarding_params()?;
    let ssh_connection = home
        .connections()
        .iter()
        .find(|conn| conn.id == Some(params.ssh_connection_id))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("referenced SSH connection is missing"))?;
    let runtime = home
        .port_forwarding_runtime()
        .ok_or_else(|| anyhow::anyhow!("port forwarding runtime is unavailable"))?;
    PortForwardingTabConfig::new(connection.clone(), ssh_connection, runtime)
}

fn local_profile_kind(kind: TerminalProfileKind) -> LocalTerminalProfileKind {
    match kind {
        TerminalProfileKind::System => LocalTerminalProfileKind::System,
        TerminalProfileKind::PowerShell => LocalTerminalProfileKind::PowerShell,
        TerminalProfileKind::Cmd => LocalTerminalProfileKind::Cmd,
        TerminalProfileKind::Wsl => LocalTerminalProfileKind::Wsl,
        TerminalProfileKind::GitBash => LocalTerminalProfileKind::GitBash,
        TerminalProfileKind::Zsh => LocalTerminalProfileKind::Zsh,
        TerminalProfileKind::Bash => LocalTerminalProfileKind::Bash,
        TerminalProfileKind::Fish => LocalTerminalProfileKind::Fish,
        TerminalProfileKind::Nushell => LocalTerminalProfileKind::Nushell,
        TerminalProfileKind::Custom => LocalTerminalProfileKind::Custom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_domain_registers_its_tab_restorer() {
        let mut registry = DomainRegistry::default();
        ShellDomain.register(&mut registry);
        assert_eq!(1, registry.tab_restorers().len());
        let keys = registry.tab_restorers()[0].content_keys();
        for key in [
            "Terminal",
            "SFTP",
            "RemoteDesktop",
            "KnownHosts",
            "SessionLogs",
        ] {
            assert!(keys.contains(&key), "缺少 {key}");
        }
    }

    #[test]
    fn shell_domain_has_stable_id() {
        assert_eq!(ShellDomain.id(), DomainId::SHELL);
    }

    #[test]
    fn shell_domain_registers_ssh_connection_opener() {
        let mut registry = DomainRegistry::default();
        ShellDomain.register(&mut registry);
        assert!(registry.has_connection_opener(ConnectionType::SshSftp));
    }

    #[test]
    fn shell_domain_registers_terminal_and_file_openers() {
        let mut registry = DomainRegistry::default();
        ShellDomain.register(&mut registry);
        assert!(registry.has_connection_opener(ConnectionType::Ftp));
        assert!(registry.has_connection_opener(ConnectionType::Serial));
        assert!(registry.has_connection_opener(ConnectionType::Telnet));
    }

    #[test]
    fn shell_domain_registers_port_forwarding_opener() {
        let mut registry = DomainRegistry::default();
        ShellDomain.register(&mut registry);
        assert!(registry.has_connection_opener(ConnectionType::PortForwarding));
    }

    #[test]
    fn shell_domain_registers_remote_desktop_openers() {
        let mut registry = DomainRegistry::default();
        ShellDomain.register(&mut registry);
        assert!(registry.has_connection_opener(ConnectionType::Rdp));
        assert!(registry.has_connection_opener(ConnectionType::Vnc));
    }

    #[test]
    fn remote_desktop_tab_id_is_stable_per_connection_and_protocol() {
        assert_eq!(
            remote_desktop_tab_id(RemoteDesktopProtocol::Rdp, Some(42)),
            "rdp-42"
        );
        assert_eq!(
            remote_desktop_tab_id(RemoteDesktopProtocol::Vnc, Some(42)),
            "vnc-42"
        );
        assert_ne!(
            remote_desktop_tab_id(RemoteDesktopProtocol::Rdp, Some(42)),
            remote_desktop_tab_id(RemoteDesktopProtocol::Vnc, Some(42))
        );
    }

    #[test]
    fn ephemeral_remote_desktop_sessions_get_a_fresh_tab_each_time() {
        let first = remote_desktop_tab_id(RemoteDesktopProtocol::Rdp, None);
        let second = remote_desktop_tab_id(RemoteDesktopProtocol::Rdp, None);
        assert!(first.starts_with("rdp-ephemeral-"), "{first}");
        assert_ne!(first, second);
        assert_ne!(first, "rdp-0");
    }

    #[test]
    fn session_logs_opener_only_accepts_session_logs_intent() {
        assert!(SessionLogsTabOpener::supports(&TabIntent::SessionLogs));
        assert!(!SessionLogsTabOpener::supports(&TabIntent::KnownHosts));
    }

    #[test]
    fn known_hosts_opener_only_accepts_known_hosts_intent() {
        assert!(KnownHostsTabOpener::supports(&TabIntent::KnownHosts));
        assert!(!KnownHostsTabOpener::supports(&TabIntent::PortForwarding));
    }

    #[test]
    fn terminal_opener_only_accepts_terminal_intent() {
        assert!(TerminalTabOpener::supports(&TabIntent::Terminal {
            profile: None
        }));
        assert!(!TerminalTabOpener::supports(&TabIntent::KnownHosts));
    }
}
