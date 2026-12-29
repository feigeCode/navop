use std::collections::{HashMap, HashSet};

use extension_runtime::extension::manifest::ResourceConnectionFieldType;
use one_core::{
    connection_notifier::ConnectionDataEvent,
    storage::{
        ConnectionRepository, ExtensionConnectionParams, StoredConnection, traits::Repository,
    },
};

pub(super) struct ExtensionConnectionDraft {
    pub name: String,
    pub config: serde_json::Map<String, serde_json::Value>,
    pub secret_updates: HashMap<String, String>,
    pub visible_secrets: HashSet<String>,
    pub cleared_secrets: HashSet<String>,
    pub workspace_id: Option<i64>,
    pub team_id: Option<String>,
    pub owner_id: Option<String>,
    pub remark: Option<String>,
    pub sync_enabled: bool,
}

/// 回填与 secret 保底的来源：真实编辑优先，其次才是 initial 预填连接。
pub(super) fn prefill_connection<'a>(
    editing: Option<&'a StoredConnection>,
    initial: Option<&'a StoredConnection>,
) -> Option<&'a StoredConnection> {
    editing.or(initial)
}

pub(super) fn initial_form_config(
    connection: &StoredConnection,
    include_secrets: bool,
) -> serde_json::Map<String, serde_json::Value> {
    let Ok(params) = connection.to_extension_params() else {
        return serde_json::Map::new();
    };
    let mut config = params.config;
    if include_secrets {
        for (field, value) in params.secrets {
            insert_secret_for_prefill(&mut config, &field, value);
        }
    }
    config
}

fn insert_secret_for_prefill(
    config: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    value: String,
) {
    if let Some((parent, "password")) = field.rsplit_once('.') {
        let auth = config
            .entry(parent.to_string())
            .or_insert_with(|| serde_json::json!({}));
        if !auth.is_object() {
            *auth = serde_json::json!({});
        }
        auth.as_object_mut()
            .expect("auth object was initialized")
            .insert("password".into(), serde_json::Value::String(value));
    } else {
        config.insert(field.to_string(), serde_json::Value::String(value));
    }
}

pub(super) fn build_connection(
    editing: Option<&StoredConnection>,
    prefill: Option<&StoredConnection>,
    contribution: &extension_runtime::RegisteredResourceConnectionContribution,
    draft: ExtensionConnectionDraft,
) -> anyhow::Result<StoredConnection> {
    // initial 可提供需要沿用的 secret，但只复制 secret；元数据仅在真实编辑时保留。
    let mut secrets = prefill_connection(editing, prefill)
        .and_then(|connection| connection.to_extension_params().ok())
        .map(|params| params.secrets)
        .unwrap_or_default();
    let shared_auth_secrets = shared_auth_secret_ids(&draft.config, contribution);
    secrets.retain(|field, _| {
        !shared_auth_secrets.contains(field)
            && draft.visible_secrets.contains(field)
            && !draft.cleared_secrets.contains(field)
    });
    secrets.extend(
        draft
            .secret_updates
            .into_iter()
            .filter(|(field, _)| !shared_auth_secrets.contains(field)),
    );
    let params = ExtensionConnectionParams::new(
        contribution.extension_id.clone(),
        contribution.id.clone(),
        draft.config,
        secrets,
    )?;
    let mut connection = StoredConnection::new_extension(draft.name, params, draft.workspace_id);
    if let Some(editing) = editing {
        copy_metadata(editing, &mut connection);
    }
    connection.team_id = draft.team_id;
    connection.owner_id = draft.owner_id;
    connection.remark = draft.remark;
    connection.sync_enabled = draft.sync_enabled;
    Ok(connection)
}

fn shared_auth_secret_ids(
    config: &serde_json::Map<String, serde_json::Value>,
    contribution: &extension_runtime::RegisteredResourceConnectionContribution,
) -> HashSet<String> {
    contribution
        .form
        .tabs
        .iter()
        .flat_map(|tab| &tab.fields)
        .filter(|field| field.field_type == ResourceConnectionFieldType::Auth)
        .filter(|field| {
            config
                .get(&field.id)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|auth| auth.contains_key("credential_reference"))
        })
        .map(|field| format!("{}.password", field.id))
        .collect()
}

fn copy_metadata(existing: &StoredConnection, connection: &mut StoredConnection) {
    connection.id = existing.id;
    connection.credential_revision = existing.credential_revision;
    connection.remark = existing.remark.clone();
    connection.sync_enabled = existing.sync_enabled;
    connection.cloud_id = existing.cloud_id.clone();
    connection.last_synced_at = existing.last_synced_at;
    connection.sort_order = existing.sort_order;
    connection.created_at = existing.created_at;
    connection.updated_at = existing.updated_at;
    connection.team_id = existing.team_id.clone();
    connection.owner_id = existing.owner_id.clone();
}

