#[test]
fn rendered_frame_uses_a_parent_bounded_canvas_without_intrinsic_image_layout() {
    let source = include_str!("render.rs").replace("\r\n", "\n");

    let canvas_start = source
        .find("fn remote_desktop_frame_canvas")
        .expect("remote desktop frame canvas");
    let canvas_end = source[canvas_start..]
        .find("impl Focusable for RemoteDesktopView")
        .map(|offset| canvas_start + offset)
        .expect("remote desktop view implementation");
    let canvas = &source[canvas_start..canvas_end];

    assert!(canvas.contains("canvas("));
    assert!(
        !canvas.contains("window.handle_input("),
        "remote desktops must not register the local platform IME"
    );
    assert!(canvas.contains("window.update_dynamic_texture("));
    assert_eq!(
        1,
        canvas.matches("window.paint_dynamic_texture(").count(),
        "the framebuffer must be painted as one dynamic texture"
    );
    assert!(
        canvas.matches("window.paint_image(").count() == 1,
        "only the remote cursor should use the RenderImage paint path"
    );
    assert!(!canvas.contains("for tile in frame.tiles()"));
    assert!(canvas.contains(".absolute()"));
    assert!(canvas.contains(".inset_0()"));
    assert!(canvas.contains(".size_full()"));
    assert!(canvas.contains(".min_w_0()"));
    assert!(canvas.contains(".min_h_0()"));
    assert!(canvas.contains(".overflow_hidden()"));
    assert!(
        !canvas.contains("img("),
        "GPUI Img injects remote image dimensions during request_layout"
    );
    let frame_paint = canvas
        .find("paint_remote_frame(")
        .expect("framebuffer paint helper");
    let cursor_paint = canvas
        .find("paint_remote_cursor(")
        .expect("remote cursor paint helper");
    assert!(
        frame_paint < cursor_paint,
        "the remote cursor must be painted over the framebuffer"
    );
    assert!(source.contains("window.drop_dynamic_texture("));
    assert!(source.contains("window.drop_image("));

    assert_parent_bounded_remote_desktop_content(&source);
}

#[test]
fn empty_status_visibility_matches_native_connection_lifecycle() {
    use super::render::should_show_empty_status;

    assert!(
        should_show_empty_status(true, true, false, false),
        "Windows native sessions must show connecting status before Connected"
    );
    assert!(
        !should_show_empty_status(true, true, false, true),
        "Windows native sessions must hide the empty canvas after Connected and before the first frame"
    );
    assert!(
        should_show_empty_status(true, true, true, true),
        "Windows native sessions must show failure detail even after a prior Connected event"
    );
    assert!(
        should_show_empty_status(true, false, false, true),
        "canvas-backed sessions must preserve their existing empty-frame status"
    );
    assert!(
        !should_show_empty_status(false, true, true, false),
        "a rendered frame must always suppress the empty-frame status"
    );
}

#[test]
fn remote_cursor_never_calls_gpui_paint_only_cursor_apis_from_output_callbacks() {
    let output = include_str!("output.rs");
    let cursor = include_str!("cursor.rs");
    let native_cursor = include_str!("../native_cursor.rs");
    let view = include_str!("../view.rs");

    assert!(!output.contains("set_cursor_style"));
    assert!(!cursor.contains("set_cursor_style"));
    assert!(cursor.contains("self.has_paintable_bitmap()"));
    assert!(cursor.contains("if !self.manage_native_cursor"));
    assert!(view.contains(
        "let manage_native_cursor = config.options.protocol == RemoteDesktopProtocol::Rdp;"
    ));
    assert!(view.contains("RemoteCursorState::new(manage_native_cursor)"));
    assert!(!native_cursor.contains("ShowCursor"));
    assert!(native_cursor.contains("SetCursor"));
}

#[test]
fn windows_native_close_waits_for_confirmation_and_keeps_a_release_fallback() {
    let render = include_str!("render.rs").replace("\r\n", "\n");
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");

    let close_start = render
        .find("fn try_close(")
        .expect("remote desktop close implementation");
    let close_end = render[close_start..]
        .find("\n}\n\nimpl Render for RemoteDesktopView")
        .map(|offset| close_start + offset)
        .expect("end of remote desktop close implementation");
    let close = &render[close_start..close_end];

    // try_close only queues the close intent inside the entity borrow; every
    // native close call runs in the spawned borrow-free task.
    for token in [
        "self.windows_native_display.reset()",
        "Self::spawn_windows_native_close(",
        "WindowsNativeCloseRetryMode::WaitForConfirmation",
        "window.focus(&self.focus_handle, cx)",
    ] {
        assert!(close.contains(token), "missing close intent token: {token}");
    }
    for forbidden in [
        "native.begin_close",
        "finish_windows_native_close(",
        "force_close_windows_native",
        "poll_windows_native_close",
        "retry_windows_native_close",
    ] {
        assert!(
            !close.contains(forbidden),
            "try_close must not call native helpers inside the borrow: {forbidden}"
        );
    }

    // The spawned close task takes the adapter out of the entity, then runs
    // the borrow-free close runner.
    let spawn = function_body(
        &render,
        "fn spawn_windows_native_close(",
        "impl Focusable for RemoteDesktopView",
    );
    for token in [
        "this.take_windows_native_close_operation(registration)",
        "Ok(WindowsNativeCloseTake::Closed) => return true,",
        "Ok(WindowsNativeCloseTake::Failed) => return false,",
        "Ok(WindowsNativeCloseTake::Pending) => {}",
        "Ok(WindowsNativeCloseTake::Ready(operation)) => {",
        "close_windows_native_operation(",
        "Duration::from_millis(16)",
    ] {
        assert!(spawn.contains(token), "missing close task token: {token}");
    }
    assert!(
        spawn.contains("Err(_) => return true,"),
        "a released view leaves the adapter to its release-hook/detached cleanup"
    );

    // The borrow-held take is pure Rust ownership transfer only.
    let take = function_body(
        &view,
        "fn take_windows_native_close_operation(",
        "fn finish_windows_native_close_in_view",
    );
    for token in [
        "windows_native_close_requested = true;",
        "windows_native_close_in_flight = Some(registration);",
        "if self.windows_native_operation_in_flight.is_some() {",
        "WindowsNativeCloseTake::Pending",
        "self.windows_native_registration != Some(registration)",
    ] {
        assert!(take.contains(token), "missing close take token: {token}");
    }
    assert!(
        !take.contains("native.begin_close"),
        "the take phase must stay free of native COM calls"
    );
    assert!(
        !take.contains("native.force_close"),
        "the take phase must stay free of native COM calls"
    );

    // The borrow-free close runner owns the whole native close state machine.
    let runner = function_body(
        &view,
        "async fn close_windows_native_operation(",
        "fn remote_desktop_diagnostics_enabled",
    );
    for token in [
        "WINDOWS_NATIVE_CLOSE_TIMEOUT",
        "WINDOWS_NATIVE_FORCE_CLOSE_TIMEOUT",
        "hard_deadline",
        "operation.native.drain_events(&mut operation.event_state)",
        "operation.native.begin_close(&mut || {})",
        "operation.native.close_confirmed(&mut operation.event_state)",
        "operation.native.finish_destroy()",
        "operation.native.force_close(&mut || {})",
        "NativeDestroyProgress::Destroyed",
        "NativeDestroyProgress::PendingCallbacks",
        "windows_native_retirement::retire(",
        "operation.into_adapter()",
        "WindowsRdpTerminalOutcome::TimedOutLeaked",
        "WindowsRdpTerminalOutcome::Destroyed",
        "finish_windows_native_close_in_view(this, registration, cx);",
    ] {
        assert!(
            contains_ignoring_whitespace(runner, token),
            "missing borrow-free close runner token: {token}"
        );
    }
    assert!(runner.contains("if now >= hard_deadline"));
    // PendingCallbacks is not terminal: the runner only exits through
    // Destroyed or the timeout hand-off to the owner-thread retirement queue.
    let retired = runner
        .find("windows_native_retirement::retire(")
        .expect("fail-closed adapter hand-off to the retirement queue");
    let timeout = runner[retired..]
        .find("WindowsRdpTerminalOutcome::TimedOutLeaked")
        .map(|offset| retired + offset)
        .expect("timeout terminal completion");
    assert!(
        retired < timeout,
        "ownership must move to the retirement queue before the timeout outcome is recorded"
    );
    assert!(
        !runner.contains("Box::leak"),
        "the close runner must never leak the adapter; the retirement queue keeps retrying destruction"
    );
    let timeout_branch_start = runner
        .find("if now >= hard_deadline")
        .expect("hard timeout branch");
    let timeout_branch_end = runner[timeout_branch_start..]
        .find("if matches!(mode, WindowsNativeCloseRetryMode::WaitForConfirmation)")
        .map(|offset| timeout_branch_start + offset)
        .expect("graceful timeout branch");
    let timeout_branch = &runner[timeout_branch_start..timeout_branch_end];
    assert!(timeout_branch.contains("WindowsRdpTerminalOutcome::TimedOutLeaked"));
    assert!(timeout_branch.contains(
        "RemoteDesktopView::finish_windows_native_close_in_view(this, registration, cx);"
    ));
    assert!(
        timeout_branch.contains("return true;"),
        "a quarantined timeout is a terminal close outcome for the tab"
    );
    assert!(
        !timeout_branch.contains("return false;"),
        "only ownership/state failures should keep the tab open"
    );

    let release_start = view
        .find("cx.on_release(move |this, cx|")
        .expect("view release hook");
    let release_end = view[release_start..]
        .find("\n        })\n        .detach();")
        .map(|offset| release_start + offset)
        .expect("end of view release hook");
    let release = &view[release_start..release_end];
    assert!(
        !release.contains("native.force_close"),
        "release hooks hold the entity/App borrow and must not pump COM messages"
    );
    assert!(release.contains("window.focus(&focus_handle, cx);"));
    let native_take = release
        .find("let Some(native) = this.windows_native.take()")
        .expect("release must take ownership of the native adapter");
    let registration_take = release
        .find("let registration = this.windows_native_registration.take();")
        .expect("release must take ownership of the shutdown registration");
    let event_state_take = release
        .find("this.native_event_state.take();")
        .expect("release must invalidate the native event reducer");
    let detached_marker = release
        .find("mark_windows_native_rdp_detached(")
        .expect("release must transfer the registration to detached cleanup");
    let detached_cleanup = release
        .find("detach_windows_native_cleanup(native, Some(registration), cx, \"view release\")")
        .expect("release must retain pending native cleanup on the owner thread");
    assert!(native_take < registration_take);
    assert!(registration_take < event_state_take);
    assert!(event_state_take < detached_marker);
    assert!(detached_marker < detached_cleanup);

    let cleanup = function_body(
        &view,
        "async fn cleanup_windows_native_initialization(",
        "fn detach_windows_native_cleanup(",
    );
    for token in [
        "WINDOWS_NATIVE_FORCE_CLOSE_TIMEOUT",
        "native.force_close(&mut focus_parent)",
        "NativeDestroyProgress::PendingCallbacks",
        "record_detached_windows_native_terminal",
        "WindowsRdpTerminalOutcome::Destroyed",
        "WindowsRdpTerminalOutcome::TimedOutLeaked",
        "Duration::from_millis(16)",
        "windows_native_retirement::retire(cx, native, generation, reason)",
    ] {
        assert!(
            cleanup.contains(token),
            "missing detached native cleanup token: {token}"
        );
    }
    assert!(
        !cleanup.contains("Box::leak"),
        "detached cleanup must hand the adapter to the retirement queue instead of leaking it"
    );
    assert!(!cleanup.contains("background_spawn"));
    assert!(!cleanup.contains("tokio::spawn"));
    let detached_cleanup = function_body(
        &view,
        "fn detach_windows_native_cleanup(",
        "pub struct RemoteDesktopViewConfig",
    );
    assert!(detached_cleanup.contains("cx.spawn(async move |cx|"));
    assert!(detached_cleanup.contains(".detach();"));
    let detached_terminal = function_body(
        &view,
        "fn record_detached_windows_native_terminal(",
        "fn reset_windows_native_presentation_schedule(",
    );
    assert!(detached_terminal.contains("record_windows_native_rdp_terminal_async"));
    assert!(
        detached_terminal.contains(".was_rejected()"),
        "detached cleanup must observe terminal dispatcher rejection"
    );
    assert!(
        !detached_terminal.contains("native.force_close"),
        "terminal dispatcher rejection must never trigger direct native cleanup"
    );
    let force_close = cleanup
        .find("native.force_close(&mut focus_parent)")
        .expect("detached force close");
    let destroyed_branch = cleanup
        .find("NativeDestroyProgress::Destroyed) => {")
        .expect("destroyed cleanup branch");
    let destroyed_terminal = cleanup[destroyed_branch..]
        .find("WindowsRdpTerminalOutcome::Destroyed")
        .map(|offset| destroyed_branch + offset)
        .expect("destroyed terminal completion");
    let destroyed_return = cleanup[destroyed_terminal..]
        .find("return true;")
        .map(|offset| destroyed_terminal + offset)
        .expect("destroyed cleanup termination");
    let already_destroyed_branch = cleanup
        .find("Err(_) if native.is_destroyed() => {")
        .expect("already-destroyed cleanup branch");
    let already_destroyed_return = cleanup[already_destroyed_branch..]
        .find("return true;")
        .map(|offset| already_destroyed_branch + offset)
        .expect("already-destroyed cleanup termination");
    let deadline = cleanup
        .find("if Instant::now() >= deadline")
        .expect("detached cleanup deadline");
    let retire = cleanup
        .find("windows_native_retirement::retire(cx, native, generation, reason)")
        .expect("fail-closed adapter hand-off");
    let timer = cleanup
        .find("timer(Duration::from_millis(16))")
        .expect("detached cleanup retry timer");
    assert!(force_close < destroyed_branch);
    assert!(destroyed_branch < destroyed_terminal);
    assert!(destroyed_terminal < destroyed_return);
    assert!(destroyed_return < already_destroyed_return);
    assert!(already_destroyed_return < deadline);
    assert!(deadline < retire);
    assert!(retire < timer);

    for token in [
        "NativePresentationState::Closing",
        "self.state != NativePresentationState::Open",
        "self.host.request_close()?",
        "self.host.disconnect()",
        "WindowsRdpHostError::CallbackInFlight",
        "NativeDestroyProgress::PendingCallbacks",
        "NativeDestroyProgress::Destroyed",
    ] {
        assert!(
            native.contains(token),
            "missing native shutdown state-machine token: {token}"
        );
    }
}

