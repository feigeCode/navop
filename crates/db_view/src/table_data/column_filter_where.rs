use std::collections::{HashMap, HashSet};

use db::{ColumnInfo, DatabasePlugin, TableCellValue};
use one_ui::edit_table::{Column, filter_panel::FilterValueKey};

/// 把列头筛选条件编译成作用于整表的 WHERE 片段。
///
/// 只筛当前页已经加载的行时，命中行落在别的分页里，首页就会显示空白，
/// 用户只能逐页翻找（issue #305 的分页反馈）。这里把每列筛选转成
/// `col IN (...)` / `col IS NULL`，交给服务端在整表范围过滤。
///
/// 值是数据库返回的展示文本，统一交给插件格式化（数值裸写、文本按方言转义），
/// 避免把用户手动输入的文本直接拼进 SQL。
pub(super) fn build_column_filter_where_clause(
    plugin: &dyn DatabasePlugin,
    columns: &[Column],
    column_meta: &[ColumnInfo],
    filters: &HashMap<usize, HashSet<FilterValueKey>>,
) -> Option<String> {
    let mut column_indices: Vec<usize> = filters
        .iter()
        .filter(|(_, values)| !values.is_empty())
        .map(|(col_ix, _)| *col_ix)
        .collect();
    column_indices.sort_unstable();

    let mut predicates = Vec::new();
    for col_ix in column_indices {
        let Some(column_name) = columns.get(col_ix).map(|column| column.name.as_ref()) else {
            continue;
        };
        let Some(selected_values) = filters.get(&col_ix) else {
            continue;
        };

        let meta = column_meta.get(col_ix);
        let mut text_literals: Vec<String> = selected_values
            .iter()
            .filter_map(|value| match value {
                FilterValueKey::Text(text) => Some(
                    plugin.format_table_change_value(&TableCellValue::Text(text.clone()), meta),
                ),
                FilterValueKey::Null => None,
            })
            .collect();
        text_literals.sort_unstable();
        text_literals.dedup();

        let quoted_column = plugin.quote_identifier(column_name);
        let mut parts = Vec::new();
        if !text_literals.is_empty() {
            parts.push(format!("{quoted_column} IN ({})", text_literals.join(", ")));
        }
        if selected_values.contains(&FilterValueKey::Null) {
            parts.push(format!("{quoted_column} IS NULL"));
        }
        if !parts.is_empty() {
            predicates.push(format!("({})", parts.join(" OR ")));
        }
    }

    (!predicates.is_empty()).then(|| predicates.join(" AND "))
}

/// 合并用户手输的 WHERE 与列头筛选条件。
///
/// 两段都用括号包住：用户输入里可能有 `OR`，不加括号会改变优先级。
pub(super) fn combine_where_clauses(
    user_clause: &str,
    column_filter: Option<&str>,
) -> Option<String> {
    let user_clause = user_clause.trim();
    let column_filter = column_filter
        .map(str::trim)
        .filter(|clause| !clause.is_empty());

    match (user_clause.is_empty(), column_filter) {
        (true, None) => None,
        (true, Some(column_filter)) => Some(column_filter.to_string()),
        (false, None) => Some(user_clause.to_string()),
        (false, Some(column_filter)) => Some(format!("({user_clause}) AND ({column_filter})")),
    }
}

#[cfg(test)]
mod tests {
    use db::DbManager;
    use one_core::storage::DatabaseType;

    use super::*;

    fn column(name: &str) -> Column {
        Column::new(name.to_string(), name.to_string())
    }

