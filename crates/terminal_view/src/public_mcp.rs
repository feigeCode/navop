use gpui::{App, Global};
use public_mcp::command_store::{CommandEntry, RemoteCommandStore};
use public_mcp::registry::{
    ConnectionState as McpConnectionState, PublicMcpRegistry, TerminalConnectionKind as McpKind,
    TerminalControlCancellation, TerminalControlFuture, TerminalControlSessionHandle,
    TerminalExecCancellation, TerminalExecFuture, TerminalExecSessionHandle,
    TerminalInputSessionHandle, TerminalReadSessionHandle, TerminalSessionHandle,
    TerminalSessionSnapshot, TerminalTmuxFuture, TerminalTmuxSessionHandle, TmuxPaneInfo,
    TmuxSendKeysRequest, TmuxSendKeysResult,
};
use public_mcp::remote_ops::RemoteCommandStatus;
use public_mcp::terminal_control::{
    TerminalControlAction, TerminalControlReadiness, TerminalControlRequest, TerminalControlResult,
};
use public_mcp::terminal_exec::{TerminalExecCompletion, TerminalExecRequest, TerminalExecResult};
use public_mcp::terminal_read::{TerminalReadRequest, TerminalReadResult};
use public_mcp::terminal_write_keys::{TerminalWriteKeysRequest, TerminalWriteKeysResult};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use terminal::terminal::{ConnectionState, Terminal, TerminalConnectionKind};
use terminal::tmux::{TmuxControllerHandle, TmuxSessionState};
use terminal::{
    TerminalControlAction as CoreTerminalControlAction, TerminalControlHandle,
    TerminalControlReadiness as CoreTerminalControlReadiness,
    TerminalControlRequest as CoreTerminalControlRequest,
    TerminalExecCompletion as CoreTerminalExecCompletion, TerminalExecHandle, TerminalExecObserver,
    TerminalExecProgress, TerminalExecRequest as CoreTerminalExecRequest, TerminalInputHandle,
    TerminalScrollProxy,
};
use uuid::Uuid;

const DEFAULT_OUTPUT_TIMEOUT_MS: u64 = 60_000;
const MAX_TERMINAL_EXEC_RESPONSE_BYTES: usize = 128 * 1024;

pub struct GlobalPublicMcpRegistry(pub PublicMcpRegistry);

impl Global for GlobalPublicMcpRegistry {}

pub fn init(cx: &mut App) {
    if cx.try_global::<GlobalPublicMcpRegistry>().is_none() {
        cx.set_global(GlobalPublicMcpRegistry(PublicMcpRegistry::default()));
    }
}

pub fn registry(cx: &App) -> Option<PublicMcpRegistry> {
    cx.try_global::<GlobalPublicMcpRegistry>()
        .map(|global| global.0.clone())
}

pub struct TerminalPublicMcpRegistration {
    session_id: String,
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    registry: PublicMcpRegistry,
    exec: Arc<Mutex<Option<TerminalExecHandle>>>,
    control: Arc<Mutex<Option<TerminalControlHandle>>>,
    input: Arc<Mutex<Option<TerminalInputHandle>>>,
    tmux_state: Arc<Mutex<Option<TmuxSessionState>>>,
    tmux_controller: Arc<Mutex<Option<TmuxControllerHandle>>>,
    terminal_exec_registered: AtomicBool,
    terminal_control_registered: AtomicBool,
    terminal_input_registered: AtomicBool,
    terminal_tmux_registered: AtomicBool,
}

fn live_terminal_session_id(
    kind: Option<TerminalConnectionKind>,
    connection_id: Option<i64>,
    nonce: Uuid,
) -> Option<String> {
    let kind = kind?;
    match kind {
        TerminalConnectionKind::Local => Some(format!("local-terminal-{nonce}")),
        // 临时连接（主页快速连接、`jms://` 跳板机接管）没有保存的连接 id，但它同样是
        // 一个正在使用的 SSH 终端；只有给出唯一会话 id 才能被 AI 工具发现，否则侧边栏
        // AI 在会话列表里看不到这台机器，只能去读资源池里别的终端。
        TerminalConnectionKind::Ssh => Some(match connection_id {
            Some(id) => format!("ssh-terminal-{id}-{nonce}"),
            None => format!("ssh-terminal-temp-{nonce}"),
        }),
        TerminalConnectionKind::Serial | TerminalConnectionKind::Telnet => None,
    }
}

fn agent_resource_from_session(
    session: public_mcp::registry::PublicMcpSessionInfo,
) -> agent_runtime::ResourceRef {
    let label = if session.host_label.is_empty() {
        session.title.clone()
    } else {
        session.host_label.clone()
    };
    let mut resource = agent_runtime::ResourceRef::new(
        session.session_id.clone(),
        agent_runtime::ResourceKind::Terminal,
        label,
    )
    .with_alias(session.session_id);
    // cwd 在快照里一直有（OSC 7）却只给每轮刷新的实时作用域用，初始资源池与
    // 其它消费者看不到；这里补上，保证「感知」不依赖刷新时机。
    if let Some(cwd) = session
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
    {
        resource = resource.with_scope(agent_runtime::ResourceScope::new(
            public_mcp::registry::SESSION_CWD_SCOPE,
            "Working directory",
            cwd,
        ));
    }
    if let Some(connection_id) = session.connection_id {
        resource = resource.with_alias(connection_id.to_string());
    }
    for alias in [session.title, session.host_label] {
        if !alias.is_empty() {
            resource = resource.with_alias(alias);
        }
    }
    for capability in session.capabilities {
        resource = resource.with_capability(capability);
    }
    resource
}

