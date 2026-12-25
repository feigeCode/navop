use std::collections::HashSet;

use db::{GlobalDbState, TableObjectType};
use gpui::{AsyncApp, Context, Entity};
use one_core::gpui_tokio::Tokio;
use rust_i18n::t;

use super::{
    TableSelectionListState, TargetConnectionControls, TargetStringControls,
    effective_database_schema, policy_for_connection,
    refresh_table_selection_list_app_preserving_empty, selected_string,
};
use crate::compare::window_ui::{register_connection_for_compare, selected_connection_id};

pub(crate) struct TableLoadControls {
    pub connection: TargetConnectionControls,
    pub database: TargetStringControls,
    pub schema: TargetStringControls,
    pub list_state: TableSelectionListState,
    pub selected_tables: Entity<HashSet<String>>,
}

pub(crate) fn load_table_selection<T: 'static>(
    controls: TableLoadControls,
    status: Entity<String>,
    cx: &mut Context<T>,
) {
    let TableLoadControls {
        connection,
        database,
        schema,
        list_state,
        selected_tables,
    } = controls;
    let connection_id = selected_connection_id(&connection.select, &connection.fallback, cx);
    let database_name = selected_string(&database.select, &database.fallback, cx);
    let schema_name = selected_string(&schema.select, &schema.fallback, cx);
    let expected_connection = connection_id.clone();
    let expected_database = database_name.clone();
    let expected_schema = schema_name.clone();
    let connection_for_check = connection.clone();
    let database_for_check = database.clone();
    let schema_for_check = schema.clone();
    let (database_name, schema_name) = effective_database_schema(
        database_name,
        schema_name,
        policy_for_connection(&connection, cx),
    );
    if connection_id.trim().is_empty() || database_name.trim().is_empty() {
        set_table_status(
            &status,
            t!("DbObjectSelector.select_connection_database").to_string(),
            cx,
        );
        return;
    }
    register_connection_for_compare(&connection_id, cx);
    set_table_status(
        &status,
        t!("DbObjectSelector.loading_tables").to_string(),
        cx,
    );
    let db_state = cx.global::<GlobalDbState>().clone();
    let schema = (!schema_name.trim().is_empty()).then_some(schema_name);
    cx.spawn(async move |_, cx: &mut AsyncApp| {
        let result = Tokio::spawn_result(cx, async move {
            db_state
                .list_tables_direct(&connection_id, &database_name, schema)
                .await
                .map(|tables| {
                    tables
                        .into_iter()
                        .filter(|table| table.object_type == TableObjectType::Table)
                        .map(|table| table.name)
                        .collect::<Vec<_>>()
                })
        })
        .await;
        let is_current = cx.update(|cx| {
            selected_connection_id(
                &connection_for_check.select,
                &connection_for_check.fallback,
                cx,
            ) == expected_connection
                && selected_string(&database_for_check.select, &database_for_check.fallback, cx)
                    == expected_database
                && selected_string(&schema_for_check.select, &schema_for_check.fallback, cx)
                    == expected_schema
        });
        if !is_current {
            return;
        }
        let _ = cx.update(|cx| match result {
            Ok(tables) => {
                let count = tables.len();
                refresh_table_selection_list_app_preserving_empty(
                    &list_state,
                    &selected_tables,
                    tables,
                    cx,
                );
                set_table_status_app(
                    &status,
                    t!("DbObjectSelector.loaded_count", count = count).to_string(),
                    cx,
                );
            }
            Err(error) => set_table_status_app(
                &status,
                t!("DbObjectSelector.load_failed", error = error.to_string()).to_string(),
                cx,
            ),
        });
    })
    .detach();
}

fn set_table_status<T>(status: &Entity<String>, message: String, cx: &mut Context<T>) {
    status.update(cx, |status, cx| {
        *status = message;
        cx.notify();
    });
}

fn set_table_status_app(status: &Entity<String>, message: String, cx: &mut gpui::App) {
    status.update(cx, |status, cx| {
        *status = message;
        cx.notify();
    });
}
