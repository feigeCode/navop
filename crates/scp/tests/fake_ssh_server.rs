// 这个端到端测试内置一个跑 `sh -c` 的假 sshd，并用 Unix 权限位还原远端文件模式，
// 因此只在 Unix 上编译；Windows 上由 `crates/scp/src` 的单元测试覆盖协议解析。
#![cfg(unix)]

//! SCP 客户端对真实 SSH 通道的端到端测试。
//!
//! 测试内置一个 in-process fake sshd：
//!
//! * `exec_request` 收到的普通 shell 命令（`ls` / `mkdir` / `rm` / `head` 等）
//!   用本机 `sh -c` 真跑，流式回传 stdout / stderr / exit-status；
//! * `scp -O -t` / `scp -O -f` 由测试实现 rcp 的 sink / source 状态机，
//!   因此上传下载真的走一遍协议字节流；
//! * `scp -O` 的能力探测直接回 modern 标记，避免依赖测试机的 scp 版本。
//!
//! 这样 `ScpClient` 的每一条路径（目录浏览、元数据、读写、增删改、上传下载）
//! 都在真实 SSH 通道上跑了一遍，而不只是盯着假通道的字节。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, ChannelOpenHandle, Server as _, Session};
use russh::{ChannelId, MethodSet};
use scp::ScpClient;
use sftp::RemoteFileClient;
use ssh::{HostKeyVerifier, SshAuth, SshConnectConfig};
use tokio::net::TcpListener;

const USERNAME: &str = "tester";
const PASSWORD: &str = "saved-password";
const SCP_MARKER_MODERN: &str = "@@navop-scp=modern";

/// fake sshd 记录下来的远端命令，用于断言命令构造。
#[derive(Default)]
struct ServerLog {
    commands: Vec<String>,
}

#[derive(Clone)]
struct FakeScpServer {
    root: PathBuf,
    log: Arc<Mutex<ServerLog>>,
    /// 模拟「探测认为支持 `-O`、实际带 `-O` 却什么都不打印就退出」的 scp。
    reject_modern: bool,
}

impl FakeScpServer {
    fn commands(&self) -> Vec<String> {
        self.log.lock().expect("log lock").commands.clone()
    }
}

impl russh::server::Server for FakeScpServer {
    type Handler = FakeScpHandler;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self::Handler {
        FakeScpHandler {
            root: self.root.clone(),
            log: self.log.clone(),
            reject_modern: self.reject_modern,
            channels: HashMap::new(),
        }
    }
}

/// 每个会话通道的状态：普通命令无状态，sink / source 需要跨 `data` 回调保持状态。
enum ChannelState {
    /// 普通 shell 命令：子进程已起，等客户端把 stdin 喂完再收尾。
    Command(CommandState),
    Sink(SinkState),
    Source(SourceState),
}

struct CommandState {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
}

struct SinkState {
    dir: PathBuf,
    buffer: Vec<u8>,
    pending: Option<PendingFile>,
}

struct PendingFile {
    mode: u32,
    size: u64,
    name: String,
    data: Vec<u8>,
    end_marker_seen: bool,
}

struct SourceState {
    path: PathBuf,
    phase: SourcePhase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourcePhase {
    /// 等客户端发来的握手 ack。
    AwaitHandshake,
    /// 等客户端对 `C` 记录的 ack。
    AwaitRecordAck,
    /// 等客户端对文件数据结束的 ack。
    AwaitEndAck,
}

/// 处理过程中要对通道做的动作，攒起来再统一发给客户端。
enum Action {
    Ack,
    Data(Vec<u8>),
    Finish(u32),
}

struct FakeScpHandler {
    root: PathBuf,
    log: Arc<Mutex<ServerLog>>,
    reject_modern: bool,
    channels: HashMap<u32, ChannelState>,
}

impl russh::server::Handler for FakeScpHandler {
    type Error = anyhow::Error;

