mod column;
mod delegate;
pub mod filter_panel;
mod filter_state;
pub mod find;
pub(crate) mod loading;
#[cfg(test)]
mod resize_handle_tests;
#[cfg(test)]
mod row_selection_tests;
pub mod selection;
mod state;
pub mod tsv;

#[cfg(test)]
mod filter_commit_tests;

#[cfg(test)]
mod header_height_tests;

use std::collections::HashSet;

use gpui::{Action, App, KeyBinding, Keystroke, Unbind};
use gpui_component::Size;

pub(crate) use column::{ColGroup, DragColumn, DragSelectCell, ResizeColumn};
pub use column::{Column, ColumnFixed, ColumnSort};
pub use delegate::{CellEditor, EditTableDelegate};
pub use filter_panel::{FilterValue, FilterValueKey};
pub use filter_state::FilterState;
pub use find::{FindMatch, FindOutcome, SearchPanel, SearchPanelEvent};
pub use selection::{CellCoord, CellRange, TableSelection};
use state::{
    Cancel, Copy, Find, Paste, SelectAll, SelectDown, SelectFirst, SelectLast, SelectPageDown,
    SelectPageUp, SelectUp,
};
pub use state::{EditTableEvent, EditTableState, TableVisibleRange};
pub use state::{FindNext, FindPrevious};

const CONTEXT: &str = "EditTable";

/// 宿主自己渲染查找输入框时用的键盘上下文。
///
/// 输入框在宿主（例如数据网格工具栏）那边，不在 [`CONTEXT`] 的节点下，
/// 所以表格那套 Cmd/Ctrl+G、Cmd/Ctrl+Shift+G 绑定落不到它头上——焦点在框里
/// 时按 Cmd+G 会静默落空。宿主给输入框所在容器挂上这个上下文，就能复用
/// 同一份动作与（可重绑的）键位继续上下跳。
pub const HOSTED_FIND_CONTEXT: &str = "EditTableHostedFind";

gpui::actions!(edit_table, [SelectPrevColumn, SelectNextColumn]);

/// 初始化 EditTable 的键盘绑定
pub fn init(cx: &mut App, keybindings: &TableKeybindings) {
    cx.bind_keys(init_keybindings(keybindings, cx));
}

pub fn refresh_keybindings(cx: &mut App, keybindings: TableKeybindings) {
    cx.bind_keys(refreshable_keybindings(cx, &keybindings));
}

#[derive(Clone, Debug)]
pub struct TableKeybindings {
    cancel: Vec<String>,
    copy: Vec<String>,
    paste: Vec<String>,
    select_all: Vec<String>,
    find: Vec<String>,
    find_next: Vec<String>,
    find_previous: Vec<String>,
}

impl TableKeybindings {
    pub fn new(
        cancel: Vec<String>,
        copy: Vec<String>,
        paste: Vec<String>,
        select_all: Vec<String>,
    ) -> Self {
        let defaults = Self::default();
        Self {
            cancel,
            copy,
            paste,
            select_all,
            ..defaults
        }
    }

    /// 覆盖表格查找键位（Cmd/Ctrl+F、Cmd/Ctrl+G、Cmd/Ctrl+Shift+G）。
    pub fn with_find(
        mut self,
        find: Vec<String>,
        find_next: Vec<String>,
        find_previous: Vec<String>,
    ) -> Self {
        self.find = find;
        self.find_next = find_next;
        self.find_previous = find_previous;
        self
    }

    /// 打开查找的键位（供设置页与契约测试共用默认值来源）。
    pub fn find_shortcuts(&self) -> Vec<String> {
        self.find.clone()
    }

    /// 跳到下一个命中的键位。
    pub fn find_next_shortcuts(&self) -> Vec<String> {
        self.find_next.clone()
    }

    /// 跳到上一个命中的键位。
    pub fn find_previous_shortcuts(&self) -> Vec<String> {
        self.find_previous.clone()
    }
}

