use std::collections::BTreeSet;

/// 单工具禁用键。扩展 id 与工具 id 都不允许 `/`，因此这个格式无歧义。
pub fn disabled_extension_tool_key(extension_id: &str, tool_id: &str) -> String {
    format!("{extension_id}/{tool_id}")
}

/// 扩展级禁用优先；单个工具键只影响该工具。旧配置只有扩展 id，天然兼容。
pub fn extension_tool_disabled(
    disabled: &BTreeSet<String>,
    extension_id: &str,
    tool_id: &str,
) -> bool {
    disabled.contains(extension_id)
        || disabled.contains(&disabled_extension_tool_key(extension_id, tool_id))
}
