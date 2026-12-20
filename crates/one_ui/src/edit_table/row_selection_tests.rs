//! 数据行选中高亮的真实布局回归（issue #559）。

use gpui::{
    App, AppContext as _, Background, Context, Div, Entity, InteractiveElement as _, IntoElement,
    Modifiers, ParentElement as _, Render, SharedString, Stateful, Styled as _, TestAppContext,
    VisualTestContext, Window, WindowOptions, div, point, px,
};
use gpui_component::{ActiveTheme, Root};

use crate::edit_table::{
    Column, EditTable, EditTableDelegate, EditTableState, state::ROW_SELECTOR_PREFIX,
};

const ROW_COUNT: usize = 3;

struct SelectionDelegate;

impl EditTableDelegate for SelectionDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        2
    }

    fn rows_count(&self, _cx: &App) -> usize {
        ROW_COUNT
    }

    fn row_number_enabled(&self, _cx: &App) -> bool {
        true
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        let name = SharedString::from(format!("col-{col_ix}"));
        Column::new(name.clone(), name)
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) -> Stateful<Div> {
        // 自定义行样式不得覆盖选中底色。
        div().id(("row", row_ix)).bg(cx.theme().table_even)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) -> impl IntoElement {
        div().child(format!("{row_ix}-{col_ix}"))
    }
}

struct SelectionHost {
    table: Entity<EditTableState<SelectionDelegate>>,
}

impl Render for SelectionHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(EditTable::new(&self.table))
    }
}

fn open_table(
    cx: &mut TestAppContext,
) -> (VisualTestContext, Entity<EditTableState<SelectionDelegate>>) {
    cx.update(gpui_component::init);

    let (window, table) = cx.update(|cx| {
        let mut table = None;
        let window = cx
            .open_window(WindowOptions::default(), |window, cx| {
                let table_entity = cx.new(|cx| EditTableState::new(SelectionDelegate, window, cx));
                table = Some(table_entity.clone());
                let host = cx.new(|_| SelectionHost {
                    table: table_entity,
                });
                cx.new(|cx| Root::new(host, window, cx))
            })
            .expect("open row selection test window");
        (window, table.expect("row selection table"))
    });

    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    (cx, table)
}

fn assert_row_overlay_tracks_row(cx: &mut VisualTestContext, row_ix: usize) {
    let row_selector = format!("{ROW_SELECTOR_PREFIX}{row_ix}").leak();
    let overlay_selector = format!("edit-table-row-selection-{row_ix}").leak();
    let row = cx.debug_bounds(row_selector).expect("row lays out");
    let overlay = cx
        .debug_bounds(overlay_selector)
        .expect("selected row overlay lays out");

    assert!(
        (overlay.origin.x - row.origin.x).abs() <= gpui::px(2.),
        "选中覆盖层离开了所在行：row={row:?}, overlay={overlay:?}"
    );
    assert!(
        (overlay.origin.y - row.origin.y).abs() <= gpui::px(2.),
        "选中覆盖层离开了所在行：row={row:?}, overlay={overlay:?}"
    );
    assert!(
        (overlay.size.width - row.size.width).abs() <= gpui::px(2.),
        "选中覆盖层宽度应覆盖整行：row={row:?}, overlay={overlay:?}"
    );
    assert!(
        (overlay.size.height - row.size.height).abs() <= gpui::px(2.),
        "选中覆盖层高度应覆盖整行：row={row:?}, overlay={overlay:?}"
    );
}

