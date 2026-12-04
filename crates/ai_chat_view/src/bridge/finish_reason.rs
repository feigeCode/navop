//! 流式响应的收尾信号（`finish_reason`）校验。
//!
//! 借鉴 pi 的做法：一轮回复"正常结束"必须由上游明确声明。缺失或异常终止时要在
//! 这里变成可见的错误，而不是让上游断流后留下的半截文字被当成最终答复。

use rust_i18n::t;

/// 一次流式回复的收尾判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FinishVerdict {
    /// 正常结束（`stop` / `tool_calls` 等）。
    Finished,
    /// 撞到输出上限，内容可能被截断（`length` / `max_tokens` 等）。
    Truncated,
    /// 明确失败或流被中断，携带可直接展示的错误信息。
    Failed(String),
}

/// 根据流结束时看到的 `finish_reason` 判定这一轮是否可信。
///
/// `strict`（由供应商协议保证会下发该字段）时，缺失即视为截断；否则保持宽松，
/// 避免把从不发该字段的网关全部判错。已知的失败原因无论是否严格都报错。
pub(super) fn evaluate(finish_reason: Option<&str>, strict: bool) -> FinishVerdict {
    let Some(reason) = finish_reason else {
        return if strict {
            FinishVerdict::Failed(t!("AgentUi.model_stream_incomplete").to_string())
        } else {
            FinishVerdict::Finished
        };
    };

    match reason.trim().to_ascii_lowercase().as_str() {
        "length" | "max_tokens" | "max_output_tokens" => FinishVerdict::Truncated,
        "stop" | "end" | "end_turn" | "stop_sequence" | "tool_calls" | "tool_use"
        | "function_call" | "eos" | "complete" | "completed" | "finish" => FinishVerdict::Finished,
        "error" | "failed" | "content_filter" | "network_error" | "safety" | "refusal"
        | "recitation" | "blocked" => {
            FinishVerdict::Failed(t!("AgentUi.model_stream_aborted", reason = reason).to_string())
        }
        unknown => {
            // 各协议的终态命名并不统一（如 Google 的 STOP/MAX_TOKENS 之外的取值）；
            // 未知值按正常结束处理，只留一条告警便于排查。
            tracing::warn!(
                finish_reason = unknown,
                "未知的 finish_reason，按正常结束处理"
            );
            FinishVerdict::Finished
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FinishVerdict, evaluate};

    #[test]
    fn missing_reason_is_rejected_only_for_strict_providers() {
        assert_eq!(evaluate(None, false), FinishVerdict::Finished);
        assert!(matches!(evaluate(None, true), FinishVerdict::Failed(_)));
    }

    #[test]
    fn stop_reasons_finish_normally() {
        for reason in ["stop", "tool_calls", "end_turn", "STOP", "stop_sequence"] {
            assert_eq!(
                evaluate(Some(reason), true),
                FinishVerdict::Finished,
                "{reason} 应视为正常结束"
            );
        }
    }

    #[test]
    fn output_limit_reasons_are_truncated() {
        for reason in ["length", "max_tokens", "MAX_TOKENS"] {
            assert_eq!(evaluate(Some(reason), true), FinishVerdict::Truncated);
        }
    }

    #[test]
    fn failure_reasons_report_aborted_stream() {
        for reason in ["error", "content_filter", "network_error", "SAFETY"] {
            assert!(
                matches!(evaluate(Some(reason), false), FinishVerdict::Failed(_)),
                "{reason} 应报错"
            );
        }
    }

    #[test]
    fn unknown_reason_stays_lenient() {
        assert_eq!(
            evaluate(Some("some_vendor_only_state"), true),
            FinishVerdict::Finished
        );
    }
}
