use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{PermissionPolicy, ResourcePool, ResourceTarget, ToolId};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCaller {
    Agent,
    Acp,
    Mcp,
    Ui,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ToolCallContext {
    pub caller: Option<ToolCaller>,
    pub session_id: Option<String>,
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
}

impl ToolCallContext {
    pub fn for_caller(caller: ToolCaller) -> Self {
        Self {
            caller: Some(caller),
            ..Self::default()
        }
    }

    pub fn agent(session_id: impl Into<String>) -> Self {
        Self {
            caller: Some(ToolCaller::Agent),
            session_id: Some(session_id.into()),
            client_name: None,
            session_title: None,
        }
    }

    pub fn public_mcp(client_name: impl Into<String>) -> Self {
        Self {
            caller: Some(ToolCaller::Mcp),
            session_id: None,
            client_name: Some(client_name.into()),
            session_title: None,
        }
    }

    pub fn with_session_title(mut self, session_title: Option<String>) -> Self {
        self.session_title = session_title;
        self
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct AuditContext {
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ToolInvocation {
    pub tool_id: ToolId,
    pub arguments: Value,
    pub target: Option<ResourceTarget>,
    pub resources: ResourcePool,
    pub permission: PermissionPolicy,
    pub caller: ToolCaller,
    pub audit: AuditContext,
}

impl ToolInvocation {
    pub fn new(
        tool_id: ToolId,
        arguments: Value,
        resources: ResourcePool,
        permission: PermissionPolicy,
        caller: ToolCaller,
    ) -> Self {
        Self {
            tool_id,
            arguments,
            target: None,
            resources,
            permission,
            caller,
            audit: AuditContext::default(),
        }
    }

    pub fn with_target(mut self, target: ResourceTarget) -> Self {
        self.target = Some(target);
        self
    }

    pub fn with_audit(mut self, audit: AuditContext) -> Self {
        self.audit = audit;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{ToolCallContext, ToolCaller};

    #[test]
    fn call_context_defaults_to_no_caller_metadata() {
        let call = ToolCallContext::default();

        assert_eq!(None, call.caller);
        assert_eq!(None, call.session_id);
        assert_eq!(None, call.client_name);
    }

    #[test]
    fn call_context_constructors_bind_agent_and_mcp_identity() {
        let agent = ToolCallContext::agent("session-1");
        assert_eq!(Some(ToolCaller::Agent), agent.caller);
        assert_eq!(Some("session-1".to_string()), agent.session_id);
        assert_eq!(None, agent.client_name);
        assert_eq!(None, agent.session_title);

        let mcp = ToolCallContext::public_mcp("Visual Studio Code");
        assert_eq!(Some(ToolCaller::Mcp), mcp.caller);
        assert_eq!(None, mcp.session_id);
        assert_eq!(Some("Visual Studio Code".to_string()), mcp.client_name);
        assert_eq!(None, mcp.session_title);
    }

    #[test]
    fn call_context_with_session_title_round_trips_and_omits_none() {
        let call =
            ToolCallContext::agent("session-1").with_session_title(Some("排查慢查询".into()));

        assert_eq!(Some("排查慢查询".to_string()), call.session_title);
        let serialized = serde_json::to_value(&call).expect("call context should serialize");
        assert_eq!("排查慢查询", serialized["session_title"]);

        let unset = ToolCallContext::agent("session-1");
        let serialized = serde_json::to_value(&unset).expect("call context should serialize");
        assert!(serialized.get("session_title").is_none());
        let parsed: ToolCallContext = serde_json::from_value(serde_json::json!({
            "caller": "agent",
            "session_id": "session-1"
        }))
        .expect("legacy context without session_title should deserialize");
        assert_eq!(None, parsed.session_title);
    }
}
