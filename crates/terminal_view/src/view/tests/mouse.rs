use super::*;

#[test]
fn sgr_mouse_wheel_report_maps_positive_lines_to_wheel_up() {
    assert_eq!(
        sgr_mouse_wheel_report(1, 4, 2).as_deref(),
        Some("\x1b[<64;5;3M")
    );
}
#[test]
fn sgr_mouse_wheel_report_maps_negative_lines_to_wheel_down() {
    assert_eq!(
        sgr_mouse_wheel_report(-1, 4, 2).as_deref(),
        Some("\x1b[<65;5;3M")
    );
    assert_eq!(sgr_mouse_wheel_report(0, 4, 2), None);
}

#[test]
fn mouse_reporting_enabled_accepts_legacy_click_tracking() {
    assert!(mouse_reporting_enabled(TermMode::MOUSE_REPORT_CLICK));
    assert!(mouse_reporting_enabled(TermMode::MOUSE_DRAG));
    assert!(mouse_reporting_enabled(TermMode::MOUSE_MOTION));
    assert!(!mouse_reporting_enabled(TermMode::SGR_MOUSE));
    assert!(!mouse_reporting_enabled(TermMode::empty()));
}

#[test]
fn mouse_button_report_encodes_legacy_x10_press() {
    assert_eq!(
        mouse_button_report(0, 4, 2, true, TermMode::MOUSE_REPORT_CLICK),
        Some(b"\x1b[M %#".to_vec())
    );
}

#[test]
fn mouse_button_report_encodes_legacy_x10_release() {
    assert_eq!(
        mouse_button_report(0, 5, 3, false, TermMode::MOUSE_REPORT_CLICK),
        Some(b"\x1b[M#&$".to_vec())
    );
}

#[test]
fn mouse_button_report_prefers_sgr_when_both_protocols_are_enabled() {
    let mode = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
    assert_eq!(
        mouse_button_report(0, 4, 2, true, mode),
        Some(b"\x1b[<0;5;3M".to_vec())
    );
}

#[test]
fn mouse_wheel_report_encodes_legacy_x10_wheel() {
    assert_eq!(
        mouse_wheel_report(1, 4, 2, TermMode::MOUSE_REPORT_CLICK),
        Some(b"\x1b[M`%#".to_vec())
    );
    assert_eq!(
        mouse_wheel_report(-1, 4, 2, TermMode::MOUSE_REPORT_CLICK),
        Some(b"\x1b[Ma%#".to_vec())
    );
}

#[test]
fn legacy_mouse_report_supports_utf8_coordinates() {
    let mode = TermMode::MOUSE_REPORT_CLICK | TermMode::UTF8_MOUSE;
    assert_eq!(
        mouse_button_report(0, 223, 2, true, mode),
        Some(b"\x1b[M \xc4\x80#".to_vec())
    );
    assert_eq!(
        mouse_button_report(0, 223, 2, true, TermMode::MOUSE_REPORT_CLICK),
        None
    );
}

#[test]
fn sgr_mouse_button_report_uses_capital_m_on_press() {
    // 左键按下，列 0、行 0 -> 转 1-based
    let s = sgr_mouse_button_report(0, 0, 0, true);
    assert_eq!(s, "\x1b[<0;1;1M");
}

#[test]
fn sgr_mouse_button_report_uses_lowercase_m_on_release() {
    let s = sgr_mouse_button_report(2, 9, 4, false);
    // 右键 (button=2) 释放在 1-based col=10 row=5
    assert_eq!(s, "\x1b[<2;10;5m");
}

#[test]
fn sgr_mouse_button_report_supports_modifier_encoded_buttons() {
    // 左键 + shift (4) + ctrl (16) -> button=20
    let s = sgr_mouse_button_report(20, 0, 0, true);
    assert_eq!(s, "\x1b[<20;1;1M");
}

#[test]
fn sgr_mouse_button_report_supports_drag_button_codes() {
    // 拖动事件：button + 32（xterm 拖动位）
    // 左键拖动 = 32
    let s = sgr_mouse_button_report(32, 7, 11, true);
    assert_eq!(s, "\x1b[<32;8;12M");
}

