//! SCP 远程文件客户端。
//!
//! SCP 协议（rcp）只能传文件内容，没有目录枚举和元数据能力。因此本实现把
//! SSH 连接拆成两种用法：
//!
//! * 传输：`scp -O -t/-f` 走 rcp 协议（见 [`rcp`]）；
//! * 浏览与目录操作：复用同一条 SSH 连接的 exec 通道跑 POSIX shell 命令
//!   （`ls` / `mkdir` / `mv` / `rm` / `chmod`，见 [`command`]）。
//!
//! 每次操作独立开一个通道，彼此不共享协议状态，因此取消或失败后仍然可以
//! 继续复用该客户端；只有 SSH 传输本身坏掉时才需要重连。
//!
//! 与 SFTP 的差异（上层需要知情）：远端必须有 `ls`、`chmod`、`mv`、`rm`
//! 等基础命令，且 `ls` 需要支持 `--time-style`、`-D` 或 `--full-time` 之一；
//! 远端没有 `scp` 时可浏览但无法传输。

mod command;
mod exec;
mod rcp;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use command::ListResult;
use exec::CommandOutput;
use rcp::ScpCommands;
use sftp::{
    DirectoryConflictPolicy, FileEntry, PathMetadata, ProgressCallback, RemoteFileClient,
    TransferProgress,
};
use ssh::{SshConnectConfig, SshSessionManager};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use rcp::parse_c_record;

/// 远端 `scp` 可执行文件缺失时的说明。
const MISSING_SCP_REASON: &str = "远端没有可用的 scp 命令";

/// 探测命令没有给出任何已知标记时，推断远端为什么不支持 scp。
///
/// JumpServer 的 Koko 等网关会在收到含 `scp` 的命令时直接回一句固定文案并
/// 正常退出，因此这里优先识别这类「网关拒绝」特征，其次才退化成原始输出。
fn describe_unsupported(stdout: &str, stderr: &str) -> String {
    let lowered = stdout.to_lowercase();
    if lowered.contains("not support scp") || lowered.contains("unsupported scp") {
        return "远端（堡垒机或 SFTP 网关）不支持 scp 命令".to_string();
    }
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        return "远端 scp 没有返回可用结果".to_string();
    }
    format!(
        "无法判断远端 scp 能力：stdout={:?} stderr={:?}",
        stdout.trim(),
        stderr.trim()
    )
}

/// 传输不可用时的错误；可用时返回 `None`。
fn transfer_unavailable_error(
    capability: ScpCapability,
    unsupported_reason: Option<&str>,
) -> Option<anyhow::Error> {
    if capability.available {
        return None;
    }
    let reason = unsupported_reason.unwrap_or(MISSING_SCP_REASON);
    Some(anyhow!(
        "{reason}；SCP 模式只能浏览、无法传输，请改用 SFTP 或安装 openssh-client"
    ))
}

/// SCP 客户端的连接探测结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScpCapability {
    /// 远端 `scp` 不支持 `-O`，传输命令不能带该参数。
    pub force_legacy: bool,
    /// 远端是否存在 `scp` 可执行文件。
    pub available: bool,
}

pub struct ScpClient {
    manager: SshSessionManager,
    capability: ScpCapability,
    /// 传输不可用时给用户看的具体原因（探测阶段得到）。
    unsupported_reason: Option<String>,
}

impl ScpClient {
    /// 用现成的 SSH 会话管理器建客户端（宿主机已建立的连接可复用）。
    ///
    /// 连接时会探测远端 `scp` 是否支持 `-O`，并缓存结果。
    pub async fn connect_with_manager(manager: SshSessionManager) -> Result<Self> {
        let cancelled = AtomicBool::new(false);
        let output = exec::run_command(&manager, &command::detect_scp_command(), &cancelled)
            .await?
            .into_checked("探测远端 scp")?;
        let stdout = output.stdout_lossy();
        let (capability, unsupported_reason) = if stdout.contains(command::SCP_MARKER_MODERN) {
            (
                ScpCapability {
                    force_legacy: false,
                    available: true,
                },
                None,
            )
        } else if stdout.contains(command::SCP_MARKER_LEGACY) {
            (
                ScpCapability {
                    force_legacy: true,
                    available: true,
                },
                None,
            )
        } else if stdout.contains(command::SCP_MARKER_MISSING) {
            (
                ScpCapability {
                    force_legacy: false,
                    available: false,
                },
                Some(MISSING_SCP_REASON.to_string()),
            )
        } else {
            // 探测命令本身包含 `scp`，某些网关（JumpServer 的 Koko 等）会
            // 直接拒绝执行并返回固定文案；此时按「远端不支持 scp」处理。
            (
                ScpCapability {
                    force_legacy: false,
                    available: false,
                },
                Some(describe_unsupported(&stdout, &output.stderr)),
            )
        };
        tracing::debug!(
            force_legacy = capability.force_legacy,
            available = capability.available,
            unsupported_reason = unsupported_reason.as_deref().unwrap_or(""),
            "远端 scp 能力探测完成"
        );
        Ok(Self {
            manager,
            capability,
            unsupported_reason,
        })
    }

