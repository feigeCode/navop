use anyhow::{Context, Result, ensure};
use db::ipc::{
    IpcDriverManifest, IpcDriverRegistry, client::JsonRpcClient, registry::default_driver_dir,
};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Component, Path},
    time::Duration,
};

const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const MAX_EXPANDED: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 8192;
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;

pub fn list() -> Result<()> {
    let registry = IpcDriverRegistry::load_from_dir(&default_driver_dir())?;
    for driver in registry.drivers_for_api("database") {
        println!("{}", driver.id);
    }
    Ok(())
}

pub fn install(file: &str, expected: Option<&str>) -> Result<()> {
    let root = default_driver_dir();
    let parent = root.parent().context("invalid driver directory")?;
    fs::create_dir_all(parent)?;
    // Work outside the registry so a concurrent host cannot discover a partial package.
    let stage = tempfile::tempdir_in(parent)?;
    let mut archive = tempfile::tempfile_in(parent)?;
    let mut input = File::open(file)?.take(MAX_ARCHIVE + 1);
    ensure!(
        io::copy(&mut input, &mut archive)? <= MAX_ARCHIVE,
        "archive too large"
    );
    archive.rewind()?;
    if let Some(expected) = expected {
        let mut digest = Sha256::new();
        io::copy(&mut archive, &mut digest)?;
        ensure!(
            hex::encode(digest.finalize()).eq_ignore_ascii_case(expected),
            "SHA-256 mismatch"
        );
        archive.rewind()?;
    }
    extract(archive, stage.path())?;
    let driver = IpcDriverRegistry::load_driver_from_dir(stage.path())?
        .context("expected driver.json at the root or inside one directory")?;
    validate(&driver)?;
    ensure!(
        !root.is_symlink(),
        "refusing to install into a symlinked registry"
    );
    fs::create_dir_all(&root)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join("driver-install.lock"))?;
    lock.try_lock()
        .context("another driver installation is running")?;
    let target = root.join(&driver.id);
    let registry = IpcDriverRegistry::load_from_dir(&root)?;
    ensure!(
        registry.find(&driver.id).is_none() && !target.try_exists()? && !target.is_symlink(),
        "driver {} already installed",
        driver.id
    );
    fs::rename(&driver.manifest_dir, &target).context("publish driver package")?;
    println!(
        "Installed {} {}. Restart active servers to reload.",
        driver.id, driver.version
    );
    Ok(())
}

fn extract(archive: File, root: &Path) -> Result<()> {
    let mut tar = tar::Archive::new(GzDecoder::new(archive).take(MAX_EXPANDED + 1));
    let mut manifests = 0;
    for (index, entry) in tar.entries()?.enumerate() {
        ensure!(index < MAX_ENTRIES, "too many archive entries");
        let mut entry = entry?;
        let path = entry.path()?;
        ensure!(relative(&path), "unsafe archive path");
        let target = root.join(&path);
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            fs::create_dir_all(target)?;
            continue;
        }
        ensure!(
            kind.is_file(),
            "only ordinary files and directories are supported"
        );
        if path.file_name().is_some_and(|name| name == "driver.json") {
            manifests += 1;
            ensure!(entry.size() <= MAX_MANIFEST, "driver.json too large");
        }
        fs::create_dir_all(target.parent().context("invalid archive path")?)?;
        let mut output = File::create_new(target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if entry.header().mode()? & 0o111 != 0 {
                0o700
            } else {
                0o600
            };
            output.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        let size = entry.size();
        ensure!(
            io::copy(&mut entry, &mut output)? == size,
            "truncated archive entry"
        );
    }
    // Read to EOF to verify the gzip trailer even after tar's end-of-archive marker.
    let mut decoder = tar.into_inner();
    io::copy(&mut decoder, &mut io::sink())?;
    ensure!(decoder.limit() > 0, "expanded archive too large");
    ensure!(manifests == 1, "expected exactly one driver.json");
    Ok(())
}

fn relative(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::CurDir | Component::Normal(_)))
}

fn validate(driver: &IpcDriverManifest) -> Result<()> {
    ensure!(driver.api == "database", "expected database API");
    ensure!(
        !driver.id.starts_with('.')
            && driver
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
        "invalid driver ID"
    );
    ensure!(
        driver
            .entry
            .working_dir
            .as_deref()
            .is_none_or(|dir| relative(Path::new(dir))),
        "invalid driver working directory"
    );
    let cwd = driver
        .command_working_dir()
        .canonicalize()
        .context("missing working directory")?;
    let root = driver.manifest_dir.canonicalize()?;
    ensure!(
        cwd.is_dir() && cwd.starts_with(&root),
        "invalid driver working directory"
    );
    let program = driver.current_platform_command();
    ensure!(
        relative(Path::new(program)) && program.contains(std::path::is_separator),
        "expected a packaged executable such as ./driver"
    );
    let path = cwd
        .join(program)
        .canonicalize()
        .context("missing driver executable")?;
    ensure!(
        path.starts_with(root) && path.is_file(),
        "invalid driver executable"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            path.metadata()?.permissions().mode() & 0o111 != 0,
            "driver is not executable"
        );
    }
    Ok(())
}

pub async fn doctor(probe: Option<&str>) -> Result<()> {
    let root = default_driver_dir();
    let report = IpcDriverRegistry::load_from_dir_with_report(&root)?;
    if let Some(id) = probe {
        let matches = report
            .registry
            .drivers()
            .iter()
            .filter(|d| d.id == id)
            .collect::<Vec<_>>();
        ensure!(
            matches.len() == 1,
            "expected one installed driver named {id}"
        );
        validate(matches[0])?;
        return tokio::time::timeout(Duration::from_secs(30), handshake(matches[0])).await?;
    }
    println!("Driver directory: {}", root.display());
    let mut issues = report.skipped.len();
    for skipped in report.skipped {
        eprintln!("{}: {}", skipped.dir.display(), skipped.error);
    }
    let mut seen = std::collections::HashSet::new();
    for driver in report.registry.drivers() {
        if !seen.insert(&driver.id) {
            issues += 1;
            eprintln!("duplicate driver ID: {}", driver.id);
        }
        match validate(driver) {
            Ok(()) => println!("OK {} {}", driver.id, driver.version),
            Err(error) => {
                issues += 1;
                eprintln!("{}: {error:#}", driver.id);
            }
        }
    }
    ensure!(issues == 0, "{issues} driver issue(s)");
    Ok(())
}

async fn handshake(driver: &IpcDriverManifest) -> Result<()> {
    let client = JsonRpcClient::start(driver).await?;
    let session = client.session().clone();
    client.shutdown().await;
    ensure!(
        session
            .api_used
            .iter()
            .any(|(api, version)| api == "database" && version == "1.0"),
        "driver did not negotiate database 1.0"
    );
    ensure!(
        session.drivers_ready.is_empty() || session.drivers_ready.contains(&driver.id),
        "driver did not report ready"
    );
    println!(
        "OK {} IPC {} ({} methods)",
        driver.id,
        session.extension_version,
        session.methods.len()
    );
    Ok(())
}
