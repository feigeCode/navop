//! 新增可同步类型的明文载荷与加解密
//!
//! 沿用现有信封：`明文 JSON → AES-256-GCM（主密钥）→ base64(nonce+ciphertext)`，
//! checksum 取明文的 SHA-256。所有载荷都带 `format_version`，便于后续演进。

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::cloud_sync::models::{CloudSyncData, data_type};
use crate::cloud_sync::service::{CloudSyncService, SyncError};

/// 载荷格式版本
pub const PAYLOAD_FORMAT_VERSION: u32 = 1;

fn default_format_version() -> u32 {
    PAYLOAD_FORMAT_VERSION
}

pub trait SupportedPayload {
    const SUPPORTED_FORMAT_VERSION: u32;
}

pub fn validate_payload_version(
    value: &serde_json::Value,
    supported: u32,
) -> Result<(), SyncError> {
    let found = value
        .get("format_version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(PAYLOAD_FORMAT_VERSION as u64) as u32;
    if found > supported {
        return Err(SyncError::UnsupportedPayloadVersion { found, supported });
    }
    Ok(())
}

pub fn is_unsupported_payload_version(error: &SyncError) -> bool {
    matches!(error, SyncError::UnsupportedPayloadVersion { .. })
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 加密一个明文载荷为云端记录
pub fn build_record(
    service: &CloudSyncService,
    record_type: &str,
    plain: &impl Serialize,
) -> Result<CloudSyncData, SyncError> {
    build_record_with_id(
        service,
        record_type,
        plain,
        uuid::Uuid::new_v4().to_string(),
    )
}

/// 加密并指定云端记录 ID（Singleton 与「重新上传已有记录」场景使用）
///
/// ⚠️ checksum 必须与快照侧同口径：`SyncScopeSource` 各处 `list_*` 都用
/// `payload_checksum(serde_json::to_value(plain))`（对象键排序的规范化 JSON），
/// 这里如果直接对 `serde_json::to_string(plain)`（结构体字段序）取哈希，两边
/// 永远不相等——planner 会认为「本地每轮都在变」，把一模一样的内容反复上传，
/// 表现为「没改任何东西，版本号却每次同步都 +1」。所以明文先规范化再加密。
pub fn build_record_with_id(
    service: &CloudSyncService,
    record_type: &str,
    plain: &impl Serialize,
    id: String,
) -> Result<CloudSyncData, SyncError> {
    let value =
        serde_json::to_value(plain).map_err(|e| SyncError::DataFormatError(e.to_string()))?;
    let plaintext = super::settings_store::canonical_json(&value);
    let checksum = CloudSyncService::calculate_blob_checksum(&plaintext);
    let encrypted_data = service.encrypt_blob(&plaintext, None)?;

    Ok(CloudSyncData {
        id,
        owner_id: service.user_id().unwrap_or_default().to_string(),
        team_id: None,
        data_type: record_type.to_string(),
        encrypted_data,
        key_version: service.key_version(),
        checksum,
        version: 1,
        updated_at: now_millis(),
        deleted_at: None,
    })
}

/// 解密云端记录为明文载荷
pub fn parse_record<T: DeserializeOwned + SupportedPayload>(
    service: &CloudSyncService,
    data: &CloudSyncData,
) -> Result<T, SyncError> {
    let plaintext = service.decrypt_blob(&data.encrypted_data, None)?;
    let value: serde_json::Value =
        serde_json::from_str(&plaintext).map_err(|e| SyncError::DataFormatError(e.to_string()))?;
    validate_payload_version(&value, T::SUPPORTED_FORMAT_VERSION)?;
    serde_json::from_value(value).map_err(|e| SyncError::DataFormatError(e.to_string()))
}

// ============================================================================
// 快捷命令
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickCommandPlainData {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    #[serde(default)]
    pub name: Option<String>,
    pub command: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub shortcut: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(default)]
    pub group_color: Option<String>,
    /// 关联连接的云端 ID；本地整数 ID 跨设备无意义
    #[serde(default)]
    pub connection_cloud_id: Option<String>,
}

impl QuickCommandPlainData {
    pub fn data_type() -> &'static str {
        data_type::QUICK_COMMAND
    }
}

// ============================================================================
// SFTP 收藏
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SftpFavoritePlainData {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    pub path: String,
    #[serde(default)]
    pub sort_order: i32,
    /// 关联连接的云端 ID
    #[serde(default)]
    pub connection_cloud_id: Option<String>,
    /// 业务唯一键的兜底：连接不可同步时按连接名匹配
    #[serde(default)]
    pub connection_name: Option<String>,
}

