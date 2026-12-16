// 1. 标准库导入
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

// 2. 外部 crate 导入（按字母顺序）
use connection_form::credential::resolve_connection_for_runtime;
use gpui::{
    AnyElement, App, AppContext, AsyncApp, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ListSizingBehavior, MouseButton, ParentElement, Render,
    RenderOnce, ScrollStrategy, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Task, UniformListScrollHandle, Window, div, prelude::FluentBuilder, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, IndexPath, Selectable, Sizable, Size as ComponentSize,
    button::{Button, ButtonVariants as _, Toggle},
    checkbox::Checkbox,
    clipboard::Clipboard,
    h_flex,
    input::{Input, InputEvent, InputState},
    list::{List, ListDelegate, ListState},
    menu::{ContextMenuExt, PopupMenuItem},
    popover::Popover,
    scroll::Scrollbar,
    spinner::Spinner,
    tooltip::Tooltip,
    v_flex,
};
use one_assets::IconName;
use one_ui::IconSize;
use one_ui::{ContentState, IconButton, IconSize as OneIconSize};
use rust_i18n::t;
use tracing::log::{error, info, trace, warn};

// 3. 当前 crate 导入（按模块分组）
use crate::database_view_plugin::{build_context_menu_for, supports_database_action_for};
use crate::db_tree_search::{TreeSearchMatcher, TreeSearchOptions, search_toggle_views};
use crate::extension_menu::{
    DbTreeExtensionActionContext, DbTreeExtensionMenuContext, DbTreeExtensionMenuItem,
    DbTreeExtensionMenuRegistry, GlobalDbTreeExtensionActionHandler,
};
use crate::search_shortcut::{
    DB_SEARCH_CONTEXT, FocusSearchInput, OpenSelectedTableQuery, RefreshDatabasePanel,
    focus_search_input,
};
use crate::table_copy_menu::append_table_copy_items;
use db::{
    DbNode, DbNodeType, GlobalDbState,
    ipc::{driver_icon_from_asset_path, driver_icon_from_file_path},
    plugin_manifest::DatabaseActionId,
};
use gpui_component::label::Label;
use gpui_component::menu::PopupMenu;
use one_core::storage::{DatabaseType, DbConnectionConfig};
use one_core::utils::debouncer::Debouncer;
use one_core::{
    connection_notifier::{ConnectionDataEvent, GlobalConnectionNotifier, get_notifier},
    gpui_tokio::Tokio,
    storage::{ActiveConnections, GlobalStorageState, StoredConnection},
};

// ============================================================================
// SQL 导出模式
// ============================================================================

/// SQL 导出模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDumpMode {
    /// 仅导出结构
    StructureOnly,
    /// 仅导出数据
    DataOnly,
    /// 导出结构和数据
    StructureAndData,
}

impl SqlDumpMode {
    /// 是否会导出表数据（决定是否需要「每条语句的数据行数」等数据侧参数）。
    pub fn includes_data(self) -> bool {
        !matches!(self, Self::StructureOnly)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefreshMetadataScope {
    None,
    Connection,
    Database(String),
}

fn resolve_refresh_metadata_scope(node: &DbNode) -> RefreshMetadataScope {
    match node.node_type {
        DbNodeType::Connection => RefreshMetadataScope::Connection,
        _ => node
            .get_database_name()
            .map(RefreshMetadataScope::Database)
            .unwrap_or(RefreshMetadataScope::None),
    }
}

/// 从 `nodes` 里递归删掉 `node_id` 的所有后代（不含 `node_id` 自己），返回被删掉的 id。
fn remove_descendants(nodes: &mut HashMap<String, DbNode>, node_id: &str) -> Vec<String> {
    let child_ids: Vec<String> = match nodes.get(node_id) {
        Some(node) => node.children.iter().map(|child| child.id.clone()).collect(),
        None => return Vec::new(),
    };

    let mut removed = Vec::new();
    for child_id in child_ids {
        // 先递归处理孙辈，再删自己，保证返回的集合覆盖整棵子树。
        removed.extend(remove_descendants(nodes, &child_id));
        nodes.remove(&child_id);
        removed.push(child_id);
    }
    removed
}

/// 把 `node` 及其整棵子树写进 `nodes`。
fn insert_subtree(nodes: &mut HashMap<String, DbNode>, node: &DbNode) {
    nodes.insert(node.id.clone(), node.clone());
    for child in &node.children {
        insert_subtree(nodes, child);
    }
}

/// 把一次懒加载/刷新拿到的 `children` 挂到 `node_id` 上。
///
/// 旧子树在这里被**整体替换并回收**（先删旧后代、再挂新的，全在一次同步更新里完成），
/// 而不是在刷新一开始就清掉：提前清空会让这个节点——以及搜索/过滤命中它子节点的
/// 分支——在刷新期间从界面上消失一下，等懒加载回来才重新长出来（issue #362）。
/// 先删后挂也保证被替换掉的旧节点不会留在 `db_nodes` 里变成走不到的孤儿。
/// 返回值是**新子树里仍处于「未加载」状态的节点 id**，调用方应据此清掉自己的
/// 「已加载」记忆。否则懒加载的节点（如表下的索引 / 外键文件夹）在刷新后，会带着
/// 旧的「已加载」标记被换成空节点，于是再也查不出来，一直显示为空白。
fn install_loaded_children(
    nodes: &mut HashMap<String, DbNode>,
    node_id: &str,
    children: &[DbNode],
) -> Vec<String> {
    remove_descendants(nodes, node_id);
    if let Some(node) = nodes.get_mut(node_id) {
        node.children = children.to_vec();
        node.children_loaded = true;
    }
    for child in children {
        insert_subtree(nodes, child);
    }

    let mut unloaded = Vec::new();
    collect_unloaded_node_ids(children, &mut unloaded);
    unloaded
}

/// 收集子树里 `children_loaded == false` 的节点 id（含嵌套层级）。
fn collect_unloaded_node_ids(nodes: &[DbNode], out: &mut Vec<String>) {
    for node in nodes {
        if !node.children_loaded {
            out.push(node.id.clone());
        }
        collect_unloaded_node_ids(&node.children, out);
    }
}

fn sync_selected_databases_for_connection(
    selected_databases: &mut HashMap<String, Option<HashSet<String>>>,
    connection: &StoredConnection,
) {
    let connection_id = connection.id.unwrap_or(0).to_string();
    let selected = connection
        .get_selected_databases()
        .map(|selected_dbs| selected_dbs.into_iter().collect());
    selected_databases.insert(connection_id, selected);
}

const EXTERNAL_DRIVER_ICON_METADATA: &str = "external_driver_icon";
const EXTERNAL_DRIVER_ID_METADATA: &str = "external_driver_id";
const EXTERNAL_DRIVER_NAME_METADATA: &str = "external_driver_name";

fn connection_node(id: String, name: String, config: &DbConnectionConfig) -> DbNode {
    let mut node = DbNode::new(
        id.clone(),
        name,
        DbNodeType::Connection,
        id,
        config.database_type.clone(),
    );
    let metadata = external_driver_metadata(config);
    apply_connection_node_config(&mut node, config, metadata);
    node
}

fn external_driver_metadata(config: &DbConnectionConfig) -> HashMap<String, String> {
    external_driver_metadata_with_registry_loader(config, db::ipc::IpcDriverRegistry::load_default)
}

fn external_driver_metadata_with_registry_loader(
    config: &DbConnectionConfig,
    load_registry: impl FnOnce() -> db::ipc::IpcDriverRegistry,
) -> HashMap<String, String> {
    if !config.database_type.is_external() {
        return HashMap::new();
    }

    let registry = load_registry();
    external_driver_metadata_from_registry(config, &registry)
}

fn external_driver_metadata_from_registry(
    config: &DbConnectionConfig,
    registry: &db::ipc::IpcDriverRegistry,
) -> HashMap<String, String> {
    let mut metadata = HashMap::new();
    if let Some(display) = registry.display_for_config(config) {
        metadata.insert(EXTERNAL_DRIVER_ID_METADATA.to_string(), display.driver_id);
        metadata.insert(EXTERNAL_DRIVER_NAME_METADATA.to_string(), display.name);
        let icon_asset_path = display.icon_asset_path;
        let icon_file_path = display.icon_file_path;
        if let Some(icon_path) = icon_file_path
            .as_ref()
            .map(|path| path.display().to_string())
            .or(icon_asset_path.clone())
        {
            metadata.insert(EXTERNAL_DRIVER_ICON_METADATA.to_string(), icon_path);
        }
    }
    metadata
}

fn connection_node_icon(node: &DbNode) -> Icon {
    if let Some(path) = node.metadata.get(EXTERNAL_DRIVER_ICON_METADATA) {
        let file_path = std::path::Path::new(path);
        if file_path.is_absolute() {
            return driver_icon_from_file_path(file_path.to_path_buf(), IconSize::Default);
        }
        return driver_icon_from_asset_path(path.clone(), IconSize::Default);
    }
    node.database_type
        .as_node_icon()
        .with_size(IconSize::Default)
}

fn apply_connection_node_config(
    node: &mut DbNode,
    config: &DbConnectionConfig,
    metadata: HashMap<String, String>,
) {
    node.name = config.name.to_string();
    node.database_type = config.database_type.clone();
    node.metadata.remove(EXTERNAL_DRIVER_ID_METADATA);
    node.metadata.remove(EXTERNAL_DRIVER_NAME_METADATA);
    node.metadata.remove(EXTERNAL_DRIVER_ICON_METADATA);
    node.metadata.extend(metadata);
}

fn apply_db_selection_state(
    selected_node_id: &mut Option<String>,
    selected_ix: &mut Option<usize>,
    context_menu_node_id: &mut Option<String>,
    node_id: &str,
    ix: usize,
) {
    *selected_node_id = Some(node_id.to_string());
    *selected_ix = Some(ix);
    *context_menu_node_id = None;
}

fn apply_db_context_menu_target(
    selected_node_id: &mut Option<String>,
    selected_ix: &mut Option<usize>,
    context_menu_node_id: &mut Option<String>,
    node_id: &str,
    ix: usize,
) {
    *selected_node_id = Some(node_id.to_string());
    *selected_ix = Some(ix);
    *context_menu_node_id = Some(node_id.to_string());
}

fn extension_menu_items_for_node(
    node: &DbNode,
    registry: &DbTreeExtensionMenuRegistry,
) -> Vec<DbTreeExtensionMenuItem> {
    registry.items_for_context(&DbTreeExtensionMenuContext {
        node_type: node.node_type,
        node_name: node.name.clone(),
        connection_id: node.connection_id.clone(),
        database_type: node.database_type.clone(),
    })
}

/// 菜单项图标：扩展目录里的图片文件走 `local-icon/` 资产命名空间，
/// 由应用 `AssetSource` 直接读盘（SVG 经 `img()` 解码可保留原色）。
/// 文件不存在时返回 `None`，菜单项退化成纯文字。
fn menu_item_icon(path: &std::path::Path) -> Option<gpui_component::Icon> {
    path.is_file().then(|| {
        gpui_component::Icon::default()
            .path(one_core::storage::connection_icon::local_icon_asset_path(path))
            .color()
    })
}

fn extension_action_context_for_item(
    node: &DbNode,
    item: &DbTreeExtensionMenuItem,
) -> DbTreeExtensionActionContext {
    DbTreeExtensionActionContext {
        extension_id: item.extension_id.clone(),
        command_id: item.command_id.clone(),
        node_id: node.id.clone(),
        node_name: node.name.clone(),
        node_type: node.node_type,
        database_type: node.database_type.clone(),
        connection_id: node.connection_id.clone(),
    }
}

// ============================================================================
// FlatDbEntry - 扁平化的树条目（用于 uniform_list 渲染）
// ============================================================================

#[derive(Clone)]
struct FlatDbEntry {
    node_id: String,
    depth: usize,
}

// ============================================================================
// DatabaseListItem - 数据库筛选列表项
// ============================================================================

#[derive(IntoElement)]
pub struct DatabaseListItem {
    db_id: String,
    db_name: String,
    db_selected: bool,
    selected: bool,
    view: Entity<DbTreeView>,
    connection_id: String,
}

impl DatabaseListItem {
    pub fn new(
        db_id: String,
        db_name: String,
        is_selected: bool,
        selected: bool,
        view: Entity<DbTreeView>,
        connection_id: String,
    ) -> Self {
        Self {
            db_id,
            db_name,
            db_selected: is_selected,
            selected,
            view,
            connection_id,
        }
    }
}

impl Selectable for DatabaseListItem {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for DatabaseListItem {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let view_item = self.view.clone();
        let conn_item = self.connection_id.clone();
        let db_name_item = self.db_name.clone();
        let db_name_display = self.db_name.clone();
        let is_selected = self.db_selected;

        h_flex()
            .id(SharedString::from(format!("db-item-{}", self.db_id)))
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .cursor_pointer()
            .rounded(px(4.0))
            .when(self.selected, |el| el.bg(cx.theme().list_active))
            .when(!self.selected, |el| {
                el.hover(|style| style.bg(cx.theme().list_hover))
            })
            .on_click(move |_, _, cx| {
                view_item.update(cx, |this, cx| {
                    this.toggle_database_selection(&conn_item, &db_name_item, cx);
                });
            })
            .child(
                Checkbox::new(SharedString::from(format!("db-check-{}", self.db_id)))
                    .checked(is_selected),
            )
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(db_name_display),
            )
    }
}

// ============================================================================
// DatabaseListDelegate - 数据库筛选列表代理
// ============================================================================

pub struct DatabaseListDelegate {
    view: Entity<DbTreeView>,
    connection_id: String,
    databases: Vec<(String, String)>,
    filtered_databases: Vec<(String, String)>,
    selected_index: Option<IndexPath>,
}

impl DatabaseListDelegate {
    pub fn new(
        view: Entity<DbTreeView>,
        connection_id: String,
        databases: Vec<(String, String)>,
    ) -> Self {
        let filtered_databases = databases.clone();
        Self {
            view,
            connection_id,
            databases,
            filtered_databases,
            selected_index: None,
        }
    }
}

impl ListDelegate for DatabaseListDelegate {
    type Item = DatabaseListItem;

    fn perform_search(
        &mut self,
        query: &str,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        if query.is_empty() {
            self.filtered_databases = self.databases.clone();
        } else {
            let query_lower = query.to_lowercase();
            self.filtered_databases = self
                .databases
                .iter()
                .filter(|(_, name)| name.to_lowercase().contains(&query_lower))
                .cloned()
                .collect();
        }
        cx.notify();
        Task::ready(())
    }

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.filtered_databases.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let (db_id, db_name) = self.filtered_databases.get(ix.row)?.clone();
        let is_selected = self
            .view
            .read(cx)
            .is_database_selected(&self.connection_id, &db_name);
        let selected = Some(ix) == self.selected_index;

        Some(DatabaseListItem::new(
            db_id,
            db_name,
            is_selected,
            selected,
            self.view.clone(),
            self.connection_id.clone(),
        ))
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
        self.selected_index = ix;
    }
}

// ============================================================================
// DbTreeView Events
// ============================================================================

/// 数据库树视图事件
#[derive(Debug, Clone)]
pub enum DbTreeViewEvent {
    /// 打开表数据标签页
    OpenTableData { node_id: String },
    /// 打开视图数据标签页
    OpenViewData { node_id: String },
    /// 打开函数编辑器
    OpenFunction { node_id: String },
    /// 打开存储过程编辑器
    OpenProcedure { node_id: String },
    /// 设计表（新建或编辑）
    DesignTable { node_id: String },
    /// 为指定数据库创建新查询
    CreateNewQuery { node_id: String },
    /// 打开数据库或 Schema 的 ER 图
    OpenErDiagram { node_id: String },
    /// 打开命名查询
    OpenNamedQuery { node_id: String },
    /// 重命名查询
    RenameQuery { node_id: String },
    /// 删除查询
    DeleteQuery { node_id: String },
    /// 在文件管理器中显示查询文件
    RevealQueryInFileManager { node_id: String },
    /// 在当前数据库的查询节点下添加外部 SQL 文件目录
    AddQueryDirectory { node_id: String },
    /// 将 SQL 文件复制到查询目录
    ImportQuerySql { node_id: String },
    /// 在当前查询目录下新建子目录
    CreateQueryFolder { node_id: String },
    /// 节点被选中（用于更新 objects panel）
    NodeSelected { node_id: String },
    /// 导入数据
    ImportData { node_id: String },
    /// 导出数据
    ExportData { node_id: String },
    /// 关闭连接
    CloseConnection { node_id: String },
    /// 删除连接
    DeleteConnection { node_id: String },
    /// 新建数据库
    CreateDatabase { node_id: String },
    /// 编辑数据库
    EditDatabase { node_id: String },
    /// 关闭数据库
    CloseDatabase { node_id: String },
    /// 删除数据库
    DeleteDatabase { node_id: String },
    /// 新建模式(Schema)
    CreateSchema { node_id: String },
    /// 删除模式(Schema)
    DeleteSchema { node_id: String },
    /// 删除表
    DeleteTable { node_id: String },
    /// 重命名表
    RenameTable { node_id: String },
    /// 复制表
    CopyTable { node_id: String },
    /// 清空表
    TruncateTable { node_id: String },
    /// 查看视图定义
    ViewDefinition { node_id: String },
    /// 复制视图 DDL
    CopyViewDdl { node_id: String },
    /// 删除视图
    DeleteView { node_id: String },
    /// 定位到当前激活的标签页对应的节点
    LocateActiveTab,
    /// 运行SQL文件
    RunSqlFile { node_id: String },
    /// 转储SQL文件（导出结构和/或数据）
    DumpSqlFile { node_id: String, mode: SqlDumpMode },
    /// 数据比较
    CompareData { node_id: String },
    /// 结构比较
    CompareSchema { node_id: String },
}

