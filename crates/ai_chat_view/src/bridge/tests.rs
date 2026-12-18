use super::*;
use agent_runtime::model::{Message, ModelStreamEvent, Tool, ToolChoice, collect_model_stream};
use agent_runtime::tools::builtin::LoadSkillTool;
use llm_connector::types::{
    ChatResponse, Choice, Delta, FunctionCall, ReasoningEffort, StreamingChoice,
};
use one_core::llm::StreamingResponse;
use std::sync::atomic::{AtomicUsize, Ordering};

fn sample_provider() -> Arc<dyn LlmProvider> {
    sample_provider_named("noop")
}

fn sample_provider_named(name: &'static str) -> Arc<dyn LlmProvider> {
    // 仅用于构造 LlmModelClient;这些测试不实际发起网络请求。
    struct NoopProvider {
        name: &'static str,
    }
    #[async_trait]
    impl LlmProvider for NoopProvider {
        async fn chat(&self, _request: &ChatRequest) -> anyhow::Result<String> {
            Ok(String::new())
        }
        async fn chat_stream(
            &self,
            _request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            Ok(Box::pin(stream::empty()))
        }
        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }
        fn provider_name(&self) -> &str {
            self.name
        }
    }
    Arc::new(NoopProvider { name })
}

fn completion_provider_named(
    name: &'static str,
    response: ChatResponse,
) -> (Arc<dyn LlmProvider>, Arc<AtomicUsize>) {
    struct CompletionProvider {
        name: &'static str,
        response: ChatResponse,
        stream_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl LlmProvider for CompletionProvider {
        async fn chat(&self, _request: &ChatRequest) -> anyhow::Result<String> {
            Ok(self.response.content.clone())
        }

        async fn chat_completion(&self, _request: &ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(self.response.clone())
        }

        async fn chat_stream(
            &self,
            _request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            self.stream_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Box::pin(stream::empty()))
        }

        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }

        fn provider_name(&self) -> &str {
            self.name
        }
    }

    let stream_calls = Arc::new(AtomicUsize::new(0));
    (
        Arc::new(CompletionProvider {
            name,
            response,
            stream_calls: stream_calls.clone(),
        }),
        stream_calls,
    )
}

fn streaming_provider_named(
    name: &'static str,
    chunks: Vec<StreamingResponse>,
) -> Arc<dyn LlmProvider> {
    struct StreamingProvider {
        name: &'static str,
        chunks: Vec<StreamingResponse>,
    }

    #[async_trait]
    impl LlmProvider for StreamingProvider {
        async fn chat(&self, _request: &ChatRequest) -> anyhow::Result<String> {
            Ok(String::new())
        }

        async fn chat_stream(
            &self,
            _request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            let chunks = self.chunks.clone().into_iter().map(Ok);
            Ok(Box::pin(stream::iter(chunks)))
        }

        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }

        fn provider_name(&self) -> &str {
            self.name
        }
    }

    Arc::new(StreamingProvider { name, chunks })
}

#[test]
fn maps_model_request_into_chat_request() {
    let client = LlmModelClient::new(sample_provider(), "gpt-test")
        .with_temperature(0.3)
        .with_max_tokens(1024);

    let request = ModelRequest::new(vec![Message::user("hi")])
        .with_tools(vec![Tool::function("echo", None, serde_json::json!({}))])
        .with_tool_choice(ToolChoice::auto());

    let chat_request = client.to_chat_request(request);
    assert_eq!(chat_request.model, "gpt-test");
    assert_eq!(chat_request.messages.len(), 1);
    assert!(chat_request.tools.as_ref().is_some_and(|t| t.len() == 1));
    assert!(chat_request.tool_choice.is_some());
    assert_eq!(chat_request.temperature, Some(0.3));
    assert_eq!(chat_request.max_tokens, Some(1024));
}

#[test]
fn empty_tools_map_to_none() {
    let client = LlmModelClient::new(sample_provider(), "m");
    let request = ModelRequest::new(vec![Message::user("hi")]);
    let chat_request = client.to_chat_request(request);
    assert!(chat_request.tools.is_none(), "无工具时应映射为 None");
}

#[test]
fn gpt6_plain_chat_keeps_upstream_default_reasoning() {
    let client = LlmModelClient::new(sample_provider_named("openai"), "gpt-6.1-sol");
    let request = ModelRequest::new(vec![Message::user("hi")]);

    let chat_request = client.to_chat_request(request);

    assert!(
        chat_request.reasoning_effort.is_none(),
        "普通对话保持上游默认推理，不主动注入 none"
    );
}

#[test]
fn non_gpt6_tool_requests_keep_upstream_default_reasoning() {
    for model in ["gpt-5.5", "deepseek-v4-flash"] {
        let client = LlmModelClient::new(sample_provider_named("openai"), model);
        let request = ModelRequest::new(vec![Message::user("hi")])
            .with_tools(vec![Tool::function("echo", None, serde_json::json!({}))]);

        let chat_request = client.to_chat_request(request);

        assert!(
            chat_request.reasoning_effort.is_none(),
            "{model} 不应被注入 reasoning_effort"
        );
    }
}

