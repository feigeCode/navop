use crate::NotesStorage;
use crate::note_crypto::NOTE_ENVELOPE_PREFIX;
use anyhow::Result;
use std::path::Path;

#[test]
fn uncommitted_preference_journals_are_discarded() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let files = root.join("files");
    std::fs::create_dir_all(&files)?;
    let plain = files.join("plain.md");
    std::fs::write(&plain, "plain")?;
    crate::note_rotation::prepare_preference_journal_for_tests(&root, "key", true)?;

    assert_eq!(
        Some(0),
        crate::note_rotation::resume_notes_rotation_with_preference(&root, &files, "key", false,)
            .expect("discard uncommitted enable")
    );
    assert_eq!("plain", std::fs::read_to_string(&plain)?);

    let storage = NotesStorage::open(root.clone())?.with_test_key("key");
    let encrypted = storage.create_document(Path::new(""), "Encrypted")?;
    storage.write_document(&encrypted.relative_path, "secret")?;
    let before = std::fs::read_to_string(&encrypted.absolute_path)?;
    crate::note_rotation::prepare_preference_journal_for_tests(&root, "key", false)?;
    assert_eq!(
        Some(0),
        crate::note_rotation::resume_notes_rotation_with_preference(&root, &files, "key", true,)
            .expect("discard uncommitted disable")
    );
    assert_eq!(before, std::fs::read_to_string(encrypted.absolute_path)?);
    Ok(())
}

#[test]
fn same_key_toggle_interruptions_resume_the_original_intent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let storage = NotesStorage::open(root.clone())?.with_test_key("toggle-key");
    std::fs::create_dir_all(root.join("files"))?;
    let path = root.join("files/note.md");
    std::fs::write(&path, "plain")?;

    let pending = storage
        .set_documents_encryption_enabled(true, "toggle-key", || {
            std::fs::remove_file(&path).map_err(|error| error.to_string())?;
            std::fs::create_dir(&path).map_err(|error| error.to_string())?;
            Ok(())
        })
        .expect("enable should persist before the simulated write failure");
    assert!(pending.pending.is_some());
    std::fs::remove_dir(&path)?;
    std::fs::write(&path, "plain")?;
    assert_eq!(
        Some(1),
        storage
            .resume_documents_rotation_with_preference("toggle-key", true)
            .expect("resume enable")
    );
    assert!(std::fs::read_to_string(&path)?.starts_with("NAVOPNOTE1:ENC:"));

    let encrypted = std::fs::read_to_string(&path)?;
    let pending = storage
        .set_documents_encryption_enabled(false, "toggle-key", || {
            std::fs::remove_file(&path).map_err(|error| error.to_string())?;
            std::fs::create_dir(&path).map_err(|error| error.to_string())?;
            Ok(())
        })
        .expect("disable should persist before the simulated write failure");
    assert!(pending.pending.is_some());
    std::fs::remove_dir(&path)?;
    std::fs::write(&path, encrypted)?;
    assert_eq!(
        Some(1),
        storage
            .resume_documents_rotation_with_preference("toggle-key", false)
            .expect("resume disable")
    );
    assert_eq!("plain", std::fs::read_to_string(&path)?);
    Ok(())
}

#[test]
fn encryption_toggle_migrates_all_notes_in_both_directions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let storage = NotesStorage::open(root.clone())?.with_test_key("toggle-key");
    let encrypted = storage.create_document(Path::new(""), "Encrypted")?;
    storage.write_document(&encrypted.relative_path, "secret")?;
    std::fs::write(root.join("files/plain.md"), "plain")?;

    let enabled = storage
        .set_documents_encryption_enabled(true, "toggle-key", || Ok(()))
        .expect("enable encryption");
    assert!(enabled.pending.is_none());
    assert_eq!(2, enabled.notes);
    assert!(std::fs::read_to_string(root.join("files/plain.md"))?.starts_with("NAVOPNOTE1:ENC:"));

    let disabled = storage
        .set_documents_encryption_enabled(false, "toggle-key", || Ok(()))
        .expect("disable encryption");
    assert!(disabled.pending.is_none());
    assert_eq!(2, disabled.notes);
    assert_eq!(
        "plain",
        std::fs::read_to_string(root.join("files/plain.md"))?
    );
    assert_eq!("secret", std::fs::read_to_string(&encrypted.absolute_path)?);
    Ok(())
}

