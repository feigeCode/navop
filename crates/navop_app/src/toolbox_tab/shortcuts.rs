use gpui::{
    Action, App, Entity, FocusHandle, InteractiveElement, IntoElement, KeyBinding, KeyDownEvent,
    Keystroke, ParentElement, Styled, Window, div,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    kbd::Kbd,
};
use one_core::{
    keybindings::{load_dynamic_keybinding, rebind_keybindings, shortcuts_for},
    settings::AppSettings,
};
use rust_i18n::t;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) enum ToolShortcutTarget {
    Builtin(String),
    Extension(String),
}

#[derive(Clone, Action, PartialEq, Eq, Deserialize)]
#[action(namespace = toolbox_tab, no_json)]
pub(crate) struct OpenToolShortcut {
    pub target: ToolShortcutTarget,
}

pub(crate) struct ToolShortcutCaptureState {
    active_target: Option<ToolShortcutTarget>,
    invalid_capture: bool,
    focus_handle: FocusHandle,
}

impl ToolShortcutCaptureState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            active_target: None,
            invalid_capture: false,
            focus_handle: cx.focus_handle(),
        }
    }
}

pub(crate) fn action_id(target: &ToolShortcutTarget) -> String {
    match target {
        ToolShortcutTarget::Builtin(id) => format!("toolbox.open.builtin.{id}"),
        ToolShortcutTarget::Extension(id) => format!("toolbox.open.extension.{id}"),
    }
}

pub(crate) fn current_shortcuts(cx: &App, target: &ToolShortcutTarget) -> Vec<String> {
    shortcuts_for(cx, &action_id(target), &[])
}

pub(crate) fn keybindings(cx: &App, rebind: bool) -> Vec<KeyBinding> {
    let targets = super::registered_tools(cx)
        .into_iter()
        .map(|tool| ToolShortcutTarget::Builtin(tool.id.to_string()))
        .chain(
            super::extension_tools(cx)
                .into_iter()
                .map(|tool| ToolShortcutTarget::Extension(tool.extension_id)),
        );
    targets
        .flat_map(|target| {
            let id = action_id(&target);
            let action = OpenToolShortcut { target };
            if rebind {
                rebind_keybindings(cx, &id, &[], None, action)
            } else {
                current_shortcuts(cx, &action.target)
                    .into_iter()
                    .map(|shortcut| load_dynamic_keybinding(&shortcut, action.clone(), None, cx))
                    .collect()
            }
        })
        .collect()
}

pub(crate) fn begin_capture(
    state: &Entity<ToolShortcutCaptureState>,
    target: ToolShortcutTarget,
    window: &mut Window,
    cx: &mut App,
) {
    let focus_handle = state.read(cx).focus_handle.clone();
    state.update(cx, |state, cx| {
        state.active_target = Some(target);
        state.invalid_capture = false;
        cx.notify();
    });
    focus_handle.focus(window, cx);
}

pub(crate) fn clear_shortcut(target: &ToolShortcutTarget, cx: &mut App) {
    let id = action_id(target);
    AppSettings::update_and_save(cx, |settings| {
        settings.custom_keybindings.remove(&id);
    });
    crate::navop_app::refresh_keybindings(cx);
}

pub(crate) fn render_current_shortcuts(
    state: &App,
    target: &ToolShortcutTarget,
) -> Option<gpui::AnyElement> {
    let shortcuts = current_shortcuts(state, target);
    if shortcuts.is_empty() {
        return None;
    }
    Some(
        h_flex()
            .gap_1()
            .children(shortcuts.into_iter().filter_map(|shortcut| {
                one_core::keybindings::parse_shortcut_sequence(&shortcut)
                    .map(|steps| render_shortcut_sequence(&steps, state))
            }))
            .into_any_element(),
    )
}

fn render_shortcut_sequence(steps: &[Keystroke], cx: &App) -> gpui::AnyElement {
    let mut children: Vec<gpui::AnyElement> = Vec::with_capacity(steps.len() * 2);
    for (index, keystroke) in steps.iter().enumerate() {
        if index > 0 {
            children.push(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("›")
                    .into_any_element(),
            );
        }
        children.push(Kbd::new(keystroke.clone()).into_any_element());
    }
    h_flex()
        .gap_1()
        .items_center()
        .children(children)
        .into_any_element()
}

