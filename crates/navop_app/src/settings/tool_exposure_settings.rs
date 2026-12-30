use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use extension_runtime::{RegisteredShellAppContribution, RegisteredToolContribution};
use gpui::{AnyElement, App, IntoElement, ParentElement as _, Styled as _, Window, div};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::setting::{SettingGroup, SettingItem};
use gpui_component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use one_core::settings::{AppSettings, ToolExposureSettings, ToolExposureToolsetSettings};
use rust_i18n::t;

pub fn mcp_tool_exposure_setting_group(
    default_settings: &ToolExposureSettings,
    cx: &mut App,
) -> SettingGroup {
    tool_exposure_group(ToolExposureSurface::Mcp, &default_settings.mcp, cx)
}

pub fn agent_tool_exposure_setting_group(
    default_settings: &ToolExposureSettings,
    cx: &mut App,
) -> SettingGroup {
    tool_exposure_group(ToolExposureSurface::Agent, &default_settings.agent, cx)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolExposureSurface {
    Mcp,
    Agent,
}

impl ToolExposureSurface {
    fn slug(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Agent => "agent",
        }
    }

    fn title_key(self) -> &'static str {
        match self {
            Self::Mcp => "Settings.General.ToolExposure.mcp_group_title",
            Self::Agent => "Settings.General.ToolExposure.agent_group_title",
        }
    }

    fn description_key(self) -> &'static str {
        match self {
            Self::Mcp => "Settings.General.ToolExposure.mcp_group_desc",
            Self::Agent => "Settings.General.ToolExposure.agent_group_desc",
        }
    }

    fn current<'a>(self, settings: &'a AppSettings) -> &'a ToolExposureToolsetSettings {
        match self {
            Self::Mcp => &settings.tool_exposure.mcp,
            Self::Agent => &settings.tool_exposure.agent,
        }
    }

    fn current_mut<'a>(self, settings: &'a mut AppSettings) -> &'a mut ToolExposureToolsetSettings {
        match self {
            Self::Mcp => &mut settings.tool_exposure.mcp,
            Self::Agent => &mut settings.tool_exposure.agent,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct ToolExposureCapabilities {
    shell: bool,
    database: bool,
}

#[cfg(test)]
impl ToolExposureCapabilities {
    const FULL: Self = Self {
        shell: true,
        database: true,
    };
    const SHELL_ONLY: Self = Self {
        shell: true,
        database: false,
    };
    const DATABASE_ONLY: Self = Self {
        shell: false,
        database: true,
    };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolExposureItem {
    Terminal,
    TerminalSshExec,
    TerminalExec,
    Connections,
    Sftp,
    Redis,
    Mongo,
    Database,
    Notes,
    InternalFunctions,
    Extensions,
}

/// 工具集所属领域，用来按产品裁剪设置页。
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolExposureDomain {
    /// 终端 / SSH / SFTP：只有装配了终端领域的产品才有这些工具集。
    Shell,
    /// 数据库 / Redis / MongoDB：只有装配了数据库领域的产品才有这些工具集。
    Database,
    /// 连接、笔记、内置函数、扩展：三产品一致。
    General,
}

#[cfg(test)]
impl ToolExposureItem {
    const MCP_VISIBLE: [Self; 11] = [
        Self::Terminal,
        Self::TerminalSshExec,
        Self::TerminalExec,
        Self::Connections,
        Self::Sftp,
        Self::Redis,
        Self::Mongo,
        Self::Database,
        Self::Notes,
        Self::InternalFunctions,
        Self::Extensions,
    ];
    const AGENT_VISIBLE: [Self; 11] = [
        Self::Terminal,
        Self::TerminalSshExec,
        Self::TerminalExec,
        Self::Connections,
        Self::Sftp,
        Self::Redis,
        Self::Mongo,
        Self::Database,
        Self::Notes,
        Self::InternalFunctions,
        Self::Extensions,
    ];

    fn domain(self) -> ToolExposureDomain {
        match self {
            Self::Terminal | Self::TerminalSshExec | Self::TerminalExec | Self::Sftp => {
                ToolExposureDomain::Shell
            }
            Self::Redis | Self::Mongo | Self::Database => ToolExposureDomain::Database,
            Self::Connections | Self::Notes | Self::InternalFunctions | Self::Extensions => {
                ToolExposureDomain::General
            }
        }
    }

    /// 该工具集在当前产品里是否真的存在。
    ///
    /// 领域能力决定终端 / 数据库两组工具集；扩展工具集还要求进程带 nsh 宿主，
    /// 否则只会保存一个无效开关。
    fn available(self, capabilities: ToolExposureCapabilities, nsh_ui: bool) -> bool {
        if self == Self::Extensions && !nsh_ui {
            return false;
        }
        match self.domain() {
            ToolExposureDomain::Shell => capabilities.shell,
            ToolExposureDomain::Database => capabilities.database,
            ToolExposureDomain::General => true,
        }
    }

    #[cfg(test)]
    fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::TerminalSshExec => "terminal_ssh_exec",
            Self::TerminalExec => "terminal_exec",
            Self::Connections => "connections",
            Self::Sftp => "sftp",
            Self::Redis => "redis",
            Self::Mongo => "mongo",
            Self::Database => "database",
            Self::Notes => "notes",
            Self::InternalFunctions => "internal_functions",
            Self::Extensions => "extensions",
        }
    }

    fn title_key(self) -> &'static str {
        match self {
            Self::Terminal => "Settings.General.ToolExposure.terminal",
            Self::TerminalSshExec => "Settings.General.ToolExposure.terminal_ssh_exec",
            Self::TerminalExec => "Settings.General.ToolExposure.terminal_exec",
            Self::Connections => "Settings.General.ToolExposure.connections",
            Self::Sftp => "Settings.General.ToolExposure.sftp",
            Self::Redis => "Settings.General.ToolExposure.redis",
            Self::Mongo => "Settings.General.ToolExposure.mongo",
            Self::Database => "Settings.General.ToolExposure.database",
            Self::Notes => "Settings.General.ToolExposure.notes",
            Self::InternalFunctions => "Settings.General.ToolExposure.internal_functions",
            Self::Extensions => "Settings.General.ToolExposure.extensions",
        }
    }

    fn description_key(self) -> &'static str {
        match self {
            Self::Terminal => "Settings.General.ToolExposure.terminal_desc",
            Self::TerminalSshExec => "Settings.General.ToolExposure.terminal_ssh_exec_desc",
            Self::TerminalExec => "Settings.General.ToolExposure.terminal_exec_desc",
            Self::Connections => "Settings.General.ToolExposure.connections_desc",
            Self::Sftp => "Settings.General.ToolExposure.sftp_desc",
            Self::Redis => "Settings.General.ToolExposure.redis_desc",
            Self::Mongo => "Settings.General.ToolExposure.mongo_desc",
            Self::Database => "Settings.General.ToolExposure.database_desc",
            Self::Notes => "Settings.General.ToolExposure.notes_desc",
            Self::InternalFunctions => "Settings.General.ToolExposure.internal_functions_desc",
            Self::Extensions => "Settings.General.ToolExposure.extensions_desc",
        }
    }

    fn get(self, settings: &ToolExposureToolsetSettings) -> bool {
        match self {
            Self::Terminal => settings.terminal,
            Self::TerminalSshExec => settings.terminal_ssh_exec,
            Self::TerminalExec => settings.terminal_exec,
            Self::Connections => settings.connections,
            Self::Sftp => settings.sftp,
            Self::Redis => settings.redis,
            Self::Mongo => settings.mongo,
            Self::Database => settings.database,
            Self::Notes => settings.notes,
            Self::InternalFunctions => settings.internal_functions,
            Self::Extensions => settings.extensions,
        }
    }

    fn set(self, settings: &mut ToolExposureToolsetSettings, enabled: bool) {
        match self {
            Self::Terminal => settings.terminal = enabled,
            Self::TerminalSshExec => settings.terminal_ssh_exec = enabled,
            Self::TerminalExec => settings.terminal_exec = enabled,
            Self::Connections => settings.connections = enabled,
            Self::Sftp => settings.sftp = enabled,
            Self::Redis => settings.redis = enabled,
            Self::Mongo => settings.mongo = enabled,
            Self::Database => settings.database = enabled,
            Self::Notes => settings.notes = enabled,
            Self::InternalFunctions => settings.internal_functions = enabled,
            Self::Extensions => settings.extensions = enabled,
        }
    }
}

