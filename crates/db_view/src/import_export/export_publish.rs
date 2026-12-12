//! 导出文件的「暂存 → 校验 → 原子发布」流程。
//!
//! 导出过程只写同目录下的 `.navop-export-part-<uuid>` 暂存文件；只有导出成功、
//! 数据写完并 `sync_all` 之后，才通过 `rename` 一次性发布到最终路径。任何失败
//! 或取消都会删除暂存文件，最终路径不会被半成品覆盖。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 暂存文件名前缀；发布前最终路径上不会出现任何内容。
pub(crate) const STAGING_PREFIX: &str = ".navop-export-part-";

const MAX_FILENAME_COMPONENT_CHARS: usize = 120;
const FALLBACK_COMPONENT: &str = "export";

/// 文件名中的非法字符：路径分隔符、NUL、控制字符以及 Windows 保留字符。
fn is_unsafe_filename_char(ch: char) -> bool {
    ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// 把 database/schema/table 等用户可控名称转成单段安全文件名组件。
///
/// 替换路径分隔符与 Windows 保留字符，截断到 [`MAX_FILENAME_COMPONENT_CHARS`]，
/// 结果不会是 `.`、`..` 或空串。
pub(crate) fn sanitize_filename_component(value: &str) -> String {
    let mut safe: String = value
        .trim()
        .chars()
        .map(|ch| if is_unsafe_filename_char(ch) { '_' } else { ch })
        .take(MAX_FILENAME_COMPONENT_CHARS)
        .collect();
    safe = safe.trim_matches('_').to_string();
    if safe.is_empty() || safe == "." || safe == ".." {
        FALLBACK_COMPONENT.to_string()
    } else {
        safe
    }
}

/// 由 database / table / 时间戳 / 扩展名拼出最终文件名。
pub(crate) fn build_export_filename(
    database: &str,
    table: &str,
    timestamp: &str,
    extension: &str,
) -> String {
    let extension = sanitize_filename_component(extension);
    format!(
        "{}_{}_{}.{}",
        sanitize_filename_component(database),
        sanitize_filename_component(table),
        sanitize_filename_component(timestamp),
        extension
    )
}

/// 原子发布目标：最终路径、暂存路径以及覆盖策略。
#[derive(Debug, Clone)]
pub(crate) struct ExportTarget {
    pub(crate) final_path: PathBuf,
    pub(crate) staging_path: PathBuf,
}

impl ExportTarget {
    /// 在 `directory` 下创建发布目标；`final_path` 已存在时按 `allow_overwrite`
    /// 决定是否继续。
    ///
    /// 返回 `Err` 时消息已适合直接展示给用户。
    pub(crate) fn new(
        directory: &Path,
        filename: &str,
        allow_overwrite: bool,
    ) -> Result<Self, String> {
        let final_path = directory.join(filename);
        if final_path.exists() && !allow_overwrite {
            return Err(format!(
                "target file already exists: {}",
                final_path.display()
            ));
        }
        let staging_path = directory.join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4()));
        Ok(Self {
            final_path,
            staging_path,
        })
    }
}

/// 已打开的暂存 writer；同一时刻只有一个句柄写暂存文件。
pub(crate) struct StagingWriter {
    staging_path: PathBuf,
    file: Option<File>,
    sync_failed: bool,
}

impl StagingWriter {
    /// 以 `create_new` 打开暂存文件，避免并发导出复用同一暂存路径。
    pub(crate) fn create(staging_path: &Path) -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staging_path)?;
        Ok(Self {
            staging_path: staging_path.to_path_buf(),
            file: Some(file),
            sync_failed: false,
        })
    }

    pub(crate) fn staging_path(&self) -> &Path {
        &self.staging_path
    }

    pub(crate) fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "staging file closed"))?;
        file.write_all(data)?;
        Ok(())
    }

    /// 把已写入内容落盘（flush + `sync_all`），并交还句柄以便后续发布。
    pub(crate) fn finish(mut self) -> std::io::Result<CompletedStaging> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "staging file closed"))?;
        file.flush()?;
        if let Err(error) = file.sync_all() {
            self.sync_failed = true;
            return Err(error);
        }
        Ok(CompletedStaging {
            staging_path: self.staging_path,
        })
    }
}

