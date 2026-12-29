use std::collections::BTreeMap;

use tempfile::TempDir;

use crate::storage::traits::Repository;
use crate::storage::{
    ConnectionRepository, CredentialEntry, CredentialReference, ExtensionConnectionParams,
    StoredConnection,
};

use super::with_master_key;

fn shared_auth_fixture(password_enabled: bool) -> (TempDir, ConnectionRepository, i64) {
    shared_auth_fixture_with_local(password_enabled, None)
}

fn shared_auth_fixture_with_local(
    password_enabled: bool,
    local_password: Option<&str>,
) -> (TempDir, ConnectionRepository, i64) {
    let (temp, connection, credentials) = super::test_repository();
    let mut credential = CredentialEntry::new("JumpServer login");
    credential.username = Some("vault-user".to_string());
    credential.password = Some("vault-password".to_string());
    let credential_id = credentials
        .insert(&mut credential)
        .expect("insert credential");
    let reference = CredentialReference {
        credential_id,
        username: true,
        password: password_enabled,
        ..Default::default()
    };
    let params = ExtensionConnectionParams::new(
        "com.example.jumpserver",
        "jumpserver",
        serde_json::Map::from_iter([(
            "auth".into(),
            serde_json::json!({ "credential_reference": reference }),
        )]),
        BTreeMap::from_iter(
            local_password.map(|password| ("auth.password".to_string(), password.to_string())),
        ),
    )
    .expect("valid extension params");
    let repository = ConnectionRepository::new(connection);
    let mut stored = StoredConnection::new_extension("JumpServer".into(), params, None);
    let connection_id = repository.insert(&mut stored).expect("insert connection");
    (temp, repository, connection_id)
}

#[test]
fn extension_secret_ref_resolves_shared_auth_password() {
    with_master_key(|| {
        let (_temp, repository, connection_id) = shared_auth_fixture(true);

        let secret = repository
            .resolve_extension_secret(
                "com.example.jumpserver",
                &format!("{connection_id}:auth.password"),
            )
            .expect("shared Auth password should resolve through the connection-scoped ref");

        assert_eq!(b"vault-password", secret.as_slice());
    });
}

#[test]
fn shared_auth_reference_takes_precedence_over_stale_local_secret() {
    with_master_key(|| {
        let (_temp, repository, connection_id) =
            shared_auth_fixture_with_local(true, Some("stale-local-password"));

        let secret = repository
            .resolve_extension_secret(
                "com.example.jumpserver",
                &format!("{connection_id}:auth.password"),
            )
            .expect("shared reference should override a stale local Auth secret");

        assert_eq!(b"vault-password", secret.as_slice());
    });
}

#[test]
fn extension_secret_ref_cannot_read_unbound_or_non_password_fields() {
    with_master_key(|| {
        let (_temp, repository, connection_id) = shared_auth_fixture(true);

        for field in ["auth.username", "other.password"] {
            assert!(
                repository
                    .resolve_extension_secret(
                        "com.example.jumpserver",
                        &format!("{connection_id}:{field}"),
                    )
                    .is_err(),
                "unexpectedly resolved {field}"
            );
        }
        assert!(
            repository
                .resolve_extension_secret(
                    "com.example.other",
                    &format!("{connection_id}:auth.password"),
                )
                .is_err(),
            "another extension must not resolve the connection credential"
        );
    });
}

#[test]
fn extension_secret_ref_honors_shared_auth_password_flag() {
    with_master_key(|| {
        let (_temp, repository, connection_id) = shared_auth_fixture(false);

        assert!(
            repository
                .resolve_extension_secret(
                    "com.example.jumpserver",
                    &format!("{connection_id}:auth.password"),
                )
                .is_err(),
            "a username-only credential reference must not expose its password"
        );
    });
}