impl TerminalPublicMcpRegistration {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 将活动终端转换为 Agent 资源，供侧边栏建立当前默认目标。
    pub fn agent_resource(&self) -> Option<agent_runtime::ResourceRef> {
        self.registry
            .list_sessions()
            .into_iter()
            .find(|session| session.session_id == self.session_id)
            .map(agent_resource_from_session)
    }

    pub fn refresh(&self, terminal: &Terminal) {
        self.refresh_parts(
            snapshot_for_terminal(self.session_id.clone(), terminal),
            terminal.external_exec_handle(),
            terminal.external_control_handle(),
            terminal.external_input_handle(),
        );
        *self
            .tmux_state
            .lock()
            .expect("public MCP tmux state lock poisoned") = terminal.tmux_session().cloned();
        *self
            .tmux_controller
            .lock()
            .expect("public MCP tmux controller lock poisoned") =
            terminal.tmux_controller().cloned();
        self.ensure_terminal_tmux_registered();
        self.ensure_remote_ops_registered(terminal);
    }

    /// manager 就绪后补注册 remote_ops。
    ///
    /// 需要运行时凭据的连接在视图构造时 manager 尚为 `None`；
    /// `SshCredentialChanged`/`Wakeup` 事件驱动的 refresh 是天然补注册窗口。
    /// registry 的注册是覆盖语义，重复调用幂等。
    fn ensure_remote_ops_registered(&self, terminal: &Terminal) {
        if let Some(session_manager) = terminal.ssh_session_manager() {
            let remote_ops = crate::public_mcp_remote_ops::SshRemoteOpsHandle::with_shared_state(
                session_manager.clone(),
                self.state.clone(),
                self.registry.command_store().clone(),
            );
            self.registry.register_remote_ops(remote_ops);
        }
    }

    fn refresh_parts(
        &self,
        snapshot: TerminalSessionSnapshot,
        exec: Option<TerminalExecHandle>,
        control: Option<TerminalControlHandle>,
        input: Option<TerminalInputHandle>,
    ) {
        {
            let mut exec_slot = self.exec.lock().expect("public MCP exec lock poisoned");
            *exec_slot = exec;
        }
        {
            let mut control_slot = self
                .control
                .lock()
                .expect("public MCP control lock poisoned");
            *control_slot = control;
        }
        {
            let mut input_slot = self.input.lock().expect("public MCP input lock poisoned");
            *input_slot = input;
        }
        let mut state = self.state.lock().expect("public MCP state lock poisoned");
        *state = snapshot;
        drop(state);
        self.ensure_terminal_exec_registered();
        self.ensure_terminal_control_registered();
        self.ensure_terminal_input_registered();
    }

    fn ensure_terminal_exec_registered(&self) {
        let has_exec = self
            .exec
            .lock()
            .expect("public MCP exec lock poisoned")
            .is_some();
        if !has_exec || self.terminal_exec_registered.swap(true, Ordering::AcqRel) {
            return;
        }
        self.registry
            .register_terminal_exec(ThreadSafeTerminalExecHandle {
                state: self.state.clone(),
                exec: self.exec.clone(),
                command_store: self.registry.command_store().clone(),
            });
    }

    fn ensure_terminal_control_registered(&self) {
        let has_control = self
            .control
            .lock()
            .expect("public MCP control lock poisoned")
            .is_some();
        if !has_control
            || self
                .terminal_control_registered
                .swap(true, Ordering::AcqRel)
        {
            return;
        }
        self.registry
            .register_terminal_control(ThreadSafeTerminalControlHandle {
                state: self.state.clone(),
                control: self.control.clone(),
            });
    }

    fn ensure_terminal_input_registered(&self) {
        let has_input = self
            .input
            .lock()
            .expect("public MCP input lock poisoned")
            .is_some();
        if !has_input || self.terminal_input_registered.swap(true, Ordering::AcqRel) {
            return;
        }
        self.registry
            .register_terminal_input(ThreadSafeTerminalInputHandle {
                state: self.state.clone(),
                input: self.input.clone(),
            });
    }

    fn ensure_terminal_tmux_registered(&self) {
        let has_state = self
            .tmux_state
            .lock()
            .expect("public MCP tmux state lock poisoned")
            .as_ref()
            .is_some_and(|state| state.attached);
        let has_controller = self
            .tmux_controller
            .lock()
            .expect("public MCP tmux controller lock poisoned")
            .is_some();
        if !has_state || !has_controller {
            if self.terminal_tmux_registered.swap(false, Ordering::AcqRel) {
                self.registry.unregister_terminal_tmux(&self.session_id);
            }
            return;
        }
        if self.terminal_tmux_registered.swap(true, Ordering::AcqRel) {
            return;
        }
        self.registry
            .register_terminal_tmux(ThreadSafeTerminalTmuxHandle {
                state: self.state.clone(),
                tmux_state: self.tmux_state.clone(),
                controller: self.tmux_controller.clone(),
            });
    }

    pub fn unregister(&self, cx: &App) {
        if let Some(registry) = registry(cx) {
            registry.unregister(&self.session_id);
            registry.unregister_remote_ops(&self.session_id);
            registry.unregister_terminal_exec(&self.session_id);
            registry.unregister_terminal_read(&self.session_id);
            registry.unregister_terminal_control(&self.session_id);
            registry.unregister_terminal_input(&self.session_id);
            registry.unregister_terminal_tmux(&self.session_id);
        }
    }
}

