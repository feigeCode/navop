use gpui::Axis;
use gpui_component::Placement;
use remote_desktop_view::workspace::{
    RemoteDesktopPaneId, RemoteDesktopSplitNode, RemoteDesktopSplitTree,
};

fn pane(value: u64) -> RemoteDesktopPaneId {
    RemoteDesktopPaneId::new(value)
}

#[test]
fn split_honors_all_four_placements() {
    for (placement, expected) in [
        (Placement::Left, vec![pane(2), pane(1)]),
        (Placement::Right, vec![pane(1), pane(2)]),
        (Placement::Top, vec![pane(2), pane(1)]),
        (Placement::Bottom, vec![pane(1), pane(2)]),
    ] {
        let mut tree = RemoteDesktopSplitTree::new(pane(1));
        assert!(tree.split(pane(1), pane(2), placement));
        assert_eq!(expected, tree.panes());
    }
}

#[test]
fn nested_splits_keep_binary_groups_on_the_target_branch() {
    let mut tree = RemoteDesktopSplitTree::new(pane(1));
    assert!(tree.split(pane(1), pane(2), Placement::Right));
    assert!(tree.split(pane(2), pane(3), Placement::Bottom));
    assert!(tree.split(pane(1), pane(4), Placement::Bottom));

    let RemoteDesktopSplitNode::Group { axis, children, .. } = tree.root() else {
        panic!("root should be a split group");
    };
    assert_eq!(Axis::Horizontal, *axis);
    assert_eq!(2, children.len());
    assert!(children.iter().all(|child| matches!(
        child,
        RemoteDesktopSplitNode::Group {
            axis: Axis::Vertical,
            ..
        }
    )));
    assert_eq!(vec![pane(1), pane(4), pane(2), pane(3)], tree.panes());
}

#[test]
fn removing_any_pane_collapses_empty_groups_and_preserves_a_neighbor() {
    let mut tree = RemoteDesktopSplitTree::new(pane(1));
    tree.split(pane(1), pane(2), Placement::Right);
    tree.split(pane(2), pane(3), Placement::Bottom);

    assert_eq!(Some(pane(3)), tree.remove(pane(2)));
    assert_eq!(vec![pane(1), pane(3)], tree.panes());
    assert!(!tree.contains(pane(2)));

    assert_eq!(Some(pane(1)), tree.remove(pane(3)));
    assert_eq!(
        &RemoteDesktopSplitNode::Pane { pane_id: pane(1) },
        tree.root()
    );
    assert_eq!(None, tree.remove(pane(1)));
}

#[test]
fn split_rejects_duplicate_panes_and_missing_targets() {
    let mut tree = RemoteDesktopSplitTree::new(pane(1));
    assert!(tree.split(pane(1), pane(2), Placement::Right));
    assert!(!tree.split(pane(1), pane(2), Placement::Bottom));
    assert!(!tree.split(pane(99), pane(3), Placement::Right));
    assert_eq!(vec![pane(1), pane(2)], tree.panes());
}

#[test]
fn only_a_single_pane_can_transfer_into_another_workspace() {
    let mut tree = RemoteDesktopSplitTree::new(pane(1));
    assert_eq!(Some(pane(1)), tree.transferable_pane());

    tree.split(pane(1), pane(2), Placement::Right);

    assert_eq!(None, tree.transferable_pane());
}
