use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::column_filter_where::build_column_filter_where_clause;
use super::copy_format::{CopyFormat, CopyFormatContext, CopyFormatter, TableMetadata};
use super::data_grid::{DataGrid, LargeTextCellTarget, display_col_of_grid_column};
use db::{
    BinaryCell, ColumnInfo, FieldType, GlobalDbState, QueryResult, TableCellValue,
    binary_value::{BinaryInputError, format_binary_input, parse_binary_input},
    normalize_query_result_binary_semantics, project_schema_columns,
    query_result_normalization::QueryResultNormalizationError,
};
use db_value::{CellState, DbValue, ResultBatch};
use gpui::{
    App, AppContext, ClipboardItem, Context, Font, ImageFormat, InteractiveElement, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement, Styled, Subscription, WeakEntity,
    Window, div, prelude::FluentBuilder, px,
};
use gpui_component::calendar::Date;
use gpui_component::date_picker::{DatePickerEvent, DatePickerState};
use gpui_component::input::{InputEvent, InputState, MaskPattern, TextareaState};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Sizable as _, Size, WindowExt,
    button::{Button, ButtonVariants},
    h_flex,
    notification::Notification,
    v_flex,
};
use one_assets::IconName;
use one_core::settings::{AppSettings, installed_grid_monospace_font};
use one_core::storage::DatabaseType;
use one_ui::edit_table::{
    CellEditor, Column, ColumnSort, EditTableDelegate, EditTableEvent, EditTableState,
    TableSelection,
    filter_panel::{FilterValue, FilterValueKey},
    tsv::parse_tsv_rows,
};
use one_ui::{DateTimePickerEvent, DateTimePickerState, TimePickerEvent, TimePickerState};
use rust_i18n::t;
use uuid::Uuid;

/// Represents a single cell change with old and new values
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellChange {
    pub col_ix: usize,
    pub col_name: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
}

/// Represents the status of a row
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    /// Original data, unchanged
    Original,
    /// Newly added row
    New,
    /// Modified row
    Modified,
    /// Marked for deletion
    Deleted,
}

/// Represents a change to a row with detailed tracking
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowChange {
    /// A new row was added
    Added {
        /// Data for the new row
        data: Vec<Option<String>>,
    },
    /// An existing row was updated
    Updated {
        /// Original row data (for generating WHERE clause)
        original_data: Vec<Option<String>>,
        /// Changed cells only
        changes: Vec<CellChange>,
        /// Row ID from database (if available)
        rowid: Option<String>,
    },
    /// A row was marked for deletion
    Deleted {
        /// Original data (for generating WHERE clause)
        original_data: Vec<Option<String>>,
        /// Row ID from database (if available)
        rowid: Option<String>,
    },
}

/// 纵向「列：值」视图里一个单元格的显示内容。
///
/// 与网格单元格共用同一份显示口径：NULL 单独成态，二进制单元格给的是
/// 大小描述而不是原始字节。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerticalCellValue {
    /// SQL NULL
    Null,
    /// 二进制单元格：与网格单元格同一句大小描述
    Binary {
        /// 原始字节数
        byte_len: usize,
    },
    /// 普通文本
    Text(String),
}

impl VerticalCellValue {
    /// 纵向视图里这条值最终显示出来的文本。
    ///
    /// 渲染与横向宽度估算共用同一口径，避免两处漂移（二进制值显示的是大小
    /// 描述而不是原始字节，宽度也得按描述算）。
    pub fn display_text(&self) -> Cow<'_, str> {
        match self {
            VerticalCellValue::Null => Cow::Borrowed(VERTICAL_NULL_TEXT),
            VerticalCellValue::Binary { byte_len } => {
                Cow::Owned(t!("TableData.binary_value", size = byte_len).to_string())
            }
            VerticalCellValue::Text(text) => Cow::Borrowed(text.as_str()),
        }
    }
}

/// 纵向视图里 NULL 的占位文本（与网格单元格一致）。
pub const VERTICAL_NULL_TEXT: &str = "NULL";

/// 纵向「列：值」视图里的一行：一个可见字段的列名与值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerticalRowField {
    /// 列名
    pub name: SharedString,
    /// 显示内容
    pub value: VerticalCellValue,
}

pub struct EditorTableDelegate {
    pub columns: Vec<Column>,
    /// Column metadata with type information
    pub column_meta: Vec<ColumnInfo>,
    pub rows: Vec<Vec<Option<String>>>,
    /// Original data snapshot for change detection
    original_rows: Vec<Vec<Option<String>>>,
    /// Row IDs from database (parallel to rows)
    rowids: Vec<String>,
    /// Original row IDs (parallel to original_rows)
    original_rowids: Vec<String>,
    /// Track row status: key is current row index
    row_status: HashMap<usize, RowStatus>,
    /// Track modified cells (row_ix, col_ix) -> (old_value, new_value)
    cell_changes: HashMap<(usize, usize), (Option<String>, Option<String>)>,
    /// Track modified cells for UI highlighting
    pub modified_cells: HashSet<(usize, usize)>,
    /// Rows marked for deletion (original row indices)
    deleted_original_rows: HashSet<usize>,
    /// Mapping from current row index to original row index (for tracking)
    row_index_map: HashMap<usize, usize>,
    /// Next row index for new rows (negative conceptually, but we use high numbers)
    next_new_row_id: usize,
    /// New rows data: key is the new_row_id
    new_rows: HashMap<usize, Vec<Option<String>>>,
    /// Active filter columns (for UI indication)
    active_filter_columns: HashSet<usize>,
    /// Filtered row indices (None means no filter, show all rows)
    /// When set, only these row indices from `rows` will be displayed
    filtered_row_indices: Option<Vec<usize>>,
    /// Column filter conditions: col_ix -> selected values
    column_filters: HashMap<usize, HashSet<FilterValueKey>>,
    /// 列显示顺序（元素为 `columns` 中的原始列索引）。
    ///
    /// 内部数据结构（行数据、二进制单元格、变更追踪、主键、列元数据）始终以
    /// 原始列索引为准，仅在委托给表格 UI 的显示层边界处通过
    /// [`Self::original_column_index`] 换算。列拖拽排序与隐藏列都只改写这里。
    column_order: Vec<usize>,
    /// 被用户隐藏的列（按原始列索引记录）。
    hidden_columns: HashSet<usize>,
    /// Whether cells are editable
    editable: bool,
    /// Whether the table is currently loading data
    loading: bool,
    /// 是否正在把待提交的变更写回数据库（工具栏「提交更改」按钮据此显示 loading）。
    saving: bool,
    /// Database type for handling database-specific behaviors
    database_type: DatabaseType,
    /// Table name for SQL generation
    table_name: SharedString,
    /// Primary key column indices
    primary_key_indices: Vec<usize>,
    /// Data grid handle for context menu actions
    data_grid: Option<WeakEntity<DataGrid>>,
    /// Exact binary values keyed by their coordinates in `rows`.
    binary_cells: HashMap<(usize, usize), Arc<Vec<u8>>>,
    /// Exact binary values keyed by their coordinates in `original_rows`.
    original_binary_cells: HashMap<(usize, usize), Arc<Vec<u8>>>,
    /// 类型权威的 typed batch,与 `rows` 行坐标对齐。
    ///
    /// 存在时,单元格的 text/binary/NULL 解析以 typed cells 为准;`rows`/`binary_cells`
    /// 仍是回退投影。结构变更(删行重排)或 schema 纠偏后会被清除。
    typed_batch: Option<Arc<ResultBatch>>,
    preview_font_cache: Option<PreviewFontCache>,
}

#[derive(Clone)]
struct PreviewFontCache {
    requested_family: String,
    font: Font,
}

fn parse_primary_order_by_clause(order_by_clause: &str) -> Option<(String, ColumnSort)> {
    let primary_clause = order_by_clause.split(',').next()?.trim();
    if primary_clause.is_empty() {
        return None;
    }

    let tokens: Vec<&str> = primary_clause.split_whitespace().collect();
    let Some(last_token) = tokens.last() else {
        return None;
    };

    let upper = last_token.to_ascii_uppercase();
    if matches!(upper.as_str(), "ASC" | "DESC") {
        let identifier = primary_clause[..primary_clause.rfind(last_token)?].trim_end();
        if identifier.is_empty() {
            return None;
        }

        return Some((
            identifier.to_string(),
            if upper == "DESC" {
                ColumnSort::Descending
            } else {
                ColumnSort::Ascending
            },
        ));
    }

    Some((primary_clause.to_string(), ColumnSort::Ascending))
}

/// 列头注释行文本：只有开关打开且注释非空才返回。
///
/// 注释里可能带换行或制表符（建表时的多行 COMMENT），这里统一压成单个空格，
/// 保证列头只占一行；显示不开由渲染层的省略号负责。
fn header_comment_line(comment: Option<&String>, enabled: bool) -> Option<SharedString> {
    if !enabled {
        return None;
    }
    let flattened = comment?.split_whitespace().collect::<Vec<_>>().join(" ");
    (!flattened.is_empty()).then(|| SharedString::from(flattened))
}

fn normalize_sort_identifier(identifier: &str) -> String {
    let identifier = identifier.trim();
    let identifier = identifier.rsplit('.').next().unwrap_or(identifier).trim();

    let unquoted = if let Some(inner) = identifier
        .strip_prefix('`')
        .and_then(|value| value.strip_suffix('`'))
    {
        inner.replace("``", "`")
    } else if let Some(inner) = identifier
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        inner.replace("\"\"", "\"")
    } else if let Some(inner) = identifier
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        inner.replace("]]", "]")
    } else {
        identifier.to_string()
    };

    unquoted.to_ascii_lowercase()
}

/// 右键菜单「删除记录...」实际要删除的显示行号（issue #458）。
///
/// 右键点落在选区内时整批删除选中的行，否则只删右键那一行：右键本身不改选区
/// （见 `EditTableState::on_row_right_click`），所以点在选区外必须按单行处理，
/// 不能把用户没在看着的那片选区一起删掉。
fn context_delete_row_indices(selection: &TableSelection, clicked_row: usize) -> Vec<usize> {
    if selection.contains_row(clicked_row) {
        selection.selected_rows()
    } else {
        vec![clicked_row]
    }
}

impl Clone for EditorTableDelegate {
    fn clone(&self) -> Self {
        Self {
            columns: self.columns.clone(),
            column_meta: self.column_meta.clone(),
            rows: self.rows.clone(),
            original_rows: self.original_rows.clone(),
            rowids: self.rowids.clone(),
            original_rowids: self.original_rowids.clone(),
            row_status: self.row_status.clone(),
            cell_changes: self.cell_changes.clone(),
            modified_cells: self.modified_cells.clone(),
            deleted_original_rows: self.deleted_original_rows.clone(),
            row_index_map: self.row_index_map.clone(),
            next_new_row_id: self.next_new_row_id,
            new_rows: self.new_rows.clone(),
            active_filter_columns: self.active_filter_columns.clone(),
            filtered_row_indices: self.filtered_row_indices.clone(),
            column_filters: self.column_filters.clone(),
            column_order: self.column_order.clone(),
            hidden_columns: self.hidden_columns.clone(),
            editable: self.editable,
            loading: self.loading,
            saving: self.saving,
            database_type: self.database_type.clone(),
            table_name: self.table_name.clone(),
            primary_key_indices: self.primary_key_indices.clone(),
            data_grid: self.data_grid.clone(),
            binary_cells: self.binary_cells.clone(),
            original_binary_cells: self.original_binary_cells.clone(),
            typed_batch: self.typed_batch.clone(),
            preview_font_cache: self.preview_font_cache.clone(),
        }
    }
}

impl EditorTableDelegate {
    pub fn new(
        columns: Vec<Column>,
        rows: Vec<Vec<Option<String>>>,
        editable: bool,
        database_type: DatabaseType,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) -> Self {
        let row_count = rows.len();
        let row_index_map: HashMap<usize, usize> = (0..row_count).map(|i| (i, i)).collect();
        Self {
            columns,
            column_meta: Vec::new(),
            original_rows: rows.clone(),
            rows,
            rowids: Vec::new(),
            original_rowids: Vec::new(),
            row_status: HashMap::new(),
            cell_changes: HashMap::new(),
            modified_cells: HashSet::new(),
            deleted_original_rows: HashSet::new(),
            row_index_map,
            next_new_row_id: 1_000_000,
            new_rows: HashMap::new(),
            active_filter_columns: HashSet::new(),
            filtered_row_indices: None,
            column_filters: HashMap::new(),
            column_order: Vec::new(),
            hidden_columns: HashSet::new(),
            editable,
            loading: false,
            saving: false,
            database_type,
            table_name: SharedString::default(),
            primary_key_indices: Vec::new(),
            data_grid: None,
            binary_cells: HashMap::new(),
            original_binary_cells: HashMap::new(),
            typed_batch: None,
            preview_font_cache: None,
        }
    }

    fn preview_font(&mut self, cx: &mut Context<EditTableState<Self>>) -> Font {
        let font_family = AppSettings::global(cx).table_preview_font_family.clone();
        if let Some(cache) = &self.preview_font_cache
            && cache.requested_family == font_family
        {
            return cache.font.clone();
        }

        let installed_font_names = cx.text_system().all_font_names();
        let font = installed_grid_monospace_font(&font_family, &installed_font_names);
        self.preview_font_cache = Some(PreviewFontCache {
            requested_family: font_family,
            font: font.clone(),
        });
        font
    }

    pub fn set_data_grid(&mut self, data_grid: WeakEntity<DataGrid>) {
        self.data_grid = Some(data_grid);
    }

    pub fn is_binary_cell(&self, row_ix: usize, col_ix: usize) -> bool {
        self.current_binary_bytes(row_ix, col_ix).is_some()
    }

    /// 是否持有可用于解析的 typed batch。
    pub fn has_typed_batch(&self) -> bool {
        self.typed_batch.is_some()
    }

    /// 单格 typed cell(若存在且坐标合法)。
    fn typed_cell(&self, row_ix: usize, col_ix: usize) -> Option<&CellState> {
        self.typed_batch
            .as_ref()?
            .rows
            .get(row_ix)?
            .cells
            .get(col_ix)
    }

    /// 当前行单元格的权威二进制字节:优先 typed_batch,其次 binary_cells 回退。
    fn current_binary_bytes(&self, row_ix: usize, col_ix: usize) -> Option<&[u8]> {
        if let Some(cell) = self.typed_cell(row_ix, col_ix) {
            return match cell {
                CellState::Decoded(DbValue::Binary(bytes)) => Some(bytes.as_slice()),
                CellState::Decoded(_) => None,
                CellState::Undecoded { .. } | CellState::DecodeError { .. } => self
                    .binary_cells
                    .get(&(row_ix, col_ix))
                    .map(|bytes| bytes.as_slice()),
            };
        }
        self.binary_cells
            .get(&(row_ix, col_ix))
            .map(|bytes| bytes.as_slice())
    }

    /// 与 [`Self::current_binary_bytes`] 同源,但返回可跨闭包持有的 `Arc`。
    ///
    /// 无 typed batch 时直接复用 `binary_cells` 的 `Arc`,避免渲染热路径重复分配。
    fn current_binary_arc(&self, row_ix: usize, col_ix: usize) -> Option<Arc<Vec<u8>>> {
        if self.typed_batch.is_none() {
            return self.binary_cells.get(&(row_ix, col_ix)).cloned();
        }
        self.current_binary_bytes(row_ix, col_ix)
            .map(|bytes| Arc::new(bytes.to_vec()))
    }

    /// 把 typed cell 解析为写入用的三态值。
    ///
    /// `Null`/`Binary` 直接取 typed 权威;其余非二进制值沿用已由 typed batch 投影出的
    /// `rows` 文本,保证与既有输出逐字节兼容。`Undecoded`/`DecodeError` 返回 `None`,
    /// 交回 `binary_cells`/`rows` 回退路径。
    fn typed_cell_value(&self, row_ix: usize, col_ix: usize) -> Option<TableCellValue> {
        let value = match self.typed_cell(row_ix, col_ix)? {
            CellState::Decoded(value) => value,
            CellState::Undecoded { .. } | CellState::DecodeError { .. } => return None,
        };

        Some(match value {
            DbValue::Null => TableCellValue::Null,
            DbValue::Binary(bytes) => TableCellValue::Binary(bytes.clone()),
            other => TableCellValue::Text(
                self.projected_text(row_ix, col_ix)
                    .unwrap_or_else(|| ResultBatch::display_value(other)),
            ),
        })
    }

    fn projected_text(&self, row_ix: usize, col_ix: usize) -> Option<String> {
        self.rows.get(row_ix)?.get(col_ix)?.clone()
    }

    fn is_binary_aware_cell(&self, row_ix: usize, col_ix: usize) -> bool {
        self.is_binary_cell(row_ix, col_ix)
            || self.original_row_index(row_ix).is_some_and(|original_ix| {
                self.original_binary_cells
                    .contains_key(&(original_ix, col_ix))
            })
    }

    pub fn set_editable(&mut self, editable: bool) {
        self.editable = editable;
    }