pub fn register_terminal(terminal: &Terminal, cx: &App) -> Option<TerminalPublicMcpRegistration> {
    let connection_id = terminal.connection_id();
    let session_id = live_terminal_session_id(
        terminal.live_connection_kind(),
        connection_id,
        Uuid::new_v4(),
    )?;
    let state = Arc::new(Mutex::new(snapshot_for_terminal(
        session_id.clone(),
        terminal,
    )));
    let target_registry = registry(cx)?;
    target_registry.register(ThreadSafeTerminalHandle {
        state: state.clone(),
    });
    target_registry.register_terminal_read(ThreadSafeTerminalReadHandle {
        state: state.clone(),
        scroll: terminal.scroll_proxy(),
    });
    let exec = Arc::new(Mutex::new(terminal.external_exec_handle()));
    let control = Arc::new(Mutex::new(terminal.external_control_handle()));
    let input = Arc::new(Mutex::new(terminal.external_input_handle()));
    let tmux_state = Arc::new(Mutex::new(terminal.tmux_session().cloned()));
    let tmux_controller = Arc::new(Mutex::new(terminal.tmux_controller().cloned()));

    // 注册结构化远程操作桥。remote ops 与 terminal handle 共享同一份 state，一次 refresh 同步两者。
    if let Some(session_manager) = terminal.ssh_session_manager() {
        let command_store = target_registry.command_store().clone();
        let remote_ops = crate::public_mcp_remote_ops::SshRemoteOpsHandle::with_shared_state(
            session_manager.clone(),
            state.clone(),
            command_store,
        );
        target_registry.register_remote_ops(remote_ops);
    }

    let registration = TerminalPublicMcpRegistration {
        session_id,
        state,
        registry: target_registry,
        exec,
        control,
        input,
        tmux_state,
        tmux_controller,
        terminal_exec_registered: AtomicBool::new(false),
        terminal_control_registered: AtomicBool::new(false),
        terminal_input_registered: AtomicBool::new(false),
        terminal_tmux_registered: AtomicBool::new(false),
    };
    registration.ensure_terminal_exec_registered();
    registration.ensure_terminal_control_registered();
    registration.ensure_terminal_input_registered();
    registration.ensure_terminal_tmux_registered();
    Some(registration)
}

struct ThreadSafeTerminalHandle {
    state: Arc<Mutex<TerminalSessionSnapshot>>,
}

impl TerminalSessionHandle for ThreadSafeTerminalHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("public MCP state lock poisoned")
            .clone()
    }
}

struct ThreadSafeTerminalExecHandle {
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    exec: Arc<Mutex<Option<TerminalExecHandle>>>,
    command_store: RemoteCommandStore,
}

struct ThreadSafeTerminalReadHandle {
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    scroll: TerminalScrollProxy,
}

struct ThreadSafeTerminalControlHandle {
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    control: Arc<Mutex<Option<TerminalControlHandle>>>,
}

struct ThreadSafeTerminalInputHandle {
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    input: Arc<Mutex<Option<TerminalInputHandle>>>,
}

struct ThreadSafeTerminalTmuxHandle {
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    tmux_state: Arc<Mutex<Option<TmuxSessionState>>>,
    controller: Arc<Mutex<Option<TmuxControllerHandle>>>,
}

impl TerminalInputSessionHandle for ThreadSafeTerminalInputHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("public MCP state lock poisoned")
            .clone()
    }

    fn write_keys(
        &self,
        request: TerminalWriteKeysRequest,
    ) -> anyhow::Result<TerminalWriteKeysResult> {
        let input_handle = self
            .input
            .lock()
            .expect("public MCP input lock poisoned")
            .clone()
            .ok_or_else(|| anyhow::anyhow!("terminal input handle is not ready"))?;
        let bytes_written = request.bytes.len();
        input_handle.write(request.bytes);
        Ok(TerminalWriteKeysResult {
            target: request.target,
            sent: true,
            bytes_written,
        })
    }
}

impl TerminalTmuxSessionHandle for ThreadSafeTerminalTmuxHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("public MCP state lock poisoned")
            .clone()
    }

    fn list_panes(&self) -> anyhow::Result<public_mcp::registry::TmuxPaneListResult> {
        let state = self
            .tmux_state
            .lock()
            .expect("public MCP tmux state lock poisoned")
            .clone()
            .ok_or_else(|| anyhow::anyhow!("tmux session is not available"))?;
        anyhow::ensure!(state.attached, "tmux session is detached");
        let active_pane = state
            .active_pane()
            .map(|pane| pane.id.as_str())
            .unwrap_or_default();
        let window_name = |window_id: &str| {
            state
                .windows
                .iter()
                .find(|window| window.id == window_id)
                .map(|window| window.name.clone())
                .unwrap_or_default()
        };
        let panes = state
            .panes
            .iter()
            .map(|pane| TmuxPaneInfo {
                pane_id: pane.id.clone(),
                window_id: pane.window_id.clone(),
                window_name: window_name(&pane.window_id),
                active: pane.id == active_pane,
                cwd: pane.cwd.clone(),
                command: pane.command.clone(),
                in_mode: pane.in_mode,
                width: pane.width,
                height: pane.height,
            })
            .collect();
        Ok(public_mcp::registry::TmuxPaneListResult {
            session_id: state.session_id.clone(),
            session_name: state.session_name.clone(),
            active_pane: (!active_pane.is_empty()).then(|| active_pane.to_string()),
            panes,
        })
    }

    fn send_keys(
        &self,
        request: TmuxSendKeysRequest,
        cancellation: TerminalControlCancellation,
    ) -> TerminalTmuxFuture {
        let controller = self
            .controller
            .lock()
            .expect("public MCP tmux controller lock poisoned")
            .clone();
        Box::pin(async move {
            let controller =
                controller.ok_or_else(|| anyhow::anyhow!("tmux controller is not ready"))?;
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(anyhow::anyhow!("tmux send_keys cancelled"));
                }
                result = controller.send_keys(&request.pane_id, &request.keys, request.submit) => {
                    result.map_err(|error| anyhow::anyhow!(error))?;
                }
            }
            Ok(TmuxSendKeysResult {
                pane_id: request.pane_id,
                queued: true,
            })
        })
    }
}

