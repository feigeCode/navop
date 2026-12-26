use super::super::{build_connection_draft, public_connection_json, resolve_draft_secret_refs};
use one_core::storage::{BastionUserFormat, ConnectionType, JumpMode, SshAuthMethod};
use serde_json::{Value, json};

fn draft(kind: &str, values: Value) -> Value {
    json!({ "kind": kind, "values": values })
}

#[test]
fn every_public_kind_has_a_runtime_schema() {
    let registry = super::connection_tool_registry(super::repo());
    for kind in super::super::CONNECTION_KINDS {
        let result = futures::executor::block_on(registry.call(
            "connections.get_schema",
            json!({"kind": kind}),
            tool_runtime::ToolContext::for_adapter(tool_runtime::ToolAdapter::Mcp),
        ))
        .unwrap_or_else(|error| panic!("schema for {kind} failed: {error}"));
        assert_eq!(json!(kind), result.structured_content["kind"]);
        assert!(result.structured_content["fields"].is_array(), "{kind}");
    }
}

#[test]
fn ssh_schema_declares_nested_jump_server_secret_fields() {
    let registry = super::connection_tool_registry(super::repo());
    let result = futures::executor::block_on(registry.call(
        "connections.get_schema",
        json!({"kind":"ssh_sftp"}),
        tool_runtime::ToolContext::for_adapter(tool_runtime::ToolAdapter::Mcp),
    ))
    .unwrap();
    let fields = result.structured_content["fields"].as_array().unwrap();
    let jump = fields
        .iter()
        .find(|field| field["name"] == "jump_server")
        .unwrap();
    assert_eq!(json!(true), jump["properties"]["password"]["secret"]);
    assert_eq!(
        json!(true),
        jump["properties"]["auth_method"]["properties"]["PrivateKeyContent"]["properties"]["private_key"]
            ["secret"]
    );
}

#[test]
fn builds_every_builtin_draft_kind_without_persistence_metadata() {
    let cases = [
        (
            "database",
            json!({"name":"db","host":"localhost","username":"root"}),
            ConnectionType::Database,
        ),
        (
            "ssh_sftp",
            json!({"name":"ssh","host":"localhost","username":"root"}),
            ConnectionType::SshSftp,
        ),
        (
            "ftp",
            json!({"name":"ftp","host":"localhost"}),
            ConnectionType::Ftp,
        ),
        (
            "redis",
            json!({"name":"redis","host":"localhost"}),
            ConnectionType::Redis,
        ),
        (
            "mongodb",
            json!({"name":"mongo","host":"localhost"}),
            ConnectionType::MongoDB,
        ),
        (
            "serial",
            json!({"name":"serial","port_name":"/dev/ttyUSB0"}),
            ConnectionType::Serial,
        ),
        (
            "telnet",
            json!({"name":"telnet","host":"localhost"}),
            ConnectionType::Telnet,
        ),
        (
            "port_forwarding",
            json!({"name":"forward","ssh_connection_id":1,"bind_port":8080,"target_host":"localhost","target_port":80}),
            ConnectionType::PortForwarding,
        ),
        (
            "rdp",
            json!({"name":"rdp","host":"localhost"}),
            ConnectionType::Rdp,
        ),
        (
            "vnc",
            json!({"name":"vnc","host":"localhost"}),
            ConnectionType::Vnc,
        ),
    ];
    for (kind, values, expected_type) in cases {
        let connection = build_connection_draft(&draft(kind, values), Some(7), &[]).unwrap();
        assert_eq!(expected_type, connection.connection_type, "{kind}");
        assert_eq!(None, connection.id, "{kind}");
        assert_eq!(Some(7), connection.workspace_id, "{kind}");
        assert!(!connection.sync_enabled, "{kind} draft must not sync");
    }
}