fn tool_exposure_group(
    surface: ToolExposureSurface,
    _default_settings: &ToolExposureToolsetSettings,
    cx: &mut App,
) -> SettingGroup {
    SettingGroup::new()
        .title(t!(surface.title_key()))
        .description(t!(surface.description_key()))
        .items(builtin_tool_setting_items(surface, cx))
        .items(extension_tool_setting_items(surface, cx))
}

#[derive(Clone)]
struct BuiltinToolGroup {
    id: String,
    title: String,
    tools: Vec<tool_runtime::RuntimeToolDescriptor>,
}

fn builtin_tool_groups(surface: ToolExposureSurface, cx: &mut App) -> Vec<BuiltinToolGroup> {
    let descriptors = match crate::public_mcp_runtime::registered_builtin_tool_catalog(
        cx,
        surface == ToolExposureSurface::Agent,
    ) {
        Ok(descriptors) => descriptors,
        Err(error) => {
            tracing::warn!("构建设置页内置工具目录失败: {error}");
            return Vec::new();
        }
    };
    let mut groups: BTreeMap<String, Vec<tool_runtime::RuntimeToolDescriptor>> = BTreeMap::new();
    for tool in descriptors {
        let prefix = tool.id.as_str().split_once('.').map(|(prefix, _)| prefix);
        let module = match prefix {
            Some("workspaces") => "connections",
            Some("onetcli") => "internal_functions",
            Some("database") => "db",
            Some("mongodb") => "mongo",
            Some(prefix) if !prefix.is_empty() => prefix,
            _ => "app",
        };
        groups.entry(module.to_string()).or_default().push(tool);
    }
    groups
        .into_iter()
        .map(|(id, tools)| BuiltinToolGroup {
            title: builtin_module_title(&id),
            id,
            tools,
        })
        .filter(|group| {
            if matches!(group.id.as_str(), "db" | "redis" | "mongo") {
                crate::product::supports_database_domain()
            } else if matches!(group.id.as_str(), "terminal" | "ssh" | "sftp") {
                crate::product::supports_shell_domain()
            } else {
                true
            }
        })
        .collect()
}

fn builtin_module_title(id: &str) -> String {
    match id {
        "terminal" => t!("Settings.General.ToolExposure.terminal").to_string(),
        "ssh" => "SSH".into(),
        "sftp" => t!("Settings.General.ToolExposure.sftp").to_string(),
        "connections" => t!("Settings.General.ToolExposure.connections").to_string(),
        "db" => t!("Settings.General.ToolExposure.database").to_string(),
        "redis" => t!("Settings.General.ToolExposure.redis").to_string(),
        "mongo" => t!("Settings.General.ToolExposure.mongo").to_string(),
        "notes" => t!("Settings.General.ToolExposure.notes").to_string(),
        "internal_functions" => t!("Settings.General.ToolExposure.internal_functions").to_string(),
        "docker" => "Docker".into(),
        "navop" | "app" => "Navop".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_else(|| "Other".into())
        }
    }
}

fn builtin_group_keywords(group: &BuiltinToolGroup) -> Vec<String> {
    let mut keywords = vec![group.id.clone(), group.title.clone()];
    for tool in &group.tools {
        keywords.extend([
            tool.id.as_str().to_string(),
            tool.title.clone(),
            tool.description.clone(),
        ]);
    }
    keywords
}

