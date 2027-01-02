use std::collections::HashSet;

use gpui::{
    App, AppContext, Context, Entity, IntoElement, ParentElement, Styled, Task, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_component::{
    ActiveTheme, IndexPath, Sizable, StyledExt,
    button::Button,
    checkbox::Checkbox,
    h_flex,
    input::InputState,
    list::{List, ListDelegate, ListItem, ListState},
    v_flex,
};
use rust_i18n::t;

pub(crate) type TableSelectionListState = Entity<ListState<TableSelectionListDelegate>>;

const TABLE_ROW_HEIGHT: f32 = 34.0;

pub(crate) fn table_selection_list_state<T: 'static>(
    selected_tables: Entity<HashSet<String>>,
    window: &mut Window,
    cx: &mut Context<T>,
) -> TableSelectionListState {
    cx.new(|cx| {
        ListState::new(TableSelectionListDelegate::new(selected_tables), window, cx)
            .searchable(true)
            .selectable(false)
    })
}

pub(crate) fn refresh_table_selection_list_app(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    tables: Vec<String>,
    preferred: String,
    cx: &mut App,
) {
    let selected = selected_after_refresh(&selected_tables.read(cx).clone(), &tables, &preferred);
    update_table_selection_list_app(list_state, selected_tables, tables, selected, cx);
}

pub(crate) fn refresh_table_selection_list_app_preserving_empty(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    tables: Vec<String>,
    cx: &mut App,
) {
    let selected = retain_selected_tables(&selected_tables.read(cx).clone(), &tables);
    update_table_selection_list_app(list_state, selected_tables, tables, selected, cx);
}

fn update_table_selection_list_app(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    tables: Vec<String>,
    selected: HashSet<String>,
    cx: &mut App,
) {
    selected_tables.update(cx, |slot, cx| {
        *slot = selected;
        cx.notify();
    });
    list_state.update(cx, |list, cx| {
        list.delegate_mut().set_tables(tables);
        cx.notify();
    });
}

pub(crate) fn clear_table_selection_list<T: 'static>(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    cx: &mut Context<T>,
) {
    selected_tables.update(cx, |selected, cx| {
        selected.clear();
        cx.notify();
    });
    list_state.update(cx, |list, cx| {
        list.delegate_mut().set_tables(Vec::new());
        cx.notify();
    });
}

pub(crate) fn replace_table_selection_list<T: 'static>(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    tables: Vec<String>,
    new_selected: HashSet<String>,
    cx: &mut Context<T>,
) {
    selected_tables.update(cx, |selected, cx| {
        *selected = new_selected;
        cx.notify();
    });
    list_state.update(cx, |list, cx| {
        list.delegate_mut().set_tables(tables);
        cx.notify();
    });
}

pub(crate) fn table_selection_list_tables(
    list_state: &TableSelectionListState,
    cx: &App,
) -> Vec<String> {
    list_state.read(cx).delegate().tables().to_vec()
}

pub(crate) fn ordered_checked_table_names<T>(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    cx: &Context<T>,
) -> Vec<String> {
    order_selected_tables(
        list_state.read(cx).delegate().tables(),
        &selected_tables.read(cx),
    )
}

pub(crate) fn ordered_selected_table_names<T>(
    list_state: &TableSelectionListState,
    selected_tables: &Entity<HashSet<String>>,
    fallback: &Entity<InputState>,
    cx: &Context<T>,
) -> Vec<String> {
    let ordered = ordered_checked_table_names(list_state, selected_tables, cx);
    if ordered.is_empty() {
        split_table_names(&fallback.read(cx).text().to_string())
    } else {
        ordered
    }
}

fn order_selected_tables(tables: &[String], selected: &HashSet<String>) -> Vec<String> {
    tables
        .iter()
        .filter(|table| selected.contains(*table))
        .cloned()
        .collect()
}

