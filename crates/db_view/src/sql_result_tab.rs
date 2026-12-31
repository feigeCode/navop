// 2. 外部 crate 导入（按字母顺序）
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext, AsyncApp, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Icon, Sizable, Size, StyledExt,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    popover::Popover,
    progress::Progress,
    scroll::{ScrollableElement, Scrollbar, ScrollbarMode},
    spinner::Spinner,
    tab::{Tab, TabBar},
    v_flex,
};
use one_assets::IconName;
use one_core::tab_container::TabContainer;
use one_ui::edit_table::Column;
use smol::Timer;
use tracing::log::error;

use crate::sidebar::execution_history::ExecutionContext;
use crate::sidebar::execution_history_panel::ExecutionHistoryPanel;
use crate::table_data::cell_preview_host::CellPreviewHost;
use crate::table_data::data_grid::{DataGrid, DataGridConfig, DataGridUsage};
use ai_chat_view::AskAiButton;
use db::cache_manager::{GlobalNodeCache, SchemaInvalidationPlan, SchemaInvalidationScope};
use db::sql_editor::execution::SqlExecutionResultSource;
use one_core::connection_notifier::{ConnectionDataEvent, GlobalConnectionNotifier};
use one_core::gpui_tokio::Tokio;
use one_core::settings::AppSettings;
use parking_lot::Mutex;
// 3. 当前 crate 导入（按模块分组）
use db::{GlobalDbState, SqlErrorInfo, SqlResult, SqlSource};
use gpui_component::checkbox::Checkbox;
use rust_i18n::t;
use tokio_util::sync::CancellationToken;

// Structure to hold a single SQL result with its metadata
#[derive(Clone)]
pub struct SqlResultTab {
    pub sql: String,
    pub result: SqlResult,
    pub execution_time: String,
    pub rows_count: String,
    pub data_grid: Option<Entity<DataGrid>>,
    pub content: Option<Entity<CellPreviewHost>>,
    pub source: SqlExecutionResultSource,
}

/// 执行状态
#[derive(Clone, Debug, PartialEq)]
pub enum ExecutionState {
    Idle,
    Executing { current: usize, total: usize },
    Completed,
    Cancelled,
}

/// 语句列表项 - 用于虚拟滚动列表
#[derive(Clone)]
pub struct StatementListItem {
    pub sql: String,
    pub elapsed_ms: u128,
    pub is_error: bool,
    pub status_text: String,
    pub full_error_message: Option<String>,
    pub truncated_sql: Option<String>,
}

/// 语句列表数据
pub struct StatementListData {
    items: Vec<StatementListItem>,
    show_errors_only: bool,
    cached_filtered_items: Vec<StatementListItem>,
}

#[derive(Clone)]
struct ResultExecutionContext {
    connection_id: String,
    database: Option<String>,
    schema: Option<String>,
    session_id: Option<String>,
    database_type: one_core::storage::DatabaseType,
    source: SqlExecutionResultSource,
}

struct ResultsBatchUpdate {
    results: Vec<SqlResult>,
    current: usize,
    total: usize,
    execution: ResultExecutionContext,
    generation: u64,
}

struct ResultsBatchRender {
    results: Vec<SqlResult>,
    execution: ResultExecutionContext,
}

pub(crate) struct SessionSqlRun {
    pub sql: String,
    pub session_id: String,
    pub connection_id: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub database_type: one_core::storage::DatabaseType,
    pub schema_invalidation: SessionSchemaInvalidation,
    pub source: SqlExecutionResultSource,
    /// 会话连接丢失信号（Auto 粘性会话用）。执行返回连接级错误时置位，
    /// 编辑器下次执行前丢弃重建。`None` 表示调用方不关心（Manual 事务）。
    pub connection_lost: Option<Arc<AtomicBool>>,
}

#[derive(Clone)]
pub(crate) enum SessionSchemaInvalidation {
    Immediate,
    Deferred(Arc<Mutex<SchemaInvalidationPlan>>),
}

/// 按失效范围分类发射连接通知事件。
///
/// 数据级范围（TRUNCATE / 无 WHERE 的整表 DELETE）发 `TableDataCleared`，
/// 让打开的表数据网格重新拉取；结构级范围发 `SchemaChanged`，触发树/元数据
/// 刷新。与非流式执行路径（`emit_invalidation_scope_event`）保持同一语义。
pub(crate) fn emit_invalidation_events(
    cx: &mut AsyncApp,
    notifier: Option<&GlobalConnectionNotifier>,
    connection_id: &str,
    scopes: Vec<SchemaInvalidationScope>,
) {
    let Some(notifier) = notifier else {
        return;
    };
    let _ = cx.update(|cx| {
        notifier.0.update(cx, |_, cx| {
            for scope in scopes {
                if let (true, Some(table)) = (scope.data_only, scope.table.as_deref()) {
                    cx.emit(ConnectionDataEvent::TableDataCleared {
                        connection_id: connection_id.to_string(),
                        database: scope.database.clone(),
                        schema: scope.schema.clone(),
                        table: table.to_string(),
                    });
                } else {
                    cx.emit(ConnectionDataEvent::SchemaChanged {
                        connection_id: connection_id.to_string(),
                        database: scope.database.clone(),
                        schema: scope.schema.clone(),
                    });
                }
            }
        });
    });
}

