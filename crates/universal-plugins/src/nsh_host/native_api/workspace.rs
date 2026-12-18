use extension_runtime::extension_targets::{self, Operation};
use serde_json::Value;

use super::{SurfaceApi, required_str};

async fn invoke(opts: Value, operation: Operation) -> Result<Value, String> {
    let api = SurfaceApi::current()?;
    let (module, permission) = match operation {
        Operation::Rows { .. } => ("navop.results", "db:results:read"),
        Operation::Replace(_) => ("navop.editor", "db:editor:write"),
        _ => ("navop.editor", "db:editor:read"),
    };
    api.require(module)?;
    if !api.abi.permissions.iter().any(|p| p == permission) {
        return Err(format!("PERMISSION_DENIED: {permission}"));
    }
    let handle = required_str(&opts, "handle", module)?;
    let abi = api.abi.clone();
    api.dispatcher
        .run(move |cx| {
            if abi.cancelled() {
                return Err("REQUEST_CANCELLED: 页面正在关闭".into());
            }
            extension_targets::invoke(&abi.extension_id, &handle, operation, cx)
        })
        .await
}

#[nsh_core::element::module]
pub(crate) struct Editor;

#[nsh_core::element::module]
impl Editor {
    pub(crate) async fn get_text(opts: Value) -> Result<Value, String> {
        invoke(opts, Operation::Text).await
    }
    pub(crate) async fn get_selected_text(opts: Value) -> Result<Value, String> {
        invoke(opts, Operation::Selection).await
    }
    pub(crate) async fn get_current_statement(opts: Value) -> Result<Value, String> {
        invoke(opts, Operation::Statement).await
    }
    pub(crate) async fn replace_selection(opts: Value) -> Result<Value, String> {
        let text = required_str(&opts, "text", "Editor.replaceSelection")?;
        invoke(opts, Operation::Replace(text)).await
    }
}

#[nsh_core::element::module]
pub(crate) struct Results;

fn page(opts: &Value, selected: bool) -> Result<Operation, String> {
    let number = |name: &str, default: usize| match opts.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("INVALID_ARGUMENT: {name}")),
    };
    let limit = number("limit", 100)?;
    if !(1..=1000).contains(&limit) {
        return Err("INVALID_ARGUMENT: limit 需要 1..1000".into());
    }
    Ok(Operation::Rows {
        offset: number("offset", 0)?,
        limit,
        selected,
    })
}

#[nsh_core::element::module]
impl Results {
    pub(crate) async fn get_rows(opts: Value) -> Result<Value, String> {
        let op = page(&opts, false)?;
        invoke(opts, op).await
    }
    pub(crate) async fn get_selection(opts: Value) -> Result<Value, String> {
        let op = page(&opts, true)?;
        invoke(opts, op).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn nsh_database_result_pages_are_bounded() {
        for invalid in [
            json!({"limit":0}),
            json!({"limit":1001}),
            json!({"offset":-1}),
            json!({"limit":1.5}),
        ] {
            assert!(page(&invalid, false).is_err());
        }
        assert!(matches!(
            page(&json!({"offset": 10}), true),
            Ok(Operation::Rows {
                offset: 10,
                limit: 100,
                selected: true
            })
        ));
    }
}
