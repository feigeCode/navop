use std::fmt::Display;
use std::sync::Arc;
use std::time::Instant;

use crate::compare::sync_statement_picker::SyncExecutionSnapshot;
use crate::compare::{
    CompareProgress, CompareSyncExecutionOptions, CompareTargetScope, execute_sync_sql,
};
use db::{GlobalDbState, SqlResult, StreamingProgress, compare::SyncPlan};
use gpui::{
    App, AppContext, AsyncApp, Context, Entity, Hsla, InteractiveElement, IntoElement,
    ParentElement, ScrollHandle, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, Sizable, StyledExt, WindowExt,
    button::Button,
    checkbox::Checkbox,
    clipboard::Clipboard,
    dialog::DialogButtonProps,
    h_flex,
    input::{Editor, EditorState, Input, InputState},
    progress::Progress,
    scroll::Scrollbar,
    select::{SearchableVec, Select, SelectItem, SelectState},
    switch::Switch,
    v_flex,
};
use one_core::storage::{
    ConnectionRepository, ConnectionType, GlobalStorageState, StoredConnection, traits::Repository,
};
use rust_i18n::t;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompareStep {
    Objects,
    SqlPreview,
    SqlExecute,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyncSqlExecutionLogEntry {
    pub message: String,
    pub is_error: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SyncSqlExecutionSummary {
    success_count: usize,
    error_count: usize,
    stopped_on_error: bool,
}

impl SyncSqlExecutionSummary {
    fn total_count(&self) -> usize {
        self.success_count + self.error_count
    }
}

#[derive(Clone)]
struct SyncSqlExecutionRuntime {
    options: CompareSyncExecutionOptions,
    status: Entity<String>,
    execution_log: Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: ScrollHandle,
}

impl SyncSqlExecutionRuntime {
    async fn consume_progress(
        &self,
        rx: &mut mpsc::Receiver<StreamingProgress>,
        cx: &mut AsyncApp,
    ) -> SyncSqlExecutionSummary {
        let mut summary = SyncSqlExecutionSummary::default();
        let mut last_progress_log = Instant::now();
        while let Some(progress) = rx.recv().await {
            if self.handle_progress(progress, &mut summary, &mut last_progress_log, cx) {
                break;
            }
        }
        summary
    }

    fn handle_progress(
        &self,
        progress: StreamingProgress,
        summary: &mut SyncSqlExecutionSummary,
        last_progress_log: &mut Instant,
        cx: &mut AsyncApp,
    ) -> bool {
        match &progress.result {
            SqlResult::Error(error) => {
                summary.error_count += 1;
                self.append_async(
                    sync_sql_progress_error_log_entry(progress.current, &error.message),
                    cx,
                );
                summary.stopped_on_error = !self.options.continue_on_error;
                summary.stopped_on_error
            }
            _ => {
                summary.success_count += 1;
                self.handle_success_progress(progress, last_progress_log, cx)
            }
        }
    }

    fn handle_success_progress(
        &self,
        progress: StreamingProgress,
        last_progress_log: &mut Instant,
        cx: &mut AsyncApp,
    ) -> bool {
        let should_log =
            progress.current == progress.total || last_progress_log.elapsed().as_millis() >= 200;
        if should_log {
            *last_progress_log = Instant::now();
            self.append_async(
                sync_sql_statement_progress_log_entry(
                    progress.current,
                    progress.progress_percent(),
                ),
                cx,
            );
        }
        false
    }

    fn fail_start(&self, is_executing: &Entity<bool>, error: impl Display, cx: &mut App) {
        self.set_executing(is_executing, false, cx);
        let entry = sync_sql_execution_error_log_entry(error);
        self.set_status(entry.message.clone(), cx);
        self.append_app(entry, cx);
    }

    fn fail_stale_plan(&self, is_executing: &Entity<bool>, cx: &mut App) {
        self.set_executing(is_executing, false, cx);
        let entry = sync_sql_plan_changed_log_entry();
        self.set_status(entry.message.clone(), cx);
        self.append_app(entry, cx);
    }

    fn finish(&self, is_executing: &Entity<bool>, summary: SyncSqlExecutionSummary, cx: &mut App) {
        self.set_executing(is_executing, false, cx);
        let entry = sync_sql_execution_summary_log_entry(&summary);
        self.set_status(entry.message.clone(), cx);
        self.append_app(entry, cx);
    }

    fn set_executing(&self, is_executing: &Entity<bool>, value: bool, cx: &mut App) {
        is_executing.update(cx, |executing, cx| {
            *executing = value;
            cx.notify();
        });
    }

    fn append_app(&self, entry: SyncSqlExecutionLogEntry, cx: &mut App) {
        append_sync_sql_execution_log_app(
            &self.execution_log,
            &self.execution_log_scroll,
            entry,
            cx,
        );
    }

    fn set_status(&self, message: String, cx: &mut App) {
        set_sync_sql_execution_status_app(&self.status, message, cx);
    }

    fn append_async(&self, entry: SyncSqlExecutionLogEntry, cx: &mut AsyncApp) {
        let _ = cx.update(|cx| {
            self.append_app(entry, cx);
        });
    }
}

impl SyncSqlExecutionLogEntry {
    fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_error: false,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_error: true,
        }
    }
}

impl CompareStep {
    #[cfg(test)]
    pub(crate) fn next(self) -> Option<Self> {
        match self {
            Self::Objects => Some(Self::SqlPreview),
            Self::SqlPreview => Some(Self::SqlExecute),
            Self::SqlExecute => None,
        }
    }

