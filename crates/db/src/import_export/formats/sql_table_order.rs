//! SQL 转储的表顺序：按外键依赖把被引用表排在前面。
//!
//! 整库/整模式转储时，表原本按名称顺序输出，而 `CREATE TABLE` 里内联了外键。
//! 一旦子表名称排在父表之前（例如 `orders` 引用 `users`），回放就会报
//! `relation "users" does not exist`；数据插入同样会先于父表行而违反外键。
//! 这里用插件已有的 `list_foreign_keys` 建依赖图，做稳定拓扑排序。

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::connection::DbConnection;
use crate::{DatabasePlugin, ForeignKeyDefinition};

/// 按外键依赖重排待转储的表；取不到依赖信息时保持原顺序。
///
/// 依赖逐表查询（每张导出表一次 `list_foreign_keys` 往返），大库整库转储会有
/// 明显元数据开销；暂可接受，后续可换成一次取全 schema 外键的批量接口。
pub(crate) async fn order_tables_by_foreign_keys(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    database: &str,
    schema: Option<&str>,
    tables: &[String],
) -> Vec<String> {
    let dependencies = collect_dependencies(plugin, connection, database, schema, tables).await;
    topological_order(tables, &dependencies)
}

/// 收集「表 -> 它引用的导出内表」依赖边。
async fn collect_dependencies(
    plugin: &dyn DatabasePlugin,
    connection: &dyn DbConnection,
    database: &str,
    schema: Option<&str>,
    tables: &[String],
) -> HashMap<String, HashSet<String>> {
    let exporting: HashSet<&str> = tables.iter().map(String::as_str).collect();
    let mut dependencies = HashMap::new();
    for table in tables {
        let foreign_keys = match plugin
            .list_foreign_keys(
                connection,
                database,
                schema.map(str::to_string),
                table.as_str(),
            )
            .await
        {
            Ok(foreign_keys) => foreign_keys,
            // 依赖信息缺失时宁可保持原顺序（与修复前一致），不阻断转储。
            Err(error) => {
                tracing::warn!(
                    table = table.as_str(),
                    %error,
                    "failed to list foreign keys; keeping original dump order"
                );
                continue;
            }
        };
        let parents = dependencies
            .entry(table.clone())
            .or_insert_with(HashSet::new);
        for foreign_key in foreign_keys {
            let parent = foreign_key.ref_table.as_str();
            // 自引用和跨 schema/导出集之外的引用不参与排序。
            if parent == table || !exporting.contains(parent) {
                continue;
            }
            if references_exported_schema(&foreign_key, schema) {
                parents.insert(foreign_key.ref_table);
            }
        }
    }
    dependencies
}

/// 引用是否落在本次导出的 schema 内。`None` 表示目标为当前 schema。
///
/// 不同引擎存储标识符的大小写不一致（Oracle 默认存大写、PG 保留创建时大小写），
/// 而导出的 schema 参数来自界面，因此这里按 ASCII 大小写不敏感比较。
fn references_exported_schema(foreign_key: &ForeignKeyDefinition, schema: Option<&str>) -> bool {
    match (schema, foreign_key.ref_schema.as_deref()) {
        (None, _) => true,
        (Some(_), None) => true,
        (Some(schema), Some(reference)) => reference.eq_ignore_ascii_case(schema),
    }
}