/// 只声明「是否支持 reasoning_effort」的 provider，用来验证参数下发策略。
fn effort_provider(supports_reasoning_effort: bool) -> Arc<dyn LlmProvider> {
    struct EffortProvider {
        supports_reasoning_effort: bool,
    }
    #[async_trait]
    impl LlmProvider for EffortProvider {
        async fn chat(&self, _request: &ChatRequest) -> anyhow::Result<String> {
            Ok(String::new())
        }
        async fn chat_stream(
            &self,
            _request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            Ok(Box::pin(stream::empty()))
        }
        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }
        fn provider_name(&self) -> &str {
            "effort"
        }
        fn supports_reasoning_effort(&self) -> bool {
            self.supports_reasoning_effort
        }
    }
    Arc::new(EffortProvider {
        supports_reasoning_effort,
    })
}

#[test]
fn user_reasoning_effort_is_forwarded_for_supporting_providers() {
    let client = LlmModelClient::new(effort_provider(true), "gpt-5.5")
        .with_reasoning_effort(ReasoningEffort::High);
    let request = ModelRequest::new(vec![Message::user("hi")]);

    let chat_request = client.to_chat_request(request);

    assert_eq!(
        Some(ReasoningEffort::High),
        chat_request.reasoning_effort,
        "支持 reasoning_effort 的协议应带上用户选的档位"
    );
}

#[test]
fn user_reasoning_effort_is_dropped_for_unsupporting_protocols() {
    // 智谱 / Anthropic 之类走 enable_thinking / thinking_budget；硬塞
    // reasoning_effort 会被 llm-connector 的能力校验直接拒绝。
    let client = LlmModelClient::new(effort_provider(false), "claude-sonnet")
        .with_reasoning_effort(ReasoningEffort::High);
    let request = ModelRequest::new(vec![Message::user("hi")]);

    let chat_request = client.to_chat_request(request);

    assert!(
        chat_request.reasoning_effort.is_none(),
        "协议不支持时不下发，交给上游默认"
    );
}

#[test]
fn auto_effort_sends_no_parameter_even_when_supported() {
    let client = LlmModelClient::new(effort_provider(true), "gpt-5.5");
    let request = ModelRequest::new(vec![Message::user("hi")]);

    let chat_request = client.to_chat_request(request);

    assert!(
        chat_request.reasoning_effort.is_none(),
        "「自动」等于不传该参数"
    );
}

#[test]
fn gpt6_tool_requests_keep_user_reasoning_effort() {
    // 不再按模型名前缀强制 none：先按用户设置发，冲突由重试兜底。
    let client = LlmModelClient::new(effort_provider(true), "gpt-6-sol")
        .with_reasoning_effort(ReasoningEffort::High);
    let request = ModelRequest::new(vec![Message::user("hi")]).with_tools(vec![Tool::function(
        "echo",
        None,
        serde_json::json!({}),
    )]);

    let chat_request = client.to_chat_request(request);

    assert_eq!(Some(ReasoningEffort::High), chat_request.reasoning_effort);
}

#[test]
fn gpt6_3_astra_tool_requests_keep_user_reasoning_effort() {
    // gpt-6.3-astra 不接受 reasoning_effort: "none"（只收 low/medium/high/xhigh/max），
    // 带工具时不能沿用 #487 的强制 none，应把用户选的档位发下去。
    let client = LlmModelClient::new(effort_provider(true), "gpt-6.3-astra")
        .with_reasoning_effort(ReasoningEffort::Medium);
    let request = ModelRequest::new(vec![Message::user("hi")]).with_tools(vec![Tool::function(
        "echo",
        None,
        serde_json::json!({}),
    )]);

    let chat_request = client.to_chat_request(request);

    assert_eq!(
        Some(ReasoningEffort::Medium),
        chat_request.reasoning_effort,
        "带工具的 gpt-6.3-astra 要保留用户选的思考级别"
    );
    assert!(
        chat_request.tools.as_ref().is_some_and(|t| !t.is_empty()),
        "工具仍要照常下发"
    );
}

#[test]
fn gpt6_3_astra_auto_effort_omits_reasoning_parameter() {
    // 「自动」不应被翻译成 none，直接不传该参数，让上游用默认档位。
    let client = LlmModelClient::new(effort_provider(true), "gpt-6.3-astra");
    let request = ModelRequest::new(vec![Message::user("hi")]).with_tools(vec![Tool::function(
        "echo",
        None,
        serde_json::json!({}),
    )]);

    let chat_request = client.to_chat_request(request);

    assert!(
        chat_request.reasoning_effort.is_none(),
        "gpt-6.3-astra 自动档不应注入 reasoning_effort"
    );
}