impl StatementListData {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            show_errors_only: false,
            cached_filtered_items: Vec::new(),
        }
    }

    fn truncate_text(text: &str, max_length: usize, clean_whitespace: bool) -> String {
        let text = if clean_whitespace {
            text.replace('\n', " ").replace('\r', "")
        } else {
            text.to_string()
        };
        if text.chars().count() <= max_length {
            text
        } else {
            let truncated: String = text.chars().take(max_length).collect();
            format!("{}...", truncated)
        }
    }

    pub fn set_items(&mut self, results: &[SqlResult]) {
        self.items = results
            .iter()
            .map(|result| match result {
                SqlResult::Query(q) => StatementListItem {
                    sql: q.sql.clone(),
                    elapsed_ms: q.elapsed_ms,
                    is_error: false,
                    status_text: format!("{} rows", q.rows.len()),
                    full_error_message: None,
                    truncated_sql: Some(Self::truncate_text(&q.sql, 50, true)),
                },
                SqlResult::Exec(e) => StatementListItem {
                    sql: e.sql.clone(),
                    elapsed_ms: e.elapsed_ms,
                    is_error: false,
                    status_text: format!("{} rows affected", e.rows_affected),
                    full_error_message: None,
                    truncated_sql: Some(Self::truncate_text(&e.sql, 50, true)),
                },
                SqlResult::Error(e) => StatementListItem {
                    sql: e.sql.clone(),
                    elapsed_ms: 0,
                    is_error: true,
                    status_text: Self::truncate_text(&e.message, 50, false),
                    full_error_message: Some(e.message.clone()),
                    truncated_sql: Some(Self::truncate_text(&e.sql, 50, true)),
                },
            })
            .collect();
        self.invalidate_cache();
    }

    pub fn set_show_errors_only(&mut self, show_errors_only: bool) {
        self.show_errors_only = show_errors_only;
        self.invalidate_cache();
    }

    fn invalidate_cache(&mut self) {
        self.cached_filtered_items = self
            .items
            .iter()
            .filter(|item| !self.show_errors_only || item.is_error)
            .cloned()
            .collect();
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.cached_filtered_items.clear();
        self.show_errors_only = false;
    }

    pub fn filtered_items(&self) -> &[StatementListItem] {
        &self.cached_filtered_items
    }
}

#[derive(Clone)]
pub struct SqlResultTabContainer {
    pub result_tabs: Entity<Vec<SqlResultTab>>,
    pub active_result_tab: Entity<usize>,
    pub all_results: Entity<Vec<SqlResult>>,
    pub is_visible: Entity<bool>,
    pub execution_state: Entity<ExecutionState>,
    pub statement_list: Entity<StatementListData>,
    pub scroll_handle: UniformListScrollHandle,
    pub tab_scroll_handle: ScrollHandle,
    pub show_errors_only: Entity<bool>,
    pub total_elapsed_ms: Entity<f64>,
    /// 执行开始时间，用于实时更新运行时间
    pub execution_start: Entity<Option<Instant>>,
    execution_history: Entity<ExecutionHistoryPanel>,
    /// 停止计时器的标志
    timer_stop_flag: Arc<AtomicBool>,
    /// 当前执行的取消令牌
    execution_cancellation: Arc<Mutex<Option<CancellationToken>>>,
    /// 执行代次，用于阻止已取消任务覆盖后续查询状态
    execution_generation: Arc<AtomicU64>,
    pub(crate) tab_container: Option<Entity<TabContainer>>,
}

impl SqlResultTabContainer {
    pub(crate) fn new(
        execution_history: Entity<ExecutionHistoryPanel>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SqlResultTabContainer {
        let result_tabs = cx.new(|_| vec![]);
        let active_result_tab = cx.new(|_| 0);
        let all_results = cx.new(|_| vec![]);
        let is_visible = cx.new(|_| false);
        let execution_state = cx.new(|_| ExecutionState::Idle);
        let statement_list = cx.new(|_| StatementListData::new());
        let scroll_handle = UniformListScrollHandle::new();
        let tab_scroll_handle = ScrollHandle::new();
        let show_errors_only = cx.new(|_| false);
        let total_elapsed_ms = cx.new(|_| 0.0);
        let execution_start = cx.new(|_| None);
        let timer_stop_flag = Arc::new(AtomicBool::new(false));
        let execution_cancellation = Arc::new(Mutex::new(None));
        let execution_generation = Arc::new(AtomicU64::new(0));
        SqlResultTabContainer {
            result_tabs,
            active_result_tab,
            all_results,
            is_visible,
            execution_state,
            statement_list,
            scroll_handle,
            tab_scroll_handle,
            show_errors_only,
            total_elapsed_ms,
            execution_start,
            execution_history,
            timer_stop_flag,
            execution_cancellation,
            execution_generation,
            tab_container: None,
        }
    }
}

impl SqlResultTabContainer {
    fn begin_execution(&mut self) -> (u64, CancellationToken) {
        if let Some(cancellation) = self.execution_cancellation.lock().take() {
            cancellation.cancel();
        }
        let generation = self.execution_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let cancellation = CancellationToken::new();
        *self.execution_cancellation.lock() = Some(cancellation.clone());
        (generation, cancellation)
    }

    fn is_current_execution(&self, generation: u64) -> bool {
        self.execution_generation.load(Ordering::SeqCst) == generation
    }

    fn finish_execution(&self, generation: u64) {
        if self.is_current_execution(generation) {
            self.execution_cancellation.lock().take();
        }
    }

    /// 进入运行态：把结果面板切到“执行中”并强制可见，同时启动 100ms 计时任务。
    ///
    /// 计时任务让“运行时间”在结果返回前就持续走动，而不是等查询结束才显示耗时；
    /// 界面立即出现加载指示，避免大查询期间被误认为执行没有生效。
    fn enter_running_state(&mut self, started_at: Instant, cx: &mut App) {
        self.execution_start.update(cx, |start, cx| {
            *start = Some(started_at);
            cx.notify();
        });
        self.total_elapsed_ms.update(cx, |elapsed, cx| {
            *elapsed = 0.0;
            cx.notify();
        });
        self.execution_state.update(cx, |state, cx| {
            *state = ExecutionState::Executing {
                current: 0,
                total: 0,
            };
            cx.notify();
        });
        self.active_result_tab.update(cx, |active, cx| {
            *active = 0;
            cx.notify();
        });
        self.tab_scroll_handle.scroll_to_item(0);
        self.is_visible.update(cx, |visible, cx| {
            *visible = true;
            cx.notify();
        });

        // 停止之前的计时器
        self.timer_stop_flag.store(true, Ordering::SeqCst);
        // 创建新的停止标志
        let new_stop_flag = Arc::new(AtomicBool::new(false));
        self.timer_stop_flag = new_stop_flag.clone();

        // 启动定时器，每100ms更新运行时间
        let timer_self = self.clone();
        let timer_stop = new_stop_flag;
        cx.spawn(async move |cx: &mut AsyncApp| {
            loop {
                Timer::after(Duration::from_millis(100)).await;

                // 检查是否应该停止
                if timer_stop.load(Ordering::SeqCst) {
                    break;
                }

                // 更新运行时间
                let should_continue = cx.update(|cx| {
                    let start_time = timer_self.execution_start.read(cx);
                    if let Some(start) = *start_time {
                        let elapsed = start.elapsed().as_millis() as f64;
                        timer_self.total_elapsed_ms.update(cx, |ms, cx| {
                            *ms = elapsed;
                            cx.notify();
                        });
                        true
                    } else {
                        false
                    }
                });

                if !should_continue {
                    break;
                }
            }
        })
        .detach();
    }