#[test]
fn windows_native_graceful_close_disconnects_before_requesting_control_close() {
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");
    let begin_close = function_body(
        &native,
        "pub(crate) fn begin_close(",
        "pub(super) fn close_confirmed(",
    );

    let disconnect = begin_close
        .find("self.host.disconnect()")
        .expect("graceful close must disconnect the remote RDP session");
    let request_close = begin_close
        .find("self.host.request_close()")
        .expect("graceful close must still request native control shutdown");

    assert!(
        disconnect < request_close,
        "the remote session must disconnect before the ActiveX control is closed"
    );
    assert!(
        begin_close.contains("if let Err(error) = self.host.disconnect()"),
        "disconnect failure must not prevent the native control from closing"
    );
}

#[test]
fn windows_native_hosts_keep_full_shutdown_registrations_through_every_terminal_path() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let admit = function_body(
        &view,
        "fn admit_windows_native_presentation",
        "fn fail_presentation_initialization",
    );
    assert!(admit.contains("register_windows_native_rdp"));
    assert!(admit.contains("native.generation()"));
    assert!(admit.contains("WindowsRdpRegistrationError"));
    assert!(
        admit
            .matches("fail_unregistered_windows_native_presentation(")
            .count()
            >= 5,
        "every preparation failure and shutdown-admission rejection must still clean up its \
         native host"
    );

    let schedule = function_body(
        &view,
        "fn schedule_windows_native_presentation",
        "fn prepare_windows_native_presentation",
    );
    let admit_call = schedule
        .find("this.admit_windows_native_presentation(prepared, cx)")
        .expect("borrowed registration phase");
    let connect = schedule
        .find("native.connect")
        .expect("unborrowed connect phase");
    assert!(
        admit_call < connect,
        "the adapter must be registered for shutdown drain before Connect starts"
    );
    assert!(schedule.contains("this.attach_windows_native_presentation("));
    assert!(schedule.contains(
        "native,\n                                registration,\n                                scale_factor,"
    ));
    assert!(schedule.contains("fail_windows_native_presentation("));

    assert!(
        view.contains(
            "windows_native_registration: Option<windows_rdp_host::WindowsRdpRegistration>"
        )
    );
    assert!(view.contains("windows_native_registration: None"));

    let failure = function_body(
        &view,
        "fn fail_windows_native_presentation",
        "fn fail_unregistered_windows_native_presentation",
    );
    assert!(failure.contains("self.windows_native_display.reset();"));
    assert!(failure.contains("self.fail_presentation_initialization("));
    assert!(!failure.contains("native.force_close"));
    assert!(schedule.contains("cleanup_windows_native_initialization("));
    assert!(schedule.contains("mark_windows_native_rdp_detached_async"));

    let attach = function_body(
        &view,
        "fn attach_windows_native_presentation",
        "fn apply_windows_native_ui_effect",
    );
    assert!(attach.contains("registration: windows_rdp_host::WindowsRdpRegistration"));
    assert!(attach.contains("registration.generation()"));
    assert!(attach.contains("presentation.generation()"));
    assert!(attach.contains("self.windows_native_registration = Some(registration);"));
    for forbidden in [
        "activate_windows_native",
        "focus_windows_native",
        "cx.defer_in",
        "native.update_bounds",
        "native.activate",
    ] {
        assert!(
            !attach.contains(forbidden),
            "Phase 5 attach must remain pure Rust and avoid native work: {forbidden}"
        );
    }

    let release_start = view
        .find("cx.on_release(move |this, cx|")
        .expect("view release hook");
    let release_end = view[release_start..]
        .find("\n        })\n        .detach();")
        .map(|offset| release_start + offset)
        .expect("end of view release hook");
    let release = &view[release_start..release_end];
    let native_take = release
        .find("this.windows_native.take()")
        .expect("native adapter take");
    let registration_take = release
        .find("this.windows_native_registration.take()")
        .expect("shutdown registration take");
    let force_close = release
        .find("detach_windows_native_cleanup(native, Some(registration), cx, \"view release\")")
        .expect("release must defer owner-thread force close");
    assert!(native_take < registration_take);
    assert!(registration_take < force_close);
    assert!(!release.contains("native.force_close"));
    assert!(release.contains("Some(registration)"));
    assert!(
        release.contains("WindowsRdpTerminalOutcome::OwnerLost"),
        "a registration whose adapter ownership disappeared must still converge the app drain"
    );
}

