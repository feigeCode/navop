use connection_form::team::{
    TeamSelectItem, connection_sync_controls_visible_in, create_team_select, refresh_team_options,
    refresh_teams_tooltip, resolve_team_assignment, selected_team_id, team_label,
    team_management_enabled,
};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px,
};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, Sizable,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState, MaskPattern, Textarea, TextareaState},
    select::{Select, SelectEvent, SelectItem, SelectState},
    v_flex,
};
use one_assets::IconName;
use one_core::cloud_sync::TeamOption;
use one_core::connection_notifier::{ConnectionDataEvent, get_notifier};
use one_core::storage::traits::Repository;
use one_core::storage::{
    SerialFlowControl, SerialParams, SerialParity, StoredConnection, Workspace,
};
use rust_i18n::t;

mod baud_rate;

use baud_rate::{custom_baud_rate_text, is_valid_baud_rate_text, resolve_baud_rate};

/// 串口表单窗口配置。`Clone` 见 `one_core::popup_window::open_reusable_popup_window`。
#[derive(Clone)]
pub struct SerialFormWindowConfig {
    pub editing_connection: Option<StoredConnection>,
    /// 复制已有连接时提供：仅用于预填，不进入编辑态（保存为新连接）。
    pub initial_connection: Option<StoredConnection>,
    /// 新建连接向导打开时指定的目标分组：仅新建（非编辑、非复制）时预选，用户仍可修改。
    pub initial_workspace_id: Option<i64>,
    pub workspaces: Vec<Workspace>,
    pub teams: Vec<TeamOption>,
}

impl SerialFormWindowConfig {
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

#[derive(Clone, PartialEq)]
struct BaudRateItem {
    rate: u32,
}

impl SelectItem for BaudRateItem {
    type Value = u32;

    fn title(&self) -> SharedString {
        self.rate.to_string().into()
    }

    fn value(&self) -> &Self::Value {
        &self.rate
    }
}

#[derive(Clone, PartialEq)]
struct DataBitsItem {
    bits: u8,
}

impl SelectItem for DataBitsItem {
    type Value = u8;

    fn title(&self) -> SharedString {
        self.bits.to_string().into()
    }

    fn value(&self) -> &Self::Value {
        &self.bits
    }
}

#[derive(Clone, PartialEq)]
struct StopBitsItem {
    bits: u8,
}

impl SelectItem for StopBitsItem {
    type Value = u8;

    fn title(&self) -> SharedString {
        self.bits.to_string().into()
    }

    fn value(&self) -> &Self::Value {
        &self.bits
    }
}

#[derive(Clone, PartialEq)]
struct ParityItem {
    parity: SerialParity,
    label: &'static str,
}

impl SelectItem for ParityItem {
    type Value = SerialParity;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &Self::Value {
        &self.parity
    }
}

#[derive(Clone, PartialEq)]
struct FlowControlItem {
    flow: SerialFlowControl,
    label: &'static str,
}

impl SelectItem for FlowControlItem {
    type Value = SerialFlowControl;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &Self::Value {
        &self.flow
    }
}

#[derive(Clone, PartialEq)]
struct PortItem {
    name: String,
}

impl SelectItem for PortItem {
    type Value = String;

    fn title(&self) -> SharedString {
        self.name.clone().into()
    }

    fn value(&self) -> &Self::Value {
        &self.name
    }
}

pub struct SerialFormWindow {
    focus_handle: FocusHandle,
    is_editing: bool,
    editing_id: Option<i64>,
    editing_cloud_id: Option<String>,
    editing_last_synced_at: Option<i64>,
    editing_owner_id: Option<String>,
    metadata_source: Option<StoredConnection>,

    // 基本信息
    name_input: Entity<InputState>,
    port_name_input: Entity<InputState>,
    port_select: Entity<SelectState<Vec<PortItem>>>,
    baud_rate_select: Entity<SelectState<Vec<BaudRateItem>>>,
    baud_rate_input: Entity<InputState>,
    data_bits_select: Entity<SelectState<Vec<DataBitsItem>>>,
    stop_bits_select: Entity<SelectState<Vec<StopBitsItem>>>,
    parity_select: Entity<SelectState<Vec<ParityItem>>>,
    flow_control_select: Entity<SelectState<Vec<FlowControlItem>>>,
    workspace_select: Entity<SelectState<Vec<WorkspaceSelectItem>>>,
    team_select: Entity<SelectState<Vec<TeamSelectItem>>>,
    remark_input: Entity<TextareaState>,
    sync_enabled: bool,

