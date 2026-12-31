use gpui::{App, Entity, FocusHandle, KeyDownEvent, Window};
use one_core::keybindings::{
    MAX_SHORTCUT_SEQUENCE_STEPS, normalize_shortcut_spec, push_shortcut_spec, remove_shortcut_spec,
    shortcut_spec_from_keystroke,
};
use one_core::settings::AppSettings;

#[derive(Clone)]
pub(super) struct NotesShortcutCaptureState {
    pub active_command_id: Option<String>,
    pub pending_steps: Vec<String>,
    pub invalid_capture: bool,
    pub focus_handle: FocusHandle,
}

impl NotesShortcutCaptureState {
    pub fn new(cx: &mut App) -> Self {
        Self {
            active_command_id: None,
            pending_steps: Vec::new(),
            invalid_capture: false,
            focus_handle: cx.focus_handle(),
        }
    }
}

pub(super) struct NotesShortcutCapture {
    command_id: String,
    state: Entity<NotesShortcutCaptureState>,
}

impl NotesShortcutCapture {
    pub fn new(command_id: String, state: Entity<NotesShortcutCaptureState>) -> Self {
        Self { command_id, state }
    }

    pub fn handle(&self, event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
        window.prevent_default();
        cx.stop_propagation();
        let keystroke = &event.keystroke;
        let plain = !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
            && !keystroke.modifiers.platform;
        if plain && keystroke.key == "escape" {
            clear_capture(&self.state, cx);
            return;
        }
        if plain && keystroke.key == "enter" {
            let steps = self.state.read(cx).pending_steps.clone();
            if steps.is_empty() {
                return;
            }
            let Some(spec) = normalize_shortcut_spec(&steps.join(" ")) else {
                mark_invalid(&self.state, cx);
                return;
            };
            save_shortcut(&self.command_id, &spec, cx);
            clear_capture(&self.state, cx);
            return;
        }
        if plain && keystroke.key == "backspace" && !self.state.read(cx).pending_steps.is_empty() {
            self.state.update(cx, |state, cx| {
                state.pending_steps.pop();
                state.invalid_capture = false;
                cx.notify();
            });
            return;
        }
        let Some(spec) = shortcut_spec_from_keystroke(keystroke) else {
            return;
        };
        self.state.update(cx, |state, cx| {
            if state.pending_steps.len() >= MAX_SHORTCUT_SEQUENCE_STEPS {
                state.invalid_capture = true;
            } else {
                state.pending_steps.push(spec);
                state.invalid_capture = false;
            }
            cx.notify();
        });
    }
}

pub(super) fn reset_shortcut(command_id: &str, cx: &mut App) {
    AppSettings::update_and_save(cx, |settings| {
        settings.custom_keybindings.remove(command_id);
    });
    crate::navop_app::refresh_keybindings(cx);
}

pub(super) fn clear_shortcut(command_id: &str, cx: &mut App) {
    AppSettings::update_and_save(cx, |settings| {
        settings
            .custom_keybindings
            .insert(command_id.to_string(), Vec::new());
    });
    crate::navop_app::refresh_keybindings(cx);
}

pub(super) fn remove_shortcut(command_id: &str, spec: &str, cx: &mut App) {
    let specs = remove_shortcut_spec(&current_specs(command_id, cx), spec);
    AppSettings::update_and_save(cx, |settings| {
        settings
            .custom_keybindings
            .insert(command_id.to_string(), specs);
    });
    crate::navop_app::refresh_keybindings(cx);
}

pub(super) fn clear_capture(state: &Entity<NotesShortcutCaptureState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.active_command_id = None;
        state.pending_steps.clear();
        state.invalid_capture = false;
        cx.notify();
    });
}

fn save_shortcut(command_id: &str, spec: &str, cx: &mut App) {
    let specs = push_shortcut_spec(&current_specs(command_id, cx), spec);
    AppSettings::update_and_save(cx, |settings| {
        settings
            .custom_keybindings
            .insert(command_id.to_string(), specs);
    });
    crate::navop_app::refresh_keybindings(cx);
}

fn current_specs(command_id: &str, cx: &App) -> Vec<String> {
    if let Some(specs) = AppSettings::global(cx).custom_keybindings.get(command_id) {
        return specs.clone();
    }
    notes::shortcut_descriptors()
        .into_iter()
        .find(|descriptor| descriptor.command_id == command_id)
        .map(|descriptor| descriptor.default_keys)
        .unwrap_or_default()
}

fn mark_invalid(state: &Entity<NotesShortcutCaptureState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.invalid_capture = true;
        cx.notify();
    });
}