#[test]
fn windows_native_shutdown_controller_drains_on_the_foreground_and_leaks_before_timeout_completion()
{
    let controller = [
        include_str!("../windows_native_shutdown.rs"),
        include_str!("../windows_native_shutdown/platform.rs"),
        include_str!("../windows_native_shutdown/platform/drain.rs"),
    ]
    .join("\n")
    .replace("\r\n", "\n");
    let view = include_str!("../view.rs").replace("\r\n", "\n");

    for token in [
        "WindowsRdpShutdownRegistry",
        "BTreeMap<WindowsRdpRegistration, WindowsNativeRdpOwner>",
        "WeakEntity<RemoteDesktopView>",
        "registry.begin_drain()",
        "registry.pending_registrations()",
        ".fail_closed_report()",
        "owner.update(cx",
        "take_windows_native_close_operation",
        "close_windows_native_operation",
        "cx.spawn(async move |cx|",
        "Duration::from_millis(16)",
    ] {
        assert!(
            controller.contains(token),
            "missing shutdown controller token: {token}"
        );
    }
    let missing_owner_branch = controller
        .find("fn record_missing_owner(")
        .expect("missing-owner branch");
    let owner_lost = controller[missing_owner_branch..]
        .find("WindowsRdpTerminalOutcome::OwnerLost")
        .expect("missing-owner terminal completion after the deadline");
    assert!(
        controller[missing_owner_branch..missing_owner_branch + owner_lost]
            .contains("if deadline_elapsed"),
        "owner loss must only become terminal after the bounded drain deadline"
    );
    assert!(
        controller[missing_owner_branch..]
            .contains("Windows native RDP shutdown registration has no owner")
    );
    let detached_owner_branch = controller
        .find("fn record_stalled_detached_owner(")
        .expect("detached-owner branch");
    let detached_owner_lost = controller[detached_owner_branch..]
        .find("WindowsRdpTerminalOutcome::OwnerLost")
        .expect("detached owner must converge after the bounded drain deadline");
    assert!(
        controller[detached_owner_branch..detached_owner_branch + detached_owner_lost]
            .contains("deadline_elapsed"),
        "detached cleanup must retain its normal owner-thread deadline before app drain fallback"
    );
    assert!(
        controller[detached_owner_branch..].contains("detached cleanup did not report a terminal")
    );
    let released_owner_branch = controller
        .find("fn record_released_view_owner(")
        .expect("released-view owner branch");
    let released_owner_end = controller[released_owner_branch..]
        .find("\n}\n\nfn ")
        .map(|offset| released_owner_branch + offset)
        .expect("end of released-view owner branch");
    let released_owner = &controller[released_owner_branch..released_owner_end];
    assert!(
        released_owner.contains("deadline_elapsed"),
        "a released weak view must retain the bounded deadline before owner-loss completion"
    );
    assert!(released_owner.contains("record_windows_native_rdp_view_owner_lost_async"));
    let drain = function_body(
        &controller,
        "async fn drain(",
        "pub fn shutdown_windows_native_rdp",
    );
    assert!(
        drain.contains("return fail_closed_report;"),
        "controller loss must return the last conservative drain report"
    );
    assert!(
        !drain.contains("WindowsNativeRdpShutdownReport::default()"),
        "controller loss must not be misreported as an empty successful drain"
    );
    let shutdown_entrypoint = function_body(
        &controller,
        "pub fn shutdown_windows_native_rdp(cx: &mut App)",
        "\n}\n",
    );
    assert!(
        shutdown_entrypoint.contains("WindowsNativeRdpShutdownReport::unavailable_controller()"),
        "a missing shutdown controller must produce an explicitly incomplete report"
    );
    assert!(!controller.contains("WindowsNativeAdapter"));
    assert!(!controller.contains("WindowsRdpHost"));
    assert!(!controller.contains("background_spawn"));
    assert!(!controller.contains("tokio::spawn"));

    let detached_cleanup = function_body(
        &view,
        "async fn cleanup_windows_native_initialization(",
        "fn detach_windows_native_cleanup(",
    );
    assert!(
        detached_cleanup.contains("registration: Option<windows_rdp_host::WindowsRdpRegistration>")
    );
    let retire = detached_cleanup
        .find("windows_native_retirement::retire(cx, native, generation, reason)")
        .expect("fail-closed adapter hand-off");
    let timed_out = detached_cleanup
        .find("WindowsRdpTerminalOutcome::TimedOutLeaked")
        .expect("timeout completion");
    assert!(
        retire < timed_out,
        "ownership must move to the retirement queue before recording timeout completion"
    );

    let poll_view_owner = function_body(
        &controller,
        "async fn poll_view_owner(",
        "fn record_mismatched_view_owner(",
    );
    let take_call = poll_view_owner
        .find("view.take_windows_native_close_operation(registration)")
        .expect("borrow-held take phase");
    let runner_call = poll_view_owner
        .find("crate::view::close_windows_native_operation(")
        .expect("borrow-free execute phase");
    assert!(
        take_call < runner_call,
        "the drain must take the adapter inside the borrow and execute native close after it"
    );
    assert!(
        !poll_view_owner[take_call..take_call + 400].contains("force_close"),
        "the drain's entity-borrow closure must never pump COM messages"
    );
    assert!(poll_view_owner.contains("WindowsNativeCloseTake::Closed"));
    assert!(poll_view_owner.contains("WindowsNativeCloseTake::Pending"));
    assert!(poll_view_owner.contains("WindowsNativeCloseTake::Failed"));
    let drain_retire = poll_view_owner
        .find("crate::view::windows_native_retirement::retire(")
        .expect("drain deadline adapter hand-off");
    assert!(
        !poll_view_owner.contains("Box::leak"),
        "the drain deadline must retire the adapter instead of leaking it"
    );
    let drain_retire_terminal = poll_view_owner[drain_retire..]
        .find("WindowsRdpTerminalOutcome::TimedOutLeaked")
        .map(|offset| drain_retire + offset)
        .expect("drain deadline terminal completion");
    assert!(drain_retire < drain_retire_terminal);
    assert!(
        poll_view_owner[drain_retire..].contains("pending_count(cx)"),
        "the drain deadline line must report how many adapters are queued for retirement"
    );
}

#[test]
fn windows_native_shutdown_uses_locked_gpui_context_contracts() {
    let facade = include_str!("../windows_native_shutdown.rs").replace("\r\n", "\n");
    let platform = include_str!("../windows_native_shutdown/platform.rs").replace("\r\n", "\n");
    let drain = include_str!("../windows_native_shutdown/platform/drain.rs").replace("\r\n", "\n");

    assert!(
        facade.starts_with(
            "#[cfg(not(all(feature = \"windows-native-rdp\", target_os = \"windows\")))]\n\
             use gpui::{App, Task};"
        ),
        "the non-Windows facade imports must not become unused in the native Windows build"
    );
    assert!(
        drain.contains("use gpui::{App, BorrowAppContext, Task};"),
        "the synchronous App drain entrypoint must import BorrowAppContext"
    );
    for signature in [
        "async fn poll_view_owner(\n",
        "async fn poll_registration(\n",
        "async fn drain(\n",
    ] {
        let body = &drain[drain
            .find(signature)
            .unwrap_or_else(|| panic!("missing drain function: {signature}"))..];
        assert!(
            body.contains("cx: &mut gpui::AsyncApp"),
            "{signature} must retain mutable AsyncApp access for WeakEntity::update"
        );
    }
    let poll_registration = function_body(
        &drain,
        "async fn poll_registration(\n",
        "fn completed_report(",
    );
    for call in [
        "record_stalled_detached_owner(registration, deadline_elapsed, cx)",
        "poll_view_owner(owner, registration, deadline, deadline_elapsed, cx).await",
    ] {
        assert!(
            poll_registration.contains(call),
            "poll_registration must preserve terminal dispatcher delivery from {call}"
        );
        assert!(
            !poll_registration.contains(&format!("{call};")),
            "poll_registration must not discard terminal dispatcher rejection from {call}"
        );
    }
    let try_update = function_body(
        &platform,
        "fn try_update_windows_native_rdp_shutdown<R>(",
        "pub(crate) fn record_windows_native_rdp_terminal_async(",
    );
    assert!(
        try_update.contains("try_read_global::<GlobalWindowsNativeRdpShutdown"),
        "AsyncApp terminal dispatch must reject updates after GPUI begins quitting"
    );
    assert!(
        try_update.contains("Some(cx.update_global(update))"),
        "accepted AsyncApp terminal dispatch must update the shutdown global"
    );
    for (signature, end) in [
        (
            "pub(crate) fn record_windows_native_rdp_terminal_async(",
            "pub(super) fn record_windows_native_rdp_view_owner_lost_async(",
        ),
        (
            "pub(super) fn record_windows_native_rdp_view_owner_lost_async(",
            "pub use drain::{",
        ),
    ] {
        let body = function_body(&platform, signature, end);
        assert!(
            body.contains("let result = try_update_windows_native_rdp_shutdown"),
            "{signature} must retain AsyncApp dispatcher rejection"
        );
        assert!(
            body.contains("WindowsNativeRdpTerminalDispatch::from_option(result)"),
            "{signature} must return observable dispatcher delivery"
        );
    }
    let rejection = drain
        .find(".was_rejected()")
        .expect("bounded drain dispatcher rejection branch");
    let fail_closed_return = drain[rejection..]
        .find("return fail_closed_report;")
        .map(|offset| rejection + offset)
        .expect("dispatcher rejection must return the last conservative report");
    let rejection_branch = &drain[rejection..fail_closed_return];
    assert!(
        !rejection_branch.contains("force_close_windows_native"),
        "dispatcher rejection must not fall back to wrong-thread native cleanup"
    );

    let platform_quit = function_body(
        &drain,
        "pub fn fail_closed_windows_native_rdp_for_platform_quit(",
        "pub fn shutdown_windows_native_rdp(cx: &mut App)",
    );
    assert!(
        platform_quit.contains("let start = begin_drain(cx);"),
        "platform-driven quit must synchronously close Native RDP admission"
    );
    assert!(
        platform_quit.contains("start.completed_report.unwrap_or(start.fail_closed_report)"),
        "platform-driven quit must return a conservative report for every pending registration"
    );
    for forbidden in [
        "cx.spawn",
        "drain(cx, start.fail_closed_report)",
        "poll_registration",
        "force_close_windows_native",
        "WindowsRdpTerminalOutcome::Destroyed",
    ] {
        assert!(
            !platform_quit.contains(forbidden),
            "late platform quit fallback must not perform owner-thread native cleanup: {forbidden}"
        );
    }
}

#[test]
fn output_ready_pump_drains_even_when_the_view_is_not_rendered() {
    let source = include_str!("output.rs");
    let start = function_body(source, "fn start_runtime", "fn start_presentation_worker");

    assert!(start.contains("window_handle.update"));
    assert!(start.contains("view.drain_output(window, cx)"));
    assert!(start.contains("timer(Duration::ZERO)"));
}

#[test]
fn hidden_frame_replacement_retires_the_previous_texture() {
    let output = include_str!("output.rs");
    assert!(output.contains("fn replace_latest_frame"));
    assert!(output.contains("self.retired_textures.retire(previous)"));
    assert!(output.matches("self.replace_latest_frame(surface)").count() >= 2);
}

