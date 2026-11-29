//! SCP（rcp 协议）单文件上传 / 下载。
//!
//! 协议要点（对齐 OpenSSH `scp.c` 的 `sink()` / `source()`）：
//!
//! * 上传 = 远端跑 `scp -t <目标目录>`（sink）：先读它的握手 ack，再发
//!   `C{04o} {size} {name}\n`，读 ack，发数据，发 `\0`，读 ack。
//! * 下载 = 远端跑 `scp -f <路径>`（source）：本地先发握手 ack，读 `C` 记录，
//!   回 ack，读 `size` 字节 + 结束符 `\0`，回 ack。
//! * ack 为单个 `\0`；`\x01` / `\x02` 后面跟一行消息，分别是告警与致命错误。
//! * OpenSSH 9.0 起 `scp` 默认走 SFTP，必须显式 `-O` 才回到 rcp 协议；
//!   老版本没有 `-O`，所以命令由连接时探测的结果决定。
//!
//! 目录不做 `D`/`E` 递归记录：逐文件走单文件协议，目录由 shell 命令创建，
//! 与 FTP 实现保持同一套语义（`upload_dir_with_progress` = 把本地目录内容
//! 放进远端目录）。

use crate::command::{is_valid_record_name, shell_quote};
use crate::exec::{ensure_not_cancelled, next_event};
use anyhow::{Result, anyhow, bail};
use sftp::{ProgressCallback, TransferProgress};
use ssh::{ChannelEvent, SshChannel};
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 单个数据分块大小。
const CHUNK_SIZE: usize = 32 * 1024;
/// 进度回调的节流间隔。
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// 协议记录行的长度上限（文件名理论上是 PATH_MAX 级别）。
const MAX_RECORD_LINE: usize = 8 * 1024;

/// 远端 scp 还没吐完协议数据就关闭了通道。
///
/// 这是唯一值得「换协议版本重试」的失败：能力探测要把只认老语法的 `scp`
/// 认出来，但个别实现遇到不认识的 `-O` 会一声不吭地退出。上层据此用
/// 旧语法重试一次，并把探测结论修正过来。
#[derive(Debug)]
pub(crate) struct ChannelClosedEarly;

impl std::fmt::Display for ChannelClosedEarly {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "远端 scp 在协议未完成时关闭了通道")
    }
}

impl std::error::Error for ChannelClosedEarly {}

/// 判断失败是不是「远端 scp 没起来」导致的提前关闭。
pub(crate) fn is_channel_closed_early(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<ChannelClosedEarly>())
}

/// SCP 远端命令的构造器。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScpCommands {
    /// 远端 `scp` 不支持 `-O`（OpenSSH < 9.0 或兼容实现）。
    pub force_legacy: bool,
}

impl ScpCommands {
    /// 上传：远端 sink，目标是目录。
    pub(crate) fn sink(&self, remote_dir: &str) -> String {
        self.build('t', remote_dir)
    }

    /// 下载：远端 source，目标是单个路径。
    pub(crate) fn source(&self, remote_path: &str) -> String {
        self.build('f', remote_path)
    }

    fn build(&self, direction: char, target: &str) -> String {
        let mut command = String::from("scp");
        if !self.force_legacy {
            // rcp 协议只在老 `scp` 里是默认行为；新版本要用 -O 显式回退。
            command.push_str(" -O");
        }
        command.push(' ');
        command.push('-');
        command.push(direction);
        command.push_str(" -- ");
        command.push_str(&scp_argument(target));
        command
    }
}

/// SCP 的目标参数：`scp` 没有普遍可靠的 `--` 支持，用 `./` 前缀规避 `-` 开头的路径。
fn scp_argument(path: &str) -> String {
    let normalized = if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    };
    shell_quote(&normalized)
}

