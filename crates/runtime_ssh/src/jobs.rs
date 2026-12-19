use super::*;
use public_mcp::command_store::{CommandEntry, RemoteCommandStore};
use public_mcp::remote_ops::{
    RemoteCommandCancelRequest, RemoteCommandOutputRequest, RemoteCommandStatus as Status,
    RemoteExecResult,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

const MAX_FINISHED: usize = 16;

#[derive(Clone)]
pub struct Jobs {
    store: RemoteCommandStore,
    slots: Arc<Semaphore>,
}

impl Jobs {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            store: Default::default(),
            slots: Arc::new(Semaphore::new(max_concurrent)),
        }
    }

    pub fn connection_id(&self, command_id: &str) -> Option<i64> {
        self.store.session_id(command_id).ok()?.parse().ok()
    }

    pub(super) fn start(&self, run: Run, timeout: Duration) -> Result<ToolResult> {
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .context("background SSH capacity reached")?;
        let id = run.connection.id.context("missing saved connection ID")?;
        // Retain the owner, never a copy of shell arguments or credentials in the command store.
        let (command_id, entry, mut cancel) = self.store.register(&id.to_string(), "");
        let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
        let store = self.store.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let (status, code) = tokio::select! {
                biased;
                _ = cancel.changed() => (Status::Cancelled, None),
                result = tokio::time::timeout(timeout, run.execute(Some(&entry))) => match result {
                    Ok(Ok(result)) => (Status::Exited, result.structured_content["exit_code"].as_i64().and_then(|v| i32::try_from(v).ok())),
                    Ok(Err(_)) => (Status::Failed, None),
                    Err(_) => (Status::TimedOut, None),
                }
            };
            entry.complete(status, code);
            store.prune_finished(MAX_FINISHED);
        });
        Ok(ToolResult::structured(json!(RemoteExecResult::background(
            command_id, started
        ))))
    }

    pub(super) fn handlers(&self) -> Vec<Arc<dyn ToolHandler>> {
        [Action::Poll, Action::Output, Action::Cancel]
            .into_iter()
            .map(|action| {
                Arc::new(FollowUp {
                    jobs: self.clone(),
                    action,
                }) as Arc<dyn ToolHandler>
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Action {
    Poll,
    Output,
    Cancel,
}

struct FollowUp {
    jobs: Jobs,
    action: Action,
}

impl FollowUp {
    fn request(&self, input: Value) -> Result<ToolResult> {
        let store = &self.jobs.store;
        let id = input["command_id"].as_str().context("missing command_id")?;
        let value = match self.action {
            Action::Poll => json!(store.poll_by_id(id)?),
            Action::Output => {
                let req: RemoteCommandOutputRequest = serde_json::from_value(input)?;
                ensure!(
                    req.limit_bytes.is_none_or(|n| n > 0),
                    "invalid output limit"
                );
                json!(store.output(&req)?)
            }
            Action::Cancel => {
                let req: RemoteCommandCancelRequest = serde_json::from_value(input)?;
                json!(store.cancel(&req)?)
            }
        };
        Ok(ToolResult::structured(value))
    }
}

impl ToolHandler for FollowUp {
    fn descriptor(&self) -> ToolDescriptor {
        let (id, title) = match self.action {
            Action::Poll => (
                "ssh.command.poll",
                "Check the status and exit code of a background SSH command",
            ),
            Action::Output => (
                "ssh.command.output",
                "Read incremental SSH output using absolute byte offsets",
            ),
            Action::Cancel => (
                "ssh.command.cancel",
                "Stop tracking and close the SSH channel; remote termination is not guaranteed",
            ),
        };
        let mut schema = json!({"type":"object", "properties":{"command_id":{"type":"string"}},
            "required":["command_id"], "additionalProperties":false});
        if matches!(self.action, Action::Output) {
            for field in ["stdout_offset", "stderr_offset", "limit_bytes"] {
                schema["properties"][field] =
                    json!({"type":"integer", "minimum": if field == "limit_bytes" {1} else {0}});
            }
        }
        ToolDescriptor {
            id: id.into(),
            title: title.into(),
            description: title.into(),
            input_schema: schema,
            output_schema: json!({"type":"object"}),
            permissions: vec![],
            mode: ToolMode::Deterministic,
            adapters: vec![ToolAdapter::Mcp],
            annotations: if matches!(self.action, Action::Cancel) {
                ToolAnnotations::mutating(title)
            } else {
                ToolAnnotations::read_only(title)
            },
        }
    }
    fn call(&self, input: Value, _context: ToolContext) -> ToolFuture {
        let result = self.request(input).map_err(|e| ToolError::Failed {
            message: e.to_string(),
        });
        Box::pin(async move { result })
    }
}

pub(super) fn emit(
    entry: Option<&CommandEntry>,
    data: Vec<u8>,
    output: &mut Vec<u8>,
    stderr: bool,
) {
    if let Some(entry) = entry {
        if stderr {
            entry.push_stderr(&data);
        } else {
            entry.push_stdout(&data);
        }
    } else {
        output.extend(data);
    }
}
