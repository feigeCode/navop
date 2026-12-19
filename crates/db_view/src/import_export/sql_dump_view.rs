use gpui::{
    App, AppContext, ClickEvent, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, Styled, Task, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::{
    ActiveTheme, Disableable, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    v_flex, v_virtual_list,
};
use std::rc::Rc;

use crate::db_tree_view::SqlDumpMode;
use crate::import_export::sql_dump_target::sql_dump_filename;
use db::{
    DEFAULT_ROWS_PER_INSERT_STATEMENT, DataFormat, ExportConfig, ExportProgressEvent,
    GlobalDbState, normalize_rows_per_statement,
};
use one_core::settings::AppSettings;
use one_core::storage::DatabaseType;
use rust_i18n::t;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// 「每条语句的数据行数」输入框宽度。
const ROWS_PER_STATEMENT_INPUT_WIDTH: f32 = 120.0;

#[derive(Debug, Clone)]
struct LogEntry {
    table: String,
    message: String,
}

pub struct SqlDumpView {
    connection_id: String,
    server_info: String,
    database: String,
    schema: Option<String>,
    table: Option<String>,
    output_path: PathBuf,
    mode: SqlDumpMode,
    supports_multi_row_values: bool,
    /// 每一条 INSERT 语句合并的数据行数，默认取上次导出时使用的值。
    rows_per_statement: Entity<InputState>,
    /// 结构导出时先写 `DROP TABLE IF EXISTS`，便于导出脚本重复导入同一个库。
    drop_tables: bool,

    logs: Entity<Vec<LogEntry>>,
    scroll_handle: VirtualListScrollHandle,

    processed_records: Entity<u64>,
    error_count: Entity<u32>,
    transferred_records: Entity<u64>,
    elapsed_time: Entity<String>,
    progress: Entity<f32>,

    is_running: Entity<bool>,
    is_finished: Entity<bool>,
    /// 用户已点击取消、任务尚未收尾：按钮显示「取消中…」并禁用，避免重复触发。
    is_cancelling: Entity<bool>,
    /// 当前转储任务与取消令牌；关窗或点击取消时先触发令牌再丢弃任务。
    dump_task: Option<Task<()>>,
    cancellation: Option<CancellationToken>,
    start_time: Option<Instant>,

    focus_handle: FocusHandle,
}

pub struct SqlDumpViewParams {
    pub connection_id: String,
    pub server_info: String,
    pub database: String,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub output_path: PathBuf,
    pub mode: SqlDumpMode,
    pub database_type: DatabaseType,
}

impl SqlDumpView {
    pub fn new(params: SqlDumpViewParams, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let supports_multi_row_values = cx
            .try_global::<GlobalDbState>()
            .and_then(|state| state.get_plugin(&params.database_type).ok())
            .is_some_and(|plugin| plugin.capabilities().supports_multi_row_values);
        let saved_rows_per_statement = AppSettings::current(cx).sql_export_rows_per_statement;
        let rows_per_statement = if supports_multi_row_values {
            normalize_rows_per_statement(saved_rows_per_statement)
        } else {
            1
        };
        let view = cx.new(|cx| {
            let view = Self {
                connection_id: params.connection_id,
                server_info: params.server_info,
                database: params.database,
                schema: params.schema,
                table: params.table,
                output_path: params.output_path,
                mode: params.mode,
                supports_multi_row_values,
                rows_per_statement: cx.new(|cx| {
                    InputState::new(window, cx).default_value(rows_per_statement.to_string())
                }),
                drop_tables: false,

                logs: cx.new(|_| Vec::new()),
                scroll_handle: VirtualListScrollHandle::new(),

                processed_records: cx.new(|_| 0),
                error_count: cx.new(|_| 0),
                transferred_records: cx.new(|_| 0),
                elapsed_time: cx.new(|_| "0.00s".to_string()),
                progress: cx.new(|_| 0.0),

                is_running: cx.new(|_| false),
                is_finished: cx.new(|_| false),
                is_cancelling: cx.new(|_| false),
                dump_task: None,
                cancellation: None,
                start_time: None,

                focus_handle: cx.focus_handle(),
            };
            // 弹窗被直接关闭时取消仍在运行的转储，避免任务在后台脱离界面继续执行。
            cx.on_release(|view: &mut Self, _cx: &mut App| {
                view.cancel_dump_on_release();
            })
            .detach();
            view
        });
        view
    }

    /// 解析「每条语句的数据行数」：空白或非法输入回落到默认值，其余规整到
    /// 受支持区间。返回本次真正生效的值。
    fn resolve_rows_per_statement(input: &str) -> usize {
        let parsed = input
            .trim()
            .parse::<usize>()
            .unwrap_or(DEFAULT_ROWS_PER_INSERT_STATEMENT);
        normalize_rows_per_statement(parsed)
    }

    /// 仅导出数据时才需要「每条语句的数据行数」。
    fn shows_rows_per_statement(mode: SqlDumpMode) -> bool {
        mode.includes_data()
    }

    /// 「覆盖同名表」只影响结构导出：数据导出不会创建对象。
    fn shows_drop_tables(mode: SqlDumpMode) -> bool {
        !matches!(mode, SqlDumpMode::DataOnly)
    }

    fn add_log(
        cx: &gpui::AsyncApp,
        logs: &Entity<Vec<LogEntry>>,
        scroll_handle: &VirtualListScrollHandle,
        table: String,
        message: String,
    ) {
        let logs_clone = logs.clone();
        let scroll_handle_clone = scroll_handle.clone();
        let _ = cx.update(|cx| {
            logs_clone.update(cx, |l, cx| {
                l.push(LogEntry { table, message });
                cx.notify();
            });
            scroll_handle_clone.scroll_to_bottom();
        });
    }

    fn append_dump_chunk(path: &Path, data: &str, file_created: &mut bool) -> std::io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }

        if *file_created {
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)?
                .write_all(data.as_bytes())
        } else {
            std::fs::write(path, data)?;
            *file_created = true;
            Ok(())
        }
    }

    fn should_show_start_button(is_running: bool) -> bool {
        !is_running
    }

    fn start_dump(&mut self, window: &mut Window, cx: &mut App) {
        if *self.is_running.read(cx) {
            return;
        }

        let rows_input = self.rows_per_statement.read(cx).value().to_string();
        let rows_per_statement = if self.supports_multi_row_values {
            Self::resolve_rows_per_statement(&rows_input)
        } else {
            1
        };
        // 把规整后的值回写输入框：界面上显示的就是本次导出真正生效的值。
        if rows_input != rows_per_statement.to_string() {
            let normalized = rows_per_statement.to_string();
            self.rows_per_statement
                .update(cx, |input, cx| input.set_value(normalized, window, cx));
        }
        if self.supports_multi_row_values {
            AppSettings::update_and_save(cx, |settings| {
                settings.sql_export_rows_per_statement = rows_per_statement;
            });
        }

        let drop_tables = self.drop_tables;

        self.is_running.update(cx, |r, cx| {
            *r = true;
            cx.notify();
        });
        self.is_finished.update(cx, |f, cx| {
            *f = false;
            cx.notify();
        });
        self.is_cancelling.update(cx, |c, cx| {
            *c = false;
            cx.notify();
        });
        let cancellation = CancellationToken::new();
        self.cancellation = Some(cancellation.clone());

        self.start_time = Some(Instant::now());

        let global_state = cx.global::<GlobalDbState>().clone();
        let connection_id = self.connection_id.clone();
        let database = self.database.clone();
        let schema = self.schema.clone();
        let single_table = self.table.clone();
        let output_path = self.output_path.clone();
        let mode = self.mode;

        let logs = self.logs.clone();
        let scroll_handle = self.scroll_handle.clone();
        let processed_records = self.processed_records.clone();
        let error_count = self.error_count.clone();
        let transferred_records = self.transferred_records.clone();
        let elapsed_time = self.elapsed_time.clone();
        let progress = self.progress.clone();
        let is_running = self.is_running.clone();
        let is_finished = self.is_finished.clone();
        let is_cancelling = self.is_cancelling.clone();
        let start_time = self.start_time;

        let now = chrono::Local::now();
        let datetime_str = now.format("%Y-%m-%d_%H-%M-%S").to_string();
        let filename = sql_dump_filename(
            &database,
            schema.as_deref(),
            single_table.as_deref(),
            &datetime_str,
        );
        let full_path = output_path.join(&filename);

        let dump_task = cx.spawn(async move |mut cx| {
            let tables = if let Some(table) = single_table {
                Self::add_log(
                    &cx,
                    &logs,
                    &scroll_handle,
                    "".to_string(),
                    t!("SqlDump.export_table", table = table).to_string(),
                );
                vec![table]
            } else {
                Self::add_log(
                    &cx,
                    &logs,
                    &scroll_handle,
                    "".to_string(),
                    t!("SqlDump.fetching_tables").to_string(),
                );

                let tables_result = global_state
                    .list_tables(
                        &mut cx,
                        connection_id.clone(),
                        database.clone(),
                        schema.clone(),
                    )
                    .await;
                match tables_result {
                    Ok(table_infos) => {
                        // 外部表没有普通表结构：按普通表生成 CREATE TABLE 会产出无法
                        // 执行的脚本，因此整库/整模式转储时跳过。
                        let (tables_infos, skipped): (Vec<_>, Vec<_>) = table_infos
                            .into_iter()
                            .partition(|info| info.object_type.is_ddl_comparable());
                        if !skipped.is_empty() {
                            Self::add_log(
                                &cx,
                                &logs,
                                &scroll_handle,
                                "".to_string(),
                                t!("SqlDump.skipped_non_ddl_tables", count = skipped.len())
                                    .to_string(),
                            );
                        }
                        let tables: Vec<_> = tables_infos.into_iter().map(|t| t.name).collect();
                        Self::add_log(
                            &cx,
                            &logs,
                            &scroll_handle,
                            "".to_string(),
                            t!("SqlDump.found_tables", count = tables.len()).to_string(),
                        );
                        tables
                    }
                    Err(e) => {
                        Self::add_log(
                            &cx,
                            &logs,
                            &scroll_handle,
                            "".to_string(),
                            t!("SqlDump.fetch_tables_failed", error = e).to_string(),
                        );
                        let _ = cx.update(|cx| {
                            error_count.update(cx, |e, cx| {
                                *e += 1;
                                cx.notify();
                            });
                            is_running.update(cx, |r, cx| {
                                *r = false;
                                cx.notify();
                            });
                            is_finished.update(cx, |f, cx| {
                                *f = true;
                                cx.notify();
                            });
                        });
                        return;
                    }
                }
            };

            let (include_structure, include_data) = match mode {
                SqlDumpMode::StructureOnly => (true, false),
                SqlDumpMode::DataOnly => (false, true),
                SqlDumpMode::StructureAndData => (true, true),
            };

            let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<ExportProgressEvent>();

            let export_config = ExportConfig {
                format: DataFormat::Sql,
                database: database.clone(),
                schema: schema.clone(),
                tables: tables.clone(),
                columns: None,
                include_schema: include_structure,
                include_data,
                where_clause: None,
                limit: None,
                rows_per_statement,
                drop_tables,
                csv_config: None,
                cancellation: Some(cancellation),
            };

            let global_state_clone = global_state.clone();
            let connection_id_clone = connection_id.clone();

            let export_handle = global_state_clone.export_data_with_progress(
                cx,
                db::ExportProgressRequest {
                    connection_id: connection_id_clone,
                    config: export_config,
                    progress_tx: Some(progress_tx),
                },
            );

            let file_path_for_write = full_path.clone();
            let mut file_created = false;

            while let Some(event) = progress_rx.recv().await {
                let logs_clone = logs.clone();
                let scroll_handle_clone = scroll_handle.clone();
                let processed_records_clone = processed_records.clone();
                let error_count_clone = error_count.clone();
                let transferred_records_clone = transferred_records.clone();
                let elapsed_time_clone = elapsed_time.clone();
                let progress_clone = progress.clone();

                let write_error = match &event {
                    ExportProgressEvent::HeaderExported { data }
                    | ExportProgressEvent::StructureExported { data, .. }
                    | ExportProgressEvent::DataExported { data, .. } => {
                        Self::append_dump_chunk(&file_path_for_write, data, &mut file_created)
                            .err()
                            .map(|e| format!("File write error: {}", e))
                    }
                    _ => None,
                };

                if let Some(message) = write_error {
                    let logs_for_error = logs_clone.clone();
                    let scroll_for_error = scroll_handle_clone.clone();
                    let error_count_for_error = error_count_clone.clone();
                    let _ = cx.update(|cx| {
                        logs_for_error.update(cx, |l, cx| {
                            l.push(LogEntry {
                                table: "".to_string(),
                                message,
                            });
                            cx.notify();
                        });
                        error_count_for_error.update(cx, |e, cx| {
                            *e += 1;
                            cx.notify();
                        });
                        scroll_for_error.scroll_to_bottom();
                    });
                }

                let _ = cx.update(|cx| {
                    let elapsed = start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);

                    elapsed_time_clone.update(cx, |t, cx| {
                        *t = format!("{:.2}s", elapsed);
                        cx.notify();
                    });

                    match event {
                        ExportProgressEvent::HeaderExported { .. } => {}
                        ExportProgressEvent::TableStart {
                            table,
                            table_index,
                            total_tables,
                        } => {
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: format!(
                                        "Starting ({}/{})",
                                        table_index + 1,
                                        total_tables
                                    ),
                                });
                                cx.notify();
                            });
                            let p = (table_index as f32 / total_tables as f32) * 100.0;
                            progress_clone.update(cx, |pr, cx| {
                                *pr = p;
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::GettingStructure { table } => {
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: "Getting table structure".to_string(),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::StructureExported { table, .. } => {
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: "Create table".to_string(),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::FetchingData { table } => {
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: "Fetching records".to_string(),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::DataExported { table, rows, .. } => {
                            transferred_records_clone.update(cx, |r, cx| {
                                *r += rows;
                                cx.notify();
                            });
                            processed_records_clone.update(cx, |r, cx| {
                                *r += rows;
                                cx.notify();
                            });
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: format!("Transferring records ({})", rows),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::TableFinished { table } => {
                            let elapsed =
                                start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: format!("Finished ({:.3} s)", elapsed),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::Error { table, message } => {
                            error_count_clone.update(cx, |e, cx| {
                                *e += 1;
                                cx.notify();
                            });
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table,
                                    message: format!("Error: {}", message),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::Finished {
                            total_rows,
                            elapsed_ms,
                        } => {
                            progress_clone.update(cx, |p, cx| {
                                *p = 100.0;
                                cx.notify();
                            });
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table: "".to_string(),
                                    message: format!(
                                        "Export finished: {} rows in {}ms",
                                        total_rows, elapsed_ms
                                    ),
                                });
                                cx.notify();
                            });
                        }
                    }

                    scroll_handle_clone.scroll_to_bottom();
                });
            }

            let result = export_handle.await;

            // 流式导出在收尾时才知道是否完整；失败时给已写入的文件补一条标记。
            let incomplete_errors = match &result {
                Ok(result) if !result.success => {
                    if file_created {
                        let marker = format!(
                            "-- EXPORT INCOMPLETE: {} error(s); this dump is not complete\n",
                            result.errors.len()
                        );
                        let _ = Self::append_dump_chunk(
                            &file_path_for_write,
                            &marker,
                            &mut file_created,
                        );
                    }
                    result.errors.len() as u32
                }
                _ => 0,
            };

            let cancelled = matches!(&result, Ok(result) if result.cancelled);
            let _ = cx.update(|cx| {
                is_running.update(cx, |r, cx| {
                    *r = false;
                    cx.notify();
                });
                is_finished.update(cx, |f, cx| {
                    *f = true;
                    cx.notify();
                });
                is_cancelling.update(cx, |c, cx| {
                    *c = false;
                    cx.notify();
                });

                if cancelled {
                    logs.update(cx, |l, cx| {
                        l.push(LogEntry {
                            table: "".to_string(),
                            message: format!(
                                "Export cancelled; the file at {} is not a complete dump.",
                                full_path.display()
                            ),
                        });
                        cx.notify();
                    });
                }

                match result {
                    Ok(result) => {
                        if cancelled {
                            // 已由上面的取消日志说明文件状态，不再按「不完整」重复计数。
                        } else if result.success {
                            if file_created {
                                logs.update(cx, |l, cx| {
                                    l.push(LogEntry {
                                        table: "".to_string(),
                                        message: format!("File saved: {}", full_path.display()),
                                    });
                                    cx.notify();
                                });
                            }
                        } else {
                            logs.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table: "".to_string(),
                                    message: format!(
                                        "Export incomplete: {} error(s); the file is not a complete dump.",
                                        result.errors.len()
                                    ),
                                });
                                cx.notify();
                            });
                            error_count.update(cx, |e, cx| {
                                *e += incomplete_errors;
                                cx.notify();
                            });
                        }
                    }
                    Err(e) => {
                        logs.update(cx, |l, cx| {
                            l.push(LogEntry {
                                table: "".to_string(),
                                message: format!("Export error: {}", e),
                            });
                            cx.notify();
                        });
                        error_count.update(cx, |e, cx| {
                            *e += 1;
                            cx.notify();
                        });
                    }
                }

                scroll_handle.scroll_to_bottom();
            });
        });
        self.dump_task = Some(dump_task);
    }

    /// 请求取消当前转储：触发令牌（驱动在语句边界或立刻中断）并丢弃任务句柄。
    fn cancel_dump(&mut self, cx: &mut Context<Self>) {
        if !*self.is_running.read(cx) || *self.is_cancelling.read(cx) {
            return;
        }
        self.is_cancelling.update(cx, |c, cx| {
            *c = true;
            cx.notify();
        });
        self.cancel_dump_on_release();
    }

    /// 仅触发取消令牌：视图被释放时调用，此时无需再更新界面状态。
    fn cancel_dump_on_release(&mut self) {
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
        self.dump_task = None;
    }
}