/// 带缓冲读写的 SCP 通道。
pub(crate) struct ScpStream<'a, C: SshChannel + ?Sized> {
    channel: &'a mut C,
    pending: VecDeque<u8>,
    stderr: String,
    exit_status: Option<u32>,
    /// 当前传输执行的远端命令，失败时要带进错误信息。
    command: String,
    /// 已经从远端收到的协议字节数，用于说明卡在哪一步。
    received: usize,
}

impl<'a, C: SshChannel + ?Sized> ScpStream<'a, C> {
    pub(crate) fn new(channel: &'a mut C) -> Self {
        Self {
            channel,
            pending: VecDeque::new(),
            stderr: String::new(),
            exit_status: None,
            command: String::new(),
            received: 0,
        }
    }

    pub(crate) async fn exec(&mut self, command: &str) -> Result<()> {
        self.command = command.to_string();
        tracing::debug!(command, "运行远端 scp 命令");
        self.channel.exec(command).await
    }

    pub(crate) async fn send(&mut self, data: &[u8], cancelled: &AtomicBool) -> Result<()> {
        ensure_not_cancelled(cancelled)?;
        self.channel.send_data(data).await
    }

    /// 保证缓冲区里有字节可读；通道提前关闭时给出协议错误。
    async fn fill(&mut self, cancelled: &AtomicBool) -> Result<()> {
        while self.pending.is_empty() {
            match next_event(self.channel, cancelled).await? {
                Some(ChannelEvent::Data(data)) => {
                    self.received += data.len();
                    self.pending.extend(data);
                }
                // 标准里 stderr 是 ext=1，但个别服务端会用别的编号下发错误
                // 文本；宁可多收进诊断信息，也不要让失败原因凭空消失。
                Some(ChannelEvent::ExtendedData { data, .. }) => self.append_stderr(&data),
                Some(ChannelEvent::ExitStatus(status)) => self.exit_status = Some(status),
                Some(ChannelEvent::ExitSignal { signal_name, .. }) => {
                    bail!(
                        "远端 scp 被信号中断：{signal_name}（命令 `{}`）",
                        self.command
                    );
                }
                Some(ChannelEvent::Eof) => {}
                Some(ChannelEvent::Close) | None => {
                    return Err(
                        anyhow::Error::new(ChannelClosedEarly).context(self.closed_detail())
                    );
                }
            }
        }
        Ok(())
    }

    fn append_stderr(&mut self, data: &[u8]) {
        self.stderr.push_str(&String::from_utf8_lossy(data));
    }

    /// 提前关闭时的完整现场描述：命令、退出码、已收字节、stderr。
    fn closed_detail(&self) -> String {
        let mut detail = format!("远端 scp 在协议未完成时关闭了通道（命令 `{}`", self.command);
        match self.exit_status {
            Some(status) => detail.push_str(&format!("，退出码 {status}")),
            None => detail.push_str("，没有收到退出码"),
        }
        detail.push_str(&format!("，已收到 {} 字节协议数据", self.received));
        let stderr = self.stderr.trim();
        if stderr.is_empty() {
            detail.push_str("，stderr 为空");
        } else {
            detail.push_str(&format!("，stderr：{stderr}"));
        }
        detail.push('）');
        detail
    }

    /// 当前传输执行的远端命令。
    pub(crate) fn command(&self) -> &str {
        &self.command
    }

    fn stderr_suffix(&self) -> String {
        let stderr = self.stderr.trim();
        if stderr.is_empty() {
            String::new()
        } else {
            format!("：{stderr}")
        }
    }

    pub(crate) async fn read_byte(&mut self, cancelled: &AtomicBool) -> Result<u8> {
        self.fill(cancelled).await?;
        self.pending
            .pop_front()
            .ok_or_else(|| anyhow!("scp 缓冲区意外为空"))
    }

    async fn read_exact(&mut self, len: usize, cancelled: &AtomicBool) -> Result<Vec<u8>> {
        let mut output = Vec::with_capacity(len);
        while output.len() < len {
            self.fill(cancelled).await?;
            let take = (len - output.len()).min(self.pending.len());
            output.extend(self.pending.drain(..take));
        }
        Ok(output)
    }

