use crate::note_crypto::{decode_with_key, encode_with_key, is_encrypted_note, with_write_access};
use crate::storage_support::{
    collect_sync_documents, read_optional_json, write_json_atomic, write_text_atomic,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const ROTATION_JOURNAL_FILE: &str = ".notes-rotation.json";
const ROTATION_JOURNAL_VERSION: u32 = 1;
const ROTATION_CHECK_PAYLOAD: &str = "navop-notes-rotation-check";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesRotationResult {
    pub notes: usize,
    pub pending: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct RotationJournal {
    version: u32,
    previous_master_key: String,
    previous_key_check: String,
    #[serde(default = "default_encrypt_plaintext")]
    encrypt_plaintext: bool,
    #[serde(default)]
    decrypt: bool,
    /// 开关迁移只有设置也持久化为相同值时才允许恢复；主密钥轮换为 None。
    #[serde(default)]
    setting_change: Option<bool>,
}

fn default_encrypt_plaintext() -> bool {
    true
}

struct NoteRewrite {
    path: PathBuf,
    original: String,
    replacement: String,
}

#[cfg(test)]
pub(crate) fn reencrypt_notes(root: &Path, old_key: &str, new_key: &str) -> Result<usize> {
    reencrypt_notes_with_policy(root, old_key, new_key, true)
}

pub(crate) fn reencrypt_notes_with_policy(
    root: &Path,
    old_key: &str,
    new_key: &str,
    encrypt_plaintext: bool,
) -> Result<usize> {
    with_write_access(|| reencrypt_notes_unlocked(root, old_key, new_key, encrypt_plaintext))
}

#[cfg(test)]
pub(crate) fn decrypt_notes(root: &Path, key: Option<&str>) -> Result<usize> {
    with_write_access(|| decrypt_notes_unlocked(root, key))
}

fn decrypt_notes_unlocked(root: &Path, key: Option<&str>) -> Result<usize> {
    let rewrites = stage_decrypted_rewrites(root, key)?;
    apply_rewrites(&rewrites)
}

fn stage_decrypted_rewrites(root: &Path, key: Option<&str>) -> Result<Vec<NoteRewrite>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut rewrites = Vec::new();
    for relative in collect_sync_documents(root)?.keys() {
        let path = root.join(relative);
        let original = fs::read_to_string(&path)?;
        if !is_encrypted_note(&original) {
            continue;
        }
        let replacement = decode_with_key(&original, key)
            .with_context(|| format!("decrypt notes document {}", path.display()))?;
        rewrites.push(NoteRewrite {
            path,
            original,
            replacement,
        });
    }
    Ok(rewrites)
}

pub(crate) fn disable_notes_encryption(
    root: &Path,
    files_root: &Path,
    current_key: &str,
    persist: impl FnOnce() -> Result<(), String>,
) -> Result<NotesRotationResult, String> {
    with_write_access(|| {
        resume_notes_rotation_unlocked(
            root,
            files_root,
            current_key,
            one_core::settings::notes_local_encryption_enabled(),
        )?;
        let rewrites = stage_decrypted_rewrites(files_root, Some(current_key))?;
        write_decryption_journal(root, current_key)?;
        if let Err(error) = persist() {
            let cleanup = remove_journal(root);
            return Err(anyhow::anyhow!(match cleanup {
                Ok(()) => error,
                Err(cleanup) =>
                    format!("{error}; notes migration journal cleanup failed: {cleanup}"),
            }));
        }
        let result = match apply_rewrites(&rewrites) {
            Ok(notes) => NotesRotationResult {
                notes,
                pending: remove_journal(root).err().map(|error| error.to_string()),
            },
            Err(error) => NotesRotationResult {
                notes: 0,
                pending: Some(format!("{error:#}")),
            },
        };
        Ok(result)
    })
    .map_err(|error| format!("{error:#}"))
}

pub(crate) fn preserve_notes_for_reset(
    root: &Path,
    files_root: &Path,
    current_key: Option<&str>,
    reset: impl FnOnce() -> Result<(), String>,
) -> Result<usize, String> {
    with_write_access(|| {
        if let Some(key) = current_key {
            resume_notes_rotation_unlocked(
                root,
                files_root,
                key,
                one_core::settings::notes_local_encryption_enabled(),
            )?;
        }
        let notes = decrypt_notes_unlocked(files_root, current_key)?;
        reset().map_err(|error| anyhow::anyhow!(error))?;
        Ok(notes)
    })
    .map_err(|error| format!("{error:#}"))
}

pub(crate) fn rotate_notes(
    root: &Path,
    files_root: &Path,
    old_key: &str,
    new_key: &str,
    encrypt_plaintext: bool,
    setting_change: Option<bool>,
    switch: impl FnOnce() -> Result<(), String>,
) -> Result<NotesRotationResult, String> {
    with_write_access(|| {
        resume_notes_rotation_unlocked(
            root,
            files_root,
            old_key,
            one_core::settings::notes_local_encryption_enabled(),
        )?;
        let rewrites = stage_rewrites(files_root, old_key, new_key, encrypt_plaintext)?;
        write_journal(root, old_key, new_key, encrypt_plaintext, setting_change)?;
        if let Err(error) = switch() {
            let cleanup = remove_journal(root);
            return Err(anyhow::anyhow!(match cleanup {
                Ok(()) => error,
                Err(cleanup) =>
                    format!("{error}; notes rotation journal cleanup failed: {cleanup}"),
            }));
        }
        let result = match apply_rewrites(&rewrites) {
            Ok(notes) => NotesRotationResult {
                notes,
                pending: remove_journal(root).err().map(|error| error.to_string()),
            },
            Err(error) => NotesRotationResult {
                notes: 0,
                pending: Some(format!("{error:#}")),
            },
        };
        Ok(result)
    })
    .map_err(|error| format!("{error:#}"))
}

pub(crate) fn resume_notes_rotation(
    root: &Path,
    files_root: &Path,
    current_key: &str,
) -> Result<Option<usize>, String> {
    with_write_access(|| {
        resume_notes_rotation_unlocked(
            root,
            files_root,
            current_key,
            one_core::settings::notes_local_encryption_enabled(),
        )
    })
    .map_err(|error| format!("{error:#}"))
}

fn resume_notes_rotation_unlocked(
    root: &Path,
    files_root: &Path,
    current_key: &str,
    encryption_enabled: bool,
) -> Result<Option<usize>> {
    let Some(journal) = read_optional_json::<RotationJournal>(&journal_path(root))? else {
        return Ok(None);
    };
    if journal.version != ROTATION_JOURNAL_VERSION {
        bail!(
            "unsupported notes rotation journal version: {}",
            journal.version
        );
    }
    if journal
        .setting_change
        .is_some_and(|target| target != encryption_enabled)
    {
        remove_journal(root)?;
        return Ok(Some(0));
    }
    let previous = match decode_with_key(&journal.previous_master_key, Some(current_key)) {
        Ok(previous) => previous,
        Err(error) => {
            if decode_with_key(&journal.previous_key_check, Some(current_key)).is_ok() {
                remove_journal(root)?;
                return Ok(Some(0));
            }
            return Err(error);
        }
    };
    let notes = if journal.decrypt {
        let rewrites = stage_decrypted_rewrites(files_root, Some(&previous))?;
        apply_rewrites(&rewrites)?
    } else {
        reencrypt_notes_unlocked(
            files_root,
            &previous,
            current_key,
            journal.encrypt_plaintext,
        )?
    };
    remove_journal(root)?;
    Ok(Some(notes))
}

fn write_journal(
    root: &Path,
    old_key: &str,
    new_key: &str,
    encrypt_plaintext: bool,
    setting_change: Option<bool>,
) -> Result<()> {
    let journal = RotationJournal {
        version: ROTATION_JOURNAL_VERSION,
        previous_master_key: encode_with_key(old_key, new_key)?,
        previous_key_check: encode_with_key(ROTATION_CHECK_PAYLOAD, old_key)?,
        encrypt_plaintext,
        decrypt: false,
        setting_change,
    };
    write_json_atomic(&journal_path(root), &journal)
}

fn write_decryption_journal(root: &Path, current_key: &str) -> Result<()> {
    let journal = RotationJournal {
        version: ROTATION_JOURNAL_VERSION,
        previous_master_key: encode_with_key(current_key, current_key)?,
        previous_key_check: encode_with_key(ROTATION_CHECK_PAYLOAD, current_key)?,
        encrypt_plaintext: false,
        decrypt: true,
        setting_change: Some(false),
    };
    write_json_atomic(&journal_path(root), &journal)
}

fn journal_path(root: &Path) -> PathBuf {
    root.join(ROTATION_JOURNAL_FILE)
}

fn remove_journal(root: &Path) -> Result<()> {
    match fs::remove_file(journal_path(root)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn reencrypt_notes_unlocked(
    root: &Path,
    old_key: &str,
    new_key: &str,
    encrypt_plaintext: bool,
) -> Result<usize> {
    if !root.exists() {
        return Ok(0);
    }
    let rewrites = stage_rewrites(root, old_key, new_key, encrypt_plaintext)?;
    apply_rewrites(&rewrites)
}

fn stage_rewrites(
    root: &Path,
    old_key: &str,
    new_key: &str,
    encrypt_plaintext: bool,
) -> Result<Vec<NoteRewrite>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut rewrites = Vec::new();
    for relative in collect_sync_documents(root)?.keys() {
        let path = root.join(relative);
        let original = fs::read_to_string(&path)
            .with_context(|| format!("read notes document {}", path.display()))?;
        let Some(replacement) = reencrypt_note(&original, old_key, new_key, encrypt_plaintext)
            .with_context(|| format!("reencrypt notes document {}", path.display()))?
        else {
            continue;
        };
        rewrites.push(NoteRewrite {
            path,
            original,
            replacement,
        });
    }
    Ok(rewrites)
}

fn reencrypt_note(
    raw: &str,
    old_key: &str,
    new_key: &str,
    encrypt_plaintext: bool,
) -> Result<Option<String>> {
    if !is_encrypted_note(raw) {
        return if encrypt_plaintext {
            encode_with_key(raw, new_key).map(Some)
        } else {
            Ok(None)
        };
    }
    match decode_with_key(raw, Some(old_key)) {
        Ok(plaintext) => encode_with_key(&plaintext, new_key).map(Some),
        Err(old_error) => match decode_with_key(raw, Some(new_key)) {
            Ok(_) => Ok(None),
            Err(_) => Err(old_error),
        },
    }
}

fn apply_rewrites(rewrites: &[NoteRewrite]) -> Result<usize> {
    let mut applied = 0;
    for rewrite in rewrites {
        if let Err(error) = write_text_atomic(&rewrite.path, &rewrite.replacement) {
            let rollback = restore_rewrites(&rewrites[..applied]);
            return Err(match rollback {
                Ok(()) => error,
                Err(rollback) => error.context(format!("notes rollback also failed: {rollback:#}")),
            });
        }
        applied += 1;
    }
    Ok(applied)
}

fn restore_rewrites(rewrites: &[NoteRewrite]) -> Result<()> {
    let mut errors = Vec::new();
    for rewrite in rewrites.iter().rev() {
        if let Err(error) = write_text_atomic(&rewrite.path, &rewrite.original) {
            errors.push(format!("{}: {error}", rewrite.path.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("{}", errors.join("; "))
    }
}

#[cfg(test)]
pub(crate) fn prepare_preference_journal_for_tests(
    root: &Path,
    key: &str,
    target: bool,
) -> Result<()> {
    if target {
        write_journal(root, key, key, true, Some(true))
    } else {
        write_decryption_journal(root, key)
    }
}

#[cfg(test)]
pub(crate) fn resume_notes_rotation_with_preference(
    root: &Path,
    files_root: &Path,
    current_key: &str,
    encryption_enabled: bool,
) -> Result<Option<usize>, String> {
    with_write_access(|| {
        resume_notes_rotation_unlocked(root, files_root, current_key, encryption_enabled)
    })
    .map_err(|error| format!("{error:#}"))
}