    pub(crate) fn previous(self) -> Option<Self> {
        match self {
            Self::Objects => None,
            Self::SqlPreview => Some(Self::Objects),
            Self::SqlExecute => Some(Self::SqlPreview),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ConnectionSelectItem {
    pub id: String,
    pub label: String,
}

impl SelectItem for ConnectionSelectItem {
    type Value = String;

    fn title(&self) -> gpui::SharedString {
        self.label.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

impl ConnectionSelectItem {
    fn from_connection(connection: StoredConnection) -> Option<Self> {
        if connection.connection_type != ConnectionType::Database {
            return None;
        }
        let id = connection.id?.to_string();
        let host = connection
            .to_db_connection()
            .ok()
            .map(|config| config.host)
            .filter(|host| !host.trim().is_empty());
        let label = match host {
            Some(host) => format!("{} ({host})", connection.name),
            None => connection.name,
        };
        Some(Self { label, id })
    }
}

pub(super) fn connection_select_state(
    current_connection_id: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SelectState<SearchableVec<ConnectionSelectItem>>> {
    let mut items = connection_select_items(cx);
    if !current_connection_id.trim().is_empty()
        && !items.iter().any(|item| item.id == current_connection_id)
    {
        items.push(ConnectionSelectItem {
            id: current_connection_id.to_string(),
            label: current_connection_id.to_string(),
        });
    }
    let selected_index = items
        .iter()
        .position(|item| item.id == current_connection_id)
        .map(IndexPath::new);
    cx.new(|cx| {
        SelectState::new(SearchableVec::new(items), selected_index, window, cx).searchable(true)
    })
}

fn connection_select_items(cx: &mut App) -> Vec<ConnectionSelectItem> {
    let Some(storage_state) = cx.try_global::<GlobalStorageState>() else {
        return Vec::new();
    };
    let Some(repo) = storage_state.storage.get::<ConnectionRepository>() else {
        return Vec::new();
    };
    repo.list()
        .unwrap_or_default()
        .into_iter()
        .filter_map(ConnectionSelectItem::from_connection)
        .collect()
}

pub(super) fn selected_connection_id(
    select: &Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
    fallback: &Entity<InputState>,
    cx: &App,
) -> String {
    select
        .read(cx)
        .selected_value()
        .cloned()
        .unwrap_or_else(|| fallback.read(cx).text().to_string())
}

pub(crate) fn register_connection_for_compare<T>(connection_id: &str, cx: &mut Context<T>) {
    let Some(storage_state) = cx.try_global::<GlobalStorageState>() else {
        return;
    };
    let Some(repo) = storage_state.storage.get::<ConnectionRepository>() else {
        return;
    };
    let Ok(id) = connection_id.parse::<i64>() else {
        return;
    };
    let Ok(Some(connection)) = repo.get(id) else {
        return;
    };
    let Ok(config) = connection.to_db_connection() else {
        return;
    };
    let mut db_state = cx.global::<GlobalDbState>().clone();
    db_state.register_connection(config);
}

pub(super) fn data_truncation_note(
    source_truncated: bool,
    target_truncated: bool,
) -> Option<String> {
    match (source_truncated, target_truncated) {
        (true, true) => Some(t!("Compare.data_truncated_both").to_string()),
        (true, false) => Some(t!("Compare.data_truncated_source").to_string()),
        (false, true) => Some(t!("Compare.data_truncated_target").to_string()),
        (false, false) => None,
    }
}

pub(super) fn ignore_identifier_case_option<T: 'static>(
    checkbox_id: &'static str,
    checked: Entity<bool>,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let is_checked = *checked.read(cx);
    h_flex()
        .gap_2()
        .items_center()
        .child(
            Checkbox::new(checkbox_id)
                .checked(is_checked)
                .on_click(move |_, _, cx| {
                    checked.update(cx, |value, cx| {
                        *value = !*value;
                        cx.notify();
                    });
                }),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(t!("Compare.ignore_identifier_case").to_string()),
        )
}

/// 比较结果统计卡片(新增/删除/修改)
pub(super) fn stat_cards_row(
    added: usize,
    removed: usize,
    modified: usize,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .gap_2()
        .child(stat_card(
            "+",
            added,
            t!("Compare.added").to_string(),
            cx.theme().success,
            cx,
        ))
        .child(stat_card(
            "−",
            removed,
            t!("Compare.removed").to_string(),
            cx.theme().danger,
            cx,
        ))
        .child(stat_card(
            "~",
            modified,
            t!("Compare.modified").to_string(),
            cx.theme().warning,
            cx,
        ))
}

fn stat_card(sign: &str, count: usize, label: String, color: Hsla, cx: &App) -> impl IntoElement {
    v_flex()
        .flex_1()
        .px_3()
        .py_2()
        .gap_1()
        .border_1()
        .border_color(cx.theme().border)
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(
            div()
                .text_color(color)
                .font_semibold()
                .child(format!("{sign}{count}")),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
}

/// 进度视图:阶段文本 +(确定型时)进度条
pub(super) fn compare_progress_view(progress: &CompareProgress, cx: &App) -> impl IntoElement {
    let mut col = v_flex().gap_1().child(
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(progress.label()),
    );
    if let Some(value) = progress.percentage() {
        col = col.child(Progress::new("compare-progress").value(value));
    }
    col
}

fn sync_execution_requires_confirmation(
    snapshot: &SyncExecutionSnapshot,
    options: CompareSyncExecutionOptions,
) -> bool {
    snapshot.requires_confirmation() || (options.continue_on_error && !snapshot.is_empty())
}

pub(crate) trait SyncSqlRecompare: Sized {
    fn recompare_after_sync(&mut self, window: &mut Window, cx: &mut Context<Self>);
}

pub(super) fn sync_review_failure_status(
    review_sync: bool,
    normal_status: String,
    error: impl Display,
) -> String {
    if review_sync {
        format!("{}: {error}", t!("Compare.sync_completed_with_differences"))
    } else {
        normal_status
    }
}

pub(super) fn start_sync_sql_execution<T: SyncSqlRecompare + 'static>(
    target: Option<CompareTargetScope>,
    current_plan: Entity<Option<SyncPlan>>,
    snapshot: SyncExecutionSnapshot,
    options: CompareSyncExecutionOptions,
    status: Entity<String>,
    is_executing: Entity<bool>,
    execution_log: Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: ScrollHandle,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let Some(target) = target else {
        let message = t!("Compare.sync_sql_compare_first").to_string();
        set_sync_sql_execution_status(&status, message.clone(), cx);
        append_sync_sql_execution_log(
            &execution_log,
            &execution_log_scroll,
            SyncSqlExecutionLogEntry::error(message),
            cx,
        );
        return;
    };
    if snapshot.is_empty() {
        let message = t!("Compare.sync_sql_empty").to_string();
        set_sync_sql_execution_status(&status, message.clone(), cx);
        append_sync_sql_execution_log(
            &execution_log,
            &execution_log_scroll,
            SyncSqlExecutionLogEntry::error(message),
            cx,
        );
        return;
    }

    if sync_execution_requires_confirmation(&snapshot, options) {
        if !ensure_sync_execution_plan_current(
            &current_plan,
            &snapshot,
            &status,
            &execution_log,
            &execution_log_scroll,
            cx,
        ) {
            return;
        }
        open_destructive_sync_sql_dialog(
            target,
            current_plan,
            snapshot,
            options,
            status,
            is_executing,
            execution_log,
            execution_log_scroll,
            window,
            cx,
        );
        return;
    }

    execute_sync_sql_now(
        target,
        current_plan,
        snapshot,
        options,
        status,
        is_executing,
        execution_log,
        execution_log_scroll,
        window,
        cx,
    );
}

fn open_destructive_sync_sql_dialog<T: SyncSqlRecompare + 'static>(
    target: CompareTargetScope,
    current_plan: Entity<Option<SyncPlan>>,
    snapshot: SyncExecutionSnapshot,
    options: CompareSyncExecutionOptions,
    status: Entity<String>,
    is_executing: Entity<bool>,
    execution_log: Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: ScrollHandle,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let view = cx.entity().clone();
    let show_irreversible = snapshot.is_destructive();
    // 仅「可能部分完成」时（不破坏数据）：标题与说明都聚焦不可回滚，而不是数据丢失。
    let partial_only = !show_irreversible;
    let title_key = if partial_only {
        "Compare.sync_sql_partial_confirm_title"
    } else {
        "Compare.destructive_sql_confirm_title"
    };
    window.open_dialog(cx, move |dialog, _window, _cx| {
        let target = target.clone();
        let current_plan = current_plan.clone();
        let snapshot = snapshot.clone();
        let options = options;
        let status = status.clone();
        let is_executing = is_executing.clone();
        let execution_log = execution_log.clone();
        let execution_log_scroll = execution_log_scroll.clone();
        let view = view.clone();

        dialog
            .title(t!(title_key).to_string())
            .confirm()
            .overlay(false)
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t!("Compare.destructive_sql_confirm_execute").to_string())
                    .cancel_text(t!("Common.cancel").to_string()),
            )
            .child(
                v_flex()
                    .gap_2()
                    .when(!partial_only, |this| {
                        this.child(t!("Compare.destructive_sql_confirm_message").to_string())
                    })
                    .when(partial_only, |this| {
                        this.child(t!("Compare.sync_sql_may_complete_partially").to_string())
                    })
                    .child(t!("Compare.destructive_sql_confirm_desc").to_string())
                    .when(show_irreversible, |this| {
                        this.child(t!("Common.irreversible").to_string())
                    }),
            )
            .on_ok(move |_, window, cx| {
                let target = target.clone();
                let current_plan = current_plan.clone();
                let snapshot = snapshot.clone();
                let options = options;
                let status = status.clone();
                let is_executing = is_executing.clone();
                let execution_log = execution_log.clone();
                let execution_log_scroll = execution_log_scroll.clone();
                view.update(cx, |_, cx| {
                    execute_sync_sql_now(
                        target,
                        current_plan,
                        snapshot,
                        options,
                        status,
                        is_executing,
                        execution_log,
                        execution_log_scroll,
                        window,
                        cx,
                    );
                });
                true
            })
    });
}

fn execute_sync_sql_now<T: SyncSqlRecompare + 'static>(
    target: CompareTargetScope,
    current_plan: Entity<Option<SyncPlan>>,
    snapshot: SyncExecutionSnapshot,
    options: CompareSyncExecutionOptions,
    status: Entity<String>,
    is_executing: Entity<bool>,
    execution_log: Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: ScrollHandle,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    if !ensure_sync_execution_plan_current(
        &current_plan,
        &snapshot,
        &status,
        &execution_log,
        &execution_log_scroll,
        cx,
    ) {
        return;
    }

    let db_state = Arc::new(cx.global::<GlobalDbState>().clone());
    is_executing.update(cx, |executing, cx| {
        *executing = true;
        cx.notify();
    });
    let executing_message = t!("Compare.sync_sql_executing").to_string();
    set_sync_sql_execution_status(&status, executing_message.clone(), cx);
    append_sync_sql_execution_log(
        &execution_log,
        &execution_log_scroll,
        SyncSqlExecutionLogEntry::info(executing_message),
        cx,
    );

    cx.spawn_in(window, async move |this, cx| {
        let runtime = SyncSqlExecutionRuntime {
            options,
            status,
            execution_log,
            execution_log_scroll,
        };
        // Keep the final plan check and execution start in the same foreground task
        // without an await between them, so another UI update cannot replace the plan
        // after validation but before the SQL is submitted.
        let plan_matches = cx
            .update(|_, cx| {
                let current_plan = current_plan.read(cx);
                sync_execution_plan_matches(current_plan.as_ref(), &snapshot.plan_id)
            })
            .unwrap_or(false);
        if !plan_matches {
            let _ = cx.update(|_, cx| {
                runtime.fail_stale_plan(&is_executing, cx);
            });
            return;
        }

        let sql = snapshot.sql;
        let mut rx = match execute_sync_sql(target, sql, db_state, options, cx) {
            Ok(rx) => rx,
            Err(error) => {
                let _ = cx.update(|_, cx| {
                    runtime.fail_start(&is_executing, error, cx);
                });
                return;
            }
        };
        let summary = runtime.consume_progress(&mut rx, cx).await;
        let should_recompare = cx.update(|_, cx| {
            let executed_any = summary.success_count > 0;
            runtime.finish(&is_executing, summary, cx);
            if executed_any {
                // 结构同步一旦真正执行，旧计划就不再代表目标库的当前结构：
                // 立即失效并要求重新比较，避免用户对着过期计划继续执行。
                invalidate_executed_sync_plan(
                    &current_plan,
                    &runtime.status,
                    &runtime.execution_log,
                    &runtime.execution_log_scroll,
                    cx,
                );
            }
            executed_any
        });
        if matches!(should_recompare, Ok(true)) {
            let _ = this.update_in(cx, |view, window, cx| {
                view.recompare_after_sync(window, cx);
            });
        }
    })
    .detach();
}

/// 执行过 DDL 之后旧计划已过期：清空当前计划并提示重新比较。
fn invalidate_executed_sync_plan(
    current_plan: &Entity<Option<SyncPlan>>,
    status: &Entity<String>,
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    cx: &mut App,
) {
    let message = t!("Compare.sync_sql_executed_recompare").to_string();
    current_plan.update(cx, |plan, cx| {
        *plan = None;
        cx.notify();
    });
    set_sync_sql_execution_status_app(status, message.clone(), cx);
    append_sync_sql_execution_log_app(
        execution_log,
        execution_log_scroll,
        SyncSqlExecutionLogEntry::info(message),
        cx,
    );
}

fn sync_execution_plan_matches(current_plan: Option<&SyncPlan>, snapshot_plan_id: &str) -> bool {
    !snapshot_plan_id.is_empty() && current_plan.is_some_and(|plan| plan.id == snapshot_plan_id)
}

fn sync_sql_plan_changed_log_entry() -> SyncSqlExecutionLogEntry {
    SyncSqlExecutionLogEntry::error(t!("Compare.sync_sql_plan_changed").to_string())
}

fn ensure_sync_execution_plan_current<T: 'static>(
    current_plan: &Entity<Option<SyncPlan>>,
    snapshot: &SyncExecutionSnapshot,
    status: &Entity<String>,
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    cx: &mut Context<T>,
) -> bool {
    let plan_matches = {
        let current_plan = current_plan.read(cx);
        sync_execution_plan_matches(current_plan.as_ref(), &snapshot.plan_id)
    };
    if plan_matches {
        return true;
    }

    let entry = sync_sql_plan_changed_log_entry();
    set_sync_sql_execution_status(status, entry.message.clone(), cx);
    append_sync_sql_execution_log(execution_log, execution_log_scroll, entry, cx);
    false
}

