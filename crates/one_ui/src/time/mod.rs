pub mod datetime_picker;
pub mod time_picker;

use gpui::{Action, actions};
use gpui::{App, Context, EntityId, Styled as _, Window};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::{InputState, MaskPattern, StepAction},
};
use one_assets::IconName;
use serde::Deserialize;

#[derive(Clone, Action, PartialEq, Eq, Deserialize)]
#[action(namespace = one_ui_time, no_json)]
struct Confirm {
    secondary: bool,
}

actions!(one_ui_time, [Cancel]);

fn clear_button(id: EntityId, cx: &App) -> Button {
    Button::new(("clean", id))
        .icon(Icon::new(IconName::CircleX))
        .ghost()
        .xsmall()
        .tab_stop(false)
        .text_color(cx.theme().muted_foreground)
}

pub(crate) fn init(cx: &mut App) {
    datetime_picker::init(cx);
    time_picker::init(cx);
}

#[derive(Clone, Copy)]
pub(super) enum TimeUnit {
    Hour,
    Minute,
    Second,
}

impl TimeUnit {
    pub(super) fn max_value(self) -> u32 {
        match self {
            TimeUnit::Hour => 24,
            TimeUnit::Minute | TimeUnit::Second => 60,
        }
    }
}

pub(super) fn parse_time_unit(value: &str, max: u32) -> Option<u32> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = trimmed.parse::<u32>().ok()?;
    (parsed < max).then_some(parsed)
}

pub(super) fn step_time_unit(current: u32, max: u32, action: &StepAction) -> u32 {
    match action {
        StepAction::Increment => current.saturating_add(1) % max,
        StepAction::Decrement => current.checked_sub(1).unwrap_or(max - 1),
    }
}

pub(super) fn build_time_input(
    max: u32,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> InputState {
    InputState::new(window, cx)
        .mask_pattern(MaskPattern::number(None))
        .validate(move |text, _| {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return true;
            }
            if trimmed.chars().count() > 2 {
                return false;
            }
            trimmed
                .parse::<u32>()
                .map(|value| value < max)
                .unwrap_or(false)
        })
}

#[cfg(test)]
mod tests {
    use super::datetime_picker::{DateTimePicker, DateTimePickerState};
    use super::time_picker::{TimePicker, TimePickerState};
    use super::{TimeUnit, parse_time_unit, step_time_unit};
    use gpui::{
        App, AppContext as _, Context, Entity, Focusable as _, IntoElement as _,
        ParentElement as _, Render, TestAppContext, Window, div,
    };
    use gpui_component::{Disableable as _, input::StepAction};

    #[test]
    fn time_unit_parser_accepts_only_values_within_the_unit_range() {
        assert_eq!(parse_time_unit(" 09 ", 24), Some(9));
        assert_eq!(parse_time_unit("23", 24), Some(23));
        assert_eq!(parse_time_unit("24", 24), None);
        assert_eq!(parse_time_unit("60", 60), None);
        assert_eq!(parse_time_unit("", 60), None);
        assert_eq!(parse_time_unit("x", 60), None);
    }

    #[test]
    fn time_unit_steps_wrap_at_both_boundaries() {
        for (unit, max) in [
            (TimeUnit::Hour, 24),
            (TimeUnit::Minute, 60),
            (TimeUnit::Second, 60),
        ] {
            assert_eq!(unit.max_value(), max);
            assert_eq!(step_time_unit(max - 1, max, &StepAction::Increment), 0);
            assert_eq!(step_time_unit(0, max, &StepAction::Decrement), max - 1);
            assert_eq!(step_time_unit(5, max, &StepAction::Increment), 6);
            assert_eq!(step_time_unit(5, max, &StepAction::Decrement), 4);
        }
    }

    #[derive(Clone)]
    enum TestPicker {
        DateTime(Entity<DateTimePickerState>),
        Time(Entity<TimePickerState>),
    }

    impl TestPicker {
        fn is_open(&self, cx: &App) -> bool {
            match self {
                Self::DateTime(state) => state.read(cx).is_open(),
                Self::Time(state) => state.read(cx).is_open(),
            }
        }
    }

    struct PickerTestHost {
        picker: TestPicker,
        disabled: bool,
    }

    impl Render for PickerTestHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            div().child(match &self.picker {
                TestPicker::DateTime(state) => DateTimePicker::new(state)
                    .disabled(self.disabled)
                    .into_any_element(),
                TestPicker::Time(state) => TimePicker::new(state)
                    .disabled(self.disabled)
                    .into_any_element(),
            })
        }
    }

    fn assert_disabled_picker_closes(
        cx: &mut TestAppContext,
        build: impl FnOnce(&mut Window, &mut Context<PickerTestHost>) -> PickerTestHost,
    ) {
        cx.update(gpui_component::init);
        let (host, visual) = cx.add_window_view(build);
        let picker = visual.update(|_, cx| host.read(cx).picker.clone());

        assert!(
            !visual.update(|_, cx| picker.is_open(cx)),
            "禁用应立即关闭真实 open 状态"
        );
        visual.update(|window, cx| {
            assert!(window.focused(cx).is_none(), "禁用应释放已有焦点");
            host.update(cx, |host, _| host.disabled = false);
            window.refresh();
        });
        visual.run_until_parked();
        assert!(
            !visual.update(|_, cx| picker.is_open(cx)),
            "重新启用只能恢复交互，不能重新弹出之前强制关闭的弹层"
        );
    }

    #[gpui::test]
    fn disabled_datetime_picker_closes_and_does_not_reopen(cx: &mut TestAppContext) {
        assert_disabled_picker_closes(cx, |window, cx| {
            let state = cx.new(|cx| DateTimePickerState::new(window, cx));
            state.update(cx, |state, cx| {
                state.set_open(true, window, cx);
                state.focus_handle(cx).focus(window, cx);
            });
            PickerTestHost {
                picker: TestPicker::DateTime(state),
                disabled: true,
            }
        });
    }

    #[gpui::test]
    fn disabled_time_picker_closes_and_does_not_reopen(cx: &mut TestAppContext) {
        assert_disabled_picker_closes(cx, |window, cx| {
            let state = cx.new(|cx| TimePickerState::new(window, cx));
            state.update(cx, |state, cx| {
                state.set_open(true, window, cx);
                state.focus_handle(cx).focus(window, cx);
            });
            PickerTestHost {
                picker: TestPicker::Time(state),
                disabled: true,
            }
        });
    }
}
