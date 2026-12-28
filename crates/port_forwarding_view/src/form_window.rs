use connection_form::team::{
    TeamSelectItem, create_team_select, resolve_team_assignment, selected_team_id,
};
use gpui::{App, AppContext, Context, Entity, FocusHandle, Window};
use gpui_component::{
    IndexPath,
    input::{InputState, TextareaState},
    select::SelectState,
};
use one_core::cloud_sync::TeamOption;
use one_core::storage::{
    ConnectionType, PortForwardingKind, PortForwardingParams, StoredConnection, Workspace,
};
use rust_i18n::t;

use crate::input_values::{parse_port, trimmed_text};
use crate::persistence::save_connection;
use crate::selects::{ForwardingKindSelectItem, SshConnectionSelectItem, WorkspaceSelectItem};

/// 端口转发表单窗口配置。`Clone` 见 `one_core::popup_window::open_reusable_popup_window`。
#[derive(Clone)]
pub struct PortForwardingFormWindowConfig {
    pub editing_connection: Option<StoredConnection>,
    /// 复制已有连接时提供：仅用于预填，不进入编辑态（保存为新连接）。
    pub initial_connection: Option<StoredConnection>,
    /// 新建连接向导打开时指定的目标分组：仅新建（非编辑、非复制）时预选，用户仍可修改。
    pub initial_workspace_id: Option<i64>,
    pub ssh_connections: Vec<StoredConnection>,
    pub workspaces: Vec<Workspace>,
    pub teams: Vec<TeamOption>,
}

impl PortForwardingFormWindowConfig {
    pub fn is_editing(&self) -> bool {
        self.editing_connection.is_some()
    }

    fn connection_to_load(&self) -> Option<&StoredConnection> {
        self.editing_connection
            .as_ref()
            .or(self.initial_connection.as_ref())
    }
}

pub struct PortForwardingFormWindow {
    pub(super) focus_handle: FocusHandle,
    pub(super) is_editing: bool,
    pub(super) editing_id: Option<i64>,
    pub(super) editing_cloud_id: Option<String>,
    pub(super) editing_last_synced_at: Option<i64>,
    pub(super) editing_owner_id: Option<String>,
    pub(super) name_input: Entity<InputState>,
    pub(super) bind_host_input: Entity<InputState>,
    pub(super) bind_port_input: Entity<InputState>,
    pub(super) target_host_input: Entity<InputState>,
    pub(super) target_port_input: Entity<InputState>,
    pub(super) remark_input: Entity<TextareaState>,
    pub(super) ssh_select: Entity<SelectState<Vec<SshConnectionSelectItem>>>,
    pub(super) kind_select: Entity<SelectState<Vec<ForwardingKindSelectItem>>>,
    pub(super) workspace_select: Entity<SelectState<Vec<WorkspaceSelectItem>>>,
    pub(super) team_select: Entity<SelectState<Vec<TeamSelectItem>>>,
    pub(super) sync_enabled: bool,
    metadata_source: Option<StoredConnection>,
    pub(super) validation_error: Option<String>,
}