pub(crate) fn sync_sql_execution_start_log_entries(sql: &str) -> Vec<SyncSqlExecutionLogEntry> {
    vec![SyncSqlExecutionLogEntry::info(
        t!(
            "Compare.sync_sql_execution_ready",
            count = sync_sql_statement_count(sql)
        )
        .to_string(),
    )]
}

pub(crate) fn sync_sql_execution_success_log_entry(count: usize) -> SyncSqlExecutionLogEntry {
    SyncSqlExecutionLogEntry::info(t!("Compare.sync_sql_executed", count = count).to_string())
}

fn sync_sql_execution_summary_log_entry(
    summary: &SyncSqlExecutionSummary,
) -> SyncSqlExecutionLogEntry {
    if summary.stopped_on_error {
        return SyncSqlExecutionLogEntry::error(
            t!(
                "Compare.sync_sql_stopped_on_error",
                success = summary.success_count,
                error = summary.error_count
            )
            .to_string(),
        );
    }
    if summary.error_count > 0 {
        return SyncSqlExecutionLogEntry::error(
            t!(
                "Compare.sync_sql_finished_with_errors",
                success = summary.success_count,
                error = summary.error_count
            )
            .to_string(),
        );
    }
    sync_sql_execution_success_log_entry(summary.total_count())
}

