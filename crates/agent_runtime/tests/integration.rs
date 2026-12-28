//! `agent_runtime` 端到端集成测试。
//!
//! 用 [`MockModelClient`] 脚本化模型响应 + 内置 [`EchoTool`],在无真实模型与连接的
//! 前提下,验证 codex 风格 `AgentTask` 的统一循环:
//! - 简单问答(模型直接回答,不产生计划)
//! - 模型按需调用 `update_plan` 维护 checklist(产生 `PlanUpdated`)
//! - 模型调用业务工具(echo)后 follow-up 给出最终回答

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agent_runtime::error::ToolError;
use agent_runtime::model::{
    MockModelClient, ModelRequest, ModelResponse, ModelStream, ModelStreamEvent, Role,
    function_tool_call,
};
use agent_runtime::tools::builtin::{EchoTool, default_agent_tools};
use agent_runtime::tools::{
    ObservationData, Tool, ToolInvocation, ToolName, ToolObservation, ToolSpec,
};
use agent_runtime::{
    DEFAULT_AGENT_MAX_ITERATIONS, HistoryItem, MAX_AGENT_MAX_ITERATIONS, MIN_AGENT_MAX_ITERATIONS,
    ModelClient, ResourceContext, ResourceKind, ResourceRef, ResourceScope, RiskLevel, Runtime,
    RuntimeError, RuntimeEvent, RuntimeServices, SkillContext, SkillRef, SkillSummary, StepStatus,
    TaskKind, TaskOutcome, ToolExecutionMode, ToolRegistry, ToolRouter,
};
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::{Barrier, Notify};

/// 用脚本化模型 + 给定工具注册表构造 Runtime。
fn build_runtime(responses: Vec<ModelResponse>, registry: ToolRegistry) -> Runtime {
    let model: Arc<dyn ModelClient> = Arc::new(MockModelClient::new(responses));
    let tools = Arc::new(ToolRouter::new(registry));
    Runtime::new(RuntimeServices::new(model, tools))
}

struct WriteTool;

struct ParallelProbeTool {
    name: &'static str,
    barrier: Arc<Barrier>,
    started: Arc<AtomicUsize>,
    delay_after_barrier: Duration,
}

impl ParallelProbeTool {
    fn new(name: &'static str, barrier: Arc<Barrier>, started: Arc<AtomicUsize>) -> Self {
        Self::new_with_delay(name, barrier, started, Duration::ZERO)
    }

    fn new_with_delay(
        name: &'static str,
        barrier: Arc<Barrier>,
        started: Arc<AtomicUsize>,
        delay_after_barrier: Duration,
    ) -> Self {
        Self {
            name,
            barrier,
            started,
            delay_after_barrier,
        }
    }
}

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> ToolName {
        ToolName::new("write_data")
    }

    fn spec(&self, _resources: &ResourceContext) -> ToolSpec {
        ToolSpec::new(
            "write_data",
            "写入测试数据。",
            json!({
                "type": "object",
                "properties": {
                    "value": {"type": "string"}
                },
                "required": ["value"]
            }),
        )
        .with_risk(RiskLevel::Low)
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<ToolObservation, ToolError> {
        Ok(ToolObservation::success(
            invocation.call_id,
            invocation.tool_name,
            "write executed",
            ObservationData::Text("executed".into()),
        ))
    }
}

#[async_trait]
impl Tool for ParallelProbeTool {
    fn name(&self) -> ToolName {
        ToolName::new(self.name)
    }

    fn spec(&self, _resources: &ResourceContext) -> ToolSpec {
        ToolSpec::new(
            self.name,
            "并发探测工具。",
            json!({
                "type": "object",
                "properties": {}
            }),
        )
        .with_risk(RiskLevel::Low)
    }

    fn supports_parallel(&self) -> bool {
        true
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<ToolObservation, ToolError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.barrier.wait().await;
        if !self.delay_after_barrier.is_zero() {
            tokio::time::sleep(self.delay_after_barrier).await;
        }
        Ok(ToolObservation::success(
            invocation.call_id,
            invocation.tool_name,
            format!("{} executed", self.name),
            ObservationData::Text("ok".into()),
        ))
    }
}

struct PromptOnlyTool {
    name: &'static str,
    description: &'static str,
    risk: RiskLevel,
}

impl PromptOnlyTool {
    fn new(name: &'static str, description: &'static str, risk: RiskLevel) -> Self {
        Self {
            name,
            description,
            risk,
        }
    }
}

#[async_trait]
impl Tool for PromptOnlyTool {
    fn name(&self) -> ToolName {
        ToolName::new(self.name)
    }

    fn spec(&self, _resources: &ResourceContext) -> ToolSpec {
        ToolSpec::new(
            self.name,
            self.description,
            json!({
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "command": {"type": "string"}
                },
                "required": ["target", "command"]
            }),
        )
        .with_risk(self.risk)
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<ToolObservation, ToolError> {
        Ok(ToolObservation::success(
            invocation.call_id,
            invocation.tool_name,
            "prompt only tool executed",
            ObservationData::Text("ok".into()),
        ))
    }
}

fn drain_events(rx: &mut agent_runtime::RuntimeEventReceiver) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

struct ReasoningStreamModel;

#[async_trait]
impl ModelClient for ReasoningStreamModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        Ok(ModelResponse::text("这是最终回答。"))
    }

    async fn complete_stream(&self, _request: ModelRequest) -> Result<ModelStream, RuntimeError> {
        let response = ModelResponse::text("这是最终回答。");
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelStreamEvent::ReasoningDelta("先判断问题边界。".into())),
            Ok(ModelStreamEvent::TextDelta("这是最终回答。".into())),
            Ok(ModelStreamEvent::Completed(response)),
        ])))
    }

    fn model_name(&self) -> &str {
        "reasoning-stream"
    }
}

struct ReasoningToolFollowupModel {
    count: AtomicUsize,
    requests: Mutex<Vec<ModelRequest>>,
}

struct MultiToolReasoningFollowupModel {
    count: AtomicUsize,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ReasoningToolFollowupModel {
    fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn received_requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl MultiToolReasoningFollowupModel {
    fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn received_requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

#[async_trait]
impl ModelClient for ReasoningToolFollowupModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        Ok(ModelResponse::text("unused"))
    }

    async fn complete_stream(&self, request: ModelRequest) -> Result<ModelStream, RuntimeError> {
        self.requests.lock().expect("requests lock").push(request);
        match self.count.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let call =
                    function_tool_call("call_echo", "echo", json!({"text": "hello"}).to_string());
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelStreamEvent::ReasoningDelta("需要调用工具。".into())),
                    Ok(ModelStreamEvent::ToolCall(call.clone())),
                    Ok(ModelStreamEvent::Completed(ModelResponse::tool_call(call))),
                ])))
            }
            _ => Ok(agent_runtime::model::model_response_into_stream(
                ModelResponse::text("工具调用完成。"),
            )),
        }
    }

    fn model_name(&self) -> &str {
        "reasoning-tool-followup"
    }
}

