//! 列头筛选提交回归测试。
//!
//! 分页表格的列头筛选只在面板收起时提交一次快照，由 delegate 编译成整表 SQL；
//! 实时勾选不能触发提交，否则连续勾选会每点一次就查一次库。这里只验证提交时机
//! 与快照内容，不依赖真实数据库。

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    Styled, TestAppContext, VisualTestContext, Window, WindowOptions, div,
};
use gpui_component::Root;

use crate::{
    TableDisplaySettings,
    edit_table::{
        Column, EditTable, EditTableDelegate, EditTableState, TableKeybindings,
        filter_panel::{FilterValue, FilterValueKey},
    },
    init_table_display_settings,
};

type CommittedFilters = Rc<RefCell<Option<HashMap<usize, HashSet<FilterValueKey>>>>>;

/// 记录 `on_column_filter_committed` 收到的快照。
struct RecordingDelegate {
    committed: CommittedFilters,
}

impl EditTableDelegate for RecordingDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        2
    }

    fn rows_count(&self, _cx: &App) -> usize {
        1
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        let name = SharedString::from(format!("col-{col_ix}"));
        Column::new(name.clone(), name)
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

    fn column_filter_enabled(&self, _cx: &App) -> bool {
        true
    }

    fn get_column_filter_values(&self, _col_ix: usize, _cx: &App) -> Vec<FilterValue> {
        vec![FilterValue {
            key: FilterValueKey::Text("b".to_string()),
            value: "b".to_string(),
            count: 1,
            checked: false,
            selected: false,
            custom: false,
        }]
    }

    fn on_column_filter_committed(
        &mut self,
        filters: &HashMap<usize, HashSet<FilterValueKey>>,
        _cx: &mut Context<EditTableState<Self>>,
    ) {
        *self.committed.borrow_mut() = Some(filters.clone());
    }
}

struct CommitHost {
    table: Entity<EditTableState<RecordingDelegate>>,
}

impl Render for CommitHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(EditTable::new(&self.table))
    }
}

fn open_table(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<EditTableState<RecordingDelegate>>,
    CommittedFilters,
) {
    cx.update(gpui_component::init);
    cx.update(|cx| {
        init_table_display_settings(cx, TableDisplaySettings::new(40));
        crate::edit_table::init(cx, &TableKeybindings::default());
    });

    let committed: CommittedFilters = Rc::new(RefCell::new(None));
    let committed_handle = committed.clone();
    let table_slot: Rc<RefCell<Option<Entity<EditTableState<RecordingDelegate>>>>> =
        Rc::new(RefCell::new(None));
    let table_slot_handle = table_slot.clone();

    let window = cx.update(|cx| {
        cx.open_window(WindowOptions::default(), |window, cx| {
            let table = cx.new(|cx| {
                EditTableState::new(
                    RecordingDelegate {
                        committed: committed_handle.clone(),
                    },
                    window,
                    cx,
                )
            });
            *table_slot_handle.borrow_mut() = Some(table.clone());
            let host = cx.new(|_| CommitHost { table });
            cx.new(|cx| Root::new(host, window, cx))
        })
        .expect("open column filter commit window")
    });

    let table = table_slot
        .borrow_mut()
        .take()
        .expect("table entity is created when the window opens");
    (
        VisualTestContext::from_window(window.into(), cx),
        table,
        committed,
    )
}

#[gpui::test]
fn closing_filter_panel_commits_selected_values(cx: &mut TestAppContext) {
    let (mut cx, table, committed) = open_table(cx);

    cx.update(|window, cx| {
        table.update(cx, |state, cx| {
            state.set_column_filter(
                0,
                HashSet::from([FilterValueKey::Text("b".to_string())]),
                cx,
            );
            state.open_filter_panel(0, window, cx);
            state.close_filter_panel(cx);
        });
    });

    let snapshot = committed
        .borrow()
        .clone()
        .expect("关闭筛选面板必须提交一次");
    assert_eq!(snapshot.len(), 1, "只提交被筛选的列");
    assert_eq!(
        snapshot.get(&0),
        Some(&HashSet::from([FilterValueKey::Text("b".to_string())]))
    );
}

#[gpui::test]
fn closing_filter_panel_without_selection_commits_empty_snapshot(cx: &mut TestAppContext) {
    let (mut cx, table, committed) = open_table(cx);

    cx.update(|window, cx| {
        table.update(cx, |state, cx| {
            state.open_filter_panel(0, window, cx);
            state.clear_column_filter(0, cx);
            state.close_filter_panel(cx);
        });
    });

    let snapshot = committed
        .borrow()
        .clone()
        .expect("关闭筛选面板必须提交一次");
    assert!(snapshot.is_empty(), "取消全部勾选后应提交空快照");
}

#[gpui::test]
fn switching_filter_columns_commits_previous_column(cx: &mut TestAppContext) {
    let (mut cx, table, committed) = open_table(cx);

    cx.update(|window, cx| {
        table.update(cx, |state, cx| {
            state.set_column_filter(
                0,
                HashSet::from([FilterValueKey::Text("b".to_string())]),
                cx,
            );
            state.open_filter_panel(0, window, cx);
            // 直接切到另一列：旧列必须先提交，否则旧筛选只留在本地过滤里。
            state.open_filter_panel(1, window, cx);
        });
    });

    let snapshot = committed
        .borrow()
        .clone()
        .expect("切换列前必须提交旧列筛选");
    assert_eq!(
        snapshot.get(&0),
        Some(&HashSet::from([FilterValueKey::Text("b".to_string())]))
    );
    assert!(!snapshot.contains_key(&1), "新列还没有筛选，不应出现");
}