pub(crate) fn sync_sql_execution_error_log_entry(error: impl Display) -> SyncSqlExecutionLogEntry {
    SyncSqlExecutionLogEntry::error(
        t!("Compare.execution_failed", error = error.to_string()).to_string(),
    )
}

fn sync_sql_statement_progress_log_entry(
    statement: usize,
    progress: f32,
) -> SyncSqlExecutionLogEntry {
    SyncSqlExecutionLogEntry::info(
        t!(
            "Compare.sync_sql_statement_progress",
            statement = statement,
            progress = format!("{progress:.1}")
        )
        .to_string(),
    )
}

fn sync_sql_statement_failed_log_entry(
    statement: usize,
    error: impl Display,
) -> SyncSqlExecutionLogEntry {
    SyncSqlExecutionLogEntry::error(
        t!(
            "Compare.sync_sql_statement_failed",
            statement = statement,
            error = error.to_string()
        )
        .to_string(),
    )
}

fn sync_sql_progress_error_log_entry(
    statement: usize,
    error: impl Display,
) -> SyncSqlExecutionLogEntry {
    if statement == 0 {
        sync_sql_execution_error_log_entry(error)
    } else {
        sync_sql_statement_failed_log_entry(statement, error)
    }
}

pub(super) fn reset_sync_sql_execution_log<T: 'static>(
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    entries: Vec<SyncSqlExecutionLogEntry>,
    cx: &mut Context<T>,
) {
    execution_log.update(cx, |log, cx| {
        *log = entries;
        cx.notify();
    });
    execution_log_scroll.scroll_to_bottom();
}

