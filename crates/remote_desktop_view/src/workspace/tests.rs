use std::collections::HashMap;

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, TestAppContext, VisualTestContext,
    Window,
};
use gpui_component::Placement;
use one_core::storage::RdpSettings;
use one_core::tab_container::{TabContent as _, TabContentEvent};
use remote_desktop::{
    RemoteDesktopBackendPreference, RemoteDesktopConnectionOptions, RemoteDesktopProtocol,
};

use super::pane_tab_transfer::RemoteDesktopPaneTabMetadata;
use super::view::RemoteDesktopPaneInsertion;
use super::{RemoteDesktopPaneId, RemoteDesktopSplitNode, RemoteDesktopWorkspace};
use crate::view::{RemoteDesktopView, RemoteDesktopViewConfig};

mod interaction;

fn options(protocol: RemoteDesktopProtocol) -> RemoteDesktopConnectionOptions {
    RemoteDesktopConnectionOptions {
        protocol,
        backend_preference: RemoteDesktopBackendPreference::Canvas,
        destination: "127.0.0.1:5900".to_string(),
        username: None,
        password: None,
        domain: None,
        read_only: false,
        audio_playback: false,
        audio_capture: false,
        shared_folders: Vec::new(),
        rdp: RdpSettings::default(),
        proxy: None,
    }
}

fn config(protocol: RemoteDesktopProtocol, title: &str) -> RemoteDesktopViewConfig {
    RemoteDesktopViewConfig {
        options: options(protocol),
        title: title.to_string(),
        tab_index: Some(0),
        standalone_window: false,
    }
}

fn metadata(id: &str) -> RemoteDesktopPaneTabMetadata {
    RemoteDesktopPaneTabMetadata::new(
        id.to_string(),
        "vnc".to_string(),
        HashMap::from([("source".to_string(), "saved".to_string())]),
    )
}

fn new_view(
    protocol: RemoteDesktopProtocol,
    title: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<RemoteDesktopView> {
    let window_handle = window.window_handle();
    cx.new(|cx| {
        let mut view = RemoteDesktopView::new(config(protocol, title), window_handle, cx);
        view.disable_runtime_for_test();
        view
    })
}

fn canvas_workspace(
    title: &str,
    window: &mut Window,
    cx: &mut Context<RemoteDesktopWorkspace>,
) -> RemoteDesktopWorkspace {
    let pane = new_view(RemoteDesktopProtocol::Vnc, title, window, cx);
    RemoteDesktopWorkspace::from_pane(pane, metadata("vnc-1"), window, cx)
}

fn draw(visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
}

fn insertion(pane: Entity<RemoteDesktopView>, id: &str) -> RemoteDesktopPaneInsertion {
    RemoteDesktopPaneInsertion {
        target: RemoteDesktopPaneId::new(1),
        placement: Placement::Right,
        pane,
        metadata: metadata(id),
    }
}

#[gpui::test]
fn canvas_panes_split_activate_and_close_independently(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.on_activate(window, cx));
    });
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane.clone(), "vnc-2"), window, cx));
            assert_eq!(RemoteDesktopPaneId::new(2), workspace.active_pane_id);
        });
    });

    workspace.update(visual, |workspace, cx| {
        let first = workspace.panes[&RemoteDesktopPaneId::new(1)].clone();
        workspace.activate_entity(first, cx);
    });
    visual.read(|cx| {
        assert_eq!(2, workspace.read(cx).panes.len());
        assert_eq!(
            RemoteDesktopPaneId::new(1),
            workspace.read(cx).active_pane_id
        );
    });

    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let first = workspace.panes[&RemoteDesktopPaneId::new(1)].clone();
            first.read(cx).focus_handle(cx).focus(window, cx);
            workspace.request_close_pane(RemoteDesktopPaneId::new(1), window, cx);
        });
    });
    visual.run_until_parked();

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(1, workspace.panes.len());
        assert_eq!(RemoteDesktopPaneId::new(2), workspace.active_pane_id);
        assert!(matches!(
            workspace.split_tree.root(),
            RemoteDesktopSplitNode::Pane { pane_id } if *pane_id == RemoteDesktopPaneId::new(2)
        ));
        assert!(workspace.split_states.is_empty());
    });
    visual.update(|window, cx| {
        let remaining = workspace.read(cx).active_pane();
        assert!(remaining.read(cx).focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn detaching_a_pane_preserves_tab_identity_and_the_live_view(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.on_activate(window, cx));
    });
    let second = visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane.clone(), "vnc-2"), window, cx));
        });
        pane
    });

    let tab = visual
        .update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.detach_pane_as_tab(RemoteDesktopPaneId::new(2), window, cx)
            })
        })
        .expect("split pane should detach");

    assert_eq!("vnc-2", tab.id().as_ref());
    assert_eq!("vnc", tab.from().as_ref());
    assert_eq!(Some(&"saved".to_string()), tab.metadata().get("source"));
    visual.read(|cx| {
        let restored = tab
            .content()
            .view()
            .downcast::<RemoteDesktopWorkspace>()
            .expect("detached pane should be wrapped in a workspace");
        assert!(restored.read(cx).panes.values().any(|pane| pane == &second));
        assert_eq!(1, workspace.read(cx).panes.len());
        assert_eq!(
            RemoteDesktopPaneId::new(1),
            workspace.read(cx).active_pane_id
        );
    });
    visual.update(|window, cx| {
        let remaining = workspace.read(cx).active_pane();
        assert!(remaining.read(cx).focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn detaching_the_host_pane_never_reuses_the_workspace_tab_id(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("host", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "other", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
        });
    });

    let tab = visual
        .update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.detach_pane_as_tab(RemoteDesktopPaneId::new(1), window, cx)
            })
        })
        .expect("host pane should detach");

    assert_ne!("vnc-1", tab.id().as_ref());
    assert!(tab.id().starts_with("vnc-1-pane-"));
    visual.read(|cx| {
        assert_eq!(1, workspace.read(cx).panes.len());
        assert!(
            workspace
                .read(cx)
                .panes
                .contains_key(&RemoteDesktopPaneId::new(2))
        );
    });
    assert_ne!("vnc-2", tab.id().as_ref());
}

