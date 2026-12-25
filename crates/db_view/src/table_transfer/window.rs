use std::collections::HashSet;

use db::transfer::{TransferPlan, TransferProgressSender};
use db::{DbNode, DbNodeType, GlobalDbState};
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, IntoElement, Render, Subscription,
    Task, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::select::{SearchableVec, SelectEvent, SelectState};
use rust_i18n::t;
use tokio_util::sync::CancellationToken;

use super::model::TransferUiModel;
use crate::compare::window_ui::{ConnectionSelectItem, connection_select_state};
use crate::db_object_selector::{
    DbObjectSelectorPolicy, StringSelect, TableSelectionListState, table_selection_list_state,
};

pub struct TableTransferWindow {
    pub(super) source_connection_id: Entity<InputState>,
    pub(super) source_connection_select: Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
    pub(super) source_database: Entity<InputState>,
    pub(super) source_database_select: StringSelect,
    pub(super) source_schema: Entity<InputState>,
    pub(super) source_schema_select: StringSelect,
    pub(super) selected_source_tables: Entity<HashSet<String>>,
    pub(super) source_table_list: TableSelectionListState,
    pub(super) target_connection_id: Entity<InputState>,
    pub(super) target_connection_select: Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
    pub(super) target_database: Entity<InputState>,
    pub(super) target_database_select: StringSelect,
    pub(super) target_schema: Entity<InputState>,
    pub(super) target_schema_select: StringSelect,
    pub(super) include_structure: Entity<bool>,
    pub(super) model: Entity<TransferUiModel>,
    pub(super) plan: Entity<Option<TransferPlan>>,
    pub(super) status: Entity<String>,
    pub(super) generation: u64,
    pub(super) cancellation: Option<CancellationToken>,
    pub(super) task: Option<Task<()>>,
    pub(super) progress_sender: Option<TransferProgressSender>,
    focus_handle: FocusHandle,
    subscriptions: Vec<Subscription>,
}

impl TableTransferWindow {
    pub fn new(source_node: DbNode, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let defaults = EndpointDefaults::new(&source_node, cx);
        let selected = initial_selected_tables(&source_node);
        let source = endpoint_inputs(&source_node.connection_id, &defaults, window, cx);
        let target = endpoint_inputs(&source_node.connection_id, &defaults, window, cx);
        let view = cx.new(|cx| {
            let selected_source_tables = cx.new(|_| selected);
            let source_table_list =
                table_selection_list_state(selected_source_tables.clone(), window, cx);
            let mut this = Self {
                source_connection_id: source.0,
                source_connection_select: source.1,
                source_database: source.2,
                source_database_select: source.3,
                source_schema: source.4,
                source_schema_select: source.5,
                selected_source_tables,
                source_table_list,
                target_connection_id: target.0,
                target_connection_select: target.1,
                target_database: target.2,
                target_database_select: target.3,
                target_schema: target.4,
                target_schema_select: target.5,
                include_structure: cx.new(|_| true),
                model: cx.new(|_| TransferUiModel::new()),
                plan: cx.new(|_| None),
                status: cx.new(|_| t!("TableTransfer.ready").to_string()),
                generation: 0,
                cancellation: None,
                task: None,
                progress_sender: None,
                focus_handle: cx.focus_handle(),
                subscriptions: Vec::new(),
            };
            this.subscribe_controls(window, cx);
            cx.on_release(|this: &mut Self, _cx| this.cancel_on_release())
                .detach();
            this
        });
        spawn_initial_load(view.clone(), cx);
        view
    }

    pub fn popup_title_for(source_node: &DbNode) -> String {
        t!("TableTransfer.title", name = source_node.name.clone()).to_string()
    }

