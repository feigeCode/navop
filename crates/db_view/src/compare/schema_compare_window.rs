use std::collections::HashSet;
use std::sync::Arc;

use crate::db_object_selector::DbSelectorKind;
use db::{DbNode, DbNodeType, GlobalDbState};
use gpui::{
    App, AppContext, AsyncApp, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{SearchableVec, SelectEvent, SelectState},
    switch::Switch,
    v_flex,
};
use one_assets::IconName;
use rust_i18n::t;
use tokio::sync::mpsc;

use crate::compare::compare_result_feedback::{
    CompareIssueListState, clear_compare_issue_list, compare_issue_list_state,
    refresh_compare_issue_list, schema_compare_failure_issues,
};
use crate::compare::schema_compare_target::{
    SchemaDiffListState, clear_schema_diff_list, refresh_schema_diff_list, schema_diff_list_state,
};
use crate::compare::sync_statement_picker::{
    SyncExecutionSnapshot, SyncStatementListState, clear_sync_statement_list,
    default_selected_statement_ids, refresh_sync_statement_list, selected_sync_execution_snapshot,
    selected_sync_sql_text_for_ids, sync_statement_list_state,
};
use crate::compare::table_picker::{
    TableSelectionListState, table_selection_list_state, table_selection_list_tables,
    table_selection_panel,
};
use crate::compare::target_picker::{
    StringSelect, selected_string, set_connection_select, set_string_select, string_select_state,
};
use crate::compare::window_params::{
    SchemaCompareSelection, SchemaCompareSettings, schema_compare_params,
};
use crate::compare::window_ui::{
    CompareStep, ConnectionSelectItem, SyncSqlExecutionLogEntry, SyncSqlRecompare,
    clear_sync_sql_execution_log, close_button, connection_select_state,
    ignore_identifier_case_option, register_connection_for_compare, reset_sync_sql_execution_log,
    section_title, selected_connection_id, sql_editor_panel, start_sync_sql_execution,
    sync_review_failure_status, sync_sql_editor_state, sync_sql_execution_continue_on_error_row,
    sync_sql_execution_log_panel, sync_sql_execution_start_log_entries,
};
use crate::compare::{
    CompareProgress, CompareSyncExecutionOptions, CompareTargetScope, SchemaCompareParams,
    execute_schema_compare, generate_schema_sync_plan_for_target_with_source_namespace,
};
use crate::db_object_selector::{
    DbObjectSelectorPolicy, db_object_selector_panel, effective_database_schema,
    policy_for_connection,
};
use db::compare::{SchemaCompareResult, SyncPlan};
use tokio_util::sync::CancellationToken;