pub(super) fn persist_connection(
    repository: &ConnectionRepository,
    connection: &mut StoredConnection,
) -> anyhow::Result<ConnectionDataEvent> {
    if connection.id.is_some() {
        repository.update(connection)?;
        Ok(ConnectionDataEvent::ConnectionUpdated {
            connection: connection.clone(),
        })
    } else {
        repository.insert(connection)?;
        Ok(ConnectionDataEvent::ConnectionCreated {
            connection: connection.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap, HashSet};

    use extension_runtime::extension::manifest::ResourceConnectionForm;
    use one_core::storage::ExtensionConnectionParams;

    use super::*;

    #[test]
    fn build_connection_preserves_only_visible_declared_secrets() {
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::new(),
            BTreeMap::from([
                ("api_key".into(), "old-key".into()),
                ("password".into(), "old-password".into()),
            ]),
        )
        .unwrap();
        let existing = StoredConnection::new_extension("Search".into(), params, None);
        let contribution = contribution();

        let connection = build_connection(
            Some(&existing),
            None,
            &contribution,
            ExtensionConnectionDraft {
                name: "Search".into(),
                config: serde_json::Map::new(),
                secret_updates: HashMap::from([("password".into(), "new-password".into())]),
                visible_secrets: HashSet::from(["password".into()]),
                cleared_secrets: HashSet::new(),
                workspace_id: Some(7),
                team_id: Some("team-1".into()),
                owner_id: Some("owner-1".into()),
                remark: Some("Production".into()),
                sync_enabled: false,
            },
        )
        .unwrap();

        let params = connection.to_extension_params().unwrap();
        assert_eq!(
            BTreeMap::from([("password".into(), "new-password".into())]),
            params.secrets
        );
        assert_eq!(Some(7), connection.workspace_id);
        assert_eq!(Some("team-1"), connection.team_id.as_deref());
        assert_eq!(Some("owner-1"), connection.owner_id.as_deref());
        assert_eq!(Some("Production"), connection.remark.as_deref());
        assert!(!connection.sync_enabled);
    }

    #[test]
    fn build_connection_removes_explicitly_cleared_secret() {
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::new(),
            BTreeMap::from([("api_key".into(), "old-key".into())]),
        )
        .unwrap();
        let existing = StoredConnection::new_extension("Search".into(), params, None);
        let connection = build_connection(
            Some(&existing),
            None,
            &contribution(),
            ExtensionConnectionDraft {
                name: "Search".into(),
                config: serde_json::Map::new(),
                secret_updates: HashMap::new(),
                visible_secrets: HashSet::from(["api_key".into()]),
                cleared_secrets: HashSet::from(["api_key".into()]),
                workspace_id: None,
                team_id: None,
                owner_id: None,
                remark: None,
                sync_enabled: true,
            },
        )
        .unwrap();

        assert!(connection.to_extension_params().unwrap().secrets.is_empty());
    }

    #[test]
    fn shared_auth_reference_removes_stale_local_password() {
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::new(),
            BTreeMap::from([("auth.password".into(), "stale-local-password".into())]),
        )
        .unwrap();
        let existing = StoredConnection::new_extension("Search".into(), params, None);
        let mut contribution = contribution();
        contribution.form = serde_json::from_value(serde_json::json!({
            "tabs": [{
                "id": "general",
                "label": "General",
                "fields": [{"id": "auth", "label": "Auth", "fieldType": "Auth"}]
            }]
        }))
        .unwrap();

        let connection = build_connection(
            Some(&existing),
            None,
            &contribution,
            ExtensionConnectionDraft {
                name: "Search".into(),
                config: serde_json::Map::from_iter([(
                    "auth".into(),
                    serde_json::json!({
                        "credential_reference": {
                            "credential_id": 42,
                            "username": true,
                            "password": true
                        }
                    }),
                )]),
                secret_updates: HashMap::from([(
                    "auth.password".into(),
                    "stale-updated-password".into(),
                )]),
                visible_secrets: HashSet::from(["auth.password".into()]),
                cleared_secrets: HashSet::new(),
                workspace_id: None,
                team_id: None,
                owner_id: None,
                remark: None,
                sync_enabled: true,
            },
        )
        .unwrap();

        assert!(connection.to_extension_params().unwrap().secrets.is_empty());
    }

    #[test]
    fn prefill_connection_prefers_editing_over_initial() {
        let editing = stored("Editing", 11, "editing-key");
        let initial = stored("Initial", 22, "initial-key");

        assert_eq!(
            Some(11),
            prefill_connection(Some(&editing), Some(&initial)).and_then(|connection| connection.id)
        );
        assert_eq!(
            Some(22),
            prefill_connection(None, Some(&initial)).and_then(|connection| connection.id)
        );
        assert!(prefill_connection(None, None).is_none());
    }

    #[test]
    fn build_connection_from_initial_inserts_new_without_copying_metadata() {
        let mut initial = stored("Template", 22, "old-key");
        initial.credential_revision = Some(4);
        initial.cloud_id = Some("cloud-22".into());
        initial.last_synced_at = Some(999);
        initial.sort_order = Some(3);
        initial.created_at = Some(100);
        initial.updated_at = Some(200);
        initial.remark = Some("old remark".into());
        initial.sync_enabled = false;
        initial.team_id = Some("old-team".into());
        initial.owner_id = Some("old-owner".into());

        let connection = build_connection(
            None,
            Some(&initial),
            &contribution(),
            ExtensionConnectionDraft {
                name: "Copy".into(),
                config: serde_json::Map::new(),
                secret_updates: HashMap::new(),
                visible_secrets: HashSet::from(["api_key".into()]),
                cleared_secrets: HashSet::new(),
                workspace_id: Some(9),
                team_id: Some("new-team".into()),
                owner_id: Some("new-owner".into()),
                remark: Some("new remark".into()),
                sync_enabled: true,
            },
        )
        .unwrap();

        assert!(connection.id.is_none(), "initial 必须保存为新建记录");
        assert!(connection.credential_revision.is_none());
        assert!(connection.cloud_id.is_none());
        assert!(connection.last_synced_at.is_none());
        assert!(connection.sort_order.is_none());
        assert!(connection.created_at.is_none());
        assert!(connection.updated_at.is_none());
        assert_eq!(Some(9), connection.workspace_id);
        assert_eq!(Some("new-team"), connection.team_id.as_deref());
        assert_eq!(Some("new-owner"), connection.owner_id.as_deref());
        assert_eq!(Some("new remark"), connection.remark.as_deref());
        assert!(connection.sync_enabled);
        assert_eq!(
            BTreeMap::from([("api_key".into(), "old-key".into())]),
            connection.to_extension_params().unwrap().secrets
        );
    }

    #[test]
    fn build_connection_prefers_editing_over_initial() {
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::new(),
            BTreeMap::from([
                ("api_key".into(), "initial-key".into()),
                ("extra".into(), "initial-only".into()),
            ]),
        )
        .unwrap();
        let initial = StoredConnection::new_extension("Initial".into(), params, None);
        let mut editing = stored("Editing", 11, "editing-key");
        editing.cloud_id = Some("cloud-11".into());
        editing.last_synced_at = Some(777);

        let connection = build_connection(
            Some(&editing),
            Some(&initial),
            &contribution(),
            ExtensionConnectionDraft {
                name: "Editing".into(),
                config: serde_json::Map::new(),
                secret_updates: HashMap::new(),
                visible_secrets: HashSet::from(["api_key".into(), "extra".into()]),
                cleared_secrets: HashSet::new(),
                workspace_id: None,
                team_id: None,
                owner_id: None,
                remark: None,
                sync_enabled: true,
            },
        )
        .unwrap();

        assert_eq!(Some(11), connection.id);
        assert_eq!(Some("cloud-11"), connection.cloud_id.as_deref());
        assert_eq!(Some(777), connection.last_synced_at);
        assert_eq!(
            BTreeMap::from([("api_key".into(), "editing-key".into())]),
            connection.to_extension_params().unwrap().secrets
        );
    }

    #[test]
    fn initial_form_config_exposes_secrets_only_to_new_prefill_controls() {
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::from_iter([("endpoint".into(), serde_json::json!("https://search"))]),
            BTreeMap::from([
                ("api_key".into(), "secret-key".into()),
                ("auth.password".into(), "secret-password".into()),
            ]),
        )
        .unwrap();
        let connection = StoredConnection::new_extension("Search".into(), params, None);

        let prefill = initial_form_config(&connection, true);
        assert_eq!("secret-key", prefill["api_key"]);
        assert_eq!("secret-password", prefill["auth"]["password"]);
        let editing = initial_form_config(&connection, false);
        assert!(!editing.contains_key("api_key"));
        assert!(!editing.contains_key("auth"));
        assert!(!serde_json::to_string(&editing).unwrap().contains("secret-"));
    }

    fn stored(name: &str, id: i64, api_key: &str) -> StoredConnection {
        let params = ExtensionConnectionParams::new(
            "com.example.search",
            "search",
            serde_json::Map::new(),
            BTreeMap::from([("api_key".into(), api_key.into())]),
        )
        .unwrap();
        let mut connection = StoredConnection::new_extension(name.into(), params, None);
        connection.id = Some(id);
        connection
    }

    fn contribution() -> extension_runtime::RegisteredResourceConnectionContribution {
        extension_runtime::RegisteredResourceConnectionContribution {
            extension_id: "com.example.search".into(),
            extension_root: "/tmp/com.example.search".into(),
            id: "search".into(),
            label: "Search".into(),
            description: None,
            icon_path: None,
            runtime_id: "com.example.search::main".into(),
            resource_type: "search".into(),
            route: None,
            terminal: None,
            form: ResourceConnectionForm::default(),
            summary: None,
        }
    }
}
