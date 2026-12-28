use crate::server_copy::CopyFileRequest;
use crate::upload_batch::{
    MAX_CONCURRENT_SMALL_FILE_TRANSFERS, ProgressHighWater, job_weight, run_bounded,
};
use crate::{
    DirectoryConflictPolicy, FileEntry, PathMetadata, ProgressCallback, RemoteFileClient,
    RemoteReplaceError, SftpClient, TransferCancelled, TransferProgress, is_valid_local_file_name,
    is_valid_remote_entry_name, validate_read_size,
};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use russh::ChannelMsg;
use russh::client::{self, Handle};
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::Config as SftpConfig;
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::File as SftpFile;
use russh_sftp::client::rawsession::Limits;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use rust_i18n::t;
use ssh::{
    AuthFailureMessages, HostKeyAcceptance, HostKeyDetails, HostKeyIdentity, HostKeyVerifier,
    KeyboardInteractiveTarget, ProxyConnectConfig, ProxyType, RusshClient, SshConnectConfig,
    add_jump_channel_rejected_hint, add_legacy_algorithm_hint,
    authenticate_with_strategy_for_target, build_client_preferred_algorithms_with_legacy, defaults,
};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

const BUFFER_SIZE: usize = 256 * 1024; // 256 KB
const PIPELINE_CHUNK_SIZE: u32 = 61440; // 60 KB per read request (within 65535 packet limit)
const MAX_INFLIGHT_REQUESTS: usize = 64; // 最多 64 个并发请求
const PIPELINE_THRESHOLD: u64 = 512 * 1024; // 超过 512 KB 的文件才走流水线
const SFTP_MAX_PACKET_LEN: u32 = 256 * 1024;
/// In-flight read requests allowed per high-level SFTP file handle.
///
/// `russh-sftp` 3.0 pipelines reads, so this replaces the previous implicit
/// "one read at a time" behavior. The budget mirrors the write budget, which
/// keeps a single transfer inside the same bounded ~16 MiB window
/// (256 KiB packet ceiling × 64 requests) the large-file pipeline already uses.
const SFTP_MAX_CONCURRENT_READS: usize = MAX_INFLIGHT_REQUESTS;
/// Framed WRITE packet ceiling, header + handle + payload included.
///
/// Kept at the packet ceiling so one `BUFFER_SIZE` (256 KiB) write becomes a
/// single request and the 64-deep queue still spans the full 16 MiB window that
/// `build_sftp_russh_config` aligns with its `window_size`. `russh-sftp` clamps
/// the result to the server's own `limits@openssh.com` advertisement, so a
/// server that only accepts smaller packets still shrinks this automatically;
/// leaving it at the upstream default (32 KiB) or at `PIPELINE_CHUNK_SIZE`
/// would shrink the in-flight write window by 2x-4x instead.
const SFTP_MAX_WRITE_PACKET_LEN: u32 = SFTP_MAX_PACKET_LEN;
/// 单条 SFTP 请求的超时。卡死链路上这个值决定了任务最快何时失败、释放车道，
/// 所以不能太长；但 fsync（flush 阶段）在慢速网络存储上合法耗时可能到几十秒，
/// 满载服务器也可能延迟应答，所以保留 60s 余量而不用更激进的 30s。
const SFTP_REQUEST_TIMEOUT_SECS: u64 = 60;
/// 借用交互会话的连接上允许的在飞写字节：2 × 128 KiB = 256 KiB。
///
/// `russh-sftp` 的写窗口就是"最多有多少字节已交给传输层、还没等来服务端确认"，
/// 也就是用户按键最多要排多少数据。侧边栏文件管理器与终端共用同一条 TCP，
/// 独占连接那套 16 MiB 窗口在上行 1 MB/s 的链路上等于十几秒的按键延迟，
/// 所以共享连接压到 256 KiB，独占连接继续用大窗口换吞吐。
const SHARED_MAX_CONCURRENT_WRITES: usize = 2;
const SHARED_MAX_WRITE_PACKET_LEN: u32 = 128 * 1024;
/// 共享连接上的读取窗口同样收窄：SFTP 通道把终端连接的 SSH 窗口占满时，
/// 服务端连回声都塞不进来。
const SHARED_MAX_CONCURRENT_READS: usize = 8;
const OWNER_LOOKUP_BATCH_SIZE: usize = 128;
const OWNER_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// 目录枚举的超时上限。
///
/// 堡垒机和限流网络下 `read_dir` 可能长时间不返回：没有上限时文件面板会一直转圈，
/// MCP 那条连接还会因为被拖住而整条关掉（表现为「Navop MCP connection closed」）。
const DIRECTORY_LIST_TIMEOUT: Duration = Duration::from_secs(30);

/// 给目录枚举套一层超时，超时后给出可读的提示而不是静默挂死。
async fn with_directory_list_timeout<T, F>(path: &str, future: F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    match tokio::time::timeout(DIRECTORY_LIST_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => Err(anyhow!("{}", directory_list_timeout_message(path))),
    }
}

fn directory_list_timeout_message(path: &str) -> String {
    format!(
        "列出目录 {path} 超时：{} 秒内没有收到服务器响应（堡垒机限流或目录过大），请稍后重试",
        DIRECTORY_LIST_TIMEOUT.as_secs()
    )
}

/// 把 SFTP 列目录失败翻译成用户能采取动作的话。
///
/// 堡垒机直连时 JumpServer 会把 SFTP 会话的根目录限制在资产的「文件管理根目录」，
/// 根目录之外的路径会被服务端回 `No such file`（不是 permission denied），直接
/// 透传会让用户以为文件真的不存在。
fn describe_list_dir_error(path: &str, bastion_direct: bool, error: &str) -> String {
    if !error.contains("No such file") {
        return format!("Failed to read directory {path}: {error}");
    }
    if bastion_direct {
        format!(
            "堡垒机只开放了受限的 SFTP 根目录，{path} 不在其中：JumpServer 把会话限制在资产的「文件管理根目录」（常见为 /tmp），会话里能列出的根目录 / 就是它。请在根目录 / 内操作，或请管理员把「文件管理根目录」改成你要浏览的路径"
        )
    } else {
        format!("Failed to read directory {path}: 目录不存在或没有访问权限")
    }
}

/// SFTP 会话独占这条 SSH 连接，还是与交互终端共用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SftpTransport {
    /// 整条连接只跑 SFTP（独立 SFTP 标签页、服务器间复制）。
    Owned,
    /// 借用交互会话的连接（侧边栏文件管理器的上传/下载）。
    Shared,
}

fn sftp_session_config(transport: SftpTransport) -> SftpConfig {
    let (max_concurrent_reads, max_concurrent_writes, max_write_packet_len) = match transport {
        SftpTransport::Owned => (
            SFTP_MAX_CONCURRENT_READS,
            MAX_INFLIGHT_REQUESTS,
            SFTP_MAX_WRITE_PACKET_LEN,
        ),
        SftpTransport::Shared => (
            SHARED_MAX_CONCURRENT_READS,
            SHARED_MAX_CONCURRENT_WRITES,
            SHARED_MAX_WRITE_PACKET_LEN,
        ),
    };

    SftpConfig {
        max_packet_len: SFTP_MAX_PACKET_LEN,
        max_concurrent_reads,
        max_concurrent_writes,
        max_write_packet_len,
        request_timeout_secs: SFTP_REQUEST_TIMEOUT_SECS,
    }
}

/// A downloaded file is written beside its destination and becomes visible
/// only after the complete byte range has been verified and synced.
struct LocalDownloadTemp {
    path: PathBuf,
    committed: bool,
}

impl LocalDownloadTemp {
    async fn create(target: &Path) -> Result<(Self, File)> {
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("download");

        // `create_new` prevents a concurrent transfer from accidentally
        // opening another transfer's partial file.
        for _ in 0..8 {
            let path = parent.join(format!(".{name}.navop-part-{}", uuid::Uuid::new_v4()));
            match OpenOptions::new()
                .write(true)
                .read(true)
                .create_new(true)
                .open(&path)
                .await
            {
                Ok(file) => {
                    return Ok((
                        Self {
                            path,
                            committed: false,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(anyhow!(
                        "Failed to create temporary local file beside {}: {}",
                        target.display(),
                        error
                    ));
                }
            }
        }

        Err(anyhow!(
            "Failed to allocate a unique temporary local file beside {}",
            target.display()
        ))
    }

    async fn commit(mut self, target: &Path) -> Result<()> {
        fs::rename(&self.path, target).await.map_err(|error| {
            anyhow!(
                "Failed to atomically commit downloaded file {}: {}",
                target.display(),
                error
            )
        })?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for LocalDownloadTemp {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn remote_download_root(remote_path: &str) -> &str {
    let trimmed = remote_path.trim_end_matches('/');
    if trimmed.is_empty() && remote_path.starts_with('/') {
        "/"
    } else {
        trimmed
    }
}

/// 把目录项名拼接到已列出的目录路径后，得到可直接用于 STAT 的远端路径。
fn join_remote_child_path(directory: &str, name: &str) -> String {
    if directory.is_empty() || directory == "." {
        name.to_string()
    } else if directory == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", directory.trim_end_matches('/'), name)
    }
}

/// 把 SFTP 条目路径转换成「只由合法单层名字组成」的本机相对路径。
///
/// `strip_prefix` 是纯词法操作、不解析 `..`，所以切割后还要逐分量复核；
/// 这里用 [`is_valid_local_file_name`] 而不是远程名字校验，因为 Windows 上
/// `join("c:")` 会解析成盘符相对路径，落盘前必须拒绝这种形态。
fn remote_download_relative_path(base_remote: &str, entry_path: &str) -> Result<PathBuf> {
    let relative = strip_remote_download_root(base_remote, entry_path)?;
    if relative.is_empty() {
        return Ok(PathBuf::new());
    }

    let mut safe_path = PathBuf::new();
    for component in relative.split('/') {
        if !is_valid_local_file_name(component) {
            return Err(anyhow!(
                "Refusing unsafe remote entry path: {:?}",
                entry_path
            ));
        }
        safe_path.push(component);
    }
    Ok(safe_path)
}

fn strip_remote_download_root<'a>(base_remote: &str, entry_path: &'a str) -> Result<&'a str> {
    let relative = if base_remote == "/" {
        entry_path.strip_prefix('/').ok_or_else(|| {
            anyhow!(
                "Refusing remote path outside the download root: {:?}",
                entry_path
            )
        })?
    } else if base_remote.is_empty() {
        entry_path
    } else {
        let relative = entry_path.strip_prefix(base_remote).ok_or_else(|| {
            anyhow!(
                "Refusing remote path outside the download root: {:?}",
                entry_path
            )
        })?;
        if !relative.is_empty() && !relative.starts_with('/') {
            return Err(anyhow!(
                "Refusing remote path outside the download root: {:?}",
                entry_path
            ));
        }
        relative
    };

    Ok(relative.trim_start_matches('/'))
}

/// Create the requested relative directory below `root` without following
/// symlinks (or Windows junctions) that resolve outside the chosen root.
async fn ensure_safe_local_directory(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(anyhow!(
                "Refusing unsafe local download path component: {:?}",
                relative
            ));
        };
        current.push(name);
        let metadata = local_download_directory_metadata(&current).await?;
        validate_local_download_directory(&current, &metadata)?;
        current = canonical_local_download_directory(&current, root).await?;
    }
    Ok(current)
}

async fn local_download_directory_metadata(path: &Path) -> Result<std::fs::Metadata> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            create_local_download_directory(path).await?;
            fs::symlink_metadata(path)
                .await
                .map_err(|error| anyhow!("Failed to inspect local directory {:?}: {}", path, error))
        }
        Err(error) => Err(anyhow!(
            "Failed to inspect local directory {:?}: {}",
            path,
            error
        )),
    }
}

async fn create_local_download_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(anyhow!(
            "Failed to create local directory {:?}: {}",
            path,
            error
        )),
    }
}