    fn values_equal(a: &Option<String>, b: &Option<String>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(s1), Some(s2)) => s1 == s2,
            _ => false,
        }
    }

    /// Compare datetime values, ignoring milliseconds
    fn datetime_values_equal(a: &Option<String>, b: &Option<String>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(s1), Some(s2)) => {
                // 截取到秒级别（前19个字符: YYYY-MM-DD HH:MM:SS）
                let a_normalized = if s1.len() >= 19 {
                    &s1[..19]
                } else {
                    s1.as_str()
                };
                let b_normalized = if s2.len() >= 19 {
                    &s2[..19]
                } else {
                    s2.as_str()
                };
                a_normalized == b_normalized
            }
            _ => false,
        }
    }

    fn cell_values_equal(
        &self,
        row_ix: usize,
        col_ix: usize,
        a: &Option<String>,
        b: &Option<String>,
    ) -> bool {
        if self.is_binary_aware_cell(row_ix, col_ix) {
            binary_edit_values_equal(a, b)
        } else if self.get_field_type(col_ix) == FieldType::DateTime {
            Self::datetime_values_equal(a, b)
        } else {
            Self::values_equal(a, b)
        }
    }

    fn binary_value_matches_original(
        &self,
        row_ix: usize,
        col_ix: usize,
        value: &Option<String>,
    ) -> bool {
        self.original_row_index(row_ix)
            .and_then(|original_ix| self.original_binary_cells.get(&(original_ix, col_ix)))
            .zip(
                value
                    .as_deref()
                    .and_then(|value| parse_binary_input(value).ok()),
            )
            .is_some_and(|(original_bytes, value_bytes)| {
                original_bytes.as_slice() == value_bytes.as_slice()
            })
    }

    fn original_row_index(&self, row_ix: usize) -> Option<usize> {
        self.row_index_map
            .get(&row_ix)
            .copied()
            .filter(|original_ix| *original_ix < 1_000_000)
    }

    pub fn editable_cell_text(&self, row_ix: usize, col_ix: usize) -> String {
        if self.modified_cells.contains(&(row_ix, col_ix)) {
            return self
                .rows
                .get(row_ix)
                .and_then(|row| row.get(col_ix))
                .cloned()
                .flatten()
                .unwrap_or_default();
        }

        if let Some(bytes) = self.current_binary_bytes(row_ix, col_ix) {
            return binary_cell_copy_text(bytes);
        }

        self.rows
            .get(row_ix)
            .and_then(|row| row.get(col_ix))
            .cloned()
            .flatten()
            .unwrap_or_default()
    }

    /// 解析大文本编辑器的目标单元格。
    ///
    /// 入参是网格坐标：**显示行号** + 网格列（含行号列）。行列都得换算到原始坐标，
    /// 否则只消打开一次字段显示设置（隐藏/移动列）或行筛选，编辑器里就会显示
    /// 另一个单元格的内容（issue #387）。
    pub fn large_text_cell_target(
        &self,
        display_row_ix: usize,
        grid_col_ix: usize,
        row_number_enabled: bool,
        editable: bool,
    ) -> Option<LargeTextCellTarget> {
        let display_col_ix = display_col_of_grid_column(grid_col_ix, row_number_enabled)?;
        let col_ix = self.original_column_index(display_col_ix)?;
        let actual_row_ix = self.resolve_display_row(display_row_ix)?;
        let value = self.editable_cell_text(actual_row_ix, col_ix);
        let column_name = self
            .columns
            .get(col_ix)
            .map(|col| col.name.to_string())
            .unwrap_or_else(|| t!("TableDataGrid.column_label", index = grid_col_ix).to_string());

        Some(LargeTextCellTarget {
            display_row_ix,
            actual_row_ix,
            col_ix,
            column_name,
            value,
            editable,
        })
    }

    /// Set column metadata
    pub fn set_column_meta(&mut self, meta: Vec<ColumnInfo>) {
        // 自动检测主键列
        self.primary_key_indices = meta
            .iter()
            .enumerate()
            .filter(|(_, col)| col.is_primary_key)
            .map(|(i, _)| i)
            .collect();
        self.column_meta = meta;
    }

    /// Reconcile late authoritative schema metadata with the current typed cell state.
    ///
    /// MySQL can expose TEXT-family values through a binary-looking wire type. SQL result tabs
    /// receive those bytes before the table schema lookup completes, so metadata must repair the
    /// affected cells incrementally instead of replacing the whole data set and clearing edits.
    pub fn reconcile_binary_cells_with_column_meta(
        &mut self,
        meta: Vec<ColumnInfo>,
    ) -> Result<(), QueryResultNormalizationError> {
        let result_columns = self
            .columns
            .iter()
            .map(|column| column.key.to_string())
            .collect::<Vec<_>>();
        let projected_meta = project_schema_columns(&result_columns, &meta)?;

        if self.database_type != DatabaseType::MySQL {
            self.set_column_meta(projected_meta);
            return Ok(());
        }
        let mut normalized = QueryResult {
            sql: String::new(),
            columns: result_columns,
            column_meta: Vec::new(),
            rows: self.original_rows.clone(),
            binary_cells: self
                .original_binary_cells
                .iter()
                .map(|(&(row_index, column_index), bytes)| BinaryCell {
                    row_index,
                    column_index,
                    bytes: bytes.as_ref().clone(),
                })
                .collect(),
            elapsed_ms: 0,
            ..Default::default()
        };

        normalize_query_result_binary_semantics(
            &mut normalized,
            &DatabaseType::MySQL,
            &projected_meta,
        )?;

        let retained_original_binary_cells = normalized
            .binary_cells
            .into_iter()
            .map(|cell| ((cell.row_index, cell.column_index), Arc::new(cell.bytes)))
            .collect::<HashMap<_, _>>();
        let reclassified_text_cells = self
            .original_binary_cells
            .keys()
            .copied()
            .filter(|coordinate| !retained_original_binary_cells.contains_key(coordinate))
            .collect::<Vec<_>>();

        for (original_ix, col_ix) in reclassified_text_cells {
            let Some(authoritative_value) = normalized
                .rows
                .get(original_ix)
                .and_then(|row| row.get(col_ix))
                .cloned()
            else {
                continue;
            };

            if let Some(original_cell) = self
                .original_rows
                .get_mut(original_ix)
                .and_then(|row| row.get_mut(col_ix))
            {
                *original_cell = authoritative_value.clone();
            }

            let current_rows = self
                .row_index_map
                .iter()
                .filter_map(|(&row_ix, &mapped_original_ix)| {
                    (mapped_original_ix == original_ix).then_some(row_ix)
                })
                .collect::<Vec<_>>();

            for row_ix in current_rows {
                if self.modified_cells.contains(&(row_ix, col_ix)) {
                    let current_value = self
                        .rows
                        .get(row_ix)
                        .and_then(|row| row.get(col_ix))
                        .cloned();
                    if current_value.as_ref() == Some(&authoritative_value) {
                        self.modified_cells.remove(&(row_ix, col_ix));
                        self.cell_changes.remove(&(row_ix, col_ix));
                        if let Some(current_cell) = self
                            .rows
                            .get_mut(row_ix)
                            .and_then(|row| row.get_mut(col_ix))
                        {
                            *current_cell = authoritative_value.clone();
                        }
                    } else if let Some((old_value, _)) =
                        self.cell_changes.get_mut(&(row_ix, col_ix))
                    {
                        *old_value = authoritative_value.clone();
                    }
                } else if let Some(current_cell) = self
                    .rows
                    .get_mut(row_ix)
                    .and_then(|row| row.get_mut(col_ix))
                {
                    *current_cell = authoritative_value.clone();
                }

                self.binary_cells.remove(&(row_ix, col_ix));
                let row_has_changes = (0..self.columns.len())
                    .any(|column_ix| self.modified_cells.contains(&(row_ix, column_ix)));
                if !row_has_changes
                    && matches!(self.row_status.get(&row_ix), Some(RowStatus::Modified))
                {
                    self.row_status.insert(row_ix, RowStatus::Original);
                }
            }
        }

        self.original_binary_cells = retained_original_binary_cells;
        for (&row_ix, &original_ix) in &self.row_index_map {
            if original_ix >= 1_000_000 {
                continue;
            }
            for col_ix in 0..self.columns.len() {
                let coordinate = (row_ix, col_ix);
                if self.modified_cells.contains(&coordinate) {
                    continue;
                }
                match self
                    .original_binary_cells
                    .get(&(original_ix, col_ix))
                    .cloned()
                {
                    Some(bytes) => {
                        self.binary_cells.insert(coordinate, bytes);
                    }
                    None => {
                        self.binary_cells.remove(&coordinate);
                    }
                }
            }
        }
        // schema 纠偏会重写 binary_cells 的语义(TEXT/BLOB),typed batch 无法表达该
        // 权威,清理掉以便后续解析走纠偏后的 binary_cells。
        self.typed_batch = None;
        self.set_column_meta(projected_meta);
        self.recalculate_filtered_indices();
        Ok(())
    }

    /// Set table name for SQL generation
    pub fn set_table_name(&mut self, name: impl Into<SharedString>) {
        self.table_name = name.into();
    }

    /// Set primary key column indices manually
    pub fn set_primary_key_indices(&mut self, indices: Vec<usize>) {
        self.primary_key_indices = indices;
    }

    /// Set loading state
    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    /// Get loading state
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// 标记「保存变更」的进行状态。
    pub fn set_saving(&mut self, saving: bool) {
        self.saving = saving;
    }

    /// 是否正在保存变更。
    pub fn is_saving(&self) -> bool {
        self.saving
    }

    /// Check if this delegate has rowids
    pub fn has_rowids(&self) -> bool {
        !self.rowids.is_empty()
    }

    /// Get column metadata
    pub fn column_meta(&self) -> &[ColumnInfo] {
        &self.column_meta
    }

    /// 只更新列注释，保留结果集自带的列类型信息。
    pub fn set_column_comments(&mut self, comments: &[Option<String>]) {
        if comments.len() != self.column_meta.len() {
            return;
        }
        for (meta, comment) in self.column_meta.iter_mut().zip(comments) {
            if let Some(comment) = comment
                .as_ref()
                .filter(|comment| !comment.trim().is_empty())
            {
                meta.comment = Some(comment.clone());
            }
        }
    }

    // ========== 列显示/隐藏 ==========

    /// 确保 `column_order` 覆盖当前所有原始列，并保持已有顺序。
    fn ensure_column_order(&mut self) {
        let column_count = self.columns.len();
        self.column_order.retain(|ix| *ix < column_count);
        for ix in 0..column_count {
            if !self.column_order.contains(&ix) {
                self.column_order.push(ix);
            }
        }
    }

    /// 原始列索引序列中，当前可见的列（即展示顺序）。
    pub fn visible_column_indices(&self) -> Vec<usize> {
        self.ordered_column_indices()
            .filter(|ix| !self.hidden_columns.contains(ix))
            .collect()
    }

    /// 按展示顺序迭代全部原始列索引（含隐藏列）。
    ///
    /// `column_order` 未初始化或长度过期时回退为 `0..columns.len()` 的自然顺序。
    fn ordered_column_indices(&self) -> Box<dyn Iterator<Item = usize> + '_> {
        if self.column_order.len() == self.columns.len() {
            Box::new(self.column_order.iter().copied())
        } else {
            Box::new(0..self.columns.len())
        }
    }

    /// 指定的原始列是否可见。
    pub fn is_column_visible(&self, original_ix: usize) -> bool {
        !self.hidden_columns.contains(&original_ix)
    }

    /// 是否存在被隐藏的列。
    pub fn has_hidden_columns(&self) -> bool {
        !self.hidden_columns.is_empty()
    }

    /// 按当前展示顺序返回所有列（含隐藏列）及其可见状态，供列过滤菜单渲染。
    pub fn column_visibility_entries(&self) -> Vec<(usize, SharedString, bool)> {
        self.ordered_column_indices()
            .map(|ix| {
                let name = self
                    .columns
                    .get(ix)
                    .map(|column| column.name.clone())
                    .unwrap_or_default();
                (ix, name, !self.hidden_columns.contains(&ix))
            })
            .collect()
    }

    /// 把显示层列索引换算为原始列索引。
    ///
    /// 越界时返回 `None`。表格 UI 只感知显示层索引，所有内部读写
    /// （行数据、二进制单元格、变更追踪、主键）都必须用原始列索引。
    pub fn original_column_index(&self, display_ix: usize) -> Option<usize> {
        self.ordered_column_indices()
            .filter(|ix| !self.hidden_columns.contains(ix))
            .nth(display_ix)
    }

    /// 把显示位置 `col_ix` 的列移动到显示位置 `to_ix`。
    ///
    /// 只重排展示顺序表，原始列索引与数据坐标保持不变。越界或空操作直接忽略。
    pub fn reorder_visible_columns(&mut self, col_ix: usize, to_ix: usize) -> bool {
        if col_ix == to_ix {
            return false;
        }
        self.ensure_column_order();
        let visible = self.visible_column_indices();
        if col_ix >= visible.len() || to_ix >= visible.len() {
            return false;
        }
        let Some(original_from) = visible.get(col_ix).copied() else {
            return false;
        };
        let Some(original_to) = visible.get(to_ix).copied() else {
            return false;
        };
        let Some(from_pos) = self.column_order.iter().position(|ix| *ix == original_from) else {
            return false;
        };
        let Some(to_pos) = self.column_order.iter().position(|ix| *ix == original_to) else {
            return false;
        };
        let moved = self.column_order.remove(from_pos);
        self.column_order.insert(to_pos, moved);
        true
    }

    /// 切换某一原始列的可见性。
    ///
    /// 返回是否实际发生变更。为保证表格始终有列可展示，拒绝隐藏最后一列。
    pub fn set_column_visible(&mut self, original_ix: usize, visible: bool) -> bool {
        if original_ix >= self.columns.len() {
            return false;
        }
        if visible {
            return self.hidden_columns.remove(&original_ix);
        }
        if self.hidden_columns.contains(&original_ix) || self.visible_column_indices().len() <= 1 {
            return false;
        }
        self.hidden_columns.insert(original_ix)
    }

    /// 显示全部列。
    pub fn show_all_columns(&mut self) -> bool {
        let changed = !self.hidden_columns.is_empty();
        self.hidden_columns.clear();
        changed
    }

    /// 丢弃超出当前列数的隐藏记录，并修复顺序表。
    fn prune_hidden_columns(&mut self) {
        let column_count = self.columns.len();
        self.hidden_columns.retain(|ix| *ix < column_count);
        self.ensure_column_order();
        if self.visible_column_indices().is_empty() && column_count > 0 {
            self.hidden_columns.clear();
        }
    }

    /// Get field type for a column
    pub fn get_field_type(&self, col_ix: usize) -> FieldType {
        self.column_meta
            .get(col_ix)
            .map(|m| {
                let field_type = FieldType::from_db_type(&m.data_type);
                // Oracle DATE contains both date and time
                if field_type == FieldType::Date && self.database_type == DatabaseType::Oracle {
                    FieldType::DateTime
                } else {
                    field_type
                }
            })
            .unwrap_or(FieldType::Unknown)
    }
    /// Record a cell change (used by external editors like large text editor)
    ///
    /// This method handles tracking cell changes and updating row status.
    /// It's similar to `on_cell_edited` but can be called directly from external code.
    pub fn record_cell_change(&mut self, row_ix: usize, col_ix: usize, new_value: String) -> bool {
        let new_opt_value = self.edit_value(row_ix, col_ix, new_value);

        self.record_cell_change_value(row_ix, col_ix, new_opt_value)
    }

    fn edit_value(&self, row_ix: usize, col_ix: usize, new_value: String) -> Option<String> {
        // An empty Base64 string is the lossless representation of zero bytes.
        // SQL NULL remains an explicit operation through `record_cell_change_value`.
        if self.is_binary_aware_cell(row_ix, col_ix) || !new_value.is_empty() {
            Some(new_value)
        } else {
            None
        }
    }

    fn record_cell_change_value(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        new_opt_value: Option<String>,
    ) -> bool {
        if !self.is_new_row(row_ix) {
            if let Some(original_ix) = self.original_row_index(row_ix)
                && let Some(original_value) = self
                    .original_rows
                    .get(original_ix)
                    .and_then(|row| row.get(col_ix))
                    .cloned()
                && if self.is_binary_aware_cell(row_ix, col_ix) {
                    self.binary_value_matches_original(row_ix, col_ix, &new_opt_value)
                } else {
                    self.cell_values_equal(row_ix, col_ix, &original_value, &new_opt_value)
                }
            {
                let was_modified = self.modified_cells.remove(&(row_ix, col_ix));
                let had_change = self.cell_changes.remove(&(row_ix, col_ix)).is_some();
                if !was_modified && !had_change {
                    return false;
                }

                if let Some(cell) = self
                    .rows
                    .get_mut(row_ix)
                    .and_then(|row| row.get_mut(col_ix))
                {
                    *cell = original_value;
                }
                if let Some(bytes) = self
                    .original_binary_cells
                    .get(&(original_ix, col_ix))
                    .cloned()
                {
                    self.binary_cells.insert((row_ix, col_ix), bytes);
                } else {
                    self.binary_cells.remove(&(row_ix, col_ix));
                }

                let row_has_changes =
                    (0..self.columns.len()).any(|c| self.modified_cells.contains(&(row_ix, c)));
                if !row_has_changes {
                    self.row_status.insert(row_ix, RowStatus::Original);
                }
                return true;
            }
        }

        // Get old value from current rows
        let Some(current_value) = self
            .rows
            .get(row_ix)
            .and_then(|row| row.get(col_ix))
            .cloned()
        else {
            return false;
        };

        // If value hasn't changed, don't record
        if self.cell_values_equal(row_ix, col_ix, &current_value, &new_opt_value) {
            return false;
        }

        let Some(cell) = self
            .rows
            .get_mut(row_ix)
            .and_then(|row| row.get_mut(col_ix))
        else {
            return false;
        };
        let old_value = cell.clone();
        *cell = new_opt_value.clone();
        if self.is_binary_aware_cell(row_ix, col_ix) {
            match new_opt_value.as_deref().map(parse_binary_input).transpose() {
                Ok(Some(bytes)) => {
                    self.binary_cells.insert((row_ix, col_ix), Arc::new(bytes));
                }
                Ok(None) | Err(_) => {
                    self.binary_cells.remove(&(row_ix, col_ix));
                }
            }
        }

        // Mark cell as modified for UI
        self.modified_cells.insert((row_ix, col_ix));

        // Track the change only if not a new row
        if self.is_new_row(row_ix) {
            // For new rows, update the new_rows data
            if let Some(new_row_id) = self.find_new_row_id(row_ix) {
                if let Some(new_row_data) = self.new_rows.get_mut(&new_row_id) {
                    if let Some(cell) = new_row_data.get_mut(col_ix) {
                        *cell = new_opt_value;
                    }
                }
            }
        } else {
            // For existing rows, track the cell change
            self.cell_changes
                .entry((row_ix, col_ix))
                .and_modify(|(_, new)| *new = new_opt_value.clone())
                .or_insert((old_value, new_opt_value));

            // Update row status
            self.row_status.insert(row_ix, RowStatus::Modified);
        }

        true
    }

    /// 在末尾新增一个空行（`None` 表示 NULL），返回它在**视图层**的显示行号。
    ///
    /// 视图只认显示行号：以前返回的是新行 ID（≥ 1_000_000），调用方拿它去滚动，
    /// 新行永远不会被滚到可见位置；列筛选生效时还会指错行。
    pub fn append_new_row(&mut self) -> usize {
        // Add a new empty row (None represents NULL/empty value)
        let new_row: Vec<Option<String>> = vec![None; self.columns.len()];
        let row_ix = self.rows.len();
        self.rows.push(new_row.clone());

        // Track as new row
        let new_row_id = self.next_new_row_id;
        self.next_new_row_id += 1;
        self.new_rows.insert(new_row_id, new_row);
        self.row_status.insert(row_ix, RowStatus::New);

        // Map the new row index to the new_row_id (using high number as marker)
        self.row_index_map.insert(row_ix, new_row_id);

        // 新行不参与列筛选，但要进筛选后的行集，否则视图里会“多一行但看不见”。
        self.recalculate_filtered_indices();
        self.display_row_of_actual_row(row_ix).unwrap_or(row_ix)
    }

    /// 复制一行，返回新行在**视图层**的显示行号（给调用方滚动/定位到新行）。
    ///
    /// `display_row_ix` 是视图层给的行号。
    pub fn clone_row(&mut self, display_row_ix: usize) -> Option<usize> {
        let actual_row_ix = self.resolve_display_row(display_row_ix)?;
        if self.is_deleted_row(actual_row_ix) {
            return None;
        }

        let row_data = self.rows.get(actual_row_ix).cloned()?;
        let new_row_ix = self.rows.len();
        self.rows.push(row_data.clone());

        let new_row_id = self.next_new_row_id;
        self.next_new_row_id += 1;
        self.new_rows.insert(new_row_id, row_data);
        self.row_status.insert(new_row_ix, RowStatus::New);
        self.row_index_map.insert(new_row_ix, new_row_id);
        for col_ix in 0..self.columns.len() {
            if let Some(bytes) = self.binary_cells.get(&(actual_row_ix, col_ix)).cloned() {
                self.binary_cells.insert((new_row_ix, col_ix), bytes);
            }
        }

        // 同 [`Self::append_new_row`]：新行要进筛选后的行集，返回值必须是显示行号。
        self.recalculate_filtered_indices();
        self.display_row_of_actual_row(new_row_ix)
    }

    pub fn update_data(
        &mut self,
        columns: Vec<Column>,
        rows: Vec<Vec<Option<String>>>,
        rowids: Vec<String>,
        cx: &mut App,
    ) {
        self.update_data_with_binary_cells(columns, rows, rowids, vec![], cx);
    }

    pub fn update_data_with_binary_cells(
        &mut self,
        columns: Vec<Column>,
        rows: Vec<Vec<Option<String>>>,
        rowids: Vec<String>,
        binary_cells: Vec<BinaryCell>,
        cx: &mut App,
    ) {
        self.replace_data(columns, rows, rowids, binary_cells, None, cx);
    }

    /// 用类型权威的 typed batch 载入数据。
    ///
    /// `typed_batch` 与 `rows` 行坐标对齐,存在时由 [`Self::current_binary_bytes`] /
    /// [`Self::typed_cell_value`] 优先解析。传 `None` 等价于
    /// [`Self::update_data_with_binary_cells`] 的回退行为。
    pub fn update_data_with_typed_batch(
        &mut self,
        columns: Vec<Column>,
        rows: Vec<Vec<Option<String>>>,
        rowids: Vec<String>,
        binary_cells: Vec<BinaryCell>,
        typed_batch: Option<Arc<ResultBatch>>,
        cx: &mut App,
    ) {
        self.replace_data(columns, rows, rowids, binary_cells, typed_batch, cx);
    }

    fn replace_data(
        &mut self,
        columns: Vec<Column>,
        rows: Vec<Vec<Option<String>>>,
        rowids: Vec<String>,
        binary_cells: Vec<BinaryCell>,
        typed_batch: Option<Arc<ResultBatch>>,
        _cx: &mut App,
    ) {
        const MIN_WIDTH: usize = 80;
        const MAX_WIDTH: usize = 400;

        let binary_cells: HashMap<(usize, usize), Arc<Vec<u8>>> = binary_cells
            .into_iter()
            .map(|cell| ((cell.row_index, cell.column_index), Arc::new(cell.bytes)))
            .collect();

        // Set column widths based on data type and content
        self.columns = columns
            .into_iter()
            .enumerate()
            .map(|(ix, mut col)| {
                let width = self.calculate_column_width(
                    ix,
                    &col,
                    &rows,
                    &binary_cells,
                    MIN_WIDTH,
                    MAX_WIDTH,
                );
                col.width = px(width as f32);
                col = col.sortable();
                col
            })
            .collect();

        let row_count = rows.len();
        self.original_rows = rows.clone();
        self.rows = rows.clone();
        self.rowids = rowids.clone();
        self.original_rowids = rowids;
        self.row_index_map = (0..row_count).map(|i| (i, i)).collect();
        self.original_binary_cells = binary_cells.clone();
        self.binary_cells = binary_cells;
        self.typed_batch = typed_batch;

        // 列集合可能变化，裁剪失效的隐藏记录，避免整表无列可显示。
        self.prune_hidden_columns();

        // Clear all change tracking
        self.clear_changes();
        self.recalculate_filtered_indices();
    }

    pub fn apply_order_by_clause(&mut self, order_by_clause: &str) {
        for column in &mut self.columns {
            if column.sort.is_some() {
                column.sort = Some(ColumnSort::Default);
            }
        }

        let Some((column_name, sort)) = parse_primary_order_by_clause(order_by_clause) else {
            return;
        };

        let target = normalize_sort_identifier(&column_name);
        if let Some(column) = self.columns.iter_mut().find(|column| {
            normalize_sort_identifier(column.key.as_ref()) == target
                || normalize_sort_identifier(column.name.as_ref()) == target
        }) {
            column.sort = Some(sort);
        }
    }

    fn calculate_column_width(
        &self,
        col_ix: usize,
        col: &Column,
        rows: &[Vec<Option<String>>],
        binary_cells: &HashMap<(usize, usize), Arc<Vec<u8>>>,
        min_width: usize,
        max_width: usize,
    ) -> usize {
        let header_width = col.name.len() * 10 + 50;

        let content_width = rows
            .iter()
            .enumerate()
            .take(100)
            .filter_map(|(row_ix, row)| {
                if binary_cells.contains_key(&(row_ix, col_ix)) {
                    Some(16)
                } else {
                    row.get(col_ix)
                        .map(|cell| cell.as_ref().map(|s| s.len()).unwrap_or(4))
                }
            })
            .max()
            .unwrap_or(6);

        let type_based_width = self
            .column_meta
            .get(col_ix)
            .map(|meta| {
                let db_type = meta.data_type.to_uppercase();
                let is_oracle_date =
                    db_type == "DATE" && self.database_type == DatabaseType::Oracle;

                if is_oracle_date || db_type.contains("TIMESTAMP") || db_type.contains("DATETIME") {
                    220
                } else if db_type.contains("DATE") {
                    120
                } else if db_type.contains("TIME") {
                    100
                } else if db_type.contains("BOOL") || db_type.contains("BIT") {
                    70
                } else if db_type.contains("TEXT")
                    || db_type.contains("CLOB")
                    || db_type.contains("BLOB")
                    || db_type.contains("JSON")
                    || db_type.contains("XML")
                {
                    200
                } else if db_type.contains("UUID") || db_type.contains("GUID") {
                    300
                } else {
                    0
                }
            })
            .unwrap_or(0);

        let base_width = if type_based_width > 0 {
            type_based_width
        } else {
            content_width * 9 + 40
        };

        base_width.max(header_width).clamp(min_width, max_width)
    }

    /// Get all pending changes for saving to database
    pub fn get_changes(&self) -> Vec<RowChange> {
        let mut changes = Vec::new();

        // Collect deleted rows
        for &original_ix in &self.deleted_original_rows {
            if let Some(original_data) = self.original_rows.get(original_ix) {
                let rowid = self.original_rowids.get(original_ix).cloned();
                changes.push(RowChange::Deleted {
                    original_data: original_data.clone(),
                    rowid,
                });
            }
        }

        // Collect modified rows
        let mut modified_rows: HashMap<usize, Vec<CellChange>> = HashMap::new();
        for (&(row_ix, col_ix), (old_val, new_val)) in &self.cell_changes {
            // Skip if this row is deleted
            if let Some(&original_ix) = self.row_index_map.get(&row_ix) {
                if self.deleted_original_rows.contains(&original_ix) {
                    continue;
                }
            }

            let col_name = self
                .columns
                .get(col_ix)
                .map(|c| c.name.to_string())
                .unwrap_or_default();

            modified_rows.entry(row_ix).or_default().push(CellChange {
                col_ix,
                col_name,
                old_value: old_val.clone(),
                new_value: new_val.clone(),
            });
        }

        for (row_ix, cell_changes) in modified_rows {
            if let Some(&original_ix) = self.row_index_map.get(&row_ix) {
                if let Some(original_data) = self.original_rows.get(original_ix) {
                    let rowid = self.original_rowids.get(original_ix).cloned();
                    changes.push(RowChange::Updated {
                        original_data: original_data.clone(),
                        changes: cell_changes,
                        rowid,
                    });
                }
            }
        }

        // Collect new rows
        for (_, data) in &self.new_rows {
            changes.push(RowChange::Added { data: data.clone() });
        }

        changes
    }

    /// Clear all pending changes
    pub fn clear_changes(&mut self) {
        self.row_status.clear();
        self.cell_changes.clear();
        self.modified_cells.clear();
        self.deleted_original_rows.clear();
        self.new_rows.clear();
    }

    /// Revert all changes and restore to original state
    ///
    /// This method:
    /// 1. Restores row data to original values
    /// 2. Removes all newly added rows
    /// 3. Restores deleted rows
    /// 4. Clears all change tracking
    /// 5. Recalculates filter results
    pub fn revert_all_changes(&mut self) {
        // Restore rows to original state
        self.rows = self.original_rows.clone();
        self.binary_cells = self.original_binary_cells.clone();

        // Restore row_index_map for restored rows
        let row_count = self.rows.len();
        self.row_index_map = (0..row_count).map(|i| (i, i)).collect();

        // Clear all change tracking
        self.clear_changes();

        // Recalculate filter results with restored data
        self.recalculate_filtered_indices();
    }

    /// Check if there are any pending changes
    pub fn has_changes(&self) -> bool {
        !self.cell_changes.is_empty()
            || !self.deleted_original_rows.is_empty()
            || !self.new_rows.is_empty()
    }

    /// Get the count of pending changes
    pub fn changes_count(&self) -> usize {
        let modified_rows: HashSet<usize> = self.cell_changes.keys().map(|(r, _)| *r).collect();
        modified_rows.len() + self.deleted_original_rows.len() + self.new_rows.len()
    }

    /// Get column names
    pub fn column_names(&self) -> Vec<String> {
        self.columns.iter().map(|c| c.name.to_string()).collect()
    }

    /// Check if a row is newly added
    pub fn is_new_row(&self, row_ix: usize) -> bool {
        self.row_status.get(&row_ix) == Some(&RowStatus::New)
    }

    /// Check if a row is marked for deletion
    pub fn is_deleted_row(&self, row_ix: usize) -> bool {
        self.row_status.get(&row_ix) == Some(&RowStatus::Deleted)
    }

    /// Set active filter columns for UI indication
    pub fn set_active_filter_columns(&mut self, columns: HashSet<usize>) {
        self.active_filter_columns = columns;
    }

    /// Set filtered row indices for display
    ///
    /// When set to Some(indices), only these rows will be displayed in the table.
    /// When set to None, all rows will be displayed.
    ///
    /// Requirements: 5.1, 5.5
    pub fn set_filtered_indices(&mut self, indices: Option<Vec<usize>>) {
        self.filtered_row_indices = indices;
    }

    /// Get the actual row index from the display row index
    ///
    /// When filtering is active, the display row index (0, 1, 2...) needs to be
    /// mapped to the actual row index in the full dataset.
    fn map_display_to_actual_row(&self, display_row_ix: usize) -> usize {
        if let Some(ref indices) = self.filtered_row_indices {
            indices
                .get(display_row_ix)
                .copied()
                .unwrap_or(display_row_ix)
        } else {
            display_row_ix
        }
    }

    /// Get the filtered row count (for display)
    pub fn filtered_row_count(&self) -> usize {
        if let Some(ref indices) = self.filtered_row_indices {
            indices.len()
        } else {
            self.rows.len()
        }
    }

    pub fn resolve_display_row(&self, display_row_ix: usize) -> Option<usize> {
        if let Some(ref indices) = self.filtered_row_indices {
            indices.get(display_row_ix).copied()
        } else if display_row_ix < self.rows.len() {
            Some(display_row_ix)
        } else {
            None
        }
    }

    /// 反向换算：**数据行下标** → 视图层的显示行号。
    ///
    /// 新增行 / 复制行之后要把「新行在哪」告诉视图（滚动、定位到新行），返回的就是
    /// 这个值；返回 `None` 表示该数据行当前被列筛选挡在视图之外。
    pub fn display_row_of_actual_row(&self, actual_row_ix: usize) -> Option<usize> {
        match self.filtered_row_indices {
            Some(ref indices) => indices.iter().position(|&ix| ix == actual_row_ix),
            None => (actual_row_ix < self.rows.len()).then_some(actual_row_ix),
        }
    }

    /// 标记删除一行，入参是视图层的**显示行号**。
    ///
    /// 列筛选生效时，显示行号是「筛选后行集」里的位置，而 `rows` / `row_status` /
    /// `row_index_map` / `deleted_original_rows` 一律以**数据行下标**为准（和
    /// [`Self::resolve_display_row`] 同一纪律：换算只发生在委托层，视图层不碰原始坐标）。
    /// 漏掉换算就会出现「点 A 删 B」：标记删除和随后生成的 DELETE 都落到另一个数据行上，
    /// 界面提示成功、用户选中的那一行却还在。
    fn delete_row_at_display_index(&mut self, display_row_ix: usize) {
        let Some(row_ix) = self.resolve_display_row(display_row_ix) else {
            return;
        };
        self.delete_actual_row(row_ix);
        // 删掉的是未保存的新行时行集真的变小了，显示行号随之失效，必须重算映射。
        self.recalculate_filtered_indices();
    }

    /// 删除一批显示行号指向的行。
    ///
    /// 整批一起换算：显示行号只在删除开始前有效——删掉未保存的新行会真的移除数据行，
    /// 映射随之改变，逐行调用 [`Self::delete_row_at_display_index`] 时后面的显示行号
    /// 会落到别的行上。
    fn delete_rows_at_display_indices(&mut self, display_row_indices: &[usize]) {
        let mut actual_row_indices: Vec<usize> = display_row_indices
            .iter()
            .filter_map(|&display_row_ix| self.resolve_display_row(display_row_ix))
            .collect();
        actual_row_indices.sort_unstable();
        actual_row_indices.dedup();

        // 从后往前删：删掉前面的行会让后面的数据行下标前移。
        for actual_row_ix in actual_row_indices.into_iter().rev() {
            self.delete_actual_row(actual_row_ix);
        }
        self.recalculate_filtered_indices();
    }

    /// 按**数据行下标**删除一行（不做换算；行集变化后由调用方重算筛选映射）。
    fn delete_actual_row(&mut self, row_ix: usize) {
        // Check if this is a new row (not yet saved to DB)
        if self.is_new_row(row_ix) {
            // For new rows, remove them immediately since they don't exist in DB
            if let Some(new_row_id) = self.find_new_row_id(row_ix) {
                self.new_rows.remove(&new_row_id);
            }
            self.rows.remove(row_ix);
            self.row_status.remove(&row_ix);
            self.row_index_map.remove(&row_ix);

            // Re-index rows after deletion
            self.reindex_after_deletion(row_ix);
        } else {
            // For existing rows (from DB), only mark as deleted but keep the row visible
            // This allows users to see deleted rows with special styling and undo the deletion
            if let Some(&original_ix) = self.row_index_map.get(&row_ix) {
                self.deleted_original_rows.insert(original_ix);
            }
            self.row_status.insert(row_ix, RowStatus::Deleted);

            // It will be visually marked as deleted (e.g., strikethrough)
            // and will only be truly removed when changes are submitted
        }

        // Clean up cell changes for deleted row
        self.cell_changes.retain(|&(r, _), _| r != row_ix);
        self.modified_cells.retain(|&(r, _)| r != row_ix);
    }

    // ============================================================================
    // Vertical (column: value) view
    // ============================================================================

    /// 取纵向「列：值」视图里某一行的一个可见字段。
    ///
    /// 「显示行 → 实际行」与「展示列 → 原始列」两次换算都在这里完成，视图层
    /// 只拿列名与已解析好的显示内容，不碰原始坐标（与
    /// [`Self::original_column_index`] 同一纪律）。
    pub fn vertical_field(
        &self,
        display_row_ix: usize,
        display_col_ix: usize,
    ) -> Option<VerticalRowField> {
        let actual_row = self.resolve_display_row(display_row_ix)?;
        let original_ix = self.original_column_index(display_col_ix)?;
        let name = self
            .columns
            .get(original_ix)
            .map(|column| column.name.clone())
            .unwrap_or_default();

        Some(VerticalRowField {
            name,
            value: self.vertical_cell_value(actual_row, original_ix),
        })
    }

    /// 纵向视图里某单元格的显示内容。
    ///
    /// 与网格单元格同一口径：未编辑过的二进制单元格显示大小描述（而不是把
    /// 原始字节塞进文本），其余取已解析好的文本，NULL 单独成态。
    fn vertical_cell_value(&self, actual_row: usize, original_ix: usize) -> VerticalCellValue {
        if !self.modified_cells.contains(&(actual_row, original_ix))
            && let Some(bytes) = self.current_binary_arc(actual_row, original_ix)
        {
            return VerticalCellValue::Binary {
                byte_len: bytes.len(),
            };
        }

        match self
            .rows
            .get(actual_row)
            .and_then(|row| row.get(original_ix))
        {
            Some(Some(text)) => VerticalCellValue::Text(text.clone()),
            _ => VerticalCellValue::Null,
        }
    }

    // ============================================================================
    // Column Filter Methods (to be called from external code)
    // ============================================================================

    /// 应用筛选到数据（支持多列筛选）
    pub fn apply_filter(&mut self, col_ix: usize, selected_values: HashSet<FilterValueKey>) {
        // 空选择集不是「一行都不匹配」，而是「取消这一列的筛选」：否则整个表格会被筛空，
        // 而 `filtered_row_indices` 一旦生效，显示行号与数据行下标就分家了，任何漏改
        // 换算的地方都会静默出错。
        if selected_values.is_empty() {
            self.clear_column_filter(col_ix);
            return;
        }

        // 存储该列的筛选条件
        self.column_filters.insert(col_ix, selected_values);
        self.active_filter_columns.insert(col_ix);

        // 重新计算所有筛选条件的组合结果
        self.recalculate_filtered_indices();
    }

    /// 清除单列筛选
    pub fn clear_column_filter(&mut self, col_ix: usize) {
        self.column_filters.remove(&col_ix);
        self.active_filter_columns.remove(&col_ix);

        // 重新计算筛选结果
        self.recalculate_filtered_indices();
    }

    /// 清除所有筛选
    pub fn clear_all_filters(&mut self) {
        self.column_filters.clear();
        self.active_filter_columns.clear();
        self.recalculate_filtered_indices();
    }

    fn has_active_filters(&self) -> bool {
        !self.column_filters.is_empty()
    }

    fn row_matches_column_filters(&self, row: &[Option<String>]) -> bool {
        self.column_filters
            .iter()
            .all(|(&col_ix, selected_values)| {
                let cell_value = row
                    .get(col_ix)
                    .cloned()
                    .flatten()
                    .map(FilterValueKey::Text)
                    .unwrap_or(FilterValueKey::Null);
                selected_values.contains(&cell_value)
            })
    }

    /// 重新计算列筛选后的行索引
    ///
    /// 未保存的新行不参与筛选、永远显示：用户刚点「新增行」却因为当前列筛选看不见它，
    /// 会以为按钮坏了（空值行也几乎不可能命中任何筛选值）。
    fn recalculate_filtered_indices(&mut self) {
        if !self.has_active_filters() {
            self.filtered_row_indices = None;
            return;
        }

        let filtered_indices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(ix, row)| self.is_new_row(*ix) || self.row_matches_column_filters(row))
            .map(|(ix, _)| ix)
            .collect();

        // 如果筛选后的行数等于总行数，说明没有实际筛选效果
        if filtered_indices.len() == self.rows.len() {
            self.filtered_row_indices = None;
        } else {
            self.filtered_row_indices = Some(filtered_indices);
        }
    }
}

