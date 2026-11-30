use std::collections::HashSet;

use serde_json::Value;

use crate::tree::NodePath;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FieldMatch {
    pub(crate) path: NodePath,
    pub(crate) display_path: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FieldSearch {
    pub(crate) matches: Vec<FieldMatch>,
    pub(crate) visible_paths: HashSet<NodePath>,
    /// 搜索命中的严格祖先自动展开；显式折叠 override 仍优先。
    pub(crate) auto_expand_paths: HashSet<NodePath>,
}

pub(crate) fn search_fields(value: &Value, query: &str) -> FieldSearch {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return FieldSearch::default();
    }

    let mut search = FieldSearch::default();
    visit(
        value,
        &query,
        &mut Vec::new(),
        &mut "$".to_string(),
        &mut search,
    );
    search
}

fn visit(
    value: &Value,
    query: &str,
    path: &mut NodePath,
    display_path: &mut String,
    search: &mut FieldSearch,
) {
    match value {
        Value::Object(object) => {
            for (index, (key, child)) in object.iter().enumerate() {
                path.push(index as u32);
                let original_len = display_path.len();
                append_key_path(display_path, key);
                if key.to_lowercase().contains(query) {
                    search.matches.push(FieldMatch {
                        path: path.clone(),
                        display_path: display_path.clone(),
                    });
                    for ancestor_len in 0..path.len() {
                        let ancestor = path[..ancestor_len].to_vec();
                        search.visible_paths.insert(ancestor.clone());
                        if ancestor_len + 1 < path.len() {
                            search.auto_expand_paths.insert(ancestor);
                        }
                    }
                    search.visible_paths.insert(path.clone());
                }
                visit(child, query, path, display_path, search);
                display_path.truncate(original_len);
                path.pop();
            }
        }
        Value::Array(array) => {
            for (index, child) in array.iter().enumerate() {
                path.push(index as u32);
                let original_len = display_path.len();
                display_path.push_str(&format!("[{index}]"));
                visit(child, query, path, display_path, search);
                display_path.truncate(original_len);
                path.pop();
            }
        }
        _ => {}
    }
}

fn append_key_path(output: &mut String, key: &str) {
    let mut chars = key.chars();
    let simple = chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric());
    if simple {
        output.push('.');
        output.push_str(key);
    } else {
        output.push('[');
        output.push_str(&serde_json::to_string(key).expect("serializing a string cannot fail"));
        output.push(']');
    }
}

pub(crate) fn step_match(current: usize, len: usize, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = current.min(len - 1);
    Some(if forward {
        (current + 1) % len
    } else if current == 0 {
        len - 1
    } else {
        current - 1
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;

    use super::{FieldSearch, search_fields, step_match};
    use crate::tree::NodePath;

    fn paths(search: &FieldSearch) -> HashSet<NodePath> {
        search
            .matches
            .iter()
            .map(|item| item.path.clone())
            .collect()
    }

    #[test]
    fn search_matches_only_object_keys_recursively_and_case_insensitively() {
        let value = json!({
            "User": {
                "rows": [
                    {"Name": "a", "other": {"NAME": "deep"}},
                    {"name": "b"}
                ]
            },
            "username": "outer",
            "name": "root",
            "items": [1, 2],
            "value": "name"
        });
        let result = search_fields(&value, "nAmE");
        assert_eq!(result.matches.len(), 5);
        assert_eq!(
            result
                .matches
                .iter()
                .map(|item| item.display_path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "$.User.rows[0].Name",
                "$.User.rows[0].other.NAME",
                "$.User.rows[1].name",
                "$.username",
                "$.name",
            ]
        );
        assert!(!paths(&result).contains(&vec![]));
    }

    #[test]
    fn filtered_tree_contains_only_ancestors_and_the_matched_field_itself() {
        let value = json!({"outer": {"config": {"secret": 1, "deep": {"config": 2}}}, "other": 3});
        let result = search_fields(&value, "config");
        assert_eq!(result.matches.len(), 2);
        let matched_object = vec![0, 0];
        assert!(result.visible_paths.contains(&matched_object));
        assert!(!result.visible_paths.contains(&vec![0, 0, 0]));
        assert!(result.visible_paths.contains(&vec![0, 0, 1, 0]));
        assert!(!result.visible_paths.contains(&vec![1]));
        assert!(result.auto_expand_paths.contains(&vec![0]));
        assert!(result.auto_expand_paths.contains(&vec![0, 0]));
    }

    #[test]
    fn search_handles_array_roots_and_uses_json_path_key_quoting() {
        let value = json!([{"a.key": 1, "key_normal": 2}, [{"quote\"key": 3}]]);
        let result = search_fields(&value, "key");
        assert_eq!(
            result
                .matches
                .iter()
                .map(|item| item.display_path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "$[0][\"a.key\"]",
                "$[0].key_normal",
                "$[1][0][\"quote\\\"key\"]"
            ]
        );
        assert!(result.visible_paths.contains(&vec![]));
    }

    #[test]
    fn empty_query_and_absent_values_have_clear_empty_results() {
        let value = json!({"name": "alice"});
        let empty = search_fields(&value, "  ");
        assert_eq!(empty.matches.len(), 0);
        assert!(empty.visible_paths.is_empty());
        assert!(empty.auto_expand_paths.is_empty());
        let absent = FieldSearch::default();
        assert_eq!(absent.matches.len(), 0);
        assert!(absent.visible_paths.is_empty());
    }

    #[test]
    fn no_match_reports_zero_instead_of_showing_the_whole_tree() {
        let result = search_fields(&json!({"name": "alice"}), "missing");
        assert_eq!(result.matches.len(), 0);
        assert!(result.visible_paths.is_empty());
        assert!(result.auto_expand_paths.is_empty());
    }

    #[test]
    fn match_navigation_cycles_in_both_directions_and_handles_empty_results() {
        assert_eq!(step_match(0, 3, true), Some(1));
        assert_eq!(step_match(2, 3, true), Some(0));
        assert_eq!(step_match(0, 3, false), Some(2));
        assert_eq!(step_match(1, 3, false), Some(0));
        assert_eq!(step_match(0, 0, true), None);
        assert_eq!(step_match(9, 2, false), Some(0));
    }
}