pub(super) fn clear_sync_sql_execution_log<T: 'static>(
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    cx: &mut Context<T>,
) {
    reset_sync_sql_execution_log(execution_log, execution_log_scroll, Vec::new(), cx);
}

fn append_sync_sql_execution_log<T: 'static>(
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    entry: SyncSqlExecutionLogEntry,
    cx: &mut Context<T>,
) {
    execution_log.update(cx, |log, cx| {
        log.push(entry);
        cx.notify();
    });
    execution_log_scroll.scroll_to_bottom();
}

fn append_sync_sql_execution_log_app(
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    entry: SyncSqlExecutionLogEntry,
    cx: &mut App,
) {
    execution_log.update(cx, |log, cx| {
        log.push(entry);
        cx.notify();
    });
    execution_log_scroll.scroll_to_bottom();
}

fn set_sync_sql_execution_status<T: 'static>(
    status: &Entity<String>,
    message: String,
    cx: &mut Context<T>,
) {
    status.update(cx, |status, cx| {
        *status = message;
        cx.notify();
    });
}

fn set_sync_sql_execution_status_app(status: &Entity<String>, message: String, cx: &mut App) {
    status.update(cx, |status, cx| {
        *status = message;
        cx.notify();
    });
}

fn sync_sql_statement_count(sql: &str) -> usize {
    sql.split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .count()
}

pub(crate) fn section_title(title: impl IntoElement) -> impl IntoElement {
    div().font_semibold().child(title)
}

pub(super) fn close_button() -> impl IntoElement {
    Button::new("close")
        .child(t!("Common.close").to_string())
        .on_click(|_, window, cx| {
            let _ = one_core::window_close::close_window_for_reuse(window, cx);
        })
}

pub(super) fn input_row(label: impl Into<String>, input: &Entity<InputState>) -> impl IntoElement {
    let label = label.into();
    div()
        .flex()
        .items_center()
        .min_w_0()
        .gap_2()
        .child(div().w(px(120.0)).flex_none().text_sm().child(label))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).small().w_full()),
        )
}

pub(crate) fn connection_select_row(
    label: impl Into<String>,
    select: &Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
) -> impl IntoElement {
    let label = label.into();
    div()
        .flex()
        .items_center()
        .min_w_0()
        .gap_2()
        .child(
            div()
                .w(px(120.0))
                .flex_none()
                .text_sm()
                .child(label.clone()),
        )
        .child(
            div().flex_1().min_w_0().child(
                Select::new(select)
                    .small()
                    .search_placeholder(t!("DbObjectSelector.search", item = label).to_string())
                    .w_full(),
            ),
        )
}

/// 创建用于「同步 SQL」的代码编辑器(SQL 语法高亮 + 行号,可编辑)
pub(super) fn sync_sql_editor_state(window: &mut Window, cx: &mut App) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language("sql")
            .line_number(true)
            .soft_wrap(false)
            .placeholder(t!("Compare.sync_sql_placeholder").to_string())
    })
}

/// 同步 SQL 编辑器面板:标题 + 复制按钮 + 可编辑代码编辑器(填满所在列并内部滚动)
pub(super) fn sql_editor_panel(
    copy_id: &'static str,
    editor: &Entity<EditorState>,
    copy_value: String,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .size_full()
        .min_h_0()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child(t!("Compare.sync_sql").to_string()),
                )
                .child(Clipboard::new(copy_id).value(copy_value)),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .child(Editor::new(editor).size_full()),
        )
}

pub(super) fn sync_sql_execution_options_row<T: 'static>(
    use_transaction: Entity<bool>,
    continue_on_error: Entity<bool>,
    is_executing: bool,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let transaction_checked = *use_transaction.read(cx);
    let continue_checked = *continue_on_error.read(cx);
    let transaction_toggle = use_transaction.clone();
    let transaction_continue = continue_on_error.clone();
    let continue_toggle = continue_on_error.clone();
    let continue_transaction = use_transaction.clone();
    h_flex()
        .gap_4()
        .items_center()
        .child(
            Switch::new("compare-sync-use-transaction")
                .small()
                .checked(transaction_checked)
                .disabled(is_executing)
                .label(t!("Compare.use_transaction").to_string())
                .on_click(move |checked, _, cx| {
                    transaction_toggle.update(cx, |value, cx| {
                        *value = *checked;
                        if *value {
                            transaction_continue.update(cx, |continue_value, cx| {
                                *continue_value = false;
                                cx.notify();
                            });
                        }
                        cx.notify();
                    });
                }),
        )
        .child(
            Switch::new("compare-sync-continue-on-error")
                .small()
                .checked(continue_checked)
                .disabled(is_executing)
                .label(t!("Compare.continue_on_error").to_string())
                .on_click(move |checked, _, cx| {
                    continue_toggle.update(cx, |value, cx| {
                        *value = *checked;
                        if *value {
                            continue_transaction.update(cx, |transaction_value, cx| {
                                *transaction_value = false;
                                cx.notify();
                            });
                        }
                        cx.notify();
                    });
                }),
        )
}

pub(super) fn sync_sql_execution_continue_on_error_row<T: 'static>(
    continue_on_error: Entity<bool>,
    is_executing: bool,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let continue_checked = *continue_on_error.read(cx);
    let continue_toggle = continue_on_error.clone();
    h_flex().gap_4().items_center().child(
        Switch::new("compare-sync-continue-on-error")
            .small()
            .checked(continue_checked)
            .disabled(is_executing)
            .label(t!("Compare.continue_on_error").to_string())
            .on_click(move |checked, _, cx| {
                continue_toggle.update(cx, |value, cx| {
                    *value = *checked;
                    cx.notify();
                });
            }),
    )
}

