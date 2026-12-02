//! 终端设置面板
//!
//! 提供字体设置和主题切换功能

use gpui::FontWeight;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Render, SharedString,
    Styled, Subscription, Window, div, px,
};
use gpui_component::{
    ActiveTheme, Colorize, Icon, Sizable, Size, WindowExt,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    color_picker::{ColorPicker, ColorPickerState},
    dialog::DialogButtonProps,
    h_flex,
    input::{Input, InputEvent, InputState, NumberInput, NumberInputEvent, StepAction},
    notification::Notification,
    scroll::ScrollableElement,
    select::{Select, SelectEvent, SelectItem, SelectState},
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
    try_parse_color, v_flex,
};
use one_assets::IconName;
use rust_i18n::t;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    TerminalHighlightRule,
    theme::{
        MAX_FONT_SIZE, MIN_FONT_SIZE, TerminalColors, TerminalTheme, available_monospace_fonts,
        is_supported_terminal_primary_font,
    },
};
use one_core::settings::{AppSettings, CustomFont, is_installed_font_family};

#[derive(Clone, Debug, PartialEq, Eq)]
struct TerminalFontOption {
    value: SharedString,
    label: SharedString,
}

impl TerminalFontOption {
    fn new(font_family: &str, installed_font_names: &[String]) -> Self {
        let label = if is_installed_font_family(font_family, installed_font_names) {
            SharedString::from(font_family)
        } else {
            format!("{} (未安装)", font_family).into()
        };

        Self {
            value: font_family.into(),
            label,
        }
    }
}

impl SelectItem for TerminalFontOption {
    type Value = SharedString;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn matches(&self, query: &str) -> bool {
        self.value.to_lowercase().contains(&query.to_lowercase())
    }
}

fn terminal_font_options(
    custom_fonts: &[CustomFont],
    installed_font_names: &[String],
) -> Vec<TerminalFontOption> {
    let mut fonts = available_monospace_fonts()
        .into_iter()
        .map(|font| TerminalFontOption::new(font, installed_font_names))
        .collect::<Vec<_>>();

    for family in custom_fonts
        .iter()
        .flat_map(|font| font.monospace_families.iter())
    {
        let family = family.trim();
        if !is_supported_terminal_primary_font(family)
            || fonts
                .iter()
                .any(|existing| existing.value.as_ref() == family)
        {
            continue;
        }
        fonts.push(TerminalFontOption::new(family, installed_font_names));
    }

    // 系统里已安装的字体同样直接可选（issue #199）。
    // 以前只有「导入字体」注册过的家族才会出现在这里，所以系统里已经装好的
    // Sarasa 之类还得再导入一次；`TextSystem::all_font_names()` 拿到的就是
    // 系统字体集合，GPUI 本身也解析得到，直接列出来即可。
    // 仍然沿用 `is_supported_terminal_primary_font` 过滤 fallback-only 的 CJK
    // 界面字体，避免选到会被 `normalize_grid_monospace_font_family` 静默重置的无效项。
    for family in installed_font_names {
        let family = family.trim();
        if !is_supported_terminal_primary_font(family)
            || fonts
                .iter()
                .any(|existing| existing.value.as_ref() == family)
        {
            continue;
        }
        fonts.push(TerminalFontOption::new(family, installed_font_names));
    }

    fonts
}

/// 设置面板事件
#[derive(Clone, Debug)]
pub enum SettingsPanelEvent {
    /// 关闭面板
    Close,
    /// 丢弃当前会话的临时覆盖，回到设置里的全局默认值
    ResetSessionDefaults,
    /// 字体大小变更
    FontSizeChanged(f32),
    /// 行高倍率变更
    LineHeightScaleChanged(f32),
    /// 字体变更
    FontFamilyChanged(String),
    /// 主题变更
    ThemeChanged(TerminalTheme),
    /// 滚屏历史保留行数变更
    ScrollbackLinesChanged(usize),
    /// 光标闪烁变更
    CursorBlinkChanged(bool),
    /// 非 bracketed 模式下，多行粘贴确认开关
    ConfirmMultilinePasteChanged(bool),
    /// 高危命令确认开关
    ConfirmHighRiskCommandChanged(bool),
    /// 自动会话日志开关
    /// 选中自动复制开关
    AutoCopyChanged(bool),
    /// 自动补全开关
    AutocompleteChanged(bool),
    /// 弹框候选词开关
    SuggestionPopupChanged(bool),
    /// 弹框候选词背景不透明度（0.5–1.0）
    SuggestionPopupOpacityChanged(f32),
    /// 中键粘贴开关
    MiddleClickPasteChanged(bool),
    /// 右键快速粘贴开关
    RightClickPasteChanged(bool),
    /// SSH 粘贴图片上传开关
    PasteImageUploadChanged(bool),
    /// vim/TUI 滚轮转方向键开关
    VimScrollToArrowKeysChanged(bool),
    /// 选中文本高亮相同内容开关
    SelectionHighlightChanged(bool),
    /// 左边距显示每行到达时间开关
    ShowLineTimestampsChanged(bool),
    /// 左边距显示行号开关
    ShowLineNumbersChanged(bool),
    /// tmux 控制通道集成开关
    TmuxIntegrationChanged(bool),
    /// 自定义 tmux socket 路径
    TmuxSocketChanged(String),
    /// 路径同步开关变更
    SyncPathChanged(bool),
    /// 终端面板右上角悬浮工具条（分屏 + 录制）显隐
    /// 自定义高亮规则变更
    CustomHighlightsChanged(Vec<TerminalHighlightRule>),
}

/// 设置面板组件
pub struct SettingsPanel {
    /// 字体大小输入框状态
    font_size_input_state: Entity<InputState>,
    /// 行高倍率输入框状态
    line_height_scale_input_state: Entity<InputState>,
    /// 滚屏历史行数输入框状态
    scrollback_lines_input_state: Entity<InputState>,
    /// 字体选择状态
    font_select_state: Entity<SelectState<Vec<TerminalFontOption>>>,
    /// 当前主题
    current_theme: TerminalTheme,
    /// 当前终端字体大小
    font_size: f32,
    /// 当前终端行高倍率
    line_height_scale: f32,
    /// 当前终端字体
    font_family: SharedString,
    /// 字体大小输入变更抑制
    suppress_font_size_change: bool,
    /// 行高倍率输入变更抑制
    suppress_line_height_scale_change: bool,
    /// 当前滚屏历史保留行数
    scrollback_lines: usize,
    /// 滚屏历史行数输入变更抑制
    suppress_scrollback_lines_change: bool,
    /// 光标闪烁开关
    cursor_blink: bool,
    /// 非 bracketed 模式下，多行粘贴确认
    confirm_multiline_paste: bool,
    /// 高危命令确认
    confirm_high_risk_command: bool,
    /// 自动保存终端、SSH、串口会话日志
    /// 选中自动复制
    auto_copy: bool,
    /// 自动补全
    autocomplete_enabled: bool,
    /// 弹框候选词
    suggestion_popup_enabled: bool,
    /// 弹框候选词背景不透明度
    suggestion_popup_opacity: f32,
    /// 弹框候选词背景不透明度滑块
    suggestion_popup_opacity_slider: Entity<SliderState>,
    /// 中键粘贴
    middle_click_paste: bool,
    /// 右键快速粘贴
    right_click_paste: bool,
    /// SSH 粘贴图片上传
    paste_image_upload: bool,
    /// vim/TUI 滚轮转方向键
    vim_scroll_to_arrow_keys: bool,
    /// 选中文本高亮相同内容
    selection_highlight: bool,
    /// 左边距展示每行到达时间
    show_line_timestamps: bool,
    /// 左边距展示行号
    show_line_numbers: bool,
    /// tmux 控制通道集成
    tmux_integration: bool,
    /// 自定义 tmux socket
    tmux_socket: String,
    /// tmux socket 输入框
    tmux_socket_input_state: Entity<InputState>,
    /// tmux socket 输入变更抑制
    suppress_tmux_socket_change: bool,
    /// 路径与终端同步开关
    sync_path: bool,
    /// 终端面板右上角悬浮工具条显隐
    /// 全局自定义高亮规则
    custom_highlights: Vec<TerminalHighlightRule>,
    /// 是否有文件管理器面板（仅 SSH 终端有）
    has_file_manager: bool,
    /// 焦点句柄
    focus_handle: FocusHandle,
    /// 订阅
    _subscriptions: Vec<Subscription>,
}