impl SftpFavoritePlainData {
    pub fn data_type() -> &'static str {
        data_type::SFTP_FAVORITE
    }
}

// ============================================================================
// 已保存的 SQL
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSqlPlainData {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    /// 稳定身份：跨重命名/移动保持不变，同步用它当键
    pub document_id: String,
    /// 数据库类型（复合键 part 1）
    pub db_type: String,
    /// 连接名（复合键 part 2，跨设备稳定）
    #[serde(default)]
    pub connection_cloud_id: Option<String>,
    /// 库名（复合键 part 3）
    #[serde(default)]
    pub database: Option<String>,
    /// 文件名（不含扩展名，复合键 part 4）
    pub name: String,
    pub content: String,
}

impl SavedSqlPlainData {
    pub fn data_type() -> &'static str {
        data_type::SAVED_SQL
    }

    /// 跨设备稳定的业务键
    pub fn business_key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.db_type,
            self.connection_cloud_id.clone().unwrap_or_default(),
            self.database.clone().unwrap_or_default(),
            self.name
        )
    }
}

// ============================================================================
// 笔记
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePlainData {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    pub notebook_id: String,
    pub notebook_name: String,
    pub document_id: String,
    /// 笔记本内的相对路径，用于还原树形结构
    pub relative_path: String,
    pub title: String,
    pub content: String,
}

impl NotePlainData {
    pub fn data_type() -> &'static str {
        data_type::NOTE
    }
}

/// 单篇笔记正文上限（Q4）：超过则跳过不同步
pub const NOTE_MAX_CONTENT_BYTES: usize = 1024 * 1024;

// ============================================================================
// LLM 提供商
// ============================================================================

/// ⚠️ 含 api_key，**不派生 Debug**，避免密钥被调试日志输出
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmProviderPlainData {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    pub name: String,
    pub provider_type: String,
    pub api_key: Option<String>,
    pub api_base: Option<String>,
    pub api_version: Option<String>,
    #[serde(default)]
    pub extra_headers: Vec<(String, String)>,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub api_mode: Option<String>,
    pub model: String,
    pub models: Vec<String>,
    pub max_tokens: Option<i32>,
    pub temperature_milli: Option<i64>,
    pub enabled: bool,
    pub is_default: bool,
}

impl From<&crate::llm::types::ProviderConfig> for LlmProviderPlainData {
    fn from(provider: &crate::llm::types::ProviderConfig) -> Self {
        Self {
            format_version: PAYLOAD_FORMAT_VERSION,
            name: provider.name.clone(),
            provider_type: provider.provider_type.as_str().to_string(),
            api_key: provider.api_key.clone(),
            api_base: provider.api_base.clone(),
            api_version: provider.api_version.clone(),
            extra_headers: provider.extra_headers.clone(),
            proxy: provider.proxy.clone(),
            reasoning_effort: provider
                .reasoning_effort
                .map(|effort| effort.as_str().to_string()),
            api_mode: Some(provider.api_mode.as_str().to_string()),
            model: provider.model.clone(),
            models: provider.models.clone(),
            max_tokens: provider.max_tokens,
            temperature_milli: provider.temperature.map(|v| (v * 1000.0).round() as i64),
            enabled: provider.enabled,
            is_default: provider.is_default,
        }
    }
}

impl LlmProviderPlainData {
    pub fn data_type() -> &'static str {
        data_type::LLM_PROVIDER
    }

    /// 内置提供商（Navop AI）由每台设备本地自建，不参与同步
    pub fn is_builtin(&self) -> bool {
        self.provider_type == "onetcli" || self.provider_type == "OnetCli"
    }
}

// ============================================================================
// 设置类 Singleton
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsPlainData {
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    /// 分组名，与 `SettingsGroup` 对应
    pub group: String,
    /// 白名单字段的载荷
    pub payload: serde_json::Value,
}

impl SettingsPlainData {
    pub fn data_type_for_group(group: &str) -> Option<&'static str> {
        super::settings_payload::SettingsGroup::ALL
            .iter()
            .find(|g| g.type_name() == group)
            .map(|g| g.data_type())
    }
}