impl Focusable for SqlDumpView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Clone for SqlDumpView {
    fn clone(&self) -> Self {
        Self {
            connection_id: self.connection_id.clone(),
            server_info: self.server_info.clone(),
            database: self.database.clone(),
            schema: self.schema.clone(),
            table: self.table.clone(),
            output_path: self.output_path.clone(),
            mode: self.mode,
            supports_multi_row_values: self.supports_multi_row_values,
            rows_per_statement: self.rows_per_statement.clone(),
            drop_tables: self.drop_tables,
            logs: self.logs.clone(),
            scroll_handle: self.scroll_handle.clone(),
            processed_records: self.processed_records.clone(),
            error_count: self.error_count.clone(),
            transferred_records: self.transferred_records.clone(),
            elapsed_time: self.elapsed_time.clone(),
            progress: self.progress.clone(),
            is_running: self.is_running.clone(),
            is_finished: self.is_finished.clone(),
            is_cancelling: self.is_cancelling.clone(),
            dump_task: None,
            cancellation: self.cancellation.clone(),
            start_time: self.start_time,
            focus_handle: self.focus_handle.clone(),
        }
    }
}

impl Render for SqlDumpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_running = *self.is_running.read(cx);
        let is_cancelling = *self.is_cancelling.read(cx);
        let is_finished = *self.is_finished.read(cx);
        let progress_value = *self.progress.read(cx);
        let processed = *self.processed_records.read(cx);
        let errors = *self.error_count.read(cx);
        let transferred = *self.transferred_records.read(cx);
        let elapsed = self.elapsed_time.read(cx).clone();
        let logs = self.logs.read(cx).clone();

        let content = v_flex()
            .w_full()
            .h(px(450.0))
            .gap_3()
            .p_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .w_24()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.server_label").to_string()),
                            )
                            .child(div().child(self.server_info.clone())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .w_24()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.database_label").to_string()),
                            )
                            .child(div().child(self.database.clone())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .w_24()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.dump_to_label").to_string()),
                            )
                            .child(div().child(self.output_path.display().to_string())),
                    )
                    .when(Self::shows_rows_per_statement(self.mode), |this| {
                        this.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w_24()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t!("SqlDump.rows_per_statement").to_string()),
                                )
                                .child(
                                    Input::new(&self.rows_per_statement)
                                        .disabled(is_running || !self.supports_multi_row_values)
                                        .w(px(ROWS_PER_STATEMENT_INPUT_WIDTH)),
                                ),
                        )
                    })
                    .when(Self::shows_drop_tables(self.mode), |this| {
                        this.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .w_24()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t!("SqlDump.drop_tables").to_string()),
                                )
                                .child(
                                    Checkbox::new("sql-dump-drop-tables")
                                        .checked(self.drop_tables)
                                        .disabled(is_running)
                                        .on_click(cx.listener(|this, checked, _, cx| {
                                            this.drop_tables = *checked;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            .child(div().h_px().bg(cx.theme().border))
            .child(
                h_flex()
                    .gap_6()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.processed_records").to_string()),
                            )
                            .child(div().child(processed.to_string())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.error_label").to_string()),
                            )
                            .child(div().child(errors.to_string())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.transferred_records").to_string()),
                            )
                            .child(div().child(transferred.to_string())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlDump.time_label").to_string()),
                            )
                            .child(div().child(elapsed)),
                    ),
            )
            .child(div().h_px().bg(cx.theme().border))
            .child({
                let chars_per_line = 100;
                let line_height = 20.0_f32;
                let min_height = line_height;
                let max_height = 80.0_f32;

                let item_sizes = Rc::new(
                    logs.iter()
                        .map(|entry| {
                            let text_len = if entry.table.is_empty() {
                                entry.message.len() + 6
                            } else {
                                entry.table.len() + entry.message.len() + 8
                            };
                            let lines =
                                ((text_len as f32 / chars_per_line as f32).ceil() as i32).max(1);
                            let height = (lines as f32 * line_height).clamp(min_height, max_height);
                            gpui::size(px(0.), px(height))
                        })
                        .collect::<Vec<_>>(),
                );

                div()
                    .flex_1()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .overflow_hidden()
                    .bg(cx.theme().background)
                    .p_2()
                    .child(
                        v_virtual_list(
                            cx.entity().clone(),
                            "logs-virtual-list",
                            item_sizes.clone(),
                            move |view, visible_range, _window, cx| {
                                let logs = view.logs.read(cx);
                                visible_range
                                    .into_iter()
                                    .filter_map(|idx| {
                                        logs.get(idx).map(|entry| {
                                            let text = if entry.table.is_empty() {
                                                format!("[DMP] {}", entry.message)
                                            } else {
                                                format!("[DMP] {}> {}", entry.table, entry.message)
                                            };
                                            let item_height = item_sizes
                                                .get(idx)
                                                .map(|s| s.height)
                                                .unwrap_or(px(20.));
                                            div()
                                                .id(("log-entry", idx))
                                                .w_full()
                                                .text_xs()
                                                .h(item_height)
                                                .child(text)
                                        })
                                    })
                                    .collect()
                            },
                        )
                        .size_full()
                        .track_scroll(&self.scroll_handle),
                    )
            })
            .child(
                div()
                    .h_2()
                    .w_full()
                    .rounded_full()
                    .bg(cx.theme().primary.opacity(0.2))
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(cx.theme().primary)
                            .w(gpui::relative(progress_value / 100.0)),
                    ),
            )
            .child(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .justify_end()
                    .when(Self::should_show_start_button(is_running), |this| {
                        this.child(
                            Button::new("start")
                                .primary()
                                .child(t!("SqlDump.start").to_string())
                                .on_click(window.listener_for(
                                    &cx.entity(),
                                    |view, _: &ClickEvent, window, cx| {
                                        view.start_dump(window, cx);
                                    },
                                )),
                        )
                    })
                    .when(is_running, |this| {
                        this.child(
                            Button::new("cancel-dump")
                                .loading(is_cancelling)
                                .disabled(is_cancelling)
                                .child(if is_cancelling {
                                    t!("SqlDump.cancelling").to_string()
                                } else {
                                    t!("SqlDump.cancel").to_string()
                                })
                                .on_click(cx.listener(|view, _, _, cx| view.cancel_dump(cx))),
                        )
                    })
                    .when(is_finished, |this| {
                        this.child(
                            Button::new("close")
                                .child(t!("SqlDump.close").to_string())
                                .on_click(|_, window, cx| {
                                    let _ =
                                        one_core::window_close::close_window_for_reuse(window, cx);
                                }),
                        )
                    }),
            );

        v_flex().w_full().h(px(510.0)).child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_button_is_visible_after_sql_dump_finishes() {
        assert!(SqlDumpView::should_show_start_button(false));
    }

    #[test]
    fn start_button_is_hidden_while_sql_dump_is_running() {
        assert!(!SqlDumpView::should_show_start_button(true));
    }

    #[test]
    fn rows_per_statement_accepts_positive_input() {
        assert_eq!(500, SqlDumpView::resolve_rows_per_statement("500"));
        assert_eq!(1, SqlDumpView::resolve_rows_per_statement(" 1 "));
    }

    #[test]
    fn rows_per_statement_falls_back_to_default_for_blank_or_invalid_input() {
        for input in ["", "   ", "abc", "-5", "12.5", "1e3"] {
            assert_eq!(
                DEFAULT_ROWS_PER_INSERT_STATEMENT,
                SqlDumpView::resolve_rows_per_statement(input),
                "input {input:?} should fall back to the default"
            );
        }
    }

    #[test]
    fn rows_per_statement_clamps_zero_and_oversized_input() {
        assert_eq!(1, SqlDumpView::resolve_rows_per_statement("0"));
        assert_eq!(
            db::MAX_ROWS_PER_INSERT_STATEMENT,
            SqlDumpView::resolve_rows_per_statement("999999999999")
        );
    }

    #[test]
    fn rows_per_statement_input_only_shows_for_data_exports() {
        assert!(!SqlDumpView::shows_rows_per_statement(
            SqlDumpMode::StructureOnly
        ));
        assert!(SqlDumpView::shows_rows_per_statement(SqlDumpMode::DataOnly));
        assert!(SqlDumpView::shows_rows_per_statement(
            SqlDumpMode::StructureAndData
        ));
    }
}
