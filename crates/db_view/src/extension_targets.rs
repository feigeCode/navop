//! Database commands lend the invoking editor/grid to one extension. Only weak
//! references cross tab activation; a closed or replaced source is never retargeted.
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use gpui::{
    Action, AnyElement, AnyWindowHandle, App, AppContext, Entity, Global, IntoElement, WeakEntity,
    Window,
};
use gpui_component::{
    Sizable, Size,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
};
use one_assets::IconName;
use one_core::{storage::DatabaseType, tab_container::TabContainer};
use serde_json::{Value, json};

use crate::{
    extension_menu::{
        DbTreeExtensionMenuItem as Item, DbTreeExtensionMenuRegistry,
        GlobalDbTreeExtensionActionHandler, database_type_when_value,
    },
    sql_editor::SqlEditor,
    sql_editor_view::SqlEditorTab,
    table_data::data_grid::{DataGrid, DataGridUsage},
};

const MAX_TARGETS: usize = 128;
#[cfg(test)]
mod tests;
const MAX_TEXT: usize = 4 * 1024 * 1024;
const STALE: &str = "STALE_HANDLE: 请从原编辑器或查询结果重新打开插件";

pub struct CommandRequest {
    pub extension_id: String,
    pub command_id: String,
    pub container: Option<Entity<TabContainer>>,
    pub context: Value,
}

#[derive(Clone, Action, PartialEq, Eq, serde::Deserialize)]
#[action(namespace = navop_db, no_json)]
pub(crate) struct EditorCommand {
    pub owner: String,
    pub id: String,
}

impl From<&Item> for EditorCommand {
    fn from(item: &Item) -> Self {
        Self {
            owner: item.extension_id.clone(),
            id: item.command_id.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct EditorTarget {
    pub editor: WeakEntity<SqlEditor>,
    pub window: AnyWindowHandle,
    pub database_type: DatabaseType,
    pub selection: Range<usize>,
    pub cursor: usize,
    pub revision: u64,
    pub scope: Arc<AtomicU64>,
    pub generation: u64,
}

#[derive(Clone)]
pub(crate) enum Target {
    Editor(EditorTarget),
    Results(WeakEntity<DataGrid>, u64, Option<usize>),
}

#[derive(Default)]
struct Targets(VecDeque<(String, String, Target)>);
impl Global for Targets {}

impl Targets {
    fn insert(&mut self, owner: String, target: Target) -> String {
        let handle = uuid::Uuid::new_v4().to_string();
        if self.0.len() >= MAX_TARGETS {
            self.0.pop_front();
        }
        self.0.push_back((owner, handle.clone(), target));
        handle
    }
}

pub(crate) fn launch(
    mut request: CommandRequest,
    target: Target,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(handler) = cx
        .try_global::<GlobalDbTreeExtensionActionHandler>()
        .cloned()
    else {
        return;
    };
    let handle = cx
        .default_global::<Targets>()
        .insert(request.extension_id.clone(), target);
    request.context["handle"] = json!(handle);
    request.context["commandId"] = json!(request.command_id);
    // Activating the sibling tab deactivates the editor currently being updated.
    window.defer(cx, move |window, cx| {
        handler.open_command(request, window, cx)
    });
}

pub enum Operation {
    Text,
    Selection,
    Statement,
    Replace(String),
    Rows {
        offset: usize,
        limit: usize,
        selected: bool,
    },
}

pub fn invoke(
    owner: &str,
    handle: &str,
    operation: Operation,
    cx: &mut App,
) -> Result<Value, String> {
    let (_, _, target) = cx
        .try_global::<Targets>()
        .and_then(|targets| {
            targets
                .0
                .iter()
                .find(|(ext, key, _)| ext == owner && key == handle)
        })
        .cloned()
        .ok_or(STALE)?;
    match (target, operation) {
        (
            Target::Results(grid, generation, clicked),
            Operation::Rows {
                offset,
                limit,
                selected,
            },
        ) => {
            let grid = grid.upgrade().ok_or(STALE)?;
            let grid = grid.read(cx);
            if !grid.is_data_generation_current(generation) {
                return Err(STALE.into());
            }
            let table = grid.table.read(cx);
            let delegate = table.delegate();
            let selection = selected.then(|| {
                if clicked.is_some_and(|row| table.selection().contains_row(row)) {
                    grid.selected_row_indices(cx)
                } else {
                    clicked.into_iter().collect()
                }
            });
            let total = selection
                .as_ref()
                .map_or_else(|| delegate.filtered_row_count(), Vec::len);
            let indices = (offset..offset.saturating_add(limit).min(total))
                .filter_map(|index| {
                    delegate
                        .resolve_display_row(selection.as_ref().map_or(index, |rows| rows[index]))
                })
                .collect::<Vec<_>>();
            let rows = delegate.get_rows_data(&indices);
            if rows
                .iter()
                .flatten()
                .flatten()
                .map(String::len)
                .sum::<usize>()
                > MAX_TEXT
            {
                return Err("RESULT_TOO_LARGE: 请减小 limit".into());
            }
            let typed_rows = delegate.get_typed_rows_data(&indices)
                .map_err(|e| format!("RESULT_READ_FAILED: {e}"))?;
            let typed_rows = typed_rows.into_iter().map(|row| row.into_iter().map(|value| match value {
                db::TableCellValue::Null => Value::Null,
                db::TableCellValue::Text(value) => Value::String(value),
                db::TableCellValue::Binary(bytes) => json!(bytes),
            }).collect::<Vec<_>>()).collect::<Vec<_>>();
            Ok(
                json!({"columns":delegate.column_names(),"rows":rows,"typedRows":typed_rows,"totalCount":total,"offset":offset}),
            )
        }
        (Target::Editor(target), op) => target.invoke(op, cx),
        _ => Err(STALE.into()),
    }
}

impl EditorTarget {
    fn invoke(self, op: Operation, cx: &mut App) -> Result<Value, String> {
        use db::sql_editor::statement_ranges::{SqlDialect, SqlStatementSnapshot};
        let editor = self.editor.upgrade().ok_or(STALE)?;
        let state = editor.read(cx);
        if self.revision != state.document_revision(cx)
            || self.scope.load(Ordering::SeqCst) != self.generation
        {
            return Err(STALE.into());
        }
        if let Operation::Replace(replacement) = op {
            if replacement.len() > MAX_TEXT {
                return Err("RESULT_TOO_LARGE: replacement".into());
            }
            let start = self.selection.start;
            let range = start..start + replacement.len();
            cx.update_window(self.window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.replace_range_and_select(self.selection, replacement, range, window, cx)
                });
            })
            .map_err(|_| STALE)?;
            return Ok(json!({"ok":true}));
        }
        let text = state.get_text(cx);
        if text.len() > MAX_TEXT {
            return Err("RESULT_TOO_LARGE: SQL".into());
        }
        match op {
            Operation::Text => Ok(Value::String(text)),
            Operation::Selection => Ok(json!(text.get(self.selection).ok_or(STALE)?)),
            Operation::Statement => {
                let snapshot =
                    SqlStatementSnapshot::new(text, SqlDialect::from(&self.database_type));
                Ok(json!(
                    snapshot
                        .statement_at_cursor(self.cursor)
                        .map(|s| snapshot.statement_text(s))
                ))
            }
            _ => Err(STALE.into()),
        }
    }
}