impl SupportedPayload for QuickCommandPlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = PAYLOAD_FORMAT_VERSION;
}
impl SupportedPayload for SftpFavoritePlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = PAYLOAD_FORMAT_VERSION;
}
impl SupportedPayload for SavedSqlPlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = PAYLOAD_FORMAT_VERSION;
}
impl SupportedPayload for NotePlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = PAYLOAD_FORMAT_VERSION;
}
impl SupportedPayload for LlmProviderPlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = PAYLOAD_FORMAT_VERSION;
}
impl SupportedPayload for SettingsPlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = PAYLOAD_FORMAT_VERSION;
}
impl SupportedPayload for crate::cloud_sync::models::CredentialPlainData {
    const SUPPORTED_FORMAT_VERSION: u32 = 2;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn future_payload_version_is_rejected_for_item_level_skip() {
        let error = validate_payload_version(&serde_json::json!({"format_version": 99}), 1)
            .expect_err("future version must not be applied");
        assert!(is_unsupported_payload_version(&error));
        assert!(validate_payload_version(&serde_json::json!({"format_version": 1}), 1).is_ok());
        assert!(validate_payload_version(&serde_json::json!({}), 1).is_ok());
    }

    #[test]
    fn legacy_quick_command_new_fields_use_safe_defaults() {
        let plain: QuickCommandPlainData = serde_json::from_value(serde_json::json!({
            "command": "df -h"
        }))
        .expect("legacy quick command");
        assert_eq!(PAYLOAD_FORMAT_VERSION, plain.format_version);
        assert_eq!(None, plain.connection_cloud_id);
        assert!(!plain.pinned);
    }

    #[test]
    fn saved_sql_business_key_is_stable_across_field_order() {
        let a = SavedSqlPlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            document_id: "doc-1".to_string(),
            db_type: "mysql".to_string(),
            connection_cloud_id: Some("cloud-1".to_string()),
            database: Some("shop".to_string()),
            name: "daily".to_string(),
            content: "select 1".to_string(),
        };
        let b = SavedSqlPlainData { ..a.clone() };

        assert_eq!(a.business_key(), b.business_key());
        assert!(a.business_key().contains("mysql"));
    }

    #[test]
    fn builtin_llm_provider_is_detected() {
        let builtin = LlmProviderPlainData {
            format_version: PAYLOAD_FORMAT_VERSION,
            name: "Navop AI".to_string(),
            provider_type: "onetcli".to_string(),
            api_key: None,
            api_base: None,
            api_version: None,
            extra_headers: Vec::new(),
            proxy: None,
            reasoning_effort: None,
            api_mode: None,
            model: String::new(),
            models: Vec::new(),
            max_tokens: None,
            temperature_milli: None,
            enabled: true,
            is_default: false,
        };
        assert!(builtin.is_builtin());

        let custom = LlmProviderPlainData {
            provider_type: "openai".to_string(),
            api_key: Some("sk-test".to_string()),
            ..builtin.clone()
        };
        assert!(!custom.is_builtin());
    }

    #[test]
    fn llm_provider_payload_preserves_advanced_config() {
        use crate::llm::types::{ApiMode, ProviderConfig, ReasoningEffort};

        let provider = ProviderConfig {
            name: "gateway".to_string(),
            provider_type: crate::llm::types::ProviderType::OpenAICompatible,
            extra_headers: vec![("x-api-token".to_string(), "secret".to_string())],
            proxy: Some("http://127.0.0.1:7890".to_string()),
            reasoning_effort: Some(ReasoningEffort::High),
            api_mode: ApiMode::Responses,
            ..ProviderConfig::default()
        };

        let plain = LlmProviderPlainData::from(&provider);
        assert_eq!(provider.extra_headers, plain.extra_headers);
        assert_eq!(provider.proxy, plain.proxy);
        assert_eq!(Some("high".to_string()), plain.reasoning_effort);
        assert_eq!(Some("responses".to_string()), plain.api_mode);
    }

    #[test]
    fn legacy_llm_provider_payload_defaults_advanced_config() {
        let value = serde_json::json!({
            "format_version": PAYLOAD_FORMAT_VERSION,
            "name": "legacy",
            "provider_type": "openai",
            "api_key": null,
            "api_base": null,
            "api_version": null,
            "model": "gpt-4o-mini",
            "models": ["gpt-4o-mini"],
            "max_tokens": null,
            "temperature_milli": null,
            "enabled": true,
            "is_default": false
        });

        let plain: LlmProviderPlainData = serde_json::from_value(value).expect("legacy payload");
        assert!(plain.extra_headers.is_empty());
        assert_eq!(None, plain.proxy);
        assert_eq!(None, plain.reasoning_effort);
        assert_eq!(None, plain.api_mode);
    }

    #[test]
    fn settings_data_type_resolves_by_group_name() {
        assert_eq!(
            Some(data_type::SETTINGS_KEYBINDINGS),
            SettingsPlainData::data_type_for_group("keybindings")
        );
        assert_eq!(
            Some(data_type::SETTINGS_GENERAL),
            SettingsPlainData::data_type_for_group("general")
        );
        assert_eq!(None, SettingsPlainData::data_type_for_group("nope"));
    }
}
