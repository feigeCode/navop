use db::transfer::{TransferTableAction, TransferTablePlan};
use gpui::{App, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement,
    switch::Switch,
    v_flex,
};
use rust_i18n::t;

use super::TableTransferWindow;
use super::model::TransferUiState;
use crate::compare::window_ui::{close_button, section_title};
use crate::db_object_selector::{DbSelectorKind, db_object_selector_panel, table_selection_panel};

impl TableTransferWindow {
    pub(super) fn render_transfer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = self.model.read(cx).state();
        let status = self.status.read(cx).clone();
        v_flex()
            .size_full()
            .p_4()
            .gap_4()
            .child(render_header(status, cx))
            .child(if is_result_state(state) {
                self.render_execution(cx).into_any_element()
            } else {
                self.render_configuration(cx).into_any_element()
            })
    }

    fn render_configuration(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_start = self.model.read(cx).can_start();
        let validating = self.model.read(cx).state() == TransferUiState::Validating;
        v_flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .child(self.render_source_panel(cx))
                    .child(self.render_target_panel(cx)),
            )
            .children(
                self.plan
                    .read(cx)
                    .as_ref()
                    .map(|plan| render_plan(&plan.tables, cx)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("table-transfer-preview")
                            .outline()
                            .label(t!("TableTransfer.preflight").to_string())
                            .disabled(validating)
                            .on_click(cx.listener(|this, _, _, cx| this.start_preview(cx))),
                    )
                    .child(
                        Button::new("table-transfer-start")
                            .primary()
                            .label(t!("TableTransfer.start").to_string())
                            .disabled(!can_start)
                            .on_click(cx.listener(|this, _, _, cx| this.start_execution(cx))),
                    ),
            )
    }

    fn render_source_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_2()
            .child(db_object_selector_panel(
                t!("TableTransfer.source").to_string(),
                DbSelectorKind::Schema,
                self.source_controls(cx),
                cx,
            ))
            .child(table_selection_panel(
                t!("TableTransfer.tables").to_string(),
                self.source_table_list.clone(),
                self.selected_source_tables.clone(),
                cx,
            ))
    }

    fn render_target_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let include_structure = *self.include_structure.read(cx);
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_3()
            .child(db_object_selector_panel(
                t!("TableTransfer.target").to_string(),
                DbSelectorKind::Schema,
                self.target_controls(cx),
                cx,
            ))
            .child(
                Switch::new("table-transfer-include-structure")
                    .small()
                    .checked(include_structure)
                    .label(t!("TableTransfer.include_structure").to_string())
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.include_structure.update(cx, |value, cx| {
                            *value = *checked;
                            cx.notify();
                        });
                        this.invalidate_preview(cx);
                    })),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("TableTransfer.structure_note").to_string()),
            )
    }
}

fn render_header(status: String, cx: &App) -> impl IntoElement {
    h_flex()
        .justify_between()
        .child(section_title(t!("TableTransfer.heading").to_string()))
        .child(
            h_flex()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                )
                .child(close_button()),
        )
}

fn render_plan(tables: &[TransferTablePlan], cx: &App) -> impl IntoElement {
    v_flex()
        .h(px(190.0))
        .gap_2()
        .child(section_title(
            t!("TableTransfer.preflight_summary").to_string(),
        ))
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .p_2()
                .gap_2()
                .overflow_y_scrollbar()
                .children(tables.iter().map(|table| render_plan_row(table, cx))),
        )
}

fn render_plan_row(table: &TransferTablePlan, cx: &App) -> impl IntoElement {
    let action = match table.action {
        TransferTableAction::CreateAndAppend => t!("TableTransfer.create_and_append").to_string(),
        TransferTableAction::Append => t!("TableTransfer.append").to_string(),
    };
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .child(
                    div()
                        .text_sm()
                        .child(format!("{} → {}", table.source_table, table.target_table)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(action),
                ),
        )
        .children(table.warnings.iter().map(|warning| {
            div()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(warning.clone())
        }))
}

fn is_result_state(state: TransferUiState) -> bool {
    matches!(
        state,
        TransferUiState::Running
            | TransferUiState::Cancelling
            | TransferUiState::Committing
            | TransferUiState::Succeeded
            | TransferUiState::Failed
            | TransferUiState::Cancelled
    )
}
