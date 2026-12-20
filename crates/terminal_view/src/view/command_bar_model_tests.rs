use super::*;

#[test]
fn suggestions_prioritize_quick_commands_and_deduplicate_history() {
    let quick_commands = vec![
        command("git status", Some("Status"), Some("Git"), true, 1),
        command("git log --oneline", None, Some("Git"), false, 2),
    ];
    let history = vec![
        "git status".to_string(),
        "git switch main".to_string(),
        "pwd".to_string(),
    ];

    let suggestions = build_command_suggestions("git", &quick_commands, &history);

    assert_eq!(COMMAND_SUGGESTION_LIMIT, suggestions.len());
    assert_eq!("git status", suggestions[0].command);
    assert_eq!(CommandSuggestionKind::QuickCommand, suggestions[0].kind);
    assert_eq!("git log --oneline", suggestions[1].command);
    assert_eq!("git switch main", suggestions[2].command);
    assert_eq!(CommandSuggestionKind::History, suggestions[2].kind);
    let unique = suggestions
        .iter()
        .map(|suggestion| suggestion.command.to_lowercase())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(suggestions.len(), unique.len());
}

#[test]
fn suggestions_include_shell_commands_without_quick_commands_or_history() {
    let suggestions = build_command_suggestions("systemctl re", &[], &[]);

    assert!(
        suggestions.iter().any(|suggestion| {
            suggestion.command == "systemctl restart"
                && suggestion.detail.is_some()
                && suggestion.kind == CommandSuggestionKind::ShellCommand
        }),
        "missing built-in systemctl restart suggestion: {suggestions:?}"
    );
}

#[test]
fn shell_suggestions_use_the_raw_case_sensitive_single_line_query() {
    for query in ["GIT", "git status\n", " git status"] {
        let suggestions = build_command_suggestions(query, &[], &[]);
        assert!(
            suggestions
                .iter()
                .all(|suggestion| suggestion.kind != CommandSuggestionKind::ShellCommand),
            "unexpected shell suggestions for {query:?}: {suggestions:?}"
        );
    }

    let suggestions = build_command_suggestions("git status", &[], &[]);
    assert!(
        suggestions
            .iter()
            .any(|suggestion| suggestion.kind == CommandSuggestionKind::ShellCommand)
    );
}

#[test]
fn suggestions_match_name_description_and_command_case_insensitively() {
    let mut deploy = command(
        "kubectl rollout status deployment/app",
        Some("Deploy Status"),
        Some("Kubernetes"),
        false,
        0,
    );
    deploy.description = Some("Check production rollout".to_string());

    let suggestions = build_command_suggestions("PRODUCTION", &[deploy], &[]);

    assert_eq!(1, suggestions.len());
    assert_eq!("Deploy Status", suggestions[0].label);
}

#[test]
fn suggestions_normalize_recorded_line_endings_before_display() {
    let history = vec![
        "docker system df\\n".to_string(),
        "df -h\r\n".to_string(),
        "\n\t".to_string(),
    ];

    let suggestions = build_command_suggestions("df", &[], &history);

    assert_eq!(2, suggestions.len());
    assert_eq!("docker system df", suggestions[0].command);
    assert_eq!("docker system df", suggestions[0].label);
    assert_eq!("df -h", suggestions[1].command);
}

#[test]
fn suggestions_label_unnamed_multiline_commands_with_the_first_line() {
    let unnamed = command("cd /tmp\ntail -f log\n", None, None, false, 0);

    let suggestions = build_command_suggestions("tail", &[unnamed], &[]);

    assert_eq!("cd /tmp", suggestions[0].label);
    assert_eq!(CommandSuggestionKind::QuickCommand, suggestions[0].kind);
    assert!(suggestions.iter().any(|suggestion| {
        suggestion.command == "tail -f" && suggestion.kind == CommandSuggestionKind::ShellCommand
    }));
}

#[test]
fn display_name_prefers_the_trimmed_name_and_falls_back_to_the_first_line() {
    let mut command = command(
        "cd /tmp\ntail -f log\n",
        Some("  View log  "),
        None,
        false,
        0,
    );
    assert_eq!("View log", quick_command_display_name(&command));

    command.name = Some("   ".to_string());
    assert_eq!("cd /tmp", quick_command_display_name(&command));

    command.name = None;
    assert_eq!("cd /tmp", quick_command_display_name(&command));
}

