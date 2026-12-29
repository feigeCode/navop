use std::collections::{HashMap, HashSet};

use gpui::{Action, App, KeyBinding, Keystroke, OperatingSystem, Unbind};

use crate::settings::AppSettings;

pub type KeyBindingOverrides = HashMap<String, Vec<String>>;

/// 组合键序列最多允许的连续按键数（例如 `ctrl-k v` 为 2 段）。
pub const MAX_SHORTCUT_SEQUENCE_STEPS: usize = 3;

pub mod action_id {
    pub const WINDOW_TOGGLE_ZOOM: &str = "window.toggle_zoom";
    pub const WINDOW_CLOSE_PANEL: &str = "window.close_panel";
    pub const WINDOW_CLOSE_ACTIVE_WINDOW: &str = WINDOW_CLOSE_PANEL;
    pub const WINDOW_TOGGLE_CONNECTION_SIDEBAR: &str = "window.toggle_connection_sidebar";
    pub const WINDOW_TOGGLE_FULLSCREEN: &str = "window.toggle_fullscreen";
    pub const WINDOW_TOGGLE_ALWAYS_ON_TOP: &str = "window.toggle_always_on_top";
    pub const APP_DUPLICATE_TAB: &str = "app.duplicate_tab";
    pub const APP_OPEN_TAB_SWITCHER: &str = "app.open_tab_switcher";
    pub const APP_SWITCH_NEXT_TAB: &str = "app.switch_next_tab";
    pub const APP_SWITCH_PREVIOUS_TAB: &str = "app.switch_previous_tab";
    pub const APP_MOVE_TAB_LEFT: &str = "app.move_tab_left";
    pub const APP_MOVE_TAB_RIGHT: &str = "app.move_tab_right";
    pub const APP_RENAME_TAB: &str = "app.rename_tab";
    pub const APP_CLOSE_ACTIVE_TAB: &str = "app.close_active_tab";
    pub const APP_QUIT: &str = "app.quit";
    pub const HOME_QUICK_OPEN: &str = "home.quick_open";
    pub const HOME_NEW_CONNECTION: &str = "home.new_connection";
    pub const HOME_OPEN_LOCAL_TERMINAL: &str = "home.open_local_terminal";
    pub const DB_FOCUS_SEARCH: &str = "db.focus_search";
    pub const DB_OPEN_TABLE_QUERY: &str = "db.open_table_query";
    pub const DB_OPEN_TABLE_DESIGNER: &str = "db.open_table_designer";
    pub const DB_SELECT_ALL_OBJECTS: &str = "db.select_all_objects";
    pub const DB_REFRESH: &str = "db.refresh";
    pub const DB_SAVE_CHANGES: &str = "db.save_changes";
    pub const SQL_RUN_QUERY: &str = "sql.run_query";
    pub const SQL_RUN_ALL_QUERY: &str = "sql.run_all_query";
    pub const SQL_TOGGLE_COMMENT: &str = "sql.toggle_comment";
    pub const SQL_RUN_CURSOR_STATEMENT: &str = "sql.run_cursor_statement";
    pub const SQL_DELETE_LINE: &str = "sql.delete_line";
    pub const SQL_DUPLICATE_LINE: &str = "sql.duplicate_line";
    pub const SQL_SWAP_LINE_UP: &str = "sql.swap_line_up";
    pub const SQL_UPPERCASE: &str = "sql.uppercase";
    pub const SQL_LOWERCASE: &str = "sql.lowercase";
    pub const SQL_EXECUTION_HISTORY: &str = "sql.execution_history";
    pub const TERMINAL_SEND_TAB: &str = "terminal.send_tab";
    pub const TERMINAL_SEND_SHIFT_TAB: &str = "terminal.send_shift_tab";
    pub const TERMINAL_SEND_CTRL_B: &str = "terminal.send_ctrl_b";
    pub const TERMINAL_COPY: &str = "terminal.copy";
    pub const TERMINAL_PASTE: &str = "terminal.paste";
    pub const TERMINAL_SELECT_ALL: &str = "terminal.select_all";
    pub const TERMINAL_CLEAR_SCREEN: &str = "terminal.clear_screen";
    pub const TERMINAL_CLEAR_SELECTION: &str = "terminal.clear_selection";
    pub const TERMINAL_SEARCH_FORWARD: &str = "terminal.search_forward";
    pub const TERMINAL_SEARCH_BACKWARD: &str = "terminal.search_backward";
    pub const TERMINAL_HISTORY_SEARCH: &str = "terminal.history_search";
    pub const TERMINAL_ACCEPT_NEXT_WORD: &str = "terminal.accept_next_word";
    pub const TERMINAL_TOGGLE_VI_MODE: &str = "terminal.toggle_vi_mode";
    pub const TERMINAL_INCREASE_FONT: &str = "terminal.increase_font";
    pub const TERMINAL_DECREASE_FONT: &str = "terminal.decrease_font";
    pub const TERMINAL_RESET_FONT: &str = "terminal.reset_font";
    pub const TERMINAL_SCROLL_LINE_UP: &str = "terminal.scroll_line_up";
    pub const TERMINAL_SCROLL_LINE_DOWN: &str = "terminal.scroll_line_down";
    pub const TERMINAL_SCROLL_PAGE_UP: &str = "terminal.scroll_page_up";
    pub const TERMINAL_SCROLL_PAGE_DOWN: &str = "terminal.scroll_page_down";
    pub const TERMINAL_SPLIT_RIGHT: &str = "terminal.split_right";
    pub const TERMINAL_SPLIT_DOWN: &str = "terminal.split_down";
    pub const TERMINAL_SPLIT_FOCUS_NEXT: &str = "terminal.split_focus_next";
    pub const TERMINAL_SPLIT_FOCUS_PREVIOUS: &str = "terminal.split_focus_previous";
    pub const TERMINAL_SPLIT_RESIZE_INCREASE: &str = "terminal.split_resize_increase";
    pub const TERMINAL_SPLIT_RESIZE_DECREASE: &str = "terminal.split_resize_decrease";
    pub const TERMINAL_SPLIT_RESET_RATIO: &str = "terminal.split_reset_ratio";
    pub const TERMINAL_SPLIT_CLOSE_PANE: &str = "terminal.split_close_pane";
    pub const REMOTE_EDITOR_SEARCH: &str = "remote_editor.search";
    pub const REMOTE_EDITOR_REPLACE: &str = "remote_editor.replace";
    pub const REMOTE_EDITOR_FORMAT: &str = "remote_editor.format";
    pub const REDIS_CLEAR_OUTPUT: &str = "redis.clear_output";
    pub const REDIS_COPY: &str = "redis.copy";
    pub const REDIS_PASTE: &str = "redis.paste";
    pub const REDIS_SELECT_ALL: &str = "redis.select_all";
    pub const REDIS_CLEAR_SELECTION: &str = "redis.clear_selection";
    pub const REDIS_COMPLETE_COMMAND: &str = "redis.complete_command";
    pub const TABLE_COPY: &str = "table.copy";
    pub const TABLE_PASTE: &str = "table.paste";
    pub const TABLE_SELECT_ALL: &str = "table.select_all";
    pub const TABLE_CANCEL: &str = "table.cancel";
    pub const TABLE_FIND: &str = "table.find";
    pub const TABLE_FIND_NEXT: &str = "table.find_next";
    pub const TABLE_FIND_PREVIOUS: &str = "table.find_previous";
    pub const AI_CHAT_FIND: &str = "ai_chat.find";
    pub const AI_CHAT_FIND_NEXT: &str = "ai_chat.find_next";
    pub const AI_CHAT_FIND_PREVIOUS: &str = "ai_chat.find_previous";
    pub const AI_CHAT_SESSION_BACK: &str = "ai_chat.session_back";
    pub const AI_CHAT_SESSION_FORWARD: &str = "ai_chat.session_forward";
    pub const AI_CHAT_SESSION_SWITCHER: &str = "ai_chat.session_switcher";
}