#[async_trait]
impl ModelClient for MultiToolReasoningFollowupModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        Ok(ModelResponse::text("unused"))
    }

    async fn complete_stream(&self, request: ModelRequest) -> Result<ModelStream, RuntimeError> {
        self.requests.lock().expect("requests lock").push(request);
        match self.count.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let first =
                    function_tool_call("call_echo_1", "echo", json!({"text": "hello"}).to_string());
                let second =
                    function_tool_call("call_echo_2", "echo", json!({"text": "world"}).to_string());
                Ok(Box::pin(futures::stream::iter([
                    Ok(ModelStreamEvent::ReasoningDelta(
                        "需要调用两个工具。".into(),
                    )),
                    Ok(ModelStreamEvent::ToolCall(first.clone())),
                    Ok(ModelStreamEvent::ToolCall(second.clone())),
                    Ok(ModelStreamEvent::Completed(ModelResponse::tool_calls(
                        vec![first, second],
                    ))),
                ])))
            }
            _ => Ok(agent_runtime::model::model_response_into_stream(
                ModelResponse::text("工具调用完成。"),
            )),
        }
    }

    fn model_name(&self) -> &str {
        "multi-tool-reasoning-followup"
    }
}

struct PendingSubagentStreamModel {
    calls: AtomicUsize,
    subagent_started: Arc<Barrier>,
}

#[async_trait]
impl ModelClient for PendingSubagentStreamModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        Ok(ModelResponse::text("unused"))
    }

    async fn complete_stream(&self, _request: ModelRequest) -> Result<ModelStream, RuntimeError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            let call = function_tool_call(
                "c_sub_cancel",
                "delegate_task",
                json!({"name": "worker", "task": "等待取消"}).to_string(),
            );
            return Ok(agent_runtime::model::model_response_into_stream(
                ModelResponse::tool_call(call),
            ));
        }
        self.subagent_started.wait().await;
        Ok(Box::pin(futures::stream::pending()))
    }

    fn model_name(&self) -> &str {
        "pending-subagent-stream"
    }
}

struct PendingStreamModel {
    called: Arc<Notify>,
}

#[async_trait]
impl ModelClient for PendingStreamModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, RuntimeError> {
        Ok(ModelResponse::text("unused"))
    }

    async fn complete_stream(&self, _request: ModelRequest) -> Result<ModelStream, RuntimeError> {
        self.called.notify_waiters();
        futures::future::pending().await
    }

    fn model_name(&self) -> &str {
        "pending-stream"
    }
}

#[tokio::test]
async fn unknown_session_is_rejected() {
    let runtime = build_runtime(vec![ModelResponse::text("hi")], ToolRegistry::new());
    let missing = agent_runtime::SessionId::new();
    let result = runtime
        .run_turn_blocking(&missing, "hi".into(), TaskKind::Agent)
        .await;
    assert!(result.is_err(), "未知会话应返回错误");
}

#[tokio::test]
async fn agent_simple_question_answers_without_plan() {
    // codex 风格:模型直接给文本回答、不调任何工具 —— 不应产生计划。
    let runtime = build_runtime(
        vec![ModelResponse::text("你好,有什么可以帮你?")],
        ToolRegistry::new(),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "你好".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(
        matches!(outcome, TaskOutcome::Completed { answer: Some(a) } if a == "你好,有什么可以帮你?")
    );
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::PlanUpdated { .. })),
        "简单问答不应产生任何计划"
    );
}

#[tokio::test]
async fn agent_loop_supports_more_than_sixteen_tool_round_trips() {
    let mut responses = (0..17)
        .map(|index| {
            ModelResponse::tool_call(function_tool_call(
                format!("call_{index}"),
                "echo",
                json!({"message": format!("step {index}")}).to_string(),
            ))
        })
        .collect::<Vec<_>>();
    responses.push(ModelResponse::text("复杂任务完成。"));
    let model = Arc::new(MockModelClient::new(responses));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "执行复杂任务".into(), TaskKind::Agent)
        .await
        .expect("agent loop should finish beyond sixteen round trips");

    assert!(matches!(
        outcome,
        TaskOutcome::Completed { answer: Some(answer) } if answer == "复杂任务完成。"
    ));
    assert_eq!(18, model.request_count());
}

#[test]
fn runtime_services_defaults_and_clamps_agent_max_iterations() {
    let model: Arc<dyn ModelClient> = Arc::new(MockModelClient::new(Vec::<ModelResponse>::new()));
    let services = RuntimeServices::new(model, Arc::new(ToolRouter::new(ToolRegistry::new())));

    assert_eq!(
        DEFAULT_AGENT_MAX_ITERATIONS,
        services.agent_max_iterations()
    );

    services.set_agent_max_iterations(0);
    assert_eq!(1, services.agent_max_iterations());

    services.set_agent_max_iterations(MIN_AGENT_MAX_ITERATIONS);
    assert_eq!(MIN_AGENT_MAX_ITERATIONS, services.agent_max_iterations());

    services.set_agent_max_iterations(MAX_AGENT_MAX_ITERATIONS);
    assert_eq!(MAX_AGENT_MAX_ITERATIONS, services.agent_max_iterations());

    services.set_agent_max_iterations(MAX_AGENT_MAX_ITERATIONS + 1);
    assert_eq!(MAX_AGENT_MAX_ITERATIONS, services.agent_max_iterations());
}

#[tokio::test]
async fn agent_loop_respects_configured_max_iterations() {
    let responses = (0..3)
        .map(|index| {
            ModelResponse::tool_call(function_tool_call(
                format!("call_{index}"),
                "echo",
                json!({"message": format!("step {index}")}).to_string(),
            ))
        })
        .collect::<Vec<_>>();
    let model = Arc::new(MockModelClient::new(responses));
    let runtime = Runtime::new(
        RuntimeServices::new(
            model.clone(),
            Arc::new(ToolRouter::new(
                ToolRegistry::new().with_tool(Arc::new(EchoTool)),
            )),
        )
        .with_agent_max_iterations(2),
    );
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "执行有限步骤".into(), TaskKind::Agent)
        .await
        .expect("agent loop should return a bounded outcome");

    assert!(
        matches!(outcome, TaskOutcome::Failed { reason } if reason.contains('2')),
        "达到用户配置的上限后应报告失败"
    );
    assert_eq!(2, model.request_count());
}

#[tokio::test]
async fn agent_loop_compacts_large_history_before_model_request() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::text("摘要: 旧上下文说明用户要部署 Java 项目。"),
        ModelResponse::text("继续部署。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();
    session.record_user_input("旧上下文 ".repeat(9000));

    runtime
        .run_turn_blocking(session.id(), "继续".into(), TaskKind::Agent)
        .await
        .expect("run agent turn with compaction");

    let requests = model.received_requests();
    assert_eq!(2, requests.len());
    assert!(requests[0].messages[0].content_as_text().contains("Codex"));
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|message| message.content_as_text().contains("旧上下文说明用户要部署"))
    );
    assert_eq!(Role::System, requests[1].messages[0].role);
    assert_eq!(
        1,
        requests[1]
            .messages
            .iter()
            .filter(|message| message.role == Role::System)
            .count(),
        "压缩后请求只能有一条 system 且必须位于开头,否则 Qwen 等严格后端报 \
         `System message must be at the beginning`: {:?}",
        requests[1]
            .messages
            .iter()
            .map(|message| &message.role)
            .collect::<Vec<_>>()
    );
    assert!(
        session
            .history_snapshot()
            .items()
            .iter()
            .any(|item| matches!(item, HistoryItem::ContextSummary { .. }))
    );
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::Status {
                title,
                is_done: false,
                ..
            } if title == "Compressing context..."
        )
    }));
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::Status {
                title,
                is_done: true,
                ..
            } if title == "Context compression complete"
        )
    }));
}

