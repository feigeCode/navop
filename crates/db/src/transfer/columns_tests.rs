use one_core::storage::DatabaseType;

use super::ColumnMappingContext;
use crate::ColumnInfo;

fn source_column() -> ColumnInfo {
    ColumnInfo {
        name: "id".into(),
        data_type: "integer".into(),
        is_nullable: false,
        is_primary_key: true,
        default_value: Some("nextval('source_id_seq'::regclass)".into()),
        comment: None,
        charset: None,
        collation: None,
        is_auto_increment: true,
    }
}

#[test]
fn auto_increment_column_does_not_reuse_source_sequence_default() {
    let mapping = ColumnMappingContext {
        source_type: &DatabaseType::PostgreSQL,
        target_type: &DatabaseType::PostgreSQL,
        case_sensitive: false,
    };
    let mapped = mapping
        .missing_columns(&[source_column()])
        .expect("safe mapping");

    let design = mapping.table_design(
        &crate::transfer::TransferEndpoint::new("target", "app", Some("public".into())),
        "items",
        &mapped.columns,
    );

    assert!(design.columns[0].is_auto_increment);
    assert!(design.columns[0].default_value.is_none());
    assert!(design.columns[0].is_primary_key);
}

#[test]
fn cross_dialect_auto_increment_is_rejected_instead_of_downgraded() {
    let mapping = ColumnMappingContext {
        source_type: &DatabaseType::MySQL,
        target_type: &DatabaseType::PostgreSQL,
        case_sensitive: false,
    };
    let mut source = source_column();
    source.data_type = "int".into();
    source.default_value = Some("0".into());

    let error = match mapping.missing_columns(&[source]) {
        Ok(_) => panic!("cross-dialect automatic generation must be blocked"),
        Err(error) => error,
    };

    assert!(error.contains("automatic value generation"), "{error}");
}

#[test]
fn cross_dialect_mapping_still_drops_plain_source_defaults() {
    let mapping = ColumnMappingContext {
        source_type: &DatabaseType::MySQL,
        target_type: &DatabaseType::PostgreSQL,
        case_sensitive: false,
    };
    let mut source = source_column();
    source.data_type = "int".into();
    source.default_value = Some("0".into());
    source.is_auto_increment = false;

    let mapped = mapping.missing_columns(&[source]).expect("safe mapping");

    assert!(mapped.columns[0].target.default_value.is_none());
    assert_eq!(mapped.warnings.len(), 1);
}

#[test]
fn existing_target_rejects_missing_required_column() {
    let mapping = ColumnMappingContext {
        source_type: &DatabaseType::MySQL,
        target_type: &DatabaseType::MySQL,
        case_sensitive: false,
    };
    let mut target = source_column();
    target.name = "required_target".into();
    target.is_auto_increment = false;
    target.default_value = None;

    let error = mapping
        .existing_columns(&[source_column()], &[target])
        .expect_err("missing source mapping must fail");

    assert!(error.contains("target column `id` is missing"));
}