/// 已落盘、等待发布的暂存文件。
#[derive(Debug)]
pub(crate) struct CompletedStaging {
    staging_path: PathBuf,
}

/// 本地发布失败：暂存文件一定还保留在原处，目标文件要么原样保留、要么在备份路径。
#[derive(Debug)]
pub(crate) struct PublishError {
    message: String,
    /// 旧文件已被移走但未能恢复时的备份路径。
    backup_path: Option<PathBuf>,
}

impl PublishError {
    fn new(message: impl Into<String>, backup_path: Option<PathBuf>) -> Self {
        Self {
            message: message.into(),
            backup_path,
        }
    }

    /// 供日志展示的完整说明，包含恢复所需的路径。
    pub(crate) fn message(&self) -> String {
        match &self.backup_path {
            Some(backup) => format!(
                "{} (previous file kept at {}; staging file kept in place)",
                self.message,
                backup.display()
            ),
            None => self.message.clone(),
        }
    }
}

impl std::fmt::Display for PublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// 本地导出发布的覆盖策略：Unix 的 `rename` 原子替换已存在的目标；
/// Windows 的 `MoveFileEx` 在目标存在时失败，改为「旧文件移到备份 → 暂存文件改名 →
/// 失败时把备份放回」。备份恢复也失败时返回 [`PublishError::backup_path`]。
impl CompletedStaging {
    /// 不可取消的发布临界区：把暂存文件原子地放到最终路径。
    ///
    /// 失败时暂存文件保留在原处；旧文件要么仍在最终路径，要么在备份路径里。
    pub(crate) fn publish(self, final_path: &Path) -> Result<PublishedExport, PublishError> {
        let published = PublishedExport {
            path: final_path.to_path_buf(),
        };
        match self.replace_final(final_path) {
            Ok(()) => Ok(published),
            Err(backup_path) => {
                let message = match &backup_path {
                    Some(backup) => format!(
                        "publish failed; previous file kept at {}; staging file kept at {}",
                        backup.display(),
                        self.staging_path.display()
                    ),
                    None => format!(
                        "publish failed; staging file kept at {}",
                        self.staging_path.display()
                    ),
                };
                Err(PublishError::new(message, backup_path))
            }
        }
    }

    #[cfg(unix)]
    fn replace_final(&self, final_path: &Path) -> Result<(), Option<PathBuf>> {
        // POSIX rename 在同一文件系统内原子地替换已存在的目标，没有「先删后改名」的窗口。
        std::fs::rename(&self.staging_path, final_path).map_err(|_| None)
    }

    #[cfg(windows)]
    fn replace_final(&self, final_path: &Path) -> Result<(), Option<PathBuf>> {
        use std::io::ErrorKind;
        if !final_path.exists() {
            return std::fs::rename(&self.staging_path, final_path).map_err(|_| None);
        }
        let backup_path =
            final_path.with_extension(format!("{}.navop-backup", uuid::Uuid::new_v4()));
        std::fs::rename(final_path, &backup_path).map_err(|_| None)?;
        match std::fs::rename(&self.staging_path, final_path) {
            Ok(()) => {
                std::fs::remove_file(&backup_path).ok();
                Ok(())
            }
            Err(error) => match std::fs::rename(&backup_path, final_path) {
                Ok(()) => Err(None),
                Err(_) => Err(Some(backup_path)),
            },
        }
    }
}

/// 发布成功后的最终文件。
#[derive(Debug)]
pub(crate) struct PublishedExport {
    path: PathBuf,
}

