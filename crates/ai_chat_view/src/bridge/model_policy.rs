//! 不按模型名预判上游能力，只在收到「工具 + 推理冲突」的报错后自愈。
//!
//! #487：部分 GPT 模型在 `/v1/chat/completions` 上不接受「推理 + 函数工具」。
//! 上游明确建议 `none` 时先降级重试一次；但部分型号（例如 gpt-6.3-astra）
//! 同样拒绝 `none`，此时保留用户原推理档位切换 `/v1/responses`，避免按前缀
//! 强制关闭推理导致连续 400。

use llm_connector::types::ReasoningEffort;
use one_core::llm::ChatRequest;

pub(super) fn should_disable_function_calling_for_model(provider_name: &str, model: &str) -> bool {
    let _ = (provider_name, model);
    false
}

pub(super) fn should_disable_tool_choice_for_model(provider_name: &str, model: &str) -> bool {
    let _ = model;
    provider_name.eq_ignore_ascii_case("ollama")
}

pub(super) fn should_stream_tools_via_completion(provider_name: &str, _model: &str) -> bool {
    provider_name.eq_ignore_ascii_case("ollama")
}

fn is_tool_reasoning_conflict(message: &str) -> bool {
    let mentions_reasoning =
        message.contains("reasoning_effort") || message.contains("reasoning effort");
    let mentions_tools = message.contains("function tool")
        || message.contains("tool call")
        || message.contains("tool calling")
        || message.contains("tools");
    let says_unsupported = message.contains("unsupported") || message.contains("not supported");
    mentions_reasoning && mentions_tools && says_unsupported
}

fn mentions_none(message: &str) -> bool {
    message
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|word| word == "none")
}

/// 上游错误是否在提示「函数工具与 reasoning_effort 冲突，应设为 none」。
///
/// 匹配的是 #487 的报错文案：
/// `Function tools with reasoning_effort are not supported for <model> in
/// /v1/chat/completions. To use function tools, use /v1/responses or set
/// reasoning_effort to 'none'.`
pub(super) fn suggests_reasoning_off(error_message: &str) -> bool {
    let message = error_message.to_ascii_lowercase();
    is_tool_reasoning_conflict(&message) && mentions_none(&message)
}

/// 上游是否明确指出函数工具需要走 Responses API。
pub(super) fn suggests_responses_api(error_message: &str) -> bool {
    let message = error_message.to_ascii_lowercase();
    is_tool_reasoning_conflict(&message) && message.contains("/v1/responses")
}

/// `none` 重试是否被上游拒绝，此时只能保留原推理档位并切换 Responses API。
pub(super) fn rejects_reasoning_none(error_message: &str) -> bool {
    let message = error_message.to_ascii_lowercase();
    let mentions_reasoning =
        message.contains("reasoning_effort") || message.contains("reasoning effort");
    let rejects_value = message.contains("unsupported value")
        || message.contains("does not support")
        || message.contains("not supported")
        || message.contains("invalid value");
    mentions_reasoning
        && mentions_none(&message)
        && rejects_value
        && !is_tool_reasoning_conflict(&message)
}

/// 命中工具/推理冲突且当前不是显式 `none` 时，返回一次把推理关掉的请求副本。
///
/// `reasoning_effort: None` 表示「自动」（不传该参数），同样可以降级为 `none` 重试；
/// 已经是 `Some(None)` 则不再重试，避免原地打转。
pub(super) fn tool_conflict_retry_request(
    chat_request: &ChatRequest,
    error_message: &str,
) -> Option<ChatRequest> {
    let already_off = chat_request.reasoning_effort == Some(ReasoningEffort::None);
    let has_tools = chat_request
        .tools
        .as_ref()
        .is_some_and(|tools| !tools.is_empty());
    if already_off || !has_tools || !suggests_reasoning_off(error_message) {
        return None;
    }

    let mut retry = chat_request.clone();
    retry.reasoning_effort = Some(ReasoningEffort::None);
    Some(retry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_tool_reasoning_conflict_errors() {
        for message in [
            "Invalid request: OpenAI: Function tools with reasoning_effort are not supported \
             for gpt-6.1-sol in /v1/chat/completions. To use function tools, use /v1/responses \
             or set reasoning_effort to 'none'.",
            "reasoning_effort is not supported with tool calling; set reasoning_effort to 'none'",
        ] {
            assert!(suggests_reasoning_off(message), "应识别: {message}");
        }
    }

    #[test]
    fn ignores_unrelated_errors() {
        for message in [
            "Invalid request: OpenAI: gpt-6.3-astra does not support reasoning effort \"none\"; \
             use low, medium, high, xhigh or max",
            "Invalid request: Unsupported model gpt-9",
            "Rate limit exceeded",
            "Function tools are not supported for this model",
            "reasoning_effort is not supported with tool calling for this model",
            "Unsupported: tools with reasoning_effort",
        ] {
            assert!(!suggests_reasoning_off(message), "不应误判: {message}");
        }
    }

    #[test]
    fn recognizes_responses_only_tool_conflicts() {
        let message = "Invalid request: Function tools with reasoning_effort are not supported \
                       for gpt-6-astra in /v1/chat/completions. To use function tools, use \
                       /v1/responses.";

        assert!(suggests_responses_api(message));
        assert!(!suggests_reasoning_off(message));
        assert!(!suggests_responses_api("Rate limit exceeded"));
    }

    #[test]
    fn recognizes_none_rejection_after_retry() {
        for message in [
            "Unsupported value: 'reasoning_effort' does not support 'none' with this model",
            "gpt-6.3-astra does not support reasoning effort \"none\"; use medium",
            "reasoning_effort 'none' is not supported with this model",
        ] {
            assert!(rejects_reasoning_none(message), "应识别: {message}");
        }
        assert!(!rejects_reasoning_none(
            "Function tools with reasoning_effort are not supported; use /v1/responses or set \
             reasoning_effort to 'none'"
        ));
    }
}
