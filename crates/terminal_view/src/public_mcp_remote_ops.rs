use anyhow::{Result, anyhow};
use public_mcp::command_store::{CommandEntry, RemoteCommandStore};
use public_mcp::registry::{ConnectionState, RemoteOpsSessionHandle, TerminalSessionSnapshot};
use public_mcp::remote_ops::{
    RemoteCommandMode, RemoteCommandOutputRequest, RemoteCommandStatus, RemoteExecRequest,
    RemoteExecResult, RemoteFileWriteRequest, RemoteFileWriteResult, SessionDiagnosticsRequest,
    SessionDiagnosticsResult,
};
use sha2::{Digest, Sha256};
use ssh::{ChannelEvent, SshChannel, SshSessionManager};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Handle;

/// SSH channel 事件的默认 exec 超时，单位毫秒。
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// 收到 `ExitStatus` 之后，再等剩余输出/关闭事件的收尾上限。
///
/// 正常的 sshd 会在 `ExitStatus` 后补发剩余输出，再发 `EOF` / `Close`；但
/// 一些受限 sshd、堡垒机或代理不会发关闭事件。以前这里要一直等到命令的
/// 硬超时（默认 30s，插件侧 15s）才返回，于是「命令明明 200ms 就跑完了」
/// 也会被报成「命令超时」。
const EXIT_DRAIN_GRACE: Duration = Duration::from_millis(1_500);

/// 默认非交互环境，避免 pager 进入交互模式导致自动化卡住。
fn default_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("SYSTEMD_PAGER".to_string(), "cat".to_string());
    env.insert("PAGER".to_string(), "cat".to_string());
    env.insert("LESS".to_string(), "-F -X".to_string());
    env
}

/// 合并默认环境与调用方提供的环境（调用方优先）。
fn merged_env(caller_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = default_env();
    for (key, value) in caller_env {
        env.insert(key.clone(), value.clone());
    }
    env
}

/// 把调用方 cwd/env 组装成 shell 前缀，拼到命令前面，确保 exec 在指定上下文执行。
fn build_full_command(command: &str, cwd: Option<&str>, env: &BTreeMap<String, String>) -> String {
    let mut prefix = String::new();
    if let Some(cwd) = cwd {
        prefix.push_str(&cwd_prefix(cwd));
    }
    for (key, value) in env {
        // shell 安全引用 value；此处用单引号包裹并对内部单引号转义。
        let escaped = value.replace('\'', "'\"'\"'");
        prefix.push_str(&format!("{key}='{escaped}' "));
    }
    format!("{prefix}{command}")
}

/// 生成 `cd <cwd> && ` 前缀。
///
/// cwd 常来自 shell 集成上报的真实路径，可能含空格（`/data/My Project`），
/// 不加引号会被拆成多个参数；但 `~`、`$HOME` 这类显式要求 shell 展开的写法
/// 必须保持原样，否则单引号会把展开禁用掉。
fn cwd_prefix(cwd: &str) -> String {
    if cwd.starts_with('~') || cwd.starts_with('$') {
        return format!("cd {cwd} && ");
    }
    format!("cd {} && ", shell_quote(cwd))
}

/// 选择本次执行目录：显式参数优先，空白视为省略，省略时用终端上报的 cwd。
fn inherit_cwd(requested: Option<&str>, reported: Option<&str>) -> Option<String> {
    let requested = requested.map(str::trim).filter(|cwd| !cwd.is_empty());
    let reported = reported.map(str::trim).filter(|cwd| !cwd.is_empty());
    requested.or(reported).map(str::to_string)
}

/// 在当前 tokio runtime 上同步执行一个 async future。
///
/// MCP tool 调用本身运行在 multi-thread tokio runtime 的 worker 线程上，
/// 因此 `block_in_place` + `Handle::current().block_on` 可安全阻塞而不死锁。
fn block_on_async<F>(future: F) -> Result<F::Output>
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    let handle = Handle::try_current().map_err(|error| anyhow!(error.to_string()))?;
    let output = tokio::task::block_in_place(|| handle.block_on(future));
    Ok(output)
}

/// terminal-view 侧的远程操作桥。持有共享 SSH session manager 与会话快照。
/// `state` 可与 terminal bridge handle 共享，使一次 refresh 同时更新两者。
pub struct SshRemoteOpsHandle {
    session_manager: Arc<SshSessionManager>,
    state: Arc<Mutex<TerminalSessionSnapshot>>,
    command_store: RemoteCommandStore,
}