impl EditTableDelegate for EditorTableDelegate {
    fn cell_edit_enabled(&self, _cx: &App) -> bool {
        true
    }
    fn single_click_to_edit(&self, _cx: &App) -> bool {
        true
    }
    fn row_number_enabled(&self, _cx: &App) -> bool {
        true
    }

    /// 列拖拽排序：只改写展示顺序，不影响内部原始列索引。
    fn move_column(
        &mut self,
        col_ix: usize,
        to_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) {
        self.reorder_visible_columns(col_ix, to_ix);
    }

    fn header_context_menu(
        &mut self,
        col_ix: usize,
        mut menu: PopupMenu,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) -> PopupMenu {
        let Some(original_ix) = self.original_column_index(col_ix) else {
            return menu;
        };
        let Some(column) = self.columns.get(original_ix) else {
            return menu;
        };
        let name = column.name.to_string();
        if name.trim().is_empty() {
            return menu;
        }
        let comment = self
            .column_meta
            .get(original_ix)
            .and_then(|meta| meta.comment.clone())
            .map(|comment| comment.trim().to_string())
            .filter(|comment| !comment.is_empty());

        menu = menu.item(
            PopupMenuItem::new(t!("TableData.copy_column_name").to_string())
                .icon(IconName::Copy)
                .on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                    window.push_notification(
                        Notification::success(t!("TableData.copy_column_success").to_string())
                            .autohide(true),
                        cx,
                    );
                }),
        );
        if let Some(comment) = comment {
            menu = menu.item(
                PopupMenuItem::new(t!("TableData.copy_column_comment").to_string())
                    .icon(IconName::Copy)
                    .on_click(move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(comment.clone()));
                        window.push_notification(
                            Notification::success(t!("TableData.copy_column_success").to_string())
                                .autohide(true),
                            cx,
                        );
                    }),
            );
        }
        menu
    }
    fn columns_count(&self, _cx: &App) -> usize {
        self.visible_column_indices().len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        // Return filtered row count if filtering is active
        self.filtered_row_count()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        self.original_column_index(col_ix)
            .and_then(|original_ix| self.columns.get(original_ix).cloned())
            .unwrap_or_default()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) {
        let Some(column_name) = self
            .original_column_index(col_ix)
            .and_then(|original_ix| self.columns.get(original_ix))
            .map(|column| column.name.to_string())
        else {
            return;
        };
        let Some(data_grid) = self.data_grid.clone() else {
            return;
        };

        // `EditTableState::perform_sort` 会在当前表格实体的 update 闭包中调用 delegate。
        // 如果这里同步触发 `DataGrid::apply_column_sort`，后者会再次更新同一个表格实体，
        // 从而命中 GPUI 的重入更新保护并 panic。
        window.defer(cx, move |window, cx| {
            if let Err(error) = data_grid.update(cx, |grid, cx| {
                grid.apply_column_sort(&column_name, sort, window, cx);
            }) {
                tracing::error!("Failed to apply column sort: {}", error);
            }
        });
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) -> impl IntoElement {
        let original_ix = self.original_column_index(col_ix);
        let col_name = original_ix
            .and_then(|ix| self.columns.get(ix))
            .map(|c| c.name.clone())
            .unwrap_or_default();

        let (tooltip_text, comment_line) = {
            let show_comment = one_ui::table_column_comment_in_header(cx);
            let meta = original_ix.and_then(|ix| self.column_meta.get(ix));
            let tooltip_text = meta
                .map(|meta| {
                    let mut text = meta.data_type.to_lowercase().clone();
                    if let Some(comment) = &meta.comment {
                        if !comment.is_empty() {
                            text.push('\n');
                            text.push_str(comment);
                        }
                    }
                    text
                })
                .unwrap_or_default();
            let comment_line =
                meta.and_then(|meta| header_comment_line(meta.comment.as_ref(), show_comment));
            (tooltip_text, comment_line)
        };

        let font = self.preview_font(cx);

        h_flex()
            .id(SharedString::from(format!("col-{}", col_ix)))
            .debug_selector(move || format!("edit-table-col-{col_ix}-th"))
            .font(font)
            .size_full()
            .items_center()
            .justify_between()
            .gap_1()
            .when(!tooltip_text.is_empty(), |this| {
                this.tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .justify_center()
                    .child(
                        div()
                            .debug_selector(move || format!("edit-table-col-{col_ix}-name"))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(col_name),
                    )
                    .when_some(comment_line, |this, comment| {
                        this.child(
                            div()
                                .id(SharedString::from(format!("col-{col_ix}-comment")))
                                .debug_selector(move || format!("edit-table-col-{col_ix}-comment"))
                                .flex_shrink_0()
                                .h(px(one_ui::TableDisplaySettings::COMMENT_LINE_HEIGHT as f32))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(comment),
                        )
                    }),
            )
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) -> PopupMenu {
        let table = cx.entity().clone();
        let editable = self.editable;
        let loading = self.loading;
        let edit_disabled = !editable || loading;
        let data_grid = self.data_grid.clone();

        // 创建复制格式的辅助闭包
        fn copy_with_format(
            table: &gpui::Entity<EditTableState<EditorTableDelegate>>,
            format: CopyFormat,
            window: &mut Window,
            cx: &mut App,
        ) {
            table.update(cx, |state, cx| {
                let Some(range) = state.selection().first_range() else {
                    window.push_notification(
                        Notification::warning(t!("TableData.select_cell").to_string()),
                        cx,
                    );
                    return;
                };
                // `get_selection_column_indices` 返回的是显示层列索引，复制链路内部
                // 需要数据层（原始）列索引，否则隐藏/拖拽列后取值会错位。
                let mut indices = state
                    .get_selection_column_indices(cx)
                    .into_iter()
                    .filter_map(|display_ix| state.delegate().original_column_index(display_ix))
                    .collect::<Vec<_>>();
                if indices.is_empty() {
                    window.push_notification(
                        Notification::warning(t!("TableData.select_cell").to_string()),
                        cx,
                    );
                    return;
                }

                // UPDATE/DELETE 的 WHERE 只能由主键列生成。用户常常只选中某个非主键单元格
                // 再「复制为 → UPDATE」，此时选区里没有主键、生成结果是空字符串，看起来就像
                // 复制失败；这里把主键列补进复制上下文，SET 部分仍然只用选区列。
                let table_metadata = state.delegate().get_table_metadata();
                let needs_primary_key =
                    matches!(format, CopyFormat::SqlUpdate | CopyFormat::SqlDelete);
                if needs_primary_key {
                    if table_metadata.primary_key_indices.is_empty() {
                        window.push_notification(
                            Notification::warning(
                                t!("TableData.copy_sql_requires_primary_key").to_string(),
                            ),
                            cx,
                        );
                        return;
                    }
                    indices = table_metadata.indices_with_primary_keys(&indices);
                }

                let ((min_row, _), (max_row, _)) = range.normalized();
                let actual_rows = {
                    let delegate = state.delegate();
                    (min_row..=max_row)
                        .map(|display_row| delegate.resolve_display_row(display_row))
                        .collect::<Option<Vec<_>>>()
                };
                let Some(actual_rows) = actual_rows else {
                    window.push_notification(
                        Notification::warning(t!("TableData.select_cell").to_string()),
                        cx,
                    );
                    return;
                };

                let (all_data, all_binary_cells) =
                    match state.delegate().get_rows_with_binary_cells(&actual_rows) {
                        Ok(result) => result,
                        Err(error) => {
                            window.push_notification(Notification::warning(error.to_string()), cx);
                            return;
                        }
                    };
                let data = all_data
                    .iter()
                    .map(|row| {
                        indices
                            .iter()
                            .map(|index| row.get(*index).cloned().unwrap_or(None))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>();
                let binary_cells = all_binary_cells
                    .into_iter()
                    .filter_map(|cell| {
                        indices
                            .iter()
                            .position(|index| *index == cell.column_index)
                            .map(|column_index| BinaryCell {
                                row_index: cell.row_index,
                                column_index,
                                bytes: cell.bytes,
                            })
                    })
                    .collect::<Vec<_>>();
                let typed_cells = if state.delegate().has_typed_batch() {
                    state
                        .delegate()
                        .get_typed_rows_data(&actual_rows)
                        .ok()
                        .map(|rows| {
                            rows.into_iter()
                                .map(|row| {
                                    indices
                                        .iter()
                                        .map(|index| {
                                            row.get(*index).cloned().unwrap_or(TableCellValue::Null)
                                        })
                                        .collect::<Vec<_>>()
                                })
                                .collect::<Vec<_>>()
                        })
                } else {
                    None
                };
                let columns = indices
                    .iter()
                    .map(|index| {
                        table_metadata
                            .column_names
                            .get(*index)
                            .cloned()
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>();
                let metadata = table_metadata.select_columns(&indices);
                let database_type = state.delegate().database_type();
                let plugin = cx.global::<GlobalDbState>().get_plugin(&database_type).ok();
                let mut context = CopyFormatContext::new(&data, &columns, &metadata)
                    .with_binary_cells(&binary_cells);
                if let Some(typed_cells) = typed_cells.as_deref() {
                    context = context.with_typed_cells(typed_cells);
                }
                let context = plugin
                    .as_deref()
                    .map_or(context, |plugin| context.with_plugin(plugin));
                let text = CopyFormatter::format(format, context);
                // UPDATE/DELETE 还要求主键值非空且选区含非主键列，否则会得到空字符串；
                // 此时不要把空串写进剪贴板并谎报成功，直接提示原因。
                if needs_primary_key && text.is_empty() {
                    window.push_notification(
                        Notification::warning(t!("TableData.copy_sql_unavailable").to_string()),
                        cx,
                    );
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                window.push_notification(
                    Notification::success(t!("TableData.copy_success").to_string()),
                    cx,
                );
            });
        }

        fn collect_selected_cells(
            state: &EditTableState<EditorTableDelegate>,
            row_number_offset: usize,
        ) -> Vec<(usize, usize)> {
            let selection = state.selection();
            let mut cells = selection.all_cells();
            if cells.is_empty() {
                if let Some(active) = selection.active.or(state.selected_cell()) {
                    cells.push(active);
                }
            }
            cells
                .into_iter()
                .filter_map(|(row, col)| col.checked_sub(row_number_offset).map(|col| (row, col)))
                .collect()
        }

        fn apply_value_to_selection<F>(
            state: &mut EditTableState<EditorTableDelegate>,
            mut value_for_cell: F,
            cx: &mut Context<EditTableState<EditorTableDelegate>>,
        ) -> bool
        where
            F: FnMut() -> Option<String>,
        {
            let row_number_offset = if state.delegate().row_number_enabled(cx) {
                1
            } else {
                0
            };
            let selected_cells = collect_selected_cells(state, row_number_offset);
            if selected_cells.is_empty() {
                return false;
            }

            let mut changed = false;
            let delegate = state.delegate_mut();
            for (row_ix, display_col_ix) in selected_cells {
                // 选区列索引属于显示层，写入前统一换算为原始列索引。
                let Some(col_ix) = delegate.original_column_index(display_col_ix) else {
                    continue;
                };
                let Some(actual_row_ix) = delegate.resolve_display_row(row_ix) else {
                    continue;
                };
                if delegate.is_deleted_row(actual_row_ix) {
                    continue;
                }
                if actual_row_ix >= delegate.rows.len() || col_ix >= delegate.columns.len() {
                    continue;
                }
                let new_value = value_for_cell();
                changed |= delegate.record_cell_change_value(actual_row_ix, col_ix, new_value);
            }

            if changed {
                state.refresh(cx);
            }
            changed
        }

        fn paste_from_clipboard(
            state: &mut EditTableState<EditorTableDelegate>,
            window: &mut Window,
            cx: &mut Context<EditTableState<EditorTableDelegate>>,
        ) {
            let start = {
                let selection = state.selection();
                selection.active.or(state.selected_cell())
            };
            let Some(start) = start else {
                window.push_notification(t!("TableData.select_cell").to_string(), cx);
                return;
            };

            let Some(clipboard) = cx.read_from_clipboard() else {
                return;
            };
            let Some(text) = clipboard.text() else {
                return;
            };

            let data: Vec<Vec<String>> = parse_tsv_rows(&text);
            if data.is_empty() {
                return;
            }

            let row_number_offset = if state.delegate().row_number_enabled(cx) {
                1
            } else {
                0
            };
            let mut changes: Vec<(usize, usize, String)> = Vec::new();
            for (row_offset, row_data) in data.iter().enumerate() {
                for (col_offset, value) in row_data.iter().enumerate() {
                    let target_row = start.0 + row_offset;
                    let target_col = start.1 + col_offset;
                    let delegate_col = target_col.saturating_sub(row_number_offset);
                    changes.push((target_row, delegate_col, value.clone()));
                }
            }

            if state.delegate_mut().set_cell_values(changes, window, cx) {
                state
                    .delegate_mut()
                    .on_paste(data.clone(), start, window, cx);
                cx.emit(EditTableEvent::PasteData { data, start });
                state.refresh(cx);
            }
        }

        let table_tsv = table.clone();
        let table_csv = table.clone();
        let table_json = table.clone();
        let table_md = table.clone();
        let table_insert = table.clone();
        let table_update = table.clone();
        let table_delete = table.clone();
        let table_in = table.clone();
        let table_empty = table.clone();
        let table_null = table.clone();
        let table_uuid = table.clone();
        let table_uuid_simple = table.clone();
        let table_paste = table.clone();
        let table_copy_columns = table.clone();
        let table_clone_row = table.clone();

        let uuid_menu = PopupMenu::build(window, cx, {
            let table_uuid = table_uuid.clone();
            let table_uuid_simple = table_uuid_simple.clone();
            move |submenu, _window, _cx| {
                submenu
                    .item(
                        PopupMenuItem::new(t!("TableData.uuid_standard").to_string()).on_click({
                            let table = table_uuid.clone();
                            move |_, _window, cx| {
                                table.update(cx, |state, cx| {
                                    apply_value_to_selection(
                                        state,
                                        || Some(Uuid::new_v4().to_string()),
                                        cx,
                                    );
                                });
                            }
                        }),
                    )
                    .item(
                        PopupMenuItem::new(t!("TableData.uuid_simple").to_string()).on_click({
                            let table = table_uuid_simple.clone();
                            move |_, _window, cx| {
                                table.update(cx, |state, cx| {
                                    apply_value_to_selection(
                                        state,
                                        || Some(Uuid::new_v4().simple().to_string()),
                                        cx,
                                    );
                                });
                            }
                        }),
                    )
            }
        });

        let copy_sql_menu = PopupMenu::build(window, cx, {
            let table_insert = table_insert.clone();
            let table_update = table_update.clone();
            let table_delete = table_delete.clone();
            let table_in = table_in.clone();
            move |submenu, _window, _cx| {
                submenu
                    .item(PopupMenuItem::new("CSV").on_click({
                        let t = table_csv.clone();
                        move |_, window, cx| {
                            copy_with_format(&t, CopyFormat::Csv, window, cx);
                        }
                    }))
                    .item(PopupMenuItem::new("JSON").on_click({
                        let t = table_json.clone();
                        move |_, window, cx| {
                            copy_with_format(&t, CopyFormat::Json, window, cx);
                        }
                    }))
                    .item(PopupMenuItem::new("Markdown").on_click({
                        let t = table_md.clone();
                        move |_, window, cx| {
                            copy_with_format(&t, CopyFormat::Markdown, window, cx);
                        }
                    }))
                    .separator()
                    .item(PopupMenuItem::new("INSERT").on_click({
                        let t = table_insert.clone();
                        move |_, window, cx| {
                            copy_with_format(&t, CopyFormat::SqlInsert, window, cx);
                        }
                    }))
                    .item(PopupMenuItem::new("UPDATE").on_click({
                        let t = table_update.clone();
                        move |_, window, cx| {
                            copy_with_format(&t, CopyFormat::SqlUpdate, window, cx);
                        }
                    }))
                    .item(PopupMenuItem::new("DELETE").on_click({
                        let t = table_delete.clone();
                        move |_, window, cx| {
                            copy_with_format(&t, CopyFormat::SqlDelete, window, cx);
                        }
                    }))
                    .item(
                        PopupMenuItem::new(t!("TableData.sql_in_clause").to_string()).on_click({
                            let t = table_in.clone();
                            move |_, window, cx| {
                                copy_with_format(&t, CopyFormat::SqlIn, window, cx);
                            }
                        }),
                    )
            }
        });

        let menu = crate::extension_targets::result_menu(menu, data_grid.clone(), row_ix, cx);
        menu.item(
            PopupMenuItem::new(t!("TableData.set_empty_string").to_string())
                .disabled(edit_disabled)
                .on_click({
                    let table = table_empty.clone();
                    move |_, _window, cx| {
                        table.update(cx, |state, cx| {
                            apply_value_to_selection(state, || Some(String::new()), cx);
                        });
                    }
                }),
        )
        .item(
            PopupMenuItem::new(t!("TableData.set_null").to_string())
                .disabled(edit_disabled)
                .on_click({
                    let table = table_null.clone();
                    move |_, _window, cx| {
                        table.update(cx, |state, cx| {
                            apply_value_to_selection(state, || None, cx);
                        });
                    }
                }),
        )
        .item(
            PopupMenuItem::submenu(t!("TableData.generate_uuid").to_string(), uuid_menu)
                .disabled(edit_disabled),
        )
        .item(
            PopupMenuItem::new(t!("TableData.edit_in_cell_editor").to_string())
                .disabled(edit_disabled)
                .on_click({
                    let data_grid = data_grid.clone();
                    move |_, window, cx| {
                        let Some(data_grid) = data_grid.clone() else {
                            window.push_notification(
                                t!("TableData.open_cell_editor_failed").to_string(),
                                cx,
                            );
                            return;
                        };
                        if let Err(error) = data_grid.update(cx, |grid, cx| {
                            grid.open_large_text_editor(window, cx);
                        }) {
                            tracing::error!("Failed to open cell editor: {}", error);
                            window.push_notification(
                                t!("TableData.open_cell_editor_failed").to_string(),
                                cx,
                            );
                        }
                    }
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("TableData.clone_row").to_string())
                .disabled(edit_disabled)
                .on_click({
                    let table = table_clone_row.clone();
                    move |_, window, cx| {
                        let cloned = table.update(cx, |state, cx| {
                            // `clone_row` 返回的是显示行号，直接拿去滚动。
                            let new_row_ix = state.delegate_mut().clone_row(row_ix);
                            if let Some(new_row_ix) = new_row_ix {
                                state.scroll_to_row(new_row_ix, cx);
                                state.refresh(cx);
                                true
                            } else {
                                false
                            }
                        });
                        if !cloned {
                            window.push_notification(
                                t!("TableData.clone_row_failed").to_string(),
                                cx,
                            );
                        }
                    }
                }),
        )
        .item(
            PopupMenuItem::new(t!("TableData.delete_record").to_string())
                .disabled(edit_disabled)
                .on_click({
                    let table = table_delete.clone();
                    move |_, window, cx| {
                        table.update(cx, |state, cx| {
                            let row_indices = context_delete_row_indices(state.selection(), row_ix);
                            if row_indices.len() > 1 {
                                state.delete_rows(&row_indices, window, cx);
                            } else {
                                state.delete_row(row_ix, window, cx);
                            }
                        });
                    }
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("TableData.paste").to_string())
                .disabled(edit_disabled)
                .on_click({
                    let table = table_paste.clone();
                    move |_, window, cx| {
                        table.update(cx, |state, cx| {
                            paste_from_clipboard(state, window, cx);
                        });
                    }
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("TableData.copy").to_string()).on_click({
                let t = table_tsv.clone();
                move |_, window, cx| {
                    copy_with_format(&t, CopyFormat::Tsv, window, cx);
                }
            }),
        )
        .item(
            PopupMenuItem::new(t!("TableData.copy_column_name").to_string()).on_click({
                let table = table_copy_columns.clone();
                move |_, window, cx| {
                    table.update(cx, |state, cx| {
                        let mut columns = state.get_selection_columns(cx);
                        if columns.is_empty() {
                            if let Some((_, col_ix)) =
                                state.selection().active.or(state.selected_cell())
                            {
                                let row_number_offset = if state.delegate().row_number_enabled(cx) {
                                    1
                                } else {
                                    0
                                };
                                if let Some(delegate_col) = col_ix.checked_sub(row_number_offset) {
                                    columns
                                        .push(state.delegate().get_column_name(delegate_col, cx));
                                }
                            }
                        }

                        if columns.is_empty() {
                            window.push_notification(
                                Notification::warning(t!("TableData.select_cell").to_string()),
                                cx,
                            );
                            return;
                        }

                        let text = columns
                            .iter()
                            .map(|name| name.as_ref())
                            .collect::<Vec<_>>()
                            .join("\t");
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        window.push_notification(
                            Notification::success(t!("TableData.copy_success").to_string()),
                            cx,
                        );
                    });
                }
            }),
        )
        .separator()
        .item(PopupMenuItem::submenu(
            t!("TableData.copy_as").to_string(),
            copy_sql_menu,
        ))
        .separator()
        .item(
            PopupMenuItem::new(t!("TableData.save_data_as").to_string()).on_click({
                let data_grid = data_grid.clone();
                move |_, window, cx| {
                    let Some(data_grid) = data_grid.clone() else {
                        window
                            .push_notification(t!("TableData.export_data_failed").to_string(), cx);
                        return;
                    };
                    if let Err(error) = data_grid.update(cx, |grid, cx| {
                        grid.open_export_view(window, cx);
                    }) {
                        tracing::error!("Failed to open export view: {}", error);
                        window
                            .push_notification(t!("TableData.export_data_failed").to_string(), cx);
                    }
                }
            }),
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("TableData.refresh").to_string()).on_click({
                let data_grid = data_grid.clone();
                move |_, window, cx| {
                    let Some(data_grid) = data_grid.clone() else {
                        window
                            .push_notification(t!("TableData.refresh_data_failed").to_string(), cx);
                        return;
                    };
                    if let Err(error) = data_grid.update(cx, |grid, cx| {
                        grid.refresh_data(cx);
                    }) {
                        tracing::error!("Failed to refresh data grid: {}", error);
                        window
                            .push_notification(t!("TableData.refresh_data_failed").to_string(), cx);
                    }
                }
            }),
        )
    }

    fn render_td(
        &mut self,
        row: usize,
        col: usize,
        _window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) -> impl IntoElement {
        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row);
        let Some(col) = self.original_column_index(col) else {
            return div().into_any_element();
        };

        let value = self
            .rows
            .get(actual_row)
            .and_then(|r| r.get(col))
            .cloned()
            .unwrap_or(None);

        let font = self.preview_font(cx);

        if !self.modified_cells.contains(&(actual_row, col))
            && let Some(bytes) = self.current_binary_arc(actual_row, col)
        {
            let byte_len = bytes.len();
            let image_format = binary_cell_image_format(bytes.as_slice());
            let data_grid = self.data_grid.clone();
            let column_name = self
                .columns
                .get(col)
                .map(|column| column.name.to_string())
                .unwrap_or_else(|| "column".to_string());
            let file_name = binary_download_file_name(&column_name, actual_row);
            let preview_title = format!("{} · {}", column_name, actual_row + 1);

            return h_flex()
                .id(SharedString::from(format!(
                    "binary-cell-{actual_row}-{col}"
                )))
                .group("binary-cell")
                .font(font)
                .size_full()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(t!("TableData.binary_value", size = byte_len).to_string()),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_0p5()
                        .opacity(0.)
                        .group_hover("binary-cell", |this| this.opacity(1.))
                        .when_some(image_format, |this, format| {
                            let data_grid = data_grid.clone();
                            let bytes = bytes.clone();
                            let preview_title = preview_title.clone();
                            this.child(
                                Button::new(SharedString::from(format!(
                                    "preview-binary-image-{actual_row}-{col}"
                                )))
                                .icon(IconName::Maximize)
                                .ghost()
                                .with_size(Size::Small)
                                .tooltip(t!("TableData.preview_binary_image").to_string())
                                .on_click(
                                    move |_, window, cx| {
                                        if let Some(data_grid) = data_grid.clone() {
                                            let bytes = bytes.clone();
                                            let preview_title = preview_title.clone();
                                            let _ = data_grid.update(cx, |grid, cx| {
                                                grid.show_binary_image_preview(
                                                    bytes,
                                                    format,
                                                    preview_title,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    },
                                ),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(format!(
                                "copy-binary-{actual_row}-{col}"
                            )))
                            .icon(IconName::Copy)
                            .ghost()
                            .with_size(Size::Small)
                            .tooltip(t!("TableData.copy_binary_base64").to_string())
                            .on_click({
                                let bytes = bytes.clone();
                                move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        binary_cell_copy_text(bytes.as_slice()),
                                    ));
                                }
                            }),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "download-binary-{actual_row}-{col}"
                            )))
                            .icon(IconName::ArrowDown)
                            .ghost()
                            .with_size(Size::Small)
                            .tooltip(t!("TableData.download_binary").to_string())
                            .on_click(move |_, _, cx| {
                                if let Some(data_grid) = data_grid.clone() {
                                    let bytes = bytes.clone();
                                    let file_name = file_name.clone();
                                    let _ = data_grid.update(cx, |grid, cx| {
                                        grid.download_binary_value(
                                            bytes.as_ref().clone(),
                                            file_name,
                                            cx,
                                        );
                                    });
                                }
                            }),
                        ),
                )
                .into_any_element();
        }

        match value {
            None => div()
                .font(font.clone())
                .text_color(cx.theme().muted_foreground.opacity(0.5))
                .italic()
                .child("NULL")
                .into_any_element(),
            Some(s) => div()
                .font(font)
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(s)
                .into_any_element(),
        }
    }

    fn cell_font(&mut self, cx: &mut Context<EditTableState<Self>>) -> Option<Font> {
        Some(self.preview_font(cx))
    }

    fn loading(&self, _cx: &App) -> bool {
        self.loading
    }

    fn build_input(
        &self,
        row_ix: usize,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) -> Option<(CellEditor, Vec<Subscription>)> {
        // If not editable, return None to disable editing
        if !self.editable {
            return None;
        }

        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row_ix);
        let Some(col_ix) = self.original_column_index(col_ix) else {
            return None;
        };

        if self.is_deleted_row(actual_row) {
            return None;
        }
        // NULL 值编辑时显示为空
        let edit_value = self.editable_cell_text(actual_row, col_ix);

        // 根据字段类型创建不同配置的输入组件
        let field_type = self.get_field_type(col_ix);

        match field_type {
            FieldType::Date => {
                let input = cx.new(|cx| {
                    let mut state = InputState::new(window, cx);
                    state.set_value(edit_value.clone(), window, cx);
                    state.focus(window, cx);
                    state
                });

                let picker = cx.new(|cx| {
                    let mut state = DatePickerState::new(window, cx).date_format("%Y-%m-%d");
                    if let Ok(date) = chrono::NaiveDate::parse_from_str(&edit_value, "%Y-%m-%d") {
                        state.set_date(date, window, cx);
                    } else if !edit_value.is_empty() {
                        tracing::warn!("Failed to parse date value: '{}'", edit_value);
                        state.set_date(chrono::Local::now().date_naive(), window, cx);
                    }
                    state.set_open(true, cx);
                    state
                });

                let input_subscription = {
                    let input_handle = input.clone();
                    let picker_handle = picker.clone();
                    cx.subscribe_in(
                        &input,
                        window,
                        move |table, _, evt: &InputEvent, window, cx| match evt {
                            InputEvent::Change => {
                                let text = input_handle.read(cx).text().to_string();
                                let trimmed = text.trim();
                                if trimmed.is_empty() {
                                    picker_handle.update(cx, |state, cx| {
                                        state.set_date(Date::Single(None), window, cx);
                                    });
                                    return;
                                }
                                if let Ok(date) =
                                    chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
                                {
                                    picker_handle.update(cx, |state, cx| {
                                        state.set_date(date, window, cx);
                                    });
                                }
                            }
                            InputEvent::PressEnter { .. } => {
                                table.commit_cell_edit(window, cx);
                            }
                            _ => {}
                        },
                    )
                };

                let picker_subscription = {
                    let input_handle = input.clone();
                    cx.subscribe_in(
                        &picker,
                        window,
                        move |_, _, evt: &DatePickerEvent, window, cx| match evt {
                            DatePickerEvent::Change(date) => {
                                let new_value = date
                                    .format("%Y-%m-%d")
                                    .map(|value| value.to_string())
                                    .unwrap_or_default();
                                input_handle.update(cx, |state, cx| {
                                    state.set_value(new_value, window, cx);
                                    state.focus(window, cx);
                                });
                            }
                        },
                    )
                };

                Some((
                    CellEditor::DatePickerInput { input, picker },
                    vec![input_subscription, picker_subscription],
                ))
            }
            FieldType::DateTime => {
                let edit_value_trimmed = edit_value.trim().to_string();
                let input = cx.new(|cx| {
                    let mut state = InputState::new(window, cx);
                    state.set_value(edit_value.clone(), window, cx);
                    state.focus(window, cx);
                    state
                });

                let picker = cx.new(|cx| {
                    let mut state =
                        DateTimePickerState::new(window, cx).datetime_format("%Y-%m-%d %H:%M:%S");
                    let datetime = chrono::NaiveDateTime::parse_from_str(
                        &edit_value_trimmed,
                        "%Y-%m-%d %H:%M:%S",
                    )
                    .or_else(|_| {
                        chrono::NaiveDateTime::parse_from_str(
                            &edit_value_trimmed,
                            "%Y-%m-%dT%H:%M:%S",
                        )
                    })
                    .or_else(|_| {
                        chrono::NaiveDateTime::parse_from_str(
                            &edit_value_trimmed,
                            "%Y-%m-%d %H:%M:%S%.f",
                        )
                    })
                    .or_else(|_| {
                        chrono::NaiveDateTime::parse_from_str(
                            &edit_value_trimmed,
                            "%Y-%m-%dT%H:%M:%S%.f",
                        )
                    })
                    .or_else(|_| {
                        chrono::NaiveDateTime::parse_from_str(
                            &edit_value_trimmed,
                            "%Y/%m/%d %H:%M:%S",
                        )
                    })
                    .ok();

                    if let Some(dt) = datetime {
                        state.set_datetime(Some(dt), window, cx);
                    } else if !edit_value_trimmed.is_empty() {
                        tracing::warn!("Failed to parse datetime value: '{}'", edit_value_trimmed);
                        state.set_datetime(Some(chrono::Local::now().naive_local()), window, cx);
                    }
                    state.set_open(true, window, cx);
                    state
                });

                let input_subscription = {
                    let input_handle = input.clone();
                    let picker_handle = picker.clone();
                    cx.subscribe_in(
                        &input,
                        window,
                        move |table, _, evt: &InputEvent, window, cx| match evt {
                            InputEvent::Change => {
                                let text = input_handle.read(cx).text().to_string();
                                let trimmed = text.trim();
                                if trimmed.is_empty() {
                                    picker_handle.update(cx, |state, cx| {
                                        state.set_datetime(None, window, cx);
                                    });
                                    return;
                                }
                                let datetime = chrono::NaiveDateTime::parse_from_str(
                                    trimmed,
                                    "%Y-%m-%d %H:%M:%S",
                                )
                                .or_else(|_| {
                                    chrono::NaiveDateTime::parse_from_str(
                                        trimmed,
                                        "%Y-%m-%dT%H:%M:%S",
                                    )
                                })
                                .or_else(|_| {
                                    chrono::NaiveDateTime::parse_from_str(
                                        trimmed,
                                        "%Y-%m-%d %H:%M:%S%.f",
                                    )
                                })
                                .or_else(|_| {
                                    chrono::NaiveDateTime::parse_from_str(
                                        trimmed,
                                        "%Y-%m-%dT%H:%M:%S%.f",
                                    )
                                })
                                .or_else(|_| {
                                    chrono::NaiveDateTime::parse_from_str(
                                        trimmed,
                                        "%Y/%m/%d %H:%M:%S",
                                    )
                                })
                                .ok();
                                if let Some(dt) = datetime {
                                    picker_handle.update(cx, |state, cx| {
                                        state.set_datetime(Some(dt), window, cx);
                                    });
                                }
                            }
                            InputEvent::PressEnter { .. } => {
                                table.commit_cell_edit(window, cx);
                            }
                            _ => {}
                        },
                    )
                };

                let picker_subscription = {
                    let input_handle = input.clone();
                    cx.subscribe_in(
                        &picker,
                        window,
                        move |_, _, evt: &DateTimePickerEvent, window, cx| match evt {
                            DateTimePickerEvent::Change(datetime) => {
                                let new_value = datetime
                                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                    .unwrap_or_default();
                                input_handle.update(cx, |state, cx| {
                                    state.set_value(new_value, window, cx);
                                    state.focus(window, cx);
                                });
                            }
                        },
                    )
                };

                Some((
                    CellEditor::DateTimePickerInput { input, picker },
                    vec![input_subscription, picker_subscription],
                ))
            }
            FieldType::Time => {
                let edit_value_trimmed = edit_value.trim().to_string();
                let input = cx.new(|cx| {
                    let mut state = InputState::new(window, cx);

                    state.set_value(edit_value.clone(), window, cx);
                    state.focus(window, cx);
                    state
                });

                let picker = cx.new(|cx| {
                    let mut state = TimePickerState::new(window, cx).time_format("%H:%M:%S");
                    let time = chrono::NaiveTime::parse_from_str(&edit_value_trimmed, "%H:%M:%S")
                        .or_else(|_| {
                            chrono::NaiveTime::parse_from_str(&edit_value_trimmed, "%H:%M:%S%.f")
                        })
                        .or_else(|_| {
                            chrono::NaiveTime::parse_from_str(&edit_value_trimmed, "%H:%M")
                        })
                        .ok();

                    if let Some(t) = time {
                        state.set_time(Some(t), window, cx);
                    } else if !edit_value_trimmed.is_empty() {
                        tracing::warn!("Failed to parse time value: '{}'", edit_value_trimmed);
                        state.set_time(Some(chrono::Local::now().time()), window, cx);
                    }
                    state.set_open(true, window, cx);
                    state
                });

                let input_subscription = {
                    let input_handle = input.clone();
                    let picker_handle = picker.clone();
                    cx.subscribe_in(
                        &input,
                        window,
                        move |table, _, evt: &InputEvent, window, cx| match evt {
                            InputEvent::Change => {
                                let text = input_handle.read(cx).text().to_string();
                                let trimmed = text.trim();
                                if trimmed.is_empty() {
                                    picker_handle.update(cx, |state, cx| {
                                        state.set_time(None, window, cx);
                                    });
                                    return;
                                }
                                let time = chrono::NaiveTime::parse_from_str(trimmed, "%H:%M:%S")
                                    .or_else(|_| {
                                        chrono::NaiveTime::parse_from_str(trimmed, "%H:%M:%S%.f")
                                    })
                                    .or_else(|_| {
                                        chrono::NaiveTime::parse_from_str(trimmed, "%H:%M")
                                    })
                                    .ok();
                                if let Some(t) = time {
                                    picker_handle.update(cx, |state, cx| {
                                        state.set_time(Some(t), window, cx);
                                    });
                                }
                            }
                            InputEvent::PressEnter { .. } => {
                                table.commit_cell_edit(window, cx);
                            }
                            _ => {}
                        },
                    )
                };

                let picker_subscription = {
                    let input_handle = input.clone();
                    cx.subscribe_in(
                        &picker,
                        window,
                        move |_, _, evt: &TimePickerEvent, window, cx| match evt {
                            TimePickerEvent::Change(time) => {
                                let new_value = time
                                    .map(|t| t.format("%H:%M:%S").to_string())
                                    .unwrap_or_default();
                                input_handle.update(cx, |state, cx| {
                                    state.set_value(new_value, window, cx);
                                    state.focus(window, cx);
                                });
                            }
                        },
                    )
                };

                Some((
                    CellEditor::TimePickerInput { input, picker },
                    vec![input_subscription, picker_subscription],
                ))
            }
            FieldType::Text | FieldType::LongText | FieldType::Json | FieldType::Unknown => {
                let input = cx.new(|cx| {
                    let mut state = TextareaState::new(window, cx).submit_on_enter(true);
                    state.set_value(edit_value, window, cx);
                    state.focus(window, cx);
                    state
                });
                let input_subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |table, _, evt: &InputEvent, window, cx| match evt {
                        InputEvent::Blur | InputEvent::PressEnter { .. } => {
                            table.commit_cell_edit(window, cx);
                        }
                        _ => {}
                    },
                );

                Some((CellEditor::Textarea(input), vec![input_subscription]))
            }
            _ => {
                // 使用 Input 组件
                let input = cx.new(|cx| {
                    let mut state = match field_type {
                        FieldType::Integer | FieldType::Decimal => {
                            InputState::new(window, cx).mask_pattern(MaskPattern::number(None))
                        }
                        _ => InputState::new(window, cx),
                    };
                    state.set_value(edit_value, window, cx);
                    state.focus(window, cx);
                    state
                });

                let input_subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |table, _, evt: &InputEvent, window, cx| match evt {
                        InputEvent::Blur => {
                            tracing::debug!("Input blur event received, committing cell edit");
                            table.commit_cell_edit(window, cx);
                        }
                        InputEvent::PressEnter { .. } => {
                            table.commit_cell_edit(window, cx);
                        }
                        _ => {}
                    },
                );

                Some((CellEditor::Input(input), vec![input_subscription]))
            }
        }
    }

    fn on_cell_edited(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        new_value: String,
        _window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) -> bool {
        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row_ix);
        let Some(col_ix) = self.original_column_index(col_ix) else {
            return false;
        };
        let new_opt_value = self.edit_value(actual_row, col_ix, new_value.clone());

        tracing::debug!(
            "on_cell_edited: row={}, col={}, new_value='{}', new_opt_value={:?}",
            actual_row,
            col_ix,
            new_value,
            new_opt_value
        );

        // Check if cell is already modified
        if self.is_cell_modified(row_ix, col_ix, cx) {
            tracing::debug!(
                "on_cell_edited: cell is already modified, actual_row={}, col_ix={}",
                actual_row,
                col_ix
            );
            tracing::debug!(
                "on_cell_edited: original_rows.len()={}, is_new_row={}",
                self.original_rows.len(),
                self.is_new_row(actual_row)
            );

            // Check if user reverted to original value (only for existing rows, not new rows)
            if !self.is_new_row(actual_row) {
                if let Some(row) = self.original_rows.get(actual_row) {
                    if let Some(original_cell) = row.get(col_ix) {
                        tracing::debug!("on_cell_edited: original_cell={:?}", original_cell);
                        let matches_original = if self.is_binary_cell(actual_row, col_ix) {
                            self.binary_value_matches_original(actual_row, col_ix, &new_opt_value)
                        } else {
                            self.cell_values_equal(
                                actual_row,
                                col_ix,
                                original_cell,
                                &new_opt_value,
                            )
                        };
                        if matches_original {
                            tracing::debug!(
                                "on_cell_edited: user reverted to original value, clearing modification"
                            );
                            // User reverted to original value - clear modification markers
                            self.modified_cells
                                .retain(|&(r, c)| r != actual_row || c != col_ix);
                            self.cell_changes.remove(&(actual_row, col_ix));

                            // Update the cell value
                            if let Some(current_row) = self.rows.get_mut(actual_row) {
                                if let Some(cell) = current_row.get_mut(col_ix) {
                                    *cell = original_cell.clone();
                                }
                            }

                            // Check if row still has any modifications
                            let row_has_changes = (0..self.columns.len())
                                .any(|c| self.modified_cells.contains(&(actual_row, c)));

                            if !row_has_changes && !self.is_new_row(actual_row) {
                                self.row_status.insert(actual_row, RowStatus::Original);
                            }

                            return true; // Still need to refresh UI
                        }
                    }
                }
            }

            // Cell is modified and new value is different from original
            // Update the cell value
            let Some(current_value) = self
                .rows
                .get(actual_row)
                .and_then(|row| row.get(col_ix))
                .cloned()
            else {
                return false;
            };
            let matches_current = if self.is_binary_cell(actual_row, col_ix) {
                binary_edit_values_equal(&current_value, &new_opt_value)
            } else {
                self.cell_values_equal(actual_row, col_ix, &current_value, &new_opt_value)
            };
            if matches_current {
                // No actual change
                tracing::debug!("on_cell_edited: no actual change from current value");
                return false;
            }

            if let Some(current_row) = self.rows.get_mut(actual_row) {
                if let Some(cell) = current_row.get_mut(col_ix) {
                    tracing::debug!("on_cell_edited: current cell={:?}", cell);
                    let old_value = cell.clone();
                    *cell = new_opt_value.clone();
                    tracing::debug!(
                        "on_cell_edited: updated cell from {:?} to {:?}",
                        old_value,
                        new_opt_value
                    );

                    // Update cell_changes or new_rows depending on row type
                    if self.is_new_row(actual_row) {
                        // For new rows, update the new_rows data
                        if let Some(new_row_id) = self.find_new_row_id(actual_row) {
                            if let Some(new_row_data) = self.new_rows.get_mut(&new_row_id) {
                                if let Some(cell) = new_row_data.get_mut(col_ix) {
                                    tracing::debug!("on_cell_edited: updating new_rows data");
                                    *cell = new_opt_value.clone();
                                }
                            }
                        }
                    } else {
                        tracing::debug!(
                            "on_cell_edited: cell_changes.contains_key={}",
                            self.cell_changes.contains_key(&(actual_row, col_ix))
                        );
                        self.cell_changes
                            .entry((actual_row, col_ix))
                            .and_modify(|(_, new)| {
                                tracing::debug!(
                                    "on_cell_edited: updating cell_changes new value to {:?}",
                                    new_opt_value
                                );
                                *new = new_opt_value.clone()
                            })
                            .or_insert_with(|| {
                                tracing::debug!("on_cell_edited: inserting new cell_changes entry");
                                (old_value.clone(), new_opt_value.clone())
                            });
                    }
                }
            }

            return true;
        }

        tracing::debug!("on_cell_edited: cell is not modified yet (initial edit)");
        // Cell not yet modified - initial edit
        let Some(current_value) = self
            .rows
            .get(actual_row)
            .and_then(|row| row.get(col_ix))
            .cloned()
        else {
            return false;
        };
        let matches_current = if self.is_binary_cell(actual_row, col_ix) {
            self.binary_value_matches_original(actual_row, col_ix, &new_opt_value)
        } else {
            self.cell_values_equal(actual_row, col_ix, &current_value, &new_opt_value)
        };
        if matches_current {
            return false;
        }

        if let Some(row) = self.rows.get_mut(actual_row) {
            if let Some(cell) = row.get_mut(col_ix) {
                let old_value = cell.clone();
                *cell = new_opt_value.clone();

                // Mark cell as modified for UI (use actual row index)
                self.modified_cells.insert((actual_row, col_ix));

                // Track the change with old and new values
                // If this is a new row, we don't need to track cell changes
                if self.is_new_row(actual_row) {
                    // Just update the new_rows data
                    if let Some(new_row_id) = self.find_new_row_id(actual_row) {
                        if let Some(new_row_data) = self.new_rows.get_mut(&new_row_id) {
                            if let Some(cell) = new_row_data.get_mut(col_ix) {
                                *cell = new_opt_value;
                            }
                        }
                    }
                } else {
                    // For existing rows, track the cell change
                    // If we already have a change for this cell, keep the original old_value
                    self.cell_changes
                        .entry((actual_row, col_ix))
                        .and_modify(|(_, new)| *new = new_opt_value.clone())
                        .or_insert((old_value, new_opt_value));

                    // Update row status
                    self.row_status.insert(actual_row, RowStatus::Modified);
                }

                return true;
            }
        }
        false
    }

    fn is_cell_modified(&self, row_ix: usize, col_ix: usize, _cx: &App) -> bool {
        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row_ix);
        self.original_column_index(col_ix)
            .is_some_and(|ix| self.modified_cells.contains(&(actual_row, ix)))
    }

    fn is_row_deleted(&self, row_ix: usize, _cx: &App) -> bool {
        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row_ix);
        self.is_deleted_row(actual_row)
    }

    fn is_row_added(&self, row_ix: usize, _cx: &App) -> bool {
        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row_ix);
        self.is_new_row(actual_row)
    }

    fn on_row_added(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) -> usize {
        self.append_new_row()
    }

    fn on_row_deleted(
        &mut self,
        row_ix: usize,
        _window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) {
        self.delete_row_at_display_index(row_ix);
        cx.notify();
    }

    fn on_rows_deleted(
        &mut self,
        display_row_indices: &[usize],
        _window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) {
        self.delete_rows_at_display_indices(display_row_indices);
        cx.notify();
    }

    fn column_filter_enabled(&self, _cx: &App) -> bool {
        true
    }

    fn get_column_filter_values(&self, col_ix: usize, _cx: &App) -> Vec<FilterValue> {
        use std::collections::HashMap;

        let Some(col_ix) = self.original_column_index(col_ix) else {
            return Vec::new();
        };

        let mut value_counts: HashMap<FilterValueKey, usize> = HashMap::new();

        // 获取其他列的筛选条件（排除当前列）
        let other_filters: HashMap<usize, &HashSet<FilterValueKey>> = self
            .column_filters
            .iter()
            .filter(|(c, _)| **c != col_ix)
            .map(|(c, v)| (*c, v))
            .collect();

        for (_row_ix, row) in self.rows.iter().enumerate() {
            // 检查该行是否满足其他列的筛选条件
            let passes_other_filters = other_filters.iter().all(|(&other_col, selected_values)| {
                let cell_value = row
                    .get(other_col)
                    .cloned()
                    .flatten()
                    .map(FilterValueKey::Text)
                    .unwrap_or(FilterValueKey::Null);
                selected_values.contains(&cell_value)
            });

            if passes_other_filters {
                let value = row
                    .get(col_ix)
                    .cloned()
                    .flatten()
                    .map(FilterValueKey::Text)
                    .unwrap_or(FilterValueKey::Null);
                *value_counts.entry(value).or_insert(0) += 1;
            }
        }

        let mut result: Vec<_> = value_counts
            .into_iter()
            .map(|(value, count)| FilterValue::from_key(value, count))
            .collect();
        result.sort_by(|a, b| a.value.cmp(&b.value).then_with(|| a.key.cmp(&b.key)));
        result
    }

    fn is_column_filtered(&self, col_ix: usize, _cx: &App) -> bool {
        self.original_column_index(col_ix)
            .is_some_and(|ix| self.active_filter_columns.contains(&ix))
    }

    fn on_column_filter_changed(
        &mut self,
        col_ix: usize,
        selected_values: HashSet<FilterValueKey>,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) {
        if let Some(original_ix) = self.original_column_index(col_ix) {
            self.apply_filter(original_ix, selected_values);
        }
    }

    // ============================================================================
    // 多选和复制粘贴实现
    // ============================================================================

    fn on_column_filter_cleared(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) {
        if let Some(original_ix) = self.original_column_index(col_ix) {
            self.clear_column_filter(original_ix);
        }
    }

    fn on_column_filter_committed(
        &mut self,
        filters: &HashMap<usize, HashSet<FilterValueKey>>,
        cx: &mut Context<EditTableState<Self>>,
    ) {
        // SqlResult 等没有数据网格的表格保持纯本地筛选。
        let Some(data_grid) = self.data_grid.clone() else {
            return;
        };

        // 面板记录的列索引是显示层索引，编译 SQL 必须换回原始列索引。
        let original_filters: HashMap<usize, HashSet<FilterValueKey>> = filters
            .iter()
            .filter_map(|(col_ix, values)| {
                self.original_column_index(*col_ix)
                    .map(|original_ix| (original_ix, values.clone()))
            })
            .collect();
        let where_clause = cx
            .global::<GlobalDbState>()
            .get_plugin(&self.database_type)
            .ok()
            .and_then(|plugin| {
                build_column_filter_where_clause(
                    plugin.as_ref(),
                    &self.columns,
                    &self.column_meta,
                    &original_filters,
                )
            });

        if let Err(error) = data_grid.update(cx, |grid, cx| {
            grid.set_column_filter_where(where_clause, cx);
        }) {
            tracing::error!("Failed to apply column filter: {}", error);
        }
    }

    fn multi_select_enabled(&self, _cx: &App) -> bool {
        true
    }

    fn find_in_table_enabled(&self, _cx: &App) -> bool {
        true
    }

    /// 二进制列画的是「大小描述」而不是原始字节，查找必须命中同一段
    /// 文本，否则用户在界面上看到的和搜到的会对不上。
    fn find_cell_text(&self, row_ix: usize, col_ix: usize, cx: &App) -> Option<String> {
        // col_ix 是显示层索引，内部数据结构一律用原始列索引。
        let original_col = self.original_column_index(col_ix)?;
        let actual_row = self.map_display_to_actual_row(row_ix);
        if let Some(bytes) = self.current_binary_arc(actual_row, original_col) {
            return Some(t!("TableData.binary_value", size = bytes.len()).to_string());
        }
        self.get_optional_cell_value(row_ix, col_ix, cx)
    }

    fn get_cell_value(&self, row_ix: usize, col_ix: usize, _cx: &App) -> String {
        // Map display row index to actual row index
        let actual_row = self.map_display_to_actual_row(row_ix);
        let Some(col_ix) = self.original_column_index(col_ix) else {
            return String::new();
        };

        if self.modified_cells.contains(&(actual_row, col_ix)) {
            return self
                .rows
                .get(actual_row)
                .and_then(|r| r.get(col_ix))
                .and_then(|opt| opt.clone())
                .unwrap_or_else(|| "NULL".to_string());
        }

        if let Some(bytes) = self.current_binary_bytes(actual_row, col_ix) {
            return binary_cell_copy_text(bytes);
        }

        self.rows
            .get(actual_row)
            .and_then(|r| r.get(col_ix))
            .and_then(|opt| opt.clone())
            .unwrap_or_else(|| "NULL".to_string())
    }

    fn get_optional_cell_value(&self, row_ix: usize, col_ix: usize, _cx: &App) -> Option<String> {
        let actual_row = self.map_display_to_actual_row(row_ix);
        let col_ix = self.original_column_index(col_ix)?;

        if self.modified_cells.contains(&(actual_row, col_ix)) {
            return self
                .rows
                .get(actual_row)
                .and_then(|row| row.get(col_ix))
                .cloned()
                .flatten();
        }

        if let Some(bytes) = self.current_binary_bytes(actual_row, col_ix) {
            return Some(binary_cell_copy_text(bytes));
        }

        self.rows
            .get(actual_row)
            .and_then(|row| row.get(col_ix))
            .cloned()
            .flatten()
    }

    fn set_cell_values(
        &mut self,
        changes: Vec<(usize, usize, String)>,
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) -> bool {
        if !self.editable {
            return false;
        }

        for (row_ix, col_ix, value) in changes {
            // Map display row index to actual row index
            let actual_row = self.map_display_to_actual_row(row_ix);
            let Some(col_ix) = self.original_column_index(col_ix) else {
                continue;
            };

            // Skip if row is deleted
            if self.is_deleted_row(actual_row) {
                continue;
            }

            // Skip if out of bounds
            if actual_row >= self.rows.len() || col_ix >= self.columns.len() {
                continue;
            }

            // 使用现有的 record_cell_change 方法
            self.record_cell_change(actual_row, col_ix, value);
        }

        true
    }

    fn on_copy(
        &mut self,
        data: Vec<Vec<Option<String>>>,
        window: &mut Window,
        cx: &mut Context<EditTableState<Self>>,
    ) {
        tracing::debug!("Copied {} rows of data", data.len());
        window.push_notification(
            Notification::success(t!("TableData.copy_success").to_string()),
            cx,
        );
    }

    fn on_paste(
        &mut self,
        data: Vec<Vec<String>>,
        start: (usize, usize),
        _window: &mut Window,
        _cx: &mut Context<EditTableState<Self>>,
    ) {
        tracing::debug!(
            "Pasted {} rows starting at ({}, {})",
            data.len(),
            start.0,
            start.1
        );
    }
}

