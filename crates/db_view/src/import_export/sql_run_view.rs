// 1. 标准库导入
use std::path::PathBuf;
use std::time::Instant;

// 2. 外部 crate 导入（按字母顺序）
use gpui::{
    App, AppContext, AsyncApp, ClickEvent, Context, Entity, FocusHandle, Focusable, Hsla,
    InteractiveElement, IntoElement, ParentElement, PathPromptOptions, Render, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex, v_virtual_list,
};
use rust_i18n::t;
use std::rc::Rc;

// 3. 当前 crate 导入（按模块分组）
use db::{ExecOptions, GlobalDbState, SqlResult, SqlSource};
use one_core::storage::DatabaseType;

const DEFAULT_STOP_ON_ERROR: bool = true;

/// 连接或目标库无法确定时展示的占位符。
const UNKNOWN_VALUE: &str = "—";

/// 运行 SQL 文件时实际生效的目标库，以及它是否来自连接默认库而非右键的数据库节点。
#[derive(Debug, Clone, PartialEq, Eq)]
struct TargetDatabase {
    name: String,
    from_connection_default: bool,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// 解析运行 SQL 文件时真正生效的目标库。
///
/// 不是从数据库节点发起、或驱动不支持切库（如 Oracle）时会退回连接配置里的默认库，
/// 这里把该事实显式暴露出来，避免用户以为脚本落在别的库。
fn resolve_target_database(
    node_database: Option<&str>,
    connection_database: Option<&str>,
    supports_database_override: bool,
) -> Option<TargetDatabase> {
    match (supports_database_override, non_empty(node_database)) {
        (true, Some(name)) => Some(TargetDatabase {
            name: name.to_string(),
            from_connection_default: false,
        }),
        _ => non_empty(connection_database).map(|name| TargetDatabase {
            name: name.to_string(),
            from_connection_default: true,
        }),
    }
}

#[derive(Debug, Clone)]
struct LogEntry {
    file: String,
    message: String,
    is_error: bool,
}

pub struct SqlRunView {
    connection_id: String,
    database: Option<String>,
    schema: Option<String>,
    file_path: Entity<InputState>,
    pending_file_path: Entity<Option<String>>,
    stop_on_error: Entity<bool>,

    logs: Entity<Vec<LogEntry>>,
    scroll_handle: VirtualListScrollHandle,

    total_statements: Entity<u64>,
    success_count: Entity<u64>,
    error_count: Entity<u32>,
    elapsed_time: Entity<String>,
    progress: Entity<f32>,

    is_running: Entity<bool>,
    is_finished: Entity<bool>,
    start_time: Option<Instant>,

    focus_handle: FocusHandle,
}

impl SqlRunView {
    pub fn new(
        connection_id: impl Into<String>,
        database: Option<String>,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| Self {
            connection_id: connection_id.into(),
            database,
            schema,
            file_path: cx.new(|cx| InputState::new(window, cx)),
            pending_file_path: cx.new(|_| None),
            stop_on_error: cx.new(|_| DEFAULT_STOP_ON_ERROR),

            logs: cx.new(|_| Vec::new()),
            scroll_handle: VirtualListScrollHandle::new(),

            total_statements: cx.new(|_| 0),
            success_count: cx.new(|_| 0),
            error_count: cx.new(|_| 0),
            elapsed_time: cx.new(|_| "0.00s".to_string()),
            progress: cx.new(|_| 0.0),

            is_running: cx.new(|_| false),
            is_finished: cx.new(|_| false),
            start_time: None,

            focus_handle: cx.focus_handle(),
        })
    }

    /// 连接名、连接默认库，以及该驱动是否支持按库覆盖。
    fn connection_target_info(&self, cx: &App) -> (Option<String>, Option<String>, bool) {
        match cx.global::<GlobalDbState>().get_config(&self.connection_id) {
            Some(config) => (
                Some(config.name.to_string()),
                config.database.clone(),
                config.database_type != DatabaseType::Oracle,
            ),
            None => (None, None, true),
        }
    }

    /// 展示用目标信息：连接名、实际生效的库、是否退回了连接默认库。
    fn target_summary(&self, cx: &App) -> (String, String, bool) {
        let (connection_name, connection_database, supports_database_override) =
            self.connection_target_info(cx);
        let target = resolve_target_database(
            self.database.as_deref(),
            connection_database.as_deref(),
            supports_database_override,
        );
        let (database, from_connection_default) = match target {
            Some(target) => (target.name, target.from_connection_default),
            None => (UNKNOWN_VALUE.to_string(), false),
        };
        let connection = connection_name.unwrap_or_else(|| UNKNOWN_VALUE.to_string());
        (connection, database, from_connection_default)
    }

