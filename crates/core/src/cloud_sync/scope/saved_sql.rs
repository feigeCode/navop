//! 已保存 SQL 的稳定身份索引与同步安全读写。
//!
//! 同步身份不能使用相对路径：重命名会让同一篇文档分裂。枚举除 UUID 外还记录
//! 正文哈希；旧路径消失且新路径内容一致时继承原 id，从而识别应用外重命名。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::personal::saved_sql_root;
use crate::cloud_sync::service::CloudSyncService;
use crate::storage::get_config_dir;

const INDEX_FILE: &str = "saved-sql-index.json";
const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DocumentRecord {
    path: String,
    content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedSqlIndex {
    #[serde(default = "schema_version")]
    schema_version: u32,
    #[serde(default)]
    documents: BTreeMap<String, DocumentRecord>,
}

fn schema_version() -> u32 {
    SCHEMA_VERSION
}

impl Default for SavedSqlIndex {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            documents: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSqlDocument {
    pub document_id: String,
    pub relative_path: String,
    pub modified_at: i64,
    pub content: String,
}

fn index_path() -> Result<PathBuf> {
    Ok(get_config_dir()?.join(INDEX_FILE))
}

fn load_index(path: &Path) -> Result<SavedSqlIndex> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(SavedSqlIndex::default()),
        Err(error) => Err(error).with_context(|| format!("读取 SQL 索引失败: {}", path.display())),
    }
}

fn save_index(path: &Path, index: &SavedSqlIndex) -> Result<()> {
    let parent = path.parent().context("SQL 索引缺少父目录")?;
    std::fs::create_dir_all(parent)?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_string_pretty(index)?)?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn content_hash(content: &str) -> String {
    CloudSyncService::calculate_blob_checksum(content)
}

fn validate_sync_relative_path(relative: &str) -> Result<PathBuf> {
    if relative.is_empty() {
        bail!("空路径");
    }
    let path = Path::new(relative);
    if path.is_absolute() {
        bail!("绝对路径不允许: {relative}");
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(value) => {
                if value.to_str().is_none_or(str::is_empty) {
                    bail!("非法路径段: {relative}");
                }
                clean.push(value);
            }
            std::path::Component::CurDir if clean.as_os_str().is_empty() => {}
            _ => bail!("路径越界: {relative}"),
        }
    }
    if clean.as_os_str().is_empty() || clean.extension().and_then(|e| e.to_str()) != Some("sql") {
        bail!("仅允许非空 .sql 路径: {relative}");
    }
    Ok(clean)
}

