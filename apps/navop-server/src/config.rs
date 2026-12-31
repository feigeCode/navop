use anyhow::{Context, Result, ensure};
use public_mcp::permissions::PermissionMode;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub tools: Tools,
    pub permissions: Permissions,
    pub limits: Limits,
    pub transfer_dir: Option<PathBuf>,
    pub http: Http,
    pub driver_catalog: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    pub database: bool,
    pub redis: bool,
    pub mongo: bool,
    pub sftp: bool,
    pub ssh: bool,
    pub extensions: bool,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            database: true,
            redis: true,
            mongo: false,
            sftp: true,
            ssh: false,
            extensions: true,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub mode: Mode,
    pub allow: Vec<String>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    ReadOnly,
    Allowlist,
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub timeout_seconds: u64,
    pub max_output_bytes: usize,
    pub max_concurrent_requests: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout_seconds: 60,
            max_output_bytes: 1024 * 1024,
            max_concurrent_requests: 8,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Http {
    pub bind: Option<std::net::IpAddr>,
    pub token_file: Option<PathBuf>,
}

impl Config {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("server.toml");
        let mut config: Self = match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).context("invalid server.toml")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        let limits = &config.limits;
        ensure!(
            (1..=3600).contains(&limits.timeout_seconds),
            "invalid timeout_seconds"
        );
        ensure!(
            (1..=256).contains(&limits.max_concurrent_requests),
            "invalid concurrency"
        );
        ensure!(
            (1..=64 * 1024 * 1024).contains(&limits.max_output_bytes),
            "invalid output limit"
        );
        if let Some(root) = config.transfer_dir.as_mut() {
            ensure!(
                root.is_absolute() && root.is_dir(),
                "transfer_dir must be an absolute directory"
            );
            *root = root.canonicalize()?;
        }
        Ok(config)
    }

    pub fn permission_mode(&self) -> PermissionMode {
        match self.permissions.mode {
            Mode::ReadOnly => PermissionMode::Deny,
            Mode::Allowlist | Mode::Full => PermissionMode::Allow,
        }
    }

    pub fn writable(&self, tool: &str) -> bool {
        match self.permissions.mode {
            Mode::ReadOnly => false,
            Mode::Allowlist => self.permissions.allow.iter().any(|id| id == tool),
            Mode::Full => true,
        }
    }
}
