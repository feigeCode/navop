use bson::{Bson, Document};
use mongodb_runtime::MongoFindOptions as FindOptions;
use serde_json::Value;
use tool_runtime::ToolError;

pub(super) fn optional_string(input: &Value, name: &str) -> Result<Option<String>, ToolError> {
    match input.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(Some(value.clone())),
        _ => Err(invalid(format!("{name} must be a non-empty string"))),
    }
}

pub(super) fn required_input_string(input: &Value, name: &str) -> Result<String, ToolError> {
    optional_string(input, name)?.ok_or_else(|| invalid(format!("{name} is required")))
}

pub(super) fn required<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, ToolError> {
    value
        .as_deref()
        .ok_or_else(|| invalid(format!("{name} is required")))
}

pub(super) fn optional_document(input: &Value, name: &str) -> Result<Option<Document>, ToolError> {
    input.get(name).map(json_document).transpose()
}

pub(super) fn required_document(input: &Value, name: &str) -> Result<Document, ToolError> {
    input
        .get(name)
        .ok_or_else(|| invalid(format!("{name} is required")))
        .and_then(json_document)
}

pub(super) fn required_bson(input: &Value, name: &str) -> Result<Bson, ToolError> {
    let value = input
        .get(name)
        .ok_or_else(|| invalid(format!("{name} is required")))?;
    Bson::try_from(value.clone()).map_err(|error| invalid(format!("invalid {name}: {error}")))
}

pub(super) fn json_document(value: &Value) -> Result<Document, ToolError> {
    match Bson::try_from(value.clone()).map_err(|error| invalid(error.to_string()))? {
        Bson::Document(document) => Ok(document),
        _ => Err(invalid("MongoDB document must be a JSON object")),
    }
}

pub(super) fn required_pipeline(input: &Value) -> Result<Vec<Document>, ToolError> {
    input
        .get("pipeline")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("pipeline must be an array"))?
        .iter()
        .map(json_document)
        .collect()
}

pub(super) fn find_options(input: &Value) -> Result<FindOptions, ToolError> {
    Ok(FindOptions {
        sort: optional_document(input, "sort")?,
        projection: optional_document(input, "projection")?,
        skip: optional_i64(input, "skip")?,
        limit: optional_i64(input, "limit")?,
    })
}

pub(super) fn optional_i64(input: &Value, name: &str) -> Result<Option<i64>, ToolError> {
    input
        .get(name)
        .map(|value| {
            value
                .as_i64()
                .filter(|value| *value >= 0)
                .ok_or_else(|| invalid(format!("{name} must be a non-negative integer")))
        })
        .transpose()
}

pub(super) fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::Failed {
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::find_options;
    use serde_json::json;

    #[test]
    fn find_options_use_runtime_signed_paging_contract() {
        let options = find_options(&json!({"skip": 10, "limit": 25})).unwrap();

        assert_eq!(Some(10), options.skip);
        assert_eq!(Some(25), options.limit);
    }

    #[test]
    fn find_options_reject_negative_paging_values() {
        assert!(find_options(&json!({"skip": -1})).is_err());
        assert!(find_options(&json!({"limit": -1})).is_err());
    }
}