/// 校验已存在的每一级路径都不是 symlink，并确认已存在祖先仍在根目录内。
fn contained_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    let canonical_root = root.canonicalize()?;
    let target = root.join(relative);
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    bail!("SQL 同步路径不允许 symlink: {}", current.display());
                }
                let canonical = current.canonicalize()?;
                if !canonical.starts_with(&canonical_root) {
                    bail!("SQL 同步路径越界: {}", current.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(target)
}

pub fn saved_sql_documents() -> Result<Vec<SavedSqlDocument>> {
    let root = saved_sql_root().context("已保存 SQL 根目录不可用")?;
    saved_sql_documents_at(&root, &index_path()?)
}

fn saved_sql_documents_at(root: &Path, index_path: &Path) -> Result<Vec<SavedSqlDocument>> {
    let files = collect_sql_files(root)?;
    let mut index = load_index(index_path)?;
    let mut changed = false;
    let existing_paths = files
        .iter()
        .map(|(relative, _, _)| relative.as_str())
        .collect::<HashSet<_>>();
    let mut id_by_path = BTreeMap::new();
    for (id, record) in &index.documents {
        if id_by_path.insert(record.path.clone(), id.clone()).is_some() {
            bail!("SQL 索引中多个文档占用了同一路径: {}", record.path);
        }
    }
    let mut orphaned = index
        .documents
        .iter()
        .filter(|(_, record)| !existing_paths.contains(record.path.as_str()))
        .map(|(id, record)| (id.clone(), record.content_hash.clone()))
        .collect::<Vec<_>>();

    let mut documents = Vec::new();
    for (relative, content, modified_at) in &files {
        let hash = content_hash(content);
        let id = match id_by_path.get(relative) {
            Some(id) => id.clone(),
            None => match orphaned
                .iter()
                .position(|(_, candidate)| candidate == &hash)
            {
                Some(position) => orphaned.remove(position).0,
                None => uuid::Uuid::new_v4().to_string(),
            },
        };
        let needs_update = index.documents.get(&id).is_none_or(|record| {
            record.path.as_str() != relative.as_str() || record.content_hash != hash
        });
        if needs_update {
            index.documents.insert(
                id.clone(),
                DocumentRecord {
                    path: relative.clone(),
                    content_hash: hash,
                },
            );
            changed = true;
        }
        documents.push(SavedSqlDocument {
            document_id: id,
            relative_path: relative.clone(),
            modified_at: *modified_at,
            content: content.clone(),
        });
    }

    let before = index.documents.len();
    index
        .documents
        .retain(|_, record| existing_paths.contains(record.path.as_str()));
    changed |= before != index.documents.len();
    if changed {
        save_index(index_path, &index)?;
    }
    documents.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(documents)
}

pub fn write_saved_sql_document(document: &SavedSqlDocument) -> Result<()> {
    let root = saved_sql_root().context("已保存 SQL 根目录不可用")?;
    write_saved_sql_document_at(&root, &index_path()?, document)
}

fn write_saved_sql_document_at(
    root: &Path,
    index_path: &Path,
    document: &SavedSqlDocument,
) -> Result<()> {
    uuid::Uuid::parse_str(&document.document_id)
        .context("已保存 SQL 的 document_id 必须是合法 UUID")?;
    let id = document.document_id.clone();
    let relative = validate_sync_relative_path(&document.relative_path)?;
    std::fs::create_dir_all(root)?;
    let target = contained_path(root, &relative)?;
    let mut index = load_index(index_path)?;

    if let Some((other_id, _)) = index.documents.iter().find(|(other_id, record)| {
        other_id.as_str() != id && record.path == relative.to_string_lossy()
    }) {
        bail!("目标路径已由另一篇 SQL 占用: {other_id}");
    }
    if target.exists()
        && !index
            .documents
            .get(&id)
            .is_some_and(|record| Path::new(&record.path) == relative)
    {
        bail!("拒绝覆盖未登记到当前文档的 SQL 文件: {}", target.display());
    }

    let previous = index.documents.get(&id).cloned();
    let source = previous
        .as_ref()
        .filter(|record| Path::new(&record.path) != relative)
        .map(|record| validate_sync_relative_path(&record.path).map(|path| (record, path)))
        .transpose()?;
    let source = source
        .map(|(_, path)| contained_path(root, &path))
        .transpose()?;
    let renaming = source.as_ref().is_some_and(|source| source.is_file());
    if renaming && target.exists() {
        bail!("重命名目标已存在，拒绝覆盖: {}", target.display());
    }
    let original_source = source
        .as_ref()
        .filter(|path| path.is_file())
        .map(std::fs::read)
        .transpose()?;
    let original_target = target
        .exists()
        .then(|| std::fs::read(&target))
        .transpose()?;

    if let Some(source) = source.as_ref().filter(|_| renaming) {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        contained_path(root, &relative)?;
        std::fs::rename(source, &target)?;
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Err(error) = std::fs::write(&target, document.content.as_bytes()) {
        if renaming {
            let _ = std::fs::rename(&target, source.as_ref().expect("renaming source"));
            if let (Some(path), Some(bytes)) = (source.as_ref(), original_source.as_ref()) {
                let _ = std::fs::write(path, bytes);
            }
        }
        return Err(error.into());
    }

    index.documents.insert(
        id,
        DocumentRecord {
            path: relative.to_string_lossy().replace('\\', "/"),
            content_hash: content_hash(&document.content),
        },
    );
    if let Err(error) = save_index(index_path, &index) {
        if renaming {
            let _ = std::fs::rename(&target, source.as_ref().expect("renaming source"));
            if let (Some(path), Some(bytes)) = (source.as_ref(), original_source.as_ref()) {
                let _ = std::fs::write(path, bytes);
            }
        } else if let Some(bytes) = original_target {
            let _ = std::fs::write(&target, bytes);
        } else {
            let _ = std::fs::remove_file(&target);
        }
        return Err(error);
    }
    Ok(())
}

pub fn delete_saved_sql_document(document_id: &str) -> Result<bool> {
    let root = saved_sql_root().context("已保存 SQL 根目录不可用")?;
    delete_saved_sql_document_at(&root, &index_path()?, document_id)
}

fn delete_saved_sql_document_at(root: &Path, index_path: &Path, id: &str) -> Result<bool> {
    let mut index = load_index(index_path)?;
    let Some(record) = index.documents.get(id).cloned() else {
        return Ok(false);
    };
    let relative = validate_sync_relative_path(&record.path)?;
    let absolute = contained_path(root, &relative)?;
    let backup = absolute
        .is_file()
        .then(|| std::fs::read(&absolute))
        .transpose()?;
    if absolute.is_file() {
        std::fs::remove_file(&absolute)?;
    }
    index.documents.remove(id);
    if let Err(error) = save_index(index_path, &index) {
        if let Some(bytes) = backup {
            let _ = std::fs::write(&absolute, bytes);
        }
        return Err(error);
    }
    Ok(true)
}

pub fn saved_sql_file_stamps() -> Result<Vec<(String, i64)>> {
    let root = saved_sql_root().context("已保存 SQL 根目录不可用")?;
    collect_sql_paths(&root)?
        .into_iter()
        .map(|(relative, path)| Ok((relative, modified_seconds(&path)?)))
        .collect()
}

fn collect_sql_files(root: &Path) -> Result<Vec<(String, String, i64)>> {
    collect_sql_paths(root)?
        .into_iter()
        .map(|(relative, path)| {
            let content = std::fs::read_to_string(&path)
                .with_context(|| format!("读取 SQL 失败: {}", path.display()))?;
            Ok((relative, content, modified_seconds(&path)?))
        })
        .collect()
}

fn collect_sql_paths(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let canonical_root = root.canonicalize().context("SQL 根目录不可读")?;
    let mut results = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !dir.canonicalize()?.starts_with(&canonical_root) {
            bail!("SQL 枚举目录越界: {}", dir.display());
        }
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                bail!("SQL 枚举遇到 symlink: {}", path.display());
            }
            if metadata.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("sql") {
                continue;
            }
            let relative = path.strip_prefix(root)?;
            results.push((relative.to_string_lossy().replace('\\', "/"), path));
        }
    }
    results.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(results)
}