    fn column_info(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            is_nullable: true,
            is_primary_key: false,
            default_value: None,
            comment: None,
            charset: None,
            collation: None,
            is_auto_increment: false,
        }
    }

    fn mysql_plugin() -> std::sync::Arc<dyn DatabasePlugin> {
        DbManager::default()
            .get_plugin(&DatabaseType::MySQL)
            .expect("mysql plugin")
    }

    fn filters(
        entries: &[(usize, Vec<FilterValueKey>)],
    ) -> HashMap<usize, HashSet<FilterValueKey>> {
        entries
            .iter()
            .map(|(col_ix, values)| (*col_ix, values.iter().cloned().collect()))
            .collect()
    }

    #[test]
    fn empty_filters_produce_no_clause() {
        let plugin = mysql_plugin();
        let columns = vec![column("status")];

        assert_eq!(
            None,
            build_column_filter_where_clause(
                plugin.as_ref(),
                &columns,
                &[column_info("status", "VARCHAR")],
                &HashMap::new(),
            )
        );
        assert_eq!(
            None,
            build_column_filter_where_clause(
                plugin.as_ref(),
                &columns,
                &[column_info("status", "VARCHAR")],
                &filters(&[(0, vec![])]),
            )
        );
    }

    #[test]
    fn text_values_are_quoted_and_escaped() {
        let plugin = mysql_plugin();
        let columns = vec![column("owner")];

        let clause = build_column_filter_where_clause(
            plugin.as_ref(),
            &columns,
            &[column_info("owner", "VARCHAR")],
            &filters(&[(0, vec![FilterValueKey::Text("O'Brien".to_string())])]),
        )
        .expect("clause");

        assert_eq!("(`owner` IN ('O''Brien'))", clause);
    }

    #[test]
    fn numeric_columns_use_bare_literals() {
        let plugin = mysql_plugin();
        let columns = vec![column("amount")];

        let clause = build_column_filter_where_clause(
            plugin.as_ref(),
            &columns,
            &[column_info("amount", "INT")],
            &filters(&[(0, vec![FilterValueKey::Text("42".to_string())])]),
        )
        .expect("clause");

        assert_eq!("(`amount` IN (42))", clause);
    }

    #[test]
    fn null_values_become_is_null_and_combine_with_text_values() {
        let plugin = mysql_plugin();
        let columns = vec![column("owner")];

        let clause = build_column_filter_where_clause(
            plugin.as_ref(),
            &columns,
            &[column_info("owner", "VARCHAR")],
            &filters(&[(
                0,
                vec![
                    FilterValueKey::Text("alice".to_string()),
                    FilterValueKey::Null,
                ],
            )]),
        )
        .expect("clause");

        assert_eq!("(`owner` IN ('alice') OR `owner` IS NULL)", clause);
    }

    #[test]
    fn multiple_columns_are_joined_with_and() {
        let plugin = mysql_plugin();
        let columns = vec![column("owner"), column("status")];

        let clause = build_column_filter_where_clause(
            plugin.as_ref(),
            &columns,
            &[
                column_info("owner", "VARCHAR"),
                column_info("status", "VARCHAR"),
            ],
            &filters(&[
                (1, vec![FilterValueKey::Text("open".to_string())]),
                (0, vec![FilterValueKey::Text("alice".to_string())]),
            ]),
        )
        .expect("clause");

        // 列顺序固定为原始列索引顺序，避免 HashSet 迭代顺序导致 SQL 抖动。
        assert_eq!("(`owner` IN ('alice')) AND (`status` IN ('open'))", clause);
    }

    #[test]
    fn unknown_column_index_is_ignored() {
        let plugin = mysql_plugin();

        assert_eq!(
            None,
            build_column_filter_where_clause(
                plugin.as_ref(),
                &[column("owner")],
                &[column_info("owner", "VARCHAR")],
                &filters(&[(3, vec![FilterValueKey::Text("x".to_string())])]),
            )
        );
    }

    #[test]
    fn user_where_is_combined_with_parentheses() {
        assert_eq!(
            None,
            combine_where_clauses("  ", None),
            "两段都为空时不生成 WHERE"
        );
        assert_eq!(
            Some("`owner` IN ('a')".to_string()),
            combine_where_clauses("", Some("`owner` IN ('a')"))
        );
        assert_eq!(
            Some("a = 1".to_string()),
            combine_where_clauses(" a = 1 ", None)
        );
        assert_eq!(
            Some("(a = 1 OR b = 2) AND (`owner` IN ('a'))".to_string()),
            combine_where_clauses("a = 1 OR b = 2", Some("`owner` IN ('a')"))
        );
    }
}