#[test]
fn mouse_button_code_maps_three_main_buttons() {
    assert_eq!(mouse_button_code(MouseButton::Left), Some(0));
    assert_eq!(mouse_button_code(MouseButton::Middle), Some(1));
    assert_eq!(mouse_button_code(MouseButton::Right), Some(2));
}

#[test]
fn encode_mouse_modifiers_packs_shift_alt_control() {
    let none = Modifiers::default();
    assert_eq!(encode_mouse_modifiers(none), 0);

    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert_eq!(encode_mouse_modifiers(shift), 4);

    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    assert_eq!(encode_mouse_modifiers(alt), 8);

    let ctrl = Modifiers {
        control: true,
        ..Default::default()
    };
    assert_eq!(encode_mouse_modifiers(ctrl), 16);

    let all = Modifiers {
        shift: true,
        alt: true,
        control: true,
        ..Default::default()
    };
    assert_eq!(encode_mouse_modifiers(all), 28);
}

#[test]
fn sgr_mouse_mode_enabled_requires_sgr_and_mouse_reporting() {
    assert!(!sgr_mouse_mode_enabled(TermMode::SGR_MOUSE));
    assert!(!sgr_mouse_mode_enabled(TermMode::MOUSE_REPORT_CLICK));
    assert!(sgr_mouse_mode_enabled(
        TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK
    ));
}

#[test]
fn sgr_mouse_motion_report_encodes_drag_and_hover() {
    let drag_mode = TermMode::SGR_MOUSE | TermMode::MOUSE_DRAG;
    assert_eq!(
        mouse_motion_report(0, 4, 2, drag_mode),
        Some(b"\x1b[<32;5;3M".to_vec())
    );
    assert_eq!(
        mouse_motion_report(1 | 16, 0, 0, drag_mode),
        Some(b"\x1b[<49;1;1M".to_vec())
    );
    let any_mode = TermMode::SGR_MOUSE | TermMode::MOUSE_MOTION;
    assert_eq!(
        mouse_motion_report(3, 1, 1, any_mode),
        Some(b"\x1b[<35;2;2M".to_vec())
    );
}

#[test]
fn mouse_motion_report_respects_tracking_mode() {
    let click_only = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
    assert_eq!(mouse_motion_report(0, 0, 0, click_only), None);
    assert_eq!(mouse_motion_report(3, 0, 0, click_only), None);

    let drag_only = TermMode::SGR_MOUSE | TermMode::MOUSE_DRAG;
    assert_eq!(mouse_motion_report(3, 0, 0, drag_only), None);

    let legacy_drag = TermMode::MOUSE_DRAG;
    assert_eq!(
        mouse_motion_report(0, 4, 2, legacy_drag),
        Some(b"\x1b[M@%#".to_vec())
    );
    let legacy_utf8 = TermMode::MOUSE_DRAG | TermMode::UTF8_MOUSE;
    assert_eq!(
        mouse_motion_report(0, 223, 2, legacy_utf8),
        Some(b"\x1b[M@\xc4\x80#".to_vec())
    );
}

#[test]
fn should_report_mouse_motion_requires_tracking_and_leaves_shift_for_selection() {
    let none = Modifiers::default();
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let drag_mode = TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
    let any_mode = TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE;
    let click_only = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;

    assert!(should_report_mouse_motion(
        Some(MouseButton::Left),
        none,
        drag_mode
    ));
    assert!(should_report_mouse_motion(
        Some(MouseButton::Left),
        none,
        any_mode
    ));
    assert!(!should_report_mouse_motion(
        Some(MouseButton::Left),
        shift,
        drag_mode
    ));
    assert!(!should_report_mouse_motion(
        Some(MouseButton::Left),
        none,
        click_only
    ));
    assert!(should_report_mouse_motion(None, none, any_mode));
    assert!(!should_report_mouse_motion(None, none, drag_mode));
    assert!(!should_report_mouse_motion(None, shift, any_mode));
}