    /// 用户已发起执行、SQL 尚未送出（建会话 / 建事务阶段）时的可见运行态。
    ///
    /// 首次连接或新建事务会话可能耗时数秒，这一段同样要有“正在运行”的指示，
    /// 否则用户会以为执行没生效。这里不清空上一轮结果：真正开始执行时才清，
    /// 会话建立失败时旧结果得以保留。
    ///
    /// 返回该次执行的代次，供 [`Self::end_run_pending`] 判断是否仍是同一次运行。
    pub fn begin_run_pending(&mut self, cx: &mut App) -> u64 {
        let (generation, _cancellation) = self.begin_execution();
        self.enter_running_state(Instant::now(), cx);
        generation
    }

    /// 建会话 / 建事务失败或被打断：撤下运行态，避免指示器卡在“运行中”。
    ///
    /// 只有代次仍然匹配（期间没有真正开始执行）时才撤下，防止误清正在跑的查询。
    pub fn end_run_pending(&mut self, generation: u64, cx: &mut App) {
        if !self.is_current_execution(generation) || !self.is_executing(cx) {
            return;
        }
        self.timer_stop_flag.store(true, Ordering::SeqCst);
        self.execution_start.update(cx, |start, cx| {
            *start = None;
            cx.notify();
        });
        self.execution_state.update(cx, |state, cx| {
            *state = ExecutionState::Idle;
            cx.notify();
        });
    }

    /// 取消当前 SQL 执行。返回是否确实存在运行中的任务。
    pub fn cancel_execution(&mut self, cx: &mut App) -> bool {
        if !self.is_executing(cx) {
            return false;
        }

        self.execution_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(cancellation) = self.execution_cancellation.lock().take() {
            cancellation.cancel();
        }
        self.timer_stop_flag.store(true, Ordering::SeqCst);

        let elapsed_ms = self
            .execution_start
            .read(cx)
            .as_ref()
            .map(|start| start.elapsed().as_millis() as f64);
        self.execution_start.update(cx, |start, cx| {
            *start = None;
            cx.notify();
        });
        self.execution_state.update(cx, |state, cx| {
            *state = ExecutionState::Cancelled;
            cx.notify();
        });
        if let Some(elapsed_ms) = elapsed_ms {
            self.total_elapsed_ms.update(cx, |elapsed, cx| {
                *elapsed = elapsed_ms;
                cx.notify();
            });
        }

        true
    }

