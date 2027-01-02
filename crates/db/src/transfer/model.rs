use tokio_util::sync::CancellationToken;

use super::{TransferError, TransferProgressSender};
use crate::{ColumnInfo, DatabasePlugin, DbConnection};

pub const DEFAULT_TRANSFER_PAGE_SIZE: usize = 1000;
pub const DEFAULT_TRANSFER_BATCH_SIZE: usize = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TransferContent {
    #[default]
    StructureAndData,
    DataOnly,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TransferWriteMode {
    #[default]
    Append,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRunStatus {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferTableStatus {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferEndpoint {
    pub connection_id: String,
    pub database: String,
    pub schema: Option<String>,
}

impl TransferEndpoint {
    pub fn new(
        connection_id: impl Into<String>,
        database: impl Into<String>,
        schema: Option<String>,
    ) -> Self {
        Self {
            connection_id: connection_id.into(),
            database: database.into(),
            schema,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableTransferSpec {
    pub source_table: String,
    pub target_table: String,
}

impl TableTransferSpec {
    pub fn new(source_table: impl Into<String>, target_table: impl Into<String>) -> Self {
        Self {
            source_table: source_table.into(),
            target_table: target_table.into(),
        }
    }

    pub fn same(table: impl Into<String>) -> Self {
        let table = table.into();
        Self::new(table.clone(), table)
    }
}

#[derive(Debug, Clone)]
pub struct TransferRequest {
    pub source: TransferEndpoint,
    pub target: TransferEndpoint,
    pub tables: Vec<TableTransferSpec>,
    pub content: TransferContent,
    pub write_mode: TransferWriteMode,
    pub page_size: usize,
    pub rows_per_insert: usize,
    pub cancellation: CancellationToken,
    pub progress: Option<TransferProgressSender>,
}

impl TransferRequest {
    pub fn new(
        source: TransferEndpoint,
        target: TransferEndpoint,
        tables: Vec<TableTransferSpec>,
    ) -> Self {
        Self {
            source,
            target,
            tables,
            content: TransferContent::StructureAndData,
            write_mode: TransferWriteMode::Append,
            page_size: DEFAULT_TRANSFER_PAGE_SIZE,
            rows_per_insert: DEFAULT_TRANSFER_BATCH_SIZE,
            cancellation: CancellationToken::new(),
            progress: None,
        }
    }

    pub fn content(mut self, content: TransferContent) -> Self {
        self.content = content;
        self
    }

    pub fn page_sizes(mut self, page_size: usize, rows_per_insert: usize) -> Self {
        self.page_size = page_size;
        self.rows_per_insert = rows_per_insert;
        self
    }
}

pub struct TransferConnection<'a> {
    pub plugin: &'a dyn DatabasePlugin,
    pub connection: &'a dyn DbConnection,
    pub endpoint: &'a TransferEndpoint,
}

impl<'a> TransferConnection<'a> {
    pub fn new(
        plugin: &'a dyn DatabasePlugin,
        connection: &'a dyn DbConnection,
        endpoint: &'a TransferEndpoint,
    ) -> Self {
        Self {
            plugin,
            connection,
            endpoint,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransferColumnPlan {
    pub source: ColumnInfo,
    pub target: ColumnInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferTableAction {
    CreateAndAppend,
    Append,
}

#[derive(Debug, Clone)]
pub struct TransferTablePlan {
    pub source_table: String,
    pub target_table: String,
    pub action: TransferTableAction,
    pub create_sql: Option<String>,
    pub columns: Vec<TransferColumnPlan>,
    pub key_columns: Vec<String>,
    pub dependencies: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TransferPlan {
    pub tables: Vec<TransferTablePlan>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TransferTableResult {
    pub source_table: String,
    pub target_table: String,
    pub status: TransferTableStatus,
    pub created_table: bool,
    pub rows_transferred: u64,
    pub warnings: Vec<String>,
}

impl TransferTableResult {
    pub(crate) fn from_plan(plan: &TransferTablePlan, status: TransferTableStatus) -> Self {
        Self {
            source_table: plan.source_table.clone(),
            target_table: plan.target_table.clone(),
            status,
            created_table: false,
            rows_transferred: 0,
            warnings: plan.warnings.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransferResult {
    pub status: TransferRunStatus,
    pub tables: Vec<TransferTableResult>,
    pub error: Option<TransferError>,
    pub warnings: Vec<String>,
    pub elapsed_ms: u128,
}