#[test]
fn windows_native_events_are_drained_on_the_gpui_owner_thread() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");

    let poll_task = function_body(
        &view,
        "let output_poll_task = cx.spawn",
        "cx.on_release(move |this, cx|",
    );
    assert!(poll_task.contains("this.windows_native_maintenance_is_pending()"));
    assert!(poll_task.contains("this.take_windows_native_operation()"));
    assert!(poll_task.contains("execute_windows_native_operation(operation)"));
    assert!(poll_task.contains("this.commit_windows_native_operation(result, cx)"));
    assert!(poll_task.contains("cleanup_rejected_windows_native_operation("));
    assert!(poll_task.contains("native_event_window_handle.update"));
    assert!(poll_task.contains("window.focus(&focus_handle, cx);"));

    // The native execute stage is a free function: it must not touch any
    // entity/window/app borrow while pumping COM messages.
    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );
    for forbidden in [
        "this.update",
        "owner.update",
        "cx.update",
        "AsyncApp",
        "WeakEntity",
        "Context<RemoteDesktopView>",
    ] {
        assert!(
            !execute.contains(forbidden),
            "the native execute stage must stay borrow-free: {forbidden}"
        );
    }
    assert!(execute.contains("operation.native.drain_events(&mut operation.event_state)"));
    assert!(contains_ignoring_whitespace(
        execute,
        "operation.native.update_bounds(bounds, point(px(0.0), px(0.0)), scale_factor)"
    ));
    assert!(execute.contains("operation.native.deactivate(&mut || {"));
    assert!(execute.contains("operation.native.activate(false)"));
    assert!(execute.contains("operation.native.focus()"));
    assert!(execute.contains("operation.event_state.take_focus_release_pending()"));
    assert!(execute.contains("if !focus_active {"));

    assert!(native.contains("pub(super) fn drain_events("));
    assert!(native.contains("state.close_confirmed()"));
}

#[test]
fn windows_native_reconnect_resets_and_reopens_the_native_presentation() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");

    let presentation_reconnect = function_body(
        &native,
        "fn begin_reconnect<S: NativePresentationSink>",
        "fn begin_close<S: NativePresentationSink>",
    );
    for token in [
        "sink.focus_parent()",
        "sink.hide()",
        "self.active = false",
        "self.visible = false",
        "self.effective_visible = false",
        "self.login_complete = false",
        "self.native_child_ready = false",
        "focus_result.and(hide_result)",
    ] {
        assert!(
            presentation_reconnect.contains(token),
            "reconnect presentation reset missing {token}"
        );
    }
    assert!(
        !presentation_reconnect.contains("self.latest_bounds = None"),
        "reconnect must retain the last bounds for the next SetBounds -> Show"
    );
    assert!(
        !presentation_reconnect.contains("self.state = NativePresentationState::Closing"),
        "reconnect must keep the presentation lifecycle open"
    );

    let adapter_reconnect = function_body(
        &native,
        "pub(crate) fn begin_reconnect(",
        "pub(crate) fn refresh_native_readiness",
    );
    assert!(adapter_reconnect.contains("self.presentation.begin_reconnect(&mut sink)?"));
    // `focus_parent` has to reach the presentation through the sink that was
    // built with it, not through the plain sink.
    assert!(adapter_reconnect.contains("Self::sink_with_focus_parent("));
    assert!(adapter_reconnect.contains("focus_parent,"));

    let effects = function_body(
        &view,
        "fn apply_windows_native_ui_effect(",
        "fn mark_windows_native_connected",
    );
    assert!(effects.contains("self.native_login_complete = false"));
    assert!(effects.contains("self.windows_native_display.reconnecting(generation)"));
    assert!(effects.contains("WindowsNativeFocusTarget::NativeChild"));
    // The reducer must stay pure Rust: native presentation work runs in the
    // borrow-free maintenance execute stage.
    for forbidden in [
        "native.begin_reconnect",
        "native.mark_login_complete",
        "native.activate",
        "native.deactivate",
        "native.focus",
        "native.update_bounds",
        "refresh_native_readiness",
        "present_windows_native_after_login",
    ] {
        assert!(
            !effects.contains(forbidden),
            "the UI effect reducer must not call native helpers: {forbidden}"
        );
    }

    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );
    assert!(execute.contains("operation.native.begin_reconnect(&mut || {"));
    assert!(execute.contains("operation.native.mark_login_complete();"));
    assert!(execute.contains("requested_focus = Some(WindowsNativeFocusTarget::NativeChild)"));
    assert!(execute.contains("operation.event_state.take_focus_release_pending()"));
    assert!(execute.contains("operation.native.deactivate(&mut || {"));
    assert!(execute.contains("operation.native.focus()"));
}

#[test]
fn windows_native_reconnect_options_keep_the_native_dialog_presented() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );
    let effects = function_body(
        &view,
        "fn apply_windows_native_ui_effect(",
        "fn mark_windows_native_connected",
    );
    let logon_error = effects
        .split("NativeRdpUiEffect::LogonError")
        .nth(1)
        .expect("logon error effect")
        .split("NativeRdpUiEffect::Disconnected")
        .next()
        .expect("logon error branch");

    assert!(
        logon_error.contains("WindowsRdpLogonErrorKind::ReconnectOptions"),
        "code -4 must be handled as the interactive native Reconnect dialog"
    );
    assert!(
        logon_error.contains("self.show_windows_native_failure(diagnostic)")
            && logon_error.contains("else"),
        "only terminal logon errors should reset the native presentation"
    );
    assert!(
        execute.contains("WindowsRdpLogonErrorKind::ReconnectOptions")
            && execute.contains("operation.native.mark_login_complete()"),
        "the native presentation gate must open so the Winlogon Reconnect dialog is visible"
    );
    let reconnect_options = execute
        .find("WindowsRdpLogonErrorKind::ReconnectOptions")
        .expect("ReconnectOptions branch");
    let generic_logon_error = execute[reconnect_options..]
        .find("| NativeRdpUiEffect::LogonError { .. }")
        .map(|offset| reconnect_options + offset)
        .expect("generic logon-error deactivation branch");
    assert!(
        reconnect_options < generic_logon_error,
        "the interactive event must bypass the generic logon-error deactivation path"
    );
}

#[test]
fn presentation_initialization_precedes_and_gates_canvas_runtime_start() {
    let render = include_str!("render.rs").replace("\r\n", "\n");
    let output = include_str!("output.rs").replace("\r\n", "\n");

    let ensure = render
        .find("self.ensure_presentation(window, cx);")
        .expect("presentation initialization");
    let flush = render
        .find("self.flush_pending_start(cx);")
        .expect("pending Canvas start");
    assert!(
        ensure < flush,
        "native selection and creation must finish before Canvas can start"
    );

    let start = function_body(
        &output,
        "pub(super) fn start_runtime",
        "pub(super) fn drain_output",
    );
    assert!(start.contains("if !self.presentation_initialization.allows_canvas_runtime()"));
}

#[test]
fn windows_native_connect_runs_outside_the_app_borrow() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let schedule = function_body(
        &view,
        "fn schedule_windows_native_presentation",
        "fn prepare_windows_native_presentation",
    );

    let spawn = schedule
        .find("cx.spawn")
        .expect("deferred native initialization task");
    let snapshot = schedule
        .find("this.prepare_windows_native_presentation(window, initialization_generation)")
        .expect("borrowed pure-Rust snapshot phase");
    let snapshot_borrow_end = schedule
        .find("let Some(inputs) = inputs else")
        .expect("end of the borrowed snapshot phase");
    let prepare = schedule
        .find("prepare_windows_native_connection(inputs)")
        .expect("unborrowed ActiveX creation and preparation phase");
    let admit = schedule
        .find("this.admit_windows_native_presentation(prepared, cx)")
        .expect("borrowed registration phase");
    let admit_borrow_end = schedule
        .find("let (mut native, registration, connection_options) = match admission")
        .expect("end of the borrowed registration phase");
    let connect = schedule
        .find("native.connect")
        .expect("unborrowed connect phase");
    let attach = schedule
        .find("this.attach_windows_native_presentation(")
        .expect("borrowed attach phase");

    assert!(spawn < snapshot);
    assert!(snapshot < snapshot_borrow_end);
    assert!(
        snapshot_borrow_end < prepare && prepare < admit,
        "the ActiveX host creation and preparation pump Win32 messages that can dispatch \
         pending GPUI foreground tasks; they must run outside the App borrow"
    );
    assert!(admit < admit_borrow_end);
    assert!(
        admit_borrow_end < connect,
        "the ActiveX Connect call pumps COM messages that can dispatch pending GPUI \
         foreground tasks; it must run after the App borrow is released"
    );
    assert!(connect < attach);
    assert!(schedule.contains("windows_native_initialization_generation"));
    assert!(schedule.contains("reset_windows_native_presentation_schedule"));

    // The COM-stage function itself must be borrow-free: it runs outside any
    // GPUI context and only receives a pure-Rust input snapshot.
    let prepare_fn = function_body(
        &view,
        "fn prepare_windows_native_connection",
        "fn preserve_presented_frame_during_session_reset",
    );
    assert!(prepare_fn.contains("WindowsNativeAdapter::create_with_owner"));
    assert!(prepare_fn.contains("native.update_bounds"));
    assert!(prepare_fn.contains("native.apply_credentials"));
    assert!(
        !prepare_fn.contains("cx."),
        "the borrow-free COM stage must not touch any GPUI context"
    );

    // The snapshot phase must stay pure Rust: no COM calls before the borrow
    // is released.
    let snapshot_fn = function_body(
        &view,
        "fn prepare_windows_native_presentation",
        "fn admit_windows_native_presentation",
    );
    assert!(snapshot_fn.contains("parent_window_owner(window)"));
    assert!(snapshot_fn.contains("options: self.options.clone()"));
    assert!(
        !snapshot_fn.contains("windows_native_initialization_generation = None"),
        "Phase 1 must not release the initialization latch while later COM phases are running"
    );
    for token in ["create_with_owner", "update_bounds", "apply_credentials"] {
        assert!(
            !snapshot_fn.contains(token),
            "the borrowed snapshot phase must not call the COM-stage primitive: {token}"
        );
    }
}

#[test]
fn windows_native_initialization_dispatch_rejection_cannot_strand_or_leak_the_host() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let schedule = function_body(
        &view,
        "fn schedule_windows_native_presentation",
        "fn prepare_windows_native_presentation",
    );

    assert!(
        schedule.contains("reset_windows_native_presentation_schedule"),
        "a rejected Phase 1 update must clear the scheduled latch so a live view can retry"
    );
    assert!(
        schedule.contains("cleanup_rejected_windows_native_preparation"),
        "a rejected Phase 3 update must retain and clean any host created during Phase 2"
    );
    assert!(
        schedule.contains("cleanup_windows_native_initialization"),
        "Connect failure and rejected Phase 5 attach must use borrow-free native cleanup"
    );
    assert!(
        schedule.contains("mark_windows_native_rdp_detached_async"),
        "registered hosts must detach from a vanished view before borrow-free cleanup"
    );

    let cleanup = function_body(
        &view,
        "async fn cleanup_windows_native_initialization",
        "fn detach_windows_native_cleanup",
    );
    assert!(cleanup.contains("native.force_close(&mut focus_parent)"));
    assert!(
        cleanup.contains("record_detached_windows_native_terminal"),
        "borrow-free cleanup must always terminalize a registered host"
    );

    let admit = function_body(
        &view,
        "fn admit_windows_native_presentation",
        "fn fail_presentation_initialization",
    );
    assert!(
        !admit.contains("native.force_close"),
        "Phase 3 holds the App/entity borrow and must never pump native cleanup"
    );
}