    fn add_log(
        cx: &AsyncApp,
        logs: &Entity<Vec<LogEntry>>,
        scroll_handle: &VirtualListScrollHandle,
        file: String,
        message: String,
        is_error: bool,
    ) {
        let logs_clone = logs.clone();
        let scroll_handle_clone = scroll_handle.clone();
        let _ = cx.update(|cx| {
            logs_clone.update(cx, |l, cx| {
                l.push(LogEntry {
                    file,
                    message,
                    is_error,
                });
                cx.notify();
            });
            scroll_handle_clone.scroll_to_bottom();
        });
    }

    fn should_show_start_button(is_running: bool) -> bool {
        !is_running
    }

    fn execution_options(stop_on_error: bool) -> ExecOptions {
        ExecOptions {
            stop_on_error,
            transactional: false,
            max_rows: None,
            streaming: false,
            reconnect_on_lost_connection: false,
            cancellation: None,
        }
    }

    fn select_file(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.pending_file_path.clone();
        let logs = self.logs.clone();
        let scroll_handle = self.scroll_handle.clone();
        let future = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            multiple: true,
            directories: false,
            prompt: Some(t!("SqlRun.select_sql_file").into()),
        });

        cx.spawn(async move |_, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = future.await {
                let mut path = String::new();
                for (i, path_buf) in paths.iter().enumerate() {
                    path.push_str(path_buf.to_str().unwrap_or(""));
                    if i < paths.len() - 1 {
                        path.push(';');
                    }
                }
                let _ = cx.update(|cx| {
                    pending.update(cx, |p, cx| {
                        *p = Some(path.clone());
                        cx.notify();
                    });
                });
                Self::add_log(
                    &cx,
                    &logs,
                    &scroll_handle,
                    "".to_string(),
                    t!("SqlRun.selected_file", path = path).to_string(),
                    false,
                );
            }
        })
        .detach();
    }

    /// 记录本次实际生效的目标库，便于事后核对 SQL 打到了哪个库。
    fn log_target_database(&mut self, cx: &mut Context<Self>) {
        let (_, connection_database, supports_database_override) = self.connection_target_info(cx);
        let target = resolve_target_database(
            self.database.as_deref(),
            connection_database.as_deref(),
            supports_database_override,
        );
        let Some(target) = target else {
            return;
        };
        // 同时写日志文件：真机排查时能直接从运行日志确认 SQL 打到哪个库。
        tracing::info!(
            connection_id = %self.connection_id,
            database = %target.name,
            from_connection_default = target.from_connection_default,
            schema = %self.schema.as_deref().unwrap_or_default(),
            "运行 SQL 文件：目标库已确定"
        );
        let message = if target.from_connection_default {
            t!("SqlRun.target_database_default_log", database = target.name).to_string()
        } else {
            t!("SqlRun.target_database_log", database = target.name).to_string()
        };
        self.logs.update(cx, |logs, cx| {
            logs.push(LogEntry {
                file: "".to_string(),
                message,
                is_error: false,
            });
            cx.notify();
        });
        self.scroll_handle.scroll_to_bottom();
    }

    /// 顶部只读目标信息（连接 / 数据库 / 模式），让用户在开始执行前就知道 SQL 打到哪个库。
    fn render_target_summary(&self, cx: &App) -> impl IntoElement {
        let (connection, database, uses_default_database) = self.target_summary(cx);
        let schema = self
            .schema
            .clone()
            .unwrap_or_else(|| UNKNOWN_VALUE.to_string());
        let muted = cx.theme().muted_foreground;

        h_flex()
            .gap_4()
            .items_center()
            .child(Self::target_field(
                t!("SqlRun.connection_label").to_string(),
                connection,
                muted,
            ))
            .child(Self::target_field(
                t!("SqlRun.database_label").to_string(),
                database,
                muted,
            ))
            .when(uses_default_database, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("SqlRun.default_database_hint").to_string()),
                )
            })
            .child(Self::target_field(
                t!("SqlRun.schema_label").to_string(),
                schema,
                muted,
            ))
    }

    fn target_field(label: String, value: String, muted: Hsla) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_center()
            .child(div().text_color(muted).child(label))
            .child(div().child(value))
    }

    fn start_run(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if *self.is_running.read(cx) {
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

        self.start_time = Some(Instant::now());

        let global_state = cx.global::<GlobalDbState>().clone();
        let connection_id = self.connection_id.clone();
        let database = self.database.clone();
        let schema = self.schema.clone();
        let file_path_str = self.file_path.read(cx).text().to_string();
        let stop_on_error = *self.stop_on_error.read(cx);
        let logs = self.logs.clone();
        let scroll_handle = self.scroll_handle.clone();
        let total_statements = self.total_statements.clone();
        let success_count = self.success_count.clone();
        let error_count = self.error_count.clone();
        let elapsed_time = self.elapsed_time.clone();
        let progress = self.progress.clone();
        let is_running = self.is_running.clone();
        let is_finished = self.is_finished.clone();
        let start_time = self.start_time;

        if file_path_str.is_empty() {
            self.logs.update(cx, |l, cx| {
                l.push(LogEntry {
                    file: "".to_string(),
                    message: t!("SqlRun.select_sql_file_required").to_string(),
                    is_error: true,
                });
                cx.notify();
            });
            self.scroll_handle.scroll_to_bottom();
            self.is_running.update(cx, |r, cx| {
                *r = false;
                cx.notify();
            });
            return;
        }

        self.log_target_database(cx);

        cx.spawn(async move |_, cx: &mut AsyncApp| {
            let files: Vec<String> = file_path_str
                .split(';')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            let total_files = files.len();
            let mut last_progress_update = Instant::now();

            for (file_index, file_path) in files.iter().enumerate() {
                Self::add_log(
                    &cx,
                    &logs,
                    &scroll_handle,
                    file_path.clone(),
                    t!(
                        "SqlRun.start_processing_file",
                        current = file_index + 1,
                        total = total_files
                    )
                    .to_string(),
                    false,
                );

                let conn_id = connection_id.clone();
                let opts = Self::execution_options(stop_on_error);

                let rx_result = global_state.execute_streaming(
                    cx,
                    conn_id,
                    SqlSource::File(PathBuf::from(file_path)),
                    database.clone(),
                    schema.clone(),
                    Some(opts),
                );

                let mut rx = match rx_result {
                    Ok(rx) => rx,
                    Err(e) => {
                        Self::add_log(
                            &cx,
                            &logs,
                            &scroll_handle,
                            file_path.clone(),
                            t!("SqlRun.execute_failed", error = e).to_string(),
                            true,
                        );
                        let _ = cx.update(|cx| {
                            error_count.update(cx, |e, cx| {
                                *e += 1;
                                cx.notify();
                            });
                        });

                        if stop_on_error {
                            let _ = cx.update(|cx| {
                                is_running.update(cx, |r, cx| {
                                    *r = false;
                                    cx.notify();
                                });
                            });
                            return;
                        }
                        continue;
                    }
                };

                while let Some(streaming_progress) = rx.recv().await {
                    let is_error = streaming_progress.result.is_error();
                    let now = Instant::now();

                    if is_error {
                        let error_msg = if let SqlResult::Error(e) = &streaming_progress.result {
                            e.message.clone()
                        } else {
                            t!("SqlRun.unknown_error").to_string()
                        };

                        Self::add_log(
                            &cx,
                            &logs,
                            &scroll_handle,
                            file_path.clone(),
                            t!(
                                "SqlRun.statement_failed",
                                statement = streaming_progress.current,
                                error = error_msg
                            )
                            .to_string(),
                            true,
                        );

                        let _ = cx.update(|cx| {
                            error_count.update(cx, |e, cx| {
                                *e += 1;
                                cx.notify();
                            });
                        });

                        if stop_on_error {
                            let elapsed =
                                start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);
                            let file_progress = streaming_progress.progress_percent();
                            let overall_progress = ((file_index as f32 * 100.0 + file_progress)
                                / total_files as f32)
                                .min(100.0);
                            let _ = cx.update(|cx| {
                                is_running.update(cx, |r, cx| {
                                    *r = false;
                                    cx.notify();
                                });
                                // 遇错停止时也要刷新统计，否则界面停在「总语句 0 / 时间 0.00s」。
                                elapsed_time.update(cx, |t, cx| {
                                    *t = format!("{:.2}s", elapsed);
                                    cx.notify();
                                });
                                total_statements.update(cx, |t, cx| {
                                    *t = streaming_progress.current as u64;
                                    cx.notify();
                                });
                                progress.update(cx, |pr, cx| {
                                    *pr = overall_progress;
                                    cx.notify();
                                });
                            });
                            return;
                        }
                    } else {
                        let _ = cx.update(|cx| {
                            success_count.update(cx, |s, cx| {
                                *s += 1;
                                cx.notify();
                            });
                        });
                    }

                    if now.duration_since(last_progress_update).as_millis() >= 200 || is_error {
                        last_progress_update = now;
                        let elapsed = start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);

                        let file_progress = streaming_progress.progress_percent();
                        let overall_progress = ((file_index as f32 * 100.0 + file_progress)
                            / total_files as f32)
                            .min(100.0);

                        if !is_error {
                            Self::add_log(
                                &cx,
                                &logs,
                                &scroll_handle,
                                file_path.clone(),
                                t!(
                                    "SqlRun.executed_statements",
                                    count = streaming_progress.current,
                                    progress = format!("{:.1}", file_progress)
                                )
                                .to_string(),
                                false,
                            );
                        }

                        let _ = cx.update(|cx| {
                            elapsed_time.update(cx, |t, cx| {
                                *t = format!("{:.2}s", elapsed);
                                cx.notify();
                            });

                            total_statements.update(cx, |t, cx| {
                                *t = streaming_progress.current as u64;
                                cx.notify();
                            });

                            progress.update(cx, |pr, cx| {
                                *pr = overall_progress;
                                cx.notify();
                            });
                        });
                    }
                }

                Self::add_log(
                    &cx,
                    &logs,
                    &scroll_handle,
                    file_path.clone(),
                    t!("SqlRun.file_completed").to_string(),
                    false,
                );
            }

            let elapsed = start_time.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0);

            Self::add_log(
                &cx,
                &logs,
                &scroll_handle,
                "".to_string(),
                t!("SqlRun.all_completed", elapsed = format!("{:.2}", elapsed)).to_string(),
                false,
            );

            let _ = cx.update(|cx| {
                progress.update(cx, |p, cx| {
                    *p = 100.0;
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
        })
        .detach();
    }
}

impl Focusable for SqlRunView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Clone for SqlRunView {
    fn clone(&self) -> Self {
        Self {
            connection_id: self.connection_id.clone(),
            database: self.database.clone(),
            schema: self.schema.clone(),
            file_path: self.file_path.clone(),
            pending_file_path: self.pending_file_path.clone(),
            stop_on_error: self.stop_on_error.clone(),

            logs: self.logs.clone(),
            scroll_handle: self.scroll_handle.clone(),

            total_statements: self.total_statements.clone(),
            success_count: self.success_count.clone(),
            error_count: self.error_count.clone(),
            elapsed_time: self.elapsed_time.clone(),
            progress: self.progress.clone(),

            is_running: self.is_running.clone(),
            is_finished: self.is_finished.clone(),
            start_time: self.start_time,

            focus_handle: self.focus_handle.clone(),
        }
    }
}

impl Render for SqlRunView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(path) = self.pending_file_path.read(cx).clone() {
            self.file_path.update(cx, |state, cx| {
                state.replace(path, window, cx);
            });
            self.pending_file_path.update(cx, |p, _| *p = None);
        }

        let is_running = *self.is_running.read(cx);
        let is_finished = *self.is_finished.read(cx);
        let progress_value = *self.progress.read(cx);
        let total_stmts = *self.total_statements.read(cx);
        let success = *self.success_count.read(cx);
        let errors = *self.error_count.read(cx);
        let elapsed = self.elapsed_time.read(cx).clone();
        let logs = self.logs.read(cx).clone();
        let target_summary = self.render_target_summary(cx);

        let content = v_flex()
            .w_full()
            .h(px(500.0))
            .gap_3()
            .p_4()
            .child(target_summary)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w_24()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("SqlRun.sql_file_label").to_string()),
                    )
                    .child(Input::new(&self.file_path).w_full())
                    .child(
                        Button::new("select_file")
                            .small()
                            .child(t!("SqlRun.browse").to_string())
                            .disabled(is_running)
                            .on_click(window.listener_for(
                                &cx.entity(),
                                |view, _: &ClickEvent, window, cx| {
                                    view.select_file(window, cx);
                                },
                            )),
                    ),
            )
            .child(
                h_flex().gap_4().child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Switch::new("stop_on_error")
                                .checked(*self.stop_on_error.read(cx))
                                .disabled(is_running)
                                .on_click(cx.listener(|view, checked, _, cx| {
                                    view.stop_on_error.update(cx, |value, cx| {
                                        *value = *checked;
                                        cx.notify();
                                    });
                                })),
                        )
                        .child(t!("SqlRun.stop_on_error").to_string()),
                ),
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
                                    .child(t!("SqlRun.total_statements").to_string()),
                            )
                            .child(div().child(total_stmts.to_string())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlRun.success_label").to_string()),
                            )
                            .child(div().child(success.to_string())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlRun.error_label").to_string()),
                            )
                            .child(
                                div()
                                    .text_color(if errors > 0 {
                                        cx.theme().danger
                                    } else {
                                        cx.theme().foreground
                                    })
                                    .child(errors.to_string()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("SqlRun.time_label").to_string()),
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
                            let text_len = if entry.file.is_empty() {
                                entry.message.len() + 6
                            } else {
                                let short_file_len = entry
                                    .file
                                    .split('/')
                                    .next_back()
                                    .map(|s| s.len())
                                    .unwrap_or(entry.file.len());
                                short_file_len + entry.message.len() + 8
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
                    .w_full()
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
                                            let text = if entry.file.is_empty() {
                                                format!("[RUN] {}", entry.message)
                                            } else {
                                                let short_file = entry
                                                    .file
                                                    .split('/')
                                                    .next_back()
                                                    .unwrap_or(&entry.file);
                                                format!("[RUN] {}> {}", short_file, entry.message)
                                            };
                                            let is_error = entry.is_error;
                                            let item_height = item_sizes
                                                .get(idx)
                                                .map(|s| s.height)
                                                .unwrap_or(px(20.));
                                            div()
                                                .id(("log-entry", idx))
                                                .w_full()
                                                .text_xs()
                                                .h(item_height)
                                                .text_color(if is_error {
                                                    cx.theme().danger
                                                } else {
                                                    cx.theme().foreground
                                                })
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
                                .child(t!("SqlRun.execute").to_string())
                                .on_click(window.listener_for(
                                    &cx.entity(),
                                    |view, _: &ClickEvent, window, cx| {
                                        view.start_run(window, cx);
                                    },
                                )),
                        )
                    })
                    .when(is_running, |this| {
                        this.child(
                            Button::new("running")
                                .loading(true)
                                .child(t!("SqlRun.executing").to_string()),
                        )
                    })
                    .when(is_finished, |this| {
                        this.child(
                            Button::new("close")
                                .child(t!("SqlRun.close").to_string())
                                .on_click(|_, window, cx| {
                                    let _ =
                                        one_core::window_close::close_window_for_reuse(window, cx);
                                }),
                        )
                    }),
            );

        v_flex().w_full().h(px(520.0)).child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_button_is_visible_after_sql_run_finishes() {
        assert!(SqlRunView::should_show_start_button(false));
    }

    #[test]
    fn start_button_is_hidden_while_sql_run_is_running() {
        assert!(!SqlRunView::should_show_start_button(true));
    }

    #[test]
    fn sql_file_run_stops_on_first_error_by_default() {
        let options = SqlRunView::execution_options(DEFAULT_STOP_ON_ERROR);

        assert!(options.stop_on_error);
        assert!(!options.transactional);
        assert!(options.max_rows.is_none());
        assert!(!options.streaming);
    }

    #[test]
    fn target_database_prefers_the_clicked_database_node() {
        let target = resolve_target_database(Some("gzss-pro"), Some("postgres"), true)
            .expect("应当解析出目标库");

        assert_eq!(target.name, "gzss-pro");
        assert!(!target.from_connection_default);
    }

    #[test]
    fn target_database_falls_back_to_the_connection_database() {
        let target =
            resolve_target_database(None, Some("postgres"), true).expect("应当退回连接默认库");

        assert_eq!(target.name, "postgres");
        assert!(target.from_connection_default);
    }

    #[test]
    fn target_database_ignores_node_database_when_driver_cannot_switch() {
        let target = resolve_target_database(Some("gzss-pro"), Some("ORCL"), false)
            .expect("不支持切库时应使用连接默认库");

        assert_eq!(target.name, "ORCL");
        assert!(target.from_connection_default);
    }

    #[test]
    fn target_database_is_unknown_without_any_database() {
        assert_eq!(resolve_target_database(None, None, true), None);
        assert_eq!(resolve_target_database(Some("  "), Some(""), true), None);
    }

    #[test]
    fn target_database_treats_blank_node_database_as_missing() {
        let target = resolve_target_database(Some(""), Some("postgres"), true)
            .expect("空库名应当退回连接默认库");

        assert_eq!(target.name, "postgres");
        assert!(target.from_connection_default);
    }

    #[test]
    fn target_database_uses_node_database_when_connection_has_none() {
        let target =
            resolve_target_database(Some("gzss-pro"), None, true).expect("节点带库名时应直接使用");

        assert_eq!(target.name, "gzss-pro");
        assert!(!target.from_connection_default);
    }
}