    pub(super) fn set_status(&mut self, message: String, cx: &mut Context<Self>) {
        self.status.update(cx, |status, cx| {
            *status = message;
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn invalidate_preview(&mut self, cx: &mut Context<Self>) {
        if self.model.read(cx).is_busy() {
            if self.model.read(cx).state() != super::model::TransferUiState::Validating {
                return;
            }
            if let Some(cancellation) = self.cancellation.take() {
                cancellation.cancel();
            }
            self.generation = self.generation.wrapping_add(1);
            self.task = None;
        }
        self.model.update(cx, |model, cx| {
            model.reset_to_configuring();
            cx.notify();
        });
        self.plan.update(cx, |plan, cx| {
            *plan = None;
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn cancel_on_release(&mut self) {
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
        self.task = None;
        self.progress_sender = None;
    }

    fn subscribe_controls(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.subscriptions.push(cx.subscribe(
            &self.source_connection_select,
            |this, _, _: &SelectEvent<SearchableVec<ConnectionSelectItem>>, cx| {
                this.load_source_databases(cx);
            },
        ));
        self.subscriptions.push(cx.subscribe(
            &self.source_database_select,
            |this, _, _: &SelectEvent<SearchableVec<String>>, cx| {
                this.load_source_after_database(cx);
            },
        ));
        self.subscriptions.push(cx.subscribe(
            &self.source_schema_select,
            |this, _, _: &SelectEvent<SearchableVec<String>>, cx| {
                this.load_source_tables(cx);
            },
        ));
        self.subscriptions.push(cx.subscribe(
            &self.target_connection_select,
            |this, _, _: &SelectEvent<SearchableVec<ConnectionSelectItem>>, cx| {
                this.load_target_databases(cx);
            },
        ));
        self.subscriptions.push(cx.subscribe(
            &self.target_database_select,
            |this, _, _: &SelectEvent<SearchableVec<String>>, cx| {
                this.load_target_after_database(cx);
            },
        ));
        self.subscriptions.push(cx.subscribe(
            &self.target_schema_select,
            |this, _, _: &SelectEvent<SearchableVec<String>>, cx| {
                this.invalidate_preview(cx);
            },
        ));
        self.subscribe_input_changes(cx);
        self.subscriptions
            .push(cx.observe(&self.selected_source_tables, |this, _, cx| {
                this.invalidate_preview(cx)
            }));
    }

    fn subscribe_input_changes(&mut self, cx: &mut Context<Self>) {
        for input in [
            self.source_connection_id.clone(),
            self.source_database.clone(),
            self.source_schema.clone(),
            self.target_connection_id.clone(),
            self.target_database.clone(),
            self.target_schema.clone(),
        ] {
            self.subscriptions
                .push(cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.invalidate_preview(cx);
                    }
                }));
        }
    }
}

impl Focusable for TableTransferWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TableTransferWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_transfer(window, cx)
    }
}

type EndpointInputs = (
    Entity<InputState>,
    Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
    Entity<InputState>,
    StringSelect,
    Entity<InputState>,
    StringSelect,
);

fn endpoint_inputs(
    connection_id: &str,
    defaults: &EndpointDefaults,
    window: &mut Window,
    cx: &mut App,
) -> EndpointInputs {
    (
        input(window, cx, connection_id.to_string()),
        connection_select_state(connection_id, window, cx),
        input(window, cx, defaults.database.clone()),
        crate::db_object_selector::string_select_state(defaults.database.clone(), window, cx),
        input(window, cx, defaults.schema.clone()),
        crate::db_object_selector::string_select_state(defaults.schema.clone(), window, cx),
    )
}

fn spawn_initial_load(view: Entity<TableTransferWindow>, cx: &mut App) {
    cx.defer(move |cx| {
        view.update(cx, |this, cx| {
            this.load_source_initial(cx);
            this.load_target_initial(cx);
        });
    });
}

struct EndpointDefaults {
    database: String,
    schema: String,
}

impl EndpointDefaults {
    fn new(node: &DbNode, cx: &App) -> Self {
        let policy = policy_for_node(node, cx);
        let database = node.get_database_name().unwrap_or_default();
        let schema = node.get_schema_name().unwrap_or_default();
        Self {
            database: if policy.schema_as_database {
                schema.clone()
            } else {
                database
            },
            schema: if policy.show_schema {
                schema
            } else {
                String::new()
            },
        }
    }
}

fn policy_for_node(node: &DbNode, cx: &App) -> DbObjectSelectorPolicy {
    let state = cx.global::<GlobalDbState>();
    state
        .get_config(&node.connection_id)
        .and_then(|config| state.get_plugin(&config.database_type).ok())
        .map(|plugin| DbObjectSelectorPolicy::from_capabilities(&plugin.capabilities()))
        .unwrap_or_else(DbObjectSelectorPolicy::generic)
}

fn input(window: &mut Window, cx: &mut App, value: String) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).default_value(value))
}

fn initial_selected_tables(node: &DbNode) -> HashSet<String> {
    if node.node_type != DbNodeType::Table {
        return HashSet::new();
    }
    node.get_table_name().into_iter().collect()
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod tests;
