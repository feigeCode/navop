use connection_form::credential::resolve_connection_for_runtime;
use connection_form::credential::{
    CredentialCapabilities, CredentialPickerConfig, CredentialPickerEvent,
    CredentialReferencePicker, create_credential_picker,
};
use connection_form::team::{
    TeamSelectItem, connection_sync_controls_visible_in, create_team_select, refresh_team_options,
    refresh_teams_tooltip, resolve_team_assignment, selected_team_id, team_label,
    team_management_enabled,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, AsyncApp, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    WeakEntity, Window, div, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    select::{Select, SelectItem, SelectState},
    v_flex,
};
use one_assets::IconName;
use one_core::cloud_sync::TeamOption;
use one_core::connection_notifier::{ConnectionDataEvent, get_notifier};
use one_core::gpui_tokio::Tokio;
use one_core::storage::traits::Repository;
use one_core::storage::{
    StoredConnection, TelnetBackspaceCode, TelnetLoginStep, TelnetParams, Workspace,
};
use rust_i18n::t;

/// Telnet 表单窗口配置。`Clone` 见 `one_core::popup_window::open_reusable_popup_window`。
#[derive(Clone)]
pub struct TelnetFormWindowConfig {
    pub editing_connection: Option<StoredConnection>,
    /// 复制已有连接时提供：仅用于预填，不进入编辑态（保存为新连接）。
    pub initial_connection: Option<StoredConnection>,
    /// 新建连接向导打开时指定的目标分组：仅新建（非编辑、非复制）时预选，用户仍可修改。
    pub initial_workspace_id: Option<i64>,
    pub workspaces: Vec<Workspace>,
    pub teams: Vec<TeamOption>,
}

impl TelnetFormWindowConfig {
    pub fn is_editing(&self) -> bool {
        self.editing_connection.is_some()
    }

    fn connection_to_load(&self) -> Option<&StoredConnection> {
        self.editing_connection
            .as_ref()
            .or(self.initial_connection.as_ref())
    }
}

#[derive(Clone, Default, PartialEq)]
struct WorkspaceSelectItem {
    id: Option<i64>,
    name: String,
}

impl WorkspaceSelectItem {
    fn none() -> Self {
        Self {
            id: None,
            name: t!("Common.none").to_string(),
        }
    }

    fn from_workspace(ws: &Workspace) -> Self {
        Self {
            id: ws.id,
            name: ws.name.clone(),
        }
    }
}

impl SelectItem for WorkspaceSelectItem {
    type Value = Option<i64>;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TelnetBackspaceSelectItem {
    code: TelnetBackspaceCode,
}

impl SelectItem for TelnetBackspaceSelectItem {
    type Value = TelnetBackspaceCode;

    fn title(&self) -> SharedString {
        self.code.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.code
    }
}

#[derive(Clone)]
struct TelnetLoginStepInput {
    expect_input: Entity<InputState>,
    send_input: Entity<InputState>,
}

pub struct TelnetFormWindow {
    focus_handle: FocusHandle,
    is_editing: bool,
    editing_id: Option<i64>,
    editing_cloud_id: Option<String>,
    editing_last_synced_at: Option<i64>,
    editing_owner_id: Option<String>,
    metadata_source: Option<StoredConnection>,

    // 基本信息
    name_input: Entity<InputState>,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    backspace_code_select: Entity<SelectState<Vec<TelnetBackspaceSelectItem>>>,
    workspace_select: Entity<SelectState<Vec<WorkspaceSelectItem>>>,
    team_select: Entity<SelectState<Vec<TeamSelectItem>>>,
    remark_input: Entity<TextareaState>,
    credential_picker: Entity<CredentialReferencePicker>,
    login_script_rows: Vec<TelnetLoginStepInput>,
    sync_enabled: bool,

