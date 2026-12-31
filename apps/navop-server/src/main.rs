mod cli;
mod config;
mod drivers;
mod extensions;
mod host;
mod http;
mod profile;
mod shutdown;
mod transport;

use anyhow::{Context, Result, bail, ensure};
use config::Config;
use one_core::{app_paths, storage};
use std::{env, path::PathBuf, sync::Arc};

const USAGE: &str = "navop-server [--data-dir DIR] <command>\n\n  init\n  connections import FILE.json\n  tools list\n  tool NAME --json JSON_OR_DASH\n  GROUP OPERATION [--target ID_OR_NAME] [--field value ...]\n  groups: connections, db, mongo, redis, sftp, ssh\n  driver list\n  driver install FILE.tar.gz [--sha256 HEX]\n  driver catalog --file PATH\n  driver install-online ID --file PATH [--sha256 HEX]\n  driver doctor [--probe ID]\n  mcp-http [--bind IP] [--port PORT] --token-file PATH\n  mcp --stdio\n  serve\n\nSet NAVOP_MASTER_KEY_FILE to a private file containing the profile password. Existing profiles otherwise try the remembered desktop key; init requires the key file.";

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
    extension_runtime::set_current_host_version(env!("CARGO_PKG_VERSION"))?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let result = run(&args, paths).await;
    one_core::crypto::lock_runtime();
    result
}

fn parse_http_args<'a>(args: &'a [&'a str]) -> Result<(&'a str, &'a str)> {
    let mut bind = "127.0.0.1";
    let mut token_file = "";
    let mut port: u16;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--bind" => {
                index += 1;
                bind = args.get(index).context("missing bind")?;
            }
            "--token-file" => {
                index += 1;
                token_file = args.get(index).context("missing token file")?;
            }
            "--port" => {
                index += 1;
                port = args.get(index).context("missing port")?.parse()?;
            }
            _ => bail!("unknown HTTP option"),
        }
        index += 1;
    }
    ensure!(!token_file.is_empty(), "missing token file");
    let _ip: std::net::IpAddr = bind.parse()?;
    let _ = port;
    Ok((bind, token_file))
}

fn socket_addr(bind: &str, args: &[&str]) -> Result<std::net::SocketAddr> {
    let ip: std::net::IpAddr = bind.parse()?;
    let port = args
        .iter()
        .position(|a| *a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    Ok(std::net::SocketAddr::new(ip, port))
}

fn ensure_token(token: &str) -> Result<()> {
    let token = token.trim();
    if token.len() < 32
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        anyhow::bail!("MCP HTTP token must be at least 32 ASCII alphanumeric characters");
    }
    Ok(())
}

async fn run(args: &[&str], paths: &app_paths::AppPaths) -> Result<()> {
    match args {
        ["init"] => return profile::init(),
        ["driver", "list"] => return drivers::list(),
        ["driver", "install", file] => return drivers::install(file, None),
        ["driver", "install", file, "--sha256", digest] => {
            return drivers::install(file, Some(digest));
        }
        ["driver", "catalog", "--file", path] => {
            return drivers::remote::catalog(&PathBuf::from(path)).await;
        }
        ["driver", "install-online", id, "--file", path] => {
            return drivers::remote::install(&PathBuf::from(path), id, None).await;
        }
        [
            "driver",
            "install-online",
            id,
            "--file",
            path,
            "--sha256",
            digest,
        ] => return drivers::remote::install(&PathBuf::from(path), id, Some(digest)).await,
        ["driver", "doctor"] => return drivers::doctor(None).await,
        ["driver", "doctor", "--probe", id] => return drivers::doctor(Some(id)).await,
        ["connections", "import", file] => return profile::import(file).await,
        [
            "connections" | "db" | "mongo" | "redis" | "ssh" | "sftp" | "tool",
            _,
            ..,
        ]
        | ["tools", "list"]
        | ["mcp", "--stdio"]
        | ["mcp-http", ..]
        | ["serve"] => (),
        _ => bail!("{USAGE}"),
    }
    let config = Arc::new(Config::load(paths.config_dir())?);
    let mode = config.permission_mode();
    let repo = Arc::new(storage::ConnectionRepository::new(profile::open()?));
    let mut extensions = if config.tools.extensions {
        Some(extensions::ExtensionRuntime::start(
            repo.clone(),
            paths.config_dir(),
        )?)
    } else {
        None
    };
    let source = extensions
        .as_ref()
        .map(extensions::ExtensionRuntime::tool_source);
    let result = async {
        let registry = host::registry(repo, config, source)?;
        match args {
            ["mcp", "--stdio"] => transport::stdio(registry, mode).await,
            ["mcp-http", rest @ ..] => {
                let (bind, token_file) = parse_http_args(rest)?;
                let token = std::fs::read_to_string(&token_file)?;
                ensure_token(&token)?;
                http::serve(
                    public_mcp::protocol::PublicMcpServer::with_tool_registry(registry, mode),
                    socket_addr(bind, rest)?,
                    token.trim().to_string(),
                )
                .await
            }
            ["serve"] => transport::serve(registry, mode, paths).await,
            _ => cli::invoke(registry, mode, args).await,
        }
    }
    .await;
    if let Some(extensions) = &mut extensions {
        extensions.shutdown().await;
    }
    result
}
