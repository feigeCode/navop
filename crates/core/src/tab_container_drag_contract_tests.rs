use crate::tab_container::{TabContainer, TabContent, TabContentEvent, TabItem};
use gpui::{
    App, AppContext, Bounds, Context, EventEmitter, FocusHandle, Focusable, IntoElement, Modifiers,
    MouseButton, Render, SharedString, Styled, TestAppContext, VisualTestContext, Window,
    WindowBounds, WindowHandle, WindowOptions, div, px, size,
};
use gpui_component::{Root, Theme};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct MergeCapableTestTab {
    title: SharedString,
    focus_handle: FocusHandle,
    merge_attempts: Arc<AtomicUsize>,
    merge_on_tab_drop: bool,
    activation_log: Arc<Mutex<Vec<String>>>,
}

impl MergeCapableTestTab {
    fn new(
        title: &'static str,
        merge_attempts: Arc<AtomicUsize>,
        merge_on_tab_drop: bool,
        activation_log: Arc<Mutex<Vec<String>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title: title.into(),
            focus_handle: cx.focus_handle(),
            merge_attempts,
            merge_on_tab_drop,
            activation_log,
        }
    }
}

impl EventEmitter<TabContentEvent> for MergeCapableTestTab {}

impl Focusable for MergeCapableTestTab {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for MergeCapableTestTab {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

impl TabContent for MergeCapableTestTab {
    fn content_key(&self) -> &'static str {
        "MergeCapableTestTab"
    }

    fn title(&self, _cx: &App) -> SharedString {
        self.title.clone()
    }

    fn closeable(&self, _cx: &App) -> bool {
        true
    }

    fn on_activate(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.activation_log
            .lock()
            .expect("activation log lock")
            .push(self.title.to_string());
    }

    fn merge_on_tab_drop(&self, _cx: &App) -> bool {
        self.merge_on_tab_drop
    }

    fn try_merge_tab_as_split(
        &mut self,
        _tab: TabItem,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Result<(), TabItem> {
        self.merge_attempts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn open_drag_test_window(
    cx: &mut TestAppContext,
    merge_on_tab_drop: bool,
) -> (
    WindowHandle<Root>,
    gpui::Entity<TabContainer>,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
) {
    let captured = Arc::new(Mutex::new(None));
    let captured_for_window = captured.clone();
    let merge_attempts = Arc::new(AtomicUsize::new(0));
    let merge_attempts_for_window = merge_attempts.clone();
    let activation_log = Arc::new(Mutex::new(Vec::new()));
    let activation_log_for_window = activation_log.clone();

    let window = cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Theme::default());
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1000.0), px(600.0)),
                    cx,
                ))),
                ..Default::default()
            },
            |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                container.update(cx, |container, cx| {
                    for id in ["first", "second", "third"] {
                        let tab = cx.new(|cx| {
                            MergeCapableTestTab::new(
                                id,
                                merge_attempts_for_window.clone(),
                                merge_on_tab_drop,
                                activation_log_for_window.clone(),
                                cx,
                            )
                        });
                        container.add_and_activate_tab_with_focus(
                            TabItem::new(id, "test", tab),
                            window,
                            cx,
                        );
                    }
                });
                *captured_for_window.lock().expect("capture lock") = Some(container.clone());
                cx.new(|cx| Root::new(container, window, cx))
            },
        )
        .expect("test window opens")
    });

    (
        window,
        captured
            .lock()
            .expect("capture lock")
            .take()
            .expect("tab container is captured"),
        merge_attempts,
        activation_log,
    )
}

fn regular_tab_ids(
    container: &gpui::Entity<TabContainer>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    cx.update(|_, cx| {
        container
            .read(cx)
            .tabs()
            .iter()
            .map(|tab| tab.id().to_string())
            .collect()
    })
}

