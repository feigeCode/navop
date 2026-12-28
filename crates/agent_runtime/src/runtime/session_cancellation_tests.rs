use super::*;
use tokio_util::sync::CancellationToken;

#[test]
fn cancelled_turn_cannot_write_or_clear_a_new_turn() {
    let (events, _rx) = tokio::sync::broadcast::channel(16);
    let session = Session::new(
        SessionId::from_string("session-cancel-test"),
        ResourceContext::new(),
        events,
    );
    let cancelled_id = TurnId::from_string("turn-cancelled");
    session.set_active_turn(ActiveTurn::new(
        cancelled_id.clone(),
        CancellationToken::new(),
        None,
    ));

    assert_eq!(
        Some(cancelled_id.clone()),
        session.cancel_and_detach_active_turn()
    );
    let current_id = TurnId::from_string("turn-current");
    session.set_active_turn(ActiveTurn::new(
        current_id.clone(),
        CancellationToken::new(),
        None,
    ));

    session.record_assistant_message(&cancelled_id, "late message");
    assert!(session.history_snapshot().items().is_empty());
    assert!(!session.clear_active_turn_if(&cancelled_id));
    assert_eq!(Some(current_id), session.active_turn_id());
}

#[test]
fn cancelled_subagent_finish_does_not_leak_into_a_new_turn() {
    let (events, mut rx) = tokio::sync::broadcast::channel(16);
    let session = Session::new(
        SessionId::from_string("session-subagent-cancel-test"),
        ResourceContext::new(),
        events,
    );
    let cancelled_id = TurnId::from_string("turn-with-subagent");
    session.set_active_turn(ActiveTurn::new(
        cancelled_id.clone(),
        CancellationToken::new(),
        None,
    ));
    assert!(session.start_subagent(
        &cancelled_id,
        SubAgentId::from_string("subagent-cancel-test"),
        "worker",
        "等待取消",
    ));
    let _ = rx.try_recv().expect("subagent started");
    let _ = session.cancel_and_detach_active_turn();
    session.set_active_turn(ActiveTurn::new(
        TurnId::from_string("turn-after-subagent-cancel"),
        CancellationToken::new(),
        None,
    ));

    session.finish_subagent(
        &cancelled_id,
        SubAgentId::from_string("subagent-cancel-test"),
        false,
        "cancelled",
    );

    assert!(rx.try_recv().is_err());
}

#[test]
fn already_cancelled_turn_does_not_start_a_subagent() {
    let (events, _rx) = tokio::sync::broadcast::channel(16);
    let session = Session::new(
        SessionId::from_string("session-subagent-start-test"),
        ResourceContext::new(),
        events,
    );
    let cancelled_id = TurnId::from_string("turn-already-cancelled");
    session.set_active_turn(ActiveTurn::new(
        cancelled_id.clone(),
        CancellationToken::new(),
        None,
    ));
    let _ = session.cancel_and_detach_active_turn();

    assert!(!session.start_subagent(
        &cancelled_id,
        SubAgentId::from_string("subagent-never-started"),
        "worker",
        "不会启动",
    ));
}