    /// 使用 SSH 连接参数建立独立的 SCP 客户端。
    pub async fn connect(config: SshConnectConfig) -> Result<Self> {
        Self::connect_with_manager(SshSessionManager::new(config)).await
    }

    pub fn capability(&self) -> ScpCapability {
        self.capability
    }

    /// 远端不支持 scp 时的具体原因，供上层提示用户或决定是否回退 SFTP。
    pub fn unsupported_reason(&self) -> Option<&str> {
        self.unsupported_reason.as_deref()
    }

    fn commands(&self) -> ScpCommands {
        ScpCommands {
            force_legacy: self.capability.force_legacy,
        }
    }

    /// 单次下载尝试（不处理协议版本回退）。
    async fn download_once(
        &self,
        commands: ScpCommands,
        remote_path: &str,
        local_path: &str,
        cancelled: &Arc<AtomicBool>,
        progress: &ProgressCallback,
    ) -> Result<()> {
        let mut channel = exec::open_channel(&self.manager, cancelled).await?;
        let result = rcp::download_file_on_channel(
            &mut channel,
            commands,
            remote_path,
            local_path,
            progress,
            cancelled,
        )
        .await;
        exec::close_quietly(&mut channel).await;
        result
    }

    /// 单次上传尝试（不处理协议版本回退）。
    async fn upload_once(
        &self,
        commands: ScpCommands,
        local_path: &str,
        remote_parent: &str,
        remote_name: &str,
        cancelled: &Arc<AtomicBool>,
        progress: &ProgressCallback,
    ) -> Result<()> {
        let manager = self.manager.clone();
        let open_publish_channel = move || {
            let manager = manager.clone();
            let cancelled = cancelled.clone();
            Box::pin(async move {
                exec::open_channel(&manager, &cancelled)
                    .await
                    .map(|channel| Box::new(channel) as rcp::PublishChannel)
            }) as rcp::OpenPublishChannelFuture
        };
        let mut channel = exec::open_channel(&self.manager, cancelled).await?;
        let result = rcp::upload_file_on_channel(
            &mut channel,
            commands,
            local_path,
            remote_parent,
            remote_name,
            progress,
            cancelled,
            &open_publish_channel,
        )
        .await;
        exec::close_quietly(&mut channel).await;
        result
    }

    /// 只有「带 `-O` 却连协议数据都没收到」才值得换旧语法再试一次。
    fn should_retry_legacy(&self, commands: ScpCommands, error: &anyhow::Error) -> bool {
        !commands.force_legacy && self.capability.available && rcp::is_channel_closed_early(error)
    }

    /// 旧语法重试成功后把结论固化，后续传输不再试错。
    fn remember_legacy(&mut self, commands: ScpCommands) {
        if commands.force_legacy {
            self.capability.force_legacy = true;
        }
    }

    fn ensure_transferable(&self) -> Result<()> {
        match transfer_unavailable_error(self.capability, self.unsupported_reason.as_deref()) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    async fn run(&self, command: String) -> Result<CommandOutput> {
        let cancelled = AtomicBool::new(false);
        exec::run_command(&self.manager, &command, &cancelled).await
    }

    async fn run_checked(&self, command: String, what: &str) -> Result<CommandOutput> {
        self.run(command).await?.into_checked(what)
    }

    /// 探测符号链接目标是否为目录（跟随链接）。
    async fn probe_symlink_target_is_dir(&self, path: &str) -> Result<bool> {
        let output = self.run(command::test_directory_command(path)).await?;
        Ok(output.stdout_lossy().trim() == "dir")
    }

    fn ensure_not_cancelled(cancelled: &AtomicBool) -> Result<()> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(sftp::TransferCancelled.into());
        }
        Ok(())
    }
}