    /// 读一个 ack：`\0` 成功，`\x01` / `\x02` 带一行错误信息。
    pub(crate) async fn read_ack(&mut self, cancelled: &AtomicBool) -> Result<()> {
        match self.read_byte(cancelled).await? {
            0 => Ok(()),
            error @ (1 | 2) => {
                let message = self.read_line(cancelled).await?;
                if error == 2 {
                    bail!("远端 scp 致命错误：{message}（命令 `{}`）", self.command);
                }
                bail!("远端 scp 报告错误：{message}（命令 `{}`）", self.command);
            }
            other => bail!(
                "远端 scp 返回了意外的 ack 字节 0x{other:02x}（命令 `{}`）",
                self.command
            ),
        }
    }

    /// 读一条以 `\n` 结尾的协议记录（去掉换行）。
    pub(crate) async fn read_line(&mut self, cancelled: &AtomicBool) -> Result<String> {
        let mut bytes = Vec::new();
        loop {
            let byte = self.read_byte(cancelled).await?;
            if byte == b'\n' {
                break;
            }
            if bytes.len() >= MAX_RECORD_LINE {
                bail!("远端 scp 记录行超过 {MAX_RECORD_LINE} 字节");
            }
            bytes.push(byte);
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// 结束会话：关 stdin，排空剩余事件，校验退出码。
    pub(crate) async fn finish(&mut self, _cancelled: &AtomicBool) -> Result<()> {
        let _ = self.channel.eof().await;
        loop {
            match tokio::time::timeout(Duration::from_secs(2), self.channel.recv()).await {
                Ok(Some(ChannelEvent::ExitStatus(status))) => self.exit_status = Some(status),
                Ok(Some(ChannelEvent::ExtendedData { ext: 1, data })) => {
                    self.append_stderr(&data);
                }
                Ok(Some(ChannelEvent::Close)) | Ok(None) => break,
                Ok(Some(_)) => {}
                // 远端迟迟不关通道时不阻塞调用方，按已有退出码判断。
                Err(_) => break,
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(1), self.channel.close()).await;
        match self.exit_status {
            Some(0) => Ok(()),
            Some(code) => Err(anyhow!(
                "远端 scp 退出码 {code}（命令 `{}`）{}",
                self.command,
                self.stderr_suffix()
            )),
            None => Ok(()),
        }
    }
}

/// 解析 `C{04o} {size} {name}` 记录。
pub fn parse_c_record(line: &str) -> Result<(u32, u64, String)> {
    let Some(rest) = line.strip_prefix('C') else {
        bail!("期望 C 记录，收到：{line}");
    };
    let (mode_text, rest) = rest
        .split_once(' ')
        .ok_or_else(|| anyhow!("C 记录的权限字段缺失：{line}"))?;
    let mode = u32::from_str_radix(mode_text, 8)
        .map_err(|_| anyhow!("C 记录的权限字段非法：{mode_text}"))?;
    let (size_text, name) = rest
        .split_once(' ')
        .ok_or_else(|| anyhow!("C 记录缺少数名字段：{line}"))?;
    let size: u64 = size_text
        .parse()
        .map_err(|_| anyhow!("C 记录的文件大小非法：{size_text}"))?;
    if !is_valid_record_name(name) {
        bail!("远端 scp 返回了非法文件名：{name:?}");
    }
    Ok((mode & 0o7777, size, name.to_string()))
}

/// 读取本地文件权限位；非 Unix 平台退化为 0644（远端会按 umask 处理）。
fn local_file_mode(metadata: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0o644
    }
}

/// 上传单个文件到 `remote_dir/remote_name`。
pub(crate) async fn upload_file_on_channel<C: SshChannel + ?Sized>(
    channel: &mut C,
    commands: ScpCommands,
    local_path: &str,
    remote_dir: &str,
    remote_name: &str,
    progress: &ProgressCallback,
    cancelled: &AtomicBool,
) -> Result<()> {
    if !is_valid_record_name(remote_name) {
        bail!("目标文件名不能作为 scp 记录名：{remote_name:?}");
    }
    let metadata = std::fs::metadata(local_path)?;
    if metadata.is_dir() {
        bail!("上传单个文件时目标不是文件：{local_path}");
    }
    let size = metadata.len();
    let mode = local_file_mode(&metadata);

    let mut local = tokio::fs::File::open(local_path).await?;
    let mut stream = ScpStream::new(channel);
    stream.exec(&commands.sink(remote_dir)).await?;
    // sink 启动后先发握手 ack。
    stream.read_ack(cancelled).await?;
    stream
        .send(
            format!("C{mode:04o} {size} {remote_name}\n").as_bytes(),
            cancelled,
        )
        .await?;
    stream.read_ack(cancelled).await?;

    let started = Instant::now();
    let mut last_emit = Instant::now();
    let mut sent = 0u64;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    while sent < size {
        ensure_not_cancelled(cancelled)?;
        let want = ((size - sent) as usize).min(buffer.len());
        let read = local.read(&mut buffer[..want]).await?;
        if read == 0 {
            bail!("本地文件在上传过程中被截断：{local_path}");
        }
        stream.send(&buffer[..read], cancelled).await?;
        sent += read as u64;
        if last_emit.elapsed() >= PROGRESS_INTERVAL {
            last_emit = Instant::now();
            emit_dir_progress(progress, sent, size, remote_name, started);
        }
    }
    // 数据结束符：sink 读完 size 字节后紧接着读这个 `\0`。
    stream.send(&[0u8], cancelled).await?;
    stream.read_ack(cancelled).await?;
    emit_dir_progress(progress, sent, size, remote_name, started);
    stream.finish(cancelled).await
}

fn emit_dir_progress(
    progress: &ProgressCallback,
    transferred: u64,
    total: u64,
    file: &str,
    started: Instant,
) {
    let seconds = started.elapsed().as_secs_f64().max(0.001);
    progress(TransferProgress {
        transferred,
        total,
        speed: transferred as f64 / seconds,
        current_file: Some(file.to_string()),
        current_file_transferred: transferred,
        current_file_total: total,
    });
}

/// 下载 `remote_path` 到本地 `local_path`。
pub(crate) async fn download_file_on_channel<C: SshChannel + ?Sized>(
    channel: &mut C,
    commands: ScpCommands,
    remote_path: &str,
    local_path: &str,
    progress: &ProgressCallback,
    cancelled: &AtomicBool,
) -> Result<()> {
    let mut stream = ScpStream::new(channel);
    stream.exec(&commands.source(remote_path)).await?;
    // 本地扮演 sink：先发握手 ack，远端 source 发送 C 记录后会读它。
    stream.send(&[0u8], cancelled).await?;

    let mut record = stream.read_line(cancelled).await?;
    // 远端若带时间戳记录（`T...`），回 ack 后继续读真正的记录。
    while record.starts_with('T') {
        stream.send(&[0u8], cancelled).await?;
        record = stream.read_line(cancelled).await?;
    }
    let (mode, size, name) = parse_c_record(&record)
        .map_err(|error| anyhow!("{error}（命令 `{}`）", stream.command()))?;

    if let Some(parent) = std::path::Path::new(local_path).parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let mut local = tokio::fs::File::create(local_path).await?;
    stream.send(&[0u8], cancelled).await?;

    let started = Instant::now();
    let mut last_emit = Instant::now();
    let mut received = 0u64;
    while received < size {
        ensure_not_cancelled(cancelled)?;
        let want = ((size - received) as usize).min(CHUNK_SIZE);
        let chunk = stream.read_exact(want, cancelled).await?;
        local.write_all(&chunk).await?;
        received += chunk.len() as u64;
        if last_emit.elapsed() >= PROGRESS_INTERVAL {
            last_emit = Instant::now();
            emit_dir_progress(progress, received, size, &name, started);
        }
    }
    local.flush().await?;
    local.shutdown().await.ok();

    // 结束符必须存在，否则说明远端提前截断。
    if stream.read_byte(cancelled).await? != 0 {
        bail!(
            "远端 scp 的文件数据缺少结束符（命令 `{}`）",
            stream.command()
        );
    }
    stream.send(&[0u8], cancelled).await?;
    emit_dir_progress(progress, received, size, &name, started);

    set_local_mode(local_path, mode);
    stream.finish(cancelled).await
}

fn set_local_mode(local_path: &str, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if mode != 0 {
            let _ = std::fs::set_permissions(
                local_path,
                std::fs::Permissions::from_mode(mode & 0o7777),
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (local_path, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssh::{ChannelEvent, PtyConfig, SshChannel};
    use std::collections::VecDeque;

    /// 预置事件序列的假通道：只按顺序交付事件，并记录客户端发出的字节。
    struct FakeChannel {
        events: VecDeque<ChannelEvent>,
        sent: Vec<u8>,
        commands: Vec<String>,
    }

    impl FakeChannel {
        fn new(events: Vec<ChannelEvent>) -> Self {
            Self {
                events: events.into(),
                sent: Vec::new(),
                commands: Vec::new(),
            }
        }

        fn sent_text(&self) -> String {
            String::from_utf8_lossy(&self.sent).into_owned()
        }
    }

    #[async_trait::async_trait]
    impl SshChannel for FakeChannel {
        async fn request_pty(&mut self, _config: &PtyConfig) -> Result<()> {
            Ok(())
        }

        async fn exec(&mut self, command: &str) -> Result<()> {
            self.commands.push(command.to_string());
            Ok(())
        }

        async fn request_shell(&mut self) -> Result<()> {
            Ok(())
        }

        async fn set_env(&mut self, _name: &str, _value: &str) -> Result<()> {
            Ok(())
        }

        async fn send_data(&mut self, data: &[u8]) -> Result<()> {
            self.sent.extend_from_slice(data);
            Ok(())
        }

        async fn resize_pty(&mut self, _width: u32, _height: u32) -> Result<()> {
            Ok(())
        }

        async fn recv(&mut self) -> Option<ChannelEvent> {
            self.events.pop_front()
        }

        async fn eof(&mut self) -> Result<()> {
            Ok(())
        }

        async fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn silent_progress() -> ProgressCallback {
        Box::new(|_progress: TransferProgress| {})
    }

    fn not_cancelled() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[tokio::test]
    async fn upload_sends_c_record_data_and_terminator() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("a.txt");
        std::fs::write(&local, b"hello").unwrap();

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(vec![0]),
            ChannelEvent::Data(vec![0]),
            ChannelEvent::Data(vec![0]),
            ChannelEvent::ExitStatus(0),
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        upload_file_on_channel(
            &mut channel,
            ScpCommands {
                force_legacy: false,
            },
            local.to_str().unwrap(),
            "/srv",
            "a.txt",
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap();

        assert_eq!(channel.commands, vec!["scp -O -t -- /srv".to_string()]);
        let sent = channel.sent_text();
        assert!(
            sent.starts_with('C'),
            "record should start with C: {sent:?}"
        );
        assert!(
            sent.ends_with(" 5 a.txt\nhello\u{0}"),
            "unexpected payload: {sent:?}"
        );
    }

    #[tokio::test]
    async fn upload_reports_remote_error_ack() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("a.txt");
        std::fs::write(&local, b"hello").unwrap();

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(vec![1]),
            ChannelEvent::Data(b"scp: /srv: No such file or directory\n".to_vec()),
        ]);
        let progress = silent_progress();
        let error = upload_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            local.to_str().unwrap(),
            "/srv",
            "a.txt",
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap_err();

        assert!(
            error.to_string().contains("No such file or directory"),
            "unexpected error: {error}"
        );
        // 握手 ack 失败即中止，不应写出任何 C 记录。
        assert!(channel.sent.is_empty());
    }

    #[tokio::test]
    async fn download_writes_file_and_acks_both_steps() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(b"C0640 5 a.txt\n".to_vec()),
            ChannelEvent::Data(b"hello".to_vec()),
            ChannelEvent::Data(vec![0]),
            ChannelEvent::ExitStatus(0),
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        download_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            "/srv/a.txt",
            local.to_str().unwrap(),
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap();

        assert_eq!(channel.commands, vec!["scp -f -- /srv/a.txt".to_string()]);
        assert_eq!(std::fs::read(&local).unwrap(), b"hello");
        // 握手 ack + 记录 ack + 数据结束 ack；数据按 size 精确读取，无额外分隔。
        assert_eq!(channel.sent, vec![0u8, 0u8, 0u8]);
    }

    #[tokio::test]
    async fn download_skips_timestamp_records() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(b"T1700000000 0 1700000000 0\n".to_vec()),
            ChannelEvent::Data(b"C0600 0 empty\n".to_vec()),
            ChannelEvent::Data(vec![0]),
            ChannelEvent::ExitStatus(0),
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        download_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            "/srv/empty",
            local.to_str().unwrap(),
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&local).unwrap(), Vec::<u8>::new());
        // 握手 ack + T 记录 ack + C 记录 ack + 数据结束 ack。
        assert_eq!(channel.sent, vec![0u8, 0u8, 0u8, 0u8]);
    }

    #[tokio::test]
    async fn download_fails_when_stream_closes_early() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(b"C0644 10 a.txt\n".to_vec()),
            ChannelEvent::Data(b"hello".to_vec()),
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        let error = download_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            "/srv/a.txt",
            local.to_str().unwrap(),
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap_err();

        assert!(
            error.to_string().contains("协议未完成"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn download_reports_command_and_received_bytes_when_stream_closes_early() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(b"C0644 10 a.txt\n".to_vec()),
            ChannelEvent::Data(b"hello".to_vec()),
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        let error = download_file_on_channel(
            &mut channel,
            ScpCommands {
                force_legacy: false,
            },
            "/srv/a.txt",
            local.to_str().unwrap(),
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap_err();

        let text = error.to_string();
        assert!(
            text.contains("scp -O -f -- /srv/a.txt"),
            "unexpected: {text}"
        );
        assert!(text.contains("没有收到退出码"), "unexpected: {text}");
        assert!(text.contains("已收到 20 字节"), "unexpected: {text}");
        assert!(text.contains("stderr 为空"), "unexpected: {text}");
        assert!(is_channel_closed_early(&error), "unexpected: {error:#}");
    }

    #[tokio::test]
    async fn download_keeps_error_output_from_unusual_extended_data() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::ExtendedData {
                ext: 2,
                data: b"scp: not found\n".to_vec(),
            },
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        let error = download_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            "/srv/a.txt",
            local.to_str().unwrap(),
            &progress,
            &not_cancelled(),
        )
        .await
        .unwrap_err();

        let text = error.to_string();
        assert!(text.contains("scp: not found"), "unexpected: {text}");
        assert!(is_channel_closed_early(&error), "unexpected: {error:#}");
    }

    #[test]
    fn parse_c_record_reads_mode_size_and_name() {
        let (mode, size, name) = parse_c_record("C0644 1234 a.txt").unwrap();
        assert_eq!(mode, 0o644);
        assert_eq!(size, 1234);
        assert_eq!(name, "a.txt");
    }

    #[test]
    fn parse_c_record_rejects_path_traversal_and_bad_fields() {
        assert!(parse_c_record("C0644 1 a/b").is_err());
        assert!(parse_c_record("C0644 1 ..").is_err());
        assert!(parse_c_record("C0644 1 ").is_err());
        assert!(parse_c_record("D0644 1 dir").is_err());
        assert!(parse_c_record("C9z44 1 a").is_err());
        assert!(parse_c_record("C0644 x1 a").is_err());
    }
}
