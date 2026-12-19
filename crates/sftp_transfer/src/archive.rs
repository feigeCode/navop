use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use sftp::{ProgressCallback, RemoteFileClient, TransferCancelled};
use ssh::{ChannelEvent, SshChannel, SshSessionManager};
use tokio::time::MissedTickBehavior;

use super::{SftpArchiveEntry, SftpUploadConnection, provider::connect_remote};

const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);

struct RemoteCommandOutput {
    stderr: String,
    exit_status: u32,
}

/// Create an archive on the SSH server, download it, then remove the temporary
/// server-side file. SFTP itself has no archive operation, so this follows the
/// same approach as Cyberduck's SFTP "Compress" feature and uses the configured
/// SSH connection to invoke `tar`.
pub(crate) async fn download_remote_archive(
    source: SftpUploadConnection,
    transfer_id: u64,
    remote_dir: &str,
    entries: &[SftpArchiveEntry],
    local_path: &Path,
    cancelled: Arc<AtomicBool>,
    progress: ProgressCallback,
) -> Result<()> {
    ensure_not_cancelled(&cancelled)?;
    let remote_archive_name = remote_archive_name(transfer_id);
    let remote_archive_path = join_remote_path(remote_dir, &remote_archive_name);
    let command = build_remote_archive_command(remote_dir, &remote_archive_path, entries)?;
    let command_session = command_session(&source)?;

    if let Err(error) = exec_remote_command_with_cancel(command_session, &command, &cancelled).await
    {
        cleanup_remote_archive(source, &remote_archive_path).await;
        return Err(error);
    }
    ensure_not_cancelled(&cancelled)?;

    let mut client = match connect_remote(source.clone()).await {
        Ok(client) => client,
        Err(error) => {
            cleanup_remote_archive(source, &remote_archive_path).await;
            return Err(error);
        }
    };

    let local_path = local_path.to_string_lossy().into_owned();
    let download_result = client
        .download_with_progress(&remote_archive_path, &local_path, cancelled, progress)
        .await;
    if let Err(error) = client.delete(&remote_archive_path, false).await {
        tracing::warn!(
            remote_path = %remote_archive_path,
            error = %error,
            "failed to remove temporary server-side archive after download"
        );
    }
    download_result
}

fn remote_archive_name(transfer_id: u64) -> String {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!(".navop-download-{transfer_id}-{nonce}.tar.gz")
}

fn build_remote_archive_command(
    remote_dir: &str,
    remote_archive_path: &str,
    entries: &[SftpArchiveEntry],
) -> Result<String> {
    if entries.is_empty() {
        bail!("remote archive download requires at least one selected item");
    }
    let names = entries
        .iter()
        .map(|entry| {
            if !sftp::is_valid_remote_entry_name(&entry.archive_path) {
                bail!(
                    "refusing unsafe remote archive entry name: {:?}",
                    entry.archive_path
                );
            }
            Ok(shell_quote(&entry.archive_path))
        })
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    let directory = shell_quote(remote_dir);
    let archive = shell_quote(remote_archive_path);
    Ok(format!(
        "command -v tar >/dev/null 2>&1 || {{ printf '%s\\n' \
'required remote command not found: tar' >&2; exit 127; }}; \
cd {directory} && tar -czf {archive} -- {names}"
    ))
}

fn command_session(source: &SftpUploadConnection) -> Result<Arc<SshSessionManager>> {
    match source {
        SftpUploadConnection::SessionManager(session_manager) => Ok(session_manager.clone()),
        SftpUploadConnection::Scp(session_manager) => Ok(session_manager.clone()),
        SftpUploadConnection::Config(config) => {
            Ok(Arc::new(SshSessionManager::new(config.clone())))
        }
        SftpUploadConnection::Ftp(_) => bail!(
            "server-side archive download requires SFTP; FTP does not support remote command execution"
        ),
    }
}

