//! 模型桥接:把 onetcli 的 [`LlmProvider`] 适配为 agent_runtime 的 [`ModelClient`]。
//!
//! `agent_runtime` 刻意只依赖 `llm-connector` 类型、通过 [`ModelClient`] trait 抽象模型,
//! 不直接耦合 `one-core`。本模块作为**集成胶水**,把已配置的 [`LlmProvider`] 包装成
//! `ModelClient`:
//! - [`LlmModelClient::complete`] 走非流式 `chat_completion`,保留 `tool_calls`(支撑 Planner
//!   的 function-calling 闭环);
//! - [`LlmModelClient::complete_stream`] 走 `chat_stream`,把增量映射为 `TextDelta` 实现逐段输出。
//!
//! [`build_runtime`] 则用一个 `ModelClient` 装配出可直接驱动的 [`Runtime`]
//! (内部使用 [`LlmPlanner`])。

use std::collections::VecDeque;
use std::sync::Arc;

use self::finish_reason::{FinishVerdict, evaluate as evaluate_finish_reason};
use self::model_policy::{
    rejects_reasoning_none, should_disable_function_calling_for_model,
    should_disable_tool_choice_for_model, should_stream_tools_via_completion,
    suggests_responses_api, tool_conflict_retry_request,
};
use self::stream_tools::merge_stream_tool_calls;
use agent_runtime::model::{
    ModelClient, ModelRequest, ModelResponse, ModelStream, ModelStreamEvent, TokenUsage, ToolCall,
    model_response_into_stream,
};
use agent_runtime::{Runtime, RuntimeError, RuntimeServices, ToolRegistry, ToolRouter};
use async_trait::async_trait;
use futures::StreamExt;
use futures::stream;
use llm_connector::types::ReasoningEffort;
use one_core::llm::{
    ChatRequest, GlobalProviderState, LlmConnector, LlmProvider, ProviderConfig,
    extract_stream_text_parts,
};
use rust_i18n::t;

mod finish_reason;
mod model_policy;
mod stream_tools;
#[cfg(test)]
mod tests;

const DEBUG_PREVIEW_CHARS: usize = 1200;

/// 没有任何已启用 provider 时仍需要一个可创建会话的 Runtime。
///
/// 聊天壳、会话历史和 ACP 都不依赖本地模型真正可用；只有本地后端发起一轮
/// 采样时才需要。这里把失败推迟到采样点，避免空配置直接把整个 AI 页面挡住。
struct UnconfiguredModelClient;

#[async_trait]
impl ModelClient for UnconfiguredModelClient {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        Err(RuntimeError::model(
            t!("AgentUi.configure_model_before_send").to_string(),
        ))
    }

    fn model_name(&self) -> &str {
        "unconfigured"
    }
}

pub(crate) fn build_unconfigured_runtime(registry: ToolRegistry) -> anyhow::Result<Arc<Runtime>> {
    build_runtime(Arc::new(UnconfiguredModelClient), registry)
}

/// 把 [`LlmProvider`] 适配为 agent_runtime 的 [`ModelClient`]。
///
/// 持有一个具体 provider 快照与采样参数(模型名 / 温度 / 最大 token)。切换 provider
/// 或模型时,调用方应重建一个新的 `LlmModelClient`(进而重建 [`Runtime`])。
pub struct LlmModelClient {
    provider: Arc<dyn LlmProvider>,
    model: String,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    /// 用户为该模型设置的默认思考级别；`None` 表示跟随上游默认。
    reasoning_effort: Option<ReasoningEffort>,
}

impl LlmModelClient {
    pub fn new(provider: Arc<dyn LlmProvider>, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            temperature: None,
            max_tokens: None,
            reasoning_effort: None,
        }
    }

    pub fn with_reasoning_effort(mut self, reasoning_effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(reasoning_effort);
        self
    }

    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// 把运行时的 [`ModelRequest`] 转换为 `llm-connector` 的 [`ChatRequest`]。
    fn to_chat_request(&self, request: ModelRequest) -> ChatRequest {
        let disable_function_calling =
            should_disable_function_calling_for_model(self.provider.provider_name(), &self.model);
        let disable_tool_choice =
            should_disable_tool_choice_for_model(self.provider.provider_name(), &self.model);

        let tools = if disable_function_calling {
            None
        } else {
            (!request.tools.is_empty()).then_some(request.tools)
        };
        // 先按用户设置发送；#487 的「工具 + 推理冲突」由调用层收到上游报错后
        // 自己带 `none` 重试（见 `tool_conflict_retry_request`），不按模型名预判。
        // 只有协议原生支持 `reasoning_effort` 才下发；Anthropic / 智谱这类走
        // 自己的 thinking 字段，硬塞这个参数会被 llm-connector 校验拒绝。
        let reasoning_effort = if self.provider.supports_reasoning_effort() {
            self.reasoning_effort
        } else {
            None
        };

        ChatRequest {
            model: self.model.clone(),
            messages: request.messages,
            tools,
            tool_choice: if disable_function_calling {
                None
            } else if disable_tool_choice {
                None
            } else {
                request.tool_choice
            },
            temperature: request.temperature.or(self.temperature),
            max_tokens: request.max_tokens.or(self.max_tokens),
            reasoning_effort,
            ..Default::default()
        }
    }
}

