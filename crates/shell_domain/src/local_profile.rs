use std::collections::HashMap;

use domain_api::TerminalProfileDescriptor;
use one_core::settings::{AppSettings, LocalTerminalProfileKind};
use terminal::LocalConfig;

const PROFILE_KIND: &str = "terminal.profile_kind";
const CUSTOM_PROFILE_ID: &str = "terminal.custom_profile_id";
// Missing key = legacy local tab. Empty value = follow the default WSL distribution.
const WSL_DISTRO: &str = "terminal.wsl_distribution";

pub(super) fn snapshot_metadata(
    kind: LocalTerminalProfileKind,
    descriptor: Option<&TerminalProfileDescriptor>,
    settings: &AppSettings,
) -> HashMap<String, String> {
    let mut metadata = HashMap::from([(PROFILE_KIND.into(), kind.as_str().into())]);
    match kind {
        LocalTerminalProfileKind::Wsl => {
            let distro = descriptor
                .and_then(|profile| profile.id.as_deref())
                .unwrap_or_default();
            metadata.insert(WSL_DISTRO.into(), distro.into());
        }
        LocalTerminalProfileKind::Custom => {
            let id = descriptor
                .and_then(|profile| profile.id.clone())
                .or_else(|| {
                    settings
                        .local_terminal_profile
                        .selected_custom_profile()
                        .map(|profile| profile.id)
                });
            if let Some(id) = id {
                metadata.insert(CUSTOM_PROFILE_ID.into(), id);
            }
        }
        _ => {}
    }
    metadata
}

pub(super) fn restored_local(
    settings: &AppSettings,
    metadata: &HashMap<String, String>,
) -> Option<(LocalConfig, Option<String>)> {
    let Some(kind) = metadata.get(PROFILE_KIND) else {
        return restore_legacy_local(settings, metadata.get(WSL_DISTRO).map(String::as_str));
    };
    match parse_profile_kind(kind)? {
        LocalTerminalProfileKind::Wsl => restore_wsl(
            settings,
            metadata
                .get(WSL_DISTRO)
                .map(String::as_str)
                .unwrap_or_default(),
        ),
        LocalTerminalProfileKind::Custom => {
            restore_custom(settings, metadata.get(CUSTOM_PROFILE_ID)?)
        }
        kind => Some((
            terminal::local_config_from_settings_with_profile(settings, kind, None).ok()?,
            crate::local_terminal_kind_title(kind),
        )),
    }
}

fn restore_legacy_local(
    settings: &AppSettings,
    distro: Option<&str>,
) -> Option<(LocalConfig, Option<String>)> {
    match distro {
        None => Some((
            terminal::local_config_from_settings(settings, None).ok()?,
            None,
        )),
        Some(distro) => restore_wsl(settings, distro),
    }
}

fn restore_wsl(settings: &AppSettings, distro: &str) -> Option<(LocalConfig, Option<String>)> {
    if !cfg!(windows) {
        return None;
    }
    match distro {
        "" => Some((
            terminal::local_config_from_settings_with_profile(
                settings,
                LocalTerminalProfileKind::Wsl,
                None,
            )
            .ok()?,
            Some("WSL".into()),
        )),
        name => Some((
            terminal::local_config_for_wsl_distro(name).ok()?,
            Some(name.into()),
        )),
    }
}

fn restore_custom(settings: &AppSettings, id: &str) -> Option<(LocalConfig, Option<String>)> {
    let profile = settings
        .local_terminal_profile
        .effective_custom_profiles()
        .into_iter()
        .find(|profile| profile.id == id)?;
    let title = (!profile.name.trim().is_empty()).then(|| profile.name.trim().to_string());
    let config = terminal::local_config_from_custom_profile(&profile, None).ok()?;
    Some((config, title))
}