#[test]
fn display_name_stays_single_line_for_windows_line_endings_and_blank_commands() {
    let mut command = command("  cd /tmp  \r\n\r\ntail -f log\r\n", None, None, false, 0);
    assert_eq!("cd /tmp", quick_command_display_name(&command));

    command.command = "\r\n".to_string();
    assert_eq!("", quick_command_display_name(&command));
}

#[test]
fn row_tooltip_shows_the_full_command_without_the_auto_run_marker() {
    let mut command = command("cd /tmp\ntail -f log\n", Some("View log"), None, false, 0);
    assert_eq!("cd /tmp\ntail -f log", quick_command_row_tooltip(&command));

    command.command = "cd /tmp\r\ntail -f log\r\n".to_string();
    assert_eq!("cd /tmp\ntail -f log", quick_command_row_tooltip(&command));
}

#[test]
fn row_tooltip_appends_the_trimmed_description_when_present() {
    let mut command = command("ls\n", Some("List"), None, false, 0);
    command.description = Some("  List files\nwith details  ".to_string());
    assert_eq!(
        "ls\n\nList files\nwith details",
        quick_command_row_tooltip(&command)
    );

    command.description = Some("  \n".to_string());
    assert_eq!("ls", quick_command_row_tooltip(&command));
}

#[test]
fn inline_suffix_uses_the_first_prefix_completion_only() {
    let suggestions = build_command_suggestions(
        "df",
        &[command(
            "df -h",
            Some("Disk Usage"),
            Some("System"),
            true,
            0,
        )],
        &["docker system df".to_string()],
    );

    assert_eq!(
        Some(" -h".to_string()),
        command_inline_suffix("df", &suggestions)
    );
    assert_eq!(None, command_inline_suffix("DF", &suggestions));
}

#[test]
fn inline_suffix_can_continue_with_shell_options_but_is_hidden_for_multiline_input() {
    let suggestions = build_command_suggestions(
        "git status",
        &[command("git status", Some("Status"), Some("Git"), true, 0)],
        &[],
    );

    assert_eq!(
        Some(" --short".to_string()),
        command_inline_suffix("git status", &suggestions)
    );
    assert_eq!(None, command_inline_suffix("git\nstatus", &suggestions));
}

#[test]
fn grouped_quick_commands_keep_named_groups_and_ungrouped_items() {
    let commands = vec![
        command("git status", Some("Status"), Some("Git"), true, 0),
        command("docker ps", None, Some("Docker"), false, 1),
        command("pwd", None, None, false, 2),
    ];

    let groups = group_quick_commands(&commands, "");

    assert_eq!(3, groups.len());
    assert_eq!(Some("Git"), groups[0].name.as_deref());
    assert_eq!(Some("Docker"), groups[1].name.as_deref());
    assert_eq!(None, groups[2].name);
    assert_eq!("pwd", groups[2].commands[0].command);
}

#[test]
fn grouped_quick_commands_filter_across_metadata() {
    let mut command = command(
        "docker compose up -d",
        Some("Start stack"),
        Some("Containers"),
        false,
        0,
    );
    command.description = Some("Launch local services".to_string());

    let groups = group_quick_commands(&[command], "SERVICES");

    assert_eq!(1, groups.len());
    assert_eq!("docker compose up -d", groups[0].commands[0].command);
}

#[test]
fn command_history_navigation_moves_back_and_restores_the_draft() {
    let mut navigation = CommandHistoryNavigation::new(
        vec![
            "cargo test".to_string(),
            "git status".to_string(),
            "pwd".to_string(),
        ],
        "git ".to_string(),
    );

    assert_eq!(Some("cargo test"), navigation.previous());
    assert_eq!(Some("git status"), navigation.previous());
    assert_eq!(Some("pwd"), navigation.previous());
    assert_eq!(Some("pwd"), navigation.previous());
    assert_eq!(Some("git status"), navigation.next());
    assert_eq!(Some("cargo test"), navigation.next());
    assert_eq!(Some("git "), navigation.next());
    assert_eq!(None, navigation.next());
}

#[test]
fn command_history_navigation_ignores_empty_history() {
    let mut navigation = CommandHistoryNavigation::new(Vec::new(), "draft".to_string());

    assert_eq!(None, navigation.previous());
    assert_eq!(None, navigation.next());
}