fn builtin_tool_setting_items(surface: ToolExposureSurface, cx: &mut App) -> Vec<SettingItem> {
    builtin_tool_groups(surface, cx)
        .into_iter()
        .map(|group| {
            let selected = SelectedExtensionTool::default();
            let keywords = builtin_group_keywords(&group);
            let dirty_group = group.clone();
            let reset_group = group.clone();
            SettingItem::render(move |_options, window, cx| {
                render_builtin_tool_group(&group, surface, selected.clone(), window, cx)
            })
            .keywords(keywords)
            .on_reset(
                move |cx| {
                    let disabled = &AppSettings::global(cx).tool_exposure.disabled_tools;
                    dirty_group
                        .tools
                        .iter()
                        .any(|tool| disabled.contains(tool.id.as_str()))
                },
                move |window, cx| {
                    let ids = reset_group
                        .tools
                        .iter()
                        .map(|tool| tool.id.as_str().to_string())
                        .collect::<Vec<_>>();
                    update_builtin_tools_enabled(surface, &reset_group, &ids, true, cx);
                    window.refresh();
                },
            )
        })
        .collect()
}

fn builtin_enabled_tool_count(group: &BuiltinToolGroup, cx: &App) -> usize {
    let disabled = &AppSettings::global(cx).tool_exposure.disabled_tools;
    group
        .tools
        .iter()
        .filter(|tool| !disabled.contains(tool.id.as_str()))
        .count()
}

fn builtin_module_gate_enabled(
    surface: ToolExposureSurface,
    group: &BuiltinToolGroup,
    cx: &App,
) -> bool {
    let toolsets = surface.current(AppSettings::global(cx));
    match group.id.as_str() {
        "terminal" => toolsets.terminal && toolsets.terminal_exec,
        "ssh" => toolsets.terminal && toolsets.terminal_ssh_exec,
        "sftp" => toolsets.sftp,
        "connections" => toolsets.connections,
        "db" => toolsets.database,
        "redis" => toolsets.redis,
        "mongo" => toolsets.mongo,
        "notes" => toolsets.notes,
        "internal_functions" => toolsets.internal_functions,
        _ => true,
    }
}

fn sync_builtin_module_gate(
    surface: ToolExposureSurface,
    group: &BuiltinToolGroup,
    settings: &mut AppSettings,
) {
    let enabled = group.tools.iter().any(|tool| {
        !settings
            .tool_exposure
            .disabled_tools
            .contains(tool.id.as_str())
    });
    let toolsets = surface.current_mut(settings);
    match group.id.as_str() {
        "terminal" => {
            if enabled {
                toolsets.terminal = true;
            }
            toolsets.terminal_exec = enabled;
        }
        "ssh" => {
            if enabled {
                toolsets.terminal = true;
            }
            toolsets.terminal_ssh_exec = enabled;
        }
        "sftp" => toolsets.sftp = enabled,
        "connections" => toolsets.connections = enabled,
        "db" => toolsets.database = enabled,
        "redis" => toolsets.redis = enabled,
        "mongo" => toolsets.mongo = enabled,
        "notes" => toolsets.notes = enabled,
        "internal_functions" => toolsets.internal_functions = enabled,
        _ => {}
    }
}

fn render_builtin_tool_group(
    group: &BuiltinToolGroup,
    surface: ToolExposureSurface,
    selected: SelectedExtensionTool,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let enabled = if builtin_module_gate_enabled(surface, group, cx) {
        builtin_enabled_tool_count(group, cx)
    } else {
        0
    };
    let mut card = v_flex()
        .w_full()
        .my_2()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .w_full()
                .gap_3()
                .p_3()
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_1()
                        .child(div().text_sm().font_medium().child(group.title.clone()))
                        .child(div().text_xs().text_color(muted).child(group.id.clone())),
                )
                .child(div().text_xs().text_color(muted).child(t!(
                    "Settings.General.ToolExposure.enabled_tools_count",
                    enabled = enabled,
                    total = group.tools.len()
                )))
                .child(
                    Checkbox::new(format!("builtin-module-{}-{}", surface.slug(), group.id))
                        .checked(enabled > 0)
                        .on_click({
                            let gate_group = group.clone();
                            let ids = group
                                .tools
                                .iter()
                                .map(|tool| tool.id.as_str().to_string())
                                .collect::<Vec<_>>();
                            move |checked, window, cx| {
                                update_builtin_tools_enabled(surface, &gate_group, &ids, *checked, cx);
                                window.refresh();
                            }
                        }),
                ),
        )
        .child(
            div()
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(muted)
                .child(t!("Settings.General.ToolExposure.builtin_selection_note").to_string()),
        );
    for tool in &group.tools {
        card = card.child(render_builtin_tool_row(
            group,
            tool,
            surface,
            selected.clone(),
            cx,
        ));
    }
    card.into_any_element()
}