const TOOL_REASONING_CONFLICT: &str = "Invalid request: OpenAI: Function tools with \
reasoning_effort are not supported for gpt-6.1-sol in /v1/chat/completions. \
To use function tools, use /v1/responses or set reasoning_effort to 'none'.";
const RESPONSES_ONLY_CONFLICT: &str = "Invalid request: OpenAI: Function tools with \
reasoning_effort are not supported for gpt-6-astra in /v1/chat/completions. \
To use function tools, use /v1/responses.";
const REASONING_NONE_REJECTED: &str = "Invalid request: OpenAI: Unsupported value: \
'reasoning_effort' does not support 'none' with this model. Supported values are: \
'low', 'medium', 'high', and 'xhigh'.";

fn tool_request() -> ModelRequest {
    ModelRequest::new(vec![Message::user("hi")]).with_tools(vec![Tool::function(
        "echo",
        None,
        serde_json::json!({}),
    )])
}

fn scripted_effort_provider(
    error_message: &'static str,
    failures: usize,
    supports_reasoning_effort: bool,
) -> (
    Arc<dyn LlmProvider>,
    Arc<std::sync::Mutex<Vec<Option<ReasoningEffort>>>>,
) {
    struct ScriptedEffortProvider {
        error_message: &'static str,
        failures_left: AtomicUsize,
        supports_reasoning_effort: bool,
        seen_efforts: Arc<std::sync::Mutex<Vec<Option<ReasoningEffort>>>>,
    }

    impl ScriptedEffortProvider {
        fn record(&self, request: &ChatRequest) -> anyhow::Result<()> {
            self.seen_efforts
                .lock()
                .expect("effort log poisoned")
                .push(request.reasoning_effort);
            if self.failures_left.load(Ordering::SeqCst) > 0 {
                self.failures_left.fetch_sub(1, Ordering::SeqCst);
                anyhow::bail!("{}", self.error_message);
            }
            Ok(())
        }
    }

    #[async_trait]
    impl LlmProvider for ScriptedEffortProvider {
        async fn chat(&self, request: &ChatRequest) -> anyhow::Result<String> {
            Ok(self.chat_completion(request).await?.content)
        }

        async fn chat_completion(&self, request: &ChatRequest) -> anyhow::Result<ChatResponse> {
            self.record(request)?;
            Ok(ChatResponse {
                content: "ok".to_string(),
                ..Default::default()
            })
        }

        async fn chat_stream(
            &self,
            request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            self.record(request)?;
            let chunks: Vec<Result<StreamingResponse, anyhow::Error>> =
                vec![Ok(text_chunk("ok")), Ok(finish_chunk("stop"))];
            Ok(Box::pin(stream::iter(chunks)))
        }

        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }

        fn provider_name(&self) -> &str {
            "scripted"
        }

        fn supports_reasoning_effort(&self) -> bool {
            self.supports_reasoning_effort
        }
    }

    let seen_efforts = Arc::new(std::sync::Mutex::new(Vec::new()));
    (
        Arc::new(ScriptedEffortProvider {
            error_message,
            failures_left: AtomicUsize::new(failures),
            supports_reasoning_effort,
            seen_efforts: seen_efforts.clone(),
        }),
        seen_efforts,
    )
}