#[test]
fn disabled_encryption_rotation_preserves_legacy_plaintext() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let old_storage = NotesStorage::open(root.clone())?.with_test_key("old-key");
    let encrypted = old_storage.create_document(Path::new(""), "Encrypted")?;
    old_storage.write_document(&encrypted.relative_path, "secret")?;
    std::fs::write(root.join("files/plain.md"), "plain")?;

    assert_eq!(
        1,
        old_storage.reencrypt_documents_with_policy("old-key", "new-key", false)?
    );
    assert_eq!(
        "plain",
        std::fs::read_to_string(root.join("files/plain.md"))?
    );
    let new_storage = NotesStorage::open(root)?.with_test_key("new-key");
    assert_eq!(
        "secret",
        new_storage.read_document(&encrypted.relative_path)?.1
    );
    Ok(())
}

#[test]
fn master_key_rotation_reencrypts_managed_and_legacy_notes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let old_storage = NotesStorage::open(root.clone())?.with_test_key("old-key");
    let document = old_storage.create_document(Path::new(""), "Protected")?;
    old_storage.write_document(&document.relative_path, "secret")?;
    std::fs::write(root.join("files/legacy.md"), "legacy secret")?;
    let encrypted_path = document.absolute_path.clone();
    let legacy_path = root.join("files/legacy.md");

    assert_eq!(2, old_storage.reencrypt_documents("old-key", "new-key")?);

    let new_storage = NotesStorage::open(root)?.with_test_key("new-key");
    assert_eq!(
        "secret",
        new_storage.read_document(Path::new("Protected.md"))?.1
    );
    assert_eq!(
        "legacy secret",
        new_storage.read_document(Path::new("legacy.md"))?.1
    );
    assert!(
        old_storage
            .read_document(Path::new("Protected.md"))
            .is_err()
    );
    for path in [encrypted_path, legacy_path] {
        let raw = std::fs::read_to_string(path)?;
        assert!(raw.starts_with(NOTE_ENVELOPE_PREFIX));
        assert!(!raw.contains("secret"));
    }
    Ok(())
}

#[test]
fn failed_master_key_rotation_leaves_original_ciphertext_untouched() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_test_key("old-key");
    let first = storage.create_document(Path::new(""), "First")?;
    let second = storage.create_document(Path::new(""), "Second")?;
    storage.write_document(&first.relative_path, "first secret")?;
    storage.write_document(&second.relative_path, "second secret")?;
    std::fs::write(&second.absolute_path, "NAVOPNOTE1:ENC:damaged")?;
    let first_before = std::fs::read_to_string(&first.absolute_path)?;
    let second_before = std::fs::read_to_string(&second.absolute_path)?;

    assert!(storage.reencrypt_documents("old-key", "new-key").is_err());
    assert_eq!(first_before, std::fs::read_to_string(first.absolute_path)?);
    assert_eq!(
        second_before,
        std::fs::read_to_string(second.absolute_path)?
    );
    Ok(())
}

#[test]
fn master_key_rotation_is_idempotent_for_mixed_ciphertexts() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let old_storage = NotesStorage::open(root.clone())?.with_test_key("old-key");
    let old = old_storage.create_document(Path::new(""), "Old")?;
    old_storage.write_document(&old.relative_path, "old secret")?;
    let new_storage = NotesStorage::open(root)?.with_test_key("new-key");
    let new = new_storage.create_document(Path::new(""), "New")?;
    new_storage.write_document(&new.relative_path, "new secret")?;

    assert_eq!(1, new_storage.reencrypt_documents("old-key", "new-key")?);
    assert_eq!(0, new_storage.reencrypt_documents("old-key", "new-key")?);
    assert_eq!(
        "old secret",
        new_storage.read_document(&old.relative_path)?.1
    );
    assert_eq!(
        "new secret",
        new_storage.read_document(&new.relative_path)?.1
    );
    Ok(())
}