impl LlmModelClient {
    /// 只在协议支持 `reasoning_effort`、且上游明确提示冲突时，返回带 `none` 的请求副本。
    fn tool_conflict_retry(
        &self,
        chat_request: &ChatRequest,
        error: &anyhow::Error,
    ) -> Option<ChatRequest> {
        self.provider
            .supports_reasoning_effort()
            .then(|| tool_conflict_retry_request(chat_request, &error.to_string()))
            .flatten()
    }

    fn should_try_responses(&self, error: &anyhow::Error) -> bool {
        self.provider.supports_reasoning_effort()
            && self.provider.supports_responses_api()
            && suggests_responses_api(&error.to_string())
    }

    fn should_try_responses_after_none(&self, error: &anyhow::Error) -> bool {
        self.provider.supports_responses_api() && {
            let message = error.to_string();
            rejects_reasoning_none(&message) || suggests_responses_api(&message)
        }
    }

    async fn complete_via_responses(
        &self,
        chat_request: &ChatRequest,
    ) -> Result<llm_connector::types::ChatResponse, RuntimeError> {
        log_chat_request(
            self.provider.provider_name(),
            &self.model,
            "complete_responses_retry",
            chat_request,
        );
        tracing::warn!(
            model = %self.model,
            "Chat Completions 无法完成带工具的推理请求，保留原档位切换 Responses API"
        );
        self.provider
            .chat_completion_via_responses(chat_request)
            .await
            .map_err(|error| RuntimeError::model(format!("Responses API 兜底失败：{error}")))
    }

    async fn stream_via_responses(
        &self,
        chat_request: &ChatRequest,
    ) -> Result<one_core::llm::ChatStream, RuntimeError> {
        log_chat_request(
            self.provider.provider_name(),
            &self.model,
            "stream_responses_retry",
            chat_request,
        );
        tracing::warn!(
            model = %self.model,
            "Chat Completions 无法完成带工具的推理请求，保留原档位切换 Responses API"
        );
        self.provider
            .chat_stream_via_responses(chat_request)
            .await
            .map_err(|error| RuntimeError::model(format!("Responses API 兜底失败：{error}")))
    }

    async fn complete_with_reasoning_off_retry(
        &self,
        chat_request: &ChatRequest,
        retry: ChatRequest,
    ) -> Result<llm_connector::types::ChatResponse, RuntimeError> {
        log_chat_request(
            self.provider.provider_name(),
            &self.model,
            "complete_retry",
            &retry,
        );
        tracing::warn!(
            model = %self.model,
            "带工具请求与 reasoning_effort 冲突，改以 reasoning_effort=none 重试一次"
        );
        match self.provider.chat_completion(&retry).await {
            Ok(response) => Ok(response),
            Err(error) if self.should_try_responses_after_none(&error) => {
                self.complete_via_responses(chat_request).await
            }
            Err(error) => Err(RuntimeError::model(error.to_string())),
        }
    }

    async fn stream_with_reasoning_off_retry(
        &self,
        chat_request: &ChatRequest,
        retry: ChatRequest,
    ) -> Result<one_core::llm::ChatStream, RuntimeError> {
        log_chat_request(
            self.provider.provider_name(),
            &self.model,
            "complete_stream_retry",
            &retry,
        );
        tracing::warn!(
            model = %self.model,
            "带工具请求与 reasoning_effort 冲突，改以 reasoning_effort=none 重试一次"
        );
        match self.provider.chat_stream(&retry).await {
            Ok(stream) => Ok(stream),
            Err(error) if self.should_try_responses_after_none(&error) => {
                self.stream_via_responses(chat_request).await
            }
            Err(error) => Err(RuntimeError::model(error.to_string())),
        }
    }