fn recovery_provider(
    chat_errors: Vec<&'static str>,
) -> (
    Arc<dyn LlmProvider>,
    Arc<std::sync::Mutex<Vec<(&'static str, Option<ReasoningEffort>)>>>,
) {
    struct RecoveryProvider {
        chat_errors: std::sync::Mutex<std::collections::VecDeque<&'static str>>,
        seen: Arc<std::sync::Mutex<Vec<(&'static str, Option<ReasoningEffort>)>>>,
    }

    impl RecoveryProvider {
        fn record(&self, route: &'static str, request: &ChatRequest) -> anyhow::Result<()> {
            self.seen
                .lock()
                .expect("route log poisoned")
                .push((route, request.reasoning_effort));
            if route == "chat"
                && let Some(error) = self
                    .chat_errors
                    .lock()
                    .expect("chat errors poisoned")
                    .pop_front()
            {
                anyhow::bail!("{error}");
            }
            Ok(())
        }

        fn response() -> ChatResponse {
            ChatResponse {
                content: "ok".to_string(),
                ..Default::default()
            }
        }

        fn chunks() -> one_core::llm::ChatStream {
            let chunks: Vec<Result<StreamingResponse, anyhow::Error>> =
                vec![Ok(text_chunk("ok")), Ok(finish_chunk("stop"))];
            Box::pin(stream::iter(chunks))
        }
    }

    #[async_trait]
    impl LlmProvider for RecoveryProvider {
        async fn chat(&self, request: &ChatRequest) -> anyhow::Result<String> {
            Ok(self.chat_completion(request).await?.content)
        }

        async fn chat_completion(&self, request: &ChatRequest) -> anyhow::Result<ChatResponse> {
            self.record("chat", request)?;
            Ok(Self::response())
        }

        async fn chat_completion_via_responses(
            &self,
            request: &ChatRequest,
        ) -> anyhow::Result<ChatResponse> {
            self.record("responses", request)?;
            Ok(Self::response())
        }

        async fn chat_stream(
            &self,
            request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            self.record("chat", request)?;
            Ok(Self::chunks())
        }

        async fn chat_stream_via_responses(
            &self,
            request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            self.record("responses", request)?;
            Ok(Self::chunks())
        }

        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }

        fn provider_name(&self) -> &str {
            "recovery"
        }

        fn supports_reasoning_effort(&self) -> bool {
            true
        }

        fn supports_responses_api(&self) -> bool {
            true
        }
    }

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    (
        Arc::new(RecoveryProvider {
            chat_errors: std::sync::Mutex::new(chat_errors.into()),
            seen: seen.clone(),
        }),
        seen,
    )
}

#[tokio::test]
async fn tool_reasoning_conflict_retries_completion_with_reasoning_none() {
    let (provider, seen) = scripted_effort_provider(TOOL_REASONING_CONFLICT, 1, true);
    let client = LlmModelClient::new(provider, "brand-new-model")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let response = client
        .complete(tool_request())
        .await
        .expect("改成 none 后重试应成功");

    assert_eq!(response.text.as_deref(), Some("ok"));
    assert_eq!(
        *seen.lock().expect("effort log poisoned"),
        vec![Some(ReasoningEffort::Medium), Some(ReasoningEffort::None)],
        "第一次保留用户档位，冲突报错后只重试一次 none"
    );
}

#[tokio::test]
async fn tool_reasoning_conflict_retries_stream_with_reasoning_none() {
    let (provider, seen) = scripted_effort_provider(TOOL_REASONING_CONFLICT, 1, true);
    let client = LlmModelClient::new(provider, "brand-new-model")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let stream = client
        .complete_stream(tool_request())
        .await
        .expect("改成 none 后重试应拿到流");
    let response = collect_model_stream(stream).await.expect("流应正常结束");

    assert_eq!(response.text.as_deref(), Some("ok"));
    assert_eq!(
        *seen.lock().expect("effort log poisoned"),
        vec![Some(ReasoningEffort::Medium), Some(ReasoningEffort::None)]
    );
}

#[tokio::test]
async fn auto_effort_retries_tool_conflict_with_reasoning_none() {
    let (provider, seen) = scripted_effort_provider(TOOL_REASONING_CONFLICT, 1, true);
    let client = LlmModelClient::new(provider, "brand-new-model");

    client
        .complete(tool_request())
        .await
        .expect("自动档冲突后应改为 none 重试");

    assert_eq!(
        *seen.lock().expect("effort log poisoned"),
        vec![None, Some(ReasoningEffort::None)]
    );
}

#[tokio::test]
async fn none_rejection_falls_back_to_responses_preserving_user_effort() {
    let (provider, seen) =
        recovery_provider(vec![TOOL_REASONING_CONFLICT, REASONING_NONE_REJECTED]);
    let client = LlmModelClient::new(provider, "astra-recovery")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let response = client
        .complete(tool_request())
        .await
        .expect("none 被拒绝后应切换 Responses");

    assert_eq!(response.text.as_deref(), Some("ok"));
    assert_eq!(
        *seen.lock().expect("route log poisoned"),
        vec![
            ("chat", Some(ReasoningEffort::Medium)),
            ("chat", Some(ReasoningEffort::None)),
            ("responses", Some(ReasoningEffort::Medium)),
        ]
    );
}

#[tokio::test]
async fn repeated_conflict_after_none_retry_switches_to_responses() {
    let (provider, seen) =
        recovery_provider(vec![TOOL_REASONING_CONFLICT, TOOL_REASONING_CONFLICT]);
    let client = LlmModelClient::new(provider, "repeated-conflict")
        .with_reasoning_effort(ReasoningEffort::Medium);

    client
        .complete(tool_request())
        .await
        .expect("none 重试仍冲突时应切换 Responses");

    assert_eq!(
        *seen.lock().expect("route log poisoned"),
        vec![
            ("chat", Some(ReasoningEffort::Medium)),
            ("chat", Some(ReasoningEffort::None)),
            ("responses", Some(ReasoningEffort::Medium)),
        ]
    );
}

#[tokio::test]
async fn responses_only_conflict_skips_none_retry() {
    let (provider, seen) = recovery_provider(vec![RESPONSES_ONLY_CONFLICT]);
    let client = LlmModelClient::new(provider, "responses-only")
        .with_reasoning_effort(ReasoningEffort::High);

    client
        .complete(tool_request())
        .await
        .expect("只建议 Responses 时不应再试 none");

    assert_eq!(
        *seen.lock().expect("route log poisoned"),
        vec![
            ("chat", Some(ReasoningEffort::High)),
            ("responses", Some(ReasoningEffort::High)),
        ]
    );
}

#[tokio::test]
async fn none_rejection_falls_back_to_responses_for_stream() {
    let (provider, seen) =
        recovery_provider(vec![TOOL_REASONING_CONFLICT, REASONING_NONE_REJECTED]);
    let client = LlmModelClient::new(provider, "astra-stream-recovery")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let stream = client
        .complete_stream(tool_request())
        .await
        .expect("流式请求也应切换 Responses");
    let response = collect_model_stream(stream).await.expect("流应正常结束");

    assert_eq!(response.text.as_deref(), Some("ok"));
    assert_eq!(
        *seen.lock().expect("route log poisoned"),
        vec![
            ("chat", Some(ReasoningEffort::Medium)),
            ("chat", Some(ReasoningEffort::None)),
            ("responses", Some(ReasoningEffort::Medium)),
        ]
    );
}

#[tokio::test]
async fn unrelated_model_errors_are_not_retried() {
    let (provider, seen) =
        scripted_effort_provider("Invalid request: context length exceeded", 1, true);
    let client = LlmModelClient::new(provider, "brand-new-model")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let error = client
        .complete(tool_request())
        .await
        .expect_err("无关的 400 不应被重试");

    assert!(error.to_string().contains("context length exceeded"));
    assert_eq!(1, seen.lock().expect("effort log poisoned").len());
}

#[tokio::test]
async fn unsupported_reasoning_protocol_does_not_retry() {
    let (provider, seen) = scripted_effort_provider(TOOL_REASONING_CONFLICT, 1, false);
    let client = LlmModelClient::new(provider, "brand-new-model")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let result = client.complete(tool_request()).await;

    assert!(result.is_err(), "协议不支持该参数时不能擅自降级");
    assert_eq!(
        *seen.lock().expect("effort log poisoned"),
        vec![None],
        "不支持该参数的协议会省略参数，且只调用一次"
    );
}

#[tokio::test]
async fn unavailable_responses_fallback_preserves_original_error() {
    let (provider, seen) = scripted_effort_provider(RESPONSES_ONLY_CONFLICT, 1, true);
    let client = LlmModelClient::new(provider, "no-responses-capability")
        .with_reasoning_effort(ReasoningEffort::Medium);

    let error = client
        .complete(tool_request())
        .await
        .expect_err("不支持 Responses 时应保留原始冲突");

    assert!(error.to_string().contains("Function tools"));
    assert!(!error.to_string().contains("Responses API 兜底失败"));
    assert_eq!(seen.lock().expect("effort log poisoned").len(), 1);
}

#[tokio::test]
async fn explicit_none_effort_is_not_retried_again() {
    let (provider, seen) = scripted_effort_provider(TOOL_REASONING_CONFLICT, 1, true);
    let client = LlmModelClient::new(provider, "brand-new-model")
        .with_reasoning_effort(ReasoningEffort::None);

    let result = client.complete(tool_request()).await;

    assert!(result.is_err(), "已经是 none 时再重试只会原地打转");
    assert_eq!(1, seen.lock().expect("effort log poisoned").len());
}

#[test]
fn deepseek_v4_keeps_tools_and_tool_choice() {
    let client = LlmModelClient::new(sample_provider_named("deepseek"), "deepseek-v4-flash");
    let request = ModelRequest::new(vec![Message::user("hi")])
        .with_tools(vec![Tool::function("echo", None, serde_json::json!({}))])
        .with_tool_choice(ToolChoice::auto());

    let chat_request = client.to_chat_request(request);

    assert!(chat_request.tools.as_ref().is_some_and(|t| t.len() == 1));
    assert!(chat_request.tool_choice.is_some());
}

#[test]
fn non_thinking_models_keep_tool_choice() {
    let client = LlmModelClient::new(sample_provider_named("deepseek"), "deepseek-chat");
    let request = ModelRequest::new(vec![Message::user("hi")])
        .with_tools(vec![Tool::function("echo", None, serde_json::json!({}))])
        .with_tool_choice(ToolChoice::auto());

    let chat_request = client.to_chat_request(request);

    assert!(chat_request.tools.as_ref().is_some_and(|t| t.len() == 1));
    assert!(chat_request.tool_choice.is_some());
}

#[test]
fn ollama_keeps_tools_but_drops_tool_choice() {
    let client = LlmModelClient::new(sample_provider_named("ollama"), "qwen3:14b");
    let request = ModelRequest::new(vec![Message::user("hi")])
        .with_tools(vec![Tool::function("echo", None, serde_json::json!({}))])
        .with_tool_choice(ToolChoice::auto());

    let chat_request = client.to_chat_request(request);

    assert!(
        chat_request
            .tools
            .as_ref()
            .is_some_and(|tools| tools.len() == 1)
    );
    assert!(
        chat_request.tool_choice.is_none(),
        "ollama rejects explicit tool_choice but can still receive tools"
    );
}

#[tokio::test]
async fn ollama_stream_with_tools_uses_completion_fallback_for_tool_calls() {
    let expected_call = tool_call(0, "call_echo", "echo", "{\"message\":\"db-1\"}");
    let response = ChatResponse {
        choices: vec![Choice {
            index: 0,
            message: Message::assistant_with_tool_calls(vec![expected_call.clone()]),
            finish_reason: Some("tool_calls".to_string()),
            ..Default::default()
        }],
        ..Default::default()
    };
    let (provider, stream_calls) = completion_provider_named("ollama", response);
    let client = LlmModelClient::new(provider, "qwen3:14b");
    let request = ModelRequest::new(vec![Message::user("hi")])
        .with_tools(vec![Tool::function("echo", None, serde_json::json!({}))])
        .with_tool_choice(ToolChoice::auto());

    let stream = client
        .complete_stream(request)
        .await
        .expect("stream should be created");
    let response = collect_model_stream(stream)
        .await
        .expect("stream should collect");

    assert_eq!(0, stream_calls.load(Ordering::SeqCst));
    assert_eq!(1, response.tool_calls.len());
    assert_eq!("echo", response.tool_calls[0].function.name);
    assert_eq!(
        "{\"message\":\"db-1\"}",
        response.tool_calls[0].function.arguments
    );
}

#[tokio::test]
async fn stream_reasoning_and_content_are_distinct_events() {
    let provider = streaming_provider_named(
        "test",
        vec![
            StreamingResponse {
                choices: vec![StreamingChoice {
                    index: 0,
                    delta: Delta {
                        thinking: Some("内部思考".to_string()),
                        ..Default::default()
                    },
                    finish_reason: None,
                    logprobs: None,
                }],
                ..Default::default()
            },
            StreamingResponse {
                choices: vec![StreamingChoice {
                    index: 0,
                    delta: Delta {
                        content: Some("正式回复".to_string()),
                        ..Default::default()
                    },
                    finish_reason: None,
                    logprobs: None,
                }],
                ..Default::default()
            },
        ],
    );
    let client = LlmModelClient::new(provider, "thinking-model");
    let request = ModelRequest::new(vec![Message::user("hi")]);
    let mut stream = client
        .complete_stream(request)
        .await
        .expect("stream should be created");

    let first = stream.next().await.expect("reasoning event").expect("ok");
    assert!(
        matches!(first, ModelStreamEvent::ReasoningDelta(delta) if delta == "内部思考"),
        "thinking delta must not be emitted as visible assistant text"
    );
    let second = stream.next().await.expect("text event").expect("ok");
    assert!(matches!(second, ModelStreamEvent::TextDelta(delta) if delta == "正式回复"));
    let third = stream.next().await.expect("completed event").expect("ok");
    assert!(
        matches!(third, ModelStreamEvent::Completed(response) if response.text.as_deref() == Some("正式回复"))
    );
}

#[test]
fn model_name_reflects_configured_model() {
    let client = LlmModelClient::new(sample_provider(), "my-model");
    assert_eq!(client.model_name(), "my-model");
}

#[test]
fn duplicate_default_tool_names_fail_runtime_build_without_panicking() {
    let registry = ToolRegistry::new().with_tool(Arc::new(LoadSkillTool));
    let model: Arc<dyn ModelClient> =
        Arc::new(LlmModelClient::new(sample_provider(), "test-model"));

    let error = build_runtime(model, registry)
        .err()
        .expect("duplicate default tool should return an error");

    assert!(
        error.to_string().contains("load_skill"),
        "error should identify the conflicting tool: {error}"
    );
}

#[test]
fn duplicate_default_tool_names_propagate_through_provider_builder() {
    let registry = ToolRegistry::new().with_tool(Arc::new(LoadSkillTool));

    let error = build_runtime_from_llm_provider(
        sample_provider(),
        "test-model",
        registry,
        None,
        None,
        None,
    )
    .err()
    .expect("provider runtime builder should propagate duplicate tool errors");

    assert!(
        error.to_string().contains("load_skill"),
        "error should identify the conflicting tool: {error}"
    );
}

fn tool_call(index: usize, id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: name.into(),
            arguments: args.into(),
            ..Default::default()
        },
        index: Some(index),
        ..Default::default()
    }
}

