use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use base64::Engine as _;
use futures::Stream;
use llm_connector::builder::LlmClientBuilder;
use llm_connector::core::ProviderBuilder;
use llm_connector::responses_chat::{
    chat_request_to_responses_request, responses_response_to_chat_response,
    responses_stream_to_chat_stream,
};
use llm_connector::types::{ChatRequest, ChatResponse, Message, Role, StreamingResponse};
use llm_connector::{GenericProvider, HttpClient, LlmClient, OpenAIProtocol};
use parking_lot::RwLock;
use sha2::{Digest, Sha256};

use super::types::{ApiMode, ProviderConfig, ProviderType};

pub type ChatStream = Pin<Box<dyn Stream<Item = Result<StreamingResponse>> + Send>>;

const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const ALIYUN_BASE_URL: &str = "https://dashscope.aliyuncs.com";
const ALIYUN_COMPATIBLE_BASE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const ZHIPU_BASE_URL: &str = "https://open.bigmodel.cn";
const OLLAMA_BASE_URL: &str = "http://localhost:11434";
const VOLCENGINE_BASE_URL: &str = "https://ark.cn-beijing.volces.com/api/v3";
const MOONSHOT_BASE_URL: &str = "https://api.moonshot.cn/v1";
const DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";
const GOOGLE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
/// MiniMax 国内站；国际站为 https://api.minimax.io/v1，可由用户改 api_base 切换。
const MINIMAX_BASE_URL: &str = "https://api.minimaxi.com/v1";
/// 硅基流动国内站；国际站为 https://api.siliconflow.com/v1。
const SILICONFLOW_BASE_URL: &str = "https://api.siliconflow.cn/v1";
/// 腾讯混元 OpenAI 兼容端点（单 API Key），非 TC3 签名协议的 hunyuan.tencentcloudapi.com。
const HUNYUAN_BASE_URL: &str = "https://api.hunyuan.cloud.tencent.com/v1";
const XIAOMI_BASE_URL: &str = "https://api.xiaomimimo.com/v1";
const XINFERENCE_BASE_URL: &str = "http://127.0.0.1:9997/v1";
const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";
/// Infistar 无限星河国内站；国际站为 https://infistar.ai/v1，可由用户改 api_base 切换。
const INFISTAR_BASE_URL: &str = "https://infistar.cc/v1";
/// Idle timeout: aborts a request only after this long without any bytes, so
/// long streaming responses (thinking/CoT, tool loops) are not cut off.
pub const LLM_CLIENT_TIMEOUT_SECS: u64 = 120;

pub use llm_connector::types::{
    ChatRequest as LlmChatRequest, Message as LlmMessage, Role as LlmRole,
};

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn chat(&self, request: &ChatRequest) -> Result<String>;
    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream>;
    async fn chat_completion(&self, request: &ChatRequest) -> Result<ChatResponse> {
        let content = self.chat(request).await?;
        Ok(ChatResponse {
            content,
            ..Default::default()
        })
    }

    /// 强制通过 Responses API 完成请求；不支持的 provider 保持默认报错。
    async fn chat_completion_via_responses(&self, _request: &ChatRequest) -> Result<ChatResponse> {
        anyhow::bail!("{} does not support Responses API", self.provider_name())
    }

    /// 强制通过 Responses API 创建流；不支持的 provider 保持默认报错。
    async fn chat_stream_via_responses(&self, _request: &ChatRequest) -> Result<ChatStream> {
        anyhow::bail!("{} does not support Responses API", self.provider_name())
    }

    async fn models(&self) -> Result<Vec<String>>;
    fn provider_name(&self) -> &str;

    /// 当前 provider 是否能直接调用 Responses API。
    fn supports_responses_api(&self) -> bool {
        false
    }

    /// 当前协议是否通过 `reasoning_effort` 参数表达思考级别。
    ///
    /// 默认 `false`：只有明确实现这个参数的协议才下发，否则会被 llm-connector 的
    /// 能力校验直接拒绝（`... does not support reasoning_effort`）。
    fn supports_reasoning_effort(&self) -> bool {
        false
    }

    /// 流式响应是否保证以 `finish_reason` 收尾。
    ///
    /// 默认 `false`（宽松）：只有明确保证的协议才让桥接层把「流结束时没有
    /// `finish_reason`」判成失败。否则一个从不发该字段的网关会让每一轮都报错，
    /// 反倒比现在的静默截断更难用。
    fn enforces_stream_finish_reason(&self) -> bool {
        false
    }
}

pub struct LlmConnector {
    client: LlmClient,
    provider_type: ProviderType,
    /// 用户在该供应商上配置的额外请求头，聊天请求会随每次调用下发。
    extra_headers: Vec<(String, String)>,
    /// 该供应商走 `/chat/completions` 还是 `/responses`（issue #565）。
    ///
    /// 上层仍然只构造 `ChatRequest` 并消费 `ChatResponse` / `ChatStream`；选择
    /// `Responses` 时由本类型做请求与响应的互转。
    api_mode: ApiMode,
    /// 本 provider 实例在运行中确认需要 Responses 的模型。ProviderManager 按包含
    /// base_url 的配置签名缓存实例，配置变化时该学习结果随之失效。
    responses_required_models: RwLock<HashSet<String>>,
}

impl LlmConnector {
    pub fn from_config(config: &ProviderConfig) -> Result<Self> {
        Self::from_config_with_proxy(config, None)
    }

    pub fn from_config_with_proxy(
        config: &ProviderConfig,
        proxy_url: Option<&str>,
    ) -> Result<Self> {
        Self::from_config_with_proxy_and_timeout(config, proxy_url, LLM_CLIENT_TIMEOUT_SECS)
    }

