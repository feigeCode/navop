rust_i18n::i18n!("locales", fallback = "en");

mod actions;
mod card_view;
mod cards;
mod chips;
mod detail_dialog;
mod grid;
mod host;
mod lists;
mod model;
mod offline_package_dialog;
mod permissions;
mod render;
mod shell;
mod state;
mod status_message;
mod view;

pub use host::ExtensionViewHost;
pub use model::{
    DownloadedMarketplaceExtension, ExtensionKind, ExtensionSummary, MarketplaceEntry,
    MarketplaceInstallOutcome, MarketplaceInstallState, PermissionReviewModel, ShellAppSummary,
    filter_installed, filter_marketplace, filter_updatable_marketplace,
    marketplace_entry_install_id, marketplace_install_state,
};
pub use shell::{
    ShellAppOpener, close_shell_extension, finish_shell_extension, open_shell_app,
    open_shell_app_in_container, open_shell_app_in_new_tab, open_shell_app_with_context,
    register_shell_app_opener,
};
pub use view::{ExtensionManagerMode, ExtensionManagerView};

#[cfg(test)]
mod composite_marketplace_tests;
#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        ExtensionKind, ExtensionSummary, MarketplaceEntry, MarketplaceInstallState,
        ShellAppSummary, filter_installed, filter_marketplace, filter_updatable_marketplace,
        marketplace_install_state,
    };

    #[test]
    fn marketplace_state_marks_matching_extension_installed() {
        let installed = vec![summary(
            ExtensionKind::Composite,
            "com.example.tools",
            "1.2.0",
        )];
        let entry = marketplace_entry(ExtensionKind::Composite, "com.example.tools", "1.2.0");

        let state = marketplace_install_state(&installed, &entry);

        assert_eq!(MarketplaceInstallState::Installed, state);
    }

    #[test]
    fn extension_summary_tracks_shell_app() {
        let summary = summary(ExtensionKind::Composite, "search", "1.0.0")
            .with_shell_app(Some(ShellAppSummary::new("Explorer")));

        assert_eq!("Explorer", summary.shell_app.expect("shell app").title);
    }

    #[test]
    fn marketplace_state_detects_newer_marketplace_version() {
        let installed = vec![summary(
            ExtensionKind::LanguageBundle,
            "tree-sitter-languages",
            "1.2.0",
        )];
        let entry = marketplace_entry(
            ExtensionKind::LanguageBundle,
            "tree-sitter-languages",
            "1.3.0",
        );

        let state = marketplace_install_state(&installed, &entry);

        assert_eq!(MarketplaceInstallState::UpdateAvailable, state);
    }

    #[test]
    fn marketplace_state_uses_name_when_entry_id_is_missing() {
        let installed = vec![summary(ExtensionKind::DatabaseDriver, "fake_pg", "0.1.0")];
        let mut entry = marketplace_entry(ExtensionKind::DatabaseDriver, "fake_pg", "0.1.0");
        entry.id.clear();

        let state = marketplace_install_state(&installed, &entry);

        assert_eq!(MarketplaceInstallState::Installed, state);
    }

    #[test]
    fn installed_filter_matches_kind_name_and_description() {
        let installed = vec![
            summary(
                ExtensionKind::LanguageBundle,
                "tree-sitter-languages",
                "1.0.0",
            )
            .with_description("Tree-sitter syntax"),
            summary(ExtensionKind::Composite, "sql-tools", "1.0.0")
                .with_description("Database helpers"),
        ];

        let filtered = filter_installed(&installed, "data", Some(ExtensionKind::Composite));

        assert_eq!(1, filtered.len());
        assert_eq!("sql-tools", filtered[0].name);
    }

    #[test]
    fn installed_filter_matches_composite_display_name() {
        let installed = vec![
            summary(
                ExtensionKind::Composite,
                "com.example.docker-tools",
                "1.0.0",
            )
            .with_display_name("Docker Tools")
            .with_description("Container helpers"),
            summary(ExtensionKind::Composite, "com.example.other", "1.0.0")
                .with_display_name("Other Tools")
                .with_description("Unrelated"),
        ];

        let filtered = filter_installed(&installed, "docker", Some(ExtensionKind::Composite));

        assert_eq!(1, filtered.len());
        assert_eq!("com.example.docker-tools", filtered[0].name);
        assert_eq!("Docker Tools", filtered[0].display_name);
    }

    #[test]
    fn marketplace_filter_matches_kind_name_and_file_extensions() {
        let mut entries = vec![
            marketplace_entry(
                ExtensionKind::LanguageBundle,
                "tree-sitter-languages",
                "1.0.0",
            ),
            marketplace_entry(ExtensionKind::DatabaseDriver, "fake_pg", "1.0.0"),
        ];
        entries[1].file_extensions = vec!["psql".to_string()];

        let filtered = filter_marketplace(&entries, "psql", Some(ExtensionKind::DatabaseDriver));

        assert_eq!(1, filtered.len());
        assert_eq!("fake_pg", filtered[0].id);
    }

    #[test]
    fn updatable_marketplace_filter_keeps_only_newer_versions() {
        let installed = vec![summary(ExtensionKind::DatabaseDriver, "fake_pg", "1.2.0")];
        let entries = vec![
            marketplace_entry(ExtensionKind::DatabaseDriver, "fake_pg", "1.3.0"),
            marketplace_entry(ExtensionKind::DatabaseDriver, "mysql", "0.1.0"),
            marketplace_entry(ExtensionKind::DatabaseDriver, "legacy", "1.2.0"),
        ];

        let filtered = filter_updatable_marketplace(&entries, &installed);

        assert_eq!(
            ["fake_pg"],
            filtered
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
                .as_slice()
        );
    }

    #[test]
    fn updatable_marketplace_filter_matches_across_kinds() {
        let installed = vec![
            summary(ExtensionKind::DatabaseDriver, "fake_pg", "1.2.0"),
            summary(ExtensionKind::RemoteDesktopProvider, "codex", "2.0.0"),
        ];
        let entries = vec![
            marketplace_entry(ExtensionKind::DatabaseDriver, "fake_pg", "1.2.0"),
            marketplace_entry(ExtensionKind::RemoteDesktopProvider, "codex", "2.1.0"),
        ];

        let filtered = filter_updatable_marketplace(&entries, &installed);

        assert_eq!(
            ["codex"],
            filtered
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>()
                .as_slice()
        );
    }

    #[test]
    fn installed_and_marketplace_filters_match_supported_languages() {
        let installed = vec![
            summary(
                ExtensionKind::LanguageBundle,
                "tree-sitter-languages",
                "1.0.0",
            )
            .with_languages(vec!["rust".to_string(), "typescript".to_string()]),
        ];
        assert_eq!(
            1,
            filter_installed(&installed, "typescript", None).len(),
            "installed language bundle should be searchable by its supported languages"
        );

        let mut entry = marketplace_entry(
            ExtensionKind::LanguageBundle,
            "tree-sitter-languages",
            "1.0.0",
        );
        entry.languages = vec!["rust".to_string()];
        assert_eq!(
            1,
            filter_marketplace(&[entry], "rust", None).len(),
            "marketplace language bundle should be searchable by its supported languages"
        );
    }

    fn summary(kind: ExtensionKind, name: &str, version: &str) -> ExtensionSummary {
        ExtensionSummary::new(kind, name, version, PathBuf::from(format!("/tmp/{name}")))
    }

    fn marketplace_entry(kind: ExtensionKind, id: &str, version: &str) -> MarketplaceEntry {
        MarketplaceEntry {
            id: id.to_string(),
            kind,
            name: id.to_string(),
            version: version.to_string(),
            description: String::new(),
            file_extensions: Vec::new(),
            languages: Vec::new(),
            required_host_version: None,
            host_compatible: true,
            asset_url: "https://example.test/ext.tar.gz".to_string(),
            sha256: None,
            fallback_asset_url: None,
            manifest_url: None,
            manifest_fallback_url: None,
            screenshots: Vec::new(),
        }
    }
}
