//! 文件传输的发布安全合同：能力声明、覆盖策略，以及替换失败后的结构化错误。
//!
//! SFTP、SCP、FTP 三条后端对「同目录 rename 是否原子」和「是否先写暂存文件」
//! 的能力并不相同。上层需要在覆盖已有文件之前知道这些能力：后端不能原子
//! 替换时，默认拒绝覆盖，而不是悄悄退化成「先删后写」。

use std::fmt;

/// 后端对「暂存 → 发布」写入方式的能力声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferCapabilities {
    /// 同一目录内的 rename 可以原子完成，且不会先删除原目标。
    pub atomic_rename: bool,
    /// 写入路径先落唯一暂存文件，完整写入后才发布到最终路径。
    pub staged_publish: bool,
}

impl TransferCapabilities {
    /// 支持“暂存 + 原子 rename”的后端。
    pub const ATOMIC: Self = Self {
        atomic_rename: true,
        staged_publish: true,
    };

    /// 只能直接写最终路径、或 rename 不可靠的后端。
    pub const UNRELIABLE: Self = Self {
        atomic_rename: false,
        staged_publish: false,
    };

    /// 覆盖已有目标是否安全：两步都必须成立。`rename` 不可靠时先发布到
    /// 目标再从备份恢复，仍可能留下「目标缺失」窗口。
    pub fn can_replace_atomically(self) -> bool {
        self.atomic_rename && self.staged_publish
    }
}

/// 覆盖已有目标时的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwritePolicy {
    /// 后端可原子替换，允许覆盖原目标。
    Allow,
    /// 后端无法可靠原子替换：默认拒绝覆盖，必须调用方显式放行。
    Refuse,
}

impl OverwritePolicy {
    /// 后端能力允许覆盖时放行，否则拒绝。
    pub fn for_capabilities(capabilities: TransferCapabilities) -> Self {
        if capabilities.can_replace_atomically() {
            Self::Allow
        } else {
            Self::Refuse
        }
    }

    pub fn allows_overwrite(self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// 替换远端文件失败的分类。调用方据此决定错误文案与恢复提示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteReplaceFailure {
    /// 原目标完好、只是发布没有成功（服务器拒绝替换且已自动恢复）。
    PublishFailed,
    /// 目标已缺失（或恢复失败）：原内容只剩 `recovery_path` 一份。
    TargetMissing,
    /// 取消或错误发生在数据阶段，原目标从未被改动。
    TransferUnpublished,
}

/// 发布失败后的结构化错误。
///
/// 单纯的字符串错误无法让调用方判断「目标现在到底存不存在」。`target_missing`
/// 为 true 时，原内容仍保留在 `recovery_path`，调用方可以据此提示人工恢复；
/// `staged_path` 是未能清理的暂存路径。
#[derive(Debug)]
pub struct RemoteReplaceError {
    message: String,
    failure: RemoteReplaceFailure,
    recovery_path: Option<String>,
    staged_path: Option<String>,
}

impl RemoteReplaceError {
    /// 目标已缺失（或恢复失败）：原内容只剩 `recovery_path` 一份。
    pub fn recovery_failure(message: String, recovery_path: String, staged_path: String) -> Self {
        Self {
            message,
            failure: RemoteReplaceFailure::TargetMissing,
            recovery_path: Some(recovery_path),
            staged_path: Some(staged_path),
        }
    }

    /// 原目标完好、只是发布没有成功（例如服务器拒绝替换且已自动恢复）。
    pub fn publish_failed(message: String, staged_path: Option<String>) -> Self {
        Self {
            message,
            failure: RemoteReplaceFailure::PublishFailed,
            recovery_path: None,
            staged_path,
        }
    }

    /// 返回失败时最终目标是否缺失（原内容只保留在恢复路径上）。
    pub fn target_missing(&self) -> bool {
        self.failure == RemoteReplaceFailure::TargetMissing
    }

    /// 原内容当前所在的路径；恢复到原目标失败时才有值。
    pub fn recovery_path(&self) -> Option<&str> {
        self.recovery_path.as_deref()
    }

    /// 未能清理的暂存文件路径。
    pub fn staged_path(&self) -> Option<&str> {
        self.staged_path.as_deref()
    }

    /// 失败的分类。
    pub fn failure(&self) -> RemoteReplaceFailure {
        self.failure
    }
}

impl fmt::Display for RemoteReplaceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RemoteReplaceError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_gate_atomic_overwrite() {
        assert_eq!(
            OverwritePolicy::for_capabilities(TransferCapabilities::ATOMIC),
            OverwritePolicy::Allow
        );
        assert_eq!(
            OverwritePolicy::for_capabilities(TransferCapabilities::UNRELIABLE),
            OverwritePolicy::Refuse
        );
        // 缺少任意一半能力都不能声明为原子覆盖。
        assert!(
            !TransferCapabilities {
                atomic_rename: true,
                staged_publish: false
            }
            .can_replace_atomically()
        );
    }

    #[test]
    fn recovery_failure_exposes_target_state() {
        let error = RemoteReplaceError::recovery_failure(
            "publish failed; original remains at /srv/.a.navop-backup-x".to_string(),
            "/srv/.a.navop-backup-x".to_string(),
            "/srv/.a.navop-part-y".to_string(),
        );

        assert!(error.target_missing());
        assert_eq!(error.recovery_path(), Some("/srv/.a.navop-backup-x"));
        assert_eq!(error.staged_path(), Some("/srv/.a.navop-part-y"));
        assert!(error.to_string().contains("original remains at"));
    }
}