#[test]
fn windows_native_attach_rejects_stale_initialization_generations() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let attach = function_body(
        &view,
        "pub(crate) fn attach_windows_native_presentation",
        "fn apply_windows_native_ui_effect",
    );

    assert!(
        attach.contains("presentation_initialization")
            && attach.contains("RemoteDesktopPresentationInitialization::Pending"),
        "Phase 5 must not attach after the view has reset, failed, or selected Canvas"
    );
    assert!(
        attach.contains("return Err("),
        "a stale Phase 5 payload must be returned to the borrow-free cleanup path"
    );
}

#[test]
fn windows_native_initialization_orders_create_bounds_connect_and_attach() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let snapshot = function_body(
        &view,
        "fn prepare_windows_native_presentation",
        "fn admit_windows_native_presentation",
    );

    let selection = snapshot
        .find("select_remote_desktop_presentation(")
        .expect("presentation selection");
    let proxy_check = snapshot
        .find("if self.options.proxy.is_some()")
        .expect("proxy capability check");
    let owner = snapshot
        .find("parent_window_owner(window)")
        .expect("native owner extraction");
    assert!(
        selection < proxy_check && proxy_check < owner,
        "selection and the unsupported SOCKS/HTTP proxy check must fail before touching the \
         native host"
    );
    let proxy_failure = function_body(
        snapshot,
        "if self.options.proxy.is_some() {",
        "let Some(bounds) = self.content_bounds",
    );
    assert!(proxy_failure.contains("self.fail_presentation_initialization("));
    assert!(
        proxy_failure.contains("RemoteDesktopPresentation::NativeWindows,\n                true,")
    );
    assert!(
        !proxy_failure.contains("RemoteDesktopPresentationInitialization::Canvas"),
        "Auto must fail closed rather than bypassing an unsupported proxy via Canvas fallback"
    );
    assert!(proxy_failure.contains("native_proxy_unsupported"));

    // Phase 2: the borrow-free COM sequence.
    let prepare = function_body(
        &view,
        "fn prepare_windows_native_connection",
        "fn preserve_presented_frame_during_session_reset",
    );
    let mut previous = 0;
    for token in [
        "WindowsNativeAdapter::create_with_owner",
        "native.update_bounds",
        "parse_destination",
        "windows_native_policy::connection_policy",
        "WindowsRdpConnectionOptions::new",
        ".with_policy(policy)",
        "windows_native_policy::apply_gateway_credentials",
        "native.apply_credentials",
    ] {
        let position = prepare[previous..]
            .find(token)
            .map(|offset| previous + offset)
            .unwrap_or_else(|| panic!("missing ordered native initialization token: {token}"));
        previous = position + token.len();
    }
    assert!(
        prepare.matches("WindowsNativePrepareFailure").count() >= 5,
        "every COM preparation failure must route its native host to cleanup"
    );

    // Phase 3: admission routes preparation failures before the host is
    // registered, and registered failures fail closed (no Canvas session).
    let admit = function_body(
        &view,
        "fn admit_windows_native_presentation",
        "fn fail_presentation_initialization",
    );
    let post_create = admit
        .find("Err(WindowsNativePrepareFailure::Bounds")
        .expect("post-create preparation failure branches");
    let shared_folders = admit
        .find("Err(WindowsNativePrepareFailure::SharedFoldersUnsupported")
        .expect("shared-folder capability branch");
    let connection_options = admit
        .find("Err(WindowsNativePrepareFailure::ConnectionOptions")
        .expect("post-create connection-options branch");
    assert!(
        !admit[post_create..shared_folders]
            .contains("RemoteDesktopPresentationInitialization::Canvas")
            && !admit[connection_options..]
                .contains("RemoteDesktopPresentationInitialization::Canvas"),
        "once a native host exists, later preparation/connect failures must not open a Canvas \
         session, except the explicit shared-folder capability fallback"
    );
    let shared_folder_branch = &admit[shared_folders..connection_options];
    for token in [
        "RemoteDesktopBackendPreference::Auto",
        "RemoteDesktopPresentationInitialization::Canvas",
        "WindowsNativeRdpUnavailableReason::SharedFoldersUnsupported",
        "self.fail_windows_native_presentation(",
        "registration: None",
        "reason: \"shared-folders\"",
    ] {
        assert!(
            shared_folder_branch.contains(token),
            "missing shared-folder fail-closed/fallback token: {token}"
        );
    }
    assert!(
        admit[post_create..]
            .matches("fail_unregistered_windows_native_presentation")
            .count()
            >= 5,
        "all post-create preparation failures must close the native host and fail closed"
    );
    let register = admit
        .find("register_windows_native_rdp")
        .expect("application shutdown registration");
    assert!(
        post_create < register,
        "every preparation failure must be routed before the host is registered"
    );
    for (offset, _) in admit.match_indices("self.fail_unregistered_windows_native_presentation(") {
        let invocation = &admit[offset..];
        let end = invocation
            .find(");")
            .expect("native initialization failure invocation");
        assert!(
            !invocation[..end].contains("cx"),
            "Phase 3 failure routing must return ownership before COM cleanup pumps messages"
        );
    }
    // Phase 4 and Phase 5 live in the schedule: connect outside the borrow,
    // then attach with the registration.
    let schedule = function_body(
        &view,
        "fn schedule_windows_native_presentation",
        "fn prepare_windows_native_presentation",
    );
    assert!(schedule.contains("cleanup_windows_native_initialization("));
    let mut previous = 0;
    for token in [
        "cx.spawn",
        "this.prepare_windows_native_presentation(window, initialization_generation)",
        "prepare_windows_native_connection(inputs)",
        "this.admit_windows_native_presentation(prepared, cx)",
        "native.connect",
        "this.attach_windows_native_presentation(",
    ] {
        let position = schedule[previous..]
            .find(token)
            .map(|offset| previous + offset)
            .unwrap_or_else(|| panic!("missing ordered deferred native token: {token}"));
        previous = position + token.len();
    }
    let attach = function_body(
        &view,
        "fn attach_windows_native_presentation",
        "fn apply_windows_native_ui_effect",
    );
    assert!(attach.contains("RemoteDesktopPresentationInitialization::Native"));
}

#[test]
fn windows_native_fixed_mode_keeps_hwnd_bounds_but_skips_protocol_display_updates() {
    let output = include_str!("output.rs").replace("\r\n", "\n");
    let integration = include_str!("windows_native_display_integration.rs").replace("\r\n", "\n");

    let update_bounds = function_body(
        &output,
        "pub(super) fn update_content_bounds",
        "pub(super) fn flush_pending_start",
    );
    // The presentation path only queues the bounds intent: the native
    // SetBounds call pumps Win32 messages and runs in the maintenance
    // operation outside the entity borrow.
    let observe = update_bounds
        .find("self.observe_windows_native_viewport(bounds, display_scale_factor)")
        .expect("native protocol display observation");
    let pending_bounds = update_bounds
        .find("self.pending_windows_native_bounds = Some((bounds, display_scale_factor));")
        .expect("queued native HWND bounds intent");
    assert!(
        observe < pending_bounds,
        "protocol display observation and the queued HWND bounds intent must both be recorded \
         without entering the native path"
    );
    for forbidden in [
        "self.update_windows_native_bounds(",
        "native.update_bounds",
        "sink.set_bounds",
    ] {
        assert!(
            !update_bounds.contains(forbidden),
            "update_content_bounds must not call native bounds updates: {forbidden}"
        );
    }

    // The maintenance execute stage applies the queued bounds natively.
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );
    assert!(execute.contains(
        "operation\n                .native\n                .update_bounds(bounds, point(px(0.0), px(0.0)), scale_factor)"
    ));

    let observe = function_body(
        &integration,
        "pub(super) fn observe_windows_native_viewport",
        "fn physical_viewport_settings",
    );
    let fixed_guard = observe
        .find("windows_native_policy::uses_dynamic_display_updates")
        .expect("fixed desktop mode guard");
    let physical_conversion = observe
        .find("logical_bounds_to_physical")
        .expect("dynamic viewport conversion");
    assert!(
        fixed_guard < physical_conversion,
        "fixed desktop mode must stop protocol display updates before observing viewport changes"
    );
}

#[test]
fn explicit_canvas_retry_requires_confirmed_native_cleanup_and_defers_runtime_start() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let render = include_str!("render.rs").replace("\r\n", "\n");

    assert!(view.contains("[SendTab, SendShiftTab, RemoteCopy, RemotePaste, UseCanvas]"));

    let retry = function_body(
        &view,
        "fn use_canvas",
        "#[cfg(all(feature = \"windows-native-rdp\", target_os = \"windows\"))]\n    fn fail_windows_native_presentation",
    );
    let retry_gate = retry
        .find("allows_explicit_canvas_retry()")
        .expect("retry state gate");
    let native_guard = retry
        .find("if self.windows_native.is_some()")
        .expect("native child guard");
    let close_canvas = retry
        .find("close_runtime_once(&mut self.input_tx);")
        .expect("existing Canvas runtime close");
    let select_canvas = retry
        .find("RemoteDesktopPresentationInitialization::Canvas")
        .expect("explicit Canvas selection");
    assert!(retry_gate < native_guard);
    assert!(native_guard < close_canvas);
    assert!(close_canvas < select_canvas);
    assert!(retry.contains("self.output_rx = None;"));
    assert!(retry.contains("fallback_reason: None"));
    assert!(retry.contains("self.failure_detail = None;"));
    assert!(retry.contains("cx.notify();"));
    assert!(
        !retry.contains("start_runtime"),
        "the action must let the next render start exactly one Canvas runtime"
    );

    let failure = function_body(
        &view,
        "fn fail_windows_native_presentation",
        "pub(crate) fn attach_windows_native_presentation",
    );
    assert!(failure.contains("self.windows_native_display.reset();"));
    assert!(failure.contains("self.fail_presentation_initialization("));
    assert!(failure.contains("RemoteDesktopPresentation::NativeWindows"));
    assert!(!failure.contains("native.force_close"));
    let cleanup = function_body(
        &view,
        "async fn cleanup_windows_native_initialization(",
        "fn detach_windows_native_cleanup(",
    );
    assert!(cleanup.contains("native.force_close(&mut focus_parent)"));
    assert!(cleanup.contains("NativeDestroyProgress::Destroyed"));
    assert!(cleanup.contains("NativeDestroyProgress::PendingCallbacks"));
    assert!(cleanup.contains("WindowsRdpTerminalOutcome::TimedOutLeaked"));
    assert!(cleanup.contains("windows_native_retirement::retire(cx, native, generation, reason)"));
    let completion = function_body(
        &view,
        "fn complete_windows_native_initialization_cleanup(",
        "pub(crate) fn attach_windows_native_presentation",
    );
    assert!(completion.contains("canvas_retry_available: destroyed"));

    assert!(render.contains(".on_action(cx.listener(Self::use_canvas))"));
    assert!(render.contains("this.use_canvas(&UseCanvas, window, cx);"));
}