#[test]
fn should_defer_sgr_left_press_only_for_plain_left_mouse_in_click_only_sgr_mode() {
    let mode = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
    let none = Modifiers::default();
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let control = Modifiers {
        control: true,
        ..Default::default()
    };
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    let platform = Modifiers {
        platform: true,
        ..Default::default()
    };

    assert!(should_defer_sgr_left_press(MouseButton::Left, none, mode));
    assert!(!should_defer_sgr_left_press(MouseButton::Right, none, mode));
    assert!(!should_defer_sgr_left_press(MouseButton::Left, shift, mode));
    assert!(!should_defer_sgr_left_press(
        MouseButton::Left,
        control,
        mode
    ));
    assert!(!should_defer_sgr_left_press(MouseButton::Left, alt, mode));
    assert!(!should_defer_sgr_left_press(
        MouseButton::Left,
        platform,
        mode
    ));
    assert!(!should_defer_sgr_left_press(
        MouseButton::Left,
        none,
        TermMode::default()
    ));
    assert!(!should_defer_sgr_left_press(
        MouseButton::Left,
        none,
        TermMode::SGR_MOUSE | TermMode::MOUSE_DRAG
    ));
    assert!(!should_defer_sgr_left_press(
        MouseButton::Left,
        none,
        TermMode::SGR_MOUSE | TermMode::MOUSE_MOTION
    ));
}

#[test]
fn alt_left_mouse_starts_block_selection() {
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };

    assert!(should_start_block_selection(MouseButton::Left, alt));
    assert!(!should_start_block_selection(MouseButton::Right, alt));
    assert!(!should_start_block_selection(
        MouseButton::Left,
        Modifiers::default()
    ));
}

#[test]
fn block_selection_shifts_with_scrollback_without_changing_selected_content() {
    let mut selection = BlockSelection::new(AlacPoint::new(Line(3), Column(2)));
    selection.update(AlacPoint::new(Line(7), Column(5)));

    selection.shift_lines(-4);

    assert_eq!(selection.anchor, AlacPoint::new(Line(-1), Column(2)));
    assert_eq!(selection.active, AlacPoint::new(Line(3), Column(5)));
}

#[test]
fn block_selection_text_extracts_same_columns_from_each_line() {
    let rows = vec!["alpha beta".to_string(), "bravo charlie".to_string()];
    let start = AlacPoint::new(Line(0), Column(2));
    let end = AlacPoint::new(Line(1), Column(6));

    let text = block_selection_text_from_rows(&rows, start, end);

    assert_eq!(Some("pha b\navo c".to_string()), text);
}

#[test]
fn pending_sgr_press_starts_selection_after_mouse_reaches_another_cell() {
    let start = AlacPoint::new(Line(1), Column(1));
    assert!(!should_start_selection_from_pending_sgr_press(start, start));
    assert!(should_start_selection_from_pending_sgr_press(
        start,
        AlacPoint::new(Line(1), Column(2))
    ));
    assert!(should_start_selection_from_pending_sgr_press(
        start,
        AlacPoint::new(Line(2), Column(1))
    ));
}

#[test]
fn shift_left_click_extends_existing_terminal_selection_only() {
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let none = Modifiers::default();

    assert!(should_extend_selection_on_shift_click(
        MouseButton::Left,
        shift,
        true
    ));
    assert!(!should_extend_selection_on_shift_click(
        MouseButton::Left,
        shift,
        false
    ));
    assert!(!should_extend_selection_on_shift_click(
        MouseButton::Left,
        none,
        true
    ));
    assert!(!should_extend_selection_on_shift_click(
        MouseButton::Right,
        shift,
        true
    ));
}

#[test]
fn selection_autoscroll_uses_terminal_scroll_direction_and_caps_speed() {
    let top = px(100.0);
    let bottom = px(300.0);
    let line_height = px(20.0);

    assert_eq!(
        1,
        terminal_selection_autoscroll_delta_rows(px(99.0), top, bottom, line_height)
    );
    assert_eq!(
        4,
        terminal_selection_autoscroll_delta_rows(px(0.0), top, bottom, line_height)
    );
    assert_eq!(
        -1,
        terminal_selection_autoscroll_delta_rows(px(301.0), top, bottom, line_height)
    );
    assert_eq!(
        -4,
        terminal_selection_autoscroll_delta_rows(px(500.0), top, bottom, line_height)
    );
    assert_eq!(
        0,
        terminal_selection_autoscroll_delta_rows(px(200.0), top, bottom, line_height)
    );
}

