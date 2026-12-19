//! Provider-neutral function-calling tool names shared by MCP and agents.
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fmt};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ToolName(String);

impl ToolName {
    pub fn new(name: impl Into<String>) -> Self {
        Self(sanitize_tool_name(&name.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ToolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ToolName({})", self.0)
    }
}

impl From<&str> for ToolName {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for ToolName {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// Allocate sanitized unique names while preserving the original name when possible.
#[derive(Default)]
pub struct ToolNameAllocator {
    used: HashSet<ToolName>,
}

impl ToolNameAllocator {
    pub fn allocate(&mut self, original: impl AsRef<str>) -> ToolName {
        let base = ToolName::new(original.as_ref());
        if self.used.insert(base.clone()) {
            return base;
        }
        let mut suffix = 2_u64;
        loop {
            let candidate = ToolName::new(format!("{}_{suffix}", base.as_str()));
            if self.used.insert(candidate.clone()) {
                return candidate;
            }
            suffix = suffix
                .checked_add(1)
                .expect("tool name collision suffix overflow");
        }
    }
}

fn sanitize_tool_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len().max(1));
    let mut last_was_underscore = false;
    for ch in name.chars() {
        let valid = ch.is_ascii_alphanumeric() || ch == '_' || ch == '-';
        let next = if valid { ch } else { '_' };
        if next == '_' && last_was_underscore {
            continue;
        }
        last_was_underscore = next == '_';
        out.push(next);
    }
    let trimmed = out.trim_matches('_').to_string();
    let mut normalized = if trimmed.is_empty() {
        "invalid_tool_name".to_string()
    } else {
        trimmed
    };
    if !normalized
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
    {
        normalized = format!("tool_{normalized}");
    }
    normalized
}