fn render_builtin_tool_row(
    group: &BuiltinToolGroup,
    tool: &tool_runtime::RuntimeToolDescriptor,
    surface: ToolExposureSurface,
    selected: SelectedExtensionTool,
    cx: &mut App,
) -> AnyElement {
    let enabled = builtin_module_gate_enabled(surface, group, cx)
        && !AppSettings::global(cx)
            .tool_exposure
            .disabled_tools
            .contains(tool.id.as_str());
    let expanded = selected.borrow().as_deref() == Some(tool.id.as_str());
    let muted = cx.theme().muted_foreground;
    let mut row = v_flex()
        .w_full()
        .border_t_1()
        .border_color(cx.theme().border);
    row = row.child(
        h_flex()
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .items_center()
            .child(
                Checkbox::new(format!(
                    "builtin-tool-{}-{}",
                    surface.slug(),
                    tool.id.as_str()
                ))
                .checked(enabled)
                .on_click({
                    let gate_group = group.clone();
                    let tool_id = tool.id.as_str().to_string();
                    move |checked, window, cx| {
                        update_builtin_tools_enabled(
                            surface,
                            &gate_group,
                            std::slice::from_ref(&tool_id),
                            *checked,
                            cx,
                        );
                        window.refresh();
                    }
                }),
            )
            .child(
                Button::new(format!(
                    "builtin-tool-detail-{}-{}",
                    surface.slug(),
                    tool.id.as_str()
                ))
                .label(tool.title.clone())
                .ghost()
                .on_click({
                    let selected = selected.clone();
                    let tool_id = tool.id.as_str().to_string();
                    move |_, window, _cx| {
                        let is_expanded = selected.borrow().as_deref() == Some(tool_id.as_str());
                        *selected.borrow_mut() = if is_expanded {
                            None
                        } else {
                            Some(tool_id.clone())
                        };
                        window.refresh();
                    }
                }),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tool.id.as_str().to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("{:?}", tool.annotations.risk).to_lowercase()),
            ),
    );
    if expanded {
        row = row.child(render_builtin_tool_details(
            group,
            tool,
            selected.clone(),
            cx,
        ));
    }
    row.into_any_element()
}

fn render_builtin_tool_details(
    group: &BuiltinToolGroup,
    tool: &tool_runtime::RuntimeToolDescriptor,
    selected: SelectedExtensionTool,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let annotations = format!(
        "readOnly={} · destructive={} · idempotent={} · openWorld={} · supportsParallel={}",
        tool.annotations.read_only,
        tool.annotations.destructive,
        tool.annotations.idempotent,
        tool.annotations.open_world,
        tool.annotations.supports_parallel
    );
    let aliases = tool
        .aliases
        .iter()
        .map(|alias| alias.id.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let details: Vec<(String, String)> = vec![
        ("Tool ID".into(), tool.id.as_str().to_string()),
        ("Origin".into(), format!("{:?}", tool.origin)),
        ("Mode".into(), format!("{:?}", tool.mode)),
        ("Permissions".into(), tool.permissions.join(", ")),
        ("Adapters".into(), format!("{:?}", tool.adapters)),
        ("Aliases".into(), aliases),
        ("Target".into(), format!("{:?}", tool.target)),
        ("Annotations".into(), annotations),
    ];
    let input_schema = serde_json::to_string_pretty(&tool.input_schema)
        .unwrap_or_else(|_| tool.input_schema.to_string());
    let output_schema = serde_json::to_string_pretty(&tool.output_schema)
        .unwrap_or_else(|_| tool.output_schema.to_string());

    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .bg(cx.theme().muted)
        .child(div().text_sm().font_medium().child(tool.title.clone()))
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(tool.description.clone()),
        )
        .children(details.into_iter().map(|(label, value)| {
            h_flex()
                .w_full()
                .gap_2()
                .items_start()
                .child(div().w_24().text_xs().text_color(muted).child(label))
                .child(div().flex_1().text_xs().child(value))
        }))
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .child(t!("Settings.General.ToolExposure.input_schema").to_string()),
                )
                .children(
                    input_schema
                        .lines()
                        .map(|line| div().text_xs().child(line.to_string())),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .child(t!("Settings.General.ToolExposure.output_schema").to_string()),
                )
                .children(
                    output_schema
                        .lines()
                        .map(|line| div().text_xs().child(line.to_string())),
                ),
        )
        .child(
            Button::new(format!(
                "builtin-tool-close-{}-{}",
                group.id,
                tool.id.as_str()
            ))
            .label(t!("Settings.General.ToolExposure.collapse").to_string())
            .ghost()
            .on_click(move |_, window, _cx| {
                *selected.borrow_mut() = None;
                window.refresh();
            }),
        )
        .into_any_element()
}

fn update_builtin_tools_enabled(
    surface: ToolExposureSurface,
    group: &BuiltinToolGroup,
    tool_ids: &[String],
    enabled: bool,
    cx: &mut App,
) {
    AppSettings::update_and_save(cx, |settings| {
        for tool_id in tool_ids {
            if enabled {
                settings.tool_exposure.disabled_tools.remove(tool_id);
            } else {
                settings
                    .tool_exposure
                    .disabled_tools
                    .insert(tool_id.clone());
            }
        }
        sync_builtin_module_gate(surface, group, settings);
    });
    ai_chat_view::emit_agent_tool_config_changed(cx);
}

#[derive(Clone)]
struct ExtensionToolGroup {
    extension_id: String,
    title: String,
    description: Option<String>,
    tools: Vec<RegisteredToolContribution>,
}

type SelectedExtensionTool = Rc<RefCell<Option<String>>>;

fn extension_tool_groups(cx: &App) -> Vec<ExtensionToolGroup> {
    let Some(catalog) = extension_runtime::global_catalog(cx) else {
        return Vec::new();
    };
    grouped_extension_tools(&catalog)
}

/// 扩展工具按所属扩展归组：扩展显示名称做组标题、扩展 ID 做稳定标识；
/// 组按标题（忽略大小写）再按扩展 ID 排序，组内工具按 ID 排序。
fn grouped_extension_tools(
    catalog: &extension_runtime::ExtensionRuntimeCatalog,
) -> Vec<ExtensionToolGroup> {
    let mut groups: BTreeMap<
        String,
        (
            RegisteredShellAppContribution,
            Vec<RegisteredToolContribution>,
        ),
    > = BTreeMap::new();
    for tool in catalog.tools() {
        let Some(app) = catalog.shell_app(&tool.extension_id) else {
            continue;
        };
        groups
            .entry(tool.extension_id.clone())
            .or_insert_with(|| (app.clone(), Vec::new()))
            .1
            .push(tool.clone());
    }
    let mut groups = groups
        .into_values()
        .map(|(app, mut tools)| {
            tools.sort_by(|left, right| left.id.cmp(&right.id));
            ExtensionToolGroup {
                extension_id: app.extension_id,
                title: app.title,
                description: app.description,
                tools,
            }
        })
        .collect::<Vec<_>>();
    groups.sort_by(|left, right| {
        left.title
            .to_lowercase()
            .cmp(&right.title.to_lowercase())
            .then_with(|| left.extension_id.cmp(&right.extension_id))
    });
    groups
}

