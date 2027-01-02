use db::transfer::{TransferProgressEvent, TransferResult, TransferRunStatus};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TransferUiState {
    #[default]
    Configuring,
    Validating,
    PreflightReady,
    Running,
    Cancelling,
    Committing,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferProgressSnapshot {
    pub current_table: Option<String>,
    pub current_table_rows: u64,
    pub completed_rows: u64,
    pub total_rows: u64,
}

#[derive(Debug, Clone, Default)]
pub struct TransferUiModel {
    state: TransferUiState,
    snapshot: TransferProgressSnapshot,
    result: Option<TransferResult>,
}
impl TransferUiModel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn state(&self) -> TransferUiState {
        self.state
    }
    pub fn snapshot(&self) -> &TransferProgressSnapshot {
        &self.snapshot
    }
    pub fn result(&self) -> Option<&TransferResult> {
        self.result.as_ref()
    }
    pub fn is_busy(&self) -> bool {
        matches!(
            self.state,
            TransferUiState::Validating
                | TransferUiState::Running
                | TransferUiState::Cancelling
                | TransferUiState::Committing
        )
    }
    pub fn can_start(&self) -> bool {
        self.state == TransferUiState::PreflightReady
    }
    pub fn can_cancel(&self) -> bool {
        self.state == TransferUiState::Running
    }
    pub fn begin_validation(&mut self) -> bool {
        if self.is_busy() {
            return false;
        }
        self.clear_attempt();
        self.state = TransferUiState::Validating;
        true
    }
    pub fn preflight_ready(&mut self) -> bool {
        if self.state != TransferUiState::Validating {
            return false;
        }
        self.state = TransferUiState::PreflightReady;
        true
    }
    pub fn begin_running(&mut self) -> bool {
        if !self.can_start() {
            return false;
        }
        self.clear_attempt();
        self.state = TransferUiState::Running;
        true
    }
    pub fn reset_to_configuring(&mut self) -> bool {
        if matches!(
            self.state,
            TransferUiState::Running | TransferUiState::Cancelling | TransferUiState::Committing
        ) {
            return false;
        }
        self.clear_attempt();
        self.state = TransferUiState::Configuring;
        true
    }
    pub fn begin_cancel(&mut self) -> bool {
        match self.state {
            TransferUiState::Running => {
                self.state = TransferUiState::Cancelling;
                true
            }
            TransferUiState::Cancelling => true,
            _ => false,
        }
    }
    pub fn apply_progress(&mut self, event: TransferProgressEvent) {
        if !self.is_executing() {
            return;
        }
        match event {
            TransferProgressEvent::TableStarted { table, .. } => {
                self.snapshot.current_table = Some(table);
                self.snapshot.current_table_rows = 0;
                if self.state == TransferUiState::Committing {
                    self.state = TransferUiState::Running;
                }
            }
            TransferProgressEvent::TableCreated { table } => {
                self.snapshot.current_table = Some(table);
            }
            TransferProgressEvent::RowsTransferred { table, rows } => {
                self.snapshot.current_table = Some(table);
                self.snapshot.current_table_rows = rows;
                self.snapshot.total_rows = self.snapshot.completed_rows.saturating_add(rows);
            }
            TransferProgressEvent::TableFinished { table, rows } => {
                self.snapshot.current_table = Some(table);
                self.snapshot.current_table_rows = 0;
                self.snapshot.completed_rows = self.snapshot.completed_rows.saturating_add(rows);
                self.snapshot.total_rows = self.snapshot.completed_rows;
            }
            TransferProgressEvent::Committing { table } => {
                if self.state == TransferUiState::Running {
                    self.state = TransferUiState::Committing;
                }
                self.snapshot.current_table = Some(table);
            }
            // Terminal state always comes from apply_result, never from Finished.
            TransferProgressEvent::Finished { total_rows, .. } => {
                self.snapshot.current_table_rows = 0;
                self.snapshot.total_rows = total_rows;
            }
        }
    }
    pub fn apply_result(&mut self, result: TransferResult) -> bool {
        if !self.is_executing() {
            return false;
        }
        self.state = match result.status {
            TransferRunStatus::Succeeded => TransferUiState::Succeeded,
            TransferRunStatus::Failed => TransferUiState::Failed,
            TransferRunStatus::Cancelled => TransferUiState::Cancelled,
        };
        self.snapshot.current_table_rows = 0;
        let total_rows: u64 = result.tables.iter().map(|t| t.rows_transferred).sum();
        self.snapshot.total_rows = total_rows;
        self.result = Some(result);
        true
    }
    fn is_executing(&self) -> bool {
        matches!(
            self.state,
            TransferUiState::Running | TransferUiState::Cancelling | TransferUiState::Committing
        )
    }
    fn clear_attempt(&mut self) {
        self.snapshot = TransferProgressSnapshot::default();
        self.result = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(status: TransferRunStatus) -> TransferResult {
        TransferResult {
            status,
            tables: Vec::new(),
            error: None,
            warnings: Vec::new(),
            elapsed_ms: 7,
        }
    }
    fn started(table: &str) -> TransferProgressEvent {
        TransferProgressEvent::TableStarted {
            table: table.into(),
            table_index: 1,
            total_tables: 2,
        }
    }
    fn rows(table: &str, count: u64) -> TransferProgressEvent {
        TransferProgressEvent::RowsTransferred {
            table: table.into(),
            rows: count,
        }
    }
    fn finished(table: &str, count: u64) -> TransferProgressEvent {
        TransferProgressEvent::TableFinished {
            table: table.into(),
            rows: count,
        }
    }
    fn committing(table: &str) -> TransferProgressEvent {
        TransferProgressEvent::Committing {
            table: table.into(),
        }
    }
    fn running() -> TransferUiModel {
        let mut model = TransferUiModel::new();
        assert!(model.begin_validation());
        assert!(model.preflight_ready());
        assert!(model.begin_running());
        model
    }
    #[test]
    fn lifecycle_gates_start_cancel_and_busy() {
        let mut model = TransferUiModel::new();
        assert_eq!(model.state(), TransferUiState::Configuring);
        assert!(!model.is_busy() && !model.can_start() && !model.can_cancel());
        assert!(model.begin_validation());
        assert!(model.is_busy() && !model.can_start());
        assert!(model.preflight_ready());
        assert!(model.can_start() && !model.can_cancel());
        assert!(model.reset_to_configuring());
        assert!(model.begin_validation() && model.preflight_ready());
        assert!(model.begin_running());
        assert_eq!(model.state(), TransferUiState::Running);
        assert!(model.is_busy() && !model.can_start() && model.can_cancel());
        assert!(!model.reset_to_configuring());
    }
    #[test]
    fn cancel_waits_for_result_and_result_status_wins() {
        let mut model = running();
        assert!(model.begin_cancel());
        assert_eq!(model.state(), TransferUiState::Cancelling);
        assert!(model.is_busy() && !model.can_cancel() && model.begin_cancel());
        model.apply_progress(TransferProgressEvent::Finished {
            status: TransferRunStatus::Cancelled,
            total_rows: 12,
        });
        assert_eq!(model.state(), TransferUiState::Cancelling);
        assert!(model.result().is_none());
        assert!(model.apply_result(result(TransferRunStatus::Cancelled)));
        assert_eq!(model.state(), TransferUiState::Cancelled);
        assert!(!model.is_busy());
        let mut ok = running();
        assert!(ok.begin_cancel() && ok.apply_result(result(TransferRunStatus::Succeeded)));
        assert_eq!(ok.state(), TransferUiState::Succeeded);
        let mut failed = running();
        assert!(failed.begin_cancel() && failed.apply_result(result(TransferRunStatus::Failed)));
        assert_eq!(failed.state(), TransferUiState::Failed);
    }
    #[test]
    fn committing_ignores_plain_cancel_until_result() {
        let mut model = running();
        model.apply_progress(committing("dst"));
        assert_eq!(model.state(), TransferUiState::Committing);
        assert!(model.is_busy() && !model.can_cancel());
        assert!(!model.begin_cancel());
        assert_eq!(model.state(), TransferUiState::Committing);
        assert!(model.apply_result(result(TransferRunStatus::Succeeded)));
        assert_eq!(model.state(), TransferUiState::Succeeded);
    }
    #[test]
    fn progress_snapshot_tracks_tables_and_rows() {
        let mut model = running();
        model.apply_progress(started("users"));
        model.apply_progress(rows("users", 4));
        model.apply_progress(finished("users", 4));
        model.apply_progress(committing("users"));
        model.apply_progress(started("orders"));
        model.apply_progress(rows("orders", 3));
        assert_eq!(model.state(), TransferUiState::Running);
        let snapshot = model.snapshot();
        assert_eq!(snapshot.current_table.as_deref(), Some("orders"));
        assert_eq!(snapshot.current_table_rows, 3);
        assert_eq!(snapshot.completed_rows, 4);
        assert_eq!(snapshot.total_rows, 7);
    }
    #[test]
    fn finished_progress_and_stale_events_do_not_set_terminal_state() {
        let mut model = running();
        model.apply_progress(TransferProgressEvent::Finished {
            status: TransferRunStatus::Succeeded,
            total_rows: 9,
        });
        assert_eq!(model.state(), TransferUiState::Running);
        assert!(model.result().is_none());
        assert_eq!(model.snapshot().total_rows, 9);
        let mut idle = TransferUiModel::new();
        idle.apply_progress(started("old"));
        assert!(!idle.apply_result(result(TransferRunStatus::Failed)));
        assert_eq!(idle.state(), TransferUiState::Configuring);
        assert_eq!(idle.snapshot().current_table, None);
        assert!(model.apply_result(result(TransferRunStatus::Failed)));
        model.apply_progress(started("stale"));
        assert_eq!(model.state(), TransferUiState::Failed);
        assert_eq!(model.snapshot().current_table, None);
    }
}
