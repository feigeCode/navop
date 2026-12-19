use std::sync::Arc;

use anyhow::Result;
use dashmap::DashMap;
use gpui::Global;
use parking_lot::RwLock;

use super::connector::{LLM_CLIENT_TIMEOUT_SECS, LlmConnector, LlmProvider};
use super::types::ProviderConfig;
use crate::settings::GlobalProxySettings;

struct ProviderCacheEntry {
    signature: String,
    provider: Arc<dyn LlmProvider>,
}

pub struct ProviderManager {
    providers: Arc<DashMap<i64, ProviderCacheEntry>>,
    proxy_url: RwLock<Option<String>>,
    request_timeout_secs: RwLock<Option<u64>>,
}

impl ProviderManager {
    pub fn new() -> Self {
        Self {
            providers: Arc::new(DashMap::new()),
            proxy_url: RwLock::new(None),
            request_timeout_secs: RwLock::new(None),
        }
    }

    pub fn set_proxy_url(&self, proxy_url: Option<String>) {
        let proxy_url = proxy_url
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        let mut current = self.proxy_url.write();
        if *current != proxy_url {
            *current = proxy_url;
            self.clear_cache();
        }
    }

    pub fn proxy_url(&self) -> Option<String> {
        self.proxy_url.read().clone()
    }

    /// 设置模型请求空闲超时（秒）；`None` 时回落到 LLM 客户端默认值。
    pub fn set_request_timeout_secs(&self, request_timeout_secs: Option<u64>) {
        let mut current = self.request_timeout_secs.write();
        if *current != request_timeout_secs {
            *current = request_timeout_secs;
            self.clear_cache();
        }
    }

    pub fn request_timeout_secs(&self) -> Option<u64> {
        *self.request_timeout_secs.read()
    }

    pub async fn get_provider(&self, config: &ProviderConfig) -> Result<Arc<dyn LlmProvider>> {
        let id = config.id;
        // 供应商级代理解析：显式配置优先，留空则跟随全局代理。
        let provider_proxy = config
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let global_proxy = self.proxy_url();
        let proxy_url = provider_proxy
            .map(str::to_string)
            .or_else(|| global_proxy.clone());
        let signature = provider_cache_signature(config, proxy_url.as_deref());

        if let Some(entry) = self.providers.get(&id)
            && entry.signature == signature
        {
            return Ok(Arc::clone(&entry.provider));
        }

        if !config.enabled {
            anyhow::bail!("Provider is disabled: {}", id);
        }

        let provider: Arc<dyn LlmProvider> =
            Arc::new(LlmConnector::from_config_with_proxy_and_timeout(
                config,
                proxy_url.as_deref(),
                self.request_timeout_secs()
                    .unwrap_or(LLM_CLIENT_TIMEOUT_SECS),
            )?);

        self.providers.insert(
            id,
            ProviderCacheEntry {
                signature,
                provider: Arc::clone(&provider),
            },
        );

        Ok(provider)
    }

    pub fn remove_provider(&self, id: i64) {
        self.providers.remove(&id);
    }

    pub fn clear_cache(&self) {
        self.providers.clear();
    }
}

impl Default for ProviderManager {
    fn default() -> Self {
        Self::new()
    }
}

fn provider_cache_signature(config: &ProviderConfig, proxy_url: Option<&str>) -> String {
    let extra_headers = serde_json::to_string(&config.extra_headers).unwrap_or_default();
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        config.provider_type.as_str(),
        config.api_mode.as_str(),
        config.model,
        config.api_base.as_deref().unwrap_or_default(),
        config.api_version.as_deref().unwrap_or_default(),
        config.api_key.as_deref().unwrap_or_default(),
        config.enabled,
        config.name,
        proxy_url.unwrap_or_default(),
        extra_headers,
        config.proxy.as_deref().unwrap_or_default(),
    )
}

pub struct GlobalProviderState {
    manager: Arc<ProviderManager>,
}

impl Clone for GlobalProviderState {
    fn clone(&self) -> Self {
        Self {
            manager: Arc::clone(&self.manager),
        }
    }
}

impl GlobalProviderState {
    pub fn new() -> Self {
        Self {
            manager: Arc::new(ProviderManager::new()),
        }
    }

    pub fn manager(&self) -> Arc<ProviderManager> {
        Arc::clone(&self.manager)
    }

    pub fn set_proxy_settings(&self, proxy_settings: &GlobalProxySettings) -> Result<(), String> {
        self.manager.set_proxy_url(
            proxy_settings
                .to_proxy_url()?
                .map(|proxy_url| proxy_url.to_string()),
        );
        Ok(())
    }

    pub fn set_proxy_url(&self, proxy_url: Option<String>) {
        self.manager.set_proxy_url(proxy_url);
    }

