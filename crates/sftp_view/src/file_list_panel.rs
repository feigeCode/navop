use gpui::{
    Anchor, AnyElement, App, Bounds, Context, Entity, ExternalDragPayload, FileDragPaths,
    FocusHandle, Focusable, IntoElement, ListSizingBehavior, MouseButton, MouseDownEvent,
    MouseUpEvent, ParentElement, Point, Render, Styled, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Icon, InteractiveElementExt, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement,
    tooltip::Tooltip,
    v_flex,
};
use one_assets::IconName;
use one_ui::ContentState;
use one_ui::IconSize;
use remote_file_editor::{external_editor_menu_label, external_editors_for_file};
use rust_i18n::t;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::SystemTime;

use crate::endpoint::DragSource;
use crate::file_list_preferences::{
    FileListPreferenceScope, load_hidden_columns, save_hidden_columns,
};

const FILE_ROW_HEIGHT: gpui::Pixels = px(44.);
const NAME_COLUMN_WIDTH: gpui::Pixels = px(250.);
const MODIFIED_COLUMN_WIDTH: gpui::Pixels = px(180.);
const SIZE_COLUMN_WIDTH: gpui::Pixels = px(100.);
const KIND_COLUMN_WIDTH: gpui::Pixels = px(80.);
const OWNER_COLUMN_WIDTH: gpui::Pixels = px(120.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileColumn {
    Name,
    Modified,
    Size,
    Kind,
    Owner,
}

impl FileColumn {
    const ALL: [Self; 5] = [
        Self::Name,
        Self::Modified,
        Self::Size,
        Self::Kind,
        Self::Owner,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Modified => "modified",
            Self::Size => "size",
            Self::Kind => "kind",
            Self::Owner => "owner",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Name => t!("File.column_name").to_string(),
            Self::Modified => t!("File.column_modified").to_string(),
            Self::Size => t!("File.column_size").to_string(),
            Self::Kind => t!("File.column_kind").to_string(),
            Self::Owner => t!("File.column_owner").to_string(),
        }
    }

    fn width(self) -> gpui::Pixels {
        match self {
            Self::Name => NAME_COLUMN_WIDTH,
            Self::Modified => MODIFIED_COLUMN_WIDTH,
            Self::Size => SIZE_COLUMN_WIDTH,
            Self::Kind => KIND_COLUMN_WIDTH,
            Self::Owner => OWNER_COLUMN_WIDTH,
        }
    }

    fn sort_column(self) -> SortColumn {
        match self {
            Self::Name => SortColumn::Name,
            Self::Modified => SortColumn::Modified,
            Self::Size => SortColumn::Size,
            Self::Kind => SortColumn::Kind,
            Self::Owner => SortColumn::Owner,
        }
    }

    fn can_hide(self) -> bool {
        self != Self::Name
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileContextMenuCapabilities {
    is_remote: bool,
    supports_entry_mutation: bool,
    supports_remote_editing: bool,
    supports_favorite: bool,
    supports_delete: bool,
    supports_upload_picker: bool,
}

fn file_context_menu_capabilities(source: DragSource) -> FileContextMenuCapabilities {
    match source {
        DragSource::LocalLeft => FileContextMenuCapabilities {
            is_remote: false,
            supports_entry_mutation: true,
            supports_remote_editing: false,
            supports_favorite: true,
            supports_delete: true,
            supports_upload_picker: true,
        },
        DragSource::RemoteLeft => FileContextMenuCapabilities {
            is_remote: true,
            supports_entry_mutation: false,
            supports_remote_editing: false,
            supports_favorite: false,
            supports_delete: false,
            supports_upload_picker: false,
        },
        DragSource::RemoteRight => FileContextMenuCapabilities {
            is_remote: true,
            supports_entry_mutation: true,
            supports_remote_editing: true,
            supports_favorite: true,
            supports_delete: true,
            supports_upload_picker: true,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectoryContextMenuCapabilities {
    supports_entry_mutation: bool,
    supports_favorite: bool,
    supports_upload_picker: bool,
}

fn directory_context_menu_capabilities(source: DragSource) -> DirectoryContextMenuCapabilities {
    let file_capabilities = file_context_menu_capabilities(source);
    DirectoryContextMenuCapabilities {
        supports_entry_mutation: file_capabilities.supports_entry_mutation,
        supports_favorite: file_capabilities.supports_favorite,
        supports_upload_picker: file_capabilities.is_remote
            && file_capabilities.supports_upload_picker,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferMenuAction {
    Upload,
    Download,
    TransferToLeft,
    TransferToRight,
}

fn transfer_menu_action(source: DragSource, opposite_is_remote: bool) -> TransferMenuAction {
    match source {
        DragSource::LocalLeft => TransferMenuAction::Upload,
        DragSource::RemoteLeft => TransferMenuAction::TransferToRight,
        DragSource::RemoteRight if opposite_is_remote => TransferMenuAction::TransferToLeft,
        DragSource::RemoteRight => TransferMenuAction::Download,
    }
}

#[derive(Clone, Debug)]
pub struct FileItem {
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
    pub is_dir: bool,
    /// 符号链接且目标为目录：仅用于图标、排序与双击进入等浏览判断。
    /// 删除/复制/递归传输等写操作仍按 `is_dir`（链接本身）处理。
    pub is_symlink_to_dir: bool,
    pub permissions: String,
    pub owner: Option<String>,
    pub directory_size: DirectorySizeState,
}

impl FileItem {
    /// 浏览语义下是否按目录处理：真实目录，或指向目录的符号链接。
    pub fn is_browsable_dir(&self) -> bool {
        self.is_dir || self.is_symlink_to_dir
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DirectorySizeState {
    #[default]
    Unknown,
    Calculating,
    Ready(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortColumn {
    Name,
    Modified,
    Size,
    Kind,
    Owner,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortOrder {
    Ascending,
    Descending,
}

pub(crate) fn format_file_size(size: u64) -> String {
    if size == 0 {
        return "0 B".to_string();
    }
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if size >= GB {
        format!("{:.2} GB", size as f64 / GB as f64)
    } else if size >= MB {
        format!("{:.2} MB", size as f64 / MB as f64)
    } else if size >= KB {
        format!("{:.2} kB", size as f64 / KB as f64)
    } else {
        format!("{} B", size)
    }
}

fn size_sort_key(item: &FileItem) -> (u8, u64) {
    if !item.is_browsable_dir() {
        return (0, item.size);
    }

    match item.directory_size {
        DirectorySizeState::Ready(size) => (0, size),
        DirectorySizeState::Calculating => (1, 0),
        DirectorySizeState::Unknown => (2, 0),
    }
}

fn size_label(item: &FileItem) -> String {
    if !item.is_browsable_dir() {
        return format_file_size(item.size);
    }

    match item.directory_size {
        DirectorySizeState::Unknown => t!("File.calculate").to_string(),
        DirectorySizeState::Calculating => t!("File.calculating").to_string(),
        DirectorySizeState::Ready(size) => format_file_size(size),
    }
}

fn format_modified_time(time: SystemTime) -> String {
    let datetime: chrono::DateTime<chrono::Local> = time.into();
    datetime.format("%m/%d/%Y, %I:%M %p").to_string()
}

fn get_file_kind(name: &str) -> String {
    if let Some(ext) = name.rsplit('.').next() {
        if ext != name {
            return ext.to_lowercase();
        }
    }
    "file".to_string()
}

fn display_file_name(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            '\n' | '\r' | '\t' => ' ',
            ch if ch.is_control() => '?',
            ch => ch,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionMode {
    Replace,
    Toggle,
    Range,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileListContentState {
    EmptyDirectory,
    NoResults,
    NoVisibleFiles,
}

fn file_list_content_state(
    item_count: usize,
    filtered_count: usize,
    has_query: bool,
) -> Option<FileListContentState> {
    if item_count == 0 {
        Some(FileListContentState::EmptyDirectory)
    } else if filtered_count == 0 && has_query {
        Some(FileListContentState::NoResults)
    } else if filtered_count == 0 {
        Some(FileListContentState::NoVisibleFiles)
    } else {
        None
    }
}

fn selection_mode(shift_pressed: bool, multi_select: bool) -> SelectionMode {
    if shift_pressed {
        SelectionMode::Range
    } else if multi_select {
        SelectionMode::Toggle
    } else {
        SelectionMode::Replace
    }
}

fn apply_selection_mode(
    selected_indices: &mut HashSet<usize>,
    anchor_index: &mut Option<usize>,
    row_ix: usize,
    mode: SelectionMode,
) {
    match mode {
        SelectionMode::Replace => {
            selected_indices.clear();
            selected_indices.insert(row_ix);
            *anchor_index = Some(row_ix);
        }
        SelectionMode::Toggle => {
            if !selected_indices.remove(&row_ix) {
                selected_indices.insert(row_ix);
            }
            *anchor_index = Some(row_ix);
        }
        SelectionMode::Range => {
            let anchor = anchor_index.unwrap_or(row_ix);
            let start = anchor.min(row_ix);
            let end = anchor.max(row_ix);
            selected_indices.clear();
            selected_indices.extend(start..=end);
            anchor_index.get_or_insert(row_ix);
        }
    }
}

pub struct FileListPanel {
    current_path: String,
    is_remote: bool,
    drag_source: DragSource,
    opposite_is_remote: bool,
    server_archive_supported: bool,

    items: Vec<FileItem>,
    filtered_indices: Vec<usize>,
    selected_indices: HashSet<usize>,
    selection_anchor_index: Option<usize>,
    sort_column: SortColumn,
    sort_order: SortOrder,
    column_preference_scope: FileListPreferenceScope,
    hidden_columns: BTreeSet<String>,

    show_hidden: bool,
    search_query: String,
    search_input: Entity<InputState>,

    path_editing: bool,
    path_input: Entity<InputState>,

    scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
    external_drag_started: Rc<RefCell<Option<DraggedFileItems>>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl FileListPanel {
    pub fn new(
        initial_path: String,
        is_remote: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let path_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t!("Placeholder.path").to_string()));
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("Placeholder.search").to_string())
        });
        let column_preference_scope = if is_remote {
            FileListPreferenceScope::Right
        } else {
            FileListPreferenceScope::Left
        };
        let hidden_columns = load_hidden_columns(column_preference_scope);

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(
            &path_input,
            |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.on_path_input_enter(cx);
                }
                InputEvent::Blur => {
                    this.cancel_path_editing(cx);
                }
                _ => {}
            },
        ));

        subscriptions.push(
            cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    let text = input.read(cx).text().to_string();
                    this.on_search_change(text, cx);
                }
            }),
        );

        Self {
            current_path: initial_path,
            is_remote,
            drag_source: if is_remote {
                DragSource::RemoteRight
            } else {
                DragSource::LocalLeft
            },
            opposite_is_remote: false,
            server_archive_supported: false,
            items: Vec::new(),
            filtered_indices: Vec::new(),
            selected_indices: HashSet::new(),
            selection_anchor_index: None,
            sort_column: SortColumn::Name,
            sort_order: SortOrder::Ascending,
            column_preference_scope,
            hidden_columns,
            show_hidden: false,
            search_query: String::new(),
            search_input,
            path_editing: false,
            path_input,
            scroll_handle: UniformListScrollHandle::new(),
            focus_handle,
            external_drag_started: Rc::new(RefCell::new(None)),
            _subscriptions: subscriptions,
        }
    }

    pub fn set_left_endpoint(&mut self, is_remote: bool, cx: &mut Context<Self>) {
        self.is_remote = is_remote;
        self.drag_source = if is_remote {
            DragSource::RemoteLeft
        } else {
            DragSource::LocalLeft
        };
        self.clear_selection();
        cx.notify();
    }

    pub fn set_opposite_endpoint_remote(&mut self, is_remote: bool, cx: &mut Context<Self>) {
        if self.opposite_is_remote == is_remote {
            return;
        }
        self.opposite_is_remote = is_remote;
        cx.notify();
    }

    pub fn set_server_archive_supported(&mut self, supported: bool, cx: &mut Context<Self>) {
        if self.server_archive_supported == supported {
            return;
        }
        self.server_archive_supported = supported;
        cx.notify();
    }

    pub fn set_items(&mut self, items: Vec<FileItem>, cx: &mut Context<Self>) {
        self.items = items;
        self.clear_selection();
        self.sort_items();
        self.apply_filter();
        cx.notify();
    }

    pub fn set_directory_size_state(
        &mut self,
        full_path: &str,
        state: DirectorySizeState,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_remote = self.is_remote;
        let current_path = self.current_path.clone();
        let Some(item) = self.items.iter_mut().find(|item| {
            let item_path = if is_remote {
                if current_path.ends_with('/') {
                    format!("{}{}", current_path, item.name)
                } else {
                    format!("{}/{}", current_path, item.name)
                }
            } else {
                std::path::Path::new(&current_path)
                    .join(&item.name)
                    .to_string_lossy()
                    .to_string()
            };
            item.is_browsable_dir() && item_path == full_path
        }) else {
            return false;
        };

        item.directory_size = state;
        if self.sort_column == SortColumn::Size {
            self.sort_items();
            self.apply_filter();
            self.clear_selection();
        }
        cx.notify();
        true
    }

    pub fn set_path(&mut self, path: String, _window: &mut Window, cx: &mut Context<Self>) {
        self.current_path = path;
        self.path_editing = false;
        cx.notify();
    }

    pub fn set_current_path(&mut self, path: String, cx: &mut Context<Self>) {
        self.current_path = path;
        cx.notify();
    }

    pub fn current_path(&self) -> &str {
        &self.current_path
    }

    fn cancel_path_editing(&mut self, cx: &mut Context<Self>) {
        self.path_editing = false;
        cx.notify();
    }

    fn on_path_input_enter(&mut self, cx: &mut Context<Self>) {
        let new_path = self.path_input.read(cx).text().to_string();
        if !new_path.is_empty() && new_path != self.current_path {
            cx.emit(FileListPanelEvent::PathChanged(new_path));
        }
        self.path_editing = false;
        cx.notify();
    }

    fn on_search_change(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_query = query;
        self.apply_filter();
        self.clear_selection();
        cx.notify();
    }

    fn apply_filter(&mut self) {
        let query = self.search_query.to_lowercase();
        let show_hidden = self.show_hidden;

        self.filtered_indices = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                // 隐藏文件过滤：以 . 开头的文件
                if !show_hidden && item.name.starts_with('.') {
                    return false;
                }
                // 搜索过滤
                if query.is_empty() {
                    true
                } else {
                    item.name.to_lowercase().contains(&query)
                }
            })
            .map(|(i, _)| i)
            .collect();
    }

    /// 切换隐藏文件显示
    pub fn toggle_show_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.apply_filter();
        self.clear_selection();
        cx.notify();
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn selected_items(&self, _cx: &App) -> Vec<FileItem> {
        self.selected_indices
            .iter()
            .filter_map(|&filtered_ix| {
                self.filtered_indices
                    .get(filtered_ix)
                    .and_then(|&real_ix| self.items.get(real_ix).cloned())
            })
            .collect()
    }

    /// 获取用于拖拽的文件项列表
    /// 如果 filtered_ix 在选中列表中，返回所有选中的文件；否则只返回当前文件
    pub fn get_drag_items(&self, filtered_ix: usize) -> Vec<(usize, FileItem)> {
        if self.selected_indices.contains(&filtered_ix) && self.selected_indices.len() > 1 {
            // 当前文件在选中列表中，返回所有选中的文件
            self.selected_indices
                .iter()
                .filter_map(|&idx| {
                    self.filtered_indices
                        .get(idx)
                        .and_then(|&real_ix| self.items.get(real_ix).cloned())
                        .map(|item| (idx, item))
                })
                .collect()
        } else {
            // 当前文件不在选中列表中，只返回当前文件
            self.filtered_indices
                .get(filtered_ix)
                .and_then(|&real_ix| self.items.get(real_ix).cloned())
                .map(|item| vec![(filtered_ix, item)])
                .unwrap_or_default()
        }
    }

    /// 检查某个 filtered_ix 是否在选中列表中
    pub fn is_selected(&self, filtered_ix: usize) -> bool {
        self.selected_indices.contains(&filtered_ix)
    }

    /// 获取选中项的数量
    pub fn selected_count(&self) -> usize {
        self.selected_indices.len()
    }

    pub fn items(&self) -> &[FileItem] {
        &self.items
    }

    fn is_at_root(&self) -> bool {
        if self.is_remote {
            self.current_path == "/" || self.current_path == "." || self.current_path.is_empty()
        } else {
            self.current_path == "/" || std::path::Path::new(&self.current_path).parent().is_none()
        }
    }

    fn clear_selection(&mut self) {
        self.selected_indices.clear();
        self.selection_anchor_index = None;
    }

    fn select_row(&mut self, row_ix: usize, mode: SelectionMode) {
        apply_selection_mode(
            &mut self.selected_indices,
            &mut self.selection_anchor_index,
            row_ix,
            mode,
        );
    }

    fn select_context_target(&mut self, filtered_ix: usize, cx: &mut Context<Self>) {
        if self.selected_indices.contains(&filtered_ix) {
            return;
        }

        self.selected_indices.clear();
        self.selected_indices.insert(filtered_ix);
        self.selection_anchor_index = Some(filtered_ix);
        cx.notify();
    }

    fn set_sort(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        if self.sort_column == column {
            self.sort_order = match self.sort_order {
                SortOrder::Ascending => SortOrder::Descending,
                SortOrder::Descending => SortOrder::Ascending,
            };
        } else {
            self.sort_column = column;
            self.sort_order = SortOrder::Ascending;
        }
        self.sort_items();
        self.apply_filter();
        self.clear_selection();
        cx.notify();
    }

    fn is_column_visible(&self, column: FileColumn) -> bool {
        !column.can_hide() || !self.hidden_columns.contains(column.key())
    }

    fn toggle_column(&mut self, column: FileColumn, cx: &mut Context<Self>) {
        if !column.can_hide() {
            return;
        }

        if !self.hidden_columns.remove(column.key()) {
            self.hidden_columns.insert(column.key().to_string());
        }

        if let Err(error) = save_hidden_columns(self.column_preference_scope, &self.hidden_columns)
        {
            tracing::warn!("Failed to save SFTP file-list column settings: {error:#}");
        }
        cx.notify();
    }

    fn sort_items(&mut self) {
        let sort_column = self.sort_column;
        let sort_order = self.sort_order;

        self.items.sort_by(|a, b| {
            if a.is_browsable_dir() != b.is_browsable_dir() {
                return if a.is_browsable_dir() {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                };
            }

            let cmp = match sort_column {
                SortColumn::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortColumn::Modified => a.modified.cmp(&b.modified),
                SortColumn::Size => size_sort_key(a).cmp(&size_sort_key(b)),
                SortColumn::Kind => get_file_kind(&a.name).cmp(&get_file_kind(&b.name)),
                SortColumn::Owner => a
                    .owner
                    .as_deref()
                    .unwrap_or_default()
                    .to_lowercase()
                    .cmp(&b.owner.as_deref().unwrap_or_default().to_lowercase()),
            };

            match sort_order {
                SortOrder::Ascending => cmp,
                SortOrder::Descending => cmp.reverse(),
            }
        });
    }

    fn render_search_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let search_input = self.search_input.clone();
        let has_query = !self.search_query.is_empty();
        let filtered_count = self.filtered_indices.len();
        let total_count = self.items.len();

        h_flex()
            .h_8()
            .px_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                Icon::new(IconName::Search)
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div().flex_1().child(
                    Input::new(&search_input)
                        .xsmall()
                        .appearance(false)
                        .cleanable(has_query),
                ),
            )
            .when(has_query, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}/{}", filtered_count, total_count)),
                )
            })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sort_column = self.sort_column;
        let sort_order = self.sort_order;
        let view = cx.entity();
        let hidden_columns = self.hidden_columns.clone();
        let menu_id = match self.column_preference_scope {
            FileListPreferenceScope::Left => "left-file-list-columns",
            FileListPreferenceScope::Right => "right-file-list-columns",
        };

        let mut header = h_flex()
            .h(one_ui::theme_geometry().layout.list_header)
            .px_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().title_bar);

        for column in FileColumn::ALL {
            if self.is_column_visible(column) {
                header = header.child(self.render_header_cell(column, sort_column, sort_order, cx));
            }
        }

        header.child(
            div().ml_auto().child(
                Button::new(menu_id)
                    .ghost()
                    .small()
                    .compact()
                    .icon(IconName::Settings)
                    .tooltip(t!("File.configure_columns"))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, _cx| {
                        for column in FileColumn::ALL {
                            let checked =
                                !column.can_hide() || !hidden_columns.contains(column.key());
                            let column_view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(column.label())
                                    .checked(checked)
                                    .disabled(!column.can_hide())
                                    .on_click(window.listener_for(
                                        &column_view,
                                        move |this, _, _, cx| {
                                            this.toggle_column(column, cx);
                                        },
                                    )),
                            );
                        }
                        menu
                    }),
            ),
        )
    }

    fn render_header_cell(
        &self,
        column: FileColumn,
        current_sort: SortColumn,
        sort_order: SortOrder,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sort_column = column.sort_column();
        let is_sorted = current_sort == sort_column;
        let label = column.label();

        h_flex()
            .w(column.width())
            .h_full()
            .px_2()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .hover(|s| s.bg(cx.theme().list_active))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.set_sort(sort_column, cx);
                }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .when(is_sorted, |el| {
                el.child(
                    Icon::new(if sort_order == SortOrder::Ascending {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .xsmall()
                    .text_color(cx.theme().muted_foreground),
                )
            })
    }

    fn render_file_row(
        &self,
        ix: usize,
        item: &FileItem,
        full_path: &str,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let name = item.name.clone();
        let display_name = display_file_name(&name);
        let is_dir = item.is_browsable_dir();
        let modified = item.modified;
        let directory_size = item.directory_size;
        let size_path = full_path.to_string();
        let owner = item.owner.clone().unwrap_or_else(|| "-".to_string());

        h_flex()
            .h(FILE_ROW_HEIGHT)
            .px_2()
            .items_center()
            .when(is_selected, |el| el.bg(cx.theme().selection))
            .when(self.is_column_visible(FileColumn::Name), |row| {
                row.child(
                    h_flex()
                        .w(NAME_COLUMN_WIDTH)
                        .min_w_0()
                        .overflow_hidden()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(if is_dir {
                                IconName::Folder1
                            } else {
                                IconName::File
                            })
                            .color()
                            .with_size(IconSize::Large),
                        )
                        .child({
                            let tooltip_name = display_name.clone();
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id(("file-name", ix))
                                        .text_base()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(display_name.clone())
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tooltip_name.clone()).build(window, cx)
                                        }),
                                )
                                .when(!item.permissions.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(item.permissions.clone()),
                                    )
                                })
                        }),
                )
            })
            .when(self.is_column_visible(FileColumn::Modified), |row| {
                row.child(
                    div()
                        .w(MODIFIED_COLUMN_WIDTH)
                        .min_w_0()
                        .overflow_hidden()
                        .px_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(format_modified_time(modified)),
                )
            })
            .when(self.is_column_visible(FileColumn::Size), |row| {
                row.child(
                    div()
                        .id(("file-size", ix))
                        .w(SIZE_COLUMN_WIDTH)
                        .min_w_0()
                        .overflow_hidden()
                        .px_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .when(
                            is_dir && directory_size == DirectorySizeState::Unknown,
                            |el| {
                                el.cursor_pointer().text_color(cx.theme().link).on_click(
                                    cx.listener(move |_this, _, _window, cx| {
                                        cx.stop_propagation();
                                        cx.emit(FileListPanelEvent::CalculateSize {
                                            full_path: size_path.clone(),
                                        });
                                    }),
                                )
                            },
                        )
                        .child(size_label(item)),
                )
            })
            .when(self.is_column_visible(FileColumn::Kind), |row| {
                row.child(
                    div()
                        .w(KIND_COLUMN_WIDTH)
                        .min_w_0()
                        .overflow_hidden()
                        .px_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(if is_dir {
                            "folder".to_string()
                        } else {
                            get_file_kind(&name)
                        }),
                )
            })
            .when(self.is_column_visible(FileColumn::Owner), |row| {
                row.child(
                    div()
                        .w(OWNER_COLUMN_WIDTH)
                        .min_w_0()
                        .overflow_hidden()
                        .px_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(owner),
                )
            })
    }

    fn render_parent_row(&self, _cx: &App) -> impl IntoElement {
        h_flex()
            .h(FILE_ROW_HEIGHT)
            .px_2()
            .items_center()
            .when(self.is_column_visible(FileColumn::Name), |row| {
                row.child(
                    h_flex()
                        .w(NAME_COLUMN_WIDTH)
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(IconName::Folder1)
                                .color()
                                .with_size(IconSize::Large),
                        )
                        .child(div().text_base().child("..")),
                )
            })
            .when(self.is_column_visible(FileColumn::Modified), |row| {
                row.child(div().w(MODIFIED_COLUMN_WIDTH).px_2())
            })
            .when(self.is_column_visible(FileColumn::Size), |row| {
                row.child(div().w(SIZE_COLUMN_WIDTH).px_2())
            })
            .when(self.is_column_visible(FileColumn::Kind), |row| {
                row.child(div().w(KIND_COLUMN_WIDTH).px_2())
            })
            .when(self.is_column_visible(FileColumn::Owner), |row| {
                row.child(div().w(OWNER_COLUMN_WIDTH).px_2())
            })
    }

    fn render_parent_navigation_row(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(0usize)
            .cursor_pointer()
            .on_double_click(cx.listener(move |_this, _, _window, cx| {
                cx.emit(FileListPanelEvent::ItemDoubleClicked {
                    name: "..".to_string(),
                    full_path: "..".to_string(),
                    is_dir: true,
                });
            }))
            .child(self.render_parent_row(cx))
            .into_any_element()
    }

    fn render_content_state(&self, state: FileListContentState) -> AnyElement {
        match state {
            FileListContentState::EmptyDirectory => {
                ContentState::empty(t!("File.empty_directory").to_string())
                    .detail(t!("File.empty_directory_detail").to_string())
                    .icon(Icon::new(IconName::FolderOpen).color())
                    .compact()
                    .into_any_element()
            }
            FileListContentState::NoResults => {
                ContentState::empty(t!("File.no_results").to_string())
                    .detail(t!("File.no_results_detail").to_string())
                    .icon(Icon::new(IconName::Search).color())
                    .compact()
                    .into_any_element()
            }
            FileListContentState::NoVisibleFiles => {
                ContentState::empty(t!("File.no_visible_files").to_string())
                    .detail(t!("File.no_visible_files_detail").to_string())
                    .icon(Icon::new(IconName::EyeOff).color())
                    .compact()
                    .into_any_element()
            }
        }
    }

    /// 构建空白文件区/空目录的右键菜单。
    ///
    /// 这里只暴露目录级动作；复制、剪切、重命名、下载、编辑、删除、属性等
    /// 都依赖具体文件项，不能在空白区域伪造目标。
    fn build_directory_context_menu(
        menu: PopupMenu,
        directory_path: &str,
        source: DragSource,
        view: &Entity<Self>,
        window: &mut Window,
        _cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let capabilities = directory_context_menu_capabilities(source);
        let view_ref = view.clone();
        let path = directory_path.to_string();
        let path_for_terminal = directory_path.to_string();
        let path_for_favorite = directory_path.to_string();
        let path_for_copy = directory_path.to_string();
        let path_for_upload_file = directory_path.to_string();
        let path_for_upload_folder = directory_path.to_string();
        let mut menu = menu;

        let view_paste = view_ref.clone();
        let target_dir = path.clone();
        menu = menu.item(
            PopupMenuItem::new(t!("File.paste").to_string())
                .icon(IconName::Paste)
                .on_click(window.listener_for(&view_paste, move |_this, _, _, cx| {
                    cx.emit(FileListPanelEvent::PasteInto {
                        target_dir: target_dir.clone(),
                    });
                })),
        );

        if capabilities.supports_entry_mutation {
            let view_new_file = view_ref.clone();
            let view_new_folder = view_ref.clone();
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new(t!("File.new_file").to_string())
                        .icon(IconName::File)
                        .on_click(window.listener_for(&view_new_file, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::NewFile);
                        })),
                )
                .item(
                    PopupMenuItem::new(t!("File.new_folder").to_string())
                        .icon(IconName::NewFolder)
                        .on_click(
                            window.listener_for(&view_new_folder, move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::NewFolder);
                            }),
                        ),
                );
        }

        if capabilities.supports_upload_picker {
            let view_upload_file = view_ref.clone();
            let view_upload_folder = view_ref.clone();
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new(t!("File.upload_file").to_string())
                        .icon(IconName::Upload)
                        .on_click(window.listener_for(
                            &view_upload_file,
                            move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::UploadFileTo {
                                    full_path: path_for_upload_file.clone(),
                                });
                            },
                        )),
                )
                .item(
                    PopupMenuItem::new(t!("File.upload_folder").to_string())
                        .icon(IconName::Upload)
                        .on_click(window.listener_for(
                            &view_upload_folder,
                            move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::UploadFolderTo {
                                    full_path: path_for_upload_folder.clone(),
                                });
                            },
                        )),
                );
        }

        if capabilities.supports_favorite {
            let view_favorite = view_ref.clone();
            menu = menu.separator().item(
                PopupMenuItem::new(t!("FavoritePath.add_path").to_string())
                    .icon(IconName::Star)
                    .on_click(window.listener_for(&view_favorite, move |_this, _, _, cx| {
                        cx.emit(FileListPanelEvent::FavoritePath {
                            full_path: path_for_favorite.clone(),
                        });
                    })),
            );
        }

        let view_terminal_at = view_ref.clone();
        let view_terminal = view_ref.clone();
        menu = menu
            .separator()
            .item(
                PopupMenuItem::new(t!("Terminal.open_here").to_string())
                    .icon(IconName::Terminal)
                    .on_click(
                        window.listener_for(&view_terminal_at, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::OpenInTerminalAt {
                                full_path: path_for_terminal.clone(),
                            });
                        }),
                    ),
            )
            .item(
                PopupMenuItem::new(t!("Terminal.open_in_current").to_string())
                    .icon(IconName::SquareTerminal)
                    .on_click(window.listener_for(&view_terminal, move |_this, _, _, cx| {
                        cx.emit(FileListPanelEvent::OpenInTerminal);
                    })),
            );

        let view_copy_path = view_ref.clone();
        let view_refresh = view_ref.clone();
        let view_toggle_hidden = view_ref;
        menu.separator()
            .item(
                PopupMenuItem::new(t!("File.copy_path").to_string())
                    .icon(IconName::Copy)
                    .on_click(
                        window.listener_for(&view_copy_path, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::CopyAbsolutePath {
                                full_path: path_for_copy.clone(),
                            });
                        }),
                    ),
            )
            .item(
                PopupMenuItem::new(t!("Common.refresh").to_string())
                    .icon(IconName::Refresh)
                    .on_click(window.listener_for(&view_refresh, move |_this, _, _, cx| {
                        cx.emit(FileListPanelEvent::Refresh);
                    })),
            )
            .item(
                PopupMenuItem::new(t!("File.toggle_hidden").to_string())
                    .icon(IconName::Eye)
                    .on_click(
                        window.listener_for(&view_toggle_hidden, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::ToggleHiddenFiles);
                        }),
                    ),
            )
    }

    /// 构建文件项的右键菜单
    /// 根据文件面板端点和项目类型显示该端点真正支持的菜单项。
    fn build_file_context_menu(
        menu: PopupMenu,
        filtered_ix: usize,
        name: &str,
        full_path: &str,
        is_dir: bool,
        source: DragSource,
        opposite_is_remote: bool,
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let capabilities = file_context_menu_capabilities(source);
        let is_remote = capabilities.is_remote;
        let name_for_rename = name.to_string();
        let path_for_rename = full_path.to_string();
        let name_for_download = name.to_string();
        let path_for_download = full_path.to_string();
        let path_for_edit = full_path.to_string();
        let name_for_extract = name.to_string();
        let path_for_extract = full_path.to_string();
        let name_for_permissions = name.to_string();
        let path_for_permissions = full_path.to_string();
        let path_for_terminal = full_path.to_string();
        let path_for_favorite = full_path.to_string();
        let name_for_copy = name.to_string();
        let path_for_copy = full_path.to_string();
        let name_for_delete = name.to_string();
        let path_for_delete = full_path.to_string();
        let path_for_upload_file = full_path.to_string();
        let path_for_upload_folder = full_path.to_string();
        let target_dir_for_paste = if is_dir {
            full_path.to_string()
        } else {
            view.read(cx).current_path.clone()
        };
        let item_for_properties = view
            .read(cx)
            .filtered_indices
            .get(filtered_ix)
            .and_then(|&real_ix| view.read(cx).items.get(real_ix))
            .cloned();

        let view_ref = view.clone();

        let mut menu = menu;

        let view_copy_entries = view_ref.clone();
        let view_cut_entries = view_ref.clone();
        let view_paste = view_ref.clone();
        menu = menu
            .item(
                PopupMenuItem::new(t!("File.copy").to_string())
                    .icon(IconName::Copy)
                    .on_click(
                        window.listener_for(&view_copy_entries, move |this, _, _, cx| {
                            this.select_context_target(filtered_ix, cx);
                            cx.emit(FileListPanelEvent::CopyEntries);
                        }),
                    ),
            )
            .item(
                PopupMenuItem::new(t!("File.cut").to_string()).on_click(window.listener_for(
                    &view_cut_entries,
                    move |this, _, _, cx| {
                        this.select_context_target(filtered_ix, cx);
                        cx.emit(FileListPanelEvent::CutEntries);
                    },
                )),
            )
            .item(
                PopupMenuItem::new(t!("File.paste").to_string())
                    .icon(IconName::Paste)
                    .on_click(window.listener_for(&view_paste, move |_this, _, _, cx| {
                        cx.emit(FileListPanelEvent::PasteInto {
                            target_dir: target_dir_for_paste.clone(),
                        });
                    })),
            )
            .separator();

        // 左侧远程端点的 CRUD 尚未端点化，不能显示会落到右侧服务器的操作。
        if is_dir && capabilities.supports_entry_mutation {
            let view_new_file = view_ref.clone();
            let view_new_folder = view_ref.clone();

            menu = menu
                .item(
                    PopupMenuItem::new(t!("File.new_file").to_string())
                        .icon(IconName::File)
                        .on_click(window.listener_for(&view_new_file, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::NewFile);
                        })),
                )
                .item(
                    PopupMenuItem::new(t!("File.new_folder").to_string())
                        .icon(IconName::NewFolder)
                        .on_click(
                            window.listener_for(&view_new_folder, move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::NewFolder);
                            }),
                        ),
                )
                .separator();
        }

        if capabilities.supports_entry_mutation {
            let view_rename = view_ref.clone();
            menu = menu.item(
                PopupMenuItem::new(t!("File.rename").to_string())
                    .icon(IconName::Edit)
                    .on_click(window.listener_for(&view_rename, move |_this, _, _, cx| {
                        cx.emit(FileListPanelEvent::Rename {
                            name: name_for_rename.clone(),
                            full_path: path_for_rename.clone(),
                        });
                    })),
            );
        }

        // 远程端点：下载或服务器间传输。
        if is_remote {
            let view_download = view_ref.clone();
            let transfer_action = transfer_menu_action(source, opposite_is_remote);
            let can_download_archive = matches!(transfer_action, TransferMenuAction::Download)
                && view.read(cx).server_archive_supported;
            let (label, icon) = match transfer_action {
                TransferMenuAction::Download => {
                    (t!("Common.download").to_string(), IconName::ArrowDown)
                }
                TransferMenuAction::TransferToLeft => (
                    t!("Transfer.transfer_to_left").to_string(),
                    IconName::ArrowLeft,
                ),
                TransferMenuAction::TransferToRight => (
                    t!("Transfer.transfer_to_right").to_string(),
                    IconName::ArrowRight,
                ),
                TransferMenuAction::Upload => unreachable!("remote source cannot upload"),
            };
            menu = menu.item(
                PopupMenuItem::new(label)
                    .icon(icon)
                    .on_click(window.listener_for(&view_download, move |this, _, _, cx| {
                        this.select_context_target(filtered_ix, cx);
                        cx.emit(FileListPanelEvent::Download {
                            name: name_for_download.clone(),
                            full_path: path_for_download.clone(),
                        });
                    })),
            );
            if can_download_archive {
                let view_archive_download = view_ref.clone();
                menu = menu.item(
                    PopupMenuItem::new(t!("File.download_archive").to_string())
                        .icon(IconName::Archive)
                        .on_click(window.listener_for(
                            &view_archive_download,
                            move |this, _, _, cx| {
                                this.select_context_target(filtered_ix, cx);
                                cx.emit(FileListPanelEvent::DownloadArchive);
                            },
                        )),
                );
            }

            if capabilities.supports_remote_editing && !is_dir {
                let view_edit = view_ref.clone();
                menu = menu.item(
                    PopupMenuItem::new(t!("Common.edit").to_string())
                        .icon(IconName::Edit)
                        .on_click(window.listener_for(&view_edit, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::Edit {
                                full_path: path_for_edit.clone(),
                            });
                        })),
                );

                for editor in external_editors_for_file(name, cx) {
                    let view_external = view_ref.clone();
                    let path_for_external = full_path.to_string();
                    let editor_key = editor.editor_key;
                    menu = menu.item(
                        PopupMenuItem::new(external_editor_menu_label(&editor.display_name))
                            .icon(IconName::Edit)
                            .on_click(window.listener_for(
                                &view_external,
                                move |_this, _, _, cx| {
                                    cx.emit(FileListPanelEvent::EditExternal {
                                        full_path: path_for_external.clone(),
                                        editor_key: editor_key.clone(),
                                    });
                                },
                            )),
                    );
                }
            }

            if capabilities.supports_remote_editing
                && !is_dir
                && crate::archive_kind_for_name(name).is_some()
            {
                let view_extract = view_ref.clone();
                menu = menu.item(
                    PopupMenuItem::new(t!("File.extract").to_string())
                        .icon(IconName::Unarchive)
                        .on_click(window.listener_for(&view_extract, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::Extract {
                                name: name_for_extract.clone(),
                                full_path: path_for_extract.clone(),
                            });
                        })),
                );
            }
        }

        // 本地面板：上传
        if matches!(
            transfer_menu_action(source, opposite_is_remote),
            TransferMenuAction::Upload
        ) {
            let view_upload = view_ref.clone();
            menu = menu.item(
                PopupMenuItem::new(t!("Common.upload").to_string())
                    .icon(IconName::Upload)
                    .on_click(window.listener_for(&view_upload, move |this, _, _, cx| {
                        this.select_context_target(filtered_ix, cx);
                        cx.emit(FileListPanelEvent::UploadFile);
                    })),
            );
        }

        // 远程面板：修改权限
        if capabilities.supports_remote_editing {
            let view_permissions = view_ref.clone();
            menu = menu.item(
                PopupMenuItem::new(t!("File.change_permission").to_string())
                    .icon(IconName::Key)
                    .on_click(
                        window.listener_for(&view_permissions, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::ChangePermissions {
                                name: name_for_permissions.clone(),
                                full_path: path_for_permissions.clone(),
                            });
                        }),
                    ),
            );
        }

        // 文件夹专属：终端操作
        if is_dir {
            let view_terminal_at = view_ref.clone();
            let view_terminal = view_ref.clone();

            menu = menu.separator();
            if capabilities.supports_favorite {
                let view_favorite = view_ref.clone();
                menu = menu.item(
                    PopupMenuItem::new(t!("FavoritePath.add_path").to_string())
                        .icon(IconName::Star)
                        .on_click(window.listener_for(&view_favorite, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::FavoritePath {
                                full_path: path_for_favorite.clone(),
                            });
                        })),
                );
            }
            menu = menu
                .item(
                    PopupMenuItem::new(t!("Terminal.open_here").to_string())
                        .icon(IconName::Terminal)
                        .on_click(window.listener_for(
                            &view_terminal_at,
                            move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::OpenInTerminalAt {
                                    full_path: path_for_terminal.clone(),
                                });
                            },
                        )),
                )
                .item(
                    PopupMenuItem::new(t!("Terminal.open_in_current").to_string())
                        .icon(IconName::SquareTerminal)
                        .on_click(window.listener_for(&view_terminal, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::OpenInTerminal);
                        })),
                );
        }

        // 复制操作（通用）
        let view_copy_name = view_ref.clone();
        let view_copy_path = view_ref.clone();
        menu = menu
            .separator()
            .item(
                PopupMenuItem::new(t!("File.copy_name").to_string())
                    .icon(IconName::Copy)
                    .on_click(
                        window.listener_for(&view_copy_name, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::CopyFileName {
                                name: name_for_copy.clone(),
                            });
                        }),
                    ),
            )
            .item(
                PopupMenuItem::new(t!("File.copy_path").to_string())
                    .icon(IconName::Copy)
                    .on_click(
                        window.listener_for(&view_copy_path, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::CopyAbsolutePath {
                                full_path: path_for_copy.clone(),
                            });
                        }),
                    ),
            );

        if capabilities.supports_delete {
            let view_delete = view_ref.clone();
            menu = menu.separator().item(
                PopupMenuItem::new(t!("Common.delete").to_string())
                    .icon(IconName::Remove)
                    .on_click(window.listener_for(&view_delete, move |this, _, _, cx| {
                        this.select_context_target(filtered_ix, cx);
                        cx.emit(FileListPanelEvent::Delete {
                            name: name_for_delete.clone(),
                            full_path: path_for_delete.clone(),
                        });
                    })),
            );
        }

        if let Some(item) = item_for_properties {
            let view_properties = view_ref.clone();
            let properties_path = full_path.to_string();
            menu = menu.item(
                PopupMenuItem::new(t!("File.properties").to_string())
                    .icon(IconName::Info)
                    .on_click(
                        window.listener_for(&view_properties, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::Properties {
                                item: item.clone(),
                                full_path: properties_path.clone(),
                            });
                        }),
                    ),
            );
        }

        // 远程面板文件夹：上传文件、上传文件夹
        if is_remote && is_dir && capabilities.supports_upload_picker {
            let view_upload_file = view_ref.clone();
            let view_upload_folder = view_ref.clone();

            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new(t!("File.upload_file").to_string())
                        .icon(IconName::Upload)
                        .on_click(window.listener_for(
                            &view_upload_file,
                            move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::UploadFileTo {
                                    full_path: path_for_upload_file.clone(),
                                });
                            },
                        )),
                )
                .item(
                    PopupMenuItem::new(t!("File.upload_folder").to_string())
                        .icon(IconName::Upload)
                        .on_click(window.listener_for(
                            &view_upload_folder,
                            move |_this, _, _, cx| {
                                cx.emit(FileListPanelEvent::UploadFolderTo {
                                    full_path: path_for_upload_folder.clone(),
                                });
                            },
                        )),
                );
        }

        // 刷新和显示隐藏文件（通用）
        let view_refresh = view_ref.clone();
        let view_toggle_hidden = view_ref.clone();
        menu = menu
            .separator()
            .item(
                PopupMenuItem::new(t!("Common.refresh").to_string())
                    .icon(IconName::Refresh)
                    .on_click(window.listener_for(&view_refresh, move |_this, _, _, cx| {
                        cx.emit(FileListPanelEvent::Refresh);
                    })),
            )
            .item(
                PopupMenuItem::new(t!("File.toggle_hidden").to_string())
                    .icon(IconName::Eye)
                    .on_click(
                        window.listener_for(&view_toggle_hidden, move |_this, _, _, cx| {
                            cx.emit(FileListPanelEvent::ToggleHiddenFiles);
                        }),
                    ),
            );

        menu
    }
}