fn validate_local_download_directory(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    if metadata.file_type().is_symlink() {
        return Err(anyhow!(
            "Refusing to traverse local symlink: {}",
            path.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(anyhow!(
            "Local download path is not a directory: {}",
            path.display()
        ));
    }
    Ok(())
}

async fn canonical_local_download_directory(path: &Path, root: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(path).await.map_err(|error| {
        anyhow!(
            "Failed to resolve local download directory {:?}: {}",
            path,
            error
        )
    })?;
    if !canonical.starts_with(root) {
        return Err(anyhow!(
            "Refusing local directory outside download root: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

/// A remote upload is staged beside its destination and published with one
/// SFTP rename request when the server supports replacing an existing target.
/// Servers that reject rename-over-existing use a backup-and-restore fallback.
/// The target is never opened with TRUNCATE.
struct RemoteReplaceTemp {
    path: String,
    committed: bool,
    cleaned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemotePathKind {
    Directory,
    Other,
}

#[async_trait]
trait RemoteReplaceOps {
    async fn create_directory_exclusive(&self, path: &str) -> Result<()>;
    async fn rename_path(&self, old_path: &str, new_path: &str) -> Result<()>;
    async fn remove_file_if_exists(&self, path: &str) -> Result<()>;
    async fn remove_tree_if_exists(&self, path: &str) -> Result<()>;
    async fn path_kind(&self, path: &str) -> Result<Option<RemotePathKind>>;
}

#[async_trait]
impl RemoteReplaceOps for SftpSession {
    async fn create_directory_exclusive(&self, path: &str) -> Result<()> {
        self.create_dir(path).await.map_err(|error| anyhow!(error))
    }

    async fn rename_path(&self, old_path: &str, new_path: &str) -> Result<()> {
        self.rename(old_path, new_path)
            .await
            .map_err(|error| anyhow!(error))
    }

    async fn remove_file_if_exists(&self, path: &str) -> Result<()> {
        match self.remove_file(path).await {
            Ok(()) => Ok(()),
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                Ok(())
            }
            Err(error) => Err(anyhow!(error)),
        }
    }

    async fn remove_tree_if_exists(&self, path: &str) -> Result<()> {
        remove_remote_tree_if_exists(self, path).await
    }

    async fn path_kind(&self, path: &str) -> Result<Option<RemotePathKind>> {
        match self.symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => Ok(Some(RemotePathKind::Directory)),
            Ok(_) => Ok(Some(RemotePathKind::Other)),
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                Ok(None)
            }
            Err(error) => Err(anyhow!(error)),
        }
    }
}

async fn remove_remote_tree_if_exists(sftp: &SftpSession, root: &str) -> Result<()> {
    match sftp.symlink_metadata(root).await {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return match sftp.remove_file(root).await {
                Ok(()) => Ok(()),
                Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                    Ok(())
                }
                Err(error) => Err(anyhow!("Failed to remove remote path {}: {}", root, error)),
            };
        }
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            return Ok(());
        }
        Err(error) => {
            return Err(anyhow!(
                "Failed to inspect remote directory {} before cleanup: {}",
                root,
                error
            ));
        }
    }

    let mut pending = vec![root.to_owned()];
    let mut directories = Vec::new();
    while let Some(directory) = pending.pop() {
        let entries = sftp.read_dir(&directory).await.map_err(|error| {
            anyhow!(
                "Failed to read remote directory {} during cleanup: {}",
                directory,
                error
            )
        })?;
        directories.push(directory.clone());

        for entry in entries {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let path = if directory == "/" {
                format!("/{name}")
            } else {
                format!("{}/{}", directory.trim_end_matches('/'), name)
            };
            match sftp.symlink_metadata(&path).await {
                Ok(metadata) if metadata.is_dir() => pending.push(path),
                Ok(_) => match sftp.remove_file(&path).await {
                    Ok(()) => {}
                    Err(SftpError::Status(status))
                        if status.status_code == StatusCode::NoSuchFile => {}
                    Err(error) => {
                        return Err(anyhow!(
                            "Failed to remove remote file {} during cleanup: {}",
                            path,
                            error
                        ));
                    }
                },
                Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {}
                Err(error) => {
                    return Err(anyhow!(
                        "Failed to inspect remote path {} during cleanup: {}",
                        path,
                        error
                    ));
                }
            }
        }
    }

    directories.sort_by_key(|path| std::cmp::Reverse(path.len()));
    for directory in directories {
        match sftp.remove_dir(&directory).await {
            Ok(()) => {}
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {}
            Err(error) => {
                return Err(anyhow!(
                    "Failed to remove remote directory {} during cleanup: {}",
                    directory,
                    error
                ));
            }
        }
    }
    Ok(())
}

impl RemoteReplaceTemp {
    fn sibling_path_for(target: &str, marker: &str) -> Result<String> {
        if target.is_empty() || target.ends_with('/') || target.contains('\0') {
            return Err(anyhow!(
                "Remote replace target must be a non-empty path without a trailing slash"
            ));
        }

        let (parent, name) = match target.rfind('/') {
            Some(index) => {
                let parent = if index == 0 { "/" } else { &target[..index] };
                (parent, &target[index + 1..])
            }
            None => (".", target),
        };
        if name.is_empty() || name == "." || name == ".." {
            return Err(anyhow!(
                "Remote replace target must identify a valid final path component"
            ));
        }
        let temporary_name = format!(".{name}.{marker}-{}", uuid::Uuid::new_v4());

        if parent == "/" {
            Ok(format!("/{temporary_name}"))
        } else {
            Ok(format!("{parent}/{temporary_name}"))
        }
    }

    fn path_for(target: &str) -> Result<String> {
        Self::sibling_path_for(target, "navop-part")
    }

    fn backup_path_for(target: &str) -> Result<String> {
        Self::sibling_path_for(target, "navop-backup")
    }

    async fn create(sftp: &SftpSession, target: &str) -> Result<(Self, SftpFile)> {
        let path = Self::path_for(target)?;
        let file = sftp
            .open_with_flags(
                &path,
                OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            )
            .await
            .map_err(|error| {
                anyhow!(
                    "Failed to create remote temporary file beside {}: {}",
                    target,
                    error
                )
            })?;

        Ok((
            Self {
                path,
                committed: false,
                cleaned: false,
            },
            file,
        ))
    }

    async fn cleanup<O>(&mut self, sftp: &O) -> Result<()>
    where
        O: RemoteReplaceOps + Sync + ?Sized,
    {
        if self.committed || self.cleaned {
            return Ok(());
        }

        if let Err(error) = sftp.remove_file_if_exists(&self.path).await {
            tracing::warn!(
                path = %self.path,
                error = %error,
                "failed to remove abandoned remote temporary file"
            );
            return Err(error);
        }
        self.cleaned = true;
        Ok(())
    }

    /// 暂存文件未能清理时返回其路径，供结构化错误记录残留位置。
    fn uncleaned_staged_path(&self, cleanup_failed: bool) -> Option<String> {
        cleanup_failed.then(|| self.path.clone())
    }

    fn include_cleanup_failure(
        &self,
        primary_error: anyhow::Error,
        cleanup_result: Result<()>,
    ) -> anyhow::Error {
        match cleanup_result {
            Ok(()) => primary_error,
            Err(cleanup_error) => anyhow!(
                "{}; additionally failed to remove staged file {}: {}",
                primary_error,
                self.path,
                cleanup_error
            ),
        }
    }

    async fn commit<O>(mut self, sftp: &O, target: &str) -> Result<()>
    where
        O: RemoteReplaceOps + Sync + ?Sized,
    {
        let initial_error = match sftp.rename_path(&self.path, target).await {
            Ok(()) => {
                self.committed = true;
                return Ok(());
            }
            Err(error) => error,
        };

        match sftp.path_kind(target).await {
            Ok(Some(RemotePathKind::Other)) => {}
            Ok(Some(RemotePathKind::Directory)) => {
                let cleanup_result = self.cleanup(sftp).await;
                let staged_path = self.uncleaned_staged_path(cleanup_result.is_err());
                return Err(RemoteReplaceError::publish_failed(
                    format!(
                        "Failed to replace remote file {target} because the existing target is a directory: {initial_error}"
                    ),
                    staged_path,
                )
                .into());
            }
            Ok(None) => {
                let cleanup_result = self.cleanup(sftp).await;
                let staged_path = self.uncleaned_staged_path(cleanup_result.is_err());
                return Err(RemoteReplaceError::publish_failed(
                    format!(
                        "Failed to publish remote file {target} and no existing target was found: {initial_error}"
                    ),
                    staged_path,
                )
                .into());
            }
            Err(inspect_error) => {
                let cleanup_result = self.cleanup(sftp).await;
                let staged_path = self.uncleaned_staged_path(cleanup_result.is_err());
                return Err(RemoteReplaceError::publish_failed(
                    format!(
                        "Failed to inspect remote target {target} after rename failed ({initial_error}): {inspect_error}"
                    ),
                    staged_path,
                )
                .into());
            }
        }

        let backup_path = match Self::backup_path_for(target) {
            Ok(path) => path,
            Err(path_error) => {
                let cleanup_result = self.cleanup(sftp).await;
                return Err(self.include_cleanup_failure(path_error, cleanup_result));
            }
        };

        if let Err(backup_error) = sftp.rename_path(target, &backup_path).await {
            // 目标未被移动，原内容仍在原位：不是「目标缺失」。
            let cleanup_result = self.cleanup(sftp).await;
            let staged_path = self.uncleaned_staged_path(cleanup_result.is_err());
            return Err(RemoteReplaceError::publish_failed(
                format!(
                    "Failed to replace remote file {target}: the server rejected direct replacement ({initial_error}), and the original could not be moved to a backup: {backup_error}"
                ),
                staged_path,
            )
            .into());
        }

        match sftp.rename_path(&self.path, target).await {
            Ok(()) => {
                self.committed = true;
                // The replacement is already live. Do not convert backup cleanup into a
                // transfer failure because callers may retry an operation that succeeded.
                // Keep the published target and log the exact retained backup path instead.
                if let Err(error) = sftp.remove_file_if_exists(&backup_path).await {
                    tracing::warn!(
                        path = %backup_path,
                        error = %error,
                        "remote file was replaced but its backup could not be removed"
                    );
                }
                Ok(())
            }
            Err(publish_error) => {
                let restore_result = sftp.rename_path(&backup_path, target).await;
                let cleanup_result = self.cleanup(sftp).await;

                return match (restore_result, cleanup_result) {
                    (Ok(()), Ok(())) => Err(RemoteReplaceError::publish_failed(
                        format!(
                            "Failed to publish replacement for remote file {target}; the original file was restored: {publish_error}"
                        ),
                        None,
                    )
                    .into()),
                    (Ok(()), Err(cleanup_error)) => Err(RemoteReplaceError::publish_failed(
                        format!(
                            "Failed to publish replacement for remote file {target}; the original file was restored, but staged file {} could not be removed: {cleanup_error}; publish failed: {publish_error}",
                            self.path
                        ),
                        Some(self.path.clone()),
                    )
                    .into()),
                    (Err(restore_error), Ok(())) => Err(RemoteReplaceError::recovery_failure(
                        format!(
                            "Failed to publish replacement for remote file {target}, and the original could not be restored to its original path. The original remains at {backup_path}: {publish_error}; restore failed: {restore_error}"
                        ),
                        backup_path.clone(),
                        self.path.clone(),
                    )
                    .into()),
                    (Err(restore_error), Err(cleanup_error)) => Err(RemoteReplaceError::recovery_failure(
                        format!(
                            "Failed to publish replacement for remote file {target}, and the original could not be restored to its original path. The original remains at {backup_path}, and staged file {} could not be removed: {cleanup_error}; publish failed: {publish_error}; restore failed: {restore_error}",
                            self.path
                        ),
                        backup_path.clone(),
                        self.path.clone(),
                    )
                    .into()),
                };
            }
        }
    }
}

impl Drop for RemoteReplaceTemp {
    fn drop(&mut self) {
        if !self.committed && !self.cleaned {
            tracing::warn!(
                path = %self.path,
                "remote temporary file may have been abandoned"
            );
        }
    }
}

/// A directory replacement is uploaded or relayed into a unique sibling
/// directory first. The complete staged tree is published only after every
/// child has been copied successfully.
pub(crate) struct RemoteDirectoryReplace {
    path: String,
    committed: bool,
    cleaned: bool,
}

impl RemoteDirectoryReplace {
    async fn create<O>(operations: &O, target: &str) -> Result<Self>
    where
        O: RemoteReplaceOps + Sync + ?Sized,
    {
        let mut last_error = None;
        for _ in 0..8 {
            let path = RemoteReplaceTemp::sibling_path_for(target, "navop-part-dir")?;
            match operations.create_directory_exclusive(&path).await {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        committed: false,
                        cleaned: false,
                    });
                }
                Err(create_error) => match operations.path_kind(&path).await {
                    Ok(Some(_)) => {
                        last_error = Some(create_error);
                    }
                    Ok(None) => {
                        return Err(anyhow!(
                            "Failed to create remote staging directory beside {}: {}",
                            target,
                            create_error
                        ));
                    }
                    Err(inspect_error) => {
                        return Err(anyhow!(
                            "Failed to create remote staging directory beside {} ({}), and failed to inspect the candidate safely: {}",
                            target,
                            create_error,
                            inspect_error
                        ));
                    }
                },
            }
        }

        Err(anyhow!(
            "Failed to allocate a unique remote staging directory beside {}: {}",
            target,
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "all candidate names were unavailable".to_owned())
        ))
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    async fn cleanup<O>(&mut self, operations: &O) -> Result<()>
    where
        O: RemoteReplaceOps + Sync + ?Sized,
    {
        if self.committed || self.cleaned {
            return Ok(());
        }
        operations.remove_tree_if_exists(&self.path).await?;
        self.cleaned = true;
        Ok(())
    }

    /// 发布失败且原目录仍完好的错误；暂存目录清理失败时记录其路径。
    fn publish_error(&self, message: String, cleanup_failed: bool) -> anyhow::Error {
        RemoteReplaceError::publish_failed(message, cleanup_failed.then(|| self.path.clone()))
            .into()
    }

    /// 发布失败且原目录被移走的错误：原内容只保留在 `backup_path`。
    fn recovery_error(&self, message: String, backup_path: &str) -> anyhow::Error {
        RemoteReplaceError::recovery_failure(message, backup_path.to_string(), self.path.clone())
            .into()
    }

    async fn commit<O>(mut self, operations: &O, target: &str) -> Result<()>
    where
        O: RemoteReplaceOps + Sync + ?Sized,
    {
        let target_kind = match operations.path_kind(target).await {
            Ok(kind) => kind,
            Err(inspect_error) => {
                let cleanup_failed = self.cleanup(operations).await.is_err();
                return Err(self.publish_error(
                    format!(
                        "Failed to inspect remote directory target {target} before replacement: {inspect_error}"
                    ),
                    cleanup_failed,
                ));
            }
        };

        match target_kind {
            None => {
                return match operations.rename_path(&self.path, target).await {
                    Ok(()) => {
                        self.committed = true;
                        Ok(())
                    }
                    Err(publish_error) => {
                        let cleanup_failed = self.cleanup(operations).await.is_err();
                        Err(self.publish_error(
                            format!("Failed to publish staged remote directory {target}: {publish_error}"),
                            cleanup_failed,
                        ))
                    }
                };
            }
            Some(RemotePathKind::Other) => {
                let cleanup_failed = self.cleanup(operations).await.is_err();
                return Err(self.publish_error(
                    format!(
                        "Cannot replace remote directory {target} because the existing target is not a real directory; choose Keep Both or Skip instead"
                    ),
                    cleanup_failed,
                ));
            }
            Some(RemotePathKind::Directory) => {}
        }

        let backup_path = match RemoteReplaceTemp::backup_path_for(target) {
            Ok(path) => path,
            Err(path_error) => {
                let cleanup_failed = self.cleanup(operations).await.is_err();
                return Err(self.publish_error(path_error.to_string(), cleanup_failed));
            }
        };
        if let Err(backup_error) = operations.rename_path(target, &backup_path).await {
            // 原目录未被移走，仍在其原路径：不是「目标缺失」。
            let cleanup_failed = self.cleanup(operations).await.is_err();
            return Err(self.publish_error(
                format!(
                    "Failed to move existing remote directory {target} to a backup before replacement: {backup_error}"
                ),
                cleanup_failed,
            ));
        }

        match operations.rename_path(&self.path, target).await {
            Ok(()) => {
                self.committed = true;
                // 替换已经生效。备份清理失败不能变成传输失败：调用方可能重试一次
                // 已成功的操作。保留备份并记录确切路径。
                if let Err(error) = operations.remove_tree_if_exists(&backup_path).await {
                    tracing::warn!(
                        path = %backup_path,
                        error = %error,
                        "remote directory was replaced but its backup could not be removed"
                    );
                }
                Ok(())
            }
            Err(publish_error) => {
                let restore_result = operations.rename_path(&backup_path, target).await;
                let cleanup_failed = self.cleanup(operations).await.is_err();
                let staged = self.path.as_str();
                Err(match (restore_result, cleanup_failed) {
                    (Ok(()), false) => self.publish_error(
                        format!(
                            "Failed to publish replacement for remote directory {target}; the original directory was restored: {publish_error}"
                        ),
                        false,
                    ),
                    (Ok(()), true) => self.publish_error(
                        format!(
                            "Failed to publish replacement for remote directory {target}; the original directory was restored, but staged directory {staged} could not be removed: publish failed: {publish_error}"
                        ),
                        true,
                    ),
                    (Err(restore_error), false) => self.recovery_error(
                        format!(
                            "Failed to publish replacement for remote directory {target}, and the original could not be restored to its original path. The original remains at {backup_path}: publish failed: {publish_error}; restore failed: {restore_error}"
                        ),
                        &backup_path,
                    ),
                    (Err(restore_error), true) => self.recovery_error(
                        format!(
                            "Failed to publish replacement for remote directory {target}, and the original could not be restored to its original path. The original remains at {backup_path}, and staged directory {staged} could not be removed: publish failed: {publish_error}; restore failed: {restore_error}"
                        ),
                        &backup_path,
                    ),
                })
            }
        }
    }
}

impl Drop for RemoteDirectoryReplace {
    fn drop(&mut self) {
        if !self.committed && !self.cleaned {
            tracing::warn!(
                path = %self.path,
                "remote temporary directory may have been abandoned"
            );
        }
    }
}

/// 完整的远端替换流程：协作式取消的数据阶段 + 不可取消的校验与发布。
///
/// 需要在途请求也能被取消的调用方（上传）用 [`begin_remote_replace`] +
/// `race_with_cancel` + [`publish_remote_replace`] 自行组合，发布阶段一律
/// 不在取消竞速范围内。
async fn with_remote_replace<F, Fut>(
    sftp: &SftpSession,
    target: &str,
    expected_size: u64,
    operation: F,
) -> Result<u64>
where
    F: FnOnce(SftpFile) -> Fut,
    Fut: Future<Output = Result<(SftpFile, u64)>>,
{
    let (mut temporary, file, preserved_attributes) = begin_remote_replace(sftp, target).await?;
    let (file, written) = match operation(file).await {
        Ok(result) => result,
        Err(error) => {
            let cleanup_result = temporary.cleanup(sftp).await;
            return Err(temporary.include_cleanup_failure(error, cleanup_result));
        }
    };
    publish_remote_replace(
        sftp,
        target,
        temporary,
        file,
        written,
        expected_size,
        preserved_attributes,
    )
    .await
}

/// 建立远端替换的暂存文件；数据阶段由调用方自行用 `race_with_cancel` 包裹，
/// 之后必须调用 [`publish_remote_replace`] 完成校验与发布。
///
/// 这样拆分是为了让发布临界区（flush → 校验大小 → rename）不受取消影响：
/// 取消只能在数据阶段生效，一旦数据写完，发布要么完整执行，要么按
/// `RemoteReplaceError` 的恢复合同收尾。
async fn begin_remote_replace(
    sftp: &SftpSession,
    target: &str,
) -> Result<(RemoteReplaceTemp, SftpFile, Option<FileAttributes>)> {
    let preserved_attributes = preserve_target_attributes(sftp, target).await;
    let (temporary, file) = RemoteReplaceTemp::create(sftp, target).await?;
    Ok((temporary, file, preserved_attributes))
}

/// 数据阶段成功后的收尾：校验写入字节数、flush、校验远端大小、发布、恢复属性。
///
/// 失败时清理暂存文件；发布失败按 [`RemoteReplaceError`] 返回恢复所需信息。
async fn publish_remote_replace(
    sftp: &SftpSession,
    target: &str,
    mut temporary: RemoteReplaceTemp,
    mut file: SftpFile,
    written: u64,
    expected_size: u64,
    preserved_attributes: Option<FileAttributes>,
) -> Result<u64> {
    let validation = async {
        if written != expected_size {
            return Err(anyhow!(
                "Remote replace for {} wrote {} bytes, expected {}",
                target,
                written,
                expected_size
            ));
        }

        file.flush().await.map_err(|error| {
            anyhow!(
                "Failed to finalize remote temporary file after the client wrote {} of {} bytes (WRITE acknowledgement or fsync, {}s request timeout): {}",
                written,
                expected_size,
                SFTP_REQUEST_TIMEOUT_SECS,
                error
            )
        })?;

        let actual_size = file
            .metadata()
            .await
            .map_err(|error| anyhow!("Failed to verify remote temporary file: {}", error))?
            .size
            .ok_or_else(|| {
                anyhow!(
                    "Remote temporary file {} has no reported size",
                    temporary.path
                )
            })?;
        if actual_size != expected_size {
            return Err(anyhow!(
                "Remote replace for {} has remote size {}, expected {}",
                target,
                actual_size,
                expected_size
            ));
        }

        file.shutdown()
            .await
            .map_err(|error| anyhow!("Failed to close remote temporary file: {}", error))?;
        Ok(())
    }
    .await;

    if let Err(error) = validation {
        let _ = file.shutdown().await;
        let cleanup_result = temporary.cleanup(sftp).await;
        return Err(temporary.include_cleanup_failure(error, cleanup_result));
    }

    temporary.commit(sftp, target).await?;

    // Restore the original ownership and permissions now that the staged file
    // has replaced the target. A failure here must not downgrade an already
    // successful transfer: the content is live and correct, only the metadata
    // diverged. Log so operators can spot permission drift, but keep the upload
    // green so callers do not retry a transfer that already succeeded.
    if let Err(error) = restore_target_attributes(sftp, target, preserved_attributes).await {
        tracing::warn!(
            target = %target,
            error = %error,
            "remote file was replaced but its original ownership/permissions could not be restored"
        );
    }

    Ok(written)
}

/// Selects the ownership and permission attributes that must survive a replace.
/// Only uid/gid/permissions are kept so a subsequent SETSTAT cannot clobber
/// size, atime or mtime. mtime is intentionally left to the server so the
/// overwritten file reflects the write time; restoring the original mtime made
/// mtime-based change detection (rsync/web caches, incremental builds) treat
/// the replaced file as unchanged and keep serving stale content. Returns `None`
/// when none of these fields are present, so the restore step is skipped
/// entirely (e.g. first upload to a new path).
fn preserved_replace_attributes(attrs: FileAttributes) -> Option<FileAttributes> {
    let preserved = FileAttributes {
        uid: attrs.uid,
        gid: attrs.gid,
        permissions: attrs.permissions,
        mtime: None,
        size: None,
        user: None,
        group: None,
        atime: None,
    };

    if preserved.uid.is_none() && preserved.gid.is_none() && preserved.permissions.is_none() {
        None
    } else {
        Some(preserved)
    }
}

/// Reads the existing target's ownership and permission attributes so they can
/// be restored after the replace. Returns `None` when the target does not exist
/// yet (first upload) or the server omits these fields, in which case nothing
/// needs restoring. Uses `metadata` (follows symlinks) because `target` is the
/// concrete path being replaced.
async fn preserve_target_attributes(sftp: &SftpSession, target: &str) -> Option<FileAttributes> {
    match sftp.metadata(target).await {
        Ok(attrs) => preserved_replace_attributes(attrs),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => None,
        Err(error) => {
            tracing::warn!(
                target = %target,
                error = %error,
                "could not read existing target metadata before replace; ownership may change"
            );
            None
        }
    }
}

/// Restores the preserved ownership and permissions onto the replaced target
/// via SETSTAT. Only the attributes captured by [`preserve_target_attributes`]
/// are sent; unset fields are omitted from the request so size/atime/mtime are
/// left untouched.
async fn restore_target_attributes(
    sftp: &SftpSession,
    target: &str,
    attributes: Option<FileAttributes>,
) -> Result<()> {
    let Some(attributes) = attributes else {
        return Ok(());
    };

    sftp.set_metadata(target, attributes)
        .await
        .map_err(|error| anyhow!("Failed to restore ownership/permissions for {target}: {error}"))
}

fn expected_chunk_len(offset: u64, total_size: u64) -> Result<usize> {
    if offset >= total_size {
        return Err(anyhow!(
            "SFTP pipeline scheduled an out-of-range chunk at offset {} for {} bytes",
            offset,
            total_size
        ));
    }
    Ok(std::cmp::min(PIPELINE_CHUNK_SIZE as u64, total_size - offset) as usize)
}

fn validate_chunk_len(offset: u64, total_size: u64, actual_len: usize) -> Result<()> {
    let expected = expected_chunk_len(offset, total_size)?;
    if actual_len != expected {
        return Err(anyhow!(
            "SFTP short read at offset {}: received {} bytes, expected {}",
            offset,
            actual_len,
            expected
        ));
    }
    Ok(())
}

/// 把流水线分片读满。
///
/// SFTP 只要求服务端「最多」返回请求长度，**不保证一次读满**：短读是合法应答。
/// 隧道/堡垒机/中继在压力下会真的只回一部分（issue #363：请求 61440 字节，
/// 经 JumpServer 拿到 32768），此时整条下载不能就此失败——剩下的字节要在
/// 同一个分片内、按已读到的偏移继续读，直到凑满 `expected_len`。
/// 这样下游拿到的仍然是与 `validate_chunk_len` 约定一致的「长度恰好」分片，
/// 流水线的连续写与进度累计都不用改。
async fn read_chunk_fully<F, Fut>(offset: u64, expected_len: usize, mut read: F) -> Result<Vec<u8>>
where
    F: FnMut(u64, u32) -> Fut,
    Fut: Future<Output = std::result::Result<Vec<u8>, SftpError>>,
{
    let mut buffer: Vec<u8> = Vec::with_capacity(expected_len);
    while buffer.len() < expected_len {
        let chunk_offset = offset + buffer.len() as u64;
        let missing = expected_len - buffer.len();
        let chunk = match read(chunk_offset, missing as u32).await {
            Ok(chunk) => chunk,
            Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                return Err(unexpected_eof_error(chunk_offset, missing));
            }
            Err(error) => {
                return Err(anyhow!(
                    "SFTP read failed at offset {} ({} bytes): {}",
                    chunk_offset,
                    missing,
                    error
                ));
            }
        };
        if chunk.len() > missing {
            return Err(anyhow!(
                "SFTP read at offset {} returned {} bytes for a {} byte request",
                chunk_offset,
                chunk.len(),
                missing
            ));
        }
        if chunk.is_empty() {
            return Err(unexpected_eof_error(chunk_offset, missing));
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer)
}

fn unexpected_eof_error(offset: u64, missing: usize) -> anyhow::Error {
    anyhow!(
        "Unexpected EOF while reading remote file at offset {}: expected {} more bytes",
        offset,
        missing
    )
}

async fn abort_pipeline_reads<T: 'static>(reads: &mut JoinSet<T>) {
    reads.abort_all();
    while reads.join_next().await.is_some() {}
}

fn ensure_not_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(TransferCancelled.into());
    }
    Ok(())
}