fn tool_call_delta(index: usize, args: &str) -> ToolCall {
    let mut call = tool_call(index, "", "", args);
    call.call_type.clear();
    call
}

fn chunk(calls: Vec<ToolCall>) -> StreamingResponse {
    StreamingResponse {
        choices: vec![StreamingChoice {
            index: 0,
            delta: Delta {
                tool_calls: Some(calls),
                ..Default::default()
            },
            finish_reason: None,
            logprobs: None,
        }],
        ..Default::default()
    }
}

#[test]
fn growing_snapshots_merge_into_single_call() {
    // 模拟连接器:每个分片都重发完整快照(带 id+index,arguments 递增)。
    let mut acc = Vec::new();
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![tool_call(0, "c1", "update_plan", "{\"plan\":")]),
    );
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![tool_call(
            0,
            "c1",
            "update_plan",
            "{\"plan\":[{\"step\":\"a\",",
        )]),
    );
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![tool_call(
            0,
            "c1",
            "update_plan",
            "{\"plan\":[{\"step\":\"a\",\"status\":\"pending\"}]}",
        )]),
    );

    assert_eq!(
        acc.len(),
        1,
        "同一调用的多个增长快照必须合并为一个,不能按前缀拆成多次调用"
    );
    assert_eq!(
        acc[0].function.arguments,
        "{\"plan\":[{\"step\":\"a\",\"status\":\"pending\"}]}"
    );
    serde_json::from_str::<serde_json::Value>(&acc[0].function.arguments)
        .expect("最终累积的参数应为合法 JSON(旧逻辑会留下不完整前缀触发 EOF)");
}

