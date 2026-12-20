use crate::storage_support::write_text_atomic;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;
use std::sync::RwLock;

pub(crate) const NOTE_ENVELOPE_PREFIX: &str = "NAVOPNOTE1:";
const NOTE_PAYLOAD_MAGIC: &str = "NAVOP-NOTE-CONTENT-V1\n";
const ENCRYPTED_CONTENT_PREFIX: &str = "ENC:";

pub(crate) fn is_encrypted_note(raw: &str) -> bool {
    raw.strip_prefix(NOTE_ENVELOPE_PREFIX)
        .is_some_and(|encrypted| encrypted.starts_with(ENCRYPTED_CONTENT_PREFIX))
}

static NOTE_FILE_LOCK: RwLock<()> = RwLock::new(());

#[derive(Debug, Clone)]
pub(crate) enum NoteKeySource {
    MasterKey,
    Plaintext,
    TestKey(String),
    #[cfg(test)]
    TestLocked,
}

impl NoteKeySource {
    pub(crate) fn key(&self) -> Option<String> {
        match self {
            Self::MasterKey => one_core::crypto::get_raw_master_key(),
            Self::Plaintext => None,
            Self::TestKey(key) => Some(key.clone()),
            #[cfg(test)]
            Self::TestLocked => None,
        }
    }

    fn write_key(&self) -> Result<Option<String>> {
        let enabled = match self {
            #[cfg(not(test))]
            Self::MasterKey => one_core::settings::notes_local_encryption_enabled(),
            #[cfg(test)]
            Self::MasterKey => false,
            Self::Plaintext => false,
            Self::TestKey(_) => true,
            #[cfg(test)]
            Self::TestLocked => true,
        };
        if !enabled {
            return Ok(None);
        }

        let key = self.key();
        let configured = match self {
            Self::MasterKey => one_core::crypto::has_repo_password_set(),
            Self::Plaintext => false,
            Self::TestKey(_) => true,
            #[cfg(test)]
            Self::TestLocked => true,
        };
        if key.is_none() && configured {
            bail!("master key is locked; unlock it before saving notes");
        }
        Ok(key)
    }

    pub(crate) fn is_managed(&self) -> bool {
        !matches!(self, Self::Plaintext)
    }
}

pub(crate) fn with_read_access<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let _guard = NOTE_FILE_LOCK
        .read()
        .map_err(|_| anyhow::anyhow!("notes file lock is poisoned"))?;
    operation()
}

pub(crate) fn with_write_access<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let _guard = NOTE_FILE_LOCK
        .write()
        .map_err(|_| anyhow::anyhow!("notes file lock is poisoned"))?;
    operation()
}

pub(crate) fn read_note(path: &Path, source: &NoteKeySource) -> Result<String> {
    with_read_access(|| read_note_unlocked(path, source))
}

pub(crate) fn read_note_unlocked(path: &Path, source: &NoteKeySource) -> Result<String> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("read notes document {}", path.display()))?;
    if matches!(source, NoteKeySource::Plaintext) {
        return Ok(raw);
    }
    decode_with_key(&raw, source.key().as_deref())
}

pub(crate) fn write_note(path: &Path, text: &str, source: &NoteKeySource) -> Result<()> {
    with_read_access(|| write_note_unlocked(path, text, source))
}

pub(crate) fn write_note_unlocked(path: &Path, text: &str, source: &NoteKeySource) -> Result<()> {
    let raw = match source.write_key()? {
        Some(key) => encode_with_key(text, &key)?,
        None => text.to_owned(),
    };
    write_text_atomic(path, &raw)
}

pub(crate) fn encode_with_key(source: &str, key: &str) -> Result<String> {
    // The authenticated payload magic also covers empty notes and plaintext that
    // happens to start with Navop's envelope markers.
    let payload = format!("{NOTE_PAYLOAD_MAGIC}{source}");
    let encrypted = one_core::crypto::encrypt_with_key(&payload, key);
    if !encrypted.starts_with(ENCRYPTED_CONTENT_PREFIX) {
        bail!("failed to encrypt notes document");
    }
    Ok(format!("{NOTE_ENVELOPE_PREFIX}{encrypted}"))
}