    is_testing: bool,
    test_result: Option<Result<(), String>>,
    _subscriptions: Vec<Subscription>,
}

fn enumerate_ports() -> Vec<PortItem> {
    match serialport::available_ports() {
        Ok(ports) => ports
            .into_iter()
            .map(|p| PortItem { name: p.port_name })
            .collect(),
        Err(_) => Vec::new(),
    }
}

const BAUD_RATES: &[u32] = &[
    300, 1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600,
];

impl SerialFormWindow {
    pub fn new(
        config: SerialFormWindowConfig,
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
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("Serial.name_placeholder")));
        let port_name_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("Serial.port_name_placeholder")));
        let remark_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("Serial.remark_placeholder"))
                .auto_grow(3, 10)
        });

        // 串口选择
        let ports = enumerate_ports();
        let port_select = cx.new(|cx| SelectState::new(ports, None, window, cx));

        // 波特率选择，默认 115200（索引 8）
        let baud_items: Vec<BaudRateItem> = BAUD_RATES
            .iter()
            .map(|&r| BaudRateItem { rate: r })
            .collect();
        let default_baud_index = BAUD_RATES.iter().position(|&r| r == 115200).unwrap_or(8);
        let baud_rate_select = cx.new(|cx| {
            SelectState::new(
                baud_items,
                Some(IndexPath::default().row(default_baud_index)),
                window,
                cx,
            )
        });
        let baud_rate_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Serial.custom_baud_rate_placeholder"))
                .mask_pattern(MaskPattern::number(None))
                .validate(|text, _| is_valid_baud_rate_text(text))
        });
        let baud_rate_select_subscription = cx.subscribe_in(
            &baud_rate_select,
            window,
            |this, _, event: &SelectEvent<Vec<BaudRateItem>>, window, cx| {
                if matches!(event, SelectEvent::Confirm(Some(_))) {
                    this.baud_rate_input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                }
            },
        );

        // 数据位选择，默认 8（索引 3）
        let data_bits_items: Vec<DataBitsItem> = vec![
            DataBitsItem { bits: 5 },
            DataBitsItem { bits: 6 },
            DataBitsItem { bits: 7 },
            DataBitsItem { bits: 8 },
        ];
        let data_bits_select = cx.new(|cx| {
            SelectState::new(
                data_bits_items,
                Some(IndexPath::default().row(3)),
                window,
                cx,
            )
        });

        // 停止位选择，默认 1（索引 0）
        let stop_bits_items: Vec<StopBitsItem> =
            vec![StopBitsItem { bits: 1 }, StopBitsItem { bits: 2 }];
        let stop_bits_select = cx.new(|cx| {
            SelectState::new(
                stop_bits_items,
                Some(IndexPath::default().row(0)),
                window,
                cx,
            )
        });

        // 校验位选择，默认 None（索引 0）
        let parity_items: Vec<ParityItem> = SerialParity::all()
            .iter()
            .map(|p| ParityItem {
                parity: *p,
                label: p.label(),
            })
            .collect();
        let parity_select = cx.new(|cx| {
            SelectState::new(parity_items, Some(IndexPath::default().row(0)), window, cx)
        });

        // 流控选择，默认 None（索引 0）
        let flow_items: Vec<FlowControlItem> = SerialFlowControl::all()
            .iter()
            .map(|f| FlowControlItem {
                flow: *f,
                label: f.label(),
            })
            .collect();
        let flow_control_select = cx
            .new(|cx| SelectState::new(flow_items, Some(IndexPath::default().row(0)), window, cx));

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

        // 编辑 / 复制模式：加载已有数据
        if let Some(ref conn) = connection_to_load {
            sync_enabled = conn.sync_enabled;

            if let Ok(params) = conn.to_serial_params() {
                name_input.update(cx, |s, cx| s.set_value(&conn.name, window, cx));
                port_name_input.update(cx, |s, cx| s.set_value(&params.port_name, window, cx));

                port_select.update(cx, |s, cx| {
                    s.set_selected_value(&params.port_name, window, cx);
                });
                if let Some(custom_baud_rate) = custom_baud_rate_text(params.baud_rate, BAUD_RATES)
                {
                    baud_rate_input.update(cx, |s, cx| {
                        s.set_value(&custom_baud_rate, window, cx);
                    });
                } else {
                    baud_rate_select.update(cx, |s, cx| {
                        s.set_selected_value(&params.baud_rate, window, cx);
                    });
                }
                data_bits_select.update(cx, |s, cx| {
                    s.set_selected_value(&params.data_bits, window, cx);
                });
                stop_bits_select.update(cx, |s, cx| {
                    s.set_selected_value(&params.stop_bits, window, cx);
                });
                parity_select.update(cx, |s, cx| {
                    s.set_selected_value(&params.parity, window, cx);
                });
                flow_control_select.update(cx, |s, cx| {
                    s.set_selected_value(&params.flow_control, window, cx);
                });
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

        Self {
            focus_handle: cx.focus_handle(),
            is_editing,
            editing_id,
            editing_cloud_id,
            editing_last_synced_at,
            editing_owner_id,
            metadata_source: connection_to_load,
            name_input,
            port_name_input,
            port_select,
            baud_rate_select,
            baud_rate_input,
            data_bits_select,
            stop_bits_select,
            parity_select,
            flow_control_select,
            workspace_select,
            team_select,
            remark_input,
            sync_enabled,
            is_testing: false,
            test_result: None,
            _subscriptions: vec![baud_rate_select_subscription],
        }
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

    fn get_port_name(&self, cx: &App) -> String {
        // 优先使用手动输入的端口名
        let manual = self.port_name_input.read(cx).text().to_string();
        if !manual.is_empty() {
            return manual;
        }
        // 否则使用下拉选择的端口
        self.port_select
            .read(cx)
            .selected_value()
            .cloned()
            .unwrap_or_default()
    }

    fn build_serial_params(&self, cx: &App) -> Option<SerialParams> {
        let port_name = self.get_port_name(cx);
        if port_name.is_empty() {
            return None;
        }

        let custom_baud_rate = self.baud_rate_input.read(cx).text().to_string();
        let selected_baud_rate = self.baud_rate_select.read(cx).selected_value().copied();
        let baud_rate = resolve_baud_rate(&custom_baud_rate, selected_baud_rate)?;
        let data_bits = self
            .data_bits_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(8);
        let stop_bits = self
            .stop_bits_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(1);
        let parity = self
            .parity_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(SerialParity::None);
        let flow_control = self
            .flow_control_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(SerialFlowControl::None);

        Some(SerialParams {
            port_name,
            baud_rate,
            data_bits,
            stop_bits,
            parity,
            flow_control,
        })
    }

    fn on_test(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.build_serial_params(cx) else {
            self.test_result = Some(Err(t!("Serial.validation_error").to_string()));
            cx.notify();
            return;
        };

        self.is_testing = true;
        self.test_result = None;
        cx.notify();

        // 串口测试：尝试打开然后立即关闭
        let result = (|| {
            use std::time::Duration;

            let data_bits = match params.data_bits {
                5 => serialport::DataBits::Five,
                6 => serialport::DataBits::Six,
                7 => serialport::DataBits::Seven,
                _ => serialport::DataBits::Eight,
            };
            let stop_bits = match params.stop_bits {
                2 => serialport::StopBits::Two,
                _ => serialport::StopBits::One,
            };
            let parity = match params.parity {
                SerialParity::Odd => serialport::Parity::Odd,
                SerialParity::Even => serialport::Parity::Even,
                SerialParity::None => serialport::Parity::None,
            };
            let flow_control = match params.flow_control {
                SerialFlowControl::Software => serialport::FlowControl::Software,
                SerialFlowControl::Hardware => serialport::FlowControl::Hardware,
                SerialFlowControl::None => serialport::FlowControl::None,
            };

            let _port = serialport::new(&params.port_name, params.baud_rate)
                .data_bits(data_bits)
                .stop_bits(stop_bits)
                .parity(parity)
                .flow_control(flow_control)
                .timeout(Duration::from_secs(3))
                .open()
                .map_err(|e| {
                    let msg = e.to_string();
                    // macOS 上对 pty 虚拟串口调用 ioctl(TIOCEXCL) 会报 ENOTTY
                    if msg.contains("Not a typewriter") || msg.contains("ENOTTY") {
                        format!("{}\n{}", msg, t!("Serial.enotty_hint"))
                    } else {
                        msg
                    }
                })?;

            Ok::<(), String>(())
        })();

        self.is_testing = false;
        self.test_result = Some(result);
        cx.notify();
    }

    fn on_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(params) = self.build_serial_params(cx) else {
            self.test_result = Some(Err(t!("Serial.validation_error").to_string()));
            cx.notify();
            return;
        };

        let name = self.name_input.read(cx).text().to_string();
        let name = if name.is_empty() {
            format!("{}@{}", params.baud_rate, params.port_name)
        } else {
            name
        };

        let workspace_id = self.get_workspace_id(cx);
        let mut conn = StoredConnection::new_serial(name, params, workspace_id);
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
        // 保存落地之后还要回到这个窗口：切「已保存」状态、并重试一次关窗（见下面）。
        let window_handle = window.window_handle();

        cx.spawn(async move |this, cx| {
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
                    // 保存已经落地：把表单切到「已保存」，并**再关一次窗**。
                    // 前面那次关窗是同步发生的，窗口正常已经消失；只有隐藏失败时它会留在屏幕上
                    // （关闭漏斗返回 `Retained`）—— 那一次拿不到保存结果，所以提示要从这里发：
                    // 到这个点才知道「已保存」，也只有到这里下一次保存才会变成更新而不是新建。
                    _ = cx.update_window(window_handle, |_, window, cx| {
                        let _ = this.update(cx, |form, cx| form.mark_saved(&saved_conn, cx));
                        let _ = one_core::window_close::close_window_after_save(window, cx);
                    });
                    let _ = cx.update(|cx| {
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
                    });
                }
                Err(e) => {
                    tracing::error!("保存串口连接失败: {}", e);
                }
            }
        })
        .detach();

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

    fn on_refresh_ports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ports = enumerate_ports();
        let selected = self.get_port_name(cx);

        // 找到当前选中端口在新列表中的索引
        let selected_index = if selected.is_empty() {
            None
        } else {
            ports
                .iter()
                .position(|p| p.name == selected)
                .map(|ix| IndexPath::default().row(ix))
        };

        self.port_select.update(cx, |state, cx| {
            *state = SelectState::new(ports, selected_index, window, cx);
        });
        cx.notify();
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

