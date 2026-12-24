use crate::background_task_panel::BackgroundTaskPanel;
use crate::layout::TOOLBAR_WIDTH;
use crate::settings::{AppSettings, TabDoubleClickAction};
use crate::sidebar_contribution::{
    SidebarContribution, SidebarPanelChrome, SidebarPanelId, SidebarPanelPolicy, SidebarPlacement,
    sidebar_panel_renders_header,
};
use crate::tab_actions::{
    TAB_TITLE_METADATA_KEY, clear_tab_activity, duplicate_tab_id, mark_tab_activity,
    next_duplicate_tab_title, normalize_title, resolve_tab_title,
};
use crate::tab_group::{
    TAB_GROUP_METADATA_KEY, TAB_SOURCE_TITLE_METADATA_KEY, TabBarEntry, TabGroup, TabGroupColor,
    TabGroupKind, TabGroupPersistence, TabLayoutInfo, project_tab_bar,
};
use crate::tab_navigation::{ActiveTabSlot, tab_number_target};
use crate::tab_source::{TAB_SOURCE_METADATA_KEY, TabSource, TabSourceKind};
use crate::tab_switcher::{TabSwitcherEntry, open_tab_switcher_dialog};
#[path = "terminal_status.rs"]
mod terminal_status;
use gpui::prelude::FluentBuilder;
use gpui::{Animation, AnimationExt, KeyBinding};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Bounds, Context, Decorations, Div, Element,
    ElementId, Entity, EntityId, EventEmitter, FocusHandle, Focusable, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, MouseButton, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, SharedString, Stateful, Style, Styled,
    Subscription, Task, Window, WindowControlArea, div, px,
};
use gpui::{ScrollHandle, StatefulInteractiveElement as _};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Disableable, Icon, InteractiveElementExt as _, Selectable as _, Sizable, Size,
    WindowExt as _, h_flex, notification::Notification, v_flex,
};
use one_assets::IconName;
use one_ui::{IconSize, LayoutSizeTokens, PanelHeader, PanelHeaderVariant};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
pub use terminal_status::CommandPhase;
use terminal_status::TerminalStatus;

const TAB_MIN_WIDTH: Pixels = px(60.0);
const TAB_RENAME_MIN_WIDTH: Pixels = px(280.0);
const TAB_CONTAINER_CONTEXT: &str = "TabContainer";

/// 标签最大宽度硬上限，防止超长标题撑爆标签栏。
const TAB_HARD_MAX_WIDTH: f32 = 400.0;
/// 每字符宽度的宽裕估算（含 CJK 余量），用于计算 max_w 上限。
/// 实际渲染宽度由 GPUI flex 布局按真实字体测量，此值仅做上限保护。
const TAB_CHAR_WIDTH_BUDGET: f32 = 12.0;
/// 标签中除标题外的固定 UI 预算：序号 + 图标 + 状态标 + 关闭按钮 +
/// gap_2 间距 + px_3 内边距。宽裕估算，确保上限不误伤正常标题。
const TAB_CHROME_BUDGET: f32 = 160.0;
/// 每个运行中标签的图标底色采用稳定哈希，保证同一窗口切换前后颜色一致。
const TAB_IDENTITY_COLOR_SEED: u32 = 0x811c_9dc5;
const TAB_IDENTITY_COLOR_PRIME: u32 = 0x0100_0193;
const TAB_ICON_BADGE_SIZE: Pixels = px(20.0);
const TAB_ICON_BADGE_RADIUS: Pixels = px(4.0);
const TAB_ICON_ACTIVE_BG_OPACITY: f32 = 0.28;
const TAB_ICON_INACTIVE_BG_OPACITY: f32 = 0.12;
const TAB_ICON_ACTIVE_BORDER_OPACITY: f32 = 0.75;
const TAB_ICON_INACTIVE_BORDER_OPACITY: f32 = 0.32;

type TabIdentityPalette = [gpui::Hsla; 6];

#[derive(Clone, Copy)]
struct TitlebarPlatform {
    is_linux: bool,
    is_macos: bool,
    is_windows: bool,
}

gpui::actions!(
    tab_container,
    [
        SwitchToTab1,
        SwitchToTab2,
        SwitchToTab3,
        SwitchToTab4,
        SwitchToTab5,
        SwitchToTab6,
        SwitchToTab7,
        SwitchToTab8,
        SwitchToTab9
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("alt-1", SwitchToTab1, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-2", SwitchToTab2, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-3", SwitchToTab3, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-4", SwitchToTab4, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-5", SwitchToTab5, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-6", SwitchToTab6, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-7", SwitchToTab7, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-8", SwitchToTab8, Some(TAB_CONTAINER_CONTEXT)),
        KeyBinding::new("alt-9", SwitchToTab9, Some(TAB_CONTAINER_CONTEXT)),
    ]);
}

// ============================================================================
// TabContainer Events
// ============================================================================

fn tab_display_number(slot: ActiveTabSlot, pinned_tab_count: usize) -> usize {
    match slot {
        ActiveTabSlot::Pinned(index) => index + 1,
        ActiveTabSlot::Regular(index) => pinned_tab_count + index + 1,
    }
}

fn render_tab_display_number(number: usize, text_color: gpui::Hsla) -> AnyElement {
    div()
        .flex_shrink_0()
        .min_w(px(12.0))
        .text_xs()
        .text_color(text_color)
        .child(number.to_string())
        .into_any_element()
}

fn render_tab_title(title: SharedString, text_color: gpui::Hsla) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_sm()
        .text_color(text_color)
        .text_ellipsis()
        .child(title)
        .into_any_element()
}

fn tab_identity_color_index(tab_id: &str, palette_len: usize) -> usize {
    if palette_len == 0 {
        return 0;
    }
    let mut hash = TAB_IDENTITY_COLOR_SEED;
    for byte in tab_id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(TAB_IDENTITY_COLOR_PRIME);
    }
    hash as usize % palette_len
}

fn tab_identity_palette(theme: &gpui_component::Theme) -> TabIdentityPalette {
    [
        theme.blue,
        theme.cyan,
        theme.green,
        theme.yellow,
        theme.magenta,
        theme.red,
    ]
}

fn tab_identity_color(palette: &TabIdentityPalette, tab_id: &str) -> gpui::Hsla {
    palette[tab_identity_color_index(tab_id, palette.len())]
}

fn tab_group_color(color: TabGroupColor, theme: &gpui_component::Theme) -> gpui::Hsla {
    match color {
        TabGroupColor::Blue => theme.blue,
        TabGroupColor::Green => theme.green,
        TabGroupColor::Yellow => theme.yellow,
        TabGroupColor::Purple => theme.magenta,
        TabGroupColor::Red => theme.red,
        TabGroupColor::Gray => theme.muted_foreground,
    }
}

fn tab_source_label(source: &TabSource) -> Option<SharedString> {
    match source {
        TabSource::Manual => None,
        TabSource::Agent { .. } => Some(t!("TabSource.agent").to_string().into()),
        TabSource::PublicMcp { .. } => Some(t!("TabSource.public_mcp").to_string().into()),
        TabSource::SftpOrphan => Some(t!("TabSource.sftp_orphan").to_string().into()),
    }
}

fn tab_source_badge(source: &TabSource, tab_id: &str, cx: &App) -> Option<AnyElement> {
    let (icon, accent) = match source {
        TabSource::Manual => return None,
        TabSource::Agent { .. } => (IconName::Bot, cx.theme().blue),
        TabSource::PublicMcp { .. } => (IconName::Network, cx.theme().green),
        TabSource::SftpOrphan => (IconName::FolderOpen, cx.theme().yellow),
    };
    let tooltip = tab_source_label(source)?.to_string();
    Some(
        h_flex()
            .id(SharedString::from(format!("tab-source-{tab_id}")))
            .debug_selector(|| format!("tab-source-{tab_id}"))
            .flex_shrink_0()
            .h(px(18.0))
            .px_1()
            .gap_1()
            .items_center()
            .rounded(px(4.0))
            .bg(accent.opacity(0.12))
            .text_color(accent)
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .child(Icon::new(icon).with_size(IconSize::Default))
            .into_any_element(),
    )
}

/// 给运行中的标签图标加一层稳定的主题色底片，当前标签再增强一档。
/// 这样多窗口/多标签时即使图标本身相同，也能一眼区分并定位当前所在标签。
fn render_tab_icon(
    icon: Icon,
    tab_id: &str,
    is_active: bool,
    palette: &TabIdentityPalette,
) -> AnyElement {
    let accent = tab_identity_color(palette, tab_id);
    div()
        .flex_shrink_0()
        .size(TAB_ICON_BADGE_SIZE)
        .flex()
        .items_center()
        .justify_center()
        .rounded(TAB_ICON_BADGE_RADIUS)
        .bg(accent.opacity(if is_active {
            TAB_ICON_ACTIVE_BG_OPACITY
        } else {
            TAB_ICON_INACTIVE_BG_OPACITY
        }))
        .border_1()
        .border_color(accent.opacity(if is_active {
            TAB_ICON_ACTIVE_BORDER_OPACITY
        } else {
            TAB_ICON_INACTIVE_BORDER_OPACITY
        }))
        .child(icon)
        .into_any_element()
}

/// SecureCRT-style connection status badges shown between the tab icon and the
/// title: green check when connected, red no-entry when disconnected, plus a
/// yellow lock when the connected session is also locked. Disconnected always
/// wins over the lock badge.
fn connection_status_badges(
    status: Option<TabConnectionStatus>,
    is_locked: bool,
) -> Vec<(IconName, SharedString)> {
    match status {
        Some(TabConnectionStatus::Disconnected) => {
            vec![(
                IconName::StatusDisconnected,
                t!("TabStatus.disconnected").into(),
            )]
        }
        Some(TabConnectionStatus::Connected) if is_locked => {
            vec![(
                IconName::StatusConnectedLocked,
                t!("TabStatus.connected_locked").into(),
            )]
        }
        Some(TabConnectionStatus::Connected) => {
            vec![(IconName::StatusConnected, t!("TabStatus.connected").into())]
        }
        _ => Vec::new(),
    }
}

fn render_connection_status_badges(
    status: Option<TabConnectionStatus>,
    is_locked: bool,
    badge_key: &str,
) -> AnyElement {
    let badges: Vec<AnyElement> = connection_status_badges(status, is_locked)
        .into_iter()
        .enumerate()
        .map(|(index, (icon, tooltip_text))| {
            status_badge(
                format!("{badge_key}-{index}"),
                icon,
                tooltip_text.to_string(),
            )
        })
        .collect();
    if badges.is_empty() {
        return div().flex_shrink_0().into_any_element();
    }
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_0p5()
        .children(badges)
        .into_any_element()
}

fn status_badge(id: String, icon: IconName, tooltip_text: String) -> AnyElement {
    div()
        .id(id)
        .flex_shrink_0()
        .size(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .child(Icon::new(icon).color().with_size(IconSize::Default))
        .into_any_element()
}

/// 只有存在标题时才渲染标题 tooltip：无标题标签（如固定首页标签，标题为空串）
/// 悬停时不应弹出空白提示；重命名期间由输入框接管，同样不显示。
fn tab_shows_title_tooltip(is_renaming: bool, title: &str) -> bool {
    !is_renaming && !title.trim().is_empty()
}

/// 标签栏放不下时，非活动标签按 flex 收缩到 `TAB_MIN_WIDTH`（类似 SecureCRT）；
/// 活动标签与正在重命名的标签始终保持完整宽度。
fn tab_keeps_full_width(is_active: bool, is_renaming: bool) -> bool {
    is_active || is_renaming
}

fn tab_width_bounds(tab_max_width: Pixels, is_renaming: bool) -> (Pixels, Pixels) {
    if !is_renaming {
        return (TAB_MIN_WIDTH, tab_max_width);
    }

    let max_width = if tab_max_width < TAB_RENAME_MIN_WIDTH {
        TAB_RENAME_MIN_WIDTH
    } else {
        tab_max_width
    };
    (TAB_RENAME_MIN_WIDTH, max_width)
}

pub(crate) fn sidebar_panel_initial_visibility(policy: SidebarPanelPolicy) -> bool {
    policy.initially_visible || !policy.hideable
}

pub(crate) fn sidebar_panel_uses_exclusive_slot(chrome: SidebarPanelChrome) -> bool {
    chrome != SidebarPanelChrome::None
}

pub(crate) fn sidebar_panel_allows_resize(
    chrome: SidebarPanelChrome,
    side_width: Option<Pixels>,
    bottom_height: Option<Pixels>,
) -> bool {
    if chrome == SidebarPanelChrome::None {
        return false;
    }

    side_width.is_some_and(|width| width > TOOLBAR_WIDTH)
        || bottom_height.is_some_and(|height| height > TOOLBAR_WIDTH)
}

pub(crate) fn sidebar_panel_allows_size_override(base_size: Option<Pixels>) -> bool {
    base_size.is_none_or(|size| size > TOOLBAR_WIDTH)
}

pub(crate) fn sidebar_panel_should_hide_for_exclusive_target(
    visible: bool,
    placement: SidebarPlacement,
    hideable: bool,
    chrome: SidebarPanelChrome,
    target_placement: SidebarPlacement,
) -> bool {
    visible
        && placement == target_placement
        && hideable
        && sidebar_panel_uses_exclusive_slot(chrome)
}

pub(crate) fn sidebar_panel_blocks_exclusive_target(
    visible: bool,
    placement: SidebarPlacement,
    hideable: bool,
    chrome: SidebarPanelChrome,
    target_placement: SidebarPlacement,
) -> bool {
    visible
        && placement == target_placement
        && !hideable
        && sidebar_panel_uses_exclusive_slot(chrome)
}

/// 终端或子视图上报的需要用户关注的通知语义类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabAttentionKind {
    /// 需要用户审批、确认或输入（例如 CLI 工具的 `Needs approval`）。
    Approval,
    /// 任务或回合已完成（例如 `Agent finished` / `Task complete`）。
    Completed,
    /// 其他通用提醒（例如未知正文的 OSC 9/777 或终端响铃 BEL）。
    Info,
}

/// 挂载在标签页上的待查看通知。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabAttention {
    pub kind: TabAttentionKind,
    pub title: Option<SharedString>,
    pub message: SharedString,
}

impl TabAttention {
    /// 从终端通知文本推导语义类别（审批/输入 vs 已完成 vs 通用）。
    ///
    /// 注意优先判断明确的“已完成”信号（例如 `"Agent finished"`、`"Task complete"`、
    /// `"Done — waiting for your input"` 或含 `"completed"` 的消息），避免像
    /// `"Task complete, waiting for next input"` / `"Finished, ready for input"` 这类
    /// 带有 `waiting for` / `input` 尾缀的完成通知被误归类为 `Approval`。
    /// 明确的审批/权限请求（`approval` / `approve` / `permission` / `confirm` /
    /// `question` / `审批` / `授权` / `权限` / `确认`）始终归为 `Approval`。
    pub fn classify(title: Option<&str>, body: &str) -> TabAttentionKind {
        let combined = match title {
            Some(title) if !title.trim().is_empty() => {
                format!("{} {}", title.trim(), body.trim()).to_ascii_lowercase()
            }
            _ => body.trim().to_ascii_lowercase(),
        };

        let is_explicit_approval = combined.contains("approval")
            || combined.contains("approve")
            || combined.contains("permission")
            || combined.contains("confirm")
            || combined.contains("question")
            || combined.contains("审批")
            || combined.contains("授权")
            || combined.contains("权限")
            || combined.contains("确认");

        if is_explicit_approval {
            return TabAttentionKind::Approval;
        }

        let is_completed = combined.contains("finished")
            || combined.contains("complete")
            || combined.contains("done")
            || combined.contains("succeeded")
            || combined.contains("ready")
            || combined.contains("已完成")
            || combined.contains("完成");

        if is_completed {
            return TabAttentionKind::Completed;
        }

        let is_waiting_input = combined.contains("needs your")
            || combined.contains("need your")
            || combined.contains("waiting for")
            || combined.contains("input")
            || combined.contains("等待输入")
            || combined.contains("等待你的");

        if is_waiting_input {
            TabAttentionKind::Approval
        } else {
            TabAttentionKind::Info
        }
    }

    pub fn from_notification(title: Option<String>, body: String) -> Self {
        let title = title
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let body = body.trim().to_string();
        let kind = Self::classify(title.as_deref(), &body);
        Self {
            kind,
            title: title.map(SharedString::from),
            message: SharedString::from(body),
        }
    }

    /// 供标签页悬停 tooltip 展示的摘要文本。
    pub fn tooltip_summary(&self) -> String {
        match (&self.title, self.message.as_ref()) {
            (Some(title), message) if !message.is_empty() => format!("{title}: {message}"),
            (Some(title), _) => title.to_string(),
            (None, message) => message.to_string(),
        }
    }
}

/// Events emitted by TabContent
#[derive(Clone)]
pub enum TabContentEvent {
    /// Tab state changed
    StateChanged,
    /// Tab content changed while it may be inactive.
    ContentChanged,
    /// Tab emitted an explicit user-facing attention notification (e.g. OSC 9 / 777 / BEL).
    Attention(TabAttention),
    Command(EntityId, CommandPhase),
    /// Update the source identifier used to associate this content with its owner.
    SourceChanged {
        from: SharedString,
    },
    /// Ask the owning container to close this content through its normal
    /// close lifecycle.
    CloseRequested,
    /// Insert a tab created by the current content into this container.
    OpenTab {
        tab: TabItem,
        mode: TabOpenMode,
    },
}

impl std::fmt::Debug for TabContentEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StateChanged => formatter.write_str("StateChanged"),
            Self::ContentChanged => formatter.write_str("ContentChanged"),
            Self::Command(_, phase) => formatter.debug_tuple("Command").field(phase).finish(),
            Self::Attention(attention) => {
                formatter.debug_tuple("Attention").field(attention).finish()
            }
            Self::SourceChanged { from } => formatter
                .debug_struct("SourceChanged")
                .field("from", from)
                .finish(),
            Self::CloseRequested => formatter.write_str("CloseRequested"),
            Self::OpenTab { tab, mode } => formatter
                .debug_struct("OpenTab")
                .field("tab_id", &tab.id())
                .field("mode", mode)
                .finish(),
        }
    }
}