struct SpawnedRemoteCommand {
    command_id: String,
    entry: Arc<CommandEntry>,
    started_at_ms: i64,
}

impl SshRemoteOpsHandle {
    pub fn new(
        session_manager: Arc<SshSessionManager>,
        snapshot: TerminalSessionSnapshot,
        command_store: RemoteCommandStore,
    ) -> Self {
        Self {
            session_manager,
            state: Arc::new(Mutex::new(snapshot)),
            command_store,
        }
    }

    /// 用外部共享 state 构造，使 refresh 与 terminal handle 同步。
    pub fn with_shared_state(
        session_manager: Arc<SshSessionManager>,
        state: Arc<Mutex<TerminalSessionSnapshot>>,
        command_store: RemoteCommandStore,
    ) -> Self {
        Self {
            session_manager,
            state,
            command_store,
        }
    }

    pub fn refresh(&self, snapshot: TerminalSessionSnapshot) {
        *self.state.lock().expect("remote ops state lock poisoned") = snapshot;
    }

    /// 本次执行实际使用的 cwd。
    ///
    /// 省略 `cwd` 时继承目标会话由 shell 集成上报的当前目录：用户说「写到当前目录」
    /// 指的是他站的那个目录，而不是 SSH channel 的默认目录（通常是 `$HOME`）。
    /// 调用方显式传了 `cwd`（包括 `~` / `$HOME`）就完全以它为准。
    fn effective_cwd(&self, requested: Option<&str>) -> Option<String> {
        let reported = self
            .state
            .lock()
            .expect("remote ops state lock poisoned")
            .cwd
            .clone();
        inherit_cwd(requested, reported.as_deref())
    }

    fn spawn_command(
        &self,
        full_command: String,
        env: BTreeMap<String, String>,
        hard_timeout_ms: Option<u64>,
    ) -> Result<SpawnedRemoteCommand> {
        let session_id = self
            .state
            .lock()
            .expect("remote ops state lock poisoned")
            .session_id
            .clone();
        let (command_id, entry, mut cancel_rx) =
            self.command_store.register(&session_id, &full_command);

        let session_manager = self.session_manager.clone();
        let entry_clone = entry.clone();
        tokio::spawn(async move {
            let result = run_exec_with_cancel(
                &session_manager,
                &full_command,
                &env,
                hard_timeout_ms,
                &mut cancel_rx,
                &entry_clone,
            )
            .await;

            match result {
                Ok((status, exit_code)) => {
                    entry_clone.complete(status, exit_code);
                }
                Err(error) => {
                    entry_clone.push_stderr(error.to_string().as_bytes());
                    entry_clone.complete(RemoteCommandStatus::Failed, None);
                }
            }
        });

        let started_at_ms = chrono::Utc::now().timestamp_millis();
        Ok(SpawnedRemoteCommand {
            command_id,
            entry,
            started_at_ms,
        })
    }

    fn spawn_background(
        &self,
        full_command: String,
        env: BTreeMap<String, String>,
        timeout_ms: Option<u64>,
    ) -> Result<RemoteExecResult> {
        let spawned = self.spawn_command(full_command, env, timeout_ms)?;
        Ok(RemoteExecResult::background(
            spawned.command_id,
            spawned.started_at_ms,
        ))
    }
}

fn command_result(
    command_store: &RemoteCommandStore,
    command_id: &str,
    started_at_ms: i64,
    timed_out: bool,
) -> Result<RemoteExecResult> {
    let poll = command_store.poll_by_id(command_id)?;
    let output = command_store.output(&RemoteCommandOutputRequest {
        command_id: command_id.to_string(),
        stdout_offset: 0,
        stderr_offset: 0,
        limit_bytes: Some(usize::MAX),
    })?;
    Ok(RemoteExecResult {
        status: poll.status,
        stdout: output.stdout,
        stderr: output.stderr,
        exit_code: poll.exit_code,
        duration_ms: poll.duration_ms,
        timed_out,
        command_id: timed_out.then(|| command_id.to_string()),
        started_at_ms: timed_out.then_some(started_at_ms),
    })
}