    /// 设置模型请求空闲超时（秒）；`None` 时使用 LLM 客户端默认值。
    pub fn set_request_timeout_secs(&self, request_timeout_secs: Option<u64>) {
        self.manager.set_request_timeout_secs(request_timeout_secs);
    }
}

impl Default for GlobalProviderState {
    fn default() -> Self {
        Self::new()
    }
}

impl Global for GlobalProviderState {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::types::{ApiMode, ProviderType};

    #[test]
    fn provider_cache_signature_changes_with_model() {
        let base = ProviderConfig {
            id: 1,
            provider_type: ProviderType::Aliyun,
            name: "aliyun".to_string(),
            api_key: Some("sk-test".to_string()),
            model: "qwen-plus".to_string(),
            ..Default::default()
        };
        let mut changed = base.clone();
        changed.model = "qwen3.5-plus".to_string();

        assert_ne!(
            provider_cache_signature(&base, None),
            provider_cache_signature(&changed, None)
        );
    }

    #[test]
    fn provider_cache_signature_changes_with_api_mode() {
        let base = ProviderConfig {
            id: 1,
            provider_type: ProviderType::OpenAICompatible,
            model: "gpt-6-astra".to_string(),
            ..Default::default()
        };
        let mut changed = base.clone();
        changed.api_mode = ApiMode::Responses;

        assert_ne!(
            provider_cache_signature(&base, None),
            provider_cache_signature(&changed, None)
        );
    }

    #[test]
    fn provider_cache_signature_changes_with_extra_headers() {
        let base = ProviderConfig {
            id: 1,
            provider_type: ProviderType::OpenAICompatible,
            name: "opencode-go".to_string(),
            api_key: Some("sk-test".to_string()),
            api_base: Some("https://opencode.ai/inference/go/openai/v1".to_string()),
            model: "deepseek-v4.1-flash".to_string(),
            ..Default::default()
        };
        let mut changed = base.clone();
        changed.extra_headers = vec![("x-opencode-session".to_string(), "ses_changed".to_string())];

        assert_ne!(
            provider_cache_signature(&base, None),
            provider_cache_signature(&changed, None)
        );
    }

    #[test]
    fn provider_cache_signature_changes_with_proxy() {
        let config = ProviderConfig {
            id: 1,
            provider_type: ProviderType::OpenAI,
            name: "openai".to_string(),
            api_key: Some("sk-test".to_string()),
            model: "gpt-4o-mini".to_string(),
            ..Default::default()
        };

        assert_ne!(
            provider_cache_signature(&config, None),
            provider_cache_signature(&config, Some("socks5://127.0.0.1:1080"))
        );
    }

    #[test]
    fn provider_manager_tracks_current_proxy_url() {
        let manager = ProviderManager::new();

        assert_eq!(manager.proxy_url(), None);

        manager.set_proxy_url(Some("http://127.0.0.1:7890".to_string()));
        assert_eq!(
            manager.proxy_url(),
            Some("http://127.0.0.1:7890".to_string())
        );

        manager.set_proxy_url(None);
        assert_eq!(manager.proxy_url(), None);
    }

    #[test]
    fn provider_manager_tracks_current_request_timeout() {
        let manager = ProviderManager::new();

        assert_eq!(manager.request_timeout_secs(), None);

        manager.set_request_timeout_secs(Some(600));
        assert_eq!(manager.request_timeout_secs(), Some(600));

        manager.set_request_timeout_secs(None);
        assert_eq!(manager.request_timeout_secs(), None);
    }

    #[test]
    fn global_provider_state_applies_enabled_changed_and_disabled_proxy_settings() {
        let state = GlobalProviderState::new();
        let enabled = GlobalProxySettings {
            enabled: true,
            proxy_type: crate::settings::ProxyType::Http,
            host: "127.0.0.1".to_string(),
            port: 7890,
            ..Default::default()
        };
        let changed = GlobalProxySettings {
            enabled: true,
            proxy_type: crate::settings::ProxyType::Http,
            host: "127.0.0.1".to_string(),
            port: 7891,
            ..Default::default()
        };
        let disabled = GlobalProxySettings {
            enabled: false,
            ..changed.clone()
        };

        state.set_proxy_settings(&enabled).unwrap();
        assert_eq!(
            state.manager().proxy_url(),
            Some("http://127.0.0.1:7890/".to_string())
        );

        state.set_proxy_settings(&changed).unwrap();
        assert_eq!(
            state.manager().proxy_url(),
            Some("http://127.0.0.1:7891/".to_string())
        );

        state.set_proxy_settings(&disabled).unwrap();
        assert_eq!(state.manager().proxy_url(), None);
    }
}