/// 目录传输时把单文件进度换算成整个目录的进度。
fn nested_progress(
    parent: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    base: u64,
    total: u64,
    file: String,
) -> ProgressCallback {
    Box::new(move |progress: TransferProgress| {
        parent(TransferProgress {
            transferred: base + progress.current_file_transferred,
            total,
            speed: progress.speed,
            current_file: Some(file.clone()),
            current_file_transferred: progress.current_file_transferred,
            current_file_total: progress.current_file_total,
        });
    })
}

#[async_trait]
impl RemoteFileClient for ScpClient {
    async fn list_dir(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        let output = self
            .run(command::ls_command(path, false))
            .await?
            .into_checked("列出远端目录")?;
        let stdout = output.stdout_lossy();
        match command::parse_ls_stdout(&stdout, path, false) {
            ListResult::Entries(mut entries) => {
                for entry in &mut entries {
                    if entry.is_symlink && !entry.is_dir {
                        entry.is_symlink_to_dir =
                            self.probe_symlink_target_is_dir(&entry.path).await?;
                    }
                }
                Ok(entries)
            }
            ListResult::Unsupported => bail!(
                "远端 ls 不支持 --time-style / -D / --full-time，SCP 模式无法枚举目录；请改用 SFTP"
            ),
            ListResult::NoMarker => bail!(
                "远端 ls 输出缺少标记行，无法解析目录内容：{}",
                output.stderr.trim()
            ),
        }
    }

    async fn stat(&mut self, path: &str) -> Result<Option<PathMetadata>> {
        let output = self.run(command::stat_command(path)).await?;
        // `ls -d` 对不存在的路径返回非零退出码；stat 的语义是「不存在」而非错误。
        if output.exit_status != 0 {
            return Ok(None);
        }
        let stdout = output.stdout_lossy();
        match command::parse_ls_stdout(&stdout, path, true) {
            ListResult::Entries(mut entries) => Ok(entries.pop().map(|entry| PathMetadata {
                size: entry.size,
                modified: entry.modified,
                is_dir: entry.is_dir,
                permissions: entry.permissions,
            })),
            ListResult::Unsupported => bail!(
                "远端 ls 不支持 --time-style / -D / --full-time，SCP 模式无法读取元数据；请改用 SFTP"
            ),
            ListResult::NoMarker => bail!(
                "远端 ls 输出缺少标记行，无法解析元数据：{}",
                output.stderr.trim()
            ),
        }
    }

