use anyhow::Context as _;
use async_trait::async_trait;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::time::Sleep;
use tokio_util::sync::CancellationToken;

use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;
use one_core::storage::SshAccountExpect;

use ssh::{ChannelEvent, PtyConfig, SshChannel, SshClient, SshSessionManager, note_user_input};

use crate::encoding::{TerminalEncoding, TerminalOutputDecoder, encode_terminal_input};
use crate::exec_supervisor::{ExecEffect, ExecPhase, ExecSupervisor, TerminalInputSource};
#[cfg(test)]
use crate::osc::extract_osc_events;
use crate::osc::{OscEvent, OscStreamParser};
use crate::pty_backend::{GpuiEventProxy, TerminalEvent};
use crate::recording::RecordingTap;
use crate::session_password::SessionPasswordExpect;
use crate::ssh_expect::SshLoginExpect;
use crate::ssh_ingress::{SshActorInput, SshParserIngress, next_ssh_actor_input};
use crate::ssh_shell_integration::{
    FilteredShellOutput, RuntimeShellIntegration, ShellIntegrationReady,
};
use crate::zmodem::{
    DetectedZmodem, ZmodemDetector, ZmodemResponder, is_channel_closed, run_transfer,
};
use crate::{
    TerminalBackend, TerminalControlAction, TerminalControlError, TerminalControlHandle,
    TerminalControlOutput, TerminalControlRequest, TerminalExecError, TerminalExecHandle,
    TerminalExecOutput, TerminalExecRequest, TerminalInputHandle, TerminalInputMetricSource,
    TerminalPerformanceMetrics, TerminalSize, TerminalTransferCancelHandle,
};

/// Shell 类型探测只用于确认运行时注入是否安全，不会写入远端文件。
const SHELL_INTEGRATION_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// 退化重连（跳过探测、只开一个裸交互 channel）前依次等待的退避时长。
///
/// 受限设备（防火墙/交换机等）掐断传输层后不会立刻回收自己那边的会话记录，
/// 紧接着的重连往往被同一原因再掐一次，表现为「首次连接报 Disconnected、
/// 隔几秒手动重连才成功」。因此退化重连必须退避，最多重试
/// `DEGRADED_RECONNECT_BACKOFFS.len()` 次，用一次连接尝试的时间换掉
/// 用户手动重连。
const DEGRADED_RECONNECT_BACKOFFS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];
/// 运行时注入必须快速完成；超时后中断内部命令并降级为裸终端。
const SHELL_INTEGRATION_RUNTIME_TIMEOUT: Duration = Duration::from_secs(5);
/// 就绪握手（等待首个输出 / 注入回显 / ready marker）的看门狗。
///
/// 握手期间 actor 会暂存用户输入，等待远端输出把状态机推到可输入态。远端一旦
/// 长时间不再产生输出（登录 expect 永不完成、注入脚本不回 ready marker 等），
/// 握手就会永久停在暂存态，用户键盘输入被静默吞掉（Issue #206）。看门狗到期
/// 后强制降级为裸终端并放行暂存输入，保证输入路径不会无限期失效。
const SHELL_INTEGRATION_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// 显式卸载属于用户主动操作，允许比自动探测更长的完成时间。
const SHELL_INTEGRATION_UNINSTALL_TIMEOUT: Duration = Duration::from_secs(10);
/// 没有 OSC prompt 信号时，多行初始化命令之间留出设备处理和显示交互提示的时间。
const PLAIN_INIT_COMMAND_DELAY: Duration = Duration::from_millis(250);
/// ZMODEM header prefixes overlap ordinary echoed `*` input. Keep a short
/// cross-chunk probe window, then release a retained `*`/`**` suffix.
const ZMODEM_PROBE_FLUSH_DELAY: Duration = Duration::from_millis(20);

type ZmodemProbeFlush = Pin<Box<Sleep>>;
type ShellIntegrationTimeout = Pin<Box<Sleep>>;
type ShellIntegrationHandshakeWatchdog = Pin<Box<Sleep>>;
type LoginExpectTimeout = Pin<Box<Sleep>>;

fn sync_zmodem_probe_flush(
    detector: &ZmodemDetector,
    pending_flush: &mut Option<ZmodemProbeFlush>,
) {
    if detector.has_plain_asterisk_prefix() {
        *pending_flush = Some(Box::pin(tokio::time::sleep(ZMODEM_PROBE_FLUSH_DELAY)));
    } else {
        pending_flush.take();
    }
}

async fn wait_for_zmodem_probe_flush(pending_flush: &mut Option<ZmodemProbeFlush>) {
    pending_flush
        .as_mut()
        .expect("pending ZMODEM probe flush should exist when polled")
        .as_mut()
        .await;
}

async fn wait_for_shell_integration_timeout(timeout: &mut Option<ShellIntegrationTimeout>) {
    timeout
        .as_mut()
        .expect("shell integration timeout should exist when polled")
        .as_mut()
        .await;
}

async fn wait_for_shell_integration_handshake(
    watchdog: &mut Option<ShellIntegrationHandshakeWatchdog>,
) {
    watchdog
        .as_mut()
        .expect("shell integration handshake watchdog should exist when polled")
        .as_mut()
        .await;
}

async fn wait_for_login_expect_timeout(timeout: &mut Option<LoginExpectTimeout>) {
    timeout
        .as_mut()
        .expect("login expect timeout should exist when polled")
        .as_mut()
        .await;
}

/// 只有仍会暂存用户输入的握手态才需要看门狗。
///
/// 注意 `bool::then` 是「为真才取」，这里必须在 `accepts_terminal_input() == false`
/// （即 `WaitingForFirstOutput` / `Bootstrapping` / `BootstrapReady` /
/// `Injecting`）时武装；写成 `accepts_terminal_input().then(..)` 会正好反过来，
/// 让看门狗只在不需要它的会话里到期。
///
/// 状态机推进是单向的（可输入态不会再退回握手态）；收到 ready marker 后
/// 状态机会直接进入 `Integrated`，看门狗随即撤销。
fn arm_shell_integration_handshake_watchdog(
    shell_integration: &RuntimeShellIntegration,
) -> Option<ShellIntegrationHandshakeWatchdog> {
    (!shell_integration.accepts_terminal_input())
        .then(|| Box::pin(tokio::time::sleep(SHELL_INTEGRATION_HANDSHAKE_TIMEOUT)))
}

/// 看门狗到期时的兜底：握手态必须降级为裸终端并放行暂存输入。
///
/// 返回是否真的改变了状态（已可输入或已降级的会话不会重复触发）。
fn release_stalled_shell_integration_handshake(
    shell_integration: &mut RuntimeShellIntegration,
) -> bool {
    if !shell_integration.force_release_input() {
        return false;
    }
    tracing::warn!(
        target: "terminal.ssh.setup",
        "Shell Integration 就绪握手超时，强制放行暂存输入并降级为裸终端"
    );
    true
}

struct ShellIntegrationBootstrap<'a> {
    injected_at: &'a mut Option<Instant>,
    timeout: &'a mut Option<ShellIntegrationTimeout>,
}

/// 发送 Shell Integration 引导命令，并记下注入时间和超时。
async fn send_shell_integration_bootstrap<C: SshChannel + ?Sized>(
    channel: &mut C,
    shell_integration: &mut RuntimeShellIntegration,
    tracking: ShellIntegrationBootstrap<'_>,
) -> anyhow::Result<()> {
    send_terminal_data(channel, shell_integration.bootstrap_command())
        .await
        .context("failed to bootstrap runtime shell integration")?;
    shell_integration.begin_bootstrap();
    *tracking.injected_at = Some(Instant::now());
    *tracking.timeout = Some(Box::pin(tokio::time::sleep(
        SHELL_INTEGRATION_RUNTIME_TIMEOUT,
    )));
    Ok(())
}

fn should_poll_zmodem_probe_flush(
    pending_flush: &Option<ZmodemProbeFlush>,
    has_pending_ingress: bool,
) -> bool {
    pending_flush.is_some() && !has_pending_ingress
}

fn shell_single_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\"'\"'"))
}

fn is_channel_open_failure(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("channel open")
        || msg.contains("open channel")
        || msg.contains("maxsessions")
        || msg.contains("administrativelyprohibited")
        || msg.contains("administratively prohibited")
}

/// 设备在建立会话通道过程中主动断开了 SSH 传输层
/// （russh `Error::Disconnect` / 死 transport 上的 `Error::SendError`）。
fn is_transport_disconnect_failure(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("disconnected") || msg.contains("channel send error")
}

fn is_timeout_failure(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("timed out")
        || msg.contains("timeout")
        || msg.contains("deadline has elapsed")
        || msg.contains("i/o timeout")
}

/// 认证往返中客户端的回复通道先关闭（russh `Error::RecvError`）：认证请求已经发出，
/// 但服务器既没回 `USERAUTH_SUCCESS` 也没回 `USERAUTH_FAILURE`，而是直接关掉了 SSH 传输。
/// 该错误在 russh 里只产生于认证路径，因此不会与会话期的通道关闭混淆。
fn is_auth_transport_closed_failure(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("unable to receive more messages from the channel")
}

/// 认证往返中传输层被设备掐断，且失败点落在 keyboard-interactive 交换内。
///
/// 与 [`is_auth_transport_closed_failure`] 的区别：这个判定要求错误链里出现
/// keyboard-interactive 步骤的上下文（认证请求已下发但被设备直接断开），用于触发
/// 「降级为纯密码认证重试」的兜底。
pub(crate) fn is_keyboard_interactive_transport_closed_failure(error: &anyhow::Error) -> bool {
    is_auth_transport_closed_failure(error) && format!("{error:#}").contains("keyboard-interactive")
}

fn add_connect_error_context(err: anyhow::Error) -> anyhow::Error {
    if is_auth_transport_closed_failure(&err) {
        return err.context(
            "the remote device closed the SSH connection while authentication was still in \
             progress; network devices often do this when the password (or one-time code) was \
             rejected, when the account is already logged in (VTY / concurrent session limit), \
             when the authentication server (RADIUS/TACACS/LDAP) is unreachable, or when the \
             device's authentication timeout is shorter than the login exchange",
        );
    }

    if is_channel_open_failure(&err) {
        return err.context(
            "the server refused to open an SSH session channel; check the account's \
             interactive CLI/EXEC permission, the device SSH service-type, and the VTY \
             / concurrent session limit",
        );
    }

    if is_transport_disconnect_failure(&err) {
        return err.context(
            "the remote device dropped the SSH transport while a session channel was \
             being opened; embedded/network devices (firewalls, switches) commonly allow \
             only one session channel per transport, and may keep the previous session \
             registered for a while after dropping it — retry in a few seconds, or enable \
             \"Disable Shell Integration\" for this connection if it keeps failing; \
             otherwise check the device's SSH/VTY concurrent-session limits",
        );
    }

    if is_timeout_failure(&err) {
        return err.context("connection timed out; check network/proxy/jump-host reachability");
    }

    err
}

#[async_trait]
trait SshSessionAccess: Send + Sync {
    type Client: SshClient;

    async fn client(&self) -> anyhow::Result<Arc<tokio::sync::Mutex<Self::Client>>>;
    async fn invalidate_client(&self, client: &Arc<tokio::sync::Mutex<Self::Client>>) -> bool;
}

#[async_trait]
impl SshSessionAccess for SshSessionManager {
    type Client = ssh::RusshClient;

    async fn client(&self) -> anyhow::Result<Arc<tokio::sync::Mutex<Self::Client>>> {
        SshSessionManager::client(self).await
    }

    async fn invalidate_client(&self, client: &Arc<tokio::sync::Mutex<Self::Client>>) -> bool {
        SshSessionManager::invalidate_client(self, client).await
    }
}

fn build_shell_integration_uninstall_script(success_marker: &str, home_marker: &str) -> String {
    let success_marker = shell_single_quote(success_marker);
    let home_marker = shell_single_quote(home_marker);

    format!(
        concat!(
            "set -e\n",
            "config_dir=\"$HOME/.config/onetcli\"\n",
            "remove_onetcli_block() {{\n",
            "    rc_file=\"$1\"\n",
            "    [ -f \"$rc_file\" ] || return 0\n",
            "    tmp_file=\"$rc_file.onetcli.$$\"\n",
            "    awk '\n",
            "        $0 == \"# BEGIN ONETCLI SHELL INTEGRATION\" {{ skip = 1; next }}\n",
            "        $0 == \"# END ONETCLI SHELL INTEGRATION\" {{ skip = 0; next }}\n",
            "        skip != 1 {{ print }}\n",
            "    ' \"$rc_file\" > \"$tmp_file\"\n",
            "    cat \"$tmp_file\" > \"$rc_file\"\n",
            "    rm -f \"$tmp_file\"\n",
            "}}\n",
            "remove_onetcli_block \"$HOME/.bashrc\"\n",
            "remove_onetcli_block \"$HOME/.bash_profile\"\n",
            "remove_onetcli_block \"$HOME/.bash_login\"\n",
            "remove_onetcli_block \"$HOME/.profile\"\n",
            "remove_onetcli_block \"$HOME/.zshrc\"\n",
            "rm -rf \"$config_dir/shell_integration.sh\"\n",
            "rm -rf \"$config_dir/sessions\"\n",
            "rmdir \"$config_dir\" 2>/dev/null || true\n",
            "printf '%s%s\\n' {home_marker} \"$HOME\"\n",
            "printf '%s\\n' {success_marker}\n"
        ),
        success_marker = success_marker,
        home_marker = home_marker,
    )
}

fn format_numbered_script(script: &str) -> String {
    script
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{:>2} | {}", index + 1, line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_setup_failure_context(script: &str, stdout: &[u8], stderr: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    format!(
        "stderr: {}\nstdout: {}\nsetup script:\n{}",
        stderr.trim(),
        stdout.trim(),
        format_numbered_script(script)
    )
}

enum SshCommand {
    Write {
        source: TerminalInputSource,
        data: Vec<u8>,
    },
    InterruptForeground {
        request: TerminalControlRequest,
        cancellation: CancellationToken,
        result: oneshot::Sender<Result<TerminalControlOutput, TerminalControlError>>,
    },
    StartExec {
        id: u64,
        request: TerminalExecRequest,
        result: oneshot::Sender<Result<TerminalExecOutput, TerminalExecError>>,
    },
    CancelExec {
        id: u64,
    },
    ExecTimeout {
        id: u64,
        phase: ExecPhase,
    },
    Resize(TerminalSize),
    Shutdown,
}

enum SshRuntimeInput<Command> {
    Actor(SshActorInput<Command>),
    FlushZmodemProbe,
    FlushTerminalInput,
    ShellIntegrationTimeout,
    ShellIntegrationHandshakeTimeout,
    LoginExpectTimeout,
}

enum DeferredSshActorInput {
    Command(SshCommand),
    TerminalResponse(Vec<u8>),
}

