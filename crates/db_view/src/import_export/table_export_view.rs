use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use chrono::Local;
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, Styled, Task, Window, div, prelude::FluentBuilder,
    px,
};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, Sizable, VirtualListScrollHandle, WindowExt,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputState},
    list::{List, ListDelegate, ListItem, ListState},
    select::{Select, SelectItem, SelectState},
    switch::Switch,
    v_flex, v_virtual_list,
};
use one_assets::IconName;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use db::{
    ColumnInfo, CsvExportConfig, DataFormat, ExportConfig, ExportProgressEvent, GlobalDbState,
};
use one_core::storage::get_download_dir;

use super::export_publish::{
    ExportTarget, StagingWriter, build_export_filename, remove_staging_file,
};
use rust_i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataExportFormat {
    Txt,
    Csv,
    Json,
    Xml,
}

impl DataExportFormat {
    pub fn to_data_format(self) -> DataFormat {
        match self {
            Self::Txt => DataFormat::Txt,
            Self::Csv => DataFormat::Csv,
            Self::Json => DataFormat::Json,
            Self::Xml => DataFormat::Xml,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Xml => "xml",
        }
    }

    pub fn needs_delimiter_config(self) -> bool {
        matches!(self, Self::Txt | Self::Csv)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecordSeparator {
    Lf,
    CrLf,
}

impl RecordSeparator {
    pub fn to_separator_string(&self) -> String {
        match self {
            RecordSeparator::Lf => "\n".to_string(),
            RecordSeparator::CrLf => "\r\n".to_string(),
        }
    }

    fn all() -> Vec<Self> {
        vec![RecordSeparator::Lf, RecordSeparator::CrLf]
    }
}

impl SelectItem for RecordSeparator {
    type Value = RecordSeparator;

    fn title(&self) -> gpui::SharedString {
        match self {
            RecordSeparator::Lf => "LF (\\n)".into(),
            RecordSeparator::CrLf => "CRLF (\\r\\n)".into(),
        }
    }

    fn value(&self) -> &Self::Value {
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldSeparator {
    Comma,
    Tab,
    Semicolon,
    Pipe,
}

impl FieldSeparator {
    pub fn to_separator_char(&self) -> char {
        match self {
            FieldSeparator::Comma => ',',
            FieldSeparator::Tab => '\t',
            FieldSeparator::Semicolon => ';',
            FieldSeparator::Pipe => '|',
        }
    }

    fn all() -> Vec<Self> {
        vec![
            FieldSeparator::Comma,
            FieldSeparator::Tab,
            FieldSeparator::Semicolon,
            FieldSeparator::Pipe,
        ]
    }
}

impl SelectItem for FieldSeparator {
    type Value = FieldSeparator;

    fn title(&self) -> gpui::SharedString {
        match self {
            FieldSeparator::Comma => t!("ImportExport.delimiter_comma").into(),
            FieldSeparator::Tab => t!("ImportExport.delimiter_tab").into(),
            FieldSeparator::Semicolon => t!("ImportExport.delimiter_semicolon").into(),
            FieldSeparator::Pipe => t!("ImportExport.delimiter_pipe").into(),
        }
    }

    fn value(&self) -> &Self::Value {
        self
    }
}

#[derive(Clone, Debug)]
pub struct TextQualifierItem {
    name: String,
    value: String,
}

impl TextQualifierItem {
    fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
}

impl SelectItem for TextQualifierItem {
    type Value = String;

    fn title(&self) -> gpui::SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStep {
    Config,
    Execute,
}

#[derive(Debug, Clone)]
pub struct ColumnItem {
    pub name: String,
    pub selected: bool,
}

#[derive(Debug, Clone)]
struct LogEntry {
    table: String,
    message: String,
}

pub struct ColumnListDelegate {
    columns: Vec<ColumnItem>,
    selected_index: Option<IndexPath>,
}

impl ColumnListDelegate {
    pub fn new(columns: Vec<ColumnItem>) -> Self {
        Self {
            columns,
            selected_index: None,
        }
    }

    pub fn select_all(&mut self) {
        for col in &mut self.columns {
            col.selected = true;
        }
    }

    pub fn deselect_all(&mut self) {
        for col in &mut self.columns {
            col.selected = false;
        }
    }

    pub fn toggle(&mut self, index: usize) {
        if let Some(col) = self.columns.get_mut(index) {
            col.selected = !col.selected;
        }
    }

    pub fn selected_columns(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.name.clone())
            .collect()
    }

    pub fn set_columns(&mut self, columns: Vec<ColumnItem>) {
        self.columns = columns;
    }
}

impl ListDelegate for ColumnListDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.columns.len()
    }

    fn perform_search(
        &mut self,
        _query: &str,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        Task::ready(())
    }

    fn confirm(
        &mut self,
        _secondary: bool,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected_index = ix;
        cx.notify();
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let index = ix.row;
        let col = self.columns.get(index)?;
        let col_name = col.name.clone();
        let checked = col.selected;

        Some(
            ListItem::new(("col-item", index)).py_1().child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Checkbox::new(("col-check", index))
                            .checked(checked)
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.delegate_mut().toggle(index);
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().child(col_name)),
            ),
        )
    }
}