#[derive(Clone, Debug)]
pub enum FileListPanelEvent {
    PathChanged(String),
    ItemDoubleClicked {
        name: String,
        full_path: String,
        is_dir: bool,
    },
    SelectionChanged(Vec<String>),
    /// 新建文件
    NewFile,
    /// 新建文件夹
    NewFolder,
    /// 重命名文件/文件夹
    Rename {
        name: String,
        full_path: String,
    },
    /// 下载文件/文件夹
    Download {
        name: String,
        full_path: String,
    },
    /// 拖拽内容落到某个目录行上（`target_path` 是目标目录的完整路径，issue #608）
    DroppedOnDirectory {
        target_path: String,
        items: DraggedFileItems,
    },
    /// 远端文件实际拖拽后在窗口外松开，由宿主选择本地下载目录。
    RemoteDragReleasedOutside(DraggedFileItems),
    /// 在服务器端打包当前选中的文件/文件夹后下载
    DownloadArchive,
    Edit {
        full_path: String,
    },
    EditExternal {
        full_path: String,
        editor_key: String,
    },
    Extract {
        name: String,
        full_path: String,
    },
    /// 修改权限
    ChangePermissions {
        name: String,
        full_path: String,
    },
    /// 在终端中打开当前目录
    OpenInTerminal,
    /// 在终端中打开到文件/文件夹
    OpenInTerminalAt {
        full_path: String,
    },
    /// 复制文件名
    CopyFileName {
        name: String,
    },
    /// 复制绝对路径
    CopyAbsolutePath {
        full_path: String,
    },
    CopyEntries,
    CutEntries,
    PasteInto {
        target_dir: String,
    },
    Properties {
        item: FileItem,
        full_path: String,
    },
    CalculateSize {
        full_path: String,
    },
    /// 删除文件/文件夹
    Delete {
        name: String,
        full_path: String,
    },
    /// 收藏远程路径
    FavoritePath {
        full_path: String,
    },
    /// 上传文件
    UploadFile,
    /// 上传文件夹
    UploadFolder,
    /// 上传文件到指定远程目录
    UploadFileTo {
        full_path: String,
    },
    /// 上传文件夹到指定远程目录
    UploadFolderTo {
        full_path: String,
    },
    /// 刷新列表
    Refresh,
    /// 显示隐藏文件
    ToggleHiddenFiles,
}