pub fn shortcuts_for(cx: &App, action_id: &str, defaults: &[&str]) -> Vec<String> {
    let overrides = cx
        .try_global::<AppSettings>()
        .map(|settings| &settings.custom_keybindings);
    match overrides {
        Some(overrides) => resolve_shortcuts(overrides, action_id, defaults),
        None => defaults
            .iter()
            .map(|shortcut| shortcut.to_string())
            .collect(),
    }
}

pub fn keystroke_matches_shortcuts(keystroke: &Keystroke, shortcuts: &[String]) -> bool {
    shortcut_spec_from_keystroke(keystroke).is_some_and(|spec| {
        shortcuts.iter().any(|shortcut| {
            normalize_shortcut_spec(shortcut).is_some_and(|shortcut| shortcut == spec)
        })
    })
}

/// 动态字符串构造 KeyBinding（gpui-fast v0.1.12 起 KeyBinding::new 只收 &'static str）。
pub fn load_dynamic_keybinding<A: Action>(
    keystrokes: &str,
    action: A,
    context: Option<&str>,
    cx: &App,
) -> KeyBinding {
    let context_predicate = context.map(|context| {
        gpui::KeyBindingContextPredicate::parse(context)
            .unwrap()
            .into()
    });
    KeyBinding::load(
        keystrokes,
        Box::new(action),
        context_predicate,
        true,
        None,
        cx,
    )
    .unwrap()
}

