use gpui::EntityId;
use std::collections::HashMap;
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub enum CommandPhase {
    Started,
    Finished(i32),
    Idle,
}

#[derive(Default)]
pub(super) struct TerminalStatus {
    running: HashMap<EntityId, Instant>,
    pub(super) exit: Option<i32>,
}

impl TerminalStatus {
    pub(super) fn update(&mut self, pane: EntityId, phase: CommandPhase, active: bool) {
        match phase {
            CommandPhase::Started => {
                self.running.insert(pane, Instant::now());
                self.exit = None;
            }
            CommandPhase::Finished(code) => {
                self.running.remove(&pane);
                self.exit = (!active && code >= 0).then_some(code);
            }
            CommandPhase::Idle => {
                self.running.remove(&pane);
            }
        }
    }

    pub(super) fn elapsed(&self) -> Option<u64> {
        self.running.values().min().map(|start| start.elapsed().as_secs())
    }
}

#[test]
fn split_panes_keep_running_independently_and_clear_read_results() {
    use CommandPhase::*;
    let mut state = TerminalStatus::default();
    state.update(1.into(), Started, true);
    state.update(2.into(), Started, false);
    state.update(1.into(), Finished(7), false);
    assert!(state.elapsed().is_some());
    assert_eq!(state.exit, Some(7));
    state.update(2.into(), Finished(0), true);
    assert!(state.elapsed().is_none());
    assert_eq!(state.exit, None);
    state.update(1.into(), Finished(-1), false);
    assert_eq!(state.exit, None);
}
