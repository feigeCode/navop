use super::{SHELL_COMMAND_HINTS, extend_with_shell_commands, suggest_shell_commands};
use std::collections::HashSet;

#[test]
fn suggestions_complete_command_subcommand_and_option_prefixes() {
    let ip = suggest_shell_commands("ip a", 8);
    assert_eq!(Some("ip addr"), ip.first().map(|hint| hint.command));
    assert!(ip[0].description.contains("address"));

    let git = suggest_shell_commands("git s", 8);
    assert!(git.iter().any(|hint| hint.command == "git status"));
    assert!(git.iter().any(|hint| hint.command == "git switch"));

    let docker = suggest_shell_commands("docker ps -", 8);
    assert!(docker.iter().any(|hint| hint.command == "docker ps -a"));
}

#[test]
fn suggestions_cover_common_shell_workflows() {
    for query in [
        "ls",
        "grep ",
        "find ",
        "systemctl ",
        "journalctl ",
        "git ",
        "docker ",
        "kubectl ",
        "tar ",
        "curl ",
    ] {
        assert!(
            !suggest_shell_commands(query, 8).is_empty(),
            "missing built-in suggestions for {query:?}"
        );
    }
}

#[test]
fn suggestions_reject_empty_complex_unknown_and_uppercase_queries() {
    for query in [
        "",
        "   ",
        "git\nstatus",
        "git status;ls",
        "git status | less",
        "echo 'hi",
        "echo $HOME",
        "echo `pwd`",
        "echo \\path",
        "echo a&b",
        "echo a>b",
        "echo a<b",
        "unknown-command",
        "GIT",
    ] {
        assert!(
            suggest_shell_commands(query, 8).is_empty(),
            "unexpected suggestions for {query:?}"
        );
    }
}

#[test]
fn suggestions_honor_limit_exclude_exact_matches_and_return_strict_prefixes() {
    let suggestions = suggest_shell_commands("git ", 3);
    assert_eq!(3, suggestions.len());
    assert!(suggestions.iter().all(|hint| {
        hint.command
            .strip_prefix("git ")
            .is_some_and(|suffix| !suffix.is_empty())
    }));
    assert!(suggest_shell_commands("git ", 0).is_empty());
    assert!(suggest_shell_commands("pwd", 8).is_empty());
}

#[test]
fn inline_extension_preserves_history_and_deduplicates_shell_commands() {
    let mut matches = vec!["git status --short".to_string()];

    extend_with_shell_commands(&mut matches, "git st", 6);

    assert_eq!("git status --short", matches[0]);
    assert!(matches.iter().any(|command| command == "git status"));
    let unique = matches.iter().collect::<HashSet<_>>();
    assert_eq!(unique.len(), matches.len());
    assert!(matches.len() <= 6);
}

#[test]
fn inline_extension_does_not_append_when_history_fills_the_limit() {
    let mut matches = vec![
        "git status --short".to_string(),
        "git status --branch".to_string(),
        "git stash".to_string(),
        "git stash list".to_string(),
        "git stash pop".to_string(),
        "git show --stat".to_string(),
    ];

    extend_with_shell_commands(&mut matches, "git st", 6);

    assert_eq!(6, matches.len());
    assert!(!matches.iter().any(|command| command == "git status"));
}

#[test]
fn catalog_is_unique_trimmed_and_single_line() {
    let mut seen = HashSet::new();
    for hint in SHELL_COMMAND_HINTS {
        assert!(!hint.command.is_empty());
        assert_eq!(hint.command, hint.command.trim());
        assert!(!hint.command.contains(['\r', '\n']));
        assert!(!hint.description.trim().is_empty());
        assert!(
            seen.insert(hint.command),
            "duplicate hint: {}",
            hint.command
        );
    }
}
