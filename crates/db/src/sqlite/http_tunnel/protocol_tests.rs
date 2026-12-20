use super::protocol::{
    NAVICAT_PROTOCOL_VERSION, ProtocolError, WireCell, parse_connect_response, parse_query_response,
};
use super::test_fixtures::{
    block, connect_response, exec_response, header, query_response, result_header, server_error,
};

#[test]
fn connect_response_requires_navicat_203_and_consumes_connection_info() {
    parse_connect_response(&connect_response()).unwrap();

    let mut wrong_magic = connect_response();
    wrong_magic[3] = 2;
    assert_eq!(
        Err(ProtocolError::InvalidMagic(1026)),
        parse_connect_response(&wrong_magic)
    );

    let mut wrong_version = connect_response();
    wrong_version[4..6].copy_from_slice(&(NAVICAT_PROTOCOL_VERSION + 1).to_be_bytes());
    assert_eq!(
        Err(ProtocolError::UnsupportedVersion(204)),
        parse_connect_response(&wrong_version)
    );
}

#[test]
fn query_response_decodes_every_sqlite_storage_class_without_stringifying_blobs() {
    let statement = parse_query_response(&query_response()).unwrap();

    assert_eq!(0, statement.rows_affected);
    assert_eq!(
        vec!["id", "score", "name", "payload", "missing"],
        statement.columns
    );
    assert_eq!(1, statement.rows.len());
    assert_eq!(
        vec![
            WireCell {
                value: Some(b"42".to_vec()),
                sqlite_type: 1
            },
            WireCell {
                value: Some(b"1.5".to_vec()),
                sqlite_type: 2
            },
            WireCell {
                value: Some(b"hello".to_vec()),
                sqlite_type: 3
            },
            WireCell {
                value: Some(b"\x00\xff".to_vec()),
                sqlite_type: 4
            },
            WireCell {
                value: None,
                sqlite_type: 5
            },
        ],
        statement.rows[0]
    );
}

#[test]
fn exec_response_returns_affected_rows() {
    let statement = parse_query_response(&exec_response(7)).unwrap();

    assert_eq!(7, statement.rows_affected);
    assert!(statement.columns.is_empty());
    assert!(statement.rows.is_empty());
}

#[test]
fn tunnel_errors_preserve_code_and_message_without_accepting_more_payload() {
    assert_eq!(
        Err(ProtocolError::Server {
            code: 202,
            message: "Database file does not exist".into(),
        }),
        parse_connect_response(&server_error(202, "Database file does not exist"))
    );

    let mut query_error = header(0);
    query_error.extend_from_slice(&result_header(1, 0, 0, 0, 0));
    query_error.extend_from_slice(&block(b"near SELECT: syntax error"));
    query_error.push(0);
    assert_eq!(
        Err(ProtocolError::Server {
            code: 1,
            message: "near SELECT: syntax error".into(),
        }),
        parse_query_response(&query_error)
    );
}

#[test]
fn every_truncated_prefix_is_rejected_without_panicking() {
    let response = query_response();

    for len in 0..response.len() {
        assert!(
            parse_query_response(&response[..len]).is_err(),
            "prefix of {len} bytes should be rejected"
        );
    }
    parse_query_response(&response).unwrap();
}

#[test]
fn rejects_invalid_block_lengths_trailing_data_and_unexpected_continuation() {
    let mut impossible_length = header(0);
    impossible_length.extend_from_slice(&[254, 0, 0, 16, 0]);
    impossible_length.extend_from_slice(b"short");
    assert!(parse_query_response(&impossible_length).is_err());

    let mut trailing = exec_response(0);
    trailing.push(1);
    assert_eq!(
        Err(ProtocolError::TrailingBytes),
        parse_query_response(&trailing)
    );

    let mut continuation = exec_response(0);
    let last = continuation.len() - 1;
    continuation[last] = 1;
    assert!(parse_query_response(&continuation).is_err());
}

#[test]
fn rejects_unknown_storage_classes_and_row_count_mismatches() {
    let mut unknown_type = query_response();
    let type_offset = unknown_type.len() - 1 - 4;
    unknown_type[type_offset..type_offset + 4].copy_from_slice(&99_i32.to_be_bytes());
    assert!(parse_query_response(&unknown_type).is_err());

    let mut missing_row = query_response();
    let rows_offset = 16 + 16;
    missing_row[rows_offset..rows_offset + 4].copy_from_slice(&2_u32.to_be_bytes());
    assert!(parse_query_response(&missing_row).is_err());
}