/// 根据节点类型获取图标（公共函数，可被其他模块复用）
pub fn get_icon_for_node_type(node_type: &DbNodeType, _theme: &gpui_component::Theme) -> Icon {
    match node_type {
        // A type-only caller has no database identity. The live tree path uses
        // `connection_node_icon`, which preserves built-in and external brands.
        DbNodeType::Connection => object_icon(IconName::Database),
        DbNodeType::Schema => object_icon(IconName::Schema),
        DbNodeType::Database => object_icon(IconName::Database),
        DbNodeType::Table => object_icon(IconName::Table),
        // 外部表沿用普通表图标（Navicat 中同样归在「表」目录）
        DbNodeType::ForeignTable => object_icon(IconName::Table),
        DbNodeType::View => object_icon(IconName::View),
        DbNodeType::MaterializedView => object_icon(IconName::View),
        DbNodeType::Function => object_icon(IconName::Function),
        DbNodeType::Procedure => object_icon(IconName::Procedure),
        DbNodeType::Column => object_icon(IconName::Column),
        DbNodeType::Index => object_icon(IconName::Index),
        DbNodeType::Trigger => object_icon(IconName::Trigger),
        DbNodeType::Sequence => object_icon(IconName::Sequence),
        DbNodeType::QueryFolder => object_icon(IconName::QueryFolderColor),
        DbNodeType::NamedQuery => object_icon(IconName::Query),
        _ => object_icon(IconName::File),
    }
}

fn object_icon(name: IconName) -> Icon {
    // Let the asset metadata choose between theme-tinted and intrinsic-color SVGs.
    Icon::new(name).with_size(IconSize::Default)
}

// ============================================================================
// DbTreeView - 数据库连接树视图（支持懒加载）
// ============================================================================

/// 搜索期间的分支展开记忆。
///
/// 搜索命中子节点的分支会自动展开（否则用户看不到命中的下级对象），
/// 但用户仍然可以手动收起它们，也可以主动展开一个自身命中、
/// 子项都不命中的分支（此时该分支的子项不再参与搜索过滤）。
/// 这些手动意愿持续到搜索词变化为止。
#[derive(Default)]
struct SearchExpansionState {
    /// 用户在本轮搜索里手动收起的节点。
    collapsed: HashSet<String>,
    /// 用户在本轮搜索里手动展开的节点：其子树不参与搜索过滤。
    opened: HashSet<String>,
    /// 本轮搜索实际渲染出子项的分支，用于判断箭头方向。
    expanded: HashSet<String>,
}

impl SearchExpansionState {
    /// 搜索结果中 `node_id` 分支是否展开子节点。
    fn should_expand_branch(&self, node_id: &str, has_matching_children: bool) -> bool {
        if self.collapsed.contains(node_id) {
            return false;
        }
        has_matching_children || self.opened.contains(node_id)
    }

    /// 该分支是否被用户在本轮搜索里主动展开（子树不参与搜索过滤）。
    fn is_opened(&self, node_id: &str) -> bool {
        self.opened.contains(node_id)
    }

    /// 记录本次展平中实际展开的分支。
    fn mark_expanded(&mut self, node_id: &str) {
        self.expanded.insert(node_id.to_string());
    }

    /// 该分支是否正在以展开状态显示。
    fn is_expanded(&self, node_id: &str) -> bool {
        self.expanded.contains(node_id)
    }

    /// 记录用户在本轮搜索里的展开/收起动作。
    fn record_toggle(&mut self, node_id: &str, collapsed: bool) {
        if collapsed {
            self.collapsed.insert(node_id.to_string());
            self.opened.remove(node_id);
        } else {
            self.collapsed.remove(node_id);
            self.opened.insert(node_id.to_string());
        }
    }

    /// 把当前所有自动展开的分支记为手动收起（用于「折叠全部」）。
    fn collapse_all_expanded(&mut self) {
        self.collapsed.extend(self.expanded.iter().cloned());
    }

    /// 新搜索词：忘掉上一轮的展开/收起意愿，命中的分支重新展开。
    fn reset_for_new_query(&mut self) {
        self.collapsed.clear();
        self.opened.clear();
    }

    /// 重新展平列表前清空「本轮实际展开」的记录。
    fn clear_expanded_branches(&mut self) {
        self.expanded.clear();
    }
}

/// 一次扁平化遍历的上下文。
#[derive(Clone, Copy)]
struct FlatEntryWalk<'a> {
    /// 本次搜索的匹配器（搜索词为空时不做任何过滤）。
    matcher: &'a TreeSearchMatcher,
    /// 当前所属连接，用于数据库筛选。
    connection_id: Option<&'a str>,
    /// 是否位于「搜索中用户主动展开的分支」子树内：子树内不再按搜索词过滤。
    force_visible: bool,
}

pub struct DbTreeView {
    focus_handle: FocusHandle,
    // 扁平化的树条目
    flat_entries: Vec<FlatDbEntry>,
    scroll_handle: UniformListScrollHandle,
    selected_ix: Option<usize>,
    selected_node_id: Option<String>,
    context_menu_node_id: Option<String>,
    // 存储 DbNode 映射 (ID -> DbNode)，用于懒加载
    db_nodes: HashMap<String, DbNode>,
    // 已经懒加载过子节点的集合
    loaded_children: HashSet<String>,
    // 正在加载的节点集合（用于显示加载状态）
    loading_nodes: HashSet<String>,
    // 加载失败的节点集合（用于显示错误状态）
    error_nodes: HashMap<String, String>,
    // 已展开的节点（用于在重建树时保持展开状态）
    expanded_nodes: HashSet<String>,
    // 搜索期间的分支展开记忆（命中的分支默认展开，用户手动收起后保持收起）
    search_expansion: SearchExpansionState,
    // 当前连接名称或者工作区名称
    connection_name: Option<String>,
    // 工作区ID
    workspace_id: Option<i64>,
    // 搜索输入框状态
    search_input: Entity<InputState>,
    // 搜索关键字
    search_query: String,
    /// 搜索框右侧开关（大小写 / 全词 / 正则）。
    search_options: TreeSearchOptions,
    // 搜索防抖序列号
    search_seq: u64,
    search_debouncer: Arc<Debouncer>,
    // 数据库筛选：连接ID -> 选中的数据库ID集合（None 表示全选）
    selected_databases: HashMap<String, Option<HashSet<String>>>,
    // 数据库筛选搜索词：连接ID -> 搜索词
    db_filter_search: HashMap<String, String>,
    // 数据库筛选列表状态：连接ID -> ListState
    db_filter_list_states: HashMap<String, Entity<ListState<DatabaseListDelegate>>>,
    // 数据库筛选 Popover 是否打开：连接ID -> bool（受控模式，避免树重建/虚拟化导致 Popover 关闭）
    db_filter_popover_open: HashMap<String, bool>,
    // 当前 Tab 跟踪的连接 ID 列表
    tracked_connection_ids: Vec<i64>,
    // 本树所在标签页自己的页签容器（`kind: "nsh"` 的菜单命令把扩展页开在这里）
    extension_tab_container: Option<gpui::WeakEntity<one_core::tab_container::TabContainer>>,

    _subscriptions: Vec<Subscription>,
}

impl DbTreeView {
    fn on_action_focus_search(
        &mut self,
        _: &FocusSearchInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        focus_search_input(&self.search_input, window, cx);
    }