#[test]
fn quick_command_selection_stops_at_list_boundaries() {
    assert_eq!(
        Some(0),
        bounded_selection(3, None, SelectionDirection::Next)
    );
    assert_eq!(
        Some(2),
        bounded_selection(3, None, SelectionDirection::Previous)
    );
    assert_eq!(
        Some(2),
        bounded_selection(3, Some(2), SelectionDirection::Next)
    );
    assert_eq!(
        Some(0),
        bounded_selection(3, Some(0), SelectionDirection::Previous)
    );
    assert_eq!(
        None,
        bounded_selection(0, Some(0), SelectionDirection::Next)
    );
}

#[test]
fn quick_command_enter_uses_highlight_or_first_visible_command() {
    let commands = vec![
        command("pwd", Some("PWD"), Some("Files"), false, 0),
        command("git status", Some("Status"), Some("Git"), false, 1),
    ];

    assert_eq!(
        Some("pwd".to_string()),
        selected_quick_command(&commands, None)
    );
    assert_eq!(
        Some("git status".to_string()),
        selected_quick_command(&commands, Some(1))
    );
    assert_eq!(None, selected_quick_command(&commands, Some(2)));
    assert_eq!(None, selected_quick_command(&[], None));
}

#[test]
fn command_submission_trims_outer_whitespace_and_appends_enter() {
    assert_eq!(
        Some(b"printf 'hello'\r".to_vec()),
        command_submission_bytes("  printf 'hello' \n")
    );
    assert_eq!(None, command_submission_bytes(" \n\t "));
}

#[test]
fn quick_command_click_executes_only_for_explicit_trailing_enter() {
    assert!(quick_command_executes_on_click("echo hello\n"));
    assert!(quick_command_executes_on_click("echo hello\r"));
    assert!(!quick_command_executes_on_click("echo hello"));
    assert!(!quick_command_executes_on_click("echo \\\nhello"));
}

#[test]
fn command_batch_lines_split_trim_and_drop_empty_lines() {
    assert_eq!(
        vec![
            "ls -la".to_string(),
            "echo hi".to_string(),
            "pwd".to_string()
        ],
        command_batch_lines("  ls -la  \n\n echo hi \r\npwd\n  ")
    );
    assert_eq!(vec!["ls".to_string()], command_batch_lines("ls"));
    assert!(command_batch_lines(" \n\t \n").is_empty());
}

#[test]
fn quick_command_shortcut_prefers_the_current_connection_over_global() {
    let mut global = command("echo global", Some("Global"), None, false, 0);
    global.shortcut = Some("ctrl-alt-g".to_string());
    let mut connection = command("echo connection", Some("Connection"), None, false, 1);
    connection.connection_id = Some(42);
    connection.shortcut = Some("ctrl-alt-g".to_string());

    assert_eq!(
        Some("echo connection".to_string()),
        quick_command_for_shortcut(
            &[global, connection],
            Some(42),
            &gpui::Keystroke::parse("ctrl-alt-g").expect("parse shortcut"),
        )
    );
}

#[test]
fn quick_command_shortcut_falls_back_to_global_and_matches_modifiers_exactly() {
    let mut global = command("echo global", Some("Global"), None, false, 0);
    global.shortcut = Some("ctrl-alt-g".to_string());
    let mut other_connection = command("echo other", Some("Other"), None, false, 1);
    other_connection.connection_id = Some(7);
    other_connection.shortcut = Some("ctrl-alt-g".to_string());
    let commands = [other_connection, global];

    assert_eq!(
        Some("echo global".to_string()),
        quick_command_for_shortcut(
            &commands,
            None,
            &gpui::Keystroke::parse("ctrl-alt-g").expect("parse shortcut"),
        )
    );
    assert_eq!(
        None,
        quick_command_for_shortcut(
            &commands,
            None,
            &gpui::Keystroke::parse("ctrl-g").expect("parse shortcut"),
        )
    );
}

fn command(
    value: &str,
    name: Option<&str>,
    group: Option<&str>,
    pinned: bool,
    sort_order: i32,
) -> QuickCommand {
    let mut command = QuickCommand::new(value.to_string());
    command.name = name.map(str::to_string);
    command.group_name = group.map(str::to_string);
    command.group_color = group.map(|_| "blue".to_string());
    command.pinned = pinned;
    command.sort_order = sort_order;
    command
}
