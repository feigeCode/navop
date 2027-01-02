use super::*;

#[test]
fn transfer_window_derives_selected_table_from_source_node() {
    let node = DbNode::new(
        "table-users",
        "users",
        DbNodeType::Table,
        "source-connection".into(),
        one_core::storage::DatabaseType::SQLite,
    )
    .with_metadata(std::collections::HashMap::from([(
        "table".to_string(),
        "users".to_string(),
    )]));

    let selected = initial_selected_tables(&node);

    assert!(selected.contains("users"));
}