    async fn complete_with_tool_conflict_retry(
        &self,
        chat_request: &ChatRequest,
    ) -> Result<llm_connector::types::ChatResponse, RuntimeError> {
        match self.provider.chat_completion(chat_request).await {
            Ok(response) => Ok(response),
            Err(error) => {
                if let Some(retry) = self.tool_conflict_retry(chat_request, &error) {
                    return self
                        .complete_with_reasoning_off_retry(chat_request, retry)
                        .await;
                }
                if self.should_try_responses(&error) {
                    return self.complete_via_responses(chat_request).await;
                }
                Err(RuntimeError::model(error.to_string()))
            }
        }
    }

    async fn stream_with_tool_conflict_retry(
        &self,
        chat_request: &ChatRequest,
    ) -> Result<one_core::llm::ChatStream, RuntimeError> {
        match self.provider.chat_stream(chat_request).await {
            Ok(stream) => Ok(stream),
            Err(error) => {
                if let Some(retry) = self.tool_conflict_retry(chat_request, &error) {
                    return self
                        .stream_with_reasoning_off_retry(chat_request, retry)
                        .await;
                }
                if self.should_try_responses(&error) {
                    return self.stream_via_responses(chat_request).await;
                }
                Err(RuntimeError::model(error.to_string()))
            }
        }
    }
}