/// 结构比较弹出窗口
pub struct SchemaCompareWindow {
    pub(super) source_connection_id: Entity<InputState>,
    pub(super) source_connection_select: Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
    pub(super) source_database: Entity<InputState>,
    pub(super) source_database_select: StringSelect,
    pub(super) source_schema: Entity<InputState>,
    pub(super) source_schema_select: StringSelect,
    pub(super) source_table: Entity<InputState>,
    pub(super) selected_source_tables: Entity<HashSet<String>>,
    pub(super) source_table_list: TableSelectionListState,
    pub(super) target_connection_id: Entity<InputState>,
    pub(super) target_connection_select: Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
    pub(super) target_database: Entity<InputState>,
    pub(super) target_database_select: StringSelect,
    pub(super) target_schema: Entity<InputState>,
    pub(super) target_schema_select: StringSelect,
    pub(super) ignore_identifier_case: Entity<bool>,
    compare_views: Entity<bool>,
    compare_routines: Entity<bool>,
    compare_triggers: Entity<bool>,
    compare_indexes: Entity<bool>,
    compare_foreign_keys: Entity<bool>,
    ignore_comments: Entity<bool>,
    ignore_auto_increment: Entity<bool>,
    ignore_charset_collation: Entity<bool>,
    ignore_table_options: Entity<bool>,
    compare_column_order: Entity<bool>,
    type_mapping_overrides: Entity<db::compare::TypeMappingOverrides>,
    type_mapping_panel_expanded: Entity<bool>,
    new_override_source_type: Entity<InputState>,
    new_override_target_type: Entity<InputState>,
    editing_override_index: Option<usize>,
    pub(super) result: Entity<Option<SchemaCompareResult>>,
    pub(super) schema_diff_list: SchemaDiffListState,
    pub(super) sync_plan: Entity<Option<SyncPlan>>,
    pub(super) selected_statement_ids: Entity<HashSet<String>>,
    pub(super) sync_statement_list: SyncStatementListState,
    pub(super) failure_details_list: CompareIssueListState,
    pub(super) failure_details_expanded: Entity<bool>,
    pub(super) sync_warnings_expanded: Entity<bool>,
    pub(super) sync_sql_editor: Entity<gpui_component::input::EditorState>,
    sync_sql_dirty: bool,
    pub(super) execution_log: Entity<Vec<SyncSqlExecutionLogEntry>>,
    pub(super) execution_log_scroll: ScrollHandle,
    continue_on_error: Entity<bool>,
    pub(super) progress: Entity<Option<CompareProgress>>,
    compare_target: Entity<Option<CompareTargetScope>>,
    pub(super) status: Entity<String>,
    current_step: CompareStep,
    is_running: Entity<bool>,
    is_executing: Entity<bool>,
    compare_task: Option<Task<()>>,
    compare_generation: u64,
    sync_review_pending: bool,
    /// 当前比较轮次的取消令牌；取消时先置位，再丢弃任务句柄。
    compare_cancellation: Option<CancellationToken>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SchemaCompareWindow {
    pub fn new(source_node: DbNode, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let default_database = source_node.get_database_name().unwrap_or_default();
        let default_schema = source_node.get_schema_name().unwrap_or_default();
        let default_policy = db_object_policy_for_source(&source_node, cx);
        let default_database = if default_policy.schema_as_database {
            default_schema.clone()
        } else {
            default_database
        };
        let default_schema = if default_policy.show_schema {
            default_schema
        } else {
            String::new()
        };
        let default_selected_tables = Self::initial_selected_tables_for_node(&source_node);
        let default_table = default_selected_tables
            .iter()
            .next()
            .cloned()
            .unwrap_or_default();

        let source_connection_id = cx
            .new(|cx| InputState::new(window, cx).default_value(source_node.connection_id.clone()));
        let source_connection_select =
            connection_select_state(&source_node.connection_id, window, cx);
        let source_database =
            cx.new(|cx| InputState::new(window, cx).default_value(default_database.clone()));
        let source_database_select = string_select_state(default_database.clone(), window, cx);
        let source_schema =
            cx.new(|cx| InputState::new(window, cx).default_value(default_schema.clone()));
        let source_schema_select = string_select_state(default_schema.clone(), window, cx);
        let source_table =
            cx.new(|cx| InputState::new(window, cx).default_value(default_table.clone()));
        let target_connection_id = cx
            .new(|cx| InputState::new(window, cx).default_value(source_node.connection_id.clone()));
        let target_connection_select =
            connection_select_state(&source_node.connection_id, window, cx);
        let target_database =
            cx.new(|cx| InputState::new(window, cx).default_value(default_database.clone()));
        let target_database_select = string_select_state(default_database.clone(), window, cx);
        let target_schema =
            cx.new(|cx| InputState::new(window, cx).default_value(default_schema.clone()));
        let target_schema_select = string_select_state(default_schema.clone(), window, cx);
        let ignore_identifier_case = cx.new(|_| true);
        let compare_views = cx.new(|_| false);
        let compare_routines = cx.new(|_| false);
        let compare_triggers = cx.new(|_| false);
        let compare_indexes = cx.new(|_| true);
        let compare_foreign_keys = cx.new(|_| true);
        let ignore_comments = cx.new(|_| false);
        let ignore_auto_increment = cx.new(|_| false);
        let ignore_charset_collation = cx.new(|_| false);
        let ignore_table_options = cx.new(|_| false);
        let compare_column_order = cx.new(|_| false);
        let type_mapping_overrides = cx.new(|_| db::compare::TypeMappingOverrides::default());
        let type_mapping_panel_expanded = cx.new(|_| false);
        let new_override_source_type = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Compare.source_type_placeholder").to_string())
        });
        let new_override_target_type = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Compare.target_type_placeholder").to_string())
        });
        let sync_sql_editor = sync_sql_editor_state(window, cx);
        let execution_log_scroll = ScrollHandle::new();

        let view = cx.new(|cx: &mut Context<Self>| {
            let selected_statement_ids = cx.new(|_| HashSet::new());
            let schema_diff_list = schema_diff_list_state(window, cx);
            let sync_statement_list =
                sync_statement_list_state(selected_statement_ids.clone(), window, cx);
            let failure_details_list =
                compare_issue_list_state("schema-compare-failures", window, cx);
            let selected_source_tables = cx.new({
                let default_selected_tables = default_selected_tables.clone();
                move |_| default_selected_tables.clone()
            });
            let source_table_list =
                table_selection_list_state(selected_source_tables.clone(), window, cx);
            let mut window_state = Self {
                source_connection_id,
                source_connection_select,
                source_database,
                source_database_select,
                source_schema,
                source_schema_select,
                source_table,
                selected_source_tables,
                source_table_list,
                target_connection_id,
                target_connection_select,
                target_database,
                target_database_select,
                target_schema,
                target_schema_select,
                ignore_identifier_case,
                compare_views,
                compare_routines,
                compare_triggers,
                compare_indexes,
                compare_foreign_keys,
                ignore_comments,
                ignore_auto_increment,
                ignore_charset_collation,
                ignore_table_options,
                compare_column_order,
                type_mapping_overrides,
                type_mapping_panel_expanded,
                new_override_source_type,
                new_override_target_type,
                editing_override_index: None,
                sync_sql_editor,
                result: cx.new(|_| None),
                schema_diff_list,
                sync_plan: cx.new(|_| None),
                selected_statement_ids,
                sync_statement_list,
                failure_details_list,
                failure_details_expanded: cx.new(|_| true),
                sync_warnings_expanded: cx.new(|_| false),
                execution_log: cx.new(|_| Vec::new()),
                execution_log_scroll,
                sync_sql_dirty: false,
                continue_on_error: cx
                    .new(|_| CompareSyncExecutionOptions::default().continue_on_error),
                progress: cx.new(|_| None),
                compare_target: cx.new(|_| None),
                status: cx.new(|_| t!("Compare.ready").to_string()),
                current_step: CompareStep::Objects,
                is_running: cx.new(|_| false),
                is_executing: cx.new(|_| false),
                compare_task: None,
                compare_generation: 0,
                sync_review_pending: false,
                compare_cancellation: None,
                focus_handle: cx.focus_handle(),
                _subscriptions: Vec::new(),
            };
            // 选中语句变化时(比较完成、勾选、批量选择)刷新 SQL 编辑器内容
            let sub = cx.observe_in(
                &window_state.selected_statement_ids,
                window,
                |this, _, window, cx| {
                    if !this.sync_sql_dirty {
                        this.refresh_sync_editor(window, cx);
                    }
                    this.sync_statement_list.update(cx, |_, cx| cx.notify());
                },
            );
            window_state._subscriptions.push(sub);
            window_state._subscriptions.push(cx.subscribe_in(
                &window_state.sync_sql_editor,
                window,
                |this, _, event: &InputEvent, _window, cx| {
                    if let InputEvent::Change = event {
                        this.sync_sql_dirty = true;
                        cx.notify();
                    }
                },
            ));
            // 源级联:连接 → 数据库 → Schema
            window_state._subscriptions.push(cx.subscribe(
                &window_state.source_connection_select,
                |this, _, _event: &SelectEvent<SearchableVec<ConnectionSelectItem>>, cx| {
                    this.load_source_databases(cx);
                },
            ));
            window_state._subscriptions.push(cx.subscribe(
                &window_state.source_database_select,
                |this, _, _event: &SelectEvent<SearchableVec<String>>, cx| {
                    this.load_source_after_database_change(cx);
                },
            ));
            window_state._subscriptions.push(cx.subscribe(
                &window_state.source_schema_select,
                |this, _, _event: &SelectEvent<SearchableVec<String>>, cx| {
                    this.load_source_after_schema_change(cx);
                },
            ));
            // 目标级联:连接 → 数据库 → Schema
            window_state._subscriptions.push(cx.subscribe(
                &window_state.target_connection_select,
                |this, _, _event: &SelectEvent<SearchableVec<ConnectionSelectItem>>, cx| {
                    this.load_target_databases(cx);
                },
            ));
            window_state._subscriptions.push(cx.subscribe(
                &window_state.target_database_select,
                |this, _, _event: &SelectEvent<SearchableVec<String>>, cx| {
                    this.load_target_after_database_change(cx);
                },
            ));
            window_state._subscriptions.push(cx.subscribe(
                &window_state.target_schema_select,
                |this, _, _event: &SelectEvent<SearchableVec<String>>, cx| {
                    this.load_target_after_schema_change(cx);
                },
            ));
            window_state
        });
        let initial_view = view.clone();
        cx.defer(move |cx| {
            initial_view.update(cx, |this, cx| {
                if !selected_connection_id(
                    &this.source_connection_select,
                    &this.source_connection_id,
                    cx,
                )
                .trim()
                .is_empty()
                {
                    this.load_source_initial_cascade(cx);
                }
                if !selected_connection_id(
                    &this.target_connection_select,
                    &this.target_connection_id,
                    cx,
                )
                .trim()
                .is_empty()
                {
                    this.load_target_initial_cascade(cx);
                }
            });
        });
        view
    }

    pub(crate) fn initial_selected_tables_for_node(source_node: &DbNode) -> HashSet<String> {
        if source_node.node_type != DbNodeType::Table {
            return HashSet::new();
        }
        source_node
            .get_table_name()
            .filter(|table| !table.trim().is_empty())
            .into_iter()
            .collect()
    }

    pub fn popup_title_for(source_node: &DbNode) -> String {
        t!(
            "Compare.schema_compare_title",
            name = source_node.name.clone()
        )
        .to_string()
    }

    fn start_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let review_sync = std::mem::take(&mut self.sync_review_pending);
        let params = match self.build_params(cx) {
            Ok(params) => params,
            Err(message) => {
                if review_sync {
                    self.current_step = CompareStep::SqlPreview;
                }
                self.set_status(
                    sync_review_failure_status(review_sync, message.to_string(), message),
                    cx,
                );
                return;
            }
        };
        self.compare_generation = self.compare_generation.wrapping_add(1);
        let compare_generation = self.compare_generation;
        let compare_target = CompareTargetScope::from_schema_params(&params);
        self.compare_cancellation = Some(params.cancellation.clone());
        if !review_sync {
            clear_sync_sql_execution_log(&self.execution_log, &self.execution_log_scroll, cx);
        }
        self.clear_compare_preview(window, cx);
        register_connection_for_compare(&params.source_connection_id, cx);
        register_connection_for_compare(&params.target_connection_id, cx);
        let source_connection_id = params.source_connection_id.clone();
        let source_database = params.source_database.clone();
        let source_schema = params.source_schema.clone();
        let target_connection_id = params.target_connection_id.clone();
        let target_database = params.target_database.clone();
        let target_schema = params.target_schema.clone();
        let compare_column_order = params.compare_column_order;
        let ignore_auto_increment = *self.ignore_auto_increment.read(cx);
        let type_mapping_overrides = params.type_mapping_overrides.clone();
        let db_state = Arc::new(cx.global::<GlobalDbState>().clone());
        self.is_running.update(cx, |running, cx| {
            *running = true;
            cx.notify();
        });
        self.set_progress(
            Some(CompareProgress::phase(
                t!("Compare.preparing_compare").to_string(),
            )),
            cx,
        );
        self.set_status(
            if review_sync {
                t!("Compare.sync_review_running").to_string()
            } else {
                t!("Compare.comparing_schema").to_string()
            },
            cx,
        );

        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<CompareProgress>();

        // 进度接收循环:随执行器任务结束(发送端关闭)而退出
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Some(progress) = progress_rx.recv().await {
                if this
                    .update(cx, |view, cx| {
                        if view.compare_generation == compare_generation {
                            view.set_progress(Some(progress), cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let task = cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = execute_schema_compare(params, db_state.clone(), progress_tx, cx).await;
            let _ = this.update(cx, |view, cx| {
                if view.compare_generation != compare_generation {
                    return;
                }
                view.is_running.update(cx, |running, cx| {
                    *running = false;
                    cx.notify();
                });
                view.set_progress(None, cx);
                match result {
                    Ok(result) => {
                        match generate_schema_sync_plan_for_target_with_source_namespace(
                            &result,
                            &db_state,
                            &source_connection_id,
                            &target_connection_id,
                            &target_database,
                            target_schema.as_deref(),
                            Some(&source_database),
                            source_schema.as_deref(),
                            compare_column_order,
                            ignore_auto_increment,
                            type_mapping_overrides.clone(),
                        ) {
                            Ok(plan) => {
                                let has_differences = result.total_diff_count() > 0
                                    || result.has_failed_tables()
                                    || plan.unsupported
                                    || !plan.statements.is_empty();
                                let selected_ids = default_selected_statement_ids(&plan);
                                refresh_compare_issue_list(
                                    &view.failure_details_list,
                                    schema_compare_failure_issues(&result.table_failures),
                                    cx,
                                );
                                refresh_schema_diff_list(&view.schema_diff_list, &result, cx);
                                refresh_sync_statement_list(&view.sync_statement_list, &plan, cx);
                                view.result.update(cx, |slot, cx| {
                                    *slot = Some(result);
                                    cx.notify();
                                });
                                view.sync_plan.update(cx, |slot, cx| {
                                    *slot = Some(plan);
                                    cx.notify();
                                });
                                view.selected_statement_ids.update(cx, |slot, cx| {
                                    *slot = selected_ids;
                                    cx.notify();
                                });
                                view.compare_target.update(cx, |slot, cx| {
                                    *slot = Some(compare_target);
                                    cx.notify();
                                });
                                view.current_step = if review_sync && !has_differences {
                                    CompareStep::SqlExecute
                                } else {
                                    CompareStep::SqlPreview
                                };
                                let status = if review_sync && has_differences {
                                    t!("Compare.sync_completed_with_differences").to_string()
                                } else if review_sync {
                                    t!("Compare.sync_review_verified").to_string()
                                } else {
                                    t!("Compare.schema_compare_complete").to_string()
                                };
                                view.set_status(status, cx);
                            }
                            Err(error) => {
                                refresh_compare_issue_list(
                                    &view.failure_details_list,
                                    schema_compare_failure_issues(&result.table_failures),
                                    cx,
                                );
                                refresh_schema_diff_list(&view.schema_diff_list, &result, cx);
                                view.result.update(cx, |slot, cx| {
                                    *slot = Some(result);
                                    cx.notify();
                                });
                                view.sync_plan.update(cx, |slot, cx| {
                                    *slot = None;
                                    cx.notify();
                                });
                                view.compare_target.update(cx, |slot, cx| {
                                    *slot = None;
                                    cx.notify();
                                });
                                view.selected_statement_ids.update(cx, |slot, cx| {
                                    slot.clear();
                                    cx.notify();
                                });
                                clear_sync_statement_list(&view.sync_statement_list, cx);
                                view.current_step = CompareStep::SqlPreview;
                                view.set_status(
                                    sync_review_failure_status(
                                        review_sync,
                                        t!(
                                            "Compare.schema_compare_plan_failed",
                                            error = error.to_string()
                                        )
                                        .to_string(),
                                        &error,
                                    ),
                                    cx,
                                );
                            }
                        }
                    }
                    Err(error) => {
                        if review_sync {
                            view.current_step = CompareStep::SqlPreview;
                        }
                        view.set_status(
                            sync_review_failure_status(
                                review_sync,
                                t!("Compare.compare_failed", error = error.to_string()).to_string(),
                                &error,
                            ),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        });
        self.compare_task = Some(task);
    }

    fn swap_source_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source_selection(cx);
        let target = self.target_selection(cx);

        set_connection_select(
            &self.source_connection_select,
            &self.source_connection_id,
            &target.connection_id,
            window,
            cx,
        );
        set_connection_select(
            &self.target_connection_select,
            &self.target_connection_id,
            &source.connection_id,
            window,
            cx,
        );
        set_string_select(
            &self.source_database_select,
            &self.source_database,
            target.database,
            window,
            cx,
        );
        set_string_select(
            &self.target_database_select,
            &self.target_database,
            source.database,
            window,
            cx,
        );
        set_string_select(
            &self.source_schema_select,
            &self.source_schema,
            target.schema,
            window,
            cx,
        );
        set_string_select(
            &self.target_schema_select,
            &self.target_schema,
            source.schema,
            window,
            cx,
        );

        self.result.update(cx, |slot, cx| {
            *slot = None;
            cx.notify();
        });
        clear_schema_diff_list(&self.schema_diff_list, cx);
        clear_compare_issue_list(&self.failure_details_list, cx);
        self.sync_plan.update(cx, |slot, cx| {
            *slot = None;
            cx.notify();
        });
        self.compare_target.update(cx, |slot, cx| {
            *slot = None;
            cx.notify();
        });
        clear_sync_sql_execution_log(&self.execution_log, &self.execution_log_scroll, cx);
        self.current_step = CompareStep::Objects;
        self.set_status(t!("Compare.swapped_source_target").to_string(), cx);
    }

    fn cancel_compare(&mut self, cx: &mut Context<Self>) {
        // 先置位取消令牌让编排层尽快停下，再使本轮进度/完成回调失效，最后丢弃句柄。
        if let Some(token) = self.compare_cancellation.take() {
            token.cancel();
        }
        self.compare_generation = self.compare_generation.wrapping_add(1);
        self.compare_task = None;
        self.is_running.update(cx, |running, cx| {
            *running = false;
            cx.notify();
        });
        self.set_progress(None, cx);
        self.set_status(t!("Compare.cancelled").to_string(), cx);
        cx.notify();
    }

    /// 根据当前选中的语句刷新 SQL 编辑器内容(可被用户后续手动编辑)
    fn refresh_sync_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        let sql = self.selected_sync_sql(cx);
        self.sync_sql_editor.update(cx, |state, cx| {
            state.set_value(sql, window, cx);
        });
    }

    fn restore_generated_sync_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_sync_editor(window, cx);
        self.sync_sql_dirty = false;
        self.set_status(t!("Compare.sync_sql_restored").to_string(), cx);
        cx.notify();
    }

    fn build_params(&self, cx: &mut Context<Self>) -> Result<SchemaCompareParams, &'static str> {
        schema_compare_params(
            self.source_selection(cx),
            self.target_selection(cx),
            self.schema_compare_settings(cx),
        )
    }

    fn schema_compare_settings(&self, cx: &Context<Self>) -> SchemaCompareSettings {
        SchemaCompareSettings {
            case_sensitive_identifiers: !*self.ignore_identifier_case.read(cx),
            compare_views: *self.compare_views.read(cx),
            compare_routines: *self.compare_routines.read(cx),
            compare_triggers: *self.compare_triggers.read(cx),
            compare_indexes: *self.compare_indexes.read(cx),
            compare_foreign_keys: *self.compare_foreign_keys.read(cx),
            ignore_comments: *self.ignore_comments.read(cx),
            ignore_auto_increment: *self.ignore_auto_increment.read(cx),
            ignore_charset_collation: *self.ignore_charset_collation.read(cx),
            ignore_table_options: *self.ignore_table_options.read(cx),
            compare_column_order: *self.compare_column_order.read(cx),
            type_mapping_overrides: self.type_mapping_overrides.read(cx).clone(),
        }
    }

    fn start_execute_sync_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(status) = self.sync_sql_blocked_status(cx) {
            self.set_status(status, cx);
            return;
        }
        start_sync_sql_execution(
            self.compare_target.read(cx).clone(),
            self.sync_plan.clone(),
            self.sync_execution_snapshot(cx),
            self.sync_execution_options(cx),
            self.status.clone(),
            self.is_executing.clone(),
            self.execution_log.clone(),
            self.execution_log_scroll.clone(),
            window,
            cx,
        );
    }

    fn go_previous_step(&mut self, cx: &mut Context<Self>) {
        if let Some(step) = self.current_step.previous() {
            self.current_step = step;
            cx.notify();
        }
    }

    fn go_preview_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_step == CompareStep::Objects {
            self.clear_compare_preview(window, cx);
            self.current_step = CompareStep::SqlPreview;
            self.set_status(t!("Compare.ready").to_string(), cx);
            cx.notify();
        }
    }

    fn go_execute_step(&mut self, cx: &mut Context<Self>) {
        if self.current_step == CompareStep::SqlPreview {
            if let Some(status) = self.sync_sql_blocked_status(cx) {
                self.set_status(status, cx);
                return;
            }
            let snapshot = self.sync_execution_snapshot(cx);
            let entries = sync_sql_execution_start_log_entries(&snapshot.sql);
            if let Some(entry) = entries.first() {
                self.set_status(entry.message.clone(), cx);
            }
            reset_sync_sql_execution_log(
                &self.execution_log,
                &self.execution_log_scroll,
                entries,
                cx,
            );
            self.current_step = CompareStep::SqlExecute;
            cx.notify();
        }
    }

    /// SQL preview editor content. Execution uses the immutable plan snapshot instead.
    fn editor_sql(&self, cx: &Context<Self>) -> String {
        self.sync_sql_editor.read(cx).text().to_string()
    }

    /// 由选中语句生成的 SQL,用于填充编辑器
    fn selected_sync_sql(&self, cx: &Context<Self>) -> String {
        let selected_ids = self.selected_statement_ids.read(cx);
        self.sync_plan
            .read(cx)
            .as_ref()
            .map_or_else(String::new, |plan| {
                selected_sync_sql_text_for_ids(plan, selected_ids)
            })
    }

    fn sync_execution_snapshot(&self, cx: &Context<Self>) -> SyncExecutionSnapshot {
        let selected_ids = self.selected_statement_ids.read(cx);
        self.sync_plan.read(cx).as_ref().map_or_else(
            || SyncExecutionSnapshot {
                plan_id: String::new(),
                statements: Vec::new(),
                sql: String::new(),
                non_transactional: false,
            },
            |plan| selected_sync_execution_snapshot(plan, selected_ids),
        )
    }

    fn has_editor_sql(&self, cx: &Context<Self>) -> bool {
        !self.editor_sql(cx).trim().is_empty()
    }

    fn clear_compare_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.result.update(cx, |slot, cx| {
            *slot = None;
            cx.notify();
        });
        clear_schema_diff_list(&self.schema_diff_list, cx);
        clear_compare_issue_list(&self.failure_details_list, cx);
        self.sync_plan.update(cx, |slot, cx| {
            *slot = None;
            cx.notify();
        });
        self.compare_target.update(cx, |slot, cx| {
            *slot = None;
            cx.notify();
        });
        self.selected_statement_ids.update(cx, |slot, cx| {
            slot.clear();
            cx.notify();
        });
        clear_sync_statement_list(&self.sync_statement_list, cx);
        self.failure_details_expanded.update(cx, |expanded, cx| {
            *expanded = true;
            cx.notify();
        });
        self.sync_warnings_expanded.update(cx, |expanded, cx| {
            *expanded = false;
            cx.notify();
        });
        self.sync_sql_editor.update(cx, |state, cx| {
            state.set_value(String::new(), window, cx);
        });
        self.sync_sql_dirty = false;
    }

    fn sync_execution_options(&self, cx: &Context<Self>) -> CompareSyncExecutionOptions {
        // 计划层已经判断目标驱动能否事务回滚 DDL：PostgreSQL 可以，其他驱动不行。
        // 执行选项必须和计划一致，否则 UI 不会提示部分完成风险，而实际 DDL 已经部分提交。
        let non_transactional = self.sync_execution_snapshot(cx).non_transactional;
        CompareSyncExecutionOptions::schema_ddl(*self.continue_on_error.read(cx), non_transactional)
    }

    fn sync_sql_blocked(&self, cx: &Context<Self>) -> bool {
        self.sync_sql_dirty
            || self.compare_target.read(cx).is_none()
            || self.sync_plan.read(cx).is_none()
    }

    fn sync_sql_blocked_status(&self, cx: &Context<Self>) -> Option<String> {
        if self.sync_sql_dirty {
            Some(t!("Compare.sync_sql_restore_before_execute").to_string())
        } else if self.compare_target.read(cx).is_none() || self.sync_plan.read(cx).is_none() {
            Some(t!("Compare.sync_sql_compare_first").to_string())
        } else {
            None
        }
    }

    fn set_progress(&self, progress: Option<CompareProgress>, cx: &mut Context<Self>) {
        self.progress.update(cx, |slot, cx| {
            *slot = progress;
            cx.notify();
        });
    }

    fn set_status(&self, status: impl Into<String>, cx: &mut Context<Self>) {
        self.status.update(cx, |value, cx| {
            *value = status.into();
            cx.notify();
        });
    }

    fn render_source(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .min_h_0()
            .gap_2()
            .child(db_object_selector_panel(
                t!("Compare.source").to_string(),
                DbSelectorKind::Schema,
                self.source_controls(cx),
                cx,
            ))
            .child(table_selection_panel(
                t!("Compare.source_tables").to_string(),
                self.source_table_list.clone(),
                self.selected_source_tables.clone(),
                cx,
            ))
    }

    fn render_schema_compare_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_4()
            .child(
                v_flex()
                    .flex_1()
                    .gap_2()
                    .child(section_title(t!("Compare.object_types").to_string()))
                    .child(
                        h_flex()
                            .gap_3()
                            .flex_wrap()
                            .child(schema_object_type_option(
                                "schema-object-tables",
                                t!("Compare.object_tables").to_string(),
                                true,
                                true,
                                None,
                                cx,
                            ))
                            .child(schema_object_type_option(
                                "schema-object-indexes",
                                t!("Compare.object_indexes").to_string(),
                                true,
                                false,
                                Some(self.compare_indexes.clone()),
                                cx,
                            ))
                            .child(schema_object_type_option(
                                "schema-object-foreign-keys",
                                t!("Compare.object_foreign_keys").to_string(),
                                true,
                                false,
                                Some(self.compare_foreign_keys.clone()),
                                cx,
                            ))
                            .child(schema_object_type_option(
                                "schema-object-views",
                                t!("Compare.object_views").to_string(),
                                false,
                                false,
                                Some(self.compare_views.clone()),
                                cx,
                            ))
                            .child(schema_object_type_option(
                                "schema-object-routines",
                                t!("Compare.object_routines").to_string(),
                                false,
                                false,
                                Some(self.compare_routines.clone()),
                                cx,
                            ))
                            .child(schema_object_type_option(
                                "schema-object-triggers",
                                t!("Compare.object_triggers").to_string(),
                                false,
                                false,
                                Some(self.compare_triggers.clone()),
                                cx,
                            )),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap_2()
                    .child(section_title(t!("Compare.compare_rules").to_string()))
                    .child(
                        h_flex()
                            .gap_3()
                            .flex_wrap()
                            .child(compare_rule_switch(
                                "schema-ignore-auto-increment",
                                self.ignore_auto_increment.clone(),
                                t!("Compare.ignore_auto_increment").to_string(),
                                cx,
                            ))
                            .child(compare_rule_switch(
                                "schema-ignore-charset-collation",
                                self.ignore_charset_collation.clone(),
                                t!("Compare.ignore_charset_collation").to_string(),
                                cx,
                            ))
                            .child(compare_rule_switch(
                                "schema-ignore-table-options",
                                self.ignore_table_options.clone(),
                                t!("Compare.ignore_table_options").to_string(),
                                cx,
                            ))
                            .child(compare_rule_switch(
                                "schema-ignore-comments",
                                self.ignore_comments.clone(),
                                t!("Compare.ignore_comments").to_string(),
                                cx,
                            ))
                            .child(compare_rule_switch(
                                "schema-sync-column-order",
                                self.compare_column_order.clone(),
                                t!("Compare.sync_column_order").to_string(),
                                cx,
                            )),
                    ),
            )
    }

    pub(super) fn render_type_mapping_overrides(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let expanded = *self.type_mapping_panel_expanded.read(cx);
        let overrides = self.type_mapping_overrides.read(cx);
        let editing_index = self.editing_override_index;
        let target_database = self.selected_target_database_storage_key(cx);

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("toggle-type-mapping-panel")
                            .icon(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .small()
                            .ghost()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.type_mapping_panel_expanded.update(cx, |expanded, cx| {
                                    *expanded = !*expanded;
                                    cx.notify();
                                });
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(t!("Compare.type_mapping_overrides").to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("({})", overrides.overrides.len())),
                    ),
            )
            .when(expanded, |this| {
                let mut rows = v_flex().gap_1();

                for (index, entry) in overrides.overrides.iter().enumerate() {
                    let idx = index;
                    let is_editing = editing_index == Some(index);
                    let source_type = entry.source_type.clone();
                    let target_database = entry.target_database.clone();
                    let target_type = entry.target_type.clone();
                    let enabled = entry.enabled;
                    let is_active = enabled;

                    rows = rows.child(
                        h_flex()
                            .id(("type-mapping-override", idx))
                            .gap_2()
                            .items_center()
                            .rounded_sm()
                            .px_1()
                            .when(is_editing, |this| this.bg(cx.theme().accent))
                            .when(!is_editing, |this| {
                                this.hover(|style| style.bg(cx.theme().accent))
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                let entry = view
                                    .type_mapping_overrides
                                    .read(cx)
                                    .overrides
                                    .get(idx)
                                    .cloned();
                                if let Some(entry) = entry {
                                    view.new_override_source_type.update(cx, |input, cx| {
                                        input.set_value(entry.source_type.clone(), window, cx);
                                    });
                                    view.new_override_target_type.update(cx, |input, cx| {
                                        input.set_value(entry.target_type.clone(), window, cx);
                                    });
                                    view.editing_override_index = Some(idx);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .when(!is_active, |this| {
                                        this.text_color(cx.theme().muted_foreground)
                                    })
                                    .child(source_type),
                            )
                            .child(
                                div()
                                    .w(px(72.0))
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(target_database),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .when(!is_active, |this| {
                                        this.text_color(cx.theme().muted_foreground)
                                    })
                                    .child(target_type),
                            )
                            .child(
                                Checkbox::new(("override-enabled", idx))
                                    .checked(enabled)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.type_mapping_overrides.update(cx, |overrides, cx| {
                                            if let Some(entry) = overrides.overrides.get_mut(idx) {
                                                entry.enabled = !entry.enabled;
                                            }
                                            cx.notify();
                                        });
                                    })),
                            )
                            .child(
                                Button::new(("remove-override", idx))
                                    .small()
                                    .ghost()
                                    .icon(IconName::Delete)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.type_mapping_overrides.update(cx, |overrides, cx| {
                                            if idx < overrides.overrides.len() {
                                                overrides.overrides.remove(idx);
                                            }
                                            cx.notify();
                                        });
                                        if view.editing_override_index == Some(idx) {
                                            view.editing_override_index = None;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    );
                }

                rows =
                    rows.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .pt_1()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.new_override_source_type).small().w_full(),
                                ),
                            )
                            .child(
                                div()
                                    .w(px(72.0))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .px_1()
                                    .py_1()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(target_database),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.new_override_target_type).small().w_full(),
                                ),
                            )
                            .child(
                                Button::new("add-type-mapping-override")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Plus)
                                    .tooltip(t!("Compare.add_type_mapping").to_string())
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.upsert_type_mapping_override(window, cx);
                                    })),
                            )
                            .when_some(editing_index, |this, _| {
                                this.child(
                                    Button::new("cancel-edit-type-mapping-override")
                                        .small()
                                        .ghost()
                                        .child(t!("Common.cancel").to_string())
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.reset_type_mapping_form(window, cx);
                                        })),
                                )
                            }),
                    );

                this.child(rows)
            })
    }

    fn selected_target_database_storage_key(&self, cx: &App) -> String {
        let connection_id = selected_connection_id(
            &self.target_connection_select,
            &self.target_connection_id,
            cx,
        );
        cx.try_global::<GlobalDbState>()
            .and_then(|state| state.get_config(&connection_id))
            .map(|config| config.database_type.storage_key())
            .unwrap_or_else(|| t!("Compare.target_database_placeholder").to_string())
    }

    fn upsert_type_mapping_override(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source_type = self
            .new_override_source_type
            .read(cx)
            .value()
            .trim()
            .to_string();
        let target_type = self
            .new_override_target_type
            .read(cx)
            .value()
            .trim()
            .to_string();
        if source_type.is_empty() || target_type.is_empty() {
            self.set_status(t!("Compare.type_mapping_required_fields").to_string(), cx);
            return;
        }

        let target_database = self.selected_target_database_storage_key(cx);
        let editing_idx = self.editing_override_index;
        let enabled = editing_idx
            .and_then(|idx| self.type_mapping_overrides.read(cx).overrides.get(idx))
            .map(|entry| entry.enabled)
            .unwrap_or(true);
        let entry = db::compare::TypeMappingOverride {
            source_type,
            target_database,
            target_type,
            enabled,
            note: None,
        };
        self.type_mapping_overrides.update(cx, |overrides, cx| {
            if let Some(idx) = editing_idx {
                if idx < overrides.overrides.len() {
                    overrides.overrides.remove(idx);
                }
            }
            overrides.upsert(entry);
            cx.notify();
        });
        self.reset_type_mapping_form(window, cx);
        self.set_status(t!("Compare.type_mapping_saved").to_string(), cx);
    }

    fn reset_type_mapping_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_override_source_type.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.new_override_target_type.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.editing_override_index = None;
        cx.notify();
    }

    fn source_selection(&self, cx: &Context<Self>) -> SchemaCompareSelection {
        let database = selected_string(&self.source_database_select, &self.source_database, cx);
        let schema = selected_string(&self.source_schema_select, &self.source_schema, cx);
        let (database, schema) = effective_database_schema(
            database,
            schema,
            policy_for_connection(&self.source_connection_controls(), cx),
        );
        SchemaCompareSelection {
            connection_id: selected_connection_id(
                &self.source_connection_select,
                &self.source_connection_id,
                cx,
            ),
            database,
            schema,
            tables: selected_schema_table_names(
                &self.source_table_list,
                &self.selected_source_tables,
                cx,
            ),
        }
    }

    fn target_selection(&self, cx: &Context<Self>) -> SchemaCompareSelection {
        let database = selected_string(&self.target_database_select, &self.target_database, cx);
        let schema = selected_string(&self.target_schema_select, &self.target_schema, cx);
        let (database, schema) = effective_database_schema(
            database,
            schema,
            policy_for_connection(&self.connection_controls(), cx),
        );
        SchemaCompareSelection {
            connection_id: selected_connection_id(
                &self.target_connection_select,
                &self.target_connection_id,
                cx,
            ),
            database,
            schema,
            // Schema comparison uses the source-side table selection as the
            // canonical object-name set. The target side always matches those
            // names in its selected database/schema.
            tables: Vec::new(),
        }
    }
}

