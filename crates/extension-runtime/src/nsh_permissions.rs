//! NSH 扩展敏感权限审批与跨启动批准记录。
//!
//! 两个入口共用同一份批准记录（`data_dir/extension-permissions.json`）：
//!
//! - 市场安装对话框已经逐条列出权限并由用户确认，安装成功即写入批准，首次打开
//!   不再重复询问（[`install_approval_request`]，由 `MainExtensionViewHost` 在
//!   安装确认后调用）；
//! - 没有安装审批的扩展（本地复制安装）以及安装对话框没有披露的能力（页面在
//!   `capabilities.json` 里自报的剪贴板）在首次打开时再确认一次。
//!
//! 批准身份 = 扩展 id + 版本 + 排序去重后的高风险权限 + 剪贴板能力，任一字段
//! 变化都需要重新确认；拒绝只影响本次决定，不写入任何批准记录。记录文件损坏时
//! fail-closed，且不会被覆盖。

use std::{
    cell::RefCell,
    collections::BTreeSet,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::{
    RegisteredShellAppContribution,
    extension::manifest::{build_permission_review, load_from_dir, security::PermissionRisk},
    extension_package_layout::package_root,
};

const PERMISSION_FILE_VERSION: u32 = 1;
const PERMISSION_FILE_NAME: &str = "extension-permissions.json";

/// GPUI 主线程共享的批准记录。tab 与 panel 使用同一个实例。
pub type SharedPermissionStore = Rc<RefCell<PermissionStore>>;

/// 一次敏感权限审批的完整身份；任一字段变化都需要重新确认。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRequest {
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
pub struct PermissionStore {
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
        Rc::new(RefCell::new(Self::load_default()))
    }

    /// 打开默认位置的批准记录。安装流程写完文件后需要重新读取时用这个。
    pub fn load_default() -> Self {
        Self::open_at(default_path())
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

    /// 重新读取批准记录。
    ///
    /// 安装流程在别的宿主组件里写盘，共享的 store 实例可能早于那次写入创建；
    /// 打开面板前重新读一次，安装时的同意才会立刻生效。读取失败时同样
    /// fail-closed，不会沿用内存里可能过期的批准。
    pub fn reload(&mut self) {
        match read_approvals(&self.path) {
            Ok(approvals) => {
                self.approvals = approvals;
                self.persistence_error = None;
            }
            Err(error) => {
                let message = format!("{error:#}");
                tracing::warn!(path = %self.path.display(), error = %message, "NSH 扩展权限批准记录不可用，已停止自动授权");
                self.approvals.clear();
                self.persistence_error = Some(message);
            }
        }
    }

    #[doc(hidden)]
    pub fn in_memory() -> Self {
        Self {
            path: std::env::temp_dir().join(format!(
                "navop-permission-test-{}-{}.json",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or_default(),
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

fn default_path() -> PathBuf {
    one_core::app_dirs::data_dir()
        .map(|directory| directory.join(PERMISSION_FILE_NAME))
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("navop")
                .join(PERMISSION_FILE_NAME)
        })
}

/// 把一次已经得到的同意写进批准记录。
///
/// `PermissionStore` 是主线程上的 `Rc<RefCell<_>>`，这里按需单独打开一个实例，
/// 供安装流程（不在 GPUI 主线程上持有 store）写盘。
pub fn record_approval(request: &PermissionRequest) -> Result<()> {
    let mut store = PermissionStore::load_default();
    store.approve(request)
}

/// 从宿主 manifest 与页面实际能力声明构造首次打开时的审批请求。
///
/// manifest 的高风险权限是批准键的一部分；页面声明只用于剪贴板提示，不能
/// 自行扩大 `bundle.rs` 最终授予的能力上限。
pub fn request_for(
    contribution: &RegisteredShellAppContribution,
) -> Result<Option<PermissionRequest>> {
    let manifest_clipboard = declares_clipboard(&contribution.permissions);
    // `clipboard` 是宿主单独审批的 NSH 能力，不是 manifest 的高风险项。
    // 即使旧 manifest 校验器尚不认识这个字面量，也不能因此跳过剪贴板提示。
    let clipboard = manifest_clipboard || page_requests_clipboard(&contribution.entry_path)?;
    build_request(
        &contribution.extension_id,
        &contribution.extension_version,
        &contribution.permissions,
        clipboard,
    )
}

/// 市场安装对话框里已经确认过的权限身份。
///
/// 只用于「安装时已经逐条列出并同意」的路径，因此剪贴板只按 manifest 声明记录：
/// 页面在 `capabilities.json` 里额外自报的能力没有出现在安装对话框里，不能据此
/// 记为已批准，首次打开时仍会确认。
///
/// 返回 `None` 表示安装时没有出现审批对话框（没有高风险权限），不能代替用户同意。
pub fn install_approval_request(staging: &Path) -> Result<Option<PermissionRequest>> {
    let root = package_root(staging)?;
    let manifest = load_from_dir(&root)?;
    let review_permissions = without_clipboard(&manifest.permissions);
    let review = build_permission_review(&review_permissions)?;
    if review.high_risk_count == 0 {
        return Ok(None);
    }
    build_request(
        &manifest.id,
        &manifest.version,
        &manifest.permissions,
        declares_clipboard(&manifest.permissions),
    )
}

fn build_request(
    extension_id: &str,
    extension_version: &str,
    permissions: &[String],
    clipboard: bool,
) -> Result<Option<PermissionRequest>> {
    let review = build_permission_review(&without_clipboard(permissions))
        .map_err(|error| anyhow!("扩展权限声明无效，已阻止打开：{error}"))?;
    let high_risk_permissions = review
        .permissions
        .into_iter()
        .filter(|permission| permission.risk == PermissionRisk::High)
        .map(|permission| permission.raw)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let request = PermissionRequest {
        extension_id: extension_id.to_string(),
        extension_version: extension_version.to_string(),
        high_risk_permissions,
        clipboard,
    };
    Ok(request.needs_approval().then_some(request))
}

fn declares_clipboard(permissions: &[String]) -> bool {
    permissions
        .iter()
        .any(|permission| permission == "clipboard")
}

fn without_clipboard(permissions: &[String]) -> Vec<String> {
    permissions
        .iter()
        .filter(|permission| permission.as_str() != "clipboard")
        .cloned()
        .collect()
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
    fn reload_picks_up_approvals_written_after_the_store_was_created() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(PERMISSION_FILE_NAME);
        let request = high_risk_request(directory.path());
        let mut store = PermissionStore::open_at(path.clone());
        assert!(!store.is_approved(&request));

        // 安装流程用另一个 store 实例写盘（`record_approval` 打开的是默认
        // 路径），共享实例必须显式 reload 才能看到新的批准。
        let mut installer = PermissionStore::open_at(path.clone());
        installer.approve(&request).unwrap();
        assert!(!store.is_approved(&request));
        store.reload();
        assert!(store.is_approved(&request));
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

    #[test]
    fn install_approval_skips_extensions_without_high_risk_permissions() {
        // 没有高风险权限时安装不会弹审批对话框，不能替用户写下同意。
        let request = build_request("dev.example.tool", "1.0.0", &[], false).unwrap();
        assert!(request.is_none());
    }

    #[test]
    fn install_approval_matches_first_open_identity() {
        let directory = tempfile::tempdir().unwrap();
        // 安装对话框披露的是 manifest 权限，首次打开审批也基于同一组权限：
        // 两边构造出的身份必须一致，安装时的同意才对首次打开生效。
        let install = build_request(
            "dev.example.tool",
            "1.0.0",
            &[
                "net:tcp:*:443".to_string(),
                "fs:read:~".to_string(),
                "clipboard".to_string(),
            ],
            true,
        )
        .unwrap()
        .unwrap();
        let opened = request_for(&contribution(
            directory.path(),
            "1.0.0",
            &["fs:read:~", "clipboard", "net:tcp:*:443"],
        ))
        .unwrap()
        .unwrap();
        assert_eq!(install, opened);

        let mut store = PermissionStore::open_at(directory.path().join(PERMISSION_FILE_NAME));
        store.approve(&install).unwrap();
        assert!(store.is_approved(&opened));
    }
}
