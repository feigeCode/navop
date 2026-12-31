use db::sql_editor::execution::{SqlExecutionResultSource, sql_fingerprint};
use db::sql_editor::statement_ranges::SqlTextRange;
use gpui::{AppContext, TestAppContext, WindowOptions};
use gpui_component::Root;

use crate::sidebar::execution_history_panel::ExecutionHistoryPanel;
use crate::sql_result_tab::{SqlResultTab, SqlResultTabContainer};

#[test]
fn result_tab_preserves_execution_source_identity() {
    let source = SqlExecutionResultSource {
        request_id: 3,
        document_revision: 7,
        source_range: Some(SqlTextRange {
            start_byte: 10,
            end_byte: 18,
        }),
        sql_fingerprint: sql_fingerprint("select 2"),
        statement_index: Some(1),
    };
    let tab = SqlResultTab {
        sql: "select 2".to_string(),
        result: db::SqlResult::Exec(db::ExecResult {
            sql: "select 2".to_string(),
            rows_affected: 0,
            elapsed_ms: 0,
            message: None,
        }),
        execution_time: "0ms".to_string(),
        rows_count: "0 rows".to_string(),
        data_grid: None,
        content: None,
        source,
    };

    assert_eq!(source, tab.source);
}

#[test]
fn statement_summary_has_a_clipped_scroll_boundary_and_visible_scrollbar() {
    let source = include_str!("sql_result_tab.rs");

    assert!(source.contains(".id(\"statement-list-viewport\")"));
    assert!(source.contains(".min_h_0()"));
    assert!(source.contains(".overflow_hidden()"));
    assert!(source.contains("Scrollbar::vertical(&self.scroll_handle)"));
}

#[test]
fn result_tabs_keep_content_shrinkable_inside_the_panel() {
    let source = include_str!("sql_result_tab.rs");

    assert!(source.contains(".id(\"sql-result-content\")"));
    assert!(source.contains(".min_w_0()"));
    assert!(source.contains(".min_h_0()"));
}

#[test]
fn result_content_wrapper_provides_a_full_height_vertical_flex_context() {
    let source = include_str!("sql_result_tab.rs");
    let wrapper = source
        .split(".id(\"sql-result-content\")")
        .nth(1)
        .expect("result content wrapper should exist");

    assert!(wrapper.contains(".flex_col()"));
    assert!(wrapper.contains(".size_full()"));
}

#[test]
fn statement_scrollbar_has_an_explicit_overlay_boundary() {
    let source = include_str!("sql_result_tab.rs");
    let scrollbar = source
        .split(".id(\"statement-list-container\")")
        .nth(1)
        .and_then(|source| source.split(".into_any_element()").next())
        .expect("statement scrollbar boundary should exist");

    assert!(scrollbar.contains("Scrollbar::vertical(&self.scroll_handle)"));
    assert!(scrollbar.contains(".absolute()"));
    assert!(scrollbar.contains(".top_0()"));
    assert!(scrollbar.contains(".right_0()"));
    assert!(scrollbar.contains(".bottom_0()"));
}

#[test]
fn closing_outer_sql_editor_releases_result_data() {
    let source = include_str!("sql_editor_view.rs");
    let release = source
        .split("cx.on_release")
        .nth(1)
        .and_then(|source| source.split("\n            }));").next())
        .expect("SQL editor release callback should exist");

    assert!(
        release.contains(".release_results("),
        "closing the outer editor must clear results, not only close the database session"
    );
}

#[test]
fn result_metadata_tasks_do_not_retain_closed_result_tables() {
    let source = include_str!("table_data/data_grid.rs");
    for function in [
        "pub fn load_column_meta_for_sql_result",
        "pub fn load_sql_result_column_comments",
    ] {
        let body = source
            .split(function)
            .nth(1)
            .and_then(|source| source.split("\n    pub fn ").next())
            .expect("result metadata function should exist");
        assert!(
            body.contains("self.table.downgrade()"),
            "{function} must not hold a strong table entity across await"
        );
    }
}

#[test]
fn clickhouse_view_probe_does_not_retain_closed_result_grid() {
    let source = include_str!("sql_result_tab.rs");
    let probe = source
        .split("database_type == one_core::storage::DatabaseType::ClickHouse")
        .nth(1)
        .and_then(|source| source.split("\n                }").next())
        .expect("ClickHouse view probe should exist");

    assert!(probe.contains("let data_grid = data_grid.downgrade();"));
}

#[gpui::test]
fn release_results_discards_data_and_stops_execution(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(one_core::settings::AppSettings::default());
    });
    let mut result_container = None;
    let _window = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let history = cx.new(|cx| ExecutionHistoryPanel::new(Vec::new(), cx));
                let results = cx.new(|cx| SqlResultTabContainer::new(history, window, cx));
                result_container = Some(results.clone());
                cx.new(|cx| Root::new(results, window, cx))
            })
        })
        .expect("open result container test window");
    let result_container = result_container.expect("result container should be created");
    let result = db::SqlResult::Exec(db::ExecResult {
        sql: "update widgets set name = 'test'".to_string(),
        rows_affected: 1,
        elapsed_ms: 0,
        message: None,
    });

    result_container.update(cx, |results, cx| {
        results.all_results.update(cx, |all_results, _| {
            all_results.push(result.clone());
        });
        results.result_tabs.update(cx, |tabs, _| {
            tabs.push(SqlResultTab {
                sql: "select 1".to_string(),
                result,
                execution_time: "0ms".to_string(),
                rows_count: "1 row".to_string(),
                data_grid: None,
                content: None,
                source: SqlExecutionResultSource {
                    request_id: 0,
                    document_revision: 0,
                    source_range: None,
                    sql_fingerprint: sql_fingerprint("select 1"),
                    statement_index: Some(0),
                },
            });
        });
        results.begin_run_pending(cx);
        assert!(results.is_executing(cx));

        results.release_results(cx);

        assert!(results.result_tabs.read(cx).is_empty());
        assert!(!results.has_results(cx));
        assert!(!results.is_executing(cx));
        assert!(!results.is_visible(cx));
    });
}