    /// 与 [`Self::from_config_with_proxy`] 相同，但显式指定请求空闲超时（秒）。
    pub fn from_config_with_proxy_and_timeout(
        config: &ProviderConfig,
        proxy_url: Option<&str>,
        request_timeout_secs: u64,
    ) -> Result<Self> {
        let client = client_from_config(
            config,
            ClientOptions {
                proxy_url,
                timeout_secs: request_timeout_secs,
            },
        )?;

        Ok(Self {
            client,
            provider_type: config.provider_type,
            extra_headers: config.extra_headers.clone(),
            api_mode: config.api_mode,
            responses_required_models: RwLock::new(HashSet::new()),
        })
    }

    pub fn build_request(&self, config: &ProviderConfig, messages: Vec<Message>) -> ChatRequest {
        let mut request = ChatRequest {
            model: config.model.clone(),
            messages,
            ..Default::default()
        };

        if let Some(max_tokens) = config.max_tokens {
            request.max_tokens = Some(max_tokens as u32);
        }

        if let Some(temperature) = config.temperature {
            request.temperature = Some(temperature);
        }

        request
    }
}

/// 构建单个 provider 客户端所需的网络选项。
#[derive(Clone, Copy)]
struct ClientOptions<'a> {
    proxy_url: Option<&'a str>,
    timeout_secs: u64,
}

fn client_from_config(config: &ProviderConfig, options: ClientOptions<'_>) -> Result<LlmClient> {
    let extra_headers = effective_openai_compatible_headers(config);

    match config.provider_type {
        ProviderType::OpenAI => build_client(
            LlmClient::builder().openai(required_api_key(config, "OpenAI")?),
            provider_base_url(config, OPENAI_BASE_URL),
            options,
        ),
        ProviderType::Anthropic => build_client(
            LlmClient::builder().anthropic(required_api_key(config, "Anthropic")?),
            provider_base_url(config, ANTHROPIC_BASE_URL),
            options,
        ),
        ProviderType::Aliyun => aliyun_client(config, &extra_headers, options),
        ProviderType::Zhipu => build_client(
            LlmClient::builder().zhipu(required_api_key(config, "Zhipu")?),
            provider_base_url(config, ZHIPU_BASE_URL),
            options,
        ),
        ProviderType::Ollama => build_client(
            LlmClient::builder().ollama(),
            provider_base_url(config, OLLAMA_BASE_URL),
            options,
        ),
        ProviderType::Volcengine => build_client(
            LlmClient::builder().volcengine(required_api_key(config, "Volcengine")?),
            provider_base_url(config, VOLCENGINE_BASE_URL),
            options,
        ),
        ProviderType::Moonshot => build_client(
            LlmClient::builder().moonshot(required_api_key(config, "Moonshot")?),
            provider_base_url(config, MOONSHOT_BASE_URL),
            options,
        ),
        ProviderType::DeepSeek => build_client(
            LlmClient::builder().deepseek(required_api_key(config, "DeepSeek")?),
            provider_base_url(config, DEEPSEEK_BASE_URL),
            options,
        ),
        ProviderType::Google => build_client(
            LlmClient::builder().google(required_api_key(config, "Google")?),
            provider_base_url(config, GOOGLE_BASE_URL),
            options,
        ),
        // OpenRouter：service_name 复用 llm-connector 已内置的 openrouter 能力位。
        ProviderType::OpenRouter => openai_compatible_client(
            required_api_key(config, "OpenRouter")?,
            provider_base_url(config, OPENROUTER_BASE_URL),
            "openrouter",
            &extra_headers,
            options,
        ),
        // MiniMax：复用 minimax 能力位（文本块模式，不带多模态）。
        ProviderType::MiniMax => openai_compatible_client(
            required_api_key(config, "MiniMax")?,
            provider_base_url(config, MINIMAX_BASE_URL),
            "minimax",
            &extra_headers,
            options,
        ),
        ProviderType::SiliconFlow => openai_compatible_client(
            required_api_key(config, "SiliconFlow")?,
            provider_base_url(config, SILICONFLOW_BASE_URL),
            "siliconflow",
            &extra_headers,
            options,
        ),
        ProviderType::TencentHunyuan => openai_compatible_client(
            required_api_key(config, "Tencent Hunyuan")?,
            provider_base_url(config, HUNYUAN_BASE_URL),
            "hunyuan",
            &extra_headers,
            options,
        ),
        ProviderType::Xiaomi => build_client(
            LlmClient::builder().xiaomi(required_api_key(config, "Xiaomi MiMo")?),
            provider_base_url(config, XIAOMI_BASE_URL),
            options,
        ),
        ProviderType::Xinference => build_client(
            LlmClient::builder().xinference(),
            provider_base_url(config, XINFERENCE_BASE_URL),
            options,
        ),
        ProviderType::OpenCodeGo => openai_compatible_client(
            required_api_key(config, "OpenCode Go")?,
            provider_base_url(config, OPENCODE_GO_BASE_URL),
            "opencode-go",
            &extra_headers,
            options,
        ),
        // Infistar 是 OpenAI 兼容聚合网关，协议与通用兼容端点一致；用类型自己的
        // service 名，便于请求头与用量来源区分。
        ProviderType::Infistar => openai_compatible_client(
            required_api_key(config, "Infistar")?,
            provider_base_url(config, INFISTAR_BASE_URL),
            "infistar",
            &extra_headers,
            options,
        ),
        ProviderType::AzureOpenAI => azure_openai_client(config, options),
        // 通用 OpenAI 兼容端点既可能是云端服务，也可能是 LM Studio / llama.cpp /
        // magpie 这类本机网关；后者不校验鉴权，留空 API Key 是合法配置。真正需要
        // 鉴权的云服务会在请求时返回 401，不应在构建阶段一刀切拦下。
        ProviderType::OpenAICompatible => openai_compatible_client(
            config.api_key.as_deref().unwrap_or(""),
            required_base_url(config, "OpenAI Compatible")?,
            &config.name,
            &extra_headers,
            options,
        ),
    }
}