    is_testing: bool,
    test_result: Option<Result<(), String>>,
}

/// 端口留空或非法时回退的默认值，与 SSH 表单的 22 同义。
const TELNET_DEFAULT_PORT: u16 = 23;

fn collect_login_script_steps(
    rows: impl IntoIterator<Item = (String, String)>,
) -> Option<Vec<TelnetLoginStep>> {
    let mut steps = Vec::new();
    for (expect, send) in rows {
        if expect.trim().is_empty() {
            if send.trim().is_empty() {
                continue;
            }
            return None;
        }
        let Ok(expect_regex) = regex::bytes::Regex::new(&expect) else {
            return None;
        };
        if expect_regex.is_match(b"") {
            return None;
        }
        steps.push(TelnetLoginStep { expect, send });
    }
    Some(steps)
}

impl TelnetFormWindow {
    pub fn new(
        config: TelnetFormWindowConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_editing = config.is_editing();
        let connection_to_load = config.connection_to_load().cloned();
        let editing_id = config.editing_connection.as_ref().and_then(|c| c.id);
        let editing_cloud_id = config
            .editing_connection
            .as_ref()
            .and_then(|c| c.cloud_id.clone());
        let editing_last_synced_at = config
            .editing_connection
            .as_ref()
            .and_then(|c| c.last_synced_at);
        let editing_owner_id = config
            .editing_connection
            .as_ref()
            .and_then(|c| c.owner_id.clone());

        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("Telnet.name_placeholder")));
        let host_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("Telnet.host_placeholder")));
        // 端口统一为普通输入框（与 SSH 表单一致）：新建时预填默认端口。
        let port_input = cx.new(|cx| {
            let default_port = TELNET_DEFAULT_PORT.to_string();
            let mut state = InputState::new(window, cx).placeholder(default_port.clone());
            state.set_value(&default_port, window, cx);
            state
        });
        let remark_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("Telnet.remark_placeholder"))
                .auto_grow(3, 10)
        });

        let backspace_code_items = TelnetBackspaceCode::all()
            .iter()
            .copied()
            .map(|code| TelnetBackspaceSelectItem { code })
            .collect::<Vec<_>>();
        let backspace_code_select = cx.new(|cx| {
            let mut state = SelectState::new(backspace_code_items, None, window, cx);
            state.set_selected_value(&TelnetBackspaceCode::default(), window, cx);
            state
        });

        // 工作区选择
        let mut workspace_items = vec![WorkspaceSelectItem::none()];
        workspace_items.extend(
            config
                .workspaces
                .iter()
                .map(WorkspaceSelectItem::from_workspace),
        );
        let workspace_select =
            cx.new(|cx| SelectState::new(workspace_items, Some(Default::default()), window, cx));

        let team_select = create_team_select(&config.teams, None, window, cx);

        let mut sync_enabled = true;
        // 已有连接（编辑或复制）会回填自己的分组；只有完全没有预填时才用新建向导指定的分组。
        let mut workspace_id: Option<i64> = if connection_to_load.is_some() {
            None
        } else {
            config.initial_workspace_id
        };
        let mut team_id: Option<String> = None;
        let mut credential_reference = None;
        let mut login_script_steps = Vec::new();

        // 编辑 / 复制模式：加载已有数据
        if let Some(ref conn) = connection_to_load {
            sync_enabled = conn.sync_enabled;

            if let Ok(params) = conn.to_telnet_params() {
                name_input.update(cx, |s, cx| s.set_value(&conn.name, window, cx));
                host_input.update(cx, |s, cx| s.set_value(&params.host, window, cx));
                let port = params.port.to_string();
                port_input.update(cx, |s, cx| s.set_value(&port, window, cx));
                backspace_code_select.update(cx, |select, cx| {
                    select.set_selected_value(&params.backspace_code, window, cx);
                });
                credential_reference = params.credential_reference.clone();
                login_script_steps = params.login_script;
            }
            workspace_id = conn.workspace_id;
            team_id = conn.team_id.clone();

            if let Some(ref remark) = conn.remark {
                remark_input.update(cx, |s, cx| s.set_value(remark, window, cx));
            }
        }

        if let Some(ws_id) = workspace_id {
            workspace_select.update(cx, |select, cx| {
                select.set_selected_value(&Some(ws_id), window, cx);
            });
        }

        if let Some(ref tid) = team_id {
            team_select.update(cx, |select, cx| {
                select.set_selected_value(&Some(tid.clone()), window, cx);
            });
        }

        let credential_picker = create_credential_picker(
            CredentialPickerConfig::new("telnet-credential", CredentialCapabilities::login())
                .reference(credential_reference),
            window,
            cx,
        );
        cx.subscribe(&credential_picker, |_, _, _: &CredentialPickerEvent, cx| {
            cx.notify()
        })
        .detach();

        let login_script_rows = login_script_steps
            .into_iter()
            .map(|step| {
                let row = Self::new_login_script_row(window, cx);
                row.expect_input
                    .update(cx, |input, cx| input.set_value(&step.expect, window, cx));
                row.send_input
                    .update(cx, |input, cx| input.set_value(&step.send, window, cx));
                row
            })
            .collect();

        Self {
            focus_handle: cx.focus_handle(),
            is_editing,
            editing_id,
            editing_cloud_id,
            editing_last_synced_at,
            editing_owner_id,
            metadata_source: connection_to_load,
            name_input,
            host_input,
            port_input,
            backspace_code_select,
            workspace_select,
            team_select,
            remark_input,
            credential_picker,
            login_script_rows,
            sync_enabled,
            is_testing: false,
            test_result: None,
        }
    }

    fn new_login_script_row(window: &mut Window, cx: &mut Context<Self>) -> TelnetLoginStepInput {
        TelnetLoginStepInput {
            expect_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("Telnet.login_script_expect_placeholder"))
            }),
            send_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t!("Telnet.login_script_send_placeholder"))
            }),
        }
    }

    fn add_login_script_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.login_script_rows
            .push(Self::new_login_script_row(window, cx));
        cx.notify();
    }

    fn remove_login_script_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.login_script_rows.len() {
            self.login_script_rows.remove(index);
            cx.notify();
        }
    }

    fn collect_login_script(&self, cx: &App) -> Option<Vec<TelnetLoginStep>> {
        collect_login_script_steps(self.login_script_rows.iter().map(|row| {
            (
                row.expect_input.read(cx).text().to_string(),
                row.send_input.read(cx).text().to_string(),
            )
        }))
    }

    fn get_workspace_id(&self, cx: &App) -> Option<i64> {
        self.workspace_select
            .read(cx)
            .selected_value()
            .cloned()
            .flatten()
    }

    fn get_team_id(&self, cx: &App) -> Option<String> {
        selected_team_id(&self.team_select, cx)
    }

    fn request_team_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        refresh_team_options(&self.team_select, window, cx);
    }

    fn get_host(&self, cx: &App) -> String {
        self.host_input
            .read(cx)
            .text()
            .to_string()
            .trim()
            .to_string()
    }

    fn get_port(&self, cx: &App) -> Option<u16> {
        // 与 SSH 表单一致：端口只由输入框决定，留空或非法时回退默认端口。
        self.port_input
            .read(cx)
            .text()
            .to_string()
            .trim()
            .parse::<u16>()
            .ok()
            .or(Some(TELNET_DEFAULT_PORT))
    }

    fn build_telnet_params(&self, cx: &App) -> Option<TelnetParams> {
        let host = self.get_host(cx);
        if host.is_empty() {
            return None;
        }
        let port = self.get_port(cx)?;
        if port == 0 {
            return None;
        }
        let login_script = self.collect_login_script(cx)?;
        Some(TelnetParams {
            host,
            port,
            credential_reference: self.credential_picker.read(cx).selected_reference(),
            prompt_username: None,
            prompt_password: None,
            backspace_code: self
                .backspace_code_select
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or_default(),
            login_script,
        })
    }

    fn validation_error(&self, cx: &App) -> Option<String> {
        if self.get_host(cx).is_empty() || self.get_port(cx).is_none_or(|port| port == 0) {
            return Some(t!("Telnet.validation_error").to_string());
        }
        if self.collect_login_script(cx).is_none() {
            return Some(t!("Telnet.login_script_validation_error").to_string());
        }
        None
    }

    fn on_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.build_telnet_params(cx) else {
            self.test_result = Some(Err(self
                .validation_error(cx)
                .unwrap_or_else(|| t!("Telnet.validation_error").to_string())));
            cx.notify();
            return;
        };
        let params = match resolve_telnet_test_params(params, cx) {
            Ok(params) => params,
            Err(error) => {
                self.test_result = Some(Err(error));
                cx.notify();
                return;
            }
        };

        self.is_testing = true;
        self.test_result = None;
        cx.notify();

        let window_handle = window.window_handle();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let spawn_result = Tokio::spawn_result(cx, async move {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    tokio::net::TcpStream::connect((params.host.as_str(), params.port)),
                )
                .await
                .map_err(|_| anyhow::anyhow!(t!("Telnet.test_timeout").to_string()))?
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                Ok::<(), anyhow::Error>(())
            })
            .await;

            let _ = cx.update_window(window_handle, |_, _window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.is_testing = false;
                    this.test_result = Some(match spawn_result {
                        Ok(()) => Ok(()),
                        Err(error) => Err(format!("{error:#}")),
                    });
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn on_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.build_telnet_params(cx) else {
            self.test_result = Some(Err(self
                .validation_error(cx)
                .unwrap_or_else(|| t!("Telnet.validation_error").to_string())));
            cx.notify();
            return;
        };

        let name = self.name_input.read(cx).text().to_string();
        let name = if name.is_empty() {
            format!("{}:{}", params.host, params.port)
        } else {
            name
        };

        let workspace_id = self.get_workspace_id(cx);
        let mut conn = StoredConnection::new_telnet(name, params, workspace_id);
        conn.sync_enabled = self.sync_enabled;
        let assignment = match resolve_team_assignment(
            self.get_team_id(cx),
            self.is_editing,
            self.editing_owner_id.clone(),
            cx,
        ) {
            Ok(assignment) => assignment,
            Err(error) => {
                self.test_result = Some(Err(error.to_string()));
                cx.notify();
                return;
            }
        };
        conn.team_id = assignment.team_id;
        conn.owner_id = assignment.owner_id;
        if self.is_editing {
            conn.id = self.editing_id;
            conn.cloud_id = self.editing_cloud_id.clone();
            conn.last_synced_at = self.editing_last_synced_at;
        }

        let remark = self.remark_input.read(cx).text().to_string();
        if !remark.is_empty() {
            conn.remark = Some(remark);
        }
        self.apply_preserved_metadata(&mut conn);

        let storage = cx
            .global::<one_core::storage::GlobalStorageState>()
            .storage
            .clone();
        let is_editing = self.is_editing;

        let result: Result<StoredConnection, anyhow::Error> = (|| {
            let repo = storage
                .get::<one_core::storage::ConnectionRepository>()
                .ok_or_else(|| anyhow::anyhow!("ConnectionRepository not found"))?;

            if is_editing {
                repo.update(&mut conn)?;
            } else {
                repo.insert(&mut conn)?;
            }
            Ok(conn)
        })();

        match result {
            Ok(saved_conn) => {
                // 保存已经落地：先把表单切到「已保存」（编辑）状态，再关窗。
                // 关窗返回 `Retained` 时窗口会留在屏幕上（隐藏失败），没有这一步用户再点
                // 一次「保存」就会按「新建」再插一条连接。
                self.mark_saved(&saved_conn, cx);
                if let Some(notifier) = get_notifier(cx) {
                    let event = if is_editing {
                        ConnectionDataEvent::ConnectionUpdated {
                            connection: saved_conn,
                        }
                    } else {
                        ConnectionDataEvent::ConnectionCreated {
                            connection: saved_conn,
                        }
                    };
                    notifier.update(cx, |_, cx| {
                        cx.emit(event);
                    });
                }
                let _ = one_core::window_close::close_window_after_save(window, cx);
            }
            Err(error) => {
                let message = t!("Telnet.save_failed", error = error).to_string();
                tracing::error!("{}", message);
                self.test_result = Some(Err(message));
                cx.notify();
            }
        }
    }

    fn apply_preserved_metadata(&self, conn: &mut StoredConnection) {
        if let Some(source) = &self.metadata_source {
            conn.ai_access_level = source.ai_access_level;
        }
    }

    /// 保存已经落地：把表单切到「已保存」（编辑）状态。
    ///
    /// 不能依赖「窗口反正会消失」来结束这轮操作：关闭漏斗返回 `Retained` 时窗口会留在
    /// 屏幕上（隐藏失败），没有这一步用户再点一次「保存」会按「新建」再插一条。
    fn mark_saved(&mut self, saved: &StoredConnection, cx: &mut Context<Self>) {
        self.is_editing = true;
        self.editing_id = saved.id;
        self.editing_cloud_id = saved.cloud_id.clone();
        self.editing_last_synced_at = saved.last_synced_at;
        self.editing_owner_id = saved.owner_id.clone();
        cx.notify();
    }

    fn on_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = one_core::window_close::close_window_for_reuse(window, cx);
    }

    fn render_form_row(&self, label: &str, child: impl IntoElement) -> impl IntoElement {
        h_flex()
            .gap_3()
            .items_center()
            .child(
                div()
                    .w(px(100.0))
                    .text_sm()
                    .text_right()
                    .child(label.to_string()),
            )
            .child(div().flex_1().child(child))
    }
}