#[test]
fn playback_scroll_bypasses_live_alt_screen_and_vi_paths() {
    let source = include_str!("../scroll.rs");
    let handler = source
        .split("pub(super) fn handle_scroll")
        .nth(1)
        .and_then(|source| source.split("pub(super) fn pixel_to_point").next())
        .expect("scroll handler should exist");

    let capability = handler
        .find("let accepts_live_input = self.accepts_live_terminal_input(cx);")
        .expect("scroll routing must inspect the live input capability");
    let alt_screen = handler
        .find("if accepts_live_input && mode.contains(TermMode::ALT_SCREEN)")
        .expect("alt-screen forwarding must be live-only");
    let vi_cursor = handler
        .find("if accepts_live_input && mode.contains(TermMode::VI)")
        .expect("VI cursor scrolling must be live-only");
    let local_scrollback = handler
        .rfind("scroll_display")
        .expect("local display scrolling should remain available");

    assert!(capability < alt_screen);
    assert!(alt_screen < vi_cursor);
    assert!(vi_cursor < local_scrollback);
}

#[test]
fn playback_sgr_mode_never_defers_local_left_button_selection() {
    let source = include_str!("../mouse_down.rs");
    let handler = source
        .split("pub(super) fn handle_mouse_down")
        .nth(1)
        .and_then(|source| {
            source
                .split("pub(super) fn handle_middle_mouse_down")
                .next()
        })
        .expect("mouse-down handler should exist");

    let capability = handler
        .find("let accepts_live_input = self.accepts_live_terminal_input(cx);")
        .expect("mouse-down routing must inspect the live input capability");
    let deferred_press = handler
        .find("&& should_defer_sgr_left_press")
        .expect("pending SGR press must be restricted to live input");

    assert!(capability < deferred_press);
}

#[test]
fn link_click_is_platform_modifier_with_left_button() {
    let platform = Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Default::default()
    };

    assert!(is_link_click(MouseButton::Left, platform));
    assert!(!is_link_click(MouseButton::Right, platform));
    assert!(!is_link_click(MouseButton::Left, Modifiers::default()));
}

#[test]
fn mouse_reporting_mode_opens_links_before_forwarding_the_click() {
    let source = include_str!("../mouse_down.rs");
    let handler = source
        .split("pub(super) fn handle_mouse_down")
        .nth(1)
        .and_then(|source| source.split("fn open_link_at").next())
        .expect("mouse-down handler should exist");

    // tmux、vim 等开了鼠标报告后，平台修饰键 + 单击要先交给链接 addon，再决定是否报给 TUI。
    let link_click = handler
        .split("if mouse_reporting_enabled(mode)")
        .nth(1)
        .and_then(|rest| rest.split("self.open_link_at(").next())
        .expect("mouse-reporting mode must try to open links before reporting the click");
    assert!(link_click.contains("&& is_link_click(event.button, event.modifiers)"));

    let open_link = handler
        .find("self.open_link_at(event.position, event.modifiers, cx)")
        .expect("platform-click must go through the link addons");
    let report = handler
        .find("self.try_report_mouse_button(")
        .expect("other clicks in mouse-reporting mode must still be reported");
    assert!(open_link < report);
    assert!(handler.contains("self.mouse_state.link_press_consumed = true;"));
}

#[test]
fn link_click_release_is_not_forwarded_to_the_tui() {
    let source = include_str!("../mouse_selection.rs");
    let mouse_up = source
        .split("pub(super) fn handle_mouse_up")
        .nth(1)
        .and_then(|source| source.split("pub(super) fn handle_window_mouse_up").next())
        .expect("mouse-up handler should exist");

    let consumed = mouse_up
        .find("std::mem::take(&mut self.mouse_state.link_press_consumed)")
        .expect("a press that opened a link must not be followed by a release report");
    let release = mouse_up
        .find("self.try_report_mouse_button(")
        .expect("other releases in mouse-reporting mode must still be reported");
    assert!(consumed < release);
}

#[test]
fn mouse_reporting_paths_read_live_term_mode_instead_of_stale_snapshot() {
    for source in [
        include_str!("../mouse_down.rs"),
        include_str!("../mouse_selection.rs"),
        include_str!("../scroll.rs"),
    ] {
        assert!(
            source.contains("self.live_term_mode(cx)"),
            "mouse reporting must use the live terminal mode"
        );
        assert!(
            !source.contains("self.terminal_frame_snapshot.mode"),
            "mouse reporting must not trust the stale render-frame mode"
        );
    }
}