/// 取消标志的轮询间隔：`race_with_cancel` 用它检测取消。
///
/// 100 ms 对人是即时的，同时轮询开销可以忽略（每个上传文件并发期最多几个）。
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 在途网络请求与取消标志竞速：取消只能在 await 边界生效。
///
/// `ensure_not_cancelled` 这类协作式检查只在 chunk/文件之间执行；一旦请求卡在
/// 无响应的服务器上（如网络中断、服务端停摆），要等满请求超时
/// 才能脱身，期间整个传输车道被占死、取消按钮形同虚设。这里用 `select!` 让
/// 在途 future 与取消轮询竞速，取消后立即返回。
///
/// 被打断的写入会留下远端暂存文件：原始文件不受影响（发布走 rename），暂存
/// 残留是刻意接受的取舍——在已停摆的链路上做清理同样会卡住。
async fn race_with_cancel<T>(
    cancelled: &AtomicBool,
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    let watch = async {
        loop {
            ensure_not_cancelled(cancelled)?;
            tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
        }
    };
    tokio::select! {
        result = watch => result,
        result = fut => result,
    }
}

/// 递归扫描本地目录，产出待上传条目：`(路径, 是否目录, 文件大小)`。
///
/// 符号链接需要显式处理：上传时会 `File::open` 跟随链接读取真实内容，
/// 因此不能用链接自身的大小（目标路径字符串长度）作为 expected_size，
/// 否则写入字节数校验必然失败并中止整个目录上传。
/// - 指向文件的链接：跟随解析，按真实大小上传；
/// - 指向目录的链接：跳过，避免把目标内容重复上传且防止环；
/// - 坏链（目标不存在/不可访问）：跳过。
fn scan_local_dir_entries(
    local_base: &std::path::Path,
    cancelled: &AtomicBool,
) -> Result<Vec<(std::path::PathBuf, bool, u64)>> {
    let mut entries: Vec<(std::path::PathBuf, bool, u64)> = Vec::new();
    let mut dirs_to_scan = vec![local_base.to_path_buf()];

    while let Some(dir) = dirs_to_scan.pop() {
        ensure_not_cancelled(cancelled)?;
        let read_dir = std::fs::read_dir(&dir)
            .map_err(|e| anyhow!("Failed to read directory {:?}: {}", dir, e))?;

        for entry in read_dir {
            let entry = entry.map_err(|e| anyhow!("Failed to read entry: {}", e))?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|e| anyhow!("Failed to get metadata for {:?}: {}", path, e))?;

            if metadata.file_type().is_symlink() {
                let target = match std::fs::metadata(&path) {
                    Ok(target) => target,
                    Err(_) => continue,
                };
                if target.is_dir() {
                    continue;
                }
                entries.push((path, false, target.len()));
            } else if metadata.is_dir() {
                entries.push((path.clone(), true, 0));
                dirs_to_scan.push(path);
            } else {
                entries.push((path, false, metadata.len()));
            }
        }
    }

    Ok(entries)
}

struct SftpHandler {
    identity: HostKeyIdentity,
    host_key_verifier: HostKeyVerifier,
    accepted_server_public_key: Option<Arc<StdMutex<Option<String>>>>,
    /// 最近一次 CHANNEL_OPEN_FAILURE 的服务器侧描述（russh 错误链只保留原因码枚举）。
    last_open_failure: Option<Arc<StdMutex<Option<(russh::ChannelOpenFailure, String)>>>>,
}

impl SftpHandler {
    fn new(identity: HostKeyIdentity, host_key_verifier: HostKeyVerifier) -> Self {
        Self {
            identity,
            host_key_verifier,
            accepted_server_public_key: None,
            last_open_failure: None,
        }
    }

    fn with_server_public_key_capture(
        identity: HostKeyIdentity,
        host_key_verifier: HostKeyVerifier,
        accepted_server_public_key: Arc<StdMutex<Option<String>>>,
    ) -> Self {
        Self {
            identity,
            host_key_verifier,
            accepted_server_public_key: Some(accepted_server_public_key),
            last_open_failure: None,
        }
    }

    /// 附带共享槽位，捕获服务器拒绝通道时回传的描述文本。
    fn with_open_failure_capture(
        mut self,
        slot: Arc<StdMutex<Option<(russh::ChannelOpenFailure, String)>>>,
    ) -> Self {
        self.last_open_failure = Some(slot);
        self
    }
}

impl client::Handler for SftpHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_identity: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let server_public_key = match server_identity {
            PublicKeyOrCertificate::PublicKey { key, .. } => key,
            PublicKeyOrCertificate::Certificate(_) => {
                return Err(anyhow!(
                    "SSH host certificates are not supported for {}",
                    self.identity
                ));
            }
        };
        let acceptance = self
            .host_key_verifier
            .verify(&self.identity, server_public_key)
            .map_err(anyhow::Error::from)?;
        match acceptance {
            HostKeyAcceptance::Known => {}
            HostKeyAcceptance::AcceptedNew => {
                let details = HostKeyDetails::from_public_key(server_public_key);
                tracing::warn!(
                    target: "ssh.host_key",
                    identity = %self.identity,
                    algorithm = %details.algorithm,
                    fingerprint = %details.fingerprint,
                    "accepted and persisted a new SFTP SSH host key"
                );
            }
            HostKeyAcceptance::AcceptedOnce => {
                let details = HostKeyDetails::from_public_key(server_public_key);
                tracing::warn!(
                    target: "ssh.host_key",
                    identity = %self.identity,
                    algorithm = %details.algorithm,
                    fingerprint = %details.fingerprint,
                    "accepted an SFTP SSH host key once after explicit confirmation"
                );
            }
            HostKeyAcceptance::Insecure => {
                let details = HostKeyDetails::from_public_key(server_public_key);
                tracing::warn!(
                    target: "ssh.host_key",
                    identity = %self.identity,
                    algorithm = %details.algorithm,
                    fingerprint = %details.fingerprint,
                    "accepted an SFTP SSH host key using explicit insecure mode"
                );
            }
        }
        if let Some(capture) = &self.accepted_server_public_key {
            *capture
                .lock()
                .map_err(|_| anyhow!("SFTP server host key capture lock was poisoned"))? =
                Some(server_public_key.to_string());
        }
        Ok(true)
    }

    /// 服务器拒绝通道打开请求时的回调：把被 russh 丢弃的描述文本记录到共享槽位。
    async fn channel_open_failure(
        &mut self,
        channel: russh::ChannelId,
        reason: russh::ChannelOpenFailure,
        description: &str,
        _language: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        tracing::warn!(
            target: "ssh.channel",
            identity = %self.identity,
            channel = ?channel,
            reason = ?reason,
            description = %description,
            "SFTP: SSH 服务器拒绝打开通道"
        );
        if let Some(slot) = &self.last_open_failure {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some((reason, description.to_string()));
            }
        }
        Ok(())
    }
}

fn sftp_auth_failure_messages() -> AuthFailureMessages {
    AuthFailureMessages {
        password_failed: t!("Sftp.auth_password_failed").to_string(),
        certificate_failed: t!("Sftp.auth_certificate_failed").to_string(),
        public_key_failed: t!("Sftp.auth_public_key_failed").to_string(),
        agent_connect_failed: t!("Sftp.auth_agent_connect_failed").to_string(),
        agent_no_identities: t!("Sftp.auth_agent_no_identities").to_string(),
        agent_auth_failed: t!("Sftp.auth_agent_failed").to_string(),
        auto_publickey_failed: t!("Sftp.auth_auto_publickey_failed").to_string(),
        none_failed: t!("Sftp.auth_none_failed").to_string(),
        no_local_identity: t!("Sftp.auth_no_local_identity").to_string(),
        auto_publickey_next_step: t!("Sftp.auth_auto_publickey_next_step").to_string(),
        keyboard_interactive_required: t!("Sftp.auth_keyboard_interactive_required").to_string(),
        keyboard_interactive_failed: t!("Sftp.auth_keyboard_interactive_failed").to_string(),
        keyboard_interactive_no_prompt: t!("Sftp.auth_keyboard_interactive_no_prompt").to_string(),
        keyboard_interactive_cancelled: t!("Sftp.auth_keyboard_interactive_cancelled").to_string(),
        chain_failed: t!("Sftp.auth_chain_failed").to_string(),
        chain_incomplete: t!("Sftp.auth_chain_incomplete").to_string(),
        chain_unsupported_factor: t!("Sftp.auth_chain_unsupported_factor").to_string(),
    }
}

/// 通过代理建立TCP连接
async fn sftp_connect_via_proxy(
    proxy: &ProxyConnectConfig,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    let proxy_addr = format!("{}:{}", proxy.host, proxy.port);

    match proxy.proxy_type {
        ProxyType::Socks5 => {
            use tokio_socks::tcp::Socks5Stream;

            let stream = if let (Some(username), Some(password)) =
                (&proxy.username, &proxy.password)
            {
                Socks5Stream::connect_with_password(
                    proxy_addr.as_str(),
                    (target_host, target_port),
                    username,
                    password,
                )
                .await
                .map_err(|e| {
                    anyhow::anyhow!(t!("Sftp.socks5_proxy_connect_failed", error = e).to_string())
                })?
            } else {
                Socks5Stream::connect(proxy_addr.as_str(), (target_host, target_port))
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!(
                            t!("Sftp.socks5_proxy_connect_failed", error = e).to_string()
                        )
                    })?
            };

            Ok(stream.into_inner())
        }
        ProxyType::Http => {
            let stream = TcpStream::connect(&proxy_addr).await.map_err(|e| {
                anyhow::anyhow!(t!("Sftp.http_proxy_connect_failed", error = e).to_string())
            })?;

            let connect_request = if let (Some(username), Some(password)) =
                (&proxy.username, &proxy.password)
            {
                let credentials = format!("{}:{}", username, password);
                let encoded = base64_encode(&credentials);
                format!(
                    "CONNECT {}:{} HTTP/1.1\r\nHost: {}:{}\r\nProxy-Authorization: Basic {}\r\n\r\n",
                    target_host, target_port, target_host, target_port, encoded
                )
            } else {
                format!(
                    "CONNECT {}:{} HTTP/1.1\r\nHost: {}:{}\r\n\r\n",
                    target_host, target_port, target_host, target_port
                )
            };

            use tokio::io::{AsyncBufReadExt, BufReader};

            let (reader, mut writer) = stream.into_split();
            writer.write_all(connect_request.as_bytes()).await?;

            let mut reader = BufReader::new(reader);
            let mut response_line = String::new();
            reader.read_line(&mut response_line).await?;

            if !response_line.contains("200") {
                anyhow::bail!(t!(
                    "Sftp.http_proxy_connection_failed",
                    response = response_line.trim()
                ));
            }

            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await?;
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }

            Ok(reader.into_inner().reunite(writer)?)
        }
    }
}

/// 简单的Base64编码
fn base64_encode(input: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let bytes = input.as_bytes();
    let mut result = Vec::new();

    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;

        let n = (b0 << 16) | (b1 << 8) | b2;

        result.push(ALPHABET[((n >> 18) & 0x3F) as usize]);
        result.push(ALPHABET[((n >> 12) & 0x3F) as usize]);

        if chunk.len() > 1 {
            result.push(ALPHABET[((n >> 6) & 0x3F) as usize]);
        } else {
            result.push(b'=');
        }

        if chunk.len() > 2 {
            result.push(ALPHABET[(n & 0x3F) as usize]);
        } else {
            result.push(b'=');
        }
    }

    String::from_utf8(result).unwrap()
}

enum SessionOwner {
    Owned {
        session: Handle<SftpHandler>,
        _jump_session: Option<Handle<SftpHandler>>,
    },
    Shared {
        client: Arc<Mutex<RusshClient>>,
    },
    #[cfg(test)]
    Test,
}

struct OwnerLookupChannel(Option<russh::Channel<client::Msg>>);

impl OwnerLookupChannel {
    fn new(channel: russh::Channel<client::Msg>) -> Self {
        Self(Some(channel))
    }

    fn channel(&mut self) -> &mut russh::Channel<client::Msg> {
        self.0
            .as_mut()
            .expect("owner lookup channel is available until it is closed")
    }

    async fn close(mut self) {
        if let Some(channel) = self.0.take() {
            let _ = channel.close().await;
        }
    }
}

impl Drop for OwnerLookupChannel {
    fn drop(&mut self) {
        let Some(channel) = self.0.take() else {
            return;
        };

        tokio::spawn(async move {
            let _ = channel.close().await;
        });
    }
}

pub struct RusshSftpClient {
    sftp: SftpSession,
    owner: SessionOwner,
    accepted_server_public_key: Option<String>,
    /// 懒初始化的原始 SFTP 会话，用于流水线下载
    raw_sftp: Option<Arc<RawSftpSession>>,
    owner_names: BTreeMap<u32, Option<String>>,
    owner_lookup_disabled: bool,
    /// 会话是否走「堡垒机直连」（会话即堡垒机，SFTP 根目录由 JumpServer 的
    /// 「文件管理根目录」决定）。用于把「路径不存在」翻译成用户能行动的话。
    bastion_direct: bool,
}

impl RusshSftpClient {
    #[cfg(test)]
    fn for_test(sftp: SftpSession, raw_sftp: Option<Arc<RawSftpSession>>) -> Self {
        Self {
            sftp,
            owner: SessionOwner::Test,
            accepted_server_public_key: None,
            raw_sftp,
            owner_names: BTreeMap::new(),
            owner_lookup_disabled: false,
            bastion_direct: false,
        }
    }

    pub async fn connect_with_client(client: Arc<Mutex<RusshClient>>) -> Result<Self> {
        let (channel, bastion_direct) = {
            let mut guard = client.lock().await;
            let bastion_direct = guard.is_bastion_direct();
            (guard.open_raw_channel().await?, bastion_direct)
        };
        channel.request_subsystem(true, "sftp").await?;
        let sftp = SftpSession::new_with_config(
            channel.into_stream(),
            sftp_session_config(SftpTransport::Shared),
        )
        .await?;

        Ok(Self {
            sftp,
            owner: SessionOwner::Shared { client },
            accepted_server_public_key: None,
            raw_sftp: None,
            owner_names: BTreeMap::new(),
            owner_lookup_disabled: false,
            bastion_direct,
        })
    }

    /// For unattended file operations, never open a second channel to execute an owner lookup.
    pub fn disable_owner_lookup(&mut self) {
        self.owner_lookup_disabled = true;
    }

    /// Close a dedicated short-lived session without affecting a shared terminal transport.
    pub async fn close_owned(self) {
        const CLOSE_GRACE: Duration = Duration::from_secs(1);
        if let SessionOwner::Owned { session, _jump_session } = self.owner {
            let _ = self.sftp.close().await;
            // Keep the jump transport alive until queued channel closes have drained.
            let _ = tokio::time::timeout(CLOSE_GRACE, async {
                let _ = session.disconnect(russh::Disconnect::ByApplication, "", "English").await;
                let _ = session.await;
            }).await;
        }
    }

    pub(crate) fn accepted_server_public_key(&self) -> Option<&str> {
        self.accepted_server_public_key.as_deref()
    }

    /// 这条客户端是否借用交互会话的连接（终端所在会话）。
    ///
    /// 共享连接上的批量写入要给用户按键让路：SFTP 不怕慢几十毫秒，
    /// 终端输入怕。
    fn shares_interactive_transport(&self) -> bool {
        matches!(self.owner, SessionOwner::Shared { .. })
    }

    /// 共享连接写下一块前的让路点；独占连接没有交互流量，直接返回。
    async fn wait_for_interactive_input(&self) {
        if self.shares_interactive_transport() {
            ssh::yield_to_user_input().await;
        }
    }

    /// 流水线下载的并发读上限：独占连接用满预算，共享连接收窄到与写窗口
    /// 同量级，避免 SFTP 通道把终端连接的 SSH 窗口占满。
    fn pipeline_read_limit(&self) -> usize {
        if self.shares_interactive_transport() {
            SHARED_MAX_CONCURRENT_READS
        } else {
            MAX_INFLIGHT_REQUESTS
        }
    }

    pub(crate) async fn ensure_copy_directory(&mut self, path: &str) -> Result<()> {
        let create_error = match self.sftp.create_dir(path).await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };

