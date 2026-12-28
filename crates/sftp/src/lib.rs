rust_i18n::i18n!("locales", fallback = "en");

mod file_operations;
mod remote_exec;
mod remote_file_command;
mod russh_impl;
mod server_copy;
mod server_copy_auth;
mod server_copy_command;
mod server_copy_direct;
mod transfer_safety;
mod upload_batch;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use ssh::SshConnectConfig;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;
pub use transfer_safety::{OverwritePolicy, RemoteReplaceError, TransferCapabilities};

pub use file_operations::{
    calculate_directory_size, remote_path_is_same_or_descendant, total_file_size,
};
pub use remote_file_command::{RemoteFileOperation, build_remote_file_command};
pub use russh_impl::RusshSftpClient;
pub use server_copy::{
    CopyPlanEntry, DirectCopyApproval, DirectCopyApprovalFuture, DirectCopyDecision,
    DirectCopyPreview, DirectCopyStrategy, ServerCopyItem, ServerCopyRequest, copy_between_servers,
    join_copy_path, relay_copy,
};

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub modified: SystemTime,
    pub is_dir: bool,
    /// 条目本身是符号链接（lstat 语义）。
    ///
    /// 删除、重命名、递归传输等写操作一律按链接本身处理，不能跟随链接
    /// 误删或改写链接目标。
    pub is_symlink: bool,
    /// 符号链接且链接目标是目录（跟随链接后的类型）。
    ///
    /// 与 `is_dir` 分开保存：`is_dir` 保持 lstat 语义（链接本身不是目录），
    /// 文件管理器的图标、排序和双击进入等浏览行为使用
    /// [`FileEntry::is_browsable_dir`]，避免写操作把链接当真实目录递归。
    pub is_symlink_to_dir: bool,
    pub permissions: u32,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub user: Option<String>,
    pub group: Option<String>,
}

impl FileEntry {
    /// 浏览语义下是否按目录处理：真实目录，或指向目录的符号链接。
    pub fn is_browsable_dir(&self) -> bool {
        self.is_dir || self.is_symlink_to_dir
    }

    /// Returns the owner reported by the remote server.
    ///
    /// SFTP v3 servers commonly expose only a numeric UID. When the remote user
    /// name is available, prefer it and keep the UID only as a fallback.
    pub fn owner_display(&self) -> Option<String> {
        match (&self.user, self.uid) {
            (Some(user), _) if !user.is_empty() => Some(user.clone()),
            (_, Some(uid)) => Some(uid.to_string()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PathMetadata {
    pub size: u64,
    pub modified: SystemTime,
    pub is_dir: bool,
    pub permissions: u32,
}

#[derive(Debug, Clone)]
pub struct TransferItem {
    pub local_path: String,
    pub remote_path: String,
    pub size: u64,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TransferProgress {
    pub transferred: u64,
    pub total: u64,
    pub speed: f64,
    pub current_file: Option<String>,
    pub current_file_transferred: u64,
    pub current_file_total: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DirectoryConflictPolicy {
    #[default]
    Merge,
    Replace,
}

#[derive(Debug)]
pub struct TransferCancelled;

impl std::fmt::Display for TransferCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cancelled")
    }
}

impl std::error::Error for TransferCancelled {}

/// 后端无法原子替换目标，而调用方没有显式允许覆盖时的拒绝错误。
///
/// 与「传输被取消」「发布失败」都不同：这里没有发生任何写入，原目标完好。
/// 调用方（UI）应据此提示用户选择保留两者或显式确认覆盖。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverwriteDenied {
    /// 已存在的目标路径。
    pub target: String,
    /// 后端不能原子替换的原因（协议语义），供提示展示。
    pub reason: String,
}

impl std::fmt::Display for OverwriteDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Refusing to overwrite {} without explicit confirmation: {}",
            self.target, self.reason
        )
    }
}

impl std::error::Error for OverwriteDenied {}