fn extension_group_keywords(group: &ExtensionToolGroup) -> Vec<String> {
    let mut keywords = vec![
        group.title.clone(),
        group.extension_id.clone(),
        t!("Settings.General.ToolExposure.extensions").to_string(),
    ];
    for tool in &group.tools {
        keywords.extend([
            tool.title.clone(),
            tool.id.clone(),
            tool.description.clone(),
            tool.method.clone(),
        ]);
    }
    keywords
}

fn extension_tool_setting_items(surface: ToolExposureSurface, cx: &App) -> Vec<SettingItem> {
    if !crate::nsh_ui_available() {
        return Vec::new();
    }
    let groups = extension_tool_groups(cx);
    if groups.is_empty() {
        return vec![
            SettingItem::render(|_options, _window, cx| {
                div()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Settings.General.ToolExposure.no_extension_tools").to_string())
                    .into_any_element()
            })
            .keywords([t!("Settings.General.ToolExposure.extensions").to_string()]),
        ];
    }
    groups
        .into_iter()
        .map(|group| {
            let selected = SelectedExtensionTool::default();
            let keywords = extension_group_keywords(&group);
            let dirty_group = group.clone();
            let reset_group = group.clone();
            SettingItem::render(move |_options, window, cx| {
                render_extension_tool_group(&group, surface, selected.clone(), window, cx)
            })
            .keywords(keywords)
            .on_reset(
                move |cx| {
                    let disabled = &AppSettings::global(cx)
                        .tool_exposure
                        .disabled_extension_tools;
                    disabled.contains(&dirty_group.extension_id)
                        || dirty_group.tools.iter().any(|tool| {
                            disabled.contains(&one_core::settings::disabled_extension_tool_key(
                                &dirty_group.extension_id,
                                &tool.id,
                            ))
                        })
                },
                move |window, cx| {
                    let group = reset_group.clone();
                    update_disabled_extension_tools(surface, cx, move |settings| {
                        settings
                            .disabled_extension_tools
                            .remove(&group.extension_id);
                        for tool in &group.tools {
                            settings.disabled_extension_tools.remove(
                                &one_core::settings::disabled_extension_tool_key(
                                    &group.extension_id,
                                    &tool.id,
                                ),
                            );
                        }
                    });
                    window.refresh();
                },
            )
        })
        .collect()
}

fn enabled_tool_count(
    disabled: &std::collections::BTreeSet<String>,
    group: &ExtensionToolGroup,
) -> usize {
    group
        .tools
        .iter()
        .filter(|tool| {
            !one_core::settings::extension_tool_disabled(disabled, &group.extension_id, &tool.id)
        })
        .count()
}

fn render_extension_tool_group(
    group: &ExtensionToolGroup,
    surface: ToolExposureSurface,
    selected: SelectedExtensionTool,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let settings = AppSettings::global(cx);
    let disabled = &settings.tool_exposure.disabled_extension_tools;
    let extension_disabled =
        !surface.current(settings).extensions || disabled.contains(&group.extension_id);
    let enabled = if extension_disabled {
        0
    } else {
        enabled_tool_count(disabled, group)
    };
    let globally_enabled = surface.current(settings).extensions;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;

    let mut card = v_flex()
        .w_full()
        .my_2()
        .rounded_md()
        .border_1()
        .border_color(border)
        .child(
            h_flex()
                .w_full()
                .gap_3()
                .p_3()
                .items_center()
                .justify_between()
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_1()
                        .child(div().text_sm().font_medium().child(group.title.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(group.extension_id.clone()),
                        )
                        .children(group.description.iter().map(|description| {
                            div().text_xs().text_color(muted).child(description.clone())
                        })),
                )
                .child(div().text_xs().text_color(muted).child(t!(
                    "Settings.General.ToolExposure.enabled_tools_count",
                    enabled = enabled,
                    total = group.tools.len()
                )))
                .child(
                    Checkbox::new(format!(
                        "extension-tools-{}-{}",
                        surface.slug(),
                        group.extension_id
                    ))
                    .checked(!extension_disabled)
                    .on_click({
                        let extension_id = group.extension_id.clone();
                        move |checked, window, cx| {
                            set_extension_tools_enabled(
                                surface,
                                extension_id.clone(),
                                *checked,
                                cx,
                            );
                            window.refresh();
                        }
                    }),
                ),
        );

    if !globally_enabled {
        card = card.child(
            div()
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(muted)
                .child(t!("Settings.General.ToolExposure.selection_gate_note").to_string()),
        );
    }

    for tool in &group.tools {
        card = card.child(render_extension_tool_row(
            group,
            tool,
            surface,
            selected.clone(),
            cx,
        ));
    }
    card.into_any_element()
}