        match self.sftp.symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(anyhow!(
                "Cannot copy a directory to {} because the existing target is not a directory; choose Keep Both or Skip instead",
                path
            )),
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Err(
                anyhow!("Failed to create directory {}: {}", path, create_error),
            ),
            Err(inspect_error) => Err(anyhow!(
                "Failed to create directory {} ({}), and failed to inspect the target safely: {}",
                path,
                create_error,
                inspect_error
            )),
        }
    }

    pub(crate) async fn begin_directory_replace(
        &mut self,
        target: &str,
    ) -> Result<RemoteDirectoryReplace> {
        RemoteDirectoryReplace::create(&self.sftp, target).await
    }

    pub(crate) async fn abort_directory_replace(
        &mut self,
        mut replacement: RemoteDirectoryReplace,
    ) -> Result<()> {
        replacement.cleanup(&self.sftp).await
    }

    pub(crate) async fn commit_directory_replace(
        &mut self,
        replacement: RemoteDirectoryReplace,
        target: &str,
    ) -> Result<()> {
        replacement.commit(&self.sftp, target).await
    }

    pub(crate) async fn reserve_direct_copy_target(
        &mut self,
        path: &str,
        is_dir: bool,
    ) -> Result<()> {
        if is_dir {
            self.sftp
                .create_dir(path)
                .await
                .map_err(|error| anyhow!("Failed to reserve directory {path}: {error}"))?;
        } else {
            let _file = self
                .sftp
                .open_with_flags(
                    path,
                    OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
                )
                .await
                .map_err(|error| anyhow!("Failed to reserve file {path}: {error}"))?;
        }
        Ok(())
    }

    async fn resolve_entry_owners(&mut self, entries: &mut [FileEntry]) {
        if !self.owner_lookup_disabled {
            let unresolved = entries
                .iter()
                .filter(|entry| entry.user.as_deref().is_none_or(|user| user.is_empty()))
                .filter_map(|entry| entry.uid)
                .filter(|uid| !self.owner_names.contains_key(uid))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(OWNER_LOOKUP_BATCH_SIZE)
                .collect::<Vec<_>>();

            if !unresolved.is_empty() {
                match self.lookup_owner_names(&unresolved).await {
                    Ok(mut names) => {
                        for uid in unresolved {
                            self.owner_names.insert(uid, names.remove(&uid));
                        }
                    }
                    Err(error) => {
                        tracing::debug!(
                            "SFTP owner name lookup is unavailable; keeping numeric UIDs: {}",
                            error
                        );
                        self.owner_lookup_disabled = true;
                    }
                }
            }
        }

        for entry in entries {
            if entry.user.as_deref().is_some_and(|user| !user.is_empty()) {
                continue;
            }

            let Some(uid) = entry.uid else {
                continue;
            };
            if let Some(Some(user)) = self.owner_names.get(&uid) {
                entry.user = Some(user.clone());
            }
        }
    }

    async fn lookup_owner_names(&self, uids: &[u32]) -> Result<BTreeMap<u32, String>> {
        if uids.is_empty() {
            return Ok(BTreeMap::new());
        }

        let command = build_owner_lookup_command(uids);
        let (stdout, exit_status) = self.run_owner_lookup_command(&command).await?;
        if exit_status != 0 {
            return Err(anyhow!(
                "remote owner lookup command exited with status {}",
                exit_status
            ));
        }

        Ok(parse_owner_lookup_output(&stdout))
    }

    async fn run_owner_lookup_command(&self, command: &str) -> Result<(String, u32)> {
        tokio::time::timeout(OWNER_LOOKUP_TIMEOUT, async {
            let channel = match &self.owner {
                SessionOwner::Owned { session, .. } => session.channel_open_session().await?,
                SessionOwner::Shared { client } => {
                    let mut guard = client.lock().await;
                    guard.open_raw_channel().await?
                }
                #[cfg(test)]
                SessionOwner::Test => {
                    anyhow::bail!("test SFTP client does not own an SSH transport")
                }
            };
            let mut channel = OwnerLookupChannel::new(channel);

            channel.channel().exec(true, command).await?;

            let mut stdout = Vec::new();
            let mut exit_status = None;
            let mut exit_signal = None;

            while let Some(message) = channel.channel().wait().await {
                match message {
                    ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                    ChannelMsg::ExitStatus {
                        exit_status: status,
                    } => exit_status = Some(status),
                    ChannelMsg::ExitSignal {
                        signal_name,
                        error_message,
                        ..
                    } => {
                        exit_signal = Some((format!("{signal_name:?}"), error_message));
                        break;
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }

            channel.close().await;

            if let Some((signal_name, error_message)) = exit_signal {
                return Err(anyhow!(
                    "remote owner lookup terminated by signal {}: {}",
                    signal_name,
                    error_message
                ));
            }

            let exit_status = exit_status.ok_or_else(|| {
                anyhow!("remote owner lookup closed without reporting an exit status")
            })?;

            Ok((String::from_utf8_lossy(&stdout).into_owned(), exit_status))
        })
        .await
        .map_err(|_| anyhow!("remote owner lookup timed out"))?
    }

    /// 在已有 SSH 连接上创建一个新的 RawSftpSession 用于流水线操作
    async fn get_or_create_raw_session(&mut self) -> Result<Arc<RawSftpSession>> {
        if let Some(ref raw) = self.raw_sftp {
            return Ok(Arc::clone(raw));
        }

        let channel = match &self.owner {
            SessionOwner::Owned { session, .. } => {
                let channel = session.channel_open_session().await?;
                channel.request_subsystem(true, "sftp").await?;
                channel
            }
            SessionOwner::Shared { client } => {
                let channel = {
                    let mut guard = client.lock().await;
                    guard.open_raw_channel().await?
                };
                channel.request_subsystem(true, "sftp").await?;
                channel
            }
            #[cfg(test)]
            SessionOwner::Test => {
                anyhow::bail!("test SFTP client does not own an SSH transport")
            }
        };

        let mut raw = RawSftpSession::new(channel.into_stream());
        raw.init()
            .await
            .map_err(|e| anyhow!("Failed to init raw SFTP session: {}", e))?;

        // 尝试查询 limits@openssh.com 扩展并设置限制
        if let Ok(limits_ext) = raw.limits().await {
            let limits: Limits = limits_ext.into();
            raw.set_limits(limits);
        }

        raw.set_timeout(SFTP_REQUEST_TIMEOUT_SECS);

        let raw = Arc::new(raw);
        self.raw_sftp = Some(Arc::clone(&raw));
        Ok(raw)
    }

    /// Read a remote file in bounded parallel chunks and write only contiguous,
    /// exactly-sized chunks to the caller's temporary file.
    async fn pipelined_read_into_writer<F>(
        raw_session: Arc<RawSftpSession>,
        remote_path: &str,
        total_size: u64,
        max_in_flight: usize,
        cancelled: &AtomicBool,
        writer: &mut BufWriter<File>,
        mut on_progress: F,
    ) -> Result<u64>
    where
        F: FnMut(u64),
    {
        let handle_result = raw_session
            .open(remote_path, OpenFlags::READ, FileAttributes::default())
            .await
            .map_err(|error| anyhow!("Failed to open remote file {}: {}", remote_path, error))?;
        let file_handle = handle_result.handle;
        let chunk_size = PIPELINE_CHUNK_SIZE as u64;
        let total_chunks = total_size.div_ceil(chunk_size);
        let mut reads = JoinSet::new();
        let mut next_request = 0u64;
        let mut pending: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let mut next_offset = 0u64;
        let mut transferred = 0u64;
        let mut result = Ok(());

        while next_request < total_chunks || !reads.is_empty() {
            if let Err(error) = ensure_not_cancelled(cancelled) {
                result = Err(error);
                break;
            }

            while next_request < total_chunks && reads.len() < max_in_flight {
                let offset = next_request * chunk_size;
                let expected_len = expected_chunk_len(offset, total_size)?;
                let raw = Arc::clone(&raw_session);
                let handle = file_handle.clone();
                reads.spawn(async move {
                    // 短读（服务端只回一部分）在这里被续读补齐，而不是让整个
                    // 下载失败；补齐后的分片长度必然等于 `expected_len`。
                    let session = Arc::clone(&raw);
                    let fetch = move |chunk_offset: u64, len: u32| {
                        let session = Arc::clone(&session);
                        let handle = handle.clone();
                        async move {
                            session
                                .read(handle, chunk_offset, len)
                                .await
                                .map(|data| data.data)
                        }
                    };
                    read_chunk_fully(offset, expected_len, fetch)
                        .await
                        .map(|data| (offset, data))
                });
                next_request += 1;
            }

            let Some(joined) = reads.join_next().await else {
                result = Err(anyhow!(
                    "SFTP pipeline ended before all chunks were received"
                ));
                break;
            };
            let chunk = match joined {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(error)) => {
                    result = Err(error);
                    break;
                }
                Err(error) => {
                    result = Err(anyhow!("SFTP read task failed: {}", error));
                    break;
                }
            };

            if pending.insert(chunk.0, chunk.1).is_some() {
                result = Err(anyhow!(
                    "SFTP pipeline returned duplicate chunk at offset {}",
                    chunk.0
                ));
                break;
            }

            let drain_result: Result<()> = async {
                while let Some(data) = pending.remove(&next_offset) {
                    validate_chunk_len(next_offset, total_size, data.len())?;
                    writer
                        .write_all(&data)
                        .await
                        .map_err(|error| anyhow!("Failed to write to local file: {}", error))?;
                    let bytes = data.len() as u64;
                    transferred += bytes;
                    next_offset += bytes;
                    on_progress(transferred);
                }
                Ok(())
            }
            .await;
            if let Err(error) = drain_result {
                result = Err(error);
                break;
            }
        }

        if result.is_ok() {
            if next_offset != total_size || transferred != total_size || !pending.is_empty() {
                result = Err(anyhow!(
                    "SFTP pipeline did not cover the complete remote file: wrote {} of {} bytes (next offset {}, pending chunks {})",
                    transferred,
                    total_size,
                    next_offset,
                    pending.len()
                ));
            }
        }

        if result.is_err() {
            abort_pipeline_reads(&mut reads).await;
        }

        let close_result = raw_session.close(file_handle).await;
        match (result, close_result) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(anyhow!("Failed to close remote file: {}", error)),
            (Ok(()), Ok(_)) => Ok(transferred),
        }
    }

    /// 流水线下载：通过 RawSftpSession 发起多个并发读请求
    async fn pipelined_download(
        raw_session: Arc<RawSftpSession>,
        remote_path: &str,
        local_path: &str,
        total_size: u64,
        max_in_flight: usize,
        cancelled: &AtomicBool,
        progress: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<()> {
        let target = Path::new(local_path);
        let (temporary, local_file) = LocalDownloadTemp::create(target).await?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, local_file);
        let start_time = Instant::now();
        let mut last_update = Instant::now();

        let result = Self::pipelined_read_into_writer(
            raw_session,
            remote_path,
            total_size,
            max_in_flight,
            cancelled,
            &mut writer,
            |transferred| {
                let now = Instant::now();
                if now.duration_since(last_update).as_millis() >= 100 {
                    let elapsed = start_time.elapsed().as_secs_f64();
                    progress(TransferProgress {
                        transferred,
                        total: total_size,
                        speed: if elapsed > 0.0 {
                            transferred as f64 / elapsed
                        } else {
                            0.0
                        },
                        current_file: None,
                        current_file_transferred: 0,
                        current_file_total: 0,
                    });
                    last_update = now;
                }
            },
        )
        .await;

        let transferred = result?;
        progress(TransferProgress {
            transferred,
            total: total_size,
            speed: 0.0,
            current_file: None,
            current_file_transferred: 0,
            current_file_total: 0,
        });
        writer
            .flush()
            .await
            .map_err(|error| anyhow!("Failed to flush local file: {}", error))?;
        writer
            .into_inner()
            .sync_all()
            .await
            .map_err(|error| anyhow!("Failed to sync local file: {}", error))?;
        temporary.commit(target).await
    }

    /// 流水线下载（目录内文件），带 current_file 进度信息
    #[allow(clippy::too_many_arguments)]
    async fn pipelined_download_with_file_progress(
        raw_session: Arc<RawSftpSession>,
        remote_path: &str,
        local_path: &str,
        total_size: u64,
        file_name: &str,
        file_total: u64,
        dir_total: u64,
        start_time: Instant,
        max_in_flight: usize,
        transferred_total: &AtomicU64,
        published: &ProgressHighWater,
        cancelled: &AtomicBool,
        progress: &(dyn Fn(TransferProgress) + Send + Sync),
    ) -> Result<()> {
        let target = Path::new(local_path);
        let (temporary, local_file) = LocalDownloadTemp::create(target).await?;
        let mut writer = BufWriter::with_capacity(BUFFER_SIZE, local_file);
        let mut current_file_transferred = 0u64;
        let mut reported_file_transferred = 0u64;

        let result = Self::pipelined_read_into_writer(
            raw_session,
            remote_path,
            total_size,
            max_in_flight,
            cancelled,
            &mut writer,
            |transferred| {
                current_file_transferred = transferred;
                let delta = transferred.saturating_sub(reported_file_transferred);
                reported_file_transferred = transferred;
                let total_transferred =
                    transferred_total.fetch_add(delta, Ordering::Relaxed) + delta;
                let displayed_transferred = published.publish(total_transferred);
                let elapsed = start_time.elapsed().as_secs_f64();
                progress(TransferProgress {
                    transferred: displayed_transferred,
                    total: dir_total,
                    speed: if elapsed > 0.0 {
                        displayed_transferred as f64 / elapsed
                    } else {
                        0.0
                    },
                    current_file: Some(file_name.to_owned()),
                    current_file_transferred,
                    current_file_total: file_total,
                });
            },
        )
        .await;

        result?;
        writer
            .flush()
            .await
            .map_err(|error| anyhow!("Failed to flush local file: {}", error))?;
        writer
            .into_inner()
            .sync_all()
            .await
            .map_err(|error| anyhow!("Failed to sync local file: {}", error))?;
        temporary.commit(target).await?;
        Ok(())
    }

    /// 串行下载（小文件或 raw session 不可用时的后备）
    async fn serial_download_file(
        &mut self,
        remote_path: &str,
        local_path: &str,
        total_size: u64,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        let mut remote_file = self
            .sftp
            .open_with_flags(remote_path, OpenFlags::READ)
            .await
            .map_err(|e| anyhow!("Failed to open remote file {}: {}", remote_path, e))?;

        let target = Path::new(local_path);
        let (temporary, local_file) = LocalDownloadTemp::create(target).await?;
        let mut local_file = BufWriter::with_capacity(BUFFER_SIZE, local_file);

        let mut buffer = vec![0u8; BUFFER_SIZE];
        let mut transferred = 0u64;
        let mut last_update = Instant::now();
        let mut speed_samples: Vec<f64> = Vec::new();

        loop {
            ensure_not_cancelled(&cancelled)?;
            let bytes_read = remote_file
                .read(&mut buffer)
                .await
                .map_err(|e| anyhow!("Failed to read from remote file: {}", e))?;

            if bytes_read == 0 {
                break;
            }

            let remaining = total_size.saturating_sub(transferred);
            if bytes_read as u64 > remaining {
                return Err(anyhow!(
                    "Remote file {} changed during download: received {} bytes beyond expected size {}",
                    remote_path,
                    bytes_read,
                    total_size
                ));
            }

            local_file
                .write_all(&buffer[..bytes_read])
                .await
                .map_err(|e| anyhow!("Failed to write to local file: {}", e))?;

            transferred += bytes_read as u64;

            let now = Instant::now();
            let elapsed = now.duration_since(last_update).as_secs_f64();

            if elapsed >= 0.1 {
                let speed = bytes_read as f64 / elapsed;
                speed_samples.push(speed);
                if speed_samples.len() > 10 {
                    speed_samples.remove(0);
                }

                let avg_speed = speed_samples.iter().sum::<f64>() / speed_samples.len() as f64;

                progress(TransferProgress {
                    transferred,
                    total: total_size,
                    speed: avg_speed,
                    current_file: None,
                    current_file_transferred: 0,
                    current_file_total: 0,
                });

                last_update = now;
            }
        }

        if transferred != total_size {
            return Err(anyhow!(
                "Unexpected EOF while downloading {}: received {} of {} bytes",
                remote_path,
                transferred,
                total_size
            ));
        }

        progress(TransferProgress {
            transferred,
            total: total_size,
            speed: 0.0,
            current_file: None,
            current_file_transferred: 0,
            current_file_total: 0,
        });

        local_file
            .flush()
            .await
            .map_err(|e| anyhow!("Failed to flush local file: {}", e))?;
        local_file
            .into_inner()
            .sync_all()
            .await
            .map_err(|e| anyhow!("Failed to sync local file: {}", e))?;

        temporary.commit(target).await
    }

    pub(crate) async fn copy_file_to(
        &mut self,
        target: &mut Self,
        request: CopyFileRequest<'_>,
    ) -> Result<()> {
        let source_path = request.source_path.to_owned();
        let target_path = request.target_path.to_owned();
        let file_size = request.file_size;
        let completed = request.completed;
        let total = request.total;
        let cancelled = request.cancelled;
        let progress = request.progress;
        let source_path_for_error = source_path.clone();
        let target_path_for_error = target_path.clone();
        let target_path_for_write = target_path.clone();

        let mut source_file = self
            .sftp
            .open_with_flags(&source_path, OpenFlags::READ)
            .await
            .map_err(|error| anyhow!("Failed to open {}: {}", source_path, error))?;
        let file_name = request
            .source_path
            .rsplit('/')
            .next()
            .unwrap_or(request.source_path)
            .to_string();
        let started_at = Instant::now();
        // 服务器间复制的目标连接同样可能是侧边栏借用的交互连接。
        let target_shares_interactive = target.shares_interactive_transport();
        let result = with_remote_replace(
            &target.sftp,
            &target_path,
            file_size,
            move |mut target_file| async move {
                let mut buffer = vec![0u8; BUFFER_SIZE];
                let mut file_transferred = 0u64;

                loop {
                    ensure_not_cancelled(&cancelled)?;
                    let read = source_file
                        .read(&mut buffer)
                        .await
                        .map_err(|error| anyhow!("Failed to read {}: {}", source_path, error))?;
                    if read == 0 {
                        break;
                    }
                    if target_shares_interactive {
                        ssh::yield_to_user_input().await;
                    }
                    target_file
                        .write_all(&buffer[..read])
                        .await
                        .map_err(|error| {
                            anyhow!("Failed to write {}: {}", target_path_for_write, error)
                        })?;
                    file_transferred += read as u64;
                    let elapsed = started_at.elapsed().as_secs_f64();
                    (progress)(TransferProgress {
                        transferred: completed + file_transferred,
                        total,
                        speed: if elapsed > 0.0 {
                            file_transferred as f64 / elapsed
                        } else {
                            0.0
                        },
                        current_file: Some(file_name.clone()),
                        current_file_transferred: file_transferred,
                        current_file_total: file_size,
                    });
                }

                Ok((target_file, file_transferred))
            },
        )
        .await;

        result.map(|_| ()).map_err(|error| {
            anyhow!(
                "Failed to copy {} to {} without replacing the original: {}",
                source_path_for_error,
                target_path_for_error,
                error
            )
        })
    }
}

fn build_sftp_russh_config(
    ssh_config: &SshConnectConfig,
    identity: &HostKeyIdentity,
) -> Result<Arc<client::Config>> {
    let known_host_key_algorithms = ssh_config
        .host_key_verifier
        .known_host_key_algorithms(identity)
        .map_err(|reason| {
            anyhow!("load known SFTP SSH host keys for {identity} before handshake: {reason}")
        })?;
    Ok(Arc::new(client::Config {
        preferred: build_client_preferred_algorithms_with_legacy(
            &known_host_key_algorithms,
            ssh_config.allow_legacy_algorithms,
        ),
        inactivity_timeout: ssh_config.timeout.or(Some(defaults::INACTIVITY_TIMEOUT)),
        keepalive_interval: ssh_config
            .keepalive_interval
            .or(Some(defaults::KEEPALIVE_INTERVAL)),
        keepalive_max: ssh_config.keepalive_max.unwrap_or(defaults::KEEPALIVE_MAX),
        window_size: 16 * 1024 * 1024, // 16 MB
        maximum_packet_size: 0xFFFF,   // 65535, max allowed by russh
        nodelay: true,
        ..<_>::default()
    }))
}