#[gpui::test]
fn dragging_tab_onto_another_tab_reorders_without_merging(cx: &mut TestAppContext) {
    let (window, container, merge_attempts, _activation_log) = open_drag_test_window(cx, false);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    let source = cx
        .debug_bounds("tab-container.tab-0")
        .expect("source tab bounds")
        .center();
    let target = cx
        .debug_bounds("tab-container.tab-1")
        .expect("target tab bounds")
        .center();

    cx.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        source + gpui::point(px(12.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(
        vec![
            "second".to_string(),
            "first".to_string(),
            "third".to_string()
        ],
        regular_tab_ids(&container, &mut cx),
        "dragging within one tab bar must reorder tabs"
    );
    assert_eq!(
        0,
        merge_attempts.load(Ordering::SeqCst),
        "a same-container tab drop must not try to split"
    );
}

#[gpui::test]
fn remote_desktop_preferred_tab_drop_merges_instead_of_reordering(cx: &mut TestAppContext) {
    let (window, container, merge_attempts, activation_log) = open_drag_test_window(cx, true);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.update(|window, cx| {
        container.update(cx, |container, cx| {
            container.set_active_index(0, window, cx)
        });
    });
    activation_log.lock().expect("activation log lock").clear();

    let source = cx
        .debug_bounds("tab-container.tab-0")
        .expect("source tab bounds")
        .center();
    let target = cx
        .debug_bounds("tab-container.tab-2")
        .expect("target tab bounds")
        .center();
    cx.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        source + gpui::point(px(12.0), px(0.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(
        vec!["second".to_string(), "third".to_string()],
        regular_tab_ids(&container, &mut cx)
    );
    assert_eq!(1, merge_attempts.load(Ordering::SeqCst));
    assert_eq!(
        vec!["third".to_string()],
        activation_log.lock().expect("activation log lock").clone(),
        "merge must activate only the final target, never the replacement tab"
    );
}

#[gpui::test]
fn external_drop_deduplicates_an_existing_tab_id(cx: &mut TestAppContext) {
    let (window, container, merge_attempts, _activation_log) = open_drag_test_window(cx, false);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let duplicate = cx.update(|_, cx| {
        let content = cx.new(|cx| {
            MergeCapableTestTab::new(
                "duplicate",
                merge_attempts.clone(),
                false,
                Arc::new(Mutex::new(Vec::new())),
                cx,
            )
        });
        TabItem::new("second", "test", content)
    });

    cx.update(|window, cx| {
        container.update(cx, |container, cx| {
            container.accept_external_tab_drop(duplicate, window, cx);
        });
    });

    assert_eq!(3, cx.read(|cx| container.read(cx).tabs().len()));
    assert_eq!(1, cx.read(|cx| container.read(cx).active_index()));
}

#[test]
fn macos_keeps_tab_drag_enabled_while_blank_space_moves_the_window() {
    let source = include_str!("tab_container.rs");
    let macos_disable = ["let allow_tab_drag = ", "!is_macos"].concat();
    let tabs_start = source.find(".id(\"tabs\")").expect("tabs container");
    let tabs_scroll = source[tabs_start..]
        .find(".overflow_x_scroll()")
        .map(|offset| tabs_start + offset)
        .expect("scrollable tabs container");
    let tabs_boundary = source[tabs_start..]
        .find(".id(\"tab-scroll-boundary\")")
        .map(|offset| tabs_start + offset)
        .expect("tabs boundary");
    let tabs_block = &source[tabs_start..tabs_boundary];

    assert!(!source.contains(&macos_disable));
    assert!(source.contains(".id(\"tab-bar-window-drag-left\")"));
    assert!(source.contains(".id(\"tab-bar-window-drag-right\")"));
    assert!(source.contains(".id(\"tab-bar-actions-drag\")"));
    assert!(source.contains("with_tab_bar_window_drag(this, &drag_state, window)"));
    assert!(source.contains("window.start_window_move()"));
    assert!(!tabs_block.contains("window_control_area(WindowControlArea::Drag)"));
    assert!(!tabs_block.contains(".child(right_window_drag_region)"));
    assert!(tabs_scroll < tabs_boundary);
    assert!(source[tabs_boundary..].contains(".child(right_window_drag_region"));
    assert!(source.contains(".on_drag("));
    assert!(source.contains("DragTab::new("));
}
