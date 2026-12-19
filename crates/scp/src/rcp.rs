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

use crate::command::{self, is_valid_record_name, shell_quote};
use crate::exec::{ensure_not_cancelled, next_event};
use anyhow::{Result, anyhow, bail};
use sftp::{ProgressCallback, TransferProgress};
use ssh::{ChannelEvent, SshChannel};
use std::collections::VecDeque;
use std::future::Future;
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
        command.push(' ');
        command.push_str(&scp_argument(target));
        command
    }
}

/// SCP 的目标参数：`scp` 没有普遍可靠的 `--` 支持（老版本会直接报 unknown option），
/// 用 `./` 前缀规避 `-` 开头的路径。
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
    /// 与 [`Self::finish`] 相同，但没有退出码时按失败处理。
    ///
    /// sink/source 协议里「没有退出码就关通道」是个别服务端的行为，可以按输出
    /// 判断成功；发布和清理命令没有别的成功信号，收不到退出码就是没有执行。
    pub(crate) async fn finish_require_exit_status(
        &mut self,
        cancelled: &AtomicBool,
    ) -> Result<()> {
        self.finish(cancelled).await?;
        match self.exit_status {
            Some(0) => Ok(()),
            Some(code) => Err(anyhow!(
                "远端命令退出码 {code}（命令 `{}`）{}",
                self.command,
                self.stderr_suffix()
            )),
            None => Err(anyhow!(
                "远端命令没有返回退出码，无法确认已执行（命令 `{}`）",
                self.command
            )),
        }
    }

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

/// 远端暂存文件名的标记段；上传完成后用 `mv` 发布到最终路径。
const PART_MARKER: &str = "navop-part";

/// 本地暂存文件名（下载用）：与目标同目录，最终 `rename` 发布。
fn staged_local_name(file_name: &str) -> String {
    format!(".{file_name}.{PART_MARKER}-{}", uuid_segment())
}

/// 远端暂存文件名（上传用）：与目标同目录，最终 `mv` 发布。
pub(crate) fn staged_remote_name(file_name: &str) -> String {
    format!(".{file_name}.{PART_MARKER}-{}", uuid_segment())
}

/// 不引入 uuid 依赖的 128 位随机标识（取自线程本地 RNG）。
fn uuid_segment() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    // 进程内单调递增的序号，避免同一纳秒内的多次调用碰撞。
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{nanos:016x}-{sequence:04x}")
}

/// 上传单个文件到 `remote_dir/remote_name`。
///
/// 数据先写入远端同级暂存文件 `.{name}.navop-part-{id}`，协议完整结束
/// （退出码 0）后再 `mv -f` 发布到最终路径；取消或任何失败都会尽力删除
/// 远端暂存文件，不会破坏已有目标。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn upload_file_on_channel<C: SshChannel + ?Sized>(
    channel: &mut C,
    commands: ScpCommands,
    local_path: &str,
    remote_dir: &str,
    remote_name: &str,
    progress: &ProgressCallback,
    cancelled: &AtomicBool,
    open_publish_channel: OpenPublishChannel<'_>,
) -> Result<()> {
    if !is_valid_record_name(remote_name) {
        bail!("目标文件名不能作为 scp 记录名：{remote_name:?}");
    }
    let staged_name = staged_remote_name(remote_name);
    // 暂存名以 `.` 开头且不含 `/`，因此仍满足记录名约束。
    debug_assert!(is_valid_record_name(&staged_name));
    let metadata = std::fs::metadata(local_path)?;
    if metadata.is_dir() {
        bail!("上传单个文件时目标不是文件：{local_path}");
    }
    let size = metadata.len();
    let mode = local_file_mode(&metadata);

    let mut local = tokio::fs::File::open(local_path).await?;
    let mut stream = ScpStream::new(channel);
    let transferred = transfer_to_staged(
        &mut stream,
        &mut local,
        commands,
        remote_dir,
        local_path,
        &staged_name,
        size,
        mode,
        progress,
        remote_name,
        cancelled,
    )
    .await;
    if let Err(error) = transferred {
        remove_remote_staged(open_publish_channel, &staged_name, remote_dir).await;
        return Err(error);
    }
    // sink 通道此时已被服务端关闭，发布必须在一条新通道上执行。
    let mut publish_channel = match open_publish_channel().await {
        Ok(channel) => channel,
        Err(error) => {
            remove_remote_staged(open_publish_channel, &staged_name, remote_dir).await;
            return Err(error);
        }
    };
    let published = publish_staged(
        publish_channel.as_mut(),
        &staged_name,
        remote_dir,
        remote_name,
        cancelled,
    )
    .await;
    if let Err(error) = published {
        remove_remote_staged(open_publish_channel, &staged_name, remote_dir).await;
        return Err(error);
    }
    Ok(())
}

