//! `Connections.openConnection` / `openConnectionEditor` 的纯数据契约。
//!
//! 本模块不接触 GPUI、连接仓库或 secret store。调用方负责鉴权与解析 secretRef；
//! 这里只保证参数互斥、草稿不持久化，以及错误和公开结果不回显敏感值。

use one_core::storage::StoredConnection;
use serde_json::{Value, json};

pub const CONNECTION_KINDS: &[&str] = &[
    "database",
    "ssh_sftp",
    "ftp",
    "redis",
    "mongodb",
    "serial",
    "telnet",
    "port_forwarding",
    "rdp",
    "vnc",
    "extension",
];

mod extension;
mod request;

use extension::move_extension_secrets;

pub use request::{
    ConnectionEditorMode, ConnectionOpenMode, ConnectionOpenSource, ConnectionTarget,
    OpenConnectionEditorRequest, OpenConnectionRequest, parse_connection_editor_request,
    parse_connection_open_request,
};

fn invalid(message: impl Into<String>) -> String {
    format!("INVALID_ARGUMENT: {}", message.into())
}

/// 构造只存在于内存的连接。`id` 保持为空且禁用同步；只有编辑器在用户明确保存后
/// 才会由现有表单进入仓库。
pub fn build_connection_draft(
    draft: &Value,
    workspace_id: Option<i64>,
    extension_secret_fields: &[String],
) -> Result<StoredConnection, String> {
    reject_global_credential_references(draft)?;
    let mut input = draft.clone();
    move_extension_secrets(&mut input, extension_secret_fields)?;
    let kind = input
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("connection.kind must be a string"))?;
    if !CONNECTION_KINDS.contains(&kind) {
        return Err(invalid(format!("unknown connection kind: {kind}")));
    }
    let object = input
        .as_object_mut()
        .ok_or_else(|| invalid("connection draft must be an object"))?;
    if let Some(workspace_id) = workspace_id {
        object.insert("workspace_id".into(), json!(workspace_id));
    }
    if object.get("database_type").is_none()
        && let Some(database_type) = object
            .get("values")
            .and_then(|values| values.get("database_type"))
            .cloned()
    {
        object.insert("database_type".into(), database_type);
    }
    let validation = super::validation::validate(input.clone());
    if !validation["can_apply"].as_bool().unwrap_or(false) {
        return Err(invalid(
            json!({
                "missingRequired": validation["missing_required"],
                "invalidFields": validation["invalid_fields"],
            })
            .to_string(),
        ));
    }
    let mut connection = super::build::build_connection(&input).map_err(|error| match error {
        tool_runtime::ToolError::Failed { message } => invalid(message),
        other => invalid(other.to_string()),
    })?;
    connection.id = None;
    connection.credential_revision = None;
    connection.cloud_id = None;
    connection.last_synced_at = None;
    connection.last_used_at = None;
    connection.created_at = None;
    connection.updated_at = None;
    connection.sync_enabled = false;
    Ok(connection)
}

fn reject_global_credential_references(value: &Value) -> Result<(), String> {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if key == "credential_reference" {
                    return Err(invalid(
                        "credential_reference is not allowed in an ephemeral connection draft",
                    ));
                }
                reject_global_credential_references(child)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                reject_global_credential_references(child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// 只返回公开元数据。不要在这里添加 params、values、secretRef 或凭据解析结果。
pub fn public_connection_json(connection: &StoredConnection, accepted: bool) -> Value {
    json!({
        "accepted": accepted,
        "connection": {
            "id": connection.id.map(|id| id.to_string()),
            "name": connection.name,
            "kind": public_connection_kind(connection),
        }
    })
}

pub fn public_connection_kind(connection: &StoredConnection) -> &'static str {
    super::build::mcp_kind(connection.connection_type)
}

/// 递归解析 `{ "secretRef": "secret://…" }`。敏感字段白名单来自当前 kind 的
/// schema；扩展连接的额外字段由已注册 contribution 的表单声明提供。
pub fn resolve_draft_secret_refs(
    draft: &Value,
    extension_secret_fields: &[String],
    mut resolve: impl FnMut(&str) -> Result<String, String>,
) -> Result<Value, String> {
    let mut resolved = draft.clone();
    let kind = resolved
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("connection.kind must be a string"))?
        .to_string();
    let values = resolved
        .get_mut("values")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("connection.values must be an object"))?;
    for (key, value) in values {
        let path = key.clone();
        resolve_value(value, &path, &kind, extension_secret_fields, &mut resolve)?;
    }
    Ok(resolved)
}

fn resolve_value(
    value: &mut Value,
    path: &str,
    kind: &str,
    extension_secret_fields: &[String],
    resolve: &mut impl FnMut(&str) -> Result<String, String>,
) -> Result<(), String> {
    if let Some(object) = value.as_object()
        && object.contains_key("secretRef")
    {
        if object.len() != 1 || !object["secretRef"].is_string() {
            return Err(invalid(
                "secretRef must be the only string field in its object",
            ));
        }
        if !is_secret_path(kind, path, extension_secret_fields) {
            return Err("SECRET_FIELD_DENIED: secretRef is not declared for this field".into());
        }
        let secret =
            resolve(object["secretRef"].as_str().unwrap_or_default()).map_err(|error| {
                if error.starts_with("PERMISSION_DENIED") || error == "INVALID_SECRET_REF" {
                    error
                } else {
                    "SECRET_RESOLUTION_FAILED: the referenced secret could not be resolved"
                        .to_string()
                }
            })?;
        *value = Value::String(secret);
        return Ok(());
    }
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let child_path = format!("{path}.{key}");
                resolve_value(child, &child_path, kind, extension_secret_fields, resolve)?;
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter_mut().enumerate() {
                let child_path = format!("{path}.{index}");
                resolve_value(child, &child_path, kind, extension_secret_fields, resolve)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_secret_path(kind: &str, path: &str, extension_secret_fields: &[String]) -> bool {
    match kind {
        "database" | "ftp" | "mongodb" => path == "password",
        "rdp" | "vnc" => path == "password",
        "redis" => path == "password",
        "ssh_sftp" => is_ssh_secret_path(path),
        "extension" => ["config", "secrets"].iter().any(|prefix| {
            path.strip_prefix(&format!("{prefix}."))
                .is_some_and(|path| extension_secret_fields.iter().any(|field| field == path))
        }),
        _ => false,
    }
}

fn is_ssh_secret_path(path: &str) -> bool {
    if matches!(
        path,
        "password"
            | "jump_server.password"
            | "disabled_jump_server.password"
            | "proxy.password"
            | "sftp_account.password"
            | "remote_file.ftp.password"
            | "otp.secret"
    ) {
        return true;
    }
    let auth_secret = matches!(
        path.rsplit('.').next(),
        Some("password" | "passphrase" | "private_key")
    );
    auth_secret
        && [
            "auth_method",
            "jump_server.auth_method",
            "disabled_jump_server.auth_method",
        ]
        .iter()
        .any(|prefix| path.starts_with(&format!("{prefix}.")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_public_kind_names_are_unique() {
        let mut kinds = CONNECTION_KINDS.to_vec();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(CONNECTION_KINDS.len(), kinds.len());
    }
}