impl RusshSftpClient {
    async fn list_dir_untimed(
        &mut self,
        path: &str,
        bastion_direct: bool,
    ) -> Result<Vec<FileEntry>> {
        let dir_entries = self.sftp.read_dir(path).await.map_err(|e| {
            anyhow!(
                "{}",
                describe_list_dir_error(path, bastion_direct, &e.to_string())
            )
        })?;

        let mut entries = Vec::new();

        for entry in dir_entries {
            let file_name = entry.file_name();

            if file_name == "." || file_name == ".." {
                continue;
            }
            if !is_valid_remote_entry_name(&file_name) {
                // 服务端可以返回 `../outside.txt`、`a/b` 这类非单层名字。
                // 跳过该条目即可，不能让一个坏条目毁掉整个目录浏览
                // （真正落盘前 `remote_download_relative_path` 会再校验）。
                tracing::warn!(
                    directory = path,
                    entry = %file_name,
                    "跳过无法作为单层远程路径的 SFTP 目录项"
                );
                continue;
            }

            let metadata = entry.metadata();
            let size = metadata.size.unwrap_or(0);
            let is_dir = metadata.is_dir();
            let is_symlink = metadata.is_symlink();
            let permissions = metadata.permissions.unwrap_or(0);
            let uid = metadata.uid;
            let gid = metadata.gid;
            let user = metadata.user.clone();
            let group = metadata.group.clone();

            let modified = metadata
                .mtime
                .and_then(|mtime| UNIX_EPOCH.checked_add(Duration::from_secs(mtime as u64)))
                .unwrap_or_else(SystemTime::now);

            // 目录列表里的属性是 lstat 语义：指向目录的符号链接 `is_dir == false`。
            // 只对符号链接额外 STAT 一次来判断目标类型，供文件管理器展示与
            // 双击进入使用；写操作仍按链接本身处理。
            let is_symlink_to_dir =
                is_symlink && !is_dir && self.resolve_symlink_target_is_dir(path, &file_name).await;

            entries.push(FileEntry {
                name: file_name.clone(),
                path: file_name,
                size,
                modified,
                is_dir,
                is_symlink,
                is_symlink_to_dir,
                permissions,
                uid,
                gid,
                user,
                group,
            });
        }

        self.resolve_entry_owners(&mut entries).await;

        entries.sort_by(|a, b| {
            if a.is_browsable_dir() == b.is_browsable_dir() {
                a.name.to_lowercase().cmp(&b.name.to_lowercase())
            } else if a.is_browsable_dir() {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });

        Ok(entries)
    }

    /// 用 SSH_FXP_STAT（跟随链接）判断符号链接目标是否为目录。
    async fn resolve_symlink_target_is_dir(&self, directory: &str, name: &str) -> bool {
        let full_path = join_remote_child_path(directory, name);
        match self.sftp.metadata(&full_path).await {
            Ok(target) => target.is_dir(),
            Err(error) => {
                tracing::debug!(
                    path = %full_path,
                    %error,
                    "无法解析符号链接目标类型，按普通文件处理"
                );
                false
            }
        }
    }
}

#[async_trait]
impl SftpClient for RusshSftpClient {
    async fn connect(ssh_config: SshConnectConfig) -> Result<Self> {
        let target_host_key_identity = ssh_config.target_host_key_identity();
        let jump_host_key_identity = ssh_config.jump_host_key_identity();
        let target_russh_config = build_sftp_russh_config(&ssh_config, &target_host_key_identity)?;
        let jump_russh_config = jump_host_key_identity
            .as_ref()
            .map(|identity| build_sftp_russh_config(&ssh_config, identity))
            .transpose()?;
        let host_key_verifier = ssh_config.host_key_verifier.clone();
        let accepted_server_public_key = Arc::new(StdMutex::new(None));

        let (mut session, jump_session) = if let Some(ref jump) = ssh_config.jump_server {
            tracing::info!("SFTP: 通过跳板机 {}:{} 连接", jump.host, jump.port);
            let jump_identity = jump_host_key_identity
                .clone()
                .expect("jump identity must exist when jump server is configured");
            let jump_russh_config = jump_russh_config
                .clone()
                .expect("jump config must exist when jump server is configured");
            // 捕获跳板机在 CHANNEL_OPEN_FAILURE 里回传的描述文本。
            let open_failure_slot = Arc::new(StdMutex::new(None));

            // 堡垒机直连（BastionDirect）：目标会话就是堡垒机会话本身，
            // 用户名按预设格式渲染（如 JumpServer 的 user#account#asset），
            // 不开 direct-tcpip——直连型堡垒机按策略禁用端口转发，
            // SFTP 子系统由堡垒机代理到资产（Koko DirectConnectSftpMode）。
            if let Some(bastion_username) = jump.bastion_login_username() {
                tracing::info!(
                    "SFTP: 堡垒机直连模式，以渲染用户名登录 {}:{}",
                    jump.host,
                    jump.port
                );
                let handler = SftpHandler::with_server_public_key_capture(
                    jump_identity,
                    host_key_verifier.clone(),
                    accepted_server_public_key.clone(),
                );
                let mut session = if let Some(ref proxy) = ssh_config.proxy {
                    let stream = sftp_connect_via_proxy(proxy, &jump.host, jump.port).await?;
                    client::connect_stream(jump_russh_config, stream, handler)
                        .await
                        .map_err(|error| {
                            add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
                        })?
                } else {
                    client::connect(jump_russh_config, (jump.host.as_str(), jump.port), handler)
                        .await
                        .map_err(|error| {
                            add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
                        })?
                };

                // 认证堡垒机（会话即目标：SFTP 子系统跑在这条会话上）
                authenticate_with_strategy_for_target(
                    &mut session,
                    &bastion_username,
                    &jump.auth,
                    sftp_auth_failure_messages(),
                    KeyboardInteractiveTarget::JumpServer,
                    ssh_config.keyboard_interactive_responder.clone(),
                )
                .await?;

                (session, None)
            } else {
                // 连接跳板机
                let mut jump_session = if let Some(ref proxy) = ssh_config.proxy {
                    tracing::info!("SFTP: 通过代理 {}:{} 连接跳板机", proxy.host, proxy.port);
                    let stream = sftp_connect_via_proxy(proxy, &jump.host, jump.port).await?;
                    let handler = SftpHandler::new(jump_identity, host_key_verifier.clone())
                        .with_open_failure_capture(Arc::clone(&open_failure_slot));
                    client::connect_stream(jump_russh_config, stream, handler)
                        .await
                        .map_err(|error| {
                            add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
                        })?
                } else {
                    let handler = SftpHandler::new(jump_identity, host_key_verifier.clone())
                        .with_open_failure_capture(Arc::clone(&open_failure_slot));
                    client::connect(jump_russh_config, (jump.host.as_str(), jump.port), handler)
                        .await
                        .map_err(|error| {
                            add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
                        })?
                };

                // 认证跳板机（与 ssh.rs 终端路径一致：携带 keyboard-interactive 响应器，
                // 支持跳板机 MFA/OTP，并按跳板机目标归类认证失败提示）
                authenticate_with_strategy_for_target(
                    &mut jump_session,
                    &jump.username,
                    &jump.auth,
                    sftp_auth_failure_messages(),
                    KeyboardInteractiveTarget::JumpServer,
                    ssh_config.keyboard_interactive_responder.clone(),
                )
                .await?;

                // 通过跳板机转发到目标服务器
                let forwarded_channel = jump_session
                    .channel_open_direct_tcpip(
                        &ssh_config.host,
                        ssh_config.port as u32,
                        "127.0.0.1",
                        0,
                    )
                    .await
                    .map_err(|error| {
                        let description = open_failure_slot
                            .lock()
                            .ok()
                            .and_then(|guard| guard.clone())
                            .map(|(_, description)| description)
                            .unwrap_or_default();
                        add_jump_channel_rejected_hint(anyhow::Error::new(error), &description)
                    })?;

                let handler = SftpHandler::with_server_public_key_capture(
                    target_host_key_identity.clone(),
                    host_key_verifier.clone(),
                    accepted_server_public_key.clone(),
                );
                let session = client::connect_stream(
                    target_russh_config,
                    forwarded_channel.into_stream(),
                    handler,
                )
                .await
                .map_err(|error| {
                    add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
                })?;

                (session, Some(jump_session))
            }
        } else if let Some(ref proxy) = ssh_config.proxy {
            tracing::info!("SFTP: 通过代理 {}:{} 连接", proxy.host, proxy.port);
            let stream = sftp_connect_via_proxy(proxy, &ssh_config.host, ssh_config.port).await?;
            let handler = SftpHandler::with_server_public_key_capture(
                target_host_key_identity.clone(),
                host_key_verifier.clone(),
                accepted_server_public_key.clone(),
            );
            let session = client::connect_stream(target_russh_config, stream, handler)
                .await
                .map_err(|error| {
                    add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
                })?;
            (session, None)
        } else {
            let handler = SftpHandler::with_server_public_key_capture(
                target_host_key_identity.clone(),
                host_key_verifier.clone(),
                accepted_server_public_key.clone(),
            );
            let session = client::connect(
                target_russh_config,
                (ssh_config.host.as_str(), ssh_config.port),
                handler,
            )
            .await
            .map_err(|error| {
                add_legacy_algorithm_hint(error, ssh_config.allow_legacy_algorithms)
            })?;
            (session, None)
        };

        // 认证目标服务器（堡垒机直连模式下会话已在上面认证过，跳过）
        let bastion_direct = ssh_config
            .jump_server
            .as_ref()
            .is_some_and(|jump| jump.bastion_login_username().is_some());
        if !bastion_direct {
            authenticate_with_strategy_for_target(
                &mut session,
                &ssh_config.username,
                &ssh_config.auth,
                sftp_auth_failure_messages(),
                KeyboardInteractiveTarget::TargetServer,
                ssh_config.keyboard_interactive_responder.clone(),
            )
            .await?;
        }

        let channel = session.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;

        let sftp = SftpSession::new_with_config(
            channel.into_stream(),
            sftp_session_config(SftpTransport::Owned),
        )
        .await?;
        let accepted_server_public_key = accepted_server_public_key
            .lock()
            .map_err(|_| anyhow!("SFTP server host key capture lock was poisoned"))?
            .clone()
            .ok_or_else(|| {
                anyhow!("SFTP connection completed without a verified server host key")
            })?;

        Ok(Self {
            sftp,
            owner: SessionOwner::Owned {
                session,
                _jump_session: jump_session,
            },
            accepted_server_public_key: Some(accepted_server_public_key),
            raw_sftp: None,
            owner_names: BTreeMap::new(),
            owner_lookup_disabled: false,
            bastion_direct,
        })
    }
}

#[async_trait]
impl RemoteFileClient for RusshSftpClient {
    async fn list_dir(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        let bastion_direct = self.bastion_direct;
        with_directory_list_timeout(path, self.list_dir_untimed(path, bastion_direct)).await
    }

    async fn stat(&mut self, path: &str) -> Result<Option<PathMetadata>> {
        let metadata = match self.sftp.metadata(path).await {
            Ok(metadata) => metadata,
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                return Ok(None);
            }
            Err(error) => return Err(anyhow!("Failed to get remote metadata {}: {}", path, error)),
        };

        let modified = metadata
            .mtime
            .and_then(|mtime| UNIX_EPOCH.checked_add(Duration::from_secs(mtime as u64)))
            .unwrap_or_else(SystemTime::now);

        Ok(Some(PathMetadata {
            size: metadata.size.unwrap_or(0),
            modified,
            is_dir: metadata.is_dir(),
            permissions: metadata.permissions.unwrap_or(0),
        }))
    }

    async fn download_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        let metadata = self
            .sftp
            .metadata(remote_path)
            .await
            .map_err(|e| anyhow!("Failed to get remote file metadata: {}", e))?;

        let total_size = metadata.size.unwrap_or(0);

        // 大文件走流水线下载
        if total_size > PIPELINE_THRESHOLD {
            let raw_session = match self.get_or_create_raw_session().await {
                Ok(raw) => raw,
                Err(e) => {
                    tracing::warn!(
                        "Failed to create raw SFTP session, falling back to serial: {}",
                        e
                    );
                    self.raw_sftp = None;
                    return self
                        .serial_download_file(
                            remote_path,
                            local_path,
                            total_size,
                            cancelled,
                            progress,
                        )
                        .await;
                }
            };

            let max_in_flight = self.pipeline_read_limit();
            let result = Self::pipelined_download(
                raw_session,
                remote_path,
                local_path,
                total_size,
                max_in_flight,
                &cancelled,
                &progress,
            )
            .await;

            if result.is_err() {
                // raw session 出错时置空，下次重建
                self.raw_sftp = None;
            }

            return result;
        }