impl RemoteOpsSessionHandle for SshRemoteOpsHandle {
    fn snapshot(&self) -> TerminalSessionSnapshot {
        self.state
            .lock()
            .expect("remote ops state lock poisoned")
            .clone()
    }

    fn exec(&self, request: RemoteExecRequest) -> Result<RemoteExecResult> {
        let timeout_ms = request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let cwd = self.effective_cwd(request.cwd.as_deref());
        let full_command = build_full_command(&request.command, cwd.as_deref(), &request.env);
        let env = merged_env(&request.env);

        if matches!(request.mode, RemoteCommandMode::Background) {
            // `timeoutMs: 0` 表示不设截止时间（长跑跟随，如 `docker logs -f`）；
            // 缺省仍是 30s，保持既有语义。
            let background_timeout = (timeout_ms > 0).then_some(timeout_ms);
            return self.spawn_background(full_command, env, background_timeout);
        }

        let spawned = self.spawn_command(full_command, env, None)?;
        let completed = block_on_async(
            spawned
                .entry
                .wait_for_completion(Duration::from_millis(timeout_ms)),
        )?;
        command_result(
            &self.command_store,
            &spawned.command_id,
            spawned.started_at_ms,
            !completed,
        )
    }

    fn write_file(&self, request: RemoteFileWriteRequest) -> Result<RemoteFileWriteResult> {
        // 第一版用 base64 经 exec 写文件，避免依赖额外 SFTP 子系统 channel。
        // 后续可切到 SFTP 通道以获得更好的语义（mkdir、stat）。
        let bytes = request.content.as_bytes();
        let sha256 = sha256_hex(bytes);
        let content_b64 = base64_encode(bytes);
        let mode_arg = request
            .mode
            .map(|mode| {
                format!(
                    " && chmod {mode:o} {quote}",
                    quote = shell_quote(&request.path)
                )
            })
            .unwrap_or_default();
        let overwrite_guard = if request.overwrite {
            String::new()
        } else {
            format!(
                "test -e {quote} && exit 17; ",
                quote = shell_quote(&request.path)
            )
        };
        let command = format!(
            "{overwrite_guard}umask 077 && printf '%s' '{b64}' | base64 -d > {quote}{mode_arg}",
            b64 = content_b64,
            quote = shell_quote(&request.path),
        );

        let exec_request = RemoteExecRequest {
            session_id: String::new(),
            command,
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(DEFAULT_TIMEOUT_MS),
            mode: public_mcp::remote_ops::RemoteCommandMode::Foreground,
        };

        // 写入用绝对路径，不继承终端 cwd：避免把路径写进一个意外的工作目录。
        let full_command = build_full_command(&exec_request.command, None, &exec_request.env);
        let env = merged_env(&exec_request.env);
        let spawned = self.spawn_command(full_command, env, Some(DEFAULT_TIMEOUT_MS))?;
        let completed = block_on_async(spawned.entry.wait_for_completion(Duration::from_millis(
            DEFAULT_TIMEOUT_MS.saturating_add(1_000),
        )))?;
        let result = command_result(
            &self.command_store,
            &spawned.command_id,
            spawned.started_at_ms,
            !completed,
        )?;
        if result.exit_code == Some(17) {
            return Err(anyhow!("file already exists: {}", request.path));
        }
        if !result.is_success() {
            return Err(anyhow!(
                "remote file write failed (exit {:?}): {}",
                result.exit_code,
                result.stderr
            ));
        }

        Ok(RemoteFileWriteResult {
            path: request.path,
            bytes_written: bytes.len(),
            sha256,
        })
    }

    fn diagnostics(&self, request: SessionDiagnosticsRequest) -> Result<SessionDiagnosticsResult> {
        let snapshot = self.snapshot();
        let (recoverable, suggested_action) = match &snapshot.connection_state {
            ConnectionState::Connected => (true, None),
            ConnectionState::Connecting => (true, Some("wait_for_connection".to_string())),
            ConnectionState::Disconnected { .. } => {
                (true, Some("reconnect_in_onetcli".to_string()))
            }
        };
        let last_error = match &snapshot.connection_state {
            ConnectionState::Disconnected { error } => error.clone(),
            _ => None,
        };
        Ok(SessionDiagnosticsResult {
            session_id: request.session_id,
            connection_id: snapshot.connection_id,
            host_label: snapshot.host_label,
            cwd: snapshot.cwd,
            rows: snapshot.rows,
            cols: snapshot.cols,
            connection_kind: snapshot.connection_kind,
            state: snapshot.connection_state,
            last_error,
            recoverable,
            suggested_action,
        })
    }
}