#[derive(Clone, Debug)]
pub struct DraggedFileItem {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    pub full_path: String,
    pub is_remote: bool,
    pub(crate) source: DragSource,
}

/// 支持多文件拖拽的结构体
#[derive(Clone, Debug)]
pub struct DraggedFileItems {
    pub items: Vec<DraggedFileItem>,
    pub is_remote: bool,
    pub(crate) source: DragSource,
}

/// 拖出窗口时交给系统的载荷（issue #608）：只有本地文件能直接交给系统文件管理器；
/// 远端文件还没有落地到磁盘，交给系统只会是一个不存在的路径。
pub(crate) fn external_drag_payload_for(items: &DraggedFileItems) -> Option<ExternalDragPayload> {
    if items.is_remote {
        return None;
    }
    let entries = items
        .items
        .iter()
        .map(|item| {
            (
                std::path::PathBuf::from(item.full_path.clone()),
                item.is_dir,
            )
        })
        .collect::<Vec<_>>();
    (!entries.is_empty()).then(|| ExternalDragPayload::Files(FileDragPaths::new(entries)))
}

fn should_download_released_remote_drag(
    items: Option<&DraggedFileItems>,
    has_active_drag: bool,
    pointer_outside: bool,
) -> bool {
    has_active_drag
        && pointer_outside
        && items.is_some_and(|items| {
            items.is_remote && items.source == DragSource::RemoteRight && !items.is_empty()
        })
}

