//! 借道 SSH exec 通道执行远端 shell 命令。
//!
//! SCP 只负责文件内容，浏览 / 元数据 / 目录操作都要靠远端 shell 命令补齐，
//! 而 `crates/sftp` 里的同类 helper 是 `pub(crate)`，这里按同样的模型重建一份：
//! 打开通道 → exec → 收 `ChannelEvent` → 关通道，并在等待期间轮询取消标志。

use anyhow::{Result, bail};
use ssh::{ChannelEvent, SshChannel, SshSessionManager};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 取消轮询间隔：停滞的远端操作最多在这个时间内被取消唤醒。
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// 关闭通道的超时上限，避免远端不响应时卡死调用方。
const CHANNEL_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_status: u32,
}

impl CommandOutput {
    pub(crate) fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// 非零退出码转成带 stderr 的错误，便于上层直接把原因展示给用户。
    pub(crate) fn into_checked(self, what: &str) -> Result<Self> {
        if self.exit_status != 0 {
            let stderr = self.stderr.trim();
            let detail = if stderr.is_empty() {
                String::from("(no stderr)")
            } else {
                stderr.to_string()
            };
            bail!("{what} 失败（退出码 {}）：{detail}", self.exit_status);
        }
        Ok(self)
    }
}

pub(crate) fn ensure_not_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(sftp::TransferCancelled.into());
    }
    Ok(())
}

/// 取消感知地等待一个通道事件。
///
/// `recv` 只在等待阶段可能被丢弃，因此轮询取消不会吞掉已到达的事件。
pub(crate) async fn next_event<C: SshChannel + ?Sized>(
    channel: &mut C,
    cancelled: &AtomicBool,
) -> Result<Option<ChannelEvent>> {
    loop {
        ensure_not_cancelled(cancelled)?;
        match tokio::time::timeout(CANCEL_POLL_INTERVAL, channel.recv()).await {
            Ok(event) => return Ok(event),
            Err(_) => continue,
        }
    }
}

pub(crate) async fn open_channel(
    manager: &SshSessionManager,
    cancelled: &AtomicBool,
) -> Result<ssh::RusshChannel> {
    loop {
        ensure_not_cancelled(cancelled)?;
        match tokio::time::timeout(CANCEL_POLL_INTERVAL, manager.open_channel()).await {
            Ok(result) => return result,
            Err(_) => continue,
        }
    }
}

pub(crate) async fn close_quietly(channel: &mut impl SshChannel) {
    let _ = tokio::time::timeout(CHANNEL_CLOSE_TIMEOUT, channel.close()).await;
}

/// 执行远端命令并收集输出。
pub(crate) async fn run_command(
    manager: &SshSessionManager,
    command: &str,
    cancelled: &AtomicBool,
) -> Result<CommandOutput> {
    run_command_with_input(manager, command, &[], cancelled).await
}

/// 执行远端命令并向 stdin 写入数据（用于写文件）。
pub(crate) async fn run_command_with_input(
    manager: &SshSessionManager,
    command: &str,
    input: &[u8],
    cancelled: &AtomicBool,
) -> Result<CommandOutput> {
    let mut channel = open_channel(manager, cancelled).await?;
    let result = drive_command(&mut channel, command, input, cancelled).await;
    close_quietly(&mut channel).await;
    result
}

async fn drive_command<C: SshChannel + ?Sized>(
    channel: &mut C,
    command: &str,
    input: &[u8],
    cancelled: &AtomicBool,
) -> Result<CommandOutput> {
    ensure_not_cancelled(cancelled)?;
    channel.exec(command).await?;
    if !input.is_empty() {
        channel.send_data(input).await?;
    }
    channel.eof().await?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = None;
    while let Some(event) = next_event(channel, cancelled).await? {
        match event {
            ChannelEvent::Data(data) => stdout.extend_from_slice(&data),
            ChannelEvent::ExtendedData { ext: 1, data } => stderr.extend_from_slice(&data),
            ChannelEvent::ExtendedData { .. } => {}
            ChannelEvent::ExitStatus(status) => exit_status = Some(status),
            ChannelEvent::ExitSignal { signal_name, .. } => {
                bail!("远端命令被信号中断：{signal_name}");
            }
            ChannelEvent::Eof => {}
            ChannelEvent::Close => break,
        }
    }
    Ok(CommandOutput {
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        // 部分服务端不发 exit-status；没有解析到就按 0 处理，由调用方按输出判断。
        exit_status: exit_status.unwrap_or(0),
    })
}