#[async_trait]
impl ModelClient for LlmModelClient {
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        let chat_request = self.to_chat_request(request);
        log_chat_request(
            self.provider.provider_name(),
            &self.model,
            "complete",
            &chat_request,
        );
        tracing::debug!(
            model = %self.model,
            messages = chat_request.messages.len(),
            tools = chat_request.tools.as_ref().map(|t| t.len()).unwrap_or(0),
            "调用模型(complete)"
        );
        let response = self
            .complete_with_tool_conflict_retry(&chat_request)
            .await?;
        let tool_calls = response.tool_calls().to_vec();
        log_tool_calls(
            self.provider.provider_name(),
            &self.model,
            "complete_response",
            &tool_calls,
        );
        tracing::debug!(
            model = %self.model,
            text_len = response.content.len(),
            tool_calls = tool_calls.len(),
            "模型返回(complete)"
        );
        Ok(ModelResponse {
            text: (!response.content.is_empty()).then(|| response.content.clone()),
            tool_calls,
            usage: response.usage.map(token_usage_from_connector),
            ..ModelResponse::default()
        })
    }

    async fn complete_stream(&self, request: ModelRequest) -> Result<ModelStream, RuntimeError> {
        if !request.tools.is_empty()
            && should_stream_tools_via_completion(self.provider.provider_name(), &self.model)
        {
            let response = self.complete(request).await?;
            return Ok(model_response_into_stream(response));
        }

        let chat_request = self.to_chat_request(request);
        log_chat_request(
            self.provider.provider_name(),
            &self.model,
            "complete_stream",
            &chat_request,
        );
        tracing::debug!(
            model = %self.model,
            messages = chat_request.messages.len(),
            tools = chat_request.tools.as_ref().map(|t| t.len()).unwrap_or(0),
            "调用模型(complete_stream)"
        );
        let inner = self.stream_with_tool_conflict_retry(&chat_request).await?;

        // 状态机:逐段读取底层流,把文本映射为 TextDelta、把分片的工具调用聚合起来;
        // 最终 chunk 上的 token 计量映射为 Usage(Completed 也会带同一份)。
        // 流尽时补一条 Completed(完整文本 + 聚合后的工具调用)。
        let provider_name = self.provider.provider_name().to_string();
        let model = self.model.clone();
        // 协议保证流尾一定带 finish_reason 时,缺失就代表流被中断(而非正常结束)。
        let strict_finish_reason = self.provider.enforces_stream_finish_reason();
        let mapped = stream::unfold(
            StreamState::Streaming {
                provider_name,
                model,
                inner,
                text: String::new(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: None,
                pending_events: VecDeque::new(),
            },
            move |state| async move {
                match state {
                    StreamState::Streaming {
                        provider_name,
                        model,
                        mut inner,
                        mut text,
                        mut tool_calls,
                        mut usage,
                        mut finish_reason,
                        mut pending_events,
                    } => {
                        if let Some(event) = pending_events.pop_front() {
                            return Some((
                                Ok(event),
                                StreamState::Streaming {
                                    provider_name,
                                    model,
                                    inner,
                                    text,
                                    tool_calls,
                                    usage,
                                    finish_reason,
                                    pending_events,
                                },
                            ));
                        }
                        loop {
                            match inner.next().await {
                                Some(Ok(chunk)) => {
                                    if let Some(calls) = chunk
                                        .choices
                                        .first()
                                        .and_then(|c| c.delta.tool_calls.as_ref())
                                    {
                                        log_tool_calls(
                                            &provider_name,
                                            &model,
                                            "complete_stream_chunk",
                                            calls,
                                        );
                                    }
                                    if let Some(reason) = chunk
                                        .choices
                                        .first()
                                        .and_then(|choice| choice.finish_reason.clone())
                                    {
                                        finish_reason = Some(reason);
                                    }
                                    merge_stream_tool_calls(&mut tool_calls, &chunk);
                                    if let Some(reported) = chunk.usage.clone() {
                                        // 只在第一次收到时发事件;个别 provider 的
                                        // 累计型计量会随每个 chunk 重复,事件只表达
                                        // 「有计量了」,数值以最后一次为准。
                                        let mapped_usage = token_usage_from_connector(reported);
                                        if usage.is_none() {
                                            pending_events
                                                .push_back(ModelStreamEvent::Usage(mapped_usage));
                                        }
                                        usage = Some(mapped_usage);
                                    }
                                    let parts = extract_stream_text_parts(&chunk);
                                    if let Some(reasoning) = parts.reasoning {
                                        pending_events.push_back(ModelStreamEvent::ReasoningDelta(
                                            reasoning.to_string(),
                                        ));
                                    }
                                    if let Some(content) = parts.content {
                                        text.push_str(content);
                                        pending_events.push_back(ModelStreamEvent::TextDelta(
                                            content.to_string(),
                                        ));
                                    }
                                    if let Some(event) = pending_events.pop_front() {
                                        return Some((
                                            Ok(event),
                                            StreamState::Streaming {
                                                provider_name,
                                                model,
                                                inner,
                                                text,
                                                tool_calls,
                                                usage,
                                                finish_reason,
                                                pending_events,
                                            },
                                        ));
                                    }
                                    // 仅工具调用分片 / 空增量:继续读取下一段。
                                }
                                Some(Err(err)) => {
                                    let event = Err(RuntimeError::model(err.to_string()));
                                    return Some((event, StreamState::Done));
                                }
                                None => {
                                    log_tool_calls(
                                        &provider_name,
                                        &model,
                                        "complete_stream_response",
                                        &tool_calls,
                                    );
                                    tracing::debug!(
                                        text_len = text.len(),
                                        tool_calls = tool_calls.len(),
                                        finish_reason = ?finish_reason,
                                        "模型返回(complete_stream 聚合完成)"
                                    );
                                    let truncated = match evaluate_finish_reason(
                                        finish_reason.as_deref(),
                                        strict_finish_reason,
                                    ) {
                                        FinishVerdict::Failed(reason) => {
                                            // 流被异常中断/拒绝:半截文字不能当答复。
                                            tracing::warn!(
                                                finish_reason = ?finish_reason,
                                                %reason,
                                                "模型流以异常收尾,判定为失败"
                                            );
                                            let event = Err(RuntimeError::model(reason));
                                            return Some((event, StreamState::Done));
                                        }
                                        FinishVerdict::Truncated => {
                                            tracing::warn!(
                                                finish_reason = ?finish_reason,
                                                tool_calls = tool_calls.len(),
                                                "模型回复达到输出上限,内容可能被截断"
                                            );
                                            true
                                        }
                                        FinishVerdict::Finished => false,
                                    };
                                    let response = ModelResponse {
                                        text: (!text.is_empty()).then_some(text),
                                        tool_calls,
                                        usage,
                                        truncated,
                                    };
                                    let event = Ok(ModelStreamEvent::Completed(response));
                                    return Some((event, StreamState::Done));
                                }
                            }
                        }
                    }
                    StreamState::Done => None,
                }
            },
        );

        Ok(Box::pin(mapped))
    }

    fn model_name(&self) -> &str {
        &self.model
    }
}

fn log_chat_request(provider: &str, model: &str, stage: &str, request: &ChatRequest) {
    let tool_names = request
        .tools
        .as_ref()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| tool.function.name.as_str())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    tracing::debug!(
        provider,
        model,
        stage,
        messages = request.messages.len(),
        tools = ?tool_names,
        tool_choice = ?request.tool_choice,
        temperature = ?request.temperature,
        max_tokens = ?request.max_tokens,
        "LLM 请求摘要"
    );
    tracing::trace!(
        provider,
        model,
        stage,
        messages = %debug_json(&request.messages),
        tools = %debug_json(&request.tools),
        tool_choice = %debug_json(&request.tool_choice),
        "LLM 请求详情"
    );
}

