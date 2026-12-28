mod fields;
mod render;
mod schema;
mod storage;

use std::collections::HashMap;

use connection_form::declarative::DeclarativeForm;
use gpui::{App, AppContext, Context, Entity, FocusHandle, Window};
use gpui_component::{
    input::InputState,
    select::{SelectItem, SelectState},
};
use one_core::{
    cloud_sync::TeamOption,
    connection_notifier::emit_connection_event,
    storage::{ConnectionRepository, GlobalStorageState, StoredConnection, Workspace},
};
use rust_i18n::t;

use self::{
    fields::{create_input, create_name_input, create_workspace_select, optional_input_text},
    schema::declarative_config,
    storage::{
        ExtensionConnectionDraft, build_connection, initial_form_config, persist_connection,
        prefill_connection,
    },
};
use crate::universal_plugins::GlobalUniversalPluginService;

/// 扩展连接表单窗口配置。`Clone` 见 `one_core::popup_window::open_reusable_popup_window`。
#[derive(Clone)]
pub struct ExtensionConnectionFormConfig {
    pub contribution: extension_runtime::RegisteredResourceConnectionContribution,
    pub editing_connection: Option<StoredConnection>,
    /// 仅用于预填表单的连接（如复制已有连接）：编辑优先于它；它不参与更新判定，保存时始终新建。
    pub initial_connection: Option<StoredConnection>,
    /// 新建连接向导打开时指定的目标分组：仅新建（非编辑、非复制）时预选，用户仍可修改。
    pub initial_workspace_id: Option<i64>,
    pub workspaces: Vec<Workspace>,
    pub teams: Vec<TeamOption>,
}

#[derive(Clone)]
pub(super) struct WorkspaceItem {
    id: Option<i64>,
    label: String,
}

impl SelectItem for WorkspaceItem {
    type Value = Option<i64>;

