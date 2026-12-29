use anyhow::{Result, anyhow};
use extension_runtime::RegisteredResourceConnectionContribution;
use extension_runtime::extension::manifest::ResourceConnectionFieldType;
use one_core::storage::{CredentialReference, StoredConnection};
use serde_json::{Map, Value};

pub(super) fn add_refs(
    config: &mut Value,
    connection: &StoredConnection,
    contribution: &RegisteredResourceConnectionContribution,
) -> Result<()> {
    let additional = shared_refs(connection, contribution)?;
    let config = config
        .as_object_mut()
        .ok_or_else(|| anyhow!("extension launch config must be an object"))?;
    let refs = config
        .entry("credential_refs")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| anyhow!("extension credential_refs must be an object"))?;
    refs.extend(additional);
    Ok(())
}

fn shared_refs(
    connection: &StoredConnection,
    contribution: &RegisteredResourceConnectionContribution,
) -> Result<Map<String, Value>> {
    let connection_id = connection
        .id
        .ok_or_else(|| anyhow!("extension connection must be saved before opening"))?;
    let params = connection.to_extension_params()?;
    let mut refs = Map::new();
    for field in contribution
        .form
        .tabs
        .iter()
        .flat_map(|tab| &tab.fields)
        .filter(|field| field.field_type == ResourceConnectionFieldType::Auth)
    {
        let Some(auth) = params.config.get(&field.id).and_then(Value::as_object) else {
            continue;
        };
        let password_selected = match auth.get("credential_reference") {
            Some(reference) => {
                serde_json::from_value::<CredentialReference>(reference.clone())?.password
            }
            // 首页可能已将共享引用解析成运行时 username/password，仍需下发同一连接的 opaque ref。
            None => auth
                .get("password")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty()),
        };
        if password_selected {
            let field_id = format!("{}.password", field.id);
            refs.insert(
                field_id.clone(),
                Value::String(format!("secret://self/{connection_id}:{field_id}")),
            );
        }
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use extension_runtime::extension::manifest::{
        ResourceConnectionFieldType, ResourceConnectionForm,
    };
    use one_core::storage::{CredentialReference, ExtensionConnectionParams};
    use serde_json::json;

    use super::*;

    #[test]
    fn shared_auth_adds_connection_scoped_ref_without_global_credential_id() {
        let mut config = json!({
            "auth": {"username": "vault-user", "password": "vault-password"},
            "credential_refs": {"local": "secret://self/42:local"}
        });
        let connection = shared_connection(true);

        add_refs(&mut config, &connection, &contribution()).unwrap();

        assert_eq!(
            Some("secret://self/42:auth.password"),
            config["credential_refs"]["auth.password"].as_str()
        );
        assert_eq!(
            Some("secret://self/42:local"),
            config["credential_refs"]["local"].as_str()
        );
        assert!(config["credential_refs"].get("other.password").is_none());
        assert!(!config["credential_refs"].to_string().contains("99"));
    }

    #[test]
    fn pre_resolved_shared_auth_still_emits_connection_scoped_ref() {
        let params = ExtensionConnectionParams::new(
            "com.example.jumpserver",
            "jumpserver",
            serde_json::Map::from_iter([
                (
                    "auth".into(),
                    json!({"username": "vault-user", "password": "vault-password"}),
                ),
                ("other".into(), json!({"password": "not-an-auth-secret"})),
            ]),
            BTreeMap::new(),
        )
        .unwrap();
        let mut connection = StoredConnection::new_extension("JumpServer".into(), params, None);
        connection.id = Some(42);
        let mut config = json!({"credential_refs": {}});

        add_refs(&mut config, &connection, &contribution()).unwrap();

        assert_eq!(
            Some("secret://self/42:auth.password"),
            config["credential_refs"]["auth.password"].as_str()
        );
        assert!(config["credential_refs"].get("other.password").is_none());
    }

    #[test]
    fn username_only_reference_does_not_emit_password_ref() {
        let mut config = json!({"credential_refs": {}});
        let connection = shared_connection(false);

        add_refs(&mut config, &connection, &contribution()).unwrap();

        assert!(config["credential_refs"].get("auth.password").is_none());
    }

    fn shared_connection(password: bool) -> StoredConnection {
        let reference = |credential_id| CredentialReference {
            credential_id,
            username: true,
            password,
            ..Default::default()
        };
        let params = ExtensionConnectionParams::new(
            "com.example.jumpserver",
            "jumpserver",
            serde_json::Map::from_iter([
                (
                    "auth".into(),
                    json!({"credential_reference": reference(99)}),
                ),
                (
                    "other".into(),
                    json!({"credential_reference": reference(100)}),
                ),
            ]),
            BTreeMap::new(),
        )
        .unwrap();
        let mut connection = StoredConnection::new_extension("JumpServer".into(), params, None);
        connection.id = Some(42);
        connection
    }

    fn contribution() -> RegisteredResourceConnectionContribution {
        let form: ResourceConnectionForm = serde_json::from_value(json!({
            "tabs": [{
                "id": "general",
                "label": "General",
                "fields": [
                    {"id": "auth", "label": "Auth", "fieldType": "Auth"},
                    {"id": "other", "label": "Other", "fieldType": "Text"}
                ]
            }]
        }))
        .unwrap();
        assert_eq!(
            ResourceConnectionFieldType::Auth,
            form.tabs[0].fields[0].field_type
        );
        RegisteredResourceConnectionContribution {
            extension_id: "com.example.jumpserver".into(),
            extension_root: "/tmp/com.example.jumpserver".into(),
            id: "jumpserver".into(),
            label: "JumpServer".into(),
            description: None,
            icon_path: None,
            runtime_id: "com.example.jumpserver::main".into(),
            resource_type: "jumpserver".into(),
            route: Some("assets".into()),
            terminal: None,
            form,
            summary: None,
        }
    }
}