fn log_tool_calls(provider: &str, model: &str, stage: &str, calls: &[ToolCall]) {
    let calls = calls.iter().map(debug_tool_call).collect::<Vec<_>>();
    tracing::debug!(
        provider,
        model,
        stage,
        tool_calls = ?calls,
        "LLM 工具调用字段"
    );
}

fn debug_tool_call(call: &ToolCall) -> String {
    format!(
        "id={}, index={:?}, type={}, name={}, args_len={}, args={}",
        call.id,
        call.index,
        call.call_type,
        call.function.name,
        call.function.arguments.len(),
        preview(&call.function.arguments)
    )
}

fn debug_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|err| format!("<json encode failed: {err}>"))
}

fn preview(value: &str) -> String {
    let mut out: String = value.chars().take(DEBUG_PREVIEW_CHARS).collect();
    if value.chars().count() > DEBUG_PREVIEW_CHARS {
        out.push_str("...<truncated>");
    }
    out
}

/// `stream::unfold` 映射的内部状态。
enum StreamState {
    /// 仍在转发底层流(携带底层流、已累积文本、已聚合的工具调用与计量)。
    Streaming {
        provider_name: String,
        model: String,
        inner: one_core::llm::ChatStream,
        text: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<TokenUsage>,
        /// 最近一次见到的 `finish_reason`;流尾用它判断这一轮是否完整。
        finish_reason: Option<String>,
        pending_events: VecDeque<ModelStreamEvent>,
    },
    /// 已产出 Completed,流结束。
    Done,
}

/// llm-connector 的 [`llm_connector::types::Usage`] 转运行时计量。
fn token_usage_from_connector(usage: llm_connector::types::Usage) -> TokenUsage {
    TokenUsage {
        prompt_tokens: usage.prompt_tokens as u64,
        completion_tokens: usage.completion_tokens as u64,
        total_tokens: usage.total_tokens as u64,
    }
}

/// 用一个 [`ModelClient`] 与工具注册表装配出可驱动的 [`Runtime`]。
///
/// Runtime 运行 codex 风格的 `AgentTask`:模型驱动,按需调用业务工具与
/// `update_plan` checklist,简单问答直接回答、不规划。
pub fn build_runtime(
    model: Arc<dyn ModelClient>,
    registry: ToolRegistry,
) -> anyhow::Result<Arc<Runtime>> {
    let mut merged_registry = agent_runtime::tools::builtin::default_agent_tools();
    merged_registry.try_extend(registry)?;
    let tools = Arc::new(ToolRouter::new(merged_registry));
    Ok(Arc::new(Runtime::new(RuntimeServices::new(model, tools))))
}

/// 用正式模型 provider 装配 Runtime。
pub fn build_runtime_from_llm_provider(
    provider: Arc<dyn LlmProvider>,
    model: impl Into<String>,
    registry: ToolRegistry,
    temperature: Option<f32>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<ReasoningEffort>,
) -> anyhow::Result<Arc<Runtime>> {
    let mut client = LlmModelClient::new(provider, model);
    if let Some(temperature) = temperature {
        client = client.with_temperature(temperature);
    }
    if let Some(max_tokens) = max_tokens {
        client = client.with_max_tokens(max_tokens);
    }
    if let Some(reasoning_effort) = reasoning_effort {
        client = client.with_reasoning_effort(reasoning_effort);
    }
    build_runtime(Arc::new(client), registry)
}

/// 用普通 `ProviderConfig` 同步装配 Runtime。
pub fn build_runtime_from_provider_config(
    config: &ProviderConfig,
    model: impl Into<String>,
    registry: ToolRegistry,
) -> anyhow::Result<Arc<Runtime>> {
    let provider: Arc<dyn LlmProvider> = Arc::new(LlmConnector::from_config(config)?);
    build_runtime_from_llm_provider(
        provider,
        model,
        registry,
        config.temperature,
        config.max_tokens.and_then(|v| u32::try_from(v).ok()),
        config.reasoning_effort,
    )
}

/// 用 `GlobalProviderState` 异步装配 Runtime,复用 provider 缓存与全局代理设置。
pub async fn build_runtime_from_provider_state(
    provider_state: GlobalProviderState,
    config: &ProviderConfig,
    model: impl Into<String>,
    registry: ToolRegistry,
) -> anyhow::Result<Arc<Runtime>> {
    let provider = provider_state.manager().get_provider(config).await?;
    build_runtime_from_llm_provider(
        provider,
        model,
        registry,
        config.temperature,
        config.max_tokens.and_then(|v| u32::try_from(v).ok()),
        config.reasoning_effort,
    )
}