#[tokio::test]
async fn selected_skills_are_exposed_as_metadata_with_load_skill_tool() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text(
        "已按 skill 处理。",
    )]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(default_agent_tools())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    session.set_skills(
        SkillContext::new()
            .with_available_skill(SkillSummary::new(
                "ops",
                "Run operational playbooks",
                "/tmp/skills/ops/SKILL.md",
            ))
            .with_skill(SkillRef::new(
                "ops",
                "Run operational playbooks",
                "/tmp/skills/ops/SKILL.md",
            )),
    );

    runtime
        .run_turn_blocking(session.id(), "执行 ops playbook".into(), TaskKind::Agent)
        .await
        .expect("run agent turn with selected skill");

    let requests = model.received_requests();
    assert_eq!(1, requests.len());
    let system_prompt = requests[0].messages[0].content_as_text();
    assert!(system_prompt.contains("Selected skills for this turn"));
    assert!(system_prompt.contains("ops"));
    assert!(system_prompt.contains("Run operational playbooks"));
    assert!(system_prompt.contains("load_skill"));
    assert!(!system_prompt.contains("Follow the ops checklist."));
    assert!(
        requests[0]
            .tools
            .iter()
            .any(|tool| tool.function.name == "load_skill")
    );
    assert!(
        requests[0]
            .tools
            .iter()
            .any(|tool| tool.function.name == "read_skill_file")
    );
}

#[tokio::test]
async fn reasoning_stream_events_are_forwarded_to_runtime_events() {
    let model: Arc<dyn ModelClient> = Arc::new(ReasoningStreamModel);
    let runtime = Runtime::new(RuntimeServices::new(
        model,
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    runtime
        .run_turn_blocking(session.id(), "解释执行计划".into(), TaskKind::Ask)
        .await
        .expect("run ask turn");

    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ReasoningDelta { delta, .. } if delta == "先判断问题边界。"
        )
    }));
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::AssistantMessage { text, .. } if text == "这是最终回答。"
        )
    }));
    assert!(session.history_snapshot().items().iter().any(|item| {
        matches!(
            item,
            agent_runtime::HistoryItem::AssistantWithReasoning { text, reasoning }
                if text == "这是最终回答。" && reasoning == "先判断问题边界。"
        )
    }));
}

#[tokio::test]
async fn reasoning_before_tool_call_is_passed_back_in_followup_request() {
    let model = Arc::new(ReasoningToolFollowupModel::new());
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(EchoTool));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(registry)),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "调用 echo".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    let requests = model.received_requests();
    assert_eq!(2, requests.len());
    assert!(
        requests[1].messages.iter().any(|message| {
            message.tool_calls.is_some()
                && message.reasoning_content.as_deref() == Some("需要调用工具。")
        }),
        "follow-up request must pass reasoning_content back with assistant tool call"
    );
}

#[tokio::test]
async fn reasoning_before_multiple_tool_calls_is_grouped_in_followup_request() {
    let model = Arc::new(MultiToolReasoningFollowupModel::new());
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(EchoTool));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(registry)),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "调用两次 echo".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    let requests = model.received_requests();
    assert_eq!(2, requests.len());
    let assistant_tool_message = requests[1]
        .messages
        .iter()
        .find(|message| {
            message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| calls.len() == 2)
        })
        .expect("follow-up request should group sibling tool calls");
    assert_eq!(
        assistant_tool_message.reasoning_content.as_deref(),
        Some("需要调用两个工具。")
    );
}

#[tokio::test]
async fn custom_system_instruction_is_included_in_model_prompt() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("直接回答。")]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    session.set_system_instruction(Some("始终用 DBA 视角回答。".into()));

    runtime
        .run_turn_blocking(session.id(), "解释索引".into(), TaskKind::Ask)
        .await
        .expect("run ask turn");

    let requests = model.received_requests();
    assert_eq!(1, requests.len());
    let system = requests[0].messages[0].content_as_text();
    assert!(system.contains("始终用 DBA 视角回答。"));
}

#[tokio::test]
async fn interrupt_cancels_subagent_while_its_stream_is_idle() {
    let model = Arc::new(PendingSubagentStreamModel {
        calls: AtomicUsize::new(0),
        subagent_started: Arc::new(Barrier::new(2)),
    });
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();
    runtime
        .start_turn(session.id(), "委派后停止".into(), TaskKind::Agent)
        .expect("start parent turn");

    tokio::time::timeout(Duration::from_secs(1), model.subagent_started.wait())
        .await
        .expect("subagent stream should start");
    runtime.interrupt(session.id()).expect("stop parent turn");

    let finished = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            if let RuntimeEvent::SubAgentFinished { success, .. } =
                rx.recv().await.expect("subagent terminal event")
            {
                break success;
            }
        }
    })
    .await
    .expect("stopping the parent must promptly finish the subagent");
    assert!(!finished);
}

#[tokio::test]
async fn interrupt_cancels_turn_while_model_stream_is_starting() {
    let called = Arc::new(Notify::new());
    let model: Arc<dyn ModelClient> = Arc::new(PendingStreamModel {
        called: called.clone(),
    });
    let runtime = Runtime::new(RuntimeServices::new(
        model,
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    runtime
        .start_turn(session.id(), "hello".into(), TaskKind::Ask)
        .expect("start turn");
    tokio::time::timeout(Duration::from_secs(1), called.notified())
        .await
        .expect("model should be called");
    runtime.interrupt(session.id()).expect("interrupt turn");
    assert!(
        !session.is_busy(),
        "cancel acknowledgement should detach the turn"
    );

    let cancelled_turn = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            if let RuntimeEvent::TurnCancelled { turn_id, .. } = rx.recv().await.unwrap() {
                break turn_id;
            }
        }
    })
    .await
    .expect("interrupt should emit TurnCancelled promptly");

    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!drain_events(&mut rx).iter().any(|event| {
        matches!(event, RuntimeEvent::TurnFailed { turn_id, .. } if turn_id == &cancelled_turn)
    }));
}

#[tokio::test]
async fn agent_uses_update_plan_checklist() {
    // 模型通过 update_plan 维护清单，实际完成后将全部步骤收束为 completed。
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "c_plan",
                "update_plan",
                json!({
                    "plan": [
                        {"step": "查看连接数", "status": "completed"},
                        {"step": "分析慢查询", "status": "in_progress"}
                    ]
                })
                .to_string(),
            )),
            ModelResponse::tool_call(function_tool_call(
                "c_plan_completed",
                "update_plan",
                json!({
                    "plan": [
                        {"step": "查看连接数", "status": "completed"},
                        {"step": "分析慢查询", "status": "completed"}
                    ]
                })
                .to_string(),
            )),
            ModelResponse::text("排查完成。"),
        ],
        ToolRegistry::new(),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "排查慢查询".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    let events = drain_events(&mut rx);
    let plan = events
        .iter()
        .rev()
        .find_map(|e| match e {
            RuntimeEvent::PlanUpdated { plan, .. } => Some(plan.clone()),
            _ => None,
        })
        .expect("update_plan 应产生 PlanUpdated");
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(plan.steps[0].status, StepStatus::Completed);
    assert_eq!(plan.steps[1].status, StepStatus::Completed);
}