fn defer_zmodem_actor_command(
    deferred_inputs: &mut VecDeque<DeferredSshActorInput>,
    command: SshCommand,
) {
    match command {
        SshCommand::CancelExec { id } => {
            if let Some(result) = take_deferred_exec(deferred_inputs, id) {
                let _ = result.send(Err(TerminalExecError::CancelledBeforeSubmit));
            } else {
                deferred_inputs.push_back(DeferredSshActorInput::Command(SshCommand::CancelExec {
                    id,
                }));
            }
        }
        SshCommand::ExecTimeout { id, phase } => {
            if let Some(result) = take_deferred_exec(deferred_inputs, id) {
                let error = match phase {
                    ExecPhase::WaitingForReady | ExecPhase::Observing => {
                        TerminalExecError::ReadyTimeout
                    }
                    ExecPhase::ClearingInput => TerminalExecError::ClearInputTimeout,
                };
                let _ = result.send(Err(error));
            } else {
                deferred_inputs.push_back(DeferredSshActorInput::Command(
                    SshCommand::ExecTimeout { id, phase },
                ));
            }
        }
        command => {
            deferred_inputs.push_back(DeferredSshActorInput::Command(command));
        }
    }
}

fn take_deferred_exec(
    deferred_inputs: &mut VecDeque<DeferredSshActorInput>,
    id: u64,
) -> Option<ExecResultSender> {
    let index = deferred_inputs.iter().position(|input| {
        matches!(
            input,
            DeferredSshActorInput::Command(SshCommand::StartExec {
                id: deferred_id,
                ..
            }) if *deferred_id == id
        )
    })?;
    let DeferredSshActorInput::Command(SshCommand::StartExec { result, .. }) =
        deferred_inputs.remove(index)?
    else {
        return None;
    };
    Some(result)
}

const SSH_TERMINAL_INPUT_CHUNK_BYTES: usize = 4 * 1024;

#[derive(Default)]
struct PendingTerminalInput {
    chunks: VecDeque<(TerminalInputSource, Vec<u8>)>,
}

impl PendingTerminalInput {
    fn push(&mut self, source: TerminalInputSource, data: Vec<u8>) {
        self.chunks.extend(
            data.chunks(SSH_TERMINAL_INPUT_CHUNK_BYTES)
                .map(|chunk| (source, chunk.to_vec())),
        );
    }

    fn pop(&mut self) -> Option<(TerminalInputSource, Vec<u8>)> {
        self.chunks.pop_front()
    }

    fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }
}

struct ZmodemActorTransferResult {
    result: anyhow::Result<Vec<u8>>,
    shutdown_requested: bool,
}

#[derive(Clone, Default)]
struct ActiveTransferCancellation {
    current: Arc<StdMutex<Option<Arc<CancellationToken>>>>,
}

struct ActiveTransferGuard {
    owner: ActiveTransferCancellation,
    token: Arc<CancellationToken>,
}

impl ActiveTransferCancellation {
    fn current(&self) -> std::sync::MutexGuard<'_, Option<Arc<CancellationToken>>> {
        self.current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn begin(&self) -> ActiveTransferGuard {
        let token = Arc::new(CancellationToken::new());
        if let Some(previous) = self.current().replace(token.clone()) {
            previous.cancel();
        }
        ActiveTransferGuard {
            owner: self.clone(),
            token,
        }
    }

    fn cancel(&self) -> bool {
        let token = self.current().clone();
        if let Some(token) = token {
            token.cancel();
            true
        } else {
            false
        }
    }

    fn cancel_handle(&self) -> Option<TerminalTransferCancelHandle> {
        let token = self.current().clone()?;
        let owner = self.clone();
        Some(TerminalTransferCancelHandle::new(move || {
            let current = owner.current();
            if !current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &token))
            {
                return false;
            }
            token.cancel();
            true
        }))
    }
}

impl ActiveTransferGuard {
    fn token(&self) -> &CancellationToken {
        self.token.as_ref()
    }
}

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        let mut current = self.owner.current();
        if current
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &self.token))
        {
            current.take();
        }
    }
}

async fn run_zmodem_transfer_while_servicing_actor<C: SshChannel>(
    channel: &mut C,
    detected: DetectedZmodem,
    responder: &ZmodemResponder,
    cancellation: &CancellationToken,
    command_rx: &mut UnboundedReceiver<SshCommand>,
    terminal_response_rx: &mut UnboundedReceiver<Vec<u8>>,
    deferred_inputs: &mut VecDeque<DeferredSshActorInput>,
) -> ZmodemActorTransferResult {
    let transfer = run_transfer(channel, detected, responder, cancellation);
    tokio::pin!(transfer);
    let mut shutdown_requested = false;

    loop {
        tokio::select! {
            biased;
            result = &mut transfer => {
                return ZmodemActorTransferResult {
                    result,
                    shutdown_requested,
                };
            }
            Some(command) = command_rx.recv() => {
                if matches!(command, SshCommand::Shutdown) {
                    shutdown_requested = true;
                    cancellation.cancel();
                } else {
                    // ZMODEM owns the SSH channel until its protocol session
                    // has ended. Keep the actor responsive without injecting
                    // terminal input, resize, or exec bytes into that session.
                    defer_zmodem_actor_command(deferred_inputs, command);
                }
            }
            Some(data) = terminal_response_rx.recv() => {
                deferred_inputs.push_back(DeferredSshActorInput::TerminalResponse(data));
            }
        }
    }
}

pub struct SshBackend {
    prompt_status: Arc<AtomicU8>,
    command_tx: UnboundedSender<SshCommand>,
    exec_ids: Arc<AtomicU64>,
    performance_metrics: Arc<TerminalPerformanceMetrics>,
    transfer_cancellation: ActiveTransferCancellation,
    /// 本终端会话的 X11 请求结果；不写入共享 SSH transport。
    x11_status: Option<ssh::X11ForwardingStatus>,
    history_client: Option<Arc<tokio::sync::Mutex<ssh::RusshClient>>>,
}

pub struct SshBackendConnect {
    pub session_manager: Arc<SshSessionManager>,
    pub pty_config: PtyConfig,
    pub terminal_encoding: TerminalEncoding,
    pub connection_id: Option<i64>,
    pub term: Arc<FairMutex<Term<GpuiEventProxy>>>,
    pub event_proxy: GpuiEventProxy,
    pub event_tx: UnboundedSender<TerminalEvent>,
    pub on_disconnect: Option<UnboundedSender<Option<String>>>,
    pub init_commands: Option<String>,
    pub account_expect: SshAccountExpect,
    pub expect_username: String,
    pub expect_password: Option<String>,
    pub disable_shell_integration: bool,
}

type ExecResultSender = oneshot::Sender<Result<TerminalExecOutput, TerminalExecError>>;

fn build_terminal_exec_handle(
    command_tx: UnboundedSender<SshCommand>,
    exec_ids: Arc<AtomicU64>,
) -> TerminalExecHandle {
    TerminalExecHandle::new(move |request, cancellation| {
        let command_tx = command_tx.clone();
        let exec_ids = exec_ids.clone();
        Box::pin(async move {
            if cancellation.is_cancelled() {
                return Err(TerminalExecError::CancelledBeforeSubmit);
            }
            let id = exec_ids.fetch_add(1, Ordering::Relaxed);
            let (result_tx, result_rx) = oneshot::channel();
            command_tx
                .send(SshCommand::StartExec {
                    id,
                    request,
                    result: result_tx,
                })
                .map_err(|_| TerminalExecError::Disconnected)?;
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    let _ = command_tx.send(SshCommand::CancelExec { id });
                    Err(TerminalExecError::Cancelled)
                }
                result = result_rx => result.unwrap_or(Err(TerminalExecError::Disconnected)),
            }
        })
    })
}

fn build_terminal_control_handle(command_tx: UnboundedSender<SshCommand>) -> TerminalControlHandle {
    TerminalControlHandle::new(move |request, cancellation| {
        let command_tx = command_tx.clone();
        Box::pin(async move {
            if cancellation.is_cancelled() {
                return Err(TerminalControlError::Cancelled);
            }
            let (result_tx, result_rx) = oneshot::channel();
            command_tx
                .send(SshCommand::InterruptForeground {
                    request,
                    cancellation,
                    result: result_tx,
                })
                .map_err(|_| TerminalControlError::Disconnected)?;
            result_rx
                .await
                .unwrap_or(Err(TerminalControlError::Disconnected))
        })
    })
}

async fn send_terminal_data<C: SshChannel + ?Sized>(
    channel: &mut C,
    data: &[u8],
) -> anyhow::Result<()> {
    match tokio::time::timeout(Duration::from_secs(30), channel.send_data(data)).await {
        Ok(result) => result.context("SSH channel data send failed"),
        Err(error) => {
            Err(anyhow::Error::new(error)
                .context("SSH channel data send timed out after 30 seconds"))
        }
    }
}

fn append_terminal_data(terminal_data: &mut Vec<u8>, chunk: Vec<u8>) {
    if terminal_data.is_empty() {
        *terminal_data = chunk;
    } else {
        terminal_data.extend(chunk);
    }
}

fn record_terminal_input(source: TerminalInputSource, data: &[u8], tap: Option<&RecordingTap>) {
    if source.is_recordable_user_input() {
        if let Some(tap) = tap {
            let _ = tap.record_input(data);
        }
    }
}

fn encode_exec_effects(
    terminal_encoding: TerminalEncoding,
    effects: Vec<ExecEffect>,
) -> Vec<ExecEffect> {
    effects
        .into_iter()
        .map(|effect| match effect {
            ExecEffect::Write { source, data } => ExecEffect::Write {
                source,
                data: encode_terminal_input(terminal_encoding, source, &data).into_owned(),
            },
            effect => effect,
        })
        .collect()
}

async fn apply_exec_effects<C: SshChannel + ?Sized>(
    effects: Vec<ExecEffect>,
    channel: &mut C,
    command_tx: &UnboundedSender<SshCommand>,
    results: &mut HashMap<u64, ExecResultSender>,
) -> anyhow::Result<()> {
    for effect in effects {
        match effect {
            ExecEffect::Write { data, .. } => {
                send_terminal_data(channel, &data)
                    .await
                    .context("failed to send exec supervisor data over SSH")?;
            }
            ExecEffect::Complete { id, output } => {
                if let Some(sender) = results.remove(&id) {
                    let _ = sender.send(Ok(output));
                }
            }
            ExecEffect::Fail { id, error } => {
                if let Some(sender) = results.remove(&id) {
                    let _ = sender.send(Err(error));
                }
            }
            ExecEffect::ArmTimeout {
                id,
                phase,
                duration,
            } => {
                let tx = command_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(duration).await;
                    let _ = tx.send(SshCommand::ExecTimeout { id, phase });
                });
            }
        }
    }
    Ok(())
}