pub(crate) fn render_capture(
    state: &Entity<ToolShortcutCaptureState>,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let snapshot = state.read(cx);
    snapshot.active_target.as_ref()?;
    let invalid = snapshot.invalid_capture;
    let focus_handle = snapshot.focus_handle.clone();
    let capture_state = state.clone();
    Some(
        h_flex()
            .w_full()
            .mb_4()
            .gap_2()
            .items_center()
            .track_focus(&focus_handle)
            .on_key_down(move |event, window, cx| {
                capture_shortcut(event, &capture_state, window, cx);
            })
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if invalid {
                        cx.theme().danger
                    } else {
                        cx.theme().border
                    })
                    .text_sm()
                    .text_color(if invalid {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(if invalid {
                        t!("Settings.Shortcuts.invalid_hotkey").to_string()
                    } else {
                        t!("Home.toolbox_shortcut_press").to_string()
                    }),
            )
            .child(
                Button::new("cancel-toolbox-shortcut-capture")
                    .label(t!("Common.cancel").to_string())
                    .ghost()
                    .xsmall()
                    .on_click({
                        let state = state.clone();
                        move |_, _, cx| clear_capture(&state, cx)
                    }),
            )
            .into_any_element(),
    )
}

fn capture_shortcut(
    event: &KeyDownEvent,
    state: &Entity<ToolShortcutCaptureState>,
    window: &mut Window,
    cx: &mut App,
) {
    window.prevent_default();
    cx.stop_propagation();
    if event.keystroke.key == "escape" {
        clear_capture(state, cx);
        return;
    }
    let Some(spec) = shortcut_spec(&event.keystroke) else {
        return;
    };
    if Keystroke::parse_with_os(&spec, one_core::keybindings::current_os()).is_err() {
        state.update(cx, |state, cx| {
            state.invalid_capture = true;
            cx.notify();
        });
        return;
    }
    let Some(target) = state.read(cx).active_target.clone() else {
        return;
    };
    let keystroke = Keystroke::parse_with_os(&spec, one_core::keybindings::current_os())
        .expect("shortcut_spec 已验证快捷键");
    if !is_shortcut_available(AppSettings::global(cx), &target, &keystroke) {
        state.update(cx, |state, cx| {
            state.invalid_capture = true;
            cx.notify();
        });
        return;
    }
    save_shortcut(&target, spec, cx);
    clear_capture(state, cx);
}

pub(crate) fn is_shortcut_available(
    settings: &AppSettings,
    target: &ToolShortcutTarget,
    keystroke: &Keystroke,
) -> bool {
    let target_id = action_id(target);
    let reserved = if cfg!(target_os = "macos") {
        &["shift-escape", "cmd-w", "cmd-shift-w"][..]
    } else {
        &["shift-escape", "ctrl-shift-w", "ctrl-f4", "alt-shift-w"][..]
    };
    reserved.iter().all(|spec| {
        Keystroke::parse_with_os(spec, one_core::keybindings::current_os())
            .map_or(true, |candidate| candidate != *keystroke)
    }) && settings.custom_keybindings.iter().all(|(action, specs)| {
        action == &target_id
            || specs.iter().all(|spec| {
                Keystroke::parse_with_os(spec, one_core::keybindings::current_os())
                    .map_or(true, |candidate| candidate != *keystroke)
            })
    })
}

fn save_shortcut(target: &ToolShortcutTarget, spec: String, cx: &mut App) {
    let id = action_id(target);
    AppSettings::update_and_save(cx, |settings| {
        settings.custom_keybindings.insert(id, vec![spec]);
    });
    crate::navop_app::refresh_keybindings(cx);
}

fn clear_capture(state: &Entity<ToolShortcutCaptureState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.active_target = None;
        state.invalid_capture = false;
        cx.notify();
    });
}

pub(super) fn shortcut_spec(keystroke: &Keystroke) -> Option<String> {
    let key = keystroke.key.as_str();
    if matches!(
        key,
        "ctrl" | "control" | "alt" | "shift" | "cmd" | "win" | "platform" | "fn" | "function"
    ) {
        return None;
    }
    let mut tokens = Vec::with_capacity(5);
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

pub(crate) fn open_from_shortcut(action: &OpenToolShortcut, cx: &mut App) {
    let Some(active_window) = cx.active_window() else {
        return;
    };
    let Some(home) = cx.try_global::<crate::navop_app::GlobalHomePage>() else {
        return;
    };
    let home = home.home_page.clone();
    let target = action.target.clone();
    cx.defer(move |cx| {
        let _ = active_window.update(cx, |_, window, cx| match target {
            ToolShortcutTarget::Builtin(id) => {
                let application = super::registered_tools(cx)
                    .into_iter()
                    .find(|tool| tool.id == id)
                    .map(|tool| {
                        let super::ToolLaunch::OpenTab(application) = tool.launch;
                        application
                    });
                if let Some(application) = application {
                    home.update(cx, |home, cx| {
                        home.open_navigation_application_in_new_tab(application, window, cx);
                    });
                }
            }
            ToolShortcutTarget::Extension(id) => {
                extension_view::open_shell_app(&id, None, window, cx);
            }
        });
    });
}