    pub fn handle_run_query(
        &mut self,
        sql: String,
        source: SqlExecutionResultSource,
        connection_id: String,
        current_database_value: Option<String>,
        current_schema_value: Option<String>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        let clone_self = self.clone();
        let connection_id_clone = connection_id.clone();
        let database_clone = current_database_value.clone();
        let schema_clone = current_schema_value.clone();
        let (generation, cancellation) = self.begin_execution();

        self.clear_results(cx);
        // 记录执行开始时间
        let execution_start = Instant::now();
        self.enter_running_state(execution_start, cx);

        cx.spawn(async move |cx: &mut AsyncApp| {
            let (global_state, database_type, max_rows) = cx.update(|cx| {
                let global_state = cx.global::<GlobalDbState>();
                let config = global_state.get_config(&connection_id);
                let database_type = config
                    .map(|c| c.database_type)
                    .unwrap_or(one_core::storage::DatabaseType::MySQL);
                let sql_query_max_rows = AppSettings::current(cx).sql_query_max_rows;
                let max_rows = (sql_query_max_rows > 0).then_some(sql_query_max_rows as usize);
                (global_state.clone(), database_type, max_rows)
            });

            let exec_opts = db::ExecOptions {
                stop_on_error: false,
                max_rows,
                ..Default::default()
            };
            let mut rx = match global_state.execute_streaming_cancellable(
                cx,
                connection_id_clone.clone(),
                SqlSource::Script(sql.clone()),
                current_database_value,
                current_schema_value,
                Some(exec_opts),
                cancellation,
            ) {
                Ok(receiver) => receiver,
                Err(e) => {
                    error!("Error starting streaming execution: {:?}", e);
                    let error_message = e.to_string();
                    cx.update(|cx| {
                        if !clone_self.is_current_execution(generation) {
                            return;
                        }
                        clone_self.execution_history.update(cx, |history, cx| {
                            history.record_transport_error(
                                ExecutionContext {
                                    connection_id: connection_id_clone.clone(),
                                    database: database_clone.clone(),
                                    schema: schema_clone.clone(),
                                },
                                sql.clone(),
                                error_message,
                                cx,
                            );
                        });
                        // 停止计时器
                        clone_self.timer_stop_flag.store(true, Ordering::SeqCst);
                        // 清除开始时间
                        clone_self.execution_start.update(cx, |start, cx| {
                            *start = None;
                            cx.notify();
                        });
                        clone_self.execution_state.update(cx, |state, cx| {
                            *state = ExecutionState::Idle;
                            cx.notify();
                        });
                        clone_self.finish_execution(generation);
                    });
                    return None;
                }
            };
            let execution = ResultExecutionContext {
                connection_id: connection_id_clone.clone(),
                database: database_clone,
                schema: schema_clone,
                session_id: None,
                database_type,
                source,
            };

            let mut has_query_result = false;
            let mut first_query_index: Option<usize> = None;
            let mut query_count = 0usize;

            let mut pending_results: Vec<SqlResult> = Vec::new();
            let mut last_ui_update = std::time::Instant::now();
            const UI_UPDATE_INTERVAL_MS: u128 = 100;
            const BATCH_SIZE: usize = 50;

            loop {
                let progress = match rx.recv().await {
                    Some(p) => p,
                    None => break,
                };
                if !clone_self.is_current_execution(generation) {
                    return None;
                }

                let (current, total) = (progress.current, progress.total);
                let result = progress.result;

                let is_query = matches!(&result, SqlResult::Query(_));
                if is_query {
                    if first_query_index.is_none() {
                        first_query_index = Some(query_count);
                    }
                    has_query_result = true;
                    query_count += 1;
                }

                pending_results.push(result);

                let should_update_list = pending_results.len() >= BATCH_SIZE
                    || last_ui_update.elapsed().as_millis() >= UI_UPDATE_INTERVAL_MS;

                if should_update_list && !pending_results.is_empty() {
                    let results_to_send = std::mem::take(&mut pending_results);
                    clone_self.update_results_batch(
                        ResultsBatchUpdate {
                            results: results_to_send,
                            current,
                            total,
                            execution: execution.clone(),
                            generation,
                        },
                        cx,
                    );
                    last_ui_update = Instant::now();
                }
            }

            if !pending_results.is_empty() {
                let results_to_send = pending_results;
                cx.update(|cx| {
                    if !clone_self.is_current_execution(generation) {
                        return;
                    }
                    if let Some(window_id) = cx.active_window() {
                        if let Err(err) = cx.update_window(window_id, |_entity, window, cx| {
                            clone_self.add_streaming_results_batch(
                                ResultsBatchRender {
                                    results: results_to_send,
                                    execution,
                                },
                                window,
                                cx,
                            );
                        }) {
                            error!("Failed to update window after streaming: {:?}", err);
                        }
                    }
                });
            }

            // 最终状态更新
            let total_elapsed = execution_start.elapsed().as_secs_f64();
            cx.update(|cx| {
                if !clone_self.is_current_execution(generation) {
                    return;
                }
                // 停止计时器
                clone_self.timer_stop_flag.store(true, Ordering::SeqCst);

                // 清除开始时间
                clone_self.execution_start.update(cx, |start, cx| {
                    *start = None;
                    cx.notify();
                });

                clone_self.execution_state.update(cx, |state, cx| {
                    *state = ExecutionState::Completed;
                    cx.notify();
                });

                clone_self.total_elapsed_ms.update(cx, |t, cx| {
                    *t = total_elapsed * 1000.0;
                    cx.notify();
                });

                if has_query_result {
                    if let Some(idx) = first_query_index {
                        let active_idx = idx + 1;
                        clone_self.active_result_tab.update(cx, |active, cx| {
                            *active = active_idx;
                            cx.notify();
                        });
                        clone_self.tab_scroll_handle.scroll_to_item(active_idx);
                    }
                }
                clone_self.finish_execution(generation);
            });
            Some(())
        })
        .detach();
    }