/// SSH channel 收集逻辑。每个数据事件立即写入 command entry，
/// 因此 background 与 foreground 超时脱离后的命令都能增量读取输出。
async fn run_exec_with_cancel(
    session_manager: &SshSessionManager,
    command: &str,
    env: &BTreeMap<String, String>,
    hard_timeout_ms: Option<u64>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    entry: &CommandEntry,
) -> Result<(RemoteCommandStatus, Option<i32>)> {
    let mut channel = session_manager.open_channel().await?;
    run_exec_channel_with_cancel(
        &mut channel,
        command,
        env,
        hard_timeout_ms,
        cancel_rx,
        entry,
    )
    .await
}

async fn run_exec_channel_with_cancel<C: SshChannel + ?Sized>(
    channel: &mut C,
    command: &str,
    env: &BTreeMap<String, String>,
    hard_timeout_ms: Option<u64>,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    entry: &CommandEntry,
) -> Result<(RemoteCommandStatus, Option<i32>)> {
    for (key, value) in env {
        let _ = channel.set_env(key, value).await;
    }
    channel.exec(command).await?;
    // `ssh.exec` 不提供 stdin。命令启动后立即发送 EOF，避免 `read`、`cat`
    // 等从终端读取输入的命令无限等待，同时仍继续接收 stdout/stderr。
    channel.eof().await?;

    let mut exit_code: Option<i32> = None;
    let mut cancelled = false;
    let mut timed_out = false;
    // 命令退出后，最多再等这么久收尾；见 `EXIT_DRAIN_GRACE`。
    let mut drain_deadline: Option<tokio::time::Instant> = None;

    let deadline = hard_timeout_ms
        .map(|timeout_ms| tokio::time::Instant::now() + Duration::from_millis(timeout_ms));
    loop {
        tokio::select! {
            biased;
            cancelled_flag = cancel_rx.changed() => {
                if cancelled_flag.is_ok() && *cancel_rx.borrow() {
                    cancelled = true;
                    break;
                }
            }
            _ = async {
                if let Some(deadline) = deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if exit_code.is_none() => {
                timed_out = true;
                break;
            }
            _ = async {
                if let Some(drain_deadline) = drain_deadline {
                    tokio::time::sleep_until(drain_deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if drain_deadline.is_some() => {
                break;
            }
            event = channel.recv() => {
                match event {
                    Some(ChannelEvent::Data(data)) => {
                        entry.push_stdout(&data);
                    }
                    Some(ChannelEvent::ExtendedData { ext, data }) => {
                        if ext == 1 {
                            entry.push_stderr(&data);
                        }
                    }
                    Some(ChannelEvent::ExitStatus(code)) => {
                        exit_code = Some(code as i32);
                        drain_deadline = Some(tokio::time::Instant::now() + EXIT_DRAIN_GRACE);
                    }
                    Some(ChannelEvent::ExitSignal { signal_name, error_message }) => {
                        exit_code = Some(130);
                        drain_deadline = Some(tokio::time::Instant::now() + EXIT_DRAIN_GRACE);
                        if !error_message.is_empty() {
                            entry.push_stderr(error_message.as_bytes());
                        }
                        if !signal_name.is_empty() {
                            entry.push_stderr(format!("\nsignal: {signal_name}").as_bytes());
                        }
                    }
                    Some(ChannelEvent::Eof) | Some(ChannelEvent::Close) | None => {
                        break;
                    }
                }
            }
        }
    }

    let _ = channel.close().await;

    let status = if cancelled {
        RemoteCommandStatus::Cancelled
    } else if timed_out {
        RemoteCommandStatus::TimedOut
    } else if exit_code.map(|code| code == 0).unwrap_or(false) {
        RemoteCommandStatus::Exited
    } else if exit_code.is_some() {
        RemoteCommandStatus::Failed
    } else {
        RemoteCommandStatus::Exited
    };

    Ok((status, exit_code))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 轻量 base64 编码，避免引入额外依赖。
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 用单引号包裹路径并转义内部单引号，用于 shell 命令拼接。
fn shell_quote(path: &str) -> String {
    let escaped = path.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use ssh::PtyConfig;
    use std::collections::VecDeque;

    #[derive(Debug, PartialEq, Eq)]
    enum ChannelOp {
        SetEnv(String, String),
        Exec(String),
        Recv,
        Eof,
        Close,
    }

    struct FakeSshChannel {
        ops: Vec<ChannelOp>,
        events: VecDeque<ChannelEvent>,
        /// 事件耗尽后是否挂起，用于模拟不发 Eof/Close 的 sshd。
        hang_on_empty: bool,
    }

    #[async_trait]
    impl SshChannel for FakeSshChannel {
        async fn request_pty(&mut self, _config: &PtyConfig) -> Result<()> {
            Ok(())
        }

        async fn exec(&mut self, command: &str) -> Result<()> {
            self.ops.push(ChannelOp::Exec(command.to_string()));
            Ok(())
        }

        async fn request_shell(&mut self) -> Result<()> {
            Ok(())
        }

        async fn set_env(&mut self, name: &str, value: &str) -> Result<()> {
            self.ops
                .push(ChannelOp::SetEnv(name.to_string(), value.to_string()));
            Ok(())
        }

        async fn send_data(&mut self, _data: &[u8]) -> Result<()> {
            Ok(())
        }

        async fn resize_pty(&mut self, _width: u32, _height: u32) -> Result<()> {
            Ok(())
        }

        async fn recv(&mut self) -> Option<ChannelEvent> {
            self.ops.push(ChannelOp::Recv);
            match self.events.pop_front() {
                Some(event) => Some(event),
                None if self.hang_on_empty => std::future::pending().await,
                None => None,
            }
        }

        async fn eof(&mut self) -> Result<()> {
            self.ops.push(ChannelOp::Eof);
            Ok(())
        }

        async fn close(&mut self) -> Result<()> {
            self.ops.push(ChannelOp::Close);
            Ok(())
        }
    }

    #[test]
    fn merged_env_allows_caller_override() {
        let mut caller = BTreeMap::new();
        caller.insert("PAGER".to_string(), "less".to_string());
        let env = merged_env(&caller);
        assert_eq!("less", env["PAGER"]);
        assert_eq!("cat", env["SYSTEMD_PAGER"]);
    }

    #[test]
    fn build_full_command_prepends_cwd_and_env() {
        let mut env = BTreeMap::new();
        env.insert("FOO".to_string(), "bar".to_string());
        let full = build_full_command("echo hi", Some("/data"), &env);
        assert!(full.starts_with("cd '/data' && "), "{full}");
        assert!(full.contains("FOO='bar'"));
        assert!(full.ends_with("echo hi"));
    }

    #[test]
    fn build_full_command_quotes_cwd_with_spaces() {
        let full = build_full_command("ls", Some("/data/My Project"), &BTreeMap::new());
        assert_eq!("cd '/data/My Project' && ls", full);
    }

    #[test]
    fn build_full_command_keeps_shell_expansion_in_cwd() {
        let home = build_full_command("ls", Some("$HOME"), &BTreeMap::new());
        assert_eq!("cd $HOME && ls", home);
        let tilde = build_full_command("ls", Some("~/work"), &BTreeMap::new());
        assert_eq!("cd ~/work && ls", tilde);
    }

    #[test]
    fn build_full_command_without_cwd_has_no_prefix() {
        assert_eq!(
            "echo hi",
            build_full_command("echo hi", None, &BTreeMap::new())
        );
    }

    #[test]
    fn omitted_cwd_inherits_the_visible_terminal_directory() {
        assert_eq!(
            Some("/data/v90_ai".to_string()),
            inherit_cwd(None, Some("/data/v90_ai"))
        );
        assert_eq!(
            Some("/data/v90_ai".to_string()),
            inherit_cwd(Some("   "), Some("/data/v90_ai")),
            "空白 cwd 视同省略"
        );
    }

    #[test]
    fn explicit_cwd_wins_over_the_visible_terminal_directory() {
        assert_eq!(
            Some("/tmp".to_string()),
            inherit_cwd(Some("/tmp"), Some("/data/v90_ai"))
        );
        assert_eq!(
            Some("$HOME".to_string()),
            inherit_cwd(Some("$HOME"), Some("/data/v90_ai")),
            "显式要求 shell 展开时不能被改写成绝对路径"
        );
    }

    #[test]
    fn missing_reported_cwd_leaves_the_default_directory_alone() {
        assert_eq!(None, inherit_cwd(None, None));
        assert_eq!(None, inherit_cwd(None, Some("  ")));
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            "dffd6021bb2bd5b0af676290809ec3a53191dd81c7f70a4b28688a362182986f",
            sha256_hex(b"Hello, World!")
        );
    }

    #[test]
    fn base64_encode_matches_standard() {
        assert_eq!("aGVsbG8=", base64_encode(b"hello"));
        assert_eq!("Zm9vYmFy", base64_encode(b"foobar"));
        assert_eq!("YQ==", base64_encode(b"a"));
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!("'it'\"'\"'s'", shell_quote("it's"));
    }

    #[tokio::test]
    async fn timed_out_foreground_result_keeps_incremental_command_output() {
        let store = RemoteCommandStore::default();
        let (id, entry) = store.register_observed("ssh-1", "long-command");
        entry.push_stdout(b"first\n");
        let result = command_result(&store, &id, 123, true).expect("tracked result");

        assert_eq!(RemoteCommandStatus::Running, result.status);
        assert_eq!(Some(id), result.command_id);
        assert!(result.timed_out);
        assert_eq!("first\n", result.stdout);
    }

    #[tokio::test]
    async fn exit_status_without_close_finishes_without_waiting_for_deadline() {
        let store = RemoteCommandStore::default();
        let (id, entry) = store.register_observed("ssh-1", "docker ps -a");
        let (_cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let mut channel = FakeSshChannel {
            ops: Vec::new(),
            events: VecDeque::from([
                ChannelEvent::Data(b"CONTAINER ID\n".to_vec()),
                ChannelEvent::ExitStatus(0),
            ]),
            hang_on_empty: true,
        };

        let started = std::time::Instant::now();
        let result = run_exec_channel_with_cancel(
            &mut channel,
            "docker ps -a",
            &BTreeMap::new(),
            None,
            &mut cancel_rx,
            &entry,
        )
        .await
        .expect("ExitStatus 之后应当收尾返回");

        assert_eq!((RemoteCommandStatus::Exited, Some(0)), result);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "不该等满超时才返回（耗时 {:?}）",
            started.elapsed()
        );
        assert_eq!(
            "CONTAINER ID\n",
            store
                .output(&RemoteCommandOutputRequest {
                    command_id: id,
                    stdout_offset: 0,
                    stderr_offset: 0,
                    limit_bytes: None,
                })
                .expect("output")
                .stdout
        );
    }

    #[tokio::test]
    async fn structured_ssh_exec_closes_stdin_before_waiting_for_output() {
        let store = RemoteCommandStore::default();
        let (id, entry) = store.register_observed("ssh-1", "read value");
        let (_cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let mut channel = FakeSshChannel {
            ops: Vec::new(),
            events: VecDeque::from([
                ChannelEvent::Data(b"done\n".to_vec()),
                ChannelEvent::ExitStatus(0),
                ChannelEvent::Eof,
            ]),
            hang_on_empty: false,
        };

        let result = run_exec_channel_with_cancel(
            &mut channel,
            "read value",
            &BTreeMap::new(),
            None,
            &mut cancel_rx,
            &entry,
        )
        .await
        .expect("structured ssh exec should complete");

        assert_eq!(
            (RemoteCommandStatus::Exited, Some(0)),
            result,
            "发送 stdin EOF 后仍应收集命令退出状态"
        );
        assert_eq!(
            [
                ChannelOp::Exec("read value".to_string()),
                ChannelOp::Eof,
                ChannelOp::Recv,
                ChannelOp::Recv,
                ChannelOp::Recv,
                ChannelOp::Close,
            ],
            channel.ops.as_slice(),
            "必须在第一次等待远端事件前关闭 stdin"
        );

        let output = store
            .output(&RemoteCommandOutputRequest {
                command_id: id,
                stdout_offset: 0,
                stderr_offset: 0,
                limit_bytes: None,
            })
            .expect("command output should be available");
        assert_eq!("done\n", output.stdout);
        assert!(output.stderr.is_empty());
    }
}