impl TerminalControlSessionHandle for ThreadSafeTerminalControlHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("public MCP state lock poisoned")
            .clone()
    }

    fn control_terminal(
        &self,
        request: TerminalControlRequest,
        cancellation: TerminalControlCancellation,
    ) -> TerminalControlFuture {
        let control_handle = self
            .control
            .lock()
            .expect("public MCP control lock poisoned")
            .clone();
        Box::pin(async move {
            let control_handle = control_handle
                .ok_or_else(|| anyhow::anyhow!("terminal control handle is not ready"))?;
            let target = request.target;
            let output = control_handle
                .control(
                    CoreTerminalControlRequest {
                        action: map_control_action(request.action),
                    },
                    cancellation,
                )
                .await
                .map_err(|error| anyhow::anyhow!(error))?;
            Ok(TerminalControlResult {
                target,
                action: request.action,
                sent: output.sent,
                readiness_before: output.readiness_before.map(map_control_readiness),
            })
        })
    }
}

impl TerminalReadSessionHandle for ThreadSafeTerminalReadHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("public MCP state lock poisoned")
            .clone()
    }

    fn read_terminal(&self, request: TerminalReadRequest) -> anyhow::Result<TerminalReadResult> {
        let snapshot = self.scroll.recent_text(request.lines);
        Ok(TerminalReadResult {
            target: request.target,
            text: snapshot.text,
            requested_lines: snapshot.requested_lines,
            returned_lines: snapshot.returned_lines,
            available_lines: snapshot.available_lines,
            history_size: snapshot.history_size,
            screen_lines: snapshot.screen_lines,
            columns: snapshot.columns,
            truncated: false,
            alt_screen: snapshot.alt_screen,
            display_offset: snapshot.display_offset,
            cursor_row: snapshot.cursor_row,
            cursor_column: snapshot.cursor_column,
            selection: snapshot.selection,
        })
    }
}

impl TerminalExecSessionHandle for ThreadSafeTerminalExecHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("public MCP state lock poisoned")
            .clone()
    }

    fn exec_in_terminal(
        &self,
        request: TerminalExecRequest,
        cancellation: TerminalExecCancellation,
    ) -> TerminalExecFuture {
        let exec_handle = self
            .exec
            .lock()
            .expect("public MCP exec lock poisoned")
            .clone();
        let command_store = self.command_store.clone();
        let session_id = self
            .state
            .lock()
            .expect("public MCP state lock poisoned")
            .session_id
            .clone();
        Box::pin(async move {
            let exec_handle =
                exec_handle.ok_or_else(|| anyhow::anyhow!("terminal exec handle is not ready"))?;
            let tracked = (request.submit && request.wait_for_output)
                .then(|| command_store.register_observed(&session_id, &request.command));
            let observer = tracked.as_ref().map(|(_, entry)| {
                let entry = entry.clone();
                TerminalExecObserver::new(move |progress| {
                    apply_terminal_progress(&entry, progress);
                })
            });
            let core_result = match exec_handle
                .exec(
                    CoreTerminalExecRequest {
                        command: request.command.clone(),
                        submit: request.submit,
                        wait_for_output: request.wait_for_output,
                        ready_timeout: Duration::from_millis(request.ready_timeout_ms),
                        timeout: Duration::from_millis(
                            request.timeout_ms.unwrap_or(DEFAULT_OUTPUT_TIMEOUT_MS),
                        ),
                        observer,
                    },
                    cancellation,
                )
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    if let Some((command_id, entry)) = &tracked {
                        entry.push_stderr(error.to_string().as_bytes());
                        entry.complete(RemoteCommandStatus::Failed, None);
                        command_store.remove(command_id);
                    }
                    return Err(anyhow::anyhow!(error));
                }
            };
            if let Some((_, entry)) = &tracked {
                entry.replace_stdout(core_result.output.as_bytes());
                if core_result.completion != CoreTerminalExecCompletion::TimedOut {
                    entry.complete(
                        completed_terminal_status(core_result.completion, core_result.exit_code),
                        core_result.exit_code,
                    );
                }
            }
            let (output, response_truncated) =
                bounded_utf8_tail(core_result.output, MAX_TERMINAL_EXEC_RESPONSE_BYTES);
            let response_bytes = output.len();
            let command_id = (core_result.completion == CoreTerminalExecCompletion::TimedOut
                || response_truncated)
                .then(|| tracked.as_ref().map(|(id, _)| id.clone()))
                .flatten();
            Ok(TerminalExecResult {
                target: request.target,
                command: request.command,
                submitted: request.submit,
                completion: map_exec_completion(core_result.completion),
                exit_code: core_result.exit_code,
                output,
                truncated: core_result.truncated,
                captured_bytes: core_result.captured_bytes,
                discarded_bytes: core_result.discarded_bytes,
                response_truncated,
                response_bytes,
                duration_ms: core_result.duration_ms,
                command_id,
            })
        })
    }
}