pub(super) fn sync_sql_execution_log_panel(
    execution_log: &Entity<Vec<SyncSqlExecutionLogEntry>>,
    execution_log_scroll: &ScrollHandle,
    is_executing: bool,
    cx: &App,
) -> impl IntoElement {
    let entries = execution_log.read(cx).clone();

    v_flex()
        .size_full()
        .min_h_0()
        .overflow_hidden()
        .gap_2()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(section_title(
                    t!("Compare.sync_sql_execution_log").to_string(),
                ))
                .when(is_executing, |this| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("Compare.sync_sql_executing").to_string()),
                    )
                }),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .min_h_0()
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .bg(cx.theme().background)
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("compare-sync-sql-execution-log-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(execution_log_scroll)
                        .child(
                            v_flex().w_full().p_2().pr_4().gap_1().children(
                                entries.into_iter().enumerate().map(|(index, entry)| {
                                    sync_sql_execution_log_row(index, entry, cx)
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .w(px(16.0))
                        .child(Scrollbar::vertical(execution_log_scroll)),
                ),
        )
}

fn sync_sql_execution_log_row(
    index: usize,
    entry: SyncSqlExecutionLogEntry,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .text_xs()
        .child(
            div()
                .w(px(36.0))
                .text_color(cx.theme().muted_foreground)
                .child(format!("{:>3}", index + 1)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(if entry.is_error {
                    cx.theme().danger
                } else {
                    cx.theme().foreground
                })
                .child(entry.message),
        )
}

#[cfg(test)]
mod tests {
    use db::compare::{SyncPlan, SyncPlanSummary, SyncStatement, SyncStatementKind};
    use gpui::{
        AppContext, Context, Entity, IntoElement, Render, ScrollHandle, TestAppContext,
        VisualTestContext, Window, WindowOptions, div,
    };
    use gpui_component::{
        Root, WindowExt,
        input::InputState,
        select::{SearchableVec, SelectState},
    };
    use rust_i18n::t;

    use super::{
        CompareSyncExecutionOptions, CompareTargetScope, ConnectionSelectItem,
        SyncSqlExecutionLogEntry, SyncSqlExecutionSummary, SyncSqlRecompare,
        connection_select_state, execute_sync_sql_now, selected_connection_id,
        start_sync_sql_execution, sync_execution_plan_matches,
        sync_sql_execution_summary_log_entry, sync_sql_progress_error_log_entry,
    };
    use crate::compare::sync_statement_picker::SyncExecutionSnapshot;

    struct ConnectionSelectTestRoot {
        select: Entity<SelectState<SearchableVec<ConnectionSelectItem>>>,
        fallback: Entity<InputState>,
    }

    struct SyncSqlExecutionTestRoot {
        current_plan: Entity<Option<SyncPlan>>,
        status: Entity<String>,
        is_executing: Entity<bool>,
        execution_log: Entity<Vec<SyncSqlExecutionLogEntry>>,
        execution_log_scroll: ScrollHandle,
    }

    impl Render for ConnectionSelectTestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl Render for SyncSqlExecutionTestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl SyncSqlRecompare for SyncSqlExecutionTestRoot {
        fn recompare_after_sync(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    }

    #[gpui::test]
    fn connection_select_state_keeps_current_connection_when_items_are_missing(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let fallback = cx.new(|cx| InputState::new(window, cx).default_value("conn-missing"));
            ConnectionSelectTestRoot {
                select: connection_select_state("conn-missing", window, cx),
                fallback,
            }
        });

        let selected = root.read_with(cx, |root, cx| {
            root.select.read(cx).selected_value().cloned()
        });
        assert_eq!(Some("conn-missing".to_string()), selected);
    }

    #[gpui::test]
    fn selected_connection_id_uses_fallback_when_select_is_empty(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let fallback = cx.new(|cx| InputState::new(window, cx).default_value("conn-fallback"));
            ConnectionSelectTestRoot {
                select: connection_select_state("", window, cx),
                fallback,
            }
        });

        let selected = root.read_with(cx, |root, cx| {
            selected_connection_id(&root.select, &root.fallback, cx)
        });
        assert_eq!("conn-fallback", selected);
    }

    #[gpui::test]
    fn sync_sql_execution_error_updates_footer_status(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|_, cx| SyncSqlExecutionTestRoot {
            current_plan: cx.new(|_| Some(sync_plan("plan-1"))),
            status: cx.new(|_| "compare complete".to_string()),
            is_executing: cx.new(|_| false),
            execution_log: cx.new(|_| Vec::new()),
            execution_log_scroll: ScrollHandle::new(),
        });

        root.update_in(cx, |root, window, cx| {
            start_sync_sql_execution(
                None,
                root.current_plan.clone(),
                SyncExecutionSnapshot {
                    plan_id: "plan-1".to_string(),
                    statements: Vec::new(),
                    sql: "SELECT 1;".to_string(),
                    non_transactional: false,
                },
                CompareSyncExecutionOptions::default(),
                root.status.clone(),
                root.is_executing.clone(),
                root.execution_log.clone(),
                root.execution_log_scroll.clone(),
                window,
                cx,
            );
        });

        let (status, logs) = root.read_with(cx, |root, cx| {
            (
                root.status.read(cx).clone(),
                root.execution_log.read(cx).clone(),
            )
        });
        assert_eq!(1, logs.len());
        assert!(logs[0].is_error);
        assert_eq!(logs[0].message, status);
    }

    #[test]
    fn sync_execution_plan_validation_requires_the_current_non_empty_plan_id() {
        let current_plan = sync_plan("plan-1");
        let changed_plan = sync_plan("plan-2");

        assert!(sync_execution_plan_matches(Some(&current_plan), "plan-1"));
        assert!(!sync_execution_plan_matches(None, "plan-1"));
        assert!(!sync_execution_plan_matches(Some(&changed_plan), "plan-1"));
        assert!(!sync_execution_plan_matches(Some(&current_plan), ""));
    }

    #[gpui::test]
    fn sync_sql_execution_rejects_a_stale_plan_before_execution(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|_, cx| SyncSqlExecutionTestRoot {
            current_plan: cx.new(|_| Some(sync_plan("plan-2"))),
            status: cx.new(|_| "compare complete".to_string()),
            is_executing: cx.new(|_| false),
            execution_log: cx.new(|_| Vec::new()),
            execution_log_scroll: ScrollHandle::new(),
        });

        root.update_in(cx, |root, window, cx| {
            start_sync_sql_execution(
                Some(compare_target()),
                root.current_plan.clone(),
                sync_snapshot("plan-1", false),
                CompareSyncExecutionOptions::default(),
                root.status.clone(),
                root.is_executing.clone(),
                root.execution_log.clone(),
                root.execution_log_scroll.clone(),
                window,
                cx,
            );
        });

        assert_stale_plan_rejected(&root, cx);
    }

    /// 回归（§9.7）：非事务 DDL 即使不破坏数据，也必须先弹确认，说明可能部分完成。
    #[gpui::test]
    fn non_transactional_sync_sql_opens_confirmation_before_execution(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::theme::Theme::default());
        });
        // 对话框挂在窗口的 Root 上，因此和真实窗口一样用 Root 包住测试视图。
        let (root, window) = cx.update(|cx| {
            let mut root_slot = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let current_plan = cx.new(|_| Some(sync_plan("plan-1")));
                    let status = cx.new(|_| "compare complete".to_string());
                    let is_executing = cx.new(|_| false);
                    let execution_log = cx.new(|_| Vec::new());
                    let root = cx.new(|_| SyncSqlExecutionTestRoot {
                        current_plan,
                        status,
                        is_executing,
                        execution_log,
                        execution_log_scroll: ScrollHandle::new(),
                    });
                    root_slot = Some(root.clone());
                    cx.new(|cx| Root::new(root, window, cx))
                })
                .expect("open sync sql confirmation window");
            (root_slot.expect("test root view"), window)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        root.update_in(&mut cx, |root, window, cx| {
            start_sync_sql_execution(
                Some(compare_target()),
                root.current_plan.clone(),
                non_destructive_ddl_snapshot("plan-1"),
                CompareSyncExecutionOptions::schema_ddl(false, true),
                root.status.clone(),
                root.is_executing.clone(),
                root.execution_log.clone(),
                root.execution_log_scroll.clone(),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "非事务 DDL 执行前必须弹出确认对话框"
            );
        });
        let (is_executing, logs) = root.read_with(&cx, |root, cx| {
            (
                *root.is_executing.read(cx),
                root.execution_log.read(cx).len(),
            )
        });
        assert!(!is_executing, "确认前不得开始执行");
        assert_eq!(logs, 0, "确认前不得写入执行日志");
    }

    #[gpui::test]
    fn continue_on_error_sync_sql_opens_partial_completion_confirmation(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::theme::Theme::default());
        });
        let (root, window) = cx.update(|cx| {
            let mut root_slot = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let current_plan = cx.new(|_| Some(sync_plan("plan-1")));
                    let status = cx.new(|_| "compare complete".to_string());
                    let is_executing = cx.new(|_| false);
                    let execution_log = cx.new(|_| Vec::new());
                    let root = cx.new(|_| SyncSqlExecutionTestRoot {
                        current_plan,
                        status,
                        is_executing,
                        execution_log,
                        execution_log_scroll: ScrollHandle::new(),
                    });
                    root_slot = Some(root.clone());
                    cx.new(|cx| Root::new(root, window, cx))
                })
                .expect("open sync sql confirmation window");
            (root_slot.expect("test root view"), window)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);

        root.update_in(&mut cx, |root, window, cx| {
            start_sync_sql_execution(
                Some(compare_target()),
                root.current_plan.clone(),
                sync_snapshot("plan-1", false),
                CompareSyncExecutionOptions {
                    continue_on_error: true,
                    ..Default::default()
                },
                root.status.clone(),
                root.is_executing.clone(),
                root.execution_log.clone(),
                root.execution_log_scroll.clone(),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            assert!(
                window.has_active_dialog(cx),
                "continue_on_error 会关闭事务，执行前必须提示部分完成风险"
            );
        });
        let (is_executing, logs) = root.read_with(&cx, |root, cx| {
            (
                *root.is_executing.read(cx),
                root.execution_log.read(cx).len(),
            )
        });
        assert!(!is_executing, "确认前不得开始执行");
        assert_eq!(logs, 0, "确认前不得写入执行日志");
    }

    #[gpui::test]
    fn destructive_sync_sql_rejects_stale_plan_before_confirmation(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|_, cx| SyncSqlExecutionTestRoot {
            current_plan: cx.new(|_| Some(sync_plan("plan-2"))),
            status: cx.new(|_| "compare complete".to_string()),
            is_executing: cx.new(|_| false),
            execution_log: cx.new(|_| Vec::new()),
            execution_log_scroll: ScrollHandle::new(),
        });

        root.update_in(cx, |root, window, cx| {
            start_sync_sql_execution(
                Some(compare_target()),
                root.current_plan.clone(),
                sync_snapshot("plan-1", true),
                CompareSyncExecutionOptions::default(),
                root.status.clone(),
                root.is_executing.clone(),
                root.execution_log.clone(),
                root.execution_log_scroll.clone(),
                window,
                cx,
            );
        });

        assert_stale_plan_rejected(&root, cx);
    }

    #[gpui::test]
    fn execute_sync_sql_now_rechecks_plan_after_destructive_confirmation(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|_, cx| SyncSqlExecutionTestRoot {
            current_plan: cx.new(|_| Some(sync_plan("plan-1"))),
            status: cx.new(|_| "compare complete".to_string()),
            is_executing: cx.new(|_| false),
            execution_log: cx.new(|_| Vec::new()),
            execution_log_scroll: ScrollHandle::new(),
        });
        let snapshot = sync_snapshot("plan-1", true);

        root.update_in(cx, |root, window, cx| {
            root.current_plan.update(cx, |plan, cx| {
                *plan = Some(sync_plan("plan-2"));
                cx.notify();
            });
            execute_sync_sql_now(
                compare_target(),
                root.current_plan.clone(),
                snapshot,
                CompareSyncExecutionOptions::default(),
                root.status.clone(),
                root.is_executing.clone(),
                root.execution_log.clone(),
                root.execution_log_scroll.clone(),
                window,
                cx,
            );
        });

        assert_stale_plan_rejected(&root, cx);
    }

    #[test]
    fn sync_sql_execution_summary_distinguishes_success_continue_and_stop() {
        let success = sync_sql_execution_summary_log_entry(&SyncSqlExecutionSummary {
            success_count: 3,
            error_count: 0,
            stopped_on_error: false,
        });
        assert!(!success.is_error);
        assert!(success.message.contains('3'));

        let continued = sync_sql_execution_summary_log_entry(&SyncSqlExecutionSummary {
            success_count: 2,
            error_count: 4,
            stopped_on_error: false,
        });
        assert!(continued.is_error);
        assert!(continued.message.contains('2'));
        assert!(continued.message.contains('4'));

        let stopped = sync_sql_execution_summary_log_entry(&SyncSqlExecutionSummary {
            success_count: 1,
            error_count: 1,
            stopped_on_error: true,
        });
        assert!(stopped.is_error);
        assert!(stopped.message.contains('1'));
    }

    #[test]
    fn sync_sql_zero_statement_error_uses_execution_failure_message() {
        let entry = sync_sql_progress_error_log_entry(0, "session failed");

        assert!(entry.is_error);
        assert!(entry.message.contains("session failed"));
        assert!(!entry.message.contains(" 0 "));
    }

    fn sync_plan(id: &str) -> SyncPlan {
        SyncPlan {
            id: id.to_string(),
            target_table: "users".to_string(),
            statements: Vec::new(),
            summary: SyncPlanSummary {
                insert_count: 0,
                update_count: 0,
                delete_count: 0,
                ddl_count: 0,
                total_count: 0,
            },
            warnings: Vec::new(),
            sql_text: String::new(),
            non_transactional: false,
            requires_rebuild: false,
            unsupported: false,
        }
    }

    fn sync_snapshot(plan_id: &str, destructive: bool) -> SyncExecutionSnapshot {
        sync_snapshot_with_options(plan_id, destructive, false)
    }

    /// 模拟结构同步：目标库无法事务回滚 DDL，语句本身不破坏数据（仅建表/改表）。
    fn non_destructive_ddl_snapshot(plan_id: &str) -> SyncExecutionSnapshot {
        SyncExecutionSnapshot {
            plan_id: plan_id.to_string(),
            non_transactional: true,
            statements: vec![SyncStatement {
                id: "statement-1".to_string(),
                sql: "ALTER TABLE users ADD COLUMN note TEXT;".to_string(),
                kind: SyncStatementKind::AlterTable,
                object_name: Some("users".to_string()),
                row_key: None,
                destructive: false,
                transactional_safe: true,
                selected_by_default: true,
                warnings: Vec::new(),
            }],
            sql: "ALTER TABLE users ADD COLUMN note TEXT;".to_string(),
        }
    }

    fn sync_snapshot_with_options(
        plan_id: &str,
        destructive: bool,
        non_transactional: bool,
    ) -> SyncExecutionSnapshot {
        let sql = if destructive {
            "DELETE FROM users;"
        } else {
            "SELECT 1;"
        };
        SyncExecutionSnapshot {
            plan_id: plan_id.to_string(),
            non_transactional,
            statements: vec![SyncStatement {
                id: "statement-1".to_string(),
                sql: sql.to_string(),
                kind: SyncStatementKind::Unknown,
                object_name: None,
                row_key: None,
                destructive,
                transactional_safe: true,
                selected_by_default: true,
                warnings: Vec::new(),
            }],
            sql: sql.to_string(),
        }
    }

    #[test]
    fn sync_snapshot_requires_confirmation_for_partial_completion() {
        let plain = sync_snapshot_with_options("plan-1", false, false);
        assert!(!plain.requires_confirmation());
        assert!(!plain.may_complete_partially());

        let destructive = sync_snapshot_with_options("plan-1", true, false);
        assert!(destructive.requires_confirmation());
        assert!(!destructive.may_complete_partially());

        let non_destructive_ddl = non_destructive_ddl_snapshot("plan-1");
        assert!(non_destructive_ddl.requires_confirmation());
        assert!(non_destructive_ddl.may_complete_partially());
        assert!(!non_destructive_ddl.is_destructive());

        // 空快照没有任何可执行语句，不应弹确认。
        let mut empty = non_destructive_ddl_snapshot("plan-1");
        empty.statements.clear();
        empty.sql.clear();
        assert!(!empty.requires_confirmation());
    }

    fn compare_target() -> CompareTargetScope {
        CompareTargetScope {
            connection_id: "connection-1".to_string(),
            database: "database-1".to_string(),
            schema: None,
        }
    }

    fn assert_stale_plan_rejected(root: &Entity<SyncSqlExecutionTestRoot>, cx: &TestAppContext) {
        let (status, is_executing, logs) = root.read_with(cx, |root, cx| {
            (
                root.status.read(cx).clone(),
                *root.is_executing.read(cx),
                root.execution_log.read(cx).clone(),
            )
        });
        let expected = t!("Compare.sync_sql_plan_changed").to_string();
        assert_eq!(expected, status);
        assert!(!is_executing);
        assert_eq!(1, logs.len());
        assert!(logs[0].is_error);
        assert_eq!(expected, logs[0].message);
    }
}
