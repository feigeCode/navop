use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agent_runtime::{RuntimeEvent, SessionId};
use tokio::sync::broadcast;
use tokio::sync::oneshot;

use crate::acp::AcpError;
use crate::acp::state::AcpSessionState;

use super::AcpActiveTurns;
use super::close_connection_and_take_active_turn;

const SHUTDOWN_ABORT_GRACE: Duration = Duration::from_secs(2);

/// ACP 连接的关闭信号。连接被 drop 时由 lifecycle 触发；应用退出时由
/// [`shutdown_all_connections`] 统一触发，避免退出后 agent 子进程残留。
pub(super) type AcpShutdownSignal = Arc<Mutex<Option<oneshot::Sender<()>>>>;

/// 进程内所有活跃 ACP 连接，按连接 id 登记。
static LIVE_CONNECTIONS: LazyLock<Mutex<HashMap<u64, AcpShutdownSignal>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

fn register_live_connection(shutdown: AcpShutdownSignal) -> u64 {
    let id = NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed);
    let mut live = LIVE_CONNECTIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    live.insert(id, shutdown);
    id
}

fn unregister_live_connection(id: u64) {
    let mut live = LIVE_CONNECTIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    live.remove(&id);
}

/// 关闭进程内所有活跃的 ACP 连接。应用退出前调用，保证
/// `codex-acp` / `claude-code-acp` 等 agent 子进程不会残留。
///
/// 返回是否真的通知到了连接：调用方可以据此决定要不要给 agent 留一点
/// 收尾窗口，没有连接时不必无谓地拖慢退出。
pub fn shutdown_all_connections() -> bool {
    let signals: Vec<AcpShutdownSignal> = {
        let mut live = LIVE_CONNECTIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        live.drain().map(|(_, signal)| signal).collect()
    };
    let mut notified = false;
    for signal in signals {
        let shutdown = signal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(shutdown) = shutdown {
            notified |= shutdown.send(()).is_ok();
        }
    }
    notified
}

/// 构造 [`AcpConnectionLifecycle`] 的全部部件：连接把手、后台任务、关闭
/// 信号与共享状态。合成一个结构体，构造函数就不用背一长串位置参数。
pub(super) struct AcpLifecycleParts {
    pub(super) handle: tokio::runtime::Handle,
    pub(super) join: tokio::task::JoinHandle<()>,
    pub(super) shutdown_tx: oneshot::Sender<()>,
    pub(super) state: Arc<Mutex<AcpSessionState>>,
    pub(super) active_turn: AcpActiveTurns,
    pub(super) events_tx: broadcast::Sender<RuntimeEvent>,
    pub(super) session_id: SessionId,
    pub(super) closed_error: AcpError,
}

pub(super) struct AcpConnectionLifecycle {
    pub(super) handle: tokio::runtime::Handle,
    pub(super) join: tokio::task::JoinHandle<()>,
    pub(super) shutdown: AcpShutdownSignal,
    /// 在 [`LIVE_CONNECTIONS`] 里的条目 id，drop 时移除。
    pub(super) connection_id: u64,
    pub(super) state: Arc<Mutex<AcpSessionState>>,
    pub(super) active_turn: AcpActiveTurns,
    pub(super) events_tx: broadcast::Sender<RuntimeEvent>,
    pub(super) session_id: SessionId,
    pub(super) closed_error: AcpError,
}

impl AcpConnectionLifecycle {
    pub(super) fn new(parts: AcpLifecycleParts) -> Self {
        let AcpLifecycleParts {
            handle,
            join,
            shutdown_tx,
            state,
            active_turn,
            events_tx,
            session_id,
            closed_error,
        } = parts;
        let shutdown: AcpShutdownSignal = Arc::new(Mutex::new(Some(shutdown_tx)));
        let connection_id = register_live_connection(shutdown.clone());
        Self {
            handle,
            join,
            shutdown,
            connection_id,
            state,
            active_turn,
            events_tx,
            session_id,
            closed_error,
        }
    }
}