/// Events emitted by TabContainer
#[derive(Debug, Clone)]
pub enum TabContainerEvent {
    /// Layout has changed (tabs added, removed, reordered, or active index changed)
    LayoutChanged,
    /// A tab was activated
    TabActivated { index: usize, id: String },
    /// A tab was closed
    TabClosed { id: String },
    /// The application navigation sidebar visibility was toggled.
    NavigationSidebarToggled { expanded: bool },
    /// 主页应用菜单的折叠状态被标签栏里的开关切换。
    HomeMenuToggled { expanded: bool },
    /// AI 工作台会话导航栏的折叠状态被标签栏里的开关切换。
    WorkbenchNavToggled { expanded: bool },
    /// A tab was created by duplicating another tab. Emitted after the copy is
    /// inserted so the host can attach content-specific event handling.
    TabDuplicated { id: String },
    /// A tab emitted an attention notification; host can bridge it to OS notifications.
    TabAttention {
        tab_id: String,
        tab_title: SharedString,
        tab_is_active: bool,
        window_is_active: bool,
        attention: TabAttention,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabOpenMode {
    #[default]
    Activate,
    Background,
}

/// Application-owned handle to the primary [`TabContainer`].
#[derive(Clone)]
pub struct GlobalTabContainer {
    pub tab_container: Entity<TabContainer>,
}

impl gpui::Global for GlobalTabContainer {}

impl GlobalTabContainer {
    pub fn primary_pane(&self) -> Entity<TabContainer> {
        self.tab_container.clone()
    }
}

/// Connection status of a tab's underlying session, surfaced as a badge on the
/// tab bar (SecureCRT-style: green check when connected, red no-entry when
/// disconnected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabConnectionStatus {
    /// The session is connected.
    Connected,
    /// The session is still being established.
    Connecting,
    /// The session has been terminated / lost its connection.
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SidebarPanelOverride {
    visible: bool,
    placement: SidebarPlacement,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct SidebarPanelSizeOverride {
    side_width: Option<Pixels>,
    bottom_height: Option<Pixels>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SidebarResizeTarget {
    id: SidebarPanelId,
    placement: SidebarPlacement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedSidebarPanelState {
    visible: bool,
    placement: SidebarPlacement,
}

#[derive(Clone)]
struct ResolvedSidebarContribution {
    contribution: SidebarContribution,
    placement: SidebarPlacement,
    visible: bool,
}

// ============================================================================
// State Serialization Structures
// ============================================================================

/// Serializable state for TabContainer
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TabContainerState {
    /// Version for compatibility checking
    #[serde(default)]
    pub version: Option<usize>,
    /// All tab states
    pub tabs: Vec<TabItemState>,
    /// Persistent user groups and explicitly retained automatic groups.
    #[serde(default)]
    pub groups: Vec<TabGroup>,
    /// Currently active tab index
    pub active_index: usize,
    /// Container UI configuration
    #[serde(default)]
    pub config: TabContainerConfig,
}

impl Default for TabContainerState {
    fn default() -> Self {
        Self {
            version: Some(1),
            tabs: Vec::new(),
            groups: Vec::new(),
            active_index: 0,
            config: TabContainerConfig::default(),
        }
    }
}

/// Serializable state for a single tab
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TabItemState {
    /// Unique tab ID
    pub id: SharedString,
    /// Tab From
    pub from: SharedString,
    /// Tab key
    pub key: SharedString,
    /// Tab-level structured metadata for cross-view navigation.
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    /// Tab-specific data (customized by each content type)
    #[serde(default)]
    pub data: serde_json::Value,
}

impl TabItemState {
    pub fn source(&self) -> TabSource {
        self.metadata
            .get(TAB_SOURCE_METADATA_KEY)
            .map_or_else(TabSource::default, |value| TabSource::parse(value))
    }

    pub fn group_id(&self) -> Option<&str> {
        self.metadata
            .get(TAB_GROUP_METADATA_KEY)
            .map(String::as_str)
            .filter(|id| !id.is_empty())
    }

    pub fn should_restore(&self, groups: &[TabGroup]) -> bool {
        !self.source().is_automated()
            || self.group_id().is_some_and(|group_id| {
                groups.iter().any(|group| {
                    group.id == group_id && group.persistence == TabGroupPersistence::Persistent
                })
            })
    }
}

/// UI configuration for TabContainer
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TabContainerConfig {
    /// Tab size: "xsmall", "small", "medium", "large"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Left padding in pixels
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_padding: Option<f32>,
    /// Top padding in pixels
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_padding: Option<f32>,
}

// ============================================================================
// TabContent Trait - Static Type Interface (like Panel)
// ============================================================================

/// Trait that defines tab content behavior.
/// Implement this on your Entity type (like Panel).
/// Requires: Render + Focusable + EventEmitter<TabContentEvent>
#[allow(unused_variables)]
pub trait TabContent: EventEmitter<TabContentEvent> + Render + Focusable {
    /// Unique key for this content type (used for serialization)
    fn content_key(&self) -> &'static str;

    /// Get the tab title
    fn title(&self, cx: &App) -> SharedString;

    /// Optional detailed text shown on tab hover (for example a local terminal's
    /// full shell title or current working directory when the tab title is kept concise).
    fn title_tooltip(&self, cx: &App) -> Option<SharedString> {
        None
    }

    /// Get optional icon for the tab
    fn icon(&self, cx: &App) -> Option<Icon> {
        None
    }

    /// Check if tab can be closed
    fn closeable(&self, cx: &App) -> bool {
        true
    }

    /// Whether this tab can be renamed from the tab bar.
    fn can_rename(&self, cx: &App) -> bool {
        true
    }

    /// Called when the tab bar applies a custom title.
    fn rename(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        true
    }

    /// Called when the tab bar applies a final displayed title (rename or
    /// duplicate suffix), so the content can keep derived labels in sync.
    fn apply_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {}

    /// Whether this tab can be duplicated from the tab bar menu.
    fn can_duplicate(&self, cx: &App) -> bool {
        false
    }

    /// Text offered by the tab bar context menu's copy action (for example a
    /// table-qualified name for table data tabs). `None` hides the item.
    fn copy_label(&self, cx: &App) -> Option<String> {
        None
    }

    /// Whether the tab can open the same connection in the SFTP dual-pane view.
    fn can_open_sftp(&self, cx: &App) -> bool {
        false
    }

    /// Open the tab's connection in the SFTP dual-pane view.
    fn open_sftp(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        false
    }

    /// Whether this tab can disconnect its live connection without closing.
    fn can_disconnect(&self, cx: &App) -> bool {
        false
    }

    /// Disconnect the tab's live connection while keeping the tab open.
    fn disconnect(&mut self, cx: &mut Context<Self>) -> bool {
        false
    }

    /// Build a new content view for a duplicated tab.
    fn duplicate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<dyn TabContentView>> {
        None
    }

    /// 内容激活前切换主资源宿主，业务实现只改原实体状态。
    fn set_external_primary_sidebar(&mut self, external: bool, cx: &mut Context<Self>) {}

    /// Called when tab becomes active
    fn on_activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {}

    /// Called when tab becomes inactive
    fn on_deactivate(&mut self, window: &mut Window, cx: &mut Context<Self>) {}

    /// Temporarily obscure a native presentation without changing tab lifecycle.
    fn set_presentation_obscured(&mut self, obscured: bool, cx: &mut Context<Self>) {}

    /// Try to close this tab. Returns a Task that resolves to true if close succeeded.
    fn try_close(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        Task::ready(true)
    }

    /// Get tab's preferred width size
    fn width_size(&self, cx: &App) -> Option<Size> {
        None
    }

    /// Dump tab state to serializable data
    fn dump(&self, cx: &App) -> serde_json::Value {
        serde_json::Value::Null
    }

    /// Sidebar panels contributed by this tab when it is the active tab.
    fn sidebar_contributions(&self, cx: &App) -> Vec<SidebarContribution> {
        Vec::new()
    }

    /// Whether this tab's session can be locked from the tab bar menu.
    fn lockable(&self, cx: &App) -> bool {
        false
    }

    /// Whether this tab's session is currently locked.
    fn is_locked(&self, cx: &App) -> bool {
        false
    }

    /// Whether this tab's underlying connection/session is disconnected.
    fn is_disconnected(&self, cx: &App) -> bool {
        false
    }

    /// Connection status shown as a badge on the tab bar. `None` (the default)
    /// means this content has no connection status.
    fn connection_status(&self, cx: &App) -> Option<TabConnectionStatus> {
        None
    }

    /// Lock this tab's session. `password_hash` is the pre-computed hash of the
    /// lock password. Returns whether the session was actually locked.
    fn lock_session(
        &mut self,
        password_hash: &str,
        hide_output: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        false
    }

    /// Unlock this tab's session when `password_hash` matches. Returns whether
    /// the session was actually unlocked.
    fn unlock_session(&mut self, password_hash: &str, cx: &mut Context<Self>) -> bool {
        false
    }

    /// 是否优先把同 Tab 栏内的直接拖放解释为分屏合并，而不是重排。
    fn merge_on_tab_drop(&self, cx: &App) -> bool {
        false
    }

    /// 尝试把拖到本标签页上的另一个标签合并为当前窗口内的分屏。
    /// 返回 `Ok(())` 表示已合并（调用方不再归还源标签）；返回 `Err(tab)` 表示不支持合并，交由调用方继续常规排序。
    fn try_merge_tab_as_split(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), TabItem> {
        Err(tab)
    }

    /// 退出前为重启恢复捕获一份轻量内容快照（例如终端最近的纯文本输出）。
    /// 返回 `None` 表示该标签不需要或当前不适合保存内容快照。
    fn capture_session_snapshot(&self, cx: &App) -> Option<String> {
        None
    }
}

// ============================================================================
// TabContentView Trait - Dynamic Type Interface (like PanelView)
// ============================================================================

/// Dynamic trait object interface for TabContent.
/// This allows storing different TabContent types in a single collection.
#[allow(unused_variables)]
pub trait TabContentView: 'static + Send + Sync {
    fn content_key(&self, cx: &App) -> &'static str;
    fn content_id(&self, cx: &App) -> EntityId;
    fn title(&self, cx: &App) -> SharedString;
    fn title_tooltip(&self, cx: &App) -> Option<SharedString> {
        None
    }
    fn icon(&self, cx: &App) -> Option<Icon>;
    fn closeable(&self, cx: &App) -> bool;
    fn can_rename(&self, cx: &App) -> bool;
    fn rename(&self, title: &str, window: &mut Window, cx: &mut App) -> bool;
    fn apply_title(&self, title: &str, window: &mut Window, cx: &mut App);
    fn can_duplicate(&self, cx: &App) -> bool;
    fn duplicate(&self, window: &mut Window, cx: &mut App) -> Option<Arc<dyn TabContentView>>;
    fn copy_label(&self, cx: &App) -> Option<String>;
    fn can_open_sftp(&self, cx: &App) -> bool;
    fn open_sftp(&self, window: &mut Window, cx: &mut App) -> bool;
    fn can_disconnect(&self, cx: &App) -> bool;
    fn disconnect(&self, cx: &mut App) -> bool;
    fn on_activate(&self, window: &mut Window, cx: &mut App);
    fn on_deactivate(&self, window: &mut Window, cx: &mut App);
    fn set_presentation_obscured(&self, obscured: bool, cx: &mut App);
    fn try_close(&self, tab_id: &str, window: &mut Window, cx: &mut App) -> Task<bool>;
    fn width_size(&self, cx: &App) -> Option<Size>;
    fn focus_handle(&self, cx: &App) -> FocusHandle;
    fn view(&self) -> AnyView;
    fn dump(&self, cx: &App) -> serde_json::Value;
    fn sidebar_contributions(&self, cx: &App) -> Vec<SidebarContribution>;
    /// 在内容构造前切换主资源宿主，避免内部树与外壳树共存一帧。
    fn set_external_primary_sidebar(&self, external: bool, cx: &mut App) {}
    fn subscribe_events(&self, window: &mut Window, cx: &mut Context<TabContainer>)
    -> Subscription;

    fn lockable(&self, cx: &App) -> bool {
        false
    }

    fn is_locked(&self, cx: &App) -> bool {
        false
    }

    fn is_disconnected(&self, cx: &App) -> bool {
        false
    }

    fn connection_status(&self, cx: &App) -> Option<TabConnectionStatus> {
        None
    }

    fn lock_session(
        &self,
        password_hash: &str,
        hide_output: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        false
    }

    fn unlock_session(&self, password_hash: &str, cx: &mut App) -> bool {
        false
    }

    fn merge_on_tab_drop(&self, cx: &App) -> bool {
        false
    }

    fn try_merge_tab_as_split(
        &self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(), TabItem> {
        Err(tab)
    }

    fn capture_session_snapshot(&self, cx: &App) -> Option<String> {
        None
    }
}

/// Blanket implementation: Entity<T: TabContent> automatically implements TabContentView
impl<T: TabContent> TabContentView for Entity<T> {
    fn content_key(&self, cx: &App) -> &'static str {
        self.read(cx).content_key()
    }

    fn content_id(&self, _cx: &App) -> EntityId {
        self.entity_id()
    }

    fn title(&self, cx: &App) -> SharedString {
        self.read(cx).title(cx)
    }

    fn title_tooltip(&self, cx: &App) -> Option<SharedString> {
        self.read(cx).title_tooltip(cx)
    }

    fn icon(&self, cx: &App) -> Option<Icon> {
        self.read(cx).icon(cx)
    }

    fn closeable(&self, cx: &App) -> bool {
        self.read(cx).closeable(cx)
    }

    fn can_rename(&self, cx: &App) -> bool {
        self.read(cx).can_rename(cx)
    }

    fn rename(&self, title: &str, window: &mut Window, cx: &mut App) -> bool {
        self.update(cx, |this, cx| this.rename(title, window, cx))
    }

    fn apply_title(&self, title: &str, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.apply_title(title, window, cx));
    }

    fn can_duplicate(&self, cx: &App) -> bool {
        self.read(cx).can_duplicate(cx)
    }

    fn copy_label(&self, cx: &App) -> Option<String> {
        self.read(cx).copy_label(cx)
    }

    fn can_open_sftp(&self, cx: &App) -> bool {
        self.read(cx).can_open_sftp(cx)
    }

    fn open_sftp(&self, window: &mut Window, cx: &mut App) -> bool {
        self.update(cx, |this, cx| this.open_sftp(window, cx))
    }

    fn can_disconnect(&self, cx: &App) -> bool {
        self.read(cx).can_disconnect(cx)
    }

    fn disconnect(&self, cx: &mut App) -> bool {
        self.update(cx, |this, cx| this.disconnect(cx))
    }

    fn duplicate(&self, window: &mut Window, cx: &mut App) -> Option<Arc<dyn TabContentView>> {
        self.update(cx, |this, cx| this.duplicate(window, cx))
    }

    fn on_activate(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.on_activate(window, cx))
    }

    fn on_deactivate(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.on_deactivate(window, cx))
    }

    fn set_presentation_obscured(&self, obscured: bool, cx: &mut App) {
        self.update(cx, |this, cx| this.set_presentation_obscured(obscured, cx))
    }

    fn try_close(&self, tab_id: &str, window: &mut Window, cx: &mut App) -> Task<bool> {
        let tab_id = tab_id.to_string();
        self.update(cx, |this, cx| this.try_close(&tab_id, window, cx))
    }

    fn width_size(&self, cx: &App) -> Option<Size> {
        self.read(cx).width_size(cx)
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn dump(&self, cx: &App) -> serde_json::Value {
        self.read(cx).dump(cx)
    }

    fn sidebar_contributions(&self, cx: &App) -> Vec<SidebarContribution> {
        self.read(cx).sidebar_contributions(cx)
    }

    fn set_external_primary_sidebar(&self, external: bool, cx: &mut App) {
        self.update(cx, |this, cx| {
            this.set_external_primary_sidebar(external, cx)
        });
    }

    fn lockable(&self, cx: &App) -> bool {
        self.read(cx).lockable(cx)
    }

    fn is_locked(&self, cx: &App) -> bool {
        self.read(cx).is_locked(cx)
    }

    fn is_disconnected(&self, cx: &App) -> bool {
        self.read(cx).is_disconnected(cx)
    }

    fn connection_status(&self, cx: &App) -> Option<TabConnectionStatus> {
        self.read(cx).connection_status(cx)
    }

    fn lock_session(
        &self,
        password_hash: &str,
        hide_output: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let password_hash = password_hash.to_string();
        self.update(cx, |this, cx| {
            this.lock_session(&password_hash, hide_output, window, cx)
        })
    }

    fn unlock_session(&self, password_hash: &str, cx: &mut App) -> bool {
        let password_hash = password_hash.to_string();
        self.update(cx, |this, cx| this.unlock_session(&password_hash, cx))
    }

    fn merge_on_tab_drop(&self, cx: &App) -> bool {
        self.read(cx).merge_on_tab_drop(cx)
    }

    fn try_merge_tab_as_split(
        &self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(), TabItem> {
        self.update(cx, |this, cx| this.try_merge_tab_as_split(tab, window, cx))
    }

    fn capture_session_snapshot(&self, cx: &App) -> Option<String> {
        self.read(cx).capture_session_snapshot(cx)
    }

    fn subscribe_events(
        &self,
        window: &mut Window,
        cx: &mut Context<TabContainer>,
    ) -> Subscription {
        cx.subscribe_in(
            self,
            window,
            |container, content, event: &TabContentEvent, window, cx| {
                container.handle_tab_content_event(content.entity_id(), event, window, cx);
            },
        )
    }
}

impl From<&dyn TabContentView> for AnyView {
    fn from(handle: &dyn TabContentView) -> Self {
        handle.view()
    }
}

impl PartialEq for dyn TabContentView {
    fn eq(&self, other: &Self) -> bool {
        self.view() == other.view()
    }
}

// ============================================================================
// TabItem - Represents a single tab with its content
// ============================================================================

#[derive(Clone)]
pub struct TabItem {
    id: SharedString,
    from: SharedString,
    metadata: HashMap<String, String>,
    content: Arc<dyn TabContentView>,
}

impl TabItem {
    pub fn new<T: TabContent>(
        id: impl Into<String>,
        from: impl Into<String>,
        content: Entity<T>,
    ) -> Self {
        Self {
            id: SharedString::from(id.into()),
            from: SharedString::from(from.into()),
            metadata: HashMap::new(),
            content: Arc::new(content),
        }
    }

    /// 用已擦除的 `TabContentView` 构造 tab，供领域注册表按 `TabIntent` 返回。
    pub fn from_dyn(
        id: impl Into<String>,
        from: impl Into<String>,
        content: Arc<dyn TabContentView>,
    ) -> Self {
        Self {
            id: SharedString::from(id.into()),
            from: SharedString::from(from.into()),
            metadata: HashMap::new(),
            content,
        }
    }

    pub fn with_metadata(mut self, metadata: HashMap<String, String>) -> Self {
        self.metadata = metadata;
        self
    }

    pub fn with_source(mut self, source: TabSource) -> Self {
        self.metadata
            .insert(TAB_SOURCE_METADATA_KEY.to_string(), source.metadata_value());
        if let Some(group_id) = source.default_group_id() {
            self.metadata
                .entry(TAB_GROUP_METADATA_KEY.to_string())
                .or_insert(group_id);
        }
        self
    }

    pub fn source(&self) -> TabSource {
        self.metadata
            .get(TAB_SOURCE_METADATA_KEY)
            .map_or_else(TabSource::default, |value| TabSource::parse(value))
    }

    pub fn with_source_title(mut self, title: impl Into<String>) -> Self {
        let title = title.into();
        if title.trim().is_empty() {
            self.metadata.remove(TAB_SOURCE_TITLE_METADATA_KEY);
        } else {
            self.metadata
                .insert(TAB_SOURCE_TITLE_METADATA_KEY.to_string(), title);
        }
        self
    }

    pub fn source_title(&self) -> Option<&str> {
        self.metadata
            .get(TAB_SOURCE_TITLE_METADATA_KEY)
            .map(String::as_str)
            .filter(|title| !title.trim().is_empty())
    }

    pub fn with_group_id(mut self, group_id: Option<String>) -> Self {
        self.set_group_id(group_id);
        self
    }

    pub fn group_id(&self) -> Option<&str> {
        self.metadata
            .get(TAB_GROUP_METADATA_KEY)
            .map(String::as_str)
            .filter(|id| !id.is_empty())
    }

    fn should_persist(&self, groups: &[TabGroup]) -> bool {
        !self.source().is_automated()
            || self.group_id().is_some_and(|group_id| {
                groups.iter().any(|group| {
                    group.id == group_id && group.persistence == TabGroupPersistence::Persistent
                })
            })
    }

    fn set_group_id(&mut self, group_id: Option<String>) {
        let group_id = group_id.and_then(|id| {
            let id = id.trim().to_string();
            (!id.is_empty()).then_some(id)
        });
        if let Some(group_id) = group_id {
            self.metadata
                .insert(TAB_GROUP_METADATA_KEY.to_string(), group_id);
        } else {
            self.metadata.remove(TAB_GROUP_METADATA_KEY);
        }
    }

    pub fn id(&self) -> SharedString {
        self.id.clone()
    }

    pub fn from(&self) -> SharedString {
        self.from.clone()
    }

    fn set_from(&mut self, from: SharedString) -> bool {
        if self.from == from {
            return false;
        }
        self.from = from;
        true
    }

    pub fn content(&self) -> &Arc<dyn TabContentView> {
        &self.content
    }

    pub fn metadata(&self) -> &HashMap<String, String> {
        &self.metadata
    }

    pub fn title(&self, cx: &App) -> SharedString {
        resolve_tab_title(
            self.metadata
                .get(TAB_TITLE_METADATA_KEY)
                .map(String::as_str),
            self.content().title(cx),
        )
    }

    pub fn title_tooltip(&self, cx: &App) -> SharedString {
        let display_title = self.title(cx);
        let Some(detail) = self.content().title_tooltip(cx) else {
            return display_title;
        };
        let detail = detail.trim();
        if detail.is_empty() || detail == display_title.trim() {
            return display_title;
        }
        if display_title.trim().is_empty() {
            return SharedString::from(detail.to_string());
        }
        SharedString::from(format!("{display_title}\n{detail}"))
    }

    fn set_title_override(&mut self, title: &str) -> bool {
        match normalize_title(title) {
            Some(title) => {
                if self
                    .metadata
                    .get(TAB_TITLE_METADATA_KEY)
                    .is_some_and(|current| current == &title)
                {
                    return false;
                }
                self.metadata
                    .insert(TAB_TITLE_METADATA_KEY.to_string(), title);
                true
            }
            None => self.metadata.remove(TAB_TITLE_METADATA_KEY).is_some(),
        }
    }
}

// ============================================================================
// TabContentBuilder - Factory trait for rebuilding tabs
// ============================================================================

/// Trait for building TabContent from serialized state
pub trait TabContentBuilder: Send + Sync {
    fn build(
        &self,
        state: &TabItemState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn TabContentView>>;
}

/// Function-based builder wrapper
pub struct FnTabContentBuilder<F>(pub F);

impl<F> TabContentBuilder for FnTabContentBuilder<F>
where
    F: Fn(&TabItemState, &mut Window, &mut App) -> Option<Arc<dyn TabContentView>> + Send + Sync,
{
    fn build(
        &self,
        state: &TabItemState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn TabContentView>> {
        self.0(state, window, cx)
    }
}

// ============================================================================
// TabContentRegistry - Registry for rebuilding tabs from state
// ============================================================================

/// Registry for TabContent builders, used to restore tabs from saved state
#[derive(Clone)]
pub struct TabContentRegistry {
    builders: HashMap<SharedString, Arc<dyn TabContentBuilder>>,
}

impl Default for TabContentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TabContentRegistry {
    pub fn new() -> Self {
        Self {
            builders: HashMap::new(),
        }
    }

    /// Register a builder for a content type
    pub fn register<B: TabContentBuilder + 'static>(
        &mut self,
        content_type: SharedString,
        builder: B,
    ) {
        self.builders.insert(content_type, Arc::new(builder));
    }

    /// Register a builder using a closure
    pub fn register_fn<F>(&mut self, key: SharedString, builder: F)
    where
        F: Fn(&TabItemState, &mut Window, &mut App) -> Option<Arc<dyn TabContentView>>
            + Send
            + Sync
            + 'static,
    {
        self.builders
            .insert(key, Arc::new(FnTabContentBuilder(builder)));
    }

    /// Build a TabContentView from state
    pub fn build(
        &self,
        state: &TabItemState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn TabContentView>> {
        self.builders.get(&state.key)?.build(state, window, cx)
    }

    /// Check if a builder exists for a content type
    pub fn has_builder(&self, key: &str) -> bool {
        self.builders.contains_key(key)
    }
}

/// Global wrapper for TabContentRegistry
impl gpui::Global for TabContentRegistry {}

// ============================================================================
// TabBarDragState - Window drag state management
// ============================================================================

/// 窗口拖动状态，用于标题栏空白区域拖动窗口。
struct TabBarDragState {
    should_move: bool,
}

impl Render for TabBarDragState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn with_tab_bar_window_drag(
    region: Stateful<Div>,
    drag_state: &Entity<TabBarDragState>,
    window: &mut Window,
) -> Stateful<Div> {
    region
        .on_mouse_down_out(window.listener_for(drag_state, |state, _, _, _| {
            state.should_move = false;
        }))
        .on_mouse_down(
            MouseButton::Left,
            window.listener_for(drag_state, |state, _, _, _| {
                state.should_move = true;
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            window.listener_for(drag_state, |state, _, _, _| {
                state.should_move = false;
            }),
        )
        .on_mouse_move(window.listener_for(drag_state, |state, _, window, _| {
            if state.should_move {
                state.should_move = false;
                window.start_window_move();
            }
        }))
}

// ============================================================================
// DragTab - Visual representation during drag
// ============================================================================

/// Represents a tab being dragged, used for visual feedback
pub trait ExternalTabDragSource {
    fn take_tab(&self, window: &mut Window, cx: &mut App) -> Option<TabItem>;

    /// 内容类型用于目标在 detach 前拒绝不支持的 external pane，避免先搬出再回滚。
    fn content_key(&self) -> Option<&'static str> {
        None
    }

    fn source_entity_id(&self) -> Option<EntityId> {
        None
    }
}

#[derive(Clone)]
pub struct DragTab {
    pub tab_index: usize,
    pub title: SharedString,
    /// 拖拽来源 pane（split 场景下用于跨 pane 移动 tab）
    pub source_pane: Option<Entity<TabContainer>>,
    external_source: Option<Arc<dyn ExternalTabDragSource>>,
}

impl DragTab {
    pub fn new(tab_index: usize, title: SharedString) -> Self {
        Self {
            tab_index,
            title,
            source_pane: None,
            external_source: None,
        }
    }

    pub fn with_source_pane(mut self, pane: Entity<TabContainer>) -> Self {
        self.source_pane = Some(pane);
        self
    }

    pub fn from_external(title: SharedString, source: Arc<dyn ExternalTabDragSource>) -> Self {
        Self {
            tab_index: usize::MAX,
            title,
            source_pane: None,
            external_source: Some(source),
        }
    }

    pub fn is_external(&self) -> bool {
        self.external_source.is_some()
    }

    pub fn external_content_key(&self) -> Option<&'static str> {
        self.external_source.as_ref()?.content_key()
    }

    pub fn external_source_entity_id(&self) -> Option<EntityId> {
        self.external_source.as_ref()?.source_entity_id()
    }

    pub fn take_external_tab(&self, window: &mut Window, cx: &mut App) -> Option<TabItem> {
        self.external_source.as_ref()?.take_tab(window, cx)
    }
}

impl Render for DragTab {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("drag-tab")
            .cursor_grabbing()
            .py_1()
            .px_3()
            .min_w(px(80.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .border_1()
            .border_color(cx.theme().border)
            .rounded(px(6.0))
            .text_color(cx.theme().tab_foreground)
            .bg(cx.theme().tab_active)
            .opacity(0.85)
            .shadow_md()
            .text_sm()
            .child(self.title.clone())
    }
}

// ============================================================================
// TabContainer - Main container component
// ============================================================================

pub struct TabContainer {
    focus_handle: FocusHandle,
    tabs: Vec<TabItem>,
    groups: Vec<TabGroup>,
    source_filter: Option<String>,
    active_index: usize,
    size: Size,
    show_menu: bool,
    tab_bar_bg_color: Option<gpui::Hsla>,
    tab_bar_border_color: Option<gpui::Hsla>,
    active_tab_bg_color: Option<gpui::Hsla>,
    inactive_tab_hover_color: Option<gpui::Hsla>,
    inactive_tab_bg_color: Option<gpui::Hsla>,
    inactive_tab_border_color: Option<gpui::Hsla>,
    tab_text_color: Option<gpui::Hsla>,
    tab_close_button_color: Option<gpui::Hsla>,
    left_padding: Option<gpui::Pixels>,
    top_padding: Option<gpui::Pixels>,
    navigation_sidebar_expanded: Option<bool>,
    /// 主页应用菜单是否展开；`Some` 时复用资源栏开关位渲染菜单开关。
    home_menu_expanded: Option<bool>,
    /// AI 工作台会话导航栏是否展开；`Some` 时同一个开关位转去驱动工作台。
    workbench_nav: Option<bool>,
    resource_sidebar_toggle_visible: Option<bool>,
    reserve_navigation_sidebar_toggle: bool,
    home_active: Option<bool>,
    on_home: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    on_add_tab: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    tab_quick_open: Option<crate::tab_switcher::QuickOpenResolver>,
    /// 全局设置按钮回调，由上层注入；为 None 时不渲染右上角设置入口。
    on_settings: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    /// 右上角 GitHub 开源仓库入口回调，由上层注入；为 None 时不渲染该入口。
    on_github: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    tab_bar_scroll_handle: ScrollHandle,
    closing_tabs: HashSet<SharedString>,
    activity_tabs: HashSet<String>,
    command_tabs: HashMap<String, TerminalStatus>,
    attention_tabs: HashMap<String, TabAttention>,
    tab_content_subscriptions: Vec<Subscription>,
    renaming_tab_id: Option<SharedString>,
    renaming_group_id: Option<String>,
    rename_input: Option<Entity<InputState>>,
    rename_input_subscription: Option<Subscription>,
    show_tab_bar_when_empty: bool,
    show_tab_content: bool,
    presentation_obscured: bool,
    presentation_obscured_by_main_content: bool,
    presentation_obscured_by_legacy_caller: bool,
    show_window_controls: bool,
    /// 是否在标签栏最右侧显示后台任务入口。只有顶部主标签栏展示，
    /// 内嵌的页签容器（如数据库页签）通过 `with_background_task_panel(false)` 关闭。
    show_background_task_panel: bool,
    /// macOS 下是否为 traffic-light 控件预留左侧缩进。只有占据窗口
    /// 左上角的主标签栏需要；内嵌页签容器（如数据库页签）不在窗口
    /// 顶部，开启会导致标签栏整体右移漂移。
    macos_titlebar_inset: bool,
    #[cfg(test)]
    force_windows_titlebar_for_test: bool,
    /// 窗口置顶切换回调，由上层注入；为 None 时不渲染置顶按钮
    on_toggle_always_on_top: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    /// 当前窗口置顶状态读取器，由上层注入
    is_always_on_top: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// 窗口关闭回调，由上层注入；为 None 时使用默认关闭窗口行为
    on_close_window: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
    /// Pinned tabs that stay fixed before the scrollable tab list.
    pinned_tabs: Vec<TabItem>,
    /// Active pinned tab index. When `None`, a regular tab is active.
    active_pinned_index: Option<usize>,
    sidebar_overrides: HashMap<SidebarPanelId, SidebarPanelOverride>,
    sidebar_size_overrides: HashMap<SidebarPanelId, SidebarPanelSizeOverride>,
    sidebar_resizing: Option<SidebarResizeTarget>,
    sidebar_bounds: Bounds<Pixels>,
    /// 全局后台任务面板入口，渲染在标签栏最右侧（dropdown 之后、窗口控件之前）。
    background_task_panel: Entity<BackgroundTaskPanel>,
    external_primary_sidebar: bool,
}

impl EventEmitter<TabContainerEvent> for TabContainer {}

impl TabContainer {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _ = window;
        Self {
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            groups: Vec::new(),
            source_filter: None,
            active_index: 0,
            size: Size::Large,
            show_menu: false,
            tab_bar_bg_color: None,
            tab_bar_border_color: None,
            active_tab_bg_color: None,
            inactive_tab_hover_color: None,
            inactive_tab_bg_color: None,
            inactive_tab_border_color: None,
            tab_text_color: None,
            tab_close_button_color: None,
            left_padding: None,
            top_padding: None,
            navigation_sidebar_expanded: None,
            home_menu_expanded: None,
            workbench_nav: None,
            resource_sidebar_toggle_visible: None,
            reserve_navigation_sidebar_toggle: false,
            home_active: None,
            on_home: None,
            on_add_tab: None,
            tab_quick_open: None,
            on_settings: None,
            on_github: None,
            tab_bar_scroll_handle: ScrollHandle::new(),
            closing_tabs: HashSet::new(),
            activity_tabs: HashSet::new(),
            command_tabs: HashMap::new(),
            attention_tabs: HashMap::new(),
            tab_content_subscriptions: Vec::new(),
            renaming_tab_id: None,
            renaming_group_id: None,
            rename_input: None,
            rename_input_subscription: None,
            show_tab_bar_when_empty: false,
            show_tab_content: true,
            presentation_obscured: false,
            presentation_obscured_by_main_content: false,
            presentation_obscured_by_legacy_caller: false,
            show_window_controls: false,
            show_background_task_panel: true,
            macos_titlebar_inset: false,
            #[cfg(test)]
            force_windows_titlebar_for_test: false,
            on_toggle_always_on_top: None,
            is_always_on_top: None,
            on_close_window: None,
            pinned_tabs: Vec::new(),
            active_pinned_index: None,
            sidebar_overrides: HashMap::new(),
            sidebar_size_overrides: HashMap::new(),
            sidebar_resizing: None,
            sidebar_bounds: Bounds::default(),
            background_task_panel: cx.new(|cx| BackgroundTaskPanel::new(cx)),
            external_primary_sidebar: false,
        }
    }

    pub fn with_inactive_tab_bg_color(mut self, color: impl Into<Option<gpui::Hsla>>) -> Self {
        self.inactive_tab_bg_color = color.into();
        self
    }

    pub fn with_tab_bar_colors(
        mut self,
        bg_color: impl Into<Option<gpui::Hsla>>,
        border_color: impl Into<Option<gpui::Hsla>>,
    ) -> Self {
        self.tab_bar_bg_color = bg_color.into();
        self.tab_bar_border_color = border_color.into();
        self
    }

    pub fn with_tab_item_colors(
        mut self,
        active_color: impl Into<Option<gpui::Hsla>>,
        hover_color: impl Into<Option<gpui::Hsla>>,
    ) -> Self {
        self.active_tab_bg_color = active_color.into();
        self.inactive_tab_hover_color = hover_color.into();
        self
    }

    pub fn with_tab_content_colors(
        mut self,
        text_color: impl Into<Option<gpui::Hsla>>,
        close_button_color: impl Into<Option<gpui::Hsla>>,
    ) -> Self {
        self.tab_text_color = text_color.into();
        self.tab_close_button_color = close_button_color.into();
        self
    }

    pub fn with_left_padding(mut self, padding: gpui::Pixels) -> Self {
        self.left_padding = Some(padding);
        self
    }

    /// 开启 macOS traffic-light 左侧缩进预留，仅主窗口根标签栏使用。
    pub fn with_macos_titlebar_inset(mut self, inset: bool) -> Self {
        self.macos_titlebar_inset = inset;
        self
    }

    /// 主窗口左侧已有应用导航时，由该导航独立避让系统按钮。
    pub fn set_macos_titlebar_inset(&mut self, inset: bool, cx: &mut Context<Self>) {
        if self.macos_titlebar_inset != inset {
            self.macos_titlebar_inset = inset;
            cx.notify();
        }
    }

    pub fn with_top_padding(mut self, padding: gpui::Pixels) -> Self {
        self.top_padding = Some(padding);
        self
    }

    pub fn with_navigation_sidebar_toggle(mut self, expanded: bool) -> Self {
        self.navigation_sidebar_expanded = Some(expanded);
        self.reserve_navigation_sidebar_toggle = true;
        self
    }

    /// Renders a Home button at the leading edge of the tab bar, next to the
    /// navigation sidebar toggle. Used by app styles that keep Home outside
    /// the tab strip (e.g. the modern persistent connection sidebar) where
    /// Home is a main-content view rather than a pinned tab.
    pub fn with_home_button(
        mut self,
        active: bool,
        on_home: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    ) -> Self {
        self.home_active = Some(active);
        self.on_home = Some(on_home);
        self
    }

    /// Adds or removes the tab-bar Home button after construction, e.g. when
    /// the user switches home page styles.
    pub fn set_home_button(
        &mut self,
        config: Option<(bool, Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>)>,
        cx: &mut Context<Self>,
    ) {
        let (active, on_home) = match config {
            Some((active, on_home)) => (Some(active), Some(on_home)),
            None => (None, None),
        };
        self.home_active = active;
        self.on_home = on_home;
        cx.notify();
    }

    pub fn set_home_button_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.on_home.is_some() && self.home_active != Some(active) {
            self.home_active = Some(active);
            cx.notify();
        }
    }

    pub fn with_add_tab_button(
        mut self,
        on_add_tab: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    ) -> Self {
        self.on_add_tab = Some(on_add_tab);
        self
    }

    pub fn with_tab_bar_when_empty(mut self, show: bool) -> Self {
        self.show_tab_bar_when_empty = show;
        self
    }

    pub fn with_tab_quick_open(mut self, resolver: crate::tab_switcher::QuickOpenResolver) -> Self {
        self.tab_quick_open = Some(resolver);
        self
    }

    pub(crate) fn tab_quick_open(
        &self,
        query: &str,
    ) -> Option<(SharedString, crate::tab_switcher::QuickOpenAction)> {
        self.tab_quick_open.as_ref()?(query)
    }

    /// 控制是否在标签栏最右侧显示后台任务管理入口。
    /// 仅顶部的标签容器应开启；内嵌的页签容器（如数据库页签）应传入 `false`。
    pub fn with_background_task_panel(mut self, show: bool) -> Self {
        self.show_background_task_panel = show;
        self
    }

    /// 在标签栏右上角（后台任务入口之后）渲染全局设置入口。
    /// 点击回调由上层注入；未注入时不渲染该按钮。
    pub fn with_settings_button(
        mut self,
        on_settings: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    ) -> Self {
        self.on_settings = Some(on_settings);
        self
    }

    /// 在标签栏最右侧（设置入口之后、窗口控件之前）渲染 GitHub 开源仓库入口。
    /// 点击回调由上层注入；未注入时不渲染该按钮。
    pub fn with_github_button(
        mut self,
        on_github: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    ) -> Self {
        self.on_github = Some(on_github);
        self
    }

    pub fn set_tab_content_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.show_tab_content != visible {
            self.show_tab_content = visible;
            cx.notify();
        }
    }

    pub fn set_navigation_sidebar_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        let visible = self.resource_sidebar_toggle_visible.unwrap_or(true);
        let expanded = Some(expanded && visible);
        if self.navigation_sidebar_expanded != expanded {
            self.navigation_sidebar_expanded = expanded;
            cx.notify();
        }
    }

    /// 资源栏的展开状态全局保留，但当前标签没有可挂载资源时不显示无效按钮。
    pub fn set_resource_sidebar_toggle_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.resource_sidebar_toggle_visible != Some(visible) {
            self.resource_sidebar_toggle_visible = Some(visible);
            cx.notify();
        }
    }

    pub fn set_navigation_sidebar_toggle(
        &mut self,
        expanded: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.navigation_sidebar_expanded != expanded {
            self.navigation_sidebar_expanded = expanded;
            cx.notify();
        }
    }

    /// 主页布局下应用菜单的展开状态：`Some` 时在资源栏开关位上显示菜单开关。
    /// 折叠后仍要能再次展开，所以 `Some(false)` 与 `None`（不显示）必须区分。
    pub fn set_home_menu_toggle(&mut self, expanded: Option<bool>, cx: &mut Context<Self>) {
        if self.home_menu_expanded != expanded {
            self.home_menu_expanded = expanded;
            cx.notify();
        }
    }

    /// AI 工作台标签下，标签栏开关用来收起/展开工作台自己的会话导航栏。
    pub fn set_workbench_nav_toggle(&mut self, expanded: Option<bool>, cx: &mut Context<Self>) {
        if self.workbench_nav != expanded {
            self.workbench_nav = expanded;
            cx.notify();
        }
    }

    pub fn set_left_padding(&mut self, padding: Pixels, cx: &mut Context<Self>) {
        if self.left_padding != Some(padding) {
            self.left_padding = Some(padding);
            cx.notify();
        }
    }

    pub fn with_window_controls(mut self, show: bool) -> Self {
        self.show_window_controls = show;
        self
    }

    #[cfg(test)]
    fn with_windows_titlebar_for_test(mut self) -> Self {
        self.force_windows_titlebar_for_test = true;
        self
    }

    fn titlebar_platform(&self) -> TitlebarPlatform {
        let force_windows = {
            #[cfg(test)]
            {
                self.force_windows_titlebar_for_test
            }
            #[cfg(not(test))]
            {
                false
            }
        };

        TitlebarPlatform {
            is_linux: cfg!(target_os = "linux") && !force_windows,
            is_macos: cfg!(target_os = "macos") && !force_windows,
            is_windows: cfg!(target_os = "windows") || force_windows,
        }
    }

    pub fn with_window_close_action(
        mut self,
        on_close_window: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
    ) -> Self {
        self.on_close_window = Some(on_close_window);
        self
    }

    /// 注入窗口置顶切换逻辑：`on_toggle` 在用户点击置顶按钮时调用，
    /// `is_active` 在每次渲染时被调用以决定按钮的视觉状态。
    pub fn with_always_on_top_control(
        mut self,
        on_toggle: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
        is_active: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        self.on_toggle_always_on_top = Some(on_toggle);
        self.is_always_on_top = Some(is_active);
        self
    }

    /// Set a pinned tab that stays fixed before the scrollable tab list.
    /// The pinned tab is always visible and cannot be scrolled away.
    ///
    /// This compatibility API replaces any existing pinned tabs with one tab.
    pub fn set_pinned_tab(&mut self, tab: TabItem, cx: &mut Context<Self>) {
        self.pinned_tabs.clear();
        self.pinned_tabs.push(tab);
        self.active_pinned_index = self.tabs.is_empty().then_some(0);
        if self.active_pinned_index.is_some() {
            self.sync_active_presentation_obscured(cx);
        }
        cx.notify();
    }

    /// Add a pinned tab that stays fixed before the scrollable tab list.
    pub fn add_pinned_tab(&mut self, tab: TabItem, cx: &mut Context<Self>) {
        self.pinned_tabs.push(tab);
        let mut activated = false;
        if self.tabs.is_empty() && self.active_pinned_index.is_none() {
            self.active_pinned_index = Some(0);
            activated = true;
        }
        if activated {
            self.sync_active_presentation_obscured(cx);
        }
        cx.notify();
    }

    /// Insert a pinned tab at a stable position.
    pub fn insert_pinned_tab_at(&mut self, index: usize, tab: TabItem, cx: &mut Context<Self>) {
        let index = index.min(self.pinned_tabs.len());
        self.pinned_tabs.insert(index, tab);
        let mut activated = false;
        if let Some(active_index) = self.active_pinned_index {
            if active_index >= index {
                self.active_pinned_index = Some(active_index + 1);
            }
        } else if self.tabs.is_empty() {
            self.active_pinned_index = Some(index);
            activated = true;
        }
        if activated {
            self.sync_active_presentation_obscured(cx);
        }
        cx.notify();
    }

    /// Returns whether any pinned tab is currently active.
    pub fn is_pinned_tab_active(&self) -> bool {
        self.active_pinned_index.is_some()
    }

    /// Returns the active pinned tab index, if any.
    pub fn active_pinned_index(&self) -> Option<usize> {
        self.active_pinned_index
    }

    /// Returns whether at least one pinned tab exists.
    pub fn has_pinned_tab(&self) -> bool {
        !self.pinned_tabs.is_empty()
    }

    /// Returns the number of pinned tabs.
    pub fn pinned_tab_count(&self) -> usize {
        self.pinned_tabs.len()
    }

    pub fn has_pinned_tab_by_id(&self, id: &str) -> bool {
        self.pinned_tabs.iter().any(|tab| tab.id() == id)
    }

    pub fn is_pinned_tab_active_by_id(&self, id: &str) -> bool {
        self.active_pinned_index
            .and_then(|index| self.pinned_tabs.get(index))
            .is_some_and(|tab| tab.id() == id)
    }

    pub fn activate_pinned_tab_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.pinned_tabs.iter().position(|tab| tab.id() == id) else {
            return false;
        };
        self.activate_pinned_tab_at(index, window, cx);
        true
    }

    /// Remove a pinned tab by ID and preserve the normal active-content lifecycle.
    pub fn remove_pinned_tab_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.pinned_tabs.iter().position(|tab| tab.id() == id) else {
            return false;
        };
        let was_active = self.active_pinned_index == Some(index);
        let removed = self.pinned_tabs.remove(index);

        if let Some(active_index) = self.active_pinned_index {
            if active_index == index {
                removed.content().on_deactivate(window, cx);
                self.active_pinned_index = None;
            } else if active_index > index {
                self.active_pinned_index = Some(active_index - 1);
            }
        }

        if was_active {
            if !self.tabs.is_empty() {
                self.active_index = self.active_index.min(self.tabs.len() - 1);
                self.tabs[self.active_index]
                    .content()
                    .on_activate(window, cx);
                self.tabs[self.active_index]
                    .content()
                    .set_presentation_obscured(self.presentation_obscured, cx);
                self.tabs[self.active_index]
                    .content()
                    .focus_handle(cx)
                    .focus(window, cx);
                self.active_pinned_index = None;
            } else if !self.pinned_tabs.is_empty() {
                let next_index = index.min(self.pinned_tabs.len() - 1);
                self.active_pinned_index = Some(next_index);
                self.pinned_tabs[next_index]
                    .content()
                    .on_activate(window, cx);
                self.pinned_tabs[next_index]
                    .content()
                    .set_presentation_obscured(self.presentation_obscured, cx);
                self.pinned_tabs[next_index]
                    .content()
                    .focus_handle(cx)
                    .focus(window, cx);
            }
        }