        self.serial_download_file(remote_path, local_path, total_size, cancelled, progress)
            .await
    }

    async fn upload_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        let local_file = File::open(local_path)
            .await
            .map_err(|e| anyhow!("Failed to open local file {}: {}", local_path, e))?;

        let metadata = local_file
            .metadata()
            .await
            .map_err(|e| anyhow!("Failed to get local file metadata: {}", e))?;

        let total_size = metadata.len();

        let mut local_file = BufReader::with_capacity(BUFFER_SIZE, local_file);
        // 共享连接（侧边栏与终端同一条 SSH）要在每块写入前给用户按键让路。
        let shares_interactive = self.shares_interactive_transport();

        // 数据阶段与取消竞速；校验与发布在竞速之外执行，取消不会打断 rename。
        let (mut temporary, mut remote_file, preserved_attributes) =
            begin_remote_replace(&self.sftp, remote_path).await?;
        let result = race_with_cancel(&cancelled, async {
            let write = async {
                let mut buffer = vec![0u8; BUFFER_SIZE];
                let mut transferred = 0u64;
                let started_at = Instant::now();
                let mut last_update = Instant::now();

                loop {
                    ensure_not_cancelled(&cancelled)?;
                    let bytes_read = local_file
                        .read(&mut buffer)
                        .await
                        .map_err(|e| anyhow!("Failed to read from local file: {}", e))?;

                    if bytes_read == 0 {
                        break;
                    }

                    if shares_interactive {
                        ssh::yield_to_user_input().await;
                    }

                    remote_file
                        .write_all(&buffer[..bytes_read])
                        .await
                        .map_err(|e| anyhow!("Failed to write to remote file: {}", e))?;

                    transferred += bytes_read as u64;

                    let now = Instant::now();
                    let elapsed = now.duration_since(last_update).as_secs_f64();

                    if elapsed >= 0.1 {
                        let total_elapsed = started_at.elapsed().as_secs_f64();
                        let speed = if total_elapsed > 0.0 {
                            transferred as f64 / total_elapsed
                        } else {
                            0.0
                        };

                        progress(TransferProgress {
                            transferred,
                            total: total_size,
                            speed,
                            current_file: None,
                            current_file_transferred: 0,
                            current_file_total: 0,
                        });

                        last_update = now;
                    }
                }

                ensure_not_cancelled(&cancelled)?;
                Ok((remote_file, transferred))
            };
            write.await
        })
        .await;

        let (remote_file, transferred) = match result {
            Ok(result) => result,
            Err(error) => {
                let cleanup_result = temporary.cleanup(&self.sftp).await;
                return Err(temporary.include_cleanup_failure(error, cleanup_result));
            }
        };
        publish_remote_replace(
            &self.sftp,
            remote_path,
            temporary,
            remote_file,
            transferred,
            total_size,
            preserved_attributes,
        )
        .await?;

        progress(TransferProgress {
            transferred,
            total: total_size,
            speed: 0.0,
            current_file: None,
            current_file_transferred: 0,
            current_file_total: 0,
        });

        Ok(())
    }

    async fn delete(&mut self, path: &str, is_dir: bool) -> Result<()> {
        if is_dir {
            self.sftp
                .remove_dir(path)
                .await
                .map_err(|e| anyhow!("Failed to remove directory {}: {}", path, e))?;
        } else {
            self.sftp
                .remove_file(path)
                .await
                .map_err(|e| anyhow!("Failed to remove file {}: {}", path, e))?;
        }
        Ok(())
    }

    async fn delete_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        let entries = self.list_dir_recursive(path, cancelled.clone()).await?;

        // 计算总数：文件数 + 目录数 + 根目录本身
        let file_count = entries.iter().filter(|e| !e.is_dir).count();
        let dir_count = entries.iter().filter(|e| e.is_dir).count();
        let total = (file_count + dir_count + 1) as u64;
        let mut deleted: u64 = 0;

        // 先删除所有文件
        for entry in &entries {
            ensure_not_cancelled(&cancelled)?;
            if !entry.is_dir {
                progress(TransferProgress {
                    transferred: deleted,
                    total,
                    speed: 0.0,
                    current_file: Some(entry.name.clone()),
                    current_file_transferred: 0,
                    current_file_total: 1,
                });

                self.sftp
                    .remove_file(&entry.path)
                    .await
                    .map_err(|e| anyhow!("Failed to remove file {}: {}", entry.path, e))?;

                deleted += 1;
                progress(TransferProgress {
                    transferred: deleted,
                    total,
                    speed: 0.0,
                    current_file: Some(entry.name.clone()),
                    current_file_transferred: 1,
                    current_file_total: 1,
                });
            }
        }

        // 按路径深度倒序删除目录（先删子目录）
        let mut dirs: Vec<&FileEntry> = entries.iter().filter(|e| e.is_dir).collect();
        dirs.sort_by_key(|dir| std::cmp::Reverse(dir.path.len()));
        for dir in dirs {
            ensure_not_cancelled(&cancelled)?;
            progress(TransferProgress {
                transferred: deleted,
                total,
                speed: 0.0,
                current_file: Some(dir.name.clone()),
                current_file_transferred: 0,
                current_file_total: 1,
            });

            self.sftp
                .remove_dir(&dir.path)
                .await
                .map_err(|e| anyhow!("Failed to remove directory {}: {}", dir.path, e))?;

            deleted += 1;
            progress(TransferProgress {
                transferred: deleted,
                total,
                speed: 0.0,
                current_file: Some(dir.name.clone()),
                current_file_transferred: 1,
                current_file_total: 1,
            });
        }

        // 最后删除根目录本身
        let root_name = path.rsplit('/').next().unwrap_or(path).to_string();
        ensure_not_cancelled(&cancelled)?;
        progress(TransferProgress {
            transferred: deleted,
            total,
            speed: 0.0,
            current_file: Some(root_name.clone()),
            current_file_transferred: 0,
            current_file_total: 1,
        });

        self.sftp
            .remove_dir(path)
            .await
            .map_err(|e| anyhow!("Failed to remove directory {}: {}", path, e))?;

        deleted += 1;
        progress(TransferProgress {
            transferred: deleted,
            total,
            speed: 0.0,
            current_file: Some(root_name),
            current_file_transferred: 1,
            current_file_total: 1,
        });

        Ok(())
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.sftp
            .create_dir(path)
            .await
            .map_err(|e| anyhow!("Failed to create directory {}: {}", path, e))?;
        Ok(())
    }

    async fn rename(&mut self, old_path: &str, new_path: &str) -> Result<()> {
        self.sftp
            .rename(old_path, new_path)
            .await
            .map_err(|e| anyhow!("Failed to rename {} to {}: {}", old_path, new_path, e))?;
        Ok(())
    }

    async fn chmod(&mut self, _path: &str, _mode: u32) -> Result<()> {
        anyhow::bail!("chmod not yet supported")
    }

    async fn read_file(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let metadata = self
            .sftp
            .metadata(path)
            .await
            .map_err(|e| anyhow!("Failed to get remote file metadata {}: {}", path, e))?;

        let total_size = metadata.size.unwrap_or(0) as usize;
        validate_read_size(total_size, max_bytes)?;

        let mut remote_file = self
            .sftp
            .open_with_flags(path, OpenFlags::READ)
            .await
            .map_err(|e| anyhow!("Failed to open remote file {}: {}", path, e))?;

        let capacity = total_size.min(max_bytes);
        let mut content = Vec::with_capacity(capacity);
        let mut buffer = vec![0u8; BUFFER_SIZE];

        loop {
            let bytes_read = remote_file
                .read(&mut buffer)
                .await
                .map_err(|e| anyhow!("Failed to read remote file {}: {}", path, e))?;

            if bytes_read == 0 {
                break;
            }

            content.extend_from_slice(&buffer[..bytes_read]);
            validate_read_size(content.len(), max_bytes)?;
        }

        // Wait for the close acknowledgement so a one-shot client does not tear down
        // the SSH transport while the server is still answering pipelined reads.
        remote_file.close().await?;
        if content.len() != total_size {
            return Err(anyhow!(
                "Unexpected EOF while reading remote file {}: received {} of {} bytes",
                path,
                content.len(),
                total_size
            ));
        }

        Ok(content)
    }

    async fn write_file(&mut self, path: &str, content: &[u8]) -> Result<()> {
        self.wait_for_interactive_input().await;
        with_remote_replace(
            &self.sftp,
            path,
            content.len() as u64,
            |mut remote_file| async {
                if !content.is_empty() {
                    remote_file
                        .write_all(content)
                        .await
                        .map_err(|e| anyhow!("Failed to write to remote file {}: {}", path, e))?;
                }

                Ok((remote_file, content.len() as u64))
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| {
            anyhow!(
                "Failed to save {} without replacing the original: {}",
                path,
                error
            )
        })
    }

    async fn list_dir_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<FileEntry>> {
        let mut all_entries = Vec::new();
        let mut dirs_to_process = vec![path.to_string()];

        while let Some(current_dir) = dirs_to_process.pop() {
            ensure_not_cancelled(&cancelled)?;
            let entries = self.list_dir(&current_dir).await?;

            for entry in entries {
                ensure_not_cancelled(&cancelled)?;
                if !is_valid_remote_entry_name(&entry.name) {
                    // `list_dir` 已经过滤过一遍，这里只是防御性复核：
                    // 同样跳过而不是让整棵目录树的下载失败。
                    tracing::warn!(
                        directory = current_dir,
                        entry = %entry.name,
                        "跳过无法作为单层远程路径的 SFTP 目录项"
                    );
                    continue;
                }
                let full_path = if current_dir == "/" {
                    format!("/{}", entry.name)
                } else {
                    format!("{}/{}", current_dir, entry.name)
                };

                if entry.is_dir {
                    dirs_to_process.push(full_path.clone());
                }

                all_entries.push(FileEntry {
                    name: entry.name,
                    path: full_path,
                    size: entry.size,
                    modified: entry.modified,
                    is_dir: entry.is_dir,
                    is_symlink: entry.is_symlink,
                    is_symlink_to_dir: entry.is_symlink_to_dir,
                    permissions: entry.permissions,
                    uid: entry.uid,
                    gid: entry.gid,
                    user: entry.user,
                    group: entry.group,
                });
            }
        }

        Ok(all_entries)
    }

    async fn download_dir_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        let entries = self
            .list_dir_recursive(remote_path, cancelled.clone())
            .await?;

        let total_size: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();

        let base_remote = remote_download_root(remote_path);
        let base_local = std::path::Path::new(local_path);

        fs::create_dir_all(base_local)
            .await
            .map_err(|e| anyhow!("Failed to create local directory {}: {}", local_path, e))?;
        let base_local = fs::canonicalize(base_local)
            .await
            .map_err(|e| anyhow!("Failed to resolve local directory {}: {}", local_path, e))?;

        let mut dirs: Vec<&FileEntry> = entries.iter().filter(|e| e.is_dir).collect();
        dirs.sort_by_key(|dir| dir.path.len());
        for dir_entry in dirs {
            ensure_not_cancelled(&cancelled)?;
            let relative = remote_download_relative_path(base_remote, &dir_entry.path)?;
            if relative.as_os_str().is_empty() {
                continue;
            }
            ensure_safe_local_directory(&base_local, &relative).await?;
        }

        let files: Vec<&FileEntry> = entries.iter().filter(|e| !e.is_dir).collect();
        let start_time = Instant::now();
        // 共享连接上流水线下载要收窄并发，别把终端连接的 SSH 窗口占满。
        let max_in_flight = self.pipeline_read_limit();
        let directory_concurrency = files.len().clamp(1, MAX_CONCURRENT_SMALL_FILE_TRANSFERS);
        let small_file_in_flight = (max_in_flight / directory_concurrency).max(1);
        let transferred = AtomicU64::new(0);
        let published = ProgressHighWater::new();

        // 目录下载统一复用一个 raw session：小文件按目录并发数分摊读窗口，
        // 大文件独占窗口。这样不会让每个小文件各自填满 64 个请求。
        let raw_session = if files.is_empty() {
            None
        } else {
            match self.get_or_create_raw_session().await {
                Ok(raw) => Some(raw),
                Err(e) => {
                    tracing::warn!(
                        "Failed to create raw SFTP session, falling back to high-level reads: {}",
                        e
                    );
                    self.raw_sftp = None;
                    None
                }
            }
        };
        let raw_session_failed = AtomicBool::new(false);
        let sftp = &self.sftp;
        let cancelled_ref = &cancelled;
        let progress_ref = &progress;
        let transferred_ref = &transferred;
        let published_ref = &published;
        let raw_session_ref = &raw_session;
        let raw_session_failed_ref = &raw_session_failed;
        let base_local_ref = &base_local;

        let result: Result<(), anyhow::Error> = run_bounded(
            files,
            MAX_CONCURRENT_SMALL_FILE_TRANSFERS,
            |file_entry| job_weight(file_entry.size, MAX_CONCURRENT_SMALL_FILE_TRANSFERS),
            |file_entry| {
                let raw_session = raw_session_ref.clone();
                async move {
                    ensure_not_cancelled(cancelled_ref)?;
                    let relative =
                        remote_download_relative_path(base_remote, &file_entry.path)?;
                    let parent_relative = relative.parent().unwrap_or_else(|| Path::new(""));
                    let local_parent =
                        ensure_safe_local_directory(base_local_ref, parent_relative).await?;
                    let file_name = relative.file_name().ok_or_else(|| {
                        anyhow!(
                            "Refusing empty remote file path for {:?}",
                            file_entry.path
                        )
                    })?;
                    let local_file = local_parent.join(file_name);

                    let local_file_str = local_file.to_string_lossy().to_string();
                    let current_file_name = file_entry.name.clone();
                    let current_file_total = file_entry.size;

                    // raw session 可用时统一走流水线；小文件按目录并发数分摊
                    // 读窗口，raw session 不可用时才回退到高层 File。
                    if let Some(raw) = raw_session {
                        let file_in_flight = if file_entry.size > PIPELINE_THRESHOLD {
                            max_in_flight
                        } else {
                            small_file_in_flight
                        };
                        let result = Self::pipelined_download_with_file_progress(
                            raw,
                            &file_entry.path,
                            &local_file_str,
                            file_entry.size,
                            &current_file_name,
                            current_file_total,
                            total_size,
                            start_time,
                            file_in_flight,
                            transferred_ref,
                            published_ref,
                            cancelled_ref,
                            progress_ref,
                        )
                        .await;
                        if result.is_err() {
                            raw_session_failed_ref.store(true, Ordering::Relaxed);
                        }
                        return result;
                    }

                    let mut remote_file = sftp
                        .open_with_flags(&file_entry.path, OpenFlags::READ)
                        .await
                        .map_err(|error| {
                            anyhow!(
                                "Failed to open remote file {}: {}",
                                file_entry.path,
                                error
                            )
                        })?;
                    let (temporary, local_file_handle) =
                        LocalDownloadTemp::create(&local_file).await?;
                    let mut local_file_handle =
                        BufWriter::with_capacity(BUFFER_SIZE, local_file_handle);
                    let mut buffer = vec![0u8; BUFFER_SIZE];
                    let mut current_file_transferred = 0u64;
                    let mut reported_file_transferred = 0u64;

                    loop {
                        ensure_not_cancelled(cancelled_ref)?;
                        let bytes_read = remote_file
                            .read(&mut buffer)
                            .await
                            .map_err(|error| {
                                anyhow!("Failed to read from remote file: {}", error)
                            })?;

                        if bytes_read == 0 {
                            break;
                        }

                        let remaining = file_entry.size.saturating_sub(current_file_transferred);
                        if bytes_read as u64 > remaining {
                            return Err(anyhow!(
                                "Remote file {} changed during download: received bytes beyond expected size {}",
                                file_entry.path,
                                file_entry.size
                            ));
                        }

                        local_file_handle
                            .write_all(&buffer[..bytes_read])
                            .await
                            .map_err(|error| {
                                anyhow!("Failed to write to local file: {}", error)
                            })?;

                        current_file_transferred += bytes_read as u64;
                        let delta = current_file_transferred.saturating_sub(
                            reported_file_transferred,
                        );
                        reported_file_transferred = current_file_transferred;
                        let total_transferred =
                            transferred_ref.fetch_add(delta, Ordering::Relaxed) + delta;
                        let displayed_transferred = published_ref.publish(total_transferred);
                        let elapsed = start_time.elapsed().as_secs_f64();
                        progress_ref(TransferProgress {
                            transferred: displayed_transferred,
                            total: total_size,
                            speed: if elapsed > 0.0 {
                                displayed_transferred as f64 / elapsed
                            } else {
                                0.0
                            },
                            current_file: Some(current_file_name.clone()),
                            current_file_transferred,
                            current_file_total,
                        });
                    }

                    if current_file_transferred != file_entry.size {
                        return Err(anyhow!(
                            "Unexpected EOF while downloading {}: received {} of {} bytes",
                            file_entry.path,
                            current_file_transferred,
                            file_entry.size
                        ));
                    }

                    remote_file.shutdown().await.map_err(|error| {
                        anyhow!("Failed to close remote file {}: {}", file_entry.path, error)
                    })?;
                    local_file_handle.flush().await.map_err(|error| {
                        anyhow!("Failed to flush local file: {}", error)
                    })?;
                    local_file_handle
                        .into_inner()
                        .sync_all()
                        .await
                        .map_err(|error| anyhow!("Failed to sync local file: {}", error))?;
                    temporary.commit(&local_file).await
                }
            },
        )
        .await;

        if raw_session_failed.load(Ordering::Relaxed) {
            self.raw_sftp = None;
        }
        result?;

        let transferred = transferred.load(Ordering::Relaxed);

        progress(TransferProgress {
            transferred,
            total: total_size,
            speed: 0.0,
            current_file: None,
            current_file_transferred: 0,
            current_file_total: 0,
        });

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
        let local_base = std::path::Path::new(local_path);
        if !local_base.is_dir() {
            anyhow::bail!("Local path is not a directory: {}", local_path);
        }

        let entries = scan_local_dir_entries(local_base, &cancelled)?;

        let total_size: u64 = entries
            .iter()
            .filter(|(_, is_dir, _)| !is_dir)
            .map(|(_, _, size)| size)
            .sum();
        let mut replacement = if conflict_policy == DirectoryConflictPolicy::Replace {
            Some(race_with_cancel(&cancelled, self.begin_directory_replace(remote_path)).await?)
        } else {
            race_with_cancel(&cancelled, self.ensure_copy_directory(remote_path)).await?;
            None
        };
        let upload_root = replacement
            .as_ref()
            .map(|replacement| replacement.path().to_owned())
            .unwrap_or_else(|| remote_path.to_owned());

        let upload_result: Result<u64> = async {
            let mut dirs: Vec<_> = entries.iter().filter(|(_, is_dir, _)| *is_dir).collect();
            dirs.sort_by_key(|dir| dir.0.as_os_str().len());

            for (dir_path, _, _) in dirs {
                ensure_not_cancelled(&cancelled)?;
                let relative = dir_path
                    .strip_prefix(local_base)
                    .map_err(|e| anyhow!("Failed to strip prefix: {}", e))?;
                let relative_str = relative.to_string_lossy();
                if relative_str.is_empty() {
                    continue;
                }
                let remote_dir = format!(
                    "{}/{}",
                    upload_root.trim_end_matches('/'),
                    relative_str.replace('\\', "/")
                );
                race_with_cancel(&cancelled, self.ensure_copy_directory(&remote_dir)).await?;
            }

            let files: Vec<_> = entries
                .iter()
                .filter(|(_, is_dir, _)| !*is_dir)
                .cloned()
                .collect();
            let start_time = Instant::now();
            // 每个文件都要付固定的控制往返（stat/open/fsync/fstat/close/rename），
            // 串行执行时小文件吞吐由 RTT 而不是带宽决定，所以让小文件互相重叠；
            // 大文件仍然独占预算，保持原有的串行与内存语义。
            //
            // 共享状态一律先取成 Copy 引用：run_bounded 接受 `Fn` 闭包（会被多次调用），
            // 非 Copy 值（例如 `progress: Box<dyn Fn>`）不能被每个文件的 future 各自拿走。
            let sftp = &self.sftp;
            let cancelled = &cancelled;
            let progress = &progress;
            let upload_root = upload_root.as_str();
            let shares_interactive = self.shares_interactive_transport();
            let written = AtomicU64::new(0);
            let written = &written;
            let published = ProgressHighWater::new();
            let published = &published;

            let job_result: Result<(), anyhow::Error> = run_bounded(
                files,
                MAX_CONCURRENT_SMALL_FILE_TRANSFERS,
                |entry: &(PathBuf, bool, u64)| {
                    job_weight(entry.2, MAX_CONCURRENT_SMALL_FILE_TRANSFERS)
                },
                |(file_path, _, file_size)| async move {
                    ensure_not_cancelled(cancelled)?;

                    let relative = file_path
                        .strip_prefix(local_base)
                        .map_err(|e| anyhow!("Failed to strip prefix: {}", e))?;
                    let relative_str = relative.to_string_lossy().replace('\\', "/");
                    let remote_file_path =
                        format!("{}/{}", upload_root.trim_end_matches('/'), relative_str);

                    let local_file = File::open(&file_path)
                        .await
                        .map_err(|e| anyhow!("Failed to open local file {:?}: {}", file_path, e))?;
                    let mut local_file = BufReader::with_capacity(BUFFER_SIZE, local_file);
                    let expected_size = file_size;
                    let current_file_name = relative_str;

                    race_with_cancel(
                        cancelled,
                        with_remote_replace(
                            sftp,
                            &remote_file_path,
                            expected_size,
                            |mut remote_file| async {
                                let mut buffer = vec![0u8; BUFFER_SIZE];
                                let mut current_file_transferred: u64 = 0;

                                loop {
                                    ensure_not_cancelled(cancelled)?;
                                    let bytes_read =
                                        local_file.read(&mut buffer).await.map_err(|e| {
                                            anyhow!("Failed to read from local file: {}", e)
                                        })?;

                                    if bytes_read == 0 {
                                        break;
                                    }

                                    if shares_interactive {
                                        ssh::yield_to_user_input().await;
                                    }

                                    remote_file.write_all(&buffer[..bytes_read]).await.map_err(
                                        |e| anyhow!("Failed to write to remote file: {}", e),
                                    )?;

                                    current_file_transferred += bytes_read as u64;

                                    // 多个文件交错上报，先汇总成全局进度再走高水位，
                                    // 否则后到的回调会带着更小的值把进度条拽回去。
                                    let written_so_far = written
                                        .fetch_add(bytes_read as u64, Ordering::Relaxed)
                                        + bytes_read as u64;
                                    let displayed_transferred = published.publish(written_so_far);
                                    let elapsed = start_time.elapsed().as_secs_f64();
                                    let speed = if elapsed > 0.0 {
                                        displayed_transferred as f64 / elapsed
                                    } else {
                                        0.0
                                    };

                                    progress(TransferProgress {
                                        transferred: displayed_transferred,
                                        total: total_size,
                                        speed,
                                        current_file: Some(current_file_name.clone()),
                                        current_file_transferred,
                                        current_file_total: expected_size,
                                    });
                                }

                                ensure_not_cancelled(cancelled)?;
                                Ok((remote_file, current_file_transferred))
                            },
                        ),
                    )
                    .await
                    .map_err(|error| {
                        anyhow!(
                            "Failed to upload {} without replacing the original: {}",
                            remote_file_path,
                            error
                        )
                    })?;

                    Ok(())
                },
            )
            .await;
            job_result?;

            // 进入发布临界区之前的最后一个取消点；之后不再响应取消。
            ensure_not_cancelled(cancelled)?;
            Ok(written.load(Ordering::Relaxed))
        }
        .await;

        let transferred = match upload_result {
            Ok(transferred) => transferred,
            Err(upload_error) => {
                if let Some(replacement) = replacement.take()
                    && let Err(cleanup_error) = self.abort_directory_replace(replacement).await
                {
                    return Err(anyhow!(
                        "{}; additionally failed to remove staged directory for {}: {}",
                        upload_error,
                        remote_path,
                        cleanup_error
                    ));
                }
                return Err(upload_error);
            }
        };

        // 发布临界区不可取消：数据阶段已全部完成，取消只可能落在「原目录已移到备份、
        // 暂存目录尚未就位、恢复尚未完成」的窗口里。这里必须跑到「发布成功」或
        // 「已恢复」为止；恢复失败时错误里带有备份路径。
        if let Some(replacement) = replacement {
            self.commit_directory_replace(replacement, remote_path)
                .await?;
        }

        progress(TransferProgress {
            transferred,
            total: total_size,
            speed: 0.0,
            current_file: None,
            current_file_transferred: 0,
            current_file_total: 0,
        });

        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }

    async fn realpath(&mut self, path: &str) -> Result<String> {
        let real_path = self
            .sftp
            .canonicalize(path)
            .await
            .map_err(|e| anyhow!("Failed to get realpath for {}: {}", path, e))?;
        Ok(real_path)
    }
}

fn build_owner_lookup_command(uids: &[u32]) -> String {
    let uids = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "command -v id >/dev/null 2>&1 || exit 127; \
         for uid in {uids}; do \
         name=$(id -nu \"$uid\" 2>/dev/null) || continue; \
         [ -n \"$name\" ] && printf '%s\\t%s\\n' \"$uid\" \"$name\"; \
         done; exit 0"
    )
}