impl Default for TableKeybindings {
    fn default() -> Self {
        Self {
            cancel: vec!["escape".to_string()],
            copy: vec![table_platform_shortcut("cmd-c", "ctrl-c").to_string()],
            paste: vec![table_platform_shortcut("cmd-v", "ctrl-v").to_string()],
            select_all: vec![table_platform_shortcut("cmd-a", "ctrl-a").to_string()],
            find: vec![table_platform_shortcut("cmd-f", "ctrl-f").to_string()],
            find_next: vec![table_platform_shortcut("cmd-g", "ctrl-g").to_string()],
            find_previous: vec![table_platform_shortcut("cmd-shift-g", "ctrl-shift-g").to_string()],
        }
    }
}

/// 动态字符串构造 KeyBinding（gpui-fast v0.1.12 起 KeyBinding::new 只收 &'static str）。
fn load_dynamic_keybinding<A: Action>(
    keystrokes: &str,
    action: A,
    context: Option<&str>,
    cx: &App,
) -> KeyBinding {
    let context_predicate = context.map(|context| {
        gpui::KeyBindingContextPredicate::parse(context)
            .unwrap()
            .into()
    });
    KeyBinding::load(
        keystrokes,
        Box::new(action),
        context_predicate,
        false,
        None,
        cx,
    )
    .unwrap()
}

/// 编译目标对应的 gpui `OperatingSystem`。
fn current_os() -> gpui::OperatingSystem {
    match std::env::consts::OS {
        "macos" => gpui::OperatingSystem::Mac,
        "windows" => gpui::OperatingSystem::Windows,
        "linux" => gpui::OperatingSystem::Linux,
        "freebsd" => gpui::OperatingSystem::FreeBsd,
        "ios" => gpui::OperatingSystem::Ios,
        "android" => gpui::OperatingSystem::Android,
        _ => gpui::OperatingSystem::Unknown,
    }
}

fn init_keybindings(bindings: &TableKeybindings, cx: &App) -> Vec<KeyBinding> {
    let mut keybindings = Vec::new();
    keybindings.extend(
        bindings
            .cancel
            .iter()
            .map(|key| load_dynamic_keybinding(key, Cancel, Some(CONTEXT), cx)),
    );
    keybindings.extend([
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("left", SelectPrevColumn, Some(CONTEXT)),
        KeyBinding::new("right", SelectNextColumn, Some(CONTEXT)),
        KeyBinding::new("home", SelectFirst, Some(CONTEXT)),
        KeyBinding::new("end", SelectLast, Some(CONTEXT)),
        KeyBinding::new("pageup", SelectPageUp, Some(CONTEXT)),
        KeyBinding::new("pagedown", SelectPageDown, Some(CONTEXT)),
    ]);
    keybindings.extend(
        bindings
            .copy
            .iter()
            .map(|key| load_dynamic_keybinding(key, Copy, Some(CONTEXT), cx)),
    );
    keybindings.extend(
        bindings
            .paste
            .iter()
            .map(|key| load_dynamic_keybinding(key, Paste, Some(CONTEXT), cx)),
    );
    keybindings.extend(
        bindings
            .select_all
            .iter()
            .map(|key| load_dynamic_keybinding(key, SelectAll, Some(CONTEXT), cx)),
    );
    keybindings.extend([
        KeyBinding::new("tab", SelectNextColumn, Some(CONTEXT)),
        KeyBinding::new("shift-tab", SelectPrevColumn, Some(CONTEXT)),
    ]);
    keybindings.extend(
        bindings
            .find
            .iter()
            .map(|key| load_dynamic_keybinding(key, Find, Some(CONTEXT), cx)),
    );
    keybindings.extend(
        bindings
            .find_next
            .iter()
            .map(|key| load_dynamic_keybinding(key, FindNext, Some(CONTEXT), cx)),
    );
    keybindings.extend(
        bindings
            .find_previous
            .iter()
            .map(|key| load_dynamic_keybinding(key, FindPrevious, Some(CONTEXT), cx)),
    );
    keybindings.extend(
        bindings
            .find_next
            .iter()
            .map(|key| load_dynamic_keybinding(key, FindNext, Some(HOSTED_FIND_CONTEXT), cx)),
    );
    keybindings.extend(
        bindings
            .find_previous
            .iter()
            .map(|key| load_dynamic_keybinding(key, FindPrevious, Some(HOSTED_FIND_CONTEXT), cx)),
    );
    keybindings
}