pub struct DataExportView {
    connection_id: String,
    server_info: String,
    database: String,
    schema: Option<String>,
    table: String,
    output_path: Entity<InputState>,

    current_step: ExportStep,
    format: Entity<DataExportFormat>,
    column_list: Entity<ListState<ColumnListDelegate>>,

    record_separator: Entity<SelectState<Vec<RecordSeparator>>>,
    field_separator: Entity<SelectState<Vec<FieldSeparator>>>,
    text_qualifier: Entity<SelectState<Vec<TextQualifierItem>>>,
    include_header: Entity<bool>,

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
    /// 当前导出任务与取消令牌；关窗或点击取消时先触发令牌再丢弃任务。
    export_task: Option<Task<()>>,
    cancellation: Option<CancellationToken>,
    start_time: Option<Instant>,
    /// 用户已在「目标文件已存在」确认框中选择覆盖；仅对下一次导出生效。
    allow_overwrite: bool,

    focus_handle: FocusHandle,
}

impl DataExportView {
    pub fn new(
        connection_id: impl Into<String>,
        database: impl Into<String>,
        schema: Option<String>,
        table: impl Into<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let global_db_state = cx.global::<GlobalDbState>();
        let connection_id = connection_id.into();
        let config = global_db_state.get_config(&connection_id);

        let delegate = ColumnListDelegate::new(vec![]);

        let text_qualifier_items = vec![
            TextQualifierItem::new(t!("ImportExport.qualifier_none"), ""),
            TextQualifierItem::new(t!("ImportExport.qualifier_double_quote"), "\""),
            TextQualifierItem::new(t!("ImportExport.qualifier_single_quote"), "'"),
        ];

        let default_path = get_download_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        Self {
            connection_id,
            server_info: if let Some(c) = config {
                c.server_info()
            } else {
                "".to_string()
            },
            database: database.into(),
            schema,
            table: table.into(),
            output_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("ImportExport.export_directory_placeholder"))
                    .default_value(default_path)
            }),
            current_step: ExportStep::Config,
            format: cx.new(|_| DataExportFormat::Csv),
            column_list: cx.new(|cx| ListState::new(delegate, window, cx)),

            record_separator: cx.new(|cx| {
                SelectState::new(
                    RecordSeparator::all(),
                    Some(IndexPath::default()),
                    window,
                    cx,
                )
            }),
            field_separator: cx.new(|cx| {
                SelectState::new(
                    FieldSeparator::all(),
                    Some(IndexPath::default()),
                    window,
                    cx,
                )
            }),
            text_qualifier: cx.new(|cx| {
                SelectState::new(text_qualifier_items, Some(IndexPath::new(1)), window, cx)
            }),
            include_header: cx.new(|_| true),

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
            export_task: None,
            cancellation: None,
            start_time: None,
            allow_overwrite: false,

            focus_handle: cx.focus_handle(),
        }
    }

    /// 弹窗被直接关闭时取消仍在运行的导出，避免任务在后台脱离界面继续执行。
    pub(crate) fn cancel_export_on_release(&mut self) {
        if let Some(cancellation) = self.cancellation.take() {
            cancellation.cancel();
        }
        self.export_task = None;
    }

    pub fn update_column_list(&mut self, columns: Vec<ColumnInfo>, cx: &mut Context<Self>) {
        let column_items: Vec<ColumnItem> = columns
            .into_iter()
            .map(|col| ColumnItem {
                name: col.name,
                selected: true,
            })
            .collect();
        self.column_list.update(cx, |list, _cx| {
            list.delegate_mut().set_columns(column_items)
        })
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

    fn should_show_start_button(current_step: ExportStep, is_running: bool) -> bool {
        current_step == ExportStep::Execute && !is_running
    }

    fn select_all_columns(&mut self, _window: &mut Window, cx: &mut App) {
        self.column_list.update(cx, |list, cx| {
            list.delegate_mut().select_all();
            cx.notify();
        });
    }

    fn deselect_all_columns(&mut self, _window: &mut Window, cx: &mut App) {
        self.column_list.update(cx, |list, cx| {
            list.delegate_mut().deselect_all();
            cx.notify();
        });
    }

    fn select_directory(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let output_path = self.output_path.clone();
        let future = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t!("ImportExport.select_export_directory").into()),
        });
        cx.spawn(async move |_this, cx| {
            if let Ok(Ok(Some(paths))) = future.await {
                if let Some(selected_path) = paths.into_iter().next() {
                    let path_str = selected_path.display().to_string();
                    let _ = cx.update(|cx: &mut App| {
                        if let Some(window_id) = cx.active_window() {
                            let _ = cx.update_window(window_id, |_, window, cx| {
                                output_path.update(cx, |state, cx| {
                                    state.set_value(path_str, window, cx);
                                });
                            });
                        }
                    });
                }
            }
        })
        .detach();
    }

    /// 最终文件已存在时先确认覆盖，避免静默覆盖用户文件。
    fn confirm_start_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.allow_overwrite || *self.is_running.read(cx) {
            self.start_export(window, cx);
            return;
        }
        let Some(final_path) = self.resolve_final_path(cx) else {
            self.start_export(window, cx);
            return;
        };
        if !final_path.exists() {
            self.start_export(window, cx);
            return;
        }

        let view = cx.entity();
        let path_display = final_path.display().to_string();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let confirm_view = view.clone();
            let footer = DialogFooter::new().children(vec![
                Button::new("cancel-overwrite-export")
                    .label(t!("Common.cancel").to_string())
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                    })
                    .into_any_element(),
                Button::new("confirm-overwrite-export")
                    .label(t!("ImportExport.overwrite_file_confirm").to_string())
                    .danger()
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        confirm_view.update(cx, |this, cx| {
                            this.allow_overwrite = true;
                            this.start_export(window, cx);
                        });
                    })
                    .into_any_element(),
            ]);
            dialog
                .title(t!("ImportExport.overwrite_file_title").to_string())
                .overlay_closable(false)
                .close_button(false)
                .footer(footer)
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            t!("ImportExport.overwrite_file_message", path = path_display)
                                .to_string(),
                        )
                        .child(
                            div()
                                .text_sm()
                                .child(t!("ImportExport.overwrite_file_desc").to_string()),
                        ),
                )
        });
    }

    fn resolve_final_path(&self, cx: &App) -> Option<std::path::PathBuf> {
        let output_directory = self.output_path.read(cx).value().trim().to_string();
        if output_directory.is_empty() {
            return None;
        }
        let database = self.database.clone();
        let table = self.table.clone();
        let datetime_str = Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        let filename = build_export_filename(
            &database,
            &table,
            &datetime_str,
            self.format.read(cx).extension(),
        );
        Some(std::path::Path::new(&output_directory).join(filename))
    }

    fn start_export(&mut self, _window: &mut Window, cx: &mut App) {
        if *self.is_running.read(cx) {
            return;
        }

        let selected_columns: Vec<String> = self.column_list.read(cx).delegate().selected_columns();

        if selected_columns.is_empty() {
            self.logs.update(cx, |l, cx| {
                l.push(LogEntry {
                    table: "".to_string(),
                    message: t!("ImportExport.select_at_least_one_column").to_string(),
                });
                cx.notify();
            });
            self.scroll_handle.scroll_to_bottom();
            return;
        }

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
        let table = self.table.clone();
        let output_path = PathBuf::from(self.output_path.read(cx).text().to_string());
        let format = *self.format.read(cx);

        let field_delimiter = self
            .field_separator
            .read(cx)
            .selected_value()
            .map(|v| v.to_separator_char())
            .unwrap_or(',');

        let record_terminator = self
            .record_separator
            .read(cx)
            .selected_value()
            .map(|v| v.to_separator_string())
            .unwrap_or_else(|| "\n".to_string());

        let text_qualifier = self
            .text_qualifier
            .read(cx)
            .selected_value()
            .and_then(|s| s.chars().next());

        let include_header = *self.include_header.read(cx);

        let csv_config = if format.needs_delimiter_config() {
            Some(CsvExportConfig {
                field_delimiter,
                text_qualifier,
                include_header,
                record_terminator,
                null_string: "\\N".to_string(),
            })
        } else {
            None
        };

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
        let filename = build_export_filename(&database, &table, &datetime_str, format.extension());
        let allow_overwrite = self.allow_overwrite;
        self.allow_overwrite = false;
        let target = match ExportTarget::new(&output_path, &filename, allow_overwrite) {
            Ok(target) => target,
            Err(message) => {
                self.is_running.update(cx, |r, cx| {
                    *r = false;
                    cx.notify();
                });
                self.logs.update(cx, |l, cx| {
                    l.push(LogEntry {
                        table: String::new(),
                        message,
                    });
                    cx.notify();
                });
                self.scroll_handle.scroll_to_bottom();
                return;
            }
        };
        let full_path = target.final_path.clone();
        let staging_path = target.staging_path.clone();

        let export_task = cx.spawn(async move |cx| {
            Self::add_log(
                &cx,
                &logs,
                &scroll_handle,
                "".to_string(),
                t!("ImportExport.export_table_log", table = table).to_string(),
            );

            let (progress_tx, progress_rx) = mpsc::unbounded_channel::<ExportProgressEvent>();

            let export_config = ExportConfig {
                format: format.to_data_format(),
                database: database.clone(),
                schema: schema.clone(),
                tables: vec![table.clone()],
                columns: Some(selected_columns),
                include_schema: false,
                include_data: true,
                where_clause: None,
                limit: None,
                // 本视图只导出 Txt/Csv/Json/Xml（见 `DataExportFormat`），不含
                // SQL 格式，该参数不生效；保持默认值以免误以为这里可以配批量。
                rows_per_statement: db::DEFAULT_ROWS_PER_INSERT_STATEMENT,
                drop_tables: false,
                csv_config,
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

            let mut writer: Option<StagingWriter> = None;
            let mut write_failed = false;
            // 写失败时用来关闭接收端，反向通知导出任务停止。
            let mut write_failed_rx = progress_rx;

            while let Some(event) = write_failed_rx.recv().await {
                let event_clone = event.clone();
                let logs_clone = logs.clone();
                let scroll_handle_clone = scroll_handle.clone();
                let processed_records_clone = processed_records.clone();
                let error_count_clone = error_count.clone();
                let transferred_records_clone = transferred_records.clone();
                let elapsed_time_clone = elapsed_time.clone();
                let progress_clone = progress.clone();

                match &event_clone {
                    ExportProgressEvent::HeaderExported { data }
                    | ExportProgressEvent::DataExported { data, .. } => {
                        if !data.is_empty() && !write_failed {
                            let write_result = match writer.as_mut() {
                                Some(writer) => writer.write_all(data.as_bytes()),
                                None => {
                                    StagingWriter::create(&staging_path).and_then(|mut created| {
                                        let result = created.write_all(data.as_bytes());
                                        if result.is_ok() {
                                            writer = Some(created);
                                        }
                                        result
                                    })
                                }
                            };
                            if let Err(e) = write_result {
                                write_failed = true;
                                // 接收端写失败后停止接收：发送端在后续发送时发现
                                // 通道关闭，立即中止查询，不再导出后面的表。
                                write_failed_rx.close();
                                let logs_for_error = logs_clone.clone();
                                let scroll_for_error = scroll_handle_clone.clone();
                                let error_count_for_error = error_count_clone.clone();
                                let _ = cx.update(|cx| {
                                    logs_for_error.update(cx, |l, cx| {
                                        l.push(LogEntry {
                                            table: "".to_string(),
                                            message: t!(
                                                "ImportExport.write_file_failed",
                                                error = e
                                            )
                                            .to_string(),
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
                        }
                    }
                    _ => {}
                }

                let _ = cx.update(|cx| {
                    let elapsed = start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);

                    elapsed_time_clone.update(cx, |t, cx| {
                        *t = format!("{:.2}s", elapsed);
                        cx.notify();
                    });

                    match event_clone {
                        ExportProgressEvent::TableStart {
                            table,
                            table_index,
                            total_tables,
                        } => {
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table: table.clone(),
                                    message: t!(
                                        "ImportExport.export_start",
                                        current = table_index + 1,
                                        total = total_tables
                                    )
                                    .to_string(),
                                });
                                cx.notify();
                            });
                            let p = (table_index as f32 / total_tables as f32) * 100.0;
                            progress_clone.update(cx, |pr, cx| {
                                *pr = p;
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::FetchingData { table } => {
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table: table.clone(),
                                    message: t!("ImportExport.fetching_data").to_string(),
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
                                    table: table.clone(),
                                    message: t!("ImportExport.transfer_records", rows = rows)
                                        .to_string(),
                                });
                                cx.notify();
                            });
                        }
                        ExportProgressEvent::TableFinished { table } => {
                            let elapsed =
                                start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
                            logs_clone.update(cx, |l, cx| {
                                l.push(LogEntry {
                                    table: table.clone(),
                                    message: t!(
                                        "ImportExport.export_finished",
                                        seconds = format!("{:.3}", elapsed)
                                    )
                                    .to_string(),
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
                                    table: table.clone(),
                                    message: t!(
                                        "ImportExport.export_error_with_message",
                                        message = message
                                    )
                                    .to_string(),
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
                                    message: t!(
                                        "ImportExport.export_finished_summary",
                                        rows = total_rows,
                                        elapsed_ms = elapsed_ms
                                    )
                                    .to_string(),
                                });
                                cx.notify();
                            });
                        }
                        _ => {}
                    }

                    scroll_handle_clone.scroll_to_bottom();
                });
            }

            let result = export_handle.await;
            let mut result = match result {
                Ok(result) => result,
                Err(error) => {
                    // 主任务失败：丢弃暂存文件，最终路径保持原样。
                    if let Some(writer) = writer.take() {
                        let staging_path = writer.staging_path().to_path_buf();
                        drop(writer);
                        Self::discard_warning(&staging_path);
                    } else {
                        Self::discard_warning(&staging_path);
                    }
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
                        logs.update(cx, |l, cx| {
                            l.push(LogEntry {
                                table: "".to_string(),
                                message: t!("ImportExport.export_failed", error = error)
                                    .to_string(),
                            });
                            cx.notify();
                        });
                        error_count.update(cx, |e, cx| {
                            *e += 1;
                            cx.notify();
                        });
                        scroll_handle.scroll_to_bottom();
                    });
                    return;
                }
            };
            // 写文件失败后接收端已关闭，导出任务随后以失败结束。即使它报告成功
            // （例如失败发生在最后一个事件之后），文件也不完整，必须按失败处理。
            if write_failed && result.success {
                result.success = false;
                result
                    .errors
                    .push(t!("ImportExport.write_file_failed_short").to_string());
            }

            // 发布临界区（不可取消）：flush + sync_all → rename。任何一步失败都不发布。
            let mut publish_error: Option<String> = None;
            if result.success && !write_failed {
                match writer.take() {
                    Some(writer) => match writer.finish() {
                        Ok(completed) => match completed.publish(&full_path) {
                            Ok(published) => {
                                result.published = true;
                                result.output_path = published.path().display().to_string();
                                result.temporary_path = staging_path.display().to_string();
                            }
                            Err(error) => {
                                // 说明里已包含旧文件的备份路径（如有）和暂存文件位置。
                                publish_error = Some(error.message());
                                result
                                    .cleanup
                                    .temp_paths
                                    .push(staging_path.display().to_string());
                            }
                        },
                        Err(error) => {
                            publish_error = Some(format!("flush staging file failed: {error}"));
                            let _ = remove_staging_file(&staging_path);
                        }
                    },
                    None => {
                        // 没有任何数据块（例如空表导出也没有 header）时不发布空文件。
                        result.published = false;
                        result.output_path = String::new();
                    }
                }
            } else {
                // 不完整 / 写入失败：丢弃暂存文件，不留下半成品。
                if let Some(writer) = writer.take() {
                    drop(writer);
                }
                if let Err(error) = remove_staging_file(&staging_path) {
                    result.cleanup.warning(format!(
                        "remove staging file {} failed: {error}",
                        staging_path.display()
                    ));
                }
            }

            let incomplete_errors = if result.success {
                0
            } else {
                result.errors.len() as u32
            };
            let published = result.published;
            let output_path = result.output_path.clone();
            let cleanup_warnings = result.cleanup.warnings.clone();

            let cancelled = result.cancelled;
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
                            message: t!(
                                "ImportExport.export_cancelled",
                                path = full_path.display()
                            )
                            .to_string(),
                        });
                        cx.notify();
                    });
                } else if result.success {
                    if published {
                        logs.update(cx, |l, cx| {
                            l.push(LogEntry {
                                table: "".to_string(),
                                message: t!("ImportExport.file_saved", path = output_path)
                                    .to_string(),
                            });
                            cx.notify();
                        });
                    } else {
                        logs.update(cx, |l, cx| {
                            l.push(LogEntry {
                                table: "".to_string(),
                                message: t!(
                                    "ImportExport.export_no_output",
                                    path = full_path.display()
                                )
                                .to_string(),
                            });
                            cx.notify();
                        });
                    }
                } else {
                    logs.update(cx, |l, cx| {
                        l.push(LogEntry {
                            table: "".to_string(),
                            message: t!(
                                "ImportExport.export_incomplete_summary",
                                errors = result.errors.len()
                            )
                            .to_string(),
                        });
                        cx.notify();
                    });
                    error_count.update(cx, |e, cx| {
                        *e += incomplete_errors;
                        cx.notify();
                    });
                }
                if let Some(message) = publish_error {
                    logs.update(cx, |l, cx| {
                        l.push(LogEntry {
                            table: "".to_string(),
                            message: t!("ImportExport.export_failed", error = message).to_string(),
                        });
                        cx.notify();
                    });
                    error_count.update(cx, |e, cx| {
                        *e += 1;
                        cx.notify();
                    });
                }
                for warning in cleanup_warnings {
                    logs.update(cx, |l, cx| {
                        l.push(LogEntry {
                            table: "".to_string(),
                            message: warning.clone(),
                        });
                        cx.notify();
                    });
                }

                scroll_handle.scroll_to_bottom();
            });
        });
        self.export_task = Some(export_task);
    }

    /// 请求取消当前导出：触发令牌（驱动在语句边界或立刻中断，暂存文件会被丢弃）并丢弃任务句柄。
    fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if !*self.is_running.read(cx) || *self.is_cancelling.read(cx) {
            return;
        }
        self.is_cancelling.update(cx, |c, cx| {
            *c = true;
            cx.notify();
        });
        self.cancel_export_on_release();
    }

    fn discard_warning(staging_path: &std::path::Path) {
        if let Err(error) = remove_staging_file(staging_path) {
            tracing::warn!(
                "failed to remove export staging file {}: {error}",
                staging_path.display()
            );
        }
    }
}