        cx.emit(TabContainerEvent::TabClosed { id: id.to_string() });
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
        true
    }

    /// Activate the first pinned tab (deactivate regular tabs visually).
    pub fn activate_pinned_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_pinned_tab_at(0, window, cx);
    }

    /// Activate a pinned tab by index.
    pub fn activate_pinned_tab_at(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pinned_tabs.get(index).is_none() {
            return;
        }
        if self.active_pinned_index == Some(index) {
            if let Some(pinned) = self.pinned_tabs.get(index) {
                pinned.content().focus_handle(cx).focus(window, cx);
                cx.emit(TabContainerEvent::TabActivated {
                    index,
                    id: pinned.id().to_string(),
                });
                cx.notify();
            }
            return;
        }

        self.deactivate_active_content(window, cx);
        self.active_pinned_index = Some(index);
        if let Some(pinned) = self.pinned_tabs.get(index) {
            pinned
                .content()
                .set_external_primary_sidebar(self.external_primary_sidebar, cx);
            pinned.content().on_activate(window, cx);
            pinned
                .content()
                .set_presentation_obscured(self.presentation_obscured, cx);
            pinned.content().focus_handle(cx).focus(window, cx);
            cx.emit(TabContainerEvent::TabActivated {
                index,
                id: pinned.id().to_string(),
            });
        }
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    pub fn set_tab_bar_bg_color(
        &mut self,
        color: impl Into<Option<gpui::Hsla>>,
        cx: &mut Context<Self>,
    ) {
        self.tab_bar_bg_color = color.into();
        cx.notify();
    }

    pub fn set_tab_bar_border_color(
        &mut self,
        color: impl Into<Option<gpui::Hsla>>,
        cx: &mut Context<Self>,
    ) {
        self.tab_bar_border_color = color.into();
        cx.notify();
    }

    pub fn set_active_tab_bg_color(
        &mut self,
        color: impl Into<Option<gpui::Hsla>>,
        cx: &mut Context<Self>,
    ) {
        self.active_tab_bg_color = color.into();
        cx.notify();
    }

    /// 非活动 Tab 的底色：默认透明，Tab 会和 Tab 栏糊在一起，
    /// 外壳需要给它们一层浅色胶囊底来区分。
    pub fn set_inactive_tab_bg_color(
        &mut self,
        color: impl Into<Option<gpui::Hsla>>,
        cx: &mut Context<Self>,
    ) {
        self.inactive_tab_bg_color = color.into();
        cx.notify();
    }

    /// 非活动 Tab 的描边：外壳用一条与 Tab 栏同族的细线把每个 Tab 勾出来，
    /// 单靠底色在深色主题下仍然偏弱。
    pub fn set_inactive_tab_border_color(
        &mut self,
        color: impl Into<Option<gpui::Hsla>>,
        cx: &mut Context<Self>,
    ) {
        self.inactive_tab_border_color = color.into();
        cx.notify();
    }

    pub fn set_inactive_tab_hover_color(
        &mut self,
        color: impl Into<Option<gpui::Hsla>>,
        cx: &mut Context<Self>,
    ) {
        self.inactive_tab_hover_color = color.into();
        cx.notify();
    }

    /// Add a new tab
    pub fn add_tab(&mut self, tab: TabItem, cx: &mut Context<Self>) {
        self.insert_tab_item(tab);
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    fn ensure_group_for_tab(&mut self, tab: &TabItem) {
        let Some(group_id) = tab.group_id() else {
            return;
        };
        let source = tab.source();
        if let Some(existing) = self.groups.iter_mut().find(|group| group.id == group_id) {
            let identity_name =
                existing.name == group_id || existing.name == source.metadata_value();
            let automatic_identity =
                group_id.starts_with("agent:") || group_id.starts_with("public_mcp:");
            if identity_name && !existing.name_customized {
                if (existing.kind != TabGroupKind::Manual || automatic_identity)
                    && source.is_automated()
                {
                    if let Some(automatic) =
                        TabGroup::from_source_with_title(&source, tab.source_title())
                    {
                        existing.name = automatic.name;
                        existing.kind = automatic.kind;
                    }
                } else {
                    existing.name = t!("TabGroup.default_name").to_string();
                }
            } else if existing.kind != TabGroupKind::Manual && !existing.name_customized {
                if let Some(title) = tab.source_title() {
                    if let Some(automatic) = TabGroup::from_source_with_title(&source, Some(title))
                    {
                        existing.name = automatic.name;
                    }
                }
            }
            return;
        }
        let group = TabGroup::from_source_with_title(&source, tab.source_title())
            .filter(|group| group.id == group_id)
            .unwrap_or_else(|| {
                TabGroup::new_manual(group_id, t!("TabGroup.default_name").to_string())
            });
        self.groups.push(group);
    }

    fn ensure_group_definition(&mut self, group: Option<TabGroup>) {
        if let Some(group) = group
            && !self.groups.iter().any(|candidate| candidate.id == group.id)
        {
            self.groups.push(group);
        }
    }

    fn insert_tab_item(&mut self, tab: TabItem) -> usize {
        let index = tab
            .group_id()
            .and_then(|group_id| {
                self.tabs
                    .iter()
                    .rposition(|candidate| candidate.group_id() == Some(group_id))
            })
            .map_or(self.tabs.len(), |index| index + 1);
        self.insert_tab_at(index, tab)
    }

    fn insert_tab_at(&mut self, index: usize, tab: TabItem) -> usize {
        self.ensure_group_for_tab(&tab);
        let had_tabs = !self.tabs.is_empty();
        let index = index.min(self.tabs.len());
        self.tabs.insert(index, tab);
        if had_tabs && index <= self.active_index {
            self.active_index += 1;
        }
        index
    }

    fn insert_moved_tab(
        &mut self,
        index: Option<usize>,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.is_empty() {
            self.add_and_activate_tab_with_focus(tab, window, cx);
            return;
        }
        self.subscribe_tab_content(&tab, window, cx);
        let index = match index {
            Some(index) => self.insert_tab_at(index, tab),
            None => self.insert_tab_item(tab),
        };
        self.set_active_index(index, window, cx);
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    /// Append a restored tab without regrouping or changing its saved order.
    pub fn restore_tab(&mut self, tab: TabItem, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_group_for_tab(&tab);
        self.subscribe_tab_content(&tab, window, cx);
        self.tabs.push(tab);
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    fn remove_empty_groups(&mut self) {
        let used: HashSet<String> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.group_id().map(str::to_owned))
            .collect();
        self.groups.retain(|group| used.contains(&group.id));
    }

    fn tab_bar_entries(&self) -> Vec<TabBarEntry> {
        let tabs: Vec<TabLayoutInfo> = self
            .tabs
            .iter()
            .map(|tab| TabLayoutInfo {
                source: tab.source().metadata_value(),
                group_id: tab.group_id().map(str::to_owned),
            })
            .collect();
        project_tab_bar(&tabs, &self.groups, self.source_filter.as_deref())
    }

    fn tab_is_visible(&self, index: usize) -> bool {
        self.tab_bar_entries().contains(&TabBarEntry::Tab(index))
    }

    fn nearest_visible_tab_index(&self, current: usize) -> Option<usize> {
        self.tab_bar_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                TabBarEntry::Tab(index) => Some(index),
                TabBarEntry::Group(_) => None,
            })
            .min_by_key(|index| index.abs_diff(current))
    }

    fn scroll_to_tab(&mut self, index: usize) {
        if let Some(position) = self
            .tab_bar_entries()
            .iter()
            .position(|entry| *entry == TabBarEntry::Tab(index))
        {
            self.tab_bar_scroll_handle.scroll_to_item(position);
        }
    }

    fn ensure_tab_visible(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if let Some(group) = self
            .groups
            .iter_mut()
            .find(|group| Some(group.id.as_str()) == tab.group_id())
        {
            group.collapsed = false;
        }
        if self
            .source_filter
            .as_deref()
            .is_some_and(|source| source != tab.source().metadata_value())
        {
            self.source_filter = None;
        }
    }

    /// 按 id 激活已有 Tab；不存在时返回 false，由调用方决定是否新建。
    pub fn activate_tab_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.id() == id) else {
            return false;
        };
        self.set_active_index(index, window, cx);
        true
    }

    pub fn add_tab_with_mode(
        &mut self,
        tab: TabItem,
        mode: TabOpenMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode == TabOpenMode::Activate {
            self.add_and_activate_tab_with_focus(tab, window, cx);
            return;
        }
        if self
            .source_filter
            .as_deref()
            .is_some_and(|source| source != tab.source().metadata_value())
        {
            self.source_filter = None;
        }
        self.subscribe_tab_content(&tab, window, cx);
        self.add_tab(tab, cx);
    }

    fn subscribe_tab_content(
        &mut self,
        tab: &TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_content_subscriptions
            .push(tab.content().subscribe_events(window, cx));
    }

    fn handle_tab_content_event(
        &mut self,
        content_id: EntityId,
        event: &TabContentEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TabContentEvent::StateChanged => {
                cx.emit(TabContainerEvent::LayoutChanged);
                cx.notify();
            }
            TabContentEvent::ContentChanged => {
                if self.mark_content_activity(content_id, cx) {
                    cx.notify();
                }
            }
            TabContentEvent::Command(pane, phase) => {
                if let Some(index) = self
                    .tabs
                    .iter()
                    .position(|tab| tab.content().content_id(cx) == content_id)
                {
                    let id = self.tabs[index].id().to_string();
                    let active = self.regular_tab_is_active(index) && window.is_window_active();
                    if matches!(phase, CommandPhase::Started) {
                        self.attention_tabs.remove(&id);
                        self.activity_tabs.remove(&id);
                    }
                    self.command_tabs
                        .entry(id)
                        .or_default()
                        .update(*pane, *phase, active);
                    cx.notify();
                }
            }
            TabContentEvent::Attention(attention) => {
                self.handle_content_attention(content_id, attention.clone(), window, cx);
            }
            TabContentEvent::SourceChanged { from } => {
                if self.update_content_source(content_id, from.clone(), cx) {
                    cx.emit(TabContainerEvent::LayoutChanged);
                    cx.notify();
                }
            }
            TabContentEvent::CloseRequested => {
                if let Some(index) = self
                    .tabs
                    .iter()
                    .position(|tab| tab.content().content_id(cx) == content_id)
                {
                    self.close_tab(index, window, cx).detach();
                }
            }
            TabContentEvent::OpenTab { tab, mode } => {
                self.add_tab_with_mode(tab.clone(), *mode, window, cx);
            }
        }
    }

    fn update_content_source(
        &mut self,
        content_id: EntityId,
        from: SharedString,
        cx: &App,
    ) -> bool {
        self.tabs
            .iter_mut()
            .chain(self.pinned_tabs.iter_mut())
            .find(|tab| tab.content().content_id(cx) == content_id)
            .is_some_and(|tab| tab.set_from(from))
    }

    fn mark_content_activity(&mut self, content_id: EntityId, cx: &App) -> bool {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.content().content_id(cx) == content_id)
        else {
            return false;
        };
        let tab_id = self.tabs[index].id().to_string();
        let tab_is_active = self.regular_tab_is_active(index);
        mark_tab_activity(&mut self.activity_tabs, &tab_id, tab_is_active)
    }

    fn handle_content_attention(
        &mut self,
        content_id: EntityId,
        attention: TabAttention,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.content().content_id(cx) == content_id)
        else {
            return;
        };
        let tab_id = self.tabs[index].id().to_string();
        let tab_title = self.tabs[index].title(cx);
        let tab_is_active = self.regular_tab_is_active(index);
        let window_is_active = window.is_window_active();

        if !tab_is_active {
            if attention.kind == TabAttentionKind::Info
                && self
                    .attention_tabs
                    .get(&tab_id)
                    .is_some_and(|old| old.kind == TabAttentionKind::Approval)
            {
                return;
            }
            self.attention_tabs
                .insert(tab_id.clone(), attention.clone());
            cx.notify();
        }

        cx.emit(TabContainerEvent::TabAttention {
            tab_id,
            tab_title,
            tab_is_active,
            window_is_active,
            attention,
        });
    }

    pub fn tab_attention(&self, tab_id: &str) -> Option<&TabAttention> {
        self.attention_tabs.get(tab_id)
    }

    fn regular_tab_is_active(&self, index: usize) -> bool {
        self.active_pinned_index.is_none() && index == self.active_index
    }

    fn active_pinned_tab(&self) -> Option<&TabItem> {
        self.active_pinned_index
            .and_then(|index| self.pinned_tabs.get(index))
    }

    /// 外壳读取稳定内容键和原业务 View，仅改变宿主，不替换标签内容。
    pub fn active_content_snapshot(&self) -> Option<Arc<dyn TabContentView>> {
        self.active_content()
    }

    pub fn pinned_tabs(&self) -> &[TabItem] {
        &self.pinned_tabs
    }

    fn active_content(&self) -> Option<Arc<dyn TabContentView>> {
        self.active_pinned_tab()
            .map(|tab| tab.content().clone())
            .or_else(|| self.active_tab().map(|tab| tab.content().clone()))
    }

    fn sync_active_presentation_obscured(&self, cx: &mut Context<Self>) {
        if let Some(content) = self.active_content() {
            content.set_presentation_obscured(self.presentation_obscured, cx);
        }
    }

    /// 重新合成「当前标签页的呈现是否被遮住」。
    ///
    /// **dialog 不是遮蔽来源**（2026-10-10）：主窗口的 dialog 与右键菜单一样，都是 GPUI
    /// 的 deferred 浮层，Windows 原生 RDP 侧已由「按需 cloak」让它
    /// （`remote_desktop_view::view::render::sync_native_overlay_cloak`）。旧实现把活跃
    /// dialog 数当成遮蔽来源，连锁结果是 `native.deactivate()` —— 会话窗口被撤下，弹窗
    /// 背后是空白页，切回该标签页还是空白。这个布尔量要表达的只有「GPUI 主内容真的盖住了
    /// 呈现」，浮层让位不该走撤销会话这条路。
    fn recompute_active_presentation_obscured(&mut self, cx: &mut Context<Self>) {
        let obscured = self.presentation_obscured_by_main_content
            || self.presentation_obscured_by_legacy_caller;
        if self.presentation_obscured == obscured {
            return;
        }

        self.presentation_obscured = obscured;
        self.sync_active_presentation_obscured(cx);
    }

    pub fn set_active_presentation_obscured_by_main_content(
        &mut self,
        obscured: bool,
        cx: &mut Context<Self>,
    ) {
        if self.presentation_obscured_by_main_content == obscured {
            return;
        }

        self.presentation_obscured_by_main_content = obscured;
        self.recompute_active_presentation_obscured(cx);
    }

    /// Compatibility entry point for callers that do not own one of the
    /// explicitly tracked obscuring sources.
    pub fn set_active_presentation_obscured(&mut self, obscured: bool, cx: &mut Context<Self>) {
        if self.presentation_obscured_by_legacy_caller == obscured {
            return;
        }

        self.presentation_obscured_by_legacy_caller = obscured;
        self.recompute_active_presentation_obscured(cx);
    }

    fn deactivate_active_content(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pinned) = self.active_pinned_tab() {
            pinned.content().on_deactivate(window, cx);
        } else if let Some(tab) = self.active_tab() {
            tab.content().on_deactivate(window, cx);
        }
    }

    /// Add a new tab and activate it
    pub fn add_and_activate_tab(&mut self, tab: TabItem, cx: &mut Context<Self>) {
        let id = tab.id().to_string();
        tab.content()
            .set_external_primary_sidebar(self.external_primary_sidebar, cx);
        let index = self.insert_tab_item(tab);
        self.active_index = index;
        self.active_pinned_index = None;
        self.ensure_tab_visible(index);
        self.scroll_to_tab(index);
        self.sync_active_presentation_obscured(cx);
        cx.emit(TabContainerEvent::TabActivated {
            index: self.active_index,
            id,
        });
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    /// Activate existing tab by ID, or create and activate if not exists (lazy loading)
    pub fn activate_or_add_tab_lazy<F>(
        &mut self,
        tab_id: impl Into<String>,
        create_fn: F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&mut Window, &mut Context<Self>) -> TabItem,
    {
        self.activate_or_add_tab_lazy_with_mode(
            tab_id,
            TabOpenMode::Activate,
            create_fn,
            window,
            cx,
        );
    }

    pub fn activate_or_add_tab_lazy_with_mode<F>(
        &mut self,
        tab_id: impl Into<String>,
        mode: TabOpenMode,
        create_fn: F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&mut Window, &mut Context<Self>) -> TabItem,
    {
        let tab_id = tab_id.into();

        if let Some(index) = self.tabs.iter().position(|t| t.id() == tab_id) {
            if mode == TabOpenMode::Activate {
                self.set_active_index(index, window, cx);
            }
            return;
        }
        let tab = create_fn(window, cx);
        self.add_tab_with_mode(tab, mode, window, cx);
    }

    /// Add a new tab, activate it, and focus its content
    pub fn add_and_activate_tab_with_focus(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = tab.id().to_string();
        let focus_handle = tab.content.focus_handle(cx);
        tab.content()
            .set_external_primary_sidebar(self.external_primary_sidebar, cx);
        self.deactivate_active_content(window, cx);
        self.subscribe_tab_content(&tab, window, cx);
        let index = self.insert_tab_item(tab);
        self.active_index = index;
        self.active_pinned_index = None;
        self.ensure_tab_visible(index);
        self.scroll_to_tab(index);

        // 激活新 tab 的 content
        if let Some(new_tab) = self.tabs.get(self.active_index) {
            new_tab.content().on_activate(window, cx);
            new_tab
                .content()
                .set_presentation_obscured(self.presentation_obscured, cx);
        }

        // 让 content 获取焦点
        focus_handle.focus(window, cx);

        cx.emit(TabContainerEvent::TabActivated {
            index: self.active_index,
            id,
        });
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    pub(crate) fn accept_external_tab_drop(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = tab.id();
        if let Some(index) = self
            .pinned_tabs
            .iter()
            .position(|candidate| candidate.id() == id)
        {
            self.activate_pinned_tab_at(index, window, cx);
            return;
        }
        if let Some(index) = self.tabs.iter().position(|candidate| candidate.id() == id) {
            self.set_active_index(index, window, cx);
            return;
        }
        self.add_and_activate_tab_with_focus(tab, window, cx);
    }

    /// Close a tab by index
    pub fn close_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if index >= self.tabs.len() || !self.tabs[index].content().closeable(cx) {
            return Task::ready(false);
        }

        if self.tabs[index].content().is_locked(cx) {
            window.push_notification(
                Notification::warning(t!("TabStatus.locked_close_blocked")),
                cx,
            );
            return Task::ready(false);
        }

        let tab_id = self.tabs[index].id();

        if self.closing_tabs.contains(&tab_id) {
            return Task::ready(false);
        }

        self.closing_tabs.insert(tab_id.clone());

        let tab_id_string = tab_id.to_string();
        let content = self.tabs[index].content().clone();
        let entity = cx.entity();
        let window_handle = window.window_handle();

        let close_task = content.try_close(&tab_id_string, window, cx);

        cx.spawn(async move |_handle, cx| {
            let can_close = close_task.await;
            if can_close {
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.do_remove_tab_by_id(&tab_id_string, window, cx);
                    })
                });
            } else {
                entity.update(cx, |this, _cx| {
                    this.closing_tabs.remove(&tab_id);
                });
            }
            can_close
        })
    }

    fn do_remove_tab_by_id(&mut self, tab_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|t| t.id() == tab_id) {
            let was_active = self.regular_tab_is_active(index);
            if was_active {
                self.tabs[index].content().on_deactivate(window, cx);
            }
            let removed_tab_id = self.tabs[index].id();
            self.tabs.remove(index);
            self.remove_empty_groups();
            self.normalize_source_filter();
            self.closing_tabs.remove(&removed_tab_id);
            clear_tab_activity(&mut self.activity_tabs, removed_tab_id.as_ref());
            self.command_tabs.remove(removed_tab_id.as_ref());
            self.attention_tabs.remove(removed_tab_id.as_ref());

            if self.tabs.is_empty() {
                self.active_index = 0;
            } else if index < self.active_index {
                self.active_index -= 1;
            } else if index == self.active_index && self.active_index >= self.tabs.len() {
                self.active_index = self.tabs.len() - 1;
            }

            let mut activated_regular = None;
            if was_active {
                let mut replacement = self.nearest_visible_tab_index(self.active_index);
                if replacement.is_none() && self.source_filter.is_some() && !self.tabs.is_empty() {
                    self.source_filter = None;
                    replacement = self.nearest_visible_tab_index(self.active_index);
                }
                if replacement.is_none() && self.pinned_tabs.is_empty() && !self.tabs.is_empty() {
                    let current = self.active_index;
                    if let Some(new_index) =
                        (0..self.tabs.len()).min_by_key(|index| index.abs_diff(current))
                    {
                        self.ensure_tab_visible(new_index);
                        replacement = Some(new_index);
                    }
                }
                if let Some(new_index) = replacement {
                    self.active_index = new_index;
                    self.active_pinned_index = None;
                    let new_tab = &self.tabs[new_index];
                    new_tab.content().on_activate(window, cx);
                    new_tab
                        .content()
                        .set_presentation_obscured(self.presentation_obscured, cx);
                    new_tab.content().focus_handle(cx).focus(window, cx);
                    let new_tab_id = new_tab.id().to_string();
                    clear_tab_activity(&mut self.activity_tabs, &new_tab_id);
                    self.attention_tabs.remove(&new_tab_id);
                    if let Some(status) = self.command_tabs.get_mut(&new_tab_id) {
                        status.exit = None;
                    }
                    activated_regular = Some((new_index, new_tab_id));
                } else if !self.pinned_tabs.is_empty() {
                    self.active_pinned_index = Some(0);
                    let pinned = self.active_pinned_tab().expect("pinned tab exists");
                    pinned.content().on_activate(window, cx);
                    pinned
                        .content()
                        .set_presentation_obscured(self.presentation_obscured, cx);
                    pinned.content().focus_handle(cx).focus(window, cx);
                }
            }

            cx.emit(TabContainerEvent::TabClosed {
                id: tab_id.to_string(),
            });
            if let Some((index, id)) = activated_regular {
                cx.emit(TabContainerEvent::TabActivated { index, id });
            }
            cx.emit(TabContainerEvent::LayoutChanged);
            cx.notify();
        }
    }

    /// Close all tabs except the one at the given index
    pub fn close_other_tabs(
        &mut self,
        keep_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if keep_index >= self.tabs.len() {
            return Task::ready(true);
        }

        let keep_id = self.tabs[keep_index].id().to_string();
        let tab_ids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.id() != keep_id && t.content().closeable(cx))
            .map(|t| t.id().to_string())
            .collect();

        if tab_ids.is_empty() {
            return Task::ready(true);
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();

        cx.spawn(async move |_handle, cx| {
            for tab_id in tab_ids {
                let should_close = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(index) = this.tabs.iter().position(|t| t.id() == tab_id) {
                            this.set_active_index(index, window, cx);
                            let content = this.tabs[index].content().clone();
                            Some(content.try_close(&tab_id, window, cx))
                        } else {
                            None
                        }
                    })
                });

                match should_close {
                    Ok(Some(task)) => {
                        let can_close = task.await;
                        if !can_close {
                            return false;
                        }
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.do_remove_tab_by_id(&tab_id, window, cx);
                            })
                        });
                    }
                    Ok(None) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
    }

    /// Close all tabs whose underlying connection/session is disconnected.
    pub fn close_disconnected_tabs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let tab_ids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.content().is_disconnected(cx) && t.content().closeable(cx))
            .map(|t| t.id().to_string())
            .collect();

        if tab_ids.is_empty() {
            return Task::ready(true);
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();

        cx.spawn(async move |_handle, cx| {
            for tab_id in tab_ids {
                let should_close = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(index) = this.tabs.iter().position(|t| t.id() == tab_id) {
                            this.set_active_index(index, window, cx);
                            let content = this.tabs[index].content().clone();
                            Some(content.try_close(&tab_id, window, cx))
                        } else {
                            None
                        }
                    })
                });

                match should_close {
                    Ok(Some(task)) => {
                        let can_close = task.await;
                        if !can_close {
                            return false;
                        }
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.do_remove_tab_by_id(&tab_id, window, cx);
                            })
                        });
                    }
                    Ok(None) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
    }

    /// Prompt for a lock password and lock the session (or all sessions).
    pub fn start_lock_session(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lockable = self
            .tabs
            .get(index)
            .is_some_and(|tab| tab.content().lockable(cx) && !tab.content().is_locked(cx));
        if !lockable {
            return;
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();
        let request_task = crate::session_lock::prompt_session_lock(window, cx);

        cx.spawn(async move |_this, cx| {
            let Some(request) = request_task.await else {
                return;
            };
            let _ = cx.update_window(window_handle, |_, window, cx| {
                entity.update(cx, |this, cx| {
                    this.apply_lock_request(&request, index, window, cx);
                })
            });
        })
        .detach();
    }

    /// Prompt for a password and unlock the session (or all matching sessions).
    pub fn start_unlock_session(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locked = self
            .tabs
            .get(index)
            .is_some_and(|tab| tab.content().lockable(cx) && tab.content().is_locked(cx));
        if !locked {
            return;
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();
        let request_task = crate::session_lock::prompt_session_unlock(window, cx);

        cx.spawn(async move |_this, cx| {
            let Some(request) = request_task.await else {
                return;
            };
            let _ = cx.update_window(window_handle, |_, _window, cx| {
                entity.update(cx, |this, cx| {
                    this.apply_unlock_request(&request, index, cx);
                })
            });
        })
        .detach();
    }

    fn apply_lock_request(
        &mut self,
        request: &crate::session_lock::LockSessionRequest,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<usize> = if request.lock_all {
            self.tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| tab.content().lockable(cx) && !tab.content().is_locked(cx))
                .map(|(i, _)| i)
                .collect()
        } else {
            vec![index]
        };
        for i in targets {
            if let Some(tab) = self.tabs.get(i) {
                tab.content()
                    .lock_session(&request.password_hash, request.hide_output, window, cx);
            }
        }
        cx.notify();
    }

    fn apply_unlock_request(
        &mut self,
        request: &crate::session_lock::UnlockSessionRequest,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<usize> = if request.unlock_all {
            self.tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| tab.content().lockable(cx) && tab.content().is_locked(cx))
                .map(|(i, _)| i)
                .collect()
        } else {
            vec![index]
        };
        for i in targets {
            if let Some(tab) = self.tabs.get(i) {
                tab.content().unlock_session(&request.password_hash, cx);
            }
        }
        cx.notify();
    }

    /// Close all tabs
    pub fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        let tab_ids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.content().closeable(cx))
            .map(|t| t.id().to_string())
            .collect();

        if tab_ids.is_empty() {
            return Task::ready(true);
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();

        cx.spawn(async move |_handle, cx| {
            for tab_id in tab_ids {
                let should_close = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(index) = this.tabs.iter().position(|t| t.id() == tab_id) {
                            this.set_active_index(index, window, cx);
                            let content = this.tabs[index].content().clone();
                            Some(content.try_close(&tab_id, window, cx))
                        } else {
                            None
                        }
                    })
                });

                match should_close {
                    Ok(Some(task)) => {
                        let can_close = task.await;
                        if !can_close {
                            return false;
                        }
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.do_remove_tab_by_id(&tab_id, window, cx);
                            })
                        });
                    }
                    Ok(None) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
    }

    /// Close all tabs to the left of the given index
    pub fn close_tabs_to_left(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if index == 0 || index >= self.tabs.len() {
            return Task::ready(true);
        }

        let tab_ids: Vec<String> = self
            .tabs
            .iter()
            .take(index)
            .filter(|t| t.content().closeable(cx))
            .map(|t| t.id().to_string())
            .collect();

        if tab_ids.is_empty() {
            return Task::ready(true);
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();

        cx.spawn(async move |_handle, cx| {
            for tab_id in tab_ids {
                let should_close = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(idx) = this.tabs.iter().position(|t| t.id() == tab_id) {
                            this.set_active_index(idx, window, cx);
                            let content = this.tabs[idx].content().clone();
                            Some(content.try_close(&tab_id, window, cx))
                        } else {
                            None
                        }
                    })
                });

                match should_close {
                    Ok(Some(task)) => {
                        let can_close = task.await;
                        if !can_close {
                            return false;
                        }
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.do_remove_tab_by_id(&tab_id, window, cx);
                            })
                        });
                    }
                    Ok(None) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
    }

    /// Close all tabs to the right of the given index
    pub fn close_tabs_to_right(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if index >= self.tabs.len() - 1 {
            return Task::ready(true);
        }

        let tab_ids: Vec<String> = self
            .tabs
            .iter()
            .skip(index + 1)
            .filter(|t| t.content().closeable(cx))
            .map(|t| t.id().to_string())
            .collect();

        if tab_ids.is_empty() {
            return Task::ready(true);
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();

        cx.spawn(async move |_handle, cx| {
            for tab_id in tab_ids {
                let should_close = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(idx) = this.tabs.iter().position(|t| t.id() == tab_id) {
                            this.set_active_index(idx, window, cx);
                            let content = this.tabs[idx].content().clone();
                            Some(content.try_close(&tab_id, window, cx))
                        } else {
                            None
                        }
                    })
                });

                match should_close {
                    Ok(Some(task)) => {
                        let can_close = task.await;
                        if !can_close {
                            return false;
                        }
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.do_remove_tab_by_id(&tab_id, window, cx);
                            })
                        });
                    }
                    Ok(None) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
    }

    /// Close a tab by ID
    pub fn close_tab_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if let Some(index) = self.tabs.iter().position(|t| t.id() == id) {
            self.close_tab(index, window, cx)
        } else {
            Task::ready(false)
        }
    }

    /// Close all tabs from a specific source
    pub fn close_tabs_by_tab_from(
        &mut self,
        tab_from: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let tab_ids: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.from() == tab_from && t.content().closeable(cx))
            .map(|t| t.id().to_string())
            .collect();

        if tab_ids.is_empty() {
            return Task::ready(true);
        }

        let entity = cx.entity();
        let window_handle = window.window_handle();

        cx.spawn(async move |_handle, cx| {
            for tab_id in tab_ids {
                let should_close = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        if let Some(index) = this.tabs.iter().position(|t| t.id() == tab_id) {
                            this.set_active_index(index, window, cx);
                            let content = this.tabs[index].content().clone();
                            Some(content.try_close(&tab_id, window, cx))
                        } else {
                            None
                        }
                    })
                });

                match should_close {
                    Ok(Some(task)) => {
                        let can_close = task.await;
                        if !can_close {
                            return false;
                        }
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.do_remove_tab_by_id(&tab_id, window, cx);
                            })
                        });
                    }
                    Ok(None) => continue,
                    Err(_) => return false,
                }
            }
            true
        })
    }

    pub fn close_tabs_by_source(
        &mut self,
        source: &TabSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let tab_ids = self
            .tabs
            .iter()
            .filter(|tab| tab.source() == *source && tab.content().closeable(cx))
            .map(|tab| tab.id().to_string())
            .collect();
        self.close_tabs_by_ids(tab_ids, window, cx)
    }

    pub fn close_group(
        &mut self,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let tab_ids = self
            .tabs
            .iter()
            .filter(|tab| tab.group_id() == Some(group_id) && tab.content().closeable(cx))
            .map(|tab| tab.id().to_string())
            .collect();
        self.close_tabs_by_ids(tab_ids, window, cx)
    }

    pub fn close_other_groups(
        &mut self,
        keep_group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let tab_ids = self
            .tabs
            .iter()
            .filter(|tab| tab.group_id() != Some(keep_group_id) && tab.content().closeable(cx))
            .map(|tab| tab.id().to_string())
            .collect();
        self.close_tabs_by_ids(tab_ids, window, cx)
    }

    fn close_tabs_by_ids(
        &mut self,
        tab_ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if tab_ids.is_empty() {
            return Task::ready(true);
        }
        let entity = cx.entity();
        let window_handle = window.window_handle();
        cx.spawn(async move |_handle, cx| {
            let mut all_closed = true;
            for tab_id in tab_ids {
                let close_task = cx.update_window(window_handle, |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.tabs
                            .iter()
                            .position(|tab| tab.id() == tab_id)
                            .map(|index| this.close_tab(index, window, cx))
                    })
                });
                match close_task {
                    Ok(Some(task)) => {
                        if !task.await {
                            all_closed = false;
                        }
                    }
                    Ok(None) => continue,
                    Err(_) => all_closed = false,
                }
            }
            all_closed
        })
    }

    /// Force close a tab by ID, skipping try_close
    pub fn force_close_tab_by_id(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.do_remove_tab_by_id(id, window, cx);
    }

    fn activate_tab_content(
        &mut self,
        index: usize,
        activate_content: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_tab = &self.tabs[index];
        if activate_content {
            new_tab.content().on_activate(window, cx);
            new_tab
                .content()
                .set_presentation_obscured(self.presentation_obscured, cx);
        }
        new_tab.content().focus_handle(cx).focus(window, cx);
        let tab_id = new_tab.id().to_string();
        clear_tab_activity(&mut self.activity_tabs, &tab_id);
        self.attention_tabs.remove(&tab_id);
        if let Some(status) = self.command_tabs.get_mut(&tab_id) {
            status.exit = None;
        }
        cx.emit(TabContainerEvent::TabActivated { index, id: tab_id });
    }

    /// Set the active tab by index
    pub fn set_active_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.ensure_tab_visible(index);
            let switching_content =
                index != self.active_index || self.active_pinned_index.is_some();
            if switching_content {
                self.deactivate_active_content(window, cx);
                self.active_index = index;
                self.active_pinned_index = None;
            }

            self.scroll_to_tab(index);
            let new_tab = &self.tabs[index];
            if switching_content {
                new_tab
                    .content()
                    .set_external_primary_sidebar(self.external_primary_sidebar, cx);
            }
            self.activate_tab_content(index, switching_content, window, cx);
            if switching_content {
                cx.emit(TabContainerEvent::LayoutChanged);
            }
            cx.notify();
        }
    }

    /// Set the active tab by ID
    pub fn set_active_by_id(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.pinned_tabs.iter().position(|t| t.id() == id) {
            self.activate_pinned_tab_at(index, window, cx);
        } else if let Some(index) = self.tabs.iter().position(|t| t.id() == id) {
            self.set_active_index(index, window, cx);
        }
    }

    fn activate_tab_number(&mut self, number: usize, window: &mut Window, cx: &mut Context<Self>) {
        match tab_number_target(number, self.pinned_tabs.len(), self.tabs.len()) {
            Some(ActiveTabSlot::Pinned(index)) => self.activate_pinned_tab_at(index, window, cx),
            Some(ActiveTabSlot::Regular(index)) => self.set_active_index(index, window, cx),
            None => {}
        }
    }

    /// Get the active tab
    pub fn active_tab(&self) -> Option<&TabItem> {
        self.tabs.get(self.active_index)
    }

    pub fn set_size(&mut self, size: Size, cx: &mut Context<Self>) {
        self.size = size;
        cx.notify();
    }

    pub fn set_show_menu(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_menu = show;
        cx.notify();
    }

    pub fn tabs(&self) -> &[TabItem] {
        &self.tabs
    }

    pub fn groups(&self) -> &[TabGroup] {
        &self.groups
    }

    pub fn restore_groups(&mut self, groups: Vec<TabGroup>, cx: &mut Context<Self>) {
        self.groups = groups
            .into_iter()
            .filter(|group| group.persistence == TabGroupPersistence::Persistent)
            .collect();
        for tab in self.tabs.clone() {
            self.ensure_group_for_tab(&tab);
        }
        self.remove_empty_groups();
        cx.notify();
    }

    pub fn group_name_for_tab(&self, tab: &TabItem) -> Option<SharedString> {
        let group_id = tab.group_id()?;
        self.groups
            .iter()
            .find(|group| group.id == group_id)
            .map(|group| SharedString::from(group.name.clone()))
    }

    pub fn group(&self, group_id: &str) -> Option<&TabGroup> {
        self.groups.iter().find(|group| group.id == group_id)
    }

    pub fn source_filter(&self) -> Option<&str> {
        self.source_filter.as_deref()
    }

    fn normalize_source_filter(&mut self) {
        let Some(source) = self.source_filter.clone() else {
            return;
        };
        if self
            .tabs
            .iter()
            .all(|tab| tab.source().metadata_value() != source)
        {
            self.source_filter = None;
        }
    }

    pub fn create_group_from_tab(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let tab = self.tabs.get_mut(index)?;
        let group_id = format!("group-{}", uuid::Uuid::new_v4());
        let group = TabGroup::new_manual(group_id.clone(), t!("TabGroup.default_name").to_string());
        tab.set_group_id(Some(group_id.clone()));
        self.groups.push(group);
        self.remove_empty_groups();
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
        Some(group_id)
    }

    pub fn assign_tab_to_group(
        &mut self,
        index: usize,
        group_id: Option<String>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.tabs.len() {
            return;
        }
        if let Some(group_id) = group_id.as_deref()
            && !self.groups.iter().any(|group| group.id == group_id)
        {
            self.groups.push(TabGroup::new_manual(
                group_id,
                t!("TabGroup.default_name").to_string(),
            ));
        }
        self.tabs[index].set_group_id(group_id.clone());
        self.remove_empty_groups();
        let target = group_id.and_then(|group_id| {
            self.tabs
                .iter()
                .enumerate()
                .filter(|(candidate, tab)| {
                    *candidate != index && tab.group_id() == Some(group_id.as_str())
                })
                .map(|(candidate, _)| candidate)
                .next_back()
                .map(|candidate| {
                    if candidate > index {
                        candidate
                    } else {
                        candidate + 1
                    }
                })
        });
        if let Some(target) = target {
            self.move_tab(index, target, cx);
        } else {
            self.remove_empty_groups();
            cx.emit(TabContainerEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub fn set_group_collapsed(
        &mut self,
        group_id: &str,
        collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) else {
            return;
        };
        if group.collapsed == collapsed {
            return;
        }
        group.collapsed = collapsed;
        if collapsed
            && self.active_pinned_index.is_none()
            && self.tabs.get(self.active_index).and_then(TabItem::group_id) == Some(group_id)
        {
            let current = self.active_index;
            let replacement = self.nearest_visible_tab_index(current);
            if let Some(index) = replacement {
                self.set_active_index(index, window, cx);
            } else if !self.pinned_tabs.is_empty() {
                self.activate_pinned_tab_at(0, window, cx);
            }
        }
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    pub fn set_source_filter(
        &mut self,
        source: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.source_filter = source.filter(|source| !source.is_empty());
        self.normalize_source_filter();
        if self.active_pinned_index.is_none()
            && !self.tabs.is_empty()
            && !self.tab_is_visible(self.active_index)
        {
            let current = self.active_index;
            let mut replacement = self.nearest_visible_tab_index(current);
            if replacement.is_none() && self.pinned_tabs.is_empty() {
                let source_filter = self.source_filter.clone();
                if let Some(index) = (0..self.tabs.len())
                    .filter(|index| {
                        source_filter.as_deref().is_none_or(|source| {
                            self.tabs[*index].source().metadata_value() == source
                        })
                    })
                    .min_by_key(|index| index.abs_diff(current))
                {
                    self.ensure_tab_visible(index);
                    replacement = Some(index);
                }
            }
            if let Some(index) = replacement {
                self.set_active_index(index, window, cx);
            } else if !self.pinned_tabs.is_empty() {
                self.activate_pinned_tab_at(0, window, cx);
            }
        }
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    pub fn rename_group(&mut self, group_id: &str, name: &str, cx: &mut Context<Self>) {
        let Some(name) = normalize_title(name) else {
            return;
        };
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
            group.name = name;
            group.name_customized = true;
            cx.emit(TabContainerEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub fn set_group_color(
        &mut self,
        group_id: &str,
        color: TabGroupColor,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
            group.color = color;
            cx.emit(TabContainerEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub fn set_group_persistence(
        &mut self,
        group_id: &str,
        persistence: TabGroupPersistence,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
            group.persistence = persistence;
            cx.emit(TabContainerEvent::LayoutChanged);
            cx.notify();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn active_index(&self) -> usize {
        self.active_index
    }

    /// 启动当前活动普通标签页的内联重命名（固定标签页不支持重命名）。
    pub fn start_rename_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_pinned_tab_active() {
            return;
        }
        let index = self.active_index;
        self.start_rename_tab(index, window, cx);
    }

    fn start_rename_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if !tab.content().can_rename(cx) {
            return;
        }

        let tab_id = tab.id();
        let current_title = tab.title(cx).to_string();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(current_title)
                .placeholder(t!("TabContextMenu.tab_name_placeholder").to_string())
        });
        let input_for_focus = input.clone();
        let rename_tab_id = tab_id.clone();

        self.renaming_tab_id = Some(tab_id);
        self.renaming_group_id = None;
        self.rename_input = Some(input.clone());
        self.rename_input_subscription = Some(cx.subscribe_in(
            &input,
            window,
            move |container, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    let title = input.read(cx).value().to_string();
                    container.commit_rename_tab_by_id(&rename_tab_id, title, window, cx);
                }
                InputEvent::Change
                | InputEvent::Focus
                | InputEvent::GutterMarkerMouseDown { .. }
                | InputEvent::GutterMarkerActivated { .. } => {}
            },
        ));
        input_for_focus.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn commit_rename_tab_by_id(
        &mut self,
        tab_id: &str,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.renaming_tab_id.as_ref().map(SharedString::as_ref) != Some(tab_id) {
            return;
        }
        self.renaming_tab_id = None;
        self.rename_input = None;
        self.rename_input_subscription = None;

        let Some(index) = self.tabs.iter().position(|tab| tab.id() == tab_id) else {
            cx.notify();
            return;
        };
        if !self.tabs[index].content().rename(&title, window, cx) {
            cx.notify();
            return;
        }
        if self.tabs[index].set_title_override(&title) {
            cx.emit(TabContainerEvent::LayoutChanged);
        }
        self.tabs[index].content().apply_title(&title, window, cx);
        cx.notify();
    }

    fn start_rename_group(&mut self, group_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.group(group_id) else {
            return;
        };
        let group_id = group_id.to_string();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(group.name.clone())
                .placeholder(t!("TabGroup.name_placeholder").to_string())
        });
        let input_for_focus = input.clone();
        let rename_group_id = group_id.clone();
        self.renaming_group_id = Some(group_id);
        self.renaming_tab_id = None;
        self.rename_input = Some(input.clone());
        self.rename_input_subscription = Some(cx.subscribe_in(
            &input,
            window,
            move |container, input, event: &InputEvent, _window, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    let name = input.read(cx).value().to_string();
                    container.commit_rename_group(&rename_group_id, name, cx);
                }
                InputEvent::Change
                | InputEvent::Focus
                | InputEvent::GutterMarkerMouseDown { .. }
                | InputEvent::GutterMarkerActivated { .. } => {}
            },
        ));
        window.defer(cx, move |window, cx| {
            input_for_focus.update(cx, |input, cx| input.focus(window, cx));
        });
        cx.notify();
    }

    fn commit_rename_group(&mut self, group_id: &str, name: String, cx: &mut Context<Self>) {
        if self.renaming_group_id.as_deref() != Some(group_id) {
            return;
        }
        self.renaming_group_id = None;
        self.rename_input = None;
        self.rename_input_subscription = None;
        self.rename_group(group_id, &name, cx);
    }

    /// Duplicates the active tab (what the tab menu does); pinned tabs are not duplicable.
    pub fn duplicate_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_pinned_tab_active() {
            return;
        }
        self.duplicate_tab(self.active_index, window, cx);
    }

    pub fn handle_tab_double_click(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if self.renaming_tab_id.as_ref() == Some(&tab.id()) {
            return;
        }
        let action = cx
            .try_global::<AppSettings>()
            .map(|settings| settings.tab_double_click_action)
            .unwrap_or_default();
        match action {
            TabDoubleClickAction::None => {}
            TabDoubleClickAction::DuplicateTab => {
                self.duplicate_tab(index, window, cx);
            }
            TabDoubleClickAction::RenameTab => {
                self.start_rename_tab(index, window, cx);
            }
            TabDoubleClickAction::CloseTab => {
                self.close_tab(index, window, cx).detach();
            }
        }
    }

    fn duplicate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }

        let content = self.tabs[index].content().clone();
        if !content.can_duplicate(cx) {
            return;
        }

        let Some(duplicate_content) = content.duplicate(window, cx) else {
            return;
        };

        let source_id = self.tabs[index].id();
        let duplicate_id = duplicate_tab_id(source_id.as_ref(), |candidate| {
            self.tabs.iter().any(|tab| tab.id() == candidate)
        });
        // 复制标签时自动对标签名追加序号，如 "172.29.13.200" -> "172.29.13.200(1)"
        let source_title = self.tabs[index].title(cx);
        let duplicate_title = next_duplicate_tab_title(source_title.as_ref(), |candidate| {
            self.tabs
                .iter()
                .any(|tab| tab.title(cx).as_ref() == candidate)
        });
        let from = self.tabs[index].from();
        let metadata = self.tabs[index].metadata().clone();
        let mut duplicate = TabItem {
            id: SharedString::from(duplicate_id.clone()),
            from,
            metadata,
            content: duplicate_content,
        };
        duplicate.set_title_override(&duplicate_title);
        duplicate
            .content()
            .apply_title(duplicate_title.as_ref(), window, cx);
        self.subscribe_tab_content(&duplicate, window, cx);

        let insert_index = (index + 1).min(self.tabs.len());
        if insert_index <= self.active_index {
            self.active_index += 1;
        }
        self.tabs.insert(insert_index, duplicate);
        self.set_active_index(insert_index, window, cx);
        cx.emit(TabContainerEvent::TabDuplicated { id: duplicate_id });
    }

    fn open_sftp_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if !tab.content().open_sftp(window, cx) {
            tracing::warn!("当前标签页无法打开 SFTP 文件视图");
        }
    }

    fn disconnect_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if !tab.content().disconnect(cx) {
            tracing::warn!("当前标签页无法断开连接");
        }
    }

    pub fn dump(&self, cx: &App) -> TabContainerState {
        let tabs: Vec<TabItemState> = self
            .tabs
            .iter()
            .filter(|tab| tab.should_persist(&self.groups))
            .map(|tab| {
                let mut metadata = tab.metadata().clone();
                let session_group = tab.group_id().is_some_and(|group_id| {
                    self.groups.iter().any(|group| {
                        group.id == group_id && group.persistence == TabGroupPersistence::Session
                    })
                });
                if session_group {
                    metadata.remove(TAB_GROUP_METADATA_KEY);
                }
                TabItemState {
                    id: tab.id(),
                    from: tab.from(),
                    key: SharedString::from(tab.content().content_key(cx)),
                    metadata,
                    data: tab.content().dump(cx),
                }
            })
            .collect();
        let active_index = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.should_persist(&self.groups))
            .min_by_key(|(index, _)| index.abs_diff(self.active_index))
            .and_then(|(_, tab)| tabs.iter().position(|state| state.id == tab.id()))
            .unwrap_or(0);
        let groups = self
            .groups
            .iter()
            .filter(|group| {
                group.persistence == TabGroupPersistence::Persistent
                    && tabs
                        .iter()
                        .any(|tab| tab.group_id() == Some(group.id.as_str()))
            })
            .cloned()
            .collect();

        TabContainerState {
            version: Some(1),
            tabs,
            groups,
            active_index,
            config: self.dump_config(),
        }
    }

    fn dump_config(&self) -> TabContainerConfig {
        TabContainerConfig {
            size: Some(self.size_to_string()),
            left_padding: self.left_padding.map(|p| f32::from(p)),
            top_padding: self.top_padding.map(|p| f32::from(p)),
        }
    }

    fn size_to_string(&self) -> String {
        match self.size {
            Size::XSmall => "xsmall".to_string(),
            Size::Small => "small".to_string(),
            Size::Medium => "medium".to_string(),
            Size::Large => "large".to_string(),
            Size::Size(pixels) => format!("{}px", f32::from(pixels)),
        }
    }

    fn parse_size(s: &str) -> Size {
        match s {
            "xsmall" => Size::XSmall,
            "small" => Size::Small,
            "medium" => Size::Medium,
            "large" => Size::Large,
            s if s.ends_with("px") => s
                .trim_end_matches("px")
                .parse::<f32>()
                .map(|v| Size::Size(px(v)))
                .unwrap_or(Size::Large),
            _ => Size::Large,
        }
    }

    pub fn load(
        &mut self,
        state: TabContainerState,
        registry: &TabContentRegistry,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.tabs.clear();
        self.groups = state
            .groups
            .iter()
            .filter(|group| group.persistence == TabGroupPersistence::Persistent)
            .cloned()
            .collect();
        self.source_filter = None;
        self.activity_tabs.clear();
        self.command_tabs.clear();
        self.attention_tabs.clear();

        let active_id = state
            .tabs
            .get(state.active_index)
            .filter(|tab| tab.should_restore(&state.groups))
            .map(|tab| tab.id.clone());
        for tab_state in &state.tabs {
            if !tab_state.should_restore(&state.groups) {
                continue;
            }
            if let Some(content) = registry.build(tab_state, window, cx) {
                self.tabs.push(TabItem {
                    id: tab_state.id.clone(),
                    from: tab_state.from.clone(),
                    metadata: tab_state.metadata.clone(),
                    content,
                });
            }
        }

        for tab in self.tabs.clone() {
            self.ensure_group_for_tab(&tab);
        }
        self.remove_empty_groups();

        self.active_index = active_id
            .and_then(|active_id| self.tabs.iter().position(|tab| tab.id() == active_id))
            .unwrap_or(0);

        self.load_config(&state.config);
    }

    fn load_config(&mut self, config: &TabContainerConfig) {
        if let Some(size) = &config.size {
            self.size = Self::parse_size(size);
        }
        if let Some(left_padding) = config.left_padding {
            let default_padding = self.left_padding.map(f32::from).unwrap_or(left_padding);
            self.left_padding = Some(px(left_padding.max(default_padding)));
        }
        if let Some(top_padding) = config.top_padding {
            let default_padding = self.top_padding.map(f32::from).unwrap_or(top_padding);
            self.top_padding = Some(px(top_padding.max(default_padding)));
        }
    }

    pub fn move_tab(&mut self, from_index: usize, to_index: usize, cx: &mut Context<Self>) {
        if from_index >= self.tabs.len() || to_index >= self.tabs.len() || from_index == to_index {
            return;
        }

        let tab = self.tabs.remove(from_index);
        self.tabs.insert(to_index, tab);

        if self.active_index == from_index {
            self.active_index = to_index;
        } else {
            match (
                from_index.cmp(&self.active_index),
                to_index.cmp(&self.active_index),
            ) {
                (Ordering::Less, Ordering::Greater | Ordering::Equal) => {
                    self.active_index -= 1;
                }
                (Ordering::Greater, Ordering::Less | Ordering::Equal) => {
                    self.active_index += 1;
                }
                _ => {}
            }
        }

        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
    }

    fn try_merge_same_container_tab_drop(
        &mut self,
        from_index: usize,
        to_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if from_index == to_index {
            return false;
        }
        let Some(source_tab) = self.tabs.get(from_index).cloned() else {
            return false;
        };
        let Some(target_content) = self.tabs.get(to_index).map(|tab| tab.content().clone()) else {
            return false;
        };
        let source_was_active = self.regular_tab_is_active(from_index);
        if source_was_active {
            source_tab.content().on_deactivate(window, cx);
        }
        if target_content
            .try_merge_tab_as_split(source_tab, window, cx)
            .is_err()
        {
            if source_was_active {
                self.tabs[from_index].content().on_activate(window, cx);
            }
            return false;
        }

        self.take_tab_inner(from_index, false, false, window, cx);
        let target_index = if from_index < to_index {
            to_index - 1
        } else {
            to_index
        };
        self.active_index = target_index;
        self.active_pinned_index = None;
        self.tab_bar_scroll_handle.scroll_to_item(target_index);
        self.tabs[target_index]
            .content()
            .set_external_primary_sidebar(self.external_primary_sidebar, cx);
        self.activate_tab_content(target_index, true, window, cx);
        cx.emit(TabContainerEvent::LayoutChanged);
        cx.notify();
        true
    }

    pub fn take_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabItem> {
        if self.regular_tab_is_active(index) {
            self.tabs[index].content().on_deactivate(window, cx);
        }
        self.take_tab_inner(index, true, true, window, cx)
    }

    fn take_tab_inner(
        &mut self,
        index: usize,
        activate_replacement: bool,
        emit_changes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabItem> {
        if index >= self.tabs.len() {
            return None;
        }

        let was_active = self.regular_tab_is_active(index);
        let tab = self.tabs.remove(index);
        self.remove_empty_groups();
        clear_tab_activity(&mut self.activity_tabs, tab.id().as_ref());
        self.command_tabs.remove(tab.id().as_ref());
        self.attention_tabs.remove(tab.id().as_ref());

        if self.tabs.is_empty() {
            self.active_index = 0;
            if activate_replacement && was_active {
                self.active_pinned_index = (!self.pinned_tabs.is_empty()).then_some(0);
                if let Some(pinned) = self.active_pinned_tab() {
                    pinned.content().on_activate(window, cx);
                    pinned
                        .content()
                        .set_presentation_obscured(self.presentation_obscured, cx);
                    pinned.content().focus_handle(cx).focus(window, cx);
                }
            }
        } else {
            if index < self.active_index {
                self.active_index -= 1;
            } else if self.active_index >= self.tabs.len() {
                self.active_index = self.tabs.len() - 1;
            }
            if activate_replacement && was_active {
                self.tabs[self.active_index]
                    .content()
                    .on_activate(window, cx);
                self.tabs[self.active_index]
                    .content()
                    .set_presentation_obscured(self.presentation_obscured, cx);
            }
        }

        if emit_changes {
            cx.emit(TabContainerEvent::LayoutChanged);
            cx.notify();
        }
        Some(tab)
    }

    pub fn insert_tab_at_end_and_activate(
        &mut self,
        tab: TabItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_and_activate_tab_with_focus(tab, window, cx);
    }

    /// 计算标签的 max_w 上限。实际渲染宽度由 GPUI flex 布局按真实字体测量，
    /// 此处只提供宽裕的上限保护，避免超长标题撑爆标签栏。优先使用内容自带
    /// 的 `width_size`；否则按标题字符数估算一个绝不误伤正常标题的上限。
    fn get_tab_max_width(&self, tab: &TabItem, cx: &App) -> gpui::Pixels {
        if let Some(size) = tab.content().width_size(cx) {
            return self.size_to_pixels(size);
        }

        let title = tab.title(cx);
        let char_count = title.chars().count() as f32;
        let estimated = char_count * TAB_CHAR_WIDTH_BUDGET + TAB_CHROME_BUDGET;
        px(estimated.min(TAB_HARD_MAX_WIDTH))
    }

    fn size_to_pixels(&self, size: Size) -> gpui::Pixels {
        match size {
            Size::Size(pixels) => pixels,
            Size::XSmall => px(60.0),
            Size::Small => px(100.0),
            Size::Medium => px(140.0),
            Size::Large => px(180.0),
        }
    }

    /// 应用外壳借用业务对象树；右侧 AI 工具等贡献仍由原工作区承载。
    pub fn application_resource_view(&self, cx: &App) -> Option<gpui::AnyView> {
        self.active_sidebar_contributions(cx)
            .into_iter()
            .find(|panel| {
                panel.default_placement == SidebarPlacement::Left
                    && matches!(
                        panel.id.local_id,
                        "database.tree" | "redis.tree" | "mongodb.tree"
                    )
            })
            .map(|panel| panel.view)
    }

    pub fn set_external_primary_sidebar(&mut self, external: bool, cx: &mut Context<Self>) {
        if self.external_primary_sidebar != external {
            self.external_primary_sidebar = external;
            if let Some(content) = self.active_content_snapshot() {
                content.set_external_primary_sidebar(external, cx);
            }
            cx.notify();
        }
    }

    /// 折叠/展开前同步切换原业务树宿主，不能等下一次外壳绘制再恢复内嵌树。
    pub fn prepare_external_primary_sidebar(&self, external: bool, cx: &mut App) {
        if let Some(content) = self.active_content_snapshot() {
            content.set_external_primary_sidebar(external, cx);
        }
    }

    /// A 的外壳承载主对象树，B 保留原工作区树。
    pub fn set_layout_mode(&mut self, cx: &mut Context<Self>) {
        let external = crate::settings::AppSettings::global(cx).app_layout
            == crate::settings::AppLayout::GlobalNavigation
            && self.navigation_sidebar_expanded.unwrap_or(false);
        // 必须同步原业务实体，不能只改过滤标志，否则切布局后 External 树没有宿主。
        self.set_external_primary_sidebar(external, cx);
    }

    fn active_sidebar_contributions(&self, cx: &App) -> Vec<SidebarContribution> {
        if let Some(tab) = self.active_pinned_tab() {
            return tab.content().sidebar_contributions(cx);
        }

        if !self.tab_is_visible(self.active_index) {
            return Vec::new();
        }
        self.active_tab()
            .map(|tab| tab.content().sidebar_contributions(cx))
            .unwrap_or_default()
    }

    fn resolve_sidebar_panel_state(
        &self,
        id: &SidebarPanelId,
        default_placement: SidebarPlacement,
        policy: SidebarPanelPolicy,
    ) -> ResolvedSidebarPanelState {
        let default_placement = normalize_sidebar_placement(default_placement, policy);
        let Some(override_state) = self.sidebar_overrides.get(id).copied() else {
            return ResolvedSidebarPanelState {
                visible: sidebar_panel_initial_visibility(policy),
                placement: default_placement,
            };
        };

        let placement =
            if policy.movable && policy.allowed_placements.contains(override_state.placement) {
                override_state.placement
            } else {
                default_placement
            };
        let visible = if policy.hideable {
            override_state.visible
        } else {
            true
        };

        ResolvedSidebarPanelState { visible, placement }
    }

    fn valid_sidebar_override_placement(
        &self,
        id: &SidebarPanelId,
        default_placement: SidebarPlacement,
        policy: SidebarPanelPolicy,
    ) -> SidebarPlacement {
        self.sidebar_overrides
            .get(id)
            .map(|override_state| override_state.placement)
            .filter(|placement| policy.movable && policy.allowed_placements.contains(*placement))
            .unwrap_or_else(|| normalize_sidebar_placement(default_placement, policy))
    }

    fn sidebar_target_blocked(
        &self,
        id: &SidebarPanelId,
        placement: SidebarPlacement,
        cx: &App,
    ) -> bool {
        self.active_sidebar_contributions(cx)
            .into_iter()
            .filter(|contribution| contribution.id != *id)
            .any(|contribution| {
                let state = self.resolve_sidebar_panel_state(
                    &contribution.id,
                    contribution.default_placement,
                    contribution.policy,
                );
                sidebar_panel_blocks_exclusive_target(
                    state.visible,
                    state.placement,
                    contribution.policy.hideable,
                    contribution.chrome,
                    placement,
                )
            })
    }

    fn hide_sidebar_peers_at_placement(
        &mut self,
        id: &SidebarPanelId,
        placement: SidebarPlacement,
        cx: &App,
    ) {
        let peers = self
            .active_sidebar_contributions(cx)
            .into_iter()
            .filter(|contribution| contribution.id != *id)
            .filter_map(|contribution| {
                let state = self.resolve_sidebar_panel_state(
                    &contribution.id,
                    contribution.default_placement,
                    contribution.policy,
                );
                sidebar_panel_should_hide_for_exclusive_target(
                    state.visible,
                    state.placement,
                    contribution.policy.hideable,
                    contribution.chrome,
                    placement,
                )
                .then_some((contribution.id, state.placement))
            })
            .collect::<Vec<_>>();

        for (id, placement) in peers {
            self.sidebar_overrides.insert(
                id,
                SidebarPanelOverride {
                    visible: false,
                    placement,
                },
            );
        }
    }

    fn move_sidebar_panel(
        &mut self,
        id: SidebarPanelId,
        placement: SidebarPlacement,
        policy: SidebarPanelPolicy,
        cx: &App,
    ) {
        if !policy.movable || !policy.allowed_placements.contains(placement) {
            return;
        }
        if self.sidebar_target_blocked(&id, placement, cx) {
            return;
        }
        self.hide_sidebar_peers_at_placement(&id, placement, cx);
        let visible = self
            .sidebar_overrides
            .get(&id)
            .map(|override_state| override_state.visible || !policy.hideable)
            .unwrap_or(true);
        self.sidebar_overrides
            .insert(id, SidebarPanelOverride { visible, placement });
    }

    fn hide_sidebar_panel(
        &mut self,
        id: SidebarPanelId,
        default_placement: SidebarPlacement,
        policy: SidebarPanelPolicy,
    ) {
        if !policy.hideable {
            return;
        }
        let placement = self.valid_sidebar_override_placement(&id, default_placement, policy);
        self.sidebar_overrides.insert(
            id,
            SidebarPanelOverride {
                visible: false,
                placement,
            },
        );
    }

    fn show_sidebar_panel(
        &mut self,
        id: SidebarPanelId,
        default_placement: SidebarPlacement,
        policy: SidebarPanelPolicy,
        cx: &App,
    ) {
        let placement = self.valid_sidebar_override_placement(&id, default_placement, policy);
        if self.sidebar_target_blocked(&id, placement, cx) {
            return;
        }
        self.hide_sidebar_peers_at_placement(&id, placement, cx);
        self.sidebar_overrides.insert(
            id,
            SidebarPanelOverride {
                visible: true,
                placement,
            },
        );
    }

    fn resolved_sidebar_panels(&self, cx: &App) -> Vec<ResolvedSidebarContribution> {
        self.active_sidebar_contributions(cx)
            .into_iter()
            .map(|contribution| {
                let state = self.resolve_sidebar_panel_state(
                    &contribution.id,
                    contribution.default_placement,
                    contribution.policy,
                );
                ResolvedSidebarContribution {
                    contribution,
                    placement: state.placement,
                    visible: state.visible,
                }
            })
            .collect()
    }

    fn sidebar_panels_for(
        panels: &[ResolvedSidebarContribution],
        placement: SidebarPlacement,
    ) -> Vec<ResolvedSidebarContribution> {
        let mut exclusive_slot_taken = false;
        panels
            .iter()
            .filter_map(|panel| {
                if !panel.visible || panel.placement != placement {
                    return None;
                }
                if !sidebar_panel_uses_exclusive_slot(panel.contribution.chrome) {
                    return Some(panel.clone());
                }
                if exclusive_slot_taken {
                    return None;
                }
                exclusive_slot_taken = true;
                Some(panel.clone())
            })
            .collect()
    }

    fn hidden_sidebar_panels(
        panels: &[ResolvedSidebarContribution],
    ) -> Vec<ResolvedSidebarContribution> {
        panels
            .iter()
            .filter(|panel| !panel.visible && panel.contribution.policy.hideable)
            .cloned()
            .collect()
    }

    fn sidebar_panel_side_width(
        &self,
        contribution: &SidebarContribution,
        layout: LayoutSizeTokens,
    ) -> Pixels {
        if !sidebar_panel_allows_size_override(contribution.size.side_width) {
            return contribution.size.side_width.unwrap_or(TOOLBAR_WIDTH);
        }

        self.sidebar_size_overrides
            .get(&contribution.id)
            .and_then(|size| size.side_width)
            .or(contribution.size.side_width)
            .unwrap_or(layout.utility_panel_default)
    }

    fn sidebar_panel_bottom_height(
        &self,
        contribution: &SidebarContribution,
        layout: LayoutSizeTokens,
    ) -> Pixels {
        if !sidebar_panel_allows_size_override(contribution.size.bottom_height) {
            return contribution.size.bottom_height.unwrap_or(TOOLBAR_WIDTH);
        }

        self.sidebar_size_overrides
            .get(&contribution.id)
            .and_then(|size| size.bottom_height)
            .or(contribution.size.bottom_height)
            .unwrap_or(layout.sidebar_bottom_default)
    }

    fn sidebar_side_width(
        &self,
        panels: &[ResolvedSidebarContribution],
        layout: LayoutSizeTokens,
    ) -> Pixels {
        panels
            .iter()
            .map(|panel| self.sidebar_panel_side_width(&panel.contribution, layout))
            .fold(px(0.0), |total, width| total + width)
    }

    fn sidebar_bottom_height(
        &self,
        panels: &[ResolvedSidebarContribution],
        layout: LayoutSizeTokens,
    ) -> Pixels {
        panels
            .iter()
            .map(|panel| self.sidebar_panel_bottom_height(&panel.contribution, layout))
            .max_by(|left, right| f32::from(*left).total_cmp(&f32::from(*right)))
            .unwrap_or(layout.sidebar_bottom_default)
    }

    fn render_sidebar_dock(
        &self,
        placement: SidebarPlacement,
        panels: Vec<ResolvedSidebarContribution>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if panels.is_empty() {
            return div().size_full().into_any_element();
        }

        h_flex()
            .id(SharedString::from(format!(
                "tab-sidebar-dock-{placement:?}"
            )))
            .size_full()
            .overflow_hidden()
            .children(
                panels
                    .into_iter()
                    .map(|panel| self.render_sidebar_panel_slot(panel, placement, cx)),
            )
            .into_any_element()
    }

    fn render_sidebar_panel_slot(
        &self,
        panel: ResolvedSidebarContribution,
        placement: SidebarPlacement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let contribution = panel.contribution;
        let layout = one_ui::theme_geometry().layout;
        let side_width = self.sidebar_panel_side_width(&contribution, layout);
        let bottom_height = self.sidebar_panel_bottom_height(&contribution, layout);
        let can_resize = match placement {
            SidebarPlacement::Left | SidebarPlacement::Right => {
                sidebar_panel_allows_resize(contribution.chrome, Some(side_width), None)
            }
            SidebarPlacement::Bottom => {
                sidebar_panel_allows_resize(contribution.chrome, None, Some(bottom_height))
            }
        };
        div()
            .relative()
            .h_full()
            .overflow_hidden()
            .flex_shrink_0()
            .map(|this| match placement {
                SidebarPlacement::Left | SidebarPlacement::Right => this.w(side_width),
                SidebarPlacement::Bottom => this.flex_1().min_w(layout.sidebar_panel_min),
            })
            .child(self.render_sidebar_panel_frame(contribution.clone(), cx))
            .when(can_resize, |this| {
                this.child(self.render_sidebar_resize_handle(contribution.id, placement, cx))
            })
            .into_any_element()
    }

    fn render_sidebar_resize_handle(
        &self,
        id: SidebarPanelId,
        placement: SidebarPlacement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let container = cx.entity();
        let handle_id = SharedString::from(format!(
            "tab-sidebar-resize-{placement:?}-{}-{}",
            id.owner, id.local_id
        ));
        let resize = one_ui::theme_geometry().resize;
        let hit_area = resize.hit_area();
        let line_size = resize.visible_line;
        let drag_border = cx.theme().drag_border;
        let border = cx.theme().border;

        div()
            .id(handle_id)
            .occlude()
            .absolute()
            .flex_shrink_0()
            .group("tab-sidebar-resize-handle")
            .map(|this| match placement {
                SidebarPlacement::Left => this
                    .cursor_col_resize()
                    .top_0()
                    .right_0()
                    .h_full()
                    .w(hit_area)
                    .flex()
                    .justify_end(),
                SidebarPlacement::Right => this
                    .cursor_col_resize()
                    .top_0()
                    .left_0()
                    .h_full()
                    .w(hit_area)
                    .flex(),
                SidebarPlacement::Bottom => this
                    .cursor_row_resize()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(hit_area)
                    .flex(),
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                container.update(cx, |container, cx| {
                    container.sidebar_resizing = Some(SidebarResizeTarget {
                        id: id.clone(),
                        placement,
                    });
                    cx.notify();
                });
            })
            .child(
                div()
                    .bg(border)
                    .group_hover("tab-sidebar-resize-handle", move |this| {
                        this.bg(drag_border)
                    })
                    .map(|this| match placement {
                        SidebarPlacement::Left | SidebarPlacement::Right => {
                            this.h_full().w(line_size)
                        }
                        SidebarPlacement::Bottom => this.w_full().h(line_size),
                    }),
            )
            .into_any_element()
    }

    fn render_sidebar_panel_frame(
        &self,
        contribution: SidebarContribution,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if contribution.chrome == SidebarPanelChrome::None {
            return div()
                .id(SharedString::from(format!(
                    "tab-sidebar-panel-{}-{}",
                    contribution.id.owner, contribution.id.local_id
                )))
                .size_full()
                .overflow_hidden()
                .child(contribution.view)
                .into_any_element();
        }

        let background = contribution
            .style
            .background
            .unwrap_or(cx.theme().background);
        let border = contribution.style.border.unwrap_or(cx.theme().border);
        v_flex()
            .id(SharedString::from(format!(
                "tab-sidebar-panel-{}-{}",
                contribution.id.owner, contribution.id.local_id
            )))
            .size_full()
            .overflow_hidden()
            .bg(background)
            .border_1()
            .border_color(border)
            .when(sidebar_panel_renders_header(contribution.chrome), |this| {
                this.child(self.render_sidebar_panel_header(contribution.clone(), cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(contribution.view),
            )
            .into_any_element()
    }

    fn render_sidebar_panel_header(
        &self,
        contribution: SidebarContribution,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = contribution.style.border.unwrap_or(cx.theme().border);
        let header_background = contribution.style.header_background.unwrap_or_else(|| {
            contribution
                .style
                .background
                .unwrap_or(cx.theme().background)
        });
        let text_color = contribution.style.text.unwrap_or(cx.theme().foreground);
        let header_id = SharedString::from(format!(
            "tab-sidebar-header-{}-{}",
            contribution.id.owner, contribution.id.local_id
        ));
        let controls = self.render_sidebar_panel_controls(contribution.clone(), cx);

        PanelHeader::new(header_id)
            .variant(PanelHeaderVariant::Sidebar)
            .background(header_background)
            .border_color(border)
            .leading(
                Icon::new(contribution.icon.clone())
                    .with_size(IconSize::Small)
                    .text_color(text_color),
            )
            .title(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_sm()
                    .text_color(text_color)
                    .child(contribution.title.clone()),
            )
            .trailing(h_flex().children(controls))
            .into_any_element()
    }

    fn render_sidebar_panel_controls(
        &self,
        contribution: SidebarContribution,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut controls = Vec::new();
        if contribution.policy.movable {
            controls.push(self.render_sidebar_move_button(
                contribution.clone(),
                SidebarPlacement::Left,
                "Move left",
                cx,
            ));
            controls.push(self.render_sidebar_move_button(
                contribution.clone(),
                SidebarPlacement::Right,
                "Move right",
                cx,
            ));
            controls.push(self.render_sidebar_move_button(
                contribution.clone(),
                SidebarPlacement::Bottom,
                "Move bottom",
                cx,
            ));
        }
        if contribution.policy.hideable {
            controls.push(self.render_sidebar_hide_button(contribution, cx));
        }
        controls
    }

    fn render_sidebar_move_button(
        &self,
        contribution: SidebarContribution,
        placement: SidebarPlacement,
        tooltip: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let enabled = contribution.policy.allowed_placements.contains(placement);
        let icon = match placement {
            SidebarPlacement::Left => IconName::PanelLeft,
            SidebarPlacement::Right => IconName::PanelRight,
            SidebarPlacement::Bottom => IconName::PanelBottom,
        };
        let container = cx.entity();
        Button::new(SharedString::from(format!(
            "tab-sidebar-move-{placement:?}-{}-{}",
            contribution.id.owner, contribution.id.local_id
        )))
        .icon(icon)
        .ghost()
        .compact()
        .tooltip(tooltip)
        .disabled(!enabled)
        .on_click(move |_, window, cx| {
            if let Some(move_to) = contribution.actions.move_to.as_ref() {
                move_to(placement, window, cx);
            } else {
                container.update(cx, |container, cx| {
                    container.move_sidebar_panel(
                        contribution.id.clone(),
                        placement,
                        contribution.policy,
                        cx,
                    );
                    cx.notify();
                });
            }
        })
        .into_any_element()
    }

    fn render_sidebar_hide_button(
        &self,
        contribution: SidebarContribution,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let container = cx.entity();
        Button::new(SharedString::from(format!(
            "tab-sidebar-hide-{}-{}",
            contribution.id.owner, contribution.id.local_id
        )))
        .icon(IconName::EyeOff)
        .ghost()
        .compact()
        .tooltip(t!("Sidebar.hide_panel").to_string())
        .on_click(move |_, window, cx| {
            if let Some(close) = contribution.actions.close.as_ref() {
                close(window, cx);
            } else {
                container.update(cx, |container, cx| {
                    container.hide_sidebar_panel(
                        contribution.id.clone(),
                        contribution.default_placement,
                        contribution.policy,
                    );
                    cx.notify();
                });
            }
        })
        .into_any_element()
    }

    fn render_hidden_sidebar_launcher(
        &self,
        panels: Vec<ResolvedSidebarContribution>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if panels.is_empty() {
            return div().into_any_element();
        }
        let container = cx.entity();
        let background = panels
            .first()
            .and_then(|panel| panel.contribution.style.background)
            .unwrap_or(cx.theme().background);
        let border = panels
            .first()
            .and_then(|panel| panel.contribution.style.border)
            .unwrap_or(cx.theme().border);
        h_flex()
            .id("tab-sidebar-hidden-panels")
            .absolute()
            .top_1()
            .right_1()
            .gap_1()
            .p_1()
            .rounded(px(6.0))
            .border_1()
            .border_color(border)
            .bg(background)
            .children(panels.into_iter().map(|panel| {
                let contribution = panel.contribution;
                let id = contribution.id.clone();
                let text_color = contribution.style.text.unwrap_or(cx.theme().foreground);
                Button::new(SharedString::from(format!(
                    "tab-sidebar-show-{}-{}",
                    id.owner, id.local_id
                )))
                .icon(Icon::new(contribution.icon.clone()).text_color(text_color))
                .ghost()
                .compact()
                .tooltip(t!("Sidebar.show_panel").to_string())
                .on_click({
                    let container = container.clone();
                    move |_, _, cx| {
                        container.update(cx, |container, cx| {
                            container.show_sidebar_panel(
                                id.clone(),
                                contribution.default_placement,
                                contribution.policy,
                                cx,
                            );
                            cx.notify();
                        });
                    }
                })
            }))
            .into_any_element()
    }

    fn set_sidebar_side_width(&mut self, id: SidebarPanelId, width: Pixels) {
        self.sidebar_size_overrides
            .entry(id)
            .or_default()
            .side_width = Some(width);
    }

    fn set_sidebar_bottom_height(&mut self, id: SidebarPanelId, height: Pixels) {
        self.sidebar_size_overrides
            .entry(id)
            .or_default()
            .bottom_height = Some(height);
    }

    fn resize_sidebar_panel(
        &mut self,
        mouse_position: Point<Pixels>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.sidebar_resizing.clone() else {
            return;
        };

        if !self.sidebar_resize_target_active(&target, cx) {
            self.sidebar_resizing = None;
            cx.notify();
            return;
        }

        match target.placement {
            SidebarPlacement::Left | SidebarPlacement::Right => {
                self.resize_side_sidebar_panel(target, mouse_position, cx);
            }
            SidebarPlacement::Bottom => {
                self.resize_bottom_sidebar_panel(target, mouse_position, cx);
            }
        }
        cx.notify();
    }

    fn sidebar_resize_target_active(&self, target: &SidebarResizeTarget, cx: &App) -> bool {
        let layout = one_ui::theme_geometry().layout;
        self.resolved_sidebar_panels(cx)
            .into_iter()
            .find(|panel| panel.visible && panel.contribution.id == target.id)
            .is_some_and(|panel| {
                if panel.placement != target.placement {
                    return false;
                }

                match target.placement {
                    SidebarPlacement::Left | SidebarPlacement::Right => {
                        sidebar_panel_allows_resize(
                            panel.contribution.chrome,
                            Some(self.sidebar_panel_side_width(&panel.contribution, layout)),
                            None,
                        )
                    }
                    SidebarPlacement::Bottom => sidebar_panel_allows_resize(
                        panel.contribution.chrome,
                        None,
                        Some(self.sidebar_panel_bottom_height(&panel.contribution, layout)),
                    ),
                }
            })
    }

    fn resize_side_sidebar_panel(
        &mut self,
        target: SidebarResizeTarget,
        mouse_position: Point<Pixels>,
        cx: &App,
    ) {
        let layout = one_ui::theme_geometry().layout;
        let panel_min = layout.utility_panel_min;
        let panel_max = layout.utility_panel_max;
        let center_min = layout.sidebar_center_min;
        let panels = self.resolved_sidebar_panels(cx);
        let same_side = Self::sidebar_panels_for(&panels, target.placement);
        let Some(target_ix) = same_side
            .iter()
            .position(|panel| panel.contribution.id == target.id)
        else {
            return;
        };

        let widths = same_side
            .iter()
            .map(|panel| self.sidebar_panel_side_width(&panel.contribution, layout))
            .collect::<Vec<_>>();
        let before = widths
            .iter()
            .take(target_ix)
            .fold(px(0.0), |total, width| total + *width);
        let after = widths
            .iter()
            .skip(target_ix + 1)
            .fold(px(0.0), |total, width| total + *width);
        let after_min = same_side
            .iter()
            .skip(target_ix + 1)
            .fold(px(0.0), |total, _| total + panel_min);
        let opposite_width = match target.placement {
            SidebarPlacement::Left => {
                let right = Self::sidebar_panels_for(&panels, SidebarPlacement::Right);
                self.sidebar_side_width(&right, layout)
            }
            SidebarPlacement::Right => {
                let left = Self::sidebar_panels_for(&panels, SidebarPlacement::Left);
                self.sidebar_side_width(&left, layout)
            }
            SidebarPlacement::Bottom => px(0.0),
        };
        let max_dock_width =
            (self.sidebar_bounds.size.width - center_min - opposite_width).max(panel_min);
        let max_width = (max_dock_width - before - after_min)
            .min(panel_max)
            .max(panel_min);
        let raw_width = match target.placement {
            SidebarPlacement::Left => mouse_position.x - self.sidebar_bounds.left() - before,
            SidebarPlacement::Right => self.sidebar_bounds.right() - after - mouse_position.x,
            SidebarPlacement::Bottom => unreachable!(),
        };
        let width = raw_width.clamp(panel_min, max_width);
        self.set_sidebar_side_width(target.id, width);
    }

    fn resize_bottom_sidebar_panel(
        &mut self,
        target: SidebarResizeTarget,
        mouse_position: Point<Pixels>,
        _cx: &App,
    ) {
        let layout = one_ui::theme_geometry().layout;
        let panel_min = layout.sidebar_panel_min;
        let center_min = layout.sidebar_center_min;
        let max_height = (self.sidebar_bounds.size.height - center_min).max(panel_min);
        let height = (self.sidebar_bounds.bottom() - mouse_position.y).clamp(panel_min, max_height);
        self.set_sidebar_bottom_height(target.id, height);
    }

    fn finish_sidebar_resize(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_resizing = None;
        cx.notify();
    }

    /// Keep an active tab's intrinsic content size from participating in the
    /// TabContainer's flex sizing. This boundary is required for image-backed
    /// views such as RDP, whose current frame can otherwise push sibling
    /// sidebars and the window chrome outside the available width.
    fn render_active_tab_view(active_view: Option<AnyView>) -> AnyElement {
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when_some(active_view, |el, view| el.child(view))
            .into_any_element()
    }

    fn render_content_with_sidebars(
        &self,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = one_ui::theme_geometry().layout;
        let mut panels = self.resolved_sidebar_panels(cx);
        if self.external_primary_sidebar {
            panels.retain(|panel| {
                !matches!(
                    panel.contribution.id.local_id,
                    "database.tree" | "redis.tree" | "mongodb.tree"
                )
            });
        }
        let left = Self::sidebar_panels_for(&panels, SidebarPlacement::Left);
        let right = Self::sidebar_panels_for(&panels, SidebarPlacement::Right);
        let bottom = Self::sidebar_panels_for(&panels, SidebarPlacement::Bottom);
        let hidden = Self::hidden_sidebar_panels(&panels);

        if left.is_empty() && right.is_empty() && bottom.is_empty() && hidden.is_empty() {
            return content;
        }

        // 中心内容（终端）总是在左右导航浮层之间铺开：导航面板以绝对定位浮动，
        // 不进入 flex 流，因此标签栏不会被挤动；中心内容向左/右让出面板宽度，
        // 既保持浮动（不影响标签栏），又不被面板遮挡。
        let left_width = if left.is_empty() {
            Pixels::ZERO
        } else {
            self.sidebar_side_width(&left, layout)
        };
        let right_width = if right.is_empty() {
            Pixels::ZERO
        } else {
            self.sidebar_side_width(&right, layout)
        };
        let center = if bottom.is_empty() {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(left_width)
                .right(right_width)
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(content)
                .child(self.render_hidden_sidebar_launcher(hidden, cx))
                .into_any_element()
        } else {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(left_width)
                .right(right_width)
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(
                    v_flex()
                        .id("tab-sidebar-center")
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .min_w_0()
                                .overflow_hidden()
                                .child(content)
                                .child(self.render_hidden_sidebar_launcher(hidden, cx)),
                        )
                        .child(
                            div()
                                .relative()
                                .w_full()
                                .h(self.sidebar_bottom_height(&bottom, layout))
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(self.render_sidebar_dock(
                                    SidebarPlacement::Bottom,
                                    bottom,
                                    cx,
                                )),
                        ),
                )
                .into_any_element()
        };

        let mut root = gpui_component::ElementExt::on_prepaint(
            div()
                .id("tab-sidebar-root")
                .relative()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden(),
            {
                let container = cx.entity();
                move |bounds, _, cx| {
                    container.update(cx, |container, _| {
                        container.sidebar_bounds = bounds;
                    });
                }
            },
        );
        root = root.child(center);
        if !left.is_empty() {
            let left_width = self.sidebar_side_width(&left, layout);
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(left_width)
                    .overflow_hidden()
                    // 浮动 dock 会盖在标签内容上方。用 occlude 把下方内容
                    // 挡出命中栈即可阻止点击穿透；不能用 stop_propagation，
                    // 它会连带拦截窗口级文字选择处理器（TextSelection 在
                    // bubble 阶段才开始选区），导致侧边栏内 AI 输出无法选中。
                    .occlude()
                    .child(self.render_sidebar_dock(SidebarPlacement::Left, left, cx)),
            );
        }
        if !right.is_empty() {
            let right_width = self.sidebar_side_width(&right, layout);
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(right_width)
                    .overflow_hidden()
                    // 同左 dock：occlude 防穿透，同时放行窗口级文字选择。
                    .occlude()
                    .child(self.render_sidebar_dock(SidebarPlacement::Right, right, cx)),
            );
        }

        root.child(SidebarResizeEventHandler {
            container: cx.entity(),
        })
        .into_any_element()
    }

    pub fn render_tab_content(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_tab = if let Some(pinned) = self.active_pinned_tab() {
            Some(pinned)
        } else {
            let active_index = self.active_index;
            self.active_tab()
                .filter(|_| self.tab_is_visible(active_index))
        };
        let sidebar_panels = self.resolved_sidebar_panels(cx);
        let has_sidebar_layout = sidebar_panels
            .iter()
            .any(|panel| panel.visible || (!panel.visible && panel.contribution.policy.hideable));
        let active_view = active_tab.map(|tab| tab.content().view());
        let content_root = div()
            .id("tab-content")
            .debug_selector(|| "tab-content".to_owned())
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .items_stretch()
            .when(!has_sidebar_layout, |el| {
                el.child(Self::render_active_tab_view(active_view.clone()))
            })
            .when(has_sidebar_layout, |el| {
                let content = Self::render_active_tab_view(active_view);
                el.child(self.render_content_with_sidebars(content, cx))
            });

        // 外壳可只取 Tab 内容、把 Tab 栏放到另一行。此时必须保留原 Render
        // 的焦点、快捷键、绝对定位内容宿主和尺寸约束，不能只借一棵裸 View。
        let focus_handle = self.focus_handle(cx);
        let content_host = div()
            .id("tab-container-content-host")
            .track_focus(&focus_handle)
            .key_context(TAB_CONTAINER_CONTEXT)
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(
                v_flex()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .left_0()
                    .min_w_0()
                    .min_h_0()
                    .items_stretch()
                    .overflow_hidden()
                    .child(content_root),
            );
        self.with_tab_number_actions(content_host, cx)
    }

    fn with_tab_number_actions<E>(&self, element: E, cx: &mut Context<Self>) -> E
    where
        E: InteractiveElement,
    {
        element
            .on_action(cx.listener(|this, _: &SwitchToTab1, window, cx| {
                this.activate_tab_number(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab2, window, cx| {
                this.activate_tab_number(2, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab3, window, cx| {
                this.activate_tab_number(3, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab4, window, cx| {
                this.activate_tab_number(4, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab5, window, cx| {
                this.activate_tab_number(5, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab6, window, cx| {
                this.activate_tab_number(6, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab7, window, cx| {
                this.activate_tab_number(7, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab8, window, cx| {
                this.activate_tab_number(8, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab9, window, cx| {
                this.activate_tab_number(9, window, cx);
            }))
    }

    fn tab_switcher_entries(&self, cx: &App) -> Vec<TabSwitcherEntry> {
        let mut entries = Vec::with_capacity(self.pinned_tabs.len() + self.tabs.len());
        entries.extend(
            self.pinned_tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| TabSwitcherEntry {
                    index,
                    pinned: true,
                    title: tab.title(cx),
                    icon: tab.content().icon(cx),
                    source: tab.source().metadata_value().into(),
                    source_label: tab_source_label(&tab.source()),
                    group_name: self.group_name_for_tab(tab),
                    active: self.active_pinned_index == Some(index),
                }),
        );
        entries.extend(
            self.tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| TabSwitcherEntry {
                    index,
                    pinned: false,
                    title: tab.title(cx),
                    icon: tab.content().icon(cx),
                    source: tab.source().metadata_value().into(),
                    source_label: tab_source_label(&tab.source()),
                    group_name: self.group_name_for_tab(tab),
                    active: self.active_pinned_index.is_none() && index == self.active_index,
                }),
        );
        entries
    }

    pub fn open_tab_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.tab_switcher_entries(cx);
        if entries.is_empty() {
            return;
        }
        open_tab_switcher_dialog(
            cx.entity(),
            entries,
            self.tab_quick_open.is_some(),
            window,
            cx,
        );
    }

    fn render_group_header(
        &self,
        group_id: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(group) = self.group(&group_id).cloned() else {
            return div().into_any_element();
        };
        let view = cx.entity();
        let theme = cx.theme();
        let accent = tab_group_color(group.color, theme);
        let member_count = self
            .tabs
            .iter()
            .filter(|tab| {
                tab.group_id() == Some(group_id.as_str())
                    && self
                        .source_filter
                        .as_deref()
                        .is_none_or(|source| tab.source().metadata_value() == source)
            })
            .count();
        let renaming = self.renaming_group_id.as_deref() == Some(group_id.as_str());
        let rename_input = renaming.then(|| self.rename_input.clone()).flatten();
        let group_name = group.name.clone();
        let header_tooltip = group_name.clone();
        let collapsed = group.collapsed;
        let tab_item_height = one_ui::theme_geometry().layout.tab_item;
        let drop_group_id = group_id.clone();
        let toggle_group_id = group_id.clone();
        let view_for_menu = view.clone();

        h_flex()
            .id(SharedString::from(format!("tab-group-{group_id}")))
            .debug_selector(|| format!("tab-group-{group_id}"))
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .h(tab_item_height)
            .max_w(px(220.0))
            .when(renaming, |element| {
                element.w(TAB_RENAME_MIN_WIDTH).max_w(TAB_RENAME_MIN_WIDTH)
            })
            .px_2()
            .rounded(px(5.0))
            .border_1()
            .border_color(accent.opacity(0.55))
            .bg(accent.opacity(0.10))
            .tooltip(move |window, cx| Tooltip::new(header_tooltip.clone()).build(window, cx))
            .when(!renaming, |element| {
                element.on_click(cx.listener(move |this, _, window, cx| {
                    this.set_group_collapsed(&toggle_group_id, !collapsed, window, cx);
                }))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(8.0))
                    .rounded_full()
                    .bg(accent),
            )
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .with_size(IconSize::Default)
                .text_color(accent),
            )
            .child(match rename_input {
                Some(input) => div()
                    .debug_selector(|| "tab-group-rename-input".to_owned())
                    .flex_1()
                    .min_w_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Input::new(&input).small().w_full())
                    .into_any_element(),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(group_name)
                    .into_any_element(),
            })
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(member_count.to_string()),
            )
            .drag_over::<DragTab>(move |element, _, _, _| {
                element.border_color(accent).bg(accent.opacity(0.20))
            })
            .on_drop(cx.listener(move |this, drag: &DragTab, window, cx| {
                let target_group = drop_group_id.clone();
                if drag.is_external() {
                    if let Some(mut tab) = drag.take_external_tab(window, cx) {
                        tab.set_group_id(Some(target_group));
                        this.accept_external_tab_drop(tab, window, cx);
                    }
                    return;
                }
                let source = drag.source_pane.clone().unwrap_or_else(|| cx.entity());
                if source == cx.entity() {
                    this.assign_tab_to_group(drag.tab_index, Some(target_group), window, cx);
                    return;
                }
                let group_definition = this.group(&target_group).cloned();
                let moved =
                    source.update(cx, |source, cx| source.take_tab(drag.tab_index, window, cx));
                if let Some(mut tab) = moved {
                    this.ensure_group_definition(group_definition);
                    tab.set_group_id(Some(target_group));
                    this.insert_moved_tab(None, tab, window, cx);
                }
            }))
            .context_menu(move |menu, window, _cx| {
                let view = view_for_menu.clone();
                let view_for_persistence = view.clone();
                let group_id = group_id.clone();
                let rename_id = group_id.clone();
                let collapse_id = group_id.clone();
                let persistence_id = group_id.clone();
                let close_id = group_id.clone();
                let close_others_id = group_id.clone();
                let persistence = group.persistence;
                let menu = menu
                    .item(
                        PopupMenuItem::new(t!("TabGroup.rename").to_string())
                            .icon(IconName::Edit)
                            .on_click(window.listener_for(&view, move |this, _, window, cx| {
                                this.start_rename_group(&rename_id, window, cx);
                            })),
                    )
                    .item(
                        PopupMenuItem::new(if collapsed {
                            t!("TabGroup.expand").to_string()
                        } else {
                            t!("TabGroup.collapse").to_string()
                        })
                        .on_click(window.listener_for(
                            &view,
                            move |this, _, window, cx| {
                                this.set_group_collapsed(&collapse_id, !collapsed, window, cx);
                            },
                        )),
                    )
                    .separator();
                let menu = [
                    (TabGroupColor::Blue, t!("TabGroup.color_blue").to_string()),
                    (TabGroupColor::Green, t!("TabGroup.color_green").to_string()),
                    (
                        TabGroupColor::Yellow,
                        t!("TabGroup.color_yellow").to_string(),
                    ),
                    (
                        TabGroupColor::Purple,
                        t!("TabGroup.color_purple").to_string(),
                    ),
                    (TabGroupColor::Red, t!("TabGroup.color_red").to_string()),
                    (TabGroupColor::Gray, t!("TabGroup.color_gray").to_string()),
                ]
                .into_iter()
                .fold(menu, |menu, (color, label)| {
                    let view = view.clone();
                    let group_id = group_id.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            this.set_group_color(&group_id, color, cx);
                        });
                    }))
                });
                menu.separator()
                    .item(
                        PopupMenuItem::new(if persistence == TabGroupPersistence::Persistent {
                            t!("TabGroup.keep_for_session").to_string()
                        } else {
                            t!("TabGroup.keep_after_restart").to_string()
                        })
                        .on_click(move |_, _, cx| {
                            view_for_persistence.update(cx, |this, cx| {
                                this.set_group_persistence(
                                    &persistence_id,
                                    if persistence == TabGroupPersistence::Persistent {
                                        TabGroupPersistence::Session
                                    } else {
                                        TabGroupPersistence::Persistent
                                    },
                                    cx,
                                );
                            });
                        }),
                    )
                    .item(
                        PopupMenuItem::new(t!("TabGroup.close").to_string())
                            .icon(IconName::Close)
                            .on_click(window.listener_for(&view, move |this, _, window, cx| {
                                this.close_group(&close_id, window, cx).detach();
                            })),
                    )
                    .item(
                        PopupMenuItem::new(t!("TabGroup.close_others").to_string()).on_click(
                            window.listener_for(&view, move |this, _, window, cx| {
                                this.close_other_groups(&close_others_id, window, cx)
                                    .detach();
                            }),
                        ),
                    )
            })
            .into_any_element()
    }

    pub fn render_tab_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.entity();

        let theme = cx.theme();
        let tab_identity_palette = tab_identity_palette(theme);
        let bg_color = self.tab_bar_bg_color.unwrap_or(theme.tab_bar);
        let border_color = self.tab_bar_border_color.unwrap_or(theme.border);
        let active_tab_color = self.active_tab_bg_color.unwrap_or(theme.background);
        let hover_tab_color = self.inactive_tab_hover_color.unwrap_or(theme.list_hover);
        let inactive_tab_color = self
            .inactive_tab_bg_color
            .unwrap_or(gpui::transparent_black());
        // 活动页签的前景取主题专门给 tab 留的 active 前景（缺失时才回落到
        // foreground），它一定比 tab.foreground 亮；Navop Dark 里
        // tab.foreground 与 muted.foreground 同为 #98a3b3，若仍用它，
        // 选中页签的文字和非活动页签一模一样。
        let text_color = self.tab_text_color.unwrap_or(theme.tab_active_foreground);
        let inactive_text_color = theme.muted_foreground;
        let close_btn_color = self
            .tab_close_button_color
            .unwrap_or(theme.muted_foreground);
        let close_btn_hover_color = theme.secondary_hover;
        use crate::settings::TabLight;
        let settings = cx.try_global::<AppSettings>();
        let lights_enabled = settings.is_none_or(|s| s.tab_lights_enabled);
        let [running, approval, completed, failed, activity, info] =
            TabLight::ALL.map(|kind| kind.color(settings, theme));
        // 外壳可以覆盖非活动页签描边；没覆盖时沿用主题边框的淡描边。
        let inactive_tab_border_color = self
            .inactive_tab_border_color
            .unwrap_or(border_color.opacity(0.65));
        // 活动页签用选中描边色（list.active.border，主题里即 accent 蓝）勾一圈：
        // 与非活动页签同用中性 border 时，选中态只剩一两档底色亮度差，
        // 深色主题下几乎看不出哪个是当前页签。
        let active_tab_border_color = theme.list_active_border;
        let drag_border_color = theme.drag_border;
        let active_index = self.active_index;
        let mut left_padding = self.left_padding.unwrap_or(px(8.0));
        let pinned_tab_count = self.pinned_tabs.len();
        let navigation_sidebar_expanded = self.navigation_sidebar_expanded;
        let home_menu_expanded = self.home_menu_expanded;
        let workbench_nav = self.workbench_nav;
        let home_active = self.home_active;
        let on_home = self.on_home.clone();
        let titlebar_platform = self.titlebar_platform();
        let layout = one_ui::theme_geometry().layout;
        let tab_bar_height = layout.tab_bar;
        let tab_item_height = layout.tab_item;

        // macOS 红绿灯避让由当前窗口最左侧的实际导航持有者决定。
        // 主 Tab 栏不在窗口左上角时必须关闭 macos_titlebar_inset，不能随资源栏展开状态改变。
        let macos_titlebar_inset = self.macos_titlebar_inset;
        if titlebar_platform.is_macos && macos_titlebar_inset {
            left_padding = layout.macos_title_bar_content_padding;
        }

        // Window dragging is limited to explicit blank regions so tab drag remains independent.
        let is_linux = titlebar_platform.is_linux;
        let is_macos = titlebar_platform.is_macos;
        let is_client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        let show_window_controls = self.show_window_controls;
        let enable_titlebar_interactions = show_window_controls || is_macos;

        // 使用状态管理窗口拖动
        let drag_state = window.use_state(cx, |_, _| TabBarDragState { should_move: false });
        let left_window_drag_region = div()
            .id("tab-bar-window-drag-left")
            .flex_shrink_0()
            .h_full()
            .w(left_padding)
            .when(enable_titlebar_interactions, |this| {
                with_tab_bar_window_drag(this, &drag_state, window)
            })
            .when(enable_titlebar_interactions, |this| {
                this.when(is_linux, |this| {
                    this.on_double_click(|_, window, _| window.zoom_window())
                })
                .when(is_macos, |this| {
                    this.on_double_click(|_, window, _| window.titlebar_double_click())
                })
            })
            .when(show_window_controls, |this| {
                this.window_control_area(WindowControlArea::Drag)
            });
        let right_window_drag_region = div()
            .id("tab-bar-window-drag-right")
            .flex_1()
            .min_w_0()
            .h_full()
            .drag_over::<DragTab>(move |el, drag, _, _| {
                if drag.is_external() {
                    el.border_b_2().border_color(drag_border_color)
                } else {
                    el
                }
            })
            .on_drop(cx.listener(|this, drag: &DragTab, window, cx| {
                if let Some(tab) = drag.take_external_tab(window, cx) {
                    this.accept_external_tab_drop(tab, window, cx);
                }
            }))
            .when(enable_titlebar_interactions, |this| {
                with_tab_bar_window_drag(this, &drag_state, window)
            })
            .when(enable_titlebar_interactions, |this| {
                this.when(is_linux, |this| {
                    this.on_double_click(|_, window, _| window.zoom_window())
                })
                .when(is_macos, |this| {
                    this.on_double_click(|_, window, _| window.titlebar_double_click())
                })
            })
            .when(show_window_controls, |this| {
                this.window_control_area(WindowControlArea::Drag)
            });

        h_flex()
            .id("tab-bar")
            .debug_selector(|| "tab-bar".to_owned())
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .w_full()
            .min_w_0()
            .h(tab_bar_height)
            .flex_shrink_0()
            .self_stretch()
            .bg(bg_color)
            .items_center()
            .child(left_window_drag_region)
            .when(
                self.reserve_navigation_sidebar_toggle
                    || navigation_sidebar_expanded.is_some()
                    || home_menu_expanded.is_some()
                    || workbench_nav.is_some(),
                |this| {
                // 资源栏与主页应用菜单共用这个开关位：有主页菜单状态时优先表达菜单。
                let expanded = workbench_nav
                    .or(home_menu_expanded)
                    .or(navigation_sidebar_expanded)
                    .unwrap_or_default();
                this.child(
                    div()
                        .id("navigation-sidebar-toggle-boundary")
                        .debug_selector(|| "navigation-sidebar-toggle".to_owned())
                        // Keep the button's measured width when Home hides the control.
                        .when(
                            navigation_sidebar_expanded.is_none()
                                && home_menu_expanded.is_none()
                                && workbench_nav.is_none(),
                            |this| this.invisible(),
                        )
                        .flex_shrink_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .pl_3()
                        .pr_2()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new("navigation-sidebar-toggle")
                                .icon(if expanded {
                                    IconName::PanelLeftClose
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .ghost()
                                .small()
                                .tooltip(if expanded {
                                    t!("Sidebar.hide_navigation").to_string()
                                } else {
                                    t!("Sidebar.show_navigation").to_string()
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(expanded) = this.workbench_nav {
                                        let expanded = !expanded;
                                        this.workbench_nav = Some(expanded);
                                        cx.emit(TabContainerEvent::WorkbenchNavToggled {
                                            expanded,
                                        });
                                    } else if let Some(expanded) = this.home_menu_expanded {
                                        let expanded = !expanded;
                                        this.home_menu_expanded = Some(expanded);
                                        cx.emit(TabContainerEvent::HomeMenuToggled { expanded });
                                    } else {
                                        let expanded = !this
                                            .navigation_sidebar_expanded
                                            .unwrap_or_default();
                                        this.navigation_sidebar_expanded = Some(expanded);
                                        cx.emit(TabContainerEvent::NavigationSidebarToggled {
                                            expanded,
                                        });
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(on_home, |this, on_home| {
                let active = home_active.unwrap_or_default();
                this.child(
                    div()
                        .id("tab-bar-home-boundary")
                        .flex_shrink_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .px_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new("tab-bar-home")
                                .icon(IconName::Home)
                                .ghost()
                                .small()
                                .selected(active)
                                .tooltip(t!("Home.title").to_string())
                                .on_click(move |_, window, cx| (on_home)(window, cx)),
                        ),
                )
            })
            .children(
                self.pinned_tabs
                    .iter()
                    .enumerate()
                    .map(|(pinned_index, pinned)| {
                        let pinned_title = pinned.title(cx);
                        let show_title_tooltip = tab_shows_title_tooltip(false, &pinned_title);
                        let tooltip_title = pinned_title.clone();
                        let pinned_icon = pinned.content().icon(cx);
                        let pinned_connection_status = pinned.content().connection_status(cx);
                        let pinned_is_locked = pinned.content().is_locked(cx);
                        let is_pinned_active = self.active_pinned_index == Some(pinned_index);
                        let view_for_pinned = view.clone();
                        let top_padding = self.top_padding;
                        let display_number =
                            tab_display_number(ActiveTabSlot::Pinned(pinned_index), 0);
                        let tab_text_color = if is_pinned_active {
                            text_color
                        } else {
                            inactive_text_color
                        };

                        div()
                            .id(SharedString::from(format!("pinned-tab-{pinned_index}")))
                            .debug_selector(move || {
                                format!("tab-container.pinned-tab-{pinned_index}")
                            })
                            .flex()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .items_center()
                            .gap_2()
                            .h(tab_item_height)
                            .px_2p5()
                            .when(pinned_index + 1 < pinned_tab_count, |el| el.mr(px(5.0)))
                            .when_some(top_padding, |el, padding| el.mt(padding))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(inactive_tab_border_color)
                            .when(is_pinned_active, |el| {
                                el.bg(active_tab_color)
                                    .border_color(active_tab_border_color)
                            })
                            .when(!is_pinned_active, |el| {
                                el.hover(move |style| style.bg(hover_tab_color))
                                    .bg(inactive_tab_color)
                            })
                            .cursor_pointer()
                            .when(show_title_tooltip, |el| {
                                el.tooltip(move |window, cx| {
                                    Tooltip::new(tooltip_title.clone()).build(window, cx)
                                })
                            })
                            .on_click(move |_, window, cx| {
                                view_for_pinned.update(cx, |this, cx| {
                                    this.activate_pinned_tab_at(pinned_index, window, cx);
                                });
                            })
                            .child(render_tab_display_number(display_number, tab_text_color))
                            .text_color(tab_text_color)
                            .when_some(pinned_icon, |el, icon| {
                                el.child(div().flex_shrink_0().flex().items_center().child(icon))
                            })
                            .child(render_connection_status_badges(
                                pinned_connection_status,
                                pinned_is_locked,
                                &format!("pinned-status-{pinned_index}"),
                            ))
                            .child(render_tab_title(pinned_title, tab_text_color))
                    }),
            )
            .when(!self.pinned_tabs.is_empty(), |this| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .mx_1()
                        .when_some(self.top_padding, |el, padding| el.mt(padding))
                        .w(px(1.0))
                        .h(px(16.0))
                        .bg(border_color),
                )
            })
            .child(
                h_flex()
                    .id("tabs")
                    .debug_selector(|| "tabs".to_owned())
                    .flex_shrink_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .overflow_x_scroll()
                    .when_some(self.top_padding, |div, padding| div.pt(padding))
                    .pr_2()
                    .gap(px(5.0))
                    .track_scroll(&self.tab_bar_scroll_handle)
                    .drag_over::<DragTab>(move |el, drag, _, _| {
                        if drag.is_external() {
                            el.border_b_2().border_color(drag_border_color)
                        } else {
                            el
                        }
                    })
                    .on_drop(cx.listener(|this, drag: &DragTab, window, cx| {
                        if let Some(tab) = drag.take_external_tab(window, cx) {
                            this.accept_external_tab_drop(tab, window, cx);
                        }
                    }))
                    // Linux 客户端装饰模式下，右键显示窗口菜单
                    .when(
                        is_linux && is_client_decorated && show_window_controls,
                        |this| {
                            this.child(
                                div()
                                    .top_0()
                                    .left_0()
                                    .absolute()
                                    .size_full()
                                    .h_full()
                                    .on_mouse_down(MouseButton::Right, move |ev, window, _| {
                                        window.show_window_menu(ev.position)
                                    }),
                            )
                        },
                    )
                    .children(self.tab_bar_entries().into_iter().map(|entry| {
                        let idx = match entry {
                            TabBarEntry::Group(group_id) => {
                                return self.render_group_header(group_id, window, cx);
                            }
                            TabBarEntry::Tab(index) => index,
                        };
                        let tab = &self.tabs[idx];
                        let title = tab.title(cx);
                        let icon = tab.content().icon(cx);
                        let connection_status = tab.content().connection_status(cx);
                        let is_locked = tab.content().is_locked(cx);
                        let closeable = tab.content().closeable(cx);
                        let is_active = self.active_pinned_index.is_none() && idx == active_index;
                        let view_clone = view.clone();
                        let view_for_middle_close = view.clone();
                        let title_clone = title.clone();
                        let tab_max_width = self.get_tab_max_width(tab, cx);
                        let tab_id = tab.id();
                        let source_badge = tab_source_badge(&tab.source(), tab_id.as_ref(), cx);
                        let tab_attention = if is_active {
                            None
                        } else {
                            self.attention_tabs.get(tab_id.as_ref()).cloned()
                        };
                        let has_activity =
                            !is_active && tab_attention.is_none() && self.activity_tabs.contains(tab_id.as_ref());
                        let status = self.command_tabs.get(tab_id.as_ref());
                        let elapsed = status.and_then(TerminalStatus::elapsed);
                        let exit = status.and_then(|status| status.exit).filter(|_| !is_active);
                        let dot = match tab_attention.as_ref().map(|a| a.kind) {
                            _ if !lights_enabled => None,
                            Some(TabAttentionKind::Approval) => Some((approval, false)),
                            Some(TabAttentionKind::Completed) => Some((completed, false)),
                            Some(TabAttentionKind::Info) => Some((info, false)),
                            None if elapsed.is_some() => Some((running, true)),
                            None if exit == Some(0) => Some((completed, false)),
                            None if exit.is_some() => Some((failed, false)),
                            None => has_activity.then_some((activity, false)),
                        };
                        let display_number =
                            tab_display_number(ActiveTabSlot::Regular(idx), pinned_tab_count);
                        let rename_input_for_tab = self
                            .renaming_tab_id
                            .as_ref()
                            .filter(|renaming_id| *renaming_id == &tab_id)
                            .and_then(|_| self.rename_input.clone());
                        let (tab_min_width, tab_max_width) =
                            tab_width_bounds(tab_max_width, rename_input_for_tab.is_some());
                        let tooltip_base = tab.title_tooltip(cx);
                        let tooltip_text: SharedString = match &tab_attention {
                            Some(attention) => {
                                let summary = attention.tooltip_summary();
                                if summary.is_empty() {
                                    tooltip_base.clone()
                                } else if tooltip_base.trim().is_empty() {
                                    SharedString::from(summary)
                                } else {
                                    SharedString::from(format!("{tooltip_base}\n{summary}"))
                                }
                            }
                            None if elapsed.is_some() => format!("{tooltip_base} · ▶ {}s", elapsed.unwrap_or_default()).into(),
                            None if exit.is_some() => format!("{tooltip_base} · Exit {}", exit.unwrap_or_default()).into(),
                            None => tooltip_base,
                        };
                        let show_title_tooltip = tab_shows_title_tooltip(
                            rename_input_for_tab.is_some(),
                            &tooltip_text,
                        );
                        let keep_full_width = tab_keeps_full_width(
                            is_active,
                            rename_input_for_tab.is_some(),
                        );
                        let tab_text_color = if is_active {
                            text_color
                        } else {
                            inactive_text_color
                        };

                        div()
                            .id(idx)
                            .debug_selector(move || format!("tab-container.tab-{idx}"))
                            .flex()
                            .relative()
                            .when(keep_full_width, |el| el.flex_shrink_0())
                            .when(!keep_full_width, |el| el.flex_shrink_1())
                            .overflow_hidden()
                            .items_center()
                            .gap_2()
                            .h(tab_item_height)
                            .min_w(tab_min_width)
                            .max_w(tab_max_width)
                            .px_2p5()
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(inactive_tab_border_color)
                            .when(is_active, |el| {
                                el.bg(active_tab_color)
                                    .border_color(active_tab_border_color)
                            })
                            .when(!is_active, |el| {
                                el.hover(move |style| style.bg(hover_tab_color))
                                    .bg(inactive_tab_color)
                            })
                            .text_color(tab_text_color)
                            .when(show_title_tooltip, |el| {
                                el.tooltip(move |window, cx| {
                                    Tooltip::new(tooltip_text.clone()).build(window, cx)
                                })
                            })
                            .when_some(dot, |el, (color, pulse)| {
                                let indicator = div().absolute().top(px(5.0)).left(px(6.0))
                                    .size(px(8.0)).rounded_full();
                                if pulse {
                                    el.child(indicator.bg(color).with_animation(
                                        SharedString::from(format!("tab-pulse-{tab_id}")),
                                        Animation::new(std::time::Duration::from_secs(3)).repeat(),
                                        |dot, delta| dot.opacity(0.7 + 0.3 * (delta * std::f32::consts::TAU).cos()),
                                    ))
                                } else {
                                    el.child(indicator.bg(color))
                                }
                            })
                            .map(|el| {
                                el.cursor_grab()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        move |_evt, window: &mut Window, cx| {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                        },
                                    )
                                    .on_mouse_move(move |_evt, window: &mut Window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_drag(
                                        DragTab::new(idx, title.clone())
                                            .with_source_pane(view.clone()),
                                        |drag, _, window, cx| {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                            cx.new(|_| drag.clone())
                                        },
                                    )
                                    .drag_over::<DragTab>(move |el, _, _, _cx| {
                                        el.border_l_2().border_color(drag_border_color)
                                    })
                                    .on_drop(cx.listener(
                                        move |this, drag: &DragTab, window, cx| {
                                            if drag.is_external() {
                                                if let Some(mut tab) =
                                                    drag.take_external_tab(window, cx)
                                                {
                                                    let target_group = this
                                                        .tabs
                                                        .get(idx)
                                                        .and_then(|tab| tab.group_id().map(str::to_owned));
                                                    tab.set_group_id(target_group);
                                                    this.accept_external_tab_drop(
                                                        tab, window, cx,
                                                    );
                                                }
                                                return;
                                            }
                                            let from_idx = drag.tab_index;
                                            let to_idx = idx;
                                            let source = drag
                                                .source_pane
                                                .clone()
                                                .unwrap_or_else(|| cx.entity());

                                            if source != cx.entity() {
                                                let target_group = this
                                                    .tabs
                                                    .get(to_idx)
                                                    .and_then(|tab| tab.group_id().map(str::to_owned));
                                                let group_definition = target_group.as_ref().and_then(|id| {
                                                    this.group(id).cloned()
                                                });
                                                let moved = source.update(cx, |source, cx| {
                                                    source.take_tab(from_idx, window, cx)
                                                });
                                                if let Some(mut tab) = moved {
                                                    tab.set_group_id(target_group);
                                                    if let Some(target_content) = this
                                                        .tabs
                                                        .get(to_idx)
                                                        .map(|t| t.content().clone())
                                                    {
                                                        match target_content
                                                            .try_merge_tab_as_split(
                                                                tab, window, cx,
                                                            ) {
                                                            Ok(()) => {
                                                                this.set_active_index(
                                                                    to_idx, window, cx,
                                                                );
                                                                cx.emit(
                                                                    TabContainerEvent::LayoutChanged,
                                                                );
                                                                cx.notify();
                                                                return;
                                                            }
                                                            Err(returned_tab) => {
                                                                this.ensure_group_definition(group_definition.clone());
                                                                this.insert_moved_tab(
                                                                    Some(to_idx),
                                                                    returned_tab,
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        }
                                                    } else {
                                                        this.ensure_group_definition(group_definition);
                                                        this.insert_moved_tab(
                                                            Some(to_idx),
                                                            tab,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                }
                                            } else if from_idx != to_idx {
                                                let merge_preferred = this.tabs.get(to_idx).is_some_and(
                                                    |tab| tab.content().merge_on_tab_drop(cx),
                                                );
                                                if merge_preferred
                                                    && this.try_merge_same_container_tab_drop(
                                                        from_idx, to_idx, window, cx,
                                                    )
                                                {
                                                    return;
                                                }
                                                let target_group = this
                                                    .tabs
                                                    .get(to_idx)
                                                    .and_then(|tab| tab.group_id().map(str::to_owned));
                                                this.tabs[from_idx].set_group_id(target_group);
                                                this.remove_empty_groups();
                                                this.move_tab(from_idx, to_idx, cx);
                                                this.set_active_index(to_idx, window, cx);
                                            } else {
                                                this.set_active_index(to_idx, window, cx);
                                            }
                                        },
                                    ))
                            })
                            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                                window.prevent_default();
                                this.set_active_index(idx, window, cx);
                                if event.click_count() == 2 {
                                    this.handle_tab_double_click(idx, window, cx);
                                }
                            }))
                            // 中键关闭沿用浏览器惯例：悬停标签任意位置即可关闭，不必对准 ×。
                            // closeable / locked 判断交给 close_tab 自身，避免渲染层重复一套守卫。
                            .on_mouse_down(MouseButton::Middle, move |_evt, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                view_for_middle_close.update(cx, |this, cx| {
                                    this.close_tab(idx, window, cx).detach();
                                });
                            })
                            .child(render_tab_display_number(display_number, tab_text_color))
                            .when_some(icon, |el, icon| {
                                el.child(render_tab_icon(
                                    icon,
                                    tab_id.as_ref(),
                                    is_active,
                                    &tab_identity_palette,
                                ))
                            })
                            .when_some(source_badge, |element, badge| element.child(badge))
                            .child(render_connection_status_badges(
                                connection_status,
                                is_locked,
                                &format!("tab-status-{idx}"),
                            ))
                            .child(match rename_input_for_tab {
                                Some(input) => div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&input).small().w_full())
                                    .into_any_element(),
                                None => render_tab_title(title_clone, tab_text_color)})
                            .when(closeable && !is_locked, |el| {
                                let view_clone = view_clone.clone();
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(16.0))
                                        .h(px(16.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(2.0))
                                        .cursor_pointer()
                                        .text_color(close_btn_color)
                                        .hover(move |style| {
                                            style.bg(close_btn_hover_color).text_color(text_color)
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            move |_event, window, cx| {
                                                cx.stop_propagation();
                                                view_clone.update(cx, |this, cx| {
                                                    this.close_tab(idx, window, cx).detach();
                                                });
                                            },
                                        )
                                        .child("×"),
                                )
                            })
                            .context_menu(move |menu, window, cx| {
                                let view_for_menu = view_clone.clone();
                                let tab_count = view_for_menu.read(cx).tabs.len();
                                let has_tabs_left = idx > 0;
                                let has_tabs_right = idx < tab_count - 1;
                                let can_rename = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().can_rename(cx))
                                    .unwrap_or(false);
                                let can_duplicate = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().can_duplicate(cx))
                                    .unwrap_or(false);
                                let can_open_sftp = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().can_open_sftp(cx))
                                    .unwrap_or(false);
                                let can_disconnect = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().can_disconnect(cx))
                                    .unwrap_or(false);
                                let closeable = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().closeable(cx))
                                    .unwrap_or(false);
                                let terminal_split_supported =
                                    view_for_menu.read(cx).tabs.get(idx).is_some_and(|tab| {
                                        tab.content().content_key(cx) == "Terminal"
                                    });
                                let lockable = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().lockable(cx))
                                    .unwrap_or(false);
                                let locked = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(|tab| tab.content().is_locked(cx))
                                    .unwrap_or(false);
                                let has_disconnected = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .iter()
                                    .any(|tab| tab.content().is_disconnected(cx));
                                let copy_label = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .and_then(|tab| tab.content().copy_label(cx));
                                let source = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .map(TabItem::source)
                                    .unwrap_or_default();
                                let source_for_close = source.clone();
                                let has_source_actions = matches!(
                                    source.kind(),
                                    TabSourceKind::Agent | TabSourceKind::PublicMcp
                                );
                                let source_value = source.metadata_value();
                                let source_is_filtered = view_for_menu
                                    .read(cx)
                                    .source_filter()
                                    == Some(source_value.as_str());
                                let source_group = view_for_menu
                                    .read(cx)
                                    .tabs
                                    .get(idx)
                                    .and_then(|tab| tab.group_id().map(str::to_owned));

                                menu.item(
                                    PopupMenuItem::new(t!("TabContextMenu.rename_tab").to_string())
                                        .disabled(!can_rename)
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.start_rename_tab(idx, window, cx);
                                            },
                                        )),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        t!("TabContextMenu.duplicate_tab").to_string(),
                                    )
                                    .disabled(!can_duplicate)
                                    .on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.duplicate_tab(idx, window, cx);
                                            },
                                        ),
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(t!("TabContextMenu.new_group").to_string())
                                        .icon(IconName::Plus)
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                if let Some(group_id) =
                                                    this.create_group_from_tab(idx, cx)
                                                {
                                                    this.start_rename_group(&group_id, window, cx);
                                                }
                                            },
                                        )),
                                )
                                .map(|menu| {
                                    if source_group.is_none() {
                                        return menu;
                                    }
                                    menu.item(
                                        PopupMenuItem::new(
                                            t!("TabContextMenu.remove_from_group").to_string(),
                                        )
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.assign_tab_to_group(idx, None, window, cx);
                                            },
                                        )),
                                    )
                                })
                                .map(|menu| {
                                    if !has_source_actions {
                                        return menu;
                                    }
                                    menu.item(
                                        PopupMenuItem::new(if source_is_filtered {
                                            t!("TabContextMenu.show_all_sources").to_string()
                                        } else {
                                            t!("TabContextMenu.filter_source").to_string()
                                        })
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.set_source_filter(
                                                    if source_is_filtered {
                                                        None
                                                    } else {
                                                        Some(source_value.clone())
                                                    },
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )),
                                    )
                                    .item(
                                        PopupMenuItem::new(
                                            t!("TabContextMenu.close_same_source").to_string(),
                                        )
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_tabs_by_source(
                                                    &source_for_close,
                                                    window,
                                                    cx,
                                                )
                                                .detach();
                                            },
                                        )),
                                    )
                                })
                                .separator()
                                .map(|menu| {
                                    if !can_open_sftp {
                                        return menu;
                                    }
                                    menu.item(
                                        PopupMenuItem::new(
                                            t!("TabContextMenu.open_sftp").to_string(),
                                        )
                                        .icon(IconName::FolderOpen)
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.open_sftp_tab(idx, window, cx);
                                            },
                                        )),
                                    )
                                })
                                .map(|menu| {
                                    if !can_disconnect {
                                        return menu;
                                    }
                                    menu.item(
                                        PopupMenuItem::new(
                                            t!("TabContextMenu.disconnect_session").to_string(),
                                        )
                                        .icon(IconName::StatusDisconnected)
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, _window, cx| {
                                                this.disconnect_tab(idx, cx);
                                            },
                                        )),
                                    )
                                })
                                .map(|menu| match copy_label {
                                    Some(label) => menu.item(
                                        PopupMenuItem::new(t!("TabContextMenu.copy_label", label = label.as_str()).to_string())
                                            .icon(IconName::Copy)
                                            .on_click(move |_, window, cx| {
                                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(label.clone()));
                                                window.push_notification(
                                                    gpui_component::notification::Notification::success(
                                                        t!("TabContextMenu.copy_label_success").to_string(),
                                                    )
                                                    .autohide(true),
                                                    cx,
                                                );
                                            }),
                                    ),
                                    None => menu})
                                .map(|menu| {
                                    if !lockable {
                                        return menu;
                                    }
                                    let label = if locked {
                                        t!("TabContextMenu.unlock_session")
                                    } else {
                                        t!("TabContextMenu.lock_session")
                                    };
                                    menu.separator().item(
                                        PopupMenuItem::new(label.to_string()).on_click(
                                            window.listener_for(
                                                &view_for_menu,
                                                move |this, _, window, cx| {
                                                    if locked {
                                                        this.start_unlock_session(idx, window, cx);
                                                    } else {
                                                        this.start_lock_session(idx, window, cx);
                                                    }
                                                },
                                            ),
                                        ),
                                    )
                                })
                                .item(
                                    PopupMenuItem::new(t!("TabContextMenu.close_tab").to_string())
                                        .disabled(!closeable)
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_tab(idx, window, cx).detach();
                                            },
                                        )),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        t!("TabContextMenu.close_all_tabs").to_string(),
                                    )
                                    .on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_all_tabs(window, cx).detach();
                                            },
                                        ),
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        t!("TabContextMenu.close_other_tabs").to_string(),
                                    )
                                    .disabled(tab_count <= 1)
                                    .on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_other_tabs(idx, window, cx).detach();
                                            },
                                        ),
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        t!("TabContextMenu.close_tabs_to_left").to_string(),
                                    )
                                    .disabled(!has_tabs_left)
                                    .on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_tabs_to_left(idx, window, cx).detach();
                                            },
                                        ),
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        t!("TabContextMenu.close_tabs_to_right").to_string(),
                                    )
                                    .disabled(!has_tabs_right)
                                    .on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_tabs_to_right(idx, window, cx).detach();
                                            },
                                        ),
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new(
                                        t!("TabContextMenu.close_disconnected_tabs").to_string(),
                                    )
                                    .disabled(!has_disconnected)
                                    .on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, window, cx| {
                                                this.close_disconnected_tabs(window, cx).detach();
                                            },
                                        ),
                                    ),
                                )
                                .separator()
                                .map(|menu| {
                                    crate::tab_split_help::TerminalSplitHelp::new(
                                        terminal_split_supported,
                                    )
                                    .append(menu, window, cx)
                                })
                            })
                            .into_any_element()
                    }))
                    .map(|tabs| {
                        h_flex()
                            .id("tab-scroll-boundary")
                            .debug_selector(|| "tab-scroll-boundary".to_owned())
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .overflow_hidden()
                            .child(tabs)
                            .child(right_window_drag_region.overflow_hidden().when_some(self.on_add_tab.clone(), |this, on_add_tab| {
                                this.child(div().w(px(32.0)).h_full().flex().items_center().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(
                                    Button::new("tab-bar-add-trailing")
                                        .icon(IconName::Plus)
                                        .ghost()
                                        .small()
                                        .tooltip(t!("Home.open_connection").to_string())
                                        .on_click(move |_, window, cx| on_add_tab(window, cx)),
                                ))
                            }))
                    }),
            )
            .child(
                div()
                    .id("tab-bar-actions-drag")
                    .debug_selector(|| "tab-bar-actions-drag".to_owned())
                    .w(px(16.0))
                    .h_full()
                    .flex_shrink_0()
                    .when(enable_titlebar_interactions, |this| {
                        with_tab_bar_window_drag(this, &drag_state, window)
                    })
                    .when(enable_titlebar_interactions, |this| {
                        this.when(is_linux, |this| {
                            this.on_double_click(|_, window, _| window.zoom_window())
                        })
                        .when(is_macos, |this| {
                            this.on_double_click(|_, window, _| window.titlebar_double_click())
                        })
                    })
                    .when(show_window_controls, |this| {
                        this.window_control_area(WindowControlArea::Drag)
                    }),
            )
            .child(
                Button::new("tab-dropdown-btn")
                    .debug_selector(|| "tab-dropdown-btn".to_owned())
                    .flex_shrink_0()
                    .icon(IconName::ChevronDown)
                    .ghost()
                    .compact()
                    .tooltip(t!("TabSwitcher.show_all").to_string())
                    .disabled(self.pinned_tabs.is_empty() && self.tabs.is_empty())
                    .on_click({
                        let view = view.clone();
                        move |_, window, cx| {
                            view.update(cx, |this, cx| {
                                this.open_tab_switcher(window, cx);
                            });
                        }
                    }),
            )
            .when(self.show_background_task_panel, |this| {
                this.child(
                    div()
                        .id("background-task-entry")
                        .debug_selector(|| "background-task-entry".to_owned())
                        .flex_shrink_0()
                        .child(self.background_task_panel.clone()),
                )
            })
            .when_some(self.on_settings.clone(), |this, on_settings| {
                this.child(
                    div()
                        .id("tab-bar-settings-entry")
                        .debug_selector(|| "tab-bar-settings-entry".to_owned())
                        .flex_shrink_0()
                        .child(
                            Button::new("tab-bar-settings")
                                .icon(IconName::Settings)
                                .ghost()
                                .compact()
                                .tooltip(t!("Common.settings").to_string())
                                .on_click(move |_, window, cx| (on_settings)(window, cx)),
                        ),
                )
            })
            .when_some(self.on_github.clone(), |this, on_github| {
                this.child(
                    div()
                        .id("tab-bar-github-entry")
                        .debug_selector(|| "tab-bar-github-entry".to_owned())
                        .flex_shrink_0()
                        .child(
                            Button::new("tab-bar-github")
                                .icon(IconName::GitHub)
                                .ghost()
                                .compact()
                                .tooltip(t!("Common.github").to_string())
                                .on_click(move |_, window, cx| (on_github)(window, cx)),
                        ),
                )
            })
            .when(
                !titlebar_platform.is_macos && self.show_window_controls,
                |el| el.child(self.render_window_controls(window, cx)),
            )
    }

    fn render_window_controls(&self, window: &mut Window, cx: &App) -> impl IntoElement {
        let titlebar_platform = self.titlebar_platform();
        let is_linux = titlebar_platform.is_linux;
        let is_windows = titlebar_platform.is_windows;
        let is_maximized = window.is_maximized();

        h_flex()
            .id("window-controls")
            .debug_selector(|| "window-controls".to_owned())
            .items_center()
            .flex_shrink_0()
            .h_full()
            .when_some(self.on_toggle_always_on_top.clone(), |el, on_toggle| {
                let is_active = self
                    .is_always_on_top
                    .as_ref()
                    .map(|probe| probe())
                    .unwrap_or(false);
                el.child(self.render_always_on_top_button(on_toggle, is_active, cx))
            })
            .child(self.render_control_button(
                "minimize",
                IconName::WindowMinimize,
                WindowControlArea::Min,
                is_linux,
                is_windows,
                false,
                None,
                cx,
            ))
            .child(self.render_control_button(
                if is_maximized { "restore" } else { "maximize" },
                if is_maximized {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                },
                WindowControlArea::Max,
                is_linux,
                is_windows,
                false,
                None,
                cx,
            ))
            .child(self.render_control_button(
                "close",
                IconName::WindowClose,
                WindowControlArea::Close,
                is_linux,
                is_windows,
                true,
                self.on_close_window.clone(),
                cx,
            ))
    }

    fn render_control_button(
        &self,
        id: &'static str,
        icon: IconName,
        control_area: WindowControlArea,
        is_linux: bool,
        is_windows: bool,
        is_close: bool,
        on_close_window: Option<Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>>,
        cx: &App,
    ) -> impl IntoElement {
        let foreground = cx.theme().foreground;
        let hover_background = if is_close {
            cx.theme().danger
        } else {
            cx.theme().secondary_hover
        };
        let active_background = if is_close {
            cx.theme().danger_active
        } else {
            cx.theme().secondary_active
        };
        let hover_foreground = if is_close {
            cx.theme().danger_foreground
        } else {
            foreground
        };
        let control_width = one_ui::theme_geometry().layout.window_control_width;

        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex()
            .w(control_width)
            .h_full()
            .flex_shrink_0()
            .justify_center()
            .content_center()
            .items_center()
            .text_color(foreground)
            .hover(move |style| style.bg(hover_background).text_color(hover_foreground))
            .active(move |style| style.bg(active_background).text_color(hover_foreground))
            .when(is_windows, move |this| {
                // Windows 依赖系统原生标题栏控件行为：
                // 先截断后方较大的 Drag hitbox，再声明原生 control area。
                // 否则 GPUI 的 Windows hit-test 会让先注册的 Drag 抢占
                // Min/Max/Close，进而把按钮交互误判成标题栏拖动或还原。
                this.occlude().window_control_area(control_area)
            })
            .when(is_linux, move |this| {
                this.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    match control_area {
                        WindowControlArea::Min => window.minimize_window(),
                        WindowControlArea::Max => window.zoom_window(),
                        WindowControlArea::Close => {
                            if let Some(on_close_window) = on_close_window.clone() {
                                on_close_window(window, cx);
                            } else {
                                window.remove_window();
                            }
                        }
                        _ => {}
                    }
                })
            })
            // Caption assets contain fixed black fills; tint them with the button's theme color.
            .child(Icon::new(icon).mono().with_size(Size::Small))
    }

    /// 渲染窗口置顶按钮，位于最小化按钮左侧。
    /// 该按钮不声明系统窗口控制区，点击时由上层注入的回调完成切换。
    fn render_always_on_top_button(
        &self,
        on_toggle: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
        is_active: bool,
        cx: &App,
    ) -> impl IntoElement {
        let icon_color: gpui::Hsla = if is_active {
            cx.theme().primary
        } else {
            cx.theme().foreground
        };
        let background = if is_active {
            cx.theme()
                .primary
                .opacity(one_ui::theme_geometry().opacity.subtle)
        } else {
            gpui::transparent_black()
        };
        let hover_background = cx.theme().secondary_hover;
        let active_background = cx.theme().secondary_active;
        let control_width = one_ui::theme_geometry().layout.window_control_width;

        div()
            .id("always-on-top")
            .debug_selector(|| "always-on-top".to_owned())
            .flex()
            .w(control_width)
            .h_full()
            .flex_shrink_0()
            .justify_center()
            .content_center()
            .items_center()
            .bg(background)
            .text_color(icon_color)
            .hover(move |style| style.bg(hover_background).text_color(icon_color))
            .active(move |style| style.bg(active_background).text_color(icon_color))
            .tooltip(|window, cx| {
                Tooltip::new(t!("Window.always_on_top").to_string()).build(window, cx)
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_toggle(window, cx);
            })
            .child(Icon::new(IconName::Pin).with_size(Size::Small))
    }
}

