use super::DatabaseFormEvent;
use db::{GlobalDbState, plugin::DatabaseOperationRequest};
use gpui::{
    AnyView, App, AppContext, AsyncApp, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement, Render, Styled, Subscription, Window, div,
};
use gpui_component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Editor, EditorState, InputEvent, InputState},
    v_flex,
};
use one_core::gpui_tokio::Tokio;
use one_core::storage::DatabaseType;
use rust_i18n::t;

pub struct DatabaseEditorView {
    focus_handle: FocusHandle,
    form: AnyView,
    sql_preview: Entity<EditorState>,
    current_tab: EditorTab,
    is_edit_mode: bool,
    error_message: Entity<Option<String>>,
    database_name: Entity<String>,
    /// 表单生成的建库/改库 SQL，授权语句作为注释块追加在它后面。
    base_sql: Entity<String>,
    /// 追加到 SQL 预览末尾的授权注释块。
    grant_sql: Entity<String>,
    grant_enabled: Option<Entity<bool>>,
    grant_role_input: Option<Entity<InputState>>,
    grant_database_type: Option<DatabaseType>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy, PartialEq)]
enum EditorTab {
    Form,
    SqlPreview,
}

impl DatabaseEditorView {
    pub fn new<F>(
        form: Entity<F>,
        database_type: DatabaseType,
        is_edit_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        F: Render + EventEmitter<DatabaseFormEvent> + 'static,
    {
        let sql_preview = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(false)
        });
        let focus_handle = cx.focus_handle();
        let error_message = cx.new(|_| None);
        let database_name = cx.new(|_| String::new());
        let base_sql = cx.new(|_| String::new());
        let grant_sql = cx.new(|_| String::new());

        let is_edit = is_edit_mode;

        let database_name_clone = database_name.clone();
        let preview_database_type = database_type.clone();
        let form_subscription = cx.subscribe_in(
            &form,
            window,
            move |this, _form, event, window, cx| match event {
                DatabaseFormEvent::FormChanged(request) => {
                    database_name_clone.update(cx, |name, _| {
                        *name = request.database_name.clone();
                    });
                    this.update_sql_preview(
                        request,
                        preview_database_type.clone(),
                        is_edit,
                        window,
                        cx,
                    );
                }
            },
        );

        Self {
            focus_handle,
            form: form.into(),
            sql_preview,
            current_tab: EditorTab::Form,
            is_edit_mode,
            error_message,
            database_name,
            base_sql,
            grant_sql,
            grant_enabled: None,
            grant_role_input: None,
            grant_database_type: None,
            _subscriptions: vec![form_subscription],
        }
    }

    fn update_sql_preview(
        &mut self,
        request: &DatabaseOperationRequest,
        database_type: DatabaseType,
        is_edit_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = cx.active_window();
        let request = request.clone();
        let sql_preview = self.sql_preview.clone();
        let base_sql = self.base_sql.clone();
        let grant_sql = self.grant_sql.clone();
        let db_manager = cx.global::<GlobalDbState>().db_manager.clone();

        self.sql_preview.update(cx, |state, cx| {
            state.set_value(String::new(), window, cx);
        });

        let grant_enabled = self
            .grant_enabled
            .as_ref()
            .map(|enabled| *enabled.read(cx))
            .unwrap_or(false);
        let role = self
            .grant_role_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default();

        let preview_task = Tokio::spawn_result(cx, async move {
            let plugin = db_manager.get_plugin(&database_type)?;
            let sql = if is_edit_mode {
                plugin.build_modify_database_sql(&request)
            } else {
                plugin.build_create_database_sql_async(&request).await?
            };
            let grant = if is_edit_mode || !grant_enabled || role.is_empty() {
                String::new()
            } else {
                let statements = plugin.build_schema_grant_sql(Some("public"), &role);
                if statements.is_empty() {
                    String::new()
                } else {
                    grant_preview_comment(&statements)
                }
            };
            Ok((sql, grant))
        });

        cx.spawn(async move |_this, cx: &mut AsyncApp| {
            let (sql, grant) = preview_task.await.unwrap_or_else(|error| {
                (
                    format!("-- Failed to build SQL preview: {error}"),
                    String::new(),
                )
            });

            let Some(window_id) = window_id else {
                return;
            };
            let _ = cx.update_window(window_id, |_entity, window, cx| {
                grant_sql.update(cx, |current, _| *current = grant.clone());
                base_sql.update(cx, |base, _| *base = sql.clone());
                let preview = compose_preview(&sql, &grant);
                sql_preview.update(cx, |state, cx| {
                    state.set_value(preview, window, cx);
                });
            });
        })
        .detach();
    }

    pub fn get_sql(&self, cx: &App) -> String {
        self.sql_preview.read(cx).text().to_string()
    }

    pub fn get_database_name(&self, cx: &App) -> String {
        self.database_name.read(cx).clone()
    }

    pub fn set_save_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.error_message.update(cx, |msg, cx| {
            *msg = Some(error);
            cx.notify();
        });
    }

    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.error_message.update(cx, |msg, cx| {
            *msg = None;
            cx.notify();
        });
    }

    /// 绑定「建库后自动授权」开关与角色输入，实时把授权语句以注释形式追加到 SQL 预览。
    pub fn bind_grant_source(
        &mut self,
        grant_enabled: Entity<bool>,
        grant_role_input: Entity<InputState>,
        database_type: DatabaseType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(
            &grant_role_input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    this.refresh_grant_preview(window, cx);
                    cx.notify();
                }
            },
        );
        self._subscriptions.push(subscription);
        self.grant_enabled = Some(grant_enabled);
        self.grant_role_input = Some(grant_role_input);
        self.grant_database_type = Some(database_type);
        self.refresh_grant_preview(window, cx);
    }

    /// 按当前开关与角色刷新预览末尾的授权注释块。
    pub fn refresh_grant_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grant_enabled) = self.grant_enabled.as_ref() else {
            return;
        };
        let enabled = *grant_enabled.read(cx);
        let role = self
            .grant_role_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default();
        let text = if enabled && !role.is_empty() {
            let statements = self
                .grant_database_type
                .clone()
                .and_then(|database_type| {
                    cx.global::<GlobalDbState>()
                        .db_manager
                        .get_plugin(&database_type)
                        .ok()
                })
                .map(|plugin| plugin.build_schema_grant_sql(Some("public"), &role))
                .unwrap_or_default();
            if statements.is_empty() {
                String::new()
            } else {
                grant_preview_comment(&statements)
            }
        } else {
            String::new()
        };

        if *self.grant_sql.read(cx) == text {
            return;
        }
        self.grant_sql.update(cx, |slot, _| *slot = text.clone());
        let base = self.base_sql.read(cx).clone();
        let preview = compose_preview(&base, &text);
        self.sql_preview.update(cx, |state, cx| {
            state.set_value(preview, window, cx);
        });
    }

    pub fn is_edit_mode(&self) -> bool {
        self.is_edit_mode
    }
}