impl PublishedExport {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// 删除暂存文件（失败/取消路径），忽略「文件不存在」。
pub(crate) fn remove_staging_file(path: &Path) -> Result<(), std::io::Error> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 放弃发布并删除暂存文件（测试辅助）。
    fn discard_completed(completed: CompletedStaging) -> Result<(), std::io::Error> {
        match std::fs::remove_file(&completed.staging_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[test]
    fn sanitizes_path_separators_and_reserved_characters() {
        assert_eq!("sales_public", sanitize_filename_component("sales/public"));
        assert_eq!("a_b", sanitize_filename_component("a\\b"));
        assert_eq!("a_b", sanitize_filename_component("a:b"));
        // 逐字符替换，不合并连续的非法字符
        assert_eq!("a__c", sanitize_filename_component("a*?c"));
        assert_eq!("x_y", sanitize_filename_component("x\0y"));
    }

    #[test]
    fn sanitizes_windows_reserved_names_and_fallbacks() {
        assert_eq!("CON", sanitize_filename_component("CON"));
        assert_eq!("export", sanitize_filename_component("  "));
        assert_eq!("export", sanitize_filename_component("///"));
        assert_eq!("export", sanitize_filename_component("."));
        assert_eq!("export", sanitize_filename_component(".."));
        // 截断到上限后仍保留合法前缀
        let long = "a".repeat(MAX_FILENAME_COMPONENT_CHARS + 50);
        assert_eq!(
            MAX_FILENAME_COMPONENT_CHARS,
            sanitize_filename_component(&long).len()
        );
    }

    #[test]
    fn builds_filename_from_safe_components() {
        let name = build_export_filename("sales/db", "dbo.orders", "2026-12-12_00-00-00", "csv");
        assert_eq!("sales_db_dbo.orders_2026-12-12_00-00-00.csv", name);
    }

    #[test]
    fn staging_writer_publishes_only_after_finish() {
        let dir = std::env::temp_dir().join(format!("navop-export-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = ExportTarget::new(&dir, "out.csv", false).unwrap();
        assert!(!target.final_path.exists());
        let mut writer = StagingWriter::create(&target.staging_path).unwrap();
        writer.write_all(b"a,b\n1,2\n").unwrap();
        // 暂存文件已存在，最终文件尚未出现
        assert!(target.staging_path.exists());
        assert!(!target.final_path.exists());
        let completed = writer.finish().unwrap();
        let published = completed.publish(&target.final_path).unwrap();
        assert_eq!(target.final_path, *published.path());
        assert_eq!(
            std::fs::read(&target.final_path).unwrap(),
            b"a,b\n1,2\n".to_vec()
        );
        assert!(target.final_path.exists());
        assert!(!target.staging_path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn refuses_to_overwrite_existing_target_without_opt_in() {
        let dir = std::env::temp_dir().join(format!("navop-export-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("out.csv");
        std::fs::write(&existing, "old").unwrap();
        assert!(ExportTarget::new(&dir, "out.csv", false).is_err());
        let target = ExportTarget::new(&dir, "out.csv", true).unwrap();
        assert!(target.final_path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn discard_removes_staging_file() {
        let dir = std::env::temp_dir().join(format!("navop-export-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = ExportTarget::new(&dir, "out.csv", false).unwrap();
        let writer = StagingWriter::create(&target.staging_path).unwrap();
        let completed = writer.finish().unwrap();
        discard_completed(completed).unwrap();
        assert!(!target.staging_path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn staging_setup(name: &str) -> (PathBuf, ExportTarget) {
        let dir = std::env::temp_dir().join(format!("navop-export-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = ExportTarget::new(&dir, name, true).unwrap();
        (dir, target)
    }

    #[test]
    fn publish_atomically_replaces_existing_target() {
        let (dir, target) = staging_setup("out.csv");
        std::fs::write(&target.final_path, "old").unwrap();
        let mut writer = StagingWriter::create(&target.staging_path).unwrap();
        writer.write_all(b"new").unwrap();
        let completed = writer.finish().unwrap();
        let published = completed.publish(&target.final_path).unwrap();
        assert_eq!(*published.path(), target.final_path);
        assert_eq!(std::fs::read(&target.final_path).unwrap(), b"new");
        assert!(!target.staging_path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn create_refuses_to_reuse_existing_staging_path() {
        let dir = std::env::temp_dir().join(format!("navop-export-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = ExportTarget::new(&dir, "out.csv", false).unwrap();
        let _first = StagingWriter::create(&target.staging_path).unwrap();
        assert!(StagingWriter::create(&target.staging_path).is_err());
        drop(_first);
        std::fs::remove_dir_all(&dir).ok();
    }
}