#[test]
fn rdp_presentation_status_stays_outside_the_native_child_bounds() {
    let source = include_str!("render.rs").replace("\r\n", "\n");

    for token in [
        "show_presentation_status",
        ".fallback_reason()",
        "allows_explicit_canvas_retry()",
        "remote-desktop-presentation-status",
        "remote-desktop-use-canvas",
        "RemoteDesktop.fallback_reason",
        "RemoteDesktop.use_canvas",
    ] {
        assert!(
            source.contains(token),
            "missing presentation UI token: {token}"
        );
    }
    for locale_key in [
        "fallback_feature_disabled",
        "fallback_unsupported_platform",
        "fallback_probe_reported_unavailable",
        "fallback_class_not_registered",
        "fallback_required_interface_missing",
    ] {
        assert!(
            source.contains(locale_key),
            "fallback UI must use stable taxonomy key: {locale_key}"
        );
    }

    let root = &source[source
        .find("\n        div()\n            .size_full()\n            .min_w_0()")
        .expect("remote desktop root")..];
    assert!(root.contains(".flex()\n            .flex_col()"));
    assert!(source.contains("gpui_component::ElementExt::on_prepaint("));
    assert!(source.contains("move |bounds, window, cx| {"));
    assert!(source.contains("view.update_content_bounds(bounds, window.scale_factor(), view_cx)"));
    assert!(!root.contains(".on_children_prepainted("));
    let status = root
        .find(".when(show_presentation_status")
        .expect("presentation status condition");
    let content = root.rfind(".child(content)").expect("content child");
    assert!(
        status < content,
        "the status row must be laid out before the native-child content bounds"
    );
    assert!(!source.contains("show_status_overlay"));
    assert!(!source.contains("remote-desktop-status-overlay"));
}

#[test]
fn windows_native_tab_lifecycle_defers_focus_only_while_active() {
    let render = include_str!("render.rs").replace("\r\n", "\n");
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let activate = function_body(&render, "fn on_activate", "fn on_deactivate");
    let deactivate = function_body(&render, "fn on_deactivate", "fn try_close");
    let attach = function_body(
        &view,
        "fn attach_windows_native_presentation",
        "fn apply_windows_native_ui_effect",
    );

    let active_assignment = activate
        .find("self.tab_active = true;")
        .expect("active lifecycle assignment");
    let lifecycle_dirty = activate
        .find("self.windows_native_lifecycle_dirty = true;")
        .expect("active lifecycle intent");
    let focus_requested = activate
        .find("self.windows_native_focus_requested = true;")
        .expect("active native focus intent");
    assert!(active_assignment < lifecycle_dirty);
    assert!(lifecycle_dirty < focus_requested);

    let inactive_assignment = deactivate
        .find("self.tab_active = false;")
        .expect("inactive lifecycle assignment");
    let inactive_dirty = deactivate
        .find("self.windows_native_lifecycle_dirty = true;")
        .expect("inactive lifecycle intent");
    let focus_cleared = deactivate
        .find("self.windows_native_focus_requested = false;")
        .expect("cleared native focus intent");
    let parent_focus = deactivate
        .find("window.focus(&self.focus_handle, cx);")
        .expect("GPUI parent focus handoff");
    assert!(inactive_assignment < inactive_dirty);
    assert!(inactive_dirty < focus_cleared);
    assert!(focus_cleared < parent_focus);

    // Lifecycle hooks only record pure Rust intent: native activate, focus,
    // deactivate, and event draining run in the maintenance operation outside
    // the entity borrow (COM calls pump Win32 messages).
    for forbidden in [
        "poll_windows_native_events",
        "activate_windows_native",
        "deactivate_windows_native",
        "focus_windows_native",
        "native.activate",
        "native.deactivate",
        "native.focus",
        "drain_events",
        "cx.defer_in",
    ] {
        assert!(
            !activate.contains(forbidden),
            "on_activate must stay free of native lifecycle work: {forbidden}"
        );
        assert!(
            !deactivate.contains(forbidden),
            "on_deactivate must stay free of native lifecycle work: {forbidden}"
        );
    }

    // The maintenance operation consumes the recorded intent borrow-free.
    let take = function_body(
        &view,
        "fn take_windows_native_operation(",
        "fn commit_windows_native_operation",
    );
    assert!(
        take.contains("lifecycle_dirty: std::mem::take(&mut self.windows_native_lifecycle_dirty),")
    );
    assert!(
        take.contains("focus_requested: std::mem::take(&mut self.windows_native_focus_requested),")
    );
    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );
    assert!(execute.contains(
        "let presentation_active = operation.tab_active && !operation.presentation_obscured;"
    ));
    assert!(execute.contains("if operation.lifecycle_dirty && !presentation_active {"));
    assert!(execute.contains(
        "} else if operation.lifecycle_dirty && presentation_active && allow_activation {"
    ));

    // Phase 5 only installs Rust ownership/state. LoginComplete/Reconnected
    // perform native synchronization after the entity borrow has ended.
    for forbidden in [
        "self.native_login_complete",
        "self.activate_windows_native",
        "cx.defer_in",
        "self.focus_windows_native",
    ] {
        assert!(
            !attach.contains(forbidden),
            "attach must not enter the native presentation path: {forbidden}"
        );
    }
}

/// 「遮蔽呈现」只记录纯 Rust 意图，不碰原生生命周期与输入焦点。
///
/// dialog 曾经也走这条通路（主窗口订阅 `DialogStateChanged` → `TabContainer` →
/// `set_presentation_obscured` → `native.deactivate()`），代价是弹窗背后一片空白；
/// 现在 dialog 与右键菜单一样由「按需 cloak」让位，这里只剩「GPUI 主内容真的盖住呈现」
/// 这类遮蔽在用（见 `one_core::tab_container` 的遮蔽来源合成）。
#[test]
fn windows_native_presentation_obscuring_records_intent_without_touching_the_native_lifecycle() {
    let render = include_str!("render.rs").replace("\r\n", "\n");
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let setter = function_body(&render, "fn set_presentation_obscured", "fn try_close");
    let take = function_body(
        &view,
        "fn take_windows_native_operation(",
        "fn commit_windows_native_operation",
    );
    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );

    assert!(view.contains("presentation_obscured: bool,"));
    assert!(view.contains("presentation_obscured: false,"));
    assert!(setter.contains("self.presentation_obscured = obscured;"));
    assert!(setter.contains("self.windows_native_lifecycle_dirty = true;"));
    assert!(setter.contains("self.windows_native_focus_requested = false;"));
    for forbidden in [
        "native.activate",
        "native.deactivate",
        "native.focus",
        "cx.defer_in",
    ] {
        assert!(
            !setter.contains(forbidden),
            "dialog obscuring must record pure Rust intent only: {forbidden}"
        );
    }

    assert!(take.contains("presentation_obscured: self.presentation_obscured,"));
    assert!(take.contains("pane_active: self.pane_active,"));
    assert!(take.contains("!self.presentation_obscured"));
    assert!(execute.contains(
        "let presentation_active = operation.tab_active && !operation.presentation_obscured;"
    ));
    assert!(execute.contains("allow_activation = presentation_active;"));
    assert!(execute.contains("if focus_active"));
    assert!(execute.contains("operation.lifecycle_dirty && !presentation_active"));
    assert!(
        execute.contains("operation.lifecycle_dirty && presentation_active && allow_activation")
    );
    assert!(execute.contains("now_presentable\n        && presentation_active"));
    assert!(execute.contains("if !focus_active {\n        requested_focus = None;"));
}

#[test]
fn standalone_window_starts_active_with_native_focus_requested() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let new_body = function_body(&view, "pub fn new(", "fn cancel_presentation_pacing");

    let standalone = new_body
        .find("let standalone_window = config.standalone_window;")
        .expect("standalone window detection");
    let tab_active = new_body
        .find("tab_active: standalone_window,")
        .expect("standalone windows start active");
    let focus_requested = new_body
        .find("windows_native_focus_requested: standalone_window,")
        .expect("standalone windows request native focus");
    assert!(
        standalone < tab_active && tab_active < focus_requested,
        "standalone detection must precede both activation intents"
    );
    assert!(
        !new_body[standalone..tab_active].contains("tab_active: false"),
        "initialization must never hard-code the inactive tab state"
    );
}

#[test]
fn overlay_composition_diagnostics_are_gated_behind_the_diagnostics_env() {
    let source = include_str!("windows_native_overlay/diagnostics.rs").replace("\r\n", "\n");

    assert!(source.contains("NAVOP_REMOTE_DESKTOP_DIAGNOSTICS"));
    assert!(source.contains("fn overlay_diagnostics_enabled"));
    assert!(
        source
            .matches("if !overlay_diagnostics_enabled() {")
            .count()
            >= 4,
        "every overlay log entry point must early-return when diagnostics are disabled"
    );
}

