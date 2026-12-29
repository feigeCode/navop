use super::super::{
    ConnectionEditorMode, ConnectionOpenMode, ConnectionOpenSource, ConnectionTarget,
    parse_connection_editor_request, parse_connection_open_request,
};
use serde_json::{Value, json};

fn draft(kind: &str, values: Value) -> Value {
    json!({ "kind": kind, "values": values })
}

#[test]
fn open_request_requires_exactly_one_connection_source() {
    for input in [
        json!({}),
        json!({ "connectionId": "42", "connection": draft("redis", json!({
            "name": "cache", "host": "localhost"
        })) }),
    ] {
        let error = parse_connection_open_request(&input).unwrap_err();
        assert!(error.starts_with("INVALID_ARGUMENT"), "{error}");
    }

    let parsed = parse_connection_open_request(&json!({
        "connectionId": "42",
        "mode": "background"
    }))
    .unwrap();
    assert_eq!(ConnectionTarget::Saved("42".into()), parsed.target);
    assert_eq!(ConnectionOpenMode::Background, parsed.mode);
    assert_eq!(ConnectionOpenSource::Mcp, parsed.source);
}

#[test]
fn open_request_controls_and_validates_tab_source() {
    let manual = parse_connection_open_request(&json!({
        "connectionId": "42",
        "source": "manual"
    }))
    .unwrap();
    assert_eq!(ConnectionOpenSource::Manual, manual.source);

    let mcp = parse_connection_open_request(&json!({
        "connectionId": "42",
        "source": "mcp"
    }))
    .unwrap();
    assert_eq!(ConnectionOpenSource::Mcp, mcp.source);

    for source in [json!("agent"), json!(true)] {
        let error = parse_connection_open_request(&json!({
            "connectionId": "42",
            "source": source
        }))
        .unwrap_err();
        assert!(error.starts_with("INVALID_ARGUMENT"), "{error}");
    }
}

#[test]
fn editor_request_separates_new_edit_and_duplicate() {
    let new = parse_connection_editor_request(&json!({
        "connection": draft("ftp", json!({
            "name": "files", "host": "localhost"
        })),
        "workspaceId": 7
    }))
    .unwrap();
    assert_eq!(ConnectionEditorMode::New, new.mode);
    assert_eq!(Some(7), new.workspace_id);

    let edit = parse_connection_editor_request(&json!({ "connectionId": "42" })).unwrap();
    assert_eq!(ConnectionEditorMode::Edit, edit.mode);

    let duplicate = parse_connection_editor_request(&json!({
        "connectionId": "42", "editorMode": "duplicate"
    }))
    .unwrap();
    assert_eq!(ConnectionEditorMode::Duplicate, duplicate.mode);

    for input in [
        json!({ "connectionId": "42", "editorMode": "new" }),
        json!({
            "connection": draft("ftp", json!({ "name": "files", "host": "localhost" })),
            "editorMode": "duplicate"
        }),
    ] {
        assert!(parse_connection_editor_request(&input).is_err());
    }
}