#[test]
fn partial_argument_deltas_preserve_initial_tool_identity() {
    let mut acc = Vec::new();
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![tool_call(0, "call_00", "connections_test", "")]),
    );
    for part in ["{", "\"", "connection", "\"", ": ", "\"", "5", "\"", "}"] {
        merge_stream_tool_calls(&mut acc, &chunk(vec![tool_call_delta(0, part)]));
    }

    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0].id, "call_00");
    assert_eq!(acc[0].call_type, "function");
    assert_eq!(acc[0].function.name, "connections_test");
    assert_eq!(acc[0].function.arguments, "{\"connection\": \"5\"}");
}

#[test]
fn responses_stream_argument_deltas_keep_tool_identity() {
    // 走真实的 `/responses` 流式映射（issue #609）：参数分片带 `type: "function"`，
    // 之前会被当成新快照整条覆盖，聚合结果变成空 name + 只剩最后一个参数碎片。
    use llm_connector::responses_chat::ResponsesChatStreamMapper;
    use llm_connector::types::ResponsesStreamEvent;

    fn responses_event(event_type: &str, data: serde_json::Value) -> ResponsesStreamEvent {
        ResponsesStreamEvent {
            event_type: event_type.to_string(),
            data: data
                .as_object()
                .expect("测试事件 data 必须是对象")
                .clone()
                .into_iter()
                .collect(),
        }
    }

    let events = [
        (
            "response.created",
            serde_json::json!({"response": {"id": "resp_1", "object": "response"}}),
        ),
        (
            "response.output_item.added",
            serde_json::json!({
                "item": {
                    "type": "function_call",
                    "id": "fc_1",
                    "call_id": "call_1",
                    "name": "ssh_exec",
                    "arguments": ""
                }
            }),
        ),
        (
            "response.function_call_arguments.delta",
            serde_json::json!({"item_id": "fc_1", "delta": "{\"command\":"}),
        ),
        (
            "response.function_call_arguments.delta",
            serde_json::json!({"item_id": "fc_1", "delta": "\"ls\""}),
        ),
        (
            "response.function_call_arguments.delta",
            serde_json::json!({"item_id": "fc_1", "delta": "}"}),
        ),
    ];

    let mut mapper = ResponsesChatStreamMapper::new();
    let mut acc = Vec::new();
    for (event_type, data) in events {
        let chunk = mapper
            .map_event(&responses_event(event_type, data))
            .expect("Responses 事件应可映射")
            .expect("每个事件都应产出分片");
        merge_stream_tool_calls(&mut acc, &chunk);
    }

    assert_eq!(acc.len(), 1, "同一 item 的调用应聚合为一条");
    assert_eq!(acc[0].id, "call_1", "参数分片不能清掉已捕获的 call id");
    assert_eq!(acc[0].call_type, "function");
    assert_eq!(
        acc[0].function.name, "ssh_exec",
        "参数分片夹带 type 时不能把工具名清空"
    );
    assert_eq!(acc[0].function.arguments, "{\"command\":\"ls\"}");
    serde_json::from_str::<serde_json::Value>(&acc[0].function.arguments)
        .expect("聚合后的参数必须是完整 JSON");
}