pub(crate) fn decode_with_key(raw: &str, key: Option<&str>) -> Result<String> {
    let encrypted = match raw.strip_prefix(NOTE_ENVELOPE_PREFIX) {
        Some(encrypted) if encrypted.starts_with(ENCRYPTED_CONTENT_PREFIX) => encrypted,
        _ => return Ok(raw.to_owned()),
    };
    if encrypted.len() == ENCRYPTED_CONTENT_PREFIX.len() {
        bail!("notes document has an invalid encrypted envelope");
    }
    let key = key.context("notes document is encrypted; unlock the master key first")?;
    let payload = one_core::crypto::decrypt_with_key(encrypted, key)
        .map_err(|_| anyhow::anyhow!("notes document cannot be authenticated; the master key is wrong or the file was modified"))?;
    payload
        .strip_prefix(NOTE_PAYLOAD_MAGIC)
        .map(str::to_owned)
        .context("notes document has an invalid authenticated payload")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "notes-test-master-key";

    fn tamper_envelope(encoded: &str) -> String {
        let mut bytes = encoded.as_bytes().to_vec();
        let index = bytes.len() / 2;
        bytes[index] = if bytes[index] == b'A' { b'B' } else { b'A' };
        String::from_utf8(bytes).expect("ASCII envelope")
    }

    #[test]
    fn encrypted_note_round_trip_does_not_expose_plaintext() {
        let source = "# Credentials\n\nusername: admin\npassword: secret\n";
        let encoded = encode_with_key(source, KEY).expect("encrypt note");

        assert!(encoded.starts_with(NOTE_ENVELOPE_PREFIX));
        assert!(!encoded.contains("Credentials"));
        assert!(!encoded.contains("secret"));
        assert_eq!(
            source,
            decode_with_key(&encoded, Some(KEY)).expect("decrypt note")
        );
    }

    #[test]
    fn encrypted_note_authenticates_empty_and_markdown_looking_content() {
        for source in ["", "ENC:this is user content", "NAVOPNOTE1:user content"] {
            let encoded = encode_with_key(source, KEY).expect("encrypt note");
            assert_ne!(source, encoded);
            assert_eq!(
                source,
                decode_with_key(&encoded, Some(KEY)).expect("decrypt note")
            );
        }
    }

    #[test]
    fn tampering_and_wrong_or_missing_keys_are_rejected() {
        let encoded = encode_with_key("sensitive", KEY).expect("encrypt note");
        let tampered = tamper_envelope(&encoded);

        assert!(decode_with_key(&tampered, Some(KEY)).is_err());
        assert!(
            decode_with_key(&encode_with_key("sensitive", KEY).unwrap(), Some("wrong")).is_err()
        );
        assert!(decode_with_key(&encode_with_key("sensitive", KEY).unwrap(), None).is_err());
    }

    #[test]
    fn rejects_unauthenticated_payloads_behind_the_notes_marker() {
        for raw in [
            format!("{NOTE_ENVELOPE_PREFIX}{ENCRYPTED_CONTENT_PREFIX}"),
            format!("{NOTE_ENVELOPE_PREFIX}{ENCRYPTED_CONTENT_PREFIX}not-base64"),
        ] {
            assert!(decode_with_key(&raw, Some(KEY)).is_err(), "accepted {raw}");
        }
    }

    #[test]
    fn legacy_marker_like_plaintext_is_not_misclassified() {
        for raw in [
            "ENC:this is legacy content",
            NOTE_ENVELOPE_PREFIX,
            "NAVOPNOTE1:not-enc",
            "NAVOPNOTE1:NAVOP-NOTE-CONTENT-V1\nforged but still legacy",
        ] {
            assert_eq!(raw, decode_with_key(raw, None).expect("legacy without key"));
            assert_eq!(
                raw,
                decode_with_key(raw, Some(KEY)).expect("legacy with key")
            );
        }
    }

    #[test]
    fn encryption_uses_a_fresh_nonce_for_identical_plaintext() {
        let first = encode_with_key("same", KEY).expect("first encryption");
        let second = encode_with_key("same", KEY).expect("second encryption");
        assert_ne!(first, second);
        assert_eq!(
            "same",
            decode_with_key(&first, Some(KEY)).expect("first plaintext")
        );
        assert_eq!(
            "same",
            decode_with_key(&second, Some(KEY)).expect("second plaintext")
        );
    }

    #[test]
    fn legacy_plaintext_remains_readable_without_a_key() {
        assert_eq!(
            "# Legacy\n",
            decode_with_key("# Legacy\n", None).expect("legacy note")
        );
        assert_eq!(
            "# Legacy\n",
            decode_with_key("# Legacy\n", Some(KEY)).expect("legacy note")
        );
    }
}
