use serde_json::{Value, json};

use super::invalid;

/// 声明为 secret 的扩展字段无论从公开 `config` 输入还是直接 `secrets` 输入，
/// 最终都只能进入 `ExtensionConnectionParams.secrets`。
pub(super) fn move_extension_secrets(input: &mut Value, fields: &[String]) -> Result<(), String> {
    if input.get("kind").and_then(Value::as_str) != Some("extension") {
        return Ok(());
    }
    let Some(values) = input.get_mut("values").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let Some(config) = values.get_mut("config").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut resolved = Vec::new();
    for field in fields {
        if let Some(value) = take_nested_value(config, field) {
            resolved.push((field.clone(), value));
        }
    }
    if resolved.is_empty() {
        return Ok(());
    }
    let secrets = values
        .entry("secrets")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("extension values.secrets must be an object"))?;
    for (field, value) in resolved {
        if secrets.contains_key(&field) {
            return Err(invalid(
                "a secret cannot be provided in both config and secrets",
            ));
        }
        secrets.insert(field, value);
    }
    Ok(())
}

fn take_nested_value(object: &mut serde_json::Map<String, Value>, path: &str) -> Option<Value> {
    if let Some((head, tail)) = path.split_once('.') {
        return take_nested_value(object.get_mut(head)?.as_object_mut()?, tail);
    }
    object.remove(path)
}
