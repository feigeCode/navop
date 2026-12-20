use super::reuse_tests::{add_named_tab, client, empty_editor};
use super::*;

fn embedded_editor() -> RemoteFileEditorWindow {
    let mut editor = empty_editor();
    editor.embedded = true;
    editor
}

fn load_code_tab(
    view: &mut RemoteFileEditorWindow,
    tab_id: u64,
    remote_path: &str,
    text: &str,
    window: &mut Window,
    cx: &mut Context<RemoteFileEditorWindow>,
) {
    view.apply_loaded_file(
        tab_id,
        remote_path,
        LoadedFile {
            text: text.into(),
            policy: FilePolicy {
                mode: EditorMode::Code,
                is_large_file: false,
            },
            file_size: text.len(),
            language: "plain".into(),
        },
        window,
        cx,
    );
}

#[gpui::test]
fn embedded_terminal_tab_is_first_and_requested_file_becomes_active(cx: &mut gpui::TestAppContext) {
    let _guard = diagnostics::GAUGE_LOCK.lock().unwrap();
    diagnostics::wait_for_clean_editor_gauges();
    let cx = cx.add_empty_window();
    let view = cx.new(|_| embedded_editor());
    view.update_in(cx, |view, window, cx| {
        let client = client();
        add_named_tab(view, "/tmp/a.rs", client.clone());
        add_named_tab(view, "/tmp/b.conf", client.clone());
        view.active_tab = 1;
        assert_eq!(view.selected_tab_index(), 2);

        view.switch_tab(0, window, cx);
        assert!(view.is_terminal_active());
        assert_eq!(view.selected_tab_index(), 0);
        assert_eq!(view.tabs.len(), 2);

        view.switch_tab(1, window, cx);
        assert!(!view.is_terminal_active());
        assert_eq!(view.active_tab, 0);
        assert_eq!(view.selected_tab_index(), 1);

        view.switch_tab(0, window, cx);
        view.open_or_focus_tab(
            "/tmp/b.conf".into(),
            client,
            RemoteMutationCallback::new(|_| {}),
            window,
            cx,
        );
        assert!(!view.is_terminal_active());
        assert_eq!(view.active_tab, 1);
        assert_eq!(view.selected_tab_index(), 2);
    });
    drop(view);
    cx.run_until_parked();
}

#[gpui::test]
fn switching_to_terminal_preserves_file_text_cursor_and_editor_identity(
    cx: &mut gpui::TestAppContext,
) {
    let _guard = diagnostics::GAUGE_LOCK.lock().unwrap();
    diagnostics::wait_for_clean_editor_gauges();
    let cx = cx.add_empty_window();
    let view = cx.new(|_| embedded_editor());
    view.update_in(cx, |view, window, cx| {
        let first = add_named_tab(view, "/tmp/a.rs", client());
        let second = add_named_tab(view, "/tmp/b.conf", client());
        load_code_tab(view, first, "/tmp/a.rs", "first", window, cx);
        load_code_tab(view, second, "/tmp/b.conf", "original", window, cx);
        view.active_tab = 1;
        let editor = view.tabs[1].editor.clone().unwrap();
        editor.update(cx, |state, cx| {
            state.set_value("draft text", window, cx);
            state.set_selected_range(2..5, cx);
        });

        view.switch_tab(0, window, cx);

        assert!(view.is_terminal_active());
        assert_eq!(view.tabs.len(), 2);
        assert!(view.tabs[1].editor.as_ref().unwrap() == &editor);
        assert_eq!(editor.read(cx).text(), "draft text");
        assert_eq!(editor.read(cx).selected_range(), 2..5);
        assert!(view.is_tab_dirty(1, cx));

        view.switch_tab(2, window, cx);
        assert!(!view.is_terminal_active());
        assert_eq!(view.active_tab, 1);
        assert!(view.tabs[1].editor.as_ref().unwrap() == &editor);
        assert_eq!(editor.read(cx).text(), "draft text");
        assert_eq!(editor.read(cx).selected_range(), 2..5);
    });
    drop(view);
    cx.run_until_parked();
}

#[gpui::test]
fn closing_files_from_terminal_keeps_terminal_until_the_last_file_closes(
    cx: &mut gpui::TestAppContext,
) {
    let _guard = diagnostics::GAUGE_LOCK.lock().unwrap();
    diagnostics::wait_for_clean_editor_gauges();
    let cx = cx.add_empty_window();
    let view = cx.new(|_| embedded_editor());
    view.update_in(cx, |view, window, cx| {
        add_named_tab(view, "/tmp/a.rs", client());
        add_named_tab(view, "/tmp/b.conf", client());
        view.active_tab = 1;
        view.switch_tab(0, window, cx);

        view.close_clean_tab(1, window, cx);
        assert!(view.is_terminal_active());
        assert_eq!(view.tabs.len(), 1);
        assert_eq!(view.tabs[0].remote_path, "/tmp/a.rs");

        view.close_clean_tab(0, window, cx);
        assert!(!view.has_open_tabs());
        assert!(!view.is_terminal_active());
        assert_eq!(view.active_tab, 0);
    });
    drop(view);
    cx.run_until_parked();
}