fn build_client(
    mut builder: LlmClientBuilder,
    base_url: &str,
    options: ClientOptions<'_>,
) -> Result<LlmClient> {
    builder = builder.base_url(base_url).timeout(options.timeout_secs);
    if let Some(proxy_url) = options.proxy_url {
        builder = builder.proxy(proxy_url);
    }
    Ok(builder.build()?)
}

fn aliyun_client(
    config: &ProviderConfig,
    extra_headers: &[(String, String)],
    options: ClientOptions<'_>,
) -> Result<LlmClient> {
    let api_key = required_api_key(config, "Aliyun")?;
    if aliyun_prefers_compatible_mode(config) {
        openai_compatible_client(
            api_key,
            aliyun_base_url(config),
            &config.name,
            extra_headers,
            options,
        )
    } else {
        build_client(
            LlmClient::builder().aliyun(api_key),
            provider_base_url(config, ALIYUN_BASE_URL),
            options,
        )
    }
}

fn effective_openai_compatible_headers(config: &ProviderConfig) -> Vec<(String, String)> {
    let mut headers = config.extra_headers.clone();
    if config.provider_type == ProviderType::OpenCodeGo
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-opencode-session"))
    {
        headers.push((
            "x-opencode-session".to_string(),
            opencode_go_session_id(config),
        ));
    }
    headers
}

fn opencode_go_session_id(config: &ProviderConfig) -> String {
    let seed = format!(
        "{}|{}",
        config.id,
        config.api_base.as_deref().unwrap_or_default()
    );
    let digest = Sha256::digest(seed.as_bytes());
    format!(
        "ses_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
    )
}

fn canonical_extra_header_name(name: &str) -> &str {
    if name.eq_ignore_ascii_case("Authorization") {
        "Authorization"
    } else if name.eq_ignore_ascii_case("User-Agent") {
        "User-Agent"
    } else {
        name
    }
}

fn openai_compatible_client(
    api_key: &str,
    base_url: &str,
    service_name: &str,
    extra_headers: &[(String, String)],
    options: ClientOptions<'_>,
) -> Result<LlmClient> {
    let mut builder = ProviderBuilder::new(
        OpenAIProtocol::with_service(api_key, service_name),
        base_url,
    )
    .timeout(options.timeout_secs);

    if !extra_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("User-Agent"))
    {
        builder = builder.header("User-Agent", &format!("llm-connector/{service_name}"));
    }

    if let Some(proxy_url) = options.proxy_url {
        builder = builder.proxy(proxy_url);
    }

    for (name, value) in extra_headers {
        builder = builder.header(canonical_extra_header_name(name), value);
    }

    let provider = builder.build()?;
    Ok(LlmClient::from_provider(Arc::new(provider)))
}

fn azure_openai_client(config: &ProviderConfig, options: ClientOptions<'_>) -> Result<LlmClient> {
    let api_key = required_api_key(config, "Azure OpenAI")?;
    let endpoint = required_base_url(config, "Azure OpenAI")?;
    let api_version = config
        .api_version
        .as_deref()
        .unwrap_or("2024-02-15-preview");

    if let Some(proxy_url) = options.proxy_url {
        let protocol = OpenAIProtocol::with_service(api_key, "azure-openai");
        let client =
            HttpClient::with_config(endpoint, Some(options.timeout_secs), Some(proxy_url))?
                .with_header("api-key".to_string(), api_key.to_string())
                .with_header("api-version".to_string(), api_version.to_string());
        let provider = GenericProvider::new(protocol, client);
        return Ok(LlmClient::from_provider(Arc::new(provider)));
    }

    build_client(
        LlmClient::builder().azure_openai(api_key, endpoint, api_version),
        endpoint,
        options,
    )
}

fn required_api_key<'a>(config: &'a ProviderConfig, provider_name: &str) -> Result<&'a str> {
    config
        .api_key
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("API key required for {provider_name}"))
}

fn required_base_url<'a>(config: &'a ProviderConfig, provider_name: &str) -> Result<&'a str> {
    config
        .api_base
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Base URL required for {provider_name}"))
}

fn provider_base_url<'a>(config: &'a ProviderConfig, default_base_url: &'static str) -> &'a str {
    config.api_base.as_deref().unwrap_or(default_base_url)
}

/// 该 provider 类型开箱可用的默认 API Base URL，供设置表单预填。
///
/// 返回 `None` 表示没有通用默认值（自建 / 代理类服务、企业专属端点），
/// 必须由用户显式填写。这里的取值与 [`client_from_config`] 的兜底地址同源，
/// 由测试 `preset_provider_types_build_client_without_explicit_base_url` 守住一致性。
pub fn default_api_base(provider_type: ProviderType) -> Option<&'static str> {
    match provider_type {
        ProviderType::OpenAI => Some(OPENAI_BASE_URL),
        ProviderType::Anthropic => Some(ANTHROPIC_BASE_URL),
        ProviderType::Aliyun => Some(ALIYUN_BASE_URL),
        ProviderType::Zhipu => Some(ZHIPU_BASE_URL),
        ProviderType::Ollama => Some(OLLAMA_BASE_URL),
        ProviderType::Volcengine => Some(VOLCENGINE_BASE_URL),
        ProviderType::Moonshot => Some(MOONSHOT_BASE_URL),
        ProviderType::DeepSeek => Some(DEEPSEEK_BASE_URL),
        ProviderType::Google => Some(GOOGLE_BASE_URL),
        ProviderType::OpenRouter => Some(OPENROUTER_BASE_URL),
        ProviderType::MiniMax => Some(MINIMAX_BASE_URL),
        ProviderType::SiliconFlow => Some(SILICONFLOW_BASE_URL),
        ProviderType::TencentHunyuan => Some(HUNYUAN_BASE_URL),
        ProviderType::Xiaomi => Some(XIAOMI_BASE_URL),
        ProviderType::Xinference => Some(XINFERENCE_BASE_URL),
        ProviderType::OpenCodeGo => Some(OPENCODE_GO_BASE_URL),
        ProviderType::Infistar => Some(INFISTAR_BASE_URL),
        ProviderType::AzureOpenAI | ProviderType::OpenAICompatible => None,
    }
}

