use one_core::storage::DatabaseType;

use super::validate_transfer_request;
use crate::transfer::{TableTransferSpec, TransferEndpoint, TransferRequest};

fn request() -> TransferRequest {
    TransferRequest::new(
        TransferEndpoint::new("source", "app", None),
        TransferEndpoint::new("target", "warehouse", None),
        vec![TableTransferSpec::same("users")],
    )
}

#[test]
fn transfer_validation_rejects_duplicate_target_names() {
    let mut request = request();
    request.tables = vec![
        TableTransferSpec::new("users_2024", "users"),
        TableTransferSpec::new("users_2025", "USERS"),
    ];

    let error = validate_transfer_request(&request, &DatabaseType::MySQL, &DatabaseType::SQLite)
        .expect_err("duplicate targets must fail");

    assert!(error.message.contains("multiple source tables"));
}

#[test]
fn transfer_validation_rejects_same_source_and_target_table() {
    let request = TransferRequest::new(
        TransferEndpoint::new("same", "app", Some("public".into())),
        TransferEndpoint::new("same", "app", Some("public".into())),
        vec![TableTransferSpec::same("users")],
    );

    assert!(
        validate_transfer_request(
            &request,
            &DatabaseType::PostgreSQL,
            &DatabaseType::PostgreSQL
        )
        .is_err()
    );
}

#[test]
fn transfer_validation_allows_same_endpoint_with_different_table() {
    let request = TransferRequest::new(
        TransferEndpoint::new("same", "app", None),
        TransferEndpoint::new("same", "app", None),
        vec![TableTransferSpec::new("users", "users_copy")],
    );

    assert!(
        validate_transfer_request(&request, &DatabaseType::SQLite, &DatabaseType::SQLite).is_ok()
    );
}

#[test]
fn transfer_validation_rejects_zero_page_size_before_io() {
    let request = request().page_sizes(0, 10);

    let error = validate_transfer_request(&request, &DatabaseType::MySQL, &DatabaseType::MySQL)
        .expect_err("zero page size must fail");

    assert!(error.message.contains("must be positive"));
}

#[test]
fn transfer_validation_rejects_unsupported_database_type() {
    let request = request();

    assert!(
        validate_transfer_request(&request, &DatabaseType::Oracle, &DatabaseType::SQLite).is_err()
    );
}
