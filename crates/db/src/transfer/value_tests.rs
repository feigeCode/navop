use super::project_page;
use crate::import_export::formats::sql_export::{
    render_insert_statements, render_transfer_insert_statements,
};
use crate::mysql::MySqlPlugin;
use crate::postgresql::PostgresPlugin;
use crate::transfer::{TransferColumnPlan, TransferTableAction, TransferTablePlan};
use crate::{BinaryCell, ColumnInfo, QueryColumnMeta, QueryResult};

fn column(name: &str, data_type: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: data_type.into(),
        is_nullable: true,
        is_primary_key: false,
        default_value: None,
        comment: None,
        charset: None,
        collation: None,
        is_auto_increment: false,
    }
}

fn plan() -> TransferTablePlan {
    let columns = [column("name", "TEXT"), column("payload", "BLOB")]
        .into_iter()
        .map(|column| TransferColumnPlan {
            source: column.clone(),
            target: column,
        })
        .collect();
    TransferTablePlan {
        source_table: "items".into(),
        target_table: "items".into(),
        action: TransferTableAction::Append,
        create_sql: None,
        columns,
        key_columns: Vec::new(),
        dependencies: Vec::new(),
        warnings: Vec::new(),
    }
}

#[test]
fn transfer_projection_preserves_null_empty_text_and_binary() {
    let page = QueryResult {
        sql: "SELECT name, payload FROM items".into(),
        columns: vec!["name".into(), "payload".into()],
        column_meta: vec![
            QueryColumnMeta::new("name", "TEXT"),
            QueryColumnMeta::new("payload", "BLOB"),
        ],
        rows: vec![vec![Some(String::new()), None], vec![None, None]],
        binary_cells: vec![BinaryCell {
            row_index: 1,
            column_index: 1,
            bytes: vec![0xff],
        }],
        elapsed_ms: 0,
        typed_batch: None,
    };

    let projected = project_page(&page, &plan()).expect("valid projection");
    let sql = render_insert_statements(&MySqlPlugin::new(), "`app`.`items`", &projected, 10)
        .expect("render insert");

    assert_eq!(projected.rows[0][0].as_deref(), Some(""));
    assert_eq!(projected.rows[0][1], None);
    assert!(sql.contains("('', NULL)"), "{sql}");
    assert!(sql.contains("X'ff'"), "{sql}");
    assert!(sql.starts_with("INSERT INTO `app`.`items`"), "{sql}");
}

#[test]
fn postgres_transfer_insert_overrides_identity_values_without_rewriting_cells() {
    let query_result = QueryResult {
        sql: "SELECT id, note FROM items".into(),
        columns: vec!["id".into(), "note".into()],
        column_meta: vec![
            QueryColumnMeta::new("id", "INT"),
            QueryColumnMeta::new("note", "TEXT"),
        ],
        rows: vec![vec![Some("1".into()), Some("a) VALUES b".into())]],
        ..Default::default()
    };

    let sql =
        render_transfer_insert_statements(&PostgresPlugin::new(), "public.items", &query_result, 1)
            .expect("render transfer insert");

    assert!(sql.contains("OVERRIDING SYSTEM VALUE VALUES"), "{sql}");
    assert!(sql.contains("'a) VALUES b'"), "{sql}");
    assert!(
        !sql.contains("'a) OVERRIDING SYSTEM VALUE VALUES b'"),
        "{sql}"
    );
}
