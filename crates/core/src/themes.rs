use crate::settings::AppSettings;
use crate::storage::get_config_dir;
use crate::theme_import::normalize_theme_source;
use crate::theme_sources::BUNDLED_THEMES;
use gpui::{Action, Anchor, App, Global, Hsla, SharedString, hsla};
use gpui_component::{
    ActiveTheme, Colorize, Theme, ThemeConfig, ThemeMode, ThemeRegistry, ThemeToken,
    scroll::ScrollbarMode, try_parse_color,
};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

const STATE_FILE: &str = "target/state.json";
const ACCENT_HOVER_AMOUNT: f32 = 0.1;
const ACCENT_ACTIVE_AMOUNT: f32 = 0.1;
const CUSTOM_SELECTION_ALPHA: f32 = 0.25;

macro_rules! define_window_surfaces {
    ($($field:ident),+ $(,)?) => {
        #[derive(Clone, Copy)]
        struct WindowSurfaceColors {
            $($field: Hsla,)+
        }

        #[derive(Clone, Copy)]
        struct WindowSurfaceTokens {
            $($field: ThemeToken,)+
        }

        impl WindowSurfaceColors {
            fn capture(theme: &Theme) -> Self {
                Self {
                    $($field: theme.colors.$field,)+
                }
            }

            fn apply(self, theme: &mut Theme, opacity: f32) {
                $(
                    // 主题文件本身可能已把某个表面设成透明或半透明，窗口透明度
                    // 只能继续降低它，不能把原本透明的位置重新画成实色。
                    theme.colors.$field = self.$field.alpha(self.$field.a.min(opacity));
                )+
            }

            fn is_applied(self, theme: &Theme, opacity: f32) -> bool {
                let mut applied = true;
                $(
                    applied &= (theme.colors.$field.a - self.$field.a.min(opacity)).abs()
                        <= f32::EPSILON;
                )+
                applied
            }

            #[cfg(test)]
            fn samples(self) -> Vec<(&'static str, f32)> {
                vec![
                    $( (stringify!($field), self.$field.a), )+
                ]
            }
        }

        impl WindowSurfaceTokens {
            fn capture(theme: &Theme) -> Self {
                Self {
                    $($field: theme.tokens.$field,)+
                }
            }

            fn apply(self, theme: &mut Theme, opacity: f32) {
                $(
                    // 语义 token 与 colors 是同一块表面的两种表示：纯色 token
                    // 按窗口透明度取 min，渐变 token 没有逐 stop 的调色 API，
                    // 只能整体等比降低 alpha。
                    let background = match self.$field.background.as_solid() {
                        Some(solid) => solid.alpha(solid.a.min(opacity)).into(),
                        None => self.$field.background.opacity(opacity),
                    };
                    theme.tokens.$field = ThemeToken::new(theme.colors.$field, background);
                )+
            }

            #[cfg(test)]
            fn samples(self) -> Vec<(&'static str, f32)> {
                vec![
                    $( (stringify!($field), self.$field.color.a), )+
                ]
            }
        }
    };
}

define_window_surfaces!(
    accent,
    accordion,
    background,
    button,
    button_active,
    button_danger,
    button_danger_active,
    button_danger_hover,
    button_hover,
    button_info,
    button_info_active,
    button_info_hover,
    button_primary,
    button_primary_active,
    button_primary_hover,
    button_secondary,
    button_secondary_active,
    button_secondary_hover,
    button_success,
    button_success_active,
    button_success_hover,
    button_warning,
    button_warning_active,
    button_warning_hover,
    danger,
    danger_active,
    danger_hover,
    description_list_label,
    drop_target,
    group_box,
    info,
    info_active,
    info_hover,
    list,
    list_active,
    list_even,
    list_head,
    list_hover,
    muted,
    overlay,
    popover,
    primary,
    primary_active,
    primary_hover,
    progress_bar,
    scrollbar,
    scrollbar_thumb,
    scrollbar_thumb_hover,
    secondary,
    secondary_active,
    secondary_hover,
    selection,
    sidebar,
    sidebar_accent,
    sidebar_primary,
    skeleton,
    slider_bar,
    slider_thumb,
    status_bar,
    success,
    success_active,
    success_hover,
    switch,
    switch_thumb,
    tab,
    tab_active,
    tab_bar,
    tab_bar_segmented,
    table,
    table_active,
    table_even,
    table_foot,
    table_head,
    table_hover,
    title_bar,
    warning,
    warning_active,
    warning_hover,
);

