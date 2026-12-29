use serde_json::Value;

use super::invalid;

#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionTarget {
    Saved(String),
    Draft(Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionOpenMode {
    Activate,
    Background,
}

impl ConnectionOpenMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Activate => "activate",
            Self::Background => "background",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionOpenSource {
    Mcp,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionEditorMode {
    New,
    Edit,
    Duplicate,
}

impl ConnectionEditorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Edit => "edit",
            Self::Duplicate => "duplicate",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenConnectionRequest {
    pub target: ConnectionTarget,
    pub mode: ConnectionOpenMode,
    pub source: ConnectionOpenSource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenConnectionEditorRequest {
    pub target: ConnectionTarget,
    pub mode: ConnectionEditorMode,
    pub workspace_id: Option<i64>,
}

pub fn parse_connection_open_request(input: &Value) -> Result<OpenConnectionRequest, String> {
    let target = parse_target(input)?;
    let mode = match optional_string(input, "mode")?.as_deref() {
        None | Some("activate") => ConnectionOpenMode::Activate,
        Some("background") => ConnectionOpenMode::Background,
        Some(_) => return Err(invalid("mode must be `activate` or `background`")),
    };
    let source = match optional_string(input, "source")?.as_deref() {
        None | Some("mcp") => ConnectionOpenSource::Mcp,
        Some("manual") => ConnectionOpenSource::Manual,
        Some(_) => return Err(invalid("source must be `mcp` or `manual`")),
    };
    Ok(OpenConnectionRequest {
        target,
        mode,
        source,
    })
}

pub fn parse_connection_editor_request(
    input: &Value,
) -> Result<OpenConnectionEditorRequest, String> {
    let target = parse_target(input)?;
    let mode = match optional_string(input, "editorMode")?.as_deref() {
        None if matches!(&target, ConnectionTarget::Saved(_)) => ConnectionEditorMode::Edit,
        None | Some("new") => ConnectionEditorMode::New,
        Some("edit") => ConnectionEditorMode::Edit,
        Some("duplicate") => ConnectionEditorMode::Duplicate,
        Some(_) => return Err(invalid("editorMode must be `new`, `edit` or `duplicate`")),
    };
    match (&target, mode) {
        (ConnectionTarget::Draft(_), ConnectionEditorMode::New)
        | (
            ConnectionTarget::Saved(_),
            ConnectionEditorMode::Edit | ConnectionEditorMode::Duplicate,
        ) => {}
        (ConnectionTarget::Draft(_), _) => {
            return Err(invalid("a draft connection only supports editorMode=new"));
        }
        (ConnectionTarget::Saved(_), ConnectionEditorMode::New) => {
            return Err(invalid("connectionId does not support editorMode=new"));
        }
    }
    let workspace_id = match input.get("workspaceId") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_i64()
                .ok_or_else(|| invalid("workspaceId must be an integer"))?,
        ),
    };
    Ok(OpenConnectionEditorRequest {
        target,
        mode,
        workspace_id,
    })
}

fn parse_target(input: &Value) -> Result<ConnectionTarget, String> {
    if !input.is_object() {
        return Err(invalid("request must be an object"));
    }
    let id = input.get("connectionId").filter(|value| !value.is_null());
    let draft = input.get("connection").filter(|value| !value.is_null());
    match (id, draft) {
        (Some(_), Some(_)) | (None, None) => Err(invalid(
            "exactly one of connectionId and connection must be provided",
        )),
        (Some(id), None) => parse_saved_id(id).map(ConnectionTarget::Saved),
        (None, Some(draft)) => parse_draft(draft).map(ConnectionTarget::Draft),
    }
}

fn parse_saved_id(id: &Value) -> Result<String, String> {
    match id {
        Value::String(id) if !id.trim().is_empty() => Ok(id.clone()),
        Value::Number(id) => Ok(id.to_string()),
        _ => Err(invalid("connectionId must be a non-empty string")),
    }
}

fn parse_draft(draft: &Value) -> Result<Value, String> {
    if !draft.is_object() || !draft.get("values").is_some_and(Value::is_object) {
        return Err(invalid(
            "connection must contain kind and an object values field",
        ));
    }
    if !draft.get("kind").is_some_and(Value::is_string) {
        return Err(invalid("connection.kind must be a string"));
    }
    Ok(draft.clone())
}

fn optional_string(input: &Value, field: &str) -> Result<Option<String>, String> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid(format!("{field} must be a string"))),
    }
}