    async fn auth_none(&mut self, _: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::reject())
    }

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<russh::server::Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).to_string();
        self.log
            .lock()
            .expect("log lock")
            .commands
            .push(command.clone());
        session.channel_success(channel)?;

        let id = channel.number();
        if command.contains("scp -O 2>&1") {
            // 能力探测：固定回 modern，保证测试与测试机的 scp 版本无关。
            session.data(channel, format!("{SCP_MARKER_MODERN}\n").into_bytes())?;
            finish_channel(session, channel, 0)?;
            return Ok(());
        }
        if self.reject_modern && command.starts_with("scp") && command.contains(" -O ") {
            // 静默失败：不写 stdout、不写 stderr，直接以非零退出码关通道。
            finish_channel(session, channel, 1)?;
            return Ok(());
        }
        if let Some(target) = scp_target(&command, 't') {
            // fake sshd 与客户端同机：远端路径就是本机路径，直接当目录用。
            let dir = PathBuf::from(&target);
            let mut state = SinkState {
                dir,
                buffer: Vec::new(),
                pending: None,
            };
            // sink 启动后立刻发握手 ack。
            apply_actions(session, channel, &mut state, vec![Action::Ack])?;
            self.channels.insert(id, ChannelState::Sink(state));
            return Ok(());
        }
        if let Some(target) = scp_target(&command, 'f') {
            self.channels.insert(
                id,
                ChannelState::Source(SourceState {
                    path: PathBuf::from(&target),
                    phase: SourcePhase::AwaitHandshake,
                }),
            );
            return Ok(());
        }

        // 普通 shell 命令：起子进程，stdin / stdout 与 SSH 通道对接，
        // 等客户端发完数据并关闭写端后再回传输出与退出码。
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(&command)
            .current_dir(&self.root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        self.channels
            .insert(id, ChannelState::Command(CommandState { child, stdin }));
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let id = channel.number();
        let Some(state) = self.channels.get_mut(&id) else {
            return Ok(());
        };
        let mut actions = Vec::new();
        match state {
            ChannelState::Command(command) => {
                if let Some(stdin) = command.stdin.as_mut() {
                    use std::io::Write as _;
                    stdin.write_all(data)?;
                }
                return Ok(());
            }
            ChannelState::Sink(sink) => feed_sink(sink, data, &mut actions)?,
            ChannelState::Source(source) => feed_source(source, data, &mut actions)?,
        }
        match state {
            ChannelState::Sink(sink) => apply_actions(session, channel, sink, actions)?,
            ChannelState::Source(_) => {
                apply_source_actions(session, channel, actions)?;
            }
            ChannelState::Command(_) => {}
        }
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(state) = self.channels.remove(&channel.number()) else {
            return Ok(());
        };
        match state {
            // 上传方向：客户端发完数据后关闭写端，这里收尾。
            ChannelState::Sink(_) => finish_channel(session, channel, 0)?,
            // 命令方向：关掉子进程的 stdin，等它退出后回传输出。
            ChannelState::Command(mut command) => {
                command.stdin.take();
                let output = command.child.wait_with_output()?;
                if !output.stdout.is_empty() {
                    session.data(channel, output.stdout)?;
                }
                if !output.stderr.is_empty() {
                    session.extended_data(channel, 1, output.stderr)?;
                }
                let status = output.status.code().unwrap_or(1).max(0) as u32;
                finish_channel(session, channel, status)?;
            }
            ChannelState::Source(_) => {}
        }
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel.number());
        Ok(())
    }
}

/// 从 `scp -O -t <目标>` 里取出方向字符和目标路径。
///
/// 只认真正以 `scp` 开头的命令，避免把 `mv -f` 之类的参数误判成 scp 方向。
fn scp_target(command: &str, direction: char) -> Option<String> {
    let command = command.trim();
    let mut parts = command.split_whitespace();
    if parts.next()? != "scp" {
        return None;
    }
    let mut seen_direction = false;
    for part in parts {
        if !seen_direction {
            if part == format!("-{direction}") {
                seen_direction = true;
            }
        } else if part != "--" {
            return Some(unquote(part));
        }
    }
    None
}

/// 还原 `shell_quote` 的单引号转义。
fn unquote(value: &str) -> String {
    value
        .trim_matches('\'')
        .replace("'\\''", "'")
        .replace("'\''", "'")
}

fn finish_channel(session: &mut Session, channel: ChannelId, status: u32) -> anyhow::Result<()> {
    session.exit_status_request(channel, status)?;
    let _ = session.eof(channel);
    let _ = session.close(channel);
    Ok(())
}