#[tokio::test]
async fn agent_delegate_task_runs_isolated_subagent_and_emits_events() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "c_sub",
            "delegate_task",
            json!({
                "name": "reviewer",
                "task": "检查 agent runtime 的事件流"
            })
            .to_string(),
        )),
        ModelResponse::text("子代理结论: reasoning 没有转发。"),
        ModelResponse::text("已根据子代理结论完成修复建议。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "排查 agent runtime".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(3, model.request_count());
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::SubAgentStarted { name, task, .. }
                if name == "reviewer" && task == "检查 agent runtime 的事件流"
        )
    }));
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::SubAgentFinished { success: true, summary, .. }
                if summary.contains("reasoning 没有转发")
        )
    }));
    assert!(session.history_snapshot().items().iter().any(|item| {
        matches!(
            item,
            agent_runtime::HistoryItem::Observation(observation)
                if observation.tool_name.as_str() == "delegate_task"
                    && observation.summary.contains("Subagent reviewer completed")
        )
    }));
}

#[tokio::test]
async fn agent_delegate_task_requires_subagent_name() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "c_sub",
            "delegate_task",
            json!({
                "task": "检查 agent runtime 的事件流"
            })
            .to_string(),
        )),
        ModelResponse::text("已要求补充子代理名称。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "排查 agent runtime".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(2, model.request_count());
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RuntimeEvent::SubAgentStarted { .. }))
    );
    assert!(session.history_snapshot().items().iter().any(|item| {
        matches!(
            item,
            agent_runtime::HistoryItem::Observation(observation)
                if observation.tool_name.as_str() == "delegate_task"
                    && !observation.success
                    && observation.summary.contains("name")
        )
    }));
}

#[tokio::test]
async fn agent_delegate_task_allows_read_only_subagent_tools() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "c_sub",
            "delegate_task",
            json!({
                "name": "researcher",
                "task": "查询连接状态"
            })
            .to_string(),
        )),
        ModelResponse::tool_call(function_tool_call(
            "sub_echo",
            "echo",
            json!({"message": "连接数正常"}).to_string(),
        )),
        ModelResponse::text("子代理结论: echo 返回连接数正常。"),
        ModelResponse::text("主代理收到子代理结论。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new()
                .with_tool(Arc::new(EchoTool))
                .with_tool(Arc::new(WriteTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "排查 agent runtime".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(4, model.request_count());
    let requests = model.received_requests();
    let subagent_request = &requests[1];
    let subagent_tool_names: Vec<&str> = subagent_request
        .tools
        .iter()
        .map(|tool| tool.function.name.as_str())
        .collect();
    assert_eq!(subagent_tool_names, vec!["echo"]);

    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::SubAgentFinished { success: true, summary, .. }
                if summary.contains("连接数正常")
        )
    }));
    assert!(session.history_snapshot().items().iter().any(|item| {
        matches!(
            item,
            agent_runtime::HistoryItem::Observation(observation)
                if observation.tool_name.as_str() == "delegate_task"
                    && observation.success
                    && observation.data.to_text().contains("连接数正常")
        )
    }));
}

#[tokio::test]
async fn internal_continuation_is_recorded_without_fake_user_event() {
    let runtime = build_runtime(
        vec![ModelResponse::text("仅记录内部指令")],
        ToolRegistry::new(),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    session.record_system_message("内部调度：继续原计划");

    assert!(
        session.history_snapshot().items().iter().any(
            |item| matches!(item, HistoryItem::System(text) if text == "内部调度：继续原计划")
        )
    );
    assert!(rx.try_recv().is_err(), "内部调度不得发送用户消息事件");
}

#[tokio::test]
async fn unfinished_plan_continues_after_premature_text_response() {
    // 模拟截图中的失败模式：模型只预告下一步却没发工具调用，此时不能结束任务。
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "call-plan",
            "update_plan",
            json!({
                "plan": [
                    {"step": "先记录计划", "status": "completed"},
                    {"step": "再执行 echo", "status": "pending"}
                ]
            })
            .to_string(),
        )),
        ModelResponse::text("接下来执行 echo"),
        ModelResponse::tool_call(function_tool_call(
            "call-echo",
            "echo",
            json!({"text": "实际执行"}).to_string(),
        )),
        ModelResponse::tool_call(function_tool_call(
            "call-complete",
            "update_plan",
            json!({
                "plan": [
                    {"step": "先记录计划", "status": "completed"},
                    {"step": "再执行 echo", "status": "completed"}
                ]
            })
            .to_string(),
        )),
        ModelResponse::text("两步任务已完成"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "完成两步任务".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(
        matches!(&outcome, TaskOutcome::Completed { answer } if answer.as_deref() == Some("两步任务已完成")),
        "应返回真实工具执行后的最终答复: {outcome:?}"
    );
    assert_eq!(
        model.request_count(),
        5,
        "未完成计划时应继续采样，并在真实执行和计划收尾后结束"
    );
    let requests = model.received_requests();
    let continuation = requests[2]
        .messages
        .iter()
        .find(|message| {
            message.role == Role::User && message.content_as_text().contains("自动继续")
        })
        .expect("续跑请求应携带内部继续指令");
    let continuation = continuation.content_as_text();
    assert!(continuation.contains("再执行 echo"));
    assert!(continuation.contains("必须直接调用工具"));
    assert!(
        !requests[0]
            .messages
            .iter()
            .any(|message| { message.content_as_text().contains("自动继续") })
    );
}

#[tokio::test]
async fn stalled_plan_continuation_is_bounded_and_reports_incomplete() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "call-plan-stalled",
            "update_plan",
            json!({
                "plan": [{"step": "尚未实际执行", "status": "in_progress"}]
            })
            .to_string(),
        )),
        ModelResponse::text("接下来执行"),
        ModelResponse::text("接下来再执行"),
        ModelResponse::text("还需要执行"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "执行一步任务".into(), TaskKind::Agent)
        .await
        .expect("bounded agent turn");

    let TaskOutcome::Completed { answer } = outcome else {
        panic!("连续空转应诚实结束，不应无限续跑");
    };
    let answer = answer.expect("incomplete answer");
    assert!(answer.contains("计划仍未完成"));
    assert!(answer.contains("尚未实际执行"));
    assert_eq!(model.request_count(), 4, "最多自动续跑两次");
    assert_eq!(
        session
            .history_snapshot()
            .items()
            .iter()
            .filter(|item| {
                matches!(item, HistoryItem::System(text) if text.contains("运行时自动继续"))
            })
            .count(),
        2,
        "自动续跑只进入内部上下文，不伪造用户消息"
    );
    assert!(
        session.history_snapshot().items().iter().any(|item| {
            matches!(item, HistoryItem::Assistant(text) if text.contains("计划仍未完成"))
        }),
        "暂停说明必须落入助手消息，才能实时展示并在恢复会话后保留"
    );
}

#[tokio::test]
async fn completed_plan_allows_final_text_without_extra_request() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "call-plan-completed",
            "update_plan",
            json!({
                "plan": [{"step": "已完成检查", "status": "completed"}]
            })
            .to_string(),
        )),
        ModelResponse::text("检查完成"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "给出检查结论".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(model.request_count(), 2, "完成计划后的总结不应触发续跑");
}

