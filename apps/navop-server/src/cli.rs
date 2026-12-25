use anyhow::{Context, Result, bail, ensure};
use public_mcp::{
    permissions::PermissionMode,
    tools::{PublicMcpToolContext, PublicMcpToolRegistry},
};
use serde_json::{Map, Value};
use std::io::{self, Read};

const MAX_INPUT: u64 = 8 * 1024 * 1024;

pub async fn invoke(
    registry: PublicMcpToolRegistry,
    mode: PermissionMode,
    args: &[&str],
) -> Result<()> {
    if args == ["tools", "list"] {
        println!("{}", serde_json::to_string(&registry.client_tools())?);
        return Ok(());
    }
    let [group, operation, rest @ ..] = args else {
        bail!("expected GROUP OPERATION")
    };
    let requested = if *group == "tool" {
        operation.to_string()
    } else {
        format!("{group}.{}", operation.replace('-', "_"))
    };
    let name = registry
        .resolve_client_tool_name(&requested)
        .context("unknown or disabled tool")?;
    let tool = registry.get_tool(&name).context("tool unavailable")?;
    let fields = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object);
    let input = arguments(rest, fields)?;
    ensure!(
        !name.starts_with("ssh.command.")
            && !(name == "ssh.exec"
                && input.get("mode").and_then(Value::as_str) == Some("background")),
        "background commands require a long-lived MCP host"
    );
    let ctx = PublicMcpToolContext {
        permission_mode: mode,
        approver: Default::default(),
        call: Default::default(),
    };
    let result = registry.call_tool(&name, Some(input), ctx).await?;
    let failed = result.is_error == Some(true)
        || result.structured_content.as_ref().is_some_and(|data| {
            data["ok"] == false
                || data["exit_code"].as_i64().is_some_and(|code| code != 0)
                || data["results"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|r| r.get("Error").is_some()))
        });
    println!("{}", serde_json::to_string(&result)?);
    ensure!(!failed, "{name} failed");
    Ok(())
}

fn arguments(args: &[&str], fields: Option<&Map<String, Value>>) -> Result<Map<String, Value>> {
    let mut result = Map::new();
    ensure!(args.len() % 2 == 0, "expected --field value pairs");
    for pair in args.chunks_exact(2) {
        let key = pair[0]
            .strip_prefix("--")
            .context("expected --field")?
            .replace('-', "_");
        if key == "json" {
            ensure!(
                args.len() == 2,
                "--json cannot be combined with individual fields"
            );
            result = json_object(pair[1])?;
            break;
        }
        let schema = fields
            .and_then(|f| f.get(&key))
            .context("unknown tool argument")?;
        let value = match schema["type"].as_str() {
            Some("integer" | "number" | "boolean" | "array" | "object") => {
                serde_json::from_str(pair[1])?
            }
            _ => Value::String(pair[1].into()),
        };
        ensure!(result.insert(key, value).is_none(), "duplicate field");
    }
    for key in result.keys() {
        ensure!(
            fields.is_some_and(|f| f.contains_key(key)),
            "unknown tool field: {key}"
        );
    }
    Ok(result)
}

fn json_object(value: &str) -> Result<Map<String, Value>> {
    if value != "-" {
        return Ok(serde_json::from_str(value)?);
    }
    let mut bytes = Vec::new();
    io::stdin().take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_INPUT, "input exceeds 8 MiB");
    Ok(serde_json::from_slice(&bytes)?)
}