    pub(crate) fn handle_run_query_with_session(&mut self, request: SessionSqlRun, cx: &mut App) {
        let clone_self = self.clone();
        let execution_start = Instant::now();
        let (generation, cancellation) = self.begin_execution();

        self.clear_results(cx);
        self.enter_running_state(execution_start, cx);

        cx.spawn(async move |cx: &mut AsyncApp| {
            let (global_state, max_rows, cache, notifier) = cx.update(|cx| {
                let global_state = cx.global::<GlobalDbState>().clone();
                let sql_query_max_rows = AppSettings::current(cx).sql_query_max_rows;
                let max_rows = (sql_query_max_rows > 0).then_some(sql_query_max_rows as usize);
                let cache = cx.try_global::<GlobalNodeCache>().cloned();
                let notifier = cx.try_global::<GlobalConnectionNotifier>().cloned();
                (global_state, max_rows, cache, notifier)
            });
            let exec_opts = db::ExecOptions {
                stop_on_error: false,
                max_rows,
                // 粘性会话（`connection_lost` 为 Some）允许 db 层在“语句根本没发出去”
                // 的断连上就地重连并重试一次；Manual 事务不重试，新连接没有事务上下文。
                reconnect_on_lost_connection: request.connection_lost.is_some(),
                ..Default::default()
            };
            let session_id = request.session_id.clone();
            let sql = request.sql.clone();
            let execution_state = global_state.clone();
            let mut execution_task = Tokio::spawn_result(cx, async move {
                Ok(execution_state
                    .execute_session(session_id, sql, Some(exec_opts))
                    .await)
            });
            let execution_result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => None,
                result = &mut execution_task => Some(result),
            };
            let Some(execution_result) = execution_result else {
                // Dropping the GPUI task aborts the Tokio execution future and
                // releases its session guard. The editor owns session close;
                // close waits for that guard before disconnecting the driver.
                drop(execution_task);
                return None;
            };
            let execution_result = execution_result.unwrap_or_else(Err);
            let results = match execution_result {
                Ok(results) => {
                    // 驱动把断连包成 `Ok(vec![SqlResult::Error])`（PostgreSQL、MySQL 都是），
                    // 这不是 Err 但连接确实已经死了：同样置位信号，让持有方下次执行前
                    // 重建会话，而不是一直复用死连接反复报 `connection closed`。
                    if let Some(flag) = request.connection_lost.as_ref() {
                        if results.iter().any(SqlResult::looks_like_connection_lost) {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                    results
                }
                Err(error) => {
                    // 连接级失败（断连/会话丢失）：置位信号，粘性会话持有方
                    // 下次执行前重建；Manual 事务无信号，行为不变。
                    if let Some(flag) = request.connection_lost.as_ref() {
                        flag.store(true, Ordering::SeqCst);
                    }
                    vec![SqlResult::Error(SqlErrorInfo {
                        sql: request.sql.clone(),
                        message: error.to_string(),
                    })]
                }
            };
            if let Some(cache) = cache {
                let mut plan = SchemaInvalidationPlan::default();
                for result in &results {
                    let sql = match result {
                        SqlResult::Query(result) => Some(result.sql.as_str()),
                        SqlResult::Exec(result) => Some(result.sql.as_str()),
                        SqlResult::Error(_) => None,
                    };
                    if let Some(sql) = sql.filter(|sql| !sql.trim().is_empty()) {
                        plan.merge(global_state.plan_sql_cache_invalidation(
                            &cache,
                            &request.connection_id,
                            sql,
                            request.database.as_deref(),
                            request.schema.as_deref(),
                        ));
                    }
                }
                match &request.schema_invalidation {
                    SessionSchemaInvalidation::Immediate => {
                        // 缓存失效会删除文件缓存（tokio::fs），必须在应用 Tokio
                        // 运行时上轮询；前台 executor 没有运行时上下文会 panic。
                        let scopes = global_state
                            .apply_sql_cache_invalidation_plan_on_runtime(
                                cx,
                                cache.clone(),
                                request.connection_id.clone(),
                                plan,
                            )
                            .await;
                        emit_invalidation_events(
                            cx,
                            notifier.as_ref(),
                            &request.connection_id,
                            scopes,
                        );
                    }
                    SessionSchemaInvalidation::Deferred(pending) => {
                        pending.lock().merge(plan);
                    }
                }
            }
            let has_query_result = results
                .iter()
                .any(|result| matches!(result, SqlResult::Query(_)));
            let total_elapsed = execution_start.elapsed().as_secs_f64();
            let execution = ResultExecutionContext {
                connection_id: request.connection_id,
                database: request.database,
                schema: request.schema,
                session_id: Some(request.session_id),
                database_type: request.database_type,
                source: request.source,
            };

            cx.update(|cx| {
                if !clone_self.is_current_execution(generation) {
                    return;
                }
                if let Some(window_id) = cx.active_window() {
                    if let Err(err) = cx.update_window(window_id, |_entity, window, cx| {
                        clone_self.add_streaming_results_batch(
                            ResultsBatchRender { results, execution },
                            window,
                            cx,
                        );
                    }) {
                        error!("Failed to update manual transaction results: {:?}", err);
                    }
                }

                clone_self.execution_start.update(cx, |start, cx| {
                    *start = None;
                    cx.notify();
                });
                clone_self.execution_state.update(cx, |state, cx| {
                    *state = ExecutionState::Completed;
                    cx.notify();
                });
                clone_self.total_elapsed_ms.update(cx, |time, cx| {
                    *time = total_elapsed * 1000.0;
                    cx.notify();
                });
                if has_query_result {
                    clone_self.active_result_tab.update(cx, |active, cx| {
                        *active = 1;
                        cx.notify();
                    });
                    clone_self.tab_scroll_handle.scroll_to_item(1);
                }
                clone_self.finish_execution(generation);
            });
            Some(())
        })
        .detach();
    }

    fn clear_results(&mut self, cx: &mut App) {
        self.result_tabs.update(cx, |tabs, cx| {
            tabs.clear();
            cx.notify();
        });
        self.all_results.update(cx, |results, cx| {
            results.clear();
            cx.notify();
        });
        self.statement_list.update(cx, |list, cx| {
            list.clear();
            cx.notify();
        });
        self.total_elapsed_ms.update(cx, |t, cx| {
            *t = 0.0;
            cx.notify();
        });
        self.show_errors_only.update(cx, |s, cx| {
            *s = false;
            cx.notify();
        });
    }

    /// Release result data when the owning SQL editor is closed. Detached tasks may
    /// still hold this container, so hiding the editor alone is not sufficient.
    pub(crate) fn release_results(&mut self, cx: &mut App) {
        if !self.cancel_execution(cx) {
            self.execution_generation.fetch_add(1, Ordering::SeqCst);
            if let Some(cancellation) = self.execution_cancellation.lock().take() {
                cancellation.cancel();
            }
            self.timer_stop_flag.store(true, Ordering::SeqCst);
        }
        self.clear_results(cx);
        self.hide(cx);
    }

    fn update_results_batch(&self, update: ResultsBatchUpdate, cx: &mut AsyncApp) {
        cx.update(|cx| {
            if !self.is_current_execution(update.generation) {
                return;
            }
            if let Some(window_id) = cx.active_window() {
                if let Err(err) = cx.update_window(window_id, |_entity, window, cx| {
                    self.execution_state.update(cx, |state, cx| {
                        *state = ExecutionState::Executing {
                            current: update.current,
                            total: update.total,
                        };
                        cx.notify();
                    });

                    self.add_streaming_results_batch(
                        ResultsBatchRender {
                            results: update.results,
                            execution: update.execution,
                        },
                        window,
                        cx,
                    );
                }) {
                    error!("Failed to update window during batch update: {:?}", err);
                }
            }
        });
    }

    /// 批量添加streaming结果并滚动到最新位置
    fn add_streaming_results_batch(
        &self,
        batch: ResultsBatchRender,
        _window: &mut Window,
        cx: &mut App,
    ) {
        let ResultsBatchRender { results, execution } = batch;
        let ResultExecutionContext {
            connection_id,
            database,
            schema,
            session_id,
            database_type,
            source,
        } = execution;
        self.execution_history.update(cx, |history, cx| {
            history.record_sql_results(
                ExecutionContext {
                    connection_id: connection_id.clone(),
                    database: database.clone(),
                    schema: schema.clone(),
                },
                &results,
                cx,
            );
        });
        let mut new_all_results = Vec::new();
        let mut new_tabs = Vec::new();

        let global_state = cx.global::<GlobalDbState>().clone();
        let plugin = global_state.db_manager.get_plugin(&database_type).ok();
        let db_name = database.as_ref().map_or(String::new(), |s| s.clone());

        for result in results {
            new_all_results.push(result.clone());

            if let SqlResult::Query(query_result) = result {
                let analysis = if let Some(ref plugin) = plugin {
                    plugin.analyze_select_query(&query_result.sql)
                } else {
                    db::SelectQueryAnalysis::default()
                };
                let editable = analysis.editable;
                let table_name = analysis.table_name.unwrap_or_default();

                let mut config = DataGridConfig::new(
                    db_name.clone(),
                    table_name.clone(),
                    &connection_id,
                    database_type.clone(),
                )
                .editable(editable)
                .schema_metadata_safe(analysis.schema_metadata_safe)
                .show_toolbar(true)
                .usage(DataGridUsage::SqlResult)
                .rows_count(query_result.rows.len())
                .execution_time(query_result.elapsed_ms)
                .sql(query_result.sql.clone());
                if let Some(schema) = schema.clone() {
                    config = config.with_schema(schema);
                }
                if let Some(session_id) = session_id.clone() {
                    config = config.with_session_id(session_id);
                }

                let data_grid = cx.new(|cx| DataGrid::new(config, None, _window, cx));
                data_grid.update(cx, |grid, _| {
                    grid.tab_container = self.tab_container.clone()
                });
                let content = cx.new(|cx| CellPreviewHost::new(data_grid.clone(), _window, cx));

                let columns = query_result
                    .columns
                    .iter()
                    .map(|h| Column::new(h.clone(), h.clone()))
                    .collect();
                let rows: Vec<Vec<Option<String>>> = query_result
                    .rows
                    .iter()
                    .map(|row| row.iter().cloned().collect())
                    .collect();

                data_grid.update(cx, |this, cx| {
                    this.update_data_with_typed_batch(
                        columns,
                        rows,
                        vec![],
                        query_result.binary_cells.clone(),
                        query_result.typed_batch.clone(),
                        cx,
                    );
                    this.set_sql_result_column_meta(query_result.column_meta.clone(), cx);
                    this.load_column_meta_for_sql_result(cx);
                    this.load_sql_result_column_comments(cx);
                });

                if editable
                    && database_type == one_core::storage::DatabaseType::ClickHouse
                    && !table_name.is_empty()
                {
                    let global_state = global_state.clone();
                    let connection_id = connection_id.clone();
                    let database_name = db_name.clone();
                    let table_name = table_name.clone();
                    let expected_generation = data_grid.read(cx).current_data_generation();
                    let data_grid = data_grid.downgrade();
                    cx.spawn(async move |cx: &mut AsyncApp| {
                        let result = global_state
                            .list_views_view(cx, connection_id, database_name)
                            .await;
                        let table_name = table_name
                            .split('.')
                            .next_back()
                            .unwrap_or(&table_name)
                            .to_string();
                        let is_view = result
                            .ok()
                            .map(|view| {
                                view.rows.iter().any(|row| {
                                    row.first().map(|name| name == &table_name).unwrap_or(false)
                                })
                            })
                            .unwrap_or(false);
                        if is_view {
                            cx.update(|cx| {
                                let Some(data_grid) = data_grid.upgrade() else {
                                    return;
                                };
                                data_grid.update(cx, |grid, cx| {
                                    if grid.is_data_generation_current(expected_generation) {
                                        grid.set_editable(false, cx);
                                    }
                                });
                            });
                        }
                    })
                    .detach();
                }

                let tab = SqlResultTab {
                    sql: query_result.sql.clone(),
                    result: SqlResult::Query(query_result.clone()),
                    execution_time: format!("{}ms", query_result.elapsed_ms),
                    rows_count: format!("{} rows", query_result.rows.len()),
                    data_grid: Some(data_grid),
                    content: Some(content),
                    source,
                };

                new_tabs.push(tab);
            }
        }

        self.all_results.update(cx, |all_results, _cx| {
            all_results.extend(new_all_results);
        });

        self.result_tabs.update(cx, |tabs, _cx| {
            tabs.extend(new_tabs);
        });

        let all_results_for_update: Vec<SqlResult> = self.all_results.read(cx).clone();
        let statement_list = self.statement_list.clone();
        statement_list.update(cx, |list, cx| {
            list.set_items(&all_results_for_update);
            cx.notify();
        });
        self.scroll_handle.scroll_to_bottom();
    }

    /// 切换结果面板的显示/隐藏状态
    pub fn toggle_visibility(&mut self, cx: &mut App) {
        self.is_visible.update(cx, |visible, cx| {
            *visible = !*visible;
            cx.notify();
        });
    }

    /// 显示结果面板
    pub fn show(&mut self, cx: &mut App) {
        self.is_visible.update(cx, |visible, cx| {
            *visible = true;
            cx.notify();
        });
    }

    /// 隐藏结果面板
    pub fn hide(&mut self, cx: &mut App) {
        self.is_visible.update(cx, |visible, cx| {
            *visible = false;
            cx.notify();
        });
    }

    /// 检查是否有结果数据
    pub fn has_results(&self, cx: &App) -> bool {
        !self.all_results.read(cx).is_empty()
    }

    /// 检查面板是否可见
    pub fn is_visible(&self, cx: &App) -> bool {
        *self.is_visible.read(cx)
    }

    /// 检查是否正在执行查询
    pub fn is_executing(&self, cx: &App) -> bool {
        matches!(
            *self.execution_state.read(cx),
            ExecutionState::Executing { .. }
        )
    }

    fn render_stats_row(
        &self,
        all_results: &[SqlResult],
        success_count: usize,
        error_count: usize,
        total_elapsed_ms: f64,
        show_errors_only: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let clone_self = self.clone();
        h_flex()
            .w_full()
            .px_4()
            .py_3()
            .gap_4()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .min_w_0()
                    .gap_6()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlResultTab.processed_queries_label")),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_semibold()
                                    .child(format!("{}", all_results.len())),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlResultTab.success_label")),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_semibold()
                                    .text_color(cx.theme().success)
                                    .child(format!("{}", success_count)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlResultTab.error_label")),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_semibold()
                                    .text_color(cx.theme().danger)
                                    .child(format!("{}", error_count)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlResultTab.execution_time_label")),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_semibold()
                                    .child(format!("{:.3}s", total_elapsed_ms / 1000.0)),
                            ),
                    ),
            )
            .child(
                h_flex().flex_shrink_0().gap_2().items_center().child(
                    Checkbox::new("show-errors-only")
                        .label(t!("SqlResultTab.show_errors_only").to_string())
                        .checked(show_errors_only)
                        .on_click({
                            let container = clone_self.clone();
                            move |checked, _, cx| {
                                container.show_errors_only.update(cx, |s, cx| {
                                    *s = *checked;
                                    cx.notify();
                                });
                                container.statement_list.update(cx, |list, cx| {
                                    list.set_show_errors_only(*checked);
                                    cx.notify();
                                });
                            }
                        }),
                ),
            )
    }

