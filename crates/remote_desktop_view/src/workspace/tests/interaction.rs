use one_core::tab_container::DragTab;

use super::*;

#[gpui::test]
fn native_presentation_can_enter_a_split(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) =
        cx.add_window_view(|window, cx| canvas_workspace("canvas", window, cx));

    visual.update(|window, cx| {
        let native = new_view(RemoteDesktopProtocol::Rdp, "native", window, cx);
        native.update(cx, |view, _| view.set_native_presentation_for_test());
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(native, "rdp-2"), window, cx));
            assert_eq!(2, workspace.panes.len());
        });
    });
}

#[gpui::test]
fn native_split_keeps_drop_targets_in_local_chrome(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) =
        cx.add_window_view(|window, cx| canvas_workspace("canvas", window, cx));
    visual.update(|window, cx| {
        let native = new_view(RemoteDesktopProtocol::Rdp, "native", window, cx);
        native.update(cx, |view, _| view.set_native_presentation_for_test());
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(native, "rdp-2"), window, cx));
        });
    });
    draw(visual);

    let pane = visual.debug_bounds("remote-desktop-pane-1").unwrap();
    let drop_region = visual.debug_bounds("remote-desktop-drop-region-1").unwrap();
    assert!(drop_region.origin.y >= pane.origin.y);
    assert!(drop_region.origin.y + drop_region.size.height <= pane.origin.y + pane.size.height);
    assert!(drop_region.size.height < pane.size.height);
}

#[gpui::test]
fn tab_activation_shares_visibility_but_keeps_only_one_pane_active(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
            workspace.on_activate(window, cx);
        });
    });

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        for (pane_id, pane) in &workspace.panes {
            let (tab_active, pane_active) = pane.read(cx).presentation_activity_for_test();
            assert!(tab_active);
            assert_eq!(*pane_id == workspace.active_pane_id, pane_active);
        }
    });
}

#[gpui::test]
fn concurrent_pane_closes_leave_only_one_whole_tab_close_pending(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
            workspace.request_close_pane(RemoteDesktopPaneId::new(1), window, cx);
            workspace.request_close_pane(RemoteDesktopPaneId::new(2), window, cx);
        });
    });
    let in_flight_close = visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.try_close("in-flight", window, cx)
        })
    });
    assert!(!futures::executor::block_on(in_flight_close));
    visual.run_until_parked();

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(1, workspace.panes.len());
        assert_eq!(1, workspace.closed_panes.len());
        assert_eq!(1, workspace.closing_panes.len());
        assert!(
            workspace
                .panes
                .keys()
                .all(|pane_id| workspace.closing_panes.contains(pane_id))
        );
    });
    let close = visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.try_close("vnc-workspace", window, cx)
        })
    });
    assert!(futures::executor::block_on(close));
}

#[gpui::test]
fn whole_workspace_close_completes_after_all_panes(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
        });
    });

    let close = visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.try_close("workspace", window, cx)
        })
    });
    visual.run_until_parked();

    assert!(futures::executor::block_on(close));
    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert!(!workspace.close_all_in_progress);
        assert_eq!(2, workspace.closed_panes.len());
        assert!(
            workspace
                .panes
                .keys()
                .all(|pane_id| workspace.closed_panes.contains(pane_id))
        );
    });
}

#[gpui::test]
fn failed_close_all_prunes_only_completed_panes(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
            workspace.close_all_in_progress = true;
            workspace
                .closing_panes
                .extend([RemoteDesktopPaneId::new(1), RemoteDesktopPaneId::new(2)]);
            workspace.finish_close_all(vec![RemoteDesktopPaneId::new(1)], false, cx);
        });
    });

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(1, workspace.panes.len());
        assert!(workspace.panes.contains_key(&RemoteDesktopPaneId::new(2)));
        assert_eq!(RemoteDesktopPaneId::new(2), workspace.active_pane_id);
        assert!(workspace.closing_panes.is_empty());
        assert!(workspace.closed_panes.is_empty());
        assert!(!workspace.close_all_in_progress);
    });
}

#[gpui::test]
fn deferred_close_is_not_lost_after_the_other_pane_detaches(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
            workspace.defer_close_pane(RemoteDesktopPaneId::new(1), window, cx);
            let detached = workspace
                .detach_pane_as_tab(RemoteDesktopPaneId::new(2), window, cx)
                .expect("second pane should detach before the deferred close");
            drop(detached);
        });
    });
    visual.run_until_parked();

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(1, workspace.panes.len());
        assert!(
            workspace
                .closing_panes
                .contains(&RemoteDesktopPaneId::new(1))
        );
    });
}

#[gpui::test]
fn external_self_drop_does_not_detach_the_source_pane(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
        });
    });

    let drag = visual.update(|_window, cx| {
        workspace.update(cx, |workspace, cx| {
            let source = workspace
                .external_tab_drag_source(RemoteDesktopPaneId::new(2), cx.entity().downgrade())
                .expect("remote desktop external drag source");
            DragTab::from_external("two".into(), source)
        })
    });
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.drop_remote_desktop_tab(
                RemoteDesktopPaneId::new(1),
                Placement::Right,
                &drag,
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(2, workspace.panes.len());
        assert!(workspace.panes.contains_key(&RemoteDesktopPaneId::new(1)));
        assert!(workspace.panes.contains_key(&RemoteDesktopPaneId::new(2)));
    });
}