#[derive(Clone)]
struct WindowSurfaceBase {
    mode: ThemeMode,
    theme_name: SharedString,
    colors: WindowSurfaceColors,
    tokens: WindowSurfaceTokens,
}

impl Global for WindowSurfaceBase {}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    theme: SharedString,
    scrollbar_show: Option<ScrollbarMode>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            theme: "Navop Light".into(),
            scrollbar_show: Some(ScrollbarMode::Hover),
        }
    }
}

pub fn load_bundled(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    for source in BUNDLED_THEMES {
        if let Err(error) = registry.load_themes_from_str(source) {
            tracing::warn!(%error, "Failed to load bundled theme");
        }
    }
}

pub fn load_imported(cx: &mut App) {
    let Ok(directory) = imported_themes_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        if let Err(error) = ThemeRegistry::global_mut(cx).load_themes_from_str(&source) {
            tracing::warn!(%error, "Failed to load imported theme");
        }
    }
}

pub fn import_theme_files(paths: &[std::path::PathBuf], cx: &mut App) -> Result<usize, String> {
    let directory = imported_themes_dir().map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let mut imported = 0;
    for path in paths {
        let source = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {}", path.display(), error))?;
        let normalized = normalize_theme_source(path, &source)
            .map_err(|error| format!("{}: {}", path.display(), error))?;
        ThemeRegistry::global_mut(cx)
            .load_themes_from_str(&normalized)
            .map_err(|error| format!("{}: {}", path.display(), error))?;
        let file_stem = path
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("无效主题文件名: {}", path.display()))?;
        std::fs::write(directory.join(format!("{file_stem}.json")), normalized)
            .map_err(|error| error.to_string())?;
        imported += 1;
    }
    apply_appearance(&AppSettings::current(cx), cx);
    Ok(imported)
}

fn imported_themes_dir() -> anyhow::Result<std::path::PathBuf> {
    Ok(get_config_dir()?.join("themes"))
}

#[cfg(test)]
fn validate_theme_source(source: &str) -> Result<(), String> {
    let set = serde_json::from_str::<gpui_component::ThemeSet>(source)
        .map_err(|error| error.to_string())?;
    if set.themes.is_empty() {
        return Err("主题文件中没有 themes 配置".to_string());
    }
    Ok(())
}

pub fn init(cx: &mut App) {
    let json = std::fs::read_to_string(STATE_FILE).unwrap_or_default();
    let state = serde_json::from_str::<State>(&json).unwrap_or_default();
    if let Some(scrollbar_show) = state.scrollbar_show {
        Theme::global_mut(cx).scrollbar_mode = scrollbar_show;
    }
    cx.observe_global::<Theme>(|cx| {
        let state = State {
            theme: cx.theme().theme_name().clone(),
            scrollbar_show: Some(cx.theme().scrollbar_mode),
        };
        if let Ok(json) = serde_json::to_string_pretty(&state) {
            let _ = std::fs::write(STATE_FILE, json);
        }
    })
    .detach();

    cx.on_action(|switch: &SwitchTheme, cx| {
        let Some(config) = ThemeRegistry::global(cx).themes().get(&switch.0).cloned() else {
            return;
        };
        AppSettings::update_and_save(cx, |settings| {
            if config.mode.is_dark() {
                settings.dark_theme = config.name.to_string();
            } else {
                settings.light_theme = config.name.to_string();
            }
        });
        apply_appearance(&AppSettings::current(cx), cx);
    });
    cx.on_action(|switch: &SwitchThemeMode, cx| {
        let mode = switch.0;
        AppSettings::update_and_save(cx, |settings| {
            settings.theme_mode = if mode.is_dark() {
                "dark".to_string()
            } else {
                "light".to_string()
            };
            settings.auto_switch_theme = false;
        });
        apply_appearance(&AppSettings::current(cx), cx);
    });
}

