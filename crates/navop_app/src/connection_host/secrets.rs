use std::sync::Arc;

use app_kit::ConnectionHostCaller;
use gpui::App;
use navop_runtime::connections::{build_connection_draft, resolve_draft_secret_refs};
use one_core::storage::{ConnectionRepository, StoredConnection};
use serde_json::Value;

pub(super) fn build_draft(
    draft: Value,
    workspace_id: Option<i64>,
    caller: &ConnectionHostCaller,
    cx: &App,
) -> Result<StoredConnection, String> {
    let extension_secrets = extension_secret_fields(&draft, cx)?;
    let repository = super::repository(cx);
    let resolved = resolve_draft_secret_refs(&draft, &extension_secrets, |reference| {
        resolve_secret(reference, caller, repository.as_ref())
    })?;
    build_connection_draft(&resolved, workspace_id, &extension_secrets)
}

fn resolve_secret(
    reference: &str,
    caller: &ConnectionHostCaller,
    repository: Option<&Arc<ConnectionRepository>>,
) -> Result<String, String> {
    if !caller.has_permission("secrets:read:self.*") {
        return Err("PERMISSION_DENIED: secrets:read:self.* is required for secretRef".into());
    }
    let payload = reference
        .strip_prefix("secret://")
        .ok_or_else(|| "INVALID_SECRET_REF".to_string())?;
    let (namespace, key) = payload
        .split_once('/')
        .ok_or_else(|| "INVALID_SECRET_REF".to_string())?;
    // `self` 由宿主绑定到可信调用方，页面不能自报 namespace 读取其他扩展。
    if namespace != "self" || key.is_empty() || key.contains('/') {
        return Err("PERMISSION_DENIED: secretRef must use the caller's self namespace".into());
    }
    let repository = repository.ok_or_else(|| "SECRET_UNAVAILABLE".to_string())?;
    let bytes = repository
        .resolve_extension_secret(&caller.extension_id, key)
        .map_err(|_| "SECRET_RESOLUTION_FAILED".to_string())?;
    String::from_utf8(bytes).map_err(|_| "SECRET_RESOLUTION_FAILED".to_string())
}

fn extension_secret_fields(draft: &Value, cx: &App) -> Result<Vec<String>, String> {
    if draft.get("kind").and_then(Value::as_str) != Some("extension") {
        return Ok(Vec::new());
    }
    let values = draft
        .get("values")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            "INVALID_ARGUMENT: extension connection values must be an object".to_string()
        })?;
    let extension_id = values
        .get("extensionId")
        .and_then(Value::as_str)
        .ok_or_else(|| "INVALID_ARGUMENT: extensionId is required".to_string())?;
    let contribution_id = values
        .get("contributionId")
        .and_then(Value::as_str)
        .ok_or_else(|| "INVALID_ARGUMENT: contributionId is required".to_string())?;
    let contribution = cx
        .try_global::<extension_runtime::GlobalExtensionRuntimeCatalog>()
        .and_then(|catalog| catalog.get())
        .and_then(|catalog| {
            catalog
                .resource_connection(extension_id, contribution_id)
                .cloned()
        })
        .ok_or_else(|| {
            "KIND_UNAVAILABLE: extension connection contribution is not registered".to_string()
        })?;
    Ok(contribution
        .form
        .tabs
        .iter()
        .flat_map(|tab| tab.fields.iter())
        .flat_map(|field| {
            let mut paths = Vec::new();
            if field.secret {
                paths.push(field.id.clone());
            }
            if field.field_type
                == extension_runtime::extension::manifest::ResourceConnectionFieldType::Auth
            {
                paths.push(format!("{}.password", field.id));
            }
            paths
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller(permissions: &[&str]) -> ConnectionHostCaller {
        ConnectionHostCaller {
            extension_id: "com.example.caller".into(),
            permissions: permissions.iter().map(|value| (*value).into()).collect(),
        }
    }

    #[test]
    fn secret_ref_requires_self_scope_and_permission() {
        let denied = resolve_secret(
            "secret://self/42:password",
            &caller(&["connections:open"]),
            None,
        )
        .unwrap_err();
        assert!(denied.starts_with("PERMISSION_DENIED"), "{denied}");
        let cross_extension = resolve_secret(
            "secret://other/42:password",
            &caller(&["secrets:read:self.*"]),
            None,
        )
        .unwrap_err();
        assert!(
            cross_extension.starts_with("PERMISSION_DENIED"),
            "{cross_extension}"
        );
        assert!(!cross_extension.contains("password"));
    }

    #[test]
    fn malformed_secret_references_do_not_echo_the_payload() {
        let error = resolve_secret(
            "secret://self/not-a-valid-reference/with/slash",
            &caller(&["secrets:read:self.*"]),
            None,
        )
        .unwrap_err();
        assert!(error.starts_with("PERMISSION_DENIED") || error == "INVALID_SECRET_REF");
        assert!(!error.contains("not-a-valid-reference"));
    }
}