pub(crate) fn editor_commands(position: &str, selected: bool, cx: &App) -> Vec<Item> {
    cx.try_global::<DbTreeExtensionMenuRegistry>()
        .map(|registry| {
            registry.commands_at(
                position,
                json!({"editor":{"hasSelection": selected,"language":"sql"}}),
            )
        })
        .unwrap_or_default()
}

fn toolbar(
    items: Vec<Item>,
    invoke: impl Fn(&Item, &mut Window, &mut App) + Clone + 'static,
) -> Option<AnyElement> {
    if items.is_empty() {
        return None;
    }
    Some(
        Button::new("database-extension-commands")
            .ghost()
            .with_size(Size::Small)
            .icon(IconName::ExtensionsLine)
            .tooltip(rust_i18n::t!("ExtensionWidget.commands").to_string())
            .dropdown_menu(move |mut menu, _, _| {
                for item in items.clone() {
                    let invoke = invoke.clone();
                    menu = menu.item(
                        PopupMenuItem::new(item.label.clone())
                            .on_click(move |_, window, cx| invoke(&item, window, cx)),
                    );
                }
                menu
            })
            .into_any_element(),
    )
}

pub(crate) fn editor_toolbar(
    tab: WeakEntity<SqlEditorTab>,
    selected: bool,
    cx: &App,
) -> Option<AnyElement> {
    toolbar(
        editor_commands("db.editor.toolbar", selected, cx),
        move |item, window, cx| {
            let _ = tab.update(cx, |tab, cx| {
                tab.run_extension_command(&item.into(), window, cx)
            });
        },
    )
}

fn result_commands(position: &str, grid: &DataGrid, cx: &App) -> Vec<Item> {
    if grid.config.usage != DataGridUsage::SqlResult {
        return vec![];
    }
    cx.try_global::<DbTreeExtensionMenuRegistry>().map(|registry| registry.commands_at(position, json!({
        "connection": {"id": grid.config.connection_id, "kind": database_type_when_value(&grid.config.database_type)},
        "result": {"hasRows": grid.config.rows_count > 0}
    }))).unwrap_or_default()
}

fn open_result(
    item: &Item,
    target: (&WeakEntity<DataGrid>, Option<usize>),
    window: &mut Window,
    cx: &mut App,
) {
    let Some(grid) = target.0.upgrade() else {
        return;
    };
    let view = grid.read(cx);
    let config = &view.config;
    let request = CommandRequest {
        command_id: item.command_id.clone(),
        extension_id: item.extension_id.clone(),
        container: view.tab_container.clone(),
        context: json!({"kind":"result", "connectionId":config.connection_id,
            "database":config.database_name, "schema":config.schema_name, "row":target.1,
            "databaseType":database_type_when_value(&config.database_type)}),
    };
    launch(
        request,
        Target::Results(grid.downgrade(), view.current_data_generation(), target.1),
        window,
        cx,
    );
}

pub(crate) fn result_toolbar(
    grid: &DataGrid,
    entity: WeakEntity<DataGrid>,
    cx: &App,
) -> Option<AnyElement> {
    toolbar(
        result_commands("db.result.toolbar", grid, cx),
        move |item, window, cx| open_result(item, (&entity, None), window, cx),
    )
}

pub(crate) fn result_menu(
    mut menu: PopupMenu,
    grid: Option<WeakEntity<DataGrid>>,
    row: usize,
    cx: &App,
) -> PopupMenu {
    let Some(grid) = grid.and_then(|weak| weak.upgrade()) else {
        return menu;
    };
    let items = result_commands("db.result.context", grid.read(cx), cx);
    for item in items {
        let entity = grid.downgrade();
        menu = menu.item(
            PopupMenuItem::new(item.label.clone()).on_click(move |_, window, cx| {
                open_result(&item, (&entity, Some(row)), window, cx);
            }),
        );
    }
    menu
}