/// 稳定拓扑排序：同层表保持传入顺序；环内表无法排序时按原顺序追加在最后。
fn topological_order(
    tables: &[String],
    dependencies: &HashMap<String, HashSet<String>>,
) -> Vec<String> {
    let index_by_name: HashMap<&str, usize> = tables
        .iter()
        .enumerate()
        .map(|(index, table)| (table.as_str(), index))
        .collect();
    let mut indegree = vec![0usize; tables.len()];
    let mut children = vec![Vec::new(); tables.len()];
    for (child, table) in tables.iter().enumerate() {
        let Some(parents) = dependencies.get(table) else {
            continue;
        };
        for parent in parents {
            let Some(&parent_index) = index_by_name.get(parent.as_str()) else {
                continue;
            };
            if parent_index != child {
                children[parent_index].push(child);
                indegree[child] += 1;
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<usize>> = indegree
        .iter()
        .enumerate()
        .filter(|(_, degree)| **degree == 0)
        .map(|(index, _)| Reverse(index))
        .collect();
    let mut ordered = Vec::with_capacity(tables.len());
    let mut emitted = vec![false; tables.len()];
    while let Some(Reverse(index)) = ready.pop() {
        ordered.push(index);
        emitted[index] = true;
        for &child in &children[index] {
            indegree[child] -= 1;
            if indegree[child] == 0 {
                ready.push(Reverse(child));
            }
        }
    }
    // 环形外键（A->B->A）无法拓扑排序，保留原顺序，避免静默丢表。
    if ordered.len() < tables.len() {
        for (index, is_emitted) in emitted.iter().enumerate() {
            if !is_emitted {
                ordered.push(index);
            }
        }
    }
    ordered
        .into_iter()
        .map(|index| tables[index].clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependency(edges: &[(&str, &[&str])]) -> HashMap<String, HashSet<String>> {
        edges
            .iter()
            .map(|(table, parents)| {
                (
                    table.to_string(),
                    parents.iter().map(|parent| parent.to_string()).collect(),
                )
            })
            .collect()
    }

    fn names(tables: &[&str]) -> Vec<String> {
        tables.iter().map(|table| table.to_string()).collect()
    }

    #[test]
    fn referenced_tables_are_dumped_first() {
        let tables = names(&["orders", "users"]);
        let order = topological_order(&tables, &dependency(&[("orders", &["users"])]));
        assert_eq!(names(&["users", "orders"]), order);
    }

    #[test]
    fn tables_without_dependencies_keep_original_order() {
        let tables = names(&["zeta", "alpha", "mid"]);
        assert_eq!(tables, topological_order(&tables, &dependency(&[])));
    }

    #[test]
    fn chains_are_ordered_from_root_to_leaf() {
        let tables = names(&["child", "middle", "root"]);
        let order = topological_order(
            &tables,
            &dependency(&[("child", &["middle"]), ("middle", &["root"])]),
        );
        assert_eq!(names(&["root", "middle", "child"]), order);
    }

    #[test]
    fn same_level_tables_keep_input_order() {
        let tables = names(&["child_b", "child_a", "parent"]);
        let order = topological_order(
            &tables,
            &dependency(&[("child_b", &["parent"]), ("child_a", &["parent"])]),
        );
        assert_eq!(names(&["parent", "child_b", "child_a"]), order);
    }

    #[test]
    fn cycles_fall_back_to_original_order_without_dropping_tables() {
        let tables = names(&["a", "b", "c"]);
        let order = topological_order(&tables, &dependency(&[("a", &["b"]), ("b", &["a"])]));
        // 无依赖的 c 先出；环内 a、b 无法排序，按原序追加，且不丢表。
        assert_eq!(names(&["c", "a", "b"]), order);
        assert_eq!(tables.len(), order.len());
    }

    #[test]
    fn self_references_are_ignored() {
        let tables = names(&["nodes"]);
        let order = topological_order(&tables, &dependency(&[("nodes", &["nodes"])]));
        assert_eq!(tables, order);
    }

    #[test]
    fn references_outside_the_export_set_are_ignored() {
        let tables = names(&["orders"]);
        let order = topological_order(&tables, &dependency(&[("orders", &["users"])]));
        assert_eq!(tables, order);
    }

    #[test]
    fn schema_matching_ignores_identifier_case() {
        let foreign_key = ForeignKeyDefinition {
            name: "orders_user_id_fkey".to_string(),
            columns: vec!["user_id".to_string()],
            ref_table: "users".to_string(),
            ref_schema: Some("APP".to_string()),
            ref_columns: vec!["id".to_string()],
            on_delete: "NO ACTION".to_string(),
            on_update: "NO ACTION".to_string(),
        };
        assert!(references_exported_schema(&foreign_key, Some("app")));
        assert!(references_exported_schema(&foreign_key, None));
        assert!(!references_exported_schema(&foreign_key, Some("other")));
    }
}