impl PortForwardingFormWindow {
    pub fn new(
        config: PortForwardingFormWindowConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_editing = config.is_editing();
        let connection_to_load = config.connection_to_load().cloned();
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("PortForwarding.name_placeholder"))
        });
        let bind_host_input = cx.new(|cx| InputState::new(window, cx).placeholder("127.0.0.1"));
        let bind_port_input = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        let target_host_input = cx.new(|cx| InputState::new(window, cx).placeholder("127.0.0.1"));
        let target_port_input = cx.new(|cx| InputState::new(window, cx).placeholder("3306"));
        let remark_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("PortForwarding.remark_placeholder"))
                .auto_grow(3, 10)
        });

        let ssh_items: Vec<_> = config
            .ssh_connections
            .iter()
            .filter(|conn| conn.connection_type == ConnectionType::SshSftp)
            .filter_map(SshConnectionSelectItem::from_connection)
            .collect();
        let ssh_index = (!ssh_items.is_empty()).then(|| IndexPath::default());
        let ssh_select = cx.new(|cx| SelectState::new(ssh_items, ssh_index, window, cx));
        let kind_select = cx.new(|cx| {
            SelectState::new(
                ForwardingKindSelectItem::all(),
                Some(IndexPath::default()),
                window,
                cx,
            )
        });
        let workspace_select = cx.new(|cx| {
            let mut items = vec![WorkspaceSelectItem::none()];
            items.extend(
                config
                    .workspaces
                    .iter()
                    .map(WorkspaceSelectItem::from_workspace),
            );
            SelectState::new(items, Some(IndexPath::default()), window, cx)
        });
        // 已有连接（编辑或复制）会回填自己的分组；只有完全没有预填时才用新建向导指定的分组。
        if connection_to_load.is_none()
            && let Some(workspace_id) = config.initial_workspace_id
        {
            workspace_select.update(cx, |select, cx| {
                select.set_selected_value(&Some(workspace_id), window, cx);
            });
        }
        let team_select = create_team_select(&config.teams, None, window, cx);

        let mut form = Self {
            focus_handle: cx.focus_handle(),
            is_editing,
            editing_id: config.editing_connection.as_ref().and_then(|c| c.id),
            editing_cloud_id: config
                .editing_connection
                .as_ref()
                .and_then(|c| c.cloud_id.clone()),
            editing_last_synced_at: config
                .editing_connection
                .as_ref()
                .and_then(|c| c.last_synced_at),
            editing_owner_id: config
                .editing_connection
                .as_ref()
                .and_then(|c| c.owner_id.clone()),
            name_input,
            bind_host_input,
            bind_port_input,
            target_host_input,
            target_port_input,
            remark_input,
            ssh_select,
            kind_select,
            workspace_select,
            team_select,
            sync_enabled: true,
            metadata_source: connection_to_load.clone(),
            validation_error: None,
        };
        form.load_connection(connection_to_load.as_ref(), window, cx);
        form
    }

    fn load_connection(
        &mut self,
        connection: Option<&StoredConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = connection else { return };
        self.sync_enabled = connection.sync_enabled;
        self.name_input.update(cx, |state, cx| {
            state.set_value(&connection.name, window, cx)
        });
        if let Some(remark) = &connection.remark {
            self.remark_input
                .update(cx, |state, cx| state.set_value(remark, window, cx));
        }
        if let Ok(params) = connection.to_port_forwarding_params() {
            self.apply_params(&params, window, cx);
        }
        if let Some(workspace_id) = connection.workspace_id {
            self.workspace_select.update(cx, |select, cx| {
                select.set_selected_value(&Some(workspace_id), window, cx);
            });
        }
        if let Some(team_id) = &connection.team_id {
            self.team_select.update(cx, |select, cx| {
                select.set_selected_value(&Some(team_id.clone()), window, cx);
            });
        }
    }

    fn apply_params(
        &mut self,
        params: &PortForwardingParams,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ssh_select.update(cx, |select, cx| {
            select.set_selected_value(&params.ssh_connection_id, window, cx)
        });
        self.kind_select.update(cx, |select, cx| {
            select.set_selected_value(&params.kind, window, cx)
        });
        self.bind_host_input.update(cx, |state, cx| {
            state.set_value(&params.bind_host, window, cx)
        });
        self.bind_port_input.update(cx, |state, cx| {
            state.set_value(&params.bind_port.to_string(), window, cx)
        });
        self.target_host_input.update(cx, |state, cx| {
            state.set_value(&params.target_host, window, cx)
        });
        self.target_port_input.update(cx, |state, cx| {
            state.set_value(&params.target_port.to_string(), window, cx)
        });
    }

    fn build_params(&self, cx: &App) -> Result<PortForwardingParams, String> {
        let ssh_connection_id = self
            .ssh_select
            .read(cx)
            .selected_value()
            .copied()
            .ok_or_else(|| t!("PortForwarding.validation_ssh").to_string())?;
        let kind = self
            .kind_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_default();
        let bind_host = trimmed_text(&self.bind_host_input, cx);
        if bind_host.is_empty() {
            return Err(t!("PortForwarding.validation_bind_host").to_string());
        }
        let bind_port = parse_port(&self.bind_port_input, &t!("PortForwarding.bind_port"), cx)?;
        let (target_host, target_port) = if kind != PortForwardingKind::Dynamic {
            let target_host = trimmed_text(&self.target_host_input, cx);
            let target_port = parse_port(
                &self.target_port_input,
                &t!("PortForwarding.target_port"),
                cx,
            )?;
            if target_host.is_empty() {
                return Err(t!("PortForwarding.validation_target_host").to_string());
            }
            if target_port == 0 {
                return Err(t!("PortForwarding.validation_target_port").to_string());
            }
            (target_host, target_port)
        } else {
            (String::new(), 0)
        };
        Ok(PortForwardingParams {
            ssh_connection_id,
            kind,
            bind_host,
            bind_port,
            target_host,
            target_port,
        })
    }

    pub(super) fn on_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let params = match self.build_params(cx) {
            Ok(params) => params,
            Err(error) => {
                self.validation_error = Some(error);
                cx.notify();
                return;
            }
        };
        let name = self.connection_name(&params, cx);
        let mut conn = StoredConnection::new_port_forwarding(name, params, self.workspace_id(cx));
        conn.sync_enabled = self.sync_enabled;
        let assignment = match resolve_team_assignment(
            self.team_id(cx),
            self.is_editing,
            self.editing_owner_id.clone(),
            cx,
        ) {
            Ok(assignment) => assignment,
            Err(error) => {
                self.validation_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        conn.team_id = assignment.team_id;
        conn.owner_id = assignment.owner_id;
        conn.remark = {
            let text = self
                .remark_input
                .read(cx)
                .text()
                .to_string()
                .trim()
                .to_string();
            (!text.is_empty()).then_some(text)
        };
        self.apply_preserved_metadata(&mut conn);
        if self.is_editing {
            conn.id = self.editing_id;
            conn.cloud_id = self.editing_cloud_id.clone();
            conn.last_synced_at = self.editing_last_synced_at;
        }
        save_connection(conn, self.is_editing, window.window_handle(), cx);
        // 同步先关一次：保存还没落地，这里没什么可告诉用户的（提示和「已保存」状态都在保存
        // 完成后补上）。保留这一步是为了不让窗口在保存期间一直开着 —— 那样连点两次「保存」
        // 会并发插两条。
        let _ = one_core::window_close::close_window_for_reuse(window, cx);
    }

    fn apply_preserved_metadata(&self, conn: &mut StoredConnection) {
        if let Some(source) = &self.metadata_source {
            conn.ai_access_level = source.ai_access_level;
        }
    }

    /// 保存已经落地：把表单切到「已保存」（编辑）状态。
    ///
    /// 不能依赖「窗口反正会消失」来结束这轮操作：关闭漏斗返回 `Retained` 时窗口会留在
    /// 屏幕上（隐藏失败），没有这一步用户再点一次「保存」会按「新建」再插一条连接。
    pub(super) fn mark_saved(&mut self, saved: &StoredConnection, cx: &mut Context<Self>) {
        self.is_editing = true;
        self.editing_id = saved.id;
        self.editing_cloud_id = saved.cloud_id.clone();
        self.editing_last_synced_at = saved.last_synced_at;
        self.editing_owner_id = saved.owner_id.clone();
        cx.notify();
    }

    fn connection_name(&self, params: &PortForwardingParams, cx: &App) -> String {
        let name = trimmed_text(&self.name_input, cx);
        if !name.is_empty() {
            return name;
        }
        match params.kind {
            PortForwardingKind::Local => format!(
                "{}:{} -> {}:{}",
                params.bind_host, params.bind_port, params.target_host, params.target_port
            ),
            PortForwardingKind::Remote => format!(
                "{}:{} <- {}:{}",
                params.bind_host, params.bind_port, params.target_host, params.target_port
            ),
            PortForwardingKind::Dynamic => {
                format!("SOCKS {}:{}", params.bind_host, params.bind_port)
            }
        }
    }

    fn workspace_id(&self, cx: &App) -> Option<i64> {
        self.workspace_select
            .read(cx)
            .selected_value()
            .cloned()
            .flatten()
    }

    fn team_id(&self, cx: &App) -> Option<String> {
        selected_team_id(&self.team_select, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port_forwarding_connection(name: &str) -> StoredConnection {
        let mut connection = StoredConnection::new_port_forwarding(
            name.to_string(),
            PortForwardingParams {
                ssh_connection_id: 7,
                kind: PortForwardingKind::Local,
                bind_host: "127.0.0.1".to_string(),
                bind_port: 15432,
                target_host: "db.internal".to_string(),
                target_port: 5432,
            },
            Some(1),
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

    fn empty_config() -> PortForwardingFormWindowConfig {
        PortForwardingFormWindowConfig {
            editing_connection: None,
            initial_connection: None,
            initial_workspace_id: None,
            ssh_connections: Vec::new(),
            workspaces: Vec::new(),
            teams: Vec::new(),
        }
    }

    #[test]
    fn initial_connection_prefills_without_edit_mode() {
        let config = PortForwardingFormWindowConfig {
            initial_connection: Some(port_forwarding_connection("copied forwarding")),
            ..empty_config()
        };

        assert!(!config.is_editing());
        assert_eq!(
            Some("copied forwarding"),
            config
                .connection_to_load()
                .map(|connection| connection.name.as_str())
        );
    }

    #[test]
    fn editing_connection_takes_precedence_over_initial_connection() {
        let config = PortForwardingFormWindowConfig {
            editing_connection: Some(port_forwarding_connection("existing forwarding")),
            initial_connection: Some(port_forwarding_connection("copied forwarding")),
            ..empty_config()
        };

        assert!(config.is_editing());
        assert_eq!(
            Some("existing forwarding"),
            config
                .connection_to_load()
                .map(|connection| connection.name.as_str())
        );
    }

    #[test]
    fn form_prefills_from_connection_to_load_without_granting_edit_identity() {
        let source = include_str!("form_window.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("form source");
        let new_body = source
            .split("pub fn new(")
            .nth(1)
            .expect("new body")
            .split("fn load_connection(")
            .next()
            .expect("new end");
        let save_body = source
            .split("pub(super) fn on_save(")
            .nth(1)
            .expect("on_save body")
            .split("fn apply_preserved_metadata(")
            .next()
            .expect("on_save end");
        let metadata_body = source
            .split("fn apply_preserved_metadata(")
            .nth(1)
            .expect("metadata body")
            .split("pub(super) fn mark_saved(")
            .next()
            .expect("metadata end");

        // 只有 editing_connection 进入编辑态；initial_connection 仅作为预填来源。
        assert!(new_body.contains("let is_editing = config.is_editing();"));
        assert!(
            new_body.contains("let connection_to_load = config.connection_to_load().cloned();")
        );
        assert!(
            new_body.contains("form.load_connection(connection_to_load.as_ref(), window, cx);")
        );
        assert!(!new_body.contains("config.editing_connection.is_some()"));
        assert!(source.contains("self.editing_connection\n            .as_ref()\n            .or(self.initial_connection.as_ref())"));

        // initial_workspace_id 只在完全没有预填/编辑时生效。
        assert!(new_body.contains("if connection_to_load.is_none()"));
        assert!(new_body.contains("let Some(workspace_id) = config.initial_workspace_id"));

        // 编辑身份只在编辑态写入；新连接只复制元数据，不复制 id/cloud/last_synced。
        assert!(save_body.contains("if self.is_editing {"));
        assert!(save_body.contains("self.apply_preserved_metadata(&mut conn);"));
        assert!(metadata_body.contains("conn.ai_access_level = source.ai_access_level;"));
        assert!(!metadata_body.contains(".id"));
        assert!(!metadata_body.contains("cloud_id"));
        assert!(!metadata_body.contains("last_synced_at"));
    }
}