#[test]
fn anthropic_tool_use_placeholder_is_replaced_by_json_deltas() {
    let mut acc = Vec::new();
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![tool_call(0, "toolu_1", "update_plan", "{}")]),
    );
    merge_stream_tool_calls(&mut acc, &chunk(vec![tool_call_delta(0, "{\"plan\":")]));
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![tool_call_delta(
            0,
            "[{\"step\":\"排查\",\"status\":\"in_progress\"}]}",
        )]),
    );

    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0].id, "toolu_1");
    assert_eq!(acc[0].function.name, "update_plan");
    assert_eq!(
        acc[0].function.arguments,
        "{\"plan\":[{\"step\":\"排查\",\"status\":\"in_progress\"}]}"
    );
    serde_json::from_str::<serde_json::Value>(&acc[0].function.arguments)
        .expect("Anthropic input_json_delta must produce one JSON object");
}

#[test]
fn keeps_distinct_tool_calls_by_index() {
    let mut acc = Vec::new();
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![
            tool_call(0, "ca", "echo", "{\"a\":1}"),
            tool_call(1, "cb", "update_plan", "{"),
        ]),
    );
    merge_stream_tool_calls(
        &mut acc,
        &chunk(vec![
            tool_call(0, "ca", "echo", "{\"a\":1}"),
            tool_call(1, "cb", "update_plan", "{\"plan\":[]}"),
        ]),
    );

    assert_eq!(acc.len(), 2, "不同 index 的调用应各自保留");
    assert_eq!(acc[0].function.arguments, "{\"a\":1}");
    assert_eq!(acc[1].function.arguments, "{\"plan\":[]}");
}

