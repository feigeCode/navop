use db::GlobalDbState;
use db::transfer::{
    TransferError, TransferProgressEvent, TransferResult, TransferRunStatus, TransferStage,
};
use gpui::{AsyncApp, Context};
use rust_i18n::t;
use tokio::sync::mpsc;

use super::TableTransferWindow;
use crate::compare::window_ui::register_connection_for_compare;

impl TableTransferWindow {
    pub(super) fn start_preview(&mut self, cx: &mut Context<Self>) {
        if self.model.read(cx).is_busy() {
            return;
        }
        let Some(request) = self.prepare_attempt(cx) else {
            return;
        };
        let generation = self.generation;
        self.model.update(cx, |model, cx| {
            model.begin_validation();
            cx.notify();
        });
        self.plan.update(cx, |plan, cx| {
            *plan = None;
            cx.notify();
        });
        self.set_status(t!("TableTransfer.validating").to_string(), cx);
        let state = cx.global::<GlobalDbState>().clone();
        let task = cx.spawn(async move |this, cx| {
            let result = state.preview_table_transfer(cx, request).await;
            let _ = this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                match result {
                    Ok(plan) => {
                        view.model.update(cx, |model, cx| {
                            model.preflight_ready();
                            cx.notify();
                        });
                        view.plan.update(cx, |slot, cx| {
                            *slot = Some(plan);
                            cx.notify();
                        });
                        view.set_status(t!("TableTransfer.preflight_ready").to_string(), cx);
                    }
                    Err(error) => {
                        view.model.update(cx, |model, cx| {
                            model.reset_to_configuring();
                            cx.notify();
                        });
                        view.set_status(error.to_string(), cx);
                    }
                }
                view.cancellation = None;
                view.task = None;
            });
        });
        self.task = Some(task);
    }

    pub(super) fn start_execution(&mut self, cx: &mut Context<Self>) {
        if !self.model.read(cx).can_start() {
            return;
        }
        let Some(mut request) = self.prepare_attempt(cx) else {
            return;
        };
        let (sender, receiver) = mpsc::unbounded_channel::<TransferProgressEvent>();
        request.progress = Some(sender.clone());
        self.progress_sender = Some(sender);
        let generation = self.generation;
        self.model.update(cx, |model, cx| {
            model.begin_running();
            cx.notify();
        });
        self.set_status(t!("TableTransfer.running").to_string(), cx);
        self.spawn_progress_consumer(receiver, generation, cx);
        let state = cx.global::<GlobalDbState>().clone();
        let task = cx.spawn(async move |this, cx| {
            let result = state.execute_table_transfer(cx, request).await;
            let _ = this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                let result = result.unwrap_or_else(runtime_failure);
                let status = result_status(&result);
                view.model.update(cx, |model, cx| {
                    model.apply_result(result);
                    cx.notify();
                });
                view.cancellation = None;
                view.progress_sender = None;
                view.task = None;
                view.set_status(status, cx);
            });
        });
        self.task = Some(task);
    }

    fn prepare_attempt(&mut self, cx: &mut Context<Self>) -> Option<db::transfer::TransferRequest> {
        let request = match self.build_request(cx) {
            Ok(request) => request,
            Err(error) => {
                self.set_status(error, cx);
                return None;
            }
        };
        self.generation = self.generation.wrapping_add(1);
        self.cancellation = Some(request.cancellation.clone());
        register_transfer_connections(&request, cx);
        Some(request)
    }

    fn spawn_progress_consumer(
        &self,
        mut receiver: mpsc::UnboundedReceiver<TransferProgressEvent>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Some(event) = receiver.recv().await {
                if this
                    .update(cx, |view, cx| {
                        if view.generation == generation {
                            view.model.update(cx, |model, cx| {
                                model.apply_progress(event);
                                cx.notify();
                            });
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn cancel_execution(&mut self, cx: &mut Context<Self>) {
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.begin_cancel();
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            if let Some(cancellation) = &self.cancellation {
                cancellation.cancel();
            }
            self.set_status(t!("TableTransfer.cancelling").to_string(), cx);
        }
    }

    pub(super) fn return_to_configuration(&mut self, cx: &mut Context<Self>) {
        let changed = self.model.update(cx, |model, cx| {
            let changed = model.reset_to_configuring();
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.plan.update(cx, |plan, cx| {
                *plan = None;
                cx.notify();
            });
            self.set_status(t!("TableTransfer.ready").to_string(), cx);
        }
    }
}

fn register_transfer_connections(
    request: &db::transfer::TransferRequest,
    cx: &mut Context<TableTransferWindow>,
) {
    register_connection_for_compare(&request.source.connection_id, cx);
    register_connection_for_compare(&request.target.connection_id, cx);
}

fn runtime_failure(error: anyhow::Error) -> TransferResult {
    TransferResult {
        status: TransferRunStatus::Failed,
        tables: Vec::new(),
        error: Some(TransferError::new(
            TransferStage::Preflight,
            error.to_string(),
        )),
        warnings: Vec::new(),
        elapsed_ms: 0,
    }
}

fn result_status(result: &TransferResult) -> String {
    if let Some(error) = &result.error {
        return error.to_string();
    }
    match result.status {
        TransferRunStatus::Succeeded => t!("TableTransfer.succeeded").to_string(),
        TransferRunStatus::Failed => t!("TableTransfer.failed").to_string(),
        TransferRunStatus::Cancelled => t!("TableTransfer.cancelled").to_string(),
    }
}