fn selected_schema_table_names<T>(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    cx: &Context<T>,
) -> Vec<String> {
    let selected = selected_tables.read(cx);
    if selected.is_empty() {
        return Vec::new();
    }
    let ordered = table_selection_list_tables(list_state, cx)
        .into_iter()
        .filter(|table| selected.contains(table))
        .collect::<Vec<_>>();
    if !ordered.is_empty() {
        return ordered;
    }
    let mut selected = selected.iter().cloned().collect::<Vec<_>>();
    selected.sort();
    selected
}

fn schema_object_type_option<T: 'static>(
    id: &'static str,
    label: String,
    checked: bool,
    disabled: bool,
    state: Option<Entity<bool>>,
    cx: &Context<T>,
) -> impl IntoElement {
    let is_checked = state.as_ref().map_or(checked, |state| *state.read(cx));
    let state_for_click = state.clone();
    h_flex()
        .gap_1()
        .items_center()
        .child(
            Checkbox::new(id)
                .checked(is_checked)
                .disabled(disabled)
                .on_click(move |_, _, cx| {
                    if let Some(state) = &state_for_click {
                        state.update(cx, |value, cx| {
                            *value = !*value;
                            cx.notify();
                        });
                    }
                }),
        )
        .child(
            div()
                .text_sm()
                .text_color(if disabled {
                    cx.theme().muted_foreground
                } else {
                    cx.theme().foreground
                })
                .child(label),
        )
}