#[gpui::test]
fn session_close_request_closes_only_the_source_pane(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
        });
    });

    visual.update(|_window, cx| {
        let first = workspace.read(cx).panes[&RemoteDesktopPaneId::new(1)].clone();
        first.update(cx, |_, cx| cx.emit(TabContentEvent::CloseRequested));
    });
    visual.run_until_parked();

    visual.read(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(1, workspace.panes.len());
        assert!(workspace.panes.contains_key(&RemoteDesktopPaneId::new(2)));
    });
}

#[gpui::test]
fn resizable_divider_updates_real_pane_bounds(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) = cx.add_window_view(|window, cx| canvas_workspace("one", window, cx));
    visual.update(|window, cx| {
        let pane = new_view(RemoteDesktopProtocol::Vnc, "two", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(workspace.insert_pane(insertion(pane, "vnc-2"), window, cx));
        });
    });
    draw(visual);

    let first_before = visual
        .debug_bounds("remote-desktop-pane-1")
        .expect("first pane should be rendered");
    let second_before = visual
        .debug_bounds("remote-desktop-pane-2")
        .expect("second pane should be rendered");
    assert!(second_before.origin.x >= first_before.origin.x + first_before.size.width);
    let state = visual.read(|cx| {
        let workspace = workspace.read(cx);
        let split_id = workspace.split_tree.split_ids()[0];
        workspace.split_states[&split_id].clone()
    });
    let target = first_before.size.width + gpui::px(40.0);
    visual.update(|window, cx| {
        state.update(cx, |state, cx| state.resize_panel(0, target, window, cx));
    });
    draw(visual);

    let first_after = visual.debug_bounds("remote-desktop-pane-1").unwrap();
    let second_after = visual.debug_bounds("remote-desktop-pane-2").unwrap();
    assert!(first_after.size.width > first_before.size.width);
    assert!(second_after.size.width < second_before.size.width);
}

#[gpui::test]
fn pending_non_canvas_presentation_cannot_enter_a_split(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (workspace, visual) =
        cx.add_window_view(|window, cx| canvas_workspace("canvas", window, cx));

    visual.update(|window, cx| {
        let pending = new_view(RemoteDesktopProtocol::Rdp, "pending", window, cx);
        workspace.update(cx, |workspace, cx| {
            assert!(!workspace.insert_pane(insertion(pending, "rdp-2"), window, cx));
            assert_eq!(1, workspace.panes.len());
        });
    });
}