#[tokio::test]
async fn current_plan_is_included_in_next_turn_prompt() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "c_plan",
            "update_plan",
            json!({
                "plan": [
                    {"step": "写作业", "status": "completed"},
                    {"step": "做晚饭", "status": "in_progress"},
                    {"step": "打游戏", "status": "pending"}
                ]
            })
            .to_string(),
        )),
        ModelResponse::text("计划已记录。"),
        ModelResponse::text("接下来做晚饭。"),
        ModelResponse::text("还需要打游戏。"),
        ModelResponse::text("请继续做饭。"),
        ModelResponse::text("请继续。"),
        ModelResponse::text("请继续。"),
        ModelResponse::text("下一轮继续执行。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "安排今天晚上".into(), TaskKind::Agent)
        .await
        .expect("run first turn");
    runtime
        .run_turn_blocking(session.id(), "继续".into(), TaskKind::Agent)
        .await
        .expect("run follow-up turn");

    let requests = model.received_requests();
    assert_eq!(
        7,
        requests.len(),
        "两轮各自的空转都有界，且不会吃掉用户输入"
    );
    let system = requests[6].messages[0].content_as_text();
    assert!(system.contains("<plan_context>"));
    assert!(system.contains("安排今天晚上"));
    assert!(system.contains("写作业"));
    assert!(system.contains("做晚饭"));
    assert!(system.contains("Pending"));
    assert!(system.contains("update_plan"));
}

#[tokio::test]
async fn agent_calls_business_tool_then_finishes() {
    // 模型调用业务工具(echo),拿到观测后给出最终回答;未调 update_plan 故无计划。
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "c_echo",
                "echo",
                json!({"message": "hello world"}).to_string(),
            )),
            ModelResponse::text("已回显完成。"),
        ],
        ToolRegistry::new().with_tool(Arc::new(EchoTool)),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "回显 hello world".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    let events = drain_events(&mut rx);
    let observed_ok = events.iter().any(|e| {
        matches!(
            e,
            RuntimeEvent::ObservationAdded { observation, .. }
                if observation.success && observation.summary.contains("hello world")
        )
    });
    assert!(observed_ok, "echo 工具应产生成功观测");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::PlanUpdated { .. })),
        "未调用 update_plan 不应产生计划"
    );
}

#[tokio::test]
async fn parallel_tool_calls_start_before_first_finishes() {
    let barrier = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_calls(vec![
                function_tool_call("call_parallel_a", "parallel_a", json!({}).to_string()),
                function_tool_call("call_parallel_b", "parallel_b", json!({}).to_string()),
            ]),
            ModelResponse::text("并发检查完成。"),
        ],
        ToolRegistry::new()
            .with_tool(Arc::new(ParallelProbeTool::new(
                "parallel_a",
                barrier.clone(),
                started.clone(),
            )))
            .with_tool(Arc::new(ParallelProbeTool::new(
                "parallel_b",
                barrier,
                started.clone(),
            ))),
    );
    let session = runtime.create_session(ResourceContext::new());

    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        runtime.run_turn_blocking_with_tool_mode(
            session.id(),
            "并发检查".into(),
            TaskKind::Agent,
            ToolExecutionMode::Auto,
        ),
    )
    .await
    .expect("parallel-safe tool calls should both start before either finishes")
    .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(2, started.load(Ordering::SeqCst));
}

#[tokio::test]
async fn parallel_tool_observations_preserve_original_call_order() {
    let barrier = Arc::new(Barrier::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_calls(vec![
                function_tool_call("call_parallel_slow", "parallel_slow", json!({}).to_string()),
                function_tool_call("call_parallel_fast", "parallel_fast", json!({}).to_string()),
            ]),
            ModelResponse::text("并发检查完成。"),
        ],
        ToolRegistry::new()
            .with_tool(Arc::new(ParallelProbeTool::new_with_delay(
                "parallel_slow",
                barrier.clone(),
                started.clone(),
                Duration::from_millis(40),
            )))
            .with_tool(Arc::new(ParallelProbeTool::new(
                "parallel_fast",
                barrier,
                started.clone(),
            ))),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "并发顺序检查".into(),
            TaskKind::Agent,
            ToolExecutionMode::Auto,
        )
        .await
        .expect("run agent turn");

    let observed_tools = drain_events(&mut rx)
        .into_iter()
        .filter_map(|event| match event {
            RuntimeEvent::ObservationAdded { observation, .. }
                if observation.tool_name.as_str().starts_with("parallel_") =>
            {
                Some(observation.tool_name.to_string())
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(vec!["parallel_slow", "parallel_fast"], observed_tools);
    assert_eq!(2, started.load(Ordering::SeqCst));
}

#[tokio::test]
async fn manual_mode_pauses_parallel_safe_tool_before_dispatch() {
    let barrier = Arc::new(Barrier::new(1));
    let started = Arc::new(AtomicUsize::new(0));
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "call_parallel_manual",
                "parallel_manual",
                json!({}).to_string(),
            )),
            ModelResponse::text("并发手动工具完成。"),
        ],
        ToolRegistry::new().with_tool(Arc::new(ParallelProbeTool::new(
            "parallel_manual",
            barrier,
            started.clone(),
        ))),
    );
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "手动并发工具".into(),
            TaskKind::Agent,
            ToolExecutionMode::Manual,
        )
        .await
        .expect("run manual turn");

    assert!(matches!(
        outcome,
        TaskOutcome::NeedUserInput {
            tool_name: Some(name),
            ..
        } if name.as_str() == "parallel_manual"
    ));
    assert_eq!(0, started.load(Ordering::SeqCst));
}

#[test]
fn default_tool_execution_mode_is_manual_confirmation() {
    assert_eq!(ToolExecutionMode::Manual, ToolExecutionMode::default());
}

#[tokio::test]
async fn ask_mode_does_not_send_tools_or_tool_choice() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("直接回答。")]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "解释一下索引".into(), TaskKind::Ask)
        .await
        .expect("run ask turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    let requests = model.received_requests();
    assert_eq!(1, requests.len());
    assert!(
        requests[0].tools.is_empty(),
        "Ask 模式不能向模型传递任何工具"
    );
    assert!(
        requests[0].tool_choice.is_none(),
        "Ask 模式不能向模型传递 tool_choice"
    );
    let system = requests[0].messages[0].content_as_text();
    assert!(!system.contains("function calling"));
}

#[tokio::test]
async fn manual_tool_mode_dispatches_read_tool_without_confirmation() {
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "c_echo",
                "echo",
                json!({"message": "hello"}).to_string(),
            )),
            ModelResponse::text("读工具已完成。"),
        ],
        ToolRegistry::new().with_tool(Arc::new(EchoTool)),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "回显 hello".into(),
            TaskKind::Agent,
            ToolExecutionMode::Manual,
        )
        .await
        .expect("run manual read turn");

    assert!(
        matches!(outcome, TaskOutcome::Completed { answer: Some(answer) } if answer == "读工具已完成。")
    );
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RuntimeEvent::NeedUserInput { .. })),
        "manual mode must not pause read tools for confirmation"
    );
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ObservationAdded { observation, .. }
                if observation.success && observation.summary == "echo: hello"
        )
    }));
}

#[tokio::test]
async fn auto_tool_mode_dispatches_low_risk_write_without_confirmation() {
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "c_write",
                "write_data",
                json!({"value": "x"}).to_string(),
            )),
            ModelResponse::text("自动写入已完成。"),
        ],
        ToolRegistry::new().with_tool(Arc::new(WriteTool)),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "自动写入 x".into(),
            TaskKind::Agent,
            ToolExecutionMode::Auto,
        )
        .await
        .expect("run auto write turn");

    assert!(
        matches!(outcome, TaskOutcome::Completed { answer: Some(answer) } if answer == "自动写入已完成。")
    );
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RuntimeEvent::NeedUserInput { .. })),
        "auto mode must not pause low-risk write tools for confirmation"
    );
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ObservationAdded { observation, .. }
                if observation.success && observation.summary.contains("write executed")
        )
    }));
}