impl Focusable for SerialFormWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SerialFormWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_testing = self.is_testing;

        let test_result_element = match &self.test_result {
            Some(Ok(())) => Some(
                div()
                    .text_sm()
                    .text_color(cx.theme().success)
                    .child(t!("Serial.test_success").to_string()),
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
                    .id("serial-form-content")
                    .flex_1()
                    .p_3()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                self.render_form_row(
                                    &t!("Serial.name"),
                                    Input::new(&self.name_input),
                                ),
                            )
                            .child(
                                self.render_form_row(
                                    &t!("Serial.port_name"),
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Select::new(&self.port_select).w_full()),
                                        )
                                        .child(
                                            Button::new("refresh-ports")
                                                .small()
                                                .outline()
                                                .label(t!("Serial.refresh_ports").to_string())
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.on_refresh_ports(window, cx);
                                                })),
                                        ),
                                ),
                            )
                            .child(self.render_form_row("", Input::new(&self.port_name_input)))
                            .child(
                                self.render_form_row(
                                    &t!("Serial.baud_rate"),
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            div().flex_1().child(
                                                Select::new(&self.baud_rate_select).w_full(),
                                            ),
                                        )
                                        .child(
                                            div().flex_1().child(Input::new(&self.baud_rate_input)),
                                        ),
                                ),
                            )
                            .child(self.render_form_row(
                                &t!("Serial.data_bits"),
                                Select::new(&self.data_bits_select).w_full(),
                            ))
                            .child(self.render_form_row(
                                &t!("Serial.stop_bits"),
                                Select::new(&self.stop_bits_select).w_full(),
                            ))
                            .child(self.render_form_row(
                                &t!("Serial.parity"),
                                Select::new(&self.parity_select).w_full(),
                            ))
                            .child(self.render_form_row(
                                &t!("Serial.flow_control"),
                                Select::new(&self.flow_control_select).w_full(),
                            ))
                            .child(self.render_form_row(
                                &t!("Serial.workspace"),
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
                                                    Button::new("sync-serial-teams")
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
                            .child(self.render_form_row(
                                &t!("Serial.remark"),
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
                                t!("Connection.test").to_string()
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

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use gpui_component::select::SelectEvent;
    use one_core::cloud_sync::{TeamKeyCacheStatus, TeamOption};
    use one_core::settings::AppSettings;
    use one_core::storage::{
        SerialFlowControl, SerialParams, SerialParity, StoredConnection, TeamMembershipState,
        Workspace,
    };

    fn custom_baud_rate_connection() -> StoredConnection {
        StoredConnection::new_serial(
            "custom baud rate".to_string(),
            SerialParams {
                port_name: "/dev/ttyUSB0".to_string(),
                baud_rate: 1_500_000,
                data_bits: 8,
                stop_bits: 1,
                parity: SerialParity::None,
                flow_control: SerialFlowControl::None,
            },
            None,
        )
    }

    #[gpui::test]
    fn serial_form_preserves_and_builds_custom_baud_rate(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });

        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SerialFormWindow::new(
                super::SerialFormWindowConfig {
                    initial_connection: None,
                    initial_workspace_id: None,
                    editing_connection: Some(custom_baud_rate_connection()),
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        let (custom_baud_rate, built) = form.read_with(cx, |form, cx| {
            (
                form.baud_rate_input.read(cx).text().to_string(),
                form.build_serial_params(cx),
            )
        });

        assert_eq!(custom_baud_rate, "1500000");
        assert_eq!(
            built.expect("自定义波特率串口表单应能构建参数").baud_rate,
            1_500_000
        );
    }

    #[gpui::test]
    fn serial_form_builds_user_entered_custom_baud_rate(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });

        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SerialFormWindow::new(
                super::SerialFormWindowConfig {
                    initial_connection: None,
                    initial_workspace_id: None,
                    editing_connection: None,
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });

        form.update_in(cx, |form, window, cx| {
            form.port_name_input.update(cx, |input, cx| {
                input.set_value("/dev/ttyUSB0", window, cx);
            });
            form.baud_rate_input.update(cx, |input, cx| {
                input.set_value("1500000", window, cx);
            });
        });

        assert_eq!(
            form.read_with(cx, |form, cx| form.build_serial_params(cx))
                .expect("用户输入自定义波特率后应能构建串口参数")
                .baud_rate,
            1_500_000
        );
    }

    #[gpui::test]
    fn selecting_preset_clears_custom_baud_rate(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });

        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SerialFormWindow::new(
                super::SerialFormWindowConfig {
                    initial_connection: None,
                    initial_workspace_id: None,
                    editing_connection: Some(custom_baud_rate_connection()),
                    workspaces: Vec::new(),
                    teams: Vec::new(),
                },
                window,
                cx,
            )
        });
        form.update_in(cx, |form, window, cx| {
            form.baud_rate_select.update(cx, |select, cx| {
                select.set_selected_value(&921_600, window, cx);
                cx.emit(SelectEvent::Confirm(Some(921_600)));
            });
        });

        let (custom_baud_rate, built_baud_rate) = form.read_with(cx, |form, cx| {
            (
                form.baud_rate_input.read(cx).text().to_string(),
                form.build_serial_params(cx)
                    .expect("选择预设波特率后应能构建串口参数")
                    .baud_rate,
            )
        });
        assert_eq!(custom_baud_rate, "");
        assert_eq!(built_baud_rate, 921_600);
    }

    fn serial_connection_with_metadata(
        name: &str,
        port_name: &str,
        workspace_id: i64,
    ) -> StoredConnection {
        let mut connection = StoredConnection::new_serial(
            name.to_string(),
            SerialParams {
                port_name: port_name.to_string(),
                baud_rate: 57_600,
                data_bits: 7,
                stop_bits: 2,
                parity: SerialParity::Even,
                flow_control: SerialFlowControl::Hardware,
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

    fn serial_workspace(id: i64, name: &str) -> Workspace {
        let mut workspace = Workspace::new(name.to_string());
        workspace.id = Some(id);
        workspace
    }

    fn serial_team(id: &str) -> TeamOption {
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
    fn serial_form_initial_connection_does_not_enter_edit_mode() {
        let config = super::SerialFormWindowConfig {
            editing_connection: None,
            initial_connection: Some(serial_connection_with_metadata(
                "copied serial",
                "/dev/ttyUSB9",
                1,
            )),
            initial_workspace_id: None,
            workspaces: Vec::new(),
            teams: Vec::new(),
        };

        assert!(!config.is_editing());
        assert_eq!(
            Some("copied serial"),
            config
                .connection_to_load()
                .map(|connection| connection.name.as_str())
        );
    }

    #[test]
    fn serial_form_editing_connection_takes_precedence_over_initial_connection() {
        let config = super::SerialFormWindowConfig {
            editing_connection: Some(serial_connection_with_metadata(
                "existing serial",
                "/dev/ttyUSB0",
                1,
            )),
            initial_connection: Some(serial_connection_with_metadata(
                "copied serial",
                "/dev/ttyUSB9",
                2,
            )),
            initial_workspace_id: None,
            workspaces: Vec::new(),
            teams: Vec::new(),
        };

        assert!(config.is_editing());
        assert_eq!(
            Some("existing serial"),
            config
                .connection_to_load()
                .map(|connection| connection.name.as_str())
        );
    }

    #[gpui::test]
    fn serial_form_prefills_initial_connection_without_edit_identity(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AppSettings::default());
            gpui_component::init(cx);
        });
        let initial = serial_connection_with_metadata("copied serial", "/dev/ttyUSB9", 1);
        let expected_ai_access = initial.ai_access_level;
        let (form, cx) = cx.add_window_view(|window, cx| {
            super::SerialFormWindow::new(
                super::SerialFormWindowConfig {
                    editing_connection: None,
                    initial_connection: Some(initial),
                    initial_workspace_id: Some(2),
                    workspaces: vec![serial_workspace(1, "One"), serial_workspace(2, "Two")],
                    teams: vec![serial_team("team-1")],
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
            assert_eq!("copied serial", form.name_input.read(cx).text().to_string());
            assert_eq!(
                "/dev/ttyUSB9",
                form.port_name_input.read(cx).text().to_string()
            );
            assert_eq!(Some(1), form.get_workspace_id(cx));
            assert_eq!(Some("team-1".to_string()), form.get_team_id(cx));
            assert!(!form.sync_enabled);
            assert_eq!(
                "copied remark",
                form.remark_input.read(cx).text().to_string()
            );

            let params = form.build_serial_params(cx).expect("预填串口参数");
            assert_eq!(params.port_name, "/dev/ttyUSB9");
            assert_eq!(params.baud_rate, 57_600);
            assert_eq!(params.data_bits, 7);
            assert_eq!(params.stop_bits, 2);
            assert_eq!(params.parity, SerialParity::Even);
            assert_eq!(params.flow_control, SerialFlowControl::Hardware);

            let mut saved = StoredConnection::new_serial("new serial".to_string(), params, Some(1));
            form.apply_preserved_metadata(&mut saved);
            assert_eq!(None, saved.id);
            assert_eq!(None, saved.cloud_id);
            assert_eq!(None, saved.last_synced_at);
            assert_eq!(None, saved.owner_id);
            assert_eq!(expected_ai_access, saved.ai_access_level);
        });
    }
}