#[test]
fn builds_extension_draft_without_adding_an_mqtt_protocol() {
    let connection = build_connection_draft(
        &draft(
            "extension",
            json!({
                "name": "Search",
                "extensionId": "com.example.search",
                "contributionId": "search",
                "config": {"endpoint":"https://search.example.com"}
            }),
        ),
        None,
        &[],
    )
    .unwrap();
    let params = connection.to_extension_params().unwrap();
    assert_eq!("com.example.search", params.extension_id);
    assert_eq!("search", params.contribution_id);
    assert_eq!(
        Some(&json!("https://search.example.com")),
        params.config.get("endpoint")
    );

    let error = build_connection_draft(&draft("mqtt", json!({"name":"old"})), None, &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown connection kind"), "{error}");
}

#[test]
fn ssh_draft_preserves_jump_server_and_authentication_fields() {
    let connection = build_connection_draft(
        &draft(
            "ssh_sftp",
            json!({
                "name": "JumpServer / web-01",
                "host": "10.0.0.10",
                "port": 22,
                "username": "root",
                "jump_server": {
                    "host": "jms.example.com",
                    "port": 2222,
                    "username": "alice",
                    "password": "jump-password",
                    "mode": "BastionDirect",
                    "bastion": {
                        "asset": "asset-uuid",
                        "account": "root",
                        "user_format": "JumpServer"
                    }
                }
            }),
        ),
        None,
        &[],
    )
    .unwrap();
    let params = connection.to_ssh_params().unwrap();
    let jump = params
        .jump_server
        .expect("jump server must survive draft build");
    assert_eq!(JumpMode::BastionDirect, jump.mode);
    assert!(matches!(jump.auth_method, SshAuthMethod::Password { .. }));
    let bastion = jump.bastion.expect("bastion target");
    assert_eq!("asset-uuid", bastion.asset);
    assert_eq!(BastionUserFormat::JumpServer, bastion.user_format);
}

#[test]
fn secret_refs_resolve_only_on_declared_secret_paths() {
    let input = draft(
        "ssh_sftp",
        json!({
            "name": "ssh",
            "host": "localhost",
            "username": "root",
            "password": {"secretRef":"secret://self/42:password"},
            "jump_server": {
                "host":"jump", "username":"alice",
                "password": {"secretRef":"secret://self/42:jump_password"}
            }
        }),
    );
    let resolved =
        resolve_draft_secret_refs(&input, &[], |reference| Ok(format!("resolved:{reference}")))
            .unwrap();
    assert_eq!(
        "resolved:secret://self/42:password",
        resolved["values"]["password"]
    );
    assert_eq!(
        "resolved:secret://self/42:jump_password",
        resolved["values"]["jump_server"]["password"]
    );

    let forbidden = draft(
        "ssh_sftp",
        json!({
            "name": "ssh", "host": {"secretRef":"secret://self/42:password"}, "username":"root"
        }),
    );
    let error = resolve_draft_secret_refs(&forbidden, &[], |_| unreachable!()).unwrap_err();
    assert!(error.contains("SECRET_FIELD_DENIED"), "{error}");
    assert!(!error.contains("secret://"), "{error}");
}

#[test]
fn drafts_reject_arbitrary_global_credential_references() {
    let input = draft(
        "ssh_sftp",
        json!({
            "name":"ssh", "host":"localhost", "username":"root",
            "credential_reference":{"id":42}
        }),
    );
    let error = build_connection_draft(&input, None, &[]).unwrap_err();
    assert!(error.contains("credential_reference"), "{error}");
    assert!(!error.contains("42"), "{error}");
}

#[test]
fn secret_resolution_errors_and_public_results_do_not_echo_credentials() {
    let input = draft(
        "ftp",
        json!({
            "name":"ftp", "host":"localhost", "password":{"secretRef":"secret://self/42:password"}
        }),
    );
    let error = resolve_draft_secret_refs(&input, &[], |_| {
        Err("decryption failed for plaintext-token".into())
    })
    .unwrap_err();
    assert!(!error.contains("plaintext-token"), "{error}");
    assert!(error.contains("SECRET_RESOLUTION_FAILED"), "{error}");

    let connection = build_connection_draft(
        &draft(
            "ftp",
            json!({"name":"ftp","host":"localhost","password":"do-not-echo"}),
        ),
        None,
        &[],
    )
    .unwrap();
    let result = public_connection_json(&connection, true);
    assert_eq!(json!(true), result["accepted"]);
    assert_eq!("ftp", result["connection"]["kind"]);
    assert!(!result.to_string().contains("do-not-echo"));
    assert!(result["connection"].get("values").is_none());
}