fn render_extension_tool_row(
    group: &ExtensionToolGroup,
    tool: &RegisteredToolContribution,
    surface: ToolExposureSurface,
    selected: SelectedExtensionTool,
    cx: &mut App,
) -> AnyElement {
    let disabled = &AppSettings::global(cx)
        .tool_exposure
        .disabled_extension_tools;
    let enabled = surface.current(AppSettings::global(cx)).extensions
        && !one_core::settings::extension_tool_disabled(disabled, &group.extension_id, &tool.id);
    let expanded = selected.borrow().as_deref() == Some(tool.id.as_str());
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let mut row = v_flex().w_full().border_t_1().border_color(border);
    row = row.child(
        h_flex()
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .items_center()
            .child(
                Checkbox::new(format!(
                    "extension-tool-{}-{}-{}",
                    surface.slug(),
                    group.extension_id,
                    tool.id
                ))
                .checked(enabled)
                .on_click({
                    let extension_id = group.extension_id.clone();
                    let tool_id = tool.id.clone();
                    move |checked, window, cx| {
                        set_extension_tool_enabled(
                            surface,
                            extension_id.clone(),
                            tool_id.clone(),
                            *checked,
                            cx,
                        );
                        window.refresh();
                    }
                }),
            )
            .child(
                Button::new(format!(
                    "extension-tool-detail-{}-{}-{}",
                    surface.slug(),
                    group.extension_id,
                    tool.id
                ))
                .label(tool.title.clone())
                .ghost()
                .on_click({
                    let selected = selected.clone();
                    let tool_id = tool.id.clone();
                    move |_, window, _cx| {
                        let is_expanded = selected.borrow().as_deref() == Some(tool_id.as_str());
                        *selected.borrow_mut() = if is_expanded {
                            None
                        } else {
                            Some(tool_id.clone())
                        };
                        window.refresh();
                    }
                }),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tool.id.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format_tool_risk(tool)),
            ),
    );
    if expanded {
        row = row.child(render_extension_tool_details(
            group,
            tool,
            selected.clone(),
            cx,
        ));
    }
    row.into_any_element()
}

fn render_extension_tool_details(
    group: &ExtensionToolGroup,
    tool: &RegisteredToolContribution,
    selected: SelectedExtensionTool,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let schema = serde_json::to_string_pretty(&tool.input_schema)
        .unwrap_or_else(|_| tool.input_schema.to_string());
    let public_name =
        universal_plugins::extension_tools::public_tool_name(&group.extension_id, &tool.id);
    let annotations = format!(
        "readOnly={} · destructive={} · idempotent={} · openWorld={} · supportsParallel={}",
        tool.annotations.read_only,
        tool.annotations.destructive,
        tool.annotations.idempotent,
        tool.annotations.open_world,
        tool.annotations.supports_parallel
    );
    let result_action = match tool.result_action {
        extension_runtime::ToolResultAction::Return => "return",
        extension_runtime::ToolResultAction::OpenConnection => "openConnection",
    };
    let details = vec![
        (
            t!("Settings.General.ToolExposure.public_name").to_string(),
            public_name.to_string(),
        ),
        ("Provider".to_string(), tool.method.clone()),
        ("Runtime".to_string(), tool.runtime_key.clone()),
        (
            t!("Settings.General.ToolExposure.connection_requirement").to_string(),
            if tool.connection { "true" } else { "false" }.into(),
        ),
        ("resultAction".to_string(), result_action.into()),
        ("Timeout".to_string(), format!("{} ms", tool.timeout_ms)),
        (
            "Max result".to_string(),
            format!("{} bytes", tool.max_result_bytes),
        ),
        ("Annotations".to_string(), annotations),
    ];

    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .bg(cx.theme().muted)
        .child(div().text_sm().font_medium().child(tool.title.clone()))
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(tool.description.clone()),
        )
        .children(details.into_iter().map(|(label, value)| {
            h_flex()
                .w_full()
                .gap_2()
                .items_start()
                .child(div().w_24().text_xs().text_color(muted).child(label))
                .child(div().flex_1().text_xs().child(value))
        }))
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .child(t!("Settings.General.ToolExposure.input_schema").to_string()),
                )
                .children(
                    schema
                        .lines()
                        .map(|line| div().text_xs().child(line.to_string())),
                ),
        )
        .child(
            Button::new(format!(
                "extension-tool-close-{}-{}",
                group.extension_id, tool.id
            ))
            .label(t!("Settings.General.ToolExposure.collapse").to_string())
            .ghost()
            .on_click(move |_, window, _cx| {
                *selected.borrow_mut() = None;
                window.refresh();
            }),
        )
        .into_any_element()
}

fn format_tool_risk(tool: &RegisteredToolContribution) -> String {
    let risk = match tool.risk {
        extension_runtime::ToolRisk::Read => "read",
        extension_runtime::ToolRisk::Low => "low",
        extension_runtime::ToolRisk::Medium => "medium",
        extension_runtime::ToolRisk::High => "high",
        extension_runtime::ToolRisk::Critical => "critical",
    };
    if tool.annotations.read_only {
        format!("{risk} · readOnly")
    } else {
        risk.into()
    }
}

fn set_extension_tools_enabled(
    surface: ToolExposureSurface,
    extension_id: String,
    enabled: bool,
    cx: &mut App,
) {
    update_disabled_extension_tools(surface, cx, move |settings| {
        if enabled {
            settings.disabled_extension_tools.remove(&extension_id);
        } else {
            settings.disabled_extension_tools.insert(extension_id);
        }
    });
}

fn set_extension_tool_enabled(
    surface: ToolExposureSurface,
    extension_id: String,
    tool_id: String,
    enabled: bool,
    cx: &mut App,
) {
    update_disabled_extension_tools(surface, cx, move |settings| {
        let key = one_core::settings::disabled_extension_tool_key(&extension_id, &tool_id);
        if enabled {
            settings.disabled_extension_tools.remove(&key);
            // 在父扩展关闭时直接勾选一个工具，应同时打开父级，避免“点了但不生效”。
            settings.disabled_extension_tools.remove(&extension_id);
        } else {
            settings.disabled_extension_tools.insert(key);
        }
    });
}

fn update_disabled_extension_tools(
    surface: ToolExposureSurface,
    cx: &mut App,
    update: impl FnOnce(&mut ToolExposureSettings),
) {
    let groups = extension_tool_groups(cx);
    AppSettings::update_and_save(cx, |settings| {
        update(&mut settings.tool_exposure);
        let disabled = &settings.tool_exposure.disabled_extension_tools;
        surface.current_mut(settings).extensions = groups
            .iter()
            .any(|group| enabled_tool_count(disabled, group) > 0);
    });
    ai_chat_view::emit_agent_tool_config_changed(cx);
}