    fn render_progress_bar(
        &self,
        is_executing: bool,
        current: usize,
        total: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        if !is_executing {
            return div();
        }

        // 当查询执行中但尚未解析出总数时，显示不确定状态的加载指示器
        if total == 0 {
            return div().px_4().py_2().child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Spinner::new().with_size(Size::Small))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("SqlResultTab.parsing_and_executing")),
                    ),
            );
        }

        let progress_percent = (current as f32 / total as f32) * 100.0;
        div().px_4().child(
            Progress::new("query-progress")
                .h(px(4.))
                .value(progress_percent),
        )
    }

    fn render_table_header(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .px_4()
            .py_2()
            .gap_4()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .w(px(300.))
                    .flex_shrink_0()
                    .text_sm()
                    .font_semibold()
                    .child(t!("SqlResultTab.query_header")),
            )
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .font_semibold()
                    .child(t!("SqlResultTab.message_header")),
            )
            .child(
                div()
                    .w(px(80.))
                    .flex_shrink_0()
                    .text_sm()
                    .font_semibold()
                    .child(t!("SqlResultTab.execution_time_header")),
            )
    }

    fn render_statement_list(
        &self,
        filtered_items: Vec<StatementListItem>,
        is_executing: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let item_count = filtered_items.len();

        // 当执行中且列表为空时，显示加载占位符
        if is_executing && item_count == 0 {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px_4()
                .py_8()
                .child(
                    v_flex()
                        .items_center()
                        .justify_center()
                        .gap_4()
                        .child(Spinner::new().with_size(Size::Large))
                        .child(
                            div()
                                .text_base()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("SqlResultTab.query_executing_wait")),
                        ),
                )
                .into_any_element();
        }

        div()
            .id("statement-list-container")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .relative()
            .child(
                div()
                    .id("statement-list-viewport")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .size_full()
                    .overflow_scroll()
                    .px_4()
                    .child(self.render_statement_list_content(item_count, cx)),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(px(16.))
                    .child(Scrollbar::vertical(&self.scroll_handle).mode(ScrollbarMode::Always)),
            )
            .into_any_element()
    }

    fn render_statement_list_content(
        &self,
        item_count: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div().size_full().min_h_0().min_w_0().child(
            uniform_list(
                "statement-list",
                item_count,
                cx.processor(
                    move |view: &mut Self, visible_range: Range<usize>, _window, cx| {
                        let items = view.statement_list.read(cx).filtered_items().to_vec();
                        visible_range
                            .into_iter()
                            .filter_map(|idx| {
                                items.get(idx).map(|item| {
                                    let status_color = if item.is_error {
                                        cx.theme().danger
                                    } else {
                                        cx.theme().success
                                    };
                                    let sql_display =
                                        item.truncated_sql.as_ref().cloned().unwrap_or_else(|| {
                                            item.sql.replace('\n', " ").replace('\r', "")
                                        });

                                    h_flex()
                                        .id(("statement-item", idx))
                                        .w_full()
                                        .h(px(40.))
                                        .items_center()
                                        .gap_4()
                                        .border_b_1()
                                        .border_color(cx.theme().border)
                                        .hover(|this| this.bg(cx.theme().muted))
                                        .child(Self::render_sql_column(
                                            item,
                                            sql_display,
                                            status_color,
                                            idx,
                                            cx,
                                        ))
                                        .child(view.render_message_column(
                                            item,
                                            status_color,
                                            idx,
                                            cx,
                                        ))
                                        .child(
                                            div()
                                                .w(px(80.))
                                                .flex_shrink_0()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "{:.3}s",
                                                    item.elapsed_ms as f64 / 1000.0
                                                )),
                                        )
                                })
                            })
                            .collect()
                    },
                ),
            )
            .size_full()
            .track_scroll(&self.scroll_handle),
        )
    }

    fn render_sql_column(
        item: &StatementListItem,
        sql_display: String,
        status_color: gpui::Hsla,
        idx: usize,
        _cx: &Context<Self>,
    ) -> impl IntoElement {
        if item.truncated_sql.is_some() && item.sql.len() > 50 {
            let full_sql = item.sql.clone();
            Popover::new(("sql-popover", idx))
                .trigger(
                    Button::new(("sql-btn", idx))
                        .ghost()
                        .with_size(Size::XSmall)
                        .w(px(300.))
                        .flex_shrink_0()
                        .justify_start()
                        .text_sm()
                        .text_color(status_color)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(sql_display),
                )
                .content(move |_state, _window, _cx| {
                    Self::render_sql_popover_content(full_sql.clone(), idx)
                })
                .max_w(px(600.))
                .into_any_element()
        } else {
            div()
                .w(px(300.))
                .flex_shrink_0()
                .text_sm()
                .text_color(status_color)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(sql_display)
                .into_any_element()
        }
    }

    fn render_sql_popover_content(full_sql: String, idx: usize) -> impl IntoElement {
        let sql_for_copy = full_sql.clone();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(IconName::File).with_size(Size::Small))
                            .child(t!("SqlResultTab.sql_statement")),
                    )
                    .child(Clipboard::new(("copy-sql", idx)).value(sql_for_copy)),
            )
            .child(
                div()
                    .max_w(px(500.))
                    .max_h(px(200.))
                    .overflow_y_scrollbar()
                    .text_sm()
                    .child(full_sql),
            )
    }

    fn render_message_column(
        &self,
        item: &StatementListItem,
        status_color: gpui::Hsla,
        idx: usize,
        _cx: &Context<Self>,
    ) -> impl IntoElement {
        if item.is_error
            && let Some(error_msg) = item.full_error_message.as_ref()
        {
            let error_msg = error_msg.clone();
            let sql = item.sql.clone();

            Popover::new(("error-popover", idx))
                .trigger(
                    Button::new(("error-btn", idx))
                        .ghost()
                        .with_size(Size::XSmall)
                        .flex_1()
                        .min_w(px(0.))
                        .justify_start()
                        .text_sm()
                        .text_color(status_color)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(item.status_text.clone()),
                )
                .content(move |_state, _window, _cx| {
                    Self::render_error_popover_content(error_msg.clone(), sql.clone(), idx)
                })
                .max_w(px(400.))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .text_sm()
                .text_color(status_color)
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(item.status_text.clone())
                .into_any_element()
        }
    }

    fn render_error_popover_content(
        error_msg: String,
        sql: String,
        idx: usize,
    ) -> impl IntoElement {
        let error_for_copy = error_msg.clone();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(IconName::TriangleAlert).with_size(Size::Small))
                            .child(t!("SqlResultTab.error_info")),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Clipboard::new(("copy-error", idx)).value(error_for_copy))
                            .child(
                                AskAiButton::new(
                                    format!("ask-ai-error-{}", idx),
                                    sql,
                                    error_msg.clone(),
                                )
                                .with_size(Size::XSmall),
                            ),
                    ),
            )
            .child(
                div()
                    .max_w(px(400.))
                    .max_h(px(200.))
                    .overflow_y_scrollbar()
                    .text_sm()
                    .child(error_msg),
            )
    }

    fn render_summary_panel(
        &self,
        all_results: &[SqlResult],
        execution_state: ExecutionState,
        show_errors_only: bool,
        total_elapsed_ms: f64,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let filtered_items: Vec<StatementListItem> =
            self.statement_list.read(cx).filtered_items().to_vec();

        let mut success_count = 0;
        let mut error_count = 0;
        for result in all_results.iter() {
            match result {
                SqlResult::Query(_) | SqlResult::Exec(_) => success_count += 1,
                SqlResult::Error(_) => error_count += 1,
            }
        }

        let is_executing = matches!(execution_state, ExecutionState::Executing { .. });
        let (current, total) = match &execution_state {
            ExecutionState::Executing { current, total } => (*current, *total),
            _ => (0, 0),
        };

        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .overflow_hidden()
            .child(
                v_flex()
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    .child(self.render_stats_row(
                        all_results,
                        success_count,
                        error_count,
                        total_elapsed_ms,
                        show_errors_only,
                        cx,
                    ))
                    .child(self.render_progress_bar(is_executing, current, total, cx))
                    .child(self.render_table_header(cx))
                    .child(self.render_statement_list(filtered_items, is_executing, cx)),
            )
    }

    fn render_result_tab(&self, active_idx: usize, cx: &Context<Self>) -> impl IntoElement {
        let query_tabs = self.result_tabs.read(cx);
        query_tabs
            .get(active_idx - 1)
            .and_then(|tab| tab.content.as_ref())
            .map(|content| {
                div()
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    .child(content.clone())
                    .into_any_element()
            })
            .unwrap_or_else(|| {
                div()
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    .flex_1()
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .into_any_element()
            })
    }
}