fn aliyun_base_url(config: &ProviderConfig) -> &str {
    config
        .api_base
        .as_deref()
        .unwrap_or(ALIYUN_COMPATIBLE_BASE_URL)
}

fn aliyun_prefers_compatible_mode(config: &ProviderConfig) -> bool {
    config.model.starts_with("qwen3.5-")
        || config
            .api_base
            .as_deref()
            .map(|base_url| base_url.contains("/compatible-mode/"))
            .unwrap_or(false)
}

impl LlmConnector {
    /// 把供应商级请求头并入本次请求；请求自带同名头优先。
    fn request_with_config_headers(&self, request: &ChatRequest) -> ChatRequest {
        if self.extra_headers.is_empty() {
            return request.clone();
        }
        let mut headers: HashMap<String, String> = self
            .extra_headers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        if let Some(extra) = request.extra_headers.as_ref() {
            headers.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        let mut request = request.clone();
        request.extra_headers = Some(headers);
        request
    }

    /// 是否真的走 `/responses`。
    ///
    /// 只有协议自身声明支持 Responses API 时才切换；其它协议（Anthropic、Gemini、
    /// Ollama……）即便用户选了 Responses，也继续用各自的 chat 通道，避免把请求
    /// 转换成对方并不认识的 `/responses` 报文。
    fn uses_responses_api(&self) -> bool {
        self.api_mode == ApiMode::Responses && self.client.capabilities().supports_responses_api
    }

    fn uses_responses_api_for(&self, model: &str) -> bool {
        self.uses_responses_api() || self.responses_required_models.read().contains(model)
    }
}

#[async_trait]
impl LlmProvider for LlmConnector {
    async fn chat(&self, request: &ChatRequest) -> Result<String> {
        Ok(self.chat_completion(request).await?.content)
    }

    async fn chat_completion(&self, request: &ChatRequest) -> Result<ChatResponse> {
        if self.uses_responses_api_for(&request.model) {
            return self.chat_completion_via_responses(request).await;
        }
        let request = self.request_with_config_headers(request);
        Ok(self.client.chat(&request).await?)
    }