fn apply_actions(
    session: &mut Session,
    channel: ChannelId,
    sink: &mut SinkState,
    actions: Vec<Action>,
) -> anyhow::Result<()> {
    for action in actions {
        match action {
            Action::Ack => {
                session.data(channel, vec![0u8])?;
            }
            Action::Data(bytes) => {
                session.data(channel, bytes)?;
            }
            Action::Finish(status) => {
                // 上传收尾由 channel_eof 负责，这里只处理异常退出。
                let _ = sink;
                finish_channel(session, channel, status)?;
            }
        }
    }
    Ok(())
}

fn apply_source_actions(
    session: &mut Session,
    channel: ChannelId,
    actions: Vec<Action>,
) -> anyhow::Result<()> {
    for action in actions {
        match action {
            Action::Ack => {
                session.data(channel, vec![0u8])?;
            }
            Action::Data(bytes) => {
                session.data(channel, bytes)?;
            }
            Action::Finish(status) => finish_channel(session, channel, status)?,
        }
    }
    Ok(())
}

/// 处理上传方向（sink）的输入：`C` 记录 → 文件数据 → 结束符。
fn feed_sink(sink: &mut SinkState, input: &[u8], actions: &mut Vec<Action>) -> anyhow::Result<()> {
    sink.buffer.extend_from_slice(input);
    loop {
        if sink.pending.is_some() {
            let (size, received) = {
                let file = sink.pending.as_ref().expect("pending file");
                (file.size, file.data.len() as u64)
            };
            if received < size {
                let want = (size - received) as usize;
                let take = want.min(sink.buffer.len());
                if take == 0 {
                    return Ok(());
                }
                let chunk: Vec<u8> = sink.buffer.drain(..take).collect();
                sink.pending
                    .as_mut()
                    .expect("pending file")
                    .data
                    .extend_from_slice(&chunk);
                continue;
            }
            let ended = sink.pending.as_ref().expect("pending file").end_marker_seen;
            if ended {
                let file = sink.pending.take().expect("pending file");
                let target = sink.dir.join(&file.name);
                std::fs::write(&target, &file.data)?;
                let _ = std::fs::set_permissions(
                    &target,
                    std::os::unix::fs::PermissionsExt::from_mode(file.mode & 0o7777),
                );
                actions.push(Action::Ack);
                continue;
            }
            if sink.buffer.is_empty() {
                return Ok(());
            }
            let marker = sink.buffer.remove(0);
            if marker != 0 {
                anyhow::bail!("上传的文件数据缺少结束符，收到 {marker}");
            }
            sink.pending.as_mut().expect("pending file").end_marker_seen = true;
            continue;
        }

        let Some(position) = sink.buffer.iter().position(|byte| *byte == b'\n') else {
            return Ok(());
        };
        let line: Vec<u8> = sink.buffer.drain(..=position).collect();
        let line = String::from_utf8_lossy(&line[..line.len() - 1]).to_string();
        let (mode, size, name) = scp::parse_c_record(&line)?;
        sink.pending = Some(PendingFile {
            mode,
            size,
            name,
            data: Vec::new(),
            end_marker_seen: false,
        });
        actions.push(Action::Ack);
    }
}

/// 处理下载方向（source）的输入：握手 ack → 记录 ack → 结束 ack。
fn feed_source(
    source: &mut SourceState,
    input: &[u8],
    actions: &mut Vec<Action>,
) -> anyhow::Result<()> {
    for byte in input {
        if *byte != 0 {
            anyhow::bail!("下载方向收到非 ack 字节：{byte}");
        }
        match source.phase {
            SourcePhase::AwaitHandshake => {
                let data = std::fs::read(&source.path)?;
                let name = source
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".to_string());
                actions.push(Action::Data(
                    format!("C0644 {} {name}\n", data.len()).into_bytes(),
                ));
                source.phase = SourcePhase::AwaitRecordAck;
            }
            SourcePhase::AwaitRecordAck => {
                let data = std::fs::read(&source.path)?;
                actions.push(Action::Data(data));
                actions.push(Action::Data(vec![0u8]));
                source.phase = SourcePhase::AwaitEndAck;
            }
            SourcePhase::AwaitEndAck => {
                actions.push(Action::Finish(0));
                source.phase = SourcePhase::AwaitEndAck;
            }
        }
    }
    Ok(())
}

