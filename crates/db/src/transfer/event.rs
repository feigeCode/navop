use super::TransferRunStatus;

#[derive(Debug, Clone)]
pub enum TransferProgressEvent {
    TableStarted {
        table: String,
        table_index: usize,
        total_tables: usize,
    },
    TableCreated {
        table: String,
    },
    RowsTransferred {
        table: String,
        rows: u64,
    },
    TableFinished {
        table: String,
        rows: u64,
    },
    Committing {
        table: String,
    },
    Finished {
        status: TransferRunStatus,
        total_rows: u64,
    },
}

pub type TransferProgressSender = tokio::sync::mpsc::UnboundedSender<TransferProgressEvent>;

pub(crate) fn emit_progress(sender: Option<&TransferProgressSender>, event: TransferProgressEvent) {
    if let Some(sender) = sender {
        let _ = sender.send(event);
    }
}