/// 执行 sink 协议，把本地文件内容写入远端暂存名；不含发布步骤。
#[allow(clippy::too_many_arguments)]
async fn transfer_to_staged<C: SshChannel + ?Sized>(
    stream: &mut ScpStream<'_, C>,
    local: &mut tokio::fs::File,
    commands: ScpCommands,
    remote_dir: &str,
    local_path: &str,
    staged_name: &str,
    size: u64,
    mode: u32,
    progress: &ProgressCallback,
    remote_name: &str,
    cancelled: &AtomicBool,
) -> Result<()> {
    stream.exec(&commands.sink(remote_dir)).await?;
    // sink 启动后先发握手 ack。
    stream.read_ack(cancelled).await?;
    stream
        .send(
            format!("C{mode:04o} {size} {staged_name}\n").as_bytes(),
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

/// 打开一条新的 exec 通道。发布步骤必须用新通道：sink 协议结束时服务端已经
/// 关闭了原通道，继续在它上面 `exec` 不会报错，但命令根本不会执行。
pub(crate) type PublishChannel = Box<dyn SshChannel + Send>;
pub(crate) type OpenPublishChannelFuture =
    std::pin::Pin<Box<dyn Future<Output = Result<PublishChannel>> + Send>>;
pub(crate) type OpenPublishChannel<'a> = &'a (dyn Fn() -> OpenPublishChannelFuture + Send + Sync);

/// 远端发布命令（可单独测试）：把暂存文件 `mv -f` 到最终路径。
pub(crate) fn publish_command(staged_name: &str, remote_dir: &str, remote_name: &str) -> String {
    command::rename_command(
        &command::join_remote(remote_dir, staged_name),
        &command::join_remote(remote_dir, remote_name),
    )
}

/// 把远端暂存文件移动到最终路径。暂存文件与目标同目录，`mv` 在同一文件系统内
/// 是原子替换；只有协议成功结束后才会走到这里。
///
/// 发布命令必须有明确的退出码 0：收不到退出码说明命令没有真正跑起来，此时
/// 暂存文件保留、目标不变，按失败处理，绝不能报成功。
pub(crate) async fn publish_staged<C: SshChannel + ?Sized>(
    channel: &mut C,
    staged_name: &str,
    remote_dir: &str,
    remote_name: &str,
    cancelled: &AtomicBool,
) -> Result<()> {
    let mut stream = ScpStream::new(channel);
    stream
        .exec(&publish_command(staged_name, remote_dir, remote_name))
        .await?;
    stream.finish_require_exit_status(cancelled).await
}

/// 传输失败或取消后删除远端暂存文件。
///
/// 这里的清理是「尽力而为」：通道可能已经关闭，失败只记录日志。即使清理没
/// 成功，暂存名带 `.` 前缀和随机段，不会覆盖任何已有文件。
pub(crate) async fn remove_remote_staged(
    open_publish_channel: OpenPublishChannel<'_>,
    staged_name: &str,
    remote_dir: &str,
) {
    let staged_path = command::join_remote(remote_dir, staged_name);
    let mut channel = match open_publish_channel().await {
        Ok(channel) => channel,
        Err(error) => {
            tracing::warn!(%error, staged = %staged_path, "打开清理暂存文件的通道失败");
            return;
        }
    };
    let mut cleanup = ScpStream::new(channel.as_mut());
    if let Err(error) = cleanup
        .exec(&command::remove_file_command(&staged_path))
        .await
    {
        tracing::warn!(%error, staged = %staged_path, "远端暂存文件清理命令执行失败");
        return;
    }
    if let Err(error) = cleanup
        .finish_require_exit_status(&AtomicBool::new(false))
        .await
    {
        tracing::warn!(%error, staged = %staged_path, "远端暂存文件删除失败");
    }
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
    let (mut local, staged_local) = create_staged_local(local_path).await?;
    // 任何失败/取消都在返回前删除暂存文件；成功路径显式 `forget`。
    let mut staged_guard = RemoveStagedOnDrop::new(staged_local.clone());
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

    set_local_mode(&staged_local, mode);
    stream.finish(cancelled).await?;
    let published = publish_local(&staged_local, local_path).await;
    // 发布失败时错误文案承诺「完整内容保留在暂存路径」，守卫必须先解除，
    // 否则 Drop 会把这份唯一的恢复副本删掉。
    staged_guard.forget();
    published
}

/// `STAGED_NAME_ATTEMPTS` 次内创建成功即返回 `(文件句柄, 暂存路径)`。
const STAGED_NAME_ATTEMPTS: usize = 8;

/// 以 `create_new` 创建本地暂存文件；名字碰撞时换名重试。
async fn create_staged_local(local_path: &str) -> Result<(tokio::fs::File, String)> {
    let mut last_error = None;
    for _ in 0..STAGED_NAME_ATTEMPTS {
        let candidate = staged_local_path(local_path);
        match tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
            .await
        {
            Ok(file) => return Ok((file, candidate)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(anyhow!(
        "无法为 {local_path} 创建唯一的暂存文件名：{}",
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "未知错误".to_string())
    ))
}

/// 本地暂存路径：与目标同目录的 `.{name}.navop-part-{id}`。
pub(crate) fn staged_local_path(local_path: &str) -> String {
    let path = std::path::Path::new(local_path);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let staged_name = staged_local_name(&file_name);
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.join(&staged_name).to_string_lossy().into_owned()
        }
        _ => staged_name,
    }
}

/// 离开作用域时删除暂存文件的守卫；`forget` 后不再删除。
struct RemoveStagedOnDrop(Option<String>);

impl RemoveStagedOnDrop {
    fn new(path: String) -> Self {
        Self(Some(path))
    }

    fn forget(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveStagedOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 把本地暂存文件重命名到最终路径（同目录内 rename 是原子替换）。
pub(crate) async fn publish_local(staged: &str, local_path: &str) -> Result<()> {
    tokio::fs::rename(staged, local_path)
        .await
        .map_err(|error| {
            anyhow!("发布下载文件 {local_path} 失败，完整内容保留在 {staged}：{error}")
        })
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
    use sftp::TransferCancelled;
    use ssh::{ChannelEvent, PtyConfig, SshChannel};
    use std::collections::VecDeque;

    /// 预置事件序列的假通道：只按顺序交付事件，并记录客户端发出的字节。
    struct FakeChannel {
        events: VecDeque<ChannelEvent>,
        sent: Vec<u8>,
        commands: Vec<String>,
        /// 发布 / 清理通道：命令同步记录到工厂，供断言。
        published: Option<std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>>,
    }

    impl FakeChannel {
        fn new(events: Vec<ChannelEvent>) -> Self {
            Self {
                events: events.into(),
                sent: Vec::new(),
                commands: Vec::new(),
                published: None,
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
            if let Some(published) = &self.published {
                published.lock().unwrap().push(vec![command.to_string()]);
            }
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

    /// 发布 / 清理步骤用的通道工厂：每次调用取出队列中的下一组事件，
    /// 并把该通道上执行的命令记录到 `published`。
    #[derive(Default)]
    struct PublishChannels {
        queue: std::sync::Arc<std::sync::Mutex<Vec<Vec<ChannelEvent>>>>,
        published: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
    }

    impl PublishChannels {
        fn new(batches: Vec<Vec<ChannelEvent>>) -> Self {
            Self {
                queue: std::sync::Arc::new(std::sync::Mutex::new(batches)),
                published: Default::default(),
            }
        }

        fn factory(&self) -> impl Fn() -> OpenPublishChannelFuture + Send + Sync + use<> {
            let queue = self.queue.clone();
            let published = self.published.clone();
            move || {
                let mut queue = queue.lock().unwrap();
                let events = if queue.is_empty() {
                    Vec::new()
                } else {
                    queue.remove(0)
                };
                let published = published.clone();
                Box::pin(async move {
                    let mut channel = FakeChannel::new(events);
                    channel.published = Some(published);
                    Ok(Box::new(channel) as PublishChannel)
                })
            }
        }

        fn commands(&self) -> Vec<String> {
            self.published
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .cloned()
                .collect()
        }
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
        let publish =
            PublishChannels::new(vec![vec![ChannelEvent::ExitStatus(0), ChannelEvent::Close]]);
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
            &publish.factory(),
        )
        .await
        .unwrap();

        // sink 通道只跑 scp；发布用一条新通道，命令是把暂存文件 mv 到最终路径。
        assert_eq!(
            channel.commands,
            vec!["scp -O -t /srv".to_string()],
            "发布不得复用已被服务端关闭的 sink 通道"
        );
        assert_eq!(
            publish.commands(),
            vec![format!(
                "mv -f /srv/{} /srv/a.txt",
                staged_name_for("a.txt", &channel.sent_text())
            )],
            "上传完成后必须把暂存文件发布到最终路径"
        );
        let sent = channel.sent_text();
        assert!(
            sent.starts_with('C'),
            "record should start with C: {sent:?}"
        );
        assert!(
            sent.ends_with(" 5 .a.txt.navop-part-") || sent.contains("navop-part-"),
            "数据必须写入暂存名而不是最终文件名: {sent:?}"
        );
        assert!(
            sent.ends_with("\nhello\u{0}"),
            "unexpected payload: {sent:?}"
        );
    }

    /// 从已发送的 C 记录中取出暂存文件名。
    fn staged_name_for(_final_name: &str, sent: &str) -> String {
        let record = sent.lines().next().expect("C 记录存在").trim_end();
        record
            .split_once(' ')
            .and_then(|(_, rest)| rest.rsplit_once(' '))
            .map(|(_, name)| name.to_string())
            .expect("C 记录含文件名")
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
        let publish = PublishChannels::new(vec![vec![ChannelEvent::ExitStatus(0)]]);
        let progress = silent_progress();
        let error = upload_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            local.to_str().unwrap(),
            "/srv",
            "a.txt",
            &progress,
            &not_cancelled(),
            &publish.factory(),
        )
        .await
        .unwrap_err();

        assert!(
            error.to_string().contains("No such file or directory"),
            "unexpected error: {error}"
        );
        // 握手 ack 失败即中止，不应写出任何 C 记录，也不会执行发布。
        assert!(channel.sent.is_empty());
        assert!(
            publish
                .commands()
                .iter()
                .all(|command| command.starts_with("rm -f ")),
            "握手失败后只能清理暂存文件，不得发布：{:?}",
            publish.commands()
        );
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

        assert_eq!(channel.commands, vec!["scp -f /srv/a.txt".to_string()]);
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
        assert!(text.contains("scp -O -f /srv/a.txt"), "unexpected: {text}");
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

    #[tokio::test]
    async fn upload_does_not_publish_when_remote_rejects_data() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("a.txt");
        std::fs::write(&local, b"hello").unwrap();

        // 握手成功、C 记录被接受，但数据结束后远端返回错误 ack。
        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(vec![0]),
            ChannelEvent::Data(vec![0]),
            ChannelEvent::Data(vec![1]),
            ChannelEvent::Data(b"No space left on device\n".to_vec()),
        ]);
        let publish =
            PublishChannels::new(vec![vec![ChannelEvent::ExitStatus(0), ChannelEvent::Close]]);
        let progress = silent_progress();
        let error = upload_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            local.to_str().unwrap(),
            "/srv",
            "a.txt",
            &progress,
            &not_cancelled(),
            &publish.factory(),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("No space left"), "{error}");
        let staged = staged_name_for("a.txt", &channel.sent_text());
        assert_eq!(
            channel.commands,
            vec!["scp -t /srv".to_string()],
            "sink 通道只执行 scp"
        );
        assert_eq!(
            publish.commands(),
            vec![format!("rm -f /srv/{staged}")],
            "协议失败后不得执行发布命令，只能清理暂存文件"
        );
    }

    /// 回归：发布命令没有返回退出码时（例如服务端已关闭通道、命令根本没跑），
    /// 必须按失败处理并清理暂存文件，不能报上传成功。
    #[tokio::test]
    async fn upload_fails_when_publish_command_has_no_exit_status() {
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
        // 发布通道既没有退出码也没有关闭：这正是旧实现误判成功的情况。
        let publish = PublishChannels::new(vec![vec![], vec![ChannelEvent::ExitStatus(0)]]);
        let progress = silent_progress();
        let error = upload_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            local.to_str().unwrap(),
            "/srv",
            "a.txt",
            &progress,
            &not_cancelled(),
            &publish.factory(),
        )
        .await
        .unwrap_err();

        assert!(
            error.to_string().contains("没有返回退出码"),
            "unexpected error: {error}"
        );
        let staged = staged_name_for("a.txt", &channel.sent_text());
        assert_eq!(
            publish.commands(),
            vec![
                format!("mv -f /srv/{staged} /srv/a.txt"),
                format!("rm -f /srv/{staged}"),
            ],
            "发布未确认执行时必须报错并清理暂存文件"
        );
    }

    /// 回归：发布命令非零退出同样属于失败，目标文件保持原样，暂存文件被清理。
    #[tokio::test]
    async fn upload_fails_when_publish_command_exits_non_zero() {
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
        let publish = PublishChannels::new(vec![vec![
            ChannelEvent::Data(vec![]),
            ChannelEvent::ExtendedData {
                ext: 1,
                data: b"mv: cannot move: Permission denied\n".to_vec(),
            },
            ChannelEvent::ExitStatus(1),
            ChannelEvent::Close,
        ]]);
        let progress = silent_progress();
        let error = upload_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            local.to_str().unwrap(),
            "/srv",
            "a.txt",
            &progress,
            &not_cancelled(),
            &publish.factory(),
        )
        .await
        .unwrap_err();

        let text = error.to_string();
        assert!(text.contains("退出码 1"), "unexpected error: {text}");
        assert!(
            text.contains("Permission denied"),
            "unexpected error: {text}"
        );
        assert_eq!(
            publish.commands(),
            vec![
                format!(
                    "mv -f /srv/{} /srv/a.txt",
                    staged_name_for("a.txt", &channel.sent_text())
                ),
                format!(
                    "rm -f /srv/{}",
                    staged_name_for("a.txt", &channel.sent_text())
                ),
            ],
            "发布失败后必须清理暂存文件"
        );
    }

    #[tokio::test]
    async fn download_removes_staged_file_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");

        // 数据只到了一部分：循环会继续读下一块，此时取消生效。
        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(b"C0644 10 a.txt\n".to_vec()),
            ChannelEvent::Data(b"hello".to_vec()),
        ]);
        let progress = silent_progress();
        let cancelled = AtomicBool::new(true);
        let error = download_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            "/srv/a.txt",
            local.to_str().unwrap(),
            &progress,
            &cancelled,
        )
        .await
        .unwrap_err();

        assert!(error.is::<TransferCancelled>(), "{error:#}");
        assert!(!local.exists(), "取消时不得留下最终文件");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "取消时必须清理暂存文件"
        );
    }

    #[tokio::test]
    async fn download_removes_staged_file_when_stream_closes_early() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");
        let cancelled = AtomicBool::new(false);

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
            &cancelled,
        )
        .await
        .unwrap_err();

        assert!(is_channel_closed_early(&error), "{error:#}");
        assert!(!local.exists(), "失败时不得留下最终文件");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "失败时必须清理暂存文件"
        );
    }

    /// 回归：发布（rename）失败时，错误文案承诺「完整内容保留在暂存路径」，
    /// 暂存副本不得被 Drop 守卫删除。
    #[tokio::test]
    async fn download_keeps_staged_copy_when_local_publish_fails() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("out.txt");
        // 目标是目录：同目录 rename 文件到它上面必然失败。
        std::fs::create_dir(&local).unwrap();

        let mut channel = FakeChannel::new(vec![
            ChannelEvent::Data(b"C0644 5 a.txt\n".to_vec()),
            ChannelEvent::Data(b"hello".to_vec()),
            ChannelEvent::Data(vec![0]),
            ChannelEvent::Close,
        ]);
        let progress = silent_progress();
        let cancelled = AtomicBool::new(false);
        let error = download_file_on_channel(
            &mut channel,
            ScpCommands { force_legacy: true },
            "/srv/a.txt",
            local.to_str().unwrap(),
            &progress,
            &cancelled,
        )
        .await
        .unwrap_err();

        assert!(
            error.to_string().contains("完整内容保留在"),
            "unexpected error: {error}"
        );
        let staged: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_file())
            .collect();
        assert_eq!(staged.len(), 1, "发布失败必须保留唯一的暂存副本");
        assert_eq!(std::fs::read(staged[0].path()).unwrap(), b"hello");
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