#[cfg(test)]
fn tool_exposure_item_ids(
    surface: ToolExposureSurface,
    capabilities: ToolExposureCapabilities,
) -> Vec<&'static str> {
    let items = match surface {
        ToolExposureSurface::Mcp => &ToolExposureItem::MCP_VISIBLE,
        ToolExposureSurface::Agent => &ToolExposureItem::AGENT_VISIBLE,
    };
    items
        .iter()
        .filter(|item| item.available(capabilities, crate::nsh_ui_available()))
        .map(|item| item.id())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全量产品的完整清单；扩展项只在带 nsh 宿主的构建里存在。
    fn full_item_ids() -> Vec<&'static str> {
        let mut ids = vec![
            "terminal",
            "terminal_ssh_exec",
            "terminal_exec",
            "connections",
            "sftp",
            "redis",
            "mongo",
            "database",
            "notes",
            "internal_functions",
            "extensions",
        ];
        if !crate::nsh_ui_available() {
            ids.pop();
        }
        ids
    }

    fn with_extensions(ids: &[&'static str]) -> Vec<&'static str> {
        let mut ids = ids.to_vec();
        if crate::nsh_ui_available() {
            ids.push("extensions");
        }
        ids
    }

    #[test]
    fn full_product_exposes_all_toolsets() {
        for surface in [ToolExposureSurface::Mcp, ToolExposureSurface::Agent] {
            assert_eq!(
                full_item_ids(),
                tool_exposure_item_ids(surface, ToolExposureCapabilities::FULL)
            );
        }
    }

    /// 终端产品没有数据库领域：数据库 / Redis / MongoDB 开关操作的是不存在的工具集。
    #[test]
    fn shell_product_hides_database_toolsets() {
        let expected = with_extensions(&[
            "terminal",
            "terminal_ssh_exec",
            "terminal_exec",
            "connections",
            "sftp",
            "notes",
            "internal_functions",
        ]);
        for surface in [ToolExposureSurface::Mcp, ToolExposureSurface::Agent] {
            assert_eq!(
                expected,
                tool_exposure_item_ids(surface, ToolExposureCapabilities::SHELL_ONLY)
            );
        }
    }

    /// 数据库产品没有终端领域：终端 / SSH / SFTP 开关操作的是不存在的工具集。
    #[test]
    fn database_product_hides_terminal_toolsets() {
        let expected = with_extensions(&[
            "connections",
            "redis",
            "mongo",
            "database",
            "notes",
            "internal_functions",
        ]);
        for surface in [ToolExposureSurface::Mcp, ToolExposureSurface::Agent] {
            assert_eq!(
                expected,
                tool_exposure_item_ids(surface, ToolExposureCapabilities::DATABASE_ONLY)
            );
        }
    }

    #[gpui::test]
    fn detailed_builtin_selection_syncs_legacy_module_gate(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::public_mcp_runtime::tests_helpers::register_connection_repository(cx);
            let mut settings = AppSettings::default();
            settings.tool_exposure.mcp.connections = false;
            cx.set_global(settings);
            let group = builtin_tool_groups(ToolExposureSurface::Mcp, cx)
                .into_iter()
                .find(|group| group.id == "connections")
                .expect("connections module");

            assert!(
                group.tools.iter().any(|tool| tool.id.as_str().starts_with("workspaces."))
            );
            let ids = group.tools.iter().map(|tool| tool.id.as_str().to_string()).collect::<Vec<_>>();
            update_builtin_tools_enabled(ToolExposureSurface::Mcp, &group, &ids, true, cx);
            assert!(AppSettings::global(cx).tool_exposure.mcp.connections);

            update_builtin_tools_enabled(ToolExposureSurface::Mcp, &group, &ids, false, cx);
            assert!(!AppSettings::global(cx).tool_exposure.mcp.connections);
        });
    }

    #[gpui::test]
    fn detailed_extension_selection_controls_exposure_without_a_separate_switch(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::public_mcp_runtime::tests_helpers::install_extension_catalog(
                cx,
                r#"{
                    "schema_version": 1,
                    "id": "com.navop.docker",
                    "name": "Docker",
                    "version": "0.1.0",
                    "engines": { "onetcli": ">=0.4.0", "nsh": "0.3.0" },
                    "permissions": ["shell:exec", "spawn:./bin/provider"],
                    "runtime": {
                        "ipc": [{
                            "id": "main",
                            "entry": { "command": "./bin/provider" },
                            "transport": { "kind": "local_socket" }
                        }]
                    },
                    "contributes": {
                        "shellApp": {
                            "entry": "./app/index.html",
                            "backends": { "main": "main" },
                            "modules": ["resource"]
                        },
                        "tools": [{
                            "id": "containers.list",
                            "title": "容器列表",
                            "description": "列出当前连接的容器",
                            "backend": "main",
                            "method": "containers/list",
                            "risk": "read"
                        }]
                    }
                }"#,
            );
            cx.set_global(AppSettings::default());

            let surface = ToolExposureSurface::Agent;
            set_extension_tools_enabled(surface, "com.navop.docker".into(), true, cx);
            assert!(AppSettings::global(cx).tool_exposure.agent.extensions);

            set_extension_tools_enabled(surface, "com.navop.docker".into(), false, cx);
            assert!(!AppSettings::global(cx).tool_exposure.agent.extensions);
        });
    }

    #[test]
    fn extension_tool_selection_counts_and_search_keywords_cover_each_tool() {
        let group = ExtensionToolGroup {
            extension_id: "com.navop.jumpserver".into(),
            title: "JumpServer".into(),
            description: Some("授权资产".into()),
            tools: vec![
                RegisteredToolContribution {
                    extension_id: "com.navop.jumpserver".into(),
                    id: "assets.search".into(),
                    title: "搜索资产".into(),
                    description: "搜索授权资产".into(),
                    runtime_key: "com.navop.jumpserver::main".into(),
                    method: "jumpserver/assets/list".into(),
                    input_schema: serde_json::json!({}),
                    risk: extension_runtime::ToolRisk::Read,
                    annotations: Default::default(),
                    connection: true,
                    result_action: extension_runtime::ToolResultAction::Return,
                    timeout_ms: 30_000,
                    max_result_bytes: 131_072,
                },
                RegisteredToolContribution {
                    extension_id: "com.navop.jumpserver".into(),
                    id: "assets.open".into(),
                    title: "打开资产".into(),
                    description: "打开 SSH".into(),
                    runtime_key: "com.navop.jumpserver::main".into(),
                    method: "jumpserver/assets/connection-draft".into(),
                    input_schema: serde_json::json!({}),
                    risk: extension_runtime::ToolRisk::Low,
                    annotations: Default::default(),
                    connection: true,
                    result_action: extension_runtime::ToolResultAction::OpenConnection,
                    timeout_ms: 60_000,
                    max_result_bytes: 65_536,
                },
            ],
        };
        let keywords = extension_group_keywords(&group);
        assert!(keywords.contains(&"assets.search".to_string()));
        assert!(keywords.contains(&"jumpserver/assets/list".to_string()));
        assert!(keywords.contains(&"assets.open".to_string()));

        let mut disabled = std::collections::BTreeSet::new();
        assert_eq!(enabled_tool_count(&disabled, &group), 2);
        disabled.insert("com.navop.jumpserver/assets.search".into());
        assert_eq!(enabled_tool_count(&disabled, &group), 1);
        disabled.insert("com.navop.jumpserver".into());
        assert_eq!(enabled_tool_count(&disabled, &group), 0);
    }

    fn test_manifest_json(
        id: &str,
        name: &str,
        shell_title: &str,
        tools: &[(&str, &str)],
    ) -> String {
        let tools = tools
            .iter()
            .map(|(tool_id, title)| {
                format!(
                    r#"{{"id":"{tool_id}","title":"{title}","description":"desc","backend":"main","method":"test/list","risk":"read"}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{
                "schema_version": 1,
                "id": "{id}",
                "name": "{name}",
                "version": "0.1.0",
                "engines": {{ "onetcli": ">=0.4.0", "nsh": "0.3.0" }},
                "permissions": ["shell:exec", "spawn:./bin/provider"],
                "runtime": {{
                    "ipc": [{{
                        "id": "main",
                        "entry": {{ "command": "./bin/provider" }},
                        "transport": {{ "kind": "local_socket" }}
                    }}]
                }},
                "contributes": {{
                    "shellApp": {{
                        "title": "{shell_title}",
                        "entry": "./app/index.html",
                        "backends": {{ "main": "main" }},
                        "modules": ["resource"]
                    }},
                    "tools": [{tools}]
                }}
            }}"#
        )
    }

    fn catalog_from_test_manifests(
        manifests: Vec<String>,
    ) -> extension_runtime::ExtensionRuntimeCatalog {
        let mut parsed = Vec::new();
        let mut directories = Vec::new();
        for manifest_json in manifests {
            let directory = tempfile::tempdir().expect("temporary extension dir");
            let entry = directory.path().join("app/index.html");
            std::fs::create_dir_all(entry.parent().expect("app dir")).expect("create app dir");
            std::fs::write(&entry, "<!doctype html>").expect("write app entry");
            std::fs::write(directory.path().join("extension.json"), manifest_json)
                .expect("write manifest");
            parsed.push(
                extension_runtime::extension::manifest::load_from_dir(directory.path())
                    .expect("manifest should parse"),
            );
            directories.push(directory);
        }
        extension_runtime::ExtensionRuntimeCatalog::from_manifests(parsed)
            .expect("catalog should build")
    }

    #[test]
    fn extension_tool_groups_use_display_title_and_stable_order() {
        let catalog = catalog_from_test_manifests(vec![
            test_manifest_json(
                "com.navop.b",
                "Beta Manifest Name",
                "Shared Display",
                &[("b.two", "B2"), ("b.one", "B1")],
            ),
            test_manifest_json(
                "com.navop.c",
                "Gamma Manifest Name",
                "Another Display",
                &[("c.one", "C1")],
            ),
            test_manifest_json(
                "com.navop.a",
                "Alpha Manifest Name",
                "Shared Display",
                &[("a.one", "A1")],
            ),
        ]);

        let groups = grouped_extension_tools(&catalog);
        let ids = groups
            .iter()
            .map(|group| group.extension_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            ["com.navop.c", "com.navop.a", "com.navop.b"],
            "组顺序应稳定：先按显示标题，再按扩展 ID 打破平局"
        );
        let titles = groups
            .iter()
            .map(|group| group.title.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            titles,
            ["Another Display", "Shared Display", "Shared Display"],
            "组标题应使用扩展显示名称（shellApp.title），而不是清单 name"
        );

        let shared_first = groups
            .iter()
            .find(|group| group.extension_id == "com.navop.a")
            .expect("com.navop.a 组");
        assert_eq!(shared_first.tools.len(), 1);
        assert_eq!(shared_first.tools[0].id, "a.one");
        assert!(
            shared_first
                .tools
                .iter()
                .all(|tool| tool.extension_id == "com.navop.a"),
            "工具应只出现在所属扩展的组内"
        );

        let shared_second = groups
            .iter()
            .find(|group| group.extension_id == "com.navop.b")
            .expect("com.navop.b 组");
        let tool_ids = shared_second
            .tools
            .iter()
            .map(|tool| tool.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tool_ids, ["b.one", "b.two"], "组内工具应按 ID 稳定排序");
    }
}
