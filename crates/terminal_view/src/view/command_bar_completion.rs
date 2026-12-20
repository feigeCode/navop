use super::{
    COMMAND_SUGGESTION_LIMIT, CommandSuggestion, CommandSuggestionKind, quick_command_display_name,
    quick_command_matches,
};
use crate::shell_command_hints::suggest_shell_commands;
use one_core::storage::QuickCommand;
use std::collections::HashSet;

pub(in crate::view) fn build_command_suggestions(
    query: &str,
    quick_commands: &[QuickCommand],
    history: &[String],
) -> Vec<CommandSuggestion> {
    let normalized_query = query.trim().to_lowercase();
    if normalized_query.is_empty() {
        return Vec::new();
    }

    let mut seen = HashSet::new();
    let mut suggestions = Vec::new();
    for item in quick_commands {
        if !quick_command_matches(item, &normalized_query)
            || !seen.insert(item.command.to_lowercase())
        {
            continue;
        }
        suggestions.push(CommandSuggestion {
            command: item.command.clone(),
            label: quick_command_display_name(item),
            detail: item.description.clone().or_else(|| item.group_name.clone()),
            kind: CommandSuggestionKind::QuickCommand,
        });
        if suggestions.len() == COMMAND_SUGGESTION_LIMIT {
            return suggestions;
        }
    }

    for command in history {
        let Some(command) = normalize_history_suggestion(command) else {
            continue;
        };
        if !command.to_lowercase().contains(&normalized_query)
            || !seen.insert(command.to_lowercase())
        {
            continue;
        }
        suggestions.push(CommandSuggestion {
            command: command.clone(),
            label: command,
            detail: None,
            kind: CommandSuggestionKind::History,
        });
        if suggestions.len() == COMMAND_SUGGESTION_LIMIT {
            return suggestions;
        }
    }

    append_shell_commands(query, &mut seen, &mut suggestions);
    suggestions
}

fn append_shell_commands(
    query: &str,
    seen: &mut HashSet<String>,
    suggestions: &mut Vec<CommandSuggestion>,
) {
    for hint in suggest_shell_commands(query, COMMAND_SUGGESTION_LIMIT) {
        if !seen.insert(hint.command.to_lowercase()) {
            continue;
        }
        suggestions.push(CommandSuggestion {
            command: hint.command.to_string(),
            label: hint.command.to_string(),
            detail: Some(hint.description.to_string()),
            kind: CommandSuggestionKind::ShellCommand,
        });
        if suggestions.len() == COMMAND_SUGGESTION_LIMIT {
            break;
        }
    }
}

pub(in crate::view) fn command_inline_suffix(
    query: &str,
    suggestions: &[CommandSuggestion],
) -> Option<String> {
    if query.is_empty() || query.contains(['\r', '\n']) {
        return None;
    }
    suggestions.iter().find_map(|suggestion| {
        suggestion
            .command
            .strip_prefix(query)
            .filter(|suffix| !suffix.is_empty() && !suffix.contains(['\r', '\n']))
            .map(str::to_string)
    })
}

fn normalize_history_suggestion(command: &str) -> Option<String> {
    let mut command = command.trim();
    while let Some(stripped) = command
        .strip_suffix("\\n")
        .or_else(|| command.strip_suffix("\\r"))
    {
        command = stripped.trim_end();
    }
    (!command.is_empty() && !command.contains(['\r', '\n'])).then(|| command.to_string())
}