fn connect_config(address: std::net::SocketAddr) -> SshConnectConfig {
    SshConnectConfig {
        host: address.ip().to_string(),
        port: address.port(),
        username: USERNAME.to_string(),
        auth: SshAuth::Password(PASSWORD.to_string()),
        timeout: Some(Duration::from_secs(10)),
        keepalive_interval: None,
        keepalive_max: None,
        jump_server: None,
        proxy: None,
        keyboard_interactive_responder: None,
        host_key_verifier: HostKeyVerifier::insecure(),
        x11_forwarding: false,
        allow_legacy_algorithms: false,
        forward_agent: false,
        agent_identities: Vec::new(),
        proxy_command: None,
    }
}

async fn start_server(
    root: PathBuf,
    reject_modern: bool,
) -> (
    std::net::SocketAddr,
    FakeScpServer,
    tokio::task::JoinHandle<()>,
) {
    let socket = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("fake SCP server should bind");
    let address = socket.local_addr().expect("server address");
    let server = FakeScpServer {
        root,
        log: Arc::new(Mutex::new(ServerLog::default())),
        reject_modern,
    };
    let config = Arc::new(russh::server::Config {
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        methods: MethodSet::from(&[russh::MethodKind::Password][..]),
        keys: vec![
            PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
                .expect("test host key should be generated"),
        ],
        ..Default::default()
    });
    let mut running = server.clone();
    let task = tokio::spawn(async move {
        let _ = running.run_on_socket(config, &socket).await;
    });
    (address, server, task)
}

#[tokio::test(flavor = "multi_thread")]
async fn scp_client_round_trips_over_real_ssh_channel() {
    let workspace = tempfile::tempdir().expect("temp dir");
    let root = workspace.path().to_path_buf();
    let remote = root.join("remote");
    std::fs::create_dir_all(&remote).expect("remote dir");
    std::fs::write(remote.join("existing.txt"), b"hello scp").expect("seed file");
    std::fs::create_dir_all(remote.join("nested")).expect("nested dir");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(remote.join("nested"), remote.join("dir_link"))
            .expect("dir symlink");
        std::os::unix::fs::symlink(remote.join("existing.txt"), remote.join("file_link"))
            .expect("file symlink");
    }
    let local_file = root.join("upload.txt");
    std::fs::write(&local_file, b"uploaded through scp").expect("local file");

    let (address, server, task) = start_server(root.clone(), false).await;
    let mut client = ScpClient::connect(connect_config(address))
        .await
        .expect("SCP 客户端应能连接 fake sshd");
    assert!(
        client.capability().available,
        "fake sshd 的 scp 探测应返回可用"
    );

    // realpath：目录本身。
    let real = client
        .realpath(remote.to_string_lossy().as_ref())
        .await
        .expect("realpath");
    assert!(
        real.ends_with("/remote"),
        "realpath 应解析到远端目录：{real}"
    );

    // 目录浏览：ls 输出由本机真跑生成。
    let entries = client
        .list_dir(&format!("{}/remote", root.display()))
        .await
        .expect("list_dir");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert!(
        names.contains(&"existing.txt"),
        "目录列表应包含文件：{names:?}"
    );
    assert!(names.contains(&"nested"), "目录列表应包含子目录：{names:?}");
    let existing = entries
        .iter()
        .find(|entry| entry.name == "existing.txt")
        .expect("existing.txt");
    assert_eq!(existing.size, 9);
    assert!(!existing.is_dir);

    // issue #782：指向目录的符号链接要能识别目标类型供文件管理器双击进入；
    // is_dir 保持 lstat 语义，避免写操作把链接当真实目录递归。
    #[cfg(unix)]
    {
        let dir_link = entries
            .iter()
            .find(|entry| entry.name == "dir_link")
            .expect("dir_link");
        assert!(!dir_link.is_dir);
        assert!(dir_link.is_symlink);
        assert!(dir_link.is_symlink_to_dir);
        assert!(dir_link.is_browsable_dir());

        let file_link = entries
            .iter()
            .find(|entry| entry.name == "file_link")
            .expect("file_link");
        assert!(file_link.is_symlink);
        assert!(!file_link.is_symlink_to_dir);
        assert!(!file_link.is_browsable_dir());
    }

    // 元数据。
    let metadata = client
        .stat(&format!("{}/remote/existing.txt", root.display()))
        .await
        .expect("stat")
        .expect("文件应存在");
    assert_eq!(metadata.size, 9);
    assert!(!metadata.is_dir);
    assert!(
        client
            .stat(&format!("{}/remote/missing.txt", root.display()))
            .await
            .expect("stat missing")
            .is_none(),
        "不存在的路径应返回 None"
    );

    // 读文件。
    let content = client
        .read_file(&format!("{}/remote/existing.txt", root.display()), 64)
        .await
        .expect("read_file");
    assert_eq!(content, b"hello scp");

    // 写文件。
    let written = format!("{}/remote/written.txt", root.display());
    client
        .write_file(&written, b"written through exec")
        .await
        .expect("write_file");
    assert_eq!(
        std::fs::read(&written).expect("written file"),
        b"written through exec"
    );

    // 建目录、改名、chmod、删除。
    let created = format!("{}/remote/created", root.display());
    client.mkdir(&created).await.expect("mkdir");
    assert!(Path::new(&created).is_dir());
    let renamed = format!("{}/remote/renamed.txt", root.display());
    client.rename(&written, &renamed).await.expect("rename");
    assert!(Path::new(&renamed).is_file());
    client.chmod(&renamed, 0o600).await.expect("chmod");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&renamed)
            .expect("chmod metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "chmod 应生效");
    }
    client.delete(&created, true).await.expect("delete dir");
    assert!(!Path::new(&created).exists());

    // 上传：走 rcp 的 sink 协议。
    let upload_target = format!("{}/remote/upload.txt", root.display());
    client
        .upload_with_progress(
            local_file.to_string_lossy().as_ref(),
            &upload_target,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Box::new(|_| {}),
        )
        .await
        .expect("upload_with_progress");
    assert_eq!(
        std::fs::read(remote.join("upload.txt")).expect("uploaded file"),
        b"uploaded through scp"
    );

    // 下载：走 rcp 的 source 协议。
    let download_target = root.join("downloaded.txt");
    client
        .download_with_progress(
            &format!("{}/remote/existing.txt", root.display()),
            download_target.to_string_lossy().as_ref(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Box::new(|_| {}),
        )
        .await
        .expect("download_with_progress");
    assert_eq!(
        std::fs::read(&download_target).expect("downloaded file"),
        b"hello scp"
    );

    // 命令构造：上传必须带 `-O -t`，下载必须带 `-O -f`。
    let commands = server.commands();
    assert!(
        commands.iter().any(|command| command.contains("-O -t")),
        "上传应使用 scp -O -t：{commands:?}"
    );
    assert!(
        commands.iter().any(|command| command.contains("-O -f")),
        "下载应使用 scp -O -f：{commands:?}"
    );

    client.disconnect().await.expect("disconnect");
    task.abort();
}

