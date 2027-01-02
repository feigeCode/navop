use db::transfer::{TransferTableResult, TransferTableStatus};
use gpui::{App, Context, IntoElement, ParentElement, Styled, div, prelude::FluentBuilder};
use gpui_component::{
    ActiveTheme, Disableable,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement,
    v_flex,
};
use rust_i18n::t;

use super::TableTransferWindow;
use super::model::{TransferProgressSnapshot, TransferUiState};
use crate::compare::window_ui::section_title;

impl TableTransferWindow {
    pub(super) fn render_execution(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let state = model.state();
        let snapshot = model.snapshot().clone();
        let result = model.result();
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(render_execution_summary(state, &snapshot, cx))
            .when_some(snapshot.current_table, |this, table| {
                this.child(
                    div()
                        .text_sm()
                        .child(t!("TableTransfer.current_table", table = table).to_string()),
                )
            })
            .when_some(
                result.and_then(|result| result.error.as_ref()),
                |this, error| {
                    this.child(
                        div()
                            .border_1()
                            .border_color(cx.theme().danger)
                            .rounded_md()
                            .p_3()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error.to_string()),
                    )
                },
            )
            .child(render_result_table(
                result
                    .map(|result| result.tables.as_slice())
                    .unwrap_or_default(),
                cx,
            ))
            .children(result.map(|result| render_warnings(&result.warnings, cx)))
            .child(render_execution_footer(state, model.can_cancel(), cx))
    }
}

fn render_execution_summary(
    state: TransferUiState,
    snapshot: &TransferProgressSnapshot,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .justify_between()
        .child(section_title(state_label(state)))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(t!("TableTransfer.rows", count = snapshot.total_rows).to_string()),
        )
}

fn render_execution_footer(
    state: TransferUiState,
    can_cancel: bool,
    cx: &Context<TableTransferWindow>,
) -> impl IntoElement {
    h_flex()
        .justify_end()
        .gap_2()
        .when(is_terminal(state), |this| {
            this.child(
                Button::new("table-transfer-back")
                    .outline()
                    .label(t!("TableTransfer.back").to_string())
                    .on_click(cx.listener(|this, _, _, cx| this.return_to_configuration(cx))),
            )
        })
        .when(!is_terminal(state), |this| {
            this.child(
                Button::new("table-transfer-cancel")
                    .danger()
                    .label(t!("TableTransfer.cancel").to_string())
                    .disabled(!can_cancel)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_execution(cx))),
            )
        })
}

fn render_result_table(tables: &[TransferTableResult], cx: &App) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_h_0()
        .border_1()
        .border_color(cx.theme().border)
        .rounded_md()
        .overflow_y_scrollbar()
        .children(tables.iter().map(|table| {
            h_flex()
                .justify_between()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().text_sm().child(table_result_label(table)))
                .child(
                    div()
                        .text_sm()
                        .text_color(status_color(table.status, cx))
                        .child(format!(
                            "{} · {}",
                            table_status(table.status),
                            t!("TableTransfer.rows", count = table.rows_transferred)
                        )),
                )
        }))
}

fn table_result_label(table: &TransferTableResult) -> String {
    let mapping = format!("{} → {}", table.source_table, table.target_table);
    if table.created_table {
        format!(
            "{mapping} · {}",
            t!("TableTransfer.target_created").to_string()
        )
    } else {
        mapping
    }
}

fn render_warnings(warnings: &[String], cx: &App) -> impl IntoElement {
    v_flex().gap_1().children(warnings.iter().map(|warning| {
        div()
            .text_sm()
            .text_color(cx.theme().warning)
            .child(warning.clone())
    }))
}

fn state_label(state: TransferUiState) -> String {
    match state {
        TransferUiState::Running => t!("TableTransfer.running").to_string(),
        TransferUiState::Cancelling => t!("TableTransfer.cancelling").to_string(),
        TransferUiState::Committing => t!("TableTransfer.committing").to_string(),
        TransferUiState::Succeeded => t!("TableTransfer.succeeded").to_string(),
        TransferUiState::Failed => t!("TableTransfer.failed").to_string(),
        TransferUiState::Cancelled => t!("TableTransfer.cancelled").to_string(),
        _ => t!("TableTransfer.ready").to_string(),
    }
}

fn table_status(status: TransferTableStatus) -> String {
    match status {
        TransferTableStatus::Succeeded => t!("TableTransfer.succeeded").to_string(),
        TransferTableStatus::Failed => t!("TableTransfer.failed").to_string(),
        TransferTableStatus::Cancelled => t!("TableTransfer.cancelled").to_string(),
    }
}

fn status_color(status: TransferTableStatus, cx: &App) -> gpui::Hsla {
    match status {
        TransferTableStatus::Succeeded => cx.theme().success,
        TransferTableStatus::Failed => cx.theme().danger,
        TransferTableStatus::Cancelled => cx.theme().warning,
    }
}

fn is_terminal(state: TransferUiState) -> bool {
    matches!(
        state,
        TransferUiState::Succeeded | TransferUiState::Failed | TransferUiState::Cancelled
    )
}

#[cfg(test)]
mod tests {
    use db::transfer::{TransferTableResult, TransferTableStatus};
    use rust_i18n::t;

    #[test]
    fn created_target_remains_visible_when_data_write_does_not_commit() {
        for status in [TransferTableStatus::Failed, TransferTableStatus::Cancelled] {
            let result = TransferTableResult {
                source_table: "source_users".into(),
                target_table: "target_users".into(),
                status,
                created_table: true,
                rows_transferred: 0,
                warnings: Vec::new(),
            };

            let label = super::table_result_label(&result);

            assert!(label.contains("source_users → target_users"), "{label}");
            assert!(
                label.contains(t!("TableTransfer.target_created").to_string().as_str()),
                "{label}"
            );
        }
    }
}