fn resolve_telnet_test_params(params: TelnetParams, cx: &App) -> Result<TelnetParams, String> {
    let connection =
        StoredConnection::new_telnet("Telnet connection test".to_string(), params, None);
    resolve_connection_for_runtime(connection, cx).and_then(|connection| {
        connection
            .to_telnet_params()
            .map_err(|error| error.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use one_core::cloud_sync::{TeamKeyCacheStatus, TeamOption};
    use one_core::settings::AppSettings;
    use one_core::storage::TeamMembershipState;

    #[test]
    fn collect_login_script_steps_skips_blank_rows() {
        let steps = collect_login_script_steps(vec![
            ("".to_string(), "".to_string()),
            ("  ".to_string(), "\t".to_string()),
            ("login:".to_string(), "admin".to_string()),
        ]);

        assert_eq!(
            steps,
            Some(vec![TelnetLoginStep {
                expect: "login:".to_string(),
                send: "admin".to_string(),
            }])
        );
    }

    #[test]
    fn collect_login_script_steps_rejects_send_without_expect() {
        assert_eq!(
            collect_login_script_steps(vec![("".to_string(), "admin".to_string())]),
            None
        );
        assert_eq!(
            collect_login_script_steps(vec![("   ".to_string(), "admin".to_string())]),
            None
        );
    }

    #[test]
    fn collect_login_script_steps_preserves_non_blank_text() {
        assert_eq!(
            collect_login_script_steps(vec![("login:  ".to_string(), "  admin\r".to_string(),)]),
            Some(vec![TelnetLoginStep {
                expect: "login:  ".to_string(),
                send: "  admin\r".to_string(),
            }])
        );
    }

    #[test]
    fn collect_login_script_steps_rejects_invalid_regex() {
        assert_eq!(
            collect_login_script_steps(vec![("(?i)(login".to_string(), "admin".to_string())]),
            None
        );
    }

    #[test]
    fn collect_login_script_steps_rejects_regex_that_matches_empty_input() {
        assert_eq!(
            collect_login_script_steps(vec![("a*".to_string(), "admin".to_string())]),
            None
        );
    }

    #[test]
    fn connection_test_resolves_keychain_reference_before_opening_tcp_socket() {
        let source = include_str!("telnet_form_window.rs");
        let on_test = source
            .split("fn on_test(")
            .nth(1)
            .and_then(|source| source.split("fn on_save(").next())
            .expect("Telnet on_test source");

        let resolve = on_test
            .find("resolve_telnet_test_params")
            .expect("runtime credential resolution");
        let connect = on_test
            .find("TcpStream::connect")
            .expect("Telnet TCP connection");
        assert!(resolve < connect);
        assert!(source.contains("resolve_connection_for_runtime(connection, cx)"));
        assert!(source.contains(".to_telnet_params()"));
    }
    fn telnet_connection_with_metadata(
        name: &str,
        host: &str,
        workspace_id: i64,
    ) -> StoredConnection {
        let mut connection = StoredConnection::new_telnet(
            name.to_string(),
            TelnetParams {
                host: host.to_string(),
                port: 2323,
                credential_reference: None,
                prompt_username: None,
                prompt_password: None,
                backspace_code: TelnetBackspaceCode::Backspace,
                login_script: vec![TelnetLoginStep {
                    expect: "login:".to_string(),
                    send: "admin".to_string(),
                }],
            },
            Some(workspace_id),
        );
        connection.id = Some(42);
        connection.cloud_id = Some("cloud-42".to_string());
        connection.last_synced_at = Some(1_700_000_000);
        connection.owner_id = Some("owner-42".to_string());
        connection.team_id = Some("team-1".to_string());
        connection.remark = Some("copied remark".to_string());
        connection.sync_enabled = false;
        connection.ai_access_level = connection_form::ai_access::all_levels()
            .find(|level| level.as_str() == "denied")
            .expect("denied AI access level");
        connection
    }

    fn telnet_workspace(id: i64, name: &str) -> Workspace {
        let mut workspace = Workspace::new(name.to_string());
        workspace.id = Some(id);
        workspace
    }

    fn telnet_team(id: &str) -> TeamOption {
        TeamOption {
            id: id.to_string(),
            name: "Team".to_string(),
            key_status: TeamKeyCacheStatus::Cached,
            key_version: 1,
            key_verification: None,
            last_verified_at: None,
            role: Some("owner".to_string()),
            membership_state: TeamMembershipState::Active,
        }
    }

    #[test]
    fn telnet_form_initial_connection_does_not_enter_edit_mode() {
        let config = super::TelnetFormWindowConfig {
            editing_connection: None,
            initial_connection: Some(telnet_connection_with_metadata(
                "copied telnet",
                "copied.example.test",
                1,
            )),
            initial_workspace_id: None,
            workspaces: Vec::new(),
            teams: Vec::new(),
        };

        assert!(!config.is_editing());
        assert_eq!(
            Some("copied telnet"),
            config
                .connection_to_load()
                .map(|connection| connection.name.as_str())
        );
    }

    #[test]
    fn telnet_form_editing_connection_takes_precedence_over_initial_connection() {
        let config = super::TelnetFormWindowConfig {
            editing_connection: Some(telnet_connection_with_metadata(
                "existing telnet",
                "existing.example.test",
                1,
            )),
            initial_connection: Some(telnet_connection_with_metadata(
                "copied telnet",
                "copied.example.test",
                2,
            )),
            initial_workspace_id: None,
            workspaces: Vec::new(),
            teams: Vec::new(),
        };

        assert!(config.is_editing());
        assert_eq!(
            Some("existing telnet"),
            config
                .connection_to_load()
                .map(|connection| connection.name.as_str())
        );
    }

    #[gpui::test]
    fn telnet_form_prefills_initial_connection_without_edit_identity(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let initial = telnet_connection_with_metadata("copied telnet", "copied.example.test", 1);
        let expected_ai_access = initial.ai_access_level;
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::TelnetFormWindow::new(
                super::TelnetFormWindowConfig {
                    editing_connection: None,
                    initial_connection: Some(initial),
                    initial_workspace_id: Some(2),
                    workspaces: vec![telnet_workspace(1, "One"), telnet_workspace(2, "Two")],
                    teams: vec![telnet_team("team-1")],
                },
                window,
                cx,
            )
        });

        form.read_with(cx, |form, cx| {
            assert!(!form.is_editing);
            assert_eq!(None, form.editing_id);
            assert_eq!(None, form.editing_cloud_id);
            assert_eq!(None, form.editing_last_synced_at);
            assert_eq!(None, form.editing_owner_id);
            assert_eq!("copied telnet", form.name_input.read(cx).text().to_string());
            assert_eq!(
                "copied.example.test",
                form.host_input.read(cx).text().to_string()
            );
            assert_eq!(Some(2323), form.get_port(cx));
            assert_eq!(Some(1), form.get_workspace_id(cx));
            assert_eq!(Some("team-1".to_string()), form.get_team_id(cx));
            assert!(!form.sync_enabled);
            assert_eq!(
                "copied remark",
                form.remark_input.read(cx).text().to_string()
            );
            assert_eq!(1, form.login_script_rows.len());

            let params = form.build_telnet_params(cx).expect("预填 Telnet 参数");
            assert_eq!(params.host, "copied.example.test");
            assert_eq!(params.port, 2323);
            assert_eq!(params.backspace_code, TelnetBackspaceCode::Backspace);
            assert_eq!(
                params.login_script,
                vec![TelnetLoginStep {
                    expect: "login:".to_string(),
                    send: "admin".to_string(),
                }]
            );

            let mut saved = StoredConnection::new_telnet("new telnet".to_string(), params, Some(1));
            form.apply_preserved_metadata(&mut saved);
            assert_eq!(None, saved.id);
            assert_eq!(None, saved.cloud_id);
            assert_eq!(None, saved.last_synced_at);
            assert_eq!(None, saved.owner_id);
            assert_eq!(expected_ai_access, saved.ai_access_level);
        });
    }
}

impl Focusable for TelnetFormWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TelnetFormWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_testing = self.is_testing;

        let test_result_element = match &self.test_result {
            Some(Ok(())) => Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().success)
                    .child(t!("Telnet.test_tcp_success").to_string()),
            ),
            Some(Err(e)) => Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(e.clone()),
            ),
            None => None,
        };

        v_flex()
            .justify_center()
            .size_full()
            // 表单内容
            .child(
                div()
                    .id("telnet-form-content")
                    .flex_1()
                    .p_3()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                self.render_form_row(
                                    &t!("Telnet.name"),
                                    Input::new(&self.name_input),
                                ),
                            )
                            .child(
                                self.render_form_row(
                                    &t!("Telnet.host"),
                                    Input::new(&self.host_input),
                                ),
                            )
                            .child(
                                self.render_form_row(
                                    &t!("Telnet.port"),
                                    Input::new(&self.port_input),
                                ),
                            )
                            .child(self.render_form_row(
                                &t!("Telnet.backspace_code"),
                                Select::new(&self.backspace_code_select).w_full(),
                            ))
                            .child(self.render_form_row(
                                &t!("Telnet.keychain"),
                                self.credential_picker.clone(),
                            ))
                            .child(self.render_form_row(
                                &t!("Telnet.workspace"),
                                Select::new(&self.workspace_select).w_full(),
                            ))
                            .when(
                                connection_sync_controls_visible_in(cx)
                                    && team_management_enabled(cx),
                                |form| {
                                    form.child(
                                        self.render_form_row(
                                            &team_label(),
                                            h_flex()
                                                .gap_2()
                                                .child(Select::new(&self.team_select).w_full())
                                                .child(
                                                    Button::new("sync-telnet-teams")
                                                        .icon(IconName::Refresh)
                                                        .ghost()
                                                        .tooltip(refresh_teams_tooltip())
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.request_team_sync(window, cx);
                                                            },
                                                        )),
                                                ),
                                        ),
                                    )
                                },
                            )
                            .when(connection_sync_controls_visible_in(cx), |form| {
                                form.child(
                                    self.render_form_row(
                                        &t!("ConnectionForm.cloud_sync"),
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                Checkbox::new("sync-enabled")
                                                    .checked(self.sync_enabled)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.sync_enabled = !this.sync_enabled;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(
                                                        t!("ConnectionForm.cloud_sync_desc")
                                                            .to_string(),
                                                    ),
                                            ),
                                    ),
                                )
                            })
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t!("Telnet.login_script").to_string()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t!("Telnet.login_script_hint").to_string()),
                                    )
                                    .child(div().text_xs().text_color(cx.theme().warning).child(
                                        t!("Telnet.login_script_credential_hint").to_string(),
                                    ))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(div().w(px(28.0)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(
                                                        t!("Telnet.login_script_expect")
                                                            .to_string(),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(
                                                        t!("Telnet.login_script_send").to_string(),
                                                    ),
                                            )
                                            .child(div().w(px(28.0))),
                                    )
                                    .children(self.login_script_rows.iter().enumerate().map(
                                        |(index, row)| {
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    div()
                                                        .w(px(28.0))
                                                        .text_sm()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(format!("{}", index + 1)),
                                                )
                                                .child(
                                                    div().flex_1().child(
                                                        Input::new(&row.expect_input).small(),
                                                    ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .child(Input::new(&row.send_input).small()),
                                                )
                                                .child(
                                                    Button::new((
                                                        "remove-telnet-login-step",
                                                        index,
                                                    ))
                                                    .small()
                                                    .ghost()
                                                    .icon(IconName::Close)
                                                    .tooltip(
                                                        t!("Telnet.login_script_remove")
                                                            .to_string(),
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, _window, cx| {
                                                            this.remove_login_script_row(index, cx);
                                                        },
                                                    )),
                                                )
                                        },
                                    ))
                                    .child(
                                        Button::new("add-telnet-login-step")
                                            .small()
                                            .outline()
                                            .icon(IconName::Plus)
                                            .label(t!("Telnet.login_script_add").to_string())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.add_login_script_row(window, cx);
                                            })),
                                    ),
                            )
                            .child(self.render_form_row(
                                &t!("Telnet.remark"),
                                Textarea::new(&self.remark_input),
                            )),
                    ),
            )
            // 测试结果
            .when_some(test_result_element, |this, elem| {
                this.child(h_flex().justify_center().pb_2().child(elem))
            })
            // 底部按钮
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .py_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("cancel")
                            .small()
                            .label(t!("Common.cancel").to_string())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_cancel(window, cx);
                            })),
                    )
                    .child(
                        Button::new("test")
                            .small()
                            .outline()
                            .label(if is_testing {
                                t!("Connection.testing").to_string()
                            } else {
                                t!("Telnet.test_tcp").to_string()
                            })
                            .disabled(is_testing)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_test(window, cx);
                            })),
                    )
                    .child(
                        Button::new("ok")
                            .small()
                            .primary()
                            .label(t!("Common.ok").to_string())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.on_save(window, cx);
                            })),
                    ),
            )
    }
}