pub fn rebind_keybindings<A>(
    cx: &App,
    action_id: &str,
    defaults: &[&str],
    context: Option<&str>,
    action: A,
) -> Vec<KeyBinding>
where
    A: Action + Clone,
{
    let current = shortcuts_for(cx, action_id, defaults);
    let active = cx
        .key_bindings()
        .borrow()
        .bindings_for_action(&action)
        .map(|binding| shortcut_spec_from_binding(binding, cx.platform_info().os))
        .collect::<Vec<_>>();
    // 仅定向解绑当前 action 的旧绑定，避免 NoAction 误杀同键位的其他全局/上级快捷键
    let unbind_action = Unbind(action.name().into());
    let mut keybindings = rebind_shadow_shortcuts(defaults, &current, active)
        .into_iter()
        .map(|shortcut| load_dynamic_keybinding(&shortcut, unbind_action.clone(), context, cx))
        .collect::<Vec<_>>();
    keybindings.extend(
        current
            .into_iter()
            .map(|shortcut| load_dynamic_keybinding(&shortcut, action.clone(), context, cx)),
    );
    keybindings
}

pub fn resolve_shortcuts(
    overrides: &KeyBindingOverrides,
    action_id: &str,
    defaults: &[&str],
) -> Vec<String> {
    let fallback = || {
        defaults
            .iter()
            .map(|shortcut| shortcut.to_string())
            .collect()
    };
    let Some(shortcuts) = overrides.get(action_id) else {
        return fallback();
    };
    if shortcuts.is_empty() {
        // 空 override 表示用户显式清空/禁用该快捷键，不再回退默认值。
        return Vec::new();
    }
    if shortcuts
        .iter()
        .any(|shortcut| !is_valid_shortcut(shortcut))
    {
        return fallback();
    }
    shortcuts.clone()
}

/// 解析一个快捷键序列：单个键或空格分隔的组合键（如 `ctrl-k v`）。
pub fn parse_shortcut_sequence(shortcut: &str) -> Option<Vec<Keystroke>> {
    let tokens: Vec<&str> = shortcut.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > MAX_SHORTCUT_SEQUENCE_STEPS {
        return None;
    }
    let os = current_os();
    let mut steps = Vec::with_capacity(tokens.len());
    for token in tokens {
        let keystroke = Keystroke::parse_with_os(token, os).ok()?;
        shortcut_spec_from_keystroke(&keystroke)?;
        steps.push(keystroke);
    }
    Some(steps)
}

/// 规范化快捷键文本：统一修饰键顺序，组合键以空格分隔。
pub fn normalize_shortcut_spec(shortcut: &str) -> Option<String> {
    let steps = parse_shortcut_sequence(shortcut)?;
    let normalized = steps
        .iter()
        .map(shortcut_spec_from_keystroke)
        .collect::<Option<Vec<_>>>()?;
    Some(normalized.join(" "))
}

/// 单个键与组合键序列都算合法；非法或空文本返回 false。
pub fn is_valid_shortcut(shortcut: &str) -> bool {
    normalize_shortcut_spec(shortcut).is_some()
}

/// 追加一个快捷键并保留已有项；重复项按规范化结果去重。
pub fn push_shortcut_spec(existing: &[String], candidate: &str) -> Vec<String> {
    let mut specs = existing.to_vec();
    let Some(normalized) = normalize_shortcut_spec(candidate) else {
        return specs;
    };
    if !specs
        .iter()
        .any(|spec| normalize_shortcut_spec(spec).as_deref() == Some(normalized.as_str()))
    {
        specs.push(normalized);
    }
    specs
}

/// 从已有快捷键列表中移除指定项（按规范化结果匹配），保留其余项。
pub fn remove_shortcut_spec(existing: &[String], candidate: &str) -> Vec<String> {
    let Some(normalized) = normalize_shortcut_spec(candidate) else {
        return existing.to_vec();
    };
    existing
        .iter()
        .filter(|spec| normalize_shortcut_spec(spec).as_deref() != Some(normalized.as_str()))
        .cloned()
        .collect()
}

