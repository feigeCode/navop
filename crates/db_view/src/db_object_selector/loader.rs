use db::GlobalDbState;
use gpui::{AppContext, AsyncApp, Context, Entity};
use gpui_component::{IndexPath, select::SearchableVec};
use one_core::gpui_tokio::Tokio;
use rust_i18n::t;

use crate::compare::window_ui::register_connection_for_compare;
use crate::db_object_selector::state::{
    StringSelect, TargetConnectionControls, TargetStringControls, policy_for_connection,
    selected_connection_value, selected_string,
};

pub(crate) fn load_databases_then<T: 'static>(
    connection: TargetConnectionControls,
    database: TargetStringControls,
    status: Entity<String>,
    cx: &mut Context<T>,
    after_load: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    let connection_id = selected_connection(&connection, cx);
    let policy = policy_for_connection(&connection, cx);
    let preferred = selected_string(&database.select, &database.fallback, cx);
    clear_string_select(&database.select, cx);
    if connection_id.trim().is_empty() {
        return set_status(
            &status,
            t!("DbObjectSelector.select_connection").to_string(),
            cx,
        );
    }
    let loading_key = if policy.schema_as_database {
        "DbObjectSelector.loading_schemas"
    } else {
        "DbObjectSelector.loading_databases"
    };
    prepare_load(&connection_id, &status, loading_key, cx);
    let db_state = cx.global::<GlobalDbState>().clone();
    let expected_connection = connection_id.clone();
    let connection_for_check = connection.clone();
    let view = cx.entity().clone();
    let mut after_load = Some(after_load);
    cx.spawn(async move |_, cx: &mut AsyncApp| {
        let result = Tokio::spawn_result(cx, async move {
            if policy.schema_as_database {
                db_state
                    .list_schemas_direct(connection_id, String::new())
                    .await
            } else {
                db_state.list_databases_direct(connection_id).await
            }
        })
        .await;
        let is_current = cx.update(|cx| {
            selected_connection_value(&connection_for_check, cx) == expected_connection
        });
        if !is_current {
            return;
        }
        let loaded = result.is_ok();
        update_string_select_async(result, database.select, preferred, status, cx);
        if loaded {
            let _ = view.update(cx, move |this, cx| {
                if let Some(after_load) = after_load.take() {
                    after_load(this, cx);
                }
            });
        }
    })
    .detach();
}

pub(crate) fn load_schemas_then<T: 'static>(
    connection: TargetConnectionControls,
    database: TargetStringControls,
    schema: TargetStringControls,
    status: Entity<String>,
    cx: &mut Context<T>,
    after_load: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    let connection_id = selected_connection(&connection, cx);
    let policy = policy_for_connection(&connection, cx);
    let database_name = selected_database_name_for_schema_load(&database, cx);
    let preferred = selected_string(&schema.select, &schema.fallback, cx);
    clear_string_select(&schema.select, cx);
    if !policy.show_schema {
        return;
    }
    if connection_id.trim().is_empty() || database_name.trim().is_empty() {
        return set_status(
            &status,
            t!("DbObjectSelector.select_connection_database").to_string(),
            cx,
        );
    }
    prepare_load(
        &connection_id,
        &status,
        "DbObjectSelector.loading_schemas",
        cx,
    );
    let db_state = cx.global::<GlobalDbState>().clone();
    let expected_connection = connection_id.clone();
    let expected_database = database_name.clone();
    let connection_for_check = connection.clone();
    let database_for_check = database.clone();
    let view = cx.entity().clone();
    let mut after_load = Some(after_load);
    cx.spawn(async move |_, cx: &mut AsyncApp| {
        let result = Tokio::spawn_result(cx, async move {
            db_state
                .list_schemas_direct(connection_id, database_name)
                .await
        })
        .await;
        let is_current = cx.update(|cx| {
            selected_connection_value(&connection_for_check, cx) == expected_connection
                && selected_database_name_for_schema_load(&database_for_check, cx)
                    == expected_database
        });
        if !is_current {
            return;
        }
        let loaded = result.is_ok();
        update_string_select_async(result, schema.select, preferred, status, cx);
        if loaded {
            let _ = view.update(cx, move |this, cx| {
                if let Some(after_load) = after_load.take() {
                    after_load(this, cx);
                }
            });
        }
    })
    .detach();
}