pub type ProgressCallback = Box<dyn Fn(TransferProgress) + Send + Sync + 'static>;

/// 服务端返回的单个目录项名是否可以当作「一层远程路径」使用。
///
/// SFTP 服务端完全控制 `SSH_FXP_NAME` 里的 filename 字节，恶意服务端可以返回
/// `../outside.txt` 这类值，所以这里只接受单层名称：非空、不是 `.` / `..`、
/// 不含 `/`、`\`、NUL。
///
/// 这个判断必须与客户端操作系统无关：`c:`、`a:b` 在 Linux 服务器上是合法
/// 文件名，用 Windows 的路径语义去判会把整个目录判成不可读。
/// 需要拼成本地路径时改用 [`is_valid_local_file_name`]。
pub fn is_valid_remote_entry_name(name: &str) -> bool {
    !(name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0'))
}

/// 远程名字拼接到本地目录后，是否仍然只解析出「父目录下的一个普通文件名」。
///
/// Windows 上 `base.join("c:")` 会变成盘符相对路径、`base.join("c:foo")`
/// 会丢掉整段基路径，所以真正落盘前必须额外拒绝盘符前缀形态；
/// 其他平台上这个判断与 [`is_valid_remote_entry_name`] 等价。
pub fn is_valid_local_file_name(name: &str) -> bool {
    if !is_valid_remote_entry_name(name) {
        return false;
    }

    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub(crate) fn validate_read_size(file_size: usize, max_bytes: usize) -> Result<()> {
    if file_size > max_bytes {
        return Err(anyhow!(
            "Remote file size {} exceeds max readable size {}",
            file_size,
            max_bytes
        ));
    }
    Ok(())
}

/// 协议无关的远程文件客户端能力。
///
/// 只描述文件操作（浏览/传输/编辑所需），不约束底层连接方式，
/// 因此 SFTP 与 FTP 客户端都可以实现；SSH 专属能力仍留在 [`SftpClient`]。
#[async_trait]
pub trait RemoteFileClient: Send + Sync {
    async fn list_dir(&mut self, path: &str) -> Result<Vec<FileEntry>>;

    async fn stat(&mut self, path: &str) -> Result<Option<PathMetadata>>;

    async fn download_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()>;

    async fn upload_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()>;

    async fn delete(&mut self, path: &str, is_dir: bool) -> Result<()>;

    /// 递归删除目录及其所有内容，带进度回调
    async fn delete_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()>;

    async fn mkdir(&mut self, path: &str) -> Result<()>;

    async fn rename(&mut self, old_path: &str, new_path: &str) -> Result<()>;

    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()>;

    /// 读取远程文件内容，超过 max_bytes 时返回错误。
    async fn read_file(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>>;

    /// 写入文件内容（用于创建新文件或覆盖文件）
    async fn write_file(&mut self, path: &str, content: &[u8]) -> Result<()>;

    async fn list_dir_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<FileEntry>>;

    async fn download_dir_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()>;

    async fn upload_dir_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        conflict_policy: DirectoryConflictPolicy,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()>;

    async fn disconnect(&mut self) -> Result<()>;

    /// 获取路径的真实绝对路径
    async fn realpath(&mut self, path: &str) -> Result<String>;

    /// 连接当前是否允许复用。
    ///
    /// 传输被取消、连接失步或已中断后，协议状态未知，连接必须被
    /// 上层连接池丢弃而不是归还复用。默认 `true`（SFTP 等无状态
    /// 失效语义的客户端无需处理）；FTP 在置毒后返回 `false`。
    fn is_reusable(&self) -> bool {
        true
    }

    /// 覆盖已有目标时的发布能力。默认声明「暂存 + 原子 rename」：SFTP 与
    /// SCP 都在同目录写暂存文件后用一次 rename 发布，rename 失败时原目标
    /// 不受影响。无法保证这一点的后端（FTP 的 RNTO 语义由服务端决定）
    /// 必须覆盖为 [`TransferCapabilities::UNRELIABLE`]，上层据此在覆盖前
    /// 做二次确认，而不是悄悄退化成「先删后写」。
    fn transfer_capabilities(&self) -> TransferCapabilities {
        TransferCapabilities::ATOMIC
    }

    /// 调用方是否已显式确认覆盖已有目标。
    ///
    /// 默认无操作：能原子替换的后端不需要确认。不能原子替换的后端（FTP）
    /// 在未确认时拒绝覆盖已存在的目标，并在每次传输结束后清除确认，
    /// 避免一次确认被同一连接上后续无关的传输沿用。
    fn set_overwrite_confirmed(&mut self, _confirmed: bool) {}
}

/// SSH 专属的远程文件客户端：在 [`RemoteFileClient`] 之上增加基于
/// `SshConnectConfig` 的连接入口（host key 校验、跳板机、代理均在此路径内）。
#[async_trait]
pub trait SftpClient: RemoteFileClient {
    async fn connect(ssh_config: SshConnectConfig) -> Result<Self>
    where
        Self: Sized;
}

/// 跨模块共享的协议无关远程文件客户端句柄。
///
/// SFTP 视图、远程文件编辑器、图片预览等只依赖该别名，
/// 不再硬编码 `RusshSftpClient`。
pub type SharedRemoteFileClient = std::sync::Arc<tokio::sync::Mutex<Box<dyn RemoteFileClient>>>;

#[async_trait]
impl<T: RemoteFileClient + ?Sized + Send + Sync> RemoteFileClient for Box<T> {
    async fn list_dir(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        (**self).list_dir(path).await
    }
    async fn stat(&mut self, path: &str) -> Result<Option<PathMetadata>> {
        (**self).stat(path).await
    }
    async fn download_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        (**self)
            .download_with_progress(remote_path, local_path, cancelled, progress)
            .await
    }
    async fn upload_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        (**self)
            .upload_with_progress(local_path, remote_path, cancelled, progress)
            .await
    }
    async fn delete(&mut self, path: &str, is_dir: bool) -> Result<()> {
        (**self).delete(path, is_dir).await
    }
    async fn delete_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        (**self).delete_recursive(path, cancelled, progress).await
    }
    async fn mkdir(&mut self, path: &str) -> Result<()> {
        (**self).mkdir(path).await
    }
    async fn rename(&mut self, old_path: &str, new_path: &str) -> Result<()> {
        (**self).rename(old_path, new_path).await
    }
    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        (**self).chmod(path, mode).await
    }
    async fn read_file(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        (**self).read_file(path, max_bytes).await
    }
    async fn write_file(&mut self, path: &str, content: &[u8]) -> Result<()> {
        (**self).write_file(path, content).await
    }
    async fn list_dir_recursive(
        &mut self,
        path: &str,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Vec<FileEntry>> {
        (**self).list_dir_recursive(path, cancelled).await
    }
    async fn download_dir_with_progress(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        (**self)
            .download_dir_with_progress(remote_path, local_path, cancelled, progress)
            .await
    }
    async fn upload_dir_with_progress(
        &mut self,
        local_path: &str,
        remote_path: &str,
        conflict_policy: DirectoryConflictPolicy,
        cancelled: Arc<AtomicBool>,
        progress: ProgressCallback,
    ) -> Result<()> {
        (**self)
            .upload_dir_with_progress(
                local_path,
                remote_path,
                conflict_policy,
                cancelled,
                progress,
            )
            .await
    }
    async fn disconnect(&mut self) -> Result<()> {
        (**self).disconnect().await
    }
    async fn realpath(&mut self, path: &str) -> Result<String> {
        (**self).realpath(path).await
    }
    fn is_reusable(&self) -> bool {
        (**self).is_reusable()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FileEntry, is_valid_local_file_name, is_valid_remote_entry_name, validate_read_size,
    };
    use std::time::SystemTime;

    fn file_entry(user: Option<&str>, uid: Option<u32>) -> FileEntry {
        FileEntry {
            name: "file".to_string(),
            path: "/file".to_string(),
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            is_dir: false,
            is_symlink: false,
            is_symlink_to_dir: false,
            permissions: 0,
            uid,
            gid: None,
            user: user.map(str::to_string),
            group: None,
        }
    }

    #[test]
    fn validate_read_size_allows_files_within_limit() {
        assert!(validate_read_size(1024, 1024).is_ok());
        assert!(validate_read_size(512, 1024).is_ok());
    }

    #[test]
    fn validate_read_size_rejects_files_larger_than_limit() {
        let error = validate_read_size(1025, 1024).expect_err("应拒绝超限文件");
        assert!(error.to_string().contains("exceeds max readable size"));
    }

    #[test]
    fn remote_entry_name_validation_accepts_one_normal_component() {
        for name in ["notes.txt", "folder", "archive.tar.gz", "文件名.txt"] {
            assert!(
                is_valid_remote_entry_name(name),
                "{name:?} should be a safe single path component"
            );
        }
    }

    #[test]
    fn remote_entry_name_validation_rejects_path_traversal_and_separators() {
        for name in [
            "",
            ".",
            "..",
            "../outside.txt",
            "folder/../../outside.txt",
            "/tmp/outside.txt",
            "..\\outside.txt",
            "folder\\outside.txt",
            "nul\0byte",
        ] {
            assert!(
                !is_valid_remote_entry_name(name),
                "{name:?} must be rejected as a server-controlled path component"
            );
        }
    }

    #[test]
    fn remote_entry_name_validation_accepts_posix_names_with_colons() {
        // Linux 服务器上的 `c:`、`c:foo` 是合法文件名：远程列举绝不能
        // 因为客户端跑在 Windows 上就把它们判成非法。
        for name in ["c:", "c:foo", "a:b"] {
            assert!(
                is_valid_remote_entry_name(name),
                "{name:?} is a legal POSIX file name and must stay listable"
            );
        }
    }

    #[test]
    fn local_file_name_validation_accepts_ordinary_names() {
        for name in ["notes.txt", "folder", "archive.tar.gz", "文件名.txt"] {
            assert!(
                is_valid_local_file_name(name),
                "{name:?} must be safe to join onto a local directory"
            );
        }
    }

    #[test]
    fn local_file_name_validation_rejects_traversal() {
        for name in ["", ".", "..", "../outside.txt", "a/b", "..\\outside.txt"] {
            assert!(
                !is_valid_local_file_name(name),
                "{name:?} must not be joined onto a local directory"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn local_file_name_validation_rejects_windows_drive_prefixes() {
        // Windows 上 `join("c:")` 会解析成盘符相对路径，落盘前必须拒绝。
        for name in ["c:", "C:", "c:outside.txt", "C:outside.txt"] {
            assert!(
                is_valid_remote_entry_name(name),
                "{name:?} can still be listed as a remote entry"
            );
            assert!(
                !is_valid_local_file_name(name),
                "{name:?} must not be used as a local file name on Windows"
            );
        }
        assert!(!is_valid_local_file_name(r"\\server\share\outside.txt"));
    }

    #[cfg(not(windows))]
    #[test]
    fn local_file_name_validation_accepts_colons_outside_windows() {
        for name in ["c:", "c:foo", "a:b"] {
            assert!(
                is_valid_local_file_name(name),
                "{name:?} cannot escape the parent directory on this platform"
            );
        }
    }

    #[test]
    fn owner_display_prefers_server_user_name() {
        assert_eq!(
            Some("deploy".to_string()),
            file_entry(Some("deploy"), Some(1001)).owner_display()
        );
    }

    #[test]
    fn owner_display_falls_back_to_numeric_uid() {
        assert_eq!(
            Some("1001".to_string()),
            file_entry(None, Some(1001)).owner_display()
        );
        assert_eq!(None, file_entry(None, None).owner_display());
    }
}