/// 一个生效的快捷键及其所属作用域，供设置页做冲突检测。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutBinding {
    pub action_id: String,
    pub spec: String,
    pub scope: String,
}

/// 返回与候选快捷键完全相同（规范化后）且处于同一作用域的其他动作 ID。
/// 不同上下文的同名快捷键互不冲突，例如终端 `ctrl-c` 与全局快捷键。
pub fn shortcut_conflicts(
    candidate_action_id: &str,
    candidate_spec: &str,
    candidate_scope: &str,
    bindings: &[ShortcutBinding],
) -> Vec<String> {
    let Some(candidate) = normalize_shortcut_spec(candidate_spec) else {
        return Vec::new();
    };
    let mut conflicts = Vec::new();
    for binding in bindings {
        if binding.action_id == candidate_action_id || binding.scope != candidate_scope {
            continue;
        }
        if normalize_shortcut_spec(&binding.spec).as_deref() == Some(candidate.as_str())
            && !conflicts.contains(&binding.action_id)
        {
            conflicts.push(binding.action_id.clone());
        }
    }
    conflicts
}

/// 编译目标对应的 gpui `OperatingSystem`（gpui-fast v0.1.12 起动态解析键位需要）。
pub fn current_os() -> OperatingSystem {
    match std::env::consts::OS {
        "macos" => OperatingSystem::Mac,
        "windows" => OperatingSystem::Windows,
        "linux" => OperatingSystem::Linux,
        "freebsd" => OperatingSystem::FreeBsd,
        "ios" => OperatingSystem::Ios,
        "android" => OperatingSystem::Android,
        _ => OperatingSystem::Unknown,
    }
}

pub fn rebind_shadow_shortcuts(
    defaults: &[&str],
    current: &[String],
    active: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut shortcuts = Vec::new();
    for shortcut in defaults
        .iter()
        .map(|shortcut| shortcut.to_string())
        .chain(active)
        .chain(current.iter().cloned())
    {
        if is_valid_shortcut(&shortcut) && seen.insert(shortcut.clone()) {
            shortcuts.push(shortcut);
        }
    }
    shortcuts
}