pub fn apply_appearance(settings: &AppSettings, cx: &mut App) {
    let system_mode = ThemeMode::from(cx.window_appearance());
    let mode = settings.effective_theme_mode(system_mode);
    let (light_theme, dark_theme) = resolve_theme_pair(settings, cx);
    {
        let theme = Theme::global_mut(cx);
        theme.light_theme = light_theme;
        theme.dark_theme = dark_theme;
    }
    Theme::change(mode, None, cx);
    // 窗口右上角是新建连接、终端操作等高频控件；通知底部居中，
    // 既离开右侧操作区和顶部搜索区，也保持消息提示在视觉中心。
    Theme::global_mut(cx).notification.placement = Anchor::BottomCenter;
    // Navop's dense desktop layouts use the focused border without an
    // additional ring outside the control bounds.
    Theme::global_mut(cx).focus_ring = false;
    apply_custom_accent(settings, cx);
    // Theme::change 会通过主题配置的 typography 重置 font_family，这里重新应用
    // 用户配置的通用字体（字号 + 字体族），确保主题切换后字体设置仍生效。
    settings.apply_font_size(cx);
    capture_window_surface_base(cx);
    apply_window_opacity(settings, cx);
    cx.refresh_windows();
}

/// Applies the window transparency setting to every theme-owned surface.
///
/// GPUI's element-level `opacity` also fades text, icons and borders, which
/// reads as a brightness control rather than window transparency. The window is
/// already created with a transparent platform background, so lowering the
/// alpha of every background token lets the desktop show through while keeping
/// foreground content fully opaque.
pub fn apply_window_opacity(settings: &AppSettings, cx: &mut App) {
    let opacity = settings.window_opacity.clamp(
        AppSettings::MIN_WINDOW_OPACITY,
        AppSettings::MAX_WINDOW_OPACITY,
    );
    let surfaces = window_surface_base(cx);
    if surfaces.colors.is_applied(Theme::global(cx), opacity) {
        return;
    }

    Theme::update(cx, |theme| {
        surfaces.colors.apply(theme, opacity);
        surfaces.tokens.apply(theme, opacity);
    });
}

fn capture_window_surface_base(cx: &mut App) {
    let theme = Theme::global(cx);
    cx.set_global(WindowSurfaceBase {
        mode: theme.mode,
        theme_name: theme.theme_name().clone(),
        colors: WindowSurfaceColors::capture(theme),
        tokens: WindowSurfaceTokens::capture(theme),
    });
}

fn window_surface_base(cx: &mut App) -> WindowSurfaceBase {
    let (mode, theme_name) = {
        let theme = Theme::global(cx);
        (theme.mode, theme.theme_name().clone())
    };
    if let Some(base) = cx.try_global::<WindowSurfaceBase>()
        && base.mode == mode
        && base.theme_name == theme_name
    {
        return base.clone();
    }

    let theme = Theme::global(cx);
    let base = WindowSurfaceBase {
        mode,
        theme_name,
        colors: WindowSurfaceColors::capture(theme),
        tokens: WindowSurfaceTokens::capture(theme),
    };
    cx.set_global(base.clone());
    base
}

fn resolve_theme_pair(settings: &AppSettings, cx: &App) -> (Rc<ThemeConfig>, Rc<ThemeConfig>) {
    let registry = ThemeRegistry::global(cx);
    let light = find_theme(&settings.light_theme, ThemeMode::Light, registry)
        .or_else(|| find_theme("Navop Light", ThemeMode::Light, registry))
        .unwrap_or_else(|| registry.default_light_theme().clone());
    let dark = find_theme(&settings.dark_theme, ThemeMode::Dark, registry)
        .or_else(|| find_theme("Navop Dark", ThemeMode::Dark, registry))
        .unwrap_or_else(|| registry.default_dark_theme().clone());
    (light, dark)
}

fn find_theme(name: &str, mode: ThemeMode, registry: &ThemeRegistry) -> Option<Rc<ThemeConfig>> {
    registry
        .themes()
        .get(name)
        .filter(|theme| theme.mode == mode)
        .cloned()
}

