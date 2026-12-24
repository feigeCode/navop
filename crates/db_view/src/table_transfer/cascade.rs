use db::transfer::{TableTransferSpec, TransferContent, TransferEndpoint, TransferRequest};
use gpui::Context;
use rust_i18n::t;

use super::TableTransferWindow;
use crate::compare::window_ui::selected_connection_id;
use crate::db_object_selector::{
    TableLoadControls, clear_string_select, clear_table_selection_list, effective_database_schema,
    load_databases_then, load_schemas_then, load_table_selection, ordered_checked_table_names,
    policy_for_connection, selected_string,
};

impl TableTransferWindow {
    pub(super) fn load_source_initial(&mut self, cx: &mut Context<Self>) {
        if selected_connection_id(
            &self.source_connection_select,
            &self.source_connection_id,
            cx,
        )
        .trim()
        .is_empty()
        {
            return;
        }
        if selected_string(&self.source_database_select, &self.source_database, cx)
            .trim()
            .is_empty()
        {
            self.load_source_databases(cx);
        } else if policy_for_connection(&self.source_connection_controls(), cx).show_schema {
            self.load_source_schemas(cx);
        } else {
            self.load_source_tables(cx);
        }
    }

    pub(super) fn load_target_initial(&mut self, cx: &mut Context<Self>) {
        if selected_connection_id(
            &self.target_connection_select,
            &self.target_connection_id,
            cx,
        )
        .trim()
        .is_empty()
        {
            return;
        }
        if selected_string(&self.target_database_select, &self.target_database, cx)
            .trim()
            .is_empty()
        {
            self.load_target_databases(cx);
        } else if policy_for_connection(&self.target_connection_controls(), cx).show_schema {
            self.load_target_schemas(cx);
        }
    }

    pub(super) fn load_source_databases(&mut self, cx: &mut Context<Self>) {
        self.invalidate_preview(cx);
        clear_string_select(&self.source_schema_select, cx);
        clear_table_selection_list(&self.source_table_list, &self.selected_source_tables, cx);
        load_databases_then(
            self.source_connection_controls(),
            self.source_database_controls(),
            self.status.clone(),
            cx,
            |this, cx| this.load_source_after_database(cx),
        );
    }

    pub(super) fn load_source_after_database(&mut self, cx: &mut Context<Self>) {
        self.invalidate_preview(cx);
        if policy_for_connection(&self.source_connection_controls(), cx).show_schema {
            self.load_source_schemas(cx);
        } else {
            self.load_source_tables(cx);
        }
    }

    fn load_source_schemas(&mut self, cx: &mut Context<Self>) {
        clear_table_selection_list(&self.source_table_list, &self.selected_source_tables, cx);
        load_schemas_then(
            self.source_connection_controls(),
            self.source_database_controls(),
            self.source_schema_controls(),
            self.status.clone(),
            cx,
            |this, cx| this.load_source_tables(cx),
        );
    }

    pub(super) fn load_source_tables(&mut self, cx: &mut Context<Self>) {
        self.invalidate_preview(cx);
        load_table_selection(
            TableLoadControls {
                connection: self.source_connection_controls(),
                database: self.source_database_controls(),
                schema: self.source_schema_controls(),
                list_state: self.source_table_list.clone(),
                selected_tables: self.selected_source_tables.clone(),
            },
            self.status.clone(),
            cx,
        );
    }

    pub(super) fn load_target_databases(&mut self, cx: &mut Context<Self>) {
        self.invalidate_preview(cx);
        clear_string_select(&self.target_schema_select, cx);
        load_databases_then(
            self.target_connection_controls(),
            self.target_database_controls(),
            self.status.clone(),
            cx,
            |this, cx| this.load_target_after_database(cx),
        );
    }

    pub(super) fn load_target_after_database(&mut self, cx: &mut Context<Self>) {
        self.invalidate_preview(cx);
        if policy_for_connection(&self.target_connection_controls(), cx).show_schema {
            self.load_target_schemas(cx);
        }
    }

    fn load_target_schemas(&mut self, cx: &mut Context<Self>) {
        load_schemas_then(
            self.target_connection_controls(),
            self.target_database_controls(),
            self.target_schema_controls(),
            self.status.clone(),
            cx,
            |_, _| {},
        );
    }

    pub(super) fn build_request(&self, cx: &Context<Self>) -> Result<TransferRequest, String> {
        let source = self.endpoint(true, cx)?;
        let target = self.endpoint(false, cx)?;
        let tables =
            ordered_checked_table_names(&self.source_table_list, &self.selected_source_tables, cx);
        if tables.is_empty() {
            return Err(t!("TableTransfer.select_tables").to_string());
        }
        let content = if *self.include_structure.read(cx) {
            TransferContent::StructureAndData
        } else {
            TransferContent::DataOnly
        };
        Ok(TransferRequest::new(
            source,
            target,
            tables.into_iter().map(TableTransferSpec::same).collect(),
        )
        .content(content))
    }

    fn endpoint(&self, source: bool, cx: &Context<Self>) -> Result<TransferEndpoint, String> {
        let connection = if source {
            self.source_connection_controls()
        } else {
            self.target_connection_controls()
        };
        let database_controls = if source {
            self.source_database_controls()
        } else {
            self.target_database_controls()
        };
        let schema_controls = if source {
            self.source_schema_controls()
        } else {
            self.target_schema_controls()
        };
        let connection_id = selected_connection_id(&connection.select, &connection.fallback, cx);
        let database = selected_string(&database_controls.select, &database_controls.fallback, cx);
        let schema = selected_string(&schema_controls.select, &schema_controls.fallback, cx);
        let (database, schema) =
            effective_database_schema(database, schema, policy_for_connection(&connection, cx));
        if connection_id.trim().is_empty() || database.trim().is_empty() {
            return Err(t!("TableTransfer.select_endpoints").to_string());
        }
        Ok(TransferEndpoint::new(
            connection_id,
            database,
            (!schema.trim().is_empty()).then_some(schema),
        ))
    }
}