impl SettingsPanel {
    pub fn new(
        initial_theme: &TerminalTheme,
        initial_font_size: Pixels,
        initial_font_family: SharedString,
        has_file_manager: bool,
        auto_copy: bool,
        autocomplete_enabled: bool,
        suggestion_popup_enabled: bool,
        middle_click_paste: bool,
        right_click_paste: bool,
        paste_image_upload: bool,
        sync_path: bool,
        vim_scroll_to_arrow_keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 字体大小输入框
        let font_size = f32::from(initial_font_size);
        let font_size_input_state = cx.new(|cx| InputState::new(window, cx).placeholder("13"));
        font_size_input_state.update(cx, |state: &mut InputState, cx| {
            state.set_value(&format!("{:.0}", font_size), window, cx);
        });

        let line_height_scale = AppSettings::normalize_terminal_line_height_scale(
            AppSettings::global(cx).terminal_line_height_scale,
        );
        let line_height_scale_input_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(AppSettings::DEFAULT_TERMINAL_LINE_HEIGHT_SCALE.to_string())
                .step(0.05)
                .min(AppSettings::MIN_TERMINAL_LINE_HEIGHT_SCALE as f64)
                .max(AppSettings::MAX_TERMINAL_LINE_HEIGHT_SCALE as f64)
        });
        line_height_scale_input_state.update(cx, |state: &mut InputState, cx| {
            state.set_value(format!("{:.2}", line_height_scale), window, cx);
        });

        let scrollback_lines = AppSettings::global(cx).terminal_scrollback_lines;
        let selection_highlight = AppSettings::global(cx).terminal_selection_highlight;
        let show_line_timestamps = AppSettings::global(cx).terminal_show_timestamps;
        let show_line_numbers = AppSettings::global(cx).terminal_show_line_numbers;
        let tmux_integration = AppSettings::global(cx).terminal_tmux_integration;
        let tmux_socket = AppSettings::global(cx).terminal_tmux_socket.clone();
        let suggestion_popup_opacity = AppSettings::normalize_terminal_suggestion_popup_opacity(
            AppSettings::global(cx).terminal_suggestion_popup_opacity,
        );
        let suggestion_popup_opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(AppSettings::MIN_TERMINAL_SUGGESTION_POPUP_OPACITY)
                .max(AppSettings::MAX_TERMINAL_SUGGESTION_POPUP_OPACITY)
                .step(0.02)
                .default_value(suggestion_popup_opacity)
        });
        let scrollback_lines_input_state = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(AppSettings::DEFAULT_TERMINAL_SCROLLBACK_LINES.to_string())
                .pattern(
                    regex::Regex::new(r"^\d{0,7}$")
                        .expect("terminal scrollback lines regex 应可编译"),
                )
        });
        scrollback_lines_input_state.update(cx, |state: &mut InputState, cx| {
            state.set_value(&scrollback_lines.to_string(), window, cx);
        });
        let tmux_socket_input_state = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("Settings.tmux_socket_placeholder"))
        });
        tmux_socket_input_state.update(cx, |state: &mut InputState, cx| {
            state.set_value(&tmux_socket, window, cx);
        });

        // 字体选择列表
        let installed_font_names = cx.text_system().all_font_names();
        let fonts = terminal_font_options(
            AppSettings::global(cx).custom_fonts.as_slice(),
            &installed_font_names,
        );

        // 找到当前字体的索引
        let current_font = initial_font_family.to_string();
        let selected_index = fonts
            .iter()
            .position(|f| f.value.as_ref() == current_font)
            .map(|i| gpui_component::IndexPath::default().row(i));

        let font_select_state =
            cx.new(|cx| SelectState::new(fonts, selected_index, window, cx).searchable(true));

        let mut subscriptions = Vec::new();

        // 订阅字体大小输入事件
        let font_size_entity = font_size_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &font_size_input_state,
            window,
            move |this, _state, event: &InputEvent, _window, cx| match event {
                InputEvent::Change => {
                    if this.suppress_font_size_change {
                        return;
                    }
                    let value = font_size_entity.read(cx).value().to_string();
                    if let Ok(size) = value.parse::<f32>() {
                        let clamped: f32 = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                        this.font_size = clamped;
                        cx.emit(SettingsPanelEvent::FontSizeChanged(clamped));
                    }
                }
                _ => {}
            },
        ));

        let line_height_scale_entity = line_height_scale_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &line_height_scale_input_state,
            window,
            move |this, _state, event: &InputEvent, _window, cx| {
                if let InputEvent::Change = event {
                    if this.suppress_line_height_scale_change {
                        return;
                    }
                    let value = line_height_scale_entity.read(cx).value().to_string();
                    if let Ok(scale) = value.parse::<f32>() {
                        let scale = AppSettings::normalize_terminal_line_height_scale(scale);
                        if (this.line_height_scale - scale).abs() < f32::EPSILON {
                            return;
                        }
                        this.line_height_scale = scale;
                        cx.emit(SettingsPanelEvent::LineHeightScaleChanged(scale));
                    }
                }
            },
        ));

        let line_height_scale_entity2 = line_height_scale_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &line_height_scale_input_state,
            window,
            move |this, _state, event: &NumberInputEvent, window, cx| match event {
                NumberInputEvent::Step(action) => {
                    let step = match action {
                        StepAction::Increment => 0.05,
                        StepAction::Decrement => -0.05,
                    };
                    let scale = AppSettings::normalize_terminal_line_height_scale(
                        this.line_height_scale + step,
                    );
                    if (this.line_height_scale - scale).abs() < f32::EPSILON {
                        return;
                    }
                    this.line_height_scale = scale;
                    line_height_scale_entity2.update(cx, |state: &mut InputState, cx| {
                        state.set_value(format!("{:.2}", scale), window, cx);
                    });
                    cx.emit(SettingsPanelEvent::LineHeightScaleChanged(scale));
                }
            },
        ));

        // 订阅字体大小步进事件
        let font_size_entity2 = font_size_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &font_size_input_state,
            window,
            move |this, _state, event: &NumberInputEvent, window, cx| match event {
                NumberInputEvent::Step(action) => {
                    let current = this.font_size;
                    let new_size = match action {
                        StepAction::Increment => (current + 1.0).min(MAX_FONT_SIZE),
                        StepAction::Decrement => (current - 1.0).max(MIN_FONT_SIZE),
                    };
                    this.font_size = new_size;
                    font_size_entity2.update(cx, |state: &mut InputState, cx| {
                        state.set_value(&format!("{:.0}", new_size), window, cx);
                    });
                    cx.emit(SettingsPanelEvent::FontSizeChanged(new_size));
                }
            },
        ));

        let scrollback_lines_entity = scrollback_lines_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &scrollback_lines_input_state,
            window,
            move |this, _state, event: &InputEvent, _window, cx| {
                if !matches!(event, InputEvent::Change) || this.suppress_scrollback_lines_change {
                    return;
                }

                let value = scrollback_lines_entity.read(cx).value().to_string();
                if let Ok(lines) = value.parse::<usize>() {
                    let lines = AppSettings::normalize_terminal_scrollback_lines(lines);
                    this.scrollback_lines = lines;
                    cx.emit(SettingsPanelEvent::ScrollbackLinesChanged(lines));
                }
            },
        ));

        let scrollback_lines_step_entity = scrollback_lines_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &scrollback_lines_input_state,
            window,
            move |this, _state, event: &NumberInputEvent, window, cx| match event {
                NumberInputEvent::Step(action) => {
                    let lines = match action {
                        StepAction::Increment => this.scrollback_lines.saturating_add(1_000),
                        StepAction::Decrement => this.scrollback_lines.saturating_sub(1_000),
                    };
                    let lines = AppSettings::normalize_terminal_scrollback_lines(lines);
                    this.scrollback_lines = lines;
                    scrollback_lines_step_entity.update(cx, |state: &mut InputState, cx| {
                        state.set_value(&lines.to_string(), window, cx);
                    });
                    cx.emit(SettingsPanelEvent::ScrollbackLinesChanged(lines));
                }
            },
        ));

        let tmux_socket_entity = tmux_socket_input_state.clone();
        subscriptions.push(cx.subscribe_in(
            &tmux_socket_input_state,
            window,
            move |this, _state, event: &InputEvent, _window, cx| {
                if this.suppress_tmux_socket_change {
                    return;
                }
                match event {
                    InputEvent::Change => {
                        this.tmux_socket = tmux_socket_entity.read(cx).value().to_string();
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        let value = tmux_socket_entity.read(cx).value().trim().to_string();
                        this.tmux_socket = value.clone();
                        cx.emit(SettingsPanelEvent::TmuxSocketChanged(value));
                    }
                    _ => {}
                }
            },
        ));

        // 订阅字体选择事件
        subscriptions.push(cx.subscribe_in(
            &font_select_state,
            window,
            move |this, _state, event: &SelectEvent<Vec<TerminalFontOption>>, _window, cx| {
                if let SelectEvent::Confirm(Some(font_family)) = event {
                    this.font_family = font_family.clone();
                    cx.emit(SettingsPanelEvent::FontFamilyChanged(
                        font_family.to_string(),
                    ));
                }
            },
        ));

        // 订阅弹层背景不透明度滑块。
        // 拖动过程中只重绘面板（百分比读数直接读滑块 state，弹层此时并不在屏幕上），
        // 松手时才写回设置，避免一路拖动把 settings.json 写十几遍。
        subscriptions.push(cx.subscribe(
            &suggestion_popup_opacity_slider,
            |this, _slider, event: &SliderEvent, cx| match event {
                SliderEvent::Change(_) => {
                    cx.notify();
                }
                SliderEvent::Release(value) => {
                    let opacity =
                        AppSettings::normalize_terminal_suggestion_popup_opacity(value.start());
                    if this.suggestion_popup_opacity == opacity {
                        return;
                    }
                    this.suggestion_popup_opacity = opacity;
                    cx.emit(SettingsPanelEvent::SuggestionPopupOpacityChanged(opacity));
                    cx.notify();
                }
            },
        ));

        Self {
            font_size_input_state,
            line_height_scale_input_state,
            scrollback_lines_input_state,
            font_select_state,
            current_theme: initial_theme.clone(),
            font_size,
            line_height_scale,
            font_family: initial_font_family,
            suppress_font_size_change: false,
            suppress_line_height_scale_change: false,
            scrollback_lines,
            suppress_scrollback_lines_change: false,
            cursor_blink: false,
            confirm_multiline_paste: true,
            confirm_high_risk_command: true,
            auto_copy,
            autocomplete_enabled,
            suggestion_popup_enabled,
            suggestion_popup_opacity,
            suggestion_popup_opacity_slider,
            middle_click_paste,
            right_click_paste,
            paste_image_upload,
            sync_path,
            vim_scroll_to_arrow_keys,
            selection_highlight,
            show_line_timestamps,
            show_line_numbers,
            tmux_integration,
            tmux_socket,
            tmux_socket_input_state,
            suppress_tmux_socket_change: false,
            custom_highlights: Vec::new(),
            has_file_manager,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// 设置当前主题
    pub fn set_current_theme(
        &mut self,
        theme: TerminalTheme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.current_theme = theme;
        cx.notify();
    }

    pub fn set_font_size(&mut self, font_size: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.font_size = font_size;
        self.suppress_font_size_change = true;
        self.font_size_input_state.update(cx, |state, cx| {
            state.set_value(&format!("{:.0}", font_size), window, cx);
        });
        self.suppress_font_size_change = false;
        cx.notify();
    }

    pub fn set_line_height_scale(
        &mut self,
        scale: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scale = AppSettings::normalize_terminal_line_height_scale(scale);
        if (self.line_height_scale - scale).abs() < f32::EPSILON {
            return;
        }
        self.line_height_scale = scale;
        self.suppress_line_height_scale_change = true;
        self.line_height_scale_input_state.update(cx, |state, cx| {
            state.set_value(format!("{:.2}", scale), window, cx);
        });
        self.suppress_line_height_scale_change = false;
        cx.notify();
    }

    pub fn set_font_family(
        &mut self,
        font_family: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.font_family = font_family.clone();
        let installed_font_names = cx.text_system().all_font_names();
        let fonts = terminal_font_options(
            AppSettings::global(cx).custom_fonts.as_slice(),
            &installed_font_names,
        );
        self.font_select_state.update(cx, |state, cx| {
            state.set_items(fonts, window, cx);
            state.set_selected_value(&font_family, window, cx);
        });
        cx.notify();
    }

    pub fn set_scrollback_lines(
        &mut self,
        lines: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lines = AppSettings::normalize_terminal_scrollback_lines(lines);
        self.scrollback_lines = lines;
        self.suppress_scrollback_lines_change = true;
        self.scrollback_lines_input_state.update(cx, |state, cx| {
            state.set_value(&lines.to_string(), window, cx);
        });
        self.suppress_scrollback_lines_change = false;
        cx.notify();
    }

    pub fn set_auto_copy(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_copy = enabled;
        cx.notify();
    }

    pub fn set_autocomplete_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.autocomplete_enabled = enabled;
        cx.notify();
    }

    pub fn set_suggestion_popup_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.suggestion_popup_enabled = enabled;
        cx.notify();
    }

    pub fn set_suggestion_popup_opacity(
        &mut self,
        opacity: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opacity = AppSettings::normalize_terminal_suggestion_popup_opacity(opacity);
        if self.suggestion_popup_opacity == opacity {
            return;
        }
        self.suggestion_popup_opacity = opacity;
        self.suggestion_popup_opacity_slider
            .update(cx, |slider, cx| {
                slider.set_value(opacity, window, cx);
            });
        cx.notify();
    }

    pub fn set_middle_click_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.middle_click_paste = enabled;
        cx.notify();
    }

    pub fn set_right_click_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.right_click_paste = enabled;
        cx.notify();
    }

    pub fn set_paste_image_upload(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.paste_image_upload = enabled;
        cx.notify();
    }

    pub fn set_vim_scroll_to_arrow_keys(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.vim_scroll_to_arrow_keys = enabled;
        cx.notify();
    }

    pub fn set_sync_path(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.sync_path = enabled;
        cx.notify();
    }

    pub fn set_custom_highlights(
        &mut self,
        rules: Vec<TerminalHighlightRule>,
        cx: &mut Context<Self>,
    ) {
        self.custom_highlights = rules;
        cx.notify();
    }

    pub fn set_cursor_blink(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.cursor_blink = enabled;
        cx.notify();
    }

    pub fn set_selection_highlight(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.selection_highlight = enabled;
        cx.notify();
    }

    pub fn set_show_line_timestamps(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.show_line_timestamps = enabled;
        cx.notify();
    }

    pub fn set_show_line_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.show_line_numbers = enabled;
        cx.notify();
    }

    pub fn set_tmux_integration(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.tmux_integration = enabled;
        cx.notify();
    }

    pub fn set_tmux_socket(&mut self, socket: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tmux_socket = socket.to_string();
        self.suppress_tmux_socket_change = true;
        self.tmux_socket_input_state.update(cx, |state, cx| {
            state.set_value(socket, window, cx);
        });
        self.suppress_tmux_socket_change = false;
        cx.notify();
    }

    pub fn set_confirm_multiline_paste(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.confirm_multiline_paste = enabled;
        cx.notify();
    }

    pub fn set_confirm_high_risk_command(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.confirm_high_risk_command = enabled;
        cx.notify();
    }

    fn emit_custom_highlights_changed(&self, cx: &mut Context<Self>) {
        cx.emit(SettingsPanelEvent::CustomHighlightsChanged(
            self.custom_highlights.clone(),
        ));
    }

    fn next_rule_id() -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间应晚于 UNIX 纪元")
            .as_nanos();
        format!("custom-highlight-{nanos}")
    }

    fn open_rule_editor(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = index.and_then(|idx| self.custom_highlights.get(idx).cloned());
        let initial_pattern = existing
            .as_ref()
            .map(|rule| rule.pattern.clone())
            .unwrap_or_default();
        let initial_foreground = existing
            .as_ref()
            .and_then(|rule| rule.foreground.clone())
            .unwrap_or_default();
        let initial_background = existing
            .as_ref()
            .and_then(|rule| rule.background.clone())
            .unwrap_or_default();
        let initial_priority = existing
            .as_ref()
            .map(|rule| rule.priority.to_string())
            .unwrap_or_else(|| "50".to_string());
        let initial_note = existing
            .as_ref()
            .map(|rule| rule.note.clone())
            .unwrap_or_default();
        let pattern_state = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(t!("CustomHighlight.placeholders.regex"));
            if !initial_pattern.is_empty() {
                state = state.default_value(&initial_pattern);
            }
            state
        });
        let foreground_color = parse_optional_hex_color(Some(&initial_foreground));
        let background_color = parse_optional_hex_color(Some(&initial_background));
        let foreground_state = cx.new(|cx| {
            let state = ColorPickerState::new(window, cx);
            match foreground_color {
                Some(color) => state.default_value(color),
                None => state,
            }
        });
        let background_state = cx.new(|cx| {
            let state = ColorPickerState::new(window, cx);
            match background_color {
                Some(color) => state.default_value(color),
                None => state,
            }
        });
        let priority_state = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("50")
                .pattern(regex::Regex::new(r"^\d{0,3}$").expect("priority regex 应可编译"));
            state = state.default_value(&initial_priority);
            state
        });
        let note_state = cx.new(|cx| {
            let mut state =
                InputState::new(window, cx).placeholder(t!("CustomHighlight.placeholders.note"));
            if !initial_note.is_empty() {
                state = state.default_value(&initial_note);
            }
            state
        });
        let enabled = existing.as_ref().map(|rule| rule.enabled).unwrap_or(true);
        let view = cx.entity().clone();
        let title = if existing.is_some() {
            t!("CustomHighlight.edit_rule_title").to_string()
        } else {
            t!("CustomHighlight.add_rule_title").to_string()
        };

        let dialog_colors = self.colors();
        window.open_dialog(cx, move |dialog, window, _cx| {
            let dialog_button_style =
                dialog_colors.icon_button_variant(dialog_colors.foreground, _cx);
            let view_ok = view.clone();
            let pattern_ok = pattern_state.clone();
            let foreground_ok = foreground_state.clone();
            let background_ok = background_state.clone();
            let foreground_clear = foreground_state.clone();
            let background_clear = background_state.clone();
            let priority_ok = priority_state.clone();
            let note_ok = note_state.clone();
            let existing_rule = existing.clone();

            dialog
                .title(title.clone())
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xs().child(t!("CustomHighlight.fields.regex")))
                                .child(Input::new(&pattern_state).small().w_full()),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(t!("CustomHighlight.fields.foreground")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(ColorPicker::new(&foreground_state).small())
                                                .child(
                                                    Button::new(
                                                        "custom-highlight-clear-foreground",
                                                    )
                                                    .label(t!("Common.none").to_string())
                                                    .ghost()
                                                    .custom(dialog_button_style.clone())
                                                    .xsmall()
                                                    .on_click(window.listener_for(
                                                        &foreground_clear,
                                                        move |state, _, window, cx| {
                                                            state.clear_value(window, cx);
                                                        },
                                                    )),
                                                ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(t!("CustomHighlight.fields.background")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(ColorPicker::new(&background_state).small())
                                                .child(
                                                    Button::new(
                                                        "custom-highlight-clear-background",
                                                    )
                                                    .label(t!("Common.none").to_string())
                                                    .ghost()
                                                    .custom(dialog_button_style.clone())
                                                    .xsmall()
                                                    .on_click(window.listener_for(
                                                        &background_clear,
                                                        move |state, _, window, cx| {
                                                            state.clear_value(window, cx);
                                                        },
                                                    )),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    v_flex()
                                        .w(px(96.0))
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(t!("CustomHighlight.fields.priority")),
                                        )
                                        .child(Input::new(&priority_state).small()),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .child(t!("CustomHighlight.fields.note")),
                                        )
                                        .child(Input::new(&note_state).small().w_full()),
                                ),
                        )
                        .into_any_element(),
                )
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(t!("Common.save").to_string())
                        .cancel_text(t!("Common.cancel").to_string()),
                )
                .on_ok(move |_event, window, cx| {
                    let pattern = pattern_ok.read(cx).value().trim().to_string();
                    let foreground = serialize_optional_color(foreground_ok.read(cx).value());
                    let background = serialize_optional_color(background_ok.read(cx).value());
                    let note = note_ok.read(cx).value().trim().to_string();
                    let priority_text = priority_ok.read(cx).value().trim().to_string();
                    let priority = if priority_text.is_empty() {
                        50
                    } else if let Ok(priority) = priority_text.parse::<u8>() {
                        priority
                    } else {
                        window.push_notification(
                            Notification::error(t!("CustomHighlight.errors.invalid_priority")),
                            cx,
                        );
                        return false;
                    };

                    let rule = TerminalHighlightRule {
                        id: existing_rule
                            .as_ref()
                            .map(|rule| rule.id.clone())
                            .unwrap_or_else(SettingsPanel::next_rule_id),
                        enabled,
                        pattern,
                        foreground,
                        background,
                        priority,
                        note,
                    };

                    if let Err(error) = validate_rule_for_save(&rule) {
                        window.push_notification(Notification::error(error), cx);
                        return false;
                    }

                    view_ok.update(cx, |this, cx| {
                        match index {
                            Some(idx) if idx < this.custom_highlights.len() => {
                                this.custom_highlights[idx] = rule;
                            }
                            _ => this.custom_highlights.push(rule),
                        }
                        this.emit_custom_highlights_changed(cx);
                        cx.notify();
                    });
                    true
                })
        });
    }

    /// 设置主题（用户点击主题时调用）
    fn set_theme(&mut self, theme: TerminalTheme, cx: &mut Context<Self>) {
        self.current_theme = theme.clone();
        cx.emit(SettingsPanelEvent::ThemeChanged(theme));
        cx.notify();
    }

    fn colors(&self) -> TerminalColors {
        self.current_theme.colors()
    }

    /// 侧边栏内联按钮的变体：ghost 变体读全局应用主题前景色，
    /// 浅色应用主题 + 深色终端主题时按钮文字会变成近背景的暗字，
    /// 所以这里显式用终端前景色（与 `TerminalColors::icon_button_variant` 同一套用法）。
    fn inline_ghost_variant(&self, cx: &App) -> ButtonCustomVariant {
        self.colors()
            .icon_button_variant(self.colors().foreground, cx)
    }

    /// 渲染主题项
    fn render_theme_item(&self, theme: TerminalTheme, cx: &mut Context<Self>) -> AnyElement {
        let is_current = self.current_theme.name == theme.name;
        let theme_for_click = theme.clone();
        let colors = self.colors();
        let accent = colors.accent;
        let accent_fg = colors.accent_foreground;
        let muted = colors.muted;
        let border = colors.border;
        let theme_display_name = theme.display_name();

        div()
            .id(SharedString::from(format!("theme-{}", theme.name)))
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .when(is_current, |style| style.bg(accent).text_color(accent_fg))
            .when(!is_current, |style| style.hover(|style| style.bg(muted)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.set_theme(theme_for_click.clone(), cx);
                }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(border),
                    )
                    .child(
                        div()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded_md()
                            .bg(theme.foreground)
                            .border_1()
                            .border_color(border),
                    ),
            )
            .child(div().flex_1().text_sm().child(theme_display_name))
            .when(is_current, |item| {
                item.child(Icon::new(IconName::Check).with_size(Size::Small))
            })
            .into_any_element()
    }

    /// 只说明搜索入口；搜索输入与匹配状态仍由终端独立浮层持有。
    fn render_search_help_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted_fg = colors.muted_foreground;
        let shortcut = crate::view::keybindings::terminal_search_shortcut_label(cx);

        v_flex()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted_fg)
                    .child(t!("Settings.search").to_uppercase()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(t!("Settings.search_open_hint", shortcut = shortcut)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(t!("Settings.search_shortcuts_hint")),
            )
    }

    /// 渲染字体设置区域
    fn render_font_section(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let fg = colors.foreground;
        let muted_fg = colors.muted_foreground;

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            // 字体大小
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.font_size").to_uppercase()),
                    )
                    .child(
                        NumberInput::new(&self.font_size_input_state)
                            .small()
                            .appearance(false)
                            .text_color(fg)
                            .suffix(div().text_xs().text_color(muted_fg).child("px")),
                    ),
            )
            // 行高
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.line_height_scale").to_uppercase()),
                    )
                    .child(
                        NumberInput::new(&self.line_height_scale_input_state)
                            .small()
                            .appearance(false)
                            .text_color(fg)
                            .suffix(div().text_xs().text_color(muted_fg).child("×")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(t!("Settings.line_height_scale_help")),
                    ),
            )
            // 字体选择
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.font_family").to_uppercase()),
                    )
                    .child(
                        Select::new(&self.font_select_state)
                            .small()
                            .appearance(false)
                            .text_color(fg)
                            .placeholder(t!("Settings.font_family_placeholder")),
                    ),
            )
    }

    fn render_scrollback_section(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted_fg = colors.muted_foreground;

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.scrollback_lines").to_uppercase()),
                    )
                    .child(
                        NumberInput::new(&self.scrollback_lines_input_state)
                            .small()
                            .appearance(false)
                            .text_color(colors.foreground)
                            .suffix(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(t!("Settings.lines")),
                            ),
                    )
                    .child(div().text_xs().text_color(muted_fg).child(t!(
                        "Settings.scrollback_lines_help",
                        min = AppSettings::MIN_TERMINAL_SCROLLBACK_LINES,
                        max = AppSettings::MAX_TERMINAL_SCROLLBACK_LINES
                    ))),
            )
    }

    fn render_tmux_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted_fg = colors.muted_foreground;
        let tmux_integration = self.tmux_integration;

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.tmux_section").to_uppercase()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.tmux_integration")))
                            .child(
                                Switch::new("tmux-integration-switch")
                                    .checked(tmux_integration)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.tmux_integration = *checked;
                                        cx.emit(SettingsPanelEvent::TmuxIntegrationChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(t!("Settings.tmux_socket")),
                            )
                            .child(
                                Input::new(&self.tmux_socket_input_state)
                                    .small()
                                    .appearance(false)
                                    .text_color(colors.foreground)
                                    .w_full(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(t!("Settings.tmux_socket_help")),
                            ),
                    ),
            )
    }

    /// 渲染光标设置区域
    fn render_cursor_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted_fg = colors.muted_foreground;
        let cursor_blink = self.cursor_blink;

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.cursor").to_uppercase()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.cursor_blink")))
                            .child(
                                Switch::new("cursor-blink-switch")
                                    .checked(cursor_blink)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.cursor_blink = *checked;
                                        cx.emit(SettingsPanelEvent::CursorBlinkChanged(*checked));
                                    })),
                            ),
                    ),
            )
    }

    fn render_safety_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted_fg = colors.muted_foreground;

        let confirm_multiline = self.confirm_multiline_paste;
        let confirm_high_risk = self.confirm_high_risk_command;
        let auto_copy = self.auto_copy;
        let autocomplete_enabled = self.autocomplete_enabled;
        let suggestion_popup_enabled = self.suggestion_popup_enabled;
        // 百分比读数直接取滑块 state：拖动中面板要跟手，写入设置则等松手。
        let suggestion_popup_opacity_percent = (self
            .suggestion_popup_opacity_slider
            .read(cx)
            .value()
            .start()
            * 100.0)
            .round() as i32;
        let middle_click_paste = self.middle_click_paste;
        let right_click_paste = self.right_click_paste;
        let paste_image_upload = self.paste_image_upload;
        let vim_scroll_to_arrow_keys = self.vim_scroll_to_arrow_keys;
        let selection_highlight = self.selection_highlight;
        let show_line_timestamps = self.show_line_timestamps;
        let show_line_numbers = self.show_line_numbers;

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.safety").to_uppercase()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .child(t!("Settings.confirm_multiline_paste")),
                            )
                            .child(
                                Switch::new("confirm-multiline-paste-switch")
                                    .checked(confirm_multiline)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.confirm_multiline_paste = *checked;
                                        cx.emit(SettingsPanelEvent::ConfirmMultilinePasteChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.right_click_paste")))
                            .child(
                                Switch::new("right-click-paste-switch")
                                    .checked(right_click_paste)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.right_click_paste = *checked;
                                        cx.emit(SettingsPanelEvent::RightClickPasteChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.paste_image_upload")))
                            .child(
                                Switch::new("paste-image-upload-switch")
                                    .checked(paste_image_upload)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.paste_image_upload = *checked;
                                        cx.emit(SettingsPanelEvent::PasteImageUploadChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .child(t!("Settings.confirm_high_risk_command")),
                            )
                            .child(
                                Switch::new("confirm-high-risk-command-switch")
                                    .checked(confirm_high_risk)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.confirm_high_risk_command = *checked;
                                        cx.emit(SettingsPanelEvent::ConfirmHighRiskCommandChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.auto_copy")))
                            .child(
                                Switch::new("auto-copy-switch")
                                    .checked(auto_copy)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.auto_copy = *checked;
                                        cx.emit(SettingsPanelEvent::AutoCopyChanged(*checked));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.autocomplete")))
                            .child(
                                Switch::new("terminal-autocomplete-switch")
                                    .checked(autocomplete_enabled)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.autocomplete_enabled = *checked;
                                        cx.emit(SettingsPanelEvent::AutocompleteChanged(*checked));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.suggestion_popup")))
                            .child(
                                Switch::new("terminal-suggestion-popup-switch")
                                    .checked(suggestion_popup_enabled)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.suggestion_popup_enabled = *checked;
                                        cx.emit(SettingsPanelEvent::SuggestionPopupChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_sm()
                                            .child(t!("Settings.suggestion_popup_opacity")),
                                    )
                                    .child(div().text_xs().text_color(muted_fg).child(t!(
                                        "Settings.suggestion_popup_opacity_value",
                                        percent = suggestion_popup_opacity_percent
                                    ))),
                            )
                            .child(
                                Slider::new(&self.suggestion_popup_opacity_slider)
                                    .w_full()
                                    .disabled(!suggestion_popup_enabled),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(t!("Settings.suggestion_popup_opacity_help")),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.middle_click_paste")))
                            .child(
                                Switch::new("middle-click-paste-switch")
                                    .checked(middle_click_paste)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.middle_click_paste = *checked;
                                        cx.emit(SettingsPanelEvent::MiddleClickPasteChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .child(t!("Settings.vim_scroll_to_arrow_keys")),
                            )
                            .child(
                                Switch::new("vim-scroll-to-arrow-keys-switch")
                                    .checked(vim_scroll_to_arrow_keys)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.vim_scroll_to_arrow_keys = *checked;
                                        cx.emit(SettingsPanelEvent::VimScrollToArrowKeysChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.selection_highlight")))
                            .child(
                                Switch::new("selection-highlight-switch")
                                    .checked(selection_highlight)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.selection_highlight = *checked;
                                        cx.emit(SettingsPanelEvent::SelectionHighlightChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.show_line_timestamps")))
                            .child(
                                Switch::new("show-line-timestamps-switch")
                                    .checked(show_line_timestamps)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.show_line_timestamps = *checked;
                                        cx.emit(SettingsPanelEvent::ShowLineTimestampsChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(t!("Settings.show_line_numbers")))
                            .child(
                                Switch::new("show-line-numbers-switch")
                                    .checked(show_line_numbers)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.show_line_numbers = *checked;
                                        cx.emit(SettingsPanelEvent::ShowLineNumbersChanged(
                                            *checked,
                                        ));
                                    })),
                            ),
                    ),
            )
    }

    /// 渲染文件管理器设置区域（仅 SSH 终端有文件管理器时显示）
    fn render_file_manager_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted_fg = colors.muted_foreground;
        let sync_path = self.sync_path;

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("Settings.file_manager_section").to_uppercase()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .child(t!("Settings.sync_path_with_terminal")),
                            )
                            .child(
                                Switch::new("sync-path-switch")
                                    .checked(sync_path)
                                    .small()
                                    .on_click(cx.listener(|this, checked: &bool, _window, cx| {
                                        this.sync_path = *checked;
                                        cx.emit(SettingsPanelEvent::SyncPathChanged(*checked));
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(t!("Settings.sync_path_help")),
                    ),
            )
    }

    fn render_highlight_rule_row(
        &self,
        index: usize,
        rule: &TerminalHighlightRule,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.colors();
        let border = colors.border;
        let muted = colors.muted;
        let muted_fg = colors.muted_foreground;
        let enabled = rule.enabled;
        let pattern = rule.pattern.clone();
        let note = if rule.note.trim().is_empty() {
            t!("CustomHighlight.no_note").to_string()
        } else {
            rule.note.clone()
        };
        let priority = rule.priority;
        let fg_preview = rule
            .foreground
            .as_deref()
            .and_then(|value| try_parse_color(value).ok());
        let bg_preview = rule
            .background
            .as_deref()
            .and_then(|value| try_parse_color(value).ok());

        v_flex()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(muted)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new(SharedString::from(format!(
                                    "custom-highlight-enabled-{index}"
                                )))
                                .checked(enabled)
                                .small()
                                .on_click(cx.listener(
                                    move |this, checked: &bool, _window, cx| {
                                        if let Some(rule) = this.custom_highlights.get_mut(index) {
                                            rule.enabled = *checked;
                                            this.emit_custom_highlights_changed(cx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(pattern.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .ml_2()
                            .items_center()
                            .child(
                                Button::new(SharedString::from(format!(
                                    "custom-highlight-edit-{index}"
                                )))
                                .label(t!("CustomHighlight.actions.edit").to_string())
                                .ghost()
                                .custom(self.inline_ghost_variant(cx))
                                .xsmall()
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_rule_editor(Some(index), window, cx);
                                    },
                                )),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "custom-highlight-delete-{index}"
                                )))
                                .label(t!("CustomHighlight.actions.delete").to_string())
                                .ghost()
                                .custom(self.inline_ghost_variant(cx))
                                .xsmall()
                                .on_click(cx.listener(
                                    move |this, _, _window, cx| {
                                        if index < this.custom_highlights.len() {
                                            this.custom_highlights.remove(index);
                                            this.emit_custom_highlights_changed(cx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted_fg)
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(note),
                    )
                    .child(div().flex_shrink_0().text_xs().text_color(muted_fg).child(
                        t!("CustomHighlight.priority_value", priority = priority).to_string(),
                    ))
                    .when_some(fg_preview, |this, color| {
                        this.child(
                            div()
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded_sm()
                                .bg(color)
                                .border_1()
                                .border_color(border),
                        )
                    })
                    .when_some(bg_preview, |this, color| {
                        this.child(
                            div()
                                .w(px(14.0))
                                .h(px(14.0))
                                .rounded_sm()
                                .bg(color)
                                .border_1()
                                .border_color(border),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_custom_highlight_section(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted = colors.muted;
        let muted_fg = colors.muted_foreground;
        let rows: Vec<AnyElement> = self
            .custom_highlights
            .iter()
            .enumerate()
            .map(|(index, rule)| self.render_highlight_rule_row(index, rule, cx))
            .collect();

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(t!("CustomHighlight.title").to_uppercase()),
                    )
                    .child(
                        Button::new("custom-highlight-add")
                            .label(t!("CustomHighlight.add_rule").to_string())
                            .ghost()
                            .custom(self.inline_ghost_variant(cx))
                            .xsmall()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_rule_editor(None, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(t!("CustomHighlight.description")),
            )
            .child(
                div()
                    .rounded_md()
                    .bg(muted)
                    .p_2()
                    .children(if rows.is_empty() {
                        vec![
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(t!("CustomHighlight.empty"))
                                .into_any_element(),
                        ]
                    } else {
                        rows
                    }),
            )
    }

    /// 渲染主题选择区域
    fn render_theme_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        let border = colors.border;
        let muted = colors.muted;
        let muted_fg = colors.muted_foreground;
        let theme_items = TerminalTheme::all(cx.theme())
            .into_iter()
            .map(|theme| self.render_theme_item(theme, cx))
            .collect::<Vec<_>>();

        v_flex()
            .gap_3()
            .p_3()
            .border_t_1()
            .border_color(border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted_fg)
                    .child(t!("Settings.theme").to_uppercase()),
            )
            .child(
                div()
                    .id("theme-list")
                    .rounded_md()
                    .bg(muted)
                    .p_1()
                    .children(theme_items),
            )
    }
}

fn parse_optional_hex_color(value: Option<&str>) -> Option<Hsla> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| Hsla::parse_hex(value).ok())
}

fn serialize_optional_color(value: Option<Hsla>) -> Option<String> {
    value.map(|color| color.to_hex())
}

fn validate_rule_for_save(rule: &TerminalHighlightRule) -> Result<(), String> {
    if rule.pattern.trim().is_empty() {
        return Err(t!("CustomHighlight.errors.pattern_required").to_string());
    }
    if rule.foreground.is_none() && rule.background.is_none() {
        return Err(t!("CustomHighlight.errors.color_required").to_string());
    }
    regex::Regex::new(&rule.pattern)
        .map_err(|error| t!("CustomHighlight.errors.invalid_regex", error = error).to_string())?;
    if let Some(foreground) = rule.foreground.as_deref() {
        try_parse_color(foreground).map_err(|error| {
            t!("CustomHighlight.errors.invalid_foreground", error = error).to_string()
        })?;
    }
    if let Some(background) = rule.background.as_deref() {
        try_parse_color(background).map_err(|error| {
            t!("CustomHighlight.errors.invalid_background", error = error).to_string()
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_optional_hex_color, serialize_optional_color, terminal_font_options};
    use gpui::Hsla;
    use one_core::settings::{CustomFont, default_grid_monospace_font_family};

    #[test]
    fn parse_optional_hex_color_returns_none_for_invalid_input() {
        assert!(parse_optional_hex_color(None).is_none());
        assert!(parse_optional_hex_color(Some("bad-color")).is_none());
    }

    #[test]
    fn parse_and_serialize_optional_hex_color_round_trip() {
        let color = parse_optional_hex_color(Some("#64C8FF")).expect("应解析有效 hex");
        let serialized = serialize_optional_color(Some(color)).expect("应序列化颜色");
        let reparsed = parse_optional_hex_color(Some(&serialized));

        assert!(serialized.starts_with('#'));
        assert!(matches!(serialized.len(), 7 | 9));
        assert!(reparsed.is_some());
    }

    #[test]
    fn serialize_optional_color_returns_none_when_empty() {
        assert_eq!(serialize_optional_color(None::<Hsla>), None);
    }

    #[test]
    fn terminal_font_options_include_only_custom_monospace_families() {
        let installed = vec!["Custom Mono".to_string()];
        let fonts = terminal_font_options(
            &[
                CustomFont {
                    path: "/tmp/NotoSansSC-VF.ttf".to_string(),
                    families: vec!["Noto Sans SC".to_string()],
                    monospace_families: Vec::new(),
                },
                CustomFont {
                    path: "/tmp/CustomMono.ttf".to_string(),
                    families: vec!["Custom Mono".to_string()],
                    monospace_families: vec!["Custom Mono".to_string()],
                },
            ],
            &installed,
        );
        let values = fonts
            .into_iter()
            .map(|font| font.value.to_string())
            .collect::<Vec<_>>();

        assert!(values.iter().any(|font| font == "Custom Mono"));
        assert!(!values.iter().any(|font| font == "Noto Sans SC"));
    }

    #[test]
    fn terminal_font_options_exclude_builtin_cjk_ui_fonts() {
        let fonts = terminal_font_options(&[], &[]);
        let values = fonts
            .into_iter()
            .map(|font| font.value.to_string())
            .collect::<Vec<_>>();

        assert!(!values.iter().any(|font| font == "Noto Sans Mono CJK SC"));
        assert!(!values.iter().any(|font| font == "Source Han Mono SC"));
        assert!(!values.iter().any(|font| font == "Noto Sans CJK SC"));
        assert!(!values.iter().any(|font| font == "Source Han Sans SC"));
        assert!(!values.iter().any(|font| font == "Microsoft YaHei"));
        assert!(!values.iter().any(|font| font == "PingFang SC"));
        assert!(!values.iter().any(|font| font == "SimSun"));
    }

    #[test]
    fn terminal_font_options_exclude_custom_fallback_only_fonts() {
        let installed = vec!["Custom Mono".to_string()];
        let fonts = terminal_font_options(
            &[CustomFont {
                path: "/tmp/CjkFonts.ttc".to_string(),
                families: vec!["PingFang SC".to_string()],
                monospace_families: vec![
                    "Noto Sans Mono CJK SC".to_string(),
                    "PingFang SC".to_string(),
                    "Custom Mono".to_string(),
                ],
            }],
            &installed,
        );
        let values = fonts
            .into_iter()
            .map(|font| font.value.to_string())
            .collect::<Vec<_>>();

        assert!(values.iter().any(|font| font == "Custom Mono"));
        assert!(!values.iter().any(|font| font == "Noto Sans Mono CJK SC"));
        assert!(!values.iter().any(|font| font == "PingFang SC"));
    }

    #[test]
    fn terminal_font_options_include_installed_system_fonts() {
        // issue #199：系统里已装好的字体应该直接可选，不需要先「导入字体」。
        let installed = vec!["Sarasa Mono SC".to_string(), "Consolas".to_string()];
        let fonts = terminal_font_options(&[], &installed);
        let values = fonts
            .iter()
            .map(|font| font.value.to_string())
            .collect::<Vec<_>>();

        assert!(values.iter().any(|font| font == "Sarasa Mono SC"));
        // 内置精选列表已经含有 Consolas，不应重复出现。
        assert_eq!(
            1,
            values
                .iter()
                .filter(|font| font.as_str() == "Consolas")
                .count()
        );
        // 系统字体是已安装状态，标签里不应带「(未安装)」。
        assert!(fonts.iter().any(|font| {
            font.value.as_ref() == "Sarasa Mono SC" && font.label.as_ref() == "Sarasa Mono SC"
        }));
    }

    #[test]
    fn terminal_font_options_exclude_installed_fallback_only_fonts() {
        // 这些字体只作为 fallback 使用，选成主字体后会被
        // `normalize_grid_monospace_font_family` 静默重置，所以即使系统里装了也不列出来。
        let installed = vec!["Microsoft YaHei".to_string(), "Sarasa Mono SC".to_string()];
        let values = terminal_font_options(&[], &installed)
            .into_iter()
            .map(|font| font.value.to_string())
            .collect::<Vec<_>>();

        assert!(!values.iter().any(|font| font == "Microsoft YaHei"));
        assert!(values.iter().any(|font| font == "Sarasa Mono SC"));
    }

    #[test]
    fn terminal_font_options_mark_missing_fonts_without_changing_values() {
        let default = default_grid_monospace_font_family();
        let installed = vec![default.to_string()];
        let fonts = terminal_font_options(
            &[CustomFont {
                path: "/tmp/CustomMono.ttf".to_string(),
                families: vec!["Custom Mono".to_string()],
                monospace_families: vec!["Custom Mono".to_string()],
            }],
            &installed,
        );

        assert!(
            fonts
                .iter()
                .any(|font| { font.value.as_ref() == default && font.label.as_ref() == default })
        );
        assert!(fonts.iter().any(|font| {
            font.value.as_ref() == "Fira Code" && font.label.as_ref() == "Fira Code (未安装)"
        }));
        assert!(fonts.iter().any(|font| {
            font.value.as_ref() == "Custom Mono" && font.label.as_ref() == "Custom Mono (未安装)"
        }));
    }

    #[test]
    fn sidebar_only_keeps_session_scoped_switches() {
        // 「悬浮工具条」「自动会话日志」是全局默认值，已经搬到「设置 → 终端」；
        // 侧边栏只管当前会话，防止这两个开关被塞回来。
        let source = include_str!("settings_panel.rs");
        // 断言里拼接字符串，避免断言文本本身被当成源码命中（自指）。
        assert!(!source.contains(concat!("pane-toolbar", "-switch")));
        assert!(!source.contains(concat!("automatic-session-logging", "-switch")));
        assert!(!source.contains(concat!("PaneToolbar", "Changed")));
        assert!(!source.contains(concat!("AutoSessionLogging", "Changed")));
        // 面板本身不落盘：会话覆盖由 TerminalView 收下，设置文件由「设置 → 终端」写。
        assert!(!source.contains(concat!("update", "_settings(")));
        assert!(!source.contains(concat!("AppSettings::", "update_and_save")));
    }

    #[test]
    fn session_footer_resets_overrides_instead_of_saving_them() {
        let source = include_str!("settings_panel.rs");
        assert!(source.contains(concat!("SettingsPanelEvent::", "ResetSessionDefaults")));

        let sidebar = include_str!("mod.rs");
        assert!(sidebar.contains("TerminalSidebarEvent::ResetSessionDefaults"));

        let view = include_str!("../view/sidebar_events.rs");
        assert!(view.contains("self.reset_session_overrides(window, cx);"));
    }

    #[test]
    fn session_scope_hint_sits_above_the_first_setting_section() {
        // 用户改完侧栏设置就关掉面板，提示必须在首屏，不能依赖滚动到底部才看见。
        let render = include_str!("settings_panel.rs")
            .rfind("impl Render for SettingsPanel")
            .map(|offset| &include_str!("settings_panel.rs")[offset..])
            .expect("应存在设置面板渲染实现");

        let hint = render
            .find("render_session_scope_hint")
            .expect("设置面板要给出「只对当前会话生效」的提示");
        let first_section = render
            .find("render_search_help_section")
            .expect("应存在搜索说明区域");

        assert!(hint < first_section, "会话范围提示应排在设置项之前");

        let source = include_str!("settings_panel.rs");
        assert!(source.contains(concat!("TerminalView.", "session_scope_hint_title")));
        assert!(source.contains(concat!("TerminalView.", "session_scope_hint_body")));
    }

    #[test]
    fn terminal_theme_list_uses_single_panel_scroll_container() {
        let source = include_str!("settings_panel.rs");
        let section_start = source
            .find("fn render_theme_section")
            .expect("应存在终端主题区域");
        let section_end = source[section_start..]
            .find("\nfn parse_optional_hex_color")
            .map(|offset| section_start + offset)
            .expect("应找到终端主题区域结尾");
        let theme_section = &source[section_start..section_end];
        let panel_render = source
            .rfind("impl Render for SettingsPanel")
            .map(|offset| &source[offset..])
            .expect("应存在设置面板渲染实现");

        assert!(theme_section.contains("TerminalTheme::all(cx.theme())"));
        assert!(theme_section.contains(".id(\"theme-list\")"));
        assert!(theme_section.contains(".children(theme_items)"));
        assert!(!theme_section.contains(".max_h("));
        assert!(!theme_section.contains(".overflow_y_scroll"));
        assert!(panel_render.contains(".id(\"settings-panel-scroll\")"));
        assert!(panel_render.contains(".overflow_y_scrollbar()"));
    }

    #[test]
    fn settings_panel_source_avoids_hard_coded_user_facing_strings() {
        let source = include_str!("settings_panel.rs");
        let forbidden_snippets = [
            format!(".child({:?})", "Settings"),
            format!(".placeholder({:?})", "Search..."),
            format!(".child({:?})", "SEARCH"),
            format!(".child({:?})", "Press ⌘G for next, ⇧⌘G for previous"),
            format!(".child({:?})", "FONT SIZE"),
            format!(".child({:?})", "FONT FAMILY"),
            format!(".placeholder({:?})", "Select font..."),
            format!(".child({:?})", "THEME"),
        ];

        for snippet in forbidden_snippets {
            assert!(
                !source.contains(&snippet),
                "settings_panel.rs still contains hard-coded UI text snippet: {snippet}"
            );
        }
    }
}

impl EventEmitter<SettingsPanelEvent> for SettingsPanel {}

impl Focusable for SettingsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SettingsPanel {
    /// 面板顶部的会话范围说明。
    ///
    /// 侧栏改的是「当前标签页」的临时覆盖，不落盘；全局默认值在设置中心的终端页。
    /// 提示放在首屏而不是底部，因为多数人改完字体就关面板了。
    fn render_session_scope_hint(&self) -> impl IntoElement {
        let colors = self.colors();

        v_flex()
            .gap_1()
            .p_3()
            .bg(colors.muted)
            .border_b_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Icon::new(IconName::Info)
                            .with_size(Size::Small)
                            .text_color(colors.accent),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.foreground)
                            .child(t!("TerminalView.session_scope_hint_title")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(t!("TerminalView.session_scope_hint_body")),
            )
    }

    /// 面板底部的会话级操作：这里的改动只影响当前标签页，可以一键回到设置里的全局默认。
    fn render_session_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = self.colors();
        v_flex()
            .flex_shrink_0()
            .w_full()
            .gap_1()
            .border_t_1()
            .border_color(colors.border)
            .px_3()
            .py_2()
            .child(
                Button::new("settings-reset-session-defaults")
                    .small()
                    .label(t!("TerminalView.reset_session_settings").to_string())
                    .on_click(cx.listener(|_this, _event, _window, cx| {
                        cx.emit(SettingsPanelEvent::ResetSessionDefaults);
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(t!("TerminalView.reset_session_settings_hint").to_string()),
            )
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_file_manager = self.has_file_manager;
        let colors = self.colors();

        v_flex()
            .size_full()
            .bg(colors.background)
            .text_color(colors.foreground)
            .child(
                div().flex_1().w_full().min_h_0().overflow_hidden().child(
                    div()
                        .id("settings-panel-scroll")
                        .size_full()
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .flex_shrink_0()
                                .pb_4()
                                .child(self.render_session_scope_hint())
                                .child(self.render_search_help_section(cx))
                                .child(self.render_font_section(cx))
                                .child(self.render_scrollback_section(cx))
                                .child(self.render_cursor_section(cx))
                                .child(self.render_tmux_section(cx))
                                .child(self.render_safety_section(cx))
                                .when(has_file_manager, |el| {
                                    el.child(self.render_file_manager_section(cx))
                                })
                                .child(self.render_custom_highlight_section(window, cx))
                                .child(self.render_theme_section(cx)),
                        ),
                ),
            )
            .child(self.render_session_footer(cx))
    }
}