    fn title(&self) -> gpui::SharedString {
        self.label.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

pub struct ExtensionConnectionForm {
    pub(super) contribution: extension_runtime::RegisteredResourceConnectionContribution,
    pub(super) editing_connection: Option<StoredConnection>,
    /// 新建/复制时的初始预填连接，仅供回填与 draft/test 的 secret 保底，绝不参与更新。
    pub(super) prefill_connection: Option<StoredConnection>,
    pub(super) name: Entity<InputState>,
    /// 当前页签;TabBar 由本表单托管,名称归入首个页签内容。
    pub(super) active_tab: usize,
    pub(super) fields: Entity<DeclarativeForm>,
    pub(super) workspace: Entity<SelectState<Vec<WorkspaceItem>>>,
    pub(super) team: Entity<SelectState<Vec<connection_form::team::TeamSelectItem>>>,
    pub(super) remark: Entity<InputState>,
    pub(super) sync_enabled: Entity<bool>,
    pub(super) test_result: Entity<Option<Result<(), String>>>,
    pub(super) is_testing: Entity<bool>,
    pub(super) focus_handle: FocusHandle,
}

impl ExtensionConnectionForm {
    pub fn new(
        config: ExtensionConnectionFormConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let prefill = prefill_connection(
            config.editing_connection.as_ref(),
            config.initial_connection.as_ref(),
        );
        let initial_config = prefill
            .map(|connection| initial_form_config(connection, config.editing_connection.is_none()))
            .unwrap_or_default();
        let name_value = prefill
            .map(|connection| connection.name.clone())
            .unwrap_or_else(|| config.contribution.label.clone());
        let name = create_name_input(name_value, window, cx);
        let form_config = declarative_config(&config.contribution.form);
        let fields = cx.new(|cx| DeclarativeForm::new(form_config, &initial_config, window, cx));
        // 编辑/预填连接回填原分组；纯新建时用新建向导传入的目标分组预选（用户仍可改）。
        let selected_workspace = match prefill {
            Some(connection) => connection.workspace_id,
            None => config.initial_workspace_id,
        };
        let workspace = create_workspace_select(&config.workspaces, selected_workspace, window, cx);
        let team = connection_form::team::create_team_select(
            &config.teams,
            prefill.and_then(|connection| connection.team_id.as_deref()),
            window,
            cx,
        );
        let remark = create_input(
            prefill
                .and_then(|connection| connection.remark.clone())
                .unwrap_or_default(),
            t!("ExtensionConnectionForm.remark_placeholder").to_string(),
            window,
            cx,
        );
        let sync_enabled = prefill
            .map(|connection| connection.sync_enabled)
            .unwrap_or(true);
        Self {
            contribution: config.contribution,
            editing_connection: config.editing_connection,
            prefill_connection: config.initial_connection,
            name,
            active_tab: 0,
            fields,
            workspace,
            team,
            remark,
            sync_enabled: cx.new(|_| sync_enabled),
            test_result: cx.new(|_| None),
            is_testing: cx.new(|_| false),
            focus_handle: cx.focus_handle(),
        }
    }

    fn draft(
        &self,
        cx: &App,
    ) -> Result<
        (
            serde_json::Map<String, serde_json::Value>,
            HashMap<String, String>,
        ),
        String,
    > {
        let existing = prefill_connection(
            self.editing_connection.as_ref(),
            self.prefill_connection.as_ref(),
        )
        .and_then(|connection| connection.to_extension_params().ok())
        .map(|params| params.secrets)
        .unwrap_or_default();
        let cleared = self.fields.read(cx).cleared_secret_ids();
        let preserved = existing
            .keys()
            .filter(|field| !cleared.contains(*field))
            .cloned()
            .collect();
        self.fields
            .read(cx)
            .collect_with_preserved_secrets(cx, &preserved)
    }

    fn test_draft(
        &self,
        cx: &App,
    ) -> Result<
        (
            serde_json::Map<String, serde_json::Value>,
            HashMap<String, String>,
        ),
        String,
    > {
        let (config, mut secrets) = self.draft(cx)?;
        let visible = self.fields.read(cx).visible_secret_ids(cx);
        let cleared = self.fields.read(cx).cleared_secret_ids();
        let existing = prefill_connection(
            self.editing_connection.as_ref(),
            self.prefill_connection.as_ref(),
        )
        .and_then(|connection| connection.to_extension_params().ok())
        .map(|params| params.secrets)
        .unwrap_or_default();
        for (field, value) in existing {
            if visible.contains(&field) && !cleared.contains(&field) {
                secrets.entry(field).or_insert(value);
            }
        }
        Ok((config, secrets))
    }

    pub(super) fn on_test(&mut self, cx: &mut Context<Self>) {
        let (mut config, secrets) = match self.test_draft(cx) {
            Ok(draft) => draft,
            Err(error) => {
                self.set_error(error, cx);
                return;
            }
        };
        // 与 DB 驱动一致的统一凭据解析:Auth 密码簿引用解析为运行时明文后测试。
        if let Some(repository) = cx
            .try_global::<GlobalStorageState>()
            .and_then(|state| state.storage.get::<ConnectionRepository>())
        {
            if let Err(error) = repository.resolve_extension_runtime_config(&mut config) {
                self.set_error(error.to_string(), cx);
                return;
            }
        }
        let contribution = self.contribution.clone();
        let service = cx.global::<GlobalUniversalPluginService>().service();
        self.is_testing.update(cx, |testing, cx| {
            *testing = true;
            cx.notify();
        });
        let result = self.test_result.clone();
        let testing = self.is_testing.clone();
        let task = one_core::gpui_tokio::Tokio::spawn_result(cx, async move {
            service
                .test_extension_connection(contribution, config, secrets)
                .await
        });
        cx.spawn(async move |_, cx| {
            let outcome = task.await.map_err(|error| error.to_string());
            let _ = cx.update(|cx| {
                testing.update(cx, |testing, cx| {
                    *testing = false;
                    cx.notify();
                });
                result.update(cx, |result, cx| {
                    *result = Some(outcome);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn on_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).text().to_string().trim().to_string();
        if name.is_empty() {
            self.set_error(t!("ExtensionConnectionForm.name_required"), cx);
            return;
        }
        let (config, updates) = match self.draft(cx) {
            Ok(value) => value,
            Err(error) => {
                self.set_error(error, cx);
                return;
            }
        };
        let declared = self.fields.read(cx).visible_secret_ids(cx);
        let cleared = self.fields.read(cx).cleared_secret_ids();
        let workspace_id = self.workspace.read(cx).selected_value().cloned().flatten();
        let team_id = connection_form::team::selected_team_id(&self.team, cx);
        let assignment = match connection_form::team::resolve_team_assignment(
            team_id,
            self.editing_connection.is_some(),
            self.editing_connection
                .as_ref()
                .and_then(|connection| connection.owner_id.clone()),
            cx,
        ) {
            Ok(assignment) => assignment,
            Err(error) => {
                self.set_error(error.to_string(), cx);
                return;
            }
        };
        let mut connection = match build_connection(
            self.editing_connection.as_ref(),
            self.prefill_connection.as_ref(),
            &self.contribution,
            ExtensionConnectionDraft {
                name,
                config,
                secret_updates: updates,
                visible_secrets: declared,
                cleared_secrets: cleared,
                workspace_id,
                team_id: assignment.team_id,
                owner_id: assignment.owner_id,
                remark: optional_input_text(&self.remark, cx),
                sync_enabled: *self.sync_enabled.read(cx),
            },
        ) {
            Ok(connection) => connection,
            Err(error) => {
                self.set_error(error.to_string(), cx);
                return;
            }
        };
        let storage = cx.global::<GlobalStorageState>().storage.clone();
        let Some(repository) = storage.get::<ConnectionRepository>() else {
            self.set_error(t!("ConnectionForm.repository_missing"), cx);
            return;
        };
        let outcome = persist_connection(&repository, &mut connection);
        match outcome {
            Ok(event) => {
                // 保存已经落地：记住刚保存的连接（含 id），下一轮保存走更新而不是新建 ——
                // 窗口因为隐藏失败留在屏幕上时（关闭漏斗返回 `Retained`）用户可能再点一次
                // 「保存」，没有这一步会插出第二条连接。
                self.editing_connection = Some(connection.clone());
                emit_connection_event(event, cx);
                let _ = one_core::window_close::close_window_after_save(window, cx);
            }
            Err(error) => self.set_error(error.to_string(), cx),
        }
    }

    fn set_error(&self, error: impl Into<String>, cx: &mut Context<Self>) {
        self.test_result.update(cx, |result, cx| {
            *result = Some(Err(error.into()));
            cx.notify();
        });
    }

    pub(super) fn on_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = one_core::window_close::close_window_for_reuse(window, cx);
    }

    pub(super) fn on_clear_test_result(&mut self, cx: &mut Context<Self>) {
        self.test_result.update(cx, |result, cx| {
            *result = None;
            cx.notify();
        });
    }

    fn test_result_msg(&self, cx: &App) -> Option<String> {
        self.test_result
            .read(cx)
            .as_ref()
            .map(|result| match result {
                Ok(()) => format!("✓ {}", t!("ConnectionForm.test_success")),
                Err(error) => format!("✗ {error}"),
            })
    }
}