fn normalize_sidebar_placement(
    requested: SidebarPlacement,
    policy: SidebarPanelPolicy,
) -> SidebarPlacement {
    if policy.allowed_placements.contains(requested) {
        return requested;
    }
    if policy.allowed_placements.right {
        SidebarPlacement::Right
    } else if policy.allowed_placements.left {
        SidebarPlacement::Left
    } else {
        SidebarPlacement::Bottom
    }
}

struct SidebarResizeEventHandler {
    container: Entity<TabContainer>,
}

impl IntoElement for SidebarResizeEventHandler {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SidebarResizeEventHandler {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (window.request_layout(Style::default(), None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.on_mouse_event({
            let container = self.container.clone();
            let resizing = container.read(cx).sidebar_resizing.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if resizing.is_none() || !phase.bubble() {
                    return;
                }
                container.update(cx, |container, cx| {
                    container.resize_sidebar_panel(event.position, window, cx);
                });
            }
        });

        window.on_mouse_event({
            let container = self.container.clone();
            move |_: &MouseUpEvent, phase, window, cx| {
                if phase.bubble() {
                    container.update(cx, |container, cx| {
                        container.finish_sidebar_resize(window, cx);
                    });
                }
            }
        });
    }
}

impl Focusable for TabContainer {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TabContainer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus_handle = self.focus_handle(cx);
        let tab_bar_height = one_ui::theme_geometry().layout.tab_bar;
        let has_tabs = !self.pinned_tabs.is_empty() || !self.tabs.is_empty();
        let show_tab_bar = has_tabs || self.show_tab_bar_when_empty;