/// 把授权注释块拼到建库/改库 SQL 后面；空块直接返回原 SQL。
fn compose_preview(base: &str, grant: &str) -> String {
    if grant.is_empty() {
        base.to_string()
    } else if base.is_empty() {
        grant.to_string()
    } else {
        format!("{base}\n{grant}")
    }
}

/// 授权语句以注释形式追加，避免预览里的 SQL 被当成普通语句直接执行；
/// 真正的授权在建库成功后由程序连接到新库单独执行。
fn grant_preview_comment(statements: &[String]) -> String {
    let mut text = format!("-- {}", t!("EditorView.grant_preview_header"));
    for statement in statements {
        text.push_str("\n-- ");
        text.push_str(statement);
        text.push(';');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::compose_preview;

    #[test]
    fn compose_preview_appends_grant_block() {
        assert_eq!(
            "CREATE DATABASE x;",
            compose_preview("CREATE DATABASE x;", "")
        );
        assert_eq!(
            "CREATE DATABASE x;\n-- GRANT USAGE;",
            compose_preview("CREATE DATABASE x;", "-- GRANT USAGE;")
        );
        assert_eq!("-- GRANT USAGE;", compose_preview("", "-- GRANT USAGE;"));
    }
}

impl Focusable for DatabaseEditorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DatabaseEditorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form_button = if self.current_tab == EditorTab::Form {
            Button::new("tab_form")
                .label(t!("EditorView.form_tab").to_string())
                .primary()
        } else {
            Button::new("tab_form")
                .label(t!("EditorView.form_tab").to_string())
                .ghost()
        };

        let sql_button = if self.current_tab == EditorTab::SqlPreview {
            Button::new("tab_sql")
                .label(t!("EditorView.sql_preview_tab").to_string())
                .primary()
        } else {
            Button::new("tab_sql")
                .label(t!("EditorView.sql_preview_tab").to_string())
                .ghost()
        };

        let main_content = if self.current_tab == EditorTab::Form {
            div().flex_1().w_full().child(self.form.clone())
        } else {
            div()
                .flex_1()
                .w_full()
                .min_h_48()
                .child(Editor::new(&self.sql_preview).size_full().readonly(true))
        };

        let error_msg = self.error_message.read(cx).clone();

        let mut container = v_flex()
            .size_full()
            .child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(form_button.on_click(cx.listener(|this, _, _, cx| {
                        this.current_tab = EditorTab::Form;
                        cx.notify();
                    })))
                    .child(sql_button.on_click(cx.listener(|this, _, _, cx| {
                        this.current_tab = EditorTab::SqlPreview;
                        cx.notify();
                    }))),
            )
            .child(main_content);

        if let Some(msg) = error_msg {
            container = container.child(
                div()
                    .mx_4()
                    .mb_4()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(cx.theme().danger.opacity(0.12))
                    .text_color(cx.theme().danger)
                    .child(format!("✗ {}", msg)),
            );
        }

        container
    }
}