    async fn download_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        self.ensure_transferable()?;
        let mut commands = self.commands();
        let mut retried = false;
        loop {
            let result = self
                .download_once(commands, remote_path, local_path, &cancelled, &progress)
                .await;
            match result {
                Ok(()) => break,
                Err(error) if !retried && self.should_retry_legacy(commands, &error) => {
                    tracing::warn!(
                        command = commands.source(remote_path),
                        %error,
                        "远端 scp 在 -O 模式下没有启动，改用旧版 rcp 语法重试"
                    );
                    commands = ScpCommands { force_legacy: true };
                    retried = true;
                }
                Err(error) => return Err(error),
            }
        }
        self.remember_legacy(commands);
        Ok(())
    }

    async fn upload_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        self.ensure_transferable()?;
        let name = command::remote_file_name(remote_path).to_string();
        let parent = command::remote_parent(remote_path).to_string();
        let mut commands = self.commands();
        let mut retried = false;
        loop {
            let result = self
                .upload_once(commands, local_path, &parent, &name, &cancelled, &progress)
                .await;
            match result {
                Ok(()) => break,
                Err(error) if !retried && self.should_retry_legacy(commands, &error) => {
                    tracing::warn!(
                        command = commands.sink(&parent),
                        %error,
                        "远端 scp 在 -O 模式下没有启动，改用旧版 rcp 语法重试"
                    );
                    commands = ScpCommands { force_legacy: true };
                    retried = true;
                }
                Err(error) => return Err(error),
            }
        }
        self.remember_legacy(commands);
        Ok(())
    }

    async fn delete(&mut self, path: &str, is_dir: bool) -> Result<()> {
        let command = if is_dir {
            command::remove_dir_command(path)
        } else {
            command::remove_file_command(path)
        };
        self.run_checked(command, "删除远端路径").await.map(|_| ())
    }

    async fn delete_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        Self::ensure_not_cancelled(&cancelled)?;
        self.run_checked(command::remove_tree_command(path), "删除远端目录")
            .await?;
        progress(TransferProgress::default());
        Ok(())
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.run_checked(command::mkdir_command(path), "创建远端目录")
            .await
            .map(|_| ())
    }

    async fn rename(&mut self, old_path: &str, new_path: &str) -> Result<()> {
        self.run_checked(
            command::rename_command(old_path, new_path),
            "重命名远端路径",
        )
        .await
        .map(|_| ())
    }

    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        self.run_checked(command::chmod_command(mode, path), "修改远端权限")
            .await
            .map(|_| ())
    }

    async fn read_file(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let mut bytes = self
            .run_checked(command::read_file_command(path, max_bytes), "读取远端文件")
            .await?
            .stdout;
        if bytes.len() > max_bytes {
            bytes.truncate(max_bytes);
            bail!("远端文件超过可读取上限 {max_bytes} 字节：{path}");
        }
        Ok(bytes)
    }

    async fn write_file(&mut self, path: &str, content: &[u8]) -> Result<()> {
        // 先写同目录临时文件再原子替换，避免写入中断留下半个文件。
        let temp = format!(
            "{path}.navop-tmp-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        );
        let cancelled = AtomicBool::new(false);
        let output = exec::run_command_with_input(
            &self.manager,
            &command::write_file_command(path, &temp),
            content,
            &cancelled,
        )
        .await?;
        output.into_checked("写入远端文件").map(|_| ())
    }

    async fn list_dir_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<FileEntry>> {
        let mut collected = Vec::new();
        let mut pending = vec![path.to_string()];
        while let Some(current) = pending.pop() {
            Self::ensure_not_cancelled(&cancelled)?;
            let entries = self.list_dir(&current).await?;
            for entry in entries {
                if entry.is_dir {
                    pending.push(entry.path.clone());
                }
                collected.push(entry);
            }
        }
        Ok(collected)
    }

    async fn download_dir_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        self.ensure_transferable()?;
        let entries = self
            .list_dir_recursive(remote_path, Arc::clone(&cancelled))
            .await?;
        let root = PathBuf::from(local_path);
        tokio::fs::create_dir_all(&root).await?;

        let base_prefix = remote_path.trim_end_matches('/');
        let total: u64 = entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| entry.size)
            .sum();

        // 先建目录、再逐文件下载，避免边下载边创建父目录时的往返延迟。
        for entry in entries.iter().filter(|entry| entry.is_dir) {
            let relative = relative_of(&entry.path, base_prefix);
            tokio::fs::create_dir_all(root.join(relative)).await?;
        }

        let shared: Arc<dyn Fn(TransferProgress) + Send + Sync> = Arc::from(progress);
        let mut already = 0u64;
        for entry in entries.iter().filter(|entry| !entry.is_dir) {
            Self::ensure_not_cancelled(&cancelled)?;
            let relative = relative_of(&entry.path, base_prefix);
            let target = root.join(&relative);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let file_progress =
                nested_progress(Arc::clone(&shared), already, total, entry.name.clone());
            self.download_with_progress(
                &entry.path,
                &target.to_string_lossy(),
                Arc::clone(&cancelled),
                file_progress,
            )
            .await?;
            already += entry.size;
        }
        Ok(())
    }

    async fn upload_dir_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        conflict_policy: DirectoryConflictPolicy,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        self.ensure_transferable()?;
        let local_root = PathBuf::from(local_path);
        let metadata = tokio::fs::metadata(&local_root).await?;
        if !metadata.is_dir() {
            bail!("本地路径不是目录：{local_path}");
        }

        if conflict_policy == DirectoryConflictPolicy::Replace {
            self.run(command::remove_tree_command(remote_path)).await?;
        }
        self.run_checked(command::mkdir_parents_command(remote_path), "创建远端目录")
            .await?;

        // 先收集清单：既用于算总量，也让进度在传输期间稳定可见。
        let mut directories = Vec::new();
        let mut files: Vec<(PathBuf, String, u64)> = Vec::new();
        let mut pending = vec![(local_root.clone(), String::from(remote_path))];
        while let Some((current_local, current_remote)) = pending.pop() {
            Self::ensure_not_cancelled(&cancelled)?;
            let mut reader = tokio::fs::read_dir(&current_local).await?;
            while let Some(entry) = reader.next_entry().await? {
                let name = entry.file_name().to_string_lossy().into_owned();
                let child_local = entry.path();
                let child_remote = command::join_remote(&current_remote, &name);
                let file_type = entry.file_type().await?;
                if file_type.is_dir() {
                    directories.push(child_remote.clone());
                    pending.push((child_local, child_remote));
                } else if file_type.is_file() {
                    let size = entry.metadata().await?.len();
                    let remote_dir = command::remote_parent(&child_remote).to_string();
                    files.push((child_local, remote_dir, size));
                }
                // 符号链接与设备文件不参与上传（与 SFTP/FTP 目录上传一致）。
            }
        }

        directories.sort();
        for directory in &directories {
            Self::ensure_not_cancelled(&cancelled)?;
            self.run_checked(command::mkdir_parents_command(directory), "创建远端目录")
                .await?;
        }

        let total: u64 = files.iter().map(|(_, _, size)| *size).sum();
        let shared: Arc<dyn Fn(TransferProgress) + Send + Sync> = Arc::from(progress);
        let mut already = 0u64;
        for (local_file, remote_dir, size) in files {
            Self::ensure_not_cancelled(&cancelled)?;
            let name = local_file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let file_progress = nested_progress(Arc::clone(&shared), already, total, name.clone());
            let local_display = local_file.to_string_lossy().into_owned();
            let remote_target = command::join_remote(&remote_dir, &name);
            self.upload_with_progress(
                &local_display,
                &remote_target,
                Arc::clone(&cancelled),
                file_progress,
            )
            .await
            .map_err(|error| anyhow!("上传 {local_display} 失败：{error}"))?;
            already += size;
        }
        Ok(())
    }

    async fn realpath(&mut self, path: &str) -> Result<String> {
        let output = self.run(command::realpath_command(path)).await?;
        if let Some(resolved) = command::parse_realpath(&output.stdout_lossy()) {
            return Ok(resolved);
        }
        if output.exit_status != 0 {
            bail!("远端路径不存在或不可访问：{path}");
        }
        bail!("远端返回了无法识别的真实路径：{path}");
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.manager.disconnect().await
    }
}