    fn on_action_open_selected_table_query(
        &mut self,
        _: &OpenSelectedTableQuery,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node_id) = self.selected_node_id.clone() else {
            return;
        };
        let Some(node) = self.db_nodes.get(&node_id) else {
            return;
        };
        if matches!(
            node.node_type,
            DbNodeType::Table
                | DbNodeType::ForeignTable
                | DbNodeType::View
                | DbNodeType::MaterializedView
        ) {
            cx.emit(DbTreeViewEvent::CreateNewQuery { node_id });
        }
    }

    fn on_action_refresh_database_panel(
        &mut self,
        _: &RefreshDatabasePanel,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node_id) = self
            .selected_node_id
            .clone()
            .or_else(|| self.selected_or_first_node_id())
        else {
            return;
        };
        self.refresh_tree(node_id, cx);
    }

    /// 将 ContextMenuItem 渲染到 PopupMenu
    fn render_context_menu_items(
        menu: PopupMenu,
        items: Vec<crate::database_view_plugin::ContextMenuItem>,
        is_active: bool,
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        use crate::database_view_plugin::{ContextMenuEvent, ContextMenuItem};

        let mut result_menu = menu;

        for item in items {
            match item {
                ContextMenuItem::Item {
                    label,
                    event,
                    requires_active,
                } => {
                    let disabled = requires_active && !is_active;
                    match event {
                        ContextMenuEvent::TreeEvent(tree_event) => {
                            let view_clone = view.clone();
                            let item = PopupMenuItem::new(label).disabled(disabled).on_click(
                                window.listener_for(&view_clone, move |_this, _, _, cx| {
                                    cx.emit(tree_event.clone());
                                }),
                            );
                            result_menu = result_menu.item(item);
                        }
                        ContextMenuEvent::Custom(_) => {
                            // 暂不支持，预留扩展
                        }
                    }
                }
                ContextMenuItem::Separator => {
                    result_menu = result_menu.separator();
                }
                ContextMenuItem::Submenu {
                    label,
                    items: sub_items,
                    requires_active,
                } => {
                    let disabled = requires_active && !is_active;
                    let view_submenu = view.clone();
                    let submenu_entity =
                        PopupMenu::build(window, cx, move |submenu, window, cx| {
                            Self::render_context_menu_items(
                                submenu,
                                sub_items.clone(),
                                is_active,
                                &view_submenu,
                                window,
                                cx,
                            )
                        });
                    result_menu = result_menu
                        .item(PopupMenuItem::submenu(label, submenu_entity).disabled(disabled));
                }
            }
        }

        result_menu
    }

    fn render_extension_menu_items(
        menu: PopupMenu,
        items: Vec<DbTreeExtensionMenuItem>,
        is_active: bool,
        node: &DbNode,
        tab_container: Option<gpui::WeakEntity<one_core::tab_container::TabContainer>>,
    ) -> PopupMenu {
        let mut result_menu = menu;
        for item in items {
            let disabled = item.requires_active && !is_active;
            let context = extension_action_context_for_item(node, &item);
            let tab_container = tab_container.clone();
            let label = item.label.clone();
            let mut entry = PopupMenuItem::new(label).disabled(disabled);
            if let Some(icon) = item.icon.as_deref().and_then(menu_item_icon) {
                entry = entry.icon(icon);
            }
            result_menu = result_menu.item(entry.on_click(
                move |_, window, cx| {
                    match cx
                        .try_global::<GlobalDbTreeExtensionActionHandler>()
                        .cloned()
                    {
                        Some(handler) => {
                            handler.run(context.clone(), tab_container.clone(), window, cx)
                        }
                        None => warn!(
                            "db tree extension action handler is not registered for {}",
                            context.command_id
                        ),
                    }
                },
            ));
        }
        result_menu
    }

    /// 记下本树所在的页签容器：右键菜单里 `kind: "nsh"` 的命令要把扩展页
    /// 开在数据库自己的页签栏，和查询页签并排。
    pub fn set_extension_tab_container(
        &mut self,
        container: gpui::WeakEntity<one_core::tab_container::TabContainer>,
    ) {
        self.extension_tab_container = Some(container);
    }

    pub fn new(
        connections: &Vec<StoredConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let mut db_nodes = HashMap::new();
        let mut workspace_id = None;
        let mut unselected_databases_map = HashMap::new();
        let mut tracked_connection_ids = Vec::new();

        if connections.is_empty() {
            let node = DbNode::new(
                "root",
                t!("Connection.no_database_connected").to_string(),
                DbNodeType::Connection,
                "".to_string(),
                DatabaseType::MySQL,
            );
            db_nodes.insert("root".to_string(), node.clone());
        } else {
            for conn in connections {
                workspace_id = conn.workspace_id;
                let id = conn.id.unwrap_or(0).to_string();

                if let Some(conn_id) = conn.id {
                    tracked_connection_ids.push(conn_id);
                }

                let conn_config = match conn.to_db_connection() {
                    Ok(config) => config,
                    Err(e) => {
                        tracing::error!(
                            "{}",
                            t!(
                                "DbTreeView.parse_connection_config_failed",
                                id = id,
                                error = e
                            )
                            .to_string()
                        );
                        continue;
                    }
                };

                sync_selected_databases_for_connection(&mut unselected_databases_map, conn);

                let node = connection_node(id.clone(), conn_config.name.to_string(), &conn_config);
                db_nodes.insert(id, node.clone());
            }
        }

        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Common.search").to_string())
                .clean_on_escape()
        });
        let search_debouncer = Arc::new(Debouncer::new(Duration::from_millis(250)));

        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this: &mut Self,
             input: &Entity<InputState>,
             event: &InputEvent,
             _window,
             cx: &mut Context<Self>| {
                if let InputEvent::Change = event {
                    let query = input.read(cx).text().to_string();

                    this.search_seq += 1;
                    let current_seq = this.search_seq;
                    let debouncer = Arc::clone(&this.search_debouncer);
                    let query_for_task = query.clone();

                    cx.spawn(async move |view, cx| {
                        if debouncer.debounce(cx).await {
                            _ = view.update(cx, |this, cx| {
                                if this.search_seq == current_seq {
                                    this.apply_search_query(query_for_task.clone(), cx);
                                }
                            });
                        }
                    })
                    .detach();
                }
            },
        );

        // 订阅全局连接数据变更事件
        let mut subscriptions = vec![search_sub];
        if let Some(notifier) = cx.try_global::<GlobalConnectionNotifier>().cloned() {
            let notifier_sub = cx.subscribe(&notifier.0, Self::handle_connection_data_event);
            subscriptions.push(notifier_sub);
        }

        // 构建初始的扁平化条目
        let flat_entries = Self::build_initial_flat_entries(&db_nodes);

        Self {
            focus_handle,
            flat_entries,
            scroll_handle: UniformListScrollHandle::new(),
            selected_ix: None,
            selected_node_id: None,
            context_menu_node_id: None,
            db_nodes,
            loaded_children: HashSet::new(),
            loading_nodes: HashSet::new(),
            error_nodes: HashMap::new(),
            expanded_nodes: HashSet::new(),
            search_expansion: SearchExpansionState::default(),
            connection_name: None,
            workspace_id,
            search_input,
            search_query: String::new(),
            search_options: TreeSearchOptions::default(),
            search_seq: 0,
            search_debouncer,
            selected_databases: unselected_databases_map,
            db_filter_search: HashMap::new(),
            db_filter_list_states: HashMap::new(),
            db_filter_popover_open: HashMap::new(),
            tracked_connection_ids,
            extension_tab_container: None,
            _subscriptions: subscriptions,
        }
    }

    /// 构建初始的扁平化条目
    fn build_initial_flat_entries(db_nodes: &HashMap<String, DbNode>) -> Vec<FlatDbEntry> {
        let mut root_nodes: Vec<&DbNode> = db_nodes
            .values()
            .filter(|n| n.parent_context.is_none())
            .collect();
        root_nodes.sort();

        root_nodes
            .iter()
            .map(|n| FlatDbEntry {
                node_id: n.id.clone(),
                depth: 0,
            })
            .collect()
    }

    pub fn selected_or_first_node_id(&self) -> Option<String> {
        self.selected_node_id
            .clone()
            .or_else(|| self.flat_entries.first().map(|entry| entry.node_id.clone()))
    }

    pub fn selected_or_first_connection_id(&self) -> Option<String> {
        if let Some(node_id) = self.selected_node_id.as_ref()
            && let Some(node) = self.db_nodes.get(node_id)
        {
            return Some(node.connection_id.clone());
        }

        self.flat_entries.iter().find_map(|entry| {
            self.db_nodes
                .get(&entry.node_id)
                .map(|node| node.connection_id.clone())
        })
    }

    pub fn selected_or_first_node_id_for_types(&self, node_types: &[DbNodeType]) -> Option<String> {
        if let Some(node_id) = self.selected_node_id_for_types(node_types) {
            return Some(node_id);
        }
        self.flat_entries.iter().find_map(|entry| {
            self.db_nodes
                .get(&entry.node_id)
                .filter(|node| node_types.contains(&node.node_type))
                .map(|_| entry.node_id.clone())
        })
    }

    fn selected_node_id_for_types(&self, node_types: &[DbNodeType]) -> Option<String> {
        let node_id = self.selected_node_id.as_ref()?;
        self.db_nodes
            .get(node_id)
            .filter(|node| node_types.contains(&node.node_type))
            .map(|_| node_id.clone())
    }

    /// 处理全局连接数据变更事件
    fn handle_connection_data_event(
        &mut self,
        _notifier: Entity<one_core::connection_notifier::ConnectionDataNotifier>,
        event: &ConnectionDataEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ConnectionDataEvent::ConnectionDeleted { connection_id, .. } => {
                if self.tracked_connection_ids.contains(connection_id) {
                    self.remove_connection(&connection_id.to_string(), cx);
                }
            }
            ConnectionDataEvent::ConnectionUpdated { connection } => {
                if let Some(conn_id) = connection.id {
                    if self.tracked_connection_ids.contains(&conn_id) {
                        self.update_connection_info(connection, cx);
                    }
                }
            }
            ConnectionDataEvent::ConnectionCreated { connection } => {
                if connection.workspace_id == self.workspace_id && self.workspace_id.is_some() {
                    self.add_connection(connection, cx);
                }
            }
            ConnectionDataEvent::WorkspaceDeleted { workspace_id, .. } => {
                if self.workspace_id == Some(*workspace_id) {
                    info!(
                        "Workspace {} deleted, tree view may need to be closed",
                        workspace_id
                    );
                }
            }
            ConnectionDataEvent::WorkspaceUpdated { workspace_id } => {
                if self.workspace_id == Some(*workspace_id) {
                    info!("Workspace {} updated", workspace_id);
                }
            }
            ConnectionDataEvent::WorkspaceCreated { .. } => {}
            ConnectionDataEvent::SchemaChanged {
                connection_id,
                database,
                schema: _,
            } => {
                // DDL 变更后自动刷新受影响连接的树节点
                if self
                    .tracked_connection_ids
                    .contains(&connection_id.parse::<i64>().unwrap_or(-1))
                {
                    // 找到该连接下对应数据库节点并刷新
                    let target_node_id = self.find_database_node(connection_id, database);
                    if let Some(node_id) = target_node_id {
                        info!(
                            "Auto-refreshing tree after DDL: connection={}, database={}",
                            connection_id, database
                        );
                        self.refresh_tree(node_id, cx);
                    } else {
                        // 找不到具体数据库节点，刷新整个连接
                        info!(
                            "Auto-refreshing connection tree after DDL: connection={}",
                            connection_id
                        );
                        self.refresh_tree(connection_id.clone(), cx);
                    }
                }
            }
            // 数据级事件：表数据被清空不影响树结构，树无需刷新
            ConnectionDataEvent::TableDataCleared { .. } => {}
            ConnectionDataEvent::CredentialCreated { .. }
            | ConnectionDataEvent::CredentialUpdated { .. }
            | ConnectionDataEvent::CredentialDeleted { .. }
            | ConnectionDataEvent::CloudSyncRequested
            | ConnectionDataEvent::TeamCacheUpdated => {}
        }
    }

    /// 移除连接节点
    pub fn remove_connection(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        info!("Removing connection from DbTreeView: {}", connection_id);

        self.clear_node_descendants(connection_id);
        self.db_nodes.remove(connection_id);
        self.clear_node_all_state(connection_id);
        self.selected_databases.remove(connection_id);
        self.db_filter_list_states.remove(connection_id);
        self.db_filter_popover_open.remove(connection_id);

        if let Ok(conn_id) = connection_id.parse::<i64>() {
            self.tracked_connection_ids.retain(|&id| id != conn_id);
        }

        if self.selected_node_id.as_ref() == Some(&connection_id.to_string()) {
            self.selected_node_id = None;
            self.selected_ix = None;
        }

        self.rebuild_tree(cx);

        let conn_id = connection_id.to_string();
        let mut global_db_state = cx.global_mut::<GlobalDbState>().clone();
        cx.spawn(async move |_, cx| {
            let result = global_db_state
                .unregister_connection(cx, conn_id.clone())
                .await;
            match result {
                Ok(_) => {
                    info!("Unregistered connection {}", conn_id);
                }
                Err(err) => {
                    error!("Failed to unregister connection {}: {}", conn_id, err)
                }
            };
        })
        .detach();
    }

    /// 更新连接信息（名称等）
    fn update_connection_info(&mut self, connection: &StoredConnection, cx: &mut Context<Self>) {
        let connection = match resolve_connection_for_runtime(connection.clone(), cx) {
            Ok(connection) => connection,
            Err(error) => {
                warn!(
                    "Ignoring database connection update whose credentials could not be resolved \
                     (id={:?}, name={}): {}",
                    connection.id, connection.name, error
                );
                return;
            }
        };

        if let Ok(config) = connection.to_db_connection() {
            let id = connection.id.unwrap_or(0).to_string();
            info!("Updating connection info: {}", id);
            sync_selected_databases_for_connection(&mut self.selected_databases, &connection);

            if let Some(node) = self.db_nodes.get_mut(&id) {
                apply_connection_node_config(node, &config, external_driver_metadata(&config));
                let mut global_db_state = cx.global_mut::<GlobalDbState>().clone();
                let conn_id = id.clone();
                if let Some(exist_config) = global_db_state.get_config(&id) {
                    if exist_config.is_change(&config) {
                        cx.spawn(async move |_, cx| {
                            let result = global_db_state.update_connection(cx, config).await;
                            match result {
                                Ok(_) => {
                                    info!("Updating connection {}", conn_id);
                                }
                                Err(err) => {
                                    error!("Failed to Updating connection {}: {}", conn_id, err)
                                }
                            };
                        })
                        .detach();
                    }
                }
            }
            self.rebuild_tree(cx);
        }
    }

    /// 添加新连接节点
    pub fn add_connection(&mut self, connection: &StoredConnection, cx: &mut Context<Self>) {
        let connection = match resolve_connection_for_runtime(connection.clone(), cx) {
            Ok(connection) => connection,
            Err(error) => {
                warn!(
                    "Ignoring database connection creation whose credentials could not be \
                     resolved (id={:?}, name={}): {}",
                    connection.id, connection.name, error
                );
                return;
            }
        };

        if let Ok(config) = connection.to_db_connection() {
            let id = connection.id.unwrap_or(0).to_string();

            // 检查是否已存在
            if self.db_nodes.contains_key(&id) {
                return;
            }

            // 添加到跟踪列表
            if let Some(conn_id) = connection.id {
                if !self.tracked_connection_ids.contains(&conn_id) {
                    self.tracked_connection_ids.push(conn_id);
                }
            }

            sync_selected_databases_for_connection(&mut self.selected_databases, &connection);

            let node = connection_node(id.clone(), config.name.to_string(), &config);
            let global_db_state = cx.global_mut::<GlobalDbState>();
            global_db_state.register_connection(config);
            self.db_nodes.insert(id, node);
            self.rebuild_tree(cx);
        }
    }

    /// 折叠所有节点
    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded_nodes.clear();
        // 搜索命中的分支是自动展开的：折叠全部时也要把它们收起来，
        // 否则列表看上去毫无变化。
        if self.is_searching() {
            self.search_expansion.collapse_all_expanded();
        }
        self.rebuild_flat_entries(cx);
    }

    /// 设置连接名称
    pub fn set_connection_name(&mut self, name: String) {
        self.connection_name = Some(name);
    }

    /// 获取连接下的所有数据库或Schema节点（Oracle连接下是Schema）
    pub fn get_databases_for_connection(&self, connection_id: &str) -> Vec<(String, String)> {
        let mut databases = Vec::new();
        if let Some(conn_node) = self.db_nodes.get(connection_id) {
            for child in &conn_node.children {
                // Database 节点或者是 Connection 直接子节点的 Schema（Oracle）
                if child.node_type == DbNodeType::Database || child.node_type == DbNodeType::Schema
                {
                    databases.push((child.id.clone(), child.name.clone()));
                }
            }
        }
        databases
    }

    /// 检查节点是否应该被数据库筛选过滤
    /// 只有 Database 节点和 Connection 直接子节点的 Schema（Oracle）才需要筛选
    fn should_filter_by_database_selection(&self, node: &DbNode, connection_id: &str) -> bool {
        if node.node_type == DbNodeType::Database {
            return true;
        }
        if node.node_type == DbNodeType::Schema {
            // 只有当 Schema 是 Connection 的直接子节点时才筛选（Oracle 的情况）
            if let Some(parent_context) = &node.parent_context {
                return parent_context == connection_id;
            }
        }
        false
    }

    /// 获取选中的数据库数量
    pub fn get_selected_database_count(&self, connection_id: &str) -> (usize, usize) {
        let databases = self.get_databases_for_connection(connection_id);
        let total = databases.len();

        match self.selected_databases.get(connection_id) {
            None => (total, total),
            Some(None) => (total, total),
            Some(Some(selected)) => {
                let count = databases
                    .iter()
                    .filter(|(_, name)| selected.contains(name))
                    .count();
                (count, total)
            }
        }
    }

    /// 切换数据库选中状态
    pub fn toggle_database_selection(
        &mut self,
        connection_id: &str,
        database_name: &str,
        cx: &mut Context<Self>,
    ) {
        let databases = self.get_databases_for_connection(connection_id);
        let all_db_names: HashSet<String> =
            databases.iter().map(|(_, name)| name.clone()).collect();

        let selected = self
            .selected_databases
            .entry(connection_id.to_string())
            .or_insert(None);

        match selected {
            None => {
                let mut new_selected = all_db_names.clone();
                new_selected.remove(database_name);
                *selected = Some(new_selected);
            }
            Some(set) => {
                if set.contains(database_name) {
                    set.remove(database_name);
                } else {
                    set.insert(database_name.to_string());
                }
                if set.len() == all_db_names.len() {
                    *selected = None;
                }
            }
        }

        self.rebuild_tree(cx);
        self.save_database_filter(connection_id, cx);
    }

    /// 全选数据库
    pub fn select_all_databases(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        self.selected_databases
            .insert(connection_id.to_string(), None);
        self.rebuild_tree(cx);
        self.save_database_filter(connection_id, cx);
    }

    /// 清除筛选（取消全选）
    pub fn deselect_all_databases(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        self.selected_databases
            .insert(connection_id.to_string(), Some(HashSet::new()));
        self.rebuild_tree(cx);
        self.save_database_filter(connection_id, cx);
    }

    /// 将新数据库添加到已选择列表（用于新建数据库后自动选中）
    pub fn add_database_to_selection(
        &mut self,
        connection_id: &str,
        database_name: &str,
        cx: &mut Context<Self>,
    ) {
        if database_name.is_empty() {
            return;
        }

        match self.selected_databases.get_mut(connection_id) {
            None => {
                // 全选状态，不需要添加
            }
            Some(Some(set)) => {
                set.insert(database_name.to_string());
                self.save_database_filter(connection_id, cx);
            }
            Some(None) => {
                // 全选状态，不需要添加
            }
        }
    }

    /// 确保数据库节点存在于树中并展开
    pub fn ensure_database_node_expanded(
        &mut self,
        connection_id: &str,
        database_name: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if database_name.is_empty() {
            return None;
        }

        // 确认连接存在
        if !self.db_nodes.contains_key(connection_id) {
            return None;
        }

        let mut node_id = self.find_database_node(connection_id, database_name);
        if node_id.is_none() {
            self.add_database_to_selection(connection_id, database_name, cx);
            self.add_database_node(connection_id, database_name, cx);
            node_id = self.find_database_node(connection_id, database_name);
        } else {
            // 确保筛选状态包含该数据库
            self.add_database_to_selection(connection_id, database_name, cx);
        }

        let Some(node_id) = node_id else {
            return None;
        };

        self.expanded_nodes.insert(connection_id.to_string());
        self.expanded_nodes.insert(node_id.clone());
        // 同步更新选中节点，确保 lazy_load_children 完成后能正确触发 NodeSelected 事件
        self.selected_node_id = Some(node_id.clone());

        self.lazy_load_children(connection_id.to_string(), cx);
        self.lazy_load_children(node_id.clone(), cx);
        self.rebuild_tree(cx);

        Some(node_id)
    }

    /// 确保 Schema 节点存在于树中并展开。
    pub fn ensure_schema_node_expanded(
        &mut self,
        connection_id: &str,
        database_name: &str,
        schema_name: &str,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if schema_name.is_empty() || !self.db_nodes.contains_key(connection_id) {
            return None;
        }

        let schema_node_id = if database_name.is_empty() {
            format!("{}:{}", connection_id, schema_name)
        } else {
            let db_node_id =
                self.ensure_database_node_expanded(connection_id, database_name, cx)?;
            format!("{}:{}", db_node_id, schema_name)
        };

        self.expanded_nodes.insert(connection_id.to_string());
        if !database_name.is_empty() {
            self.expanded_nodes
                .insert(format!("{}:{}", connection_id, database_name));
        }
        self.expanded_nodes.insert(schema_node_id.clone());
        self.selected_node_id = Some(schema_node_id.clone());

        self.lazy_load_children(connection_id.to_string(), cx);
        if !database_name.is_empty() {
            self.lazy_load_children(format!("{}:{}", connection_id, database_name), cx);
        }
        if self.db_nodes.contains_key(&schema_node_id) {
            self.lazy_load_children(schema_node_id.clone(), cx);
            cx.emit(DbTreeViewEvent::NodeSelected {
                node_id: schema_node_id.clone(),
            });
        }

        self.rebuild_tree(cx);
        Some(schema_node_id)
    }

    pub fn locate_and_select_node(&mut self, node_id: &str, cx: &mut Context<Self>) {
        if node_id.is_empty() {
            return;
        }

        for ancestor_id in self.resolve_locate_ancestors(node_id) {
            self.expanded_nodes.insert(ancestor_id.clone());
            self.lazy_load_children(ancestor_id, cx);
        }

        self.selected_node_id = Some(node_id.to_string());
        self.context_menu_node_id = None;
        self.rebuild_tree(cx);
        self.selected_ix = self
            .flat_entries
            .iter()
            .position(|entry| entry.node_id == node_id);
        if let Some(ix) = self.selected_ix {
            self.scroll_handle
                .scroll_to_item(ix, ScrollStrategy::Center);
        }

        if self.db_nodes.contains_key(node_id) {
            cx.emit(DbTreeViewEvent::NodeSelected {
                node_id: node_id.to_string(),
            });
        }
        cx.notify();
    }

    fn resolve_locate_ancestors(&self, node_id: &str) -> Vec<String> {
        if let Some(node) = self.db_nodes.get(node_id) {
            return self.loaded_parent_chain(node);
        }

        Self::fallback_parent_chain(node_id)
    }

    fn loaded_parent_chain(&self, node: &DbNode) -> Vec<String> {
        let mut ancestors = Vec::new();
        let mut parent = node.parent_context.as_deref();
        while let Some(parent_id) = parent {
            ancestors.push(parent_id.to_string());
            parent = self
                .db_nodes
                .get(parent_id)
                .and_then(|node| node.parent_context.as_deref());
        }
        ancestors.reverse();
        ancestors
    }

    fn fallback_parent_chain(node_id: &str) -> Vec<String> {
        let mut ancestors = Vec::new();
        let mut current = String::new();

        for segment in node_id.split(':').take_while(|segment| !segment.is_empty()) {
            if !current.is_empty() {
                ancestors.push(current.clone());
                current.push(':');
            }
            current.push_str(segment);
        }

        ancestors
    }

    /// 保存数据库筛选状态到存储
    fn save_database_filter(&self, connection_id: &str, cx: &mut Context<Self>) {
        let selected_dbs: Option<Vec<String>> = match self.selected_databases.get(connection_id) {
            None => None,       // 全选
            Some(None) => None, // 全选
            Some(Some(selected_set)) => {
                // 保存已选中的数据库列表
                Some(selected_set.iter().cloned().collect())
            }
        };

        let Some(storage_state) = cx.try_global::<GlobalStorageState>() else {
            warn!(
                "GlobalStorageState 不存在，无法持久化连接 {} 的数据库筛选状态",
                connection_id
            );
            return;
        };
        let connection_id_str = connection_id.to_string();
        let storage = storage_state.storage.clone();

        cx.spawn(async move |_view, cx| {
            use one_core::gpui_tokio::Tokio;
            use one_core::storage::ConnectionRepository;
            use one_core::storage::traits::Repository;

            let conn_id: i64 = match connection_id_str.parse() {
                Ok(id) => id,
                Err(_) => return Ok::<(), anyhow::Error>(()),
            };

            let result = Tokio::spawn_result(cx, async move {
                if let Some(repo) = storage.get::<ConnectionRepository>() {
                    if let Ok(Some(mut conn)) = repo.get(conn_id) {
                        conn.set_selected_databases(selected_dbs);
                        repo.update(&conn)?;
                        return Ok(Some(conn));
                    }
                }
                Ok(None)
            })
            .await;

            if let Ok(Some(connection)) = result {
                let _ = cx.update(|cx| {
                    if let Some(notifier) = get_notifier(cx) {
                        notifier.update(cx, |_, cx| {
                            cx.emit(ConnectionDataEvent::ConnectionUpdated { connection });
                        });
                    }
                });
            }
            Ok(())
        })
        .detach();
    }

    /// 检查数据库是否被选中
    pub fn is_database_selected(&self, connection_id: &str, database_name: &str) -> bool {
        match self.selected_databases.get(connection_id) {
            None => true,
            Some(None) => true,
            Some(Some(set)) => set.contains(database_name),
        }
    }

    /// 检查是否全选
    pub fn is_all_selected(&self, connection_id: &str) -> bool {
        match self.selected_databases.get(connection_id) {
            None => true,
            Some(None) => true,
            Some(Some(set)) => {
                let databases = self.get_databases_for_connection(connection_id);
                let all_names: HashSet<&String> = databases.iter().map(|(_, name)| name).collect();
                set.len() == all_names.len() && set.iter().all(|name| all_names.contains(name))
            }
        }
    }

    /// 设置数据库筛选搜索词
    pub fn set_db_filter_search(
        &mut self,
        connection_id: &str,
        query: String,
        cx: &mut Context<Self>,
    ) {
        self.db_filter_search
            .insert(connection_id.to_string(), query);
        cx.notify();
    }

    /// 获取数据库筛选搜索词
    pub fn get_db_filter_search(&self, connection_id: &str) -> String {
        self.db_filter_search
            .get(connection_id)
            .cloned()
            .unwrap_or_default()
    }

    /// 获取过滤后的数据库列表
    pub fn get_filtered_databases(&self, connection_id: &str) -> Vec<(String, String)> {
        let databases = self.get_databases_for_connection(connection_id);
        let search_query = self.get_db_filter_search(connection_id).to_lowercase();

        if search_query.is_empty() {
            databases
        } else {
            databases
                .into_iter()
                .filter(|(_, name)| name.to_lowercase().contains(&search_query))
                .collect()
        }
    }

    /// 取已加载到树中的节点。
    pub fn node(&self, node_id: &str) -> Option<DbNode> {
        self.db_nodes.get(node_id).cloned()
    }

    /// 刷新指定节点及其子节点
    ///
    /// 这个方法会：
    /// 1. 取消节点的「已加载」标记，让它重新拉一次子节点（**不清空**已有子节点）
    /// 2. 使该节点相关的元数据缓存失效
    /// 3. 重新加载子节点，新数据到达时整体替换旧子树
    /// 4. 如果节点已展开，保持展开状态
    ///
    /// 之所以不提前清空：清空会让这个节点——以及搜索/过滤命中它子节点的分支——
    /// 在刷新期间从界面上先消失一下再长回来（issue #362）。
    /// 已打开的连接根节点 id（`only` 给定时只返回该连接）。
    ///
    /// 宿主侧的 `navop.db.refreshTree` 拿不到连接快照，用它枚举“哪些连接根
    /// 需要刷新”；节点按 id 排序，保证同一棵树上的刷新顺序稳定。
    pub fn connection_root_ids(&self, only: Option<&str>) -> Vec<String> {
        let mut ids: Vec<String> = self
            .db_nodes
            .values()
            .filter(|node| node.node_type == DbNodeType::Connection)
            .filter(|node| only.map_or(true, |id| id == node.id))
            .map(|node| node.id.clone())
            .collect();
        ids.sort();
        ids
    }

    pub fn refresh_tree(&mut self, node_id: String, cx: &mut Context<Self>) {
        let refresh_node_id = self
            .db_nodes
            .get(&node_id)
            .and_then(|node| match node.node_type {
                DbNodeType::View | DbNodeType::MaterializedView | DbNodeType::Function => {
                    node.parent_context.clone()
                }
                _ => None,
            })
            .unwrap_or_else(|| node_id.clone());

        info!("Refreshing node in DbTreeView: {}", refresh_node_id);

        let should_reload_children = self.expanded_nodes.contains(&refresh_node_id);
        let refresh_node = self.db_nodes.get(&refresh_node_id).cloned();
        // 刷新期间**保留**已经显示出来的子树：这里只清掉「已加载」标记让下面重新拉一次，
        // 不清空子节点。提前清空会让这个节点——以及搜索/过滤命中它子节点的分支——在刷新
        // 的瞬间从界面上消失，等懒加载回来才重新长出来（issue #362）。
        // 旧子树会在新数据到达时由 `install_loaded_children` 整体替换并回收。
        self.clear_node_loading_state(&refresh_node_id);
        self.rebuild_tree(cx);

        let Some(refresh_node) = refresh_node else {
            return;
        };

        let refresh_scope = resolve_refresh_metadata_scope(&refresh_node);
        let connection_id = refresh_node.connection_id.clone();
        let global_state = cx.global::<GlobalDbState>().clone();
        let cache_ctx = global_state
            .get_config(&connection_id)
            .map(|config| db::CacheContext::from_config(&config));
        let cache = cx.try_global::<db::GlobalNodeCache>().cloned();
        let refresh_node_id_for_task = refresh_node_id.clone();

        cx.spawn(async move |this, cx: &mut AsyncApp| {
            if let Some(cache) = cache {
                let cache_ctx = cache_ctx.clone();
                let connection_id = connection_id.clone();
                let refresh_scope = refresh_scope.clone();
                let refresh_node_id = refresh_node_id_for_task.clone();

                if let Err(err) = Tokio::spawn(cx, async move {
                    if let Some(cache_ctx) = cache_ctx.as_ref() {
                        cache
                            .invalidate_node_recursive(cache_ctx, &refresh_node_id)
                            .await;
                    }

                    match refresh_scope {
                        RefreshMetadataScope::None => {}
                        RefreshMetadataScope::Connection => {
                            cache.invalidate_connection_metadata(&connection_id).await;
                        }
                        RefreshMetadataScope::Database(database) => {
                            cache.invalidate_database(&connection_id, &database).await;
                        }
                    }
                })
                .await
                {
                    error!("刷新数据库树缓存时 Tokio 任务失败: {}", err);
                }
            }

            _ = this.update(cx, |this, cx| {
                if should_reload_children {
                    this.lazy_load_children(refresh_node_id_for_task.clone(), cx);
                } else {
                    this.rebuild_tree(cx);
                }
            });
        })
        .detach();
    }

    /// 清理节点的加载/错误状态（不包含展开状态）
    fn clear_node_loading_state(&mut self, node_id: &str) {
        self.loaded_children.remove(node_id);
        self.loading_nodes.remove(node_id);
        self.error_nodes.remove(node_id);
    }

    /// 把「新子树里仍未加载」的节点从已加载记忆里剔除。
    ///
    /// 刷新会整体换掉子树，新数据里仍是懒加载状态的节点（表下的索引 / 外键文件夹等）
    /// 必须重新可查，否则会被 `lazy_load_children` 当成已加载直接跳过，一直是空的。
    fn forget_unloaded_nodes(&mut self, unloaded_ids: &[String]) {
        for unloaded_id in unloaded_ids {
            self.loaded_children.remove(unloaded_id);
        }
    }

    /// 清理节点的所有状态（包含展开状态）
    fn clear_node_all_state(&mut self, node_id: &str) {
        self.clear_node_loading_state(node_id);
        self.expanded_nodes.remove(node_id);
    }

    /// 重置节点的子节点状态
    fn reset_node_children(&mut self, node_id: &str) {
        if let Some(node) = self.db_nodes.get_mut(node_id) {
            node.children.clear();
            node.children_loaded = false;
        }
    }

    /// 从父节点的子节点列表中移除指定节点
    fn remove_from_parent(&mut self, node_id: &str) {
        if let Some(node) = self.db_nodes.get(node_id).cloned() {
            if let Some(parent_context) = &node.parent_context {
                if let Some(parent_node) = self.db_nodes.get_mut(parent_context) {
                    parent_node.children.retain(|child| child.id != node_id);
                }
            }
        }
    }

    /// 完整移除一个节点（清理后代、从父节点移除、清理状态、从db_nodes移除）
    fn remove_node_complete(&mut self, node_id: &str) {
        self.clear_node_descendants(node_id);
        self.remove_from_parent(node_id);
        self.db_nodes.remove(node_id);
        self.clear_node_all_state(node_id);
    }

    /// 递归清除节点所有后代的展开状态
    ///
    /// 用于关闭连接/数据库时彻底清理展开状态，避免重新连接后自动展开旧节点。
    fn clear_expanded_descendants(&mut self, node_id: &str) {
        let child_ids: Vec<String> = if let Some(node) = self.db_nodes.get(node_id) {
            node.children.iter().map(|c| c.id.clone()).collect()
        } else {
            return;
        };

        for child_id in child_ids {
            self.clear_expanded_descendants(&child_id);
            self.expanded_nodes.remove(&child_id);
        }
    }

    /// 递归清除节点的所有后代
    ///
    /// 注意：此方法不会清除展开状态(expanded_nodes)，因为展开状态是用户的UI状态，
    /// 应该独立于节点数据。如果节点被删除，展开状态自然不会生效；
    /// 如果节点仍然存在（刷新后重新加载），展开状态应该被保留。
    fn clear_node_descendants(&mut self, node_id: &str) {
        for child_id in remove_descendants(&mut self.db_nodes, node_id) {
            self.clear_node_loading_state(&child_id);
        }
    }

    /// 懒加载节点的子节点
    fn lazy_load_children(&mut self, node_id: String, cx: &mut Context<Self>) {
        // 如果已经加载过或正在加载，跳过
        if self.loaded_children.contains(&node_id) || self.loading_nodes.contains(&node_id) {
            return;
        }

        // 获取节点信息
        let node = match self.db_nodes.get(&node_id) {
            Some(n) => n.clone(),
            None => {
                error!(
                    "DbTreeView lazy_load_children: node not found in db_nodes: {}",
                    node_id
                );
                return;
            }
        };

        info!(
            "DbTreeView lazy_load_children: attempting to load children for: {} (type: {:?})",
            node_id, node.node_type
        );

        // 标记为正在加载
        self.error_nodes.remove(&node_id);
        self.loading_nodes.insert(node_id.clone());
        cx.notify();

        let Some(global_state) = cx.try_global::<GlobalDbState>() else {
            warn!(
                "GlobalDbState 不存在，无法加载连接 {} 的子节点",
                &node.connection_id
            );
            return;
        };
        let global_state = global_state.clone();
        let clone_node_id = node_id.clone();
        let connection_id = node.connection_id.clone();
        let node_type = node.node_type;

        cx.spawn(async move |this, cx: &mut AsyncApp| {
            // 使用 DatabasePlugin 的方法加载子节点，添加超时机制
            let children_result = global_state.load_node_children(cx, connection_id.clone(), node.clone()).await;

            this.update(cx, |this: &mut Self, cx| {
                // 移除加载状态
                this.loading_nodes.remove(&clone_node_id);

                match children_result {
                    Ok(children) => {
                        info!("DbTreeView lazy_load_children: loaded {} children for node: {}", children.len(), clone_node_id);
                        // 标记为已加载，清除错误状态
                        this.loaded_children.insert(clone_node_id.clone());
                        this.error_nodes.remove(&clone_node_id);

                        // 如果是 Connection 节点，设置为活跃状态
                        if node_type == DbNodeType::Connection {
                            if let Ok(conn_id) = connection_id.parse::<i64>() {
                                cx.global_mut::<ActiveConnections>().add(conn_id);
                            }
                        }

                        // 新数据到达：用它整体替换这个节点的子树，顺带回收被替换掉的旧后代。
                        // 替换发生在这里（而不是刷新发起时），所以刷新期间界面一直有内容显示。
                        let unloaded_ids =
                            install_loaded_children(&mut this.db_nodes, &clone_node_id, &children);
                        // 新子树里没加载过的节点不能再算「已加载」：否则刷新之后展开它们时
                        // 会被 `lazy_load_children` 直接跳过，永远停在空白状态。
                        this.forget_unloaded_nodes(&unloaded_ids);
                        for child in &children {
                            trace!("DbTreeView lazy_load_children: adding child: {} (type: {:?})", child.id, child.node_type);
                        }
                        // 子节点加载完成后，如果该节点是当前选中节点，重新触发选中事件以刷新对象页签
                        if this.selected_node_id.as_ref().is_some_and(|id| id == &clone_node_id) {
                            cx.emit(DbTreeViewEvent::NodeSelected{node_id: clone_node_id.clone()})
                        }

                        // 检查子节点是否在 expanded_nodes 中，如果是，递归加载它们的子节点
                        // 这确保刷新后已展开的节点能恢复其子节点
                        let children_to_expand: Vec<String> = children
                            .iter()
                            .filter(|child| this.expanded_nodes.contains(&child.id))
                            .map(|child| child.id.clone())
                            .collect();

                        // 重建树结构
                        this.rebuild_tree(cx);

                        // 触发已展开子节点的懒加载
                        for child_id in children_to_expand {
                            this.lazy_load_children(child_id, cx);
                        }
                    }
                    Err(e) => {
                        error!("DbTreeView lazy_load_children: failed to execute load_node_children for {}: {}", clone_node_id, e);
                        this.expanded_nodes.remove(&clone_node_id);
                        // 记录错误状态
                        this.error_nodes.insert(clone_node_id.clone(), e.to_string());
                        this.rebuild_tree(cx);
                    }
                }
            }).ok();
        }).detach();
    }

    /// 重建扁平化的树条目
    pub fn rebuild_flat_entries(&mut self, cx: &mut Context<Self>) {
        self.flat_entries.clear();
        self.selected_ix = None;
        self.search_expansion.clear_expanded_branches();

        // 获取根节点并排序
        let mut root_nodes: Vec<DbNode> = self
            .db_nodes
            .values()
            .filter(|n| n.parent_context.is_none())
            .cloned()
            .collect();
        root_nodes.sort();

        // 递归添加条目
        let matcher = TreeSearchMatcher::new(&self.search_query, self.search_options);
        let walk = FlatEntryWalk {
            matcher: &matcher,
            connection_id: None,
            force_visible: false,
        };
        for node in root_nodes {
            self.add_flat_entry_recursive(&node.id, 0, walk);
        }

        cx.notify();
    }

    /// 递归添加扁平化条目
    fn add_flat_entry_recursive(
        &mut self,
        node_id: &str,
        depth: usize,
        walk: FlatEntryWalk<'_>,
    ) -> bool {
        let node = match self.db_nodes.get(node_id) {
            Some(n) => n.clone(),
            None => return false,
        };

        // 确定当前所属的连接ID
        let conn_id = if node.node_type == DbNodeType::Connection {
            Some(node.id.as_str())
        } else {
            walk.connection_id
        };

        // 如果是数据库或Schema节点（Oracle），检查是否被选中
        if let Some(cid) = conn_id {
            if self.should_filter_by_database_selection(&node, cid) {
                let is_selected = match self.selected_databases.get(cid) {
                    None => true,
                    Some(None) => true,
                    Some(Some(set)) => set.contains(&node.name),
                };
                if !is_selected {
                    return false;
                }
            }
        }

        // 检查当前节点是否匹配搜索（用户主动展开的分支内不再过滤）
        let self_matches = walk.force_visible || Self::node_matches_query(&node, walk.matcher);

        // 检查子节点是否有匹配的
        let mut has_matching_children = false;
        let mut matching_children: Vec<String> = Vec::new();

        if node.children_loaded && !node.children.is_empty() {
            for child in &node.children {
                let child_id = child.id.clone();
                // 递归检查子节点（但先不添加，只是检查是否匹配）
                if self.check_node_matches(&child_id, walk.matcher, conn_id) {
                    has_matching_children = true;
                    matching_children.push(child_id);
                }
            }
        }

        // 如果当前节点不匹配且没有匹配的子节点，跳过
        if !self_matches && !has_matching_children {
            return false;
        }

        // 添加当前节点
        self.flat_entries.push(FlatDbEntry {
            node_id: node_id.to_string(),
            depth,
        });

        // 搜索期间命中的分支自动展开（用户手动收起过则保持收起），
        // 非搜索期间沿用持久展开状态。
        let search_active = !walk.matcher.is_empty();
        let should_show_children = if !search_active {
            self.expanded_nodes.contains(node_id)
        } else {
            let expanded = self
                .search_expansion
                .should_expand_branch(node_id, has_matching_children);
            if expanded {
                self.search_expansion.mark_expanded(node_id);
            }
            expanded
        };

        if should_show_children {
            // 搜索态下用户在「过滤后一个子项都没有」的分支上主动展开：
            // 该分支子树不再参与搜索过滤，否则点开也看不到任何节点。
            let opens_empty_branch =
                search_active && !has_matching_children && self.search_expansion.is_opened(node_id);
            let child_walk = FlatEntryWalk {
                matcher: walk.matcher,
                connection_id: conn_id,
                force_visible: walk.force_visible || opens_empty_branch,
            };
            // 需要克隆 children 以避免借用冲突
            let children: Vec<String> = node.children.iter().map(|c| c.id.clone()).collect();
            for child_id in children {
                self.add_flat_entry_recursive(&child_id, depth + 1, child_walk);
            }
        }

        true
    }

    /// 节点的名称或备注是否命中当前搜索（搜索词为空时都算命中）。
    fn node_matches_query(node: &DbNode, matcher: &TreeSearchMatcher) -> bool {
        if matcher.is_empty() {
            return true;
        }
        matcher.matches(&node.name)
            || node
                .metadata
                .get("comment")
                .is_some_and(|comment| matcher.matches(comment))
    }

    /// 检查节点是否匹配搜索条件（不添加条目，仅检查）
    fn check_node_matches(
        &self,
        node_id: &str,
        matcher: &TreeSearchMatcher,
        current_connection_id: Option<&str>,
    ) -> bool {
        let node = match self.db_nodes.get(node_id) {
            Some(n) => n,
            None => return false,
        };

        // 确定当前所属的连接ID
        let conn_id = if node.node_type == DbNodeType::Connection {
            Some(node.id.as_str())
        } else {
            current_connection_id
        };

        // 如果是数据库或Schema节点（Oracle），检查是否被选中
        if let Some(cid) = conn_id {
            if self.should_filter_by_database_selection(node, cid) {
                let is_selected = match self.selected_databases.get(cid) {
                    None => true,
                    Some(None) => true,
                    Some(Some(set)) => set.contains(&node.name),
                };
                if !is_selected {
                    return false;
                }
            }
        }

        // 检查当前节点是否匹配
        if Self::node_matches_query(node, matcher) {
            return true;
        }

        // 检查子节点
        if node.children_loaded {
            for child in &node.children {
                if self.check_node_matches(&child.id, matcher, conn_id) {
                    return true;
                }
            }
        }

        false
    }

    /// 检查节点是否需要显示展开箭头（有子节点或可能有子节点）
    fn node_has_children(&self, node_id: &str) -> bool {
        if let Some(node) = self.db_nodes.get(node_id) {
            // 如果已有子节点，显示箭头
            if !node.children.is_empty() {
                return true;
            }
            // Connection、Database、Schema 未激活时不显示箭头，只能通过双击激活
            if matches!(
                node.node_type,
                DbNodeType::Connection | DbNodeType::Database | DbNodeType::Schema
            ) {
                return false;
            }
            // 其他类型：未加载但可能有子节点时显示箭头
            if !node.children_loaded {
                return matches!(
                    node.node_type,
                    DbNodeType::Table
                        | DbNodeType::ForeignTable
                        | DbNodeType::TablesFolder
                        | DbNodeType::ViewsFolder
                        | DbNodeType::MaterializedViewsFolder
                        | DbNodeType::ColumnsFolder
                        | DbNodeType::IndexesFolder
                        | DbNodeType::FunctionsFolder
                        | DbNodeType::ProceduresFolder
                        | DbNodeType::TriggersFolder
                        | DbNodeType::SequencesFolder
                        | DbNodeType::QueriesFolder
                        | DbNodeType::QueryFolder
                        | DbNodeType::ForeignKeysFolder
                        | DbNodeType::ChecksFolder
                );
            }
        }
        false
    }

    /// 应用新的搜索词（搜索框防抖后调用）。
    ///
    /// 搜索词变化时一并丢弃上一轮搜索里的手动收起记忆，
    /// 让新命中的分支重新展开。
    fn apply_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if query != self.search_query {
            self.search_expansion.reset_for_new_query();
        }
        self.search_query = query;
        self.rebuild_flat_entries(cx);
    }

    /// 保持向后兼容的方法别名
    pub fn rebuild_tree(&mut self, cx: &mut Context<Self>) {
        self.rebuild_flat_entries(cx);
    }

    /// 搜索词是否正在生效（只键入空白不算）。
    fn is_searching(&self) -> bool {
        !self.search_query.trim().is_empty()
    }

    /// 节点当前是否呈现为展开。
    ///
    /// 搜索态下箭头必须与实际渲染出来的子项一致，否则会出现
    /// 「箭头是展开的、下面却没有节点」；非搜索态沿用持久展开状态。
    fn is_node_expanded(&self, node_id: &str) -> bool {
        if self.is_searching() {
            self.search_expansion.is_expanded(node_id)
        } else {
            self.expanded_nodes.contains(node_id)
        }
    }

    /// 切换搜索框右侧的匹配开关（大小写 / 全词 / 正则）。
    pub(crate) fn set_search_options(
        &mut self,
        options: TreeSearchOptions,
        cx: &mut Context<Self>,
    ) {
        if self.search_options == options {
            return;
        }
        self.search_options = options;
        // 匹配方式变了等于换了一次搜索：忘掉上一轮的手动展开/收起意愿。
        self.search_expansion.reset_for_new_query();
        self.rebuild_flat_entries(cx);
    }

    /// 切换节点的展开状态。
    ///
    /// 搜索期间命中的分支是自动展开的，这里同时记下用户的手动意愿，
    /// 否则重建列表后它们又会被自动展开；手动展开的主体则会连同子树
    /// 一起渲染出来（搜索态下也能看到例如一个命中表的全部列）。
    fn toggle_node_expansion(&mut self, node_id: &str, cx: &mut Context<Self>) {
        let expanded = self.is_node_expanded(node_id);
        if expanded {
            self.expanded_nodes.remove(node_id);
        } else {
            self.expanded_nodes.insert(node_id.to_string());
            self.lazy_load_children(node_id.to_string(), cx);
        }
        if self.is_searching() {
            // 切换前是展开状态，就意味着这次操作是「收起」。
            self.search_expansion.record_toggle(node_id, expanded);
        }
        self.rebuild_flat_entries(cx);
    }

    /// 搜索框右侧的匹配开关：大小写（Cc）、全词（W）、正则（.*）。
    fn render_search_options(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let mut row = h_flex().gap_0p5().items_center();
        for toggle in search_toggle_views(self.search_options, self.has_invalid_regex()) {
            let view = view.clone();
            let next = toggle.next;
            row = row.child(
                Toggle::new(toggle.element_id)
                    .label(toggle.label)
                    .tooltip(toggle.tooltip)
                    .checked(toggle.checked)
                    .disabled(toggle.disabled)
                    .xsmall()
                    .when(toggle.invalid, |this| this.text_color(cx.theme().red))
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.set_search_options(next, cx));
                    }),
            );
        }
        row.into_any_element()
    }

    /// 当前搜索词写成非法正则（搜索框要给出提示）。
    fn has_invalid_regex(&self) -> bool {
        self.search_options.has_invalid_regex(&self.search_query)
    }

    /// 行内高亮用的搜索词。
    ///
    /// 正则模式下的匹配位置反推不出字面量，索性不高亮，避免误导。
    fn highlight_query(&self) -> SharedString {
        if self.search_options.regex {
            SharedString::default()
        } else {
            self.search_query.trim().to_string().into()
        }
    }

    fn render_database_filter_popover(
        view: &Entity<Self>,
        connection_id: &str,
        list_state: &Entity<ListState<DatabaseListDelegate>>,
        cx: &mut App,
    ) -> AnyElement {
        let view_clone = view.clone();
        let conn_id = connection_id.to_string();
        let is_all_selected = view.read(cx).is_all_selected(&conn_id);

        v_flex()
            .w(px(280.0))
            .max_h(px(400.0))
            .gap_2()
            .p_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child({
                                let view_select = view_clone.clone();
                                let conn_select = conn_id.clone();
                                Checkbox::new("select-all")
                                    .checked(is_all_selected)
                                    .on_click(move |_, _, cx| {
                                        view_select.update(cx, |this, cx| {
                                            if this.is_all_selected(&conn_select) {
                                                this.deselect_all_databases(&conn_select, cx);
                                            } else {
                                                this.select_all_databases(&conn_select, cx);
                                            }
                                        });
                                    })
                            })
                            .child(div().text_sm().child(t!("Common.select_all").to_string())),
                    )
                    .child({
                        let view_clear = view_clone.clone();
                        let conn_clear = conn_id.clone();
                        Button::new("clear-filter")
                            .ghost()
                            .small()
                            .label(t!("Common.clear_filter"))
                            .on_click(move |_, _, cx| {
                                view_clear.update(cx, |this, cx| {
                                    this.deselect_all_databases(&conn_clear, cx);
                                });
                            })
                    }),
            )
            .child(div().border_t_1().border_color(cx.theme().border))
            .child(
                List::new(list_state)
                    .w_full()
                    .max_h(px(320.0))
                    .p(px(8.))
                    .flex_1()
                    .w_full()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius),
            )
            .into_any_element()
    }

    pub fn active_connection(&mut self, active_conn_id: String, cx: &mut Context<Self>) {
        self.selected_node_id = Some(active_conn_id.clone());
        self.expanded_nodes.insert(active_conn_id.clone());
        self.lazy_load_children(active_conn_id, cx);
        self.rebuild_tree(cx);
    }

    /// 根据节点类型获取图标
    fn get_icon_for_node(&self, node_id: &str, is_expanded: bool, _cx: &mut Context<Self>) -> Icon {
        let node = self.db_nodes.get(node_id);
        match node.map(|n| &n.node_type) {
            Some(DbNodeType::Connection) => {
                if let Some(n) = node {
                    connection_node_icon(n)
                } else {
                    object_icon(IconName::Database)
                }
            }
            Some(DbNodeType::Database) => object_icon(IconName::Database),
            Some(DbNodeType::Schema) => object_icon(IconName::Schema),

            Some(DbNodeType::TablesFolder) => object_icon(IconName::FolderTables),
            Some(DbNodeType::ViewsFolder) => object_icon(IconName::FolderViews),
            Some(DbNodeType::FunctionsFolder) => object_icon(IconName::FolderFunctions),
            Some(DbNodeType::ProceduresFolder) => object_icon(IconName::FolderProcedures),
            Some(DbNodeType::TriggersFolder) => object_icon(IconName::FolderTriggers),
            Some(DbNodeType::ForeignKeysFolder) => object_icon(IconName::FolderForeignKeys),
            Some(DbNodeType::ChecksFolder) => object_icon(IconName::FolderCheckConstraints),
            Some(DbNodeType::QueriesFolder) => object_icon(IconName::FolderQueries),
            Some(DbNodeType::QueryFolder) => {
                let icon = if is_expanded {
                    IconName::QueryFolderOpenColor
                } else {
                    IconName::QueryFolderColor
                };
                object_icon(icon)
            }
            Some(DbNodeType::ColumnsFolder) => object_icon(IconName::FolderColumns),
            Some(DbNodeType::IndexesFolder) => object_icon(IconName::FolderIndexes),
            Some(DbNodeType::SequencesFolder) => object_icon(IconName::FolderSequences),

            Some(DbNodeType::Table) => object_icon(IconName::Table),
            Some(DbNodeType::ForeignTable) => object_icon(IconName::Table),
            Some(DbNodeType::View) => object_icon(IconName::View),
            Some(DbNodeType::MaterializedView) => object_icon(IconName::View),
            Some(DbNodeType::MaterializedViewsFolder) => object_icon(IconName::FolderViews),
            Some(DbNodeType::Function) => object_icon(IconName::Function),
            Some(DbNodeType::Procedure) => object_icon(IconName::Procedure),
            Some(DbNodeType::Column) => {
                let is_primary_key = node
                    .and_then(|n| n.metadata.get("is_primary_key"))
                    .map(|v| v == "true")
                    .unwrap_or(false);
                if is_primary_key {
                    object_icon(IconName::PrimaryKey)
                } else {
                    object_icon(IconName::Column)
                }
            }
            Some(DbNodeType::Index) => object_icon(IconName::Index),
            Some(DbNodeType::ForeignKey) => object_icon(IconName::GoldKey),
            Some(DbNodeType::Trigger) => object_icon(IconName::Trigger),
            Some(DbNodeType::Sequence) => object_icon(IconName::Sequence),
            Some(DbNodeType::Check) => object_icon(IconName::CheckConstraint),
            Some(DbNodeType::NamedQuery) => object_icon(IconName::Query),
            _ => Icon::from(IconName::Loader).with_size(IconSize::Small),
        }
    }

    fn handle_item_double_click(&mut self, node_id: &str, cx: &mut Context<Self>) {
        self.context_menu_node_id = None;

        // 如果节点有错误，双击重试连接
        if self.error_nodes.contains_key(node_id) {
            self.error_nodes.remove(node_id);
            self.lazy_load_children(node_id.to_string(), cx);
            return;
        }

        // 根据节点类型执行不同的操作
        if let Some(node) = self.db_nodes.get(node_id).cloned() {
            let database = node.get_database_name().unwrap_or_default();
            match node.node_type {
                DbNodeType::Table | DbNodeType::ForeignTable => {
                    // 查找所属数据库

                    info!(
                        "DbTreeView: opening table data tab: {}.{}",
                        database, node.name
                    );
                    cx.emit(DbTreeViewEvent::OpenTableData {
                        node_id: node.id.clone(),
                    });
                }
                DbNodeType::View | DbNodeType::MaterializedView => {
                    info!(
                        "DbTreeView: opening view data tab: {}.{}",
                        database, node.name
                    );
                    cx.emit(DbTreeViewEvent::OpenViewData {
                        node_id: node.id.clone(),
                    });
                }
                DbNodeType::Function => {
                    if supports_database_action_for(
                        node.database_type.clone(),
                        node.node_type,
                        DatabaseActionId::OpenFunction,
                        cx,
                    ) {
                        info!(
                            "DbTreeView: opening function editor: {}.{}",
                            database, node.name
                        );
                        cx.emit(DbTreeViewEvent::OpenFunction {
                            node_id: node.id.clone(),
                        });
                    }
                }
                DbNodeType::Procedure => {
                    if supports_database_action_for(
                        node.database_type.clone(),
                        node.node_type,
                        DatabaseActionId::OpenProcedure,
                        cx,
                    ) {
                        info!(
                            "DbTreeView: opening procedure editor: {}.{}",
                            database, node.name
                        );
                        cx.emit(DbTreeViewEvent::OpenProcedure {
                            node_id: node.id.clone(),
                        });
                    }
                }
                DbNodeType::NamedQuery => {
                    // 打开命名查询
                    info!("DbTreeView: opening named query: {}", node.name);
                    cx.emit(DbTreeViewEvent::OpenNamedQuery {
                        node_id: node.id.clone(),
                    });
                }
                DbNodeType::Connection
                | DbNodeType::Database
                | DbNodeType::Schema
                | DbNodeType::ColumnsFolder
                | DbNodeType::IndexesFolder
                | DbNodeType::FunctionsFolder
                | DbNodeType::ProceduresFolder
                | DbNodeType::TriggersFolder
                | DbNodeType::QueriesFolder
                | DbNodeType::QueryFolder
                | DbNodeType::TablesFolder
                | DbNodeType::ViewsFolder
                | DbNodeType::MaterializedViewsFolder => {
                    self.toggle_node_expansion(node_id, cx);
                }
                _ => {
                    // 其他类型的节点暂不处理双击
                }
            }
            cx.emit(DbTreeViewEvent::NodeSelected {
                node_id: node_id.to_string(),
            })
        }
        cx.notify();
    }

    fn handle_item_click(&mut self, node_id: &str, ix: usize, cx: &mut Context<Self>) {
        self.set_selected_node(node_id, ix);
        // 发出节点选择事件
        cx.emit(DbTreeViewEvent::NodeSelected {
            node_id: node_id.to_string(),
        });
        cx.notify();
    }

    fn set_selected_node(&mut self, node_id: &str, ix: usize) {
        apply_db_selection_state(
            &mut self.selected_node_id,
            &mut self.selected_ix,
            &mut self.context_menu_node_id,
            node_id,
            ix,
        );
    }

    fn set_context_menu_target(&mut self, node_id: &str, ix: usize) {
        apply_db_context_menu_target(
            &mut self.selected_node_id,
            &mut self.selected_ix,
            &mut self.context_menu_node_id,
            node_id,
            ix,
        );
    }

    fn build_context_menu_for_target(
        menu: PopupMenu,
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(node_id) = view.read(cx).context_menu_node_id.clone() else {
            return menu;
        };
        let Some(node) = view.read(cx).db_nodes.get(&node_id).cloned() else {
            return menu;
        };

        Self::build_context_menu(menu, &node, &node_id, view, window, cx)
    }

    /// 获取节点信息（公开方法）
    pub fn get_node(&self, node_id: &str) -> Option<&DbNode> {
        self.db_nodes.get(node_id)
    }

    /// 查找指定连接下的数据库节点 ID
    fn find_database_node(&self, connection_id: &str, database_name: &str) -> Option<String> {
        if let Some(conn_node) = self.db_nodes.get(connection_id) {
            for child in &conn_node.children {
                if child.node_type == DbNodeType::Database && child.name == database_name {
                    return Some(child.id.clone());
                }
            }
        }
        None
    }

    /// 关闭连接并清理相关状态
    pub fn close_connection(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        info!("Closing connection in DbTreeView: {}", connection_id);

        let global_state = cx.global::<GlobalDbState>().clone();
        if let Some(config) = global_state.get_config(connection_id) {
            let cache_ctx = db::CacheContext::from_config(&config);
            let conn_id = connection_id.to_string();
            if let Some(cache) = cx.try_global::<db::GlobalNodeCache>().cloned() {
                Tokio::spawn(cx, async move {
                    cache.clear_connection_cache(&cache_ctx).await;
                    cache.invalidate_connection_metadata(&conn_id).await;
                    Ok::<_, anyhow::Error>(())
                })
                .detach();
            }
        }

        if let Ok(conn_id) = connection_id.parse::<i64>() {
            cx.global_mut::<ActiveConnections>().remove(conn_id);
        }

        self.clear_expanded_descendants(connection_id);
        self.clear_node_descendants(connection_id);
        self.reset_node_children(connection_id);
        self.clear_node_all_state(connection_id);
        self.rebuild_tree(cx);
    }

    /// 关闭数据库并清理相关状态
    pub fn close_database(&mut self, database_node_id: &str, cx: &mut Context<Self>) {
        info!("Closing database in DbTreeView: {}", database_node_id);

        self.clear_expanded_descendants(database_node_id);
        self.clear_node_descendants(database_node_id);
        self.reset_node_children(database_node_id);
        self.clear_node_all_state(database_node_id);
        self.rebuild_tree(cx);
    }

    /// 添加数据库节点（用于新建数据库后直接更新树，避免刷新整个连接）
    pub fn add_database_node(
        &mut self,
        connection_id: &str,
        database_name: &str,
        cx: &mut Context<Self>,
    ) {
        info!(
            "Adding database node: {} to connection: {}",
            database_name, connection_id
        );

        // 获取连接节点信息
        let (database_type, connection_id_str) = match self.db_nodes.get(connection_id) {
            Some(conn_node) => (
                conn_node.database_type.clone(),
                conn_node.connection_id.clone(),
            ),
            None => {
                error!("Connection node not found: {}", connection_id);
                return;
            }
        };

        // 创建新的数据库节点
        let db_node_id = format!("{}:{}", connection_id, database_name);
        let db_node = DbNode::new(
            db_node_id.clone(),
            database_name.to_string(),
            DbNodeType::Database,
            connection_id_str,
            database_type,
        )
        .with_parent_context(connection_id.to_string());

        // 添加到 db_nodes
        self.db_nodes.insert(db_node_id.clone(), db_node.clone());

        // 添加到连接节点的子节点列表；同一数据库可能被建库流程和刷新流程各加一次，先按 id 去重
        if let Some(conn_node) = self.db_nodes.get_mut(connection_id) {
            conn_node.children.retain(|child| child.id != db_node_id);
            conn_node.children.push(db_node);
            conn_node.children.sort();
        }

        // 重建树以反映变化
        self.rebuild_tree(cx);
    }

    /// 移除数据库节点（用于删除数据库后直接更新树，避免刷新整个连接）
    pub fn remove_database_node(
        &mut self,
        connection_id: &str,
        database_name: &str,
        cx: &mut Context<Self>,
    ) {
        info!(
            "Removing database node: {} from connection: {}",
            database_name, connection_id
        );

        let db_node_id = format!("{}:{}", connection_id, database_name);

        self.clear_node_descendants(&db_node_id);
        self.db_nodes.remove(&db_node_id);
        self.clear_node_all_state(&db_node_id);

        if let Some(conn_node) = self.db_nodes.get_mut(connection_id) {
            conn_node.children.retain(|child| child.id != db_node_id);
        }

        self.rebuild_tree(cx);
    }

    /// 添加 Schema 节点（用于新建 Schema 后直接更新树）
    pub fn add_schema_node(
        &mut self,
        connection_id: &str,
        database_name: &str,
        schema_name: &str,
        cx: &mut Context<Self>,
    ) {
        info!(
            "Adding schema node: {} to database: {}",
            schema_name, database_name
        );

        let db_node_id = format!("{}:{}", connection_id, database_name);

        // 获取数据库节点信息
        let database_type = match self.db_nodes.get(&db_node_id) {
            Some(db_node) => db_node.database_type.clone(),
            None => {
                error!("Database node not found: {}", db_node_id);
                return;
            }
        };

        // 创建新的 Schema 节点
        let schema_node_id = format!("{}:{}:{}", connection_id, database_name, schema_name);
        let schema_node = DbNode::new(
            schema_node_id.clone(),
            schema_name.to_string(),
            DbNodeType::Schema,
            connection_id.to_string(),
            database_type,
        )
        .with_parent_context(db_node_id.clone());

        // 添加到 db_nodes
        self.db_nodes
            .insert(schema_node_id.clone(), schema_node.clone());

        // 添加到数据库节点的子节点列表
        if let Some(db_node) = self.db_nodes.get_mut(&db_node_id) {
            db_node.children.push(schema_node);
            db_node.children.sort();
        }

        // 重建树以反映变化
        self.rebuild_tree(cx);
    }

    /// 移除 Schema 节点（用于删除 Schema 后直接更新树）
    pub fn remove_schema_node(
        &mut self,
        connection_id: &str,
        database_name: &str,
        schema_name: &str,
        cx: &mut Context<Self>,
    ) {
        info!(
            "Removing schema node: {} from database: {}",
            schema_name, database_name
        );

        let db_node_id = format!("{}:{}", connection_id, database_name);
        let schema_node_id = format!("{}:{}:{}", connection_id, database_name, schema_name);

        self.clear_node_descendants(&schema_node_id);
        self.db_nodes.remove(&schema_node_id);
        self.clear_node_all_state(&schema_node_id);

        if let Some(db_node) = self.db_nodes.get_mut(&db_node_id) {
            db_node.children.retain(|child| child.id != schema_node_id);
        }

        self.rebuild_tree(cx);
    }

    /// 移除表节点（用于删除表后直接更新树）
    pub fn remove_table_node(&mut self, node_id: &str, cx: &mut Context<Self>) {
        info!("Removing table node: {}", node_id);
        self.remove_node_complete(node_id);
        self.rebuild_tree(cx);
    }

    /// 移除视图节点（用于删除视图后直接更新树）
    pub fn remove_view_node(&mut self, node_id: &str, cx: &mut Context<Self>) {
        info!("Removing view node: {}", node_id);
        self.remove_node_complete(node_id);
        self.rebuild_tree(cx);
    }

    /// 获取当前选中的数据库名称
    pub fn get_selected_database(&self) -> Option<String> {
        if let Some(id) = self.selected_node_id.clone() {
            // 从选中的节点ID中提取数据库名
            if let Some(node) = self.db_nodes.get(&id) {
                return node.get_database_name();
            }
        }
        None
    }

    /// 返回节点对应的 AI 数据库作用域:连接 ID、数据库名、schema 名。
    pub fn ai_scope_for_node(
        &self,
        node_id: &str,
    ) -> Option<(String, Option<String>, Option<String>)> {
        let node = self.db_nodes.get(node_id)?;
        Some((
            node.connection_id.clone(),
            node.get_database_name(),
            node.get_schema_name(),
        ))
    }
}