pub(crate) fn table_selection_panel(
    title: String,
    list_state: TableSelectionListState,
    selected_tables: Entity<HashSet<String>>,
    cx: &App,
) -> impl IntoElement {
    let visible_tables = list_state.read(cx).delegate().visible_tables().to_vec();
    let button_scope = title.to_lowercase().replace(' ', "-");

    v_flex()
        .flex_1()
        .min_h_0()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .child(div().text_sm().font_semibold().child(title))
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new(format!("table-select-all-{button_scope}"))
                                .small()
                                .child(t!("Common.select_all").to_string())
                                .on_click({
                                    let selected_tables = selected_tables.clone();
                                    let visible_tables = visible_tables.clone();
                                    move |_, _, cx| {
                                        selected_tables.update(cx, |selected, cx| {
                                            *selected = visible_tables.iter().cloned().collect();
                                            cx.notify();
                                        });
                                    }
                                }),
                        )
                        .child(
                            Button::new(format!("table-select-none-{button_scope}"))
                                .small()
                                .child(t!("Common.deselect_all").to_string())
                                .on_click({
                                    let selected_tables = selected_tables.clone();
                                    move |_, _, cx| {
                                        selected_tables.update(cx, |selected, cx| {
                                            selected.clear();
                                            cx.notify();
                                        });
                                    }
                                }),
                        ),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .overflow_hidden()
                .child(
                    List::new(&list_state)
                        .search_placeholder(t!("Common.search").to_string())
                        .size_full(),
                ),
        )
}

pub(crate) struct TableSelectionListDelegate {
    tables: Vec<String>,
    filtered_tables: Vec<String>,
    search_query: String,
    selected_tables: Entity<HashSet<String>>,
    selected_index: Option<IndexPath>,
}

impl TableSelectionListDelegate {
    fn new(selected_tables: Entity<HashSet<String>>) -> Self {
        Self {
            tables: Vec::new(),
            filtered_tables: Vec::new(),
            search_query: String::new(),
            selected_tables,
            selected_index: None,
        }
    }

    fn set_tables(&mut self, tables: Vec<String>) {
        self.tables = tables;
        self.apply_filter();
        self.selected_index = None;
    }

    fn tables(&self) -> &[String] {
        &self.tables
    }

    fn visible_tables(&self) -> &[String] {
        &self.filtered_tables
    }

    fn set_search_query(&mut self, query: &str) {
        self.search_query = query.trim().to_lowercase();
        self.apply_filter();
    }

    fn apply_filter(&mut self) {
        if self.search_query.is_empty() {
            self.filtered_tables = self.tables.clone();
        } else {
            self.filtered_tables = self
                .tables
                .iter()
                .filter(|table| table.to_lowercase().contains(&self.search_query))
                .cloned()
                .collect();
        }
    }
}

impl ListDelegate for TableSelectionListDelegate {
    type Item = ListItem;

    fn items_count(&self, _section: usize, _cx: &App) -> usize {
        self.filtered_tables.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let table = self.filtered_tables.get(ix.row)?;
        let checked = self.selected_tables.read(cx).contains(table);
        Some(table_row(table, checked, self.selected_tables.clone(), cx))
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .p_3()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(t!("Compare.no_tables").to_string())
    }