/// 相对路径换算：去掉远端根前缀，避免本地出现 `local/root/...` 多套一层。
fn relative_of(path: &str, prefix: &str) -> String {
    path.strip_prefix(prefix)
        .unwrap_or(path)
        .trim_start_matches('/')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_of_strips_remote_root() {
        assert_eq!(relative_of("/srv/a/b.txt", "/srv"), "a/b.txt");
        assert_eq!(relative_of("/srv/a", "/srv/"), "a");
    }

    #[test]
    fn scp_commands_add_legacy_flag_only_when_needed() {
        let modern = ScpCommands {
            force_legacy: false,
        };
        assert_eq!(modern.sink("/srv/a b"), "scp -O -t '/srv/a b'");
        assert_eq!(modern.source("/srv/x"), "scp -O -f /srv/x");
        let legacy = ScpCommands { force_legacy: true };
        assert_eq!(legacy.sink("/srv"), "scp -t /srv");
        assert_eq!(legacy.source("-weird"), "scp -f ./-weird");
    }

    #[test]
    fn capability_reports_missing_scp() {
        let unavailable = transfer_unavailable_error(
            ScpCapability {
                force_legacy: false,
                available: false,
            },
            Some(MISSING_SCP_REASON),
        )
        .expect("不可用时应报错")
        .to_string();
        assert!(unavailable.contains(MISSING_SCP_REASON), "{unavailable}");
        assert!(unavailable.contains("改用 SFTP"), "{unavailable}");

        assert!(
            transfer_unavailable_error(
                ScpCapability {
                    force_legacy: true,
                    available: true,
                },
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn unsupported_gateway_rejection_is_described() {
        assert_eq!(
            describe_unsupported("Not support scp command", ""),
            "远端（堡垒机或 SFTP 网关）不支持 scp 命令"
        );
        assert_eq!(describe_unsupported("", ""), "远端 scp 没有返回可用结果");
        assert!(describe_unsupported("weird output", "boom").contains("stdout"));
    }

    #[test]
    fn nested_progress_offsets_file_transfer() {
        use std::sync::Mutex;
        let recorded: Arc<Mutex<Vec<TransferProgress>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&recorded);
        let parent: Arc<dyn Fn(TransferProgress) + Send + Sync> = Arc::new(move |progress| {
            sink.lock().unwrap().push(progress);
        });
        let nested = nested_progress(parent, 100, 500, "b.txt".to_string());
        nested(TransferProgress {
            transferred: 0,
            total: 40,
            speed: 1.5,
            current_file: Some("b.txt".to_string()),
            current_file_transferred: 40,
            current_file_total: 40,
        });
        let recorded = recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].transferred, 140);
        assert_eq!(recorded[0].total, 500);
        assert_eq!(recorded[0].current_file.as_deref(), Some("b.txt"));
    }
}
