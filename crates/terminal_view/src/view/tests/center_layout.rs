use super::super::render_layout::{CenterPrimaryContent, center_primary_content};

#[test]
fn local_workspace_editor_keeps_priority_over_remote_tabs() {
    for local_terminal_active in [false, true] {
        for remote_terminal_active in [false, true] {
            let expected = if local_terminal_active {
                CenterPrimaryContent::EmbeddedWorkspaceTerminal
            } else {
                CenterPrimaryContent::WorkspaceEditor
            };
            assert_eq!(
                center_primary_content(true, local_terminal_active, true, remote_terminal_active),
                expected
            );
        }
    }
    assert_eq!(
        center_primary_content(true, false, false, false),
        CenterPrimaryContent::WorkspaceEditor
    );
}

#[test]
fn open_remote_files_select_file_or_embedded_terminal_without_losing_tabs() {
    assert_eq!(
        center_primary_content(false, false, true, false),
        CenterPrimaryContent::RemoteFileEditor
    );
    assert_eq!(
        center_primary_content(false, false, true, true),
        CenterPrimaryContent::EmbeddedTerminal
    );
}

#[test]
fn closing_last_file_restores_plain_terminal() {
    assert_eq!(
        center_primary_content(false, false, false, false),
        CenterPrimaryContent::Terminal
    );
    for stale_terminal_active in [false, true] {
        assert_eq!(
            center_primary_content(false, stale_terminal_active, false, stale_terminal_active),
            CenterPrimaryContent::Terminal,
            "stale terminal selection must not leave an empty tab bar"
        );
    }
}