/// 远端 scp 被探测成「支持 -O」，但真正带 -O 传输时静默退出：
/// 客户端应当自动退回旧语法重试，并把探测结论修正过来。
#[tokio::test(flavor = "multi_thread")]
async fn scp_client_falls_back_to_legacy_syntax_when_modern_scp_silently_fails() {
    let workspace = tempfile::tempdir().expect("temp dir");
    let root = workspace.path().to_path_buf();
    let remote = root.join("remote");
    std::fs::create_dir_all(&remote).expect("remote dir");
    std::fs::write(remote.join("payload.txt"), b"legacy fallback").expect("seed file");
    let download_target = root.join("payload-downloaded.txt");

    let (address, server, task) = start_server(root.clone(), true).await;
    let mut client = ScpClient::connect(connect_config(address))
        .await
        .expect("SCP 客户端应能连接 fake sshd");
    // 探测阶段只跑了 `scp -O`，所以此刻仍认为远端支持 -O。
    assert!(!client.capability().force_legacy);

    client
        .download_with_progress(
            &format!("{}/remote/payload.txt", root.display()),
            download_target.to_string_lossy().as_ref(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Box::new(|_| {}),
        )
        .await
        .expect("下载应在旧语法回退后成功");
    assert_eq!(
        std::fs::read(&download_target).expect("downloaded file"),
        b"legacy fallback"
    );
    // 回退成功之后客户端记住结论，后续不再先用 -O 试错。
    assert!(client.capability().force_legacy);

    let commands = server.commands();
    assert!(
        commands.iter().any(|command| command.contains("scp -O -f")),
        "首次尝试应带 -O：{commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|command| command.starts_with("scp -f") || command.contains("scp -f ")),
        "回退应使用旧语法：{commands:?}"
    );

    client.disconnect().await.expect("disconnect");
    task.abort();
}