fn compare_rule_switch<T: 'static>(
    id: &'static str,
    state: Entity<bool>,
    label: String,
    cx: &Context<T>,
) -> impl IntoElement {
    let checked = *state.read(cx);
    Switch::new(id)
        .small()
        .checked(checked)
        .label(label)
        .on_click(move |checked, _, cx| {
            state.update(cx, |value, cx| {
                *value = *checked;
                cx.notify();
            });
        })
}

fn db_object_policy_for_source(source_node: &DbNode, cx: &mut App) -> DbObjectSelectorPolicy {
    cx.try_global::<GlobalDbState>()
        .map(|db_state| {
            DbObjectSelectorPolicy::from_capabilities(
                &db_state.capabilities(&source_node.database_type),
            )
        })
        .unwrap_or_default()
}

impl Focusable for SchemaCompareWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SyncSqlRecompare for SchemaCompareWindow {
    fn recompare_after_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_review_pending = true;
        self.start_compare(window, cx);
    }
}

impl Render for SchemaCompareWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_running = *self.is_running.read(cx);
        let is_executing = *self.is_executing.read(cx);
        let has_sync_sql = self.has_editor_sql(cx);
        let sync_sql_dirty = self.sync_sql_dirty;
        let sync_sql_blocked = self.sync_sql_blocked(cx);
        let status = if sync_sql_dirty && self.current_step == CompareStep::SqlPreview {
            t!("Compare.sync_sql_modified").to_string()
        } else {
            self.status.read(cx).clone()
        };
        let editor_sql = self.sync_sql_editor.read(cx).text().to_string();

        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .overflow_hidden()
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .gap_4()
                    .when(self.current_step == CompareStep::Objects, |this| {
                        this.child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .gap_3()
                                .child(
                                    h_flex().justify_center().child(
                                        Button::new("swap-schema-compare-source-target")
                                            .icon(IconName::Replace)
                                            .tooltip(t!("Compare.swap_source_target").to_string())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.swap_source_target(window, cx);
                                            })),
                                    ),
                                )
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_h_0()
                                        .gap_4()
                                        .child(
                                            div()
                                                .flex_1()
                                                .h_full()
                                                .min_h_0()
                                                .min_w_0()
                                                .child(self.render_source(cx)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .h_full()
                                                .min_h_0()
                                                .min_w_0()
                                                .child(self.render_target(cx)),
                                        ),
                                )
                                .child(ignore_identifier_case_option(
                                    "schema-compare-ignore-identifier-case",
                                    self.ignore_identifier_case.clone(),
                                    cx,
                                ))
                                .child(self.render_schema_compare_options(cx)),
                        )
                    })
                    .when(self.current_step == CompareStep::SqlPreview, |this| {
                        this.child(
                            h_flex()
                                .flex_1()
                                .min_h_0()
                                .gap_4()
                                .child(
                                    div()
                                        .flex_1()
                                        .h_full()
                                        .min_w_0()
                                        .min_h_0()
                                        .overflow_hidden()
                                        .child(self.render_result_meta(cx)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .h_full()
                                        .min_h_0()
                                        .gap_2()
                                        .child(
                                            div()
                                                .h(px(240.0))
                                                .min_h(px(160.0))
                                                .min_w_0()
                                                .flex_none()
                                                .overflow_hidden()
                                                .child(self.render_sync_statement_picker(cx)),
                                        )
                                        .child(div().flex_1().min_w_0().min_h_0().child(
                                            sql_editor_panel(
                                                "schema-compare-copy-sql",
                                                &self.sync_sql_editor,
                                                editor_sql,
                                                cx,
                                            ),
                                        )),
                                ),
                        )
                    })
                    .when(self.current_step == CompareStep::SqlExecute, |this| {
                        this.child(
                            v_flex()
                                .flex_1()
                                .h_full()
                                .min_h_0()
                                .overflow_hidden()
                                .gap_2()
                                .child(sync_sql_execution_continue_on_error_row(
                                    self.continue_on_error.clone(),
                                    is_executing,
                                    cx,
                                ))
                                .child(sync_sql_execution_log_panel(
                                    &self.execution_log,
                                    &self.execution_log_scroll,
                                    is_executing,
                                    cx,
                                )),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(status),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(close_button())
                            .when(is_running, |this| {
                                this.child(
                                    Button::new("cancel-compare")
                                        .danger()
                                        .child(t!("Common.cancel").to_string())
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.cancel_compare(cx);
                                        })),
                                )
                            })
                            .when(self.current_step == CompareStep::Objects, |this| {
                                this.child(
                                    Button::new("compare-next")
                                        .primary()
                                        .disabled(is_running || is_executing)
                                        .child(t!("Common.next").to_string())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.go_preview_step(window, cx);
                                        })),
                                )
                            })
                            .when(self.current_step == CompareStep::SqlPreview, |this| {
                                this.child(
                                    Button::new("compare-prev")
                                        .child(t!("Common.previous").to_string())
                                        .disabled(is_running || is_executing)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.go_previous_step(cx);
                                        })),
                                )
                                .child(
                                    Button::new("compare-start")
                                        .primary()
                                        .loading(is_running)
                                        .disabled(is_running || is_executing)
                                        .child(t!("Compare.start_compare").to_string())
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.start_compare(window, cx);
                                        })),
                                )
                                .when(sync_sql_dirty, |this| {
                                    this.child(
                                        Button::new("restore-generated-sync-sql")
                                            .child(t!("Compare.restore_generated_sql").to_string())
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.restore_generated_sync_sql(window, cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("compare-preview-next")
                                        .disabled(
                                            is_running
                                                || is_executing
                                                || sync_sql_blocked
                                                || !has_sync_sql,
                                        )
                                        .child(t!("Common.next").to_string())
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.go_execute_step(cx);
                                        })),
                                )
                            })
                            .when(self.current_step == CompareStep::SqlExecute, |this| {
                                this.child(
                                    Button::new("compare-execute-prev")
                                        .child(t!("Common.previous").to_string())
                                        .disabled(is_running || is_executing)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.go_previous_step(cx);
                                        })),
                                )
                                .child(
                                    Button::new("execute-sync-sql")
                                        .primary()
                                        .child(t!("Compare.execute_sql").to_string())
                                        .loading(is_executing)
                                        .disabled(
                                            is_running
                                                || is_executing
                                                || sync_sql_blocked
                                                || !has_sync_sql,
                                        )
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.start_execute_sync_sql(window, cx);
                                        })),
                                )
                            }),
                    ),
            )
    }
}