async fn send_init_commands<C: SshChannel + ?Sized>(
    channel: &mut C,
    terminal_encoding: TerminalEncoding,
    commands: &str,
    inter_command_delay: Option<Duration>,
    exec_supervisor: &mut ExecSupervisor,
    command_tx: &UnboundedSender<SshCommand>,
    exec_results: &mut HashMap<u64, ExecResultSender>,
) -> anyhow::Result<()> {
    let lines = commands
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut command = line.as_bytes().to_vec();
            // 终端 Enter 应发送 CR。Linux PTY 会通过 ICRNL 转成换行，网络设备 CLI 也普遍只认 CR。
            command.push(b'\r');
            command
        })
        .collect::<Vec<_>>();
    let last_index = lines.len().saturating_sub(1);
    for (index, cmd_data) in lines.into_iter().enumerate() {
        let effects = encode_exec_effects(
            terminal_encoding,
            exec_supervisor.on_input(TerminalInputSource::InitCommand, &cmd_data),
        );
        let encoded = encode_terminal_input(
            terminal_encoding,
            TerminalInputSource::InitCommand,
            &cmd_data,
        );
        apply_exec_effects(effects, channel, command_tx, exec_results)
            .await
            .context("failed to apply initialization command effects over SSH")?;
        send_terminal_data(channel, encoded.as_ref())
            .await
            .context("failed to send initialization command over SSH")?;

        if index < last_index {
            if let Some(delay) = inter_command_delay {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
    Ok(())
}

impl SshBackend {
    pub(crate) fn take_history_client(
        &mut self,
    ) -> Option<Arc<tokio::sync::Mutex<ssh::RusshClient>>> {
        self.history_client.take()
    }

    /// 用户显式触发的一次性远端清理操作。
    ///
    /// 卸载需要单独打开 exec channel，因此不能隐式塞进禁用 Shell 集成的连接流程；
    /// 否则只允许一个 session channel 的交换机会在随后打开交互终端时拒绝请求。
    pub async fn uninstall_shell_integration(
        session_manager: Arc<SshSessionManager>,
    ) -> anyhow::Result<()> {
        let client = session_manager
            .client()
            .await
            .map_err(add_connect_error_context)?;
        let result = {
            let mut guard = client.lock().await;
            Self::uninstall_shell_integration_for_client(&mut *guard).await
        };
        if result.is_ok() {
            session_manager.invalidate_client(&client).await;
        }
        result.map_err(add_connect_error_context)
    }

    /// 真机集成测试入口：建立交互 channel 后探测，返回是否请求运行时注入。
    pub async fn establish_channel_for_test(
        session_manager: &Arc<SshSessionManager>,
        pty_config: &PtyConfig,
        connection_id: Option<i64>,
        disable_shell_integration: bool,
    ) -> anyhow::Result<(
        Arc<tokio::sync::Mutex<ssh::RusshClient>>,
        ssh::RusshChannel,
        bool,
    )> {
        Self::establish_channel(
            session_manager,
            pty_config,
            connection_id,
            disable_shell_integration,
        )
        .await
        .map(|(client, channel, probe_support, _x11_status)| {
            (client, channel, probe_support == Some(true))
        })
    }

    pub async fn connect(request: SshBackendConnect) -> anyhow::Result<Self> {
        let responder = ZmodemResponder::new(request.event_tx.clone());
        Self::connect_with_recording(request, None, responder).await
    }

    pub(crate) async fn connect_with_recording(
        request: SshBackendConnect,
        recording_tap: Option<RecordingTap>,
        zmodem_responder: ZmodemResponder,
    ) -> anyhow::Result<Self> {
        let SshBackendConnect {
            session_manager,
            pty_config,
            terminal_encoding,
            connection_id,
            term,
            event_proxy,
            event_tx,
            on_disconnect,
            init_commands,
            account_expect,
            expect_username,
            expect_password,
            disable_shell_integration,
        } = request;
        let prompt_status = Arc::new(AtomicU8::new(PROMPT_IDLE));
        let actor_prompt = prompt_status.clone();
        let login_expect = SshLoginExpect::new(
            &account_expect,
            &expect_username,
            expect_password.as_deref(),
        )
        .context("invalid SSH account expect configuration")?;
        // 会话内的 su / sudo 提示会反复出现，和一次性的登录期望分开处理。
        let mut session_password = SessionPasswordExpect::new(
            &account_expect.elevation,
            expect_password.as_deref(),
            init_commands.as_deref(),
        );
        // 一行 info 记录提权自动填入在本会话里的实际状态：用户反馈「没触发」时，
        // 从日志就能看出是配置没开还是拿不到密码，不用再猜。
        if session_password.is_enabled() {
            tracing::info!(
                target: "terminal.ssh.setup",
                "本次会话已启用提权（su/sudo）密码自动填入"
            );
        } else {
            tracing::info!(
                target: "terminal.ssh.setup",
                auto_fill = ?account_expect.elevation.auto_fill,
                has_elevation_password = !account_expect.elevation.password.is_empty(),
                has_login_password = expect_password.is_some(),
                "本次会话未启用提权密码自动填入（未开启或没有可用密码）"
            );
        }
        let setup_started_at = Instant::now();
        let (client, mut channel, probe_support, x11_status) = Self::establish_channel(
            &session_manager,
            &pty_config,
            connection_id,
            disable_shell_integration,
        )
        .await
        .map_err(add_connect_error_context)?;
        tracing::debug!(
            target: "terminal.ssh.setup",
            connection_id,
            elapsed_ms = setup_started_at.elapsed().as_millis() as u64,
            "SSH 连接与交互通道建立完成"
        );
        // Keep the exact transport generation with the actor so any late
        // failure report cannot invalidate a replacement published by another
        // shared consumer.
        let history_client = probe_support.is_some().then(|| client.clone());
        let transport_client = client;
        let shell_integration_requested = probe_support == Some(true);

        // 运行时 Shell Integration 会在首段有效输出后注入；裸终端可立即处理初始化命令。
        let pending_init = init_commands;

        let (command_tx, mut command_rx) = unbounded_channel::<SshCommand>();
        let exec_ids = Arc::new(AtomicU64::new(1));
        let transfer_cancellation = ActiveTransferCancellation::default();
        let task_command_tx = command_tx.clone();
        let task_transfer_cancellation = transfer_cancellation.clone();

        // 创建 PtyWrite 回写通道
        let (pty_write_tx, mut pty_write_rx) = unbounded_channel::<Vec<u8>>();
        event_proxy.set_ssh_write_back(pty_write_tx);
        let performance_metrics = event_proxy.performance_metrics();
        let task_metrics = performance_metrics.clone();
        let parser_ingress = SshParserIngress::spawn_with_recording(
            term,
            event_proxy.clone(),
            task_metrics.clone(),
            recording_tap.clone(),
        );

        tokio::spawn(async move {
            let mut shutdown = false;
            let mut graceful_ingress_close = false;
            let mut disconnect_error: Option<anyhow::Error> = None;
            let mut pending_ingress = None;
            let mut exec_supervisor = ExecSupervisor::new();
            let mut osc_parser = OscStreamParser::default();
            let mut zmodem_detector = ZmodemDetector::default();
            let mut zmodem_probe_flush = None;
            let mut shell_integration = RuntimeShellIntegration::new(shell_integration_requested);
            let mut shell_integration_timeout = None;
            let mut shell_integration_injected_at: Option<Instant> = None;
            // 只有在握手态（输入被暂存）才需要看门狗；已可输入的会话不额外养定时器。
            let mut shell_integration_handshake =
                arm_shell_integration_handshake_watchdog(&shell_integration);
            // 自动登录阶段到期不一定有新输出，单独用定时器推进。
            let mut login_expect_timeout: Option<LoginExpectTimeout> = None;
            let mut output_decoder = TerminalOutputDecoder::new(terminal_encoding);
            let mut exec_results = HashMap::new();
            let mut shell_ready = shell_integration.accepts_terminal_input();
            let mut init_sent = false;
            let mut login_expect = login_expect;
            let mut deferred_actor_inputs = VecDeque::new();
            let mut pending_terminal_input = PendingTerminalInput::default();

            'actor: loop {
                // Do not let the timer-produced bytes replace a source chunk
                // that is still waiting for bounded parser-ingress capacity.
                let can_flush_zmodem_probe =
                    should_poll_zmodem_probe_flush(&zmodem_probe_flush, pending_ingress.is_some());
                let runtime_input = if shell_integration.accepts_terminal_input()
                    && deferred_actor_inputs.front().is_some()
                {
                    let input = deferred_actor_inputs
                        .pop_front()
                        .expect("checked deferred SSH actor input");
                    SshRuntimeInput::Actor(match input {
                        DeferredSshActorInput::Command(command) => SshActorInput::Command(command),
                        DeferredSshActorInput::TerminalResponse(data) => {
                            SshActorInput::TerminalResponse(data)
                        }
                    })
                } else {
                    // A large paste must yield between chunks so echoed output can reach the
                    // parser. Otherwise the remote PTY can block on stdout and stop consuming
                    // stdin, leaving russh waiting forever for more channel window capacity.
                    tokio::select! {
                        input = next_ssh_actor_input(
                            &mut channel,
                            &mut command_rx,
                            &mut pty_write_rx,
                            &mut pending_ingress,
                        ) => SshRuntimeInput::Actor(input),
                        _ = wait_for_zmodem_probe_flush(&mut zmodem_probe_flush),
                            if can_flush_zmodem_probe =>
                        {
                            SshRuntimeInput::FlushZmodemProbe
                        }
                        _ = std::future::ready(()),
                            if pending_ingress.is_none() && !pending_terminal_input.is_empty() =>
                        {
                            SshRuntimeInput::FlushTerminalInput
                        }
                        _ = wait_for_shell_integration_timeout(&mut shell_integration_timeout),
                            if shell_integration_timeout.is_some() =>
                        {
                            SshRuntimeInput::ShellIntegrationTimeout
                        }
                        _ = wait_for_shell_integration_handshake(&mut shell_integration_handshake),
                            if shell_integration_handshake.is_some() =>
                        {
                            SshRuntimeInput::ShellIntegrationHandshakeTimeout
                        }
                        _ = wait_for_login_expect_timeout(&mut login_expect_timeout),
                            if login_expect_timeout.is_some() =>
                        {
                            SshRuntimeInput::LoginExpectTimeout
                        }
                    }
                };
                let mut raw_terminal_data = None;

                match runtime_input {
                    SshRuntimeInput::FlushTerminalInput => {
                        let (source, data) = pending_terminal_input
                            .pop()
                            .expect("pending terminal input should contain a chunk");
                        if source == TerminalInputSource::User {
                            // 侧边栏 SFTP 借用这条 SSH 连接时靠这个时钟让路；
                            // 必须在发送前记录：发送本身也可能排在共享连接的上行队列里。
                            note_user_input();
                        }
                        if let Err(error) = send_terminal_data(&mut channel, &data)
                            .await
                            .context("failed to send terminal input over SSH")
                        {
                            disconnect_error = Some(error);
                            break;
                        }
                        record_terminal_input(source, &data, recording_tap.as_ref());
                    }
                    SshRuntimeInput::FlushZmodemProbe => {
                        zmodem_probe_flush.take();
                        raw_terminal_data = Some(zmodem_detector.flush_plain_asterisk_prefix());
                    }
                    SshRuntimeInput::ShellIntegrationTimeout => {
                        shell_integration_timeout.take();
                        let elapsed_ms = shell_integration_injected_at
                            .take()
                            .map(|started_at| started_at.elapsed().as_millis() as u64);
                        let suppressed_bytes = shell_integration.suppressed_output().len();
                        let saw_injection_echo = shell_integration.saw_injection_echo();
                        let suppressed_snapshot = shell_integration.suppressed_output().to_vec();
                        let phase_at_timeout = shell_integration.phase_name();
                        if shell_integration.on_timeout() {
                            let tail_start = suppressed_snapshot.len().saturating_sub(400);
                            tracing::warn!(
                                target: "terminal.ssh.setup",
                                connection_id,
                                elapsed_ms,
                                suppressed_bytes,
                                saw_injection_echo,
                                phase = phase_at_timeout,
                                tail = %String::from_utf8_lossy(&suppressed_snapshot[tail_start..]).escape_debug(),
                                "运行时 Shell Integration 初始化超时，发送 Ctrl+C 并降级为裸终端"
                            );
                            if let Err(error) = send_terminal_data(&mut channel, &[0x03])
                                .await
                                .context("failed to interrupt timed-out shell integration")
                            {
                                disconnect_error = Some(error);
                                break;
                            }
                            // 已发送 Ctrl+C 并切到 Plain，立即放行用户输入；
                            // 不再等下一段输出才解除 deferred 队列。
                            shell_ready = true;
                            shell_integration_handshake.take();
                        }
                    }
                    SshRuntimeInput::ShellIntegrationHandshakeTimeout => {
                        shell_integration_handshake.take();
                        if release_stalled_shell_integration_handshake(&mut shell_integration) {
                            // 降级为裸终端后，初始化命令不再等 OSC prompt 信号。
                            shell_ready = true;
                        }
                    }
                    SshRuntimeInput::LoginExpectTimeout => {
                        login_expect_timeout.take();
                        login_expect.on_timeout(Instant::now());
                        if !login_expect.is_complete() {
                            continue;
                        }
                        // 登录阶段到期时通常不会再有新输出，这里直接开始引导；
                        // 否则会话会停在暂存输入的握手态，直到看门狗兜底。
                        if shell_integration.awaits_bootstrap() {
                            let bootstrap = send_shell_integration_bootstrap(
                                &mut channel,
                                &mut shell_integration,
                                ShellIntegrationBootstrap {
                                    injected_at: &mut shell_integration_injected_at,
                                    timeout: &mut shell_integration_timeout,
                                },
                            )
                            .await;
                            if let Err(error) = bootstrap {
                                disconnect_error = Some(error);
                                break 'actor;
                            }
                        } else if shell_ready && !init_sent {
                            // 禁用 Shell Integration 时，登录宽限期结束后顺手补发初始化命令。
                            init_sent = true;
                            if let Some(ref commands) = pending_init {
                                let inter_command_delay = (!shell_integration.is_integrated())
                                    .then_some(PLAIN_INIT_COMMAND_DELAY);
                                if let Err(error) = send_init_commands(
                                    &mut channel,
                                    terminal_encoding,
                                    commands,
                                    inter_command_delay,
                                    &mut exec_supervisor,
                                    &task_command_tx,
                                    &mut exec_results,
                                )
                                .await
                                {
                                    disconnect_error = Some(error);
                                    break 'actor;
                                }
                            }
                        }
                    }
                    SshRuntimeInput::Actor(input) => match input {
                        SshActorInput::Command(cmd) => match cmd {
                            SshCommand::Write { source, data } => {
                                if !shell_integration.accepts_terminal_input() {
                                    tracing::debug!(
                                        target: "terminal.ssh.runtime",
                                        connection_id,
                                        phase = shell_integration.phase_name(),
                                        queued = deferred_actor_inputs.len(),
                                        bytes = data.len(),
                                        "Shell Integration 就绪前暂存用户输入"
                                    );
                                    deferred_actor_inputs.push_back(
                                        DeferredSshActorInput::Command(SshCommand::Write {
                                            source,
                                            data,
                                        }),
                                    );
                                    continue;
                                }
                                let effects = encode_exec_effects(
                                    terminal_encoding,
                                    exec_supervisor.on_input(source, &data),
                                );
                                if let Err(error) = apply_exec_effects(
                                    effects,
                                    &mut channel,
                                    &task_command_tx,
                                    &mut exec_results,
                                )
                                .await
                                {
                                    disconnect_error = Some(
                                        error.context("failed to apply SSH terminal input effects"),
                                    );
                                    break;
                                }
                                let encoded =
                                    encode_terminal_input(terminal_encoding, source, &data);
                                pending_terminal_input.push(source, encoded.into_owned());
                            }
                            SshCommand::InterruptForeground {
                                request,
                                cancellation,
                                result,
                            } => {
                                if cancellation.is_cancelled() {
                                    let _ = result.send(Err(TerminalControlError::Cancelled));
                                    continue;
                                }
                                match request.action {
                                    TerminalControlAction::Interrupt => {
                                        let readiness = exec_supervisor.interrupt_foreground();
                                        match readiness {
                                            Ok(readiness_before) => {
                                                match send_terminal_data(&mut channel, &[0x03])
                                                    .await
                                                    .context("failed to send Ctrl-C over SSH")
                                                {
                                                    Ok(()) => {
                                                        let _ = result.send(Ok(
                                                            TerminalControlOutput {
                                                                action: request.action,
                                                                sent: true,
                                                                readiness_before: Some(
                                                                    readiness_before,
                                                                ),
                                                            },
                                                        ));
                                                    }
                                                    Err(error) => {
                                                        let _ = result.send(Err(
                                                            TerminalControlError::Disconnected,
                                                        ));
                                                        disconnect_error = Some(error);
                                                        break;
                                                    }
                                                }
                                            }
                                            Err(error) => {
                                                let _ = result.send(Err(error));
                                            }
                                        }
                                    }
                                }
                            }
                            SshCommand::StartExec {
                                id,
                                request,
                                result,
                            } => {
                                exec_results.insert(id, result);
                                let effects = encode_exec_effects(
                                    terminal_encoding,
                                    exec_supervisor.start(id, request),
                                );
                                if let Err(error) = apply_exec_effects(
                                    effects,
                                    &mut channel,
                                    &task_command_tx,
                                    &mut exec_results,
                                )
                                .await
                                {
                                    disconnect_error = Some(
                                        error.context("failed to start SSH terminal exec request"),
                                    );
                                    break;
                                }
                            }
                            SshCommand::CancelExec { id } => {
                                exec_results.remove(&id);
                                let effects = encode_exec_effects(
                                    terminal_encoding,
                                    exec_supervisor.cancel(id),
                                );
                                if let Err(error) = apply_exec_effects(
                                    effects,
                                    &mut channel,
                                    &task_command_tx,
                                    &mut exec_results,
                                )
                                .await
                                {
                                    disconnect_error = Some(
                                        error.context("failed to cancel SSH terminal exec request"),
                                    );
                                    break;
                                }
                            }
                            SshCommand::ExecTimeout { id, phase } => {
                                let effects = encode_exec_effects(
                                    terminal_encoding,
                                    exec_supervisor.timeout(id, phase),
                                );
                                if let Err(error) = apply_exec_effects(
                                    effects,
                                    &mut channel,
                                    &task_command_tx,
                                    &mut exec_results,
                                )
                                .await
                                {
                                    disconnect_error =
                                        Some(error.context(
                                            "failed to time out SSH terminal exec request",
                                        ));
                                    break;
                                }
                            }
                            SshCommand::Resize(size) => {
                                let _ =
                                    channel.resize_pty(size.cols as u32, size.rows as u32).await;
                            }
                            SshCommand::Shutdown => {
                                shutdown = true;
                                task_transfer_cancellation.cancel();
                                parser_ingress.abort();
                                let _ = channel.close().await;
                                break;
                            }
                        },
                        SshActorInput::TerminalResponse(data) => {
                            if !shell_integration.accepts_terminal_input() {
                                deferred_actor_inputs
                                    .push_back(DeferredSshActorInput::TerminalResponse(data));
                                continue;
                            }
                            let _ = exec_supervisor
                                .on_input(TerminalInputSource::TerminalResponse, &data);
                            if let Err(error) = send_terminal_data(&mut channel, &data)
                                .await
                                .context("failed to send terminal response over SSH")
                            {
                                disconnect_error = Some(error);
                                break;
                            }
                        }
                        SshActorInput::Ingress(Ok(())) => {}
                        SshActorInput::Ingress(Err(error)) => {
                            disconnect_error = Some(
                                anyhow::Error::new(error)
                                    .context("SSH terminal parser ingress rejected or closed"),
                            );
                            break;
                        }
                        SshActorInput::Channel(event) => {
                            match event {
                                Some(ChannelEvent::Data(data))
                                | Some(ChannelEvent::ExtendedData { data, .. }) => {
                                    // A zero-length SSH event carries no terminal
                                    // bytes and must not be turned into a queue
                                    // error that disconnects an otherwise valid
                                    // session.
                                    if data.is_empty() {
                                        continue;
                                    }
                                    let routed = zmodem_detector.push(&data);
                                    sync_zmodem_probe_flush(
                                        &zmodem_detector,
                                        &mut zmodem_probe_flush,
                                    );
                                    let mut routed_terminal_data = routed.terminal;
                                    if let Some(detected) = routed.transfer {
                                        let active_transfer = task_transfer_cancellation.begin();
                                        let transfer = run_zmodem_transfer_while_servicing_actor(
                                            &mut channel,
                                            detected,
                                            &zmodem_responder,
                                            active_transfer.token(),
                                            &mut command_rx,
                                            &mut pty_write_rx,
                                            &mut deferred_actor_inputs,
                                        )
                                        .await;
                                        if transfer.shutdown_requested {
                                            shutdown = true;
                                            parser_ingress.abort();
                                            let _ = channel.close().await;
                                            break 'actor;
                                        }
                                        match transfer.result {
                                            Ok(trailing) if !trailing.is_empty() => {
                                                append_terminal_data(
                                                    &mut routed_terminal_data,
                                                    trailing,
                                                );
                                            }
                                            Ok(_) => {}
                                            Err(error) => {
                                                let channel_closed = is_channel_closed(&error);
                                                tracing::warn!(
                                                    target: "terminal.ssh.runtime",
                                                    error = %format!("{error:#}"),
                                                    error_debug = ?error,
                                                    "SSH ZMODEM transfer failed"
                                                );
                                                if channel_closed {
                                                    disconnect_error = Some(error.context(
                                                    "SSH ZMODEM transfer stopped because the channel closed",
                                                ));
                                                    graceful_ingress_close = true;
                                                    break 'actor;
                                                }
                                            }
                                        }
                                    }
                                    raw_terminal_data = Some(routed_terminal_data);
                                }
                                Some(ChannelEvent::Eof) | Some(ChannelEvent::Close) | None => {
                                    graceful_ingress_close = true;
                                    let effects = encode_exec_effects(
                                        terminal_encoding,
                                        exec_supervisor.disconnect(),
                                    );
                                    let _ = apply_exec_effects(
                                        effects,
                                        &mut channel,
                                        &task_command_tx,
                                        &mut exec_results,
                                    )
                                    .await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    },
                }

                let Some(raw_terminal_data) = raw_terminal_data else {
                    continue;
                };
                if raw_terminal_data.is_empty() {
                    continue;
                }
                let data = output_decoder.decode(&raw_terminal_data);
                if data.is_empty() {
                    continue;
                }
                let elevation = if session_password.is_enabled() {
                    session_password.observe(&String::from_utf8_lossy(&data), Instant::now())
                } else {
                    None
                };
                let expect_sends = if elevation.is_some() {
                    Default::default()
                } else {
                    login_expect.advance(&data, Instant::now())
                };
                // Publish before forwarding bytes to the terminal parser.
                let status = if elevation.is_some() || session_password.is_armed() || !expect_sends.is_empty() {
                    PROMPT_OWNED
                } else if login_expect.awaiting_manual_retry(Instant::now()) {
                    PROMPT_RETRY
                } else {
                    PROMPT_IDLE
                };
                actor_prompt.store(status, Ordering::Release);
                login_expect_timeout = login_expect
                    .time_to_login_deadline(Instant::now())
                    .map(|remaining| Box::pin(tokio::time::sleep(remaining)));
                let expect_responded = !expect_sends.is_empty();
                for send in expect_sends {
                    if let Err(error) = send_terminal_data(&mut channel, &send)
                        .await
                        .context("failed to send SSH expect response")
                    {
                        disconnect_error = Some(error);
                        break 'actor;
                    }
                }
                if let Some(send) = elevation {
                    if let Err(error) = send_terminal_data(&mut channel, &send)
                        .await
                        .context("failed to send SSH session password response")
                    {
                        disconnect_error = Some(error);
                        break 'actor;
                    }
                }
                let was_injecting = shell_integration.is_injecting();
                let (data, integration_ready) = match shell_integration.filter_output(data) {
                    FilteredShellOutput::Suppressed => continue,
                    FilteredShellOutput::BootstrapReady { data } => {
                        shell_integration_timeout.take();
                        if let Err(error) =
                            send_terminal_data(&mut channel, shell_integration.injection_command())
                                .await
                                .context("failed to inject runtime shell integration")
                        {
                            disconnect_error = Some(error);
                            break 'actor;
                        }
                        shell_integration.begin_injection();
                        tracing::debug!(
                            target: "terminal.ssh.setup",
                            connection_id,
                            elapsed_ms = setup_started_at.elapsed().as_millis() as u64,
                            injection_len = shell_integration.injection_command().len(),
                            "已发送运行时 Shell Integration 注入命令"
                        );
                        shell_integration_injected_at = Some(Instant::now());
                        shell_integration_timeout = Some(Box::pin(tokio::time::sleep(
                            SHELL_INTEGRATION_RUNTIME_TIMEOUT,
                        )));
                        (data, ShellIntegrationReady::None)
                    }
                    FilteredShellOutput::Forward { data, ready } => (data, ready),
                };
                if was_injecting && !shell_integration.is_injecting() {
                    shell_integration_timeout.take();
                }
                match integration_ready {
                    ShellIntegrationReady::Integrated => {
                        if let Some(started_at) = shell_integration_injected_at.take() {
                            tracing::debug!(
                                target: "terminal.ssh.setup",
                                connection_id,
                                elapsed_ms = started_at.elapsed().as_millis() as u64,
                                total_ms = setup_started_at.elapsed().as_millis() as u64,
                                "运行时 Shell Integration 已就绪"
                            );
                        }
                        shell_ready = true;
                        shell_integration_handshake.take();
                    }
                    ShellIntegrationReady::Failed => {
                        if let Some(started_at) = shell_integration_injected_at.take() {
                            tracing::warn!(
                                target: "terminal.ssh.setup",
                                connection_id,
                                elapsed_ms = started_at.elapsed().as_millis() as u64,
                                "运行时 Shell Integration 注入命令执行失败，立即降级为裸终端"
                            );
                        }
                        shell_ready = true;
                        shell_integration_handshake.take();
                    }
                    ShellIntegrationReady::Plain => {
                        shell_ready = true;
                        shell_integration_handshake.take();
                    }
                    ShellIntegrationReady::None => {}
                }
                if data.is_empty() {
                    continue;
                }
                // 解析所有 OSC 事件
                let osc_events = osc_parser.push(&data);
                let effects = encode_exec_effects(
                    terminal_encoding,
                    exec_supervisor.on_terminal_chunk(&data, &osc_events),
                );
                tracing::trace!(
                    readiness = ?exec_supervisor.readiness(),
                    "SSH terminal exec readiness updated"
                );
                if let Err(error) =
                    apply_exec_effects(effects, &mut channel, &task_command_tx, &mut exec_results)
                        .await
                {
                    disconnect_error =
                        Some(error.context("failed to apply SSH terminal output effects"));
                    break 'actor;
                }
                for osc_event in &osc_events {
                    match osc_event {
                        OscEvent::WorkingDirChanged(reported) => {
                            let _ =
                                event_tx.send(TerminalEvent::WorkingDirChanged(reported.clone()));
                        }
                        OscEvent::PromptStart => {
                            let _ = event_tx.send(TerminalEvent::PromptStart);
                        }
                        OscEvent::InputStart => {
                            let _ = event_tx.send(TerminalEvent::InputStart);
                            // 133;B: prompt 已渲染。运行时注入会在 ready marker
                            // 时更早放行输入，这里仍负责 legacy 检测与 init_commands。
                            shell_integration.on_input_start();
                            // 已经可以输入，握手看门狗没必要留着了。
                            shell_integration_handshake.take();
                            if !shell_ready {
                                shell_ready = true;
                            }
                        }
                        OscEvent::CommandStart => {
                            let _ = event_tx.send(TerminalEvent::CommandStart);
                        }
                        OscEvent::CommandFinished { exit_code } => {
                            // 133;D: 命令执行完毕
                            let _ = event_tx.send(TerminalEvent::CommandFinished {
                                exit_code: *exit_code,
                            });
                        }
                        OscEvent::CommandRecorded(command) => {
                            let _ = event_tx.send(TerminalEvent::CommandRecorded(command.clone()));
                        }
                        OscEvent::NavopTty(tty) => {
                            let _ = event_tx.send(TerminalEvent::NavopTty(tty.clone()));
                        }
                        OscEvent::Notification(notification) => {
                            let _ =
                                event_tx.send(TerminalEvent::Notification(notification.clone()));
                        }
                    }
                }

                if shell_integration.should_inject(
                    &data,
                    login_expect.is_complete(),
                    expect_responded,
                ) {
                    let bootstrap = send_shell_integration_bootstrap(
                        &mut channel,
                        &mut shell_integration,
                        ShellIntegrationBootstrap {
                            injected_at: &mut shell_integration_injected_at,
                            timeout: &mut shell_integration_timeout,
                        },
                    )
                    .await;
                    if let Err(error) = bootstrap {
                        disconnect_error = Some(error);
                        break 'actor;
                    }
                }

                // 自动登录完成且本轮没有刚发送应答时，再发送 init_commands。
                // 避免用户名/密码应答和初始化命令落在同一轮输出中，被设备误当成登录输入。
                if shell_ready && login_expect.is_complete() && !expect_responded && !init_sent {
                    init_sent = true;
                    if let Some(ref commands) = pending_init {
                        let inter_command_delay = (!shell_integration.is_integrated())
                            .then_some(PLAIN_INIT_COMMAND_DELAY);
                        if let Err(error) = send_init_commands(
                            &mut channel,
                            terminal_encoding,
                            commands,
                            inter_command_delay,
                            &mut exec_supervisor,
                            &task_command_tx,
                            &mut exec_results,
                        )
                        .await
                        {
                            disconnect_error = Some(error);
                            break 'actor;
                        }
                    }
                }

                pending_ingress = Some(parser_ingress.pending(data));
            }

            if !graceful_ingress_close {
                parser_ingress.abort();
            } else {
                let mut trailing = output_decoder.decode(&zmodem_detector.flush_pending());
                append_terminal_data(&mut trailing, output_decoder.finish());
                if !trailing.is_empty() {
                    let mut trailing_ingress = parser_ingress.pending(trailing);
                    if let Err(error) = trailing_ingress.wait().await {
                        tracing::warn!(
                            target: "terminal.ssh.runtime",
                            error = %error,
                            error_debug = ?error,
                            "SSH terminal ingress rejected decoder trailing bytes"
                        );
                        if disconnect_error.is_none() {
                            disconnect_error = Some(anyhow::Error::new(error).context(
                                "SSH terminal parser ingress rejected decoder trailing bytes",
                            ));
                        }
                        parser_ingress.abort();
                    }
                }
            }
            // The pending future owns a sender clone. It must be dropped before
            // waiting for the parser worker, otherwise a graceful worker drain
            // can wait forever for the queue to close.
            drop(pending_ingress.take());
            if let Err(error) = parser_ingress.finish().await {
                tracing::warn!(
                    target: "terminal.ssh.runtime",
                    error = %error,
                    error_debug = ?error,
                    "SSH terminal parser worker failed"
                );
                if disconnect_error.is_none() {
                    disconnect_error = Some(
                        anyhow::Error::new(error).context("SSH terminal parser worker failed"),
                    );
                }
            }

            let effects = encode_exec_effects(terminal_encoding, exec_supervisor.disconnect());
            let _ = apply_exec_effects(effects, &mut channel, &task_command_tx, &mut exec_results)
                .await;

            if !shutdown && session_manager.invalidate_client(&transport_client).await {
                task_metrics.record_ssh_invalidation();
            }
            let disconnect_detail = disconnect_error.as_ref().map(|error| format!("{error:#}"));
            if let (Some(error), Some(detail)) =
                (disconnect_error.as_ref(), disconnect_detail.as_ref())
            {
                tracing::error!(
                    target: "terminal.ssh.runtime",
                    error = %detail,
                    error_debug = ?error,
                    "SSH terminal runtime failed"
                );
            }
            if let Some(tx) = on_disconnect {
                let _ = tx.send(disconnect_detail);
            }
        });

        Ok(Self {
            prompt_status,
            command_tx,
            exec_ids,
            performance_metrics,
            transfer_cancellation,
            x11_status,
            history_client,
        })
    }

    /// 获取一个 interactive channel，封装了"channel open 失败时失效当前 transport
    /// generation，退避后以单个裸交互 channel 重连"的有界重试逻辑。
    /// 探测结果为 None 时，连接按单通道使用，不再额外打开远端历史通道。
    async fn establish_channel(
        session_manager: &Arc<SshSessionManager>,
        pty_config: &PtyConfig,
        connection_id: Option<i64>,
        disable_shell_integration: bool,
    ) -> anyhow::Result<(
        Arc<tokio::sync::Mutex<ssh::RusshClient>>,
        ssh::RusshChannel,
        Option<bool>,
        Option<ssh::X11ForwardingStatus>,
    )> {
        Self::establish_channel_with_manager(
            session_manager.as_ref(),
            pty_config,
            connection_id,
            disable_shell_integration,
        )
        .await
    }

    async fn establish_channel_with_manager<M: SshSessionAccess>(
        session_manager: &M,
        pty_config: &PtyConfig,
        connection_id: Option<i64>,
        disable_shell_integration: bool,
    ) -> anyhow::Result<(
        Arc<tokio::sync::Mutex<M::Client>>,
        <M::Client as SshClient>::Channel,
        Option<bool>,
        Option<ssh::X11ForwardingStatus>,
    )> {
        let mut attempt = 0usize;
        let mut plain_channel_only = disable_shell_integration;
        loop {
            let client = session_manager.client().await?;

            let result = {
                let mut guard = client.lock().await;
                Self::prepare_ssh_channel(
                    &mut *guard,
                    pty_config,
                    connection_id,
                    plain_channel_only,
                )
                .await
            };

            match result {
                Ok((channel, probe_support, x11_status)) => {
                    return Ok((client, channel, probe_support, x11_status));
                }
                Err(err)
                    if attempt < DEGRADED_RECONNECT_BACKOFFS.len()
                        && (is_channel_open_failure(&err)
                            || is_transport_disconnect_failure(&err)) =>
                {
                    let invalidated = session_manager.invalidate_client(&client).await;
                    let backoff = DEGRADED_RECONNECT_BACKOFFS[attempt];
                    attempt += 1;
                    plain_channel_only = true;
                    tracing::warn!(
                        target: "terminal.ssh.connect",
                        attempt,
                        invalidated,
                        backoff = ?backoff,
                        error = %err,
                        "SSH session channel 建立失败，退避后以单个裸交互 channel 重连（跳过 shell integration 探测）"
                    );
                    // 设备侧旧会话可能还没回收：等一小段再重连，否则重连会被同一原因
                    // 再掐一次，最终把错误抛给用户（Issue #183 的残留场景）。
                    tokio::time::sleep(backoff).await;
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn prepare_ssh_channel<C: SshClient>(
        client: &mut C,
        pty_config: &PtyConfig,
        connection_id: Option<i64>,
        plain_channel_only: bool,
    ) -> anyhow::Result<(C::Channel, Option<bool>, Option<ssh::X11ForwardingStatus>)> {
        let mut channel = client.open_channel().await?;
        channel.request_pty(pty_config).await?;
        let x11_status = Self::maybe_request_x11_forwarding(client, &mut channel).await;
        Self::maybe_request_agent_forwarding(client, &mut channel).await;
        if plain_channel_only {
            channel.request_shell().await?;
            return Ok((channel, None, x11_status));
        }
        // 先执行非交互 exec 可能导致 OpenSSH 清空 PAM 登录消息。
        // 等服务端确认交互式 Shell 已启动后，再打开探测通道。
        if !channel.request_shell_with_reply().await? {
            return Ok((channel, None, x11_status));
        }

        let result =
            Self::probe_shell_integration_support(client, SHELL_INTEGRATION_PROBE_TIMEOUT).await;
        if !client.is_connected() {
            anyhow::bail!("SSH transport disconnected during shell integration probe");
        }
        let probe_support = match result {
            Ok(supported) => Some(supported),
            Err(error) if is_transport_disconnect_failure(&error) => return Err(error),
            Err(error) => {
                // MaxSessions=1 的服务端可能拒绝探测通道，已建立的交互通道仍可使用。
                tracing::warn!(
                    target: "terminal.ssh.setup",
                    connection_id,
                    error = %format!("{error:#}"),
                    "shell integration 探测失败，继续使用裸终端"
                );
                None
            }
        };
        Ok((channel, probe_support, x11_status))
    }

    async fn probe_shell_integration_support<C: SshClient>(
        client: &mut C,
        timeout: Duration,
    ) -> anyhow::Result<bool> {
        // 受限设备可能对第二个 channel 的 open 请求既不接受也不拒绝。
        // open / exec / close 都必须有界，不能只限制 exec 后的输出等待。
        let mut probe_channel = tokio::time::timeout(timeout, client.open_channel())
            .await
            .context("timed out opening the SSH shell integration probe channel")??;
        let result = tokio::time::timeout(
            timeout,
            Self::run_shell_integration_probe(&mut probe_channel),
        )
        .await;
        let _ = tokio::time::timeout(timeout, probe_channel.close()).await;
        result.context("timed out waiting for the SSH shell integration probe")?
    }

    async fn uninstall_shell_integration_for_client<C: SshClient>(
        client: &mut C,
    ) -> anyhow::Result<()> {
        let mut channel = client.open_channel().await?;
        let result = tokio::time::timeout(
            SHELL_INTEGRATION_UNINSTALL_TIMEOUT,
            Self::run_shell_integration_uninstall(&mut channel),
        )
        .await;
        let _ = channel.close().await;

        match result {
            Ok(result) => result,
            Err(_) => anyhow::bail!(
                "shell integration uninstall timed out after {}s",
                SHELL_INTEGRATION_UNINSTALL_TIMEOUT.as_secs()
            ),
        }
    }

    async fn run_shell_integration_uninstall(channel: &mut dyn SshChannel) -> anyhow::Result<()> {
        const SUCCESS_MARKER: &str = "__ONETCLI_UNINSTALL_OK__";
        const HOME_MARKER: &str = "__ONETCLI_UNINSTALL_HOME__=";
        let uninstall_script =
            build_shell_integration_uninstall_script(SUCCESS_MARKER, HOME_MARKER);
        let cmd = format!("sh -c {}", shell_single_quote(&uninstall_script));

        channel.exec(&cmd).await?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        loop {
            match channel.recv().await {
                Some(ChannelEvent::Data(data)) => stdout.extend(data),
                Some(ChannelEvent::ExtendedData { data, .. }) => stderr.extend(data),
                Some(ChannelEvent::ExitStatus(code)) => {
                    let context = format_setup_failure_context(&uninstall_script, &stdout, &stderr);
                    anyhow::ensure!(
                        code == 0,
                        "shell integration uninstall failed with exit code {code}: {context}",
                    );
                }
                Some(ChannelEvent::Eof) | Some(ChannelEvent::Close) | None => {
                    let output = String::from_utf8_lossy(&stdout);
                    let context = format_setup_failure_context(&uninstall_script, &stdout, &stderr);
                    anyhow::ensure!(
                        output.contains(SUCCESS_MARKER),
                        "shell integration uninstall ended before confirming completion: {context}",
                    );
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// 只读探测登录 shell：bash/zsh 才支持运行时注入，其余（ash/fish/受限 CLI）直接跳过。
    /// 完整排空探测 channel（包括对端 Close），避免急切关闭与后续交互 channel 竞争复用。
    async fn run_shell_integration_probe(channel: &mut dyn SshChannel) -> anyhow::Result<bool> {
        const SUPPORTED_MARKER: &str = "__ONETCLI_SHELL_SUPPORTED__=1";
        let cmd = "case \"${SHELL:-}\" in *bash*|*zsh*) printf '%s\\n' '__ONETCLI_SHELL_SUPPORTED__=1';; esac";
        channel.exec(cmd).await?;

        let mut output = String::new();
        loop {
            match channel.recv().await {
                Some(ChannelEvent::Data(data)) => {
                    if output.len() < 256 {
                        output.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                Some(ChannelEvent::Eof) | Some(ChannelEvent::Close) | None => {
                    return Ok(output.contains(SUPPORTED_MARKER));
                }
                _ => {}
            }
        }
    }

    /// 连接启用了 X11 转发时在 pty 之后、shell 之前发送 x11-req。
    /// 服务端拒绝只降级当前会话，并把检查项暴露给会话信息面板。
    async fn maybe_request_x11_forwarding<C: SshClient>(
        client: &C,
        channel: &mut C::Channel,
    ) -> Option<ssh::X11ForwardingStatus> {
        let Some(proxy) = client.x11_forwarding() else {
            return client.x11_status();
        };
        let request = proxy.issue_request(false);
        match channel.request_x11_forwarding(&request).await {
            Ok(()) => client.x11_status(),
            Err(error) => {
                let remote_rejected = error.downcast_ref::<ssh::X11RequestRejected>().is_some();
                proxy.retract_request(&request);
                let status = x11_request_error_status(&error);
                if remote_rejected {
                    tracing::warn!(
                        target: "terminal.ssh.x11",
                        error = %error,
                        "服务端拒绝 X11 转发请求，本会话停用 X11 转发"
                    );
                } else {
                    tracing::warn!(
                        target: "terminal.ssh.x11",
                        error = %error,
                        "X11 转发请求发送或等待响应失败，本会话停用 X11 转发"
                    );
                }
                Some(status)
            }
        }
    }

    /// 连接启用了 ForwardAgent 时在 pty 之后、shell 之前发送 auth-agent-req。
    /// 本地发送失败只告警，不影响终端使用。
    async fn maybe_request_agent_forwarding<C: SshClient>(client: &C, channel: &mut C::Channel) {
        if !client.forward_agent() {
            return;
        }
        if let Err(error) = channel.request_agent_forwarding().await {
            tracing::warn!(
                target: "terminal.ssh.agent",
                error = %error,
                "ForwardAgent 请求发送失败，本会话停用 agent 转发"
            );
        }
    }
}

fn x11_request_error_status(error: &anyhow::Error) -> ssh::X11ForwardingStatus {
    if error.downcast_ref::<ssh::X11RequestRejected>().is_some() {
        return x11_rejection_status(error);
    }
    let reason = format!(
        "X11 转发请求未完成（本地发送失败、等待响应超时或通道提前关闭）：{error:#}。\
         这不是远端 CHANNEL_FAILURE；请检查连接后重试。"
    );
    ssh::X11ForwardingStatus::Disabled { reason }
}

fn x11_rejection_status(error: &anyhow::Error) -> ssh::X11ForwardingStatus {
    let reason = format!(
        "远端拒绝了 x11-req：{error:#}。请检查 sshd_config 的 X11Forwarding yes、\
         X11DisplayOffset 与 xauth；本应用使用 trusted (-Y)，不要用不支持 SECURITY 扩展的 ssh -X 代替。"
    );
    ssh::X11ForwardingStatus::Disabled { reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc::parse_osc_payload;
    use crate::{TerminalControlReadiness, TerminalExecCompletion};
    use anyhow::{Result, anyhow};
    use async_trait::async_trait;
    use ssh::SshConnectConfig;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};
    use tokio::time::sleep;
    use tokio_util::sync::CancellationToken;

    fn backend_with_x11_status(x11_status: Option<ssh::X11ForwardingStatus>) -> SshBackend {
        let (command_tx, _command_rx) = unbounded_channel();
        SshBackend {
            prompt_status: Default::default(),
            command_tx,
            exec_ids: Arc::new(AtomicU64::new(1)),
            performance_metrics: Arc::new(TerminalPerformanceMetrics::enabled()),
            transfer_cancellation: ActiveTransferCancellation::default(),
            x11_status,
            history_client: None,
        }
    }

    #[test]
    fn x11_rejection_status_contains_remote_and_trusted_checks() {
        let status = x11_rejection_status(&anyhow!("administratively prohibited"));
        let ssh::X11ForwardingStatus::Disabled { reason } = status else {
            panic!("x11-req 拒绝必须进入可见停用状态");
        };
        assert!(reason.contains("X11Forwarding yes"));
        assert!(reason.contains("trusted"));
        assert!(reason.contains("administratively prohibited"));
    }

    #[tokio::test]
    async fn x11_rejection_is_scoped_to_the_requesting_session() {
        let (mut channel, state) = MockChannel::new([], false);
        state.lock().unwrap().x11_remote_rejection = true;
        let proxy = ssh::X11Proxy::for_endpoint(
            ssh::ServerEndpoint::Inet {
                host: "127.0.0.1".to_string(),
                port: 6137,
            },
            ssh::MagicCookie::generate(),
        );
        let ready = ssh::X11ForwardingStatus::External {
            server: "test X server".to_string(),
        };
        let client = MockClient {
            x11_proxy: Some(proxy),
            x11_status: Some(ready.clone()),
            ..MockClient::new([])
        };

        let status = SshBackend::maybe_request_x11_forwarding(&client, &mut channel)
            .await
            .expect("拒绝原因必须返回给当前会话");
        let ssh::X11ForwardingStatus::Disabled { reason } = status else {
            panic!("x11-req 拒绝必须停用当前会话的 X11 状态");
        };
        assert!(reason.contains("x11-req"));
        assert_eq!(client.x11_status(), Some(ready));
    }

    #[tokio::test]
    async fn x11_transport_error_is_not_reported_as_remote_rejection() {
        let (mut channel, state) = MockChannel::new([], false);
        state.lock().unwrap().x11_error = Some("local send failed".to_string());
        let proxy = ssh::X11Proxy::for_endpoint(
            ssh::ServerEndpoint::Inet {
                host: "127.0.0.1".to_string(),
                port: 6137,
            },
            ssh::MagicCookie::generate(),
        );
        let ready = ssh::X11ForwardingStatus::External {
            server: "test X server".to_string(),
        };
        let client = MockClient {
            x11_proxy: Some(proxy),
            x11_status: Some(ready.clone()),
            ..MockClient::new([])
        };

        let status = SshBackend::maybe_request_x11_forwarding(&client, &mut channel)
            .await
            .expect("本地错误必须返回给当前会话");
        let ssh::X11ForwardingStatus::Disabled { reason } = status else {
            panic!("X11 请求失败必须进入可见停用状态");
        };
        assert!(reason.contains("local send failed"));
        assert!(!reason.contains("远端拒绝"));
        assert!(!reason.contains("sshd_config"));
        assert_eq!(client.x11_status(), Some(ready));
    }

    #[tokio::test]
    async fn successful_request_uses_transport_resolved_x11_status() {
        let (mut channel, _) = MockChannel::new([], false);
        let proxy = ssh::X11Proxy::for_endpoint(
            ssh::ServerEndpoint::Inet {
                host: "127.0.0.1".to_string(),
                port: 6137,
            },
            ssh::MagicCookie::generate(),
        );
        let ready = ssh::X11ForwardingStatus::External {
            server: "test X server".to_string(),
        };
        let client = MockClient {
            x11_proxy: Some(proxy),
            x11_status: Some(ready.clone()),
            ..MockClient::new([])
        };

        let status = SshBackend::maybe_request_x11_forwarding(&client, &mut channel).await;

        assert_eq!(status, Some(ready));
    }

    #[tokio::test]
    async fn shared_client_x11_results_are_isolated_per_backend() {
        let (mut rejected_channel, rejected_state) = MockChannel::new([], false);
        rejected_state.lock().unwrap().x11_remote_rejection = true;
        let (mut accepted_channel, _) = MockChannel::new([], false);
        let ready = ssh::X11ForwardingStatus::External {
            server: "shared X server".to_string(),
        };
        let client = MockClient {
            x11_proxy: Some(ssh::X11Proxy::for_endpoint(
                ssh::ServerEndpoint::Inet {
                    host: "127.0.0.1".to_string(),
                    port: 6137,
                },
                ssh::MagicCookie::generate(),
            )),
            x11_status: Some(ready.clone()),
            ..MockClient::new([])
        };

        let rejected = SshBackend::maybe_request_x11_forwarding(&client, &mut rejected_channel)
            .await
            .expect("tab A 必须保留自己的拒绝状态");
        let accepted = SshBackend::maybe_request_x11_forwarding(&client, &mut accepted_channel)
            .await
            .expect("tab B 必须保留自己的成功状态");
        let backend_a = backend_with_x11_status(Some(rejected));
        let backend_b = backend_with_x11_status(Some(accepted));

        assert!(matches!(
            TerminalBackend::x11_status(&backend_a),
            Some(ssh::X11ForwardingStatus::Disabled { .. })
        ));
        assert_eq!(TerminalBackend::x11_status(&backend_b), Some(ready.clone()));
        assert_eq!(
            client.x11_status(),
            Some(ready),
            "任一页签的请求结果都不能改写共享 transport 的已解析状态"
        );
    }

    #[tokio::test]
    async fn zmodem_probe_flush_arms_only_for_plain_asterisk_prefixes() {
        let mut detector = ZmodemDetector::default();
        let mut pending_flush = None;

        let routed = detector.push(b"*");
        assert!(routed.terminal.is_empty());
        sync_zmodem_probe_flush(&detector, &mut pending_flush);
        assert!(pending_flush.is_some());
        assert!(should_poll_zmodem_probe_flush(&pending_flush, false));
        assert!(!should_poll_zmodem_probe_flush(&pending_flush, true));

        let routed = detector.push(b"\x18A");
        assert!(routed.terminal.is_empty());
        assert!(routed.transfer.is_none());
        sync_zmodem_probe_flush(&detector, &mut pending_flush);
        assert!(pending_flush.is_none());
        assert!(detector.flush_plain_asterisk_prefix().is_empty());
    }

    #[tokio::test]
    async fn active_zmodem_transfer_keeps_actor_shutdown_responsive() {
        let (mut channel, state) =
            MockChannel::new_with_delay([], false, Some(Duration::from_secs(30)));
        let (event_tx, _event_rx) = unbounded_channel();
        let responder = ZmodemResponder::new(event_tx);
        let cancellation = CancellationToken::new();
        let (command_tx, mut command_rx) = unbounded_channel();
        let (_terminal_response_tx, mut terminal_response_rx) = unbounded_channel();
        let mut deferred_inputs = VecDeque::new();

        command_tx
            .send(SshCommand::Write {
                source: TerminalInputSource::User,
                data: b"defer-until-transfer-finishes".to_vec(),
            })
            .unwrap();
        command_tx.send(SshCommand::Shutdown).unwrap();

        let transfer = tokio::time::timeout(
            Duration::from_millis(250),
            run_zmodem_transfer_while_servicing_actor(
                &mut channel,
                DetectedZmodem {
                    direction: crate::zmodem::ZmodemDirection::Upload,
                    wire: Vec::new(),
                },
                &responder,
                &cancellation,
                &mut command_rx,
                &mut terminal_response_rx,
                &mut deferred_inputs,
            ),
        )
        .await
        .expect("shutdown should cancel an active transfer without waiting for channel input");

        assert!(transfer.shutdown_requested);
        assert!(transfer.result.is_err());
        assert!(cancellation.is_cancelled());
        assert!(matches!(
            deferred_inputs.pop_front(),
            Some(DeferredSshActorInput::Command(SshCommand::Write {
                source: TerminalInputSource::User,
                data,
            })) if data == b"defer-until-transfer-finishes"
        ));
        assert!(deferred_inputs.is_empty());
        assert!(
            state
                .lock()
                .unwrap()
                .ops
                .iter()
                .any(|op| matches!(op, ChannelOp::SendData(data) if data.as_slice() == crate::zmodem::ZCAN)),
            "cancelled transfer should still notify the remote rz/sz process with ZCAN"
        );
    }

    #[tokio::test]
    async fn cancelled_exec_is_removed_from_zmodem_deferred_inputs() {
        let mut deferred_inputs = VecDeque::new();
        let (result_tx, result_rx) = oneshot::channel();
        defer_zmodem_actor_command(
            &mut deferred_inputs,
            SshCommand::StartExec {
                id: 42,
                request: request("must-not-run"),
                result: result_tx,
            },
        );

        defer_zmodem_actor_command(&mut deferred_inputs, SshCommand::CancelExec { id: 42 });

        assert!(deferred_inputs.is_empty());
        assert_eq!(
            Err(TerminalExecError::CancelledBeforeSubmit),
            result_rx.await.expect("deferred result")
        );
    }

    #[test]
    fn ssh_backend_records_direct_and_handle_input_without_double_counting() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let metrics = Arc::new(TerminalPerformanceMetrics::enabled());
        let backend = SshBackend {
            prompt_status: Default::default(),
            command_tx,
            exec_ids: Arc::new(AtomicU64::new(1)),
            performance_metrics: metrics.clone(),
            transfer_cancellation: ActiveTransferCancellation::default(),
            x11_status: None,
            history_client: None,
        };

        TerminalBackend::write(&backend, b"direct".to_vec());
        TerminalBackend::input_handle(&backend)
            .expect("SSH input handle")
            .write(b"handle".to_vec());

        assert!(matches!(
            command_rx.try_recv(),
            Ok(SshCommand::Write {
                source: TerminalInputSource::User,
                data,
            }) if data == b"direct"
        ));
        assert!(matches!(
            command_rx.try_recv(),
            Ok(SshCommand::Write {
                source: TerminalInputSource::ExternalInput,
                data,
            }) if data == b"handle"
        ));
        assert!(command_rx.try_recv().is_err());
        assert_eq!(
            (b"direct".len() + b"handle".len()) as u64,
            metrics.snapshot().user_input_bytes
        );
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum ChannelOp {
        Exec,
        SetEnv(String, String),
        SendData(Vec<u8>),
        RequestPty,
        RequestShell,
        Close,
    }

    #[derive(Default)]
    struct MockChannelState {
        ops: Vec<ChannelOp>,
        events: VecDeque<ChannelEvent>,
        exec_consumes_session: bool,
        recv_delay: Option<Duration>,
        send_data_error: bool,
        x11_error: Option<String>,
        x11_remote_rejection: bool,
    }

    struct MockChannel {
        state: Arc<Mutex<MockChannelState>>,
    }

    impl MockChannel {
        fn new(
            events: impl IntoIterator<Item = ChannelEvent>,
            exec_consumes_session: bool,
        ) -> (Self, Arc<Mutex<MockChannelState>>) {
            Self::new_with_delay(events, exec_consumes_session, None)
        }

        fn new_with_delay(
            events: impl IntoIterator<Item = ChannelEvent>,
            exec_consumes_session: bool,
            recv_delay: Option<Duration>,
        ) -> (Self, Arc<Mutex<MockChannelState>>) {
            let state = Arc::new(Mutex::new(MockChannelState {
                ops: Vec::new(),
                events: events.into_iter().collect(),
                exec_consumes_session,
                recv_delay,
                send_data_error: false,
                x11_error: None,
                x11_remote_rejection: false,
            }));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    #[async_trait]
    impl SshChannel for MockChannel {
        async fn request_pty(&mut self, _config: &PtyConfig) -> Result<()> {
            let mut state = self.state.lock().expect("mock channel state should lock");
            state.ops.push(ChannelOp::RequestPty);
            if state.exec_consumes_session {
                return Err(anyhow!("cannot request pty after exec on the same session"));
            }
            Ok(())
        }

        async fn exec(&mut self, _command: &str) -> Result<()> {
            let mut state = self.state.lock().expect("mock channel state should lock");
            state.ops.push(ChannelOp::Exec);
            Ok(())
        }

        async fn request_shell(&mut self) -> Result<()> {
            let mut state = self.state.lock().expect("mock channel state should lock");
            state.ops.push(ChannelOp::RequestShell);
            if state.exec_consumes_session {
                return Err(anyhow!(
                    "cannot request shell after exec on the same session"
                ));
            }
            Ok(())
        }

        async fn request_shell_with_reply(&mut self) -> Result<bool> {
            self.request_shell().await?;
            Ok(true)
        }

        async fn set_env(&mut self, _name: &str, _value: &str) -> Result<()> {
            self.state
                .lock()
                .expect("mock channel state should lock")
                .ops
                .push(ChannelOp::SetEnv(_name.to_string(), _value.to_string()));
            Ok(())
        }

        async fn send_data(&mut self, data: &[u8]) -> Result<()> {
            let mut state = self.state.lock().expect("mock channel state should lock");
            state.ops.push(ChannelOp::SendData(data.to_vec()));
            if state.send_data_error {
                Err(anyhow!("mock send failure"))
            } else {
                Ok(())
            }
        }

        async fn request_x11_forwarding(&mut self, _request: &ssh::ForwardRequest) -> Result<()> {
            let state = self.state.lock().expect("mock channel state should lock");
            if state.x11_remote_rejection {
                return Err(anyhow::Error::new(ssh::X11RequestRejected));
            }
            match state.x11_error.clone() {
                Some(error) => Err(anyhow!(error)),
                None => Ok(()),
            }
        }

        async fn resize_pty(&mut self, _width: u32, _height: u32) -> Result<()> {
            Ok(())
        }

        async fn recv(&mut self) -> Option<ChannelEvent> {
            let delay = {
                self.state
                    .lock()
                    .expect("mock channel state should lock")
                    .recv_delay
            };
            if let Some(delay) = delay {
                sleep(delay).await;
            }
            self.state
                .lock()
                .expect("mock channel state should lock")
                .events
                .pop_front()
        }

        async fn eof(&mut self) -> Result<()> {
            Ok(())
        }

        async fn close(&mut self) -> Result<()> {
            self.state
                .lock()
                .expect("mock channel state should lock")
                .ops
                .push(ChannelOp::Close);
            Ok(())
        }
    }

    struct MockClient {
        channels: VecDeque<MockChannel>,
        open_error: Option<&'static str>,
        disconnect_on_open_error: bool,
        hang_on_empty_channels: bool,
        connected: bool,
        x11_proxy: Option<ssh::X11Proxy>,
        x11_status: Option<ssh::X11ForwardingStatus>,
    }

    impl MockClient {
        fn new(channels: impl IntoIterator<Item = MockChannel>) -> Self {
            Self {
                channels: channels.into_iter().collect(),
                open_error: None,
                disconnect_on_open_error: false,
                hang_on_empty_channels: false,
                connected: true,
                x11_proxy: None,
                x11_status: None,
            }
        }

        fn new_with_open_error(
            channels: impl IntoIterator<Item = MockChannel>,
            open_error: &'static str,
        ) -> Self {
            Self {
                channels: channels.into_iter().collect(),
                open_error: Some(open_error),
                disconnect_on_open_error: false,
                hang_on_empty_channels: false,
                connected: true,
                x11_proxy: None,
                x11_status: None,
            }
        }

        /// 模拟受限设备（如华为 USG 防火墙）：通道 open 被拒时直接回
        /// SSH_MSG_DISCONNECT，把整个传输层一起掐断。
        fn new_disconnected_on_open_error(
            channels: impl IntoIterator<Item = MockChannel>,
            open_error: &'static str,
        ) -> Self {
            Self {
                channels: channels.into_iter().collect(),
                open_error: Some(open_error),
                disconnect_on_open_error: true,
                hang_on_empty_channels: false,
                connected: true,
                x11_proxy: None,
                x11_status: None,
            }
        }
    }

    #[async_trait]
    impl SshClient for MockClient {
        type Channel = MockChannel;

        async fn connect(_config: SshConnectConfig) -> Result<Self>
        where
            Self: Sized,
        {
            unreachable!("mock client connect is not used in this test")
        }

        async fn open_channel(&mut self) -> Result<Self::Channel> {
            if let Some(channel) = self.channels.pop_front() {
                return Ok(channel);
            }
            if self.hang_on_empty_channels {
                std::future::pending::<()>().await;
            }
            if let Some(error) = self.open_error.take() {
                if self.disconnect_on_open_error {
                    self.connected = false;
                }
                return Err(anyhow!(error));
            }
            Err(anyhow!("no more mock channels"))
        }

        async fn disconnect(&mut self) -> Result<()> {
            Ok(())
        }

        fn is_connected(&self) -> bool {
            self.connected
        }

        fn x11_forwarding(&self) -> Option<&ssh::X11Proxy> {
            self.x11_proxy.as_ref()
        }

        fn x11_status(&self) -> Option<ssh::X11ForwardingStatus> {
            self.x11_status.clone()
        }
    }

    struct MockSessionManager {
        clients: tokio::sync::Mutex<VecDeque<Arc<tokio::sync::Mutex<MockClient>>>>,
        invalidations: AtomicU64,
    }

    impl MockSessionManager {
        fn new(clients: impl IntoIterator<Item = MockClient>) -> Self {
            Self {
                clients: tokio::sync::Mutex::new(
                    clients
                        .into_iter()
                        .map(|client| Arc::new(tokio::sync::Mutex::new(client)))
                        .collect(),
                ),
                invalidations: AtomicU64::new(0),
            }
        }

        fn invalidation_count(&self) -> u64 {
            self.invalidations.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl SshSessionAccess for MockSessionManager {
        type Client = MockClient;

        async fn client(&self) -> Result<Arc<tokio::sync::Mutex<Self::Client>>> {
            self.clients
                .lock()
                .await
                .pop_front()
                .ok_or_else(|| anyhow!("no more mock clients"))
        }

        async fn invalidate_client(&self, _client: &Arc<tokio::sync::Mutex<Self::Client>>) -> bool {
            self.invalidations
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    fn recorded_ops(state: &Arc<Mutex<MockChannelState>>) -> Vec<ChannelOp> {
        state
            .lock()
            .expect("mock channel state should lock")
            .ops
            .clone()
    }

    #[tokio::test]
    async fn send_terminal_data_preserves_channel_error_without_logging_payload() {
        let (mut channel, state) = MockChannel::new([], false);
        state
            .lock()
            .expect("mock channel state should lock")
            .send_data_error = true;

        let error = send_terminal_data(&mut channel, b"secret terminal input")
            .await
            .expect_err("SSH channel send failure should be returned");
        let message = format!("{error:#}");

        assert!(
            message.contains("SSH channel data send failed"),
            "错误链应包含发送操作上下文，实际: {message}"
        );
        assert!(
            message.contains("mock send failure"),
            "错误链应保留底层 channel 错误，实际: {message}"
        );
        assert!(
            !message.contains("secret terminal input"),
            "错误消息不能包含终端输入内容，实际: {message}"
        );
    }

    #[test]
    fn pending_terminal_input_splits_large_paste_without_reordering_bytes() {
        let data = (0..SSH_TERMINAL_INPUT_CHUNK_BYTES * 3 + 17)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let mut pending = PendingTerminalInput::default();

        pending.push(TerminalInputSource::User, data.clone());

        let mut restored = Vec::new();
        let mut chunk_sizes = Vec::new();
        while let Some((source, chunk)) = pending.pop() {
            assert_eq!(TerminalInputSource::User, source);
            chunk_sizes.push(chunk.len());
            restored.extend(chunk);
        }
        assert_eq!(data, restored);
        assert_eq!(
            vec![
                SSH_TERMINAL_INPUT_CHUNK_BYTES,
                SSH_TERMINAL_INPUT_CHUNK_BYTES,
                SSH_TERMINAL_INPUT_CHUNK_BYTES,
                17,
            ],
            chunk_sizes
        );
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn ssh_input_recording_captures_only_successfully_sent_user_bytes() {
        let recording = crate::recording::test_support::TestRecording::start(
            crate::recording::RecordingBackend::Ssh,
            true,
        );
        let tap = recording.tap();
        let (mut channel, state) = MockChannel::new([], false);

        let user = encode_terminal_input(
            crate::encoding::TerminalEncoding::EucJp,
            TerminalInputSource::User,
            "あ".as_bytes(),
        );
        send_terminal_data(&mut channel, user.as_ref())
            .await
            .unwrap();
        record_terminal_input(TerminalInputSource::User, user.as_ref(), Some(&tap));
        let external = encode_terminal_input(
            crate::encoding::TerminalEncoding::EucJp,
            TerminalInputSource::ExternalInput,
            "い".as_bytes(),
        );
        send_terminal_data(&mut channel, external.as_ref())
            .await
            .unwrap();
        record_terminal_input(
            TerminalInputSource::ExternalInput,
            external.as_ref(),
            Some(&tap),
        );
        state
            .lock()
            .expect("mock channel state should lock")
            .send_data_error = true;
        assert!(
            send_terminal_data(&mut channel, b"failed input")
                .await
                .is_err()
        );

        drop(tap);
        let parsed = recording.finish();
        assert_eq!(1, parsed.events.len());
        assert!(matches!(
            &parsed.events[0].kind,
            crate::recording::RecordingEventKind::Input(data) if data == &[0xA4, 0xA2]
        ));
        assert_eq!(
            recorded_ops(&state),
            vec![
                ChannelOp::SendData(vec![0xA4, 0xA2]),
                ChannelOp::SendData(vec![0xA4, 0xA4]),
                ChannelOp::SendData(b"failed input".to_vec()),
            ],
        );
    }

    #[tokio::test]
    async fn exec_effects_encode_agent_commands_but_preserve_preflight_bytes() {
        let (mut channel, state) = MockChannel::new([], false);
        let (command_tx, _command_rx) = unbounded_channel();
        let mut exec_results = HashMap::new();
        let effects = vec![
            ExecEffect::Write {
                source: TerminalInputSource::AgentCommand,
                data: "あ\r".as_bytes().to_vec(),
            },
            ExecEffect::Write {
                source: TerminalInputSource::AgentPreflight,
                data: vec![0x03],
            },
        ];

        apply_exec_effects(
            encode_exec_effects(TerminalEncoding::EucJp, effects),
            &mut channel,
            &command_tx,
            &mut exec_results,
        )
        .await
        .expect("exec effects should be sent");
        assert_eq!(
            recorded_ops(&state),
            vec![
                ChannelOp::SendData(vec![0xA4, 0xA2, b'\r']),
                ChannelOp::SendData(vec![0x03]),
            ],
        );
    }

    #[test]
    fn zmodem_terminal_prefix_and_trailing_are_combined_before_ingress() {
        let mut terminal_data = b"before-transfer".to_vec();
        append_terminal_data(&mut terminal_data, b"after-transfer".to_vec());

        assert_eq!(terminal_data, b"before-transferafter-transfer");
    }

    #[tokio::test]
    async fn plain_init_commands_send_enable_and_password_as_separate_lines() {
        let (mut channel, state) = MockChannel::new([], false);
        let (command_tx, _command_rx) = unbounded_channel();
        let mut exec_supervisor = ExecSupervisor::new();
        let mut exec_results = HashMap::new();

        let sent = send_init_commands(
            &mut channel,
            crate::encoding::TerminalEncoding::Utf8,
            "enable\n\npassword\n",
            Some(Duration::ZERO),
            &mut exec_supervisor,
            &command_tx,
            &mut exec_results,
        )
        .await;

        assert!(sent.is_ok(), "裸终端初始化脚本应成功发送");
        assert_eq!(
            recorded_ops(&state),
            vec![
                ChannelOp::SendData(b"enable\r".to_vec()),
                ChannelOp::SendData(b"password\r".to_vec()),
            ],
            "空行应跳过，enable 和密码必须模拟终端 Enter，以 CR 分行发送"
        );
    }

    #[tokio::test]
    async fn init_commands_use_selected_terminal_encoding() {
        let (mut channel, state) = MockChannel::new([], false);
        let (command_tx, _command_rx) = unbounded_channel();
        let mut exec_supervisor = ExecSupervisor::new();
        let mut exec_results = HashMap::new();

        let sent = send_init_commands(
            &mut channel,
            crate::encoding::TerminalEncoding::EucJp,
            "あ\n",
            Some(Duration::ZERO),
            &mut exec_supervisor,
            &command_tx,
            &mut exec_results,
        )
        .await;

        assert!(sent.is_ok(), "初始化命令应使用连接选择的终端字符集");
        assert_eq!(
            recorded_ops(&state),
            vec![ChannelOp::SendData(vec![0xA4, 0xA2, b'\r'])],
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_skips_auxiliary_channels_when_integration_is_disabled() {
        let (channel, state) = MockChannel::new([], false);
        let client = MockClient::new_disconnected_on_open_error([channel], "Disconnected");
        let manager = MockSessionManager::new([client]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(&manager, &PtyConfig::default(), None, true)
                .await
                .expect("disabled integration must use only one session channel");

        assert_eq!(probe_support, None);
        assert_eq!(manager.invalidation_count(), 0);
        assert_eq!(
            recorded_ops(&state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_keeps_shell_when_server_rejects_the_probe_channel() {
        let (interactive_channel, interactive_state) = MockChannel::new([], false);
        let client = MockClient::new_with_open_error(
            [interactive_channel],
            "Failed to open channel (AdministrativelyProhibited)",
        );
        let manager = MockSessionManager::new([client]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("MaxSessions=1 时应保留已建立的交互通道");

        assert_eq!(probe_support, None);
        assert_eq!(manager.invalidation_count(), 0);
        assert_eq!(
            recorded_ops(&interactive_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_keeps_shell_when_probe_open_never_answers() {
        let (interactive_channel, interactive_state) = MockChannel::new([], false);
        let mut client = MockClient::new([interactive_channel]);
        client.hang_on_empty_channels = true;
        let manager = MockSessionManager::new([client]);

        let (_client, _channel, probe_support, _x11_status) = tokio::time::timeout(
            Duration::from_secs(2),
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            ),
        )
        .await
        .expect("探测通道 open 无响应时必须在有界时间内降级")
        .expect("探测通道 open 超时后应保留已建立的交互通道");

        assert_eq!(probe_support, None);
        assert_eq!(manager.invalidation_count(), 0);
        assert_eq!(
            recorded_ops(&interactive_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_reconnects_when_probe_open_reports_disconnect() {
        // 收到断开错误时，is_connected() 可能仍返回 true。
        let (interactive_channel, interactive_state) = MockChannel::new([], false);
        let first_client = MockClient::new_with_open_error([interactive_channel], "Disconnected");

        let (fallback_channel, fallback_state) = MockChannel::new([], false);
        let second_client = MockClient::new([fallback_channel]);
        let manager = MockSessionManager::new([first_client, second_client]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("探测通道 open 报 Disconnected 时应失效重建");

        assert_eq!(probe_support, None);
        assert_eq!(
            manager.invalidation_count(),
            1,
            "应失效报 Disconnected 的 transport generation"
        );
        assert_eq!(
            recorded_ops(&interactive_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell]
        );
        assert_eq!(
            recorded_ops(&fallback_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell],
            "重连后只开一个交互 channel，不再探测"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_reconnects_with_one_plain_channel_when_probe_kills_transport() {
        // 模拟华为 USG 等受限设备：探测通道 open 直接被设备回
        // SSH_MSG_DISCONNECT，传输层被一起掐断。
        let (interactive_channel, _) = MockChannel::new([], false);
        let first_client =
            MockClient::new_disconnected_on_open_error([interactive_channel], "Disconnected");

        let (fallback_channel, fallback_state) = MockChannel::new([], false);
        let second_client = MockClient::new([fallback_channel]);
        let manager = MockSessionManager::new([first_client, second_client]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("探测断开传输层后应以单裸通道模式重连成功");

        assert_eq!(probe_support, None);
        assert_eq!(
            manager.invalidation_count(),
            1,
            "应失效被探测掐断的 transport generation"
        );
        assert_eq!(
            recorded_ops(&fallback_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell],
            "重连后只开一个交互 channel，不再探测"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_reconnects_when_probe_execution_drops_transport() {
        // 模拟探测 exec 执行期间设备掐断传输层：探测本身"成功"返回，
        // 但传输层已死，交互通道不能再在原 transport 上打开。
        let (probe_channel, probe_state) = MockChannel::new(
            [
                ChannelEvent::Data(b"__ONETCLI_SHELL_SUPPORTED__=1\n".to_vec()),
                ChannelEvent::Close,
            ],
            false,
        );
        let (interactive_channel, _) = MockChannel::new([], false);
        let mut first_client = MockClient::new([interactive_channel, probe_channel]);
        first_client.connected = false;

        let (fallback_channel, fallback_state) = MockChannel::new([], false);
        let second_client = MockClient::new([fallback_channel]);
        let manager = MockSessionManager::new([first_client, second_client]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("探测期间传输层断开后应以单裸通道模式重连成功");

        assert_eq!(probe_support, None);
        assert_eq!(
            recorded_ops(&probe_state),
            vec![ChannelOp::Exec, ChannelOp::Close],
            "探测仍按只读方式完成（exec + close）"
        );
        assert_eq!(
            manager.invalidation_count(),
            1,
            "应失效被探测期间断开的 transport generation"
        );
        assert_eq!(
            recorded_ops(&fallback_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell],
            "重连后只开一个交互 channel，不再探测"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_retries_degraded_channel_until_device_releases_session() {
        // 受限设备掐断传输层后不会立刻回收自己那边的会话记录：探测和紧接着的
        // 立即重连都被同一原因掐断，只有退避后的那次重试才拿到交互 channel。
        let first_client = MockClient::new_disconnected_on_open_error([], "Disconnected");
        let second_client = MockClient::new_disconnected_on_open_error([], "Disconnected");
        let (interactive_channel, interactive_state) = MockChannel::new([], false);
        let third_client = MockClient::new([interactive_channel]);
        let manager = MockSessionManager::new([first_client, second_client, third_client]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("退避重试应在设备回收旧会话后建立交互通道");

        assert_eq!(probe_support, None);
        assert_eq!(
            manager.invalidation_count(),
            2,
            "被掐断的 transport generation 每次都要失效，不能复用死 transport"
        );
        assert_eq!(
            recorded_ops(&interactive_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell],
            "退化重连只开一个交互 channel，不再探测"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_reports_disconnect_after_degraded_retries_are_exhausted() {
        // 重试预算有界：设备始终回收不了旧会话时要如实报错（带可诊断上下文），
        // 不能无限重连把用户挂在「连接中」。
        let manager = MockSessionManager::new([
            MockClient::new_disconnected_on_open_error([], "Disconnected"),
            MockClient::new_disconnected_on_open_error([], "Disconnected"),
            MockClient::new_disconnected_on_open_error([], "Disconnected"),
        ]);

        let result = SshBackend::establish_channel_with_manager(
            &manager,
            &PtyConfig::default(),
            Some(42),
            false,
        )
        .await;

        // 连接建立路径在调用方用 add_connect_error_context 补可诊断上下文，
        // 重试耗尽后的错误必须能被它识别并附上提示。
        let raw = result.err().expect("退化重试耗尽后必须返回错误");
        let message = format!("{:#}", add_connect_error_context(raw));
        assert_eq!(
            manager.invalidation_count(),
            DEGRADED_RECONNECT_BACKOFFS.len() as u64,
            "重试预算用尽后不再失效新的 transport generation"
        );
        assert!(
            message.contains("dropped the SSH transport"),
            "耗尽重试后仍要给出可诊断的上下文，实际: {message}"
        );
        assert!(
            message.contains("Disconnected"),
            "错误链必须保留设备断开传输层的原始错误，实际: {message}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn establish_channel_starts_interactive_shell_before_probe_and_preserves_motd() {
        let (probe_channel, probe_state) = MockChannel::new(
            [
                ChannelEvent::Data(b"__ONETCLI_SHELL_SUPPORTED__=1\n".to_vec()),
                ChannelEvent::Close,
            ],
            false,
        );
        let motd = b"Welcome to Ubuntu\r\nLast login: today\r\n";
        let (interactive_channel, interactive_state) =
            MockChannel::new([ChannelEvent::Data(motd.to_vec())], false);
        let manager =
            MockSessionManager::new([MockClient::new([interactive_channel, probe_channel])]);

        let (_client, mut channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("交互通道应先于只读探测建立");

        assert_eq!(probe_support, Some(true), "bash/zsh 应请求运行时注入");
        assert_eq!(
            recorded_ops(&probe_state),
            vec![ChannelOp::Exec, ChannelOp::Close],
            "探测通道必须只读：exec 探测命令 + close，不写任何远端文件"
        );
        assert_eq!(
            recorded_ops(&interactive_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell]
        );
        assert!(matches!(channel.recv().await, Some(ChannelEvent::Data(data)) if data == motd));
        assert_eq!(manager.invalidation_count(), 0);
    }

    #[tokio::test]
    async fn establish_channel_skips_runtime_injection_when_probe_reports_unsupported_shell() {
        let (probe_channel, probe_state) = MockChannel::new(
            [ChannelEvent::Data(b"\n".to_vec()), ChannelEvent::Close],
            false,
        );
        let (interactive_channel, interactive_state) = MockChannel::new([], false);
        let manager =
            MockSessionManager::new([MockClient::new([interactive_channel, probe_channel])]);

        let (_client, _channel, probe_support, _x11_status) =
            SshBackend::establish_channel_with_manager(
                &manager,
                &PtyConfig::default(),
                Some(42),
                false,
            )
            .await
            .expect("不支持的 shell 仍应建立交互通道");

        assert_eq!(
            probe_support,
            Some(false),
            "不支持注入的 shell 仍可读取历史"
        );
        assert_eq!(
            recorded_ops(&probe_state),
            vec![ChannelOp::Exec, ChannelOp::Close]
        );
        assert_eq!(
            recorded_ops(&interactive_state),
            vec![ChannelOp::RequestPty, ChannelOp::RequestShell]
        );
    }

    #[tokio::test]
    async fn probe_shell_integration_support_respects_configured_timeout() {
        // 测试里用短 timeout 验证逻辑；生产探测 1s。
        let (probe_channel, _) = MockChannel::new_with_delay(
            [ChannelEvent::Data(b"pending...".to_vec())],
            false,
            Some(Duration::from_millis(20)),
        );
        let mut client = MockClient::new([probe_channel]);

        let res =
            SshBackend::probe_shell_integration_support(&mut client, Duration::from_millis(1))
                .await;
        assert!(res.is_err(), "探测超时后应降级为不注入");
    }

    #[tokio::test]
    async fn handshake_watchdog_arms_exactly_when_input_is_deferred() {
        // 请求了运行时注入 → 启动即处于 WaitingForFirstOutput，输入被暂存，必须武装看门狗。
        // 反向条件（写成 accepts_terminal_input().then(..)）会让看门狗永不生效，
        // 而 release 测试只覆盖兜底函数本身，覆盖不到这处接线。
        let integration = RuntimeShellIntegration::new(true);
        assert!(!integration.accepts_terminal_input());
        assert!(
            arm_shell_integration_handshake_watchdog(&integration).is_some(),
            "握手期间必须武装看门狗，否则 Issue #206 的输入暂存无法自动解除"
        );

        // 未请求注入（裸终端）→ 输入从不被暂存，不该多养一个定时器。
        let integration = RuntimeShellIntegration::new(false);
        assert!(integration.accepts_terminal_input());
        assert!(arm_shell_integration_handshake_watchdog(&integration).is_none());
    }

    #[test]
    fn stalled_shell_integration_handshake_releases_deferred_input_once() {
        // 握手态会暂存用户输入；看门狗必须把它推回可输入态，且只生效一次。
        let mut integration = RuntimeShellIntegration::new(true);
        assert!(!integration.accepts_terminal_input());

        assert!(release_stalled_shell_integration_handshake(
            &mut integration
        ));
        assert!(
            integration.accepts_terminal_input(),
            "看门狗到期后用户输入必须立刻可发送"
        );
        assert!(
            !release_stalled_shell_integration_handshake(&mut integration),
            "已放行的会话不应重复触发兜底"
        );

        // 未请求注入（纯裸终端）的会话不适用看门狗。
        let mut integration = RuntimeShellIntegration::new(false);
        assert!(!release_stalled_shell_integration_handshake(
            &mut integration
        ));
        assert!(integration.accepts_terminal_input());
    }

    #[test]
    fn add_connect_error_context_wraps_channel_open_failures() {
        let err = anyhow!("channel open failed: administratively prohibited");
        let message = add_connect_error_context(err).to_string();

        assert!(
            message.contains("the server refused to open an SSH session channel"),
            "channel open 错误应补充设备权限和会话限制提示，实际: {message}"
        );
    }

    #[test]
    fn channel_open_failure_recognizes_russh_administratively_prohibited_text() {
        let err = anyhow!("Failed to open channel (AdministrativelyProhibited)");

        assert!(
            is_channel_open_failure(&err),
            "应识别截图中的 russh 原始错误文本并触发单通道重连"
        );
    }

    #[test]
    fn transport_disconnect_failure_recognizes_russh_error_text() {
        assert!(
            is_transport_disconnect_failure(&anyhow!("Channel send error")),
            "应识别死 transport 上的 russh SendError 文本"
        );
        assert!(
            is_transport_disconnect_failure(&anyhow!("Disconnected")),
            "应识别 russh Disconnect 文本"
        );
        assert!(
            !is_transport_disconnect_failure(&anyhow!(
                "Failed to open channel (AdministrativelyProhibited)"
            )),
            "channel open 拒绝不应被误判为传输层断开"
        );
        assert!(
            !is_transport_disconnect_failure(&anyhow!("dial tcp 10.0.0.8:22: i/o timeout")),
            "超时错误不应被误判为传输层断开"
        );
    }

    #[test]
    fn add_connect_error_context_wraps_transport_disconnect_failures() {
        for raw in ["Channel send error", "Disconnected"] {
            let message = add_connect_error_context(anyhow!(raw)).to_string();
            assert!(
                message.contains("dropped the SSH transport"),
                "russh「{raw}」错误应补充受限设备会话限制排查提示，实际: {message}"
            );
        }
    }

    #[test]
    fn auth_transport_closed_failure_recognizes_russh_recv_error_text() {
        assert!(
            is_auth_transport_closed_failure(&anyhow!(
                "Unable to receive more messages from the channel"
            )),
            "应识别截图中的 russh RecvError 文本"
        );
        assert!(
            !is_auth_transport_closed_failure(&anyhow!("Channel send error")),
            "SendError 不应被误判为认证阶段 RecvError"
        );
    }

    #[test]
    fn auth_transport_closed_failure_recognizes_contextualized_error_chain() {
        let err = anyhow!("Unable to receive more messages from the channel")
            .context("SSH keyboard-interactive response failed");

        assert!(
            is_auth_transport_closed_failure(&err),
            "认证步骤 context 不应影响 RecvError 的识别"
        );
    }

    #[test]
    fn keyboard_interactive_transport_closed_failure_requires_keyboard_interactive_context() {
        let keyboard_interactive = anyhow!("Unable to receive more messages from the channel")
            .context("SSH keyboard-interactive response failed");
        assert!(
            is_keyboard_interactive_transport_closed_failure(&keyboard_interactive),
            "keyboard-interactive 步骤的 RecvError 应触发降级兜底"
        );

        let password = anyhow!("Unable to receive more messages from the channel")
            .context("SSH password authentication exchange failed");
        assert!(
            !is_keyboard_interactive_transport_closed_failure(&password),
            "密码认证步骤的 RecvError 不应触发 keyboard-interactive 降级"
        );

        let required = anyhow!("server requires keyboard-interactive authentication");
        assert!(
            !is_keyboard_interactive_transport_closed_failure(&required),
            "没有传输层中断的「需要 keyboard-interactive」提示不应触发降级"
        );
    }

    #[test]
    fn add_connect_error_context_wraps_auth_transport_closed_failures() {
        let err = anyhow!("Unable to receive more messages from the channel")
            .context("SSH password authentication exchange failed");
        let message = add_connect_error_context(err).to_string();

        assert!(
            message
                .contains("closed the SSH connection while authentication was still in progress"),
            "认证阶段传输被关闭应补充设备侧排查提示，实际: {message}"
        );
    }

    #[test]
    fn add_connect_error_context_wraps_timeout_failures() {
        let err = anyhow!("dial tcp 10.0.0.8:22: i/o timeout");
        let message = add_connect_error_context(err).to_string();

        assert!(
            message.contains("connection timed out"),
            "timeout 错误应补充网络/代理排查提示，实际: {message}"
        );
    }

    #[test]
    fn parse_osc_payload_decodes_recorded_command() {
        let payload = "1337;Command=Z2l0IHN0YXR1cw==";

        let event = parse_osc_payload(payload);

        match event {
            Some(OscEvent::CommandRecorded(command)) => {
                assert_eq!(command, "git status");
            }
            other => panic!("expected recorded command event, got {other:?}"),
        }
    }

    #[test]
    fn extract_osc_events_keeps_command_recording_between_prompt_events() {
        let events = extract_osc_events(
            b"\x1b]133;A\x07\x1b]1337;Command=Z2l0IHN0YXR1cw==\x07\x1b]133;D;0\x07",
        );

        assert!(matches!(events.first(), Some(OscEvent::PromptStart)));
        assert!(
            matches!(events.get(1), Some(OscEvent::CommandRecorded(cmd)) if cmd == "git status")
        );
        assert!(matches!(
            events.get(2),
            Some(OscEvent::CommandFinished { exit_code: 0 })
        ));
    }

    #[test]
    fn ssh_backend_cancel_transfer_is_immediate_and_reusable() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let transfer_cancellation = ActiveTransferCancellation::default();
        let backend = SshBackend {
            prompt_status: Default::default(),
            command_tx,
            exec_ids: Arc::new(AtomicU64::new(1)),
            performance_metrics: Arc::new(TerminalPerformanceMetrics::enabled()),
            transfer_cancellation: transfer_cancellation.clone(),
            x11_status: None,
            history_client: None,
        };

        let first = transfer_cancellation.begin();
        assert!(TerminalBackend::cancel_transfer(&backend));
        assert!(first.token().is_cancelled());
        assert!(
            command_rx.try_recv().is_err(),
            "transfer cancellation must not wait for the SSH actor command loop"
        );
        drop(first);

        assert!(!TerminalBackend::cancel_transfer(&backend));
        let stale = transfer_cancellation.begin();
        let stale_handle =
            TerminalBackend::transfer_cancel_handle(&backend).expect("active transfer handle");
        let current = transfer_cancellation.begin();
        assert!(stale.token().is_cancelled());
        assert!(!current.token().is_cancelled());
        assert!(
            !stale_handle.cancel(),
            "a handle captured for an older transfer must reject cancellation"
        );
        assert!(
            !current.token().is_cancelled(),
            "a stale task callback must not cancel the replacement transfer"
        );

        drop(stale);
        assert!(TerminalBackend::cancel_transfer(&backend));
        assert!(
            current.token().is_cancelled(),
            "dropping a stale guard must not clear the newer transfer token"
        );
    }

    #[tokio::test]
    async fn terminal_exec_handle_cancels_waiter_without_shutdown() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let handle = build_terminal_exec_handle(command_tx, Arc::new(AtomicU64::new(1)));
        let cancellation = CancellationToken::new();
        let task = tokio::spawn({
            let cancellation = cancellation.clone();
            async move { handle.exec(request("sleep 300"), cancellation).await }
        });

        let id = match command_rx.recv().await {
            Some(SshCommand::StartExec { id, .. }) => id,
            _ => panic!("expected terminal exec start command"),
        };
        cancellation.cancel();
        assert!(matches!(
            command_rx.recv().await,
            Some(SshCommand::CancelExec { id: cancelled }) if cancelled == id
        ));
        assert_eq!(
            TerminalExecError::Cancelled,
            task.await.unwrap().unwrap_err()
        );
    }

    #[tokio::test]
    async fn pre_cancelled_terminal_exec_never_enqueues_start() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let handle = build_terminal_exec_handle(command_tx, Arc::new(AtomicU64::new(1)));
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = handle
            .exec(request("pwd"), cancellation)
            .await
            .expect_err("pre-cancelled terminal exec should not start");

        assert_eq!(TerminalExecError::CancelledBeforeSubmit, error);
        assert!(command_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn terminal_exec_handle_returns_supervisor_result() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let handle = build_terminal_exec_handle(command_tx, Arc::new(AtomicU64::new(1)));
        let task =
            tokio::spawn(
                async move { handle.exec(request("pwd"), CancellationToken::new()).await },
            );

        let result = TerminalExecOutput {
            completion: TerminalExecCompletion::ShellIntegrationExit,
            exit_code: Some(0),
            output: "/tmp".to_string(),
            truncated: false,
            captured_bytes: 4,
            discarded_bytes: 0,
            duration_ms: 4,
        };
        match command_rx.recv().await {
            Some(SshCommand::StartExec { result: sender, .. }) => {
                sender.send(Ok(result.clone())).unwrap();
            }
            _ => panic!("expected terminal exec start command"),
        }

        assert_eq!(result, task.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn terminal_control_handle_returns_actor_result() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let handle = build_terminal_control_handle(command_tx);
        let task = tokio::spawn(async move {
            handle
                .control(
                    TerminalControlRequest {
                        action: TerminalControlAction::Interrupt,
                    },
                    CancellationToken::new(),
                )
                .await
        });

        let output = TerminalControlOutput {
            action: TerminalControlAction::Interrupt,
            sent: true,
            readiness_before: Some(TerminalControlReadiness::CommandRunning),
        };
        match command_rx.recv().await {
            Some(SshCommand::InterruptForeground { result, .. }) => {
                result.send(Ok(output.clone())).unwrap();
            }
            _ => panic!("expected terminal control command"),
        }

        assert_eq!(output, task.await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn pre_cancelled_terminal_control_never_enqueues_command() {
        let (command_tx, mut command_rx) = unbounded_channel();
        let handle = build_terminal_control_handle(command_tx);
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = handle
            .control(
                TerminalControlRequest {
                    action: TerminalControlAction::Interrupt,
                },
                cancellation,
            )
            .await
            .expect_err("pre-cancelled control should not start");

        assert_eq!(TerminalControlError::Cancelled, error);
        assert!(command_rx.try_recv().is_err());
    }

    fn request(command: &str) -> TerminalExecRequest {
        TerminalExecRequest {
            command: command.to_string(),
            submit: true,
            wait_for_output: true,
            ready_timeout: Duration::ZERO,
            timeout: Duration::from_secs(30),
            observer: None,
        }
    }
}

const PROMPT_IDLE: u8 = 0;
const PROMPT_OWNED: u8 = 1;
const PROMPT_RETRY: u8 = 2;

impl TerminalBackend for SshBackend {
    fn awaiting_manual_retry(&self) -> bool {
        self.prompt_status.load(Ordering::Acquire) == PROMPT_RETRY
    }

    fn owns_login_prompt(&self) -> bool {
        self.prompt_status.load(Ordering::Acquire) == PROMPT_OWNED
    }

    fn write(&self, data: Vec<u8>) {
        self.performance_metrics
            .record_input(TerminalInputMetricSource::User, data.len());
        let _ = self.command_tx.send(SshCommand::Write {
            source: TerminalInputSource::User,
            data,
        });
    }

    fn input_handle(&self) -> Option<TerminalInputHandle> {
        let tx = self.command_tx.clone();
        Some(TerminalInputHandle::with_metrics(
            self.performance_metrics.clone(),
            move |data| {
                let _ = tx.send(SshCommand::Write {
                    source: TerminalInputSource::ExternalInput,
                    data,
                });
            },
        ))
    }

    fn exec_handle(&self) -> Option<TerminalExecHandle> {
        Some(build_terminal_exec_handle(
            self.command_tx.clone(),
            self.exec_ids.clone(),
        ))
    }

    fn control_handle(&self) -> Option<TerminalControlHandle> {
        Some(build_terminal_control_handle(self.command_tx.clone()))
    }

    fn transfer_cancel_handle(&self) -> Option<TerminalTransferCancelHandle> {
        self.transfer_cancellation.cancel_handle()
    }

    fn x11_status(&self) -> Option<ssh::X11ForwardingStatus> {
        self.x11_status.clone()
    }

    fn cancel_transfer(&self) -> bool {
        self.transfer_cancellation.cancel()
    }

    fn resize(&self, size: TerminalSize) {
        tracing::info!(
            "SshBackend::resize: 发送 resize 命令到远程 PTY: {}x{}",
            size.cols,
            size.rows
        );
        let _ = self.command_tx.send(SshCommand::Resize(size));
    }

    fn shutdown(&self) {
        self.transfer_cancellation.cancel();
        let _ = self.command_tx.send(SshCommand::Shutdown);
    }
}

impl Drop for SshBackend {
    fn drop(&mut self) {
        self.transfer_cancellation.cancel();
    }
}