#[test]
fn local_pointer_move_makes_the_canvas_cursor_paintable_before_hiding_native_cursor() {
    let input = include_str!("input.rs");
    let move_start = input
        .find("pub(super) fn send_pointer_move")
        .expect("pointer move handler");
    let move_end = input[move_start..]
        .find("pub(super) fn send_mouse_button")
        .map(|offset| move_start + offset)
        .expect("mouse button handler");
    let pointer_move = &input[move_start..move_end];

    let pointer_hover = pointer_move
        .find("self.cursor.set_pointer_hovered(true);")
        .expect("pointer movement must keep hover state synchronized");
    let cursor_position = pointer_move
        .find("let position_changed = self.cursor.set_position(x, y);")
        .expect("local pointer movement must predict the canvas cursor position");
    let native_rehide = pointer_move
        .find("self.cursor.rehide_native_cursor_after_pointer_move();")
        .expect("native cursor must be hidden once after local prediction");
    let immediate_repaint = pointer_move
        .find("cx.notify();")
        .expect("canvas cursor movement must request an immediate repaint");
    let remote_input = pointer_move
        .find("self.send_input(RemoteDesktopInput::MouseMove { x, y });")
        .expect("pointer movement must still be sent to the remote session");

    assert!(pointer_hover < cursor_position);
    assert!(cursor_position < native_rehide);
    assert!(native_rehide < immediate_repaint);
    assert!(immediate_repaint < remote_input);
    assert!(pointer_move.contains("if position_changed {"));
    assert!(!pointer_move.contains("refresh_native_cursor"));
}

fn assert_parent_bounded_remote_desktop_content(source: &str) {
    let content_start = source
        .find("let content = gpui_component::ElementExt::on_prepaint(")
        .or_else(|| source.find("let content = div()"))
        .expect("remote desktop content");
    let root_start = source[content_start..]
        .find("\n        div()\n            .size_full()\n            .min_w_0()")
        .map(|offset| content_start + offset)
        .expect("remote desktop root");
    let content = &source[content_start..root_start];
    let root = &source[root_start..];

    for constraint in [
        ".w_full()",
        ".flex_grow(1.0)",
        ".min_w_0()",
        ".min_h_0()",
        ".relative()",
        ".overflow_hidden()",
    ] {
        assert!(content.contains(constraint));
    }
    assert!(content.contains(".child(remote_desktop_frame_canvas(canvas_paint))"));
    assert!(
        !content.contains(".when_some(rendered_frame"),
        "frame replacement must not switch between Img and status layout trees"
    );

    let status = &content[content
        .find("should_show_empty_status(")
        .expect("empty-frame status predicate")..];
    assert!(status.contains(".min_w_0()"));
    assert!(status.contains(".max_w_full()"));
    assert!(status.contains(".flex_shrink_0()"));
    assert!(status.contains(".overflow_hidden()"));
    assert!(status.contains(".whitespace_normal()"));
    assert!(status.contains(".overflow_scrollbar()"));
    assert!(status.contains("remote-desktop-copy-diagnostic"));
    assert!(status.contains("ClipboardItem::new_string"));
    assert!(status.contains(".text_center()"));
    for constraint in [
        ".size_full()",
        ".min_w_0()",
        ".min_h_0()",
        ".flex()",
        ".flex_col()",
        ".overflow_hidden()",
    ] {
        assert!(root.contains(constraint));
    }
    assert!(source.contains("gpui_component::ElementExt::on_prepaint("));
    assert!(source.contains("move |bounds, window, cx| {"));
    assert!(content.contains("view.update_content_bounds(bounds, window.scale_factor(), view_cx)"));
    assert!(!root.contains(".on_children_prepainted("));
}

#[test]
fn key_events_only_refresh_capslock_without_overwriting_physical_modifiers() {
    let source = include_str!("input.rs").replace("\r\n", "\n");
    let key_down = function_body(
        &source,
        "pub(super) fn handle_key_down",
        "pub(super) fn handle_key_up",
    );
    let key_up = function_body(
        &source,
        "pub(super) fn handle_key_up",
        "pub(super) fn send_tab",
    );

    for handler in [key_down, key_up] {
        assert!(handler.contains("self.sync_rdp_capslock_state(window.capslock());"));
        assert!(
            !handler.contains("event.keystroke.modifiers"),
            "GPUI folds Shift into printable punctuation and clears this modifier snapshot"
        );
    }
}

fn function_body<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let start = source.find(start).expect("function start");
    let end = source[start..]
        .find(end)
        .map(|offset| start + offset)
        .expect("next function");
    &source[start..end]
}

fn contains_ignoring_whitespace(source: &str, token: &str) -> bool {
    let compact = |value: &str| value.split_whitespace().collect::<String>();
    compact(source).contains(&compact(token))
}

#[test]
fn reconnect_keeps_the_presented_frame_visible() {
    let source = include_str!("render.rs");

    assert!(
        source.contains("let rendered_frame = self.rendered_frames.current().cloned();"),
        "the presentation frame must not be gated by the transient connected flag"
    );
    assert!(
        !source.contains(".then(|| self.rendered_frames.current().cloned())"),
        "a reconnect must not blank the last frame"
    );
}

#[test]
fn reconnect_status_uses_a_transient_notification_outside_tab_content() {
    let output = include_str!("output.rs");
    let notifications = include_str!("notifications.rs");
    let render = include_str!("render.rs");

    assert!(notifications.contains("window.defer(cx"));
    assert!(notifications.contains("Notification::info(message)"));
    assert!(notifications.contains("localized_reconnect_notification("));
    assert!(!notifications.contains("localized_reconnect_status("));
    assert!(
        output.contains("self.reset_session_state(None, SessionResetReason::Reconnecting, cx)")
    );
    assert!(output.contains("self.notify_reconnecting(reconnect, window, cx)"));
    assert!(!output.contains("RemoteDesktopOutput::Reconnecting(message)"));
    assert!(notifications.contains(".id1::<RemoteDesktopReconnectNotification>("));
    assert!(notifications.contains(".autohide(true)"));
    assert!(!render.contains("show_status_overlay"));
    assert!(!render.contains("remote-desktop-status-overlay"));
}

#[test]
fn rdp_disconnected_status_offers_manual_reconnect() {
    let render = include_str!("render.rs");
    let reconnect = render
        .split("Button::new(\"remote-desktop-reconnect\")")
        .nth(1)
        .expect("manual reconnect button");
    assert!(reconnect.contains("this.send_input(RemoteDesktopInput::Reconnect)"));
    assert!(render.contains("self.options.protocol == RemoteDesktopProtocol::Rdp"));
    assert!(render.contains("!self.connected"));
}

#[test]
fn session_takeover_notifies_the_user_and_requests_tab_close_without_reconnecting() {
    let output = include_str!("output.rs");
    let notifications = include_str!("notifications.rs");

    assert!(output.contains("RemoteDesktopFailure::SessionTakenOver"));
    assert!(output.contains("self.notify_session_taken_over(window, cx)"));
    assert!(output.contains("cx.emit(TabContentEvent::CloseRequested)"));
    assert!(notifications.contains("Notification::warning(message)"));
    assert!(notifications.contains("RemoteDesktopSessionNotification"));
    assert!(notifications.contains("localized_session_taken_over"));
}

#[test]
fn remote_output_wakes_render_without_fixed_interval_polling() {
    let view = include_str!("../view.rs");
    let output = include_str!("output.rs");

    assert!(
        !view.contains("Duration::from_millis(33)"),
        "remote output must not wait for the former 33ms render polling interval"
    );
    assert!(
        !view.contains("_output_poll_task"),
        "the fixed-interval output polling task must stay removed"
    );
    assert!(
        output.contains("runtime.output_rx.subscribe()"),
        "the view must subscribe to mailbox output-ready events"
    );
    assert!(
        output.contains("output_ready.wait().await"),
        "the view must wait for mailbox output-ready events"
    );
    assert!(
        output.contains("view.drain_output(window, cx)") && output.contains("cx.notify()"),
        "mailbox output-ready events must drain the mailbox and request a GPUI render"
    );
}

#[test]
fn windows_native_presentation_readiness_is_independent_of_canvas_frames() {
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let maintenance = function_body(
        &view,
        "let output_poll_task = cx.spawn",
        "cx.on_release(move |this, cx|",
    );
    let overlay = include_str!("windows_native_overlay/lifecycle.rs").replace("\r\n", "\n");
    let capability = include_str!("presentation_capability.rs").replace("\r\n", "\n");

    for token in [
        "fn mark_login_complete",
        "fn set_native_child_ready",
        "fn set_effective_visible",
        "fn can_present",
        "fn presentation_ready",
        "fn activation_pending",
        "effective_visible",
        "native_child_ready",
        "login_complete",
        "fn is_effectively_visible",
    ] {
        assert!(native.contains(token), "windows_native.rs missing {token}");
    }
    // The readiness gate must sit inside activate() so a deferred activate
    // emits no sink commands.
    let activate = function_body(
        &native,
        "fn activate<S: NativePresentationSink>",
        "fn focus<S: NativePresentationSink>",
    );
    assert!(activate.contains("if !self.can_present()"));
    assert!(activate.contains("return Ok(());"));

    for token in [
        "windows_native_display\n                    .login_complete(generation, Instant::now())",
        "windows_native_display\n                    .reconnected(generation, Instant::now())",
        "native_login_complete",
        "presentation ready",
    ] {
        assert!(view.contains(token), "view.rs missing {token}");
    }
    // LoginComplete/Reconnected drive the display reducer (force/retry), while
    // the adapter's login phase and readiness refresh run borrow-free.
    let execute = function_body(
        &view,
        "fn execute_windows_native_operation(",
        "pub struct RemoteDesktopViewConfig",
    );
    // The view must propagate the login phase into the adapter; keeping only
    // the view-local bool would leave the activate() readiness gate closed.
    assert!(execute.contains("operation.native.mark_login_complete();"));
    // The maintenance task re-reads readiness every tick.
    assert!(execute.contains("operation.native.refresh_native_readiness()"));
    assert!(execute.contains("operation.native.activation_pending()"));
    assert!(maintenance.contains("execute_windows_native_operation(operation)"));
    // Readiness transition logging happens in the pure-Rust commit phase and
    // only fires on state transitions.
    let commit = function_body(
        &view,
        "fn commit_windows_native_operation(",
        "fn attach_windows_native_presentation",
    );
    assert!(commit.contains("if readiness.transitioned {"));
    // The overlay exposes actual HWND visibility, never canvas frame readiness.
    assert!(overlay.contains("fn is_actually_visible"));
    assert!(overlay.contains("IsWindowVisible"));
    // The Windows-only probe mapping must stay exhaustive as the host error
    // enum grows; this source check runs on every platform.
    assert!(capability.contains("WindowsRdpHostError::PresentationIncomplete =>"));
    assert!(!view.contains("rendered_frames.promote()\n            && self.rendered_frames"));
}