#[gpui::test]
fn selected_row_overlay_tracks_its_row(cx: &mut TestAppContext) {
    let (mut cx, table) = open_table(cx);
    table.update(&mut cx, |table, cx| table.set_selected_row(1, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    assert_row_overlay_tracks_row(&mut cx, 1);
}

fn selected_row_is_painted(cx: &mut VisualTestContext, row_ix: usize) -> bool {
    let selector = format!("{ROW_SELECTOR_PREFIX}{row_ix}").leak();
    let row = cx.debug_bounds(selector).expect("row lays out");
    let (active, scale, quads) = cx.update(|window, app| {
        (
            Background::from(app.theme().table_active),
            window.scale_factor(),
            window.painted_quads(),
        )
    });
    let left = f32::from(row.origin.x) * scale;
    let top = f32::from(row.origin.y) * scale;
    let width = f32::from(row.size.width) * scale;
    let height = f32::from(row.size.height) * scale;

    quads.into_iter().any(|quad| {
        quad.background == active
            && (quad.bounds.origin.x.0 - left).abs() <= 2.
            && (quad.bounds.origin.y.0 - top).abs() <= 2.
            && quad.bounds.size.width.0 >= width - 2.
            && quad.bounds.size.height.0 >= height - 2.
    })
}

#[gpui::test]
fn cell_selection_row_highlight_survives_mouse_exit_and_horizontal_scroll(cx: &mut TestAppContext) {
    let (mut cx, table) = open_table(cx);
    table.update(&mut cx, |table, cx| table.select_cell(1, 1, cx));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(selected_row_is_painted(&mut cx, 1), "选中后整行必须有底色");
    assert_row_overlay_tracks_row(&mut cx, 1);

    let row = cx.debug_bounds("edit-table-row-1").unwrap();
    let outside = point(row.origin.x + row.size.width + px(20.), row.origin.y);
    cx.simulate_mouse_move(outside, None, Modifiers::default());
    table.update(&mut cx, |table, _| {
        table
            .horizontal_scroll_handle
            .set_offset(point(px(-100.), px(0.)));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    assert!(
        selected_row_is_painted(&mut cx, 1),
        "鼠标移开并横向滚动后，选中行底色必须保留"
    );
    assert_row_overlay_tracks_row(&mut cx, 1);
}

#[gpui::test]
fn clicking_a_data_cell_creates_a_persistent_row_highlight(cx: &mut TestAppContext) {
    let (mut cx, table) = open_table(cx);
    let row = cx.debug_bounds("edit-table-row-1").unwrap();
    let click_at = point(row.origin.x + px(100.), row.origin.y + row.size.height / 2.);
    cx.simulate_click(click_at, Modifiers::default());
    cx.run_until_parked();

    let selected_rows = cx.update(|_, app| table.read(app).selection().selected_rows());
    assert_eq!(vec![1], selected_rows, "点击后必须产生持久选区");
    assert!(selected_row_is_painted(&mut cx, 1));

    let outside = point(row.origin.x + row.size.width + px(20.), row.origin.y);
    cx.simulate_mouse_move(outside, None, Modifiers::default());
    table.update(&mut cx, |table, _| {
        table
            .horizontal_scroll_handle
            .set_offset(point(px(-100.), px(0.)));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    assert_eq!(
        vec![1],
        cx.update(|_, app| table.read(app).selection().selected_rows())
    );
    assert!(
        selected_row_is_painted(&mut cx, 1),
        "实际点击后，鼠标离开和滚动不能清除行高亮"
    );
    assert_row_overlay_tracks_row(&mut cx, 1);
}

#[gpui::test]
fn multiple_selected_rows_keep_their_background(cx: &mut TestAppContext) {
    let (mut cx, table) = open_table(cx);
    table.update(&mut cx, |table, cx| {
        table.select_cell(0, 1, cx);
        table.add_to_selection(2, 1, cx);
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    assert!(selected_row_is_painted(&mut cx, 0));
    assert!(!selected_row_is_painted(&mut cx, 1));
    assert!(selected_row_is_painted(&mut cx, 2));

    let row = cx.debug_bounds("edit-table-row-0").unwrap();
    let outside = point(row.origin.x + row.size.width + px(20.), row.origin.y);
    cx.simulate_mouse_move(outside, None, Modifiers::default());
    table.update(&mut cx, |table, _| {
        table
            .horizontal_scroll_handle
            .set_offset(point(px(-100.), px(0.)));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    assert!(selected_row_is_painted(&mut cx, 0));
    assert!(!selected_row_is_painted(&mut cx, 1));
    assert!(selected_row_is_painted(&mut cx, 2));
}