fn parse_owner_lookup_output(output: &str) -> BTreeMap<u32, String> {
    output
        .lines()
        .filter_map(|line| {
            let (uid, user) = line.split_once('\t')?;
            let uid = uid.parse::<u32>().ok()?;
            let user = user.trim();
            (!user.is_empty()).then(|| (uid, user.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    /// 硬取消：取消标志置位后，卡死的在途请求必须立即被打断并返回
    /// TransferCancelled，而不是等满请求超时。
    #[tokio::test]
    async fn race_with_cancel_interrupts_pending_request_when_flag_is_set() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let setter = {
            let cancelled = cancelled.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                cancelled.store(true, Ordering::Relaxed);
            })
        };

        let started = Instant::now();
        let result: Result<()> = race_with_cancel(&cancelled, std::future::pending()).await;
        let elapsed = started.elapsed();

        setter.await.expect("setter task");
        assert!(elapsed < Duration::from_secs(5), "cancel took {elapsed:?}");
        let error = result.expect_err("must be interrupted by cancellation");
        assert!(error.downcast_ref::<TransferCancelled>().is_some());
    }

    /// 硬取消不得误伤：标志未置位时，正常完成的请求必须原样通过。
    #[tokio::test]
    async fn race_with_cancel_passes_through_completed_request() {
        let cancelled = AtomicBool::new(false);
        let result: Result<u64> = race_with_cancel(&cancelled, async { Ok(42u64) }).await;
        assert_eq!(result.expect("must pass through"), 42);
    }

    /// 取消标志已置位时立即返回，不再进入在途请求。
    #[tokio::test]
    async fn race_with_cancel_returns_immediately_when_flag_already_set() {
        let cancelled = AtomicBool::new(true);
        let result: Result<()> = race_with_cancel(&cancelled, std::future::pending()).await;
        let error = result.expect_err("must return immediately");
        assert!(error.downcast_ref::<TransferCancelled>().is_some());
    }

    /// 目录上传扫描必须对符号链接做显式处理：文件链接跟随取真实大小，
    /// 目录链接与坏链跳过。否则链接自身的大小（目标路径字符串长度）会被
    /// 当作 expected_size，写入校验必然失败并中止整个目录上传。
    #[test]
    fn scan_local_dir_entries_handles_symlinks() {
        let temp = tempfile::tempdir().expect("create tempdir");
        let base = temp.path();

        // 普通文件与子目录
        std::fs::write(base.join("regular.txt"), b"hello").expect("write regular file");
        std::fs::create_dir(base.join("subdir")).expect("create subdir");
        std::fs::write(base.join("subdir").join("nested.txt"), b"nested!")
            .expect("write nested file");

        // 指向文件的链接（真实内容 5 字节，链接自身大小是目标路径字符串长度）
        let file_target = base.join("regular.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&file_target, base.join("file_link")).expect("create symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&file_target, base.join("file_link"))
            .expect("create symlink");

        // 指向目录的链接：应被跳过
        let dir_target = base.join("subdir");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir_target, base.join("dir_link")).expect("create symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&dir_target, base.join("dir_link"))
            .expect("create symlink");

        // 坏链：应被跳过
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("missing.txt"), base.join("broken_link"))
            .expect("create symlink");
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(base.join("missing.txt"), base.join("broken_link"))
            .expect("create symlink");

        let cancelled = AtomicBool::new(false);
        let mut entries = scan_local_dir_entries(base, &cancelled).expect("scan");
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let names: Vec<String> = entries
            .iter()
            .map(|(path, _, _)| {
                path.strip_prefix(base)
                    .expect("strip prefix")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();

        // 目录链接和坏链不出现在条目中
        assert!(!names.iter().any(|name| name == "dir_link"));
        assert!(!names.iter().any(|name| name == "broken_link"));

        let find = |name: &str| {
            entries.iter().find(|(path, _, _)| {
                path.strip_prefix(base)
                    .expect("strip prefix")
                    .to_string_lossy()
                    .replace('\\', "/")
                    == name
            })
        };

        let regular = find("regular.txt").expect("regular.txt should be present");
        assert_eq!(regular.1, false);
        assert_eq!(regular.2, 5);

        let subdir = find("subdir").expect("subdir should be present");
        assert_eq!(subdir.1, true);
        assert_eq!(subdir.2, 0);

        let nested = find("subdir/nested.txt").expect("nested file should be present");
        assert_eq!(nested.1, false);
        assert_eq!(nested.2, 7);

        // 文件链接跟随到真实内容大小（5 字节），而不是链接字符串长度
        let file_link = find("file_link").expect("file_link should be present");
        assert_eq!(file_link.1, false);
        assert_eq!(file_link.2, 5);
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum FakeRemoteEntry {
        File(&'static str),
        Directory,
    }

    struct FakeRemoteReplaceOps {
        entries: StdMutex<HashMap<String, FakeRemoteEntry>>,
        reject_overwrite: bool,
        fail_staged_publish: bool,
        fail_restore: bool,
        fail_file_cleanup: bool,
        fail_tree_cleanup: bool,
    }

    impl FakeRemoteReplaceOps {
        fn new(entries: impl IntoIterator<Item = (String, FakeRemoteEntry)>) -> Self {
            Self {
                entries: StdMutex::new(entries.into_iter().collect()),
                reject_overwrite: true,
                fail_staged_publish: false,
                fail_restore: false,
                fail_file_cleanup: false,
                fail_tree_cleanup: false,
            }
        }

        fn with_failed_staged_publish(mut self) -> Self {
            self.fail_staged_publish = true;
            self
        }

        fn with_failed_restore(mut self) -> Self {
            self.fail_restore = true;
            self
        }

        fn with_failed_file_cleanup(mut self) -> Self {
            self.fail_file_cleanup = true;
            self
        }

        fn with_failed_tree_cleanup(mut self) -> Self {
            self.fail_tree_cleanup = true;
            self
        }

        fn entries(&self) -> HashMap<String, FakeRemoteEntry> {
            self.entries.lock().expect("fake remote lock").clone()
        }
    }

    #[async_trait]
    impl RemoteReplaceOps for FakeRemoteReplaceOps {
        async fn create_directory_exclusive(&self, path: &str) -> Result<()> {
            let mut entries = self.entries.lock().expect("fake remote lock");
            if entries.contains_key(path) {
                return Err(anyhow!("remote path already exists"));
            }
            entries.insert(path.to_owned(), FakeRemoteEntry::Directory);
            Ok(())
        }

        async fn rename_path(&self, old_path: &str, new_path: &str) -> Result<()> {
            let mut entries = self.entries.lock().expect("fake remote lock");
            if self.reject_overwrite && entries.contains_key(new_path) {
                return Err(anyhow!("server does not overwrite existing rename targets"));
            }
            if self.fail_staged_publish
                && old_path.contains(".navop-part-")
                && !entries.contains_key(new_path)
            {
                return Err(anyhow!("simulated staged publish failure"));
            }
            if self.fail_restore && old_path.contains(".navop-backup-") {
                return Err(anyhow!("simulated restore failure"));
            }

            let entry = entries
                .remove(old_path)
                .ok_or_else(|| anyhow!("missing rename source {old_path}"))?;
            if entry == FakeRemoteEntry::Directory {
                let prefix = format!("{old_path}/");
                let descendants = entries
                    .keys()
                    .filter(|path| path.starts_with(&prefix))
                    .cloned()
                    .collect::<Vec<_>>();
                for descendant in descendants {
                    let entry = entries
                        .remove(&descendant)
                        .expect("fake descendant must still exist");
                    entries.insert(
                        format!("{new_path}/{}", descendant.trim_start_matches(&prefix)),
                        entry,
                    );
                }
            }
            entries.insert(new_path.to_owned(), entry);
            Ok(())
        }

        async fn remove_file_if_exists(&self, path: &str) -> Result<()> {
            if self.fail_file_cleanup
                && path.contains(".navop-part-")
                && !path.contains(".navop-part-dir-")
            {
                return Err(anyhow!("simulated staged file cleanup failure"));
            }
            let mut entries = self.entries.lock().expect("fake remote lock");
            match entries.get(path) {
                Some(FakeRemoteEntry::Directory) => {
                    Err(anyhow!("cannot remove directory as a file"))
                }
                Some(FakeRemoteEntry::File(_)) => {
                    entries.remove(path);
                    Ok(())
                }
                None => Ok(()),
            }
        }

        async fn remove_tree_if_exists(&self, path: &str) -> Result<()> {
            if self.fail_tree_cleanup && path.contains(".navop-part-dir-") {
                return Err(anyhow!("simulated staged tree cleanup failure"));
            }
            let mut entries = self.entries.lock().expect("fake remote lock");
            let prefix = format!("{path}/");
            entries.retain(|entry_path, _| entry_path != path && !entry_path.starts_with(&prefix));
            Ok(())
        }

        async fn path_kind(&self, path: &str) -> Result<Option<RemotePathKind>> {
            let entries = self.entries.lock().expect("fake remote lock");
            Ok(entries.get(path).map(|entry| match entry {
                FakeRemoteEntry::Directory => RemotePathKind::Directory,
                FakeRemoteEntry::File(_) => RemotePathKind::Other,
            }))
        }
    }

    #[test]
    fn sftp_config_promotes_the_known_host_key_algorithm() {
        let identity = HostKeyIdentity::new("host.example", 22, ssh::HostKeyRoute::Direct);
        let host_key_verifier = HostKeyVerifier::new(ssh::HostKeyPolicy::Strict, None, None)
            .with_confirmed_key(
                identity.clone(),
                HostKeyDetails {
                    algorithm: "ecdsa-sha2-nistp256".to_owned(),
                    fingerprint: "SHA256:test".to_owned(),
                },
                false,
            );
        let ssh_config = SshConnectConfig {
            host: "host.example".to_owned(),
            port: 22,
            username: "tester".to_owned(),
            auth: ssh::SshAuth::Agent { endpoint: None },
            timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            jump_server: None,
            proxy: None,
            keyboard_interactive_responder: None,
            host_key_verifier,
            x11_forwarding: false,
            allow_legacy_algorithms: false,
            forward_agent: false,
            agent_identities: Vec::new(),
            proxy_command: None,
        };

        let config =
            build_sftp_russh_config(&ssh_config, &identity).expect("SFTP config should build");

        assert_eq!(
            config
                .preferred
                .key
                .first()
                .map(russh::keys::Algorithm::as_str),
            Some("ecdsa-sha2-nistp256")
        );
    }

    #[test]
    fn sftp_config_enables_legacy_kex_only_when_requested() {
        let identity = HostKeyIdentity::new("host.example", 22, ssh::HostKeyRoute::Direct);
        let mut ssh_config = SshConnectConfig {
            host: "host.example".to_owned(),
            port: 22,
            username: "tester".to_owned(),
            auth: ssh::SshAuth::Agent { endpoint: None },
            timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            jump_server: None,
            proxy: None,
            keyboard_interactive_responder: None,
            host_key_verifier: HostKeyVerifier::default(),
            x11_forwarding: false,
            allow_legacy_algorithms: false,
            forward_agent: false,
            agent_identities: Vec::new(),
            proxy_command: None,
        };

        let default_config =
            build_sftp_russh_config(&ssh_config, &identity).expect("SFTP config should build");
        let legacy_kex = [
            russh::kex::DH_G14_SHA1,
            russh::kex::DH_GEX_SHA1,
            russh::kex::DH_G1_SHA1,
        ];
        assert!(legacy_kex.iter().all(|legacy| {
            !default_config
                .preferred
                .kex
                .iter()
                .any(|name| name == legacy)
        }));

        ssh_config.allow_legacy_algorithms = true;
        let compatible_config =
            build_sftp_russh_config(&ssh_config, &identity).expect("SFTP config should build");
        assert!(legacy_kex.iter().all(|legacy| {
            compatible_config
                .preferred
                .kex
                .iter()
                .any(|name| name == legacy)
        }));
    }

    #[test]
    fn sftp_config_enables_ssh_dss_host_keys_only_when_requested() {
        let identity = HostKeyIdentity::new("host.example", 22, ssh::HostKeyRoute::Direct);
        let mut ssh_config = SshConnectConfig {
            host: "host.example".to_owned(),
            port: 22,
            username: "tester".to_owned(),
            auth: ssh::SshAuth::Agent { endpoint: None },
            timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            jump_server: None,
            proxy: None,
            keyboard_interactive_responder: None,
            host_key_verifier: HostKeyVerifier::default(),
            x11_forwarding: false,
            allow_legacy_algorithms: false,
            forward_agent: false,
            agent_identities: Vec::new(),
            proxy_command: None,
        };

        let modern =
            build_sftp_russh_config(&ssh_config, &identity).expect("SFTP config should build");
        assert!(
            !modern
                .preferred
                .key
                .iter()
                .any(|algorithm| algorithm.as_str() == "ssh-dss")
        );

        ssh_config.allow_legacy_algorithms = true;
        let legacy =
            build_sftp_russh_config(&ssh_config, &identity).expect("SFTP config should build");
        assert!(
            legacy
                .preferred
                .key
                .iter()
                .any(|algorithm| algorithm.as_str() == "ssh-dss")
        );
    }

    #[test]
    fn pipeline_chunk_length_covers_full_and_final_partial_chunks() {
        let chunk_size = PIPELINE_CHUNK_SIZE as u64;
        let total_size = chunk_size + 17;

        assert_eq!(
            expected_chunk_len(0, total_size).expect("first chunk must be valid"),
            PIPELINE_CHUNK_SIZE as usize
        );
        assert_eq!(
            expected_chunk_len(chunk_size, total_size).expect("final chunk must be valid"),
            17
        );
    }

    #[test]
    fn sftp_session_config_uses_bounded_large_transfer_window_and_timeout() {
        let config = sftp_session_config(SftpTransport::Owned);

        assert_eq!(config.max_packet_len, SFTP_MAX_PACKET_LEN);
        assert_eq!(config.max_concurrent_reads, SFTP_MAX_CONCURRENT_READS);
        assert_eq!(config.max_concurrent_writes, MAX_INFLIGHT_REQUESTS);
        assert_eq!(config.max_write_packet_len, SFTP_MAX_WRITE_PACKET_LEN);
        assert_eq!(config.request_timeout_secs, SFTP_REQUEST_TIMEOUT_SECS);
        // 请求超时决定卡死链路上任务最快何时失败、释放传输车道，必须保持在
        // 分钟级以内；此前是 300s，一个停摆请求能把车道占住近 10 分钟（含重试）。
        assert!(
            config.request_timeout_secs <= 60,
            "request timeout {}s is too long, a stalled request would hold the transfer lane",
            config.request_timeout_secs
        );
        assert_eq!(
            config.max_packet_len as usize * config.max_concurrent_reads,
            16 * 1024 * 1024
        );
        assert_eq!(
            config.max_packet_len as usize * config.max_concurrent_writes,
            16 * 1024 * 1024
        );
        // A framed WRITE packet must leave room for the 25-byte header plus the
        // file handle (255 bytes at most) inside the ceiling, and the ceiling
        // itself must stay within server-advertised packet limits.
        assert!(config.max_write_packet_len > 25 + 255);
        assert_eq!(config.max_write_packet_len, config.max_packet_len);
    }

    #[test]
    fn shared_transport_config_keeps_the_write_window_small_enough_for_typing() {
        let owned = sftp_session_config(SftpTransport::Owned);
        let shared = sftp_session_config(SftpTransport::Shared);

        // 借用交互连接时，按键最多排这么多字节，直接决定输入延迟：
        // 256 KiB 在 1 MB/s 的上行链路上约 0.25s，16 MiB 则是十几秒。
        let shared_write_window =
            shared.max_write_packet_len as usize * shared.max_concurrent_writes;
        assert_eq!(
            shared_write_window,
            SHARED_MAX_WRITE_PACKET_LEN as usize * SHARED_MAX_CONCURRENT_WRITES
        );
        assert_eq!(shared_write_window, 256 * 1024);
        assert!(
            shared_write_window * 16
                <= owned.max_write_packet_len as usize * owned.max_concurrent_writes,
            "共享连接必须显著小于独占连接的写窗口"
        );

        // 读取侧同理：SFTP 通道不能把终端连接的 SSH 窗口占满。
        assert!(shared.max_concurrent_reads < owned.max_concurrent_reads);
        assert!(
            shared.max_concurrent_reads * (shared.max_packet_len as usize)
                < owned.max_concurrent_reads * (owned.max_packet_len as usize)
        );

        // 共享连接也要保持分钟级请求超时，避免一条卡死请求占住传输车道。
        assert_eq!(shared.request_timeout_secs, SFTP_REQUEST_TIMEOUT_SECS);
        // 单次 WRITE 仍然要能装下 header + 句柄。
        assert!(shared.max_write_packet_len > 25 + 255);
    }

    #[test]
    fn sftp_transfer_window_matches_ssh_channel_window() {
        let identity = HostKeyIdentity::new("host.example", 22, ssh::HostKeyRoute::Direct);
        let ssh_config = SshConnectConfig {
            host: "host.example".to_owned(),
            port: 22,
            username: "tester".to_owned(),
            auth: ssh::SshAuth::Agent { endpoint: None },
            timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            jump_server: None,
            proxy: None,
            keyboard_interactive_responder: None,
            host_key_verifier: HostKeyVerifier::default(),
            x11_forwarding: false,
            allow_legacy_algorithms: false,
            forward_agent: false,
            agent_identities: Vec::new(),
            proxy_command: None,
        };

        let transport =
            build_sftp_russh_config(&ssh_config, &identity).expect("SFTP config should build");
        let config = sftp_session_config(SftpTransport::Owned);

        // Each direction must be able to fill the SSH channel window: a packet
        // ceiling times the concurrent request budget that falls short of
        // `window_size` throttles the transfer before the channel does, and a
        // budget that overshoots it only wastes per-transfer memory.
        assert_eq!(
            config.max_packet_len as usize * config.max_concurrent_reads,
            transport.window_size as usize
        );
        assert_eq!(
            config.max_packet_len as usize * config.max_concurrent_writes,
            transport.window_size as usize
        );
        // 共享连接故意小于 SSH 窗口：它要和终端的交互通道抢同一条传输。
        let shared = sftp_session_config(SftpTransport::Shared);
        assert!(
            shared.max_packet_len as usize * shared.max_concurrent_writes
                < transport.window_size as usize
        );
    }

    #[test]
    fn pipeline_chunk_validation_rejects_short_and_out_of_range_reads() {
        let short_read = validate_chunk_len(
            0,
            PIPELINE_CHUNK_SIZE as u64,
            PIPELINE_CHUNK_SIZE as usize - 1,
        )
        .expect_err("short reads must fail");
        assert!(short_read.to_string().contains("SFTP short read"));

        let out_of_range =
            expected_chunk_len(10, 10).expect_err("offset at EOF must not be scheduled");
        assert!(out_of_range.to_string().contains("out-of-range chunk"));
    }

    #[tokio::test]
    async fn a_short_read_is_read_again_until_the_chunk_is_complete() {
        let payload: Vec<u8> = (0..100u8).collect();
        let requests = StdMutex::new(Vec::new());

        let chunk = read_chunk_fully(0, payload.len(), |offset: u64, len: u32| {
            requests.lock().expect("requests mutex").push((offset, len));
            // 模拟中继：一次最多只回 32 字节 —— 这正是 issue #363 里
            // 「请求 61440 字节、只拿到 32768」的形态。
            let start = offset as usize;
            let end = start + (len as usize).min(32);
            let slice = payload[start..end].to_vec();
            async move { Ok::<_, SftpError>(slice) }
        })
        .await
        .expect("短读必须续读补齐，不能让整条下载失败");

        assert_eq!(payload, chunk);
        // 每个后续请求都从上一次拿到的位置接着要，缺口一路收窄。
        assert_eq!(
            vec![(0, 100), (32, 68), (64, 36), (96, 4)],
            *requests.lock().expect("requests mutex")
        );
    }

    #[tokio::test]
    async fn a_full_size_read_is_not_split_into_extra_requests() {
        let payload: Vec<u8> = (0..100u8).collect();
        let requests = StdMutex::new(Vec::new());

        let chunk = read_chunk_fully(0, payload.len(), |offset: u64, len: u32| {
            requests.lock().expect("requests mutex").push((offset, len));
            let start = offset as usize;
            let slice = payload[start..start + len as usize].to_vec();
            async move { Ok::<_, SftpError>(slice) }
        })
        .await
        .expect("读满的分片必须一次结束");

        assert_eq!(payload, chunk);
        assert_eq!(vec![(0, 100)], *requests.lock().expect("requests mutex"));
    }

    #[tokio::test]
    async fn an_empty_read_is_reported_as_eof_instead_of_looping() {
        let outcome = tokio::time::timeout(
            Duration::from_secs(5),
            read_chunk_fully(
                4096,
                PIPELINE_CHUNK_SIZE as usize,
                |_offset: u64, _len: u32| async { Ok::<_, SftpError>(Vec::new()) },
            ),
        )
        .await;

        let error = outcome
            .expect("空读必须立刻失败，不能一直续读下去")
            .expect_err("空读代表远端提前结束");
        assert!(
            error
                .to_string()
                .contains("Unexpected EOF while reading remote file at offset 4096"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn an_eof_status_is_reported_as_eof() {
        let error = read_chunk_fully(1024, 8, |_offset: u64, _len: u32| async {
            Err::<Vec<u8>, _>(SftpError::Status(russh_sftp::protocol::Status {
                id: 0,
                status_code: StatusCode::Eof,
                error_message: "eof".to_string(),
                language_tag: "en".to_string(),
            }))
        })
        .await
        .expect_err("EOF 状态码要翻译成可读的 EOF 报错");

        assert!(
            error
                .to_string()
                .contains("Unexpected EOF while reading remote file at offset 1024"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn a_read_longer_than_requested_is_rejected() {
        let error = read_chunk_fully(0, 8, |_offset: u64, _len: u32| async {
            Ok::<_, SftpError>(vec![0u8; 9])
        })
        .await
        .expect_err("返回超过请求长度的数据时必须报错，否则分片会错位");

        assert!(
            error
                .to_string()
                .contains("SFTP read at offset 0 returned 9 bytes for a 8 byte request"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn remote_replace_temp_stays_beside_relative_target() {
        let root_relative =
            RemoteReplaceTemp::path_for("notes.txt").expect("relative file target must be valid");
        assert!(
            root_relative.starts_with("./.notes.txt.navop-part-"),
            "unexpected temporary path: {root_relative}"
        );

        let nested = RemoteReplaceTemp::path_for("documents/notes.txt")
            .expect("nested relative file target must be valid");
        assert!(
            nested.starts_with("documents/.notes.txt.navop-part-"),
            "unexpected temporary path: {nested}"
        );
    }

    #[test]
    fn remote_replace_temp_stays_beside_absolute_target() {
        let root =
            RemoteReplaceTemp::path_for("/notes.txt").expect("root file target must be valid");
        assert!(
            root.starts_with("/.notes.txt.navop-part-"),
            "unexpected temporary path: {root}"
        );

        let nested = RemoteReplaceTemp::path_for("/srv/documents/notes.txt")
            .expect("nested absolute file target must be valid");
        assert!(
            nested.starts_with("/srv/documents/.notes.txt.navop-part-"),
            "unexpected temporary path: {nested}"
        );

        let backup = RemoteReplaceTemp::backup_path_for("/srv/documents/notes.txt")
            .expect("backup path must be valid");
        assert!(
            backup.starts_with("/srv/documents/.notes.txt.navop-backup-"),
            "unexpected backup path: {backup}"
        );
    }

    #[test]
    fn remote_replace_temp_rejects_non_file_targets() {
        for invalid in ["", "/", "documents/", ".", "..", "/srv/."] {
            assert!(
                RemoteReplaceTemp::path_for(invalid).is_err(),
                "{invalid:?} must not be accepted as a remote file target"
            );
        }
    }

    #[tokio::test]
    async fn remote_replace_falls_back_when_server_rejects_overwrite_rename() {
        let target = "/srv/notes.txt";
        let temporary_path = "/srv/.notes.txt.navop-part-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::File("original content")),
            (
                temporary_path.to_owned(),
                FakeRemoteEntry::File("replacement content"),
            ),
        ]);
        let temporary = RemoteReplaceTemp {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        temporary
            .commit(&operations, target)
            .await
            .expect("backup fallback must publish the replacement");

        let entries = operations.entries();
        assert_eq!(
            entries.get(target),
            Some(&FakeRemoteEntry::File("replacement content"))
        );
        assert_eq!(entries.len(), 1, "temporary and backup files must be gone");
    }

    #[tokio::test]
    async fn remote_replace_restores_original_when_fallback_publish_fails() {
        let target = "/srv/notes.txt";
        let temporary_path = "/srv/.notes.txt.navop-part-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::File("original content")),
            (
                temporary_path.to_owned(),
                FakeRemoteEntry::File("replacement content"),
            ),
        ])
        .with_failed_staged_publish();
        let temporary = RemoteReplaceTemp {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("failed publish must be reported");

        assert!(error.to_string().contains("original file was restored"));
        let replace = error
            .downcast_ref::<RemoteReplaceError>()
            .expect("publish failure must be structured");
        assert!(!replace.target_missing(), "original was restored");
        assert!(replace.staged_path().is_none(), "staging was cleaned");
        let entries = operations.entries();
        assert_eq!(
            entries.get(target),
            Some(&FakeRemoteEntry::File("original content"))
        );
        assert_eq!(entries.len(), 1, "temporary and backup files must be gone");
    }

    /// 发布失败且恢复也失败时，错误必须说明原内容只剩备份路径可寻。
    #[tokio::test]
    async fn remote_file_replace_reports_recovery_path_when_restore_fails() {
        let target = "/srv/notes.txt";
        let temporary_path = "/srv/.notes.txt.navop-part-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::File("original content")),
            (
                temporary_path.to_owned(),
                FakeRemoteEntry::File("replacement content"),
            ),
        ])
        .with_failed_staged_publish()
        .with_failed_restore();
        let temporary = RemoteReplaceTemp {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("restore failure must be reported");

        let replace = error
            .downcast_ref::<RemoteReplaceError>()
            .expect("restore failure must be structured");
        assert!(
            replace.target_missing(),
            "original is no longer at its path"
        );
        let recovery = replace
            .recovery_path()
            .expect("backup path must be reported");
        assert!(recovery.contains(".navop-backup-"), "{recovery}");
        let entries = operations.entries();
        assert!(!entries.contains_key(target), "target was moved away");
        assert_eq!(
            entries.get(recovery),
            Some(&FakeRemoteEntry::File("original content"))
        );
    }

    #[tokio::test]
    async fn remote_file_replace_reports_staging_cleanup_failure_after_restore() {
        let target = "/srv/notes.txt";
        let temporary_path = "/srv/.notes.txt.navop-part-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::File("original content")),
            (
                temporary_path.to_owned(),
                FakeRemoteEntry::File("replacement content"),
            ),
        ])
        .with_failed_staged_publish()
        .with_failed_file_cleanup();
        let temporary = RemoteReplaceTemp {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("publish and cleanup failures must both be reported");
        let message = error.to_string();

        assert!(message.contains("original file was restored"));
        assert!(message.contains(temporary_path));
        assert!(message.contains("simulated staged file cleanup failure"));
        assert!(message.contains("simulated staged publish failure"));
        let entries = operations.entries();
        assert_eq!(
            entries.get(target),
            Some(&FakeRemoteEntry::File("original content"))
        );
        assert_eq!(
            entries.get(temporary_path),
            Some(&FakeRemoteEntry::File("replacement content"))
        );
        assert_eq!(
            entries.len(),
            2,
            "the error must accurately report the retained staged file"
        );
    }

    #[tokio::test]
    async fn remote_file_replace_reports_restore_and_cleanup_failures() {
        let target = "/srv/notes.txt";
        let temporary_path = "/srv/.notes.txt.navop-part-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::File("original content")),
            (
                temporary_path.to_owned(),
                FakeRemoteEntry::File("replacement content"),
            ),
        ])
        .with_failed_staged_publish()
        .with_failed_restore()
        .with_failed_file_cleanup();
        let temporary = RemoteReplaceTemp {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("publish, restore, and cleanup failures must all be reported");
        let message = error.to_string();

        assert!(message.contains("original remains at"));
        assert!(message.contains("staged file"));
        assert!(message.contains(temporary_path));
        assert!(message.contains("simulated staged publish failure"));
        assert!(message.contains("simulated restore failure"));
        assert!(message.contains("simulated staged file cleanup failure"));
        let entries = operations.entries();
        assert!(
            entries.keys().any(|path| path.contains(".navop-backup-")),
            "the error must accurately report the retained original backup"
        );
        assert_eq!(
            entries.get(temporary_path),
            Some(&FakeRemoteEntry::File("replacement content"))
        );
    }

    #[tokio::test]
    async fn remote_replace_does_not_replace_existing_directory() {
        let target = "/srv/notes.txt";
        let temporary_path = "/srv/.notes.txt.navop-part-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::Directory),
            (
                temporary_path.to_owned(),
                FakeRemoteEntry::File("replacement content"),
            ),
        ]);
        let temporary = RemoteReplaceTemp {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("directory conflicts must not be replaced as files");

        assert!(error.to_string().contains("existing target is a directory"));
        let entries = operations.entries();
        assert_eq!(entries.get(target), Some(&FakeRemoteEntry::Directory));
        assert_eq!(entries.len(), 1, "temporary file must be cleaned");
    }

    #[tokio::test]
    async fn remote_directory_replace_removes_entries_missing_from_source() {
        let target = "/srv/app";
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{target}/legacy.txt"),
                FakeRemoteEntry::File("legacy"),
            ),
            (format!("{target}/config"), FakeRemoteEntry::Directory),
            (
                format!("{target}/config/old.toml"),
                FakeRemoteEntry::File("old"),
            ),
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
            (
                format!("{temporary_path}/config"),
                FakeRemoteEntry::Directory,
            ),
            (
                format!("{temporary_path}/config/a.toml"),
                FakeRemoteEntry::File("new config"),
            ),
        ]);
        let temporary = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        temporary
            .commit(&operations, target)
            .await
            .expect("staged directory must replace the complete target tree");

        let entries = operations.entries();
        assert_eq!(entries.get(target), Some(&FakeRemoteEntry::Directory));
        assert_eq!(
            entries.get(&format!("{target}/new.txt")),
            Some(&FakeRemoteEntry::File("new"))
        );
        assert_eq!(
            entries.get(&format!("{target}/config/a.toml")),
            Some(&FakeRemoteEntry::File("new config"))
        );
        assert!(!entries.contains_key(&format!("{target}/legacy.txt")));
        assert!(!entries.contains_key(&format!("{target}/config/old.toml")));
        assert!(
            entries
                .keys()
                .all(|path| !path.contains(".navop-part-dir-") && !path.contains(".navop-backup-")),
            "staging and backup trees must be gone after a successful publish"
        );
    }

    #[tokio::test]
    async fn remote_directory_replace_restores_original_when_publish_fails() {
        let target = "/srv/app";
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{target}/legacy.txt"),
                FakeRemoteEntry::File("legacy"),
            ),
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
        ])
        .with_failed_staged_publish();
        let temporary = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("failed staged publish must restore the original directory");

        assert!(
            error
                .to_string()
                .contains("original directory was restored")
        );
        let replace = error
            .downcast_ref::<RemoteReplaceError>()
            .expect("publish failure must be structured");
        assert!(!replace.target_missing(), "original directory was restored");
        let entries = operations.entries();
        assert_eq!(entries.get(target), Some(&FakeRemoteEntry::Directory));
        assert_eq!(
            entries.get(&format!("{target}/legacy.txt")),
            Some(&FakeRemoteEntry::File("legacy"))
        );
        assert!(!entries.contains_key(temporary_path));
        assert!(
            entries.keys().all(|path| !path.contains(".navop-backup-")),
            "restored transaction must not leave a backup tree"
        );
    }

    #[tokio::test]
    async fn remote_directory_replace_cleans_staging_when_new_target_publish_fails() {
        let target = "/srv/app";
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
        ])
        .with_failed_staged_publish();
        let temporary = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("failed publish to an absent target must be reported");

        assert!(
            error
                .to_string()
                .contains("Failed to publish staged remote directory")
        );
        let entries = operations.entries();
        assert!(!entries.contains_key(target));
        assert!(
            entries.is_empty(),
            "the complete staging tree must be removed after publish failure"
        );
    }

    #[tokio::test]
    async fn remote_directory_replace_rejects_non_directory_target() {
        let target = "/srv/app";
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::File("original")),
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
        ]);
        let temporary = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("a file or symlink target must not be replaced as a directory");

        assert!(error.to_string().contains("not a real directory"));
        let entries = operations.entries();
        assert_eq!(
            entries.get(target),
            Some(&FakeRemoteEntry::File("original"))
        );
        assert_eq!(entries.len(), 1, "the staged directory must be removed");
    }

    #[tokio::test]
    async fn remote_directory_replace_reports_restore_and_cleanup_failures() {
        let target = "/srv/app";
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{target}/legacy.txt"),
                FakeRemoteEntry::File("legacy"),
            ),
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
        ])
        .with_failed_staged_publish()
        .with_failed_restore()
        .with_failed_tree_cleanup();
        let temporary = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        let error = temporary
            .commit(&operations, target)
            .await
            .expect_err("all failed recovery steps must be reported");
        let message = error.to_string();

        assert!(message.contains("original remains at"));
        assert!(message.contains("staged directory"));
        assert!(message.contains("could not be removed"));
        let entries = operations.entries();
        assert!(
            entries.keys().any(|path| path.contains(".navop-backup-")),
            "the error must accurately report the retained original backup"
        );
        assert!(
            entries.contains_key(temporary_path),
            "the error must accurately report the retained staged tree"
        );
    }

    #[tokio::test]
    async fn remote_directory_replace_abort_removes_the_complete_staging_tree() {
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/nested"),
                FakeRemoteEntry::Directory,
            ),
            (
                format!("{temporary_path}/nested/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
        ]);
        let mut temporary = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };

        temporary
            .cleanup(&operations)
            .await
            .expect("aborting must remove the complete staging tree");

        assert!(operations.entries().is_empty());
    }

    /// 发布临界区不响应取消：数据阶段结束后置位的取消标志不得影响提交结果。
    ///
    /// 生产代码在最后一个取消检查之后直接 `.await` 提交；这里用同样的顺序
    /// （先置位、再提交）证明提交不看取消标志。守护的合同是：提交不得再被包进
    /// `race_with_cancel`，否则取消可能落在「原目录已移到备份、暂存目录尚未就位」
    /// 的窗口里。
    #[tokio::test]
    async fn remote_directory_replace_publishes_even_when_cancel_is_requested_before_commit() {
        let target = "/srv/app";
        let temporary_path = "/srv/.app.navop-part-dir-test";
        let operations = FakeRemoteReplaceOps::new([
            (target.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{target}/legacy.txt"),
                FakeRemoteEntry::File("legacy"),
            ),
            (temporary_path.to_owned(), FakeRemoteEntry::Directory),
            (
                format!("{temporary_path}/new.txt"),
                FakeRemoteEntry::File("new"),
            ),
        ]);
        let replacement = RemoteDirectoryReplace {
            path: temporary_path.to_owned(),
            committed: false,
            cleaned: false,
        };
        let cancelled = AtomicBool::new(true);

        ensure_not_cancelled(&cancelled).expect_err("the data phase would stop here");
        replacement
            .commit(&operations, target)
            .await
            .expect("a publish that already started must not be interrupted by cancel");

        let entries = operations.entries();
        assert_eq!(entries.get(target), Some(&FakeRemoteEntry::Directory));
        assert_eq!(
            entries.get(&format!("{target}/new.txt")),
            Some(&FakeRemoteEntry::File("new")),
            "the staged content must be published"
        );
        assert!(
            !entries.contains_key(&format!("{target}/legacy.txt")),
            "the replaced directory must not keep entries missing from the source"
        );
        assert!(
            entries.keys().all(|path| !path.contains(".navop-backup-")),
            "a successful publish must not leave a backup tree"
        );
    }

    #[test]
    fn remote_download_relative_path_rejects_parent_components() {
        assert_eq!(
            PathBuf::from("nested/file.txt"),
            remote_download_relative_path("/root", "/root/nested/file.txt")
                .expect("normal descendants must remain accepted")
        );
        assert_eq!(
            PathBuf::from("file.txt"),
            remote_download_relative_path("/", "/file.txt")
                .expect("entries under a root download must remain accepted")
        );
        assert!(
            remote_download_relative_path("/root", "/root/../outside.txt").is_err(),
            "parent components must be rejected even if caller validation regresses"
        );
        assert!(
            remote_download_relative_path("/root", "/other/file.txt").is_err(),
            "paths outside the selected remote root must be rejected"
        );
        #[cfg(not(windows))]
        assert!(
            remote_download_relative_path("/root", "/root/c:").is_ok(),
            "盘符形态的名字在 Linux 上是合法文件名，落盘相对路径仍可安全构造"
        );
    }

    #[cfg(windows)]
    #[test]
    fn remote_download_relative_path_rejects_windows_drive_prefixes() {
        // Windows 上 `join("c:")` 会解析成盘符相对路径，必须挡在落盘之前。
        for entry in ["/root/c:", "/root/c:notes.txt", "/root/C:notes.txt"] {
            assert!(
                remote_download_relative_path("/root", entry).is_err(),
                "{entry:?} must be rejected before landing on a local path"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn safe_local_directory_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().expect("temporary directory must be created");
        let root = directory.path().join("chosen");
        let outside = directory.path().join("outside");
        fs::create_dir(&root)
            .await
            .expect("download root must be created");
        fs::create_dir(&outside)
            .await
            .expect("outside directory must be created");
        symlink(&outside, root.join("link")).expect("escape symlink must be created");
        let canonical_root = fs::canonicalize(&root)
            .await
            .expect("download root must resolve");

        let error = ensure_safe_local_directory(&canonical_root, Path::new("link/nested"))
            .await
            .expect_err("a symlink under the chosen root must not be traversed");

        assert!(error.to_string().contains("symlink"));
    }

    #[tokio::test]
    async fn local_download_temp_preserves_target_until_commit() {
        let directory = tempfile::tempdir().expect("temporary directory must be created");
        let target = directory.path().join("download.txt");
        fs::write(&target, b"old")
            .await
            .expect("existing target must be written");

        let (temporary, mut file) = LocalDownloadTemp::create(&target)
            .await
            .expect("download temporary file must be created");
        file.write_all(b"partial")
            .await
            .expect("partial data must be writable");
        file.flush().await.expect("partial data must flush");

        assert_eq!(
            fs::read(&target)
                .await
                .expect("existing target must remain readable"),
            b"old"
        );

        let temporary_path = temporary.path.clone();
        drop(file);
        drop(temporary);

        assert_eq!(
            fs::read(&target)
                .await
                .expect("existing target must remain after failure"),
            b"old"
        );
        assert!(
            fs::metadata(temporary_path).await.is_err(),
            "abandoned temporary file must be removed"
        );
    }

    #[tokio::test]
    async fn local_download_temp_atomically_replaces_existing_target() {
        let directory = tempfile::tempdir().expect("temporary directory must be created");
        let target = directory.path().join("download.txt");
        fs::write(&target, b"old")
            .await
            .expect("existing target must be written");

        let (temporary, mut file) = LocalDownloadTemp::create(&target)
            .await
            .expect("download temporary file must be created");
        let temporary_path = temporary.path.clone();
        file.write_all(b"complete")
            .await
            .expect("complete data must be writable");
        file.flush().await.expect("complete data must flush");
        file.sync_all().await.expect("complete data must sync");
        drop(file);

        temporary
            .commit(&target)
            .await
            .expect("verified download must replace target");

        assert_eq!(
            fs::read(&target)
                .await
                .expect("committed target must be readable"),
            b"complete"
        );
        assert!(
            fs::metadata(temporary_path).await.is_err(),
            "temporary name must disappear after commit"
        );
    }

    #[test]
    fn owner_lookup_command_contains_only_requested_numeric_uids() {
        let command = build_owner_lookup_command(&[0, 1000, 1001]);

        assert!(command.contains("for uid in 0 1000 1001"));
        assert!(command.contains("id -nu \"$uid\""));
    }

    #[test]
    fn owner_lookup_output_ignores_malformed_rows() {
        let owners = parse_owner_lookup_output(
            "0\troot\n1000\tdeploy\nnot-a-uid\tignored\n1001\t\nmalformed\n",
        );

        assert_eq!(Some(&"root".to_string()), owners.get(&0));
        assert_eq!(Some(&"deploy".to_string()), owners.get(&1000));
        assert!(!owners.contains_key(&1001));
        assert_eq!(2, owners.len());
    }

    #[test]
    fn preserved_replace_attributes_keeps_ownership_and_permissions_only() {
        // Root overwriting a non-root file: the server reports uid/gid plus
        // permissions and mtime, alongside size/atime/user/group that must not
        // be echoed back by a SETSTAT (size would truncate, atime would drift).
        // mtime is not preserved so overwritten files get a fresh write time.
        let original = FileAttributes {
            size: Some(4096),
            uid: Some(1000),
            user: Some("deploy".to_string()),
            gid: Some(1000),
            group: Some("deploy".to_string()),
            permissions: Some(0o644),
            atime: Some(1_700_000_000),
            mtime: Some(1_700_000_001),
        };

        let preserved =
            preserved_replace_attributes(original).expect("uid/gid/permissions must be preserved");

        assert_eq!(preserved.uid, Some(1000));
        assert_eq!(preserved.gid, Some(1000));
        assert_eq!(preserved.permissions, Some(0o644));
        // mtime must be dropped so downstream mtime-based change detection sees
        // the overwrite; keeping the old mtime made files look unchanged.
        assert_eq!(preserved.mtime, None);
        // Echoing size back via SETSTAT could truncate the freshly written file.
        assert_eq!(preserved.size, None);
        // atime is not preserved, so the access time is left to the server.
        assert_eq!(preserved.atime, None);
        // Display-only names are server-derived; only numeric ids are restored.
        assert_eq!(preserved.user, None);
        assert_eq!(preserved.group, None);
    }

    #[test]
    fn preserved_replace_attributes_returns_none_for_first_upload() {
        // A brand-new target has no existing metadata to preserve, so there is
        // nothing to restore. The function signals this with None so the caller
        // skips the SETSTAT round-trip entirely.
        let empty = FileAttributes {
            size: None,
            uid: None,
            user: None,
            gid: None,
            group: None,
            permissions: None,
            atime: None,
            mtime: None,
        };

        assert!(preserved_replace_attributes(empty).is_none());
    }

    #[test]
    fn preserved_replace_attributes_preserves_partial_metadata() {
        // Some servers omit mtime or report only permissions. As long as any of
        // the four restorable fields is present, the SETSTAT must still run.
        let permissions_only = FileAttributes {
            permissions: Some(0o600),
            ..FileAttributes::empty()
        };
        let preserved = preserved_replace_attributes(permissions_only)
            .expect("permissions alone must trigger a restore");
        assert_eq!(preserved.permissions, Some(0o600));
        assert_eq!(preserved.uid, None);
        assert_eq!(preserved.gid, None);
        assert_eq!(preserved.mtime, None);
    }
}

#[cfg(test)]
#[path = "russh_impl_short_read_tests.rs"]
mod short_read_tests;

#[cfg(test)]
#[path = "russh_impl_directory_concurrency_tests.rs"]
mod directory_concurrency_tests;

#[cfg(test)]
#[path = "russh_impl_listing_tests.rs"]
mod listing_tests;

/// 堡垒机直连下目录浏览的用户可读性保障：超时与「根目录受限」的解释。
#[cfg(test)]
mod jump_listing_guard_tests {
    use super::*;

    #[test]
    fn bastion_direct_missing_path_explains_restricted_sftp_root() {
        let message = describe_list_dir_error("/root", true, "No such file: file does not exist");

        assert!(message.contains("/root"), "{message}");
        assert!(message.contains("文件管理根目录"), "{message}");
        assert!(
            !message.contains("Failed to read directory"),
            "堡垒机直连不该把原始英文错误直接透给用户: {message}"
        );
    }

    #[test]
    fn normal_server_missing_path_keeps_failed_prefix() {
        let message = describe_list_dir_error("/root", false, "No such file: file does not exist");

        assert!(
            message.starts_with("Failed to read directory /root"),
            "{message}"
        );
        assert!(!message.contains("文件管理根目录"), "{message}");
    }

    #[test]
    fn other_failures_are_passed_through_verbatim() {
        let message = describe_list_dir_error("/data", true, "Permission denied");

        assert_eq!(message, "Failed to read directory /data: Permission denied");
    }

    #[tokio::test(start_paused = true)]
    async fn directory_listing_times_out_with_path_and_limit() {
        let result: Result<()> =
            with_directory_list_timeout("/tmp", std::future::pending::<Result<()>>()).await;

        let message = result.expect_err("永不完结的目录枚举必须超时").to_string();
        assert!(message.contains("/tmp"), "{message}");
        assert!(message.contains("超时"), "{message}");
        assert!(
            message.contains(&DIRECTORY_LIST_TIMEOUT.as_secs().to_string()),
            "{message}"
        );
    }
}