fn contrast_ratio(first: gpui::Hsla, second: gpui::Hsla) -> f32 {
    fn luminance(color: gpui::Hsla) -> f32 {
        let rgb: gpui::Rgba = color.into();
        let linearize = |channel: f32| {
            if channel <= 0.03928 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linearize(rgb.r) + 0.7152 * linearize(rgb.g) + 0.0722 * linearize(rgb.b)
    }
    let (light, dark) = (luminance(first), luminance(second));
    (light.max(dark) + 0.05) / (light.min(dark) + 0.05)
}

pub fn apply_custom_accent(settings: &AppSettings, cx: &mut App) {
    if !settings.custom_accent_enabled {
        return;
    }
    let Ok(accent) = try_parse_color(&settings.custom_accent_color) else {
        return;
    };
    let light = hsla(0., 0., 1.0, 1.0);
    let dark = hsla(0., 0., 0.08, 1.0);
    let foreground = if contrast_ratio(light, accent) >= contrast_ratio(dark, accent) {
        light
    } else {
        dark
    };
    let theme = Theme::global_mut(cx);
    theme.primary = accent;
    theme.primary_hover = accent.lighten(ACCENT_HOVER_AMOUNT);
    theme.primary_active = accent.darken(ACCENT_ACTIVE_AMOUNT);
    theme.primary_foreground = foreground;
    theme.button_primary = accent;
    theme.button_primary_hover = theme.primary_hover;
    theme.button_primary_active = theme.primary_active;
    theme.button_primary_foreground = foreground;
    theme.accent = accent.opacity(0.12);
    theme.accent_foreground = theme.foreground;
    theme.ring = accent;
    theme.list_active_border = accent;
    theme.table_active_border = accent;
    theme.drag_border = accent;
    // 外壳选中态使用低对比弱底，沿用页面的 sidebar_primary 前景。
    theme.sidebar_accent = accent.opacity(0.12);
    theme.sidebar_accent_foreground = theme.sidebar_foreground;
    theme.selection = accent;
    theme.selection.a = CUSTOM_SELECTION_ALPHA;
}

#[derive(Action, Clone, PartialEq)]
#[action(namespace = themes, no_json)]
pub struct SwitchTheme(pub SharedString);

#[derive(Action, Clone, PartialEq)]
#[action(namespace = themes, no_json)]
pub struct SwitchThemeMode(pub ThemeMode);

#[cfg(test)]
mod tests {
    use gpui_component::{Colorize, ThemeMode, ThemeSet};

    use super::{BUNDLED_THEMES, CUSTOM_SELECTION_ALPHA, validate_theme_source};

    #[test]
    fn bundled_themes_include_light_and_dark_palettes() {
        let themes = BUNDLED_THEMES
            .iter()
            .flat_map(|source| serde_json::from_str::<ThemeSet>(source).unwrap().themes)
            .collect::<Vec<_>>();

        assert!(themes.iter().any(|theme| theme.name == "Navop Light"));
        assert!(themes.iter().any(|theme| theme.name == "Navop Dark"));
        assert!(themes.iter().any(|theme| theme.name == "Tokyo Night"));
        assert!(themes.iter().any(|theme| theme.name == "Matrix"));
        assert!(themes.iter().any(|theme| theme.mode == ThemeMode::Light));
        assert!(themes.iter().any(|theme| theme.mode == ThemeMode::Dark));
    }

    #[test]
    fn navop_theme_is_the_application_default() {
        let settings = crate::settings::AppSettings::default();

        assert_eq!(settings.light_theme, "Navop Light");
        assert_eq!(settings.dark_theme, "Navop Dark");
    }

    #[test]
    fn imported_theme_sources_must_contain_theme_entries() {
        assert!(validate_theme_source(r#"{"themes":[]}"#).is_err());
        assert!(validate_theme_source(BUNDLED_THEMES[0]).is_ok());
    }

    #[gpui::test]
    fn custom_accent_updates_application_semantic_colors(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(gpui_component::Theme::default());
            let settings = crate::settings::AppSettings {
                custom_accent_enabled: true,
                custom_accent_color: "#ff0000".to_string(),
                ..Default::default()
            };

            super::apply_custom_accent(&settings, cx);

            assert_eq!(
                "#FF0000",
                gpui_component::Theme::global(cx).primary.to_hex()
            );
            assert_eq!(
                gpui_component::Theme::global(cx).primary,
                gpui_component::Theme::global(cx).ring
            );
            let theme = gpui_component::Theme::global(cx);
            assert_eq!(theme.accent, theme.primary.opacity(0.12));
            assert_eq!(theme.accent_foreground, theme.foreground);
            assert!(super::contrast_ratio(theme.primary_foreground, theme.primary) >= 3.0);
        });
    }

    #[gpui::test]
    fn navop_appearance_uses_a_single_focused_border(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            super::load_bundled(cx);

            super::apply_appearance(&crate::settings::AppSettings::default(), cx);

            assert!(!gpui_component::Theme::global(cx).focus_ring);
        });
    }

    #[gpui::test]
    fn notifications_are_centered_and_avoid_the_top_right_action_rail(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            super::load_bundled(cx);

            super::apply_appearance(&crate::settings::AppSettings::default(), cx);

            assert_eq!(
                gpui::Anchor::BottomCenter,
                gpui_component::Theme::global(cx).notification.placement
            );
        });
    }

    #[gpui::test]
    fn window_transparency_changes_every_surface_without_fading_content(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            super::load_bundled(cx);
            super::apply_appearance(&crate::settings::AppSettings::default(), cx);
            let baseline = super::WindowSurfaceColors::capture(gpui_component::Theme::global(cx));
            let baseline_tokens =
                super::WindowSurfaceTokens::capture(gpui_component::Theme::global(cx));
            let settings = crate::settings::AppSettings {
                window_opacity: 0.6,
                ..Default::default()
            };

            super::apply_window_opacity(&settings, cx);

            let theme = gpui_component::Theme::global(cx);
            for ((name, base_alpha), (_, current_alpha)) in baseline
                .samples()
                .into_iter()
                .zip(super::WindowSurfaceColors::capture(theme).samples())
            {
                assert!(
                    (current_alpha - base_alpha.min(0.6)).abs() <= f32::EPSILON,
                    "{name} did not receive the window surface alpha"
                );
            }
            for ((name, base_alpha), (_, current_alpha)) in baseline_tokens
                .samples()
                .into_iter()
                .zip(super::WindowSurfaceTokens::capture(theme).samples())
            {
                assert!(
                    (current_alpha - base_alpha.min(0.6)).abs() <= f32::EPSILON,
                    "{name} token did not receive the window surface alpha"
                );
            }
            for (name, alpha) in [
                ("background", theme.background.a),
                ("sidebar", theme.sidebar.a),
                ("tab_bar", theme.tab_bar.a),
                ("title_bar", theme.title_bar.a),
                ("status_bar", theme.status_bar.a),
                ("muted", theme.muted.a),
                ("popover", theme.popover.a),
                ("list", theme.colors.list.a),
                ("table", theme.table.a),
                ("group_box", theme.group_box.a),
                ("button_primary", theme.button_primary.a),
            ] {
                assert!(
                    (alpha - 0.6).abs() <= f32::EPSILON,
                    "{name} surface should follow window opacity, got {alpha}"
                );
            }
            for (name, token) in [
                ("background", theme.tokens.background),
                ("popover", theme.tokens.popover),
                ("sidebar", theme.tokens.sidebar),
                ("scrollbar_thumb", theme.tokens.scrollbar_thumb),
            ] {
                let solid = token
                    .background
                    .as_solid()
                    .unwrap_or_else(|| panic!("{name} token should stay solid"));
                assert!(
                    (solid.a - 0.6).abs() <= f32::EPSILON,
                    "{name} token background should follow window opacity, got {}",
                    solid.a
                );
            }
            assert_eq!(1.0, theme.foreground.a);
            assert_eq!(1.0, theme.muted_foreground.a);
            assert_eq!(1.0, theme.border.a);
            assert_eq!(1.0, theme.primary_foreground.a);
        });
    }

    #[gpui::test]
    fn window_transparency_can_be_restored_without_losing_theme_alpha(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            super::load_bundled(cx);
            let mut settings = crate::settings::AppSettings {
                window_opacity: 0.6,
                custom_accent_enabled: true,
                custom_accent_color: "#ff0000".to_string(),
                ..Default::default()
            };

            super::apply_appearance(&settings, cx);
            assert!(
                (gpui_component::Theme::global(cx).selection.a - CUSTOM_SELECTION_ALPHA).abs()
                    <= f32::EPSILON
            );
            assert!((gpui_component::Theme::global(cx).accent.a - 0.12).abs() <= f32::EPSILON);
            assert_eq!(0.0, gpui_component::Theme::global(cx).scrollbar.a);

            settings.window_opacity = 0.8;
            super::apply_window_opacity(&settings, cx);
            assert!((gpui_component::Theme::global(cx).background.a - 0.8).abs() <= f32::EPSILON);

            settings.window_opacity = 1.0;
            super::apply_window_opacity(&settings, cx);

            let theme = gpui_component::Theme::global(cx);
            assert_eq!(1.0, theme.background.a);
            assert_eq!(1.0, theme.sidebar.a);
            assert_eq!(1.0, theme.tab_bar.a);
            assert_eq!(1.0, theme.muted.a);
            assert!((theme.selection.a - CUSTOM_SELECTION_ALPHA).abs() <= f32::EPSILON);
            assert!((theme.accent.a - 0.12).abs() <= f32::EPSILON);
            assert_eq!(0.0, theme.scrollbar.a);
            assert_eq!(1.0, theme.tokens.background.color.a);
            assert_eq!(
                1.0,
                theme
                    .tokens
                    .background
                    .background
                    .as_solid()
                    .expect("background token should stay solid")
                    .a
            );
        });
    }

    /// 外壳三处（应用菜单/Tab 栏/标题栏）必须同色 —— 这是产品对 Navop 主题的
    /// 硬性要求，浅色与深色都要成立；同时保持
    /// 「内容 > 画布 > 资源面板 > 外壳」的层次，否则面板会和画布糊成一片
    /// （深色下 active tab 也会消失）。
    #[gpui::test]
    fn navop_surfaces_share_one_shell_and_keep_three_step_depth(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            super::load_bundled(cx);

            for mode in ["light", "dark"] {
                let settings = crate::settings::AppSettings {
                    theme_mode: mode.to_string(),
                    ..Default::default()
                };
                super::apply_appearance(&settings, cx);

                let theme = gpui_component::Theme::global(cx);
                assert_eq!(
                    theme.tab_bar, theme.title_bar,
                    "{mode}: 标题栏必须与外壳同色"
                );
                assert_eq!(
                    theme.tab_bar, theme.status_bar,
                    "{mode}: 状态栏必须与外壳同色"
                );
                // 连接/数据库等资源面板比外壳亮一档：两者同色时左侧图标栏和面板
                // 会糊成一块灰，用户分不出边界。
                assert_ne!(
                    theme.sidebar, theme.tab_bar,
                    "{mode}: 资源面板必须与外壳区分开"
                );

                let luminance = |color: gpui::Hsla| {
                    let rgba: gpui::Rgba = color.into();
                    let linearize = |channel: f32| {
                        if channel <= 0.03928 {
                            channel / 12.92
                        } else {
                            ((channel + 0.055) / 1.055).powf(2.4)
                        }
                    };
                    0.2126 * linearize(rgba.r)
                        + 0.7152 * linearize(rgba.g)
                        + 0.0722 * linearize(rgba.b)
                };
                assert!(
                    luminance(theme.background) > luminance(theme.muted),
                    "{mode}: 内容表面必须亮于内容画布"
                );
                // 浅色是「外壳 < 面板 < 画布 < 内容」，深色反过来是
                // 「外壳 < 画布 < 面板 < 内容」：只要求面板与画布都夹在外壳和内容之间，
                // 且两者互不相同，层次就不会糊。
                let shell = luminance(theme.tab_bar);
                let panel = luminance(theme.sidebar);
                let canvas = luminance(theme.muted);
                let content = luminance(theme.background);
                assert!(
                    panel > shell && canvas > shell,
                    "{mode}: 资源面板与内容画布都必须亮于外壳"
                );
                assert!(
                    content > panel && content > canvas,
                    "{mode}: 内容表面必须最亮"
                );
                assert_ne!(panel, canvas, "{mode}: 资源面板与内容画布必须区分开");
            }
        });
    }

    #[gpui::test]
    fn unknown_saved_theme_names_fall_back_to_defaults(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            super::load_bundled(cx);
            let settings = crate::settings::AppSettings {
                light_theme: "Missing Light".to_string(),
                dark_theme: "Missing Dark".to_string(),
                ..Default::default()
            };

            super::apply_appearance(&settings, cx);

            assert_eq!(
                gpui_component::Theme::global(cx).light_theme.name,
                "Navop Light"
            );
            assert_eq!(
                gpui_component::Theme::global(cx).dark_theme.name,
                "Navop Dark"
            );
            assert!(
                gpui_component::ThemeRegistry::global(cx)
                    .themes()
                    .contains_key("Tokyo Night")
            );
        });
    }
}