    fn perform_search(
        &mut self,
        query: &str,
        _window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.set_search_query(query);
        cx.notify();
        Task::ready(())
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

fn table_row(
    table: &str,
    checked: bool,
    selected_tables: Entity<HashSet<String>>,
    cx: &App,
) -> ListItem {
    let table_name = table.to_string();
    let row = h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(Checkbox::new(format!("table-{table_name}")).checked(checked))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .child(table_name.clone()),
        );

    ListItem::new(format!("table-row-{table_name}"))
        .h(px(TABLE_ROW_HEIGHT))
        .child(row)
        .when(checked, |this| this.bg(cx.theme().list_active))
        .on_click(move |_, _, cx| {
            selected_tables.update(cx, |selected, cx| {
                if selected.contains(&table_name) {
                    selected.remove(&table_name);
                } else {
                    selected.insert(table_name.clone());
                }
                cx.notify();
            });
        })
}

fn selected_after_refresh(
    current: &HashSet<String>,
    tables: &[String],
    preferred: &str,
) -> HashSet<String> {
    let mut selected = retain_selected_tables(current, tables);
    if selected.is_empty() {
        if let Some(preferred) = find_table_case_insensitive(tables, preferred) {
            selected.insert(preferred);
        }
    }
    selected
}

fn retain_selected_tables(current: &HashSet<String>, tables: &[String]) -> HashSet<String> {
    tables
        .iter()
        .filter(|table| current.contains(*table))
        .cloned()
        .collect()
}

fn find_table_case_insensitive(tables: &[String], preferred: &str) -> Option<String> {
    let preferred = preferred.trim().to_lowercase();
    if preferred.is_empty() {
        return None;
    }
    tables
        .iter()
        .find(|table| table.to_lowercase() == preferred)
        .cloned()
}

fn split_table_names(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|table| !table.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui::{AppContext, Context, Entity, IntoElement, Render, TestAppContext, Window, div};
    use gpui_component::list::ListDelegate;

    use super::{TableSelectionListState, table_selection_list_state};

    struct TableSelectionTestRoot {
        list_state: TableSelectionListState,
        selected_tables: Entity<HashSet<String>>,
    }

    impl Render for TableSelectionTestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn replace_table_selection_list_keeps_swapped_tables_and_available_items(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let selected_tables = cx.new(|_| HashSet::new());
            TableSelectionTestRoot {
                list_state: table_selection_list_state(selected_tables.clone(), window, cx),
                selected_tables,
            }
        });

        root.update_in(cx, |root, _, cx| {
            super::replace_table_selection_list(
                &root.list_state,
                &root.selected_tables,
                vec![
                    "orders".to_string(),
                    "users".to_string(),
                    "audit_log".to_string(),
                ],
                HashSet::from(["orders".to_string(), "users".to_string()]),
                cx,
            );
        });

        let (tables, selected) = root.read_with(cx, |root, cx| {
            (
                root.list_state.read(cx).delegate().tables().to_vec(),
                root.selected_tables.read(cx).clone(),
            )
        });
        assert_eq!(
            vec![
                "orders".to_string(),
                "users".to_string(),
                "audit_log".to_string()
            ],
            tables
        );
        assert_eq!(
            HashSet::from(["orders".to_string(), "users".to_string()]),
            selected
        );
    }

    #[gpui::test]
    fn table_selection_list_search_filters_visible_tables_case_insensitively(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let selected_tables = cx.new(|_| HashSet::new());
            TableSelectionTestRoot {
                list_state: table_selection_list_state(selected_tables.clone(), window, cx),
                selected_tables,
            }
        });

        root.update_in(cx, |root, window, cx| {
            super::replace_table_selection_list(
                &root.list_state,
                &root.selected_tables,
                vec![
                    "users".to_string(),
                    "orders".to_string(),
                    "user_profiles".to_string(),
                ],
                HashSet::new(),
                cx,
            );
            root.list_state.update(cx, |list, cx| {
                let search = list.delegate_mut().perform_search("USER", window, cx);
                search.detach();
            });
        });

        let visible = root.read_with(cx, |root, cx| {
            root.list_state
                .read(cx)
                .delegate()
                .visible_tables()
                .to_vec()
        });
        assert_eq!(
            vec!["users".to_string(), "user_profiles".to_string()],
            visible
        );
    }

    #[test]
    fn transfer_table_refresh_preserves_an_explicit_empty_selection() {
        let selected = super::retain_selected_tables(
            &HashSet::new(),
            &["users".to_string(), "orders".to_string()],
        );

        assert!(selected.is_empty());
    }

    #[test]
    fn checked_table_order_does_not_synthesize_a_fallback_table() {
        let tables = vec!["users".to_string(), "orders".to_string()];

        assert!(super::order_selected_tables(&tables, &HashSet::new()).is_empty());
        assert_eq!(
            vec!["users".to_string()],
            super::order_selected_tables(&tables, &HashSet::from(["users".to_string()]))
        );
    }
}