fn binary_cell_copy_text(bytes: &[u8]) -> String {
    format_binary_input(bytes)
}

fn binary_edit_values_equal(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => match (parse_binary_input(a), parse_binary_input(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        },
        _ => false,
    }
}

fn binary_download_file_name(column_name: &str, zero_based_row: usize) -> String {
    let mut sanitized = String::with_capacity(column_name.len());
    let mut previous_separator = false;
    for character in column_name.trim().chars() {
        let safe = character.is_ascii_alphanumeric() || matches!(character, '-' | '_');
        if safe {
            sanitized.push(character);
            previous_separator = false;
        } else if !previous_separator && !sanitized.is_empty() {
            sanitized.push('-');
            previous_separator = true;
        }
    }
    let sanitized = sanitized.trim_matches('-');
    let column = if sanitized.is_empty() {
        "column"
    } else {
        sanitized
    };
    format!("database-{column}-row-{}.bin", zero_based_row + 1)
}

fn binary_cell_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => Some(ImageFormat::Png),
        image::ImageFormat::Jpeg => Some(ImageFormat::Jpeg),
        image::ImageFormat::WebP => Some(ImageFormat::Webp),
        image::ImageFormat::Gif => Some(ImageFormat::Gif),
        image::ImageFormat::Bmp => Some(ImageFormat::Bmp),
        image::ImageFormat::Tiff => Some(ImageFormat::Tiff),
        image::ImageFormat::Ico => Some(ImageFormat::Ico),
        image::ImageFormat::Pnm => Some(ImageFormat::Pnm),
        _ => None,
    }
}

