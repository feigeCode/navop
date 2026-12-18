use super::*;
use one_core::settings::AppSettings;
use one_ui::edit_table::Column;

#[gpui::test]
fn nsh_database_editor_targets_bind_owner_and_original_selection(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(AppSettings::default());
    });
    let (editor, visual) = cx.add_window_view(SqlEditor::new);
    let handle = visual.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.set_value("select x;".into(), window, cx)
        });
        let target = EditorTarget {
            editor: editor.downgrade(),
            window: window.window_handle(),
            database_type: DatabaseType::SQLite,
            selection: 7..8,
            cursor: 7,
            revision: editor.read(cx).document_revision(cx),
            scope: Arc::default(),
            generation: 0,
        };
        cx.default_global::<Targets>()
            .insert("format".into(), Target::Editor(target))
    });
    cx.update(|cx| {
        assert!(invoke("another", &handle, Operation::Text, cx).is_err());
        assert_eq!(
            invoke("format", &handle, Operation::Selection, cx).unwrap(),
            "x"
        );
        invoke("format", &handle, Operation::Replace("名称".into()), cx).unwrap();
        assert_eq!(editor.read(cx).get_text(cx), "select 名称;");
        assert!(invoke("format", &handle, Operation::Replace("stale".into()), cx).is_err());
    });
}

#[gpui::test]
fn nsh_database_grid_pages_expire_when_data_is_reloaded(cx: &mut gpui::TestAppContext) {
    use crate::table_data::data_grid::DataGridConfig;
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(AppSettings::default());
    });
    let (grid, _) = cx.add_window_view(|window, cx| {
        let config = DataGridConfig::new("main", "orders", "42", DatabaseType::SQLite)
            .usage(DataGridUsage::SqlResult);
        DataGrid::new(config, None, window, cx)
    });
    cx.update(|cx| {
        let load = |cx: &mut App| {
            grid.update(cx, |grid, cx| {
                grid.update_data(
                    vec![Column::new("name", "name")],
                    vec![vec![None], vec![Some("second".into())]],
                    vec![],
                    cx,
                );
            })
        };
        load(cx);
        let target = Target::Results(
            grid.downgrade(),
            grid.read(cx).current_data_generation(),
            None,
        );
        let handle = cx
            .default_global::<Targets>()
            .insert("chart".into(), target);
        let op = || Operation::Rows {
            offset: 1,
            limit: 1,
            selected: false,
        };
        let page = invoke("chart", &handle, op(), cx).unwrap();
        assert_eq!(page["rows"], json!([["second"]]));
        assert_eq!(page["totalCount"], 2);
        load(cx);
        assert!(invoke("chart", &handle, op(), cx).is_err());
    });
}
