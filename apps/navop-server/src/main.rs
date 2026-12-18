mod config;
mod drivers;
mod host;
mod profile;
mod transport;

use anyhow::{Result, bail};
use config::Config;
use one_core::{app_paths, storage};
use std::{env, path::PathBuf, sync::Arc};

const USAGE: &str = "navop-server [--data-dir DIR] <command>\n\n  init\n  connections import FILE.json\n  connections list\n  connections test --target ID_OR_NAME\n  driver list\n  driver install FILE.tar.gz [--sha256 HEX]\n  driver doctor [--probe ID]\n  mcp --stdio\n  serve\n\nSet NAVOP_MASTER_KEY_FILE to a private file containing the profile password.";

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
        .init();
    let mut args: Vec<_> = env::args().skip(1).collect();
    if args.is_empty() || args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    if args == ["--version"] {
        println!("navop-server {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let overrides = if let Some(index) = args.iter().position(|a| a == "--data-dir") {
        args.remove(index);
        if index == args.len() || args[index].is_empty() {
            bail!("missing --data-dir value");
        }
        app_paths::AppPathOverrides::with_data_dir(PathBuf::from(args.remove(index)))
    } else {
        Default::default()
    };
    let paths = app_paths::initialize_app_paths(&overrides, &app_paths::process_context()?)?;
    db::ensure_rustls_crypto_provider();
    db::ipc::set_host_version(env!("CARGO_PKG_VERSION"))?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let result = run(&args, paths).await;
    one_core::crypto::lock_runtime();
    result
}

async fn run(args: &[&str], paths: &app_paths::AppPaths) -> Result<()> {
    match args {
        ["init"] => return profile::init(),
        ["driver", "list"] => return drivers::list(),
        ["driver", "install", file] => return drivers::install(file, None),
        ["driver", "install", file, "--sha256", digest] => {
            return drivers::install(file, Some(digest));
        }
        ["driver", "doctor"] => return drivers::doctor(None).await,
        ["driver", "doctor", "--probe", id] => return drivers::doctor(Some(id)).await,
        ["connections", "import", file] => return profile::import(file).await,
        ["connections", "list"]
        | ["connections", "test", "--target", _]
        | ["mcp", "--stdio"]
        | ["serve"] => (),
        _ => bail!("{USAGE}"),
    }
    let config = Arc::new(Config::load(paths.config_dir())?);
    let mode = config.permission_mode();
    let repo = Arc::new(storage::ConnectionRepository::new(profile::open()?));
    let registry = host::registry(repo, config)?;
    match args {
        ["mcp", "--stdio"] => transport::stdio(registry, mode).await,
        ["serve"] => transport::serve(registry, mode, paths).await,
        _ => transport::connection_tool(registry, mode, args.get(3).copied()).await,
    }
}