impl EditorTableDelegate {
    /// 获取表格元数据（用于生成 SQL 语句）
    pub fn get_table_metadata(&self) -> TableMetadata {
        TableMetadata {
            table_name: self.table_name.clone(),
            column_names: self.columns.iter().map(|c| c.name.clone()).collect(),
            column_meta: (0..self.columns.len())
                .map(|index| self.column_meta.get(index).cloned())
                .collect(),
            primary_key_indices: self.primary_key_indices.clone(),
        }
    }

    /// Find the new_row_id for a given row index
    fn find_new_row_id(&self, row_ix: usize) -> Option<usize> {
        self.row_index_map
            .get(&row_ix)
            .copied()
            .filter(|&id| id >= 1_000_000)
    }

    /// Re-index rows after a deletion
    fn reindex_after_deletion(&mut self, deleted_ix: usize) {
        // Update row_index_map: shift all indices after deleted_ix
        let mut new_map = HashMap::new();
        for (&row_ix, &original_ix) in &self.row_index_map {
            if row_ix > deleted_ix {
                new_map.insert(row_ix - 1, original_ix);
            } else if row_ix < deleted_ix {
                new_map.insert(row_ix, original_ix);
            }
            // Skip the deleted row
        }
        self.row_index_map = new_map;

        // Update row_status
        let mut new_status = HashMap::new();
        for (&row_ix, &status) in &self.row_status {
            if row_ix > deleted_ix {
                new_status.insert(row_ix - 1, status);
            } else if row_ix < deleted_ix {
                new_status.insert(row_ix, status);
            }
        }
        self.row_status = new_status;

        // Update cell_changes
        let mut new_changes = HashMap::new();
        for (&(row_ix, col_ix), change) in &self.cell_changes {
            if row_ix > deleted_ix {
                new_changes.insert((row_ix - 1, col_ix), change.clone());
            } else if row_ix < deleted_ix {
                new_changes.insert((row_ix, col_ix), change.clone());
            }
        }
        self.cell_changes = new_changes;

        // Update modified_cells
        let mut new_modified = HashSet::new();
        for &(row_ix, col_ix) in &self.modified_cells {
            if row_ix > deleted_ix {
                new_modified.insert((row_ix - 1, col_ix));
            } else if row_ix < deleted_ix {
                new_modified.insert((row_ix, col_ix));
            }
        }
        self.modified_cells = new_modified;

        let mut new_binary_cells = HashMap::new();
        for (&(row_ix, col_ix), bytes) in &self.binary_cells {
            if row_ix > deleted_ix {
                new_binary_cells.insert((row_ix - 1, col_ix), bytes.clone());
            } else if row_ix < deleted_ix {
                new_binary_cells.insert((row_ix, col_ix), bytes.clone());
            }
        }
        self.binary_cells = new_binary_cells;

        // 行索引已重排,typed batch 不再与 `rows` 对齐,回退到 binary_cells/rows。
        self.typed_batch = None;
    }