fn modified_seconds(path: &Path) -> Result<i64> {
    let modified = std::fs::metadata(path)?.modified()?;
    Ok(modified.duration_since(UNIX_EPOCH)?.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_hash_is_stable_and_content_sensitive() {
        assert_eq!(content_hash("SELECT 1"), content_hash("SELECT 1"));
        assert_ne!(content_hash("SELECT 1"), content_hash("SELECT 2"));
    }

    #[test]
    fn unavailable_sql_root_is_an_error_not_an_empty_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("missing-queries");
        assert!(saved_sql_documents_at(&missing, &temp.path().join("index.json")).is_err());
    }

    #[test]
    fn invalid_document_id_is_rejected_without_creating_a_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let result = write_saved_sql_document_at(
            temp.path(),
            &temp.path().join("index.json"),
            &SavedSqlDocument {
                document_id: "not-a-uuid".into(),
                relative_path: "bad.sql".into(),
                modified_at: 0,
                content: "select 1".into(),
            },
        );
        assert!(result.is_err());
        assert!(!temp.path().join("bad.sql").exists());
    }

    #[test]
    fn rename_over_existing_document_is_rejected_without_data_loss() {
        let temp = tempfile::tempdir().expect("tempdir");
        let index = temp.path().join("index.json");
        let first = uuid::Uuid::new_v4().to_string();
        let second = uuid::Uuid::new_v4().to_string();
        for (id, path, content) in [
            (&first, "first.sql", "select 1"),
            (&second, "second.sql", "select 2"),
        ] {
            write_saved_sql_document_at(
                temp.path(),
                &index,
                &SavedSqlDocument {
                    document_id: id.clone(),
                    relative_path: path.into(),
                    modified_at: 0,
                    content: content.into(),
                },
            )
            .expect("seed document");
        }
        let result = write_saved_sql_document_at(
            temp.path(),
            &index,
            &SavedSqlDocument {
                document_id: first,
                relative_path: "second.sql".into(),
                modified_at: 0,
                content: "changed".into(),
            },
        );
        assert!(result.is_err());
        assert_eq!(
            "select 1",
            std::fs::read_to_string(temp.path().join("first.sql")).unwrap()
        );
        assert_eq!(
            "select 2",
            std::fs::read_to_string(temp.path().join("second.sql")).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn sql_enumeration_rejects_symlink_escape() {
        let temp = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret.sql"), "select secret").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.sql"),
            temp.path().join("linked.sql"),
        )
        .unwrap();
        assert!(collect_sql_files(temp.path()).is_err());
    }
}