#[tokio::test]
async fn read_only_tool_mode_exposes_only_read_tools() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("直接回答。")]));
    let registry = ToolRegistry::new()
        .with_tool(Arc::new(EchoTool))
        .with_tool(Arc::new(WriteTool));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(registry)),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "只读分析".into(),
            TaskKind::Agent,
            ToolExecutionMode::ReadOnly,
        )
        .await
        .expect("run readonly turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    let requests = model.received_requests();
    let tool_names = requests[0]
        .tools
        .iter()
        .map(|tool| tool.function.name.as_str())
        .collect::<Vec<_>>();
    assert!(tool_names.contains(&"echo"));
    assert!(!tool_names.contains(&"write_data"));
}

#[tokio::test]
async fn manual_tool_mode_requires_confirmation_before_business_tool_dispatch() {
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "c_write",
                "write_data",
                json!({"value": "x"}).to_string(),
            )),
            ModelResponse::text("写入已完成。"),
        ],
        ToolRegistry::new().with_tool(Arc::new(WriteTool)),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "写入 x".into(),
            TaskKind::Agent,
            ToolExecutionMode::Manual,
        )
        .await
        .expect("run manual turn");

    let call_id = match outcome {
        TaskOutcome::NeedUserInput {
            pending_tool_call_id: Some(call_id),
            ..
        } => call_id,
        other => panic!("manual mode should pause for tool approval, got {other:?}"),
    };
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::NeedUserInput {
                pending_tool_call_id: Some(event_call_id),
                tool_name: Some(tool_name),
                arguments: Some(arguments),
                ..
            } if event_call_id == &call_id
                && tool_name.as_str() == "write_data"
                && arguments["value"] == "x"
        )
    }));
    assert!(
        !events.iter().any(|event| {
            matches!(
                event,
                RuntimeEvent::ObservationAdded { observation, .. }
                    if observation.summary.contains("write executed")
            )
        }),
        "manual mode must not dispatch the business tool before confirmation"
    );

    let outcome = runtime
        .approve_pending_tool(session.id(), &call_id)
        .await
        .expect("approve pending tool");

    assert!(
        matches!(outcome, TaskOutcome::Completed { answer: Some(answer) } if answer == "写入已完成。")
    );
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ToolApprovalResolved {
                call_id: event_call_id,
                approved: true,
                ..
            } if event_call_id == &call_id
        )
    }));
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ObservationAdded { observation, .. }
                if observation.success && observation.summary.contains("write executed")
        )
    }));
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::TurnCompleted { answer: Some(answer), .. }
                if answer == "写入已完成。"
        )
    }));
}

#[tokio::test]
async fn interrupt_clears_pending_manual_tool_approval_and_allows_a_fresh_turn() {
    let runtime = build_runtime(
        vec![
            ModelResponse::tool_call(function_tool_call(
                "c_write",
                "write_data",
                json!({"value": "x"}).to_string(),
            )),
            ModelResponse::text("新一轮已完成。"),
        ],
        ToolRegistry::new().with_tool(Arc::new(WriteTool)),
    );
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "写入 x".into(),
            TaskKind::Agent,
            ToolExecutionMode::Manual,
        )
        .await
        .expect("run manual turn");
    let call_id = match outcome {
        TaskOutcome::NeedUserInput {
            pending_tool_call_id: Some(call_id),
            ..
        } => call_id,
        other => panic!("manual mode should pause for tool approval, got {other:?}"),
    };
    let pending_turn_id = drain_events(&mut rx)
        .into_iter()
        .find_map(|event| match event {
            RuntimeEvent::NeedUserInput { turn_id, .. } => Some(turn_id),
            _ => None,
        })
        .expect("pending approval should emit NeedUserInput");

    assert!(
        session.is_busy(),
        "a pending manual approval still owns the current turn"
    );
    assert_eq!(
        Some(pending_turn_id.clone()),
        session.current_turn_id(),
        "callers must be able to identify a turn paused for manual approval"
    );
    assert!(matches!(
        runtime.start_turn(session.id(), "不能抢占审批".into(), TaskKind::Ask),
        Err(RuntimeError::SessionBusy(_))
    ));
    runtime
        .interrupt(session.id())
        .expect("interrupt pending approval");

    assert!(!session.is_busy());
    assert_eq!(None, session.current_turn_id());
    assert!(matches!(
        runtime.approve_pending_tool(session.id(), &call_id).await,
        Err(RuntimeError::Other(_))
    ));
    assert!(drain_events(&mut rx).iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::TurnCancelled { turn_id, .. } if turn_id == &pending_turn_id
        )
    }));

    let outcome = runtime
        .run_turn_blocking(session.id(), "开始新一轮".into(), TaskKind::Ask)
        .await
        .expect("fresh turn should start after interrupt");
    assert!(
        matches!(outcome, TaskOutcome::Completed { answer: Some(answer) } if answer == "新一轮已完成。")
    );
}

#[tokio::test]
async fn close_session_clears_pending_manual_tool_approval() {
    let runtime = build_runtime(
        vec![ModelResponse::tool_call(function_tool_call(
            "c_write",
            "write_data",
            json!({"value": "x"}).to_string(),
        ))],
        ToolRegistry::new().with_tool(Arc::new(WriteTool)),
    );
    let session = runtime.create_session(ResourceContext::new());
    let session_id = session.id().clone();

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            &session_id,
            "写入 x".into(),
            TaskKind::Agent,
            ToolExecutionMode::Manual,
        )
        .await
        .expect("run manual turn");
    let call_id = match outcome {
        TaskOutcome::NeedUserInput {
            pending_tool_call_id: Some(call_id),
            ..
        } => call_id,
        other => panic!("manual mode should pause for tool approval, got {other:?}"),
    };

    runtime.close_session(&session_id);

    assert!(!session.is_busy());
    assert!(matches!(
        runtime.approve_pending_tool(&session_id, &call_id).await,
        Err(RuntimeError::SessionNotFound(id)) if id == session_id
    ));
}

#[tokio::test]
async fn manual_tool_mode_rejects_pending_tool_and_continues_followup() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call(
            "c_write",
            "write_data",
            json!({"value": "x"}).to_string(),
        )),
        ModelResponse::text("已取消写入。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(WriteTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking_with_tool_mode(
            session.id(),
            "写入 x".into(),
            TaskKind::Agent,
            ToolExecutionMode::Manual,
        )
        .await
        .expect("run manual turn");
    let call_id = match outcome {
        TaskOutcome::NeedUserInput {
            pending_tool_call_id: Some(call_id),
            ..
        } => call_id,
        other => panic!("manual mode should pause for tool approval, got {other:?}"),
    };
    let _ = drain_events(&mut rx);

    let outcome = runtime
        .reject_pending_tool(session.id(), &call_id)
        .await
        .expect("reject pending tool");

    assert!(
        matches!(outcome, TaskOutcome::Completed { answer: Some(answer) } if answer == "已取消写入。")
    );
    assert_eq!(2, model.request_count());
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ToolApprovalResolved {
                call_id: event_call_id,
                approved: false,
                ..
            } if event_call_id == &call_id
        )
    }));
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ObservationAdded { observation, .. }
                if !observation.success && observation.summary.contains("The user rejected tool")
        )
    }));
    assert!(
        !events.iter().any(|event| {
            matches!(
                event,
                RuntimeEvent::ObservationAdded { observation, .. }
                    if observation.summary.contains("write executed")
            )
        }),
        "rejecting a pending tool must not dispatch the business tool"
    );
}

