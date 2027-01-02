#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStage {
    Validation,
    Preflight,
    Read,
    CreateTable,
    Write,
    Commit,
    Cleanup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferError {
    pub table: Option<String>,
    pub stage: TransferStage,
    pub message: String,
}

impl TransferError {
    pub fn new(stage: TransferStage, message: impl Into<String>) -> Self {
        Self {
            table: None,
            stage,
            message: message.into(),
        }
    }

    pub fn for_table(
        stage: TransferStage,
        table: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            table: Some(table.into()),
            stage,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.table {
            Some(table) => write!(f, "table `{table}` {:?}: {}", self.stage, self.message),
            None => write!(f, "{:?}: {}", self.stage, self.message),
        }
    }
}

impl std::error::Error for TransferError {}