impl Render for DbTreeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries_len = self.flat_entries.len();

        v_flex()
            .id("db-tree-view")
            .size_full()
            .track_focus(&self.focus_handle)
            .key_context(DB_SEARCH_CONTEXT)
            .on_action(cx.listener(Self::on_action_focus_search))
            .on_action(cx.listener(Self::on_action_open_selected_table_query))
            .on_action(cx.listener(Self::on_action_refresh_database_panel))
            .bg(cx.theme().sidebar)
            .child({
                let view_for_collapse = cx.entity();
                let view_for_locate = cx.entity();
                let search_options = self.render_search_options(cx);
                h_flex()
                    .w_full()
                    .p_1()
                    .gap_1()
                    .border_t_1()
                    .border_color(cx.theme().sidebar_border)
                    .bg(cx.theme().sidebar)
                    .child(
                        div().flex_1().child(
                            Input::new(&self.search_input)
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .cleanable(true)
                                .small()
                                .w_full()
                                .suffix(search_options),
                        ),
                    )
                    .child(
                        IconButton::new("locate-active-tab", IconName::LocateActiveTab)
                            .glyph_size(OneIconSize::Small)
                            .tooltip(t!("DbTreeView.locate_active_tab"))
                            .on_click(move |_, _, cx| {
                                view_for_locate.update(cx, |_this, cx| {
                                    cx.emit(DbTreeViewEvent::LocateActiveTab);
                                });
                            }),
                    )
                    .child(
                        IconButton::new("collapse-all", IconName::ChevronsUpDown)
                            .glyph_size(OneIconSize::Small)
                            .tooltip(t!("Common.collapse_all"))
                            .on_click(move |_, _, cx| {
                                view_for_collapse.update(cx, |this, cx| {
                                    this.collapse_all(cx);
                                });
                            }),
                    )
            })
            .child(
                // 树形视图
                v_flex()
                    .flex_1()
                    .w_full()
                    .bg(cx.theme().sidebar)
                    .child(
                        div()
                            .id("tree-scroll")
                            .flex_1()
                            .overflow_scroll()
                            .p_2()
                            .map(|this| {
                                if entries_len == 0 && self.is_searching() {
                                    this.child(
                                        ContentState::empty(t!("Common.not_found").to_string())
                                            .icon(IconName::Search)
                                            .compact(),
                                    )
                                } else if entries_len == 0 {
                                    this.child(
                                        ContentState::empty(t!("DbTreeView.empty").to_string())
                                            .icon(object_icon(IconName::Database))
                                            .compact(),
                                    )
                                } else {
                                    this.child(self.render_tree_list(window, cx))
                                }
                            }),
                    )
                    .child(Scrollbar::vertical(&self.scroll_handle)),
            )
    }
}