impl Focusable for DataExportView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Clone for DataExportView {
    fn clone(&self) -> Self {
        Self {
            connection_id: self.connection_id.clone(),
            server_info: self.server_info.clone(),
            database: self.database.clone(),
            schema: self.schema.clone(),
            table: self.table.clone(),
            output_path: self.output_path.clone(),
            current_step: self.current_step,
            format: self.format.clone(),
            column_list: self.column_list.clone(),
            record_separator: self.record_separator.clone(),
            field_separator: self.field_separator.clone(),
            text_qualifier: self.text_qualifier.clone(),
            include_header: self.include_header.clone(),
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
            export_task: None,
            cancellation: self.cancellation.clone(),
            start_time: self.start_time,
            allow_overwrite: self.allow_overwrite,
            focus_handle: self.focus_handle.clone(),
        }
    }
}

impl Render for DataExportView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_running = *self.is_running.read(cx);
        let is_cancelling = *self.is_cancelling.read(cx);
        let is_finished = *self.is_finished.read(cx);
        let current_format = *self.format.read(cx);
        let progress_value = *self.progress.read(cx);
        let processed = *self.processed_records.read(cx);
        let errors = *self.error_count.read(cx);
        let transferred = *self.transferred_records.read(cx);
        let elapsed = self.elapsed_time.read(cx).clone();
        let logs = self.logs.read(cx).clone();
        let current_step = self.current_step;

        let content = v_flex()
            .w_full()
            .h(px(540.0))
            .gap_2()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if current_step == ExportStep::Config {
                        t!("ImportExport.export_hint").to_string()
                    } else {
                        t!("ImportExport.export_ready_hint").to_string()
                    })
            )
            .when(current_step == ExportStep::Config, |this| {
                this.child(
                    v_flex()
                        .flex_1()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_6()
                                .p_2()
                                .rounded_md()
                                .child(
                                    h_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("{}:", t!("TreeView.server"))),
                                )
                                .child(div().text_ellipsis().overflow_hidden().child(self.server_info.clone()))
                        )
                                .child(
                                    h_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("{}:", t!("Database.database"))),
                                )
                                .child(div().text_ellipsis().overflow_hidden().child(self.database.clone()))
                        )
                                .child(
                                    h_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("{}:", t!("Common.table"))),
                                )
                                .child(div().text_ellipsis().overflow_hidden().child(self.table.clone()))
                        )
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .p_2()
                                .rounded_md()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(Input::new(&self.output_path).flex_1())
                                        .child(
                                            Button::new("browse")
                                                .icon(IconName::Folder)
                                                .on_click(window.listener_for(&cx.entity(), |view, _, window, cx| {
                                                    view.select_directory(window, cx);
                                                }))
                                        )
                                )
                        )
                        .child(
                            div()
                                .h(px(1.))
                                .w_full()
                                .bg(cx.theme().border)
                        )
                        .child(
                            v_flex()
                                .gap_3()
                                .p_3()
                                .rounded_md()
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .child({
                                            let is_selected = current_format == DataExportFormat::Txt;
                                            let mut btn = Button::new("format_txt").child("TXT");
                                            if is_selected {
                                                btn = btn.primary();
                                            }
                                            btn.on_click(window.listener_for(&cx.entity(), |view, _, _, cx| {
                                                view.format.update(cx, |f, cx| {
                                                    *f = DataExportFormat::Txt;
                                                    cx.notify();
                                                });
                                            }))
                                        })
                                        .child({
                                            let is_selected = current_format == DataExportFormat::Csv;
                                            let mut btn = Button::new("format_csv").child("CSV");
                                            if is_selected {
                                                btn = btn.primary();
                                            }
                                            btn.on_click(window.listener_for(&cx.entity(), |view, _, _, cx| {
                                                view.format.update(cx, |f, cx| {
                                                    *f = DataExportFormat::Csv;
                                                    cx.notify();
                                                });
                                            }))
                                        })
                                        .child({
                                            let is_selected = current_format == DataExportFormat::Json;
                                            let mut btn = Button::new("format_json").child("JSON");
                                            if is_selected {
                                                btn = btn.primary();
                                            }
                                            btn.on_click(window.listener_for(&cx.entity(), |view, _, _, cx| {
                                                view.format.update(cx, |f, cx| {
                                                    *f = DataExportFormat::Json;
                                                    cx.notify();
                                                });
                                            }))
                                        })
                                        .child({
                                            let is_selected = current_format == DataExportFormat::Xml;
                                            let mut btn = Button::new("format_xml").child("XML");
                                            if is_selected {
                                                btn = btn.primary();
                                            }
                                            btn.on_click(window.listener_for(&cx.entity(), |view, _, _, cx| {
                                                view.format.update(cx, |f, cx| {
                                                    *f = DataExportFormat::Xml;
                                                    cx.notify();
                                                });
                                            }))
                                        })
                                )
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .flex_1()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .h_full()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .child(t!("ImportExport.export_columns").to_string()),
                                                )
                                                .child(
                                                    h_flex()
                                                        .gap_1()
                                                        .child(
                                                            Button::new("select_all")
                                                                .small()
                                                                .child(t!("Common.select_all").to_string())
                                                                .on_click(window.listener_for(&cx.entity(), |view, _, window, cx| {
                                                                    view.select_all_columns(window, cx);
                                                                }))
                                                        )
                                                        .child(
                                                            Button::new("deselect_all")
                                                                .small()
                                                                .child(t!("Common.deselect_all").to_string())
                                                                .on_click(window.listener_for(&cx.entity(), |view, _, window, cx| {
                                                                    view.deselect_all_columns(window, cx);
                                                                }))
                                                        )
                                                )
                                        )
                                        .child(
                                            div()
                                                .border_1()
                                                .border_color(cx.theme().border)
                                                .rounded_md()
                                                .flex_1()
                                                .overflow_hidden()
                                                .child(List::new(&self.column_list))
                                        )
                                )
                                .when(current_format.needs_delimiter_config(), |this| {
                                    this.child(
                                        v_flex()
                                            .w(px(200.0))
                                            .h_full()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .child(t!("ImportExport.delimiter_config").to_string()),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .gap_2()
                                                    .p_2()
                                                    .border_1()
                                                    .border_color(cx.theme().border)
                                                    .rounded_md()
                                                    .child(
                                                        v_flex()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(cx.theme().muted_foreground)
                                                                    .child(t!("ImportExport.record_delimiter").to_string()),
                                                            )
                                                            .child(Select::new(&self.record_separator).w_full())
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(cx.theme().muted_foreground)
                                                                    .child(t!("ImportExport.field_delimiter").to_string()),
                                                            )
                                                            .child(Select::new(&self.field_separator).w_full())
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .gap_1()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(cx.theme().muted_foreground)
                                                                    .child(t!("ImportExport.text_qualifier").to_string()),
                                                            )
                                                            .child(Select::new(&self.text_qualifier).w_full())
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .gap_2()
                                                            .items_center()
                                                            .child(
                                                                Switch::new("include_header")
                                                                    .checked(*self.include_header.read(cx))
                                                                    .on_click(cx.listener(|view, checked, _, cx| {
                                                                        view.include_header.update(cx, |state, cx| {
                                                                            *state = *checked;
                                                                            cx.notify();
                                                                        });
                                                                    }))
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(cx.theme().muted_foreground)
                                                                    .child(t!("ImportExport.has_header").to_string()),
                                                            )
                                                    )
                                            )
                                    )
                                })
                        )
                )
            })
            .when(current_step == ExportStep::Execute, |this| {
                this.child(
                    v_flex()
                        .flex_1()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_6()
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("{}:", t!("ImportExport.source_object"))),
                                        )
                                        .child(div().child("1")),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("{}:", t!("ImportExport.total"))),
                                        )
                                        .child(div().child(transferred.to_string())),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("{}:", t!("ImportExport.processed"))),
                                        )
                                        .child(div().child(processed.to_string())),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!("{}:", t!("ImportExport.time"))),
                                        )
                                        .child(div().child(elapsed)),
                                ),
                        )
                        .when(errors > 0, |this| {
                            this.child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_color(cx.theme().danger)
                                            .child(format!("{}:", t!("ImportExport.errors"))),
                                    )
                                    .child(div().text_color(cx.theme().danger).child(errors.to_string())),
                            )
                        })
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
                                        let lines = ((text_len as f32 / chars_per_line as f32).ceil() as i32).max(1);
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
                                                            format!("[EXP] {}", entry.message)
                                                        } else {
                                                            format!("[EXP] {}> {}", entry.table, entry.message)
                                                        };
                                                        let item_height = item_sizes.get(idx).map(|s| s.height).unwrap_or(px(20.));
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
                                    .track_scroll(&self.scroll_handle)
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
                                        .w(gpui::relative(progress_value / 100.0))
                                ),
                        )
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .pt_3()
                    .mt_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_end()
                    .when(!is_running, |this| {
                        this.child(
                            Button::new("cancel")
                                .child(t!("Common.cancel").to_string())
                                .on_click(|_, window, cx| {
                                    let _ =
                                        one_core::window_close::close_window_for_reuse(window, cx);
                                }),
                        )
                    })
                    .when(current_step == ExportStep::Execute && !is_running, |this| {
                        this.child(
                            Button::new("prev")
                                .child(t!("Common.previous").to_string())
                                .disabled(is_finished)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.current_step = ExportStep::Config;
                                    cx.notify();
                                }))
                        )
                    })
                    .when(current_step == ExportStep::Config, |this| {
                        this.child(
                            Button::new("next")
                                .primary()
                                .child(t!("Common.next").to_string())
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.current_step = ExportStep::Execute;
                                    cx.notify();
                                }))
                        )
                    })
                    .when(Self::should_show_start_button(current_step, is_running), |this| {
                        this.child(
                            Button::new("start")
                                .primary()
                                .child(t!("ImportExport.start_export").to_string())
                                .on_click(window.listener_for(&cx.entity(), |view, _, window, cx| {
                                    view.confirm_start_export(window, cx);
                                }))
                        )
                    })
                    .when(is_running, |this| {
                        this.child(
                            Button::new("cancel-export")
                                .loading(is_cancelling)
                                .disabled(is_cancelling)
                                .child(if is_cancelling {
                                    t!("ImportExport.export_cancelling").to_string()
                                } else {
                                    t!("Common.cancel").to_string()
                                })
                                .on_click(cx.listener(|view, _, _, cx| view.cancel_export(cx)))
                        )
                    })

                    .when(is_finished, |this| {
                        this.child(
                            Button::new("close")
                                .primary()
                                .child(t!("Common.finish").to_string())
                                .on_click(|_, window, cx| {
                                    let _ = one_core::window_close::close_window_for_reuse(window, cx);
                                })
                        )
                    }),
            );

        v_flex().w_full().h(px(600.0)).child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_button_is_visible_on_execute_step_after_export_finishes() {
        assert!(DataExportView::should_show_start_button(
            ExportStep::Execute,
            false
        ));
    }

    #[test]
    fn start_button_is_hidden_while_export_is_running_or_not_ready() {
        assert!(!DataExportView::should_show_start_button(
            ExportStep::Execute,
            true
        ));
        assert!(!DataExportView::should_show_start_button(
            ExportStep::Config,
            false
        ));
    }
}
