use anyhow::{Context, Result, ensure};
use db::ipc::{IpcDriverManifest, IpcDriverRegistry, client::JsonRpcClient};
use extension_host::{NativeDriverManifest, NativeDriverRegistry, ProcessRpcSession};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Package {
    pub id: String,
    pub version: String,
    pub manifest_dir: PathBuf,
    pub cwd: PathBuf,
    pub command: String,
    pub working_dir: Option<String>,
    source: Source,
}

enum Source {
    Sql(Box<IpcDriverManifest>),
    Mongo(Box<NativeDriverManifest>),
}

impl Package {
    pub fn load(dir: &Path) -> Result<Self> {
        let raw: serde_json::Value =
            serde_json::from_reader(fs::File::open(dir.join("driver.json"))?)?;
        if raw["api"] == "mongodb" {
            let driver = NativeDriverRegistry::load_driver_from_dir(dir)?
                .context("invalid MongoDB manifest")?;
            Ok(Self {
                id: driver.id.clone(),
                version: driver.version.clone(),
                manifest_dir: dir.into(),
                cwd: driver.command_working_dir(),
                working_dir: driver.entry.working_dir.clone(),
                command: driver.command_for_platform(std::env::consts::OS).into(),
                source: Source::Mongo(Box::new(driver)),
            })
        } else {
            let driver =
                IpcDriverRegistry::load_driver_from_dir(dir)?.context("missing driver manifest")?;
            ensure!(driver.api == "database", "unsupported driver API");
            Ok(Self {
                id: driver.id.clone(),
                version: driver.version.clone(),
                manifest_dir: dir.into(),
                cwd: driver.command_working_dir(),
                working_dir: driver.entry.working_dir.clone(),
                command: driver.current_platform_command().into(),
                source: Source::Sql(Box::new(driver)),
            })
        }
    }

    pub async fn probe(&self) -> Result<()> {
        super::validate(self)?;
        tokio::time::timeout(Duration::from_secs(30), self.handshake()).await?
    }

    async fn handshake(&self) -> Result<()> {
        let (expected, session) = match &self.source {
            Source::Sql(driver) => {
                let client = JsonRpcClient::start(driver).await?;
                let session = client.session().clone();
                client.shutdown().await;
                ("database", session)
            }
            Source::Mongo(driver) => {
                let config = driver.process_session_config(
                    env!("CARGO_PKG_VERSION"),
                    uuid::Uuid::new_v4().to_string(),
                );
                let client = ProcessRpcSession::start(config).await?;
                let session = client.session().clone();
                client.shutdown().await;
                ("mongodb", session)
            }
        };
        ensure!(
            session
                .api_used
                .iter()
                .any(|(api, version)| api == expected && version == "1.0"),
            "driver did not negotiate {expected} 1.0"
        );
        ensure!(
            session.drivers_ready.is_empty() || session.drivers_ready.contains(&self.id),
            "driver did not report ready"
        );
        println!(
            "OK {} IPC {} ({} methods)",
            self.id,
            session.extension_version,
            session.methods.len()
        );
        Ok(())
    }
}

pub fn manifest_dir(root: &Path) -> Result<PathBuf> {
    if root.join("driver.json").is_file() {
        return Ok(root.into());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.path().join("driver.json").is_file() {
            dirs.push(entry.path());
        }
    }
    ensure!(
        dirs.len() == 1,
        "expected driver.json at root or in one directory"
    );
    Ok(dirs.remove(0))
}

pub fn scan(root: &Path) -> Result<(Vec<Package>, usize)> {
    let mut drivers = Vec::new();
    let mut errors = 0;
    if root.try_exists()? {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path();
            match manifest_dir(&path).and_then(|dir| Package::load(&dir)) {
                Ok(package) => drivers.push(package),
                Err(error) => {
                    errors += 1;
                    eprintln!("{}: {error:#}", path.display());
                }
            }
        }
    }
    drivers.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((drivers, errors))
}