    async fn chat_completion_via_responses(&self, request: &ChatRequest) -> Result<ChatResponse> {
        if !self.client.capabilities().supports_responses_api {
            anyhow::bail!("{} does not support Responses API", self.provider_name());
        }
        let request = self.request_with_config_headers(request);
        let mut responses_request = chat_request_to_responses_request(&request)?;
        responses_request.disable_chat_fallback = !self.uses_responses_api();
        // 非流式调用不应该被请求里残留的 stream 标记带进 SSE 分支。
        responses_request.stream = None;
        let response = self.client.invoke_responses(&responses_request).await?;
        if !self.uses_responses_api() {
            self.responses_required_models
                .write()
                .insert(request.model.clone());
        }
        Ok(responses_response_to_chat_response(&response))
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream> {
        if self.uses_responses_api_for(&request.model) {
            return self.chat_stream_via_responses(request).await;
        }
        let request = self.request_with_config_headers(request);
        let stream = self.client.chat_stream(&request).await?;
        Ok(Box::pin(futures::stream::StreamExt::map(
            stream,
            |result| result.map_err(|e| anyhow::anyhow!("{}", e)),
        )))
    }

    async fn chat_stream_via_responses(&self, request: &ChatRequest) -> Result<ChatStream> {
        if !self.client.capabilities().supports_responses_api {
            anyhow::bail!("{} does not support Responses API", self.provider_name());
        }
        let request = self.request_with_config_headers(request);
        let mut responses_request = chat_request_to_responses_request(&request)?;
        responses_request.disable_chat_fallback = !self.uses_responses_api();
        let stream = self
            .client
            .invoke_responses_stream(&responses_request)
            .await?;
        if !self.uses_responses_api() {
            self.responses_required_models
                .write()
                .insert(request.model.clone());
        }
        let stream = responses_stream_to_chat_stream(stream);
        Ok(Box::pin(futures::stream::StreamExt::map(
            stream,
            |result| result.map_err(|e| anyhow::anyhow!("{}", e)),
        )))
    }

    async fn models(&self) -> Result<Vec<String>> {
        let models = self.client.models().await?;
        Ok(models)
    }

    fn provider_name(&self) -> &str {
        self.provider_type.as_str()
    }

    fn supports_responses_api(&self) -> bool {
        self.client.capabilities().supports_responses_api
    }

    fn supports_reasoning_effort(&self) -> bool {
        self.client.capabilities().reasoning_request_strategy
            == llm_connector::protocols::common::capabilities::ReasoningRequestStrategy::ReasoningEffort
    }

    /// llm-connector 的各协议适配器都会在流尾写入 `finish_reason`（OpenAI 兼容协议的
    /// 终包、`/responses` 的 completed/incomplete 事件、Anthropic 的 message_delta、
    /// Ollama 的 done 分片），因此缺失它即代表流被异常中断。
    fn enforces_stream_finish_reason(&self) -> bool {
        true
    }
}

pub fn create_message(role: Role, content: impl Into<String>) -> Message {
    Message::text(role, content)
}

pub fn user_message(content: impl Into<String>) -> Message {
    create_message(Role::User, content)
}

pub fn assistant_message(content: impl Into<String>) -> Message {
    create_message(Role::Assistant, content)
}

pub fn system_message(content: impl Into<String>) -> Message {
    create_message(Role::System, content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm_connector::types::ChatResponse;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct TextOnlyProvider;

    #[async_trait]
    impl LlmProvider for TextOnlyProvider {
        async fn chat(&self, _request: &ChatRequest) -> Result<String> {
            Ok("plain answer".to_string())
        }

        async fn chat_stream(&self, _request: &ChatRequest) -> Result<ChatStream> {
            Ok(Box::pin(futures::stream::empty()))
        }

        async fn models(&self) -> Result<Vec<String>> {
            Ok(vec!["text-only".to_string()])
        }

        fn provider_name(&self) -> &str {
            "text-only"
        }
    }

    #[tokio::test]
    async fn provider_default_chat_completion_wraps_text_response() {
        let provider = TextOnlyProvider;
        let request = ChatRequest {
            model: "text-only".to_string(),
            messages: vec![Message::text(Role::User, "hello")],
            ..Default::default()
        };

        let response: ChatResponse = provider
            .chat_completion(&request)
            .await
            .expect("default chat_completion should call chat");

        assert_eq!("plain answer", response.content);
        assert!(!response.has_tool_calls());
    }

    #[test]
    fn provider_base_url_prefers_configured_value() {
        let config = ProviderConfig {
            api_base: Some("https://custom.example.com".to_string()),
            ..Default::default()
        };

        assert_eq!(
            provider_base_url(&config, OPENAI_BASE_URL),
            "https://custom.example.com"
        );
    }

    #[test]
    fn provider_base_url_uses_default_when_config_missing() {
        let config = ProviderConfig::default();

        assert_eq!(provider_base_url(&config, OLLAMA_BASE_URL), OLLAMA_BASE_URL);
    }

    #[test]
    fn aliyun_prefers_compatible_mode_for_qwen35_models() {
        let config = ProviderConfig {
            provider_type: ProviderType::Aliyun,
            model: "qwen3.5-plus".to_string(),
            ..Default::default()
        };

        assert!(aliyun_prefers_compatible_mode(&config));
        assert_eq!(aliyun_base_url(&config), ALIYUN_COMPATIBLE_BASE_URL);
    }

    #[test]
    fn aliyun_prefers_compatible_mode_for_explicit_compatible_base_url() {
        let config = ProviderConfig {
            provider_type: ProviderType::Aliyun,
            api_base: Some("https://dashscope.aliyuncs.com/compatible-mode/v1".to_string()),
            model: "qwen-plus".to_string(),
            ..Default::default()
        };

        assert!(aliyun_prefers_compatible_mode(&config));
        assert_eq!(
            aliyun_base_url(&config),
            "https://dashscope.aliyuncs.com/compatible-mode/v1"
        );
    }

    #[test]
    fn aliyun_keeps_private_protocol_for_non_compatible_models() {
        let config = ProviderConfig {
            provider_type: ProviderType::Aliyun,
            api_base: Some("https://dashscope.aliyuncs.com".to_string()),
            model: "qwen-plus".to_string(),
            ..Default::default()
        };

        assert!(!aliyun_prefers_compatible_mode(&config));
    }

    fn assert_invalid_proxy_error(result: Result<LlmConnector>) {
        let error = match result {
            Ok(_) => panic!("无效代理地址应阻止 LLM client 构建"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("Invalid proxy URL"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn connector_proxy_rejects_invalid_proxy_for_openai_builder_path() {
        let config = ProviderConfig {
            provider_type: ProviderType::OpenAI,
            api_key: Some("sk-test".to_string()),
            model: "gpt-4o-mini".to_string(),
            ..Default::default()
        };

        assert_invalid_proxy_error(LlmConnector::from_config_with_proxy(
            &config,
            Some("http://"),
        ));
    }

    #[test]
    fn connector_proxy_rejects_invalid_proxy_for_openai_compatible_path() {
        let config = ProviderConfig {
            provider_type: ProviderType::OpenAICompatible,
            name: "custom".to_string(),
            api_key: Some("sk-test".to_string()),
            api_base: Some("https://llm.example.com/v1".to_string()),
            model: "custom-model".to_string(),
            ..Default::default()
        };

        assert_invalid_proxy_error(LlmConnector::from_config_with_proxy(
            &config,
            Some("http://"),
        ));
    }

    #[test]
    fn openai_compatible_without_api_key_builds_for_keyless_local_gateway() {
        let config = ProviderConfig {
            provider_type: ProviderType::OpenAICompatible,
            name: "magpie".to_string(),
            api_key: None,
            api_base: Some("http://127.0.0.1:3425/v1".to_string()),
            model: "deepseek-v4-flash".to_string(),
            ..Default::default()
        };

        LlmConnector::from_config(&config).expect("无需鉴权的本地 OpenAI 兼容网关不应要求 API key");
    }

    #[test]
    fn openai_compatible_still_requires_api_base() {
        let config = ProviderConfig {
            provider_type: ProviderType::OpenAICompatible,
            name: "magpie".to_string(),
            api_key: None,
            api_base: None,
            model: "deepseek-v4-flash".to_string(),
            ..Default::default()
        };

        let error = LlmConnector::from_config(&config)
            .err()
            .expect("OpenAI 兼容端点必须显式配置 API Base");

        assert_eq!("Base URL required for OpenAI Compatible", error.to_string());
    }

    #[tokio::test]
    async fn openai_compatible_client_sends_configured_extra_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0u8; 4096];
            let bytes_read = socket.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..bytes_read]).to_string();
            let body = r#"{"object":"list","data":[{"id":"custom-model"}]}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .expect("write response");
            request
        });

        let config = ProviderConfig {
            provider_type: ProviderType::OpenAICompatible,
            name: "opencode-go".to_string(),
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/v1")),
            model: "custom-model".to_string(),
            extra_headers: vec![
                ("x-opencode-session".to_string(), "ses_test".to_string()),
                ("user-agent".to_string(), "opencode-navop-test".to_string()),
                (
                    "authorization".to_string(),
                    "Bearer custom-test".to_string(),
                ),
            ],
            ..Default::default()
        };

        let connector = LlmConnector::from_config(&config).expect("build connector");
        let models = connector.models().await.expect("load models");
        assert_eq!(vec!["custom-model"], models);

        let request = server.await.expect("server task");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-opencode-session: ses_test"),
            "missing custom session header in request: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("user-agent: opencode-navop-test"),
            "custom User-Agent should override the default: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer custom-test"),
            "custom Authorization should override the API-key default: {request}"
        );
        assert_eq!(
            1,
            request
                .to_ascii_lowercase()
                .matches("authorization:")
                .count(),
            "custom Authorization should not be duplicated: {request}"
        );
    }

    #[test]
    fn opencode_go_uses_a_stable_auto_session_header_without_duplicates() {
        let config = ProviderConfig {
            id: 505,
            name: "OpenCode Go".to_string(),
            provider_type: ProviderType::OpenCodeGo,
            api_key: Some("sk-test".to_string()),
            api_base: Some("https://opencode.ai/inference/go/openai/v1".to_string()),
            model: "deepseek-v4.1-flash".to_string(),
            ..Default::default()
        };

        let first = effective_openai_compatible_headers(&config);
        let second = effective_openai_compatible_headers(&config);
        let session_values = first
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("x-opencode-session"))
            .map(|(_, value)| value)
            .collect::<Vec<_>>();

        assert_eq!(first, second);
        assert_eq!(1, session_values.len());
        assert!(session_values[0].starts_with("ses_"));
    }

    #[test]
    fn opencode_go_keeps_an_explicit_session_header() {
        let config = ProviderConfig {
            id: 505,
            name: "OpenCode Go".to_string(),
            provider_type: ProviderType::OpenCodeGo,
            api_key: Some("sk-test".to_string()),
            api_base: Some("https://opencode.ai/inference/go/openai/v1".to_string()),
            model: "deepseek-v4.1-flash".to_string(),
            extra_headers: vec![("X-OpenCode-Session".to_string(), "ses_custom".to_string())],
            ..Default::default()
        };

        let headers = effective_openai_compatible_headers(&config);
        let sessions = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("x-opencode-session"))
            .collect::<Vec<_>>();

        assert_eq!(1, sessions.len());
        assert_eq!("X-OpenCode-Session", sessions[0].0);
        assert_eq!("ses_custom", sessions[0].1);
    }

    #[tokio::test]
    async fn opencode_go_loads_models_from_the_go_v1_models_endpoint() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0u8; 4096];
            let bytes_read = socket.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..bytes_read]).to_string();
            let body = r#"{"object":"list","data":[{"id":"glm-5.3"}]}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .expect("write response");
            request
        });

        let config = ProviderConfig {
            id: 505,
            name: "OpenCode Go".to_string(),
            provider_type: ProviderType::OpenCodeGo,
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/inference/go/openai/v1")),
            model: "glm-5.3".to_string(),
            ..Default::default()
        };

        let connector = LlmConnector::from_config(&config).expect("build connector");
        let models = connector.models().await.expect("load models");
        assert_eq!(vec!["glm-5.3"], models);

        let request = server.await.expect("server task");
        assert!(
            request.starts_with("GET /inference/go/v1/models "),
            "unexpected model request path: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-opencode-session: ses_"),
            "model request should include the automatic session header: {request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-test"),
            "model request should use bearer authentication: {request}"
        );
    }

    #[test]
    fn connector_proxy_rejects_invalid_proxy_for_azure_openai_path() {
        let config = ProviderConfig {
            provider_type: ProviderType::AzureOpenAI,
            api_key: Some("sk-test".to_string()),
            api_base: Some("https://example.openai.azure.com".to_string()),
            api_version: Some("2024-02-15-preview".to_string()),
            model: "gpt-4o-mini".to_string(),
            ..Default::default()
        };

        assert_invalid_proxy_error(LlmConnector::from_config_with_proxy(
            &config,
            Some("http://"),
        ));
    }

    #[test]
    fn connector_proxy_rejects_invalid_proxy_for_ollama_builder_path() {
        let config = ProviderConfig {
            provider_type: ProviderType::Ollama,
            model: "llama3.2".to_string(),
            ..Default::default()
        };

        assert_invalid_proxy_error(LlmConnector::from_config_with_proxy(
            &config,
            Some("http://"),
        ));
    }

    #[tokio::test]
    async fn successful_responses_fallback_is_reused_for_later_chat_calls() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept request");
                let mut request = vec![0u8; 8192];
                let bytes_read = socket.read(&mut request).await.expect("read request");
                let request = String::from_utf8_lossy(&request[..bytes_read]).to_string();
                paths.push(request.lines().next().unwrap_or_default().to_string());
                let body = r#"{"id":"resp_1","object":"response","created_at":7,"model":"gpt-6-astra","status":"completed","output":[],"usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}}"#;
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                        .as_bytes(),
                    )
                    .await
                    .expect("write response");
            }
            paths
        });

        let config = ProviderConfig {
            name: "learned-responses".to_string(),
            provider_type: ProviderType::OpenAICompatible,
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/v1")),
            model: "gpt-6-astra".to_string(),
            ..Default::default()
        };
        let connector = LlmConnector::from_config(&config).expect("build connector");
        let request = ChatRequest {
            model: "gpt-6-astra".to_string(),
            messages: vec![Message::text(Role::User, "hi")],
            ..Default::default()
        };

        connector
            .chat_completion_via_responses(&request)
            .await
            .expect("explicit Responses fallback");
        connector
            .chat_completion(&request)
            .await
            .expect("learned route should handle the next normal call");

        let paths = server.await.expect("server task");
        assert_eq!(paths.len(), 2);
        assert!(
            paths
                .iter()
                .all(|line| line.starts_with("POST /v1/responses ")),
            "后续普通调用应复用已学习的 Responses 路由: {paths:?}"
        );
    }

    #[tokio::test]
    async fn configured_responses_mode_keeps_legacy_chat_fallback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept request");
                let mut buffer = vec![0u8; 8192];
                let bytes_read = socket.read(&mut buffer).await.expect("read request");
                let request = String::from_utf8_lossy(&buffer[..bytes_read]).to_string();
                let is_responses = request.starts_with("POST /v1/responses ");
                paths.push(request.lines().next().unwrap_or_default().to_string());
                let (status, body) = if is_responses {
                    ("404 Not Found", r#"{"error":{"message":"not found"}}"#)
                } else {
                    (
                        "200 OK",
                        r#"{"id":"chat_1","object":"chat.completion","created":7,"model":"gpt-4.1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#,
                    )
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len(),
                        )
                        .as_bytes(),
                    )
                    .await
                    .expect("write response");
            }
            paths
        });

        let config = ProviderConfig {
            name: "configured-responses-fallback".to_string(),
            provider_type: ProviderType::OpenAICompatible,
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/v1")),
            model: "gpt-4.1".to_string(),
            api_mode: ApiMode::Responses,
            ..Default::default()
        };
        let connector = LlmConnector::from_config(&config).expect("build connector");
        let request = ChatRequest {
            model: "gpt-4.1".to_string(),
            messages: vec![Message::text(Role::User, "hi")],
            ..Default::default()
        };

        let response = connector
            .chat_completion(&request)
            .await
            .expect("显式 Responses 配置应保留旧 Chat 回退");

        assert_eq!(response.content, "ok");
        let paths = server.await.expect("server task");
        assert_eq!(paths.len(), 2);
        assert!(paths[0].starts_with("POST /v1/responses "));
        assert!(paths[1].starts_with("POST /v1/chat/completions "));
    }

    #[tokio::test]
    async fn failed_direct_responses_request_is_not_learned() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept request");
                let mut buffer = vec![0u8; 8192];
                let bytes_read = socket.read(&mut buffer).await.expect("read request");
                let request = String::from_utf8_lossy(&buffer[..bytes_read]).to_string();
                let is_responses = request.starts_with("POST /v1/responses ");
                let (status, body) = if is_responses {
                    ("404 Not Found", r#"{"error":{"message":"not found"}}"#)
                } else {
                    (
                        "200 OK",
                        r#"{"id":"chat_1","object":"chat.completion","created":7,"model":"gpt-6-astra","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#,
                    )
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len(),
                        )
                        .as_bytes(),
                    )
                    .await
                    .expect("write response");
                requests.push(request);
            }
            requests
        });

        let config = ProviderConfig {
            name: "responses-404".to_string(),
            provider_type: ProviderType::OpenAICompatible,
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/v1")),
            model: "gpt-6-astra".to_string(),
            ..Default::default()
        };
        let connector = LlmConnector::from_config(&config).expect("build connector");
        let request = ChatRequest {
            model: "gpt-6-astra".to_string(),
            messages: vec![Message::text(Role::User, "hi")],
            reasoning_effort: Some(llm_connector::types::ReasoningEffort::Medium),
            ..Default::default()
        };

        connector
            .chat_completion_via_responses(&request)
            .await
            .expect_err("直接 Responses 404 不应被当成成功");
        connector
            .chat_completion(&request)
            .await
            .expect("未学习失败路由，下一次应直接走 Chat");

        let requests = server.await.expect("server task");
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("POST /v1/responses "));
        assert!(requests[1].starts_with("POST /v1/chat/completions "));
        assert!(
            requests[1].contains("\"reasoning_effort\":\"medium\""),
            "回退 Chat 不应丢失原推理档位: {}",
            requests[1]
        );
    }

    /// 选择 Responses 接口后，chat 请求必须发到 `/responses`，响应也要还原成
    /// `ChatResponse`（issue #565：豆包等端点只提供 `/responses`）。
    #[tokio::test]
    async fn responses_api_mode_sends_chat_requests_to_the_responses_endpoint() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0u8; 8192];
            let bytes_read = socket.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..bytes_read]).to_string();
            let body = r#"{"id":"resp_1","object":"response","created_at":7,"model":"gpt-4.1","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"你好"}]}],"usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .expect("write response");
            request
        });

        let config = ProviderConfig {
            id: 46,
            name: "responses".to_string(),
            provider_type: ProviderType::OpenAICompatible,
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/v1")),
            model: "gpt-4.1".to_string(),
            api_mode: ApiMode::Responses,
            ..Default::default()
        };
        let connector = LlmConnector::from_config(&config).expect("build connector");
        let request = ChatRequest {
            model: "gpt-4.1".to_string(),
            messages: vec![Message::text(Role::User, "hi")],
            ..Default::default()
        };

        let response = connector
            .chat_completion(&request)
            .await
            .expect("chat through the responses api");
        assert_eq!("你好", response.content);
        assert_eq!(3, response.prompt_tokens());

        let request = server.await.expect("server task");
        assert!(
            request.starts_with("POST /v1/responses "),
            "unexpected request path: {request}"
        );
        assert!(
            !request.to_ascii_lowercase().contains("/chat/completions"),
            "Responses 模式不应再请求 chat/completions: {request}"
        );
        assert!(
            request.contains("\"input\""),
            "chat 消息应转成 Responses input: {request}"
        );
    }

    /// 默认的 Chat Completions 模式必须保持原有端点，避免这次改造改变老行为。
    #[tokio::test]
    async fn chat_completions_api_mode_keeps_the_chat_endpoint() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0u8; 8192];
            let bytes_read = socket.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..bytes_read]).to_string();
            let body = r#"{"id":"chatcmpl_1","object":"chat.completion","created":7,"model":"gpt-4.1","choices":[{"index":0,"message":{"role":"assistant","content":"你好"},"finish_reason":"stop"}]}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .expect("write response");
            request
        });

        let config = ProviderConfig {
            id: 47,
            name: "chat".to_string(),
            provider_type: ProviderType::OpenAICompatible,
            api_key: Some("sk-test".to_string()),
            api_base: Some(format!("http://{address}/v1")),
            model: "gpt-4.1".to_string(),
            ..Default::default()
        };
        let connector = LlmConnector::from_config(&config).expect("build connector");
        let request = ChatRequest {
            model: "gpt-4.1".to_string(),
            messages: vec![Message::text(Role::User, "hi")],
            ..Default::default()
        };

        let response = connector
            .chat_completion(&request)
            .await
            .expect("chat through the chat completions api");
        assert_eq!("你好", response.content);

        let request = server.await.expect("server task");
        assert!(
            request.starts_with("POST /v1/chat/completions "),
            "默认模式应保持 chat/completions 端点: {request}"
        );
    }

    /// 不支持 Responses API 的协议即使配置成 Responses，也必须继续走自己的 chat 通道，
    /// 不能把请求改写成对方不认识的 `/responses` 报文。
    #[tokio::test]
    async fn responses_mode_falls_back_to_chat_for_protocols_without_responses_support() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0u8; 8192];
            let bytes_read = socket.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..bytes_read]).to_string();
            let body = r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"model":"claude-test","stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .expect("write response");
            request
        });

        let config = ProviderConfig {
            id: 48,
            name: "anthropic".to_string(),
            provider_type: ProviderType::Anthropic,
            api_key: Some("sk-ant-test".to_string()),
            api_base: Some(format!("http://{address}")),
            model: "claude-test".to_string(),
            api_mode: ApiMode::Responses,
            ..Default::default()
        };
        let connector = LlmConnector::from_config(&config).expect("build connector");
        let request = ChatRequest {
            model: "claude-test".to_string(),
            messages: vec![Message::text(Role::User, "hi")],
            ..Default::default()
        };

        connector
            .chat_completion(&request)
            .await
            .expect("chat through the anthropic protocol");

        let request = server.await.expect("server task");
        assert!(
            request.starts_with("POST /v1/messages "),
            "不支持 Responses 的协议应继续走自身端点: {request}"
        );
    }

    /// 新增供应商预置的默认地址。锁定取值，避免以后被无意改掉。
    #[test]
    fn added_providers_expose_preset_api_base_urls() {
        assert_eq!(
            Some("https://openrouter.ai/api/v1"),
            default_api_base(ProviderType::OpenRouter)
        );
        assert_eq!(
            Some("https://api.minimaxi.com/v1"),
            default_api_base(ProviderType::MiniMax)
        );
        assert_eq!(
            Some("https://api.siliconflow.cn/v1"),
            default_api_base(ProviderType::SiliconFlow)
        );
        assert_eq!(
            Some("https://api.hunyuan.cloud.tencent.com/v1"),
            default_api_base(ProviderType::TencentHunyuan)
        );
        assert_eq!(
            Some("https://api.xiaomimimo.com/v1"),
            default_api_base(ProviderType::Xiaomi)
        );
        assert_eq!(
            Some("http://127.0.0.1:9997/v1"),
            default_api_base(ProviderType::Xinference)
        );
        assert_eq!(
            Some("https://opencode.ai/inference/go/openai/v1"),
            default_api_base(ProviderType::OpenCodeGo)
        );
    }

    /// 用户必须显式提供端点的类型不得有预置值，否则设置页会预填出一个错误地址。
    #[test]
    fn explicit_endpoint_providers_have_no_preset_api_base_url() {
        assert_eq!(None, default_api_base(ProviderType::OpenAICompatible));
        assert_eq!(None, default_api_base(ProviderType::AzureOpenAI));
    }

    /// 契约测试：凡是声明了预置地址的类型，都必须能在用户不填 base_url 的情况下建出 client。
    /// 这条同时守住「预置地址」与 `client_from_config` 分支的一致性。
    #[test]
    fn preset_provider_types_build_client_without_explicit_base_url() {
        let mut checked = 0;

        for provider_type in ProviderType::all() {
            if default_api_base(provider_type).is_none() {
                continue;
            }

            let config = ProviderConfig {
                provider_type,
                api_key: Some("test-key".to_string()),
                model: "test-model".to_string(),
                ..Default::default()
            };

            assert!(
                LlmConnector::from_config(&config).is_ok(),
                "{} 声明了预置地址却无法在未填 base_url 时构建 client",
                provider_type.as_str()
            );
            checked += 1;
        }

        // 防止测试因 all() 被清空而空转通过。
        assert!(checked >= 13, "只校验到 {checked} 个类型，疑似漏配");
    }
}