fn bounded_utf8_tail(output: String, max_bytes: usize) -> (String, bool) {
    if output.len() <= max_bytes {
        return (output, false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }

    let mut start = output.len() - max_bytes;
    while !output.is_char_boundary(start) {
        start += 1;
    }
    (output[start..].to_string(), true)
}

fn apply_terminal_progress(entry: &CommandEntry, progress: TerminalExecProgress) {
    entry.replace_stdout(progress.output.as_bytes());
    if progress.is_final {
        entry.complete(
            completed_terminal_status(progress.completion, progress.exit_code),
            progress.exit_code,
        );
    }
}

fn completed_terminal_status(
    completion: CoreTerminalExecCompletion,
    exit_code: Option<i32>,
) -> RemoteCommandStatus {
    if completion == CoreTerminalExecCompletion::TimedOut {
        return RemoteCommandStatus::TimedOut;
    }
    if exit_code.is_none() || exit_code == Some(0) {
        RemoteCommandStatus::Exited
    } else {
        RemoteCommandStatus::Failed
    }
}

fn map_exec_completion(completion: CoreTerminalExecCompletion) -> TerminalExecCompletion {
    match completion {
        CoreTerminalExecCompletion::ObservedOutput => TerminalExecCompletion::ObservedOutput,
        CoreTerminalExecCompletion::ShellIntegrationExit => {
            TerminalExecCompletion::ShellIntegrationExit
        }
        CoreTerminalExecCompletion::SubmittedOnly => TerminalExecCompletion::SubmittedOnly,
        CoreTerminalExecCompletion::TimedOut => TerminalExecCompletion::TimedOut,
    }
}

fn map_control_action(action: TerminalControlAction) -> CoreTerminalControlAction {
    match action {
        TerminalControlAction::Interrupt => CoreTerminalControlAction::Interrupt,
    }
}

fn map_control_readiness(readiness: CoreTerminalControlReadiness) -> TerminalControlReadiness {
    match readiness {
        CoreTerminalControlReadiness::SubmissionPending => {
            TerminalControlReadiness::SubmissionPending
        }
        CoreTerminalControlReadiness::CommandRunning => TerminalControlReadiness::CommandRunning,
    }
}

fn snapshot_for_terminal(session_id: String, terminal: &Terminal) -> TerminalSessionSnapshot {
    TerminalSessionSnapshot {
        session_id,
        connection_id: terminal.connection_id(),
        title: terminal.title().to_string(),
        host_label: host_label(terminal),
        cwd: terminal.current_working_dir().map(str::to_string),
        rows: terminal.rows(),
        cols: terminal.cols(),
        connection_kind: map_kind(terminal.connection_kind()),
        connection_state: map_state(terminal.connection_state()),
    }
}

fn host_label(terminal: &Terminal) -> String {
    terminal
        .connection_name()
        .or_else(|| {
            terminal
                .ssh_config()
                .map(|config| config.ssh_config.host.as_str())
        })
        .unwrap_or(match terminal.connection_kind() {
            TerminalConnectionKind::Local => "local terminal",
            TerminalConnectionKind::Ssh => "ssh terminal",
            TerminalConnectionKind::Serial => "serial terminal",
            TerminalConnectionKind::Telnet => "telnet terminal",
        })
        .to_string()
}

fn map_kind(kind: TerminalConnectionKind) -> McpKind {
    match kind {
        TerminalConnectionKind::Local => McpKind::Local,
        TerminalConnectionKind::Ssh => McpKind::Ssh,
        TerminalConnectionKind::Serial => McpKind::Serial,
        TerminalConnectionKind::Telnet => McpKind::Telnet,
    }
}

fn map_state(state: &ConnectionState) -> McpConnectionState {
    match state {
        ConnectionState::Connected => McpConnectionState::Connected,
        ConnectionState::Connecting => McpConnectionState::Connecting,
        ConnectionState::Disconnected { error } => McpConnectionState::Disconnected {
            error: error.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use public_mcp::registry::{
        TerminalControlCancellation, TerminalControlSessionHandle, TerminalInputSessionHandle,
    };
    use public_mcp::terminal_control::{
        TerminalControlAction, TerminalControlReadiness, TerminalControlRequest,
    };
    use public_mcp::terminal_write_keys::TerminalWriteKeysRequest;
    use std::sync::{Arc, Mutex};
    use terminal::{
        TerminalControlAction as CoreTerminalControlAction, TerminalControlHandle,
        TerminalControlOutput as CoreTerminalControlOutput,
        TerminalControlReadiness as CoreTerminalControlReadiness,
        TerminalControlRequest as CoreTerminalControlRequest,
    };
    use uuid::Uuid;

    #[test]
    fn local_terminal_registration_does_not_require_a_saved_connection_id() {
        let session_id =
            live_terminal_session_id(Some(TerminalConnectionKind::Local), None, Uuid::nil())
                .expect("local terminal should be exposed to AI tools");

        assert_eq!(
            "local-terminal-00000000-0000-0000-0000-000000000000",
            session_id
        );
    }

    #[test]
    fn temporary_ssh_terminal_without_a_saved_connection_id_is_exposed_to_ai_tools() {
        let session_id =
            live_terminal_session_id(Some(TerminalConnectionKind::Ssh), None, Uuid::nil())
                .expect("临时连接的 SSH 终端也应暴露给 AI 工具");
        let same_shape =
            live_terminal_session_id(Some(TerminalConnectionKind::Ssh), None, Uuid::nil())
                .expect("临时连接的 SSH 终端也应暴露给 AI 工具");
        let another_nonce = live_terminal_session_id(
            Some(TerminalConnectionKind::Ssh),
            None,
            Uuid::from_u128(0xdead_beef),
        )
        .expect("临时连接的 SSH 终端也应暴露给 AI 工具");

        assert_eq!(
            "ssh-terminal-temp-00000000-0000-0000-0000-000000000000",
            session_id
        );
        assert_eq!(session_id, same_shape, "同一 nonce 的会话 id 必须稳定");
        assert_ne!(session_id, another_nonce, "不同终端不能共用会话 id");

        assert_eq!(
            "ssh-terminal-42-00000000-0000-0000-0000-000000000000",
            live_terminal_session_id(Some(TerminalConnectionKind::Ssh), Some(42), Uuid::nil())
                .expect("保存连接的会话 id 格式保持不变")
        );
    }

    #[test]
    fn serial_terminal_is_not_registered_as_an_ai_terminal_session() {
        assert!(
            live_terminal_session_id(Some(TerminalConnectionKind::Serial), Some(42), Uuid::nil())
                .is_none()
        );
    }

    #[test]
    fn recording_playback_without_a_live_connection_has_no_public_mcp_session_id() {
        assert!(live_terminal_session_id(None, None, Uuid::nil()).is_none());
        assert!(live_terminal_session_id(None, Some(42), Uuid::nil()).is_none());
    }

    #[test]
    fn local_terminal_session_becomes_an_agent_terminal_resource() {
        let resource = agent_resource_from_session(public_mcp::registry::PublicMcpSessionInfo {
            session_id: "local-terminal-1".to_string(),
            connection_id: None,
            title: "zsh".to_string(),
            host_label: "local terminal".to_string(),
            cwd: Some("/tmp/project".to_string()),
            rows: 24,
            cols: 80,
            connection_kind: McpKind::Local,
            connected: true,
            capabilities: vec![
                agent_runtime::ResourceCapability::TerminalExec,
                agent_runtime::ResourceCapability::TerminalControl,
            ],
        });

        assert_eq!(agent_runtime::ResourceKind::Terminal, resource.kind);
        assert_eq!("local-terminal-1", resource.id.as_str());
        assert_eq!("local terminal", resource.label);
        assert!(
            resource
                .capabilities
                .contains(&agent_runtime::ResourceCapability::TerminalExec)
        );
        let cwd = resource
            .scopes
            .iter()
            .find(|scope| scope.key == public_mcp::registry::SESSION_CWD_SCOPE)
            .expect("终端资源应带 cwd 作用域");
        assert_eq!("/tmp/project", cwd.value);
    }

    fn snapshot(state: McpConnectionState) -> TerminalSessionSnapshot {
        TerminalSessionSnapshot {
            session_id: "terminal-1".to_string(),
            connection_id: Some(42),
            title: "terminal".to_string(),
            host_label: "prod-a".to_string(),
            cwd: Some("/root".to_string()),
            rows: 24,
            cols: 120,
            connection_kind: McpKind::Ssh,
            connection_state: state,
        }
    }

    fn fake_exec_handle(
        requests: Arc<Mutex<Vec<CoreTerminalExecRequest>>>,
        output: terminal::TerminalExecOutput,
    ) -> TerminalExecHandle {
        TerminalExecHandle::new(move |request, _cancellation| {
            let requests = requests.clone();
            let output = output.clone();
            Box::pin(async move {
                requests.lock().expect("requests lock").push(request);
                Ok(output)
            })
        })
    }

    fn fake_control_handle(
        requests: Arc<Mutex<Vec<CoreTerminalControlRequest>>>,
    ) -> TerminalControlHandle {
        TerminalControlHandle::new(move |request, _cancellation| {
            let requests = requests.clone();
            Box::pin(async move {
                requests.lock().expect("requests lock").push(request);
                Ok(CoreTerminalControlOutput {
                    action: CoreTerminalControlAction::Interrupt,
                    sent: true,
                    readiness_before: Some(CoreTerminalControlReadiness::CommandRunning),
                })
            })
        })
    }

    #[tokio::test]
    async fn terminal_control_handle_maps_interrupt_to_backend_control_handle() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handle = ThreadSafeTerminalControlHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            control: Arc::new(Mutex::new(Some(fake_control_handle(requests.clone())))),
        };

        let result = handle
            .control_terminal(
                TerminalControlRequest {
                    target: "terminal-1".to_string(),
                    action: TerminalControlAction::Interrupt,
                },
                TerminalControlCancellation::new(),
            )
            .await
            .expect("terminal control should call backend handle");

        let recorded = requests.lock().unwrap();
        assert_eq!(1, recorded.len());
        assert_eq!(CoreTerminalControlAction::Interrupt, recorded[0].action);
        assert!(result.sent);
        assert_eq!(
            Some(TerminalControlReadiness::CommandRunning),
            result.readiness_before
        );
    }

    #[test]
    fn terminal_input_handle_writes_raw_bytes_to_backend_input_handle() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = written.clone();
        let handle = ThreadSafeTerminalInputHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            input: Arc::new(Mutex::new(Some(TerminalInputHandle::new(move |bytes| {
                sink.lock().expect("written lock").push(bytes);
            })))),
        };

        let result = handle
            .write_keys(TerminalWriteKeysRequest {
                target: "terminal-1".to_string(),
                bytes: vec![0x1b, b':', b'w', b'q', b'\r'],
            })
            .expect("terminal input should call backend handle");

        assert!(result.sent);
        assert_eq!(5, result.bytes_written);
        assert_eq!(
            vec![vec![0x1b, b':', b'w', b'q', b'\r']],
            *written.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn terminal_exec_handle_maps_request_to_backend_exec_handle() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handle = ThreadSafeTerminalExecHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            exec: Arc::new(Mutex::new(Some(fake_exec_handle(
                requests.clone(),
                terminal::TerminalExecOutput {
                    completion: CoreTerminalExecCompletion::SubmittedOnly,
                    exit_code: None,
                    output: String::new(),
                    truncated: false,
                    captured_bytes: 0,
                    discarded_bytes: 0,
                    duration_ms: 0,
                },
            )))),
            command_store: RemoteCommandStore::default(),
        };

        let result = handle
            .exec_in_terminal(
                TerminalExecRequest {
                    target: "terminal-1".to_string(),
                    command: "df -h".to_string(),
                    submit: true,
                    wait_for_output: false,
                    ready_timeout_ms: 0,
                    timeout_ms: None,
                },
                TerminalExecCancellation::new(),
            )
            .await
            .expect("terminal exec should call backend exec handle");

        let recorded = requests.lock().unwrap();
        assert_eq!(1, recorded.len());
        assert_eq!("df -h", recorded[0].command);
        assert!(recorded[0].submit);
        assert!(!recorded[0].wait_for_output);
        assert_eq!(Duration::from_millis(60_000), recorded[0].timeout);
        assert_eq!(TerminalExecCompletion::SubmittedOnly, result.completion);
        assert_eq!(None, result.exit_code);
        assert!(result.output.is_empty());
    }

    #[tokio::test]
    async fn terminal_exec_handle_maps_backend_output_to_public_mcp_result() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handle = ThreadSafeTerminalExecHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            exec: Arc::new(Mutex::new(Some(fake_exec_handle(
                requests,
                terminal::TerminalExecOutput {
                    completion: CoreTerminalExecCompletion::ShellIntegrationExit,
                    exit_code: Some(0),
                    output: "ssh.service loaded active running".to_string(),
                    truncated: true,
                    captured_bytes: 1024 * 1024,
                    discarded_bytes: 17,
                    duration_ms: 42,
                },
            )))),
            command_store: RemoteCommandStore::default(),
        };

        let result = handle
            .exec_in_terminal(
                TerminalExecRequest {
                    target: "terminal-1".to_string(),
                    command: "systemctl list-units --type=service".to_string(),
                    submit: true,
                    wait_for_output: true,
                    ready_timeout_ms: 0,
                    timeout_ms: Some(200),
                },
                TerminalExecCancellation::new(),
            )
            .await
            .expect("terminal exec should return backend output");

        assert_eq!(
            TerminalExecCompletion::ShellIntegrationExit,
            result.completion
        );
        assert_eq!(Some(0), result.exit_code);
        assert_eq!("ssh.service loaded active running", result.output);
        assert!(result.truncated);
        assert_eq!(1024 * 1024, result.captured_bytes);
        assert_eq!(17, result.discarded_bytes);
        assert!(!result.response_truncated);
        assert_eq!(result.output.len(), result.response_bytes);
        assert_eq!(42, result.duration_ms);
    }

    #[tokio::test]
    async fn terminal_exec_caps_immediate_output_and_keeps_full_result_in_command_store() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let command_store = RemoteCommandStore::default();
        let full_output = "中".repeat(MAX_TERMINAL_EXEC_RESPONSE_BYTES / 3 + 32);
        let captured_bytes = full_output.len();
        let handle = ThreadSafeTerminalExecHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            exec: Arc::new(Mutex::new(Some(fake_exec_handle(
                requests,
                terminal::TerminalExecOutput {
                    completion: CoreTerminalExecCompletion::ShellIntegrationExit,
                    exit_code: Some(0),
                    output: full_output.clone(),
                    truncated: false,
                    captured_bytes,
                    discarded_bytes: 0,
                    duration_ms: 42,
                },
            )))),
            command_store: command_store.clone(),
        };

        let result = handle
            .exec_in_terminal(
                TerminalExecRequest {
                    target: "terminal-1".to_string(),
                    command: "large-output".to_string(),
                    submit: true,
                    wait_for_output: true,
                    ready_timeout_ms: 0,
                    timeout_ms: Some(1_000),
                },
                TerminalExecCancellation::new(),
            )
            .await
            .expect("large terminal output should return a bounded response");

        assert!(result.response_truncated);
        assert_eq!(result.output.len(), result.response_bytes);
        assert!(result.response_bytes <= MAX_TERMINAL_EXEC_RESPONSE_BYTES);
        assert!(full_output.ends_with(&result.output));
        assert!(!result.truncated);
        assert_eq!(captured_bytes, result.captured_bytes);

        let command_id = result
            .command_id
            .expect("truncated immediate response should return a command id");
        assert_eq!(
            RemoteCommandStatus::Exited,
            command_store.poll_by_id(&command_id).unwrap().status
        );
        let stored = command_store
            .output(&public_mcp::remote_ops::RemoteCommandOutputRequest {
                command_id,
                stdout_offset: 0,
                stderr_offset: 0,
                limit_bytes: Some(captured_bytes + 1),
            })
            .unwrap();
        assert_eq!(full_output, stored.stdout);
        assert!(!stored.truncated);
    }

    #[tokio::test]
    async fn terminal_exec_timeout_returns_tracked_command_id_and_partial_output() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let command_store = RemoteCommandStore::default();
        let handle = ThreadSafeTerminalExecHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            exec: Arc::new(Mutex::new(Some(fake_exec_handle(
                requests,
                terminal::TerminalExecOutput {
                    completion: CoreTerminalExecCompletion::TimedOut,
                    exit_code: None,
                    output: "partial output".to_string(),
                    truncated: false,
                    captured_bytes: 14,
                    discarded_bytes: 0,
                    duration_ms: 60_000,
                },
            )))),
            command_store: command_store.clone(),
        };

        let result = handle
            .exec_in_terminal(
                TerminalExecRequest {
                    target: "terminal-1".to_string(),
                    command: "long-command".to_string(),
                    submit: true,
                    wait_for_output: true,
                    ready_timeout_ms: 0,
                    timeout_ms: Some(60_000),
                },
                TerminalExecCancellation::new(),
            )
            .await
            .expect("timed out terminal exec should detach");

        let command_id = result.command_id.expect("timeout should return command id");
        assert!(!result.response_truncated);
        assert_eq!(result.output.len(), result.response_bytes);
        assert_eq!(
            RemoteCommandStatus::Running,
            command_store.poll_by_id(&command_id).unwrap().status
        );
        assert_eq!(
            "partial output",
            command_store
                .output(&public_mcp::remote_ops::RemoteCommandOutputRequest {
                    command_id,
                    stdout_offset: 0,
                    stderr_offset: 0,
                    limit_bytes: None,
                })
                .unwrap()
                .stdout
        );
    }

    #[tokio::test]
    async fn terminal_exec_handle_fails_when_exec_handle_is_missing() {
        let handle = ThreadSafeTerminalExecHandle {
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            exec: Arc::new(Mutex::new(None)),
            command_store: RemoteCommandStore::default(),
        };

        let error = handle
            .exec_in_terminal(
                TerminalExecRequest {
                    target: "terminal-1".to_string(),
                    command: "df -h".to_string(),
                    submit: true,
                    wait_for_output: true,
                    ready_timeout_ms: 0,
                    timeout_ms: Some(10),
                },
                TerminalExecCancellation::new(),
            )
            .await
            .expect_err("missing exec handle should fail");

        assert!(
            error
                .to_string()
                .contains("terminal exec handle is not ready")
        );
    }

    #[tokio::test]
    async fn refresh_registers_terminal_exec_when_exec_handle_appears_after_initial_registration() {
        let registry = PublicMcpRegistry::default();
        let state = Arc::new(Mutex::new(snapshot(McpConnectionState::Connecting)));
        registry.register(ThreadSafeTerminalHandle {
            state: state.clone(),
        });

        let registration = TerminalPublicMcpRegistration {
            session_id: "terminal-1".to_string(),
            state,
            registry: registry.clone(),
            exec: Arc::new(Mutex::new(None)),
            control: Arc::new(Mutex::new(None)),
            input: Arc::new(Mutex::new(None)),
            tmux_state: Arc::new(Mutex::new(None)),
            tmux_controller: Arc::new(Mutex::new(None)),
            terminal_exec_registered: std::sync::atomic::AtomicBool::new(false),
            terminal_control_registered: std::sync::atomic::AtomicBool::new(false),
            terminal_input_registered: std::sync::atomic::AtomicBool::new(false),
            terminal_tmux_registered: std::sync::atomic::AtomicBool::new(false),
        };
        let requests = Arc::new(Mutex::new(Vec::new()));

        registration.refresh_parts(
            snapshot(McpConnectionState::Connected),
            Some(fake_exec_handle(
                requests.clone(),
                terminal::TerminalExecOutput {
                    completion: CoreTerminalExecCompletion::SubmittedOnly,
                    exit_code: None,
                    output: String::new(),
                    truncated: false,
                    captured_bytes: 0,
                    discarded_bytes: 0,
                    duration_ms: 0,
                },
            )),
            None,
            None,
        );

        let sessions = registry.list_sessions();
        assert_eq!(1, sessions.len());
        assert!(
            sessions[0]
                .capabilities
                .iter()
                .any(|capability| format!("{capability:?}") == "TerminalExec")
        );

        registry
            .terminal_exec(
                "terminal-1",
                TerminalExecRequest {
                    target: "terminal-1".to_string(),
                    command: "df -h".to_string(),
                    submit: true,
                    wait_for_output: true,
                    ready_timeout_ms: 0,
                    timeout_ms: None,
                },
                TerminalExecCancellation::new(),
            )
            .await
            .expect("terminal exec should use the exec handle registered during refresh");

        assert_eq!(1, requests.lock().unwrap().len());
    }

    #[test]
    fn ordinary_terminal_without_tmux_does_not_register_tmux_tools() {
        let registry = PublicMcpRegistry::default();
        let registration = TerminalPublicMcpRegistration {
            session_id: "terminal-1".to_string(),
            state: Arc::new(Mutex::new(snapshot(McpConnectionState::Connected))),
            registry: registry.clone(),
            exec: Arc::new(Mutex::new(None)),
            control: Arc::new(Mutex::new(None)),
            input: Arc::new(Mutex::new(None)),
            tmux_state: Arc::new(Mutex::new(None)),
            tmux_controller: Arc::new(Mutex::new(None)),
            terminal_exec_registered: std::sync::atomic::AtomicBool::new(false),
            terminal_control_registered: std::sync::atomic::AtomicBool::new(false),
            terminal_input_registered: std::sync::atomic::AtomicBool::new(false),
            terminal_tmux_registered: std::sync::atomic::AtomicBool::new(false),
        };

        registration.ensure_terminal_tmux_registered();

        assert!(registry.terminal_tmux_session_ids().is_empty());
    }

    #[test]
    fn tmux_handle_projects_cached_state_to_pane_info() {
        let state = Arc::new(Mutex::new(snapshot(McpConnectionState::Connected)));
        let tmux_state = Arc::new(Mutex::new(Some(TmuxSessionState {
            session_id: "$0".to_string(),
            session_name: "main".to_string(),
            attached: true,
            windows: vec![terminal::tmux::TmuxWindow {
                id: "@1".to_string(),
                index: "0".to_string(),
                name: "editor".to_string(),
                active: true,
            }],
            panes: vec![terminal::tmux::TmuxPane {
                id: "%2".to_string(),
                window_id: "@1".to_string(),
                width: 120,
                height: 42,
                window_active: true,
                active_in_window: true,
                cwd: Some("/srv/app".to_string()),
                command: "vim".to_string(),
                command_running: Some(true),
                command_status: None,
                in_mode: false,
                title: "editor".to_string(),
                pid: 7,
            }],
            ..TmuxSessionState::default()
        })));
        let handle = ThreadSafeTerminalTmuxHandle {
            state,
            tmux_state,
            controller: Arc::new(Mutex::new(None)),
        };

        let panes = handle.list_panes().expect("cached tmux state");
        assert_eq!(panes.session_name, "main");
        assert_eq!(panes.active_pane.as_deref(), Some("%2"));
        assert_eq!(panes.panes[0].window_name, "editor");
        assert_eq!(panes.panes[0].command, "vim");
    }
}
