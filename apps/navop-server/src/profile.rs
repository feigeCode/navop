use anyhow::{Context, Result, ensure};
use one_core::{
    app_paths, crypto,
    key_storage::{self, KeyStorage, MasterKeyStorage},
    storage::{self, ConnectionRepository, connection::SqliteConnection, migration},
};
use serde::Deserialize;
use std::{env, fs, path::Path, sync::Arc};
use tool_runtime::{ToolAdapter, ToolContext};
use zeroize::Zeroizing;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct DesktopSettings {
    require_master_key_on_startup: bool,
    portable_remember_master_key: bool,
    master_key_storage: MasterKeyStorage,
}

impl DesktopSettings {
    fn load() -> Result<Self> {
        Self::load_from(&storage::get_config_dir()?.join("settings.json"))
    }

    fn load_from(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error).context("read desktop settings.json")?,
        };
        serde_json::from_str(&text).context("parse desktop settings.json")
    }

    fn startup_unlock_required(&self) -> bool {
        app_paths::master_key_on_startup_required(
            self.require_master_key_on_startup,
            self.portable_remember_master_key,
        )
    }
}

fn password() -> Result<Option<Zeroizing<String>>> {
    let Some(file) = env::var_os("NAVOP_MASTER_KEY_FILE") else {
        return Ok(None);
    };
    let mut key = Zeroizing::new(fs::read_to_string(file).context("read master key file")?);
    if key.ends_with('\n') {
        key.pop();
        if key.ends_with('\r') {
            key.pop();
        }
    }
    ensure!(!key.is_empty(), "empty master key");
    Ok(Some(key))
}

fn remembered_password(
    settings: &DesktopSettings,
    storage: &dyn KeyStorage,
) -> Result<Zeroizing<String>> {
    ensure!(
        !settings.startup_unlock_required(),
        "startup unlock is required by the desktop profile; set NAVOP_MASTER_KEY_FILE explicitly"
    );
    let key = storage
        .load()
        .context("no remembered master key; remember it in Navop or set NAVOP_MASTER_KEY_FILE")?;
    Ok(Zeroizing::new(key))
}

fn unlock() -> Result<()> {
    if let Some(key) = password()? {
        return crypto::unlock_for_runtime(&key)
            .context("cannot unlock profile; check key and data directory");
    }
    let settings = DesktopSettings::load()?;
    let storage = key_storage::storage_for(settings.master_key_storage);
    let key = remembered_password(&settings, storage.as_ref())?;
    crypto::unlock_for_runtime(&key)
        .context("cannot unlock profile with the remembered desktop master key")
}

pub fn init() -> Result<()> {
    let key = password()?.context("NAVOP_MASTER_KEY_FILE is required to initialize a profile")?;
    let path = storage::get_db_path()?;
    fs::create_dir_all(storage::get_config_dir()?)?;
    let state = one_core::app_dirs::data_dir().context("missing state directory")?;
    fs::create_dir_all(&state)?;
    ensure!(
        !crypto::has_repo_password_set(),
        "profile already initialized"
    );
    let verifier = crypto::generate_key_verification(&key);
    ensure!(!verifier.is_empty(), "failed to generate key verification");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&path)
        .context("refusing to overwrite an existing profile")?;
    SqliteConnection::open(&path)?.with_connection(migration::run_migrations)?;
    ensure!(
        crypto::save_verification(&verifier),
        "failed to persist verification"
    );
    Ok(())
}

pub fn open() -> Result<SqliteConnection> {
    unlock()?;
    let conn = SqliteConnection::open_read_only(storage::get_db_path()?)?;
    conn.with_connection(migration::check_schema)?;
    Ok(conn)
}

pub async fn import(file: &str) -> Result<()> {
    drop(open()?);
    let input: serde_json::Value = serde_json::from_slice(&fs::read(file)?)?;
    ensure!(
        input.is_object() && input.get("id").is_none(),
        "expected a new connections.save object"
    );
    let conn = SqliteConnection::open(storage::get_db_path()?)?;
    conn.with_connection(migration::check_schema)?;
    let repo = Arc::new(ConnectionRepository::new(conn));
    let tools = navop_runtime::connections::connection_tool_registry(repo);
    let result = tools
        .call(
            "connections.save",
            input,
            ToolContext::for_adapter(ToolAdapter::Mcp),
        )
        .await?;
    ensure!(
        result.structured_content["ok"] == true,
        "invalid connection fields"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::key_storage::KeyStorage;

    struct StoredKey(Option<String>);

    impl KeyStorage for StoredKey {
        fn name(&self) -> &'static str {
            "test"
        }

        fn save(&self, _master_key: &str) -> std::result::Result<(), String> {
            Ok(())
        }

        fn load(&self) -> Option<String> {
            self.0.clone()
        }

        fn delete(&self) -> std::result::Result<(), String> {
            Ok(())
        }

        fn exists(&self) -> bool {
            self.0.is_some()
        }
    }

    #[test]
    fn desktop_settings_load_only_the_headless_key_fields() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(
            &path,
            r#"{
                "require_master_key_on_startup": true,
                "portable_remember_master_key": true,
                "master_key_storage": "local_file",
                "desktop_only_field": { "is_ignored": true }
            }"#,
        )
        .unwrap();

        let settings = DesktopSettings::load_from(&path).unwrap();

        assert!(settings.require_master_key_on_startup);
        assert!(settings.portable_remember_master_key);
        assert_eq!(settings.master_key_storage, MasterKeyStorage::LocalFile);
    }

    #[test]
    fn desktop_settings_accept_a_missing_file_and_reject_invalid_json() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");

        let defaults = DesktopSettings::load_from(&path).unwrap();
        assert!(!defaults.require_master_key_on_startup);

        fs::write(&path, "not json").unwrap();
        let error = DesktopSettings::load_from(&path).unwrap_err();
        assert!(error.to_string().contains("parse desktop settings.json"));
    }

    #[test]
    fn remembered_password_uses_the_desktop_storage_backend() {
        let settings = DesktopSettings::default();
        let storage = StoredKey(Some("shared-profile-password".into()));

        let password = remembered_password(&settings, &storage).unwrap();

        assert_eq!(password.as_str(), "shared-profile-password");
    }

    #[test]
    fn remembered_password_requires_an_existing_saved_key() {
        let settings = DesktopSettings::default();
        let error = remembered_password(&settings, &StoredKey(None)).unwrap_err();

        assert!(error.to_string().contains("no remembered master key"));
    }

    #[test]
    fn remembered_password_respects_the_startup_unlock_policy() {
        let settings = DesktopSettings {
            require_master_key_on_startup: true,
            ..DesktopSettings::default()
        };
        let storage = StoredKey(Some("must-not-be-read".into()));
        let error = remembered_password(&settings, &storage).unwrap_err();

        assert!(error.to_string().contains("startup unlock is required"));
    }
}
