use super::super::{build_connection_draft, public_connection_json, resolve_draft_secret_refs};
use serde_json::{Value, json};

fn draft(kind: &str, values: Value) -> Value {
    json!({ "kind": kind, "values": values })
}

#[test]
fn extension_secret_refs_move_out_of_public_config_into_secret_storage() {
    let fields = vec!["api_key".into(), "auth.password".into()];
    let input = draft(
        "extension",
        json!({
            "name":"Search", "extensionId":"com.example.search", "contributionId":"search",
            "config": {
                "endpoint":"https://search.example.com",
                "api_key":{"secretRef":"secret://self/42:api_key"},
                "auth": {"username":"alice", "password":{"secretRef":"secret://self/42:password"}}
            }
        }),
    );
    let resolved =
        resolve_draft_secret_refs(&input, &fields, |_| Ok("resolved-secret".into())).unwrap();
    let connection = build_connection_draft(&resolved, None, &fields).unwrap();
    let params = connection.to_extension_params().unwrap();
    assert!(!params.config.contains_key("api_key"));
    assert!(params.config["auth"].get("password").is_none());
    assert_eq!("alice", params.config["auth"]["username"]);
    assert_eq!(
        Some(&"resolved-secret".into()),
        params.secrets.get("api_key")
    );
    assert_eq!(
        Some(&"resolved-secret".into()),
        params.secrets.get("auth.password")
    );
    assert!(
        !serde_json::to_string(&params.config)
            .unwrap()
            .contains("resolved-secret")
    );
    assert!(
        !public_connection_json(&connection, true)
            .to_string()
            .contains("resolved-secret")
    );

    let input = draft(
        "extension",
        json!({
            "name":"Search", "extensionId":"com.example.search", "contributionId":"search",
            "secrets": {"api_key":{"secretRef":"secret://self/42:api_key"}}
        }),
    );
    let resolved =
        resolve_draft_secret_refs(&input, &fields, |_| Ok("resolved-from-secrets".into())).unwrap();
    let connection = build_connection_draft(&resolved, None, &fields).unwrap();
    let params = connection.to_extension_params().unwrap();
    assert_eq!(
        Some(&"resolved-from-secrets".into()),
        params.secrets.get("api_key")
    );

    let nested = draft(
        "extension",
        json!({
            "name":"Search", "extensionId":"com.example.search", "contributionId":"search",
            "secrets": {"auth":{"password":{"secretRef":"secret://self/42:password"}}}
        }),
    );
    let resolved =
        resolve_draft_secret_refs(&nested, &fields, |_| Ok("nested-secret".into())).unwrap();
    let error = build_connection_draft(&resolved, None, &fields).unwrap_err();
    assert!(error.contains("secrets.auth"), "{error}");
    assert!(!error.contains("nested-secret"), "{error}");
}