fn handle_remote_drag_mouse_up(
    view: &Entity<FileListPanel>,
    started_items: &Rc<RefCell<Option<DraggedFileItems>>>,
    event: &MouseUpEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let items = started_items.borrow_mut().take();
    let viewport = Bounds::new(Point::default(), window.viewport_size());
    if !should_download_released_remote_drag(
        items.as_ref(),
        cx.has_active_drag(),
        !viewport.contains(&event.position),
    ) {
        return;
    }
    let items = items.expect("拖拽下载条件已确认载荷存在");
    view.update(cx, |_, cx| {
        cx.emit(FileListPanelEvent::RemoteDragReleasedOutside(items));
    });
}

impl DraggedFileItems {
    pub fn single(item: DraggedFileItem) -> Self {
        let is_remote = item.is_remote;
        let source = item.source;
        Self {
            items: vec![item],
            is_remote,
            source,
        }
    }

    pub(crate) fn multiple(
        items: Vec<DraggedFileItem>,
        is_remote: bool,
        source: DragSource,
    ) -> Self {
        Self {
            items,
            is_remote,
            source,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl Render for DraggedFileItems {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.items.len();

        if count == 1 {
            // 单个文件显示详细信息
            let item = &self.items[0];
            h_flex()
                .id("dragged-file-items")
                .cursor_grab()
                .py_1()
                .px_3()
                .gap_2()
                .items_center()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .shadow_md()
                .child(
                    Icon::new(if item.is_dir {
                        IconName::Folder
                    } else {
                        IconName::File
                    })
                    .text_color(if item.is_dir {
                        cx.theme().link
                    } else {
                        cx.theme().muted_foreground
                    }),
                )
                .child(div().text_sm().child(item.name.clone()))
                .into_any_element()
        } else {
            // 多个文件显示数量
            h_flex()
                .id("dragged-file-items")
                .cursor_grab()
                .py_1()
                .px_3()
                .gap_2()
                .items_center()
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .shadow_md()
                .child(Icon::new(IconName::Folder1).text_color(cx.theme().link))
                .child(
                    div()
                        .text_sm()
                        .child(t!("File.items_count", count = count).to_string()),
                )
                .into_any_element()
        }
    }
}

impl Render for DraggedFileItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("dragged-file-item")
            .cursor_grab()
            .py_1()
            .px_3()
            .gap_2()
            .items_center()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .shadow_md()
            .child(
                Icon::new(if self.is_dir {
                    IconName::Folder
                } else {
                    IconName::File
                })
                .text_color(if self.is_dir {
                    cx.theme().link
                } else {
                    cx.theme().muted_foreground
                }),
            )
            .child(div().text_sm().child(self.name.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DirectorySizeState, DraggedFileItem, DraggedFileItems, FileColumn,
        FileContextMenuCapabilities, FileItem, FileListContentState, TransferMenuAction,
        directory_context_menu_capabilities, display_file_name, external_drag_payload_for,
        file_context_menu_capabilities, file_list_content_state, format_file_size,
        should_download_released_remote_drag, size_sort_key, transfer_menu_action,
    };
    use crate::endpoint::DragSource;
    use std::collections::HashSet;
    use std::time::UNIX_EPOCH;

    fn dragged_item(name: &str, is_remote: bool) -> DraggedFileItem {
        DraggedFileItem {
            name: name.to_string(),
            size: 1,
            is_dir: false,
            full_path: format!("/tmp/{name}"),
            is_remote,
            source: DragSource::LocalLeft,
        }
    }

    fn dragged_items(items: Vec<DraggedFileItem>, is_remote: bool) -> DraggedFileItems {
        DraggedFileItems::multiple(items, is_remote, DragSource::LocalLeft)
    }

    fn file_item(size: u64) -> FileItem {
        FileItem {
            name: "file".to_string(),
            size,
            modified: UNIX_EPOCH,
            is_dir: false,
            is_symlink_to_dir: false,
            permissions: String::new(),
            owner: None,
            directory_size: DirectorySizeState::Unknown,
        }
    }

    fn directory_item(state: DirectorySizeState) -> FileItem {
        FileItem {
            name: "folder".to_string(),
            size: 0,
            modified: UNIX_EPOCH,
            is_dir: true,
            is_symlink_to_dir: false,
            permissions: String::new(),
            owner: None,
            directory_size: state,
        }
    }

    fn symlink_to_dir_item() -> FileItem {
        FileItem {
            name: "folder-link".to_string(),
            size: 9,
            modified: UNIX_EPOCH,
            is_dir: false,
            is_symlink_to_dir: true,
            permissions: String::new(),
            owner: None,
            directory_size: DirectorySizeState::Unknown,
        }
    }

    #[test]
    fn symlink_to_dir_is_browsable_as_directory_but_keeps_lstat_dir_flag() {
        let link = symlink_to_dir_item();
        assert!(!link.is_dir, "写操作仍应按链接本身处理");
        assert!(link.is_browsable_dir());
        assert!(directory_item(DirectorySizeState::Unknown).is_browsable_dir());
        assert!(!file_item(1).is_browsable_dir());
        assert_eq!(
            (2, 0),
            size_sort_key(&link),
            "指向目录的符号链接在大小列按目录展示"
        );
    }

    #[test]
    fn zero_byte_files_display_zero_bytes() {
        assert_eq!("0 B", format_file_size(0));
    }

    #[test]
    fn size_sort_key_distinguishes_unknown_and_empty_directories() {
        assert_eq!((0, 0), size_sort_key(&file_item(0)));
        assert_eq!(
            (0, 0),
            size_sort_key(&directory_item(DirectorySizeState::Ready(0)))
        );
        assert_eq!(
            (1, 0),
            size_sort_key(&directory_item(DirectorySizeState::Calculating))
        );
        assert_eq!(
            (2, 0),
            size_sort_key(&directory_item(DirectorySizeState::Unknown))
        );
    }

    #[test]
    fn display_file_name_replaces_line_breaks_and_tabs() {
        assert_eq!(
            "syntax error near newline",
            display_file_name("syntax error\nnear\tnewline")
        );
    }

    #[test]
    fn display_file_name_replaces_ansi_control_bytes() {
        assert_eq!("?[1mroot?[0m", display_file_name("\x1b[1mroot\x1b[0m"));
    }

    #[test]
    fn name_column_is_always_visible_while_other_columns_are_configurable() {
        assert!(!FileColumn::Name.can_hide());
        assert!(FileColumn::Modified.can_hide());
        assert!(FileColumn::Size.can_hide());
        assert!(FileColumn::Kind.can_hide());
        assert!(FileColumn::Owner.can_hide());
    }

    #[test]
    fn remote_left_context_menu_hides_unimplemented_mutations() {
        assert_eq!(
            FileContextMenuCapabilities {
                is_remote: true,
                supports_entry_mutation: false,
                supports_remote_editing: false,
                supports_favorite: false,
                supports_delete: false,
                supports_upload_picker: false,
            },
            file_context_menu_capabilities(DragSource::RemoteLeft)
        );
    }

    #[test]
    fn local_and_remote_right_context_menus_keep_supported_actions() {
        assert_eq!(
            FileContextMenuCapabilities {
                is_remote: false,
                supports_entry_mutation: true,
                supports_remote_editing: false,
                supports_favorite: true,
                supports_delete: true,
                supports_upload_picker: true,
            },
            file_context_menu_capabilities(DragSource::LocalLeft)
        );
        assert_eq!(
            FileContextMenuCapabilities {
                is_remote: true,
                supports_entry_mutation: true,
                supports_remote_editing: true,
                supports_favorite: true,
                supports_delete: true,
                supports_upload_picker: true,
            },
            file_context_menu_capabilities(DragSource::RemoteRight)
        );
    }

    #[test]
    fn directory_context_menu_keeps_only_directory_level_actions() {
        assert_eq!(
            super::DirectoryContextMenuCapabilities {
                supports_entry_mutation: false,
                supports_favorite: false,
                supports_upload_picker: false,
            },
            directory_context_menu_capabilities(DragSource::RemoteLeft),
            "左侧远程端点的空白菜单不能暴露尚未端点化的新建/收藏/上传动作"
        );

        assert_eq!(
            super::DirectoryContextMenuCapabilities {
                supports_entry_mutation: true,
                supports_favorite: true,
                supports_upload_picker: false,
            },
            directory_context_menu_capabilities(DragSource::LocalLeft),
            "本地面板的空白菜单不能把上传目标误指向本地目录"
        );

        assert_eq!(
            super::DirectoryContextMenuCapabilities {
                supports_entry_mutation: true,
                supports_favorite: true,
                supports_upload_picker: true,
            },
            directory_context_menu_capabilities(DragSource::RemoteRight),
            "右侧远程面板的空白菜单应保留上传等目录级修改动作"
        );
    }

    #[test]
    fn transfer_menu_action_matches_endpoint_direction() {
        assert_eq!(
            TransferMenuAction::Upload,
            transfer_menu_action(DragSource::LocalLeft, true)
        );
        assert_eq!(
            TransferMenuAction::TransferToRight,
            transfer_menu_action(DragSource::RemoteLeft, true)
        );
        assert_eq!(
            TransferMenuAction::TransferToLeft,
            transfer_menu_action(DragSource::RemoteRight, true)
        );
        assert_eq!(
            TransferMenuAction::Download,
            transfer_menu_action(DragSource::RemoteRight, false)
        );
    }

    #[test]
    fn range_selection_selects_rows_between_anchor_and_clicked_row() {
        let mut selected_indices = HashSet::from([4usize]);
        let mut anchor_index = Some(4usize);

        super::apply_selection_mode(
            &mut selected_indices,
            &mut anchor_index,
            1,
            super::SelectionMode::Range,
        );

        assert_eq!(HashSet::from([1usize, 2, 3, 4]), selected_indices);
        assert_eq!(Some(4), anchor_index);
    }

    #[test]
    fn range_selection_without_anchor_selects_clicked_row() {
        let mut selected_indices = HashSet::new();
        let mut anchor_index = None;

        super::apply_selection_mode(
            &mut selected_indices,
            &mut anchor_index,
            2,
            super::SelectionMode::Range,
        );

        assert_eq!(HashSet::from([2usize]), selected_indices);
        assert_eq!(Some(2), anchor_index);
    }

    #[test]
    fn toggle_selection_updates_anchor_without_clearing_other_rows() {
        let mut selected_indices = HashSet::from([0usize, 2]);
        let mut anchor_index = Some(0usize);

        super::apply_selection_mode(
            &mut selected_indices,
            &mut anchor_index,
            3,
            super::SelectionMode::Toggle,
        );

        assert_eq!(HashSet::from([0usize, 2, 3]), selected_indices);
        assert_eq!(Some(3), anchor_index);
    }

    #[test]
    fn content_state_distinguishes_empty_search_and_hidden_only_results() {
        assert_eq!(
            Some(FileListContentState::EmptyDirectory),
            file_list_content_state(0, 0, false)
        );
        assert_eq!(
            Some(FileListContentState::EmptyDirectory),
            file_list_content_state(0, 0, true)
        );
        assert_eq!(
            Some(FileListContentState::NoResults),
            file_list_content_state(3, 0, true)
        );
        assert_eq!(
            Some(FileListContentState::NoVisibleFiles),
            file_list_content_state(3, 0, false)
        );
        assert_eq!(None, file_list_content_state(3, 2, true));
    }

    #[test]
    fn local_files_can_be_dragged_out_to_the_system_file_manager() {
        // issue #608：本地文件拖出窗口时交给系统真正的路径。
        let items = dragged_items(vec![dragged_item("report.csv", false)], false);

        let payload = external_drag_payload_for(&items).expect("本地文件应有系统拖拽载荷");

        let gpui::ExternalDragPayload::Files(paths) = payload;
        assert_eq!(
            vec![(std::path::PathBuf::from("/tmp/report.csv"), false)],
            paths.entries().to_vec()
        );
    }

    #[test]
    fn remote_files_are_not_offered_to_the_system_drag() {
        // 远端文件还没有落地到磁盘，交给系统会是一个不存在的路径。
        let items = dragged_items(vec![dragged_item("server.log", true)], true);

        assert!(external_drag_payload_for(&items).is_none());
    }

    #[test]
    fn empty_selections_have_no_external_payload() {
        let items = dragged_items(Vec::new(), false);

        assert!(external_drag_payload_for(&items).is_none());
    }

    #[test]
    fn remote_drag_download_requires_an_active_drag_released_outside() {
        let mut items = dragged_items(vec![dragged_item("server.log", true)], true);
        items.source = DragSource::RemoteRight;

        assert!(should_download_released_remote_drag(
            Some(&items),
            true,
            true
        ));
        assert!(!should_download_released_remote_drag(
            Some(&items),
            false,
            true
        ));
        assert!(!should_download_released_remote_drag(
            Some(&items),
            true,
            false
        ));
        assert!(!should_download_released_remote_drag(None, true, true));
    }

    #[test]
    fn local_and_left_remote_drags_do_not_open_the_right_download_picker() {
        let local = dragged_items(vec![dragged_item("local.log", false)], false);
        let mut left_remote = dragged_items(vec![dragged_item("remote.log", true)], true);
        left_remote.source = DragSource::RemoteLeft;

        assert!(!should_download_released_remote_drag(
            Some(&local),
            true,
            true
        ));
        assert!(!should_download_released_remote_drag(
            Some(&left_remote),
            true,
            true
        ));
    }
}

impl gpui::EventEmitter<FileListPanelEvent> for FileListPanel {}

impl Focusable for FileListPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FileListPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filtered_count = self.filtered_indices.len();
        let show_parent = !self.is_at_root();
        let content_state = file_list_content_state(
            self.items.len(),
            filtered_count,
            !self.search_query.is_empty(),
        );
        let total_count = if show_parent {
            filtered_count + 1
        } else {
            filtered_count
        };
        let scroll_handle = self.scroll_handle.clone();
        let directory_menu_path = self.current_path.clone();
        let directory_menu_source = self.drag_source;
        let directory_menu_view = cx.entity();
        let mut list_content = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .relative();

        if let Some(state) = content_state {
            list_content = list_content.child(
                v_flex()
                    .size_full()
                    .when(show_parent, |this| {
                        this.child(self.render_parent_navigation_row(cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_content_state(state)),
                    ),
            );
        } else {
            list_content = list_content
                .child(
                    uniform_list("file-list", total_count, {
                        cx.processor(move |state: &mut Self, range: Range<usize>, _window, cx| {
                            let current_path = state.current_path.clone();
                            let is_remote = state.is_remote;
                            let drag_source = state.drag_source;
                            let opposite_is_remote = state.opposite_is_remote;
                            let has_parent = !state.is_at_root();
                            let view = cx.entity();
                            range
                                .map(|list_ix| {
                                    if has_parent && list_ix == 0 {
                                        return state.render_parent_navigation_row(cx);
                                    }

                                    let filtered_ix =
                                        if has_parent { list_ix - 1 } else { list_ix };
                                    let real_ix = state.filtered_indices[filtered_ix];
                                    let item = state.items[real_ix].clone();
                                    let is_selected = state.selected_indices.contains(&filtered_ix);
                                    let item_name = item.name.clone();
                                    let is_dir = item.is_dir;
                                    let is_browsable_dir = item.is_browsable_dir();
                                    let full_path = if is_remote {
                                        if current_path.ends_with('/') {
                                            format!("{}{}", current_path, item_name)
                                        } else {
                                            format!("{}/{}", current_path, item_name)
                                        }
                                    } else {
                                        std::path::Path::new(&current_path)
                                            .join(&item_name)
                                            .to_string_lossy()
                                            .to_string()
                                    };

                                    let drag_items = if state
                                        .selected_indices
                                        .contains(&filtered_ix)
                                        && state.selected_indices.len() > 1
                                    {
                                        let items: Vec<DraggedFileItem> = state
                                            .selected_indices
                                            .iter()
                                            .filter_map(|&idx| {
                                                state.filtered_indices.get(idx).and_then(
                                                    |&real_ix| {
                                                        state.items.get(real_ix).map(|item| {
                                                            let item_path = if is_remote {
                                                                if current_path.ends_with('/') {
                                                                    format!(
                                                                        "{}{}",
                                                                        current_path, item.name
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "{}/{}",
                                                                        current_path, item.name
                                                                    )
                                                                }
                                                            } else {
                                                                std::path::Path::new(&current_path)
                                                                    .join(&item.name)
                                                                    .to_string_lossy()
                                                                    .to_string()
                                                            };
                                                            DraggedFileItem {
                                                                name: item.name.clone(),
                                                                size: item.size,
                                                                is_dir: item.is_dir,
                                                                full_path: item_path,
                                                                is_remote,
                                                                source: drag_source,
                                                            }
                                                        })
                                                    },
                                                )
                                            })
                                            .collect();
                                        DraggedFileItems::multiple(items, is_remote, drag_source)
                                    } else {
                                        DraggedFileItems::single(DraggedFileItem {
                                            name: item_name.clone(),
                                            size: item.size,
                                            is_dir,
                                            full_path: full_path.clone(),
                                            is_remote,
                                            source: drag_source,
                                        })
                                    };

                                    let ctx_name = item_name.clone();
                                    let ctx_full_path = full_path.clone();
                                    let ctx_is_dir = is_browsable_dir;
                                    let ctx_drag_source = drag_source;
                                    let ctx_opposite_is_remote = opposite_is_remote;
                                    let ctx_view = view.clone();
                                    let started_external_drag = state.external_drag_started.clone();
                                    let drag_started = started_external_drag.clone();
                                    let external_drag_view = view.clone();

                                    div()
                                        .id(list_ix)
                                        .cursor_pointer()
                                        .on_drag(drag_items, move |drag, _, _, cx| {
                                            *drag_started.borrow_mut() = Some(drag.clone());
                                            cx.new(|_| drag.clone())
                                        })
                                        .external_drag_payload(
                                            |items: &DraggedFileItems, _window, _cx| {
                                                external_drag_payload_for(items)
                                            },
                                        )
                                        .on_drop(cx.listener({
                                            let drop_target = full_path.clone();
                                            move |_this, items: &DraggedFileItems, _window, cx| {
                                                // 目录行把落点上报给视图，由视图按面板侧别决定是下载、上传还是服务端搬运。
                                                if !drop_target.is_empty() && is_browsable_dir {
                                                    cx.emit(
                                                        FileListPanelEvent::DroppedOnDirectory {
                                                            target_path: drop_target.clone(),
                                                            items: items.clone(),
                                                        },
                                                    );
                                                }
                                            }
                                        }))
                                        .on_mouse_up_out(
                                            MouseButton::Left,
                                            move |event, window, cx| {
                                                handle_remote_drag_mouse_up(
                                                    &external_drag_view,
                                                    &started_external_drag,
                                                    event,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, event: &MouseDownEvent, _window, cx| {
                                                    let mode = selection_mode(
                                                        event.modifiers.shift,
                                                        event.modifiers.secondary(cx),
                                                    );
                                                    this.select_row(filtered_ix, mode);
                                                    cx.notify();
                                                },
                                            ),
                                        )
                                        .on_double_click(cx.listener({
                                            let name = item_name.clone();
                                            let full_path = full_path.clone();
                                            move |_this, _, _window, cx| {
                                                cx.emit(FileListPanelEvent::ItemDoubleClicked {
                                                    name: name.clone(),
                                                    full_path: full_path.clone(),
                                                    is_dir: is_browsable_dir,
                                                });
                                            }
                                        }))
                                        .context_menu(move |menu, window, cx| {
                                            Self::build_file_context_menu(
                                                menu,
                                                filtered_ix,
                                                &ctx_name,
                                                &ctx_full_path,
                                                ctx_is_dir,
                                                ctx_drag_source,
                                                ctx_opposite_is_remote,
                                                &ctx_view,
                                                window,
                                                cx,
                                            )
                                        })
                                        .child(state.render_file_row(
                                            filtered_ix,
                                            &item,
                                            &full_path,
                                            is_selected,
                                            cx,
                                        ))
                                        .into_any_element()
                                })
                                .collect()
                        })
                    })
                    .flex_1()
                    .size_full()
                    .track_scroll(&scroll_handle)
                    .with_sizing_behavior(ListSizingBehavior::Auto),
                )
                .vertical_scrollbar(&scroll_handle);
        }

        v_flex()
            .size_full()
            .child(self.render_search_bar(cx))
            .child(self.render_header(cx))
            .child(list_content.context_menu(move |menu, window, cx| {
                Self::build_directory_context_menu(
                    menu,
                    &directory_menu_path,
                    directory_menu_source,
                    &directory_menu_view,
                    window,
                    cx,
                )
            }))
    }
}