pub(crate) fn clear_string_select<T: 'static>(select: &StringSelect, cx: &mut Context<T>) {
    let Some(window_id) = cx.active_window() else {
        return;
    };
    let select = select.clone();
    let _ = cx.update_window(window_id, |_, window, cx| {
        select.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(Vec::new()), window, cx);
            state.set_selected_index(None, window, cx);
        });
    });
}

fn prepare_load<T>(
    connection_id: &str,
    status: &Entity<String>,
    message_key: &str,
    cx: &mut Context<T>,
) {
    register_connection_for_compare(connection_id, cx);
    set_status(status, t!(message_key).to_string(), cx);
}

fn selected_connection<T>(controls: &TargetConnectionControls, cx: &Context<T>) -> String {
    selected_connection_value(controls, cx)
}

fn selected_database_name_for_schema_load(
    database: &TargetStringControls,
    cx: &gpui::App,
) -> String {
    selected_string(&database.select, &database.fallback, cx)
}

fn update_string_select_async(
    result: anyhow::Result<Vec<String>>,
    select: StringSelect,
    preferred: String,
    status: Entity<String>,
    cx: &mut AsyncApp,
) {
    let message = match result {
        Ok(items) => update_select_items(select, items, preferred, cx),
        Err(error) => t!("DbObjectSelector.load_failed", error = error.to_string()).to_string(),
    };
    let _ = cx.update(|cx| {
        status.update(cx, |status, cx| {
            *status = message;
            cx.notify();
        });
    });
}

fn update_select_items(
    select: StringSelect,
    items: Vec<String>,
    preferred: String,
    cx: &mut AsyncApp,
) -> String {
    let count = items.len();
    let selected = preferred_index(&items, &preferred);
    let _ = cx.update(|cx| {
        if let Some(window_id) = cx.active_window() {
            let _ = cx.update_window(window_id, |_, window, cx| {
                select.update(cx, |state, cx| {
                    state.set_items(SearchableVec::new(items), window, cx);
                    state.set_selected_index(selected, window, cx);
                });
            });
        }
    });
    t!("DbObjectSelector.loaded_count", count = count).to_string()
}

fn preferred_index(items: &[String], preferred: &str) -> Option<IndexPath> {
    items
        .iter()
        .position(|item| item == preferred)
        .or((!items.is_empty()).then_some(0))
        .map(IndexPath::new)
}

fn set_status<T>(status: &Entity<String>, message: String, cx: &mut Context<T>) {
    status.update(cx, |status, cx| {
        *status = message;
        cx.notify();
    });
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, Context, IntoElement, Render, TestAppContext, Window, div};
    use gpui_component::input::InputState;

    use crate::db_object_selector::state::{
        StringSelect, TargetStringControls, string_select_state,
    };

    struct LoaderTestRoot {
        database: TargetStringControls,
    }

    impl Render for LoaderTestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn schema_load_database_name_uses_fallback_when_select_is_cleared(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let fallback =
                cx.new(|cx| InputState::new(window, cx).default_value("app_db".to_string()));
            let select: StringSelect = string_select_state("app_db".to_string(), window, cx);
            LoaderTestRoot {
                database: TargetStringControls { select, fallback },
            }
        });

        root.update_in(cx, |root, _, cx| {
            super::clear_string_select(&root.database.select, cx);
        });

        let database_name = root.read_with(cx, |root, cx| {
            super::selected_database_name_for_schema_load(&root.database, cx)
        });
        assert_eq!("app_db", database_name);
    }
}