    // ============================================================================
    // SQL 语句生成方法
    // ============================================================================

    /// 获取选中行的数据
    ///
    /// # Arguments
    /// * `row_indices` - 行索引列表
    ///
    /// # Returns
    /// 选中行的数据
    pub fn get_rows_data(&self, row_indices: &[usize]) -> Vec<Vec<Option<String>>> {
        row_indices
            .iter()
            .filter_map(|&row_ix| self.rows.get(row_ix).cloned())
            .collect()
    }

    fn get_typed_cell(
        &self,
        row_ix: usize,
        col_ix: usize,
    ) -> Result<Option<TableCellValue>, BinaryInputError> {
        let Some(value) = self.rows.get(row_ix).and_then(|row| row.get(col_ix)) else {
            return Ok(None);
        };

        if self.modified_cells.contains(&(row_ix, col_ix)) {
            return match value {
                None => Ok(Some(TableCellValue::Null)),
                Some(value) if self.is_binary_aware_cell(row_ix, col_ix) => {
                    parse_binary_input(value)
                        .map(TableCellValue::Binary)
                        .map(Some)
                }
                Some(value) => Ok(Some(TableCellValue::Text(value.clone()))),
            };
        }

        if let Some(value) = self.typed_cell_value(row_ix, col_ix) {
            return Ok(Some(value));
        }

        if let Some(bytes) = self.binary_cells.get(&(row_ix, col_ix)) {
            return Ok(Some(TableCellValue::Binary(bytes.as_ref().clone())));
        }

        Ok(Some(match value {
            Some(value) => TableCellValue::Text(value.clone()),
            None => TableCellValue::Null,
        }))
    }

    /// 获取当前行的强类型数据。`row_indices` 使用实际行坐标，而不是过滤后的展示坐标。
    pub fn get_typed_rows_data(
        &self,
        row_indices: &[usize],
    ) -> Result<Vec<Vec<TableCellValue>>, BinaryInputError> {
        row_indices
            .iter()
            .filter_map(|&row_ix| {
                self.rows.get(row_ix).map(|row| {
                    (0..row.len())
                        .map(|col_ix| {
                            self.get_typed_cell(row_ix, col_ix)
                                .map(|value| value.expect("row and column were validated"))
                        })
                        .collect()
                })
            })
            .collect()
    }

    /// 获取原始行数据（用于生成 WHERE 子句）
    pub fn get_original_rows_data(&self, row_indices: &[usize]) -> Vec<Vec<Option<String>>> {
        row_indices
            .iter()
            .filter_map(|&row_ix| {
                // 尝试获取原始数据
                self.row_index_map
                    .get(&row_ix)
                    .and_then(|&original_ix| {
                        if original_ix < 1_000_000 {
                            self.original_rows.get(original_ix).cloned()
                        } else {
                            // 新行没有原始数据，使用当前数据
                            self.rows.get(row_ix).cloned()
                        }
                    })
                    .or_else(|| self.rows.get(row_ix).cloned())
            })
            .collect()
    }

    /// 获取原始行的强类型数据（用于生成 UPDATE/DELETE 的 WHERE 子句）。
    pub fn get_typed_original_rows_data(
        &self,
        row_indices: &[usize],
    ) -> Result<Vec<Vec<TableCellValue>>, BinaryInputError> {
        let mut result = Vec::new();
        for &row_ix in row_indices {
            if let Some(original_ix) = self.original_row_index(row_ix) {
                if let Some(row) = self.original_rows.get(original_ix) {
                    result.push(
                        row.iter()
                            .enumerate()
                            .map(|(col_ix, value)| {
                                if let Some(bytes) =
                                    self.original_binary_cells.get(&(original_ix, col_ix))
                                {
                                    TableCellValue::Binary(bytes.as_ref().clone())
                                } else {
                                    TableCellValue::from(value.clone())
                                }
                            })
                            .collect(),
                    );
                }
            } else if let Some(row) = self.rows.get(row_ix) {
                let mut typed_row = Vec::with_capacity(row.len());
                for col_ix in 0..row.len() {
                    typed_row.push(
                        self.get_typed_cell(row_ix, col_ix)?
                            .expect("row and column were validated"),
                    );
                }
                result.push(typed_row);
            }
        }
        Ok(result)
    }

    /// 获取字符串兼容行及与返回行局部坐标对齐的二进制 sidecar。
    pub fn get_rows_with_binary_cells(
        &self,
        row_indices: &[usize],
    ) -> Result<(Vec<Vec<Option<String>>>, Vec<BinaryCell>), BinaryInputError> {
        let typed_rows = self.get_typed_rows_data(row_indices)?;
        let mut rows = Vec::with_capacity(typed_rows.len());
        let mut binary_cells = Vec::new();

        for (row_index, typed_row) in typed_rows.into_iter().enumerate() {
            let mut row = Vec::with_capacity(typed_row.len());
            for (column_index, value) in typed_row.into_iter().enumerate() {
                match value {
                    TableCellValue::Null => row.push(None),
                    TableCellValue::Text(value) => row.push(Some(value)),
                    TableCellValue::Binary(bytes) => {
                        row.push(Some(format_binary_input(&bytes)));
                        binary_cells.push(BinaryCell {
                            row_index,
                            column_index,
                            bytes,
                        });
                    }
                }
            }
            rows.push(row);
        }

        Ok((rows, binary_cells))
    }

    /// 获取数据库类型
    pub fn database_type(&self) -> DatabaseType {
        self.database_type.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EditorTableDelegate, RowStatus, VerticalCellValue, VerticalRowField, binary_cell_copy_text,
        binary_cell_image_format, binary_download_file_name, binary_edit_values_equal,
        context_delete_row_indices, header_comment_line, normalize_sort_identifier,
        parse_primary_order_by_clause,
    };
    use db::{ColumnInfo, FieldType, TableCellValue, binary_value::parse_binary_input};
    use gpui::SharedString;
    use one_core::storage::DatabaseType;
    use one_ui::edit_table::{Column, ColumnSort, FilterValueKey, TableSelection};
    use std::collections::{HashMap, HashSet};

    fn test_delegate(rows: Vec<Vec<Option<String>>>) -> EditorTableDelegate {
        let row_count = rows.len();
        EditorTableDelegate {
            columns: vec![Column::new("id", "id"), Column::new("name", "name")],
            column_meta: Vec::<ColumnInfo>::new(),
            original_rows: rows.clone(),
            rows,
            rowids: Vec::new(),
            original_rowids: Vec::new(),
            row_status: HashMap::new(),
            cell_changes: HashMap::new(),
            modified_cells: HashSet::new(),
            deleted_original_rows: HashSet::new(),
            row_index_map: (0..row_count).map(|i| (i, i)).collect(),
            next_new_row_id: 1_000_000,
            new_rows: HashMap::new(),
            active_filter_columns: HashSet::new(),
            filtered_row_indices: None,
            column_filters: HashMap::new(),
            column_order: Vec::new(),
            hidden_columns: HashSet::new(),
            editable: true,
            loading: false,
            saving: false,
            database_type: DatabaseType::MySQL,
            table_name: SharedString::default(),
            primary_key_indices: Vec::new(),
            data_grid: None,
            binary_cells: HashMap::new(),
            original_binary_cells: HashMap::new(),
            typed_batch: None,
            preview_font_cache: None,
        }
    }

    fn set_binary_cell(
        delegate: &mut EditorTableDelegate,
        row_ix: usize,
        col_ix: usize,
        bytes: Vec<u8>,
    ) {
        let bytes = std::sync::Arc::new(bytes);
        delegate
            .binary_cells
            .insert((row_ix, col_ix), bytes.clone());
        delegate
            .original_binary_cells
            .insert((row_ix, col_ix), bytes);
    }

    #[test]
    fn header_comment_line_needs_both_the_switch_and_a_non_empty_comment() {
        let comment = "订单号，全局唯一".to_string();

        assert_eq!(None, header_comment_line(None, true));
        assert_eq!(
            None,
            header_comment_line(Some(&"".to_string()), true),
            "空注释不能占掉一行列头高度"
        );
        assert_eq!(
            None,
            header_comment_line(Some(&"   \n\t ".to_string()), true),
            "只有空白字符的注释视为空"
        );
        assert_eq!(
            None,
            header_comment_line(Some(&comment), false),
            "开关关闭时保持单行列头"
        );
        assert_eq!(
            Some(SharedString::from("订单号，全局唯一")),
            header_comment_line(Some(&comment), true)
        );
    }

    #[test]
    fn header_comment_line_flattens_newlines_into_one_line() {
        // 驱动返回的注释可能带换行/制表符，列头只允许一行。
        assert_eq!(
            Some(SharedString::from("创建时间 UTC 秒级")),
            header_comment_line(Some(&"创建时间\n\tUTC   秒级".to_string()), true)
        );
    }

    /// 注释行必须自己承担「单行 + 溢出省略」，且不能反过来把 tooltip 挤掉。
    #[test]
    fn the_header_renders_a_truncated_comment_line_below_the_column_name() {
        let source = include_str!("results_delegate.rs").replace("\r\n", "\n");
        let implementation = source
            .split_once("\n#[cfg(test)]\nmod tests {")
            .expect("tests 模块起始标记")
            .0;
        let render_th = slice_function(implementation, "fn render_th(");

        assert!(
            render_th.contains("header_comment_line("),
            "列头必须按开关决定是否渲染注释行"
        );
        assert!(
            render_th.contains("text_ellipsis()") && render_th.contains("overflow_hidden()"),
            "注释行显示不开时要以省略号截断"
        );
        assert!(
            render_th.contains(".whitespace_nowrap()"),
            "注释行不允许换行"
        );
        assert!(
            render_th.contains(".tooltip("),
            "开启注释行后仍要保留悬停 tooltip"
        );
    }

