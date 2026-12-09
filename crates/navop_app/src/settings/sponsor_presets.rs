//! 合作方预设：在设置页「AI 供应商」画廊顶部单独展示。
//!
//! Infistar 已经是独立的 `ProviderType`（协议仍走 OpenAI 兼容），所以品牌配色、
//! 默认 Base URL、模型拉取都由 `one_core` 统一提供；这里只补枚举管不到的三件事：
//! 展示名、优惠文案、领 Key 落地页。
//!
//! 文案键放在 `navop_app/locales/main.yml` 的 `LlmProviders.*` 下，按界面语言取。

use one_core::llm::types::ProviderType;

/// 一段合作方预设。
pub struct SponsorPreset {
    /// 稳定 id：用于调试选择器与测试断言。
    pub id: &'static str,
    /// 对应的供应商类型：决定请求构造、默认地址与徽章配色。
    pub provider_type: ProviderType,
    /// 卡片名称的文案键。
    pub name_key: &'static str,
    /// 卡片副标题的文案键（通常写优惠信息）。
    pub promo_key: &'static str,
    /// 注册 / 领 Key 的落地页，由「获取 API Key」链接打开。
    pub api_key_url: &'static str,
    /// 还没拉过模型列表时展示的候选，让用户不必先猜模型名。
    ///
    /// 只是「可先选一个试试」的兜底，真正的可用列表仍以 `{base}/models` 为准。
    pub suggested_models: &'static [&'static str],
}

/// Infistar（无限星河）：新用户可领 5 元体验额度。
pub const INFISTAR: SponsorPreset = SponsorPreset {
    id: "infistar",
    provider_type: ProviderType::Infistar,
    name_key: "LlmProviders.infistar_name",
    promo_key: "LlmProviders.infistar_promo",
    // 专属注册链接：带 aff 与来源标记，落地页自己发额度。
    api_key_url: "https://www.infistar.cc/register?aff=TKUN9HBM&ref_source=link",
    // 覆盖 Claude / GPT / Gemini / DeepSeek 四家各一个常用型号；
    // 名字取自官网模型广场（2026-12），换季下架时以「加载模型」结果为准。
    suggested_models: &[
        "claude-sonnet-5-5",
        "gpt-6-sol",
        "gemini-3-flash",
        "deepseek-v4-flash",
        "qwen3.7-flash",
        "grok-4.5",
    ],
};

/// 画廊顶部展示的合作方预设，顺序即展示顺序。
pub const SPONSOR_PRESETS: &[SponsorPreset] = &[INFISTAR];

/// 该类型对应的领 Key 落地页。
///
/// 由类型推导而不是由「从哪张卡片进来」决定：老配置里手动把类型切成 Infistar，
/// 也要能看到同一个邀请链接。
pub fn api_key_url(provider_type: ProviderType) -> Option<&'static str> {
    SPONSOR_PRESETS
        .iter()
        .find(|preset| preset.provider_type == provider_type)
        .map(|preset| preset.api_key_url)
}

/// 该类型没拉过列表时的候选模型。
pub fn suggested_models(provider_type: ProviderType) -> &'static [&'static str] {
    SPONSOR_PRESETS
        .iter()
        .find(|preset| preset.provider_type == provider_type)
        .map(|preset| preset.suggested_models)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{INFISTAR, SPONSOR_PRESETS};
    use one_core::llm::default_api_base;
    use one_core::llm::types::ProviderType;

    /// 预设必须指向一个真实存在的供应商类型，否则请求构造没依据。
    #[test]
    fn sponsor_presets_map_to_a_provider_type() {
        for preset in SPONSOR_PRESETS {
            assert!(
                ProviderType::all().contains(&preset.provider_type),
                "{} 的类型没进 all()，用户就选不到",
                preset.id
            );
        }
        assert_eq!(INFISTAR.provider_type, ProviderType::Infistar);
    }

    /// 模型列表按 `{base}/models` 拼，默认地址必须以 `/v1` 结尾。
    #[test]
    fn default_api_base_ends_with_version_segment() {
        for preset in SPONSOR_PRESETS {
            let base = default_api_base(preset.provider_type).expect("合作方预设要有默认 Base URL");
            assert!(
                base.ends_with("/v1"),
                "{} 的默认 Base URL 必须含 /v1，否则模型列表会拼错",
                preset.id
            );
        }
    }

    /// 领 Key 链接按类型推导：换成 Infistar 就有，其它类型没有。
    #[test]
    fn api_key_url_follows_the_selected_type() {
        use super::api_key_url;
        assert_eq!(
            Some(INFISTAR.api_key_url),
            api_key_url(ProviderType::Infistar)
        );
        assert_eq!(None, api_key_url(ProviderType::OpenAI));
        assert_eq!(None, api_key_url(ProviderType::OpenAICompatible));
    }

    /// 候选模型只是兜底提示：不能为空、不能有重复、也得能被手动加进选择。
    #[test]
    fn suggested_models_are_present_and_unique() {
        let models = super::suggested_models(ProviderType::Infistar);
        assert!(!models.is_empty(), "没拉列表时至少要给几个候选");
        let mut seen = std::collections::HashSet::new();
        for model in models {
            assert!(!model.trim().is_empty(), "候选模型名不能是空串");
            assert!(seen.insert(*model), "候选模型 {model} 重复了");
        }
        assert!(super::suggested_models(ProviderType::OpenAI).is_empty());
    }

    /// 领 Key 链接必须带归属参数，否则领了额度也统计不到。
    #[test]
    fn api_key_url_carries_affiliate_marker() {
        let url = INFISTAR.api_key_url;
        assert!(url.starts_with("https://"), "必须是可外开的 https 链接");
        assert!(url.contains("aff=TKUN9HBM"), "缺少 aff 参数");
        assert!(url.contains("ref_source="), "缺少来源标记");
    }

    /// 文案键写错时 rust_i18n 会原样返回键名，界面就会露出 `LlmProviders.xxx`：
    /// 三语都把用到的键过一遍。
    #[test]
    fn locale_keys_resolve_in_every_language() {
        let keys: Vec<&str> = SPONSOR_PRESETS
            .iter()
            .flat_map(|preset| [preset.name_key, preset.promo_key])
            .chain([
                "LlmProviders.gallery_group_recommended",
                "LlmProviders.get_api_key",
                "LlmProviders.sponsor_models_help",
                "LlmProviders.suggested_models_title",
                "LlmProviders.suggested_models_hint",
                "Home.workbench_sponsor_title",
                "Home.workbench_sponsor_description",
                "Home.workbench_sponsor_action",
                "Home.workbench_sponsor_chip",
                "Home.workbench_sponsor_chip_tooltip",
            ])
            .collect();
        for locale in ["en", "zh-CN", "zh-HK"] {
            for key in &keys {
                let text = rust_i18n::t!(*key, locale = locale).to_string();
                assert_ne!(&text, key, "{locale} 缺少 {key} 文案");
                assert!(!text.is_empty(), "{locale} 的 {key} 不能是空串");
            }
        }
    }
}