#[tokio::test]
async fn agent_retries_after_unknown_pseudo_tool_call() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call("c_bad", "tool", "db.schema")),
        ModelResponse::tool_call(function_tool_call(
            "c_plan",
            "update_plan",
            json!({
                "plan": [
                    {"step": "改用 update_plan 记录计划", "status": "completed"},
                    {"step": "给出结论", "status": "in_progress"}
                ]
            })
            .to_string(),
        )),
        ModelResponse::tool_call(function_tool_call(
            "c_plan_completed",
            "update_plan",
            json!({
                "plan": [
                    {"step": "改用 update_plan 记录计划", "status": "completed"},
                    {"step": "给出结论", "status": "completed"}
                ]
            })
            .to_string(),
        )),
        ModelResponse::text("已纠正工具调用。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "列出数据库".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(
        4,
        model.request_count(),
        "伪工具调用应反馈给模型并重试，计划完成后正常收尾"
    );
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ObservationAdded { observation, .. }
                if !observation.success && observation.tool_name.as_str() == "tool"
        )
    }));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, RuntimeEvent::PlanUpdated { .. })),
        "模型重试后应能使用真实 update_plan"
    );
}

#[tokio::test]
async fn agent_reports_empty_function_name_as_provider_protocol_error() {
    let model = Arc::new(MockModelClient::new([ModelResponse::tool_call(
        function_tool_call("c_empty", "", "{}"),
    )]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "查询连接".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(
        matches!(
            outcome,
            TaskOutcome::Failed { reason }
                if reason.contains("<empty>") && reason.contains("protocol error")
        ),
        "空 function name 必须明确报告 Provider 协议错误"
    );
    assert_eq!(1, model.request_count(), "协议错误不应被重复回喂");
}

#[tokio::test]
async fn unavailable_tool_preserves_raw_invalid_function_name() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call("c_invalid", "___", "{}")),
        ModelResponse::text("已改用可用工具。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());
    let mut rx = runtime.subscribe();

    let outcome = runtime
        .run_turn_blocking(session.id(), "查询连接".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    let events = drain_events(&mut rx);
    assert!(events.iter().any(|event| {
        matches!(
            event,
            RuntimeEvent::ObservationAdded { observation, .. }
                if !observation.success
                    && observation.tool_name.as_str() == "invalid_tool_name"
                    && observation.summary.contains("`___`")
                    && !observation.summary.contains("`invalid_tool_name`")
        )
    }));
}

#[tokio::test]
async fn agent_stops_when_same_unknown_tool_is_repeated_consecutively() {
    let model = Arc::new(MockModelClient::new([
        ModelResponse::tool_call(function_tool_call("c_missing_1", "missing_tool", "{}")),
        ModelResponse::tool_call(function_tool_call("c_missing_2", "missing_tool", "{}")),
        ModelResponse::text("不应走到这里。"),
    ]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "查询连接".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(
        matches!(
            outcome,
            TaskOutcome::Failed { reason }
                if reason.contains("missing_tool") && reason.contains("consecutive")
        ),
        "连续重复同一未知工具应 fail fast"
    );
    assert_eq!(2, model.request_count(), "第二次重复后不应继续重试");
}

#[tokio::test]
async fn system_prompt_lists_available_tools_and_json_rule() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("ok")]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "hi".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    let requests = model.received_requests();
    let system = requests[0].messages[0].content_as_text();
    assert!(system.contains("echo"));
    assert!(system.contains("update_plan"));
    assert!(system.contains("delegate_task"));
    assert!(system.contains("JSON object"));
    assert!(!system.contains("`tool`"));
    assert!(!system.contains("generic pseudo-tool"));
}

#[tokio::test]
async fn system_prompt_guides_visible_terminal_requests_to_terminal_exec() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("ok")]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new()
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "terminal.exec",
                    "Execute in a visible terminal.",
                    RiskLevel::High,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "ssh.exec",
                    "Execute a structured SSH command.",
                    RiskLevel::Low,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "terminal.control",
                    "Control a visible terminal.",
                    RiskLevel::High,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "terminal.write_command",
                    "Write a command directly to a visible terminal.",
                    RiskLevel::High,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "terminal.write_keys",
                    "Write raw key bytes to a visible terminal.",
                    RiskLevel::High,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "terminal.read",
                    "Read recent visible terminal output.",
                    RiskLevel::Read,
                ))),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new().with_resource(ResourceRef::new(
        "terminal-1",
        ResourceKind::Terminal,
        "prod terminal",
    )));

    runtime
        .run_turn_blocking(
            session.id(),
            "就在这个终端里执行 df -h".into(),
            TaskKind::Agent,
        )
        .await
        .expect("run agent turn");

    let requests = model.received_requests();
    let system = requests[0].messages[0].content_as_text();
    assert!(system.contains("terminal_exec"));
    assert!(system.contains("terminal_control"));
    assert!(system.contains("terminal_write_command"));
    assert!(system.contains("terminal_write_keys"));
    assert!(system.contains("[58,119,113,13]"));
    assert!(system.contains("PTY"));
    assert!(system.contains("ssh_exec"));
    assert!(system.contains("submit=true"));
    assert!(system.contains("exit code"));
    assert!(system.contains("`ssh_exec`"));
    assert!(system.contains("alias"));
    assert!(system.contains("SSH channel"));
    assert!(system.contains("terminal_read"));
    assert!(system.contains("Ctrl+C"));
    assert!(system.contains("\\u0003"));
}

#[tokio::test]
async fn system_prompt_prefers_canonical_runtime_tool_names() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("ok")]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new()
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "db.exec",
                    "Execute database script.",
                    RiskLevel::High,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "sftp.read",
                    "Read SFTP file.",
                    RiskLevel::Read,
                )))
                .with_tool(Arc::new(PromptOnlyTool::new(
                    "redis.get",
                    "Get Redis key.",
                    RiskLevel::Low,
                ))),
        )),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "检查资源".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    let requests = model.received_requests();
    let system = requests[0].messages[0].content_as_text();
    assert!(system.contains("db_exec"));
    assert!(system.contains("sftp_read"));
    assert!(system.contains("redis_get"));
    assert!(!system.contains("兼容"));
    assert!(!system.contains("db_execute_sql"));
    assert!(!system.contains("ssh_read_file"));
    assert!(!system.contains("redis_execute_command"));
}

#[tokio::test]
async fn system_prompt_includes_current_resource_context() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text("ok")]));
    let runtime = Runtime::new(RuntimeServices::new(
        model.clone(),
        Arc::new(ToolRouter::new(
            ToolRegistry::new().with_tool(Arc::new(EchoTool)),
        )),
    ));
    let resources = ResourceContext::new().with_resource(
        ResourceRef::new("db-1", ResourceKind::Postgres, "prod analytics")
            .with_scope(ResourceScope::new("database", "Database", "ai_app"))
            .with_scope(ResourceScope::new("schema", "Schema", "public")),
    );
    let session = runtime.create_session(resources);

    runtime
        .run_turn_blocking(session.id(), "分析当前数据库".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    let requests = model.received_requests();
    let system = requests[0].messages[0].content_as_text();
    assert!(system.contains("prod analytics"));
    assert!(system.contains("postgres"));
    assert!(system.contains("id=db-1"));
    assert!(system.contains("database=ai_app"));
    assert!(system.contains("schema=public"));
    assert!(!system.contains("connection、connection_id、session_id"));
}