/// The close/cleanup runners hand a timed-out adapter to the owner-thread
/// retirement queue instead of leaking it. These invariants are what make that
/// hand-off safe, so they are pinned here rather than only in unit tests.
#[test]
fn windows_native_timeout_hands_off_to_the_owner_thread_retirement_queue() {
    let view = include_str!("../view.rs").replace("\r\n", "\n");
    let retirement = include_str!("windows_native_retirement.rs").replace("\r\n", "\n");
    let drain = include_str!("../windows_native_shutdown/platform/drain.rs").replace("\r\n", "\n");

    // Every deadline path retires; none of them leaks.
    for (name, source) in [("view.rs", &view), ("drain.rs", &drain)] {
        assert!(
            source.contains("windows_native_retirement::retire("),
            "{name} must hand the timed-out adapter to the retirement queue"
        );
    }
    assert!(!view.contains("into_leaked_adapter"));
    assert!(!drain.contains("Box::leak"));

    // The queue must be installed before the view can ever time out.
    let init = function_body(&view, "pub fn init(", "pub fn refresh_keybindings(");
    assert!(
        init.contains("windows_native_retirement::init(cx);"),
        "the retirement driver must be installed during view init"
    );
    assert!(
        retirement.contains("on_app_quit("),
        "queued adapters must be accounted for when the app quits"
    );

    // GPUI borrow discipline: the driver is spawned after the global update
    // returns, because its native work pumps COM messages and would re-enter
    // the app borrow if it ran inside it.
    let retire = function_body(
        &retirement,
        "pub(crate) fn retire(",
        "pub(crate) fn pending_count(",
    );
    let update = retire.find("update_global").expect("queue update");
    let gate = retire
        .find("if start_driver")
        .expect("the driver spawn must be gated by the global update result");
    assert!(update < gate);
    assert!(
        !retire[update..gate].contains("cx.spawn("),
        "the retirement driver must never be spawned inside the app-borrow closure"
    );

    // A failed destruction attempt must be requeued with bounded grace so a
    // stuck adapter cannot grow the queue forever.
    assert!(retirement.contains("requeue"));
    assert!(retirement.contains("RETIREMENT_MAX_AGE"));
    assert!(retirement.contains("take_expired"));
    // ...and the exit path is the only place allowed to leak.
    assert!(retirement.contains("leak_unretirable"));
}

#[test]
fn windows_native_overlay_is_layered_only_while_it_is_composed() {
    let overlay_window = include_str!("windows_native_overlay/window.rs").replace("\r\n", "\n");
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");

    // A layered window stays invisible until `SetLayeredWindowAttributes` or
    // `UpdateLayeredWindow` runs for it, and this overlay calls neither: its
    // content comes from the composition visual. Creating it layered would make
    // the "composition unavailable, keep the plain child window" fallback
    // invisible instead of plain.
    let create = function_body(
        &overlay_window,
        "fn create_overlay_window(",
        "/// Takes the overlay off screen",
    );
    assert!(
        !create.contains("WS_EX_LAYERED"),
        "the overlay must not be created layered: a layered window that nothing \
         composes never becomes visible"
    );
    assert!(create.contains("WS_EX_NOPARENTNOTIFY"));

    // The style goes on with composition...
    let compose = function_body(
        &native,
        "fn compose_native_window(",
        "/// Returns an overlay that did not end up composed",
    );
    assert!(compose.contains("overlay.set_layered(true)"));
    assert!(
        compose.contains("release_composition_layering(overlay)"),
        "a failed attach or cloak must give WS_EX_LAYERED back"
    );

    // ...and comes back off on every step that did not complete.
    let release = function_body(
        &native,
        "fn release_composition_layering(",
        "struct WindowsNativePresentationSink",
    );
    assert!(release.contains("overlay.set_cloaked(false)"));
    assert!(release.contains("overlay.set_layered(false)"));

    // A composition surface that stops accepting commands must not leave a
    // cloaked window behind with nothing left to present it.
    let sink_fallback = function_body(
        &native,
        "fn fallback_to_plain_child(",
        "impl NativePresentationSink for",
    );
    assert!(sink_fallback.contains("self.composition = None;"));
    assert!(sink_fallback.contains("self.overlay.set_cloaked(false)"));
    assert!(sink_fallback.contains("self.overlay.set_layered(false)"));

    // Every place that mirrors into the composition tree has to route its
    // failure into that fallback.
    assert!(native.contains("self.fallback_to_plain_child(\"show_composition_sync_failed\");"));
    assert!(native.contains("self.fallback_to_plain_child(\"hide_composition_sync_failed\");"));
    assert!(
        native.contains("self.fallback_to_plain_child(\"set_bounds_composition_sync_failed\");")
    );
}

/// The overlay must be cloaked only once it has been positioned and painted.
///
/// Cloaking earlier leaves the composition surface permanently empty: every
/// DirectComposition call still succeeds, but the visual contributes no pixels,
/// so the composed RDP area shows the GPUI background and no later paint — not
/// even the RDP frames themselves — brings it back. Measured on Windows with a
/// layered child window wrapped by `CreateSurfaceFromHwnd`: cloaking at 1x1 and
/// resizing afterwards always produced an empty surface, while painting at the
/// final size and cloaking immediately afterwards always worked, with no settle
/// delay either way.
#[test]
fn windows_native_overlay_is_cloaked_only_after_it_is_positioned_and_painted() {
    let native = include_str!("windows_native.rs").replace("\r\n", "\n");
    let composition = include_str!("windows_native_composition.rs").replace("\r\n", "\n");
    let overlay_window = include_str!("windows_native_overlay/window.rs").replace("\r\n", "\n");
    let overlay_lifecycle =
        include_str!("windows_native_overlay/lifecycle.rs").replace("\r\n", "\n");

    // Attaching hands the window's rasterization to the visual but must not
    // cloak it: at that point the window has never been on screen.
    let compose = function_body(
        &native,
        "fn compose_native_window(",
        "/// Returns an overlay that did not end up composed",
    );
    assert!(
        !compose.contains("set_cloaked(true)"),
        "attaching must leave the overlay uncloaked; the cloak is only safe once \
         the window has been on screen at its final size and painted"
    );

    // Attaching must not cloak either. A cloak costs the session its input, so
    // the session keeps a plain child window's input until GPUI really has
    // overlay content to show; `WindowsNativeAdapter::set_overlay_cloak` is what
    // reaches for the cloak at that point.
    let attach = function_body(
        &composition,
        "pub(super) fn attach(&mut self)",
        "/// Mirrors the overlay placement",
    );
    assert!(
        attach.contains("self.cloak_pending = false;"),
        "composing a window must not cloak it"
    );
    let fresh = function_body(
        &composition,
        "pub(super) fn new(",
        "/// Whether the overlay still owes",
    );
    assert!(
        !fresh.contains("cloak_pending: true"),
        "a composition that never attached owes nothing"
    );

    // The runtime toggle that the overlay layer drives enforces the very same
    // precondition, in the very same order.
    let toggle = function_body(
        &native,
        "pub(crate) fn set_overlay_cloak(",
        "/// Builds the presentation sink",
    );
    let toggle_on_screen = toggle
        .find("is_actually_visible()")
        .expect("the runtime cloak must wait until the overlay is really on screen");
    let toggle_painted = toggle
        .find("self.overlay.redraw()")
        .expect("the runtime cloak must paint the overlay before cloaking it");
    let toggle_cloaked = toggle
        .find("self.overlay.set_cloaked(cloaked)")
        .expect("the runtime toggle is what cloaks and uncloaks the overlay");
    assert!(
        toggle_on_screen < toggle_painted && toggle_painted < toggle_cloaked,
        "the runtime cloak must follow both the visibility check and the paint"
    );
    assert!(
        toggle.contains("if !self.overlay_cloak_painted {"),
        "the synchronous repaint is a one-time precondition, not something to \
         repeat on every menu"
    );

    // The deferred step owns the order that makes the cloak safe: really on
    // screen, then painted, then cloaked.
    let deferred = function_body(
        &native,
        "fn apply_deferred_cloak(",
        "/// Retires the composed presentation",
    );
    let on_screen = deferred
        .find("is_actually_visible()")
        .expect("the cloak must wait until the overlay is really on screen");
    let painted = deferred
        .find("self.overlay.redraw()")
        .expect("the overlay must be painted before it is cloaked");
    let cloaked = deferred
        .find("self.overlay.set_cloaked(true)")
        .expect("the deferred step is what cloaks the overlay");
    assert!(
        on_screen < painted && painted < cloaked,
        "the cloak must follow both the visibility check and the paint"
    );
    assert!(deferred.contains("composition.mark_cloaked();"));

    // Every moment at which the window can become presentable retries it.
    let bounds = function_body(
        &native,
        "fn sync_composition_bounds(",
        "/// Mirrors requested visibility",
    );
    assert!(bounds.contains("self.apply_deferred_cloak(\"set_bounds\")"));
    let visibility = function_body(
        &native,
        "fn sync_composition_visibility(",
        "/// Cloaks the overlay, once doing so cannot freeze an empty surface",
    );
    assert!(visibility.contains("self.apply_deferred_cloak(\"show\")"));

    // The paint is synchronous and covers the children the RDP session draws
    // into, so nothing has to settle before the cloak.
    assert!(overlay_window.contains("RDW_UPDATENOW"));
    assert!(overlay_window.contains("RDW_ALLCHILDREN"));

    // A paint that cannot happen must not be mistaken for one that did: the
    // overlay refuses to redraw itself while it is off screen, and the caller
    // therefore keeps the cloak owed.
    let redraw = function_body(
        &overlay_lifecycle,
        "pub(crate) fn redraw(&mut self)",
        "/// Applies or removes `WS_EX_LAYERED`",
    );
    assert!(redraw.contains("!self.is_actually_visible()"));
}
