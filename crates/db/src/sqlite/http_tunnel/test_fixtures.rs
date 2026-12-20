pub(crate) fn block(value: &[u8]) -> Vec<u8> {
    let mut bytes = if value.len() < 254 {
        vec![value.len() as u8]
    } else {
        let mut bytes = vec![254];
        bytes.extend_from_slice(&(value.len() as u32).to_be_bytes());
        bytes
    };
    bytes.extend_from_slice(value);
    bytes
}

pub(crate) fn header(error_code: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&1111_u32.to_be_bytes());
    bytes.extend_from_slice(&203_u16.to_be_bytes());
    bytes.extend_from_slice(&error_code.to_be_bytes());
    bytes.extend_from_slice(&[0; 6]);
    bytes
}

pub(crate) fn connect_response() -> Vec<u8> {
    let mut bytes = header(0);
    for _ in 0..3 {
        bytes.extend_from_slice(&block(b"3.45.1"));
    }
    bytes
}

pub(crate) fn exec_response(rows_affected: u32) -> Vec<u8> {
    let mut bytes = header(0);
    bytes.extend_from_slice(&result_header(0, rows_affected, 0, 0, 0));
    bytes.extend_from_slice(&block(b""));
    bytes.push(0);
    bytes
}

pub(crate) fn query_response() -> Vec<u8> {
    let mut bytes = header(0);
    bytes.extend_from_slice(&result_header(0, 0, 0, 5, 1));
    for name in ["id", "score", "name", "payload", "missing"] {
        bytes.extend_from_slice(&block(name.as_bytes()));
        bytes.extend_from_slice(&block(b""));
        bytes.extend_from_slice(&5_i32.to_be_bytes());
        bytes.extend_from_slice(&0_i32.to_be_bytes());
        bytes.extend_from_slice(&0_i32.to_be_bytes());
    }
    for (value, sqlite_type) in [
        (Some(&b"42"[..]), 1_i32),
        (Some(&b"1.5"[..]), 2),
        (Some(&b"hello"[..]), 3),
        (Some(&b"\x00\xff"[..]), 4),
        (None, 5),
    ] {
        match value {
            Some(value) => bytes.extend_from_slice(&block(value)),
            None => bytes.push(255),
        }
        bytes.extend_from_slice(&sqlite_type.to_be_bytes());
    }
    bytes.push(0);
    bytes
}

pub(crate) fn query_error_response(message: &str) -> Vec<u8> {
    let mut bytes = header(0);
    bytes.extend_from_slice(&result_header(1, 0, 0, 0, 0));
    bytes.extend_from_slice(&block(message.as_bytes()));
    bytes.push(0);
    bytes
}

pub(crate) fn server_error(code: u32, message: &str) -> Vec<u8> {
    let mut bytes = header(code);
    bytes.extend_from_slice(&block(message.as_bytes()));
    bytes
}

pub(crate) fn result_header(
    error_code: u32,
    affected_rows: u32,
    insert_id: u32,
    fields: u32,
    rows: u32,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    for value in [error_code, affected_rows, insert_id, fields, rows] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    bytes.extend_from_slice(&[0; 12]);
    bytes
}
