//! NSH 扩展首次打开的敏感权限审批与跨启动批准记录。
//!
//! 市场安装审批覆盖不了本地复制安装的扩展；这里把「是否已批准」与「本次
//! 打开是否直接装载」分开，拒绝只影响本次决定，不写入任何批准记录。

use std::{
    cell::RefCell,
    collections::BTreeSet,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result, anyhow, bail};
use extension_runtime::{
    RegisteredShellAppContribution,
    extension::manifest::{build_permission_review, security::PermissionRisk},
};
use serde::{Deserialize, Serialize};

const PERMISSION_FILE_VERSION: u32 = 1;
const PERMISSION_FILE_NAME: &str = "extension-permissions.json";

/// 全宿主共享的批准记录。GPUI 主线程上的 tab 与 panel 使用同一个实例。
pub(crate) type SharedPermissionStore = Rc<RefCell<PermissionStore>>;

/// 一次敏感权限审批的完整身份；任一字段变化都需要重新确认。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PermissionRequest {
    pub extension_id: String,
    pub extension_version: String,
    /// 排序、去重后的 manifest 高风险权限原文。
    pub high_risk_permissions: Vec<String>,
    /// 页面请求系统剪贴板读写能力。
    pub clipboard: bool,
}

impl PermissionRequest {
    pub fn needs_approval(&self) -> bool {
        self.clipboard || !self.high_risk_permissions.is_empty()
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PermissionFile {
    version: u32,
    approvals: Vec<PermissionRequest>,
}

/// 已持久化的批准记录。损坏文件保留并阻止覆盖，避免把未知状态当成已批准。
pub(crate) struct PermissionStore {
    path: PathBuf,
    approvals: BTreeSet<PermissionIdentity>,
    persistence_error: Option<String>,
}

/// 用可排序的身份字段存放记录，避免依赖 JSON 数组顺序。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PermissionIdentity {
    extension_id: String,
    extension_version: String,
    high_risk_permissions: Vec<String>,
    clipboard: bool,
}

impl From<PermissionRequest> for PermissionIdentity {
    fn from(request: PermissionRequest) -> Self {
        Self {
            extension_id: request.extension_id,
            extension_version: request.extension_version,
            high_risk_permissions: request.high_risk_permissions,
            clipboard: request.clipboard,
        }
    }
}

impl From<PermissionIdentity> for PermissionRequest {
    fn from(identity: PermissionIdentity) -> Self {
        Self {
            extension_id: identity.extension_id,
            extension_version: identity.extension_version,
            high_risk_permissions: identity.high_risk_permissions,
            clipboard: identity.clipboard,
        }
    }
}

impl PermissionStore {
    /// 生产启动时打开批准记录；文件缺失只是尚无批准，损坏则 fail-closed。
    pub fn open() -> SharedPermissionStore {
        let path = one_core::app_dirs::data_dir()
            .map(|directory| directory.join(PERMISSION_FILE_NAME))
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("navop")
                    .join(PERMISSION_FILE_NAME)
            });
        Rc::new(RefCell::new(Self::open_at(path)))
    }

    fn open_at(path: PathBuf) -> Self {
        match read_approvals(&path) {
            Ok(approvals) => Self {
                path,
                approvals,
                persistence_error: None,
            },
            Err(error) => {
                let message = format!("{error:#}");
                tracing::warn!(path = %path.display(), error = %message, "NSH 扩展权限批准记录不可用，已停止自动授权");
                Self {
                    path,
                    approvals: BTreeSet::new(),
                    persistence_error: Some(message),
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn in_memory() -> Self {
        Self {
            path: std::env::temp_dir().join(format!(
                "navop-permission-test-{}-{}.json",
                std::process::id(),
                uuid::Uuid::new_v4()
            )),
            approvals: BTreeSet::new(),
            persistence_error: None,
        }
    }

    pub fn is_approved(&self, request: &PermissionRequest) -> bool {
        request.needs_approval()
            && self.persistence_error.is_none()
            && self
                .approvals
                .contains(&PermissionIdentity::from(request.clone()))
    }

    /// 只允许 UI 的「允许」分支调用；拒绝路径不得调用本方法。
    pub fn approve(&mut self, request: &PermissionRequest) -> Result<()> {
        if !request.needs_approval() {
            return Ok(());
        }
        if let Some(error) = &self.persistence_error {
            bail!("扩展权限批准记录不可用，不能授权：{error}");
        }

        // 同一扩展只保留当前身份；旧版本或旧权限集合不再隐式匹配。
        self.approvals
            .retain(|approval| approval.extension_id != request.extension_id);
        self.approvals
            .insert(PermissionIdentity::from(request.clone()));
        if let Err(error) = self.persist() {
            self.approvals
                .retain(|approval| approval.extension_id != request.extension_id);
            return Err(error);
        }
        Ok(())
    }

    fn persist(&self) -> Result<()> {
        let file = PermissionFile {
            version: PERMISSION_FILE_VERSION,
            approvals: self
                .approvals
                .iter()
                .cloned()
                .map(PermissionRequest::from)
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&file).context("序列化 NSH 扩展权限批准记录失败")?;
        atomic_write(&self.path, &bytes).with_context(|| {
            format!(
                "保存 NSH 扩展权限批准记录失败（{}），扩展未启动",
                self.path.display()
            )
        })
    }
}

/// 从宿主 manifest 与页面实际能力声明构造审批请求。
///
/// manifest 的高风险权限是批准键的一部分；页面声明只用于剪贴板提示，不能
/// 自行扩大 `bundle.rs` 最终授予的能力上限。
pub(super) fn request_for(
    contribution: &RegisteredShellAppContribution,
) -> Result<Option<PermissionRequest>> {
    // `clipboard` 是宿主单独审批的 NSH 能力，不是 manifest 的高风险项。
    // 即使旧 manifest 校验器尚不认识这个字面量，也不能因此跳过剪贴板提示。
    let manifest_clipboard = contribution
        .permissions
        .iter()
        .any(|permission| permission == "clipboard");
    let review_permissions = contribution
        .permissions
        .iter()
        .filter(|permission| permission.as_str() != "clipboard")
        .cloned()
        .collect::<Vec<_>>();
    let review = build_permission_review(&review_permissions)
        .map_err(|error| anyhow!("扩展权限声明无效，已阻止打开：{error}"))?;
    let high_risk_permissions = review
        .permissions
        .into_iter()
        .filter(|permission| permission.risk == PermissionRisk::High)
        .map(|permission| permission.raw)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let clipboard = manifest_clipboard || page_requests_clipboard(&contribution.entry_path)?;
    let request = PermissionRequest {
        extension_id: contribution.extension_id.clone(),
        extension_version: contribution.extension_version.clone(),
        high_risk_permissions,
        clipboard,
    };
    Ok(request.needs_approval().then_some(request))
}

/// 与 bundle 的诊断读取保持同一入口优先级，但审批输入解析失败不能静默忽略。
fn page_requests_clipboard(entry: &Path) -> Result<bool> {
    let Some(parent) = entry.parent() else {
        return Ok(false);
    };
    let capabilities_path = parent.join("capabilities.json");
    if capabilities_path.is_file() {
        let value = read_json(&capabilities_path)?;
        return Ok(value.get("clipboard").and_then(serde_json::Value::as_bool) == Some(true));
    }
    let nsh_path = parent.join("nsh.json");
    if !nsh_path.is_file() {
        return Ok(false);
    }
    let value = read_json(&nsh_path)?;
    Ok(value
        .get("capabilities")
        .and_then(|capabilities| capabilities.get("clipboard"))
        .and_then(serde_json::Value::as_bool)
        == Some(true))
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    let bytes = std::fs::read(path).with_context(|| format!("读取 {} 失败", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("解析 {} 失败，已阻止打开", path.display()))
}

fn read_approvals(path: &Path) -> Result<BTreeSet<PermissionIdentity>> {
    if !path.exists() {
        return Ok(BTreeSet::new());
    }
    let bytes = std::fs::read(path)
        .with_context(|| format!("读取 NSH 扩展权限批准记录失败（{}）", path.display()))?;
    let file: PermissionFile = serde_json::from_slice(&bytes)
        .with_context(|| format!("NSH 扩展权限批准记录损坏（{}）", path.display()))?;
    if file.version != PERMISSION_FILE_VERSION {
        bail!(
            "NSH 扩展权限批准记录版本 {} 不受支持（{}）",
            file.version,
            path.display()
        );
    }
    Ok(file
        .approvals
        .into_iter()
        .map(PermissionIdentity::from)
        .collect())
}

/// 同目录临时文件 + 原子替换；临时文件由 tempfile 安全创建并在失败时清理。
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("权限记录路径缺少父目录"))?;
    std::fs::create_dir_all(parent).context("创建 NSH 扩展权限记录目录失败")?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).context("创建权限记录临时文件失败")?;
    temporary
        .write_all(bytes)
        .context("写入权限记录临时文件失败")?;
    temporary
        .as_file()
        .sync_all()
        .context("同步权限记录临时文件失败")?;
    temporary
        .persist(path)
        .map_err(|error| anyhow!(error.error))
        .context("原子替换 NSH 扩展权限批准记录失败")?;
    #[cfg(unix)]
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .context("同步 NSH 扩展权限记录目录失败")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    fn contribution(
        root: &Path,
        version: &str,
        permissions: &[&str],
    ) -> RegisteredShellAppContribution {
        RegisteredShellAppContribution {
            extension_id: "dev.example.tool".into(),
            extension_version: version.into(),
            title: "Example Tool".into(),
            description: None,
            icon_path: None,
            extension_root: root.into(),
            entry_path: root.join("index.js"),
            category: None,
            keywords: Vec::new(),
            backends: BTreeMap::new(),
            modules: BTreeSet::new(),
            permissions: permissions
                .iter()
                .map(|permission| (*permission).into())
                .collect(),
            shell_api_version: "2".into(),
            required_nsh_version: None,
        }
    }

    fn high_risk_request(root: &Path) -> PermissionRequest {
        request_for(&contribution(
            root,
            "1.0.0",
            &["fs:read:~", "net:tcp:*:443"],
        ))
        .unwrap()
        .unwrap()
    }

    #[test]
    fn first_open_requires_approval_and_approval_survives_reload() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(PERMISSION_FILE_NAME);
        let request = high_risk_request(directory.path());
        let mut store = PermissionStore::open_at(path.clone());

        assert!(request.needs_approval());
        assert!(!store.is_approved(&request));
        store.approve(&request).unwrap();
        assert!(store.is_approved(&request));

        let reloaded = PermissionStore::open_at(path);
        assert!(reloaded.is_approved(&request));
    }

    #[test]
    fn version_or_permission_change_invalidates_approval() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = PermissionStore::open_at(directory.path().join(PERMISSION_FILE_NAME));
        let request = high_risk_request(directory.path());
        store.approve(&request).unwrap();

        let new_version = request_for(&contribution(
            directory.path(),
            "1.0.1",
            &["fs:read:~", "net:tcp:*:443"],
        ))
        .unwrap()
        .unwrap();
        assert!(!store.is_approved(&new_version));

        let new_permissions = request_for(&contribution(
            directory.path(),
            "1.0.0",
            &["fs:read:~", "fs:write:~/Documents", "net:tcp:*:443"],
        ))
        .unwrap()
        .unwrap();
        assert!(!store.is_approved(&new_permissions));
    }

    #[test]
    fn permission_order_does_not_change_identity() {
        let directory = tempfile::tempdir().unwrap();
        let first = request_for(&contribution(
            directory.path(),
            "1.0.0",
            &["net:tcp:*:443", "fs:read:~"],
        ))
        .unwrap()
        .unwrap();
        let second = request_for(&contribution(
            directory.path(),
            "1.0.0",
            &["fs:read:~", "net:tcp:*:443"],
        ))
        .unwrap()
        .unwrap();
        assert_eq!(first, second);
        assert!(
            first
                .high_risk_permissions
                .windows(2)
                .all(|pair| pair[0] < pair[1])
        );
    }

    #[test]
    fn normal_permissions_do_not_require_approval() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            request_for(&contribution(directory.path(), "1.0.0", &["ui:notify"])).unwrap(),
            None
        );
        assert_eq!(
            request_for(&contribution(directory.path(), "1.0.0", &[])).unwrap(),
            None
        );
    }

    #[test]
    fn clipboard_requires_approval_even_without_high_risk_permissions() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("capabilities.json"),
            r#"{"clipboard":true}"#,
        )
        .unwrap();
        let request = request_for(&contribution(directory.path(), "1.0.0", &[]))
            .unwrap()
            .unwrap();
        assert!(request.clipboard);
        assert!(request.high_risk_permissions.is_empty());
        assert!(!PermissionStore::in_memory().is_approved(&request));
    }

    #[test]
    fn manifest_clipboard_requires_approval_and_participates_in_identity() {
        let directory = tempfile::tempdir().unwrap();
        let clipboard = request_for(&contribution(directory.path(), "1.0.0", &["clipboard"]))
            .unwrap()
            .unwrap();
        assert!(clipboard.clipboard);
        assert!(clipboard.high_risk_permissions.is_empty());

        let mut store = PermissionStore::open_at(directory.path().join(PERMISSION_FILE_NAME));
        store.approve(&clipboard).unwrap();
        let without_clipboard = PermissionRequest {
            clipboard: false,
            ..clipboard
        };
        assert!(!store.is_approved(&without_clipboard));
    }

    #[test]
    fn rejection_does_not_create_an_approval_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(PERMISSION_FILE_NAME);
        let request = high_risk_request(directory.path());
        let store = PermissionStore::open_at(path.clone());

        // UI 的取消分支只丢弃本次决定，不调用 approve。
        drop(store);
        assert!(!path.exists());
        assert!(!PermissionStore::open_at(path).is_approved(&request));
    }

    #[test]
    fn damaged_file_fails_closed_and_is_not_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(PERMISSION_FILE_NAME);
        std::fs::write(&path, b"not-json").unwrap();
        let request = high_risk_request(directory.path());
        let mut store = PermissionStore::open_at(path.clone());

        assert!(!store.is_approved(&request));
        assert!(store.approve(&request).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"not-json");
    }
}