#[test]
fn falls_back_to_id_when_index_absent() {
    // 个别 provider 不带 index:用非空 id 匹配,仍应覆盖而非追加。
    let mut acc = Vec::new();
    let mut first = tool_call(0, "cx", "echo", "{\"k\":");
    first.index = None;
    let mut second = tool_call(0, "cx", "echo", "{\"k\":1}");
    second.index = None;
    merge_stream_tool_calls(&mut acc, &chunk(vec![first]));
    merge_stream_tool_calls(&mut acc, &chunk(vec![second]));

    assert_eq!(acc.len(), 1);
    assert_eq!(acc[0].function.arguments, "{\"k\":1}");
}

/// 与 [`streaming_provider_named`] 相同,但声明协议保证流尾一定带 `finish_reason`。
fn strict_streaming_provider(chunks: Vec<StreamingResponse>) -> Arc<dyn LlmProvider> {
    struct StrictStreamingProvider {
        chunks: Vec<StreamingResponse>,
    }

    #[async_trait]
    impl LlmProvider for StrictStreamingProvider {
        async fn chat(&self, _request: &ChatRequest) -> anyhow::Result<String> {
            Ok(String::new())
        }

        async fn chat_stream(
            &self,
            _request: &ChatRequest,
        ) -> anyhow::Result<one_core::llm::ChatStream> {
            let chunks = self.chunks.clone().into_iter().map(Ok);
            Ok(Box::pin(stream::iter(chunks)))
        }

        async fn models(&self) -> anyhow::Result<Vec<String>> {
            Ok(vec![])
        }

        fn provider_name(&self) -> &str {
            "strict"
        }

        fn enforces_stream_finish_reason(&self) -> bool {
            true
        }
    }

    Arc::new(StrictStreamingProvider { chunks })
}

fn text_chunk(text: &str) -> StreamingResponse {
    StreamingResponse {
        choices: vec![StreamingChoice {
            index: 0,
            delta: Delta {
                content: Some(text.to_string()),
                ..Default::default()
            },
            finish_reason: None,
            logprobs: None,
        }],
        ..Default::default()
    }
}

fn finish_chunk(reason: &str) -> StreamingResponse {
    StreamingResponse {
        choices: vec![StreamingChoice {
            index: 0,
            delta: Delta::default(),
            finish_reason: Some(reason.to_string()),
            logprobs: None,
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn strict_stream_ended_without_finish_reason_is_reported_as_error() {
    let provider = strict_streaming_provider(vec![text_chunk("我来看一下：")]);
    let client = LlmModelClient::new(provider, "gateway-model");

    let stream = client
        .complete_stream(ModelRequest::new(vec![Message::user("hi")]))
        .await
        .expect("stream should be created");
    let error = collect_model_stream(stream)
        .await
        .expect_err("没有 finish_reason 的流必须报错,不能把半截文字当答复");

    assert!(
        error.to_string().contains("finish_reason"),
        "错误信息应说明缺少 finish_reason: {error}"
    );
}

#[tokio::test]
async fn stream_finish_reason_stop_completes_normally() {
    let provider = strict_streaming_provider(vec![text_chunk("你好"), finish_chunk("stop")]);
    let client = LlmModelClient::new(provider, "gateway-model");

    let stream = client
        .complete_stream(ModelRequest::new(vec![Message::user("hi")]))
        .await
        .expect("stream should be created");
    let response = collect_model_stream(stream).await.expect("正常收尾");

    assert_eq!(response.text.as_deref(), Some("你好"));
    assert!(!response.truncated, "正常 stop 不应标记为截断");
}

#[tokio::test]
async fn stream_truncated_by_length_marks_response_truncated() {
    let call = tool_call(0, "call_1", "ssh_exec", "");
    let provider = strict_streaming_provider(vec![
        text_chunk("我马上查："),
        StreamingResponse {
            choices: vec![StreamingChoice {
                index: 0,
                delta: Delta {
                    tool_calls: Some(vec![call]),
                    ..Default::default()
                },
                finish_reason: None,
                logprobs: None,
            }],
            ..Default::default()
        },
        finish_chunk("length"),
    ]);
    let client = LlmModelClient::new(provider, "gateway-model");

    let stream = client
        .complete_stream(ModelRequest::new(vec![Message::user("hi")]))
        .await
        .expect("stream should be created");
    let response = collect_model_stream(stream)
        .await
        .expect("截断也要产出结果");

    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].function.name, "ssh_exec");
    assert!(
        response.truncated,
        "finish_reason=length 必须标记 truncated,交给运行时改写错误结果"
    );
}
