use crate::note_crypto::{
    NoteKeySource, read_note_unlocked, with_read_access, write_note_unlocked,
};
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub size: u64,
    pub modified_at: Option<SystemTime>,
    pub content_hash: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MarkdownSnapshot {
    pub source: String,
    pub fingerprint: FileFingerprint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MarkdownSaveOutcome {
    Saved(FileFingerprint),
    Conflict(MarkdownSnapshot),
}

#[derive(Debug, Clone)]
pub(crate) struct MarkdownFileStore {
    state: Arc<Mutex<MarkdownStoreState>>,
}

#[derive(Debug)]
struct MarkdownStoreState {
    path: PathBuf,
    fingerprint: Option<FileFingerprint>,
    key_source: NoteKeySource,
}

impl MarkdownFileStore {
    pub(crate) fn path(&self) -> Result<PathBuf> {
        Ok(self.state()?.path.clone())
    }

    pub(crate) fn new(path: PathBuf) -> Self {
        Self::with_key_source(path, NoteKeySource::Plaintext)
    }

    pub(crate) fn managed(path: PathBuf, key_source: NoteKeySource) -> Self {
        Self::with_key_source(path, key_source)
    }

    pub(crate) fn standalone(path: PathBuf) -> Result<Self> {
        let storage = crate::NotesStorage::configured_storage_for_path(&path)?;
        Ok(Self::standalone_with_storage(path, storage.as_ref()))
    }

    pub(crate) fn standalone_with_storage(
        path: PathBuf,
        storage: Option<&crate::NotesStorage>,
    ) -> Self {
        match storage {
            Some(storage) => storage.markdown_file_store(path),
            None => Self::new(path),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_encrypted_for_tests(path: PathBuf, key: &str) -> Self {
        Self::with_key_source(path, NoteKeySource::TestKey(key.to_owned()))
    }

    fn with_key_source(path: PathBuf, key_source: NoteKeySource) -> Self {
        Self {
            state: Arc::new(Mutex::new(MarkdownStoreState {
                path,
                fingerprint: None,
                key_source,
            })),
        }
    }

    pub(crate) fn set_path(&self, path: PathBuf) -> Result<()> {
        self.state()?.path = path;
        Ok(())
    }

    pub(crate) fn load(&self) -> Result<MarkdownSnapshot> {
        with_read_access(|| {
            let mut state = self.state()?;
            let snapshot = read_snapshot(&state)?;
            state.fingerprint = Some(snapshot.fingerprint.clone());
            Ok(snapshot)
        })
    }

    /// Load a watcher event only when the on-disk content differs from the
    /// content already observed or written by this store.  Filesystems may
    /// report a new modification time for a byte-identical rewrite; that is
    /// not an external Markdown edit and must not create a conflict.
    ///
    /// A local save can finish after the editor has already produced a newer
    /// dirty revision. Its watcher event must not be mistaken for an external
    /// edit merely because the current editor source is newer than the bytes
    /// that were just written.
    pub(crate) fn load_external_change(&self) -> Result<Option<MarkdownSnapshot>> {
        with_read_access(|| {
            let mut state = self.state()?;
            let snapshot = read_snapshot(&state)?;
            if state
                .fingerprint
                .as_ref()
                .is_some_and(|known| known.content_hash == snapshot.fingerprint.content_hash)
            {
                state.fingerprint = Some(snapshot.fingerprint);
                return Ok(None);
            }
            state.fingerprint = Some(snapshot.fingerprint.clone());
            Ok(Some(snapshot))
        })
    }

    pub(crate) fn save(&self, source: &str) -> Result<MarkdownSaveOutcome> {
        with_read_access(|| {
            let mut state = self.state()?;
            if let Some(expected) = state.fingerprint.as_ref() {
                let disk = read_snapshot(&state)?;
                let content_changed = disk.fingerprint.content_hash != expected.content_hash;
                let unmanaged_metadata_changed =
                    !state.key_source.is_managed() && disk.fingerprint != *expected;
                if content_changed || unmanaged_metadata_changed {
                    return Ok(MarkdownSaveOutcome::Conflict(disk));
                }
            }
            write_note_unlocked(&state.path, source, &state.key_source)?;
            let fingerprint = snapshot(&state.path, source.to_owned())?.fingerprint;
            state.fingerprint = Some(fingerprint.clone());
            Ok(MarkdownSaveOutcome::Saved(fingerprint))
        })
    }

    /// Overwrite the file on disk regardless of external changes.
    ///
    /// Used when the user explicitly chooses to keep their local changes
    /// after an external-modification conflict.
    pub(crate) fn force_save(&self, source: &str) -> Result<FileFingerprint> {
        with_read_access(|| {
            let mut state = self.state()?;
            write_note_unlocked(&state.path, source, &state.key_source)?;
            let fingerprint = snapshot(&state.path, source.to_owned())?.fingerprint;
            state.fingerprint = Some(fingerprint.clone());
            Ok(fingerprint)
        })
    }

    #[cfg(test)]
    fn set_key_source_for_tests(&self, key: &str) {
        self.state().expect("store state").key_source = NoteKeySource::TestKey(key.to_owned());
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, MarkdownStoreState>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("Markdown store lock is poisoned"))
    }
}

fn read_snapshot(state: &MarkdownStoreState) -> Result<MarkdownSnapshot> {
    let source = read_note_unlocked(&state.path, &state.key_source)?;
    snapshot(&state.path, source)
}

fn snapshot(path: &Path, source: String) -> Result<MarkdownSnapshot> {
    let metadata = fs::metadata(path)?;
    let content_hash: [u8; 32] = Sha256::digest(source.as_bytes()).into();
    Ok(MarkdownSnapshot {
        source,
        fingerprint: FileFingerprint {
            size: metadata.len(),
            modified_at: metadata.modified().ok(),
            content_hash,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_external_changes_before_overwrite() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("note.md");
        fs::write(&path, "first")?;
        let store = MarkdownFileStore::new(path.clone());
        store.load()?;
        fs::write(&path, "external")?;

        let outcome = store.save("local")?;
        assert!(matches!(outcome, MarkdownSaveOutcome::Conflict(_)));
        assert_eq!("external", fs::read_to_string(path)?);
        Ok(())
    }

    #[test]
    fn force_save_overwrites_external_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("note.md");
        fs::write(&path, "first")?;
        let store = MarkdownFileStore::new(path.clone());
        store.load()?;
        fs::write(&path, "external")?;

        store.force_save("local")?;
        assert_eq!("local", fs::read_to_string(&path)?);
        // Subsequent normal saves see a clean fingerprint again.
        let outcome = store.save("second")?;
        assert!(matches!(outcome, MarkdownSaveOutcome::Saved(_)));
        assert_eq!("second", fs::read_to_string(path)?);
        Ok(())
    }

    #[test]
    fn ignores_metadata_only_changes_when_disk_bytes_are_unchanged() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("same-bytes.md");
        fs::write(&path, "```rust\nfn main() {}\n```")?;
        let store = MarkdownFileStore::new(path);
        store.load()?;

        // Force the remembered metadata to differ while keeping the observed
        // content hash. This deterministically models a watcher event caused by
        // touching or byte-identically rewriting the file.
        {
            let mut state = store.state()?;
            state
                .fingerprint
                .as_mut()
                .expect("load should establish a fingerprint")
                .modified_at = Some(SystemTime::UNIX_EPOCH);
        }

        assert!(
            store.load_external_change()?.is_none(),
            "metadata-only watcher events must not become Markdown conflicts"
        );
        Ok(())
    }

    #[test]
    fn same_plaintext_rekey_is_not_an_external_edit_conflict() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("note.md");
        fs::write(&path, "secret")?;
        let store = MarkdownFileStore::new_encrypted_for_tests(path.clone(), "old");
        store.load()?;
        store.state()?.fingerprint.as_mut().unwrap().modified_at = Some(SystemTime::UNIX_EPOCH);
        crate::note_rotation::reencrypt_notes(temp.path(), "old", "new")?;
        store.set_key_source_for_tests("new");

        let outcome = store.save("secret")?;
        assert!(matches!(outcome, MarkdownSaveOutcome::Saved(_)));
        Ok(())
    }

    #[test]
    fn follows_internal_rename() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let old = temp.path().join("old.md");
        let new = temp.path().join("new.md");
        fs::write(&old, "old")?;
        let store = MarkdownFileStore::new(old);
        fs::write(&new, "new")?;
        store.set_path(new)?;
        assert_eq!("new", store.load()?.source);
        Ok(())
    }
}