#[tokio::test]
async fn reported_token_usage_updates_session_context_tokens() {
    let mut response = ModelResponse::text("回答完毕。");
    response.usage = Some(agent_runtime::model::TokenUsage {
        prompt_tokens: 1200,
        completion_tokens: 300,
        total_tokens: 1500,
    });
    let model = Arc::new(MockModelClient::new([response]));
    let runtime = Runtime::new(RuntimeServices::new(
        model,
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "随便问点什么".into(), TaskKind::Ask)
        .await
        .expect("run ask turn");

    assert_eq!(
        session.context_tokens(),
        Some(1500),
        "模型报告的计量应写入会话的上下文占用"
    );
}

#[tokio::test]
async fn absent_token_usage_leaves_session_context_tokens_unset() {
    let model = Arc::new(MockModelClient::new([ModelResponse::text(
        "没有计量的回答。",
    )]));
    let runtime = Runtime::new(RuntimeServices::new(
        model,
        Arc::new(ToolRouter::new(ToolRegistry::new())),
    ));
    let session = runtime.create_session(ResourceContext::new());

    runtime
        .run_turn_blocking(session.id(), "随便问点什么".into(), TaskKind::Ask)
        .await
        .expect("run ask turn");

    assert_eq!(
        session.context_tokens(),
        None,
        "provider 不报告计量时不能装作测过(不是 Some(0))"
    );
}

/// 记录执行次数的工具:用于断言被截断的调用没有真正执行。
struct CountingTool {
    executed: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for CountingTool {
    fn name(&self) -> ToolName {
        ToolName::new("count_tool")
    }

    fn spec(&self, _resources: &ResourceContext) -> ToolSpec {
        ToolSpec::new(
            "count_tool",
            "计数工具。",
            json!({
                "type": "object",
                "properties": {"value": {"type": "string"}},
                "required": ["value"]
            }),
        )
        .with_risk(RiskLevel::Low)
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<ToolObservation, ToolError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        Ok(ToolObservation::success(
            invocation.call_id,
            invocation.tool_name,
            "executed",
            ObservationData::Text("executed".into()),
        ))
    }
}

fn truncated_counting_response() -> ModelResponse {
    ModelResponse {
        text: Some("我马上查：".into()),
        tool_calls: vec![function_tool_call(
            "c_trunc",
            "count_tool",
            "{\"value\":\"x\"}",
        )],
        truncated: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn truncated_tool_call_is_reported_back_without_execution() {
    let executed = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(MockModelClient::new(vec![
        truncated_counting_response(),
        ModelResponse::text("改用完整参数重新发起。"),
    ]));
    let registry = ToolRegistry::new().with_tool(Arc::new(CountingTool {
        executed: executed.clone(),
    }));
    let runtime = Runtime::new(RuntimeServices::new(
        Arc::clone(&model) as Arc<dyn ModelClient>,
        Arc::new(ToolRouter::new(registry)),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "查一下".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(
        matches!(&outcome, TaskOutcome::Completed { answer } if answer.as_deref() == Some("改用完整参数重新发起。")),
        "截断后应继续一轮让模型重发,而不是结束: {outcome:?}"
    );
    assert_eq!(
        0,
        executed.load(Ordering::SeqCst),
        "被截断的工具调用绝不能真正执行"
    );
    let requests = model.received_requests();
    assert_eq!(2, requests.len(), "应把错误结果写回后再请求一次模型");
    let saw_truncated_observation = requests[1].messages.iter().any(|message| {
        let text = message.content_as_text();
        message.tool_call_id.as_deref() == Some("c_trunc")
            && (text.contains("output token limit") || text.contains("输出上限"))
    });
    assert!(
        saw_truncated_observation,
        "第二次请求里应带上「参数可能不完整、请重发」的错误观测"
    );
}

#[tokio::test]
async fn agent_dispatch_uses_runtime_title_cache_first() {
    let seen = Arc::new(Mutex::new(None));
    let runtime = title_capture_runtime(seen.clone());
    let session = runtime.create_session(ResourceContext::new());
    session.set_title(Some("自定义标题".into()));

    let outcome = runtime
        .run_turn_blocking(session.id(), "  原始首行  \n第二行".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(
        Some(Some("自定义标题".to_string())),
        *seen.lock().expect("seen lock")
    );
}

#[tokio::test]
async fn agent_dispatch_falls_back_to_title_hint_from_first_user_message() {
    let seen = Arc::new(Mutex::new(None));
    let runtime = title_capture_runtime(seen.clone());
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(
            session.id(),
            "  排查慢查询  \n第二行不该出现在标题里".into(),
            TaskKind::Agent,
        )
        .await
        .expect("run agent turn");

    assert!(matches!(outcome, TaskOutcome::Completed { .. }));
    assert_eq!(
        Some(Some("排查慢查询".to_string())),
        *seen.lock().expect("seen lock")
    );
}

fn title_capture_runtime(seen: Arc<Mutex<Option<Option<String>>>>) -> Runtime {
    let model: Arc<dyn ModelClient> = Arc::new(MockModelClient::new(vec![
        ModelResponse::tool_call(function_tool_call("call_title", "title_capture", "{}")),
        ModelResponse::text("完成。"),
    ]));
    let registry = ToolRegistry::new().with_tool(Arc::new(TitleCaptureTool { seen }));
    Runtime::new(RuntimeServices::new(
        model,
        Arc::new(ToolRouter::new(registry)),
    ))
}

struct TitleCaptureTool {
    seen: Arc<Mutex<Option<Option<String>>>>,
}

#[async_trait]
impl Tool for TitleCaptureTool {
    fn name(&self) -> ToolName {
        ToolName::new("title_capture")
    }

    fn spec(&self, _resources: &ResourceContext) -> ToolSpec {
        ToolSpec::new(
            "title_capture",
            "记录会话标题。",
            json!({ "type": "object" }),
        )
        .with_risk(RiskLevel::Read)
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<ToolObservation, ToolError> {
        *self.seen.lock().expect("seen lock") = Some(invocation.session_title);
        Ok(ToolObservation::success(
            invocation.call_id,
            invocation.tool_name,
            "captured",
            ObservationData::Empty,
        ))
    }
}

#[tokio::test]
async fn repeated_truncated_tool_calls_eventually_fail() {
    let executed = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(MockModelClient::new(vec![
        truncated_counting_response(),
        truncated_counting_response(),
        truncated_counting_response(),
    ]));
    let registry = ToolRegistry::new().with_tool(Arc::new(CountingTool {
        executed: executed.clone(),
    }));
    let runtime = Runtime::new(RuntimeServices::new(
        Arc::clone(&model) as Arc<dyn ModelClient>,
        Arc::new(ToolRouter::new(registry)),
    ));
    let session = runtime.create_session(ResourceContext::new());

    let outcome = runtime
        .run_turn_blocking(session.id(), "查一下".into(), TaskKind::Agent)
        .await
        .expect("run agent turn");

    let reason = match outcome {
        TaskOutcome::Failed { reason } => reason,
        other => panic!("连续截断应失败而不是 {other:?}"),
    };
    assert!(
        reason.contains("truncated") || reason.contains("输出上限"),
        "失败原因应说明连续被截断: {reason}"
    );
    assert_eq!(0, executed.load(Ordering::SeqCst));
}