async fn cleanup_remote_archive(source: SftpUploadConnection, remote_archive_path: &str) {
    let Ok(mut client) = connect_remote(source).await else {
        return;
    };
    if let Err(error) = client.delete(remote_archive_path, false).await {
        tracing::warn!(
            remote_path = %remote_archive_path,
            error = %error,
            "failed to clean up temporary server-side archive"
        );
    }
}

async fn exec_remote_command_with_cancel(
    session_manager: Arc<SshSessionManager>,
    command: &str,
    cancelled: &AtomicBool,
) -> Result<RemoteCommandOutput> {
    let mut channel = session_manager.open_channel().await?;
    channel.exec(command).await?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = None;
    let mut cancel_poll = tokio::time::interval(CANCEL_POLL_INTERVAL);
    cancel_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = cancel_poll.tick() => {
                if cancelled.load(Ordering::Relaxed) {
                    let _ = channel.close().await;
                    return Err(TransferCancelled.into());
                }
            }
            event = channel.recv() => {
                let Some(event) = event else {
                    break;
                };
                match event {
                    ChannelEvent::Data(data) => stdout.extend(data),
                    ChannelEvent::ExtendedData { data, .. } => stderr.extend(data),
                    ChannelEvent::ExitStatus(status) => exit_status = Some(status),
                    ChannelEvent::ExitSignal {
                        signal_name,
                        error_message,
                    } => {
                        let _ = channel.close().await;
                        bail!("remote archive command failed with signal {signal_name}: {error_message}");
                    }
                    ChannelEvent::Eof => continue,
                    ChannelEvent::Close => break,
                }
            }
        }
    }

    let _ = channel.close().await;
    let Some(exit_status) = exit_status else {
        bail!("remote archive command closed without reporting an exit status");
    };
    let output = RemoteCommandOutput {
        stderr: String::from_utf8_lossy(&stderr).to_string(),
        exit_status,
    };
    if output.exit_status != 0 {
        bail!(
            "remote archive command exited with status {}: {}",
            output.exit_status,
            output.stderr.trim()
        );
    }
    drop(stdout);
    Ok(output)
}

fn join_remote_path(base: &str, name: &str) -> String {
    if base == "." || base.is_empty() {
        name.to_string()
    } else if base == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", base.trim_end_matches('/'), name)
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn ensure_not_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(TransferCancelled.into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> SftpArchiveEntry {
        SftpArchiveEntry {
            remote_path: format!("/srv/files/{name}"),
            archive_path: name.to_string(),
            size: 0,
            is_dir: false,
        }
    }

    #[test]
    fn builds_server_side_tar_gz_command_with_safe_quoting() {
        let command = build_remote_archive_command(
            "/srv/it's ready",
            "/srv/it's ready/.navop-download-7.tar.gz",
            &[entry("report.txt"), entry("-leading-dash")],
        )
        .unwrap();

        assert!(command.contains("command -v tar"));
        assert!(command.contains("cd '/srv/it'\"'\"'s ready'"));
        assert!(command.contains("tar -czf '/srv/it'\"'\"'s ready/.navop-download-7.tar.gz'"));
        assert!(command.contains("-- 'report.txt' '-leading-dash'"));
    }

    #[test]
    fn rejects_empty_or_unsafe_archive_entries() {
        assert!(build_remote_archive_command("/srv", "/srv/a.tar.gz", &[]).is_err());
        assert!(
            build_remote_archive_command("/srv", "/srv/a.tar.gz", &[entry("../outside.txt")])
                .is_err()
        );
    }

    #[test]
    fn ftp_connections_cannot_run_server_side_archive_commands() {
        let source = SftpUploadConnection::Ftp(ftp::FtpConnectConfig {
            host: "127.0.0.1".to_string(),
            port: 21,
            username: "user".to_string(),
            password: String::new(),
            passive_mode: true,
            use_tls: false,
            connect_timeout: None,
        });
        assert!(command_session(&source).is_err());
    }

    #[test]
    fn temporary_archive_is_hidden_unique_and_uses_tar_gz() {
        let name = remote_archive_name(42);
        assert!(name.starts_with(".navop-download-42-"));
        assert!(name.ends_with(".tar.gz"));
    }
}