impl Drop for AcpConnectionLifecycle {
    fn drop(&mut self) {
        let terminal_turn = close_connection_and_take_active_turn(&self.active_turn, &self.state);
        if let Some(turn_id) = terminal_turn {
            let _ = self.events_tx.send(RuntimeEvent::TurnFailed {
                session_id: self.session_id.clone(),
                turn_id,
                reason: self.closed_error.to_string(),
            });
        }
        let shutdown = self
            .shutdown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(shutdown) = shutdown {
            let _ = shutdown.send(());
        }
        unregister_live_connection(self.connection_id);
        let abort = self.join.abort_handle();
        self.handle.spawn(async move {
            tokio::time::sleep(SHUTDOWN_ABORT_GRACE).await;
            abort.abort();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::state::AcpConnectionPhase;
    use crate::acp::turn::AcpTurnTracker;
    use agent_runtime::TurnId;
    use std::collections::HashMap;

    #[tokio::test]
    async fn dropping_connection_lifecycle_signals_shutdown_before_abort() {
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (observed_tx, observed_rx) = oneshot::channel();
        let (events_tx, _events_rx) = broadcast::channel(4);
        let join = tokio::spawn(async move {
            let graceful = shutdown_rx.await.is_ok();
            let _ = observed_tx.send(graceful);
            tokio::time::sleep(Duration::from_secs(60)).await;
        });

        drop(AcpConnectionLifecycle::new(AcpLifecycleParts {
                handle: tokio::runtime::Handle::current(),
                join: join,
                shutdown_tx: shutdown_tx,
                state: ready_state(),
                active_turn: Arc::new(Mutex::new(HashMap::new())),
                events_tx: events_tx,
                session_id: SessionId::from_string("session"),
                closed_error: closed_error(),
            }));

        let observed = tokio::time::timeout(Duration::from_millis(100), observed_rx)
            .await
            .expect("connection task should observe lifecycle drop")
            .expect("connection task should report shutdown reason");
        assert!(observed, "drop should send shutdown before aborting task");
    }

    #[tokio::test]
    async fn dropping_connection_lifecycle_fails_active_turn_once() {
        let (shutdown_tx, _shutdown_rx) = oneshot::channel();
        let join = tokio::spawn(std::future::pending::<()>());
        let (events_tx, mut events_rx) = broadcast::channel(4);
        let session_id = SessionId::from_string("session");
        let turn_id = TurnId::from_string("turn");
        let state = ready_state();
        state
            .lock()
            .expect("state lock")
            .transition(AcpConnectionPhase::RunningTurn {
                turn_id: turn_id.clone(),
            })
            .expect("running turn");
        let active_turn = {
            let mut map = HashMap::new();
            map.insert(
                turn_id.as_str().to_string(),
                AcpTurnTracker::new(turn_id.clone(), "ses_main".to_string()),
            );
            Arc::new(Mutex::new(map))
        };

        drop(AcpConnectionLifecycle::new(AcpLifecycleParts {
                handle: tokio::runtime::Handle::current(),
                join: join,
                shutdown_tx: shutdown_tx,
                state: state.clone(),
                active_turn: active_turn.clone(),
                events_tx: events_tx,
                session_id: session_id.clone(),
                closed_error: closed_error(),
            }));

        let event = events_rx.recv().await.expect("terminal event");
        assert!(matches!(
            event,
            RuntimeEvent::TurnFailed {
                session_id: event_session,
                turn_id: event_turn,
                ..
            } if event_session == session_id && event_turn == turn_id
        ));
        assert!(active_turn.lock().expect("active turn lock").is_empty());
        assert_eq!(
            &AcpConnectionPhase::Closed,
            state.lock().expect("state lock").phase()
        );
        match tokio::time::timeout(Duration::from_millis(10), events_rx.recv()).await {
            Err(_) | Ok(Err(broadcast::error::RecvError::Closed)) => {}
            Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                panic!("unexpected lag while checking terminal events: skipped {skipped}")
            }
            Ok(Ok(event)) => panic!("unexpected duplicate terminal event: {event:?}"),
        }
    }

    #[tokio::test]
    async fn dropping_starting_connection_lifecycle_closes_state() {
        let (shutdown_tx, _shutdown_rx) = oneshot::channel();
        let join = tokio::spawn(std::future::pending::<()>());
        let (events_tx, mut events_rx) = broadcast::channel(4);
        let state = Arc::new(Mutex::new(AcpSessionState::default()));

        drop(AcpConnectionLifecycle::new(AcpLifecycleParts {
                handle: tokio::runtime::Handle::current(),
                join: join,
                shutdown_tx: shutdown_tx,
                state: state.clone(),
                active_turn: Arc::new(Mutex::new(HashMap::new())),
                events_tx: events_tx,
                session_id: SessionId::from_string("session"),
                closed_error: closed_error(),
            }));

        assert_eq!(
            &AcpConnectionPhase::Closed,
            state.lock().expect("state lock").phase()
        );
        match tokio::time::timeout(Duration::from_millis(10), events_rx.recv()).await {
            Err(_) | Ok(Err(broadcast::error::RecvError::Closed)) => {}
            Ok(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                panic!("unexpected lag while checking terminal events: skipped {skipped}")
            }
            Ok(Ok(event)) => panic!("startup close must not emit a turn event: {event:?}"),
        }
    }

    #[tokio::test]
    async fn shutdown_all_connections_signals_live_connections() {
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let (observed_tx, observed_rx) = oneshot::channel();
        let join = tokio::spawn(async move {
            let graceful = shutdown_rx.await.is_ok();
            let _ = observed_tx.send(graceful);
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let lifecycle = AcpConnectionLifecycle::new(AcpLifecycleParts {
                handle: tokio::runtime::Handle::current(),
                join: join,
                shutdown_tx: shutdown_tx,
                state: ready_state(),
                active_turn: Arc::new(Mutex::new(HashMap::new())),
                events_tx: broadcast::channel(4).0,
                session_id: SessionId::from_string("session"),
                closed_error: closed_error(),
            });

        // 应用退出路径只发一次关闭信号，所有仍登记在册的连接都应收到。
        assert!(
            shutdown_all_connections(),
            "should report that live connections were notified"
        );

        let observed = tokio::time::timeout(Duration::from_millis(100), observed_rx)
            .await
            .expect("connection should observe application shutdown")
            .expect("connection task should report shutdown reason");
        assert!(
            observed,
            "application shutdown should close live connections"
        );
        // 幂等：重复调用不 panic，也不会给已关闭的连接补发信号。
        assert!(
            !shutdown_all_connections(),
            "already drained registry should not report notifications"
        );
        drop(lifecycle);
    }

    fn ready_state() -> Arc<Mutex<AcpSessionState>> {
        let state = Arc::new(Mutex::new(AcpSessionState::default()));
        {
            let mut state = state.lock().expect("state lock");
            state
                .transition(AcpConnectionPhase::Initializing)
                .expect("initialize");
            state
                .transition(AcpConnectionPhase::CreatingSession)
                .expect("create session");
            state.transition(AcpConnectionPhase::Ready).expect("ready");
        }
        state
    }

    fn closed_error() -> AcpError {
        AcpError::new(
            crate::acp::AcpErrorKind::ConnectionClosed,
            "agent",
            "Agent",
            "connection closed",
        )
    }
}
