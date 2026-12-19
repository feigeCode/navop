use anyhow::{Context, Result, ensure};
use one_core::{
    crypto,
    storage::{self, ConnectionRepository, connection::SqliteConnection, migration},
};
use std::{env, fs, sync::Arc};
use tool_runtime::{ToolAdapter, ToolContext};
use zeroize::Zeroizing;

fn password() -> Result<Zeroizing<String>> {
    let file = env::var_os("NAVOP_MASTER_KEY_FILE").context("NAVOP_MASTER_KEY_FILE is required")?;
    let mut key = Zeroizing::new(fs::read_to_string(file).context("read master key file")?);
    if key.ends_with('\n') {
        key.pop();
        if key.ends_with('\r') {
            key.pop();
        }
    }
    ensure!(!key.is_empty(), "empty master key");
    Ok(key)
}

pub fn init() -> Result<()> {
    let key = password()?;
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
    let key = password()?;
    crypto::unlock_for_runtime(&key)
        .context("cannot unlock profile; check key and data directory")?;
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
