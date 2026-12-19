//! 远程文件客户端选择：SCP 会话在远端不支持 scp 时自动退回 SFTP。
//!
//! 为什么要整体退回、而不是只把传输换掉：SCP 的目录浏览走远端 shell（`ls`），
//! 而 SFTP 子系统通常落在另一个受限根目录上（JumpServer 等堡垒机就是如此），
//! 两者混用会出现「列表里看得到的文件传不下来」。因此一旦远端明确不支持
//! scp，浏览与传输一起换成同一 SSH 连接上的 SFTP 会话。

use anyhow::Result;
use scp::{ScpCapability, ScpClient};
use sftp::{RemoteFileClient, RusshSftpClient};
use ssh::SshSessionManager;

/// 一次远程文件会话：建好的客户端，以及退回 SFTP 时的原因。
pub struct RemoteFileSession {
    client: Box<dyn RemoteFileClient>,
    sftp_fallback_reason: Option<String>,
}

impl RemoteFileSession {
    /// 拆出客户端与退回原因，便于调用方保存共享客户端并提示用户。
    pub fn into_parts(self) -> (Box<dyn RemoteFileClient>, Option<String>) {
        (self.client, self.sftp_fallback_reason)
    }

    /// 退回 SFTP 的原因；`None` 表示会话就是 SCP 本身。
    pub fn sftp_fallback_reason(&self) -> Option<&str> {
        self.sftp_fallback_reason.as_deref()
    }
}

/// 建立 SCP 会话；远端不支持 scp 命令时退回同一 SSH 连接上的 SFTP 子系统。
///
/// 远端不支持 scp 的典型场景：JumpServer/Koko 等堡垒机只开放 `sftp` 子系统、
/// Windows OpenSSH 未安装 `scp`、精简化容器镜像缺少 openssh-client。
pub async fn connect_scp_session(manager: SshSessionManager) -> Result<RemoteFileSession> {
    let reason = match ScpClient::connect_with_manager(manager.clone()).await {
        Ok(client) => match fallback_reason(client.capability(), client.unsupported_reason()) {
            None => {
                return Ok(RemoteFileSession {
                    client: Box::new(client),
                    sftp_fallback_reason: None,
                });
            }
            Some(reason) => reason,
        },
        // 探测本身失败（网关拒绝执行、远端 exec 受限）时也退回 SFTP：
        // SFTP 子系统与 exec 通道是两条独立通路，能救回来就不该让用户看到错误。
        Err(error) => format!("无法探测远端 scp 能力：{error:#}"),
    };

    tracing::warn!(
        reason = %reason,
        "远端不支持 scp，改用同一 SSH 连接的 SFTP 子系统"
    );
    let client = manager.client().await?;
    let sftp = RusshSftpClient::connect_with_client(client).await?;
    Ok(RemoteFileSession {
        client: Box::new(sftp),
        sftp_fallback_reason: Some(reason),
    })
}

/// 远端不支持 scp 时的缺省原因文案。
pub(crate) const DEFAULT_FALLBACK_REASON: &str = "远端不支持 scp 命令";

/// 依据能力探测结果判断是否需要退回 SFTP，并给出要提示用户的原因。
///
/// 探测结论只有「能用」与「不能用」两种：能用就保持 SCP；
/// 不能用时优先采用探测阶段得到的具体原因（例如堡垒机回的字面量拒绝）。
pub(crate) fn fallback_reason(
    capability: ScpCapability,
    unsupported_reason: Option<&str>,
) -> Option<String> {
    if capability.available {
        return None;
    }
    Some(
        unsupported_reason
            .unwrap_or(DEFAULT_FALLBACK_REASON)
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capability(available: bool) -> ScpCapability {
        ScpCapability {
            force_legacy: false,
            available,
        }
    }

    #[test]
    fn available_scp_keeps_the_scp_session() {
        assert_eq!(fallback_reason(capability(true), None), None);
        assert_eq!(
            fallback_reason(capability(true), Some("随便什么原因")),
            None
        );
    }

    #[test]
    fn unavailable_scp_returns_the_detected_reason() {
        assert_eq!(
            fallback_reason(
                capability(false),
                Some("远端（堡垒机或 SFTP 网关）不支持 scp 命令")
            ),
            Some("远端（堡垒机或 SFTP 网关）不支持 scp 命令".to_string())
        );
    }

    #[test]
    fn unavailable_scp_without_reason_uses_the_default_text() {
        assert_eq!(
            fallback_reason(capability(false), None),
            Some(DEFAULT_FALLBACK_REASON.to_string())
        );
    }
}