        div()
            .id("tab-container")
            .debug_selector(|| "tab-container".to_owned())
            .track_focus(&focus_handle)
            .key_context(TAB_CONTAINER_CONTEXT)
            .on_action(cx.listener(|this, _: &SwitchToTab1, window, cx| {
                this.activate_tab_number(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab2, window, cx| {
                this.activate_tab_number(2, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab3, window, cx| {
                this.activate_tab_number(3, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab4, window, cx| {
                this.activate_tab_number(4, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab5, window, cx| {
                this.activate_tab_number(5, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab6, window, cx| {
                this.activate_tab_number(6, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab7, window, cx| {
                this.activate_tab_number(7, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab8, window, cx| {
                this.activate_tab_number(8, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToTab9, window, cx| {
                this.activate_tab_number(9, window, cx);
            }))
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(show_tab_bar, |this| {
                this.child(self.render_tab_bar(window, cx))
            })
            .when(self.show_tab_content, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(if show_tab_bar {
                            tab_bar_height
                        } else {
                            px(0.0)
                        })
                        .right_0()
                        .bottom_0()
                        .left_0()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(self.render_tab_content(window, cx)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tab_navigation::ActiveTabSlot;
    use gpui::{
        ObjectFit, RenderImage, StyledImage, TestAppContext, VisualTestContext, WindowBounds,
        WindowOptions, img, size,
    };
    use gpui_component::{Root, Theme, h_flex};
    use image::{ImageBuffer, Rgba};
    use std::sync::Mutex;

    struct TestTab {
        title: SharedString,
        focus_handle: FocusHandle,
        frame: Option<Arc<RenderImage>>,
        status: Option<SharedString>,
        lifecycle: Option<Arc<Mutex<Vec<String>>>>,
        presentation_obscured: bool,
        closeable: bool,
        close_result: bool,
    }

    impl TestTab {
        fn new(title: &'static str, cx: &mut Context<Self>) -> Self {
            Self {
                title: title.into(),
                focus_handle: cx.focus_handle(),
                frame: None,
                status: None,
                lifecycle: None,
                presentation_obscured: false,
                closeable: true,
                close_result: true,
            }
        }

        fn uncloseable(title: &'static str, cx: &mut Context<Self>) -> Self {
            Self {
                closeable: false,
                ..Self::new(title, cx)
            }
        }

        fn refusing_close(title: &'static str, cx: &mut Context<Self>) -> Self {
            Self {
                close_result: false,
                ..Self::new(title, cx)
            }
        }

        fn with_status(
            title: &'static str,
            status: impl Into<SharedString>,
            cx: &mut Context<Self>,
        ) -> Self {
            Self {
                title: title.into(),
                focus_handle: cx.focus_handle(),
                frame: None,
                status: Some(status.into()),
                lifecycle: None,
                presentation_obscured: false,
                closeable: true,
                close_result: true,
            }
        }

        fn with_lifecycle(
            title: &'static str,
            lifecycle: Arc<Mutex<Vec<String>>>,
            cx: &mut Context<Self>,
        ) -> Self {
            Self {
                title: title.into(),
                focus_handle: cx.focus_handle(),
                frame: None,
                status: None,
                lifecycle: Some(lifecycle),
                presentation_obscured: false,
                closeable: true,
                close_result: true,
            }
        }

        fn set_frame(&mut self, frame: Arc<RenderImage>, cx: &mut Context<Self>) {
            self.frame = Some(frame);
            cx.notify();
        }

        fn set_reconnecting(&mut self, cx: &mut Context<Self>) {
            self.status = Some("reconnecting".into());
            cx.notify();
        }

        fn set_connected(&mut self, cx: &mut Context<Self>) {
            self.status = None;
            cx.notify();
        }

        fn change_source(&mut self, from: &str, cx: &mut Context<Self>) {
            cx.emit(TabContentEvent::SourceChanged { from: from.into() });
        }
    }

    impl EventEmitter<TabContentEvent> for TestTab {}

    impl Focusable for TestTab {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for TestTab {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("test-tab-root")
                .debug_selector(|| "test-tab-root".to_owned())
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .when_some(self.frame.clone(), |root, frame| {
                    root.child(
                        img(frame)
                            .id("test-rdp-frame")
                            .debug_selector(|| "test-rdp-frame".to_owned())
                            .size_full()
                            .min_w_0()
                            .min_h_0()
                            .object_fit(ObjectFit::Fill),
                    )
                })
                .when(self.frame.is_none(), |root| {
                    root.when_some(self.status.clone(), |root, status| {
                        root.child(
                            div()
                                .id("test-rdp-status")
                                .debug_selector(|| "test-rdp-status".to_owned())
                                .px_4()
                                .py_2()
                                .whitespace_nowrap()
                                .child(status),
                        )
                    })
                })
        }
    }

    impl TabContent for TestTab {
        fn content_key(&self) -> &'static str {
            "TestTab"
        }

        fn title(&self, _cx: &App) -> SharedString {
            self.title.clone()
        }

        fn closeable(&self, _cx: &App) -> bool {
            self.closeable
        }

        fn try_close(
            &mut self,
            _tab_id: &str,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Task<bool> {
            Task::ready(self.close_result)
        }

        fn on_activate(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
            if let Some(lifecycle) = &self.lifecycle {
                lifecycle
                    .lock()
                    .expect("lifecycle lock")
                    .push(format!("activate:{}", self.title));
            }
        }

        fn on_deactivate(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
            if let Some(lifecycle) = &self.lifecycle {
                lifecycle
                    .lock()
                    .expect("lifecycle lock")
                    .push(format!("deactivate:{}", self.title));
            }
        }

        fn set_presentation_obscured(&mut self, obscured: bool, _cx: &mut Context<Self>) {
            if self.presentation_obscured == obscured {
                return;
            }
            self.presentation_obscured = obscured;
            if let Some(lifecycle) = &self.lifecycle {
                lifecycle
                    .lock()
                    .expect("lifecycle lock")
                    .push(format!("obscured:{obscured}:{}", self.title));
            }
        }
    }

    struct TestWindow {
        tab_container: Entity<TabContainer>,
    }

    struct SplitTabWindow {
        tab_container: Entity<TabContainer>,
        show_resource: bool,
    }

    impl Render for SplitTabWindow {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (tab_bar, tab_content) = self.tab_container.update(cx, |tabs, cx| {
                (
                    tabs.render_tab_bar(window, cx).into_any_element(),
                    tabs.render_tab_content(window, cx).into_any_element(),
                )
            });
            v_flex()
                .size_full()
                .child(
                    div()
                        .id("split-tab-bar-slot")
                        .debug_selector(|| "split-tab-bar-slot".to_owned())
                        .h(one_ui::theme_geometry().layout.tab_bar)
                        .w_full()
                        .flex_shrink_0()
                        .child(tab_bar),
                )
                .child(
                    h_flex()
                        .id("split-tab-body-slot")
                        .debug_selector(|| "split-tab-body-slot".to_owned())
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .when(self.show_resource, |this| {
                            this.child(div().w(px(260.)).h_full().flex_shrink_0())
                        })
                        .child(
                            div()
                                .id("split-tab-content-slot")
                                .debug_selector(|| "split-tab-content-slot".to_owned())
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .h_full()
                                .child(tab_content),
                        ),
                )
        }
    }

    impl Render for TestWindow {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("test-window-root")
                .debug_selector(|| "test-window-root".to_owned())
                .size_full()
                .relative()
                .child(
                    h_flex()
                        .id("test-window-layout")
                        .debug_selector(|| "test-window-layout".to_owned())
                        .size_full()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .id("test-navigation-sidebar")
                                .debug_selector(|| "test-navigation-sidebar".to_owned())
                                .h_full()
                                .w(px(220.0))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .id("test-main-slot")
                                .debug_selector(|| "test-main-slot".to_owned())
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .child(self.tab_container.clone()),
                        ),
                )
        }
    }

    fn rdp_sized_test_frame(width: u32, height: u32) -> Arc<RenderImage> {
        let image = ImageBuffer::from_pixel(width, height, Rgba([0x44, 0x44, 0x44, 0xff]));
        Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(
            image::Frame::new(image),
            1,
        )))
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct WindowChromeBounds {
        window_root: Bounds<Pixels>,
        window_layout: Bounds<Pixels>,
        navigation_sidebar: Bounds<Pixels>,
        main_slot: Bounds<Pixels>,
        tab_bar: Bounds<Pixels>,
        tab_scroll_boundary: Bounds<Pixels>,
        tab_dropdown: Bounds<Pixels>,
        window_controls: Bounds<Pixels>,
        always_on_top: Bounds<Pixels>,
        minimize: Bounds<Pixels>,
        maximize: Bounds<Pixels>,
        close: Bounds<Pixels>,
        tab_content: Bounds<Pixels>,
        tab_root: Bounds<Pixels>,
    }

    fn window_chrome_bounds(cx: &mut VisualTestContext) -> WindowChromeBounds {
        WindowChromeBounds {
            window_root: cx.debug_bounds("test-window-root").expect("window root"),
            window_layout: cx
                .debug_bounds("test-window-layout")
                .expect("window layout"),
            navigation_sidebar: cx
                .debug_bounds("test-navigation-sidebar")
                .expect("navigation sidebar"),
            main_slot: cx.debug_bounds("test-main-slot").expect("main slot"),
            tab_bar: cx.debug_bounds("tab-bar").expect("tab bar"),
            tab_scroll_boundary: cx
                .debug_bounds("tab-scroll-boundary")
                .expect("tab scroll boundary"),
            tab_dropdown: cx
                .debug_bounds("tab-dropdown-btn")
                .expect("tab dropdown button"),
            window_controls: cx
                .debug_bounds("window-controls")
                .expect("Windows controls"),
            always_on_top: cx.debug_bounds("always-on-top").expect("pin button"),
            minimize: cx.debug_bounds("minimize").expect("minimize button"),
            maximize: cx.debug_bounds("maximize").expect("maximize button"),
            close: cx.debug_bounds("close").expect("close button"),
            tab_content: cx.debug_bounds("tab-content").expect("tab content"),
            tab_root: cx.debug_bounds("test-tab-root").expect("tab root"),
        }
    }

    #[test]
    fn tab_display_number_matches_flat_alt_number_order() {
        assert_eq!(1, tab_display_number(ActiveTabSlot::Pinned(0), 2));
        assert_eq!(2, tab_display_number(ActiveTabSlot::Pinned(1), 2));
        assert_eq!(3, tab_display_number(ActiveTabSlot::Regular(0), 2));
        assert_eq!(5, tab_display_number(ActiveTabSlot::Regular(2), 2));
    }

    #[gpui::test]
    fn navigation_sidebar_toggle_state_can_be_configured_and_updated(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container =
                    cx.new(|cx| TabContainer::new(window, cx).with_navigation_sidebar_toggle(true));
                assert_eq!(Some(true), container.read(cx).navigation_sidebar_expanded);

                container.update(cx, |container, cx| {
                    container.set_navigation_sidebar_expanded(false, cx);
                });

                assert_eq!(Some(false), container.read(cx).navigation_sidebar_expanded);
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn home_menu_toggle_shares_the_navigation_toggle_slot(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                // 没有主页时开关位留给资源栏，不显示菜单开关。
                assert_eq!(None, container.read(cx).home_menu_expanded);

                container.update(cx, |container, cx| {
                    container.set_home_menu_toggle(Some(false), cx);
                });
                assert_eq!(Some(false), container.read(cx).home_menu_expanded);

                // 折叠后仍要能再次展开：Some(false) 与 None 必须区分。
                container.update(cx, |container, cx| {
                    container.set_home_menu_toggle(Some(true), cx);
                });
                assert_eq!(Some(true), container.read(cx).home_menu_expanded);

                container.update(cx, |container, cx| {
                    container.set_home_menu_toggle(None, cx);
                });
                assert_eq!(None, container.read(cx).home_menu_expanded);
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn home_button_state_can_be_configured_updated_and_removed(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let clicked = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let clicked_on_home = clicked.clone();
                let container = cx.new(|cx| {
                    TabContainer::new(window, cx).with_home_button(
                        true,
                        Arc::new(move |_, _| {
                            clicked_on_home.store(true, std::sync::atomic::Ordering::Relaxed);
                        }),
                    )
                });
                assert_eq!(Some(true), container.read(cx).home_active);
                assert!(container.read(cx).on_home.is_some());

                container.update(cx, |container, cx| {
                    container.set_home_button_active(false, cx);
                });
                assert_eq!(Some(false), container.read(cx).home_active);

                container.update(cx, |container, cx| {
                    container.set_home_button(None, cx);
                });
                let container_read = container.read(cx);
                assert_eq!(None, container_read.home_active);
                assert!(container_read.on_home.is_none());
                container
            })
            .expect("window opens");
        });
    }

    #[test]
    fn macos_titlebar_controls_do_not_depend_on_resource_expansion() {
        let source = include_str!("tab_container.rs");
        let implementation = source.split("mod tests").next().unwrap();
        assert!(implementation.contains("pub fn set_macos_titlebar_inset("));
        assert!(!implementation.contains("navigation_sidebar_expanded != Some(true)"));
        // The Home button leads the tab bar, so the reservation must clear
        // the full traffic-light strip instead of the compact padding.
        assert!(implementation.contains("left_padding = layout.macos_title_bar_content_padding"));
        let compact = ["macos_compact", "_title_bar_content_padding"].concat();
        assert!(!implementation.contains(&format!("left_padding = layout.{compact}")));
    }

    #[test]
    fn macos_titlebar_inset_is_opt_in_for_embedded_tab_bars() {
        let source = include_str!("tab_container.rs");
        let implementation = source.split("mod tests").next().unwrap();
        // The traffic-light reservation must be gated on the explicit
        // opt-in flag so embedded tab containers (database tabs etc.)
        // never take the macOS title-bar indent and drift right.
        assert!(implementation.contains("macos_titlebar_inset: false"));
        assert!(implementation.contains("&& macos_titlebar_inset"));
    }

    #[test]
    fn tab_context_menu_offers_copy_label_when_content_provides_one() {
        let source = include_str!("tab_container.rs");
        let implementation = source.split("mod tests").next().unwrap();
        // TabContent::copy_label drives the tab context menu copy item; the
        // menu must consume it only when Some, keeping other tabs unchanged.
        assert!(implementation.contains("fn copy_label(&self, cx: &App) -> Option<String>"));
        assert!(implementation.contains("tab.content().copy_label(cx)"));
        assert!(implementation.contains("TabContextMenu.copy_label"));
        assert!(implementation.contains("None => menu"));
    }

    #[test]
    fn tab_context_menu_opens_sftp_only_for_capable_tabs() {
        let source = include_str!("tab_container.rs");
        let implementation = source.split("mod tests").next().unwrap();
        assert!(implementation.contains("fn can_open_sftp(&self, cx: &App) -> bool"));
        assert!(implementation.contains("tab.content().can_open_sftp(cx)"));
        assert!(implementation.contains("TabContextMenu.open_sftp"));
        assert!(implementation.contains("this.open_sftp_tab(idx, window, cx)"));
        assert!(implementation.contains("fn can_disconnect(&self, cx: &App) -> bool"));
        assert!(implementation.contains("TabContextMenu.disconnect_session"));
        assert!(implementation.contains("this.disconnect_tab(idx, cx)"));
    }

    #[test]
    fn core_locales_only_use_rust_i18n_percent_placeholders() {
        // rust-i18n 只替换 `%{name}`；写成 `{{name}}` 会原样渲染到界面上。
        let locales = include_str!("../locales/core.yml");
        assert!(
            !locales.contains("{{"),
            "locale files must use %{{name}} placeholders"
        );
        assert!(locales.contains(r#"zh-CN: "复制 \"%{label}\"""#));
    }

    #[test]
    fn tab_titles_expose_full_text_on_hover() {
        let source = include_str!("tab_container.rs");
        let implementation = source.split("mod tests").next().unwrap();
        let pinned_tooltip_builder = ["Tool", "tip::new(tool", "tip_title.clone())"].concat();
        let regular_tooltip_builder = ["Tool", "tip::new(tool", "tip_text.clone())"].concat();
        assert!(implementation.contains(&pinned_tooltip_builder));
        assert!(implementation.contains(&regular_tooltip_builder));
    }

    #[test]
    fn tabs_without_titles_skip_title_tooltips() {
        // 固定首页标签的标题是空串（只显示编号与图标），悬停时不能弹出空白 tooltip。
        assert!(!tab_shows_title_tooltip(false, ""));
        assert!(!tab_shows_title_tooltip(false, "   "));
        assert!(tab_shows_title_tooltip(false, "主页"));
        // 重命名期间由输入框接管，也不显示标题 tooltip。
        assert!(!tab_shows_title_tooltip(true, "主页"));

        let source = include_str!("tab_container.rs");
        let implementation = source.split("mod tests").next().unwrap();
        // 固定标签与普通标签两条渲染路径都必须按“有标题”判断是否挂 tooltip。
        assert!(implementation.contains("tab_shows_title_tooltip(false, &pinned_title)"));
        assert!(
            implementation.contains("tab_shows_title_tooltip(\n")
                && implementation.contains("rename_input_for_tab.is_some(),")
                && implementation.contains("&tooltip_text,")
        );
        assert_eq!(
            implementation.matches("tab_shows_title_tooltip(").count(),
            3,
            "one definition + two render call sites"
        );
    }

    #[test]
    fn regular_tab_width_adapts_to_its_title() {
        let source = include_str!("tab_container.rs");
        let fixed_width = [".w(", "tab_width", ")"].concat();
        assert_eq!(
            (TAB_MIN_WIDTH, px(140.0)),
            tab_width_bounds(px(140.0), false)
        );
        assert_eq!((TAB_MIN_WIDTH, px(40.0)), tab_width_bounds(px(40.0), false));
        assert!(source.contains(".min_w(tab_min_width)"));
        assert!(source.contains(".max_w(tab_max_width)"));
        assert!(!source.contains(&fixed_width));
    }

    #[test]
    fn inactive_tabs_shrink_before_tab_bar_scrolls() {
        assert!(tab_keeps_full_width(true, false));
        assert!(tab_keeps_full_width(false, true));
        assert!(!tab_keeps_full_width(false, false));

        let source = include_str!("tab_container.rs");
        assert!(source.contains(".when(keep_full_width, |el| el.flex_shrink_0())"));
        assert!(source.contains(".when(!keep_full_width, |el| el.flex_shrink_1())"));
    }

    #[test]
    fn renaming_tab_reserves_readable_input_width() {
        assert_eq!(
            (TAB_RENAME_MIN_WIDTH, TAB_RENAME_MIN_WIDTH),
            tab_width_bounds(px(100.0), true)
        );
        assert_eq!(
            (TAB_RENAME_MIN_WIDTH, px(320.0)),
            tab_width_bounds(px(320.0), true)
        );
    }

    #[gpui::test]
    fn tab_item_source_assigns_automatic_group_without_overwriting_custom_group(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let tab = cx.new(|cx| TestTab::new("dyn", cx));
            let item = TabItem::new("dyn-tab", "test", tab)
                .with_group_id(Some("custom-group".to_string()))
                .with_source(crate::tab_source::TabSource::agent("session-1"));

            assert_eq!(
                item.source(),
                crate::tab_source::TabSource::agent("session-1")
            );
            assert_eq!(item.group_id(), Some("custom-group"));
        });
    }

    #[gpui::test]
    fn automatic_group_insert_keeps_sessions_contiguous_and_preserves_active_tab(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let manual = cx.new(|cx| TestTab::new("manual", cx));
                let first = cx.new(|cx| TestTab::new("first", cx));
                let second = cx.new(|cx| TestTab::new("second", cx));
                let third = cx.new(|cx| TestTab::new("third", cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("manual", "test", manual),
                        window,
                        cx,
                    );
                    for (id, tab, session) in [
                        ("first", first, "session-1"),
                        ("second", second, "session-2"),
                        ("third", third, "session-1"),
                    ] {
                        container.add_tab_with_mode(
                            TabItem::new(id, "test", tab).with_source(TabSource::agent(session)),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                    }

                    let ids: Vec<String> = container
                        .tabs()
                        .iter()
                        .map(|tab| tab.id().to_string())
                        .collect();
                    assert_eq!(ids, ["manual", "first", "third", "second"]);
                    assert_eq!(container.active_tab().unwrap().id().as_ref(), "manual");
                    assert_eq!(container.groups().len(), 2);
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn collapsing_active_group_selects_visible_tab_and_activation_expands_group(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let manual = cx.new(|cx| TestTab::new("manual", cx));
                let agent = cx.new(|cx| TestTab::new("agent", cx));
                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("manual", "test", manual),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("agent", "test", agent)
                            .with_source(TabSource::agent("session-1")),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    container.set_active_index(1, window, cx);
                    container.set_group_collapsed("agent:session-1", true, window, cx);

                    assert_eq!(container.active_tab().unwrap().id().as_ref(), "manual");
                    assert!(container.groups()[0].collapsed);

                    container.set_active_index(1, window, cx);
                    assert_eq!(container.active_tab().unwrap().id().as_ref(), "agent");
                    assert!(!container.groups()[0].collapsed);
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn dump_skips_ephemeral_agent_tabs_but_retains_explicitly_persistent_groups(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let manual = cx.new(|cx| TestTab::new("manual", cx));
                let agent = cx.new(|cx| TestTab::new("agent", cx));
                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("manual", "test", manual),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("agent", "test", agent)
                            .with_source(TabSource::agent("session-1")),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    let group_id = container.create_group_from_tab(0, cx).expect("new group");
                    container.set_active_index(1, window, cx);
                    let state = container.dump(cx);

                    assert_eq!(state.groups.len(), 1);
                    assert_eq!(state.groups[0].id, group_id);
                    assert_eq!(state.tabs.len(), 1);
                    assert_eq!(state.active_index, 0);
                    let manual_state = state.tabs.iter().find(|tab| tab.id == "manual").unwrap();
                    assert_eq!(
                        manual_state.metadata.get(TAB_GROUP_METADATA_KEY),
                        Some(&group_id)
                    );
                    assert!(!state.tabs.iter().any(|tab| tab.id == "agent"));

                    container.set_group_persistence(
                        "agent:session-1",
                        TabGroupPersistence::Persistent,
                        cx,
                    );
                    let retained = container.dump(cx);
                    assert_eq!(retained.active_index, 1);
                    assert!(retained.groups.iter().any(|group| {
                        group.id == "agent:session-1"
                            && group.persistence == TabGroupPersistence::Persistent
                    }));
                    let retained_agent =
                        retained.tabs.iter().find(|tab| tab.id == "agent").unwrap();
                    assert_eq!(
                        retained_agent.metadata.get(TAB_GROUP_METADATA_KEY),
                        Some(&"agent:session-1".to_string())
                    );
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    async fn close_group_closes_only_members_and_cleans_up_group(cx: &mut TestAppContext) {
        let (container, close_task, _window) = cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            let mut container_slot = None;
            let mut close_task_slot = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let container = cx.new(|cx| TabContainer::new(window, cx));
                    container.update(cx, |container, cx| {
                        for (id, source) in [
                            ("manual", TabSource::Manual),
                            ("first", TabSource::agent("session-1")),
                            ("second", TabSource::agent("session-2")),
                        ] {
                            let tab = cx.new(|cx| TestTab::new("tab", cx));
                            container.add_tab_with_mode(
                                TabItem::new(id, "test", tab).with_source(source),
                                TabOpenMode::Background,
                                window,
                                cx,
                            );
                        }
                        close_task_slot =
                            Some(container.close_group("agent:session-1", window, cx));
                    });
                    container_slot = Some(container.clone());
                    container
                })
                .expect("window opens");
            (container_slot.unwrap(), close_task_slot.unwrap(), window)
        });

        assert!(close_task.await);
        cx.update(|cx| {
            let container = container.read(cx);
            let ids: Vec<String> = container
                .tabs()
                .iter()
                .map(|tab| tab.id().to_string())
                .collect();
            assert_eq!(ids, ["manual", "second"]);
            assert!(container.group("agent:session-1").is_none());
        });
    }

    #[gpui::test]
    async fn close_group_keeps_vetoed_member_and_closes_remaining_members(cx: &mut TestAppContext) {
        let (container, close_task, _window) = cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            let mut container_slot = None;
            let mut close_task_slot = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let container = cx.new(|cx| TabContainer::new(window, cx));
                    container.update(cx, |container, cx| {
                        let refusing = cx.new(|cx| TestTab::refusing_close("refusing", cx));
                        let closable = cx.new(|cx| TestTab::new("closable", cx));
                        let manual = cx.new(|cx| TestTab::new("manual", cx));
                        container.add_tab_with_mode(
                            TabItem::new("refusing", "test", refusing)
                                .with_source(TabSource::agent("session-1")),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                        container.add_tab_with_mode(
                            TabItem::new("closable", "test", closable)
                                .with_source(TabSource::agent("session-1")),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                        container.add_tab_with_mode(
                            TabItem::new("manual", "test", manual),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                        close_task_slot =
                            Some(container.close_group("agent:session-1", window, cx));
                    });
                    container_slot = Some(container.clone());
                    container
                })
                .expect("window opens");
            (container_slot.unwrap(), close_task_slot.unwrap(), window)
        });

        assert!(!close_task.await);
        cx.update(|cx| {
            let container = container.read(cx);
            let ids: Vec<String> = container
                .tabs()
                .iter()
                .map(|tab| tab.id().to_string())
                .collect();
            assert_eq!(ids, ["refusing", "manual"]);
            assert!(container.group("agent:session-1").is_some());
        });
    }

    #[gpui::test]
    fn manual_group_membership_preserves_source_and_survives_dump(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let manual = cx.new(|cx| TestTab::new("manual", cx));
                let agent = cx.new(|cx| TestTab::new("agent", cx));
                container.update(cx, |container, cx| {
                    container.add_tab_with_mode(
                        TabItem::new("manual", "test", manual),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("agent", "test", agent)
                            .with_source(TabSource::agent("session-1")),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    let group_id = container.create_group_from_tab(0, cx).expect("new group");
                    container.assign_tab_to_group(1, Some(group_id.clone()), window, cx);
                    container.set_group_color(&group_id, TabGroupColor::Purple, cx);
                    container.rename_group(&group_id, "  Production  ", cx);

                    let agent_tab = container
                        .tabs()
                        .iter()
                        .find(|tab| tab.id == "agent")
                        .unwrap();
                    assert_eq!(agent_tab.source(), TabSource::agent("session-1"));
                    assert_eq!(agent_tab.group_id(), Some(group_id.as_str()));
                    assert_eq!(container.active_tab().unwrap().id().as_ref(), "manual");
                    assert_eq!(container.group("agent:session-1"), None);
                    let state = container.dump(cx);
                    assert_eq!(state.groups[0].name, "Production");
                    assert_eq!(state.groups[0].color, TabGroupColor::Purple);
                    assert_eq!(state.groups[0].persistence, TabGroupPersistence::Persistent);
                    assert_eq!(state.groups[0].kind, crate::tab_group::TabGroupKind::Manual);
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn source_filter_selects_visible_tab_and_explicit_activation_clears_filter(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                container.update(cx, |container, cx| {
                    for (id, source) in [
                        ("manual", TabSource::Manual),
                        ("first", TabSource::agent("session-1")),
                        ("second", TabSource::agent("session-2")),
                    ] {
                        let tab = cx.new(|cx| TestTab::new("tab", cx));
                        container.add_tab_with_mode(
                            TabItem::new(id, "test", tab).with_source(source),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                    }
                    container.set_active_index(0, window, cx);
                    container.set_source_filter(Some("agent:session-1".to_string()), window, cx);
                    assert_eq!(container.active_tab().unwrap().id().as_ref(), "first");
                    assert!(container.tab_is_visible(1));
                    assert!(!container.tab_is_visible(0));
                    assert!(!container.tab_is_visible(2));

                    container.set_active_index(2, window, cx);
                    assert_eq!(container.active_tab().unwrap().id().as_ref(), "second");
                    assert_eq!(container.source_filter(), None);
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn source_filter_is_cleared_when_empty_or_background_tab_would_be_hidden(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                container.update(cx, |container, cx| {
                    let first = cx.new(|cx| TestTab::new("first", cx));
                    container.add_tab_with_mode(
                        TabItem::new("first", "test", first)
                            .with_source(TabSource::agent("session-1")),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    container.set_source_filter(Some("agent:session-1".to_string()), window, cx);
                    assert!(container.tab_is_visible(0));

                    container.do_remove_tab_by_id("first", window, cx);
                    assert_eq!(container.source_filter(), None);

                    let manual = cx.new(|cx| TestTab::new("manual", cx));
                    container.add_tab_with_mode(
                        TabItem::new("manual", "test", manual),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    assert!(container.tab_is_visible(0));

                    container.set_source_filter(Some("agent:missing".to_string()), window, cx);
                    assert_eq!(container.source_filter(), None);
                    container.set_source_filter(Some("manual".to_string()), window, cx);
                    assert_eq!(container.source_filter(), Some("manual"));

                    let second = cx.new(|cx| TestTab::new("second", cx));
                    container.add_tab_with_mode(
                        TabItem::new("second", "test", second)
                            .with_source(TabSource::agent("session-2")),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    assert_eq!(container.source_filter(), None);
                    container.set_group_collapsed("agent:session-2", false, window, cx);
                    assert!(container.tab_is_visible(1));
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn dump_uses_nearest_persistent_tab_when_active_tab_is_ephemeral(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                container.update(cx, |container, cx| {
                    for (id, source) in [
                        ("manual-first", TabSource::Manual),
                        ("manual-second", TabSource::Manual),
                        ("agent", TabSource::agent("session-1")),
                    ] {
                        let tab = cx.new(|cx| TestTab::new(id, cx));
                        container.add_tab_with_mode(
                            TabItem::new(id, "test", tab).with_source(source),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                    }
                    container.set_active_index(2, window, cx);
                    let state = container.dump(cx);

                    assert_eq!(state.active_index, 1);
                    assert_eq!(state.tabs.len(), 2);
                    assert_eq!(state.tabs[1].id, "manual-second");
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn automatic_group_uses_session_title_and_preserves_custom_rename(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                container.update(cx, |container, cx| {
                    container
                        .groups
                        .push(TabGroup::new_manual("agent:session-1", "agent:session-1"));
                    for (id, title) in [("first", "第一次排查"), ("second", "第二次排查")]
                    {
                        let tab = cx.new(|cx| TestTab::new("tab", cx));
                        container.add_tab_with_mode(
                            TabItem::new(id, "test", tab)
                                .with_source(TabSource::agent("session-1"))
                                .with_source_title(title),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                    }
                    assert_eq!(container.groups()[0].name, "第二次排查");

                    let without_title = cx.new(|cx| TestTab::new("without-title", cx));
                    container.add_tab_with_mode(
                        TabItem::new("without-title", "test", without_title)
                            .with_source(TabSource::agent("session-1")),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    assert_eq!(container.groups()[0].name, "第二次排查");

                    container.rename_group("agent:session-1", "手动名称", cx);
                    let third = cx.new(|cx| TestTab::new("third", cx));
                    container.add_tab_with_mode(
                        TabItem::new("third", "test", third)
                            .with_source(TabSource::agent("session-1"))
                            .with_source_title("自动标题不应覆盖"),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    assert_eq!(container.groups()[0].name, "手动名称");
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn manual_group_never_uses_id_or_agent_title_as_fallback_name(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                container.update(cx, |container, cx| {
                    container
                        .groups
                        .push(TabGroup::new_manual("group-custom", "group-custom"));
                    let manual = cx.new(|cx| TestTab::new("manual", cx));
                    container.add_tab_with_mode(
                        TabItem::new("manual", "test", manual)
                            .with_group_id(Some("group-custom".to_string())),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    let agent = cx.new(|cx| TestTab::new("agent", cx));
                    container.add_tab_with_mode(
                        TabItem::new("agent", "test", agent)
                            .with_source(TabSource::agent("session-1"))
                            .with_source_title("AI 会话标题")
                            .with_group_id(Some("group-custom".to_string())),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );

                    let group = &container.groups()[0];
                    assert_eq!(group.kind, TabGroupKind::Manual);
                    assert_eq!(group.name, t!("TabGroup.default_name"));
                    assert_ne!(group.name, "group-custom");
                    assert_ne!(group.name, "AI 会话标题");
                });
                container
            })
            .expect("window opens");
        });
    }

    #[test]
    fn source_labels_do_not_expose_session_or_client_ids() {
        let agent = tab_source_label(&TabSource::agent("secret-session")).unwrap();
        assert!(!agent.contains("secret-session"));
        assert!(!agent.contains("agent:"));

        let mcp = tab_source_label(&TabSource::public_mcp("secret-client")).unwrap();
        assert!(!mcp.contains("secret-client"));
        assert!(!mcp.contains("public_mcp:"));
    }

    #[gpui::test]
    fn only_non_manual_sources_add_a_tab_badge(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            assert!(tab_source_badge(&TabSource::Manual, "tab", cx).is_none());
            assert!(tab_source_badge(&TabSource::agent("session"), "tab", cx).is_some());
            assert!(tab_source_badge(&TabSource::public_mcp("client"), "tab", cx).is_some());
            assert!(tab_source_badge(&TabSource::SftpOrphan, "tab", cx).is_some());
        });
    }

    #[gpui::test]
    async fn closing_last_visible_tab_expands_and_activates_collapsed_replacement(
        cx: &mut TestAppContext,
    ) {
        let lifecycle = Arc::new(Mutex::new(Vec::new()));
        let (container, close_task, _window) = cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            let mut container_slot = None;
            let mut close_task_slot = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let container = cx.new(|cx| TabContainer::new(window, cx));
                    let first =
                        cx.new(|cx| TestTab::with_lifecycle("first", lifecycle.clone(), cx));
                    let second =
                        cx.new(|cx| TestTab::with_lifecycle("second", lifecycle.clone(), cx));
                    container.update(cx, |container, cx| {
                        container.add_and_activate_tab_with_focus(
                            TabItem::new("first", "test", first)
                                .with_source(TabSource::agent("session-1")),
                            window,
                            cx,
                        );
                        container.add_tab_with_mode(
                            TabItem::new("second", "test", second)
                                .with_source(TabSource::agent("session-2")),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                        container.set_group_collapsed("agent:session-2", true, window, cx);
                        lifecycle.lock().unwrap().clear();
                        close_task_slot = Some(container.close_tab(0, window, cx));
                    });
                    container_slot = Some(container.clone());
                    container
                })
                .expect("window opens");
            (container_slot.unwrap(), close_task_slot.unwrap(), window)
        });

        assert!(close_task.await);
        cx.update(|cx| {
            let container = container.read(cx);
            assert_eq!(container.active_tab().unwrap().id().as_ref(), "second");
            assert!(!container.group("agent:session-2").unwrap().collapsed);
            assert!(container.tab_is_visible(container.active_index()));
        });
        assert!(
            lifecycle
                .lock()
                .unwrap()
                .contains(&"activate:second".to_string())
        );
    }

    #[gpui::test]
    fn cross_pane_insert_before_active_preserves_active_tab_lifecycle(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let lifecycle = Arc::new(Mutex::new(Vec::new()));
                let source = cx.new(|cx| TabContainer::new(window, cx));
                let target = cx.new(|cx| TabContainer::new(window, cx));
                let moving = cx.new(|cx| TestTab::with_lifecycle("moving", lifecycle.clone(), cx));
                let replacement =
                    cx.new(|cx| TestTab::with_lifecycle("replacement", lifecycle.clone(), cx));
                let first = cx.new(|cx| TestTab::with_lifecycle("first", lifecycle.clone(), cx));
                let second = cx.new(|cx| TestTab::new("second", cx));
                source.update(cx, |source, cx| {
                    source.add_and_activate_tab_with_focus(
                        TabItem::new("moving", "test", moving),
                        window,
                        cx,
                    );
                    source.add_tab_with_mode(
                        TabItem::new("replacement", "test", replacement),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                });
                target.update(cx, |target, cx| {
                    target.add_and_activate_tab_with_focus(
                        TabItem::new("first", "test", first),
                        window,
                        cx,
                    );
                    target.add_tab_with_mode(
                        TabItem::new("second", "test", second),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                });
                lifecycle.lock().unwrap().clear();

                let moved = source.update(cx, |source, cx| {
                    source.take_tab(0, window, cx).expect("moving tab")
                });
                target.update(cx, |target, cx| {
                    target.insert_moved_tab(Some(0), moved, window, cx);
                });

                let ids: Vec<String> = target
                    .read(cx)
                    .tabs()
                    .iter()
                    .map(|tab| tab.id().to_string())
                    .collect();
                assert_eq!(ids, ["moving", "first", "second"]);
                assert_eq!(
                    target.read(cx).active_tab().unwrap().id().as_ref(),
                    "moving"
                );
                assert_eq!(
                    *lifecycle.lock().unwrap(),
                    [
                        "deactivate:moving".to_string(),
                        "activate:replacement".to_string(),
                        "deactivate:first".to_string(),
                        "activate:moving".to_string()
                    ]
                );
                target
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn restore_preserves_snapshot_order_and_drops_orphan_session_groups(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let persistent = TabGroup::new_manual("custom", "Production");
                let session = TabGroup::from_source(&TabSource::agent("session-1")).unwrap();
                container.update(cx, |container, cx| {
                    container.restore_groups(vec![persistent.clone(), session], cx);
                    assert!(container.groups().is_empty());

                    for (id, group) in [
                        ("first", Some("custom".to_string())),
                        ("middle", None),
                        ("last", Some("custom".to_string())),
                    ] {
                        let tab = cx.new(|cx| TestTab::new("tab", cx));
                        container.restore_tab(
                            TabItem::new(id, "test", tab).with_group_id(group),
                            window,
                            cx,
                        );
                    }
                    container.restore_groups(vec![persistent], cx);
                    let ids: Vec<String> = container
                        .tabs()
                        .iter()
                        .map(|tab| tab.id().to_string())
                        .collect();
                    assert_eq!(ids, ["first", "middle", "last"]);
                    assert_eq!(container.groups().len(), 1);
                    assert_eq!(container.groups()[0].name, "Production");
                });
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    async fn closing_last_filtered_tab_reveals_remaining_tab(cx: &mut TestAppContext) {
        let (container, close_task, _window) = cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            let mut container_slot = None;
            let mut close_task_slot = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let container = cx.new(|cx| TabContainer::new(window, cx));
                    container.update(cx, |container, cx| {
                        for (id, source) in [
                            ("first", TabSource::agent("session-1")),
                            ("second", TabSource::agent("session-2")),
                        ] {
                            let tab = cx.new(|cx| TestTab::new("tab", cx));
                            container.add_tab_with_mode(
                                TabItem::new(id, "test", tab).with_source(source),
                                TabOpenMode::Background,
                                window,
                                cx,
                            );
                        }
                        container.set_active_index(0, window, cx);
                        container.set_source_filter(
                            Some("agent:session-1".to_string()),
                            window,
                            cx,
                        );
                        close_task_slot = Some(container.close_tab(0, window, cx));
                    });
                    container_slot = Some(container.clone());
                    container
                })
                .expect("window opens");
            (container_slot.unwrap(), close_task_slot.unwrap(), window)
        });

        assert!(close_task.await);
        cx.update(|cx| {
            let container = container.read(cx);
            assert_eq!(container.active_tab().unwrap().id().as_ref(), "second");
            assert_eq!(container.source_filter(), None);
            assert!(container.tab_is_visible(container.active_index()));
        });
    }

    #[gpui::test]
    fn tab_item_from_dyn_wraps_erased_tab_content(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let tab = cx.new(|cx| TestTab::new("dyn", cx));
            let item = TabItem::from_dyn("dyn-tab", "test", Arc::new(tab));

            assert_eq!("dyn-tab", item.id().as_ref());
            assert_eq!("test", item.from().as_ref());
            assert_eq!("TestTab", item.content().content_key(cx));
        });
    }

    #[gpui::test]
    fn background_open_adds_tab_without_changing_active_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let active = cx.new(|cx| TestTab::new("active", cx));
                let background = cx.new(|cx| TestTab::new("background", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("active", "test", active.clone()),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("background", "test", background.clone()),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                });

                let container_ref = container.read(cx);
                assert_eq!(2, container_ref.tabs().len());
                assert_eq!("active", container_ref.active_tab().unwrap().id().as_ref());
                assert!(active.read(cx).focus_handle(cx).is_focused(window));
                assert!(!background.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn content_source_change_updates_owning_tab(cx: &mut TestAppContext) {
        let container = Arc::new(Mutex::new(None));
        let container_for_window = container.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let content = cx.new(|cx| TestTab::new("query", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("query", "connection-1", content.clone()),
                        window,
                        cx,
                    );
                });
                content.update(cx, |content, cx| {
                    content.change_source("connection-2", cx);
                });
                *container_for_window.lock().unwrap() = Some(container.clone());
                container
            })
            .expect("window opens");
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let container = container.lock().unwrap().clone().unwrap();
            assert_eq!(
                "connection-2",
                container.read(cx).active_tab().unwrap().from().as_ref()
            );
        });
    }

    #[gpui::test]
    fn reactivating_current_regular_tab_emits_tab_activated(cx: &mut TestAppContext) {
        let activations = Arc::new(Mutex::new(Vec::new()));
        let activations_for_window = activations.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let regular = cx.new(|cx| TestTab::new("regular", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let activations_for_subscription = activations_for_window.clone();
                cx.subscribe(&container, move |_, event: &TabContainerEvent, _| {
                    if let TabContainerEvent::TabActivated { index, id } = event {
                        activations_for_subscription
                            .lock()
                            .expect("activations lock")
                            .push((*index, id.clone()));
                    }
                })
                .detach();

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("regular", "test", regular.clone()),
                        window,
                        cx,
                    );
                });

                container.update(cx, |container, cx| {
                    container.set_active_index(0, window, cx);
                });

                assert!(regular.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
        cx.run_until_parked();
        assert_eq!(
            vec![(0, "regular".to_string()), (0, "regular".to_string())],
            *activations.lock().expect("activations lock")
        );
    }

    #[gpui::test]
    fn reactivating_current_pinned_tab_emits_tab_activated(cx: &mut TestAppContext) {
        let activations = Arc::new(Mutex::new(Vec::new()));
        let activations_for_window = activations.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let pinned = cx.new(|cx| TestTab::new("pinned", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));
                let activations_for_subscription = activations_for_window.clone();
                cx.subscribe(&container, move |_, event: &TabContainerEvent, _| {
                    if let TabContainerEvent::TabActivated { index, id } = event {
                        activations_for_subscription
                            .lock()
                            .expect("activations lock")
                            .push((*index, id.clone()));
                    }
                })
                .detach();

                container.update(cx, |container, cx| {
                    container.add_pinned_tab(TabItem::new("pinned", "test", pinned.clone()), cx);
                    container.activate_pinned_tab_at(0, window, cx);
                });

                container.update(cx, |container, cx| {
                    container.activate_pinned_tab_at(0, window, cx);
                });

                assert!(pinned.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
        cx.run_until_parked();
        assert_eq!(
            vec![(0, "pinned".to_string()), (0, "pinned".to_string())],
            *activations.lock().expect("activations lock")
        );
    }

    #[gpui::test]
    fn closing_last_regular_tab_activates_first_pinned_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let pinned = cx.new(|cx| TestTab::new("pinned", cx));
                let regular = cx.new(|cx| TestTab::new("regular", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_pinned_tab(TabItem::new("pinned", "test", pinned.clone()), cx);
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("regular", "test", regular),
                        window,
                        cx,
                    );
                    container.force_close_tab_by_id("regular", window, cx);
                });

                let container_ref = container.read(cx);
                assert!(container_ref.tabs().is_empty());
                assert_eq!(Some(0), container_ref.active_pinned_index());
                assert!(pinned.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn closing_active_regular_tab_activates_remaining_regular_tab(cx: &mut TestAppContext) {
        let lifecycle = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let lifecycle_for_window = lifecycle.clone();
        let events_for_window = events.clone();

        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let first =
                    cx.new(|cx| TestTab::with_lifecycle("first", lifecycle_for_window.clone(), cx));
                let second = cx
                    .new(|cx| TestTab::with_lifecycle("second", lifecycle_for_window.clone(), cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("first", "test", first.clone()),
                        window,
                        cx,
                    );
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("second", "test", second),
                        window,
                        cx,
                    );
                });
                let events_for_subscription = events_for_window.clone();
                cx.subscribe(&container, move |_, event: &TabContainerEvent, _| {
                    let event = match event {
                        TabContainerEvent::TabClosed { id } => format!("closed:{id}"),
                        TabContainerEvent::TabActivated { index, id } => {
                            format!("activated:{index}:{id}")
                        }
                        TabContainerEvent::LayoutChanged => "layout".to_string(),
                        TabContainerEvent::NavigationSidebarToggled { .. }
                        | TabContainerEvent::HomeMenuToggled { .. }
                        | TabContainerEvent::WorkbenchNavToggled { .. }
                        | TabContainerEvent::TabDuplicated { .. }
                        | TabContainerEvent::TabAttention { .. } => return,
                    };
                    events_for_subscription
                        .lock()
                        .expect("events lock")
                        .push(event);
                })
                .detach();
                lifecycle_for_window.lock().expect("lifecycle lock").clear();
                events_for_window.lock().expect("events lock").clear();

                container.update(cx, |container, cx| {
                    container.force_close_tab_by_id("second", window, cx);
                });

                let container_ref = container.read(cx);
                assert_eq!(1, container_ref.tabs().len());
                assert_eq!(0, container_ref.active_index());
                assert_eq!("first", container_ref.active_tab().unwrap().id().as_ref());
                assert!(first.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });

        assert_eq!(
            vec![
                "deactivate:second".to_string(),
                "activate:first".to_string()
            ],
            *lifecycle.lock().expect("lifecycle lock")
        );
        assert_eq!(
            vec![
                "closed:second".to_string(),
                "activated:0:first".to_string(),
                "layout".to_string()
            ],
            *events.lock().expect("events lock")
        );
    }

    #[gpui::test]
    fn presentation_obscuring_combines_independent_sources_and_only_updates_active_content(
        cx: &mut TestAppContext,
    ) {
        let lifecycle = Arc::new(Mutex::new(Vec::new()));
        let lifecycle_for_window = lifecycle.clone();

        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let active = cx
                    .new(|cx| TestTab::with_lifecycle("active", lifecycle_for_window.clone(), cx));
                let background = cx.new(|cx| {
                    TestTab::with_lifecycle("background", lifecycle_for_window.clone(), cx)
                });
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("active", "test", active),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("background", "test", background),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                });
                lifecycle_for_window.lock().expect("lifecycle lock").clear();

                container.update(cx, |container, cx| {
                    // 遮蔽来源是「或」关系，且每个来源自己先去重：重复置真、被另一个
                    // 来源顶住时的置假都不该产生新的状态广播。
                    container.set_active_presentation_obscured_by_main_content(true, cx);
                    container.set_active_presentation_obscured_by_main_content(true, cx);
                    container.set_active_presentation_obscured(true, cx);
                    container.set_active_presentation_obscured_by_main_content(false, cx);
                    container.set_active_presentation_obscured(false, cx);
                    container.set_active_presentation_obscured(true, cx);
                    container.set_active_presentation_obscured_by_main_content(true, cx);
                    container.set_active_presentation_obscured(false, cx);
                    container.set_active_presentation_obscured_by_main_content(false, cx);
                    container.set_active_presentation_obscured(true, cx);
                    container.set_active_presentation_obscured_by_main_content(true, cx);
                    container.set_active_presentation_obscured(false, cx);
                    container.set_active_presentation_obscured_by_main_content(false, cx);
                });

                container
            })
            .expect("window opens");
        });

        assert_eq!(
            vec![
                "obscured:true:active".to_string(),
                "obscured:false:active".to_string(),
                "obscured:true:active".to_string(),
                "obscured:false:active".to_string(),
                "obscured:true:active".to_string(),
                "obscured:false:active".to_string(),
            ],
            *lifecycle.lock().expect("lifecycle lock")
        );
    }

    #[gpui::test]
    fn active_tab_inherits_presentation_obscuring_when_switched(cx: &mut TestAppContext) {
        let lifecycle = Arc::new(Mutex::new(Vec::new()));
        let lifecycle_for_window = lifecycle.clone();

        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let first =
                    cx.new(|cx| TestTab::with_lifecycle("first", lifecycle_for_window.clone(), cx));
                let second = cx
                    .new(|cx| TestTab::with_lifecycle("second", lifecycle_for_window.clone(), cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("first", "test", first),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("second", "test", second),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    container.set_active_presentation_obscured_by_main_content(true, cx);
                });
                lifecycle_for_window.lock().expect("lifecycle lock").clear();

                container.update(cx, |container, cx| {
                    container.set_active_index(1, window, cx);
                });

                container
            })
            .expect("window opens");
        });

        assert_eq!(
            vec![
                "deactivate:first".to_string(),
                "activate:second".to_string(),
                "obscured:true:second".to_string(),
            ],
            *lifecycle.lock().expect("lifecycle lock")
        );
    }

    #[gpui::test]
    fn removing_active_pinned_tab_activates_the_next_pinned_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let home = cx.new(|cx| TestTab::new("home", cx));
                let workbench = cx.new(|cx| TestTab::new("workbench", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_pinned_tab(TabItem::new("home", "test", home), cx);
                    container.add_pinned_tab(
                        TabItem::new("ai-workbench", "test", workbench.clone()),
                        cx,
                    );

                    assert!(container.remove_pinned_tab_by_id("home", window, cx));
                    assert!(!container.has_pinned_tab_by_id("home"));
                    assert!(container.has_pinned_tab_by_id("ai-workbench"));
                    assert_eq!(Some(0), container.active_pinned_index());
                    assert!(workbench.read(cx).focus_handle(cx).is_focused(window));

                    assert!(container.remove_pinned_tab_by_id("ai-workbench", window, cx));
                    assert!(!container.has_pinned_tab());
                    assert_eq!(None, container.active_pinned_index());
                });

                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn macos_tab_bar_actions_stay_anchored_to_the_main_slot_right_edge(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });

        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let overview = cx.new(|cx| TestTab::new("overview", cx));
                    let notes = cx.new(|cx| TestTab::new("notes", cx));
                    let tabs = cx.new(|cx| {
                        TabContainer::new(window, cx).with_navigation_sidebar_toggle(true)
                    });
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("overview", "test", overview),
                            window,
                            cx,
                        );
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("notes", "test", notes),
                            window,
                            cx,
                        );
                    });
                    let root = cx.new(|_| TestWindow {
                        tab_container: tabs,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let main_slot = cx.debug_bounds("test-main-slot").expect("main slot");
        let tab_bar = cx.debug_bounds("tab-bar").expect("tab bar");
        let dropdown = cx
            .debug_bounds("tab-dropdown-btn")
            .expect("tab dropdown button");
        let background_tasks = cx
            .debug_bounds("background-task-entry")
            .expect("background task entry");

        assert_eq!(main_slot.right(), tab_bar.right());
        assert_eq!(
            dropdown.right(),
            background_tasks.left(),
            "the background task entry must immediately follow the tab switcher"
        );
        assert_eq!(
            tab_bar.right(),
            background_tasks.right(),
            "the trailing tab-bar action must consume the main slot's right edge"
        );
    }

    #[gpui::test]
    fn background_task_entry_can_be_hidden_on_nested_containers(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });

        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let tab = cx.new(|cx| TestTab::new("overview", cx));
                    let tabs = cx
                        .new(|cx| TabContainer::new(window, cx).with_background_task_panel(false));
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("overview", "test", tab),
                            window,
                            cx,
                        );
                    });
                    let root = cx.new(|_| TestWindow {
                        tab_container: tabs,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        assert!(cx.debug_bounds("tab-bar").is_some());
        assert!(cx.debug_bounds("tab-dropdown-btn").is_some());
        assert!(
            cx.debug_bounds("background-task-entry").is_none(),
            "nested tab containers must not render the background task entry"
        );
    }

    #[gpui::test]
    fn collapsed_agent_group_renders_header_without_rendering_hidden_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let manual = cx.new(|cx| TestTab::new("manual", cx));
                    let agent = cx.new(|cx| TestTab::new("agent", cx));
                    let tabs = cx.new(|cx| TabContainer::new(window, cx).with_top_padding(px(4.0)));
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("manual", "test", manual),
                            window,
                            cx,
                        );
                        tabs.add_tab_with_mode(
                            TabItem::new("agent", "test", agent)
                                .with_source(TabSource::agent("session-1")),
                            TabOpenMode::Background,
                            window,
                            cx,
                        );
                    });
                    let root = cx.new(|_| TestWindow {
                        tab_container: tabs,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let group = cx
            .debug_bounds("tab-group-agent:session-1")
            .expect("group header");
        let manual = cx.debug_bounds("tab-container.tab-0").expect("manual tab");
        assert_eq!(group.origin.y, manual.origin.y);
        assert_eq!(group.size.height, manual.size.height);
        assert!(cx.debug_bounds("tab-container.tab-1").is_none());
    }

    #[gpui::test]
    fn group_rename_input_is_wide_focused_and_accepts_text(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });
        let mut tabs_slot = None;
        let mut input_slot = None;
        let mut group_id_slot = None;
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let manual = cx.new(|cx| TestTab::new("manual", cx));
                    let tabs = cx.new(|cx| TabContainer::new(window, cx));
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("manual", "test", manual),
                            window,
                            cx,
                        );
                        let group_id = tabs.create_group_from_tab(0, cx).expect("new group");
                        tabs.start_rename_group(&group_id, window, cx);
                        input_slot = tabs.rename_input.clone();
                        group_id_slot = Some(group_id);
                    });
                    tabs_slot = Some(tabs.clone());
                    let root = cx.new(|_| TestWindow {
                        tab_container: tabs,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });
        let tabs = tabs_slot.unwrap();
        let input = input_slot.expect("rename input");
        let group_id = group_id_slot.unwrap();

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let group_selector: &'static str =
            Box::leak(format!("tab-group-{group_id}").into_boxed_str());
        let header = cx.debug_bounds(group_selector).expect("group header");
        assert!(header.size.width >= px(280.0), "header={header:?}");
        let input_bounds = cx
            .debug_bounds("tab-group-rename-input")
            .expect("rename input bounds");
        assert!(input_bounds.size.width >= px(200.0));
        cx.update(|window, cx| {
            assert!(input.read(cx).focus_handle(cx).is_focused(window));
        });

        if cfg!(target_os = "macos") {
            cx.simulate_keystrokes("cmd-a");
        } else {
            cx.simulate_keystrokes("ctrl-a");
        }
        cx.simulate_input("生产环境");
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            assert_eq!(tabs.read(cx).group(&group_id).unwrap().name, "生产环境");
        });
    }

    #[gpui::test]
    fn agent_source_badge_renders_compact_icon_without_group_id(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let agent = cx.new(|cx| TestTab::new("agent", cx));
                    let tabs = cx.new(|cx| TabContainer::new(window, cx));
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("agent", "test", agent)
                                .with_source(TabSource::agent("session-1")),
                            window,
                            cx,
                        );
                    });
                    let root = cx.new(|_| TestWindow {
                        tab_container: tabs,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let badge = cx
            .debug_bounds("tab-source-agent")
            .expect("visible source badge");
        assert!(badge.size.width >= px(16.0), "badge={badge:?}");
        assert!(badge.size.width <= px(24.0), "badge={badge:?}");
    }

    #[gpui::test]
    fn split_tab_bar_and_content_preserve_a_real_sized_content_host(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let tab = cx.new(|cx| TestTab::new("terminal", cx));
                    let tabs = cx.new(|cx| TabContainer::new(window, cx));
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("terminal", "test", tab),
                            window,
                            cx,
                        );
                    });
                    let root = cx.new(|_| SplitTabWindow {
                        tab_container: tabs,
                        show_resource: true,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("split tab test window opens")
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let slot = cx
            .debug_bounds("split-tab-content-slot")
            .expect("split content slot");
        let host = cx
            .debug_bounds("tab-content")
            .expect("real Tab content host");
        let terminal = cx
            .debug_bounds("test-tab-root")
            .expect("terminal-like content");
        assert!(slot.size.width > px(700.), "slot={slot:?}");
        assert!(slot.size.height > px(500.), "slot={slot:?}");
        assert_eq!(host.size, slot.size, "host={host:?} slot={slot:?}");
        assert_eq!(
            terminal.size, slot.size,
            "terminal={terminal:?} slot={slot:?}"
        );
        assert_eq!(
            cx.debug_bounds("tab-bar").map(|it| it.size.height),
            Some(one_ui::theme_geometry().layout.tab_bar),
            "拆分模式只渲染一份 36px Tab 栏"
        );
        assert_eq!(
            cx.debug_bounds("split-tab-bar-slot")
                .expect("explicit external Tab bar")
                .size
                .height,
            one_ui::theme_geometry().layout.tab_bar
        );
    }

    #[gpui::test]
    fn home_sidebar_visibility_does_not_move_or_resize_the_tab_bar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });
        let (window, root) = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.), px(600.)), cx);
            let mut root = None;
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        let tab = cx.new(|cx| TestTab::new("home", cx));
                        let tabs = cx.new(|cx| TabContainer::new(window, cx));
                        tabs.update(cx, |tabs, cx| {
                            tabs.add_and_activate_tab_with_focus(
                                TabItem::new("home", "test", tab),
                                window,
                                cx,
                            );
                        });
                        let root_entity = cx.new(|_| SplitTabWindow {
                            tab_container: tabs,
                            show_resource: true,
                        });
                        root = Some(root_entity.clone());
                        cx.new(|cx| Root::new(root_entity, window, cx))
                    },
                )
                .expect("safe home sidebar fixture opens");
            (window, root.expect("root entity"))
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let before = cx.debug_bounds("split-tab-bar-slot").expect("home tab bar");
        assert_eq!(
            cx.debug_bounds("tab-bar").map(|it| it.origin),
            Some(before.origin)
        );
        cx.update(|window, cx| {
            root.update(cx, |root, _| root.show_resource = false);
            window.refresh();
        });
        cx.run_until_parked();
        let after = cx
            .debug_bounds("split-tab-bar-slot")
            .expect("workspace tab bar");
        assert_eq!(after.origin, before.origin, "Tab 栏不能随侧栏显隐移动");
        assert_eq!(after.size, before.size, "Tab 栏始终贯通窗口");
        assert!(
            cx.debug_bounds("split-tab-body-slot")
                .expect("body")
                .size
                .width
                > after.size.width - px(1.)
        );
    }

    #[gpui::test]
    fn hiding_tab_content_keeps_the_active_tab_out_of_layout(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });

        let container = Arc::new(Mutex::new(None));
        let container_for_window = container.clone();
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let tab = cx.new(|cx| TestTab::new("terminal", cx));
                    let tabs = cx.new(|cx| TabContainer::new(window, cx));
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("terminal", "test", tab),
                            window,
                            cx,
                        );
                    });
                    *container_for_window.lock().unwrap() = Some(tabs.clone());

                    let root = cx.new(|_| TestWindow {
                        tab_container: tabs,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("tab-bar").is_some());
        assert!(cx.debug_bounds("tab-content").is_some());
        assert!(cx.debug_bounds("test-tab-root").is_some());

        let tabs = container.lock().unwrap().clone().expect("tab container");
        cx.update(|_, cx| {
            tabs.update(cx, |tabs, cx| {
                tabs.set_tab_content_visible(false, cx);
            });
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("tab-bar").is_some());
        assert!(cx.debug_bounds("tab-content").is_none());
        assert!(cx.debug_bounds("test-tab-root").is_none());

        cx.update(|_, cx| {
            tabs.update(cx, |tabs, cx| {
                tabs.set_tab_content_visible(true, cx);
            });
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("tab-content").is_some());
        assert!(cx.debug_bounds("test-tab-root").is_some());
    }

    #[gpui::test]
    fn background_open_existing_tab_keeps_current_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let active = cx.new(|cx| TestTab::new("active", cx));
                let background = cx.new(|cx| TestTab::new("background", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("active", "test", active.clone()),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("background", "test", background),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    container.activate_or_add_tab_lazy_with_mode(
                        "background",
                        TabOpenMode::Background,
                        |_, _| panic!("existing tab must be reused"),
                        window,
                        cx,
                    );
                });

                let container_ref = container.read(cx);
                assert_eq!("active", container_ref.active_tab().unwrap().id().as_ref());
                assert!(active.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn background_open_keeps_pinned_tab_active(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let pinned = cx.new(|cx| TestTab::new("pinned", cx));
                let background = cx.new(|cx| TestTab::new("background", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_pinned_tab(TabItem::new("pinned", "test", pinned.clone()), cx);
                    container.activate_pinned_tab(window, cx);
                    container.add_tab_with_mode(
                        TabItem::new("background", "test", background.clone()),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                });

                let container_ref = container.read(cx);
                assert_eq!(Some(0), container_ref.active_pinned_index());
                assert!(pinned.read(cx).focus_handle(cx).is_focused(window));
                assert!(!background.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn activate_mode_still_switches_to_existing_tab(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(WindowOptions::default(), |window, cx| {
                let active = cx.new(|cx| TestTab::new("active", cx));
                let target = cx.new(|cx| TestTab::new("target", cx));
                let container = cx.new(|cx| TabContainer::new(window, cx));

                container.update(cx, |container, cx| {
                    container.add_and_activate_tab_with_focus(
                        TabItem::new("active", "test", active),
                        window,
                        cx,
                    );
                    container.add_tab_with_mode(
                        TabItem::new("target", "test", target.clone()),
                        TabOpenMode::Background,
                        window,
                        cx,
                    );
                    container.activate_or_add_tab_lazy_with_mode(
                        "target",
                        TabOpenMode::Activate,
                        |_, _| panic!("existing tab must be reused"),
                        window,
                        cx,
                    );
                });

                assert_eq!(
                    "target",
                    container.read(cx).active_tab().unwrap().id().as_ref()
                );
                assert!(target.read(cx).focus_handle(cx).is_focused(window));
                container
            })
            .expect("window opens");
        });
    }

    #[gpui::test]
    fn rdp_connection_lifecycle_keeps_windows_titlebar_controls_anchored(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
        });

        let (window, container, rdp) = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            let mut container = None;
            let mut rdp = None;
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        let empty = cx.new(|cx| TestTab::new("empty", cx));
                        let rdp_tab = cx.new(|cx| {
                            TestTab::with_status(
                                "rdp",
                                format!(
                                    "failed-to-start-C:\\Users\\tester\\{}\\onetcli-rdp-helper.exe",
                                    "very-long-provider-path\\".repeat(100)
                                ),
                                cx,
                            )
                        });
                        let tabs = cx.new(|cx| {
                            TabContainer::new(window, cx)
                                .with_window_controls(true)
                                .with_windows_titlebar_for_test()
                                .with_navigation_sidebar_toggle(true)
                                .with_always_on_top_control(Arc::new(|_, _| {}), Arc::new(|| false))
                        });
                        tabs.update(cx, |tabs, cx| {
                            tabs.add_and_activate_tab_with_focus(
                                TabItem::new("empty", "test", empty),
                                window,
                                cx,
                            );
                        });
                        container = Some(tabs.clone());
                        rdp = Some(rdp_tab);
                        let root = cx.new(|_| TestWindow {
                            tab_container: tabs,
                        });
                        cx.new(|cx| Root::new(root, window, cx))
                    },
                )
                .expect("test window opens");
            (
                window,
                container.expect("tab container is captured"),
                rdp.expect("RDP tab is captured"),
            )
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let before_open = window_chrome_bounds(&mut cx);

        cx.update(|window, cx| {
            container.update(cx, |tabs, cx| {
                tabs.activate_or_add_tab_lazy_with_mode(
                    "rdp",
                    TabOpenMode::Activate,
                    |_, _| TabItem::new("rdp", "test", rdp.clone()),
                    window,
                    cx,
                );
            });
            window.refresh();
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            let tabs = container.read(cx);
            assert_eq!(
                Some("rdp"),
                tabs.tabs().last().map(TabItem::id).as_deref(),
                "the RDP tab must be the last regular tab in this regression scenario"
            );
            assert_eq!(
                Some("rdp"),
                tabs.active_tab().map(TabItem::id).as_deref(),
                "the last RDP tab must remain active"
            );
        });

        let after_open = window_chrome_bounds(&mut cx);
        assert_eq!(
            before_open, after_open,
            "opening an RDP tab without a frame must not move window chrome"
        );
        assert!(cx.debug_bounds("test-rdp-status").is_some());
        assert!(cx.debug_bounds("test-rdp-frame").is_none());

        cx.update(|window, cx| {
            rdp.update(cx, |rdp, cx| {
                rdp.set_frame(rdp_sized_test_frame(2400, 1400), cx);
            });
            window.refresh();
        });
        cx.run_until_parked();

        let after_first_frame = window_chrome_bounds(&mut cx);
        assert_eq!(
            after_open, after_first_frame,
            "the first RDP frame must not move window chrome"
        );

        assert_eq!(
            after_first_frame.tab_bar.right(),
            after_first_frame.main_slot.right()
        );
        assert_eq!(
            after_first_frame.window_controls.right(),
            after_first_frame.tab_bar.right()
        );
        assert_eq!(after_first_frame.window_controls.size.width, px(136.0));
        assert_eq!(after_first_frame.always_on_top.size.width, px(34.0));
        assert_eq!(after_first_frame.minimize.size.width, px(34.0));
        assert_eq!(after_first_frame.maximize.size.width, px(34.0));
        assert_eq!(after_first_frame.close.size.width, px(34.0));
        assert_eq!(
            after_first_frame.always_on_top.right(),
            after_first_frame.minimize.left()
        );
        assert_eq!(
            after_first_frame.minimize.right(),
            after_first_frame.maximize.left()
        );
        assert_eq!(
            after_first_frame.maximize.right(),
            after_first_frame.close.left()
        );
        assert_eq!(
            after_first_frame.close.right(),
            after_first_frame.window_controls.right()
        );

        let frame_bounds = cx.debug_bounds("test-rdp-frame").expect("RDP frame");
        assert_eq!(frame_bounds, after_first_frame.tab_content);

        cx.update(|window, cx| {
            rdp.update(cx, |rdp, cx| {
                rdp.set_reconnecting(cx);
            });
            window.refresh();
        });
        cx.run_until_parked();

        let while_reconnecting = window_chrome_bounds(&mut cx);
        assert_eq!(
            after_first_frame, while_reconnecting,
            "the last presented RDP frame must keep window chrome anchored while reconnecting"
        );
        assert!(cx.debug_bounds("test-rdp-frame").is_some());
        assert!(cx.debug_bounds("test-rdp-status-overlay").is_none());

        cx.update(|window, cx| {
            rdp.update(cx, |rdp, cx| {
                rdp.set_connected(cx);
                rdp.set_frame(rdp_sized_test_frame(1600, 900), cx);
            });
            window.refresh();
        });
        cx.run_until_parked();

        let after_reconnect = window_chrome_bounds(&mut cx);
        assert_eq!(
            after_first_frame, after_reconnect,
            "the first frame after reconnect must not move window chrome"
        );
        assert_eq!(
            cx.debug_bounds("test-rdp-frame")
                .expect("reconnected frame"),
            after_reconnect.tab_content
        );
    }

    #[test]
    fn connection_status_badges_follow_securecrt_semantics() {
        let icons = |status, locked| {
            connection_status_badges(status, locked)
                .into_iter()
                .map(|(icon, _)| icon)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            icons(Some(TabConnectionStatus::Connected), false),
            vec![IconName::StatusConnected]
        );
        assert_eq!(
            icons(Some(TabConnectionStatus::Connected), true),
            vec![IconName::StatusConnectedLocked],
            "locked and connected is a single combined badge"
        );
        assert_eq!(
            icons(Some(TabConnectionStatus::Disconnected), false),
            vec![IconName::StatusDisconnected]
        );
        assert_eq!(
            icons(Some(TabConnectionStatus::Disconnected), true),
            vec![IconName::StatusDisconnected],
            "disconnected must win over the lock badge"
        );
        assert_eq!(
            icons(Some(TabConnectionStatus::Connecting), false),
            Vec::<IconName>::new(),
            "connecting shows no badge"
        );
        assert_eq!(icons(None, true), Vec::<IconName>::new());
    }

    /// 打开一个带固定标签与常规标签的测试窗口，返回窗口与容器句柄。
    fn open_middle_click_window(
        cx: &mut TestAppContext,
        regular_ids: &[&'static str],
        uncloseable_ids: &[&'static str],
        pinned_ids: &[&'static str],
    ) -> (gpui::WindowHandle<Root>, Entity<TabContainer>) {
        let captured = Arc::new(Mutex::new(None));
        let captured_for_window = captured.clone();
        let window = cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Theme::default());
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(px(1000.0), px(600.0)),
                        cx,
                    ))),
                    ..Default::default()
                },
                |window, cx| {
                    let pinned_items: Vec<TabItem> = pinned_ids
                        .iter()
                        .map(|id| {
                            let view = cx.new(|cx| TestTab::new(id, cx));
                            TabItem::new(*id, "test", view)
                        })
                        .collect();
                    let regular_items: Vec<TabItem> = regular_ids
                        .iter()
                        .map(|id| {
                            let view = cx.new(|cx| {
                                if uncloseable_ids.contains(id) {
                                    TestTab::uncloseable(id, cx)
                                } else {
                                    TestTab::new(id, cx)
                                }
                            });
                            TabItem::new(*id, "test", view)
                        })
                        .collect();
                    let container = cx.new(|cx| TabContainer::new(window, cx));
                    container.update(cx, |tabs, cx| {
                        for item in pinned_items {
                            tabs.add_pinned_tab(item, cx);
                        }
                        for item in regular_items {
                            tabs.add_and_activate_tab_with_focus(item, window, cx);
                        }
                    });
                    *captured_for_window.lock().expect("capture lock") = Some(container.clone());
                    let root = cx.new(|_| TestWindow {
                        tab_container: container,
                    });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });
        (
            window,
            captured
                .lock()
                .expect("capture lock")
                .take()
                .expect("tab container is captured"),
        )
    }

    fn middle_click_tab(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} must be laid out"));
        let point = bounds.center();
        cx.simulate_mouse_down(point, MouseButton::Middle, gpui::Modifiers::default());
        cx.simulate_mouse_up(point, MouseButton::Middle, gpui::Modifiers::default());
        cx.run_until_parked();
    }

    fn regular_tab_ids(
        container: &Entity<TabContainer>,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        cx.update(|_, cx| {
            container
                .read(cx)
                .tabs()
                .iter()
                .map(|tab| tab.id().to_string())
                .collect()
        })
    }

    #[gpui::test]
    fn middle_click_closes_a_tab_without_hitting_the_close_button(cx: &mut TestAppContext) {
        let (window, container) =
            open_middle_click_window(cx, &["first", "second", "third"], &[], &["home"]);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        assert_eq!(
            vec![
                "first".to_string(),
                "second".to_string(),
                "third".to_string()
            ],
            regular_tab_ids(&container, &mut cx)
        );

        // 让 "first" 成为活动标签，中键要关闭的是背景里的最后一个标签。
        cx.update(|window, cx| {
            container.update(cx, |tabs, cx| tabs.set_active_index(0, window, cx));
        });
        cx.run_until_parked();

        // 中键落在标签中部，而不是右侧 × 上，也应关闭对应标签。
        middle_click_tab(&mut cx, "tab-container.tab-2");

        assert_eq!(
            vec!["first".to_string(), "second".to_string()],
            regular_tab_ids(&container, &mut cx),
            "middle click must close only the tab under the cursor"
        );
        assert_eq!(
            Some("first"),
            cx.update(|_, cx| container
                .read(cx)
                .active_tab()
                .map(|tab| tab.id().to_string()))
                .as_deref(),
            "closing a background tab must not steal activation from the active tab"
        );

        assert!(
            cx.update(|_, cx| container.read(cx).has_pinned_tab_by_id("home")),
            "middle click must not drop the pinned tab"
        );
    }

    #[gpui::test]
    fn middle_click_respects_uncloseable_tabs_and_leaves_left_click_alone(cx: &mut TestAppContext) {
        let (window, container) =
            open_middle_click_window(cx, &["sticky", "plain"], &["sticky"], &["home"]);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        middle_click_tab(&mut cx, "tab-container.tab-0");
        assert_eq!(
            vec!["sticky".to_string(), "plain".to_string()],
            regular_tab_ids(&container, &mut cx),
            "a non-closeable tab must survive middle click"
        );

        middle_click_tab(&mut cx, "tab-container.pinned-tab-0");
        assert_eq!(
            1,
            cx.update(|_, cx| container.read(cx).pinned_tab_count()),
            "pinned tabs have no close affordance, so middle click must not remove them"
        );

        // 左键仍然只负责切换激活，不关闭标签。
        let active_bounds = cx
            .debug_bounds("tab-container.tab-1")
            .expect("plain tab bounds");
        let point = active_bounds.center();
        cx.simulate_mouse_down(point, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(point, MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();

        assert_eq!(
            vec!["sticky".to_string(), "plain".to_string()],
            regular_tab_ids(&container, &mut cx)
        );
        assert_eq!(
            Some("plain"),
            cx.update(|_, cx| container
                .read(cx)
                .active_tab()
                .map(|tab| tab.id().to_string()))
                .as_deref()
        );
    }

    #[gpui::test]
    fn double_click_action_setting_controls_tab_double_click_behavior(cx: &mut TestAppContext) {
        let (window, container) =
            open_middle_click_window(cx, &["first", "second"], &[], &["home"]);
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let mut settings = AppSettings::default();
            settings.tab_double_click_action = TabDoubleClickAction::None;
            cx.set_global(settings);
            window.refresh();
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            container.update(cx, |tabs, cx| tabs.handle_tab_double_click(0, window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            vec!["first".to_string(), "second".to_string()],
            regular_tab_ids(&container, &mut cx)
        );
        assert!(cx.update(|_, cx| container.read(cx).renaming_tab_id.is_none()));

        cx.update(|window, cx| {
            let mut settings = AppSettings::default();
            settings.tab_double_click_action = TabDoubleClickAction::RenameTab;
            cx.set_global(settings);
            container.update(cx, |tabs, cx| tabs.handle_tab_double_click(0, window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            Some("first"),
            cx.update(|_, cx| container
                .read(cx)
                .renaming_tab_id
                .as_deref()
                .map(str::to_string))
                .as_deref()
        );

        cx.update(|window, cx| {
            container.update(cx, |tabs, cx| {
                tabs.commit_rename_tab_by_id("first", "first".to_string(), window, cx);
            });
            let mut settings = AppSettings::default();
            settings.tab_double_click_action = TabDoubleClickAction::CloseTab;
            cx.set_global(settings);
            container.update(cx, |tabs, cx| tabs.handle_tab_double_click(1, window, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            vec!["first".to_string()],
            regular_tab_ids(&container, &mut cx)
        );
    }

    #[test]
    fn tab_identity_color_is_stable_and_distinguishes_six_common_window_tabs() {
        let ids = [
            "terminal-6",
            "terminal-3",
            "terminal-2",
            "terminal-1",
            "terminal-15",
            "terminal-7",
        ];
        let colors: Vec<_> = ids
            .iter()
            .map(|id| tab_identity_color_index(id, 6))
            .collect();
        let unique: HashSet<_> = colors.iter().copied().collect();

        assert_eq!(6, unique.len(), "六个标签应命中六个不同色阶");
        for id in ids {
            assert_eq!(
                tab_identity_color_index(id, 6),
                tab_identity_color_index(id, 6),
                "同一个窗口的图标标识色在重排/切换后必须保持不变"
            );
        }
    }
}
