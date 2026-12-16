use super::{Context, Duration, TabContentEvent, TerminalConnectionKind, TerminalView};
use one_core::tab_container::{TabAttention, TabAttentionKind};
use std::time::Instant;

#[derive(Default)]
pub(super) struct ApprovalNotice {
    scan: Option<gpui::Task<()>>,
    visible: bool,
    last: Option<Instant>,
}

impl ApprovalNotice {
    // OSC and a screen redraw can arrive in either order.
    fn allow(&mut self) -> bool {
        if self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return false;
        }
        self.last = Some(Instant::now());
        true
    }

    pub(super) fn accept_native(&mut self, notice: &TabAttention) -> bool {
        match notice.kind {
            TabAttentionKind::Approval => self.allow(),
            TabAttentionKind::Completed => {
                self.last = None;
                true
            }
            TabAttentionKind::Info => true,
        }
    }

    fn observe(&mut self, screen: &str) -> bool {
        let visible = screen
            .split_once("1. Yes, proceed")
            .is_some_and(|(_, rest)| rest.contains("No, and tell Codex what to do differently"));
        let appeared = visible && !self.visible;
        self.visible = visible;
        appeared && self.allow()
    }
}

impl TerminalView {
    pub(super) fn schedule_approval_scan(&mut self, cx: &mut Context<Self>) {
        if self.approval_notice.scan.is_some() || self.credential_capture.is_some() || self.keychain_prompt.active_prompt.is_some() {
            return;
        }
        self.approval_notice.scan = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.approval_notice.scan.take();
                if let Some(recent) = this.terminal.read(cx).scroll_proxy().try_recent_text(10) {
                    this.check_approval_prompt(&recent.text, cx);
                }
            });
        }));
    }

    // Some PTYs discard OSC 9. Match both Codex menu choices, never command output alone.
    pub(super) fn check_approval_prompt(&mut self, screen: &str, cx: &mut Context<Self>) {
        if self.credential_capture.is_some() || self.keychain_prompt.active_prompt.is_some() {
            return;
        }
        let terminal = self.terminal.read(cx);
        if !matches!(
            terminal.live_connection_kind(),
            Some(TerminalConnectionKind::Local | TerminalConnectionKind::Ssh)
        ) {
            return;
        }
        if self.approval_notice.observe(screen) {
            cx.emit(TabContentEvent::Command(
                cx.entity_id(),
                one_core::tab_container::CommandPhase::Idle,
            ));
            cx.emit(TabContentEvent::Attention(TabAttention::from_notification(
                Some("Codex".into()),
                "Needs approval".into(),
            )));
        }
    }
}

#[test]
fn approval_is_edge_triggered_and_deduplicated_in_both_orders() {
    let mut state = ApprovalNotice::default();
    let native = TabAttention::from_notification(None, "Needs approval".into());
    let prompt = "› 1. Yes, proceed (y)\n  3. No, and tell Codex what to do differently (esc)";
    assert!(!state.observe("approval required"));
    assert!(state.observe(prompt));
    assert!(!state.observe(prompt));
    assert!(!state.accept_native(&native));
    let mut state = ApprovalNotice::default();
    assert!(state.accept_native(&native));
    assert!(!state.observe(prompt));
}
