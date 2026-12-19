//! 手工验证用的小工具：连真实 sshd，跑一遍 SCP 模式的主要操作。
//!
//! 用法：
//! ```text
//! SCP_PORT=2222 SCP_USER=$USER SCP_KEY=/tmp/sshdtest/user_key \
//! SCP_REMOTE=/tmp/scptest/big/data.json SCP_LOCAL=/tmp/scptest/out2/data.json \
//! cargo run -p scp --example scp_probe
//! ```

use anyhow::{Context, Result};
use scp::ScpClient;
use sftp::{RemoteFileClient, TransferProgress};
use ssh::{HostKeyVerifier, SshAuth, SshConnectConfig};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() -> Result<()> {
    let port: u16 = std::env::var("SCP_PORT")
        .unwrap_or_else(|_| "2222".to_string())
        .parse()?;
    let username = std::env::var("SCP_USER").context("需要 SCP_USER")?;
    let key_path = std::env::var("SCP_KEY").context("需要 SCP_KEY")?;
    let remote = std::env::var("SCP_REMOTE").context("需要 SCP_REMOTE")?;
    let local = std::env::var("SCP_LOCAL").unwrap_or_else(|_| "/tmp/scp_probe_download".into());

    let config = SshConnectConfig {
        host: "127.0.0.1".to_string(),
        port,
        username,
        auth: SshAuth::PrivateKey {
            key_path,
            passphrase: None,
            certificate_path: None,
        },
        timeout: Some(Duration::from_secs(10)),
        keepalive_interval: None,
        keepalive_max: None,
        jump_server: None,
        proxy: None,
        keyboard_interactive_responder: None,
        host_key_verifier: HostKeyVerifier::insecure(),
        x11_forwarding: false,
        allow_legacy_algorithms: false,
        forward_agent: false,
        agent_identities: Vec::new(),
        proxy_command: None,
    };

    let started = Instant::now();
    let mut client = ScpClient::connect(config).await?;
    println!(
        "connect ok in {:?}, capability = {:?}",
        started.elapsed(),
        client.capability()
    );

    let parent = match remote.rfind('/') {
        Some(index) => &remote[..index],
        None => ".",
    };
    match client.list_dir(parent).await {
        Ok(entries) => println!("list_dir({parent}) -> {} 项", entries.len()),
        Err(error) => println!("list_dir({parent}) 失败: {error:#}"),
    }

    for round in 1..=2 {
        let target = format!("{local}.{round}");
        std::fs::create_dir_all(
            std::path::Path::new(&target)
                .parent()
                .unwrap_or(std::path::Path::new("/tmp")),
        )?;
        let started = Instant::now();
        match client
            .download_with_progress(
                &remote,
                &target,
                Arc::new(AtomicBool::new(false)),
                Box::new(|_: TransferProgress| {}),
            )
            .await
        {
            Ok(()) => {
                let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                println!(
                    "第 {round} 次下载 ok，{size} 字节，{:?}，capability = {:?}",
                    started.elapsed(),
                    client.capability()
                );
            }
            Err(error) => println!("第 {round} 次下载失败: {error:#}"),
        }
    }

    client.disconnect().await?;
    println!("done");
    Ok(())
}