#[gpui::test]
fn terminal_selection_keeps_unsaved_close_confirmation_intact(cx: &mut gpui::TestAppContext) {
    let _guard = diagnostics::GAUGE_LOCK.lock().unwrap();
    diagnostics::wait_for_clean_editor_gauges();
    let cx = cx.add_empty_window();
    let view = cx.new(|_| embedded_editor());
    view.update_in(cx, |view, window, cx| {
        let tab = add_named_tab(view, "/tmp/a.rs", client());
        load_code_tab(view, tab, "/tmp/a.rs", "original", window, cx);
        let editor = view.tabs[0].editor.clone().unwrap();
        editor.update(cx, |state, cx| state.set_value("draft", window, cx));
        view.switch_tab(0, window, cx);
        view.request_close_tab(0, window, cx);
        assert!(view.close_prompt_open);
        assert_eq!(
            view.pending_close_action,
            Some(PendingCloseAction::Tab(tab))
        );
    });

    cx.simulate_prompt_answer(&t!("RemoteFileEditor.action.cancel"));
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| {
        assert!(view.is_terminal_active());
        assert_eq!(view.tabs.len(), 1);
        assert_eq!(
            view.tabs[0].editor.as_ref().unwrap().read(cx).text(),
            "draft"
        );
        view.request_close_tab(0, window, cx);
    });
    cx.simulate_prompt_answer(&t!("RemoteFileEditor.action.discard"));
    cx.run_until_parked();
    view.update(cx, |view, _| {
        assert!(!view.has_open_tabs());
        assert!(!view.is_terminal_active());
    });
    drop(view);
    cx.run_until_parked();
}

#[gpui::test]
fn terminal_render_keeps_unified_tabs_and_unmounts_only_the_editor_body(
    cx: &mut gpui::TestAppContext,
) {
    let _guard = diagnostics::GAUGE_LOCK.lock().unwrap();
    diagnostics::wait_for_clean_editor_gauges();
    cx.update(gpui_component::init);
    let (view, visual) = cx.add_window_view(|_, _| embedded_editor());
    view.update_in(visual, |view, window, cx| {
        add_named_tab(view, "/tmp/a.rs", client());
        view.switch_tab(0, window, cx);
    });
    for _ in 0..2 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    assert!(
        visual
            .debug_bounds("remote-file-editor-terminal-tabs")
            .is_some()
    );
    assert!(visual.debug_bounds("remote-file-editor-content").is_none());

    view.update_in(visual, |view, window, cx| view.switch_tab(1, window, cx));
    for _ in 0..2 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    assert!(
        visual
            .debug_bounds("remote-file-editor-terminal-tabs")
            .is_none()
    );
    assert!(visual.debug_bounds("remote-file-editor-content").is_some());
    view.update_in(visual, |view, window, cx| {
        view.close_clean_tab(0, window, cx);
    });
    visual.update(|window, _| window.remove_window());
    drop(view);
    visual.cx.update(|_| {});
    visual.run_until_parked();
    diagnostics::wait_for_clean_editor_gauges();
}

#[test]
fn editor_tabs_use_a_content_surface_distinct_from_window_tabs() {
    let source = include_str!("editor_window.rs");
    let tabs = source
        .split("fn render_tabs")
        .nth(1)
        .and_then(|source| source.split("fn render_toolbar").next())
        .expect("remote editor tab renderer should exist");

    assert!(tabs.contains(".underline()"));
    assert!(tabs.contains(".bg(cx.theme().background)"));
    assert!(
        !tabs.contains(".bg(cx.theme().tab_bar)"),
        "远程文件子 Tab 不得复用顶部主 Tab 的底色"
    );
}

#[gpui::test]
fn floating_window_keeps_file_only_tab_indices(cx: &mut gpui::TestAppContext) {
    let _guard = diagnostics::GAUGE_LOCK.lock().unwrap();
    diagnostics::wait_for_clean_editor_gauges();
    let cx = cx.add_empty_window();
    let view = cx.new(|_| empty_editor());
    view.update_in(cx, |view, window, cx| {
        add_named_tab(view, "/tmp/a.rs", client());
        add_named_tab(view, "/tmp/b.conf", client());
        view.active_tab = 1;

        view.switch_tab(0, window, cx);
        assert!(!view.is_terminal_active());
        assert_eq!(view.active_tab, 0);
        assert_eq!(view.selected_tab_index(), 0);

        view.switch_tab(1, window, cx);
        assert_eq!(view.active_tab, 1);
        assert_eq!(view.selected_tab_index(), 1);
        assert_eq!(view.tabs.len(), 2);
    });
    drop(view);
    cx.run_until_parked();
}