#[test]
fn interrupted_rotation_is_resumed_with_the_new_master_key() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("notes");
    let old_storage = NotesStorage::open(root.clone())?.with_test_key("old-key");
    let document = old_storage.create_document(Path::new(""), "Protected")?;
    old_storage.write_document(&document.relative_path, "secret")?;
    let original = std::fs::read_to_string(&document.absolute_path)?;
    let interrupted_path = document.absolute_path.clone();
    let interrupted = old_storage
        .rotate_documents("old-key", "new-key", || {
            std::fs::remove_file(&interrupted_path).map_err(|error| error.to_string())?;
            std::fs::create_dir(&interrupted_path).map_err(|error| error.to_string())?;
            Ok(())
        })
        .expect("switch should succeed with a pending Notes rewrite");
    assert!(interrupted.pending.is_some());
    std::fs::remove_dir(&document.absolute_path)?;
    std::fs::write(&document.absolute_path, original)?;
    let new_storage = NotesStorage::open(root)?.with_test_key("new-key");
    let new_document = new_storage.create_document(Path::new(""), "Already new")?;
    new_storage.write_document(&new_document.relative_path, "new secret")?;

    assert_eq!(
        Some(1),
        new_storage
            .resume_documents_rotation("new-key")
            .expect("resume interrupted rotation")
    );
    assert_eq!(
        "secret",
        new_storage.read_document(&document.relative_path)?.1
    );
    assert_eq!(
        "new secret",
        new_storage.read_document(&new_document.relative_path)?.1
    );
    assert_eq!(
        None,
        new_storage
            .resume_documents_rotation("new-key")
            .expect("journal should be cleared")
    );
    Ok(())
}

#[test]
fn corrupt_note_blocks_rotation_before_the_master_key_switch() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_test_key("old-key");
    let document = storage.create_document(Path::new(""), "Protected")?;
    storage.write_document(&document.relative_path, "secret")?;
    std::fs::write(&document.absolute_path, "NAVOPNOTE1:ENC:damaged")?;
    let mut switched = false;

    let result = storage.rotate_documents("old-key", "new-key", || {
        switched = true;
        Ok(())
    });
    assert!(result.is_err());
    assert!(!switched);
    assert_eq!(
        None,
        storage
            .resume_documents_rotation("old-key")
            .expect("no journal")
    );
    Ok(())
}

#[test]
fn pending_rotation_is_completed_before_another_key_change() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_test_key("key-a");
    let document = storage.create_document(Path::new(""), "Protected")?;
    storage.write_document(&document.relative_path, "secret")?;
    let original = std::fs::read_to_string(&document.absolute_path)?;
    let path = document.absolute_path.clone();
    let interrupted = storage
        .rotate_documents("key-a", "key-b", || {
            std::fs::remove_file(&path).map_err(|error| error.to_string())?;
            std::fs::create_dir(&path).map_err(|error| error.to_string())?;
            Ok(())
        })
        .expect("first switch should succeed");
    assert!(interrupted.pending.is_some());
    std::fs::remove_dir(&document.absolute_path)?;
    std::fs::write(&document.absolute_path, original)?;

    let completed = storage
        .rotate_documents("key-b", "key-c", || Ok(()))
        .expect("second rotation must recover the first journal");
    assert!(completed.pending.is_none());
    let current = NotesStorage::open(temp.path().join("notes"))?.with_test_key("key-c");
    assert_eq!("secret", current.read_document(&document.relative_path)?.1);
    Ok(())
}

#[test]
fn failed_local_switch_removes_journal_without_touching_notes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let storage = NotesStorage::open(temp.path().join("notes"))?.with_test_key("old-key");
    let document = storage.create_document(Path::new(""), "Protected")?;
    storage.write_document(&document.relative_path, "secret")?;
    let before = std::fs::read_to_string(&document.absolute_path)?;

    let result = storage.rotate_documents("old-key", "new-key", || {
        Err("simulated switch failure".to_owned())
    });
    assert!(result.is_err());
    assert_eq!(before, std::fs::read_to_string(&document.absolute_path)?);
    assert_eq!(
        None,
        storage
            .resume_documents_rotation("old-key")
            .expect("failed switch should clean its journal")
    );
    Ok(())
}