fn refreshable_keybindings(cx: &App, bindings: &TableKeybindings) -> Vec<KeyBinding> {
    let mut keybindings = Vec::new();
    keybindings.extend(rebind_keybindings(
        cx,
        &["escape"],
        &bindings.cancel,
        Some(CONTEXT),
        Cancel,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-c", "ctrl-c")],
        &bindings.copy,
        Some(CONTEXT),
        Copy,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-v", "ctrl-v")],
        &bindings.paste,
        Some(CONTEXT),
        Paste,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-a", "ctrl-a")],
        &bindings.select_all,
        Some(CONTEXT),
        SelectAll,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-f", "ctrl-f")],
        &bindings.find,
        Some(CONTEXT),
        Find,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-g", "ctrl-g")],
        &bindings.find_next,
        Some(CONTEXT),
        FindNext,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-shift-g", "ctrl-shift-g")],
        &bindings.find_previous,
        Some(CONTEXT),
        FindPrevious,
    ));
    // 宿主渲染的查找输入框同样要能上下跳，键位跟随同一份用户配置。
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-g", "ctrl-g")],
        &bindings.find_next,
        Some(HOSTED_FIND_CONTEXT),
        FindNext,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        &[table_platform_shortcut("cmd-shift-g", "ctrl-shift-g")],
        &bindings.find_previous,
        Some(HOSTED_FIND_CONTEXT),
        FindPrevious,
    ));
    keybindings
}

fn rebind_keybindings<A>(
    cx: &App,
    defaults: &[&str],
    current: &[String],
    context: Option<&str>,
    action: A,
) -> Vec<KeyBinding>
where
    A: Action + Clone,
{
    let active = cx
        .key_bindings()
        .borrow()
        .bindings_for_action(&action)
        .map(binding_shortcut)
        .collect::<Vec<_>>();
    // 仅定向解绑当前 action 的旧绑定，避免 NoAction 误杀同键位的其他全局/上级快捷键
    let unbind_action = Unbind(action.name().into());
    let mut keybindings = shadow_shortcuts(defaults, current, active)
        .into_iter()
        .map(|key| load_dynamic_keybinding(&key, unbind_action.clone(), context, cx))
        .collect::<Vec<_>>();
    keybindings.extend(
        current
            .iter()
            .map(|key| load_dynamic_keybinding(key, action.clone(), context, cx)),
    );
    keybindings
}

fn shadow_shortcuts(
    defaults: &[&str],
    current: &[String],
    active: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    defaults
        .iter()
        .map(|key| key.to_string())
        .chain(active)
        .chain(current.iter().cloned())
        .filter(|key| {
            Keystroke::parse_with_os(key, current_os()).is_ok() && seen.insert(key.clone())
        })
        .collect()
}

fn binding_shortcut(binding: &KeyBinding) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.display(current_os()).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn table_platform_shortcut(macos: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        macos
    } else {
        other
    }
}

#[derive(Clone, Copy, Default)]
pub struct ScrollbarVisible {
    pub right: bool,
    pub bottom: bool,
}

impl ScrollbarVisible {
    pub fn all() -> Self {
        Self {
            right: true,
            bottom: true,
        }
    }

    pub fn none() -> Self {
        Self {
            right: false,
            bottom: false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct TableOptions {
    pub size: Size,
    pub stripe: bool,
    pub scrollbar_visible: ScrollbarVisible,
}

impl Default for TableOptions {
    fn default() -> Self {
        Self {
            size: Size::Medium,
            stripe: true,
            scrollbar_visible: ScrollbarVisible::all(),
        }
    }
}

pub struct EditTable;

impl EditTable {
    pub fn new<D: EditTableDelegate>(
        state: &gpui::Entity<EditTableState<D>>,
    ) -> gpui::Entity<EditTableState<D>> {
        state.clone()
    }
}
