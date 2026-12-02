//! 终端侧边栏内联输入框的终端配色桥接。
//!
//! `gpui_component::Input` 每次渲染都会把 `InputEditorStyle` 重置为全局应用主题，
//! 所以 `.text_color(...)` 只能改外框和占位符，改不到编辑器绘制的文字。
//! 当应用主题是浅色、终端侧边栏使用深色终端主题时，输入框文字就会变成
//! 与背景几乎同色的黑色。这里直接渲染 `gpui_base` 的输入控件，并在渲染时
//! 把终端配色投影给编辑器，保证侧边栏输入框始终跟终端主题一致。

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement, RenderOnce, StatefulInteractiveElement, Styled, TextAlign, Window, div, px,
};
use gpui_base::NumberInput as BaseNumberInput;
use gpui_base::input::{
    DiagnosticColors, Input as BaseInput, InputBase, InputEditorStyle, InputState,
};
use gpui_component::{ActiveTheme, Icon, Sizable, Size, StyleSized as _, h_flex};
use one_assets::IconName;
use rust_i18n::t;

use crate::theme::TerminalColors;

/// 用终端配色构造编辑器样式。
pub(crate) fn terminal_input_editor_style(colors: &TerminalColors, cx: &App) -> InputEditorStyle {
    InputEditorStyle {
        foreground: colors.foreground,
        muted_foreground: colors.muted_foreground,
        background: colors.background,
        border: colors.border,
        selection: colors.accent.opacity(0.35),
        caret: colors.foreground,
        diagnostics: DiagnosticColors::default(),
        highlight_styles: cx.theme().highlight_theme.clone(),
        editor_invisible: None,
        editor_active_line: None,
        editor_gutter_background: Some(colors.muted),
        fold_icon_renderer: None,
    }
}

/// 与 `gpui_component::Input` 布局一致的输入框，但文字使用终端配色。
#[derive(IntoElement)]
pub(crate) struct TerminalInput {
    state: Entity<InputState>,
    colors: TerminalColors,
    size: Size,
    text_align: Option<TextAlign>,
    cleanable: bool,
    suffix: Option<AnyElement>,
}

impl TerminalInput {
    pub(crate) fn new(state: &Entity<InputState>, colors: TerminalColors) -> Self {
        Self {
            state: state.clone(),
            colors,
            size: Size::Small,
            text_align: None,
            cleanable: false,
            suffix: None,
        }
    }

    pub(crate) fn text_align(mut self, text_align: TextAlign) -> Self {
        self.text_align = Some(text_align);
        self
    }

    /// 值非空时显示清除按钮。
    pub(crate) fn cleanable(mut self, cleanable: bool) -> Self {
        self.cleanable = cleanable;
        self
    }

    pub(crate) fn suffix(mut self, suffix: impl IntoElement) -> Self {
        self.suffix = Some(suffix.into_any_element());
        self
    }
}

impl Sizable for TerminalInput {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for TerminalInput {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            state,
            colors,
            size,
            text_align,
            cleanable,
            suffix,
        } = self;

        let style = terminal_input_editor_style(&colors, cx);
        state.update(cx, |state, cx| {
            state.set_editor_style(style);
            if let Some(text_align) = text_align {
                state.set_text_align(text_align, cx);
            }
        });

        let has_value = !state.read(cx).value().is_empty();
        let show_clear = cleanable && has_value;
        let focus_state = state.clone();
        let clear_state = state.clone();
        let hover_background = colors.muted;

        InputBase::new(("terminal-input", state.entity_id()))
            .w_full()
            .input_h(size)
            .input_px(size)
            .input_text_size(size)
            .flex()
            .items_center()
            .text_color(colors.foreground)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !window.default_prevented() {
                    focus_state.update(cx, |state, cx| state.focus(window, cx));
                    window.prevent_default();
                }
            })
            .child(BaseInput::new(&state))
            .children(suffix)
            .when(show_clear, |this| {
                this.child(
                    div()
                        .id(ElementId::Name(
                            format!("terminal-input-clear-{}", state.entity_id()).into(),
                        ))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .rounded(px(8.))
                        .text_color(colors.muted_foreground)
                        .hover(move |this| this.bg(hover_background))
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            clear_state.update(cx, |state, cx| {
                                state.clean(window, cx);
                                state.focus(window, cx);
                            });
                            cx.stop_propagation();
                        })
                        .child(Icon::new(IconName::Close).xsmall()),
                )
            })
    }
}

/// 侧边栏数字输入框：数字文字走终端配色，步进按钮也跟随终端主题。
#[derive(IntoElement)]
pub(crate) struct TerminalNumberInput {
    state: Entity<InputState>,
    colors: TerminalColors,
    size: Size,
    suffix: Option<AnyElement>,
}

impl TerminalNumberInput {
    pub(crate) fn new(state: &Entity<InputState>, colors: TerminalColors) -> Self {
        Self {
            state: state.clone(),
            colors,
            size: Size::Small,
            suffix: None,
        }
    }

