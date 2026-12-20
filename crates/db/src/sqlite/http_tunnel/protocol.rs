//! Decoder for the existing Navicat `ntunnel_sqlite.php` `versionNum=203` protocol.
//! This module is client-only; Navop does not install or distribute a server script.

use thiserror::Error;

pub(crate) const NAVICAT_PROTOCOL_VERSION: u16 = 203;
const NAVICAT_MAGIC: u32 = 1111;
const MAX_RESULT_COLUMNS: usize = 4096;
const CONNECTION_INFO_BLOCKS: usize = 3;

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ProtocolError {
    #[error("truncated Navicat response at byte {0}")]
    Truncated(usize),
    #[error("invalid Navicat response magic: {0}")]
    InvalidMagic(u32),
    #[error("unsupported Navicat tunnel version: {0}")]
    UnsupportedVersion(u16),
    #[error("Navicat tunnel error {code}: {message}")]
    Server { code: u32, message: String },
    #[error("malformed Navicat response: {0}")]
    Malformed(&'static str),
    #[error("Navicat response contains trailing bytes")]
    TrailingBytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WireCell {
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) sqlite_type: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProtocolStatement {
    pub(crate) rows_affected: u64,
    pub(crate) columns: Vec<String>,
    pub(crate) rows: Vec<Vec<WireCell>>,
}

pub(crate) fn parse_connect_response(bytes: &[u8]) -> Result<(), ProtocolError> {
    let mut cursor = response_cursor(bytes)?;
    for _ in 0..CONNECTION_INFO_BLOCKS {
        cursor.read_block()?;
    }
    cursor.finish()
}

pub(crate) fn parse_query_response(bytes: &[u8]) -> Result<ProtocolStatement, ProtocolError> {
    let mut cursor = response_cursor(bytes)?;
    let error_code = cursor.read_u32()?;
    let rows_affected = u64::from(cursor.read_u32()?);
    let _insert_id = cursor.read_u32()?;
    let column_count = cursor.read_u32()?;
    let row_count = cursor.read_u32()?;
    cursor.take(12)?;

    let statement = if error_code != 0 {
        return Err(server_error(&mut cursor, error_code)?);
    } else if column_count > 0 {
        let columns = read_columns(&mut cursor, column_count)?;
        let rows = read_rows(&mut cursor, column_count, row_count)?;
        ProtocolStatement {
            rows_affected,
            columns,
            rows,
        }
    } else {
        cursor.read_block()?;
        ProtocolStatement {
            rows_affected,
            columns: Vec::new(),
            rows: Vec::new(),
        }
    };

    if cursor.read_u8()? != 0 {
        return Err(ProtocolError::Malformed(
            "unexpected continuation after a single query",
        ));
    }
    cursor.finish()?;
    Ok(statement)
}

fn response_cursor(bytes: &[u8]) -> Result<Cursor<'_>, ProtocolError> {
    let mut cursor = Cursor::new(bytes);
    let magic = cursor.read_u32()?;
    if magic != NAVICAT_MAGIC {
        return Err(ProtocolError::InvalidMagic(magic));
    }
    let version = cursor.read_u16()?;
    if version != NAVICAT_PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let error_code = cursor.read_u32()?;
    cursor.take(6)?;
    if error_code != 0 {
        return Err(server_error(&mut cursor, error_code)?);
    }
    Ok(cursor)
}

fn server_error(cursor: &mut Cursor<'_>, code: u32) -> Result<ProtocolError, ProtocolError> {
    let message = String::from_utf8_lossy(&cursor.read_block()?).into_owned();
    Ok(ProtocolError::Server { code, message })
}

fn read_columns(cursor: &mut Cursor<'_>, count: u32) -> Result<Vec<String>, ProtocolError> {
    let count = usize::try_from(count)
        .map_err(|_| ProtocolError::Malformed("column count exceeds this platform"))?;
    if count > MAX_RESULT_COLUMNS {
        return Err(ProtocolError::Malformed("too many result columns"));
    }
    let mut columns = Vec::with_capacity(count);
    for _ in 0..count {
        let name = String::from_utf8(cursor.read_block()?)
            .map_err(|_| ProtocolError::Malformed("column name is not UTF-8"))?;
        cursor.read_block()?;
        cursor.take(12)?;
        columns.push(name);
    }
    Ok(columns)
}

fn read_rows(
    cursor: &mut Cursor<'_>,
    column_count: u32,
    row_count: u32,
) -> Result<Vec<Vec<WireCell>>, ProtocolError> {
    let column_count = usize::try_from(column_count)
        .map_err(|_| ProtocolError::Malformed("column count exceeds this platform"))?;
    let row_count = usize::try_from(row_count)
        .map_err(|_| ProtocolError::Malformed("row count exceeds this platform"))?;
    let mut rows = Vec::new();
    for _ in 0..row_count {
        let mut row = Vec::with_capacity(column_count);
        for _ in 0..column_count {
            row.push(read_cell(cursor)?);
        }
        rows.push(row);
    }
    Ok(rows)
}

fn read_cell(cursor: &mut Cursor<'_>) -> Result<WireCell, ProtocolError> {
    let marker = cursor.read_u8()?;
    let value = if marker == 255 {
        None
    } else {
        Some(cursor.read_block_body(marker)?)
    };
    let sqlite_type = cursor.read_i32()?;
    if !matches!(sqlite_type, -2 | 1 | 2 | 3 | 4 | 5) {
        return Err(ProtocolError::Malformed("unknown SQLite storage class"));
    }
    Ok(WireCell { value, sqlite_type })
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ProtocolError> {
        let start = self.offset;
        let end = start
            .checked_add(len)
            .ok_or(ProtocolError::Truncated(start))?;
        let bytes = self
            .bytes
            .get(start..end)
            .ok_or(ProtocolError::Truncated(start))?;
        self.offset = end;
        Ok(bytes)
    }

    fn read_u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, ProtocolError> {
        Ok(u16::from_be_bytes(
            self.take(2)?
                .try_into()
                .map_err(|_| ProtocolError::Truncated(self.offset))?,
        ))
    }

    fn read_u32(&mut self) -> Result<u32, ProtocolError> {
        Ok(u32::from_be_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| ProtocolError::Truncated(self.offset))?,
        ))
    }

    fn read_i32(&mut self) -> Result<i32, ProtocolError> {
        Ok(i32::from_be_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| ProtocolError::Truncated(self.offset))?,
        ))
    }

    fn read_block(&mut self) -> Result<Vec<u8>, ProtocolError> {
        let marker = self.read_u8()?;
        if marker == 255 {
            return Err(ProtocolError::Malformed("NULL marker cannot start a block"));
        }
        self.read_block_body(marker)
    }

    fn read_block_body(&mut self, marker: u8) -> Result<Vec<u8>, ProtocolError> {
        let len = match marker {
            0..=253 => usize::from(marker),
            254 => usize::try_from(self.read_u32()?)
                .map_err(|_| ProtocolError::Malformed("block length exceeds this platform"))?,
            255 => return Err(ProtocolError::Malformed("invalid block marker")),
        };
        Ok(self.take(len)?.to_vec())
    }

    fn finish(&self) -> Result<(), ProtocolError> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(ProtocolError::TrailingBytes)
        }
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
}