    /// 真实布局回归：注释行必须落在字段名正下方、恰好一行高，且不超出所属列。
    ///
    /// `include_str!` 契约只能钉住样式类名链条，量不到位置与高度；空注释的列也不能
    /// 因为开关打开就凭空多出内容。
    #[gpui::test]
    fn the_comment_line_sits_below_the_column_name_in_a_real_table(cx: &mut gpui::TestAppContext) {
        use gpui::{
            AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled,
            VisualTestContext, Window, WindowOptions, div, px,
        };
        use gpui_component::Root;
        use one_ui::edit_table::{EditTable, EditTableState, TableKeybindings};

        /// 行高与列宽都固定，断言不跟着组件默认值漂移。
        const ROW_HEIGHT: u32 = 40;
        const COLUMN_WIDTH: f32 = 140.;

        struct CommentLayoutHost {
            table: Entity<EditTableState<EditorTableDelegate>>,
        }

        impl Render for CommentLayoutHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(EditTable::new(&self.table))
            }
        }

        fn column_meta(name: &str, comment: Option<String>) -> ColumnInfo {
            ColumnInfo {
                name: name.to_string(),
                data_type: "varchar".to_string(),
                is_nullable: true,
                is_primary_key: name == "id",
                default_value: None,
                comment,
                charset: None,
                collation: None,
                is_auto_increment: false,
            }
        }

        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string()), Some("a".to_string())],
            vec![Some("2".to_string()), Some("b".to_string())],
        ]);
        delegate.columns = vec![
            Column::new("id", "id").width(px(COLUMN_WIDTH)),
            Column::new("name", "name"),
        ];
        // 带换行与制表符的超长注释：真实布局里仍然只允许占一行。
        let long_comment = format!(
            "{}\n第二行\t带制表符",
            "订单号，业务侧全局唯一，跨库对账以此为准；".repeat(4)
        );
        delegate.column_meta = vec![
            column_meta("id", Some(long_comment)),
            column_meta("name", None),
        ];

        cx.update(gpui_component::init);
        cx.update(|cx| {
            // 字体等渲染参数取自 AppSettings，测试窗口需要自己注册。
            cx.set_global(one_core::settings::AppSettings::default());
            one_ui::init_table_display_settings(
                cx,
                one_ui::TableDisplaySettings::new(ROW_HEIGHT).with_column_comment(true),
            );
            one_ui::edit_table::init(cx, &TableKeybindings::default());
        });

        let window = cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let table = cx.new(|cx| EditTableState::new(delegate, window, cx));
                let host = cx.new(|_| CommentLayoutHost { table });
                cx.new(|cx| Root::new(host, window, cx))
            })
            .expect("open comment layout window")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let th = cx
            .debug_bounds("edit-table-col-0-th")
            .expect("第一列列头应完成布局");
        let name = cx
            .debug_bounds("edit-table-col-0-name")
            .expect("字段名应继续留在列头里");
        let comment = cx
            .debug_bounds("edit-table-col-0-comment")
            .expect("开关打开后注释行应出现在列头");

        assert_eq!(
            comment.size.height,
            px(one_ui::TableDisplaySettings::COMMENT_LINE_HEIGHT as f32),
            "注释行必须恰好一行高，换行会把列头撑成两行以上"
        );
        assert!(
            comment.top() > name.top(),
            "注释要在字段名正下方，实际 name.top={name} comment.top={comment}",
            name = name.top(),
            comment = comment.top()
        );
        assert!(comment.bottom() <= th.bottom(), "注释行不能超出所属列头");
        assert!(
            comment.size.width <= th.size.width,
            "超长注释必须被截在列宽以内，实际 {} > {}",
            comment.size.width,
            th.size.width
        );
        assert!(
            cx.debug_bounds("edit-table-col-1-comment").is_none(),
            "没有注释的列不该凭空多出注释行"
        );

        // 关掉开关：整行消失，列头回到单行。
        cx.update(|_, app| one_ui::set_table_column_comment_in_header(false, app));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("edit-table-col-0-comment").is_none(),
            "开关关闭后注释行应整体消失"
        );
    }

    #[gpui::test]
    fn entering_cell_edit_preserves_original_values_and_commit_is_noop(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, ParentElement as _, VisualTestContext};
        use one_ui::edit_table::{CellEditor, EditTable, EditTableState};

        struct TextEditHost {
            table: gpui::Entity<EditTableState<EditorTableDelegate>>,
        }

        impl gpui::Render for TextEditHost {
            fn render(
                &mut self,
                _window: &mut gpui::Window,
                _cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::div().child(EditTable::new(&self.table))
            }
        }

        let original = "<h1>标题</h1>\r\n<p>第一行</p>\n<p>第二行</p>";
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some(original.to_string()),
        ]]);
        delegate.column_meta = vec![
            ColumnInfo {
                name: "id".to_string(),
                data_type: "BIGINT".to_string(),
                is_nullable: false,
                is_primary_key: true,
                default_value: None,
                comment: None,
                charset: None,
                collation: None,
                is_auto_increment: false,
            },
            ColumnInfo {
                name: "name".to_string(),
                data_type: "TEXT".to_string(),
                is_nullable: true,
                is_primary_key: false,
                default_value: None,
                comment: None,
                charset: None,
                collation: None,
                is_auto_increment: false,
            },
        ];

        cx.update(gpui_component::init);
        cx.update(|cx| {
            cx.set_global(one_core::settings::AppSettings::default());
            one_ui::init_table_display_settings(cx, one_ui::TableDisplaySettings::default());
        });
        let mut table = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| EditTableState::new(delegate, window, cx));
            table = Some(view.clone());
            TextEditHost { table: view }
        });
        let table = table.expect("table view should be created");

        VisualTestContext::update(visual, |window, cx| {
            table.update(cx, |table, cx| {
                for data_type in ["VARCHAR", "TEXT", "JSON", "CUSTOM"] {
                    table.delegate_mut().column_meta[1].data_type = data_type.to_string();
                    table.start_editing(0, 2, window, cx);
                    assert_eq!(table.editing_cell(), Some((0, 2)));
                    assert_eq!(
                        table.editing_input().expect("cell editor").get_value(cx),
                        original,
                        "{data_type} 进入编辑不能删除文本中的换行"
                    );

                    table.commit_cell_edit(window, cx);
                    assert!(table.delegate().modified_cells.is_empty());
                    assert_eq!(table.delegate().rows[0][1].as_deref(), Some(original));
                }

                table.delegate_mut().rows[0][1] = None;
                table.delegate_mut().original_rows[0][1] = None;
                for data_type in ["DATE", "TIMESTAMP", "TIME"] {
                    table.delegate_mut().column_meta[1].data_type = data_type.to_string();
                    table.start_editing(0, 2, window, cx);
                    assert_eq!(
                        table.editing_input().expect("cell editor").get_value(cx),
                        "",
                        "{data_type} 的 NULL 进入编辑不能自动填值"
                    );

                    table.commit_cell_edit(window, cx);
                    assert!(table.delegate().modified_cells.is_empty());
                    assert_eq!(table.delegate().rows[0][1], None);
                }

                for (data_type, invalid) in [
                    ("DATE", "not-a-date"),
                    ("TIMESTAMP", "not-a-datetime"),
                    ("TIME", "not-a-time"),
                ] {
                    table.delegate_mut().column_meta[1].data_type = data_type.to_string();
                    table.delegate_mut().rows[0][1] = Some(invalid.to_string());
                    table.delegate_mut().original_rows[0][1] = Some(invalid.to_string());
                    table.start_editing(0, 2, window, cx);

                    let has_legacy_fallback = match table.editing_input().expect("cell editor") {
                        CellEditor::DatePickerInput { picker, .. } => {
                            picker.read(cx).date().format("%Y-%m-%d").is_some()
                        }
                        CellEditor::DateTimePickerInput { picker, .. } => {
                            picker.read(cx).datetime().is_some()
                        }
                        CellEditor::TimePickerInput { picker, .. } => {
                            picker.read(cx).time().is_some()
                        }
                        _ => panic!("{data_type} 应创建对应的日期时间编辑器"),
                    };
                    assert!(
                        has_legacy_fallback,
                        "{data_type} 非空非法值应保持原有的当前值回退，不能静默清空"
                    );

                    table.cancel_cell_edit(cx);
                    assert_eq!(table.delegate().rows[0][1].as_deref(), Some(invalid));
                }
            });
        });
    }

    fn slice_function<'a>(source: &'a str, start: &str) -> &'a str {
        let from = source.find(start).expect("函数起始标记");
        let rest = &source[from..];
        let mut depth = 0usize;
        let mut brace_seen = false;
        for (index, ch) in rest.char_indices() {
            match ch {
                '{' => {
                    depth += 1;
                    brace_seen = true;
                }
                '}' => {
                    depth -= 1;
                    if brace_seen && depth == 0 {
                        return &rest[..index + 1];
                    }
                }
                _ => {}
            }
        }
        rest
    }

    #[test]
    fn saving_flag_round_trips_and_survives_the_save_path_clone() {
        let mut delegate = test_delegate(vec![vec![Some("1".to_string()), Some("a".to_string())]]);

        assert!(!delegate.is_saving());
        delegate.set_saving(true);
        assert!(delegate.is_saving());
        // 提交路径持有的是 clone，状态必须跟着克隆走。
        assert!(delegate.clone().is_saving());
        delegate.set_saving(false);
        assert!(!delegate.is_saving());
    }

    #[test]
    fn typed_rows_use_binary_sidecar_without_inspecting_display_text() {
        let mut delegate =
            test_delegate(vec![vec![Some("1".to_string()), Some("AQID".to_string())]]);
        set_binary_cell(&mut delegate, 0, 1, vec![1, 2, 3]);

        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap(),
            vec![vec![
                TableCellValue::Text("1".to_string()),
                TableCellValue::Binary(vec![1, 2, 3]),
            ]]
        );
        assert_eq!(
            delegate.get_typed_original_rows_data(&[0]).unwrap(),
            vec![vec![
                TableCellValue::Text("1".to_string()),
                TableCellValue::Binary(vec![1, 2, 3]),
            ]]
        );
    }

    #[test]
    fn typed_binary_edits_require_only_explicit_prefixes_for_encoded_input() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("binary display".to_string()),
        ]]);
        set_binary_cell(&mut delegate, 0, 1, vec![9]);

        assert!(delegate.record_cell_change(0, 1, "base64:AQID".to_string()));
        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap()[0][1],
            TableCellValue::Binary(vec![1, 2, 3])
        );

        assert!(delegate.record_cell_change(0, 1, "hex:74727565".to_string()));
        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap()[0][1],
            TableCellValue::Binary(b"true".to_vec())
        );

        for value in ["8000", "AQID", "true"] {
            assert!(delegate.record_cell_change(0, 1, value.to_string()));
            assert_eq!(
                delegate.get_typed_rows_data(&[0]).unwrap()[0][1],
                TableCellValue::Binary(value.as_bytes().to_vec())
            );
        }
    }

    #[test]
    fn typed_binary_edits_reject_invalid_explicit_encodings_and_preserve_null() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("binary display".to_string()),
        ]]);
        set_binary_cell(&mut delegate, 0, 1, vec![1, 2, 3]);

        assert!(delegate.record_cell_change(0, 1, "base64:not-valid!".to_string()));
        assert!(delegate.get_typed_rows_data(&[0]).is_err());

        assert!(delegate.record_cell_change_value(0, 1, None));
        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap()[0][1],
            TableCellValue::Null
        );
        assert_eq!(
            delegate.get_typed_original_rows_data(&[0]).unwrap()[0][1],
            TableCellValue::Binary(vec![1, 2, 3])
        );
    }

    #[test]
    fn typed_rows_preserve_empty_binary_and_revert_original_bytes() {
        let mut delegate = test_delegate(vec![vec![Some("1".to_string()), Some(String::new())]]);
        set_binary_cell(&mut delegate, 0, 1, Vec::new());

        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap()[0][1],
            TableCellValue::Binary(Vec::new())
        );
        assert!(delegate.record_cell_change(0, 1, "text:changed".to_string()));
        delegate.revert_all_changes();
        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap()[0][1],
            TableCellValue::Binary(Vec::new())
        );
    }

    #[test]
    fn typed_original_rows_follow_actual_to_original_mapping_and_new_rows_fallback() {
        let mut delegate = test_delegate(vec![
            vec![Some("first".to_string()), Some("a".to_string())],
            vec![Some("second".to_string()), Some("b".to_string())],
        ]);
        delegate.row_index_map.insert(0, 1);
        delegate.row_index_map.insert(1, 0);
        delegate
            .original_binary_cells
            .insert((1, 1), std::sync::Arc::new(vec![2]));

        assert_eq!(
            delegate.get_typed_original_rows_data(&[0]).unwrap(),
            vec![vec![
                TableCellValue::Text("second".to_string()),
                TableCellValue::Binary(vec![2]),
            ]]
        );

        delegate.rows.push(vec![
            Some("new".to_string()),
            Some("base64:AQID".to_string()),
        ]);
        delegate.row_index_map.insert(2, 1_000_000);
        delegate
            .binary_cells
            .insert((2, 1), std::sync::Arc::new(vec![1, 2, 3]));
        assert_eq!(
            delegate.get_typed_original_rows_data(&[2]).unwrap()[0][1],
            TableCellValue::Binary(vec![1, 2, 3])
        );
    }

    fn typed_column(id: &str) -> db_value::ColumnDescriptor {
        db_value::ColumnDescriptor {
            id: id.to_string(),
            label: id.to_string(),
            native_type: "TEXT".to_string(),
            logical_type: "text".to_string(),
            nullable: db_value::Nullability::Unknown,
            charset: None,
            collation: None,
            precision: None,
            scale: None,
        }
    }

    #[test]
    fn typed_batch_is_authoritative_over_legacy_rows_and_binary_cells() {
        let mut delegate = test_delegate(vec![vec![
            Some("typed-text".to_string()),
            Some("0x9999".to_string()),
            None,
        ]]);
        delegate.columns = vec![
            Column::new("text_col", "text_col"),
            Column::new("binary_col", "binary_col"),
            Column::new("null_col", "null_col"),
        ];
        // legacy sidecar 与 typed batch 冲突,typed 应覆盖。
        set_binary_cell(&mut delegate, 0, 1, vec![9, 9]);
        set_binary_cell(&mut delegate, 0, 2, vec![7, 7]);

        let batch = db_value::ResultBatch::try_new(
            0,
            vec![
                typed_column("text_col"),
                typed_column("binary_col"),
                typed_column("null_col"),
            ],
            vec![db_value::ResultRow {
                id: 0,
                cells: vec![
                    db_value::CellState::Decoded(db_value::DbValue::Text("typed-text".into())),
                    db_value::CellState::Decoded(db_value::DbValue::Binary(vec![1, 2, 3])),
                    db_value::CellState::Decoded(db_value::DbValue::Null),
                ],
            }],
            true,
        )
        .expect("batch should be valid");
        delegate.typed_batch = Some(std::sync::Arc::new(batch));

        assert!(delegate.has_typed_batch());
        assert_eq!(delegate.current_binary_bytes(0, 1), Some(&[1u8, 2, 3][..]));
        assert_eq!(delegate.current_binary_bytes(0, 2), None);
        assert_eq!(
            delegate.get_typed_rows_data(&[0]).unwrap(),
            vec![vec![
                TableCellValue::Text("typed-text".to_string()),
                TableCellValue::Binary(vec![1, 2, 3]),
                TableCellValue::Null,
            ]]
        );

        // 移除 typed batch 后回退到 legacy binary_cells。
        delegate.typed_batch = None;
        assert!(!delegate.has_typed_batch());
        assert_eq!(delegate.current_binary_bytes(0, 1), Some(&[9u8, 9][..]));
    }

    fn mysql_column(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            is_nullable: true,
            is_primary_key: name == "id",
            default_value: None,
            comment: None,
            charset: if data_type.contains("TEXT") {
                Some("utf8mb4".to_string())
            } else {
                None
            },
            collation: if data_type.contains("TEXT") {
                Some("utf8mb4_0900_ai_ci".to_string())
            } else {
                None
            },
            is_auto_increment: false,
        }
    }

    fn non_mysql_column(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            is_nullable: name != "id",
            is_primary_key: name == "id",
            default_value: None,
            comment: None,
            charset: None,
            collation: None,
            is_auto_increment: false,
        }
    }

    #[test]
    fn non_mysql_reconcile_projects_schema_to_result_column_order() {
        // SQL 结果列序与表 schema 不同（投影/重排）时，非 MySQL 也必须按结果列对齐，
        // 否则日期等字段类型会错位，日期选择器无法识别。
        let mut delegate = EditorTableDelegate {
            columns: vec![
                Column::new("created_at", "created_at"),
                Column::new("name", "name"),
            ],
            original_rows: vec![vec![
                Some("2024-01-01".to_string()),
                Some("Ada".to_string()),
            ]],
            rows: vec![vec![
                Some("2024-01-01".to_string()),
                Some("Ada".to_string()),
            ]],
            row_index_map: HashMap::from([(0, 0)]),
            database_type: DatabaseType::SQLite,
            ..test_delegate(vec![])
        };

        delegate
            .reconcile_binary_cells_with_column_meta(vec![
                non_mysql_column("id", "INTEGER"),
                non_mysql_column("name", "VARCHAR(100)"),
                non_mysql_column("created_at", "DATE"),
            ])
            .unwrap();

        assert_eq!(delegate.get_field_type(0), FieldType::Date);
        assert_eq!(delegate.get_field_type(1), FieldType::Text);
        assert_eq!(delegate.column_meta[0].name, "created_at");
        assert_eq!(delegate.column_meta[1].name, "name");
    }

    #[test]
    fn non_mysql_reconcile_errors_when_result_column_missing_from_schema() {
        let mut delegate = test_delegate(vec![vec![Some("x".to_string())]]);
        delegate.database_type = DatabaseType::PostgreSQL;
        delegate.columns = vec![Column::new("computed", "computed")];

        let result = delegate
            .reconcile_binary_cells_with_column_meta(vec![non_mysql_column("id", "INTEGER")]);

        assert!(result.is_err());
        assert!(delegate.column_meta.is_empty());
    }

    #[test]
    fn parse_primary_order_by_clause_uses_first_segment() {
        let parsed = parse_primary_order_by_clause("`order` DESC, `id` ASC");

        assert_eq!(
            parsed,
            Some(("`order`".to_string(), ColumnSort::Descending))
        );
    }

    #[test]
    fn parse_primary_order_by_clause_defaults_to_ascending() {
        let parsed = parse_primary_order_by_clause("\"created_at\"");

        assert_eq!(
            parsed,
            Some(("\"created_at\"".to_string(), ColumnSort::Ascending))
        );
    }

    #[test]
    fn normalize_sort_identifier_handles_common_quote_styles() {
        assert_eq!(normalize_sort_identifier("`order`"), "order");
        assert_eq!(normalize_sort_identifier("\"created_at\""), "created_at");
        assert_eq!(normalize_sort_identifier("[Order Detail]"), "order detail");
        assert_eq!(normalize_sort_identifier("t.\"user_id\""), "user_id");
    }

    #[test]
    fn column_filters_hide_non_matching_rows() {
        let mut delegate = test_delegate(vec![
            vec![Some("active".to_string()), Some("Alice".to_string())],
            vec![Some("inactive".to_string()), Some("Bob".to_string())],
            vec![Some("active".to_string()), Some("Carol".to_string())],
        ]);

        delegate.apply_filter(
            0,
            HashSet::from([FilterValueKey::Text("active".to_string())]),
        );

        assert_eq!(2, delegate.filtered_row_count());
        assert_eq!(Some(0), delegate.resolve_display_row(0));
        assert_eq!(Some(2), delegate.resolve_display_row(1));
        assert_eq!(None, delegate.resolve_display_row(2));
    }

    /// 回归：列筛选生效时，「删除记录」必须删用户点的那一行。
    ///
    /// 视图层给的是筛选后的显示行号，委托内部一律用数据行下标。旧实现少了这次换算，
    /// 点显示第 k 行会标记/删除原始第 k 行：界面提示成功，用户选中的那一行却还在，
    /// 刷新后自然“删不掉”（客户看到的 kingbase 现象）。
    #[test]
    fn deleting_a_row_in_a_filtered_table_targets_the_clicked_row() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string()), Some("a".to_string())],
            vec![Some("2".to_string()), Some("b".to_string())],
            vec![Some("3".to_string()), Some("c".to_string())],
            vec![Some("4".to_string()), Some("d".to_string())],
        ]);

        // 只看 id 为 2、4 的行：显示第 0/1 行分别对应数据第 1/3 行。
        delegate.apply_filter(
            0,
            HashSet::from([
                FilterValueKey::Text("2".to_string()),
                FilterValueKey::Text("4".to_string()),
            ]),
        );
        assert_eq!(2, delegate.filtered_row_count());
        assert_eq!(Some(3), delegate.resolve_display_row(1));

        // 用户点了显示第 1 行（数据第 3 行，id=4）。
        delegate.delete_row_at_display_index(1);

        assert!(
            delegate.deleted_original_rows.contains(&3),
            "待删除集合里必须是用户点的那一行的数据下标（3），实际 {:?}",
            delegate.deleted_original_rows
        );
        assert_eq!(
            Some(&RowStatus::Deleted),
            delegate.row_status.get(&3),
            "标记删除也该落在数据下标 3 上，界面才会把删除线画到用户点的那一行"
        );
        assert!(
            !delegate.row_status.contains_key(&1),
            "不能顺手把数据第 1 行标记成删除"
        );
    }

    /// 筛选生效时新增行也必须看得见，并且返回视图层能用的显示行号。
    #[test]
    fn new_rows_stay_visible_when_a_column_filter_is_active() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string())],
            vec![Some("2".to_string())],
            vec![Some("3".to_string())],
        ]);
        delegate.apply_filter(0, HashSet::from([FilterValueKey::Text("1".to_string())]));
        assert_eq!(1, delegate.filtered_row_count());

        let display_row_ix = delegate.append_new_row();

        // 新行是空值行，命中不了任何筛选值，但必须照常显示。
        assert_eq!(1, display_row_ix, "返回的必须是显示行号，视图拿它去滚动");
        assert_eq!(2, delegate.filtered_row_count());
        assert_eq!(Some(3), delegate.resolve_display_row(1));
        assert!(delegate.is_new_row(3));
        assert_eq!(Some(1), delegate.display_row_of_actual_row(3));

        // 删除刚加的这一行：行集变小，映射要跟着重算。
        delegate.delete_rows_at_display_indices(&[1]);
        assert_eq!(3, delegate.rows.len());
        assert_eq!(1, delegate.filtered_row_count());
        assert_eq!(Some(0), delegate.resolve_display_row(0));
    }

    /// 筛选生效时复制行：新行照常显示，返回值是显示行号。
    #[test]
    fn cloning_a_row_in_a_filtered_table_returns_its_display_row() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string())],
            vec![Some("2".to_string())],
            vec![Some("3".to_string())],
        ]);
        delegate.apply_filter(0, HashSet::from([FilterValueKey::Text("3".to_string())]));
        assert_eq!(1, delegate.filtered_row_count());

        // 点显示第 0 行（数据第 2 行）复制。
        let display_row_ix = delegate.clone_row(0).expect("复制应成功");

        assert_eq!(1, display_row_ix, "返回的必须是显示行号");
        assert_eq!(4, delegate.rows.len(), "3 行原始数据 + 1 行复制出来的新行");
        assert_eq!(2, delegate.filtered_row_count());
        assert_eq!(Some(3), delegate.resolve_display_row(1));
        assert!(delegate.is_new_row(3));
    }

    /// 批量删除：一批显示行号要一次性换算。
    ///
    /// 逐行删除时，删掉未保存的新行会真的移除数据行、重算筛选映射，后面那个显示行号
    /// 就落到别的行上了。
    #[test]
    fn deleting_several_rows_in_a_filtered_table_targets_the_clicked_rows() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string())],
            vec![Some("2".to_string())],
            vec![Some("3".to_string())],
            vec![Some("4".to_string())],
        ]);
        delegate.apply_filter(
            0,
            HashSet::from([
                FilterValueKey::Text("2".to_string()),
                FilterValueKey::Text("4".to_string()),
            ]),
        );
        // 显示 0 行 = 数据 1 行，显示 1 行 = 数据 3 行。
        assert_eq!(Some(1), delegate.resolve_display_row(0));
        assert_eq!(Some(3), delegate.resolve_display_row(1));

        delegate.append_new_row();
        assert_eq!(Some(4), delegate.resolve_display_row(2));

        // 同时选中显示第 1 行（数据 3）和显示第 2 行（数据 4，未保存的新行），故意乱序传入。
        delegate.delete_rows_at_display_indices(&[1, 2]);

        assert!(
            delegate.deleted_original_rows.contains(&3),
            "数据 3 行必须被标记删除，实际 {:?}",
            delegate.deleted_original_rows
        );
        assert_eq!(
            Some(&RowStatus::Deleted),
            delegate.row_status.get(&3),
            "标记要落在数据下标 3 上"
        );
        assert_eq!(4, delegate.rows.len(), "未保存的新行应被真正移除");
        assert_eq!(2, delegate.filtered_row_count());
        assert_eq!(Some(1), delegate.resolve_display_row(0));
        assert_eq!(Some(3), delegate.resolve_display_row(1));
    }

    /// 回归：多选后右键「删除记录...」必须删掉整批选中的行（issue #458）。
    ///
    /// 旧实现无论选区多大都只把右键那一行交给 `delete_row`，用户看到的是“选中 3 行、
    /// 保存后只删掉 1 行”。右键本身不改选区，所以点在选区内时必须整批删除。
    #[test]
    fn context_menu_deletes_every_selected_row_when_clicked_inside_selection() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string())],
            vec![Some("2".to_string())],
            vec![Some("3".to_string())],
            vec![Some("4".to_string())],
        ]);
        let mut selection = TableSelection::new();
        selection.select_row(1, 0, 0);
        selection.extend_row_to(3, 0, 0);

        // 右键落在选区中间那一行上。
        let row_indices = context_delete_row_indices(&selection, 2);
        assert_eq!(vec![1, 2, 3], row_indices);
        delegate.delete_rows_at_display_indices(&row_indices);

        assert_eq!(
            HashSet::from([1, 2, 3]),
            delegate.deleted_original_rows,
            "选中的 3 行都要进待删除集合"
        );
        assert!(
            !delegate.row_status.contains_key(&0),
            "选区外的第 0 行不能删"
        );
    }

    /// 右键点在选区外时只删右键行，不能把用户没在看着的选区一起删掉。
    #[test]
    fn context_menu_deletes_only_the_clicked_row_when_outside_selection() {
        let mut selection = TableSelection::new();
        selection.select_row(1, 0, 0);
        selection.extend_row_to(3, 0, 0);

        assert_eq!(vec![0], context_delete_row_indices(&selection, 0));
        assert_eq!(vec![5], context_delete_row_indices(&selection, 5));
    }

    /// 没有选区（行选中模式）时右键删除仍然只作用于右键那一行。
    #[test]
    fn context_menu_deletes_the_clicked_row_without_selection() {
        let selection = TableSelection::new();

        assert_eq!(vec![2], context_delete_row_indices(&selection, 2));
    }

    /// 反向换算与正向换算必须互为逆运算。
    #[test]
    fn display_row_of_actual_row_is_the_inverse_of_resolve_display_row() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string())],
            vec![Some("2".to_string())],
            vec![Some("3".to_string())],
        ]);

        // 没有筛选时两边一致。
        assert_eq!(Some(2), delegate.display_row_of_actual_row(2));
        assert_eq!(None, delegate.display_row_of_actual_row(3));

        delegate.apply_filter(0, HashSet::from([FilterValueKey::Text("2".to_string())]));

        assert_eq!(Some(0), delegate.display_row_of_actual_row(1));
        assert_eq!(
            None,
            delegate.display_row_of_actual_row(0),
            "被筛选挡住的行在视图里没有位置"
        );
        assert_eq!(Some(1), delegate.resolve_display_row(0));
    }

    /// 空选择集 = 取消该列筛选，而不是把整表筛空、留下一套看不懂的行号。
    #[test]
    fn applying_an_empty_filter_clears_it_instead_of_hiding_every_row() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string())],
            vec![Some("2".to_string())],
        ]);

        delegate.apply_filter(0, HashSet::from([FilterValueKey::Text("2".to_string())]));
        assert_eq!(1, delegate.filtered_row_count());

        delegate.apply_filter(0, HashSet::new());

        assert_eq!(None, delegate.filtered_row_indices);
        assert_eq!(2, delegate.filtered_row_count());
        assert_eq!(Some(1), delegate.resolve_display_row(1));
    }

    /// 回归（issue #387）：字段显示设置关掉某列后，大文本编辑器里必须还是用户点的
    /// 那一格——展示列下标和原始列下标不是一回事。
    #[test]
    fn large_text_target_reads_the_clicked_cell_when_a_column_is_hidden() {
        let mut delegate = test_delegate(vec![vec![
            Some("a1".to_string()),
            Some("b1".to_string()),
            Some("c1".to_string()),
        ]]);
        delegate.columns = vec![
            Column::new("a", "a"),
            Column::new("b", "b"),
            Column::new("c", "c"),
        ];
        // 隐藏中间的 b：可见列只剩 a（原始 0）和 c（原始 2）。
        assert!(delegate.set_column_visible(1, false));

        // 行号列占网格列 0，所以网格列 2 = 展示列 1 = 原始列 2（c）。
        let target = delegate
            .large_text_cell_target(0, 2, true, true)
            .expect("点数据列应该解析出目标");
        assert_eq!(2, target.col_ix, "目标列必须是原始列下标，写回才落到 c 列");
        assert_eq!("c", target.column_name);
        assert_eq!("c1", target.value, "旧实现会取到被隐藏的 b 列内容");
        assert_eq!(0, target.actual_row_ix);

        // 网格列 1 是可见的第一列 a，不是 b。
        let target = delegate
            .large_text_cell_target(0, 1, true, true)
            .expect("点数据列应该解析出目标");
        assert_eq!(0, target.col_ix);
        assert_eq!("a1", target.value);

        // 行号列上没有数据列。
        assert!(
            delegate.large_text_cell_target(0, 0, true, true).is_none(),
            "行号列不该被当成数据列"
        );

        // 关掉行号列的表格里，网格列就是展示列。
        let target = delegate
            .large_text_cell_target(0, 1, false, true)
            .expect("点数据列应该解析出目标");
        assert_eq!(2, target.col_ix);
        assert_eq!("c1", target.value);
    }

    /// 行筛选与字段显示同时生效时，行、列两个坐标都得换算对。
    #[test]
    fn large_text_target_combines_row_filter_and_hidden_column_mapping() {
        let mut delegate = test_delegate(vec![
            vec![
                Some("1".to_string()),
                Some("a1".to_string()),
                Some("c1".to_string()),
            ],
            vec![
                Some("2".to_string()),
                Some("a2".to_string()),
                Some("c2".to_string()),
            ],
            vec![
                Some("4".to_string()),
                Some("a4".to_string()),
                Some("c4".to_string()),
            ],
        ]);
        delegate.columns = vec![
            Column::new("id", "id"),
            Column::new("a", "a"),
            Column::new("c", "c"),
        ];
        assert!(delegate.set_column_visible(1, false));
        delegate.apply_filter(
            0,
            HashSet::from([
                FilterValueKey::Text("2".to_string()),
                FilterValueKey::Text("4".to_string()),
            ]),
        );

        // 显示第 1 行 = 实际第 2 行；网格列 2 = 展示列 1 = 原始列 2（c）。
        let target = delegate
            .large_text_cell_target(1, 2, true, true)
            .expect("点数据列应该解析出目标");
        assert_eq!(2, target.actual_row_ix);
        assert_eq!(2, target.col_ix);
        assert_eq!("c4", target.value);
    }

    #[test]
    fn column_filter_distinguishes_null_from_literal_null_text() {
        let rows = vec![
            vec![None],
            vec![Some("NULL".to_string())],
            vec![Some(String::new())],
        ];

        let mut null_delegate = test_delegate(rows.clone());
        null_delegate.apply_filter(0, HashSet::from([FilterValueKey::Null]));
        assert_eq!(1, null_delegate.filtered_row_count());
        assert_eq!(Some(0), null_delegate.resolve_display_row(0));

        let mut text_delegate = test_delegate(rows);
        text_delegate.apply_filter(0, HashSet::from([FilterValueKey::Text("NULL".to_string())]));
        assert_eq!(1, text_delegate.filtered_row_count());
        assert_eq!(Some(1), text_delegate.resolve_display_row(0));
    }

    #[test]
    fn table_render_uses_cached_preview_font() {
        let source = include_str!("results_delegate.rs");
        let preview_font = source
            .split("fn preview_font(")
            .nth(1)
            .expect("preview_font helper exists")
            .split("pub fn set_data_grid")
            .next()
            .expect("preview_font helper has an end marker");
        let render_th = source
            .split("fn render_th(")
            .nth(1)
            .expect("render_th exists")
            .split("fn context_menu(")
            .next()
            .expect("render_th has an end marker");
        let render_td = source
            .split("fn render_td(")
            .nth(1)
            .expect("render_td exists")
            .split("fn loading(")
            .next()
            .expect("render_td has an end marker");

        assert!(preview_font.contains("cache.requested_family == font_family"));
        assert!(preview_font.contains("cx.text_system().all_font_names()"));
        assert!(preview_font.contains("installed_grid_monospace_font("));
        assert!(!preview_font.contains("installed_business_grid_monospace_font("));
        assert!(!preview_font.contains("cache.installed_font_names == installed_font_names"));
        assert!(!preview_font.contains("installed_font_names,"));
        assert!(!render_th.contains("cx.text_system().all_font_names()"));
        assert!(!render_td.contains("cx.text_system().all_font_names()"));
    }

    #[test]
    fn binary_cell_copy_uses_explicit_base64_metadata() {
        assert_eq!(
            binary_cell_copy_text(&[0x0b, 0xcf, 0xdb, 0xde, 0x01, 0x00]),
            "base64:C8/b3gEA"
        );
    }

    #[test]
    fn binary_cell_accepts_explicit_binary_encodings_and_utf8_text() {
        let mut delegate = test_delegate(vec![vec![Some("binary display value".to_string())]]);
        set_binary_cell(&mut delegate, 0, 0, vec![1, 2, 3]);

        assert!(!delegate.record_cell_change(0, 0, "base64:AQID".to_string()));
        assert!(delegate.record_cell_change(0, 0, "3q2+7w==".to_string()));
        assert_eq!(delegate.rows[0][0].as_deref(), Some("3q2+7w=="));
        assert!(delegate.cell_changes.contains_key(&(0, 0)));

        assert!(delegate.record_cell_change(0, 0, "hex:010203".to_string()));
        assert_eq!(delegate.rows[0][0].as_deref(), Some("binary display value"));
        assert!(delegate.cell_changes.is_empty());
        assert!(delegate.modified_cells.is_empty());
        assert_eq!(delegate.editable_cell_text(0, 0), "base64:AQID");

        assert!(delegate.record_cell_change(0, 0, "true".to_string()));
        assert_eq!(delegate.rows[0][0].as_deref(), Some("true"));
        assert_eq!(parse_binary_input("true").unwrap(), b"true");
        assert!(!binary_edit_values_equal(
            &Some("AQID".to_string()),
            &Some("base64:AQID".to_string())
        ));
    }

    #[test]
    fn late_mysql_metadata_reclassifies_longtext_without_clearing_edits() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("incorrect display value".to_string()),
        ]]);
        set_binary_cell(&mut delegate, 0, 1, b"true".to_vec());
        delegate.rows[0][1] = Some("user edit".to_string());
        delegate.modified_cells.insert((0, 1));
        delegate.cell_changes.insert(
            (0, 1),
            (
                Some("incorrect display value".to_string()),
                Some("user edit".to_string()),
            ),
        );
        delegate.row_status.insert(0, RowStatus::Modified);

        delegate
            .reconcile_binary_cells_with_column_meta(vec![
                mysql_column("id", "BIGINT"),
                mysql_column("name", "LONGTEXT"),
            ])
            .unwrap();

        assert!(!delegate.is_binary_cell(0, 1));
        assert_eq!(delegate.original_rows[0][1].as_deref(), Some("true"));
        assert_eq!(delegate.rows[0][1].as_deref(), Some("user edit"));
        assert_eq!(
            delegate.cell_changes.get(&(0, 1)),
            Some(&(Some("true".to_string()), Some("user edit".to_string())))
        );
        assert!(delegate.modified_cells.contains(&(0, 1)));
        assert_eq!(delegate.row_status.get(&0), Some(&RowStatus::Modified));
        assert_eq!(delegate.column_meta[1].data_type, "LONGTEXT");
        assert_eq!(delegate.primary_key_indices, vec![0]);
    }

    #[test]
    fn late_mysql_metadata_updates_unmodified_longtext_display() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("incorrect display value".to_string()),
        ]]);
        set_binary_cell(&mut delegate, 0, 1, b"true".to_vec());

        delegate
            .reconcile_binary_cells_with_column_meta(vec![
                mysql_column("id", "BIGINT"),
                mysql_column("name", "LONGTEXT"),
            ])
            .unwrap();

        assert!(!delegate.is_binary_cell(0, 1));
        assert_eq!(delegate.original_rows[0][1].as_deref(), Some("true"));
        assert_eq!(delegate.rows[0][1].as_deref(), Some("true"));
        assert!(delegate.cell_changes.is_empty());
        assert!(delegate.modified_cells.is_empty());
    }

    #[test]
    fn late_mysql_metadata_clears_an_edit_equal_to_authoritative_text() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("incorrect display value".to_string()),
        ]]);
        set_binary_cell(&mut delegate, 0, 1, b"true".to_vec());
        delegate.rows[0][1] = Some("true".to_string());
        delegate.modified_cells.insert((0, 1));
        delegate.cell_changes.insert(
            (0, 1),
            (
                Some("incorrect display value".to_string()),
                Some("true".to_string()),
            ),
        );
        delegate.row_status.insert(0, RowStatus::Modified);

        delegate
            .reconcile_binary_cells_with_column_meta(vec![
                mysql_column("id", "BIGINT"),
                mysql_column("name", "LONGTEXT"),
            ])
            .unwrap();

        assert!(!delegate.is_binary_cell(0, 1));
        assert_eq!(delegate.rows[0][1].as_deref(), Some("true"));
        assert!(delegate.cell_changes.is_empty());
        assert!(delegate.modified_cells.is_empty());
        assert_eq!(delegate.row_status.get(&0), Some(&RowStatus::Original));
    }

    #[test]
    fn late_mysql_metadata_retains_real_blob_and_is_atomic_on_decode_error() {
        let mut blob_delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("binary display value".to_string()),
        ]]);
        set_binary_cell(&mut blob_delegate, 0, 1, vec![0, 1, 255]);

        blob_delegate
            .reconcile_binary_cells_with_column_meta(vec![
                mysql_column("id", "BIGINT"),
                mysql_column("name", "LONGBLOB"),
            ])
            .unwrap();

        assert!(blob_delegate.is_binary_cell(0, 1));
        assert_eq!(blob_delegate.binary_cells[&(0, 1)].as_slice(), &[0, 1, 255]);

        let mut invalid_text_delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("binary display value".to_string()),
        ]]);
        set_binary_cell(&mut invalid_text_delegate, 0, 1, vec![0xff]);
        let original_rows = invalid_text_delegate.original_rows.clone();
        let rows = invalid_text_delegate.rows.clone();
        let binary_cells = invalid_text_delegate.binary_cells.clone();
        let column_meta = invalid_text_delegate.column_meta.clone();

        assert!(
            invalid_text_delegate
                .reconcile_binary_cells_with_column_meta(vec![
                    mysql_column("id", "BIGINT"),
                    mysql_column("name", "LONGTEXT"),
                ])
                .is_err()
        );
        assert_eq!(invalid_text_delegate.original_rows, original_rows);
        assert_eq!(invalid_text_delegate.rows, rows);
        assert_eq!(invalid_text_delegate.binary_cells, binary_cells);
        assert_eq!(invalid_text_delegate.column_meta.len(), column_meta.len());
    }

    #[test]
    fn empty_binary_edit_is_distinct_from_null() {
        let mut delegate = test_delegate(vec![vec![Some("binary display value".to_string())]]);
        set_binary_cell(&mut delegate, 0, 0, vec![1, 2, 3]);

        assert!(delegate.record_cell_change(0, 0, String::new()));
        assert_eq!(delegate.rows[0][0].as_deref(), Some(""));
        assert_eq!(
            delegate.cell_changes.get(&(0, 0)),
            Some(&(
                Some("binary display value".to_string()),
                Some(String::new())
            ))
        );

        assert!(delegate.record_cell_change_value(0, 0, None));
        assert_eq!(delegate.rows[0][0], None);
        assert_eq!(
            delegate.cell_changes.get(&(0, 0)),
            Some(&(Some("binary display value".to_string()), None))
        );
    }

    #[test]
    fn unchanged_empty_binary_value_does_not_become_null() {
        let mut delegate = test_delegate(vec![vec![Some(String::new())]]);
        set_binary_cell(&mut delegate, 0, 0, Vec::new());

        assert!(!delegate.record_cell_change(0, 0, String::new()));
        assert_eq!(delegate.rows[0][0].as_deref(), Some(""));
        assert!(delegate.cell_changes.is_empty());
        assert!(delegate.modified_cells.is_empty());
    }

    #[test]
    fn binary_edit_values_use_explicit_encodings() {
        assert_eq!(parse_binary_input("hex:ABCD"), Ok(vec![0xab, 0xcd]));
        assert_eq!(parse_binary_input("0xABCD"), Ok(vec![0xab, 0xcd]));
        assert_eq!(parse_binary_input("0Xabcd"), Ok(vec![0xab, 0xcd]));
        assert_eq!(
            parse_binary_input("0xABC"),
            Err(db::binary_value::BinaryInputError::InvalidHex)
        );
        assert_eq!(
            parse_binary_input("0x"),
            Err(db::binary_value::BinaryInputError::InvalidHex)
        );
        assert!(binary_edit_values_equal(
            &Some("base64:q80=".to_string()),
            &Some("hex:abcd".to_string())
        ));
    }

    #[test]
    fn binary_download_name_is_safe_and_stable() {
        assert_eq!(
            binary_download_file_name("profile/photo", 0),
            "database-profile-photo-row-1.bin"
        );
        assert_eq!(
            binary_download_file_name("  ", 11),
            "database-column-row-12.bin"
        );
    }

    #[test]
    fn binary_image_format_recognizes_valid_image_magic_only() {
        const PNG_1X1: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, b'I', b'D', b'A', b'T', 0x08,
            0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99,
            0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
        ];

        assert_eq!(
            binary_cell_image_format(PNG_1X1),
            Some(gpui::ImageFormat::Png)
        );
        assert_eq!(binary_cell_image_format(b"not an image"), None);
    }
    // ========== 列显示/隐藏 ==========

    /// 按显示列索引读取单元格文本，等价于表格 UI 走 `get_cell_value` 的路径。
    fn display_cell_text(
        delegate: &EditorTableDelegate,
        row: usize,
        display_col: usize,
    ) -> Option<String> {
        let original = delegate.original_column_index(display_col)?;
        delegate.rows.get(row)?.get(original)?.clone()
    }

    #[test]
    fn hiding_columns_maps_display_indices_to_original_columns() {
        let mut delegate =
            test_delegate(vec![vec![Some("1".to_string()), Some("Alice".to_string())]]);

        assert_eq!(2, delegate.visible_column_indices().len());
        assert_eq!(vec![0, 1], delegate.visible_column_indices());
        assert_eq!(Some(0), delegate.original_column_index(0));
        assert_eq!(Some(1), delegate.original_column_index(1));

        assert!(delegate.set_column_visible(1, false));
        assert_eq!(vec![0], delegate.visible_column_indices());
        assert_eq!(Some(0), delegate.original_column_index(0));
        assert_eq!(None, delegate.original_column_index(1));
        assert!(delegate.has_hidden_columns());
        assert!(!delegate.is_column_visible(1));
    }

    #[test]
    fn hiding_first_column_shifts_display_mapping() {
        let mut delegate =
            test_delegate(vec![vec![Some("1".to_string()), Some("Alice".to_string())]]);

        assert!(delegate.set_column_visible(0, false));

        // 显示第 0 列现在是原始第 1 列（name），取值必须按原始列读取。
        assert_eq!(Some(1), delegate.original_column_index(0));
        assert_eq!(
            Some("Alice".to_string()),
            display_cell_text(&delegate, 0, 0)
        );
    }

    #[test]
    fn last_visible_column_cannot_be_hidden() {
        let mut delegate =
            test_delegate(vec![vec![Some("1".to_string()), Some("Alice".to_string())]]);

        assert!(delegate.set_column_visible(1, false));
        // 只剩一列可见时拒绝继续隐藏，避免整表无列可显示。
        assert!(!delegate.set_column_visible(0, false));
        assert_eq!(vec![0], delegate.visible_column_indices());
        // 本来就隐藏的列重复隐藏也不产生变更。
        assert!(!delegate.set_column_visible(1, false));

        // 恢复后可以再隐藏另一列。
        assert!(delegate.set_column_visible(1, true));
        assert!(delegate.set_column_visible(0, false));
        assert_eq!(vec![1], delegate.visible_column_indices());
        // 越界索引直接忽略。
        assert!(!delegate.set_column_visible(9, false));
        assert!(!delegate.set_column_visible(9, true));
    }

    #[test]
    fn show_all_columns_restores_full_order() {
        let mut delegate =
            test_delegate(vec![vec![Some("1".to_string()), Some("Alice".to_string())]]);

        assert!(delegate.set_column_visible(1, false));
        assert!(delegate.show_all_columns());
        assert_eq!(vec![0, 1], delegate.visible_column_indices());
        assert!(!delegate.has_hidden_columns());
        // 重复调用无副作用。
        assert!(!delegate.show_all_columns());
    }

    #[test]
    fn moving_columns_reorders_display_without_touching_data_indices() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("Alice".to_string()),
            Some("42".to_string()),
        ]]);
        delegate.columns.push(Column::new("age", "age"));

        assert_eq!(vec![0, 1, 2], delegate.visible_column_indices());
        assert!(delegate.reorder_visible_columns(2, 0));
        // 显示顺序变为 age, id, name，但原始列索引不变。
        assert_eq!(vec![2, 0, 1], delegate.visible_column_indices());
        assert_eq!(Some(2), delegate.original_column_index(0));
        assert_eq!(Some("42".to_string()), display_cell_text(&delegate, 0, 0));
        // 同位置或越界移动是空操作。
        assert!(!delegate.reorder_visible_columns(1, 1));
        assert!(!delegate.reorder_visible_columns(0, 9));

        // 隐藏仍按原始索引生效，不受拖拽顺序影响。
        assert!(delegate.set_column_visible(0, false));
        assert_eq!(vec![2, 1], delegate.visible_column_indices());
    }

    #[test]
    fn replacing_data_prunes_stale_hidden_indices() {
        let mut delegate =
            test_delegate(vec![vec![Some("1".to_string()), Some("Alice".to_string())]]);
        assert!(delegate.set_column_visible(1, false));

        // 用更少列的新结果集替换：越界的隐藏记录必须被裁剪，且至少保留一列可见。
        delegate.columns = vec![Column::new("id", "id")];
        delegate.prune_hidden_columns();

        assert_eq!(vec![0], delegate.visible_column_indices());
        assert!(!delegate.has_hidden_columns());
    }

    #[test]
    fn replacing_data_keeps_valid_hidden_columns() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("Alice".to_string()),
            Some("42".to_string()),
        ]]);
        delegate.columns.push(Column::new("age", "age"));
        assert!(delegate.set_column_visible(1, false));

        // 列数不变（同表刷新）时，隐藏状态与顺序都应保留。
        delegate.prune_hidden_columns();
        assert_eq!(vec![0, 2], delegate.visible_column_indices());
    }

    #[test]
    fn hidden_column_entries_report_original_order_and_visibility() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("Alice".to_string()),
            Some("42".to_string()),
        ]]);
        delegate.columns.push(Column::new("age", "age"));
        assert!(delegate.set_column_visible(1, false));

        let entries = delegate.column_visibility_entries();
        // 菜单按展示顺序列出全部字段（含隐藏项），并带原始索引用于切换。
        let all: Vec<(usize, String, bool)> = entries
            .iter()
            .map(|(ix, name, visible)| (*ix, name.to_string(), *visible))
            .collect();
        assert_eq!(
            vec![
                (0, "id".to_string(), true),
                (1, "name".to_string(), false),
                (2, "age".to_string(), true),
            ],
            all
        );
    }
    #[test]
    fn display_boundary_methods_translate_to_original_column_indices() {
        let source = include_str!("results_delegate.rs");

        // 每个接收列索引的委托方法都必须先经过 `original_column_index` 换算，
        // 否则隐藏/拖拽列后显示索引与数据坐标会错位。
        let fn_body = |name: &str, end_marker: &str| -> String {
            source
                .split(name)
                .nth(1)
                .unwrap_or_else(|| panic!("{name} exists"))
                .split(end_marker)
                .next()
                .unwrap_or_else(|| panic!("{name} has an end marker"))
                .to_string()
        };

        let checks = [
            ("fn column(&self, col_ix: usize", "fn perform_sort("),
            ("fn render_th(", "fn context_menu("),
            ("fn render_td(", "fn loading("),
            ("fn build_input(", "fn on_cell_edited("),
            ("fn on_cell_edited(", "fn is_cell_modified("),
            ("fn get_cell_value(", "fn get_optional_cell_value("),
            ("fn get_optional_cell_value(", "fn set_cell_values("),
            ("fn get_column_filter_values(", "fn is_column_filtered("),
            ("fn is_column_filtered(", "fn on_column_filter_changed("),
            (
                "fn on_column_filter_changed(",
                "fn on_column_filter_cleared(",
            ),
            ("fn on_column_filter_cleared(", "fn multi_select_enabled("),
            ("fn is_cell_modified(", "fn is_row_deleted("),
            ("fn perform_sort(", "fn render_th("),
            ("fn header_context_menu(", "fn columns_count("),
            ("fn set_cell_values(", "fn on_copy("),
            ("fn large_text_cell_target(", "fn set_column_meta("),
        ];
        for (start, end) in checks {
            let body = fn_body(start, end);
            assert!(
                body.contains("original_column_index"),
                "{start} must translate display column indices to original ones"
            );
        }

        // 复制链路同样要把选区（显示层）列索引换算为数据层列索引。
        assert!(source.contains("`get_selection_column_indices` 返回的是显示层列索引"));
        // 列过滤菜单的勾选切换必须使用原始列索引。
        assert!(source.contains("pub fn set_column_visible(&mut self, original_ix: usize"));
    }

    /// 行下标同样是这条纪律：每个接收行下标的委托方法都必须先把「显示行」换算成「实际行」，
    /// 否则行筛选一生效，操作就会落到另一行上。
    ///
    /// 这个位置曾漏掉 `on_row_deleted`：点 A 删 B，界面提示成功、用户选中的行还在，
    /// 刷新后自然“删不掉”。
    #[test]
    fn display_boundary_methods_translate_to_actual_row_indices() {
        let source = include_str!("results_delegate.rs");

        let fn_body = |name: &str, end_marker: &str| -> String {
            source
                .split(name)
                .nth(1)
                .unwrap_or_else(|| panic!("{name} exists"))
                .split(end_marker)
                .next()
                .unwrap_or_else(|| panic!("{name} has an end marker"))
                .to_string()
        };
        let translates_row = |body: &str| {
            body.contains("map_display_to_actual_row")
                || body.contains("resolve_display_row")
                || body.contains("delete_row_at_display_index")
        };

        let checks = [
            ("fn context_menu(", "fn render_td("),
            ("fn render_td(", "fn loading("),
            ("fn build_input(", "fn on_cell_edited("),
            ("fn on_cell_edited(", "fn is_cell_modified("),
            ("fn is_cell_modified(", "fn is_row_deleted("),
            ("fn is_row_deleted(", "fn is_row_added("),
            ("fn is_row_added(", "fn on_row_added("),
            // on_row_deleted / on_rows_deleted 自己不做换算，而是转交给这两个入口。
            ("fn on_row_deleted(", "fn column_filter_enabled("),
            (
                "fn delete_rows_at_display_indices(",
                "fn delete_actual_row(",
            ),
            ("fn find_cell_text(", "fn get_cell_value("),
            ("fn get_cell_value(", "fn get_optional_cell_value("),
            ("fn get_optional_cell_value(", "fn set_cell_values("),
            ("fn set_cell_values(", "fn on_copy("),
            ("fn large_text_cell_target(", "fn set_column_meta("),
        ];
        for (start, end) in checks {
            let body = fn_body(start, end);
            assert!(
                translates_row(&body),
                "{start} must translate display row indices to actual ones"
            );
        }

        // 删除路径的换算入口本身也不能丢，丢了就回到「点 A 删 B」。
        let delete_body = source
            .split("fn delete_row_at_display_index(")
            .nth(1)
            .expect("delete_row_at_display_index exists")
            .split("// ====")
            .next()
            .expect("delete_row_at_display_index has an end marker");
        assert!(
            delete_body.contains("resolve_display_row"),
            "delete_row_at_display_index must translate display row indices to actual ones"
        );

        // 反向换算同样不能丢：新增行 / 复制行要把「新行在哪」按显示行号告诉视图，
        // 否则调用方拿着数据行下标去滚动，新行根本滚不到可见位置。
        let append_body = source
            .split("fn append_new_row(")
            .nth(1)
            .expect("append_new_row exists")
            .split("fn clone_row(")
            .next()
            .expect("append_new_row has an end marker");
        assert!(
            append_body.contains("display_row_of_actual_row"),
            "append_new_row must return the display row index of the new row"
        );
        let clone_body = source
            .split("fn clone_row(")
            .nth(1)
            .expect("clone_row exists")
            .split("fn update_data(")
            .next()
            .expect("clone_row has an end marker");
        assert!(
            clone_body.contains("display_row_of_actual_row"),
            "clone_row must return the display row index of the new row"
        );
    }

    #[test]
    fn hidden_and_reordered_columns_map_to_the_same_data_cell() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("Alice".to_string()),
            Some("42".to_string()),
        ]]);
        delegate.columns.push(Column::new("age", "age"));

        // age 移到最前并隐藏 name：可见列顺序应为 age, id。
        assert!(delegate.reorder_visible_columns(2, 0));
        assert!(delegate.set_column_visible(1, false));
        assert_eq!(vec![2, 0], delegate.visible_column_indices());

        // 显示第 1 列现在映射回原始第 0 列（id），而不是显示位置对应的列。
        assert_eq!(Some(0), delegate.original_column_index(1));
        assert_eq!(Some(2), delegate.original_column_index(0));
        assert_eq!(
            Some("Alice".to_string()),
            delegate.rows[0].get(1).cloned().flatten()
        );
    }

    #[test]
    fn vertical_fields_follow_the_display_order_and_hidden_columns() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("Alice".to_string()),
            Some("42".to_string()),
        ]]);
        delegate.columns.push(Column::new("age", "age"));

        // age 移到最前并隐藏 name：纵向视图必须只展示 age、id 两行。
        assert!(delegate.reorder_visible_columns(2, 0));
        assert!(delegate.set_column_visible(1, false));

        assert_eq!(
            Some(VerticalRowField {
                name: "age".into(),
                value: VerticalCellValue::Text("42".to_string()),
            }),
            delegate.vertical_field(0, 0)
        );
        assert_eq!(
            Some(VerticalRowField {
                name: "id".into(),
                value: VerticalCellValue::Text("1".to_string()),
            }),
            delegate.vertical_field(0, 1)
        );

        // 越界（隐藏列已被跳过，第 2 个显示列不存在）与越界行都返回 None。
        assert_eq!(None, delegate.vertical_field(0, 2));
        assert_eq!(None, delegate.vertical_field(1, 0));
    }

    #[test]
    fn vertical_fields_resolve_filtered_rows_and_null_cells() {
        let mut delegate = test_delegate(vec![
            vec![Some("1".to_string()), Some("Alice".to_string())],
            vec![Some("2".to_string()), None],
        ]);
        delegate.apply_filter(1, HashSet::from([FilterValueKey::Null]));

        // 第 0 个显示行是原始第 1 行：NULL 必须是独立状态，
        // 否则视图会把 SQL NULL 画成空字符串。
        assert_eq!(1, delegate.filtered_row_count());
        assert_eq!(
            Some(VerticalRowField {
                name: "name".into(),
                value: VerticalCellValue::Null,
            }),
            delegate.vertical_field(0, 1)
        );
    }

    #[test]
    fn vertical_fields_reuse_the_grid_binary_description() {
        let mut delegate = test_delegate(vec![vec![
            Some("1".to_string()),
            Some("binary display value".to_string()),
        ]]);
        set_binary_cell(&mut delegate, 0, 1, vec![1, 2, 3]);

        // 二进制单元格给的是大小描述（与网格一致），不是原始字节。
        assert_eq!(
            Some(VerticalRowField {
                name: "name".into(),
                value: VerticalCellValue::Binary { byte_len: 3 },
            }),
            delegate.vertical_field(0, 1)
        );

        // 一旦该单元格被编辑过，网格就不再画二进制描述，纵向视图同步退回文本。
        delegate.modified_cells.insert((0, 1));
        assert_eq!(
            Some(VerticalRowField {
                name: "name".into(),
                value: VerticalCellValue::Text("binary display value".to_string()),
            }),
            delegate.vertical_field(0, 1)
        );
    }
}