    pub(crate) fn suffix(mut self, suffix: impl IntoElement) -> Self {
        self.suffix = Some(suffix.into_any_element());
        self
    }
}

impl Sizable for TerminalNumberInput {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for TerminalNumberInput {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            state,
            colors,
            size,
            suffix,
        } = self;

        let decrement_colors = colors.clone();
        let increment_colors = colors.clone();
        let text = h_flex().flex_1().min_w_0().items_center().child(
            TerminalInput::new(&state, colors)
                .text_align(TextAlign::Center)
                .when_some(suffix, |this, suffix| this.suffix(suffix)),
        );

        div().flex_1().input_h(size).child(
            BaseNumberInput::new(&state)
                .size_full()
                .decrement_button(move |button| {
                    terminal_step_button(
                        button,
                        IconName::Minus,
                        size,
                        &decrement_colors,
                        "Input.Decrement",
                    )
                })
                .increment_button(move |button| {
                    terminal_step_button(
                        button,
                        IconName::Plus,
                        size,
                        &increment_colors,
                        "Input.Increment",
                    )
                })
                .input(text),
        )
    }
}

/// 内置步进按钮：透明底，悬停时用终端主题的次要背景提亮。
fn terminal_step_button(
    button: gpui_base::Button,
    icon: IconName,
    size: Size,
    colors: &TerminalColors,
    accessibility_label: &str,
) -> gpui_base::Button {
    let foreground = colors.muted_foreground;
    let hover_background = colors.muted;
    let active_background = colors.border;
    let min_width = match size {
        Size::XSmall | Size::Small => px(24.),
        _ => px(32.),
    };

    button
        .accessibility_label(t!(accessibility_label).to_string())
        .flex()
        .items_center()
        .justify_center()
        .h_full()
        .min_w(min_width)
        .rounded(px(4.))
        .text_color(foreground)
        .hover(move |this| this.bg(hover_background))
        .active(move |this| this.bg(active_background))
        .child(Icon::new(icon).with_size(size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, rgb};

    fn sample_colors() -> TerminalColors {
        TerminalColors {
            background: rgb(0x111827).into(),
            foreground: rgb(0xf9fafb).into(),
            muted: rgb(0x1f2937).into(),
            muted_foreground: rgb(0x9ca3af).into(),
            border: rgb(0x374151).into(),
            accent: rgb(0x2563eb).into(),
            accent_foreground: rgb(0xffffff).into(),
        }
    }

    struct TerminalInputHost {
        state: Entity<InputState>,
        colors: TerminalColors,
    }

    impl gpui::Render for TerminalInputHost {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            TerminalInput::new(&self.state, self.colors.clone())
        }
    }

    #[gpui::test]
    fn editor_style_projects_terminal_colors(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
        });

        cx.update(|cx| {
            let colors = sample_colors();
            let style = terminal_input_editor_style(&colors, cx);
            assert_eq!(style.foreground, colors.foreground);
            assert_eq!(style.muted_foreground, colors.muted_foreground);
            assert_eq!(style.background, colors.background);
            assert_eq!(style.caret, colors.foreground);
        });
    }

    /// 真正画一帧后，状态里留下的绘制样式必须是终端配色（而不是应用主题的近黑色）。
    #[gpui::test]
    fn rendered_input_paints_with_terminal_foreground(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(gpui_component::Theme::default());
        });

        let colors = sample_colors();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| InputState::new(window, cx).default_value("15"));
            TerminalInputHost {
                state,
                colors: colors.clone(),
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let painted = host.read_with(cx, |host, cx| host.state.read(cx).editor_style().foreground);
        assert_eq!(painted, colors.foreground);
    }

    /// 侧边栏内联输入框必须走终端配色桥接，否则浅色应用主题会让文字不可见。
    #[test]
    fn sidebar_inline_inputs_use_terminal_theme_bridge() {
        fn compact(source: &str) -> String {
            source.chars().filter(|ch| !ch.is_whitespace()).collect()
        }

        let settings = compact(include_str!("settings_panel.rs"));
        assert!(settings.contains("TerminalNumberInput::new(&self.font_size_input_state"));
        assert!(settings.contains("TerminalNumberInput::new(&self.line_height_scale_input_state"));
        assert!(settings.contains("TerminalNumberInput::new(&self.scrollback_lines_input_state"));
        assert!(settings.contains("TerminalInput::new(&self.tmux_socket_input_state"));

        let quick_command = compact(include_str!("quick_command_panel.rs"));
        assert!(quick_command.contains("TerminalInput::new(&self.search_input_state"));

        let history = compact(include_str!("history_command_panel/render.rs"));
        assert!(history.contains("TerminalInput::new(&self.search_input_state"));

        let file_manager = compact(include_str!("file_manager_panel.rs"));
        assert!(file_manager.contains("TerminalInput::new(&self.path_input"));
        assert!(file_manager.contains("TerminalInput::new(&self.search_input"));
    }
}