fn parse_profile_kind(value: &str) -> Option<LocalTerminalProfileKind> {
    match value {
        "system" => Some(LocalTerminalProfileKind::System),
        "zsh" => Some(LocalTerminalProfileKind::Zsh),
        "bash" => Some(LocalTerminalProfileKind::Bash),
        "fish" => Some(LocalTerminalProfileKind::Fish),
        "nushell" => Some(LocalTerminalProfileKind::Nushell),
        "powershell" => Some(LocalTerminalProfileKind::PowerShell),
        "cmd" => Some(LocalTerminalProfileKind::Cmd),
        "wsl" => Some(LocalTerminalProfileKind::Wsl),
        "git_bash" => Some(LocalTerminalProfileKind::GitBash),
        "custom" => Some(LocalTerminalProfileKind::Custom),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain_api::TerminalProfileKind;
    use one_core::settings::LocalTerminalCustomProfile;

    fn custom_profile(id: &str, name: &str, command: &str) -> LocalTerminalCustomProfile {
        LocalTerminalCustomProfile {
            id: id.into(),
            name: name.into(),
            command: command.into(),
        }
    }

    fn settings_with_ps7_and_default_other() -> AppSettings {
        let mut settings = AppSettings::default();
        settings.local_terminal_profile.kind = LocalTerminalProfileKind::PowerShell;
        settings.local_terminal_profile.custom_profiles = vec![
            custom_profile("ps7", "PS7", "pwsh -NoLogo"),
            custom_profile("other", "Other", "other-shell --other"),
        ];
        settings.local_terminal_profile.default_custom_profile_id = Some("other".into());
        settings
    }

    #[test]
    fn custom_profile_round_trip_uses_saved_id_not_current_default() {
        let settings = settings_with_ps7_and_default_other();
        let descriptor = TerminalProfileDescriptor {
            kind: TerminalProfileKind::Custom,
            id: Some("ps7".into()),
        };

        let metadata = snapshot_metadata(
            LocalTerminalProfileKind::Custom,
            Some(&descriptor),
            &settings,
        );
        let (config, title) = restored_local(&settings, &metadata).unwrap();

        assert_eq!(config.shell.as_deref(), Some("pwsh"));
        assert_eq!(config.args, ["-NoLogo"]);
        assert_eq!(title.as_deref(), Some("PS7"));
    }

    #[test]
    fn default_custom_profile_id_is_captured_when_intent_has_no_descriptor() {
        let mut settings = settings_with_ps7_and_default_other();
        settings.local_terminal_profile.kind = LocalTerminalProfileKind::Custom;

        let metadata = snapshot_metadata(LocalTerminalProfileKind::Custom, None, &settings);
        let (config, title) = restored_local(&settings, &metadata).unwrap();

        assert_eq!(
            metadata.get(CUSTOM_PROFILE_ID).map(String::as_str),
            Some("other")
        );
        assert_eq!(config.shell.as_deref(), Some("other-shell"));
        assert_eq!(config.args, ["--other"]);
        assert_eq!(title.as_deref(), Some("Other"));
    }

    #[test]
    fn saved_builtin_profile_does_not_inherit_current_custom_default() {
        let mut settings = settings_with_ps7_and_default_other();
        settings.local_terminal_profile.kind = LocalTerminalProfileKind::Custom;
        let metadata = snapshot_metadata(LocalTerminalProfileKind::PowerShell, None, &settings);

        let (config, title) = restored_local(&settings, &metadata).unwrap();

        assert_ne!(config.shell.as_deref(), Some("other-shell"));
        assert!(config.args.is_empty());
        assert_eq!(title.as_deref(), Some("PowerShell"));
    }

    #[test]
    fn wsl_snapshot_preserves_selected_distribution_and_kind() {
        let settings = AppSettings::default();
        let descriptor = TerminalProfileDescriptor {
            kind: TerminalProfileKind::Wsl,
            id: Some("Ubuntu".into()),
        };

        let metadata =
            snapshot_metadata(LocalTerminalProfileKind::Wsl, Some(&descriptor), &settings);

        assert_eq!(metadata.get(PROFILE_KIND).map(String::as_str), Some("wsl"));
        assert_eq!(metadata.get(WSL_DISTRO).map(String::as_str), Some("Ubuntu"));
    }

    #[test]
    fn missing_or_invalid_saved_custom_profile_is_not_replaced_by_default() {
        let settings = settings_with_ps7_and_default_other();
        let metadata = HashMap::from([
            (PROFILE_KIND.into(), "custom".into()),
            (CUSTOM_PROFILE_ID.into(), "deleted".into()),
        ]);
        assert!(restored_local(&settings, &metadata).is_none());

        let invalid = HashMap::from([(PROFILE_KIND.into(), "unknown".into())]);
        assert!(restored_local(&settings, &invalid).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn legacy_wsl_snapshot_still_ignores_default_windows_shell() {
        let settings = AppSettings::default();
        let ubuntu = HashMap::from([(WSL_DISTRO.into(), "Ubuntu".into())]);
        let (config, title) = restored_local(&settings, &ubuntu).unwrap();
        assert_eq!(title.as_deref(), Some("Ubuntu"));
        assert_eq!(config.args, ["--distribution", "Ubuntu", "--cd", "~"]);

        let default = HashMap::from([(WSL_DISTRO.into(), String::new())]);
        let (config, _) = restored_local(&settings, &default).unwrap();
        assert!(config.shell.unwrap().ends_with("wsl.exe"));
        assert_eq!(config.args, ["--cd", "~"]);
        assert!(
            restored_local(&settings, &HashMap::new())
                .unwrap()
                .0
                .shell
                .is_none()
        );
    }
}