fn shortcut_spec_from_binding(binding: &KeyBinding, os: OperatingSystem) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.display(os).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn shortcut_spec_from_keystroke(keystroke: &Keystroke) -> Option<String> {
    let key = keystroke.key.as_str();
    if matches!(key, "ctrl" | "control" | "alt" | "shift" | "cmd" | "win") {
        return None;
    }

    let mut tokens: Vec<&str> = Vec::with_capacity(5);
    if keystroke.modifiers.control {
        tokens.push("ctrl");
    }
    if keystroke.modifiers.alt {
        tokens.push("alt");
    }
    if keystroke.modifiers.shift {
        tokens.push("shift");
    }
    if keystroke.modifiers.platform {
        tokens.push("cmd");
    }
    tokens.push(key);
    Some(tokens.join("-"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use gpui::{Action, KeyBinding, KeyContext, Keymap, Keystroke, NoAction, Unbind, actions};

    use super::{
        keystroke_matches_shortcuts, rebind_shadow_shortcuts, resolve_shortcuts,
        shortcut_spec_from_keystroke,
    };

    actions!(keybindings_tests, [TestAction, GlobalTabAction]);

    #[test]
    fn resolve_shortcuts_uses_valid_override() {
        let overrides = HashMap::from([(
            "app.quit".to_string(),
            vec!["cmd-shift-q".to_string(), "ctrl-shift-q".to_string()],
        )]);

        assert_eq!(
            vec!["cmd-shift-q".to_string(), "ctrl-shift-q".to_string()],
            resolve_shortcuts(&overrides, "app.quit", &["cmd-q"])
        );
    }

    #[test]
    fn resolve_shortcuts_empty_override_means_disabled() {
        let overrides = HashMap::from([("app.quit".to_string(), Vec::<String>::new())]);

        assert!(resolve_shortcuts(&overrides, "app.quit", &["cmd-q"]).is_empty());
    }

    #[test]
    fn resolve_shortcuts_falls_back_for_invalid_override() {
        let overrides = HashMap::from([(
            "app.open".to_string(),
            vec!["cmd-not-a-real-key".to_string()],
        )]);

        assert_eq!(
            vec!["cmd-o".to_string()],
            resolve_shortcuts(&overrides, "app.open", &["cmd-o"])
        );
    }

    #[test]
    fn resolve_shortcuts_supports_custom_shortcuts_with_empty_defaults() {
        let overrides = HashMap::from([(
            "terminal.clear_selection".to_string(),
            vec!["ctrl-x".to_string()],
        )]);

        assert_eq!(
            vec!["ctrl-x".to_string()],
            resolve_shortcuts(&overrides, "terminal.clear_selection", &[])
        );
        assert!(resolve_shortcuts(&HashMap::new(), "terminal.clear_selection", &[]).is_empty());
    }

    #[test]
    fn rebind_shadow_shortcuts_collects_old_default_and_current_shortcuts() {
        let current = vec!["cmd-j".to_string()];
        let active = vec![
            "cmd-f".to_string(),
            "cmd-j".to_string(),
            "cmd-not-a-real-key".to_string(),
        ];

        assert_eq!(
            vec![
                "cmd-f".to_string(),
                "cmd-g".to_string(),
                "cmd-j".to_string(),
            ],
            rebind_shadow_shortcuts(&["cmd-f", "cmd-g"], &current, active)
        );
    }

    #[test]
    fn rebind_shadow_shortcuts_supports_empty_defaults_with_custom_shortcut() {
        assert_eq!(
            vec!["escape".to_string(), "ctrl-x".to_string()],
            rebind_shadow_shortcuts(&[], &["ctrl-x".to_string()], ["escape".to_string()])
        );
    }

    #[test]
    fn no_action_shadows_previous_shortcut_in_same_context() {
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("ctrl-a", TestAction, Some("Test")),
            KeyBinding::new("ctrl-a", NoAction, Some("Test")),
            KeyBinding::new("ctrl-b", TestAction, Some("Test")),
        ]);

        let context = [KeyContext::parse("Test").unwrap()];
        let (old_bindings, _) =
            keymap.bindings_for_input(&[Keystroke::parse("ctrl-a").unwrap()], &context);
        let (new_bindings, _) =
            keymap.bindings_for_input(&[Keystroke::parse("ctrl-b").unwrap()], &context);

        assert!(
            old_bindings.is_empty(),
            "old binding should be shadowed, got {old_bindings:?}"
        );
        assert_eq!(1, new_bindings.len());
        assert!(new_bindings[0].action().partial_eq(&TestAction));
    }

    #[test]
    fn targeted_unbind_preserves_other_global_action_on_rebound_default_shortcut() {
        let mut keymap = Keymap::default();
        keymap.add_bindings([
            KeyBinding::new("alt-[", GlobalTabAction, None),
            KeyBinding::new("alt-[", TestAction, Some("TerminalView")),
            KeyBinding::new(
                "alt-[",
                Unbind(TestAction.name().into()),
                Some("TerminalView"),
            ),
            KeyBinding::new("ctrl-alt-left", TestAction, Some("TerminalView")),
        ]);

        let context = [KeyContext::parse("TerminalView").unwrap()];
        let (old_bindings, _) =
            keymap.bindings_for_input(&[Keystroke::parse("alt-[").unwrap()], &context);
        let (new_bindings, _) =
            keymap.bindings_for_input(&[Keystroke::parse("ctrl-alt-left").unwrap()], &context);

        assert_eq!(
            1,
            old_bindings.len(),
            "定向 Unbind 后同键位的全局快捷键不应被误杀，实际：{old_bindings:?}"
        );
        assert!(old_bindings[0].action().partial_eq(&GlobalTabAction));
        assert_eq!(1, new_bindings.len());
        assert!(new_bindings[0].action().partial_eq(&TestAction));
    }

    #[test]
    fn keystroke_matching_uses_current_shortcut_specs() {
        let old = Keystroke::parse("ctrl-shift-c").unwrap();
        let new = Keystroke::parse("ctrl-alt-c").unwrap();
        let shortcuts = vec!["ctrl-alt-c".to_string()];

        assert!(!keystroke_matches_shortcuts(&old, &shortcuts));
        assert!(keystroke_matches_shortcuts(&new, &shortcuts));
    }

    #[test]
    fn shortcut_matching_normalizes_stored_specs_and_rejects_invalid_specs() {
        let noncanonical = vec!["alt-ctrl-c".to_string()];
        let invalid = vec!["cmd-not-a-real-key".to_string(), "ctrl".to_string()];

        assert!(keystroke_matches_shortcuts(
            &Keystroke::parse("ctrl-alt-c").expect("parse shortcut"),
            &noncanonical
        ));
        assert!(!keystroke_matches_shortcuts(
            &Keystroke::parse("ctrl-c").expect("parse shortcut"),
            &invalid
        ));
        assert!(!keystroke_matches_shortcuts(
            &Keystroke::parse("ctrl").expect("parse modifier"),
            &invalid
        ));
    }

    #[test]
    fn shortcut_spec_normalizes_modifier_order_and_rejects_modifier_only_keys() {
        assert_eq!(
            Some("ctrl-alt-shift-cmd-k".to_string()),
            shortcut_spec_from_keystroke(
                &Keystroke::parse("cmd-shift-alt-ctrl-k").expect("parse shortcut")
            )
        );
        assert_eq!(
            None,
            shortcut_spec_from_keystroke(&Keystroke::parse("ctrl").expect("parse modifier"))
        );
    }

    #[test]
    fn shortcut_sequences_accept_accumulated_chords_and_reject_too_many_steps() {
        assert!(super::is_valid_shortcut("ctrl-k v"));
        assert_eq!(
            Some("ctrl-alt-k v".to_string()),
            super::normalize_shortcut_spec("alt-ctrl-k v")
        );
        assert!(!super::is_valid_shortcut(""));
        assert!(!super::is_valid_shortcut("ctrl-k ctrl-b ctrl-c ctrl-d"));
        assert!(!super::is_valid_shortcut("ctrl"));
        assert!(!super::is_valid_shortcut("cmd-not-a-real-key"));
    }

    #[test]
    fn resolve_shortcuts_keeps_chord_override() {
        let overrides = HashMap::from([("app.quit".to_string(), vec!["ctrl-k v".to_string()])]);
        assert_eq!(
            vec!["ctrl-k v".to_string()],
            resolve_shortcuts(&overrides, "app.quit", &["cmd-q"])
        );
    }

    #[test]
    fn shortcut_list_append_and_remove_preserve_other_bindings() {
        let existing = vec!["ctrl-f4".to_string(), "alt-shift-w".to_string()];

        let added = super::push_shortcut_spec(&existing, "alt-ctrl-w");
        assert_eq!(
            vec!["ctrl-f4", "alt-shift-w", "ctrl-alt-w"],
            added.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert_eq!(added, super::push_shortcut_spec(&added, "ctrl-alt-w"));
        assert_eq!(
            vec!["ctrl-f4"],
            super::remove_shortcut_spec(&existing, "alt-shift-w")
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn shortcut_conflicts_only_match_same_scope_and_other_actions() {
        let bindings = vec![
            super::ShortcutBinding {
                action_id: "app.a".into(),
                spec: "ctrl-k v".into(),
                scope: "global".into(),
            },
            super::ShortcutBinding {
                action_id: "app.b".into(),
                spec: "alt-ctrl-k v".into(),
                scope: "global".into(),
            },
            super::ShortcutBinding {
                action_id: "terminal.x".into(),
                spec: "ctrl-k v".into(),
                scope: "terminal".into(),
            },
        ];

        assert_eq!(
            vec!["app.a".to_string()],
            super::shortcut_conflicts("app.c", "ctrl-k v", "global", &bindings)
        );
        assert!(super::shortcut_conflicts("app.a", "ctrl-k v", "global", &bindings).is_empty());
        assert_eq!(
            vec!["app.b".to_string()],
            super::shortcut_conflicts("app.c", "ctrl-alt-k v", "global", &bindings)
        );
        assert_eq!(
            vec!["terminal.x".to_string()],
            super::shortcut_conflicts("app.c", "ctrl-k v", "terminal", &bindings)
        );
        assert!(super::shortcut_conflicts("app.c", "ctrl-k v", "other", &bindings).is_empty());
    }

    #[test]
    fn shortcut_matching_requires_the_complete_modifier_set() {
        let shortcuts = vec!["ctrl-alt-c".to_string()];

        assert!(keystroke_matches_shortcuts(
            &Keystroke::parse("ctrl-alt-c").expect("parse exact shortcut"),
            &shortcuts
        ));
        assert!(!keystroke_matches_shortcuts(
            &Keystroke::parse("ctrl-c").expect("parse missing modifier"),
            &shortcuts
        ));
        assert!(!keystroke_matches_shortcuts(
            &Keystroke::parse("ctrl-alt-shift-c").expect("parse extra modifier"),
            &shortcuts
        ));
    }
}