impl Render for SqlResultTabContainer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let clone_self = self.clone();
        let query_tabs = self.result_tabs.read(cx);
        let all_results = self.all_results.read(cx);
        let active_idx = *self.active_result_tab.read(cx);
        let execution_state = self.execution_state.read(cx).clone();
        let show_errors_only = *self.show_errors_only.read(cx);
        let total_elapsed_ms = *self.total_elapsed_ms.read(cx);

        v_flex()
            .size_full()
            .gap_0()
            .child(
                div()
                    .w_full()
                    .relative()
                    .bg(cx.theme().background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        TabBar::new("result-tabs")
                            .p_2()
                            .w_full()
                            .underline()
                            .justify_center()
                            .with_size(Size::Small)
                            .track_scroll(&self.tab_scroll_handle)
                            .selected_index(active_idx)
                            .menu(true)
                            .on_click({
                                let clone_self = clone_self.clone();
                                move |ix: &usize, _w, cx| {
                                    clone_self.active_result_tab.update(cx, |active, cx| {
                                        *active = *ix;
                                        cx.notify();
                                    });
                                    clone_self.tab_scroll_handle.scroll_to_item(*ix);
                                }
                            })
                            .child(
                                Tab::new().label(match &execution_state {
                                    ExecutionState::Executing { current, total } => t!(
                                        "SqlResultTab.summary_with_counts",
                                        current = current,
                                        total = total
                                    )
                                    .to_string(),
                                    _ => t!("SqlResultTab.summary").to_string(),
                                }),
                            )
                            .children({
                                let mut tabs = vec![];
                                for idx in 0..query_tabs.len() {
                                    tabs.push(Tab::new().label(
                                        t!("SqlResultTab.result_tab", index = idx + 1).to_string(),
                                    ))
                                }
                                tabs
                            })
                            .suffix(
                                Button::new("close-results")
                                    .with_size(Size::Small)
                                    .ghost()
                                    .icon(IconName::Close)
                                    .tooltip(t!("SqlResultTab.hide_results_panel").to_string())
                                    .on_click({
                                        let close_self = clone_self.clone();
                                        move |_, _, cx| {
                                            close_self.clone().hide(cx);
                                        }
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .id("sql-result-content")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(if active_idx == 0 {
                        self.render_summary_panel(
                            all_results,
                            execution_state,
                            show_errors_only,
                            total_elapsed_ms,
                            cx,
                        )
                        .into_any_element()
                    } else {
                        self.render_result_tab(active_idx, cx).into_any_element()
                    }),
            )
    }
}