impl DbTreeView {
    fn render_tree_list(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries_len = self.flat_entries.len();
        let selected_ix = self.selected_ix;
        let view = cx.entity();

        div()
            .size_full()
            .context_menu({
                let view = view.clone();
                move |menu, window, cx| Self::build_context_menu_for_target(menu, &view, window, cx)
            })
            .child(
                uniform_list(
                    "db-tree-entries",
                    entries_len,
                    cx.processor(
                        move |this: &mut Self, visible_range: Range<usize>, window, cx| {
                            let view = cx.entity();
                            let mut items = Vec::with_capacity(visible_range.len());
                            for ix in visible_range {
                                if let Some(entry) = this.flat_entries.get(ix).cloned() {
                                    let is_selected = selected_ix == Some(ix);
                                    let item = this.render_tree_item(
                                        ix,
                                        entry,
                                        is_selected,
                                        view.clone(),
                                        window,
                                        cx,
                                    );
                                    items.push(item);
                                }
                            }
                            items
                        },
                    ),
                )
                .flex_1()
                .size_full()
                .track_scroll(&self.scroll_handle)
                .with_sizing_behavior(ListSizingBehavior::Auto),
            )
    }

    fn render_tree_item(
        &mut self,
        ix: usize,
        entry: FlatDbEntry,
        is_selected: bool,
        view: Entity<Self>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node_id = entry.node_id.clone();
        let depth = entry.depth;

        // 获取节点信息
        let node = self.db_nodes.get(&node_id).cloned();
        let is_expanded = self.is_node_expanded(&node_id);
        let is_loading = self.loading_nodes.contains(&node_id);
        let error_msg = (!is_loading)
            .then(|| self.error_nodes.get(&node_id).cloned())
            .flatten();
        let has_children = self.node_has_children(&node_id);
        let search_query = self.highlight_query();

        // 获取图标
        let icon = self.get_icon_for_node(&node_id, is_expanded, cx);

        // 获取节点名称和备注
        let (label_text, label_comment) = node
            .as_ref()
            .map(|n| {
                let name = if matches!(
                    n.node_type,
                    DbNodeType::TablesFolder
                        | DbNodeType::ViewsFolder
                        | DbNodeType::MaterializedViewsFolder
                        | DbNodeType::FunctionsFolder
                        | DbNodeType::ProceduresFolder
                        | DbNodeType::SequencesFolder
                        | DbNodeType::QueriesFolder
                        | DbNodeType::ColumnsFolder
                        | DbNodeType::IndexesFolder
                        | DbNodeType::ForeignKeysFolder
                        | DbNodeType::TriggersFolder
                        | DbNodeType::ChecksFolder
                ) {
                    t!(&n.name).to_string()
                } else {
                    n.name.clone()
                };
                let comment = if n.is_table_like() {
                    n.metadata.get("comment").cloned()
                } else {
                    None
                };
                (name, comment)
            })
            .unwrap_or_default();
        let label_for_tooltip = if let Some(ref error) = error_msg {
            error.clone()
        } else {
            label_text.clone()
        };

        // 获取节点类型相关信息
        let node_type = node.as_ref().map(|n| n.node_type);
        let database_type = node.as_ref().map(|n| n.database_type.clone());
        // 判断是否是分组类型（Folder 类型）
        let is_folder_type = matches!(
            node_type,
            Some(DbNodeType::TablesFolder)
                | Some(DbNodeType::ViewsFolder)
                | Some(DbNodeType::MaterializedViewsFolder)
                | Some(DbNodeType::FunctionsFolder)
                | Some(DbNodeType::ProceduresFolder)
                | Some(DbNodeType::TriggersFolder)
                | Some(DbNodeType::QueriesFolder)
                | Some(DbNodeType::QueryFolder)
                | Some(DbNodeType::ColumnsFolder)
                | Some(DbNodeType::IndexesFolder)
        );

        // 数据库筛选计数
        let db_count = if node_type == Some(DbNodeType::Connection)
            && !matches!(
                database_type,
                Some(DatabaseType::SQLite | DatabaseType::DuckDB)
            ) {
            Some(self.get_selected_database_count(&node_id))
        } else {
            None
        };

        // 获取数据库筛选列表状态
        let db_filter_list = self.db_filter_list_states.get(&node_id).cloned();
        // 数据库筛选 Popover 是否打开（在闭包外取值，避免闭包捕获 self）
        let db_filter_popover_open = self
            .db_filter_popover_open
            .get(&node_id)
            .copied()
            .unwrap_or(false);

        // 样式
        let selection_bg = cx.theme().sidebar_accent;
        let selection_bar_color = cx.theme().blue;
        let selection_text_color = cx.theme().sidebar_accent_foreground;
        // 行悬停用前景色叠一层黑/白：面板是外壳灰时 list_hover 几乎看不出来。
        let hover_bg = cx.theme().foreground.opacity(0.06);
        let folder_text_color = cx.theme().muted_foreground;
        let foreground_color = cx.theme().sidebar_foreground;
        let tree = one_ui::theme_geometry().tree;
        let indent = tree.base_padding + tree.indent * depth;

        // 箭头
        let view_for_arrow = view.clone();
        let node_id_for_arrow = node_id.clone();
        let arrow = if has_children {
            let arrow_icon = if is_expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            div()
                .id(SharedString::from(format!("arrow-{}", ix)))
                .w(tree.disclosure_size)
                .h(tree.disclosure_size)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(arrow_icon)
                        .with_size(IconSize::Small)
                        .text_color(cx.theme().muted_foreground),
                )
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                    view_for_arrow.update(cx, |this, cx| {
                        this.toggle_node_expansion(&node_id_for_arrow, cx);
                    });
                })
                .into_any_element()
        } else {
            div().w(tree.disclosure_size).into_any_element()
        };

        // 克隆用于事件处理
        let view_for_click = view.clone();
        let view_for_double_click = view.clone();
        let view_for_context = view.clone();
        let node_id_for_click = node_id.clone();
        let node_id_for_double_click = node_id.clone();
        let node_id_for_context = node_id.clone();
        let view_for_filter = view.clone();
        let node_id_for_filter = node_id.clone();

        // 构建行
        div()
            .id(SharedString::from(format!("tree-item-{}", ix)))
            .w_full()
            .h(tree.row_height)
            .relative()
            .flex()
            .items_center()
            .text_sm()
            .text_color(foreground_color)
            .pl(indent)
            // 选中时显示左侧蓝条和背景
            .when(is_selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(3.))
                        .bg(selection_bar_color),
                )
                .bg(selection_bg)
                .text_color(selection_text_color)
            })
            // hover 背景
            .when(!is_selected, |this| this.hover(|style| style.bg(hover_bg)))
            .pr_2()
            // 点击事件（处理单击和双击）
            .on_click({
                let node_id = node_id_for_click.clone();
                let node_id_for_dbl = node_id_for_double_click.clone();
                move |event, _window, cx| {
                    if event.click_count() == 2 {
                        view_for_double_click.update(cx, |this, cx| {
                            this.handle_item_double_click(&node_id_for_dbl, cx);
                        });
                    } else {
                        view_for_click.update(cx, |this, cx| {
                            this.handle_item_click(&node_id, ix, cx);
                        });
                    }
                }
            })
            .on_mouse_down(MouseButton::Right, move |_event, _window, cx| {
                view_for_context.update(cx, |this, cx| {
                    this.set_context_menu_target(&node_id_for_context, ix);
                    cx.notify();
                });
            })
            // 内容
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .child(arrow)
                    .child(icon)
                    .child(
                        div()
                            .id(SharedString::from(format!("label-{}", ix)))
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .gap_0()
                                    .items_center()
                                    .overflow_hidden()
                                    .when(is_folder_type && !is_selected, |this| {
                                        this.text_color(folder_text_color)
                                    })
                                    .child(
                                        div()
                                            .max_w(px(180.))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(
                                                Label::new(label_text)
                                                    .highlights(search_query.clone())
                                                    .into_any_element(),
                                            ),
                                    )
                                    .when_some(label_comment, |this, comment| {
                                        this.child(
                                            div()
                                                .ml_1()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .child(
                                                    Label::new(comment)
                                                        .highlights(search_query)
                                                        .text_color(cx.theme().muted_foreground)
                                                        .into_any_element(),
                                                ),
                                        )
                                    }),
                            )
                            .tooltip(move |window, cx| {
                                Tooltip::new(label_for_tooltip.clone()).build(window, cx)
                            }),
                    )
                    .when_some(db_count, |this, (selected, total)| {
                        if total > 0 {
                            let view_open = view_for_filter.clone();
                            let node_id_open = node_id_for_filter.clone();

                            this.child(
                                // 使用 node_id 作为稳定 ID，避免树重建/虚拟化导致行号 ix 变化时
                                // PopoverState 被销毁（ElementId 变了状态即丢，Popover 会自动关闭）
                                Popover::new(SharedString::from(format!("db-filter-{}", node_id)))
                                    // 受控模式：即使 PopoverState 因虚拟化被销毁，重建后仍按记录状态重新打开
                                    .open(db_filter_popover_open)
                                    .on_open_change(move |open, window, cx| {
                                        let new_open = *open;
                                        view_open.update(cx, |this, cx| {
                                            // 记录 Popover 开关状态（关闭时也会记录，保证受控模式同步）
                                            this.db_filter_popover_open
                                                .insert(node_id_open.clone(), new_open);
                                            if new_open {
                                                let databases_data = this
                                                    .get_databases_for_connection(&node_id_open);

                                                if let Some(list_state) =
                                                    this.db_filter_list_states.get(&node_id_open)
                                                {
                                                    list_state.update(cx, |state, _| {
                                                        let delegate = state.delegate_mut();
                                                        delegate.databases = databases_data.clone();
                                                        delegate.filtered_databases =
                                                            databases_data;
                                                    });
                                                } else {
                                                    let list_state = cx.new(|cx| {
                                                        ListState::new(
                                                            DatabaseListDelegate::new(
                                                                view_open.clone(),
                                                                node_id_open.clone(),
                                                                databases_data.clone(),
                                                            ),
                                                            window,
                                                            cx,
                                                        )
                                                        .searchable(true)
                                                    });
                                                    this.db_filter_list_states
                                                        .insert(node_id_open.clone(), list_state);
                                                }
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .when_some(db_filter_list.as_ref(), |popover, list| {
                                        popover.track_focus(&list.focus_handle(cx))
                                    })
                                    .trigger(
                                        Button::new(SharedString::from(format!(
                                            "db-filter-trigger-{}",
                                            node_id
                                        )))
                                        .ghost()
                                        .small()
                                        .label(format!("{} of {}", selected, total)),
                                    )
                                    .when_some(db_filter_list, |popover, list| {
                                        let view_content = view_for_filter.clone();
                                        let node_id_content = node_id_for_filter.clone();
                                        popover.content(move |_state, _window, cx| {
                                            Self::render_database_filter_popover(
                                                &view_content,
                                                &node_id_content,
                                                &list,
                                                cx,
                                            )
                                        })
                                    }),
                            )
                        } else {
                            this
                        }
                    })
                    .when(is_loading, |this| {
                        this.child(
                            Spinner::new()
                                .with_size(IconSize::Small)
                                .color(cx.theme().muted_foreground),
                        )
                    })
                    .when_some(error_msg.clone(), |this, error_text| {
                        let error_for_copy = error_text.clone();
                        this.child(
                            Popover::new(SharedString::from(format!("error-popover-{}", ix)))
                                .trigger(
                                    IconButton::new(
                                        SharedString::from(format!("error-btn-{}", ix)),
                                        IconName::TriangleAlert,
                                    )
                                    .hit_size(ComponentSize::XSmall)
                                    .glyph_size(OneIconSize::Small)
                                    .tooltip(t!("Common.error_info").to_string())
                                    .text_color(cx.theme().warning),
                                )
                                .content(move |_state, _window, cx| {
                                    let error_for_copy = error_for_copy.clone();
                                    v_flex()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(
                                                            Icon::new(IconName::TriangleAlert)
                                                                .with_size(IconSize::Small)
                                                                .text_color(cx.theme().warning),
                                                        )
                                                        .child(t!("Common.error_info").to_string()),
                                                )
                                                .child(
                                                    Clipboard::new(SharedString::from(format!(
                                                        "copy-error-{}",
                                                        ix
                                                    )))
                                                    .value(error_for_copy),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(error_text.clone()),
                                        )
                                })
                                .max_w(px(400.)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn build_context_menu(
        mut menu: PopupMenu,
        node: &DbNode,
        node_id: &str,
        view: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        // 判断节点是否处于可操作状态：
        // - 连接必须激活
        // - 非 Connection 节点还需要 children_loaded（即节点已展开加载过）
        let conn_active = node
            .connection_id
            .parse::<i64>()
            .ok()
            .map(|conn_id| cx.global::<ActiveConnections>().is_active(conn_id))
            .unwrap_or(false);
        let is_active =
            conn_active && (node.node_type != DbNodeType::Database || node.children_loaded);

        let menu_items =
            build_context_menu_for(node.database_type.clone(), node_id, node.node_type, cx);
        if !menu_items.is_empty() {
            // 渲染 plugin 提供的菜单，传入连接激活状态
            menu = Self::render_context_menu_items(menu, menu_items, is_active, view, window, cx);
        }

        let extension_items = cx
            .try_global::<DbTreeExtensionMenuRegistry>()
            .map(|registry| extension_menu_items_for_node(node, registry))
            .unwrap_or_default();
        if !extension_items.is_empty() {
            let tab_container = view.read(cx).extension_tab_container.clone();
            menu = menu.separator();
            menu = Self::render_extension_menu_items(
                menu,
                extension_items,
                is_active,
                node,
                tab_container,
            );
        }

        if node.node_type == DbNodeType::Table {
            menu = menu.separator();
            menu = append_table_copy_items(menu, node);
        }

        // 添加通用的刷新菜单项
        let view_ref = view.clone();
        let node_id_for_refresh = node_id.to_string();
        menu.item(
            PopupMenuItem::new(t!("Common.refresh")).on_click(window.listener_for(
                &view_ref,
                move |this, _, _, cx| {
                    this.refresh_tree(node_id_for_refresh.clone(), cx);
                },
            )),
        )
    }
}

impl EventEmitter<DbTreeViewEvent> for DbTreeView {}

impl Focusable for DbTreeView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db_tree_search::TreeSearchToggle;
    use db::ipc::{IpcDriverManifest, IpcDriverRegistry};
    use gpui::{TestAppContext, VisualTestContext};
    use one_core::storage::{ConnectionType, DbConnectionConfig};

    fn build_node(node_type: DbNodeType, name: &str, metadata: &[(&str, &str)]) -> DbNode {
        let metadata = metadata
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();

        DbNode::new(
            format!("node-{name}"),
            name,
            node_type,
            "conn-1".to_string(),
            DatabaseType::MySQL,
        )
        .with_metadata(metadata)
    }

    fn build_connection(id: i64, selected_databases: Option<Vec<&str>>) -> StoredConnection {
        StoredConnection {
            ai_access_level: Default::default(),
            id: Some(id),
            credential_revision: None,
            name: "conn".to_string(),
            connection_type: ConnectionType::Database,
            params: "{}".to_string(),
            workspace_id: None,
            selected_databases: selected_databases.map(|dbs| {
                serde_json::to_string(
                    &dbs.into_iter()
                        .map(|db| db.to_string())
                        .collect::<Vec<String>>(),
                )
                .expect("测试数据库列表序列化不应失败")
            }),
            remark: None,
            sync_enabled: true,
            cloud_id: None,
            last_synced_at: None,
            last_used_at: None,
            sort_order: None,
            created_at: None,
            updated_at: None,
            team_id: None,
            owner_id: None,
            preferred_open_mode: None,
        }
    }

    fn external_config(driver_id: &str) -> DbConnectionConfig {
        DbConnectionConfig {
            id: "1".to_string(),
            database_type: DatabaseType::external(driver_id),
            name: "saved".to_string(),
            host: "localhost".to_string(),
            port: 0,
            username: String::new(),
            password: String::new(),
            credential_reference: None,
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: HashMap::new(),
        }
    }

    fn driver_manifest() -> IpcDriverManifest {
        let mut manifest: IpcDriverManifest = serde_json::from_str(
            r#"{
                "id": "demo",
                "name": "DemoDB",
                "entry": { "command": "driver" },
                "transport": { "name": "demo.sock" },
                "ui": { "icon": "DuckDB" }
            }"#,
        )
        .unwrap();
        manifest.manifest_dir = std::path::PathBuf::from("/drivers/demo");
        manifest
    }

    #[test]
    fn external_connection_metadata_uses_driver_display() {
        let registry = IpcDriverRegistry::from_drivers(vec![driver_manifest()]);
        let metadata = external_driver_metadata_from_registry(&external_config("demo"), &registry);

        assert_eq!(
            Some(&"demo".to_string()),
            metadata.get(EXTERNAL_DRIVER_ID_METADATA)
        );
        assert_eq!(
            Some(&"DemoDB".to_string()),
            metadata.get(EXTERNAL_DRIVER_NAME_METADATA)
        );
        assert_eq!(
            Some(&"icons/duckdb.svg".to_string()),
            metadata.get(EXTERNAL_DRIVER_ICON_METADATA)
        );
    }

    #[test]
    fn builtin_connection_metadata_does_not_load_external_display() {
        let mut config = external_config("demo");
        config.database_type = DatabaseType::MySQL;

        let metadata = external_driver_metadata_with_registry_loader(&config, || {
            panic!("builtin database metadata should not load external driver registry")
        });

        assert!(metadata.is_empty());
    }

    #[test]
    fn apply_connection_node_config_refreshes_external_driver_metadata() {
        let mut node = build_node(
            DbNodeType::Connection,
            "old",
            &[(EXTERNAL_DRIVER_ICON_METADATA, "driver-icons/old/icon")],
        );
        let config = external_config("demo");
        let metadata = HashMap::from([
            (EXTERNAL_DRIVER_ID_METADATA.to_string(), "demo".to_string()),
            (
                EXTERNAL_DRIVER_ICON_METADATA.to_string(),
                "driver-icons/demo/icon".to_string(),
            ),
        ]);

        apply_connection_node_config(&mut node, &config, metadata);

        assert_eq!("saved", node.name);
        assert_eq!(DatabaseType::external("demo"), node.database_type);
        assert_eq!(
            Some(&"driver-icons/demo/icon".to_string()),
            node.metadata.get(EXTERNAL_DRIVER_ICON_METADATA)
        );
    }

    #[test]
    fn apply_connection_node_config_clears_stale_external_driver_metadata() {
        let mut node = build_node(
            DbNodeType::Connection,
            "old",
            &[
                (EXTERNAL_DRIVER_ID_METADATA, "demo"),
                (EXTERNAL_DRIVER_NAME_METADATA, "DemoDB"),
                (EXTERNAL_DRIVER_ICON_METADATA, "driver-icons/demo/icon"),
                ("custom", "kept"),
            ],
        );
        let mut config = external_config("demo");
        config.database_type = DatabaseType::MySQL;

        apply_connection_node_config(&mut node, &config, HashMap::new());

        assert_eq!(DatabaseType::MySQL, node.database_type);
        assert!(!node.metadata.contains_key(EXTERNAL_DRIVER_ID_METADATA));
        assert!(!node.metadata.contains_key(EXTERNAL_DRIVER_NAME_METADATA));
        assert!(!node.metadata.contains_key(EXTERNAL_DRIVER_ICON_METADATA));
        assert_eq!(Some(&"kept".to_string()), node.metadata.get("custom"));
    }

    #[test]
    fn refresh_connection_node_uses_connection_scope() {
        let node = build_node(DbNodeType::Connection, "conn", &[]);
        assert_eq!(
            resolve_refresh_metadata_scope(&node),
            RefreshMetadataScope::Connection
        );
    }

    #[test]
    fn refresh_nodes_with_database_context_use_database_scope() {
        let cases = [
            build_node(DbNodeType::Database, "analytics", &[]),
            build_node(DbNodeType::Schema, "public", &[("database", "analytics")]),
            build_node(
                DbNodeType::Table,
                "users",
                &[("database", "analytics"), ("schema", "public")],
            ),
            build_node(
                DbNodeType::ViewsFolder,
                "views",
                &[("database", "analytics"), ("schema", "public")],
            ),
            build_node(
                DbNodeType::Function,
                "fn_count",
                &[("database", "analytics")],
            ),
        ];

        for node in cases {
            assert_eq!(
                resolve_refresh_metadata_scope(&node),
                RefreshMetadataScope::Database("analytics".to_string())
            );
        }
    }

    #[test]
    fn refresh_nodes_without_database_context_skip_metadata_invalidation() {
        let node = build_node(DbNodeType::QueriesFolder, "queries", &[]);
        assert_eq!(
            resolve_refresh_metadata_scope(&node),
            RefreshMetadataScope::None
        );
    }

    #[test]
    fn sync_selected_databases_from_connection_preserves_saved_filter() {
        let connection = build_connection(7, Some(vec!["analytics", "warehouse"]));
        let mut selected_databases = HashMap::new();

        sync_selected_databases_for_connection(&mut selected_databases, &connection);

        assert_eq!(
            selected_databases.get("7"),
            Some(&Some(HashSet::from([
                "analytics".to_string(),
                "warehouse".to_string()
            ])))
        );
    }

    #[test]
    fn sync_selected_databases_from_connection_restores_all_selected_state() {
        let connection = build_connection(9, None);
        let mut selected_databases =
            HashMap::from([("9".to_string(), Some(HashSet::from(["legacy".to_string()])))]);

        sync_selected_databases_for_connection(&mut selected_databases, &connection);

        assert_eq!(selected_databases.get("9"), Some(&None));
    }

    #[test]
    fn set_context_menu_target_selects_row_and_tracks_menu_node() {
        let mut selected_node_id = None;
        let mut selected_ix = None;
        let mut context_menu_node_id = None;

        apply_db_context_menu_target(
            &mut selected_node_id,
            &mut selected_ix,
            &mut context_menu_node_id,
            "node-1",
            3,
        );

        assert_eq!(selected_node_id.as_deref(), Some("node-1"));
        assert_eq!(selected_ix, Some(3));
        assert_eq!(context_menu_node_id.as_deref(), Some("node-1"));

        apply_db_selection_state(
            &mut selected_node_id,
            &mut selected_ix,
            &mut context_menu_node_id,
            "node-2",
            4,
        );

        assert_eq!(selected_node_id.as_deref(), Some("node-2"));
        assert_eq!(selected_ix, Some(4));
        assert_eq!(context_menu_node_id, None);
    }

    #[test]
    fn extension_menu_items_for_node_filters_and_builds_action_context() {
        let node = build_node(
            DbNodeType::Table,
            "users",
            &[("database", "analytics"), ("schema", "public")],
        );
        let mut registry = DbTreeExtensionMenuRegistry::default();
        registry.add(
            "db.tree.table",
            DbTreeExtensionMenuItem {
                icon: None,
                extension_id: "com.example.tools".to_string(),
                command_id: "example.sync_table".to_string(),
                label: "同步表".to_string(),
                group: Some("extension@10".to_string()),
                when_clause: Some("node.type == 'table' && connection.kind == 'mysql'".to_string()),
                requires_active: true,
            },
        );
        registry.add(
            "db.tree.table",
            DbTreeExtensionMenuItem {
                icon: None,
                extension_id: "com.example.tools".to_string(),
                command_id: "example.hidden".to_string(),
                label: "Hidden".to_string(),
                group: Some("extension@20".to_string()),
                when_clause: Some("connection.kind == 'duckdb'".to_string()),
                requires_active: true,
            },
        );

        let items = extension_menu_items_for_node(&node, &registry);

        assert_eq!(1, items.len());
        assert_eq!("example.sync_table", items[0].command_id);

        let context = extension_action_context_for_item(&node, &items[0]);
        assert_eq!("com.example.tools", context.extension_id);
        assert_eq!("example.sync_table", context.command_id);
        assert_eq!("node-users", context.node_id);
        assert_eq!("users", context.node_name);
        assert_eq!(DbNodeType::Table, context.node_type);
        assert_eq!(DatabaseType::MySQL, context.database_type);
        assert_eq!("conn-1", context.connection_id);
    }

    #[test]
    fn search_branch_expands_when_children_match() {
        let state = SearchExpansionState::default();

        assert!(state.should_expand_branch("db-app", true));
        assert!(!state.should_expand_branch("db-app", false));
    }

    #[test]
    fn search_branch_stays_collapsed_after_manual_collapse() {
        let mut state = SearchExpansionState::default();
        state.mark_expanded("db-app");
        assert!(state.is_expanded("db-app"));

        state.record_toggle("db-app", true);

        assert!(!state.should_expand_branch("db-app", true));
        assert!(!state.is_opened("db-app"));
    }

    #[test]
    fn expanding_a_branch_again_clears_the_manual_collapse() {
        let mut state = SearchExpansionState::default();
        state.record_toggle("db-app", true);

        state.record_toggle("db-app", false);

        // 主动展开的分支即使没有命中的子项也要显示子项。
        assert!(state.is_opened("db-app"));
        assert!(state.should_expand_branch("db-app", false));
    }

    #[test]
    fn new_search_query_forgets_manual_expansion_wishes() {
        let mut state = SearchExpansionState::default();
        state.record_toggle("db-app", true);
        state.record_toggle("orders", false);

        state.reset_for_new_query();

        assert!(state.should_expand_branch("db-app", true));
        assert!(!state.is_opened("orders"));
        assert!(!state.should_expand_branch("orders", false));
    }

    #[test]
    fn collapse_all_folds_the_branches_expanded_by_search() {
        let mut state = SearchExpansionState::default();
        state.mark_expanded("db-app");
        state.mark_expanded("tables-folder");

        state.collapse_all_expanded();

        assert!(!state.should_expand_branch("db-app", true));
        assert!(!state.should_expand_branch("tables-folder", true));
    }

    #[test]
    fn rebuilt_list_forgets_branches_expanded_by_the_previous_search() {
        let mut state = SearchExpansionState::default();
        state.mark_expanded("db-app");

        state.clear_expanded_branches();

        assert!(!state.is_expanded("db-app"));
    }

    /// 构造一个「连接 → 数据库 → 表目录 → 表 → 列目录」的搜索测试树。
    /// 除连接外都带上父上下文，保证只有连接是根节点；
    fn search_fixture_map() -> HashMap<String, DbNode> {
        search_fixture_nodes()
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect()
    }

    fn sorted_ids<'a>(ids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut ids: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
        ids.sort();
        ids
    }

    /// 宿主刷新树时按连接根枚举：只认 Connection 节点，可按连接 id 过滤。
    #[gpui::test]
    fn connection_root_ids_list_only_connection_roots(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(GlobalDbState::default()));
        let (view, _visual) = search_fixture_view(cx);

        view.update(cx, |view, _cx| {
            assert_eq!(
                vec!["conn-1".to_string()],
                view.connection_root_ids(Some("conn-1"))
            );
            assert!(view.connection_root_ids(Some("conn-2")).is_empty());
            // 不过滤时也只返回连接节点，库/表目录都不在其中。
            assert_eq!(vec!["conn-1".to_string()], view.connection_root_ids(None));
        });
    }

    /// 刷新一个被过滤的表目录时，命中的表不能先消失一下（issue #362）。
    #[gpui::test]
    fn refreshing_a_filtered_node_keeps_the_matching_table_visible(cx: &mut TestAppContext) {
        // 刷新收尾时会去取全局状态；这里给一个默认值，免得真的去连数据库。
        cx.update(|cx| cx.set_global(GlobalDbState::default()));
        let (view, visual) = search_fixture_view(cx);

        // 过滤命中 users：连接 → 库 → 表目录 → users 都在列表里。
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );

        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.refresh_tree("tables-folder".to_string(), cx)
            });
        });

        // 刷新发起之后、新数据回来之前，命中的表必须还在树上：
        // 提前清空子树会让它（以及它下面的列目录）先"消失"一下。
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );
        assert!(visual.read(|cx| view.read(cx).db_nodes.contains_key("node-users")));
        assert!(visual.read(|cx| view.read(cx).db_nodes.contains_key("columns-folder")));
    }

    /// 新数据到达时才回收旧子树：不能留下从根节点走不到的孤儿节点。
    #[test]
    fn installing_new_children_recycles_the_replaced_subtree() {
        let mut nodes = search_fixture_map();
        let orders = nodes.get("node-orders").expect("orders 节点").clone();

        install_loaded_children(&mut nodes, "tables-folder", &[orders]);

        // 被替换掉的表及其后代都被回收。
        assert!(!nodes.contains_key("node-users"));
        assert!(!nodes.contains_key("columns-folder"));
        // 新数据挂上了，节点标记为已加载。
        assert!(nodes.contains_key("node-orders"));
        assert!(nodes["tables-folder"].children_loaded);
        assert_eq!(
            vec!["node-orders".to_string()],
            nodes["tables-folder"]
                .children
                .iter()
                .map(|child| child.id.clone())
                .collect::<Vec<_>>()
        );
        // 替换只发生在这一棵子树内，连接与库不受影响。
        assert!(nodes.contains_key("conn-1"));
        assert!(nodes.contains_key("db-app"));
    }

    /// 刷新换掉子树后，新子树里「未加载」的节点必须被报告出来。
    ///
    /// 表展开现在只带列目录，索引 / 外键目录是懒加载的空节点；刷新后必须能认出
    /// 它们「还没加载」，否则会被当成已加载跳过，永久显示空白。
    #[test]
    fn install_loaded_children_reports_deferred_nodes_as_unloaded() {
        let mut nodes = HashMap::new();
        nodes.insert(
            "node-orders".to_string(),
            build_node(DbNodeType::Table, "orders", &[]),
        );

        let columns_folder =
            build_node(DbNodeType::ColumnsFolder, "columns_folder", &[]).with_children_loaded(true);
        let indexes_folder = build_node(DbNodeType::IndexesFolder, "indexes_folder", &[]);

        let unloaded =
            install_loaded_children(&mut nodes, "node-orders", &[columns_folder, indexes_folder]);

        assert_eq!(
            vec!["node-indexes_folder".to_string()],
            unloaded,
            "已加载的列目录不该被报告，未加载的索引目录必须被报告"
        );
    }

    /// 报告出来的未加载节点要真的把「已加载」记忆清掉，已加载的则不受影响。
    #[gpui::test]
    fn forgetting_unloaded_nodes_only_drops_their_loaded_memory(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(GlobalDbState::default()));
        let (view, visual) = search_fixture_view(cx);

        visual.update(|_window, cx| {
            view.update(cx, |view, _cx| {
                view.loaded_children.insert("kept".to_string());
                view.loaded_children.insert("stale".to_string());

                view.forget_unloaded_nodes(&["stale".to_string()]);

                assert!(
                    view.loaded_children.contains("kept"),
                    "已加载的节点不该被顺手清掉，否则每次刷新都会白跑一遍请求"
                );
                assert!(
                    !view.loaded_children.contains("stale"),
                    "新子树里未加载的节点必须重新变得可查"
                );
            });
        });
    }

    /// 递归回收必须一路挖到孙辈，同时保留节点自己。
    #[test]
    fn removing_descendants_reaches_grandchildren_and_keeps_the_node_itself() {
        let mut nodes = search_fixture_map();

        let removed = remove_descendants(&mut nodes, "tables-folder");

        assert_eq!(
            vec![
                "columns-folder".to_string(),
                "node-orders".to_string(),
                "node-users".to_string()
            ],
            sorted_ids(removed.iter().map(String::as_str))
        );
        assert!(nodes.contains_key("tables-folder"));
        assert!(!nodes.contains_key("node-users"));
        // 孙辈（列目录）也要跟着走。
        assert!(!nodes.contains_key("columns-folder"));
        assert!(!nodes.contains_key("node-orders"));
        // 子树之外的连接与库不受影响。
        assert!(nodes.contains_key("conn-1"));
        assert!(nodes.contains_key("db-app"));
    }

    /// 「列目录」的名字与任何搜索词都不匹配，用来验证主动展开的行为。
    fn search_fixture_nodes() -> Vec<DbNode> {
        let fixture_node = |id: &str, name: &str, node_type: DbNodeType| {
            DbNode::new(
                id,
                name,
                node_type,
                "conn-1".to_string(),
                DatabaseType::MySQL,
            )
        };

        let columns = fixture_node("columns-folder", "Columns", DbNodeType::ColumnsFolder)
            .with_parent_context("node-users");
        let mut users = fixture_node("node-users", "users", DbNodeType::Table)
            .with_parent_context("tables-folder");
        users.set_children(vec![columns.clone()]);
        let orders = fixture_node("node-orders", "orders", DbNodeType::Table)
            .with_parent_context("tables-folder");

        let mut tables = fixture_node("tables-folder", "Tables", DbNodeType::TablesFolder)
            .with_parent_context("db-app");
        tables.set_children(vec![users.clone(), orders.clone()]);

        let mut database =
            fixture_node("db-app", "app", DbNodeType::Database).with_parent_context("conn-1");
        database.set_children(vec![tables.clone()]);

        let mut connection = fixture_node("conn-1", "conn", DbNodeType::Connection);
        connection.set_children(vec![database.clone()]);

        vec![connection, database, tables, users, orders, columns]
    }

    fn search_fixture_view(
        cx: &mut TestAppContext,
    ) -> (Entity<DbTreeView>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let connections: Vec<StoredConnection> = Vec::new();
        let (view, visual) =
            cx.add_window_view(|window, cx| DbTreeView::new(&connections, window, cx));

        VisualTestContext::update(visual, |_window, cx| {
            view.update(cx, |view, cx| {
                view.db_nodes.clear();
                for node in search_fixture_nodes() {
                    view.db_nodes.insert(node.id.clone(), node);
                }
                // 让展开路径不会真的去查数据库。
                view.loaded_children.insert("tables-folder".to_string());
                view.loaded_children.insert("node-users".to_string());
                view.apply_search_query("users".to_string(), cx);
            });
        });

        (view, visual)
    }

    fn flat_entry_ids(view: &Entity<DbTreeView>, cx: &mut VisualTestContext) -> Vec<String> {
        cx.read(|cx| {
            view.read(cx)
                .flat_entries
                .iter()
                .map(|entry| entry.node_id.clone())
                .collect()
        })
    }

    #[gpui::test]
    fn collapsing_a_search_result_branch_hides_its_matching_children(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);

        // 搜索命中时，连接 → 数据库 → 表目录整条路径自动展开。
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );

        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.is_node_expanded("tables-folder"));
                view.toggle_node_expansion("tables-folder", cx);
            });
        });

        // 收起后命中的子表不再出现在扁平列表里。
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder"],
            flat_entry_ids(&view, visual)
        );
        assert!(!visual.read(|cx| view.read(cx).is_node_expanded("tables-folder")));

        // 再次展开可以恢复。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_node_expansion("tables-folder", cx)
            });
        });
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );
    }

    #[gpui::test]
    fn new_search_query_expands_a_previously_collapsed_branch(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);

        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_node_expansion("tables-folder", cx)
            });
        });
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder"],
            flat_entry_ids(&view, visual)
        );

        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.apply_search_query("orders".to_string(), cx)
            });
        });

        // 新搜索词不继承上一轮的手动收起：命中的 orders 直接可见。
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-orders"],
            flat_entry_ids(&view, visual)
        );
    }

    /// 搜索态下点开一个「命中但子项都不命中」的节点，必须能看到它的子项，
    /// 而不是箭头变成展开、下面却一个节点都没有。
    #[gpui::test]
    fn expanding_a_matched_node_in_a_search_reveals_its_children(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);

        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );
        assert!(!visual.read(|cx| view.read(cx).is_node_expanded("node-users")));

        visual.update(|_window, cx| {
            view.update(cx, |view, cx| view.toggle_node_expansion("node-users", cx));
        });

        assert_eq!(
            vec![
                "conn-1",
                "db-app",
                "tables-folder",
                "node-users",
                "columns-folder"
            ],
            flat_entry_ids(&view, visual)
        );
        assert!(visual.read(|cx| view.read(cx).is_node_expanded("node-users")));
    }

    /// 用户搜索前就展开到「表目录」，搜索期间展开命中的表，
    /// 取消搜索态后这条路径连同子项都还在。
    #[gpui::test]
    fn a_branch_opened_during_the_search_keeps_its_children_after_the_search(
        cx: &mut TestAppContext,
    ) {
        let (view, visual) = search_fixture_view(cx);

        // 回到非搜索态，模拟用户原本就展开着连接与数据库。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.apply_search_query(String::new(), cx);
                view.toggle_node_expansion("conn-1", cx);
                view.toggle_node_expansion("db-app", cx);
                view.apply_search_query("users".to_string(), cx);
            });
        });
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );

        // 搜索期间展开命中的表。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| view.toggle_node_expansion("node-users", cx));
        });
        assert_eq!(
            vec![
                "conn-1",
                "db-app",
                "tables-folder",
                "node-users",
                "columns-folder"
            ],
            flat_entry_ids(&view, visual)
        );

        // 取消搜索态：搜索期间用户展开过的表依旧展开着。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| view.apply_search_query(String::new(), cx));
        });
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder"],
            flat_entry_ids(&view, visual)
        );
        assert!(visual.read(|cx| view.read(cx).is_node_expanded("node-users")));

        // 再次张开表目录：那张表带着子项一起回来，不会再出现「张开却无节点」。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_node_expansion("tables-folder", cx)
            });
        });
        assert_eq!(
            vec![
                "conn-1",
                "db-app",
                "tables-folder",
                "node-users",
                "columns-folder",
                "node-orders"
            ],
            flat_entry_ids(&view, visual)
        );
    }

    /// 搜索态下箭头只反映真正渲染出来的子项：一个原本展开着、
    /// 但子项都不命中的节点不能显示成展开。
    #[gpui::test]
    fn a_search_never_shows_an_expanded_arrow_without_children(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        // 非搜索态下展开整条路径时，表目录里的两张表都会显示出来。
        let expanded_path = vec![
            "conn-1",
            "db-app",
            "tables-folder",
            "node-users",
            "columns-folder",
            "node-orders",
        ];

        // 非搜索态下把整条路径展开到「列目录」。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.apply_search_query(String::new(), cx);
                view.toggle_node_expansion("conn-1", cx);
                view.toggle_node_expansion("db-app", cx);
                view.toggle_node_expansion("tables-folder", cx);
                view.toggle_node_expansion("node-users", cx);
            });
        });
        assert_eq!(expanded_path, flat_entry_ids(&view, visual));

        // 开始搜索：命中的表还在，但它的子项不命中，箭头必须跟着收起。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.apply_search_query("users".to_string(), cx)
            });
        });
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );
        assert!(!visual.read(|cx| view.read(cx).is_node_expanded("node-users")));

        // 取消搜索态后，用户原本展开的路径原样恢复。
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| view.apply_search_query(String::new(), cx));
        });
        assert_eq!(expanded_path, flat_entry_ids(&view, visual));
    }

    /// 应用一组搜索开关（等价于点击搜索框右侧的开关）。
    fn apply_search_options(
        view: &Entity<DbTreeView>,
        visual: &mut VisualTestContext,
        options: TreeSearchOptions,
    ) {
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| view.set_search_options(options, cx));
        });
    }

    fn case_sensitive_options() -> TreeSearchOptions {
        TreeSearchOptions {
            match_case: true,
            ..TreeSearchOptions::default()
        }
    }

    fn whole_word_options() -> TreeSearchOptions {
        TreeSearchOptions {
            whole_word: true,
            ..TreeSearchOptions::default()
        }
    }

    fn regex_options() -> TreeSearchOptions {
        TreeSearchOptions {
            regex: true,
            ..TreeSearchOptions::default()
        }
    }

    fn apply_query(view: &Entity<DbTreeView>, visual: &mut VisualTestContext, query: &str) {
        let query = query.to_string();
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| view.apply_search_query(query.clone(), cx));
        });
    }

    #[gpui::test]
    fn the_match_case_switch_filters_out_differently_cased_names(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        apply_query(&view, visual, "USERS");
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );

        apply_search_options(&view, visual, case_sensitive_options());
        assert!(flat_entry_ids(&view, visual).is_empty());

        // 关掉开关后又恢复大小写不敏感的匹配。
        apply_search_options(&view, visual, TreeSearchOptions::default());
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );
    }

    #[gpui::test]
    fn the_whole_word_switch_stops_matching_longer_names(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        apply_query(&view, visual, "user");
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );

        apply_search_options(&view, visual, whole_word_options());
        assert!(flat_entry_ids(&view, visual).is_empty());
    }

    #[gpui::test]
    fn the_regex_switch_takes_over_from_the_plain_text_matching(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        apply_query(&view, visual, "users|orders");
        // 没打开正则时这就是一段普通文本，谁都匹配不上。
        assert!(flat_entry_ids(&view, visual).is_empty());

        // 连「全词」一起打开：正则优先，全词开关被忽略。
        let options = TreeSearchOptions {
            whole_word: true,
            ..regex_options()
        };
        apply_search_options(&view, visual, options);

        assert_eq!(
            vec![
                "conn-1",
                "db-app",
                "tables-folder",
                "node-users",
                "node-orders"
            ],
            flat_entry_ids(&view, visual)
        );
        assert!(visual.read(|cx| {
            view.read(cx)
                .search_options
                .is_disabled(TreeSearchToggle::WholeWord)
        }));
    }

    #[gpui::test]
    fn an_invalid_regex_shows_an_empty_tree_and_is_reported(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        apply_query(&view, visual, "users(");
        apply_search_options(&view, visual, regex_options());

        assert!(flat_entry_ids(&view, visual).is_empty());
        assert!(visual.read(|cx| view.read(cx).has_invalid_regex()));
    }

    #[gpui::test]
    fn the_highlight_follows_the_query_but_is_dropped_in_regex_mode(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        apply_query(&view, visual, "  users  ");
        assert_eq!(
            "users",
            visual
                .read(|cx| view.read(cx).highlight_query())
                .to_string()
        );

        // 正则模式下匹配位置反推不出字面量，索性不高亮。
        apply_search_options(&view, visual, regex_options());
        assert!(visual.read(|cx| view.read(cx).highlight_query()).is_empty());
    }

    #[gpui::test]
    fn switching_a_search_option_forgets_the_manual_collapse(cx: &mut TestAppContext) {
        let (view, visual) = search_fixture_view(cx);
        visual.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_node_expansion("tables-folder", cx)
            });
        });
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder"],
            flat_entry_ids(&view, visual)
        );

        // 换了匹配方式等于换了一次搜索：命中的分支重新展开。
        apply_search_options(&view, visual, whole_word_options());
        assert_eq!(
            vec!["conn-1", "db-app", "tables-folder", "node-users"],
            flat_entry_ids(&view, visual)
        );
    }

    #[test]
    fn 行悬停在外壳灰面板上仍可辨认() {
        let source = include_str!("db_tree_view.rs");
        assert!(
            source.contains("let hover_bg = cx.theme().foreground.opacity(0.06);"),
            "数据库树挂在外壳灰面板上，行悬停不能再用接近底色的 secondary"
        );
    }
}
