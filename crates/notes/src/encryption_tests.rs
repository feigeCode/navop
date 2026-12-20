use crate::markdown_file_store::{MarkdownFileStore, MarkdownSaveOutcome};
use crate::note_crypto::NOTE_ENVELOPE_PREFIX;
use crate::{DocumentFormat, NoteDocument, NotesStorage};
use anyhow::Result;
use std::path::Path;

const KEY: &str = "notes-storage-test-key";

fn tamper_envelope(encoded: &str) -> String {
    let mut bytes = encoded.as_bytes().to_vec();
    let index = bytes.len() / 2;
    bytes[index] = if bytes[index] == b'A' { b'B' } else { b'A' };
    String::from_utf8(bytes).expect("ASCII envelope")
}

#[test]
fn disabled_local_encryption_keeps_managed_notes_plaintext() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?;
    let document = storage.create_document(Path::new(""), "Plain")?;
    storage.write_document(&document.relative_path, "plain text")?;
    assert_eq!(
        "plain text",
        std::fs::read_to_string(document.absolute_path)?
    );
    Ok(())
}

#[test]
fn managed_markdown_and_text_notes_are_encrypted_at_rest() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let storage = NotesStorage::open(root.clone())?.with_test_key(KEY);
    storage.create_notebook("Notes", "")?;
    let markdown = storage.create_document(Path::new(""), "Runbook")?;
    let text =
        storage.create_document_with_format(Path::new(""), "Secrets", DocumentFormat::Text)?;

    storage.write_document(&markdown.relative_path, "# Deploy\npassword: secret\n")?;
    storage.write_document(&text.relative_path, "token: sensitive")?;

    for (document, source) in [
        (&markdown, "# Deploy\npassword: secret\n"),
        (&text, "token: sensitive"),
    ] {
        let raw = std::fs::read_to_string(&document.absolute_path)?;
        assert!(raw.starts_with(NOTE_ENVELOPE_PREFIX));
        assert!(!raw.contains("secret"));
        assert!(!raw.contains("sensitive"));
        assert_eq!(source, storage.read_document(&document.relative_path)?.1);
    }
    let synced = storage.sync_documents()?;
    assert!(synced.iter().any(|note| note.content == "token: sensitive"));

    storage.sync_write_document(&NoteDocument {
        document_id: uuid::Uuid::new_v4().to_string(),
        relative_path: "Synced.md".to_owned(),
        modified_at: 0,
        content: "remote secret".to_owned(),
    })?;
    let synced_raw = std::fs::read_to_string(root.join("files/Synced.md"))?;
    assert!(synced_raw.starts_with(NOTE_ENVELOPE_PREFIX));
    assert!(!synced_raw.contains("remote secret"));
    assert_eq!(
        "remote secret",
        storage.read_document(Path::new("Synced.md"))?.1
    );
    Ok(())
}

#[test]
fn legacy_plaintext_is_migrated_on_the_next_save() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let storage = NotesStorage::open(root.clone())?.with_test_key(KEY);
    std::fs::create_dir_all(root.join("files"))?;
    std::fs::write(root.join("files/legacy.md"), "# Legacy\nsecret")?;

    assert_eq!(
        "# Legacy\nsecret",
        storage.read_document(Path::new("legacy.md"))?.1
    );
    storage.write_document(Path::new("legacy.md"), "# Legacy\nupdated")?;

    let raw = std::fs::read_to_string(root.join("files/legacy.md"))?;
    assert!(raw.starts_with(NOTE_ENVELOPE_PREFIX));
    assert!(!raw.contains("updated"));
    Ok(())
}

#[test]
fn tampered_managed_note_is_rejected_without_overwriting_evidence() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_test_key(KEY);
    let document = storage.create_document(Path::new(""), "Protected")?;
    storage.write_document(&document.relative_path, "sensitive")?;
    let original = std::fs::read_to_string(&document.absolute_path)?;
    let tampered = tamper_envelope(&original);
    std::fs::write(&document.absolute_path, &tampered)?;

    assert!(storage.read_document(&document.relative_path).is_err());
    assert_eq!(tampered, std::fs::read_to_string(&document.absolute_path)?);
    Ok(())
}

#[test]
fn locked_master_key_rejects_writes_instead_of_falling_back_to_plaintext() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_locked_test_key();
    let result = storage.create_document(Path::new(""), "Protected");

    assert!(result.is_err());
    assert!(!temp.path().join("notes/files/Protected.md").exists());
    Ok(())
}

#[test]
fn standalone_store_can_use_managed_notes_encryption() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_test_key(KEY);
    let document = storage.create_document(Path::new(""), "Protected")?;
    storage.write_document(&document.relative_path, "secret")?;
    assert!(storage.contains_document_path(&document.absolute_path)?);
    let outside = temp.path().join("outside.md");
    std::fs::write(&outside, "outside")?;
    assert!(!storage.contains_document_path(&outside)?);

    let managed =
        MarkdownFileStore::standalone_with_storage(document.absolute_path.clone(), Some(&storage));
    assert_eq!("secret", managed.load()?.source);
    managed.force_save("updated")?;
    assert!(std::fs::read_to_string(&document.absolute_path)?.starts_with(NOTE_ENVELOPE_PREFIX));

    let external = MarkdownFileStore::standalone_with_storage(outside.clone(), None);
    external.load()?;
    external.force_save("plain")?;
    assert_eq!("plain", std::fs::read_to_string(outside)?);
    Ok(())
}

#[test]
fn preserved_notes_are_decrypted_before_master_key_reset() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let storage = NotesStorage::open(root.clone())?.with_test_key(KEY);
    let document = storage.create_document(Path::new(""), "Protected")?;
    storage.write_document(&document.relative_path, "secret")?;
    std::fs::write(root.join("files/legacy.md"), "legacy")?;

    assert_eq!(1, storage.decrypt_documents_for_reset()?);
    assert_eq!("secret", std::fs::read_to_string(&document.absolute_path)?);
    assert_eq!(
        "legacy",
        std::fs::read_to_string(root.join("files/legacy.md"))?
    );
    assert_eq!(0, storage.decrypt_documents_for_reset()?);
    Ok(())
}

#[test]
fn encrypted_editor_store_saves_ciphertext_and_detects_tampering() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("note.md");
    std::fs::write(&path, "legacy")?;
    let store = MarkdownFileStore::new_encrypted_for_tests(path.clone(), KEY);
    assert_eq!("legacy", store.load()?.source);

    assert!(matches!(
        store.save("secret")?,
        MarkdownSaveOutcome::Saved(_)
    ));
    let raw = std::fs::read_to_string(&path)?;
    assert!(raw.starts_with(NOTE_ENVELOPE_PREFIX));
    assert!(!raw.contains("secret"));
    assert_eq!("secret", store.load()?.source);

    std::fs::write(&path, tamper_envelope(&raw))?;
    assert!(store.load_external_change().is_err());
    Ok(())
}
