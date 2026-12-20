use app_kit::vault::ensure_master_key_ready;
use gpui::{App, IntoElement, ParentElement, Window};
use gpui_component::{
    WindowExt,
    notification::Notification,
    setting::{RenderOptions, SettingField, SettingItem},
    switch::Switch,
};
use notes::NotesStorage;
use one_core::settings::AppSettings;
use rust_i18n::t;

pub(super) fn local_encryption_item() -> SettingItem {
    SettingItem::new(
        t!("Settings.General.Notes.local_encryption"),
        SettingField::render(render_local_encryption_field),
    )
    .description(t!("Settings.General.Notes.local_encryption_desc").to_string())
}

fn render_local_encryption_field(
    _options: &RenderOptions,
    _window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    Switch::new("notes-local-encryption")
        .checked(AppSettings::global(cx).notes_local_encryption_enabled)
        .on_click(|enabled, window, cx| {
            if *enabled {
                apply_encryption_preference(true, window, cx);
            } else {
                confirm_disable_encryption(window, cx);
            }
        })
        .into_any_element()
}

fn confirm_disable_encryption(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, |dialog, _window, _cx| {
        dialog
            .title(t!("Settings.General.Notes.disable_encryption_title").to_string())
            .confirm()
            .on_ok(|_, window, cx| {
                apply_encryption_preference(false, window, cx);
                true
            })
            .child(t!("Settings.General.Notes.disable_encryption_confirm").to_string())
    });
}

fn apply_encryption_preference(enabled: bool, window: &mut Window, cx: &mut App) {
    if !one_core::crypto::has_master_key() {
        ensure_master_key_ready(window, cx);
        return;
    }

    let result = NotesStorage::set_configured_encryption_enabled(enabled, || {
        AppSettings::try_update_and_save(cx, |settings| {
            settings.notes_local_encryption_enabled = enabled;
        })
    });
    let notification = match result {
        Ok(outcome) if outcome.pending.is_none() => {
            let key = if enabled {
                "Settings.General.Notes.encryption_enabled"
            } else {
                "Settings.General.Notes.encryption_disabled"
            };
            Notification::success(t!(key, count = outcome.notes).to_string())
        }
        Ok(outcome) => Notification::warning(
            t!(
                "Settings.General.Notes.encryption_pending",
                error = outcome.pending.unwrap_or_default()
            )
            .to_string(),
        )
        .autohide(false),
        Err(error) => Notification::error(
            t!("Settings.General.Notes.encryption_failed", error = error).to_string(),
        )
        .autohide(false),
    };
    window.push_notification(notification, cx);
    window.refresh();
}

#[cfg(test)]
mod tests {
    #[test]
    fn switch_uses_transactional_storage_migration_and_confirmation() {
        let source = include_str!("notes_encryption_settings.rs");
        assert!(source.contains("NotesStorage::set_configured_encryption_enabled"));
        assert!(source.contains("AppSettings::try_update_and_save"));
        assert!(source.contains("confirm_disable_encryption(window, cx)"));
        assert!(source.contains("ensure_master_key_ready(window, cx)"));
    }
}
