use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::app_init::is_valid_system_hotkey;
use crate::auth::get_auth_service;
use crate::license::{get_license_service, offline_license_public_key};
use crate::settings::acp_agents_settings::AcpAgentsView;
use crate::settings::agent_settings::agent_setting_group;
use crate::settings::appearance::render as render_appearance_settings;
use crate::settings::connection_display_settings::connection_display_setting_group;
use crate::settings::deeplink_settings::{sftp_deeplink_setting_group, ssh_deeplink_setting_group};
use crate::settings::llm_providers_view::LlmProvidersView;
use crate::settings::mcp_settings::mcp_setting_group;
use crate::settings::notes_settings::notes_setting_group;
use crate::settings::notes_shortcuts::{
    render_group as render_notes_shortcuts_group, search_texts as notes_shortcut_search_texts,
};
use crate::settings::remote_file_editor_settings::remote_file_editor_setting_group;
use crate::settings::sync_scope_settings::sync_scope_group;
use crate::settings::tool_exposure_settings::{
    agent_tool_exposure_setting_group, mcp_tool_exposure_setting_group,
};
use crate::settings::update_channel::{beta_exit_notice_item, update_channel_item};
use crate::settings::update_mirror::update_mirror_item;
use crate::update;
use font_kit::{file_type::FileType, font::Font};
use gpui::http_client::{AsyncBody, Method, Request};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, AsyncApp, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Global, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    PathPromptOptions, Pixels, Render, SharedString, Styled, WeakEntity, Window, div, px,
};
use gpui_component::{
    ActiveTheme, AxisExt, Disableable, Icon, IndexPath, Selectable as _, Sizable, Size, WindowExt,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    dialog::DialogButtonProps,
    group_box::GroupBoxVariant,
    h_flex,
    input::{Input, InputState},
    kbd::Kbd,
    scroll::ScrollableElement,
    select::{Select, SelectItem, SelectState},
    setting::{
        NumberFieldOptions, SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage,
        Settings, SettingsState,
    },
    switch::Switch,
    tag, v_flex,
};
use one_assets::IconName;
use one_core::cloud_sync::personal::{SyncStoreHealth, open_webdav_password, seal_webdav_password};
use one_core::crypto;
use one_core::gpui_tokio::Tokio;
use one_core::keybindings::{
    MAX_SHORTCUT_SEQUENCE_STEPS, ShortcutBinding, action_id, normalize_shortcut_spec,
    parse_shortcut_sequence, push_shortcut_spec, remove_shortcut_spec, shortcut_conflicts,
    shortcut_spec_from_keystroke,
};
use one_core::llm::manager::GlobalProviderState;
use one_core::popup_window::{PopupWindowOptions, open_reusable_popup_window};
pub const DEFAULT_SYSTEM_HOTKEY_MACOS: &str = "cmd-alt-m";
pub const DEFAULT_SYSTEM_HOTKEY_OTHER: &str = "ctrl-alt-m";
use gpui_component::input::InputEvent;
pub use one_core::settings::{
    AppSettings, CloseButtonBehavior, CustomFont, GlobalCurrentUser, GlobalProxySettings,
    LOCALE_EN, LOCALE_SYSTEM, LOCALE_ZH_CN, LOCALE_ZH_HK, LogLevel, MasterKeyStorage,
    PersonalSyncBackendKind, PersonalSyncSettings, ProxyType, StartupDefaultPage, SyncProvider,
    TabDoubleClickAction, effective_locale_for_setting, is_installed_font_family,
};
use one_core::tab_container::{TabContent, TabContentEvent};
use one_core::utils::auto_save_config::AutoSaveConfig;
use one_core::window_close::close_window_for_reuse;
use one_ui::available_monospace_fonts;
use reqwest_client::ReqwestClient;
use rust_i18n::t;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

fn builtin_app_font_options() -> Vec<(SharedString, SharedString)> {
    [
        "Arial",
        "Helvetica",
        "Times New Roman",
        "Courier New",
        "Noto Sans CJK SC",
        "Source Han Sans SC",
        "Microsoft YaHei",
        "PingFang SC",
        "SimSun",
    ]
    .into_iter()
    .map(|font| (font.into(), font.into()))
    .collect()
}

fn app_font_options(
    installed_font_names: &[String],
    custom_fonts: &[CustomFont],
) -> Vec<(SharedString, SharedString)> {
    let mut options = merge_font_options_with_custom_fonts(
        builtin_app_font_options(),
        custom_fonts,
        Some(installed_font_names),
    );
    merge_installed_font_options(&mut options, installed_font_names);
    options
}

/// 等宽字体下拉选项：内置精选 + 用户导入的等宽家族 + 系统已装字体。
///
/// 合并规则在 `one_core::settings::monospace_font_options`，设置中心的
/// 「SQL 编辑器字体」「表格预览字体」「终端字体」用的是同一份实现。
fn monospace_font_options(
    installed_font_names: &[String],
    custom_fonts: &[CustomFont],
) -> Vec<(SharedString, SharedString)> {
    let custom_families = custom_fonts
        .iter()
        .flat_map(|font| font.monospace_families.iter().cloned())
        .collect::<Vec<_>>();

    one_core::settings::monospace_font_options(
        &available_monospace_fonts(),
        installed_font_names,
        &custom_families,
    )
    .into_iter()
    .map(|(family, installed)| {
        let label = if installed {
            SharedString::from(family.clone())
        } else {
            missing_font_label(&family)
        };
        (SharedString::from(family), label)
    })
    .collect()
}

fn merge_font_options_with_custom_fonts(
    mut options: Vec<(SharedString, SharedString)>,
    custom_fonts: &[CustomFont],
    installed_font_names: Option<&[String]>,
) -> Vec<(SharedString, SharedString)> {
    if let Some(installed_font_names) = installed_font_names {
        mark_missing_font_options(&mut options, installed_font_names);
    }

    for family in custom_fonts.iter().flat_map(|font| font.families.iter()) {
        let family = family.trim();
        if family.is_empty() || options.iter().any(|(value, _)| value.as_ref() == family) {
            continue;
        }
        let label =
            if installed_font_names.is_some_and(|names| !is_installed_font_family(family, names)) {
                missing_font_label(family)
            } else {
                family.into()
            };
        options.push((family.into(), label));
    }
    options
}

fn mark_missing_font_options(
    options: &mut [(SharedString, SharedString)],
    installed_font_names: &[String],
) {
    for (value, label) in options {
        if !is_installed_font_family(value.as_ref(), installed_font_names) {
            *label = missing_font_label(value.as_ref());
        }
    }
}

/// 把系统里已安装的字体并入下拉选项（issue #199）。
///
/// 背景：此前字体下拉只有「内置精选列表 + 用户手动导入的家族」，所以像 Sarasa
/// 这样已经装进系统的字体必须先走一次「导入字体」才能选到。
/// `TextSystem::all_font_names()` 覆盖的是当前平台的系统字体集合
/// （Windows 走 DirectWrite 系统字体集 + 已注册的自定义字体集），
/// 系统里装好的字体本来就能被 GPUI 解析，直接合并进下拉即可。
///
/// 内置精选列表始终排在前面，常用项不用在几百条里翻。
fn merge_installed_font_options(
    options: &mut Vec<(SharedString, SharedString)>,
    installed_font_names: &[String],
) {
    for family in installed_font_names {
        let family = family.trim();
        if family.is_empty()
            || options
                .iter()
                .any(|(value, _)| value.as_ref().eq_ignore_ascii_case(family))
        {
            continue;
        }
        options.push((family.into(), family.into()));
    }
}

fn missing_font_label(font_family: &str) -> SharedString {
    format!("{} (未安装)", font_family).into()
}

const FONT_FILE_EXTENSIONS: &[&str] = &["ttf", "otf", "ttc", "otc"];

fn is_supported_font_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            FONT_FILE_EXTENSIONS
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

fn read_font_file(path: &Path) -> Result<Vec<u8>, String> {
    if !is_supported_font_file(path) {
        return Err(t!("Settings.General.Font.unsupported_font_file").to_string());
    }
    std::fs::read(path).map_err(|err| err.to_string())
}

fn load_custom_font_path(path: &Path, cx: &mut App) -> Result<(), String> {
    let bytes = read_font_file(path)?;
    load_custom_font_bytes(bytes, cx)
}

fn load_custom_font_bytes(bytes: Vec<u8>, cx: &mut App) -> Result<(), String> {
    cx.text_system()
        .add_fonts(vec![Cow::Owned(bytes)])
        .map_err(|err| err.to_string())
}

fn load_custom_fonts(fonts: &[CustomFont], cx: &mut App) -> usize {
    fonts
        .iter()
        .filter(|font| load_custom_font_path(Path::new(&font.path), cx).is_ok())
        .count()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ParsedFontFamilies {
    families: Vec<String>,
    monospace_families: Vec<String>,
}

fn parse_font_families(bytes: &[u8]) -> ParsedFontFamilies {
    let font_data = Arc::new(bytes.to_vec());
    let mut parsed = ParsedFontFamilies::default();

    let indexes = match Font::analyze_bytes(Arc::clone(&font_data)) {
        Ok(FileType::Single) => 0..1,
        Ok(FileType::Collection(count)) => 0..count,
        Err(_) => return parsed,
    };

    for index in indexes {
        if let Ok(font) = Font::from_bytes(Arc::clone(&font_data), index) {
            let family = font.family_name();
            push_unique_font_family(&mut parsed.families, family.trim());
            if font.is_monospace() {
                push_unique_font_family(&mut parsed.monospace_families, family.trim());
            }
        }
    }

    parsed
}

fn push_unique_font_family(families: &mut Vec<String>, family: &str) {
    if !family.is_empty() && !families.iter().any(|existing| existing == family) {
        families.push(family.to_string());
    }
}

fn import_custom_fonts(paths: Vec<PathBuf>, cx: &mut App) -> String {
    let mut settings = AppSettings::current(cx);
    let mut loaded = 0usize;
    let mut monospace_count = 0usize;

    for path in paths {
        let Ok(bytes) = read_font_file(&path) else {
            continue;
        };
        let families = parse_font_families(&bytes);
        if load_custom_font_bytes(bytes, cx).is_err() {
            continue;
        }

        let path = path.to_string_lossy().to_string();
        monospace_count += families.monospace_families.len();
        upsert_custom_font(&mut settings.custom_fonts, path, families);
        loaded += 1;
    }

    if loaded > 0 {
        settings.save();
        cx.set_global(settings);
        t!(
            "Settings.General.Font.custom_fonts_import_success_with_monospace",
            count = loaded,
            monospace_count = monospace_count
        )
        .to_string()
    } else {
        t!("Settings.General.Font.custom_fonts_import_empty").to_string()
    }
}

fn upsert_custom_font(
    custom_fonts: &mut Vec<CustomFont>,
    path: String,
    families: ParsedFontFamilies,
) {
    if let Some(existing) = custom_fonts.iter_mut().find(|font| font.path == path) {
        if !families.families.is_empty() {
            existing.families = families.families;
            existing.monospace_families = families.monospace_families;
        }
    } else {
        custom_fonts.push(CustomFont {
            path,
            families: families.families,
            monospace_families: families.monospace_families,
        });
    }
}

pub fn init_settings(cx: &mut App) {
    // 先按磁盘上的 log_file_path 装好日志，再加载设置：`AppSettings::load()` 里的
    // 「Failed to parse settings」如果发生在 subscriber 安装之前，会被直接丢掉，
    // 生产上就只剩「设置被还原成默认值」这个结果，永远查不到原因。
    init_tracing(
        &AppSettings::peek_log_file_path(),
        AppSettings::peek_log_level(),
    );
    let mut settings = AppSettings::load();
    // 没有系统凭据库的平台只提供本机文件：把从别处带来的「系统凭据库」配置归一到
    // 实际可用的选项，避免设置页下拉框出现一个永远选不中的值。
    if !one_core::key_storage::system_storage_supported()
        && settings.master_key_storage == MasterKeyStorage::SystemCredentialStore
    {
        settings.master_key_storage = MasterKeyStorage::LocalFile;
    }
    one_core::key_storage::set_preferred_backend(settings.master_key_storage);
    // 初始化自动保存配置全局状态
    cx.set_global(AutoSaveConfig::new(
        settings.enable_sql_auto_save,
        settings.sql_auto_save_interval,
    ));
    settings.apply(cx);
    load_custom_fonts(&settings.custom_fonts, cx);
    let http_client = build_app_http_client(&settings.global_proxy).expect("HTTP 客户端初始化失败");
    cx.set_http_client(http_client);
    cx.set_global(settings);
}

/// 运行期可替换的日志过滤器句柄。
///
/// 设置页切换日志级别时改的是这个句柄，而不是环境变量：`EnvFilter` 包在
/// `reload` 层里，替换后新级别立刻生效，不需要重启应用。
static LOG_FILTER: OnceLock<
    tracing_subscriber::reload::Handle<
        tracing_subscriber::EnvFilter,
        tracing_subscriber::registry::Registry,
    >,
> = OnceLock::new();

fn init_tracing(log_file_path: &str, log_level: LogLevel) {
    // `RUST_LOG` 优先：开发者临时要看某个模块的日志时，不必先进设置页。
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(log_level.as_directive()));
    let (env_filter, filter_handle) = tracing_subscriber::reload::Layer::new(env_filter);
    // subscriber 只能装一次，句柄重复写入时忽略即可。
    let _ = LOG_FILTER.set(filter_handle);

    match crate::navop_app::configured_log_file_path(log_file_path) {
        Ok(log_file_path) => match crate::navop_app::RotatingLogWriter::open(&log_file_path) {
            Ok(file_appender) => {
                let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
                Box::leak(Box::new(guard));
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(tracing_subscriber::fmt::layer())
                    // 写文件的那一层必须关掉颜色：终端里的样式码落到文件里就是每行
                    // 前后裹一层转义序列，肉眼读不了、grep 也过滤不干净。
                    .with(
                        tracing_subscriber::fmt::layer()
                            .with_ansi(false)
                            .with_writer(non_blocking),
                    )
                    .init();
            }
            Err(err) => {
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(tracing_subscriber::fmt::layer())
                    .init();
                tracing::error!(path = %log_file_path.display(), error = %err, "日志文件初始化失败");
            }
        },
        Err(err) => {
            tracing_subscriber::registry()
                .with(env_filter)
                .with(tracing_subscriber::fmt::layer())
                .init();
            tracing::error!(error = %err, "默认日志目录初始化失败");
        }
    }
}

/// 设置页切换日志级别后立即生效，无需重启。
///
/// 只在 subscriber 已经安装后才有意义；环境变量 `RUST_LOG` 存在时启动阶段以它
/// 为准，但用户在这里改过之后以设置页为准，直到下次启动。
pub(crate) fn apply_log_level(level: LogLevel) {
    let Some(filter_handle) = LOG_FILTER.get() else {
        return;
    };
    if let Err(err) = filter_handle
        .modify(|filter| *filter = tracing_subscriber::EnvFilter::new(level.as_directive()))
    {
        tracing::warn!(error = %err, "切换日志级别失败");
    }
}

pub(crate) fn build_app_http_client(
    proxy: &GlobalProxySettings,
) -> Result<Arc<ReqwestClient>, String> {
    if proxy.enabled {
        let proxy_url = proxy.to_proxy_url()?;
        ReqwestClient::proxy_and_user_agent(proxy_url, "onetcli")
            .map(Arc::new)
            .map_err(|err| format!("HTTP 客户端初始化失败: {}", err))
    } else {
        ReqwestClient::user_agent("onetcli")
            .map(Arc::new)
            .map_err(|err| format!("HTTP 客户端初始化失败: {}", err))
    }
}

fn master_key_setting_enabled(settings: &AppSettings, is_portable: bool) -> bool {
    if is_portable {
        settings.portable_remember_master_key
    } else {
        settings.require_master_key_on_startup
    }
}

fn update_master_key_setting(is_portable: bool, enabled: bool, cx: &mut App) {
    let should_remember = if is_portable { enabled } else { !enabled };
    if should_remember {
        // 系统凭据库不可用时保存必然失败：不把开关留在「已开启」，让界面如实反映
        // 「主密钥没有被记住」。旧版固定密钥文件已停用写入，这里不做静默回退。
        if let Err(error) = crypto::remember_master_key_for_future_startups() {
            tracing::warn!("保存自动解锁主密钥失败，设置保持关闭: {error}");
            return;
        }
    } else if let Err(error) = crypto::forget_persisted_master_key() {
        // 删除失败不阻止用户表达意图：下次启动会再试一次
        tracing::warn!("更新自动解锁主密钥失败，设置会在后续主密钥操作时重试: {error}");
    }

    AppSettings::update_and_save(cx, |settings| {
        if is_portable {
            settings.portable_remember_master_key = enabled;
        } else {
            settings.require_master_key_on_startup = enabled;
        }
    });
}

fn default_master_key_storage() -> MasterKeyStorage {
    if one_core::key_storage::system_storage_supported() {
        MasterKeyStorage::SystemCredentialStore
    } else {
        MasterKeyStorage::LocalFile
    }
}

fn master_key_storage_value(storage: MasterKeyStorage) -> &'static str {
    match storage {
        MasterKeyStorage::SystemCredentialStore => "system_credential_store",
        MasterKeyStorage::LocalFile => "local_file",
    }
}

fn master_key_storage_from_value(value: &str) -> MasterKeyStorage {
    if value == "local_file" {
        MasterKeyStorage::LocalFile
    } else {
        MasterKeyStorage::SystemCredentialStore
    }
}

/// 当前平台的系统凭据库名称：macOS 钥匙串 / Windows 凭据管理器 / 通用名称。
fn system_key_storage_label() -> String {
    #[cfg(target_os = "macos")]
    {
        t!("Settings.General.Startup.master_key_storage_keychain").to_string()
    }
    #[cfg(target_os = "windows")]
    {
        t!("Settings.General.Startup.master_key_storage_credential_manager").to_string()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        t!("Settings.General.Startup.master_key_storage_system").to_string()
    }
}

/// 保存位置下拉选项：支持系统凭据库的平台多一项，其它平台只有本机文件。
fn master_key_storage_select_options() -> Vec<(SharedString, SharedString)> {
    let mut options = Vec::new();
    if one_core::key_storage::system_storage_supported() {
        options.push((
            SharedString::from(master_key_storage_value(
                MasterKeyStorage::SystemCredentialStore,
            )),
            SharedString::from(system_key_storage_label()),
        ));
    }
    options.push((
        SharedString::from(master_key_storage_value(MasterKeyStorage::LocalFile)),
        t!("Settings.General.Startup.master_key_storage_local").into(),
    ));
    options
}

/// 切换主密钥保存位置，并把已记住的副本搬到新位置
fn update_master_key_storage(backend: MasterKeyStorage, cx: &mut App) {
    let settings = AppSettings::current(cx);
    if settings.master_key_storage == backend {
        return;
    }

    let previous_storage = one_core::key_storage::storage_for(settings.master_key_storage);
    one_core::key_storage::set_preferred_backend(backend);
    AppSettings::update_and_save(cx, |settings| {
        settings.master_key_storage = backend;
    });

    let is_portable = one_core::app_paths::is_portable();
    let should_remember = if is_portable {
        settings.portable_remember_master_key
    } else {
        !settings.require_master_key_on_startup
    };
    if !should_remember {
        return;
    }

    // 会话未解锁时没有可搬运的明文密钥，等下次解锁/记住时再迁移，先不删旧副本。
    if crypto::get_raw_master_key().is_none() {
        return;
    }
    // 先写到新位置，成功后再删除旧副本：迁移失败时旧副本还在，不至于两头落空。
    if let Err(error) = crypto::remember_master_key_for_future_startups() {
        tracing::warn!("主密钥迁移到新的保存位置失败，保留旧副本: {error}");
        return;
    }
    if let Err(error) = previous_storage.delete() {
        tracing::warn!("清理旧保存位置的主密钥副本失败: {error}");
    }
}

/// 打开设置页时默认选中哪一页。
#[derive(Clone, Copy, PartialEq, Eq)]
enum InitialPage {
    /// 通用页（第一页）。
    First,
    /// 同步页：同步冲突等场景直接跳过去。
    Sync,
    /// LLM 提供商页：AI 聊天没有可用供应商时直接跳过去创建。
    LlmProviders,
}

/// 外部分类使用稳定 ID，不能用会随产品领域配置变化的数组下标作为身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsCategoryId {
    General,
    Database,
    Terminal,
    Ssh,
    Sftp,
    Ai,
    Agent,
    Mcp,
    Sync,
    Account,
    Shortcuts,
    About,
}

impl SettingsCategoryId {
    const fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Database => "database",
            Self::Terminal => "terminal",
            Self::Ssh => "ssh",
            Self::Sftp => "sftp",
            Self::Ai => "ai",
            Self::Agent => "agent",
            Self::Mcp => "mcp",
            Self::Sync => "sync",
            Self::Account => "account",
            Self::Shortcuts => "shortcuts",
            Self::About => "about",
        }
    }

    fn title(self) -> SharedString {
        match self {
            Self::General => t!("Settings.General.title"),
            Self::Database => t!("Settings.Database.title"),
            Self::Terminal => t!("Settings.terminal.title"),
            Self::Ssh => t!("Settings.Ssh.title"),
            Self::Sftp => t!("Settings.Sftp.title"),
            Self::Ai => t!("Settings.Ai.title"),
            Self::Agent => t!("Settings.Agent.title"),
            Self::Mcp => t!("Settings.Mcp.title"),
            Self::Sync => t!("Settings.Sync.title"),
            Self::Account => t!("Settings.Account.title"),
            Self::Shortcuts => t!("Settings.Shortcuts.title"),
            Self::About => t!("Settings.About.title"),
        }
        .into()
    }
}

#[derive(Clone)]
struct SettingsCategory {
    id: SettingsCategoryId,
    title: SharedString,
    page_ix: usize,
}

/// 分类实体与 SettingsPanel 同寿命，布局切换只移动视图，不重建分类或选中状态。
struct SettingsCategories {
    items: Vec<SettingsCategory>,
    selected: SettingsCategoryId,
}

pub struct SettingsPanel {
    focus_handle: FocusHandle,
    llm_providers_view: Entity<LlmProvidersView>,
    acp_agents_view: Entity<AcpAgentsView>,
    update_check_state: Entity<update::UpdateCheckState>,
    _update_check_subscription: gpui::Subscription,
    /// 设置视图的状态：选中的页、搜索词和每页的滚动位置。
    ///
    /// 窗口只为当前帧渲染过的元素保留 `use_keyed_state`；设置页在主标签切走时
    /// 会被卸载，切回来时状态早已重建，页面就跳回顶部。所以这里自己持有它，
    /// 首次渲染时按 `initial_page` 创建。
    settings_state: Option<Entity<SettingsState>>,
    _app_settings_subscription: Option<gpui::Subscription>,
    _extension_catalog_subscription: gpui::Subscription,
    categories: Entity<SettingsCategories>,
    pages: Vec<SettingPage>,
    pages_dirty: bool,
    external_categories: bool,
    size: Size,
    group_variant: GroupBoxVariant,
    initial_page: InitialPage,
    font_options_cache: Option<FontOptionsCache>,
}

/// 字体下拉选项缓存。
///
/// `TextSystem::all_font_names()` 在 Windows 上要枚举整个 DirectWrite 字体集
/// （系统字体有数百个家族），而 `setting_pages` 每次渲染都要构建选项列表，
/// 所以把枚举结果连带选项一起缓存，只有用户导入 / 移除自定义字体时才重算
/// ——与 `crates/db_view/src/sql_editor.rs` 的 `SqlEditorFontCache` 同思路。
#[derive(Clone)]
struct FontOptionsCache {
    custom_fonts: Vec<CustomFont>,
    app_options: Vec<(SharedString, SharedString)>,
    monospace_options: Vec<(SharedString, SharedString)>,
}

impl SettingsPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_initial_page(InitialPage::First, window, cx)
    }

    pub fn new_sync(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_initial_page(InitialPage::Sync, window, cx)
    }

    pub fn new_llm_providers(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with_initial_page(InitialPage::LlmProviders, window, cx)
    }

    fn new_with_initial_page(
        initial_page: InitialPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let llm_providers_view = cx.new(|cx| LlmProvidersView::new(window, cx));
        let acp_agents_view = cx.new(|cx| AcpAgentsView::new(cx));
        // 检查更新状态由 app 持有（启动时的自动检查可能早于设置页打开），这里只观察它，
        // 让「检查中」和「上次检查结果」能驱动设置页重绘。
        let update_check_state = update::update_check_state(cx);
        let _update_check_subscription = cx.observe(&update_check_state, |_, _, cx| cx.notify());
        let selected = match initial_page {
            InitialPage::First => SettingsCategoryId::General,
            InitialPage::Sync => SettingsCategoryId::Sync,
            InitialPage::LlmProviders => SettingsCategoryId::Ai,
        };
        let categories = cx.new(|_| SettingsCategories {
            items: Vec::new(),
            selected,
        });
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            llm_providers_view,
            acp_agents_view,
            update_check_state,
            _update_check_subscription,
            settings_state: None,
            _app_settings_subscription: None,
            _extension_catalog_subscription: cx.observe_global::<
                extension_runtime::GlobalExtensionRuntimeCatalog,
            >(|this, cx| {
                this.pages_dirty = true;
                cx.notify();
            }),
            categories,
            pages: Vec::new(),
            pages_dirty: true,
            external_categories: false,
            size: Size::default(),
            group_variant: GroupBoxVariant::Outline,
            initial_page,
            font_options_cache: None,
        };
        if cx.has_global::<AppSettings>() {
            panel.observe_app_settings(cx);
            panel.rebuild_pages(cx);
        }
        panel
    }

    fn observe_app_settings(&mut self, cx: &mut Context<Self>) {
        if self._app_settings_subscription.is_none() && cx.has_global::<AppSettings>() {
            self._app_settings_subscription = Some(cx.observe_global::<AppSettings>(|this, cx| {
                this.pages_dirty = true;
                cx.notify();
            }));
        }
    }

    fn ensure_pages(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<AppSettings>() {
            init_settings(cx);
        }
        self.observe_app_settings(cx);
        if self.pages_dirty {
            self.rebuild_pages(cx);
        }
    }

    fn rebuild_pages(&mut self, cx: &mut Context<Self>) {
        let (pages, categories, _, _) = self.setting_pages(cx);
        self.categories
            .update(cx, |state, _| state.items = categories);
        self.pages = pages;
        self.pages_dirty = false;
    }

    fn page_ix_for(&self, id: SettingsCategoryId, cx: &App) -> usize {
        self.categories
            .read(cx)
            .items
            .iter()
            .find(|category| category.id == id)
            .map_or(0, |category| category.page_ix)
    }

    fn select_page(&mut self, id: SettingsCategoryId, cx: &mut Context<Self>) {
        self.categories.update(cx, |categories, _| {
            if categories.items.iter().any(|category| category.id == id) {
                categories.selected = id;
            }
        });
        cx.notify();
    }

    /// 由外部宿主绘制分类时，隐藏组件内部侧栏；SettingsPanel 本身保持不变。
    pub fn set_external_categories(&mut self, external: bool) {
        self.external_categories = external;
    }

    /// 绘制与原设置页一一对应的可点击分类，所有分类使用稳定语义 ID。
    pub fn render_external_categories(
        &mut self,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_pages(cx);
        let panel = cx.entity().downgrade();
        let (selected, items) = {
            let categories = self.categories.read(cx);
            (categories.selected, categories.items.clone())
        };
        v_flex()
            .id("settings-external-categories")
            .w(width)
            .h_full()
            .flex_shrink_0()
            .gap_1()
            .p_2()
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .bg(cx.theme().sidebar)
            .children(items.into_iter().map(|category| {
                let panel = panel.clone();
                let title = category.title.clone();
                Button::new(SharedString::from(format!(
                    "settings-category-{}",
                    category.id.as_str()
                )))
                .ghost()
                .w_full()
                .h_7()
                .px_2()
                .justify_start()
                .label(title)
                .selected(selected == category.id)
                .toggled(selected == category.id)
                .on_click(move |_, _, cx| {
                    if let Some(panel) = panel.upgrade() {
                        panel.update(cx, |panel, cx| panel.select_page(category.id, cx));
                    }
                })
            }))
            .into_any_element()
    }

    /// 取字体下拉选项，返回 `(应用字体, 等宽字体)`。
    ///
    /// 缓存键只用 `custom_fonts`：枚举系统字体是这条路径上最贵的动作，绝不能放在
    /// 每帧都会走的地方。导入 / 移除自定义字体本身会改变 `custom_fonts`，
    /// 而 `all_font_names()` 的结果同样随之变化，所以这一个键就够覆盖两种失效来源。
    ///
    fn cached_font_options(
        &mut self,
        cx: &App,
    ) -> (
        Vec<(SharedString, SharedString)>,
        Vec<(SharedString, SharedString)>,
    ) {
        let custom_fonts = AppSettings::global(cx).custom_fonts.clone();
        if let Some(cache) = &self.font_options_cache
            && cache.custom_fonts == custom_fonts
        {
            return (cache.app_options.clone(), cache.monospace_options.clone());
        }

        let installed_font_names = cx.text_system().all_font_names();
        let app_options = app_font_options(&installed_font_names, &custom_fonts);
        let monospace_options = monospace_font_options(&installed_font_names, &custom_fonts);
        self.font_options_cache = Some(FontOptionsCache {
            custom_fonts,
            app_options: app_options.clone(),
            monospace_options: monospace_options.clone(),
        });
        (app_options, monospace_options)
    }

    /// 组装设置页，返回 `(页面列表, 分类列表, 「同步」页下标, 「AI」页下标)`。
    ///
    /// 顺序：通用 → 数据库、终端（领域注册表）→ SSH、SFTP、AI、Agent、
    /// MCP、同步、账户、快捷键、关于。SQL 格式化并入数据库页、ACP 并入 Agent 页、
    /// LLM 提供商并入 AI 页。
    ///
    /// 领域页数量随参与编译的领域变化，SSH/SFTP 还要看产品是否带 shell 领域，
    /// 因此同步页与 AI 页的绝对下标都在拼接完之后现算。
    fn setting_pages(
        &mut self,
        cx: &mut App,
    ) -> (Vec<SettingPage>, Vec<SettingsCategory>, usize, usize) {
        let llm_view = self.llm_providers_view.clone();
        let acp_view = self.acp_agents_view.clone();
        let default_settings = AppSettings::default();
        let default_system_hotkey = AppSettings::default().current_system_hotkey().to_string();
        let (app_font_options, font_options) = self.cached_font_options(cx);
        // 「通用」页会把一部分默认值字符串移进控件，所以 SFTP/SSH 页用到的默认值
        // 必须在这里提前取出来，拼页面时只搬组装好的分组。
        let file_transfer_group = file_transfer_setting_group(&default_settings);
        let remote_file_editor_group =
            remote_file_editor_setting_group(&default_settings.remote_file_editor, cx);
        let is_portable = one_core::app_paths::is_portable();
        let master_key_setting_title = if is_portable {
            t!("Settings.General.Startup.remember_portable_master_key").to_string()
        } else {
            t!("Settings.General.Startup.require_master_key").to_string()
        };
        let mut master_key_setting_description = if is_portable {
            t!("Settings.General.Startup.remember_portable_master_key_desc").to_string()
        } else {
            t!("Settings.General.Startup.require_master_key_desc").to_string()
        };
        if !one_core::key_storage::system_storage_supported() {
            master_key_setting_description = format!(
                "{master_key_setting_description} {}",
                t!("Settings.General.Startup.system_key_storage_unavailable")
            );
        }
        let default_master_key_setting = master_key_setting_enabled(&default_settings, is_portable);
        let mut startup_page_options = vec![
            (
                SharedString::from(StartupDefaultPage::Home.as_str()),
                t!("Settings.General.Startup.default_page_home").into(),
            ),
            (
                SharedString::from(StartupDefaultPage::AiWorkbench.as_str()),
                t!("Settings.General.Startup.default_page_ai_workbench").into(),
            ),
        ];
        if crate::product::supports_shell_domain() {
            startup_page_options.push((
                SharedString::from(StartupDefaultPage::Monitor.as_str()),
                t!("Settings.General.Startup.default_page_monitor").into(),
            ));
        }
        let master_key_storage_description = {
            let mut description =
                t!("Settings.General.Startup.master_key_storage_desc").to_string();
            if !one_core::key_storage::system_storage_supported() {
                description = format!(
                    "{description} {}",
                    t!("Settings.General.Startup.system_key_storage_unavailable")
                );
            }
            if AppSettings::global(cx).master_key_storage == MasterKeyStorage::LocalFile {
                description = format!(
                    "{description} {}",
                    t!("Settings.General.Startup.master_key_storage_local_risk")
                );
            }
            description
        };

        let mut pages = vec![
            SettingPage::new(t!("Settings.General.title"))
                .resettable(true)
                .default_open(true)
                .groups({
                    let mut groups = vec![
                        SettingGroup::new()
                            .title(t!("Settings.General.Language.group_title"))
                            .items(vec![
                                SettingItem::new(
                                    t!("Settings.General.Language.ui_language"),
                                    SettingField::dropdown(
                                        vec![
                                            (
                                                LOCALE_SYSTEM.into(),
                                                t!("Settings.General.Language.system").into(),
                                            ),
                                            (
                                                LOCALE_ZH_CN.into(),
                                                t!("Settings.General.Language.zh_cn").into(),
                                            ),
                                            (
                                                LOCALE_ZH_HK.into(),
                                                t!("Settings.General.Language.zh_hk").into(),
                                            ),
                                            (
                                                LOCALE_EN.into(),
                                                t!("Settings.General.Language.en").into(),
                                            ),
                                        ],
                                        |cx: &App| {
                                            SharedString::from(
                                                AppSettings::global(cx).locale.clone(),
                                            )
                                        },
                                        |val: SharedString, cx: &mut App| {
                                            let locale = val.to_string();
                                            let effective_locale =
                                                effective_locale_for_setting(&locale);
                                            gpui_component::set_locale(effective_locale);
                                            notes::set_markdown_editor_locale(effective_locale, cx);
                                            // 扩展页自己带词条表，语言由宿主通过
                                            // `AppView::set_locale` 交给页面（v2 不再有
                                            // `navop.i18n.locale()`）；而页面描述重建不会
                                            // 因为 set_locale 自己发生 —— 必须显式叫醒
                                            // 它们，否则页面停在旧语言上。
                                            universal_plugins::refresh_shell_apps(cx);
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.locale = locale;
                                            });
                                        },
                                    )
                                    .default_value(SharedString::from(default_settings.locale)),
                                )
                                .description(
                                    t!("Settings.General.Language.ui_language_desc").to_string(),
                                ),
                            ]),
                        SettingGroup::new()
                            .title(t!("Settings.General.Startup.group_title"))
                            .items(vec![
                                SettingItem::new(
                                    t!("Settings.General.Startup.default_page"),
                                    SettingField::dropdown(
                                        startup_page_options,
                                        |cx: &App| {
                                            SharedString::from(
                                                AppSettings::global(cx)
                                                    .startup_default_page
                                                    .as_str(),
                                            )
                                        },
                                        |value: SharedString, cx: &mut App| {
                                            let page = StartupDefaultPage::from_str(value.as_ref());
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.startup_default_page = page;
                                            });
                                        },
                                    )
                                    .default_value(
                                        SharedString::from(
                                            default_settings.startup_default_page.as_str(),
                                        ),
                                    ),
                                )
                                .description(
                                    t!("Settings.General.Startup.default_page_desc").to_string(),
                                ),
                                SettingItem::new(
                                    master_key_setting_title,
                                    SettingField::switch(
                                        move |cx: &App| {
                                            master_key_setting_enabled(
                                                AppSettings::global(cx),
                                                is_portable,
                                            )
                                        },
                                        move |val: bool, cx: &mut App| {
                                            update_master_key_setting(is_portable, val, cx);
                                        },
                                    )
                                    .default_value(default_master_key_setting),
                                )
                                .description(master_key_setting_description),
                                SettingItem::new(
                                    t!("Settings.General.Startup.master_key_storage"),
                                    SettingField::dropdown(
                                        master_key_storage_select_options(),
                                        |cx: &App| {
                                            SharedString::from(master_key_storage_value(
                                                AppSettings::global(cx).master_key_storage,
                                            ))
                                        },
                                        |value: SharedString, cx: &mut App| {
                                            update_master_key_storage(
                                                master_key_storage_from_value(&value),
                                                cx,
                                            );
                                        },
                                    )
                                    .default_value(
                                        SharedString::from(master_key_storage_value(
                                            default_master_key_storage(),
                                        )),
                                    ),
                                )
                                .description(master_key_storage_description),
                            ]),
                        close_behavior_setting_group(default_settings.close_button_behavior),
                        tab_behavior_setting_group(default_settings.tab_double_click_action),
                        notes_setting_group(font_options.clone()),
                        SettingGroup::new()
                            .title(t!("Settings.General.Appearance.group_title"))
                            .item(SettingItem::render(render_appearance_settings)),
                        SettingGroup::new()
                            .title(t!("Settings.General.Font.group_title"))
                            .item(
                                SettingItem::new(
                                    t!("Settings.General.Font.font_family"),
                                    // 选项里已包含系统已装字体，数量可达数百条，必须用可滚动菜单。
                                    SettingField::scrollable_dropdown(
                                        app_font_options,
                                        |cx: &App| {
                                            SharedString::from(
                                                AppSettings::global(cx).font_family.clone(),
                                            )
                                        },
                                        |val: SharedString, cx: &mut App| {
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.font_family = val.to_string();
                                            });
                                            AppSettings::current(cx).apply_font_family(cx);
                                            cx.refresh_windows();
                                        },
                                    )
                                    .default_value(
                                        SharedString::from(default_settings.font_family),
                                    ),
                                )
                                .description(
                                    t!("Settings.General.Font.font_family_desc").to_string(),
                                ),
                            )
                            .item(
                                SettingItem::new(
                                    t!("Settings.General.Font.custom_fonts"),
                                    SettingField::render(|options, _window, _cx| {
                                        Button::new("settings-import-custom-fonts")
                                            .icon(IconName::File)
                                            .label(t!("Settings.General.Font.import_custom_fonts"))
                                            .with_size(options.size())
                                            .on_click(|_, window, cx| {
                                                let future = cx.prompt_for_paths(PathPromptOptions {
                                                files: true,
                                                directories: false,
                                                multiple: true,
                                                prompt: Some(
                                                    t!("Settings.General.Font.select_font_files")
                                                        .to_string()
                                                        .into(),
                                                ),
                                            });

                                                window
                                                    .spawn(cx, async move |cx| {
                                                        if let Ok(Ok(Some(paths))) = future.await {
                                                            let _ = cx.update(|window, cx| {
                                                                let message =
                                                                    import_custom_fonts(paths, cx);
                                                                window
                                                                    .push_notification(message, cx);
                                                                window.refresh();
                                                            });
                                                        }
                                                    })
                                                    .detach();
                                            })
                                    }),
                                )
                                .description(
                                    t!("Settings.General.Font.custom_fonts_desc").to_string(),
                                ),
                            )
                            .item(
                                SettingItem::new(
                                    t!("Settings.General.Font.font_size"),
                                    SettingField::number_input(
                                        NumberFieldOptions {
                                            min: 8.0,
                                            max: 72.0,
                                            ..Default::default()
                                        },
                                        |cx: &App| AppSettings::global(cx).font_size,
                                        |val: f64, cx: &mut App| {
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.font_size = val;
                                            });
                                            AppSettings::current(cx).apply_font_size(cx);
                                            cx.refresh_windows();
                                        },
                                    )
                                    .default_value(default_settings.font_size),
                                )
                                .description(
                                    t!("Settings.General.Font.font_size_desc").to_string(),
                                ),
                            )
                            .item(
                                SettingItem::new(
                                    t!("Settings.General.Font.ui_scale"),
                                    SettingField::dropdown(
                                        vec![
                                            ("100".into(), "100%".into()),
                                            ("110".into(), "110%".into()),
                                            ("125".into(), "125%".into()),
                                            ("150".into(), "150%".into()),
                                            ("175".into(), "175%".into()),
                                            ("200".into(), "200%".into()),
                                        ],
                                        |cx: &App| {
                                            SharedString::from(
                                                AppSettings::global(cx)
                                                    .ui_scale_percent
                                                    .to_string(),
                                            )
                                        },
                                        |val: SharedString, cx: &mut App| {
                                            let percent = val.trim().parse::<u32>().unwrap_or(100);
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.ui_scale_percent = percent;
                                            });
                                            // rem 基准长度取自主题字号，因此改缩放后需重新应用字体设置。
                                            AppSettings::current(cx).apply_font_size(cx);
                                            cx.refresh_windows();
                                        },
                                    )
                                    .default_value(
                                        SharedString::from(
                                            default_settings.ui_scale_percent.to_string(),
                                        ),
                                    ),
                                )
                                .description(t!("Settings.General.Font.ui_scale_desc").to_string()),
                            ),
                        SettingGroup::new()
                            .title(t!("Settings.General.Log.group_title"))
                            .item(
                                SettingItem::new(
                                    t!("Settings.General.Log.file_path"),
                                    SettingField::input(
                                        |cx: &App| {
                                            SharedString::from(
                                                AppSettings::global(cx).log_file_path.clone(),
                                            )
                                        },
                                        |val: SharedString, cx: &mut App| {
                                            let log_file_path = val.trim().to_string();
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.log_file_path = log_file_path;
                                            });
                                        },
                                    )
                                    .default_value(SharedString::from("")),
                                )
                                .description(t!("Settings.General.Log.file_path_desc").to_string()),
                            )
                            .item(
                                SettingItem::new(
                                    t!("Settings.General.Log.level"),
                                    SettingField::dropdown(
                                        vec![
                                            (
                                                LogLevel::Error.as_directive().into(),
                                                t!("Settings.General.Log.level_error")
                                                    .to_string()
                                                    .into(),
                                            ),
                                            (
                                                LogLevel::Warn.as_directive().into(),
                                                t!("Settings.General.Log.level_warn")
                                                    .to_string()
                                                    .into(),
                                            ),
                                            (
                                                LogLevel::Info.as_directive().into(),
                                                t!("Settings.General.Log.level_info")
                                                    .to_string()
                                                    .into(),
                                            ),
                                            (
                                                LogLevel::Debug.as_directive().into(),
                                                t!("Settings.General.Log.level_debug")
                                                    .to_string()
                                                    .into(),
                                            ),
                                            (
                                                LogLevel::Trace.as_directive().into(),
                                                t!("Settings.General.Log.level_trace")
                                                    .to_string()
                                                    .into(),
                                            ),
                                        ],
                                        |cx: &App| {
                                            SharedString::from(
                                                AppSettings::global(cx).log_level.as_directive(),
                                            )
                                        },
                                        |val: SharedString, cx: &mut App| {
                                            let level = LogLevel::from_directive(&val);
                                            AppSettings::update_and_save(cx, |settings| {
                                                settings.log_level = level;
                                            });
                                            // 过滤器包在 reload 层里，改完立即生效，不需要重启。
                                            apply_log_level(level);
                                        },
                                    )
                                    .default_value(
                                        SharedString::from(
                                            default_settings.log_level.as_directive(),
                                        ),
                                    ),
                                )
                                .description(t!("Settings.General.Log.level_desc").to_string()),
                            ),
                    ];
                    groups.push(connection_display_setting_group());
                    groups.push(
                        SettingGroup::new()
                            .title(t!("Settings.General.Proxy.group_title"))
                            .item(
                                SettingItem::render(move |_options, _window, cx| {
                                    render_global_proxy_settings_item(cx)
                                })
                                .keywords([
                                    t!("Settings.General.Proxy.group_title").to_string(),
                                    t!("Settings.General.Proxy.title").to_string(),
                                    t!("Settings.General.Proxy.description").to_string(),
                                    t!("Settings.General.Proxy.open").to_string(),
                                ]),
                            ),
                    );
                    groups
                }),
        ];
        // 领域设置页由领域注册表提供：数据库页来自 data_domain，终端页来自
        // shell_domain；哪个领域参与编译，就只会出现哪一页。它们紧跟「通用」，
        // 因为数据库和终端是使用频率最高的两块设置。
        let domain_pages = app_kit::registry().settings_pages(cx);
        let pages_before_rest = pages.len() + domain_pages.len();
        pages.extend(domain_pages);

        // 固定尾巴：SSH、SFTP、AI、Agent、MCP、同步、快捷键、关于。
        // 领域页与会话/平台相关的页数量会变，所以「同步」「AI」的绝对下标在这里现算，
        // 供 InitialPage 深链定位使用。
        let mut rest: Vec<SettingPage> = Vec::new();
        if crate::product::supports_shell_domain() {
            rest.push(
                SettingPage::new(t!("Settings.Ssh.title"))
                    .resettable(true)
                    .groups(vec![ssh_deeplink_setting_group()]),
            );
            rest.push(
                SettingPage::new(t!("Settings.Sftp.title"))
                    .resettable(true)
                    .groups(vec![
                        file_transfer_group.clone(),
                        remote_file_editor_group.clone(),
                        sftp_deeplink_setting_group(),
                    ]),
            );
        }

        // AI 页：原来的「LLM 提供商」独立页并入这一页，不再单独占一个入口。
        let llm_providers_page_ix = pages_before_rest + rest.len();
        rest.push(
            SettingPage::new(t!("Settings.Ai.title"))
                .description(t!("LlmProviders.description"))
                .resettable(true)
                .group(
                    SettingGroup::new().item(
                        SettingItem::render(move |_options, _window, _cx| {
                            llm_view.clone().into_any_element()
                        })
                        .keywords([t!("LlmProviders.title").to_string()]),
                    ),
                ),
        );

        // Agent 页：运行限制、工具暴露，外加原来独立的「ACP 智能体」。
        rest.push(
            SettingPage::new(t!("Settings.Agent.title"))
                .resettable(true)
                .groups(vec![
                    agent_setting_group(&default_settings.ai_chat),
                    agent_tool_exposure_setting_group(&default_settings.tool_exposure, cx),
                ])
                .group(
                    SettingGroup::new()
                        .title(t!("Settings.AcpAgents.title"))
                        .description(t!("Settings.AcpAgents.description"))
                        .item(
                            SettingItem::render(move |_options, _window, _cx| {
                                acp_view.clone().into_any_element()
                            })
                            .keywords([
                                t!("Settings.AcpAgents.title").to_string(),
                                t!("Settings.AcpAgents.group_title").to_string(),
                                t!("Settings.AcpAgents.description").to_string(),
                            ]),
                        ),
                ),
        );

        rest.push(
            SettingPage::new(t!("Settings.Mcp.title"))
                .resettable(true)
                .groups(vec![
                    mcp_tool_exposure_setting_group(&default_settings.tool_exposure, cx),
                    mcp_setting_group(&default_settings.mcp),
                ]),
        );

        // 同步页：只管云同步本身。
        let sync_page_ix = pages_before_rest + rest.len();
        rest.push(
            SettingPage::new(t!("Settings.Sync.title"))
                .resettable(true)
                .groups(vec![
                    sync_setting_group(
                        default_settings.sync_enabled,
                        default_settings.sync_provider,
                        &default_settings.personal_sync,
                        AppSettings::global(cx).personal_sync.backend,
                    ),
                    sync_scope_group(
                        &default_settings.sync_scope,
                        AppSettings::global(cx).sync_provider,
                    ),
                ]),
        );

        // 账户页：登录状态、许可与主密钥管理，独立成一页。
        rest.push(
            SettingPage::new(t!("Settings.Account.title")).groups([
                SettingGroup::new()
                    .title(t!("Settings.Account.title"))
                    .item(
                        SettingItem::render(move |_options, window, cx| {
                            render_account_section(window, cx)
                        })
                        .keywords([
                            t!("Settings.Account.title").to_string(),
                            t!("Settings.Account.username").to_string(),
                            t!("Settings.Account.email").to_string(),
                            t!("Settings.Account.not_logged_in").to_string(),
                            t!("Auth.logout").to_string(),
                            t!("License.import_offline").to_string(),
                        ]),
                    ),
                SettingGroup::new()
                    .title(t!("Settings.Account.master_key_section"))
                    .item(
                        SettingItem::render(move |_options, _window, cx| master_key_section(cx))
                            .keywords([
                                t!("Settings.Account.master_key_section").to_string(),
                                t!("Encryption.change_repo_password").to_string(),
                                t!("Encryption.reset_master_key").to_string(),
                            ]),
                    ),
            ]),
        );

        rest.push(
            SettingPage::new(t!("Settings.Shortcuts.title")).group(
                SettingGroup::new().item(
                    SettingItem::render(move |_options, window, cx| {
                        render_shortcuts_section(default_system_hotkey.clone(), window, cx)
                    })
                    .keywords(shortcut_search_texts()),
                ),
            ),
        );

        rest.push(
            SettingPage::new(t!("Settings.About.title"))
                .group(
                    SettingGroup::new().title(t!("Settings.About.title")).item(
                        SettingItem::render(move |_options, _window, cx| render_about_section(cx))
                            .keywords([
                                t!("Settings.About.title").to_string(),
                                t!("Settings.About.version").to_string(),
                                t!("Settings.About.opensource_label").to_string(),
                                t!("Settings.About.disclaimer_title").to_string(),
                                t!("Settings.About.data_safety_title").to_string(),
                            ]),
                    ),
                )
                .group(about_update_setting_group(
                    default_settings.auto_update,
                    self.update_check_state.clone(),
                )),
        );

        pages.extend(rest);

        // 分类与上面的页面拼接顺序保持一致。领域页由固定的 data/shell provider
        // 提供，顺序分别为 10/20；这里不能暴露动态 Vec 下标作为控件身份。
        let mut category_ids = vec![SettingsCategoryId::General];
        let domains = app_kit::registry().domains();
        if domains.contains(&domain_api::DomainId::DATABASE) {
            category_ids.push(SettingsCategoryId::Database);
        }
        if domains.contains(&domain_api::DomainId::SHELL) {
            category_ids.push(SettingsCategoryId::Terminal);
        }
        if crate::product::supports_shell_domain() {
            category_ids.extend([SettingsCategoryId::Ssh, SettingsCategoryId::Sftp]);
        }
        category_ids.extend([
            SettingsCategoryId::Ai,
            SettingsCategoryId::Agent,
            SettingsCategoryId::Mcp,
            SettingsCategoryId::Sync,
            SettingsCategoryId::Account,
            SettingsCategoryId::Shortcuts,
            SettingsCategoryId::About,
        ]);
        debug_assert_eq!(pages.len(), category_ids.len());
        let categories = category_ids
            .into_iter()
            .enumerate()
            .map(|(page_ix, id)| SettingsCategory {
                id,
                title: id.title(),
                page_ix,
            })
            .collect();
        (pages, categories, sync_page_ix, llm_providers_page_ix)
    }
}

/// 关闭主窗口时的行为。托盘不可用时该设置不生效，仍走退出确认。
fn close_behavior_setting_group(default: CloseButtonBehavior) -> SettingGroup {
    SettingGroup::new()
        .title(t!("Settings.General.CloseBehavior.group_title"))
        .item(
            SettingItem::new(
                t!("Settings.General.CloseBehavior.behavior"),
                SettingField::dropdown(
                    vec![
                        (
                            SharedString::from(CloseButtonBehavior::Ask.as_str()),
                            t!("Settings.General.CloseBehavior.ask").into(),
                        ),
                        (
                            SharedString::from(CloseButtonBehavior::MinimizeToTray.as_str()),
                            t!("Settings.General.CloseBehavior.minimize_to_tray").into(),
                        ),
                        (
                            SharedString::from(CloseButtonBehavior::Quit.as_str()),
                            t!("Settings.General.CloseBehavior.quit").into(),
                        ),
                    ],
                    |cx: &App| {
                        SharedString::from(AppSettings::global(cx).close_button_behavior.as_str())
                    },
                    |val: SharedString, cx: &mut App| {
                        AppSettings::update_and_save(cx, |settings| {
                            settings.close_button_behavior =
                                CloseButtonBehavior::from_str(val.as_ref());
                        });
                    },
                )
                .default_value(SharedString::from(default.as_str())),
            )
            .description(t!("Settings.General.CloseBehavior.behavior_desc").to_string()),
        )
}

fn tab_behavior_setting_group(default: TabDoubleClickAction) -> SettingGroup {
    SettingGroup::new()
        .title(t!("Settings.General.TabBehavior.group_title"))
        .item(
            SettingItem::new(
                t!("Settings.General.TabBehavior.double_click_action"),
                SettingField::dropdown(
                    vec![
                        (
                            SharedString::from(TabDoubleClickAction::None.as_str()),
                            t!("Settings.General.TabBehavior.none").into(),
                        ),
                        (
                            SharedString::from(TabDoubleClickAction::DuplicateTab.as_str()),
                            t!("Settings.General.TabBehavior.duplicate_tab").into(),
                        ),
                        (
                            SharedString::from(TabDoubleClickAction::RenameTab.as_str()),
                            t!("Settings.General.TabBehavior.rename_tab").into(),
                        ),
                        (
                            SharedString::from(TabDoubleClickAction::CloseTab.as_str()),
                            t!("Settings.General.TabBehavior.close_tab").into(),
                        ),
                    ],
                    |cx: &App| {
                        SharedString::from(AppSettings::global(cx).tab_double_click_action.as_str())
                    },
                    |val: SharedString, cx: &mut App| {
                        AppSettings::update_and_save(cx, |settings| {
                            settings.tab_double_click_action =
                                TabDoubleClickAction::from_str(val.as_ref());
                        });
                    },
                )
                .default_value(SharedString::from(default.as_str())),
            )
            .description(t!("Settings.General.TabBehavior.double_click_action_desc").to_string()),
        )
}

/// 同步设置分组。
///
/// `setting_pages` 每次渲染都会重建这里，所以按**当前**后端（而不是默认值）决定
/// 显示哪些项：选了 WebDAV 就没必要再让人填本地同步路径；选了文件夹 / Git 时
/// 隐藏三项 WebDAV 配置。`setting_pages` 在 `cx: &App` 上运行，切换后端会触发
/// 重新求值，因此下拉一改，条目就跟着增减。
fn sync_setting_group(
    sync_enabled_default: bool,
    sync_provider_default: SyncProvider,
    defaults: &PersonalSyncSettings,
    current_backend: PersonalSyncBackendKind,
) -> SettingGroup {
    let webdav_selected = current_backend == PersonalSyncBackendKind::Webdav;

    let mut items = vec![
        sync_enabled_item(sync_enabled_default),
        sync_provider_item(sync_provider_default),
        personal_sync_backend_item(defaults.backend),
    ];

    if webdav_selected {
        // 与「同步路径」项同构：SettingItem::new + SettingField::render + .description。
        // 不把标签只放进 keywords，否则搜索能命中但界面没有标题。
        items.push(
            SettingItem::new(
                t!("Settings.Sync.webdav_url"),
                SettingField::render(move |options, window, cx| {
                    render_personal_sync_webdav_url_field(options, window, cx)
                }),
            )
            .description(t!("Settings.Sync.webdav_url_desc").to_string()),
        );
        items.push(
            SettingItem::new(
                t!("Settings.Sync.webdav_username"),
                SettingField::render(move |options, window, cx| {
                    render_personal_sync_webdav_username_field(options, window, cx)
                }),
            )
            .description(t!("Settings.Sync.webdav_username_desc").to_string()),
        );
        items.push(
            SettingItem::new(
                t!("Settings.Sync.webdav_password"),
                SettingField::render(move |options, window, cx| {
                    render_personal_sync_webdav_password_field(options, window, cx)
                }),
            )
            .description(t!("Settings.Sync.webdav_password_desc").to_string()),
        );
    } else {
        // WebDAV 不用本地目录，填了也会被忽略。
        items.push(personal_sync_path_item(defaults.path.clone()));
    }

    items.push(personal_sync_auto_sync_item(defaults.auto_sync));
    items.push(personal_sync_git_auto_push_item(defaults.git.auto_push));
    items.push(
        SettingItem::render(move |_options, window, cx| render_personal_sync_actions(window, cx))
            .keywords([
                t!("Settings.Sync.status").to_string(),
                t!("Settings.Sync.test_connection").to_string(),
                t!("Settings.Sync.sync_now").to_string(),
            ]),
    );

    SettingGroup::new()
        .title(t!("Settings.Sync.group_title"))
        .items(items)
}

fn sync_enabled_item(default: bool) -> SettingItem {
    SettingItem::new(
        t!("Settings.Sync.enabled"),
        SettingField::switch(
            |cx: &App| AppSettings::global(cx).sync_enabled,
            |val: bool, cx: &mut App| {
                AppSettings::update_and_save(cx, |settings| {
                    settings.sync_enabled = val;
                });
            },
        )
        .default_value(default),
    )
    .description(t!("Settings.Sync.enabled_desc").to_string())
}

fn sync_provider_item(default: SyncProvider) -> SettingItem {
    SettingItem::new(
        t!("Settings.Sync.provider"),
        SettingField::dropdown(
            sync_provider_options(),
            |cx: &App| SharedString::from(AppSettings::global(cx).sync_provider.as_str()),
            |val: SharedString, cx: &mut App| {
                AppSettings::update_and_save(cx, |settings| {
                    settings.sync_provider = SyncProvider::from_str(&val);
                    // 历史：切到 NavopCloud 曾强制取消 personal_only 项（钥匙串 /
                    // LLM 提供商）。两类数据已放开双通道同步，这里不再动勾选。
                });
            },
        )
        .default_value(SharedString::from(default.as_str())),
    )
    .description(t!("Settings.Sync.provider_desc").to_string())
}

fn sync_provider_options() -> Vec<(SharedString, SharedString)> {
    vec![
        (
            SharedString::from(SyncProvider::NavopCloud.as_str()),
            SharedString::from(t!("Settings.Sync.Provider.navop_cloud").to_string()),
        ),
        (
            SharedString::from(SyncProvider::Personal.as_str()),
            SharedString::from(t!("Settings.Sync.Provider.personal").to_string()),
        ),
    ]
}

fn personal_sync_backend_item(default: PersonalSyncBackendKind) -> SettingItem {
    SettingItem::new(
        t!("Settings.Sync.backend"),
        SettingField::dropdown(
            personal_sync_backend_options(),
            |cx: &App| SharedString::from(AppSettings::global(cx).personal_sync.backend.as_str()),
            |val: SharedString, cx: &mut App| {
                AppSettings::update_and_save(cx, |settings| {
                    settings.personal_sync.backend = PersonalSyncBackendKind::from_str(&val);
                });
            },
        )
        .default_value(SharedString::from(default.as_str())),
    )
    .description(t!("Settings.Sync.backend_desc").to_string())
}

fn personal_sync_path_item(default: String) -> SettingItem {
    SettingItem::new(
        t!("Settings.Sync.path"),
        SettingField::render(move |options, window, cx| {
            render_personal_sync_path_field(default.clone(), options, window, cx)
        }),
    )
    .description(t!("Settings.Sync.path_desc").to_string())
}

struct PersonalSyncPathInputState {
    input: Entity<InputState>,
    _subscription: gpui::Subscription,
}

fn render_personal_sync_path_field(
    default: String,
    options: &gpui_component::setting::RenderOptions,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let value = SharedString::from(AppSettings::global(cx).personal_sync.path.clone());
    let state = window
        .use_keyed_state(
            SharedString::from(format!(
                "personal-sync-path-{}-{}-{}",
                options.page_ix(),
                options.group_ix(),
                options.item_ix()
            )),
            cx,
            |window, cx| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(value)
                        .placeholder(default)
                });
                let _subscription = cx.subscribe(&input, |_, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let path = input.read(cx).value();
                        AppSettings::update_and_save(cx, |settings| {
                            settings.personal_sync.path = path.trim().to_string();
                        });
                    }
                });
                PersonalSyncPathInputState {
                    input,
                    _subscription,
                }
            },
        )
        .read(cx);
    let input = state.input.clone();
    h_flex()
        .gap_2()
        .child(Input::new(&input).with_size(options.size()).map(|this| {
            if options.layout().is_horizontal() {
                this.w_64()
            } else {
                this.w_full()
            }
        }))
        .child(
            Button::new("personal-sync-select-directory")
                .icon(IconName::Folder)
                .with_size(options.size())
                .tooltip(t!("Settings.Sync.select_directory").to_string())
                .on_click(move |_, window, cx| {
                    prompt_for_personal_sync_directory(input.clone(), window, cx);
                }),
        )
        .into_any_element()
}

fn prompt_for_personal_sync_directory(
    input: Entity<InputState>,
    window: &mut Window,
    cx: &mut App,
) {
    let future = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(t!("Settings.Sync.select_directory").to_string().into()),
    });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(paths))) = future.await {
                if let Some(path) = paths.into_iter().next() {
                    let path = path.to_string_lossy().to_string();
                    // 直接使用当前 window，避免在异步窗口上下文内重入窗口更新。
                    let _ = cx.update(|window, cx| {
                        AppSettings::update_and_save(cx, |settings| {
                            settings.personal_sync.path = path.clone();
                        });
                        input.update(cx, |state, cx| {
                            state.set_value(path, window, cx);
                        });
                        window.refresh();
                    });
                }
            }
            Ok::<(), anyhow::Error>(())
        })
        .detach();
}

fn personal_sync_auto_sync_item(default: bool) -> SettingItem {
    SettingItem::new(
        t!("Settings.Sync.auto_sync"),
        SettingField::switch(
            |cx: &App| AppSettings::global(cx).personal_sync.auto_sync,
            |val: bool, cx: &mut App| {
                AppSettings::update_and_save(cx, |settings| settings.personal_sync.auto_sync = val);
            },
        )
        .default_value(default),
    )
    .description(t!("Settings.Sync.auto_sync_desc").to_string())
}

fn personal_sync_git_auto_push_item(default: bool) -> SettingItem {
    SettingItem::new(
        t!("Settings.Sync.git_auto_push"),
        SettingField::switch(
            |cx: &App| AppSettings::global(cx).personal_sync.git.auto_push,
            |val: bool, cx: &mut App| {
                AppSettings::update_and_save(cx, |settings| {
                    settings.personal_sync.git.auto_push = val;
                });
            },
        )
        .default_value(default),
    )
    .description(t!("Settings.Sync.git_auto_push_desc").to_string())
}

pub(crate) fn personal_sync_backend_options() -> Vec<(SharedString, SharedString)> {
    vec![
        (
            SharedString::from("folder"),
            SharedString::from(t!("Settings.Sync.Backend.folder")),
        ),
        (
            SharedString::from("git"),
            SharedString::from(t!("Settings.Sync.Backend.git")),
        ),
        (
            SharedString::from("webdav"),
            SharedString::from(t!("Settings.Sync.Backend.webdav")),
        ),
    ]
}

// ============================================================================
// WebDAV 后端：服务器地址 / 用户名 / 密码
// ============================================================================

fn render_personal_sync_webdav_url_field(
    options: &gpui_component::setting::RenderOptions,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    render_personal_sync_webdav_text_field(
        "url",
        t!("Settings.Sync.webdav_url_placeholder").to_string(),
        options,
        window,
        cx,
    )
}

fn render_personal_sync_webdav_username_field(
    options: &gpui_component::setting::RenderOptions,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    render_personal_sync_webdav_text_field(
        "username",
        t!("Settings.Sync.webdav_username_placeholder").to_string(),
        options,
        window,
        cx,
    )
}

/// WebDAV 三个输入框统一宽度。
///
/// 用户名与密码必须同宽、同一起始位置，否则在设置右侧列里会明显错位；
/// 同时这个宽度要能容纳较长的 URL，省得用户还要横向滚动。
const WEBDAV_FIELD_WIDTH: f32 = 420.0;

/// 密码框的明文/掩码状态。
///
/// 放在 Global 里而不是组件内部：`use_keyed_state` 的 key 会带上这个标记，
/// 切换时 key 变化 → 整个输入框连同订阅一起重建。
/// 这样就不需要 `InputState::set_masked`（gpui-component 并未公开该方法）。
struct WebDavPasswordVisibility {
    revealed: bool,
}

impl Global for WebDavPasswordVisibility {}

fn webdav_password_revealed(cx: &App) -> bool {
    cx.try_global::<WebDavPasswordVisibility>()
        .is_some_and(|state| state.revealed)
}

fn set_webdav_password_revealed(cx: &mut App, revealed: bool) {
    if cx.try_global::<WebDavPasswordVisibility>().is_some() {
        cx.global_mut::<WebDavPasswordVisibility>().revealed = revealed;
    } else {
        cx.set_global(WebDavPasswordVisibility { revealed });
    }
}

struct WebDavInputState {
    input: Entity<InputState>,
    _subscription: gpui::Subscription,
}

/// 把输入框的值写回 `personal_sync.webdav.<field>`。
fn persist_webdav_field(field: &'static str, value: &str, cx: &mut App) {
    AppSettings::update_and_save(cx, |settings| match field {
        "url" => settings.personal_sync.webdav.url = value.trim().to_string(),
        "username" => settings.personal_sync.webdav.username = value.trim().to_string(),
        // 密码不在 settings.json 里留明文：落盘前先加密。
        "password" => settings.personal_sync.webdav.password = seal_webdav_password(value),
        // 显式兜底而非 `_ =>` 走密码分支：新增字段时不会被静默当成密码加密。
        _ => {}
    });
}

/// 构造（或复用）一个 webdav 输入框，并把值变更绑定回 settings。
fn bind_webdav_input(
    field: &'static str,
    key_suffix: &str,
    options: &gpui_component::setting::RenderOptions,
    window: &mut Window,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut Context<InputState>) -> InputState,
) -> Entity<InputState> {
    let state = window.use_keyed_state(
        SharedString::from(format!(
            "personal-sync-webdav-{field}-{key_suffix}-{}-{}-{}",
            options.page_ix(),
            options.group_ix(),
            options.item_ix()
        )),
        cx,
        move |window, cx| {
            let input = cx.new(|cx| build(window, cx));
            // `subscribe` 的回调要求 `'static`，而 `field` 是外层闭包的局部变量。
            // 必须 `move` 按值捕获（`&'static str` 本身是 Copy + 'static），
            // 否则闭包按引用借用它，触发 E0373。
            let _subscription = cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value();
                    persist_webdav_field(field, &value, cx);
                }
            });
            WebDavInputState {
                input,
                _subscription,
            }
        },
    );
    state.read(cx).input.clone()
}

/// 服务器地址 / 用户名：纯输入框。
fn render_personal_sync_webdav_text_field(
    field: &'static str,
    default: String,
    options: &gpui_component::setting::RenderOptions,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let value = match field {
        "username" => AppSettings::global(cx)
            .personal_sync
            .webdav
            .username
            .clone(),
        _ => AppSettings::global(cx).personal_sync.webdav.url.clone(),
    };
    let input = bind_webdav_input(field, "", options, window, cx, |window, cx| {
        InputState::new(window, cx)
            .default_value(value)
            .placeholder(default)
    });

    h_flex()
        .w_full()
        .child(
            Input::new(&input)
                .with_size(options.size())
                .w(gpui::px(WEBDAV_FIELD_WIDTH)),
        )
        .into_any_element()
}

/// 密码框：与上面两项同宽同位置，右侧一个小眼睛切换明文 / 掩码。
fn render_personal_sync_webdav_password_field(
    options: &gpui_component::setting::RenderOptions,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let revealed = webdav_password_revealed(cx);
    let plaintext = open_webdav_password(&AppSettings::global(cx).personal_sync.webdav.password);
    // key 带上 revealed：切换显隐时 key 变化，输入框连同订阅一起重建。
    let input = bind_webdav_input(
        "password",
        if revealed { "shown" } else { "masked" },
        options,
        window,
        cx,
        |window, cx| {
            InputState::new(window, cx)
                .default_value(plaintext)
                .masked(!revealed)
                .placeholder(t!("Settings.Sync.webdav_password_placeholder").to_string())
        },
    );

    let tooltip = if revealed {
        t!("Settings.Sync.webdav_hide_password").to_string()
    } else {
        t!("Settings.Sync.webdav_show_password").to_string()
    };

    h_flex()
        .w_full()
        .gap_2()
        .child(
            Input::new(&input)
                .with_size(options.size())
                .w(gpui::px(WEBDAV_FIELD_WIDTH)),
        )
        .child(
            Button::new("personal-sync-webdav-password-toggle")
                .icon(if revealed {
                    IconName::EyeOff
                } else {
                    IconName::Eye
                })
                .ghost()
                .xsmall()
                .tooltip(tooltip)
                .on_click(|_, window, cx| {
                    let next = !webdav_password_revealed(cx);
                    set_webdav_password_revealed(cx, next);
                    window.refresh();
                }),
        )
        .into_any_element()
}

pub(crate) fn personal_sync_status_label(health: &SyncStoreHealth) -> String {
    match health {
        SyncStoreHealth::Ready => t!("Settings.Sync.Status.ready").to_string(),
        SyncStoreHealth::NotConfigured => t!("Settings.Sync.Status.not_configured").to_string(),
        SyncStoreHealth::DirectoryUnavailable => {
            t!("Settings.Sync.Status.directory_unavailable").to_string()
        }
        SyncStoreHealth::SchemaUnsupported => {
            t!("Settings.Sync.Status.schema_unsupported").to_string()
        }
        SyncStoreHealth::GitAuthRequired => {
            t!("Settings.Sync.Status.git_auth_required").to_string()
        }
        SyncStoreHealth::GitMergeConflict => {
            t!("Settings.Sync.Status.git_merge_conflict").to_string()
        }
        SyncStoreHealth::PausedAfterRepeatedFailures => {
            t!("Settings.Sync.Status.paused_after_repeated_failures").to_string()
        }
        SyncStoreHealth::WebdavAuthFailed => {
            t!("Settings.Sync.Status.webdav_auth_failed").to_string()
        }
        SyncStoreHealth::WebdavUnreachable => {
            t!("Settings.Sync.Status.webdav_unreachable").to_string()
        }
    }
}

pub(crate) struct PersonalSyncStatusViewModel {
    label: String,
    detail: Option<String>,
    syncing: bool,
}

pub(crate) fn personal_sync_status_view_model(
    status: &crate::personal_sync_status::PersonalSyncRuntimeStatus,
) -> PersonalSyncStatusViewModel {
    match status {
        crate::personal_sync_status::PersonalSyncRuntimeStatus::Disabled => {
            PersonalSyncStatusViewModel {
                label: personal_sync_status_label(&SyncStoreHealth::NotConfigured),
                detail: None,
                syncing: false,
            }
        }
        crate::personal_sync_status::PersonalSyncRuntimeStatus::Ready { health, message } => {
            PersonalSyncStatusViewModel {
                label: personal_sync_status_label(health),
                detail: message.clone(),
                syncing: false,
            }
        }
        crate::personal_sync_status::PersonalSyncRuntimeStatus::Syncing => {
            PersonalSyncStatusViewModel {
                label: t!("Settings.Sync.Status.syncing").to_string(),
                detail: None,
                syncing: true,
            }
        }
        crate::personal_sync_status::PersonalSyncRuntimeStatus::Failed { health, message } => {
            PersonalSyncStatusViewModel {
                label: personal_sync_status_label(health),
                detail: Some(message.clone()),
                syncing: false,
            }
        }
    }
}

fn render_personal_sync_actions(_window: &mut Window, cx: &mut App) -> gpui::AnyElement {
    let status = crate::personal_sync_runtime::runtime_status(cx);
    let sync_enabled = AppSettings::global(cx).sync_enabled;
    let status_view = if sync_enabled {
        personal_sync_status_view_model(&status)
    } else {
        PersonalSyncStatusViewModel {
            label: t!("Settings.Sync.Status.disabled").to_string(),
            detail: None,
            syncing: false,
        }
    };
    let enabled = crate::personal_sync_runtime::actions_enabled(cx) && !status_view.syncing;
    let conflict_count = crate::personal_sync_conflicts::current_personal_conflict_count(cx);
    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_3()
        .child(
            v_flex()
                .gap_1()
                .flex_1()
                .child(
                    div()
                        .text_sm()
                        .child(t!("Settings.Sync.status").to_string()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(status_view.label),
                )
                .when_some(status_view.detail, |this, detail| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    )
                }),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("personal-sync-test")
                        .icon(IconName::Check)
                        .label(t!("Settings.Sync.test_connection").to_string())
                        .disabled(!enabled)
                        .on_click(|_, _, cx| {
                            crate::personal_sync_runtime::test_connection(cx);
                        }),
                )
                .child(
                    Button::new("personal-sync-now")
                        .icon(IconName::Refresh)
                        .label(t!("Settings.Sync.sync_now").to_string())
                        .disabled(!enabled)
                        .on_click(|_, _, cx| {
                            crate::personal_sync_runtime::sync_now(cx);
                        }),
                )
                .when(conflict_count > 0, |this| {
                    this.child(
                        Button::new("personal-sync-conflicts")
                            .icon(IconName::TriangleAlert)
                            .label(format!("{}", conflict_count))
                            .tooltip(
                                t!(
                                    "Home.personal_sync_conflict_tooltip",
                                    count = conflict_count
                                )
                                .to_string(),
                            )
                            .on_click(|_, window, cx| {
                                crate::personal_sync_conflicts::show_personal_conflict_dialog(
                                    window, cx,
                                );
                            }),
                    )
                }),
        )
        .into_any_element()
}

impl Focusable for SettingsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<TabContentEvent> for SettingsPanel {}

impl TabContent for SettingsPanel {
    fn content_key(&self) -> &'static str {
        "Settings"
    }

    fn title(&self, _cx: &App) -> SharedString {
        SharedString::from(t!("Common.settings"))
    }

    fn icon(&self, _cx: &App) -> Option<Icon> {
        Some(IconName::SettingColor.color())
    }

    fn closeable(&self, _cx: &App) -> bool {
        true
    }

    fn on_activate(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if !cx.has_global::<AppSettings>() {
            init_settings(cx);
        }
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_pages(cx);

        let initial_page = self.initial_page;
        let (settings_id, initial_page_ix) = match initial_page {
            InitialPage::Sync => (
                "main-app-settings-sync",
                self.page_ix_for(SettingsCategoryId::Sync, cx),
            ),
            InitialPage::LlmProviders => (
                "main-app-settings-llm-providers",
                self.page_ix_for(SettingsCategoryId::Ai, cx),
            ),
            InitialPage::First => ("main-app-settings", 0),
        };
        // 由设置页自己持有状态，切走主标签再回来时选中页和滚动位置都还在。
        let settings_state = match self.settings_state.clone() {
            Some(state) => state,
            None => {
                let state = cx.new(|cx| {
                    SettingsState::new(
                        window,
                        cx,
                        SelectIndex {
                            page_ix: initial_page_ix,
                            ..Default::default()
                        },
                    )
                });
                self.settings_state = Some(state.clone());
                state
            }
        };
        // 正常布局使用组件原分类栏，设置状态由稳定实体跨页签保持。
        // 外部分类作为兼容路径，只在首次初始化时采用对应分类。

        div().track_focus(&self.focus_handle).size_full().child(
            Settings::new(settings_id)
                .with_size(self.size)
                .with_group_variant(self.group_variant)
                .with_state(settings_state)
                .pages(self.pages.clone())
                .when(self.external_categories, |this| {
                    this.sidebar_size_range(px(0.)..px(0.))
                }),
        )
    }
}

/// 关于页的“更新”分组：自动检查更新开关与手动检查入口
fn about_update_setting_group(
    auto_update_default: bool,
    update_check_state: Entity<update::UpdateCheckState>,
) -> SettingGroup {
    let mut items = vec![
        SettingItem::new(
            t!("Settings.About.Update.auto_update"),
            SettingField::switch(
                |cx: &App| AppSettings::global(cx).auto_update,
                |val: bool, cx: &mut App| {
                    AppSettings::update_and_save(cx, |settings| {
                        settings.auto_update = val;
                    });
                },
            )
            .default_value(auto_update_default),
        )
        .description(t!("Settings.About.Update.auto_update_desc").to_string()),
        // 稳定/测试通道选择：切到测试通道会先弹确认框
        update_channel_item(),
        // 镜像源偏好：选中的源排第一，失败仍会回退到其余镜像
        update_mirror_item(),
    ];
    // 只有预发布构建才可能「在用 beta 却选了稳定通道」，稳定性构建不放这条提示。
    if crate::settings::update_channel::current_build_is_prerelease() {
        items.push(beta_exit_notice_item());
    }
    items.push(
        SettingItem::render(move |_options, _window, cx| {
            render_manual_update_check_item(&update_check_state, cx)
        })
        .keywords([
            t!("Settings.About.Update.group_title").to_string(),
            t!("Settings.About.Update.check_now").to_string(),
            t!("Settings.About.Update.check_now_desc").to_string(),
        ]),
    );
    SettingGroup::new()
        .title(t!("Settings.About.Update.group_title"))
        .items(items)
}

fn render_manual_update_check_item(
    update_check_state: &Entity<update::UpdateCheckState>,
    cx: &mut App,
) -> gpui::AnyElement {
    let state = update_check_state.read(cx);
    let checking = state.is_checking();
    // 检查完成后就地记下结果，避免用户只靠一闪而过的通知判断「到底查过了没有」。
    let status = state
        .last_check_label()
        .unwrap_or_else(|| t!("Settings.About.Update.check_now_desc").to_string());

    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_3()
        .child(
            v_flex()
                .gap_1()
                .flex_1()
                .child(
                    div()
                        .text_sm()
                        .child(t!("Settings.About.Update.check_now").to_string()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                ),
        )
        .child(
            Button::new("settings-check-update")
                .icon(IconName::Refresh)
                .label(t!("Settings.About.Update.check_now"))
                // loading 态的按钮不会响应点击，因此检查期间天然防重复触发。
                .loading(checking)
                .on_click(|_, _window, cx| {
                    update::check_for_updates_manually(cx);
                }),
        )
        .into_any_element()
}

fn render_global_proxy_settings_item(cx: &mut App) -> gpui::AnyElement {
    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_3()
        .child(
            v_flex()
                .gap_1()
                .flex_1()
                .child(
                    div()
                        .text_sm()
                        .child(t!("Settings.General.Proxy.title").to_string()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(t!("Settings.General.Proxy.description").to_string()),
                ),
        )
        .child(
            Button::new("settings-global-proxy")
                .icon(IconName::Globe)
                .label(t!("Settings.General.Proxy.open").to_string())
                .on_click(|_, _window, cx| {
                    show_global_proxy_settings_window(cx);
                }),
        )
        .into_any_element()
}

#[derive(Clone, PartialEq)]
struct ProxyTypeOption {
    value: ProxyType,
    label: SharedString,
}

impl SelectItem for ProxyTypeOption {
    type Value = ProxyType;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

struct GlobalProxySettingsView {
    focus_handle: FocusHandle,
    enabled: bool,
    proxy_type_select: Entity<SelectState<Vec<ProxyTypeOption>>>,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    username_input: Entity<InputState>,
    password_input: Entity<InputState>,
    testing: bool,
    status_message: Option<(bool, String)>,
}

impl GlobalProxySettingsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let current = AppSettings::global(cx).global_proxy.clone();
        let proxy_types = vec![
            ProxyTypeOption {
                value: ProxyType::Http,
                label: "HTTP".into(),
            },
            ProxyTypeOption {
                value: ProxyType::Https,
                label: "HTTPS".into(),
            },
            ProxyTypeOption {
                value: ProxyType::Socks5,
                label: "SOCKS5".into(),
            },
        ];
        let selected_index = match current.proxy_type {
            ProxyType::Http => 0,
            ProxyType::Https => 1,
            ProxyType::Socks5 => 2,
        };
        let proxy_type_select = cx.new(|cx| {
            SelectState::new(
                proxy_types,
                Some(IndexPath::new(selected_index)),
                window,
                cx,
            )
        });
        let host_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("127.0.0.1");
            if !current.host.is_empty() {
                state.set_value(current.host.clone(), window, cx);
            }
            state
        });
        let port_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("1080");
            state.set_value(current.port.to_string(), window, cx);
            state
        });
        let username_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder(t!("Settings.General.Proxy.username_placeholder"));
            if !current.username.is_empty() {
                state.set_value(current.username.clone(), window, cx);
            }
            state
        });
        let password_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder(t!("Settings.General.Proxy.password_placeholder"));
            if !current.password.is_empty() {
                state.set_value(current.password.clone(), window, cx);
            }
            state
        });

        Self {
            focus_handle: cx.focus_handle(),
            enabled: current.enabled,
            proxy_type_select,
            host_input,
            port_input,
            username_input,
            password_input,
            testing: false,
            status_message: None,
        }
    }

    fn build_proxy_settings(&self, cx: &App) -> GlobalProxySettings {
        GlobalProxySettings {
            enabled: self.enabled,
            proxy_type: self
                .proxy_type_select
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or_default(),
            host: self
                .host_input
                .read(cx)
                .text()
                .to_string()
                .trim()
                .to_string(),
            port: self
                .port_input
                .read(cx)
                .text()
                .to_string()
                .trim()
                .parse::<u16>()
                .unwrap_or(0),
            username: self
                .username_input
                .read(cx)
                .text()
                .to_string()
                .trim()
                .to_string(),
            password: self.password_input.read(cx).text().to_string(),
        }
    }

    fn render_form_row(
        &self,
        label: String,
        child: impl IntoElement,
        disabled: bool,
        cx: &App,
    ) -> gpui::AnyElement {
        h_flex()
            .gap_3()
            .items_center()
            .child(
                div()
                    .w(gpui::px(120.0))
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .child(child)
                    .when(disabled, |this| this.opacity(0.55)),
            )
            .into_any_element()
    }

    fn on_test(&mut self, cx: &mut Context<Self>) {
        if self.testing || !self.enabled {
            return;
        }

        let proxy_settings = self.build_proxy_settings(cx);
        let client = match build_app_http_client(&proxy_settings) {
            Ok(client) => client,
            Err(err) => {
                self.status_message = Some((false, err));
                cx.notify();
                return;
            }
        };

        self.testing = true;
        self.status_message = None;
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let test_task = Tokio::spawn(cx, async move {
                let http_client: Arc<dyn gpui::http_client::HttpClient> = client;
                test_proxy_connectivity(http_client).await
            });

            let result = test_task
                .await
                .unwrap_or_else(|err| Err(format!("代理测试任务执行失败: {}", err)));

            let _ = this.update(cx, |view, cx| {
                view.testing = false;
                view.status_message = Some(match result {
                    Ok(()) => (true, t!("Settings.General.Proxy.test_success").to_string()),
                    Err(err) => (false, err),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn on_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.testing {
            return;
        }

        let proxy_settings = self.build_proxy_settings(cx);
        let new_client = match build_app_http_client(&proxy_settings) {
            Ok(client) => client,
            Err(err) => {
                self.status_message = Some((false, err));
                cx.notify();
                return;
            }
        };

        apply_global_proxy_settings(proxy_settings, new_client, cx);

        window.push_notification(t!("Settings.General.Proxy.save_success").to_string(), cx);
        // macOS 上「关」只是隐藏原生窗口，业务会话当场卸载（view 连同表单一起释放），
        // 下次打开才会用 `GlobalProxySettingsView::new` 重建 —— 表单自然回到生效值，
        // 不需要在关闭前手工复位。
        let _ = close_window_for_reuse(window, cx);
    }

    fn on_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.testing {
            return;
        }
        let _ = close_window_for_reuse(window, cx);
    }
}

impl Focusable for GlobalProxySettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GlobalProxySettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let disabled = !self.enabled;

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(
                div().flex_1().min_h_0().overflow_y_scrollbar().p_4().child(
                    v_flex()
                        .gap_4()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(t!("Settings.General.Proxy.dialog_desc").to_string()),
                        )
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(t!("Settings.General.Proxy.enable").to_string()),
                                )
                                .child(
                                    Switch::new("global-proxy-enabled")
                                        .checked(self.enabled)
                                        .on_click(cx.listener(|view, checked, _, cx| {
                                            view.enabled = *checked;
                                            view.status_message = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(self.render_form_row(
                            t!("Settings.General.Proxy.type").to_string(),
                            Select::new(&self.proxy_type_select).disabled(disabled),
                            disabled,
                            cx,
                        ))
                        .child(self.render_form_row(
                            t!("Settings.General.Proxy.host").to_string(),
                            Input::new(&self.host_input).disabled(disabled),
                            disabled,
                            cx,
                        ))
                        .child(self.render_form_row(
                            t!("Settings.General.Proxy.port").to_string(),
                            Input::new(&self.port_input).disabled(disabled),
                            disabled,
                            cx,
                        ))
                        .child(self.render_form_row(
                            t!("Settings.General.Proxy.username").to_string(),
                            Input::new(&self.username_input).disabled(disabled),
                            disabled,
                            cx,
                        ))
                        .child(
                            self.render_form_row(
                                t!("Settings.General.Proxy.password").to_string(),
                                Input::new(&self.password_input)
                                    .mask_toggle()
                                    .disabled(disabled),
                                disabled,
                                cx,
                            ),
                        )
                        .when_some(self.status_message.clone(), |this, (success, message)| {
                            this.child(
                                div()
                                    .text_sm()
                                    .text_color(if success {
                                        cx.theme().muted_foreground
                                    } else {
                                        cx.theme().danger
                                    })
                                    .child(message),
                            )
                        }),
                ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .justify_end()
                    .gap_2()
                    .p_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("proxy-test")
                            .small()
                            .label(if self.testing {
                                t!("Settings.General.Proxy.testing").to_string()
                            } else {
                                t!("Settings.General.Proxy.test").to_string()
                            })
                            .disabled(self.testing || !self.enabled)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.on_test(cx);
                            })),
                    )
                    .child(
                        Button::new("proxy-cancel")
                            .small()
                            .label(t!("Common.cancel").to_string())
                            .disabled(self.testing)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.on_cancel(window, cx);
                            })),
                    )
                    .child(
                        Button::new("proxy-save")
                            .small()
                            .primary()
                            .label(t!("Common.save").to_string())
                            .disabled(self.testing)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.on_save(window, cx);
                            })),
                    ),
            )
    }
}

/// 全局代理设置弹窗的复用键：关闭时隐藏、再次打开时复用同一个窗口。
///
/// 不复用（关闭即销毁）会让 macOS 上 AppKit 的 Touch Bar 观察者去注销一个已经释放的
/// 窗口而抛异常闪退（`EXC_CRASH (SIGABRT)`）。机制说明见
/// [`one_core::window_close::hide_for_reuse`] 与 skill
/// `navop-macos-selector-availability-crash` §9.11。
const GLOBAL_PROXY_SETTINGS_WINDOW_KEY: &str = "settings.global-proxy";

fn show_global_proxy_settings_window(cx: &mut App) {
    open_reusable_popup_window(
        PopupWindowOptions::new(t!("Settings.General.Proxy.dialog_title").to_string())
            .size(560.0, 460.0),
        GLOBAL_PROXY_SETTINGS_WINDOW_KEY,
        move |window, cx| cx.new(|cx| GlobalProxySettingsView::new(window, cx)),
        None,
        cx,
    );
}

fn apply_global_proxy_settings(
    proxy_settings: GlobalProxySettings,
    http_client: Arc<ReqwestClient>,
    cx: &mut App,
) {
    AppSettings::update_and_save(cx, |settings| {
        settings.global_proxy = proxy_settings.clone();
    });
    apply_global_http_client(&proxy_settings, http_client, cx);
}

fn apply_global_http_client(
    proxy_settings: &GlobalProxySettings,
    http_client: Arc<ReqwestClient>,
    cx: &mut App,
) {
    let auth_service = get_auth_service(cx);
    let http_for_auth: Arc<dyn gpui::http_client::HttpClient> = http_client.clone();
    auth_service.replace_http_client(http_for_auth);

    if let Some(provider_state) = cx.try_global::<GlobalProviderState>() {
        if let Err(err) = provider_state.set_proxy_settings(proxy_settings) {
            tracing::error!(error = %err, "LLM 代理设置同步失败");
        }
        provider_state.manager().clear_cache();
    }

    cx.set_http_client(http_client);
}

async fn test_proxy_connectivity(
    http_client: Arc<dyn gpui::http_client::HttpClient>,
) -> Result<(), String> {
    let request = Request::builder()
        .method(Method::HEAD)
        .uri("https://www.gstatic.com/generate_204")
        .header("User-Agent", "onetcli-updater")
        .body(AsyncBody::empty())
        .map_err(|err| format!("构建代理测试请求失败: {}", err))?;

    let response = http_client
        .send(request)
        .await
        .map_err(|err| format!("代理连接测试失败: {}", err))?;

    if !response.status().is_success() {
        return Err(format!("代理测试返回异常状态码: {}", response.status()));
    }

    Ok(())
}

/// 渲染账户设置区域
fn render_account_section(_window: &mut Window, cx: &App) -> gpui::AnyElement {
    let user = GlobalCurrentUser::get_user(cx);

    if let Some(user) = user {
        // 已登录状态：显示用户信息和登出按钮
        let email: SharedString = user.email.clone().into();
        let display_name: SharedString = user
            .username
            .clone()
            .unwrap_or_else(|| {
                user.email
                    .split('@')
                    .next()
                    .unwrap_or(&user.email)
                    .to_string()
            })
            .into();

        v_flex()
            .gap_4()
            .p_4()
            // 用户信息区域
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("Settings.Account.username").to_string()),
                            )
                            .child(div().text_sm().child(display_name)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t!("Settings.Account.email").to_string()),
                            )
                            .child(div().text_sm().child(email)),
                    ),
            )
            // 登出按钮
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("import-license-button")
                            .icon(IconName::File)
                            .label(t!("License.import_offline").to_string())
                            .on_click(move |_, window, cx| {
                                let public_key = match offline_license_public_key() {
                                    Ok(key) => key,
                                    Err(msg) => {
                                        window.push_notification(msg, cx);
                                        return;
                                    }
                                };
                                let license_service = get_license_service(cx);
                                let future = cx.prompt_for_paths(PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some(t!("License.select_file").to_string().into()),
                                });

                                window
                                    .spawn(cx, async move |cx| {
                                        if let Ok(Ok(Some(paths))) = future.await {
                                            if let Some(path) = paths.into_iter().next() {
                                                let result = license_service
                                                    .import_offline_license_from_path(
                                                        &path,
                                                        &public_key,
                                                        None,
                                                    );
                                                let message = match result {
                                                    Ok(_) => {
                                                        t!("License.import_success").to_string()
                                                    }
                                                    Err(err) => t!(
                                                        "License.import_failed",
                                                        error = err.to_string()
                                                    )
                                                    .to_string(),
                                                };
                                                let _ = cx.update(|window, cx| {
                                                    window.push_notification(message, cx);
                                                    window.refresh();
                                                });
                                            }
                                        }
                                    })
                                    .detach();
                            }),
                    )
                    .child(
                        Button::new("logout-button")
                            .icon(IconName::Close)
                            .label(t!("Auth.logout"))
                            .danger()
                            .on_click(move |_, _window, cx| {
                                // 清除 License
                                get_license_service(cx).clear();

                                // 执行登出
                                let auth = get_auth_service(cx);
                                cx.spawn(async move |cx: &mut AsyncApp| {
                                    auth.sign_out().await;
                                    cx.update(|cx| {
                                        GlobalCurrentUser::set_user(None, cx);
                                    });
                                })
                                .detach();
                            }),
                    ),
            )
            .into_any_element()
    } else {
        // 未登录状态：显示提示信息
        v_flex()
            .gap_2()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("Settings.Account.not_logged_in").to_string()),
            )
            .into_any_element()
    }
}

/// 账户页的「主密钥」区块：只放修改与重置两个入口。
///
/// 重置时要删哪些数据是「每一次重置」的决定，不是长期配置，所以勾选项放进重置
/// 弹窗里当场选（默认全选），设置页不再维护这份开关。
fn master_key_section(cx: &App) -> gpui::Div {
    v_flex()
        .gap_3()
        .w_full()
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!("Settings.Account.master_key_section").to_string()),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(t!("Settings.Account.master_key_section_desc").to_string()),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("change-master-key-button")
                        .icon(IconName::Edit)
                        .label(t!("Encryption.change_repo_password").to_string())
                        .on_click(|_, window, cx| {
                            crate::master_key_dialogs::show_change_master_key_dialog(
                                window, cx, None,
                            );
                        }),
                )
                .child(
                    Button::new("reset-master-key-button")
                        .icon(IconName::Delete)
                        .label(t!("Encryption.reset_master_key").to_string())
                        .danger()
                        .on_click(|_, window, cx| {
                            crate::master_key_dialogs::show_reset_master_key_dialog(
                                window, cx, None,
                            );
                        }),
                ),
        )
}

// ============================================================================
// 快捷键设置页
// ============================================================================

fn shortcut_search_texts() -> Vec<String> {
    let mut texts = vec![
        t!("Settings.Shortcuts.title").to_string(),
        t!("Settings.Shortcuts.system_hotkey_desc").to_string(),
    ];

    for group in SHORTCUT_GROUPS {
        texts.push(t!(group.title_key).to_string());
        for entry in group.entries {
            texts.push(t!(entry.label_key).to_string());
            texts.extend(entry.keys_macos.iter().map(|spec| spec.to_string()));
            texts.extend(entry.keys_other.iter().map(|spec| spec.to_string()));
        }
    }
    texts.extend(notes_shortcut_search_texts());

    texts
}

/// 快捷键条目
struct ShortcutEntry {
    /// macOS 快捷键字符串（Keystroke::parse 格式）
    keys_macos: &'static [&'static str],
    /// Windows/Linux 快捷键字符串（Keystroke::parse 格式）
    keys_other: &'static [&'static str],
    /// 国际化翻译 key
    label_key: &'static str,
    /// 绑定层 action id；为空表示只展示，不支持自定义
    action_id: Option<&'static str>,
    /// 是否为系统级热键
    system_hotkey: bool,
}

/// 快捷键分组
struct ShortcutGroup {
    title_key: &'static str,
    entries: &'static [ShortcutEntry],
}

const WINDOW_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["cmd-q"],
        keys_other: &["alt-f4"],
        label_key: "Settings.Shortcuts.quit_app",
        action_id: Some(action_id::APP_QUIT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &[DEFAULT_SYSTEM_HOTKEY_MACOS],
        keys_other: &[DEFAULT_SYSTEM_HOTKEY_OTHER],
        label_key: "Settings.Shortcuts.minimize_window",
        action_id: None,
        system_hotkey: true,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-cmd-f"],
        keys_other: &["alt-enter"],
        label_key: "Settings.Shortcuts.toggle_fullscreen",
        action_id: Some(action_id::WINDOW_TOGGLE_FULLSCREEN),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-cmd-t"],
        keys_other: &["ctrl-alt-t"],
        label_key: "Settings.Shortcuts.toggle_always_on_top",
        action_id: Some(action_id::WINDOW_TOGGLE_ALWAYS_ON_TOP),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["shift-escape"],
        keys_other: &["shift-escape"],
        label_key: "Settings.Shortcuts.toggle_zoom",
        action_id: Some(action_id::WINDOW_TOGGLE_ZOOM),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-w"],
        keys_other: &["ctrl-shift-w"],
        label_key: "Settings.Shortcuts.close_panel",
        action_id: Some(action_id::WINDOW_CLOSE_ACTIVE_WINDOW),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-b"],
        keys_other: &["ctrl-b"],
        label_key: "Settings.Shortcuts.toggle_connection_sidebar",
        action_id: Some(action_id::WINDOW_TOGGLE_CONNECTION_SIDEBAR),
        system_hotkey: false,
    },
];

const TAB_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["cmd-1"],
        keys_other: &["alt-1"],
        label_key: "Settings.Shortcuts.switch_tab_n",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["shift-cmd-t"],
        keys_other: &["alt-shift-t"],
        label_key: "Settings.Shortcuts.duplicate_tab",
        action_id: Some(action_id::APP_DUPLICATE_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-w"],
        keys_other: &["ctrl-f4", "alt-shift-w"],
        label_key: "Settings.Shortcuts.close_active_tab",
        action_id: Some(action_id::APP_CLOSE_ACTIVE_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-j"],
        keys_other: &["ctrl-shift-j"],
        label_key: "Settings.Shortcuts.open_tab_switcher",
        action_id: Some(action_id::APP_OPEN_TAB_SWITCHER),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-tab"],
        keys_other: &["ctrl-tab"],
        label_key: "Settings.Shortcuts.switch_next_tab",
        action_id: Some(action_id::APP_SWITCH_NEXT_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-shift-tab"],
        keys_other: &["ctrl-shift-tab"],
        label_key: "Settings.Shortcuts.switch_previous_tab",
        action_id: Some(action_id::APP_SWITCH_PREVIOUS_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-shift-pageup"],
        keys_other: &["ctrl-shift-pageup"],
        label_key: "Settings.Shortcuts.move_tab_left",
        action_id: Some(action_id::APP_MOVE_TAB_LEFT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-shift-pagedown"],
        keys_other: &["ctrl-shift-pagedown"],
        label_key: "Settings.Shortcuts.move_tab_right",
        action_id: Some(action_id::APP_MOVE_TAB_RIGHT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["alt-shift-r"],
        keys_other: &["alt-shift-r"],
        label_key: "Settings.Shortcuts.rename_tab",
        action_id: Some(action_id::APP_RENAME_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-o"],
        keys_other: &["alt-o"],
        label_key: "Settings.Shortcuts.quick_open",
        action_id: Some(action_id::HOME_QUICK_OPEN),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-n"],
        keys_other: &["alt-n"],
        label_key: "Settings.Shortcuts.new_connection",
        action_id: Some(action_id::HOME_NEW_CONNECTION),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-alt-t"],
        keys_other: &["alt-t"],
        label_key: "Settings.Shortcuts.open_local_terminal",
        action_id: Some(action_id::HOME_OPEN_LOCAL_TERMINAL),
        system_hotkey: false,
    },
];

const CONNECTION_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["up", "left"],
        keys_other: &["up", "left"],
        label_key: "Settings.Shortcuts.connection_previous_type",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["down", "right"],
        keys_other: &["down", "right"],
        label_key: "Settings.Shortcuts.connection_next_type",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["enter"],
        keys_other: &["enter"],
        label_key: "Settings.Shortcuts.connection_open_type",
        action_id: None,
        system_hotkey: false,
    },
];

const TERMINAL_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["tab"],
        keys_other: &["tab"],
        label_key: "Settings.Shortcuts.terminal_send_tab",
        action_id: Some(action_id::TERMINAL_SEND_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["shift-tab"],
        keys_other: &["shift-tab"],
        label_key: "Settings.Shortcuts.terminal_send_shift_tab",
        action_id: Some(action_id::TERMINAL_SEND_SHIFT_TAB),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-c"],
        keys_other: &["ctrl-shift-c"],
        label_key: "Settings.Shortcuts.terminal_copy",
        action_id: Some(action_id::TERMINAL_COPY),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-v"],
        keys_other: &["ctrl-shift-v", "shift-insert"],
        label_key: "Settings.Shortcuts.terminal_paste",
        action_id: Some(action_id::TERMINAL_PASTE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-a"],
        keys_other: &["ctrl-shift-a"],
        label_key: "Settings.Shortcuts.terminal_select_all",
        action_id: Some(action_id::TERMINAL_SELECT_ALL),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-k"],
        keys_other: &["ctrl-l"],
        label_key: "Settings.Shortcuts.terminal_clear_screen",
        action_id: Some(action_id::TERMINAL_CLEAR_SCREEN),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &[],
        keys_other: &[],
        label_key: "Settings.Shortcuts.terminal_clear_selection",
        action_id: Some(action_id::TERMINAL_CLEAR_SELECTION),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-f"],
        keys_other: &["ctrl-shift-f"],
        label_key: "Settings.Shortcuts.terminal_search",
        action_id: Some(action_id::TERMINAL_SEARCH_FORWARD),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-g"],
        keys_other: &["ctrl-shift-g"],
        label_key: "Settings.Shortcuts.terminal_search_previous",
        action_id: Some(action_id::TERMINAL_SEARCH_BACKWARD),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-alt-r"],
        keys_other: &["ctrl-alt-r"],
        label_key: "Settings.Shortcuts.terminal_history_search",
        action_id: Some(action_id::TERMINAL_HISTORY_SEARCH),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-right", "alt-f"],
        keys_other: &["ctrl-right", "alt-f"],
        label_key: "Settings.Shortcuts.terminal_accept_next_word",
        action_id: Some(action_id::TERMINAL_ACCEPT_NEXT_WORD),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-+", "cmd-="],
        keys_other: &["ctrl-+", "ctrl-="],
        label_key: "Settings.Shortcuts.terminal_zoom_in",
        action_id: Some(action_id::TERMINAL_INCREASE_FONT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd--"],
        keys_other: &["ctrl--"],
        label_key: "Settings.Shortcuts.terminal_zoom_out",
        action_id: Some(action_id::TERMINAL_DECREASE_FONT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-0"],
        keys_other: &["ctrl-0"],
        label_key: "Settings.Shortcuts.terminal_zoom_reset",
        action_id: Some(action_id::TERMINAL_RESET_FONT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["f7"],
        keys_other: &["f7"],
        label_key: "Settings.Shortcuts.terminal_toggle_vi",
        action_id: Some(action_id::TERMINAL_TOGGLE_VI_MODE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-shift-up"],
        keys_other: &["ctrl-shift-up"],
        label_key: "Settings.Shortcuts.terminal_scroll_line_up",
        action_id: Some(action_id::TERMINAL_SCROLL_LINE_UP),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-shift-down"],
        keys_other: &["ctrl-shift-down"],
        label_key: "Settings.Shortcuts.terminal_scroll_line_down",
        action_id: Some(action_id::TERMINAL_SCROLL_LINE_DOWN),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["shift-pageup"],
        keys_other: &["shift-pageup"],
        label_key: "Settings.Shortcuts.terminal_scroll_page_up",
        action_id: Some(action_id::TERMINAL_SCROLL_PAGE_UP),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["shift-pagedown"],
        keys_other: &["shift-pagedown"],
        label_key: "Settings.Shortcuts.terminal_scroll_page_down",
        action_id: Some(action_id::TERMINAL_SCROLL_PAGE_DOWN),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-d"],
        keys_other: &["alt-shift-d"],
        label_key: "Settings.Shortcuts.terminal_split_right",
        action_id: Some(action_id::TERMINAL_SPLIT_RIGHT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-d"],
        keys_other: &["alt-shift-s"],
        label_key: "Settings.Shortcuts.terminal_split_down",
        action_id: Some(action_id::TERMINAL_SPLIT_DOWN),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-]"],
        keys_other: &["alt-]"],
        label_key: "Settings.Shortcuts.terminal_split_focus_next",
        action_id: Some(action_id::TERMINAL_SPLIT_FOCUS_NEXT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-["],
        keys_other: &["alt-["],
        label_key: "Settings.Shortcuts.terminal_split_focus_previous",
        action_id: Some(action_id::TERMINAL_SPLIT_FOCUS_PREVIOUS),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-alt-right"],
        keys_other: &["ctrl-alt-right"],
        label_key: "Settings.Shortcuts.terminal_split_resize_increase",
        action_id: Some(action_id::TERMINAL_SPLIT_RESIZE_INCREASE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-alt-left"],
        keys_other: &["ctrl-alt-left"],
        label_key: "Settings.Shortcuts.terminal_split_resize_decrease",
        action_id: Some(action_id::TERMINAL_SPLIT_RESIZE_DECREASE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-alt-0"],
        keys_other: &["ctrl-alt-0"],
        label_key: "Settings.Shortcuts.terminal_split_reset_ratio",
        action_id: Some(action_id::TERMINAL_SPLIT_RESET_RATIO),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-alt-w"],
        keys_other: &["ctrl-alt-w"],
        label_key: "Settings.Shortcuts.terminal_split_close_pane",
        action_id: Some(action_id::TERMINAL_SPLIT_CLOSE_PANE),
        system_hotkey: false,
    },
];

const DATABASE_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["cmd-f"],
        keys_other: &["ctrl-f"],
        label_key: "Settings.Shortcuts.database_focus_search",
        action_id: Some(action_id::DB_FOCUS_SEARCH),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-enter"],
        keys_other: &["ctrl-shift-enter"],
        label_key: "Settings.Shortcuts.database_open_table_query",
        action_id: Some(action_id::DB_OPEN_TABLE_QUERY),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-d"],
        keys_other: &["ctrl-shift-d"],
        label_key: "Settings.Shortcuts.database_open_table_designer",
        action_id: Some(action_id::DB_OPEN_TABLE_DESIGNER),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-a"],
        keys_other: &["ctrl-a"],
        label_key: "Settings.Shortcuts.database_select_all_objects",
        action_id: Some(action_id::DB_SELECT_ALL_OBJECTS),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["f5"],
        keys_other: &["f5"],
        label_key: "Settings.Shortcuts.database_refresh",
        action_id: Some(action_id::DB_REFRESH),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-s"],
        keys_other: &["ctrl-s"],
        label_key: "Settings.Shortcuts.database_save_changes",
        action_id: Some(action_id::DB_SAVE_CHANGES),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-enter", "ctrl-enter", "cmd-shift-r", "ctrl-shift-r"],
        keys_other: &["cmd-enter", "ctrl-enter", "cmd-shift-r", "ctrl-shift-r"],
        label_key: "Settings.Shortcuts.sql_run_query",
        action_id: Some(action_id::SQL_RUN_QUERY),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-enter", "ctrl-shift-enter", "cmd-r", "ctrl-r"],
        keys_other: &["cmd-shift-enter", "ctrl-shift-enter", "cmd-r", "ctrl-r"],
        label_key: "Settings.Shortcuts.sql_run_all_query",
        action_id: Some(action_id::SQL_RUN_ALL_QUERY),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-/"],
        keys_other: &["ctrl-/"],
        label_key: "Settings.Shortcuts.sql_toggle_comment",
        action_id: Some(action_id::SQL_TOGGLE_COMMENT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["f7"],
        keys_other: &["f7"],
        label_key: "Settings.Shortcuts.sql_run_cursor_statement",
        action_id: Some(action_id::SQL_RUN_CURSOR_STATEMENT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-l"],
        keys_other: &["ctrl-l"],
        label_key: "Settings.Shortcuts.sql_delete_line",
        action_id: Some(action_id::SQL_DELETE_LINE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-d"],
        keys_other: &["ctrl-d"],
        label_key: "Settings.Shortcuts.sql_duplicate_line",
        action_id: Some(action_id::SQL_DUPLICATE_LINE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-t"],
        keys_other: &["ctrl-t"],
        label_key: "Settings.Shortcuts.sql_swap_line_up",
        action_id: Some(action_id::SQL_SWAP_LINE_UP),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-u"],
        keys_other: &["ctrl-u"],
        label_key: "Settings.Shortcuts.sql_uppercase",
        action_id: Some(action_id::SQL_UPPERCASE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-shift-u"],
        keys_other: &["ctrl-shift-u"],
        label_key: "Settings.Shortcuts.sql_lowercase",
        action_id: Some(action_id::SQL_LOWERCASE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["ctrl-h"],
        keys_other: &["ctrl-h"],
        label_key: "Settings.Shortcuts.sql_execution_history",
        action_id: Some(action_id::SQL_EXECUTION_HISTORY),
        system_hotkey: false,
    },
];

const TABLE_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["up", "down", "left", "right"],
        keys_other: &["up", "down", "left", "right"],
        label_key: "Settings.Shortcuts.table_move_selection",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["home", "end"],
        keys_other: &["home", "end"],
        label_key: "Settings.Shortcuts.table_first_last",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["pageup", "pagedown"],
        keys_other: &["pageup", "pagedown"],
        label_key: "Settings.Shortcuts.table_page",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["tab", "shift-tab"],
        keys_other: &["tab", "shift-tab"],
        label_key: "Settings.Shortcuts.table_next_previous_cell",
        action_id: None,
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-c"],
        keys_other: &["ctrl-c"],
        label_key: "Settings.Shortcuts.table_copy",
        action_id: Some(action_id::TABLE_COPY),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-v"],
        keys_other: &["ctrl-v"],
        label_key: "Settings.Shortcuts.table_paste",
        action_id: Some(action_id::TABLE_PASTE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-a"],
        keys_other: &["ctrl-a"],
        label_key: "Settings.Shortcuts.table_select_all",
        action_id: Some(action_id::TABLE_SELECT_ALL),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["escape"],
        keys_other: &["escape"],
        label_key: "Settings.Shortcuts.table_cancel",
        action_id: Some(action_id::TABLE_CANCEL),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-f"],
        keys_other: &["ctrl-f"],
        label_key: "Settings.Shortcuts.table_find",
        action_id: Some(action_id::TABLE_FIND),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-g"],
        keys_other: &["ctrl-g"],
        label_key: "Settings.Shortcuts.table_find_next",
        action_id: Some(action_id::TABLE_FIND_NEXT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-g"],
        keys_other: &["ctrl-shift-g"],
        label_key: "Settings.Shortcuts.table_find_previous",
        action_id: Some(action_id::TABLE_FIND_PREVIOUS),
        system_hotkey: false,
    },
];

const REMOTE_EDITOR_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["cmd-f"],
        keys_other: &["ctrl-f"],
        label_key: "Settings.Shortcuts.remote_editor_search",
        action_id: Some(action_id::REMOTE_EDITOR_SEARCH),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-r"],
        keys_other: &["ctrl-r"],
        label_key: "Settings.Shortcuts.remote_editor_replace",
        action_id: Some(action_id::REMOTE_EDITOR_REPLACE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-shift-f"],
        keys_other: &["ctrl-shift-f"],
        label_key: "Settings.Shortcuts.remote_editor_format",
        action_id: Some(action_id::REMOTE_EDITOR_FORMAT),
        system_hotkey: false,
    },
];

const REDIS_CLI_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: &["ctrl-l"],
        keys_other: &["ctrl-l"],
        label_key: "Settings.Shortcuts.redis_clear_output",
        action_id: Some(action_id::REDIS_CLEAR_OUTPUT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-c"],
        keys_other: &["ctrl-c"],
        label_key: "Settings.Shortcuts.redis_copy",
        action_id: Some(action_id::REDIS_COPY),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-v"],
        keys_other: &["ctrl-v"],
        label_key: "Settings.Shortcuts.redis_paste",
        action_id: Some(action_id::REDIS_PASTE),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["cmd-a"],
        keys_other: &["ctrl-a"],
        label_key: "Settings.Shortcuts.redis_select_all",
        action_id: Some(action_id::REDIS_SELECT_ALL),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["escape"],
        keys_other: &["escape"],
        label_key: "Settings.Shortcuts.redis_clear_selection",
        action_id: Some(action_id::REDIS_CLEAR_SELECTION),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: &["tab"],
        keys_other: &["tab"],
        label_key: "Settings.Shortcuts.redis_complete_command",
        action_id: Some(action_id::REDIS_COMPLETE_COMMAND),
        system_hotkey: false,
    },
];

/// AI 会话（agent 聊天 / 工作台）快捷键。
///
/// 默认值直接引用绑定层的常量（`ai_chat_view::find_shortcut`），
/// 不在这里再写一份字面量——设置页展示的与真正生效的必须是同一份数据。
const AI_CHAT_SHORTCUTS: &[ShortcutEntry] = &[
    ShortcutEntry {
        keys_macos: ai_chat_view::FIND_MACOS,
        keys_other: ai_chat_view::FIND_OTHER,
        label_key: "Settings.Shortcuts.ai_chat_find",
        action_id: Some(action_id::AI_CHAT_FIND),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: ai_chat_view::FIND_NEXT_MACOS,
        keys_other: ai_chat_view::FIND_NEXT_OTHER,
        label_key: "Settings.Shortcuts.ai_chat_find_next",
        action_id: Some(action_id::AI_CHAT_FIND_NEXT),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: ai_chat_view::FIND_PREVIOUS_MACOS,
        keys_other: ai_chat_view::FIND_PREVIOUS_OTHER,
        label_key: "Settings.Shortcuts.ai_chat_find_previous",
        action_id: Some(action_id::AI_CHAT_FIND_PREVIOUS),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: ai_chat_view::SESSION_BACK_MACOS,
        keys_other: ai_chat_view::SESSION_BACK_OTHER,
        label_key: "Settings.Shortcuts.ai_chat_session_back",
        action_id: Some(action_id::AI_CHAT_SESSION_BACK),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: ai_chat_view::SESSION_FORWARD_MACOS,
        keys_other: ai_chat_view::SESSION_FORWARD_OTHER,
        label_key: "Settings.Shortcuts.ai_chat_session_forward",
        action_id: Some(action_id::AI_CHAT_SESSION_FORWARD),
        system_hotkey: false,
    },
    ShortcutEntry {
        keys_macos: ai_chat_view::SESSION_SWITCHER_MACOS,
        keys_other: ai_chat_view::SESSION_SWITCHER_OTHER,
        label_key: "Settings.Shortcuts.ai_chat_session_switcher",
        action_id: Some(action_id::AI_CHAT_SESSION_SWITCHER),
        system_hotkey: false,
    },
];

const SHORTCUT_GROUPS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title_key: "Settings.Shortcuts.window",
        entries: WINDOW_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.tabs",
        entries: TAB_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.connection_dialog",
        entries: CONNECTION_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.terminal",
        entries: TERMINAL_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.database",
        entries: DATABASE_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.table",
        entries: TABLE_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.remote_editor",
        entries: REMOTE_EDITOR_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.redis_cli",
        entries: REDIS_CLI_SHORTCUTS,
    },
    ShortcutGroup {
        title_key: "Settings.Shortcuts.ai_chat",
        entries: AI_CHAT_SHORTCUTS,
    },
];

const SYSTEM_HOTKEY_ACTION_ID: &str = "system.hotkey";

/// 仍由手动按键匹配处理的动作不支持组合键序列，只允许单键。
const SINGLE_STEP_ONLY_SHORTCUT_ACTIONS: &[&str] = &[
    action_id::TERMINAL_HISTORY_SEARCH,
    action_id::TERMINAL_ACCEPT_NEXT_WORD,
];

#[derive(Clone)]
struct ShortcutCaptureState {
    active_editor_id: Option<&'static str>,
    pending_steps: Vec<String>,
    invalid_capture: bool,
    focus_handle: FocusHandle,
}

fn shortcut_specs_for_entry(entry: &ShortcutEntry, cx: &App) -> Vec<String> {
    if entry.system_hotkey {
        return vec![AppSettings::global(cx).current_system_hotkey().to_string()];
    }
    if let Some(action_id) = entry.action_id {
        if let Some(shortcuts) = AppSettings::global(cx).custom_keybindings.get(action_id) {
            // 空 override 表示用户显式清空该快捷键，展示“未设置”。
            return shortcuts.clone();
        }
    }

    let specs = if cfg!(target_os = "macos") {
        entry.keys_macos
    } else {
        entry.keys_other
    };
    specs.iter().map(|spec| spec.to_string()).collect()
}

fn shortcut_display_text(spec: &str) -> String {
    parse_shortcut_sequence(spec)
        .map(|steps| steps.iter().map(Kbd::format).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| spec.to_string())
}

fn render_shortcut_value(key_str: &str, cx: &App) -> gpui::AnyElement {
    let Some(steps) = parse_shortcut_sequence(key_str) else {
        return div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(key_str.to_string())
            .into_any_element();
    };
    let mut children: Vec<AnyElement> = Vec::with_capacity(steps.len() * 2);
    for (index, keystroke) in steps.into_iter().enumerate() {
        if index > 0 {
            children.push(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("›")
                    .into_any_element(),
            );
        }
        children.push(Kbd::new(keystroke).into_any_element());
    }
    h_flex()
        .gap_1()
        .items_center()
        .children(children)
        .into_any_element()
}

fn render_shortcut_values(key_specs: &[String], cx: &App) -> gpui::AnyElement {
    let non_empty: Vec<&String> = key_specs.iter().filter(|s| !s.trim().is_empty()).collect();
    if non_empty.is_empty() {
        return div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(t!("Settings.Shortcuts.not_set").to_string())
            .into_any_element();
    }

    h_flex()
        .gap_1()
        .flex_wrap()
        .justify_end()
        .children(non_empty.iter().map(|key| render_shortcut_value(key, cx)))
        .into_any_element()
}

fn set_current_system_hotkey(spec: String, cx: &mut App) {
    AppSettings::update_and_save(cx, |settings| {
        #[cfg(target_os = "macos")]
        {
            settings.system_hotkey_macos = spec;
        }
        #[cfg(not(target_os = "macos"))]
        {
            settings.system_hotkey_other = spec;
        }
    });
    crate::app_init::refresh_system_hotkey(cx);
    cx.refresh_windows();
}

fn clear_current_system_hotkey(cx: &mut App) {
    set_current_system_hotkey(String::new(), cx);
}

fn clear_entry_shortcut(entry: &ShortcutEntry, cx: &mut App) {
    if entry.system_hotkey {
        clear_current_system_hotkey(cx);
    } else if let Some(action_id) = entry.action_id {
        clear_custom_keybinding(action_id, cx);
    }
}

fn save_custom_keybinding(action_id: &str, specs: Vec<String>, cx: &mut App) {
    AppSettings::update_and_save(cx, |settings| {
        settings
            .custom_keybindings
            .insert(action_id.to_string(), specs);
    });
    crate::navop_app::refresh_keybindings(cx);
    cx.refresh_windows();
}

fn reset_custom_keybinding(action_id: &str, cx: &mut App) {
    AppSettings::update_and_save(cx, |settings| {
        settings.custom_keybindings.remove(action_id);
    });
    crate::navop_app::refresh_keybindings(cx);
    cx.refresh_windows();
}

fn clear_custom_keybinding(action_id: &str, cx: &mut App) {
    save_custom_keybinding(action_id, Vec::new(), cx);
}

fn add_entry_shortcut(entry: &ShortcutEntry, spec: &str, cx: &mut App) {
    let Some(action_id) = entry.action_id else {
        return;
    };
    if normalize_shortcut_spec(spec).is_none() {
        return;
    }
    let specs = push_shortcut_spec(&shortcut_specs_for_entry(entry, cx), spec);
    save_custom_keybinding(action_id, specs, cx);
}

fn remove_entry_shortcut(entry: &ShortcutEntry, spec: &str, cx: &mut App) {
    let Some(action_id) = entry.action_id else {
        return;
    };
    let specs = remove_shortcut_spec(&shortcut_specs_for_entry(entry, cx), spec);
    save_custom_keybinding(action_id, specs, cx);
}

fn shortcut_action_id(entry: &ShortcutEntry) -> Option<&'static str> {
    if entry.system_hotkey {
        Some(SYSTEM_HOTKEY_ACTION_ID)
    } else {
        entry.action_id
    }
}

fn shortcut_label_for_action(action_id: &str) -> String {
    if action_id == SYSTEM_HOTKEY_ACTION_ID {
        return t!("Settings.Shortcuts.system_hotkey").to_string();
    }
    SHORTCUT_GROUPS
        .iter()
        .flat_map(|group| group.entries.iter())
        .find(|entry| entry.action_id == Some(action_id))
        .map(|entry| t!(entry.label_key).to_string())
        .unwrap_or_else(|| action_id.to_string())
}

fn current_shortcut_bindings(cx: &App) -> Vec<ShortcutBinding> {
    let mut bindings = Vec::new();
    let system_hotkey = AppSettings::global(cx).current_system_hotkey().to_string();
    if !system_hotkey.trim().is_empty() {
        bindings.push(ShortcutBinding {
            action_id: SYSTEM_HOTKEY_ACTION_ID.to_string(),
            spec: system_hotkey,
            scope: "global".to_string(),
        });
    }
    for group in SHORTCUT_GROUPS {
        for entry in group.entries {
            let Some(action_id) = entry.action_id else {
                continue;
            };
            for spec in shortcut_specs_for_entry(entry, cx) {
                if spec.trim().is_empty() {
                    continue;
                }
                bindings.push(ShortcutBinding {
                    action_id: action_id.to_string(),
                    spec,
                    scope: shortcut_scope(action_id).to_string(),
                });
            }
        }
    }
    bindings
}

fn shortcut_conflict_labels(entry: &ShortcutEntry, spec: &str, cx: &App) -> Vec<String> {
    let Some(action_id) = shortcut_action_id(entry) else {
        return Vec::new();
    };
    shortcut_conflicts(
        action_id,
        spec,
        shortcut_scope(action_id),
        &current_shortcut_bindings(cx),
    )
    .into_iter()
    .map(|conflict| shortcut_label_for_action(&conflict))
    .collect()
}

fn supports_chord_shortcuts(action_id: &str) -> bool {
    !SINGLE_STEP_ONLY_SHORTCUT_ACTIONS.contains(&action_id)
}

/// 动作所在的前端上下文：不同上下文里相同键位不算冲突。
fn shortcut_scope(action_id: &str) -> &'static str {
    if action_id.starts_with("db.") {
        "db-search"
    } else if action_id.starts_with("sql.") {
        "sql-editor"
    } else if action_id.starts_with("table.") {
        "table"
    } else if action_id.starts_with("terminal.") {
        "terminal"
    } else if action_id.starts_with("remote_editor.") {
        "remote-editor"
    } else if action_id.starts_with("redis.") {
        "redis-cli"
    } else if action_id.starts_with("ai_chat.") {
        "ai-chat"
    } else {
        "global"
    }
}

fn close_shortcut_capture(state: &Entity<ShortcutCaptureState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.active_editor_id = None;
        state.pending_steps.clear();
        state.invalid_capture = false;
        cx.notify();
    });
}

fn mark_invalid_shortcut_capture(state: &Entity<ShortcutCaptureState>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.invalid_capture = true;
        cx.notify();
    });
}

fn capture_shortcut(
    event: &KeyDownEvent,
    entry: &'static ShortcutEntry,
    state: &Entity<ShortcutCaptureState>,
    window: &mut Window,
    cx: &mut App,
) {
    window.prevent_default();
    cx.stop_propagation();
    let keystroke = &event.keystroke;
    let plain = !keystroke.modifiers.control
        && !keystroke.modifiers.alt
        && !keystroke.modifiers.shift
        && !keystroke.modifiers.platform;
    if plain && keystroke.key == "escape" {
        close_shortcut_capture(state, cx);
        return;
    }
    if !entry.system_hotkey && plain && keystroke.key == "enter" {
        confirm_pending_action_shortcut(entry, state, window, cx);
        return;
    }
    if !entry.system_hotkey
        && plain
        && keystroke.key == "backspace"
        && !state.read(cx).pending_steps.is_empty()
    {
        state.update(cx, |state, cx| {
            state.pending_steps.pop();
            state.invalid_capture = false;
            cx.notify();
        });
        return;
    }
    let Some(spec) = shortcut_spec_from_keystroke(keystroke) else {
        return;
    };
    if entry.system_hotkey {
        submit_shortcut_candidate(entry, spec, state, window, cx);
        return;
    }
    let Some(action_id) = entry.action_id else {
        return;
    };
    let allow_chord = supports_chord_shortcuts(action_id);
    state.update(cx, |state, cx| {
        if state.pending_steps.len() >= MAX_SHORTCUT_SEQUENCE_STEPS
            || (!allow_chord && !state.pending_steps.is_empty())
        {
            state.invalid_capture = true;
        } else {
            state.pending_steps.push(spec);
            state.invalid_capture = false;
        }
        cx.notify();
    });
}

fn confirm_pending_action_shortcut(
    entry: &'static ShortcutEntry,
    state: &Entity<ShortcutCaptureState>,
    window: &mut Window,
    cx: &mut App,
) {
    let steps = state.read(cx).pending_steps.clone();
    if steps.is_empty() {
        return;
    }
    submit_shortcut_candidate(entry, steps.join(" "), state, window, cx);
}

fn submit_shortcut_candidate(
    entry: &'static ShortcutEntry,
    raw_spec: String,
    state: &Entity<ShortcutCaptureState>,
    window: &mut Window,
    cx: &mut App,
) {
    let spec = if entry.system_hotkey {
        if !is_valid_system_hotkey(&raw_spec) {
            mark_invalid_shortcut_capture(state, cx);
            return;
        }
        raw_spec
    } else {
        let Some(normalized) = normalize_shortcut_spec(&raw_spec) else {
            mark_invalid_shortcut_capture(state, cx);
            return;
        };
        if let Some(action_id) = entry.action_id {
            if !supports_chord_shortcuts(action_id) && normalized.contains(' ') {
                mark_invalid_shortcut_capture(state, cx);
                return;
            }
        }
        normalized
    };
    let conflicts = shortcut_conflict_labels(entry, &spec, cx);
    close_shortcut_capture(state, cx);
    if conflicts.is_empty() {
        apply_entry_shortcut(entry, spec, cx);
        return;
    }
    open_shortcut_conflict_dialog(entry, spec, conflicts, window, cx);
}

fn apply_entry_shortcut(entry: &'static ShortcutEntry, spec: String, cx: &mut App) {
    if entry.system_hotkey {
        set_current_system_hotkey(spec, cx);
    } else {
        add_entry_shortcut(entry, &spec, cx);
    }
}

fn open_shortcut_conflict_dialog(
    entry: &'static ShortcutEntry,
    spec: String,
    conflicts: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let spec_for_dialog = spec;
    let actions = conflicts.join(", ");
    let message = t!(
        "Settings.Shortcuts.conflict_message",
        shortcut = shortcut_display_text(&spec_for_dialog),
        actions = actions
    )
    .to_string();
    window.open_dialog(cx, move |dialog, _window, _cx| {
        let spec_for_ok = spec_for_dialog.clone();
        dialog
            .title(t!("Settings.Shortcuts.conflict_title").to_string())
            .child(message.clone())
            .confirm()
            .button_props(
                DialogButtonProps::default()
                    .ok_text(t!("Settings.Shortcuts.save_anyway").to_string())
                    .cancel_text(t!("Common.cancel").to_string()),
            )
            .on_ok(move |_, _window, cx: &mut App| {
                apply_entry_shortcut(entry, spec_for_ok.clone(), cx);
                true
            })
    });
}

fn render_removable_shortcut_values(
    entry: &'static ShortcutEntry,
    key_specs: &[String],
    state: &Entity<ShortcutCaptureState>,
    cx: &App,
) -> gpui::AnyElement {
    let editor_id = entry.label_key;
    h_flex()
        .gap_1()
        .flex_wrap()
        .justify_end()
        .children(
            key_specs
                .iter()
                .filter(|spec| !spec.trim().is_empty())
                .enumerate()
                .map(|(index, spec)| {
                    let spec_for_remove = spec.clone();
                    let focus_handle = state.read(cx).focus_handle.clone();
                    h_flex()
                        .gap_0p5()
                        .items_center()
                        .child(render_shortcut_value(spec, cx))
                        .child(
                            Button::new(SharedString::from(format!(
                                "shortcut-remove-{editor_id}-{index}"
                            )))
                            .icon(IconName::Delete)
                            .ghost()
                            .xsmall()
                            .tooltip(t!("Settings.Shortcuts.remove_shortcut").to_string())
                            .on_click(move |_, window, cx| {
                                remove_entry_shortcut(entry, &spec_for_remove, cx);
                                focus_handle.focus(window, cx);
                            }),
                        )
                        .into_any_element()
                }),
        )
        .into_any_element()
}

fn render_shortcut_capture_box(
    pending_steps: &[String],
    invalid_capture: bool,
    cx: &App,
) -> gpui::AnyElement {
    let border_color = if invalid_capture {
        cx.theme().danger
    } else {
        cx.theme().border
    };
    let content = if pending_steps.is_empty() {
        div()
            .text_sm()
            .text_color(if invalid_capture {
                cx.theme().danger
            } else {
                cx.theme().muted_foreground
            })
            .child(if invalid_capture {
                t!("Settings.Shortcuts.invalid_hotkey").to_string()
            } else {
                t!("Settings.Shortcuts.capture_hint").to_string()
            })
            .into_any_element()
    } else {
        render_shortcut_value(&pending_steps.join(" "), cx)
    };
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(border_color)
        .child(content)
        .into_any_element()
}

fn render_shortcut_edit_mode(
    entry: &'static ShortcutEntry,
    key_specs: &[String],
    state: Entity<ShortcutCaptureState>,
    cx: &mut App,
) -> gpui::AnyElement {
    let editor_id = entry.label_key;
    let pending_steps = state.read(cx).pending_steps.clone();
    let invalid_capture = state.read(cx).invalid_capture;
    let focus_handle = state.read(cx).focus_handle.clone();
    let capture_state = state.clone();
    v_flex()
        .gap_2()
        .items_end()
        .track_focus(&focus_handle)
        .on_key_down(move |event, window, cx| {
            capture_shortcut(event, entry, &capture_state, window, cx)
        })
        .child(render_removable_shortcut_values(
            entry, key_specs, &state, cx,
        ))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(render_shortcut_capture_box(
                    &pending_steps,
                    invalid_capture,
                    cx,
                ))
                .child(
                    Button::new(SharedString::from(format!("shortcut-cancel-{editor_id}")))
                        .label(t!("Common.cancel").to_string())
                        .ghost()
                        .xsmall()
                        .on_click({
                            let state = state.clone();
                            move |_, _, cx| close_shortcut_capture(&state, cx)
                        }),
                ),
        )
        .into_any_element()
}

fn render_shortcut_editor(
    entry: &'static ShortcutEntry,
    key_specs: &[String],
    default_system_hotkey: String,
    state: Entity<ShortcutCaptureState>,
    cx: &mut App,
) -> gpui::AnyElement {
    let editor_id = entry.label_key;
    let editing = state.read(cx).active_editor_id == Some(editor_id);
    if editing {
        return render_shortcut_edit_mode(entry, key_specs, state, cx);
    }
    let focus_handle = state.read(cx).focus_handle.clone();
    let reset_system_hotkey = default_system_hotkey;
    let add_tooltip_key = if entry.system_hotkey {
        "Common.edit"
    } else {
        "Settings.Shortcuts.add_shortcut"
    };
    h_flex()
        .gap_2()
        .items_center()
        .child(render_shortcut_values(key_specs, cx))
        .child(
            h_flex()
                .gap_1()
                .invisible()
                .group_hover(
                    SharedString::from(format!("shortcut-row-{editor_id}")),
                    |this| this.visible(),
                )
                .child(
                    Button::new(SharedString::from(format!("shortcut-add-{editor_id}")))
                        .icon(if entry.system_hotkey {
                            IconName::Edit
                        } else {
                            IconName::Plus
                        })
                        .ghost()
                        .xsmall()
                        .tooltip(t!(add_tooltip_key).to_string())
                        .on_click({
                            let state = state.clone();
                            move |_, window, cx| {
                                state.update(cx, |state, cx| {
                                    state.active_editor_id = Some(editor_id);
                                    state.pending_steps.clear();
                                    state.invalid_capture = false;
                                    cx.notify();
                                });
                                focus_handle.focus(window, cx);
                            }
                        }),
                )
                .child(
                    Button::new(SharedString::from(format!("shortcut-reset-{editor_id}")))
                        .icon(IconName::Refresh)
                        .ghost()
                        .xsmall()
                        .tooltip(t!("Settings.Shortcuts.reset").to_string())
                        .on_click(move |_, _, cx| {
                            if entry.system_hotkey {
                                set_current_system_hotkey(reset_system_hotkey.clone(), cx);
                            } else if let Some(action_id) = entry.action_id {
                                reset_custom_keybinding(action_id, cx);
                            }
                        }),
                )
                .when(entry.system_hotkey || entry.action_id.is_some(), |this| {
                    this.child(
                        Button::new(SharedString::from(format!("shortcut-clear-{editor_id}")))
                            .icon(IconName::Delete)
                            .ghost()
                            .xsmall()
                            .tooltip(t!("Settings.Shortcuts.clear").to_string())
                            .on_click(move |_, _, cx| clear_entry_shortcut(entry, cx)),
                    )
                }),
        )
        .into_any_element()
}

/// 渲染快捷键说明页面
fn render_shortcuts_section(
    default_system_hotkey: String,
    window: &mut Window,
    cx: &mut App,
) -> gpui::AnyElement {
    let capture_state =
        window.use_keyed_state("system-hotkey-capture", cx, |_, cx| ShortcutCaptureState {
            active_editor_id: None,
            pending_steps: Vec::new(),
            invalid_capture: false,
            focus_handle: cx.focus_handle(),
        });
    let mut container = v_flex().gap_4().p_4().child(
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(t!("Settings.Shortcuts.system_hotkey_desc").to_string()),
    );

    for group in SHORTCUT_GROUPS {
        let mut group_container = v_flex().gap_2();

        // 分组标题
        group_container = group_container.child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(t!(group.title_key).to_string()),
        );

        // 快捷键列表
        let mut list = v_flex().gap_1().pl_2();

        for entry in group.entries {
            let key_specs = shortcut_specs_for_entry(entry, cx);
            let value = if entry.system_hotkey || entry.action_id.is_some() {
                render_shortcut_editor(
                    entry,
                    &key_specs,
                    default_system_hotkey.clone(),
                    capture_state.clone(),
                    cx,
                )
            } else {
                render_shortcut_values(&key_specs, cx)
            };

            list = list.child(
                h_flex()
                    .id(SharedString::from(format!(
                        "shortcut-row-{}",
                        entry.label_key
                    )))
                    .group(SharedString::from(format!(
                        "shortcut-row-{}",
                        entry.label_key
                    )))
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!(entry.label_key).to_string()),
                    )
                    .child(value),
            );
        }

        group_container = group_container.child(list);
        container = container.child(group_container);
    }

    container = container.child(render_notes_shortcuts_group(window, cx));

    container.into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::http_client::HttpClient as _;
    use one_core::cloud_sync::personal::SyncStoreHealth;
    use rust_i18n::t;

    use super::{
        AppSettings, DATABASE_SHORTCUTS, GlobalProxySettings, ProxyType, WINDOW_SHORTCUTS,
        app_font_options, build_app_http_client, default_master_key_storage,
        is_supported_font_file, master_key_setting_enabled, master_key_storage_from_value,
        master_key_storage_select_options, master_key_storage_value, monospace_font_options,
        parse_font_families, personal_sync_backend_options, personal_sync_status_label,
        personal_sync_status_view_model,
    };
    use crate::personal_sync_status::PersonalSyncRuntimeStatus;
    use one_core::settings::MasterKeyStorage;
    use std::path::Path;

    /// `include_str!` 的源码契约必须先截掉测试模块本身，否则断言会命中测试自己写的字面量。
    fn implementation_source() -> &'static str {
        include_str!("setting_tab.rs")
            .split_once("\n#[cfg(test)]\nmod tests {")
            .map(|(implementation, _)| implementation)
            .expect("setting_tab.rs has a tests module")
    }

    #[test]
    fn editor_and_table_fonts_live_on_the_database_page_only() {
        // 通用页只留 UI 字体；SQL 编辑器、表格预览的字体跟着数据库设置走，
        // 否则同一项会在两处出现、还可能互相覆盖。
        let source = implementation_source();
        for key in [
            concat!("sql_editor_font", "_family"),
            concat!("sql_editor_font", "_size"),
            concat!("sql_editor_hover", "_enabled"),
            concat!("table_preview_font", "_family"),
        ] {
            assert!(
                !source.contains(key),
                "通用设置页不应再出现 {key}，它属于数据库页"
            );
        }
    }

    /// 截出 `signature` 开头、到同一 impl 块里下一个方法（或该 impl 块结尾）为止的源码。
    fn method_source<'a>(source: &'a str, signature: &str) -> &'a str {
        let start = source.find(signature).expect(signature);
        let body_start = start + signature.len();
        let rest = &source[body_start..];
        let end = rest
            .find("\n    fn ")
            .or_else(|| rest.find("\n}\n"))
            .map(|offset| body_start + offset)
            .unwrap_or(source.len());
        &source[start..end]
    }

    /// 在 macOS 上销毁原生窗口，会让 AppKit 的 Touch Bar 观察者去注销一个已经释放的对象，
    /// 抛出的 ObjC 异常无人接住 ⇒ 闪退（`EXC_CRASH (SIGABRT)`）。代理设置弹窗因此改成
    /// 「关闭即隐藏 + 复用」。这个契约必须锁住：打开要走可复用入口，两个关闭入口都不能
    /// 再销毁窗口。
    #[test]
    fn global_proxy_settings_window_is_reused_instead_of_destroyed() {
        let source = implementation_source();

        let opener = method_source(source, "fn show_global_proxy_settings_window(");
        assert!(
            opener.contains("open_reusable_popup_window("),
            "the proxy window must go through the reusable opener, otherwise closing destroys it"
        );
        assert!(
            opener.contains("GLOBAL_PROXY_SETTINGS_WINDOW_KEY"),
            "the proxy window must declare a reuse key, otherwise reopening creates a new window"
        );

        for signature in ["fn on_cancel(", "fn on_save("] {
            let body = method_source(source, signature);
            // 必须走带 `cx` 的关闭入口：只有它能在隐藏原生窗口的同时卸载业务会话。
            assert!(
                body.contains("close_window_for_reuse(window, cx)"),
                "{signature} must close through the session-ending reuse route"
            );
            assert!(
                !body.contains("window.remove_window()"),
                "{signature} must not destroy the native window (Touch Bar KVO crash)"
            );
        }
    }

    /// 复用窗口时会用**本次**的 factory 重建 view，所以「复位」这件事落在
    /// `GlobalProxySettingsView::new` 上：它必须从当前生效的设置读出全部字段，
    /// 否则隐藏窗口里的上一次编辑会被重新显示出来。
    #[test]
    fn reused_proxy_window_rebuilds_every_field_from_settings() {
        let source = implementation_source();
        let impl_start = source
            .find("impl GlobalProxySettingsView {")
            .expect("setting_tab.rs defines GlobalProxySettingsView");
        let new_body = method_source(&source[impl_start..], "fn new(");

        assert!(
            new_body.contains("AppSettings::global(cx).global_proxy.clone()"),
            "`new` must read the effective settings: the reused window has no other chance to reset"
        );

        for field in [
            "enabled: current.enabled",
            "proxy_type_select",
            "host_input",
            "port_input",
            "username_input",
            "password_input",
        ] {
            assert!(
                new_body.contains(field),
                "`new` must initialize {field} from the effective settings"
            );
        }

        assert!(
            new_body.contains("testing: false") && new_body.contains("status_message: None"),
            "`new` must start from a clean transient state"
        );
    }

    #[test]
    fn close_window_shortcut_does_not_reserve_terminal_ctrl_d() {
        let shortcut = WINDOW_SHORTCUTS
            .iter()
            .find(|entry| {
                entry.action_id
                    == Some(one_core::keybindings::action_id::WINDOW_CLOSE_ACTIVE_WINDOW)
            })
            .expect("close window shortcut");

        assert_eq!(shortcut.keys_macos, &["cmd-w"]);
        assert_eq!(shortcut.keys_other, &["ctrl-shift-w"]);
        assert!(!shortcut.keys_macos.contains(&"ctrl-d"));
        assert!(!shortcut.keys_other.contains(&"ctrl-d"));
    }

    #[test]
    fn close_active_tab_shortcut_avoids_single_ctrl_letter_defaults() {
        let shortcut = super::TAB_SHORTCUTS
            .iter()
            .find(|entry| {
                entry.action_id == Some(one_core::keybindings::action_id::APP_CLOSE_ACTIVE_TAB)
            })
            .expect("close active tab shortcut");

        assert_eq!(shortcut.keys_macos, &["cmd-shift-w"]);
        assert_eq!(shortcut.keys_other, &["ctrl-f4", "alt-shift-w"]);
        assert_eq!("Settings.Shortcuts.close_active_tab", shortcut.label_key);
        assert!(!shortcut.keys_macos.contains(&"ctrl-w"));
        assert!(!shortcut.keys_other.contains(&"ctrl-w"));
        assert!(!shortcut.keys_macos.contains(&"ctrl-d"));
        assert!(!shortcut.keys_other.contains(&"ctrl-d"));
    }

    #[test]
    fn close_active_tab_uses_ctrl_f4_outside_macos() {
        let shortcut = super::TAB_SHORTCUTS
            .iter()
            .find(|entry| {
                entry.action_id == Some(one_core::keybindings::action_id::APP_CLOSE_ACTIVE_TAB)
            })
            .expect("close active tab shortcut");

        assert_eq!(&["ctrl-f4", "alt-shift-w"], shortcut.keys_other);
    }

    #[test]
    fn sql_run_shortcuts_include_navicat_combinations() {
        // #594：从 Navicat 迁过来的用户习惯 `ctrl-r` 运行全部、`ctrl-shift-r` 运行选中。
        let run_current = DATABASE_SHORTCUTS
            .iter()
            .find(|entry| entry.action_id == Some(one_core::keybindings::action_id::SQL_RUN_QUERY))
            .expect("run current query shortcut");
        assert_eq!(
            run_current.keys_other,
            &["cmd-enter", "ctrl-enter", "cmd-shift-r", "ctrl-shift-r"]
        );

        let run_all = DATABASE_SHORTCUTS
            .iter()
            .find(|entry| {
                entry.action_id == Some(one_core::keybindings::action_id::SQL_RUN_ALL_QUERY)
            })
            .expect("run all query shortcut");
        assert_eq!(
            run_all.keys_other,
            &["cmd-shift-enter", "ctrl-shift-enter", "cmd-r", "ctrl-r"]
        );

        let run_cursor_statement = DATABASE_SHORTCUTS
            .iter()
            .find(|entry| {
                entry.action_id == Some(one_core::keybindings::action_id::SQL_RUN_CURSOR_STATEMENT)
            })
            .expect("run statement at cursor shortcut");
        assert_eq!(run_cursor_statement.keys_macos, &["f7"]);
        assert_eq!(run_cursor_statement.keys_other, &["f7"]);

        for (action, keys) in [
            (one_core::keybindings::action_id::SQL_DELETE_LINE, "ctrl-l"),
            (
                one_core::keybindings::action_id::SQL_DUPLICATE_LINE,
                "ctrl-d",
            ),
            (one_core::keybindings::action_id::SQL_SWAP_LINE_UP, "ctrl-t"),
        ] {
            let entry = DATABASE_SHORTCUTS
                .iter()
                .find(|entry| entry.action_id == Some(action))
                .expect("line operation shortcut");
            assert_eq!(entry.keys_macos, &[keys]);
            assert_eq!(entry.keys_other, &[keys]);
        }

        for (action, keys) in [
            (one_core::keybindings::action_id::SQL_UPPERCASE, "ctrl-u"),
            (
                one_core::keybindings::action_id::SQL_LOWERCASE,
                "ctrl-shift-u",
            ),
            (
                one_core::keybindings::action_id::SQL_EXECUTION_HISTORY,
                "ctrl-h",
            ),
        ] {
            let entry = DATABASE_SHORTCUTS
                .iter()
                .find(|entry| entry.action_id == Some(action))
                .expect("case conversion shortcut");
            assert_eq!(entry.keys_macos, &[keys]);
            assert_eq!(entry.keys_other, &[keys]);
        }
    }

    #[test]
    fn chord_shortcuts_are_disabled_only_for_manual_match_actions() {
        assert!(!super::supports_chord_shortcuts(
            one_core::keybindings::action_id::TERMINAL_HISTORY_SEARCH
        ));
        assert!(!super::supports_chord_shortcuts(
            one_core::keybindings::action_id::TERMINAL_ACCEPT_NEXT_WORD
        ));
        assert!(super::supports_chord_shortcuts(
            one_core::keybindings::action_id::APP_QUIT
        ));
    }

    #[test]
    fn default_shortcuts_do_not_conflict_within_the_same_scope() {
        use std::collections::HashMap;
        let mut seen: HashMap<(String, String), &str> = HashMap::new();
        for group in super::SHORTCUT_GROUPS {
            for entry in group.entries {
                let Some(action_id) = entry.action_id else {
                    continue;
                };
                let specs = if cfg!(target_os = "macos") {
                    entry.keys_macos
                } else {
                    entry.keys_other
                };
                for spec in specs {
                    let Some(normalized) = one_core::keybindings::normalize_shortcut_spec(spec)
                    else {
                        continue;
                    };
                    let key = (super::shortcut_scope(action_id).to_string(), normalized);
                    if let Some(other) = seen.get(&key) {
                        panic!(
                            "同一作用域内默认快捷键冲突：{action_id} 与 {other} 都使用 {}",
                            key.1
                        );
                    }
                    seen.insert(key, action_id);
                }
            }
        }
    }

    #[test]
    fn shortcut_mutations_refresh_the_settings_rows_immediately() {
        let source = implementation_source();
        for (function, refresh_call) in [
            ("fn set_current_system_hotkey(", "refresh_system_hotkey(cx)"),
            ("fn save_custom_keybinding(", "refresh_keybindings(cx)"),
            ("fn reset_custom_keybinding(", "refresh_keybindings(cx)"),
        ] {
            let body = method_source(source, function);
            assert!(
                body.contains(refresh_call) && body.contains("cx.refresh_windows()"),
                "{function} 必须同时刷新运行时绑定和当前设置页"
            );
        }
    }

    #[test]
    fn object_list_select_all_entry_matches_runtime_defaults() {
        use one_core::keybindings::action_id;

        let entry = DATABASE_SHORTCUTS
            .iter()
            .find(|entry| entry.action_id == Some(action_id::DB_SELECT_ALL_OBJECTS))
            .expect("select all objects shortcut entry");

        assert_eq!(entry.keys_macos, &["cmd-a"]);
        assert_eq!(entry.keys_other, &["ctrl-a"]);
        assert!(!entry.system_hotkey);
    }

    /// AI 会话的三条会话键：设置页展示的默认值必须与绑定层同源。
    ///
    /// `AI_CHAT_SHORTCUTS` 直接引用 `ai_chat_view::SESSION_*` 常量，所以这条真正
    /// 钉的是「macOS / 其他 两栏有没有接反」与「三条动作有没有漏进设置页」——
    /// 接反了用户会在 macOS 上看到 `ctrl-[`，而真正生效的是 `cmd-[`。
    #[test]
    fn ai_chat_session_shortcuts_match_the_binding_layer() {
        use one_core::keybindings::action_id;

        for is_macos in [true, false] {
            let (back, forward, switcher) =
                ai_chat_view::session_shortcut_defaults_for_platform(is_macos);
            for (action, expected) in [
                (action_id::AI_CHAT_SESSION_BACK, back),
                (action_id::AI_CHAT_SESSION_FORWARD, forward),
                (action_id::AI_CHAT_SESSION_SWITCHER, switcher),
            ] {
                let entry = super::AI_CHAT_SHORTCUTS
                    .iter()
                    .find(|entry| entry.action_id == Some(action))
                    .unwrap_or_else(|| panic!("{action} 未出现在设置页快捷键列表里"));
                let shown = if is_macos {
                    entry.keys_macos
                } else {
                    entry.keys_other
                };
                assert_eq!(
                    shown, expected,
                    "{action} 在 is_macos={is_macos} 时设置页展示值与绑定层不一致"
                );
            }
        }
    }

    /// 三条会话键的 `label_key` 必须真的能在 `locales/main.yml` 里解析出文案。
    /// 少了词条，`t!` 会把 key 原样吐回界面（用户看到 `Settings.Shortcuts.…`）。
    #[test]
    fn ai_chat_session_shortcut_labels_resolve() {
        use one_core::keybindings::action_id;

        for action in [
            action_id::AI_CHAT_SESSION_BACK,
            action_id::AI_CHAT_SESSION_FORWARD,
            action_id::AI_CHAT_SESSION_SWITCHER,
        ] {
            let entry = super::AI_CHAT_SHORTCUTS
                .iter()
                .find(|entry| entry.action_id == Some(action))
                .unwrap_or_else(|| panic!("{action} 未出现在设置页快捷键列表里"));
            let text = t!(entry.label_key).to_string();
            assert_ne!(
                entry.label_key, text,
                "词条 `{}` 在 locales/main.yml 里缺失",
                entry.label_key
            );
        }
    }

    #[test]
    fn file_log_layer_disables_ansi_escapes() {
        let source = include_str!("setting_tab.rs");
        let compact: String = source.split_whitespace().collect();

        // needle 运行时拼接：写成字面量的话，这个守卫会命中它自己。
        let file_layer = [
            "fmt::layer()",
            ".with_ansi(",
            "false)",
            ".with_writer(non_blocking)",
        ]
        .concat();
        assert!(
            compact.contains(&file_layer),
            "写文件的那一层必须关掉 ANSI，否则日志每行都裹着转义序列"
        );

        let ansi_off = [".with_ansi(", "false)"].concat();
        assert_eq!(
            1,
            compact.matches(&ansi_off).count(),
            "只该对写文件的那一层关 ANSI；终端那一层要保留颜色"
        );
    }

    #[test]
    fn startup_page_setting_is_wired_to_home_ai_workbench_and_monitor() {
        let source = include_str!("setting_tab.rs");
        let implementation = source.split("#[cfg(test)]").next().unwrap();
        assert!(implementation.contains("Settings.General.Startup.default_page"));
        assert!(implementation.contains("Settings.General.Startup.default_page_home"));
        assert!(implementation.contains("Settings.General.Startup.default_page_ai_workbench"));
        assert!(implementation.contains("Settings.General.Startup.default_page_monitor"));
        assert!(implementation.contains("StartupDefaultPage::Monitor"));
        assert!(implementation.contains("settings.startup_default_page = page"));
    }

    #[test]
    fn master_key_setting_uses_a_safe_portable_default_and_preserves_installed_behavior() {
        let mut settings = AppSettings::default();

        assert!(!master_key_setting_enabled(&settings, true));
        assert!(!master_key_setting_enabled(&settings, false));

        settings.portable_remember_master_key = true;
        assert!(master_key_setting_enabled(&settings, true));

        settings.require_master_key_on_startup = true;
        assert!(master_key_setting_enabled(&settings, false));
    }

    #[test]
    fn portable_master_key_setting_explicitly_describes_the_storage_boundary() {
        let source = include_str!("setting_tab.rs");
        let locales = include_str!("../locales/main.yml");

        assert!(source.contains("remember_portable_master_key"));
        assert!(source.contains("remember_portable_master_key_desc"));
        let legacy_portable_override =
            ["let val = val || one_core::app_paths::", "is_portable()"].concat();
        assert!(!source.contains(&legacy_portable_override));
        // 记住主密钥改为系统凭据库后，文案必须说明「绑定设备/用户」与「无凭据库时的退路」
        assert!(locales.contains("system credential store"));
        assert!(locales.contains("系统凭据库"));
        assert!(locales.contains("系統憑證儲存庫"));
        assert!(locales.contains("system_key_storage_unavailable"));
        // 保存位置可切换后，本机文件的风险提示与各平台凭据库名称必须可翻译
        assert!(source.contains("master_key_storage_select_options"));
        assert!(source.contains("update_master_key_storage"));
        assert!(locales.contains("master_key_storage_local_risk"));
        assert!(locales.contains("master_key_storage_keychain"));
        assert!(locales.contains("master_key_storage_credential_manager"));
        assert!(locales.contains("本机文件"));
        assert!(locales.contains("本機檔案"));
    }

    #[test]
    fn master_key_storage_values_round_trip_and_follow_platform_support() {
        for backend in [
            MasterKeyStorage::SystemCredentialStore,
            MasterKeyStorage::LocalFile,
        ] {
            assert_eq!(
                backend,
                master_key_storage_from_value(master_key_storage_value(backend))
            );
        }

        let options = master_key_storage_select_options();
        let ids: Vec<&str> = options.iter().map(|(id, _)| id.as_ref()).collect();
        assert!(ids.contains(&"local_file"), "本机文件始终可选");
        let system_supported = one_core::key_storage::system_storage_supported();
        assert_eq!(
            system_supported,
            ids.contains(&"system_credential_store"),
            "只有系统凭据库可用的平台才显示系统选项"
        );
        assert_eq!(
            system_supported,
            default_master_key_storage() == MasterKeyStorage::SystemCredentialStore
        );
    }

    /// 切界面语言必须**叫醒已挂载的扩展页面**。
    ///
    /// 扩展页的文案不在宿主的 rust-i18n 目录里：页面自己带词条表，语言由宿主
    /// 通过 `AppView::set_locale` 交给页面（v2 不再有 `navop.i18n.locale()`）。
    /// 而 `gpui_component::set_locale` 只换宿主自己的词条，**不会**让脚本重建
    /// 页面描述 —— 少了这一行，界面切了、扩展页停在旧语言上，且不报任何错。
    ///
    /// 断言两件事：这行在实现里存在，且在语言下拉的 `set_locale` 之后 ——
    /// 顺序反了会读到上一个语言值。
    #[test]
    fn changing_the_ui_language_reruns_mounted_extension_views() {
        let source = implementation_source();
        let set_locale = source
            .find("gpui_component::set_locale(effective_locale);")
            .expect("语言下拉里应有一处 set_locale");
        let refresh = source
            .find("universal_plugins::refresh_shell_apps(cx)")
            .expect("切语言后必须让扩展页重跑脚本");
        assert!(
            refresh > set_locale,
            "刷新扩展页要排在 set_locale 之后，否则扩展读到的是上一个语言值"
        );
    }

    #[test]
    fn manual_update_check_shows_progress_and_last_result() {
        let source = include_str!("setting_tab.rs");
        let item = source
            .split("fn render_manual_update_check_item(")
            .nth(1)
            .expect("手动检查更新入口存在")
            .split("fn render_global_proxy_settings_item")
            .next()
            .expect("手动检查更新入口有结尾");

        // loading 态的按钮不响应点击，检查期间天然防重复触发。
        assert!(item.contains(".loading(checking)"));
        assert!(item.contains("last_check_label()"));
        // 状态挂在 app 上并由设置页观察，自动检查也能驱动按钮重绘。
        assert!(source.contains("cx.observe(&update_check_state"));
    }

    /// 关于页的「更新」分组必须挂上通道下拉；预发布构建还要挂「退出测试」提示。
    #[test]
    fn about_update_group_exposes_the_update_channel_switch() {
        let group = method_source(implementation_source(), "fn about_update_setting_group(");

        assert!(
            group.contains("update_channel_item()"),
            "更新分组缺少通道下拉入口"
        );
        assert!(
            group.contains("beta_exit_notice_item()"),
            "更新分组缺少预发布构建的退出测试提示"
        );
        assert!(
            group.contains("update_mirror_item()"),
            "更新分组缺少镜像源下拉入口"
        );
    }

    #[test]
    fn global_proxy_settings_build_proxy_url_without_auth() {
        let settings = GlobalProxySettings {
            enabled: true,
            proxy_type: ProxyType::Socks5,
            host: "127.0.0.1".to_string(),
            port: 7890,
            username: String::new(),
            password: String::new(),
        };

        let proxy_url = settings
            .to_proxy_url()
            .expect("代理 URL 应构建成功")
            .expect("启用代理时应返回 URL");

        assert_eq!(proxy_url.as_str(), "socks5://127.0.0.1:7890");
    }

    #[test]
    fn global_proxy_settings_build_proxy_url_with_auth() {
        let settings = GlobalProxySettings {
            enabled: true,
            proxy_type: ProxyType::Http,
            host: "proxy.example.com".to_string(),
            port: 8080,
            username: "demo-user".to_string(),
            password: "demo-pass".to_string(),
        };

        let proxy_url = settings
            .to_proxy_url()
            .expect("代理 URL 应构建成功")
            .expect("启用代理时应返回 URL");

        assert_eq!(
            proxy_url.as_str(),
            "http://demo-user:demo-pass@proxy.example.com:8080/"
        );
    }

    #[test]
    fn app_settings_defaults_custom_keybindings_for_legacy_config() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();

        assert!(settings.custom_keybindings.is_empty());
    }

    #[test]
    fn shortcut_settings_include_open_local_terminal() {
        let entry = super::TAB_SHORTCUTS
            .iter()
            .find(|entry| entry.action_id == Some("home.open_local_terminal"))
            .expect("open local terminal shortcut should be configurable");

        assert_eq!(&["cmd-alt-t"], entry.keys_macos);
        assert_eq!(&["alt-t"], entry.keys_other);
        assert_eq!("Settings.Shortcuts.open_local_terminal", entry.label_key);
    }

    #[test]
    fn supported_font_file_detection_accepts_common_font_extensions() {
        assert!(is_supported_font_file(Path::new("NotoSansCJK-Regular.ttc")));
        assert!(is_supported_font_file(Path::new("JetBrainsMono.ttf")));
        assert!(is_supported_font_file(Path::new("SourceHanSans.otf")));
        assert!(!is_supported_font_file(Path::new("font.zip")));
    }

    /// 账户必须单独成页：登录状态、许可与主密钥不再挂在同步页里。
    #[test]
    fn account_page_is_standalone_and_sync_page_stays_focused() {
        let source = include_str!("setting_tab.rs");
        let pages = source
            .split("fn setting_pages(")
            .nth(1)
            .expect("setting_pages 必须存在");
        let sync_start = pages
            .find("\"Settings.Sync.title\"")
            .expect("同步页必须存在");
        let account_start = pages
            .find("\"Settings.Account.title\"")
            .expect("账户页必须存在");

        assert!(
            account_start > sync_start,
            "账户页应排在同步页之后，与原型里的顺序一致"
        );
        // 同步页在账户页之前就已经 push 完，说明两者是并列的两个页面，
        // 而不是把账户并进同步页的 groups。
        assert!(
            pages[sync_start..account_start].contains("rest.push("),
            "同步页必须是独立条目，账户页不能并进它的 groups"
        );
    }

    #[test]
    fn personal_sync_picker_reuses_its_async_window_context() {
        let source = implementation_source();
        let picker = method_source(source, "fn prompt_for_personal_sync_directory(");

        assert!(
            picker.contains("cx.update(|window, cx|"),
            "文件选择回调必须直接使用 AsyncWindowContext 提供的 window 回填输入框"
        );
        assert!(
            !picker.contains("update_window") && !picker.contains("window_handle"),
            "当前窗口已被 AsyncWindowContext 持有，不能重入 update_window 或另存窗口句柄"
        );
    }

    #[test]
    fn setting_pages_uses_cached_font_options() {
        let source = include_str!("setting_tab.rs");
        let setting_pages = source
            .split("fn setting_pages(")
            .nth(1)
            .expect("setting_pages exists")
            .split("fn render_personal_sync_path_field")
            .next()
            .expect("setting_pages has an end marker");

        // 字体列表里现在包含系统已装字体（数百条），`all_font_names()` 又要枚举
        // 整个 DirectWrite 字体集，因此 setting_pages 里必须走缓存入口；
        // 直接调 `app_font_options` / `monospace_font_options` 会退化成每帧重建。
        assert!(setting_pages.contains("self.cached_font_options(cx)"));
        assert!(!setting_pages.contains("app_font_options("));
        assert!(!setting_pages.contains("monospace_font_options("));
        assert!(!setting_pages.contains("all_font_names("));
    }

    #[test]
    fn system_font_enumeration_stays_off_the_render_path() {
        // `TextSystem::all_font_names()` 没有内部缓存，枚举一次就是整个系统字体集。
        // 它必须待在缓存命中判断之后，否则设置页每帧都要重新枚举几百个字体家族。
        let source = include_str!("setting_tab.rs");
        let cached = source
            .split("fn cached_font_options(")
            .nth(1)
            .expect("cached_font_options exists")
            .split("fn setting_pages(")
            .next()
            .expect("cached_font_options has an end marker");

        let cache_probe = cached
            .find("cache.custom_fonts == custom_fonts")
            .expect("缓存命中判断必须还在");
        let enumeration = cached
            .find("all_font_names()")
            .expect("冷路径上仍需枚举系统字体");
        assert!(
            cache_probe < enumeration,
            "枚举系统字体必须在缓存命中判断之后，别把它挪回每帧路径"
        );
    }

    #[test]
    fn installed_system_fonts_are_selectable_without_importing() {
        // issue #199：系统里已安装的字体应当直接出现在下拉里，
        // 不需要先走一次「导入字体」。
        let installed = vec![
            "Consolas".to_string(),
            "Sarasa Mono SC".to_string(),
            "Sarasa Gothic SC".to_string(),
        ];

        let app_values = app_font_options(&installed, &[])
            .into_iter()
            .map(|(value, _)| value.to_string())
            .collect::<Vec<_>>();
        assert!(app_values.iter().any(|value| value == "Sarasa Gothic SC"));
        assert!(app_values.iter().any(|value| value == "Sarasa Mono SC"));

        let monospace_values = monospace_font_options(&installed, &[])
            .into_iter()
            .map(|(value, _)| value.to_string())
            .collect::<Vec<_>>();
        assert!(
            monospace_values
                .iter()
                .any(|value| value == "Sarasa Mono SC")
        );
        // 内置精选列表里的 `Consolas` 不应因为合并而重复出现。
        assert_eq!(
            1,
            monospace_values
                .iter()
                .filter(|value| value.as_str() == "Consolas")
                .count()
        );
    }

    #[test]
    fn installed_system_fonts_skip_fallback_only_fonts_for_monospace_lists() {
        // 这些字体在终端/SQL 编辑器里只作为 fallback 使用，
        // 选成主字体后会被 `normalize_grid_monospace_font_family` 静默重置，
        // 所以等宽下拉必须把它们过滤掉；应用字体下拉则照常列出。
        // `Kaiti SC` 不在内置应用字体列表里，用它证明「应用字体确实并入了系统字体」。
        let installed = vec![
            "Microsoft YaHei".to_string(),
            "SimSun".to_string(),
            "Kaiti SC".to_string(),
        ];

        let monospace_values = monospace_font_options(&installed, &[])
            .into_iter()
            .map(|(value, _)| value.to_string())
            .collect::<Vec<_>>();
        assert!(
            !monospace_values
                .iter()
                .any(|value| value == "Microsoft YaHei")
        );
        assert!(!monospace_values.iter().any(|value| value == "SimSun"));
        assert!(!monospace_values.iter().any(|value| value == "Kaiti SC"));

        let app_values = app_font_options(&installed, &[])
            .into_iter()
            .map(|(value, _)| value.to_string())
            .collect::<Vec<_>>();
        assert!(app_values.iter().any(|value| value == "Kaiti SC"));
    }

    #[test]
    fn installed_system_fonts_keep_builtin_entries_first() {
        let installed = vec!["Zzz Last Font".to_string()];

        let values = app_font_options(&installed, &[])
            .into_iter()
            .map(|(value, _)| value.to_string())
            .collect::<Vec<_>>();

        let builtin_first = values
            .iter()
            .position(|value| value == "Arial")
            .expect("内置应用字体仍在列表里");
        let installed_last = values
            .iter()
            .position(|value| value == "Zzz Last Font")
            .expect("系统字体已并入列表");
        assert!(builtin_first < installed_last);
        assert_eq!(values.len() - 1, installed_last);
    }

    #[test]
    fn parse_font_families_ignores_invalid_font_bytes() {
        assert_eq!(parse_font_families(b"not a font"), Default::default());
    }

    #[test]
    fn disabled_global_proxy_settings_return_none() {
        let settings = GlobalProxySettings {
            enabled: false,
            ..GlobalProxySettings::default()
        };

        let proxy_url = settings.to_proxy_url().expect("禁用代理时不应返回错误");

        assert!(proxy_url.is_none());
    }

    /// 关闭应用内代理时，navop 不传自己的代理，而是把代理决定权交回客户端：
    /// `ReqwestClient::user_agent` 会跟随系统代理与环境变量代理（与浏览器一致），
    /// 因此这里断言的是「navop 自己没有指定代理」，不是「不走任何代理」。
    /// 需要强制直连时应改用 `ReqwestClient::user_agent_direct`。
    #[test]
    fn build_app_http_client_defers_to_system_proxy_when_proxy_disabled() {
        let settings = GlobalProxySettings {
            enabled: false,
            host: "127.0.0.1".to_string(),
            port: 7890,
            ..GlobalProxySettings::default()
        };

        let client = build_app_http_client(&settings).expect("禁用代理时 HTTP client 应创建成功");

        assert_eq!(client.proxy(), None);
        assert_eq!(
            client.user_agent().and_then(|value| value.to_str().ok()),
            Some("onetcli")
        );
    }

    #[test]
    fn build_app_http_client_uses_current_app_proxy_when_proxy_enabled() {
        let settings = GlobalProxySettings {
            enabled: true,
            proxy_type: ProxyType::Http,
            host: "127.0.0.1".to_string(),
            port: 7891,
            ..GlobalProxySettings::default()
        };
        let expected = settings
            .to_proxy_url()
            .expect("代理 URL 应构建成功")
            .expect("启用代理应返回 URL");

        let client = build_app_http_client(&settings).expect("启用代理时 HTTP client 应创建成功");

        assert_eq!(client.proxy(), Some(&expected));
    }

    #[test]
    fn global_proxy_settings_validate_required_fields() {
        let settings = GlobalProxySettings {
            enabled: true,
            proxy_type: ProxyType::Https,
            host: String::new(),
            port: 0,
            username: String::new(),
            password: String::new(),
        };

        let err = settings.validate().expect_err("缺少主机和端口时应校验失败");

        assert!(err.contains("主机"));
    }

    #[test]
    fn personal_sync_backend_options_include_all_backends() {
        let options = personal_sync_backend_options();

        // 逐项精确比对（含顺序）：下拉里可选的后端必须与 `PersonalSyncBackendKind`
        // 一一对应，新增后端时这里要同步补一行，否则 CI 会拦下来。
        assert_eq!(
            vec![
                ("folder".into(), t!("Settings.Sync.Backend.folder").into()),
                ("git".into(), t!("Settings.Sync.Backend.git").into()),
                ("webdav".into(), t!("Settings.Sync.Backend.webdav").into()),
            ],
            options
        );
    }

    #[test]
    fn personal_sync_status_label_maps_git_auth_required() {
        assert_eq!(
            t!("Settings.Sync.Status.git_auth_required").to_string(),
            personal_sync_status_label(&SyncStoreHealth::GitAuthRequired)
        );
    }

    #[test]
    fn personal_sync_status_view_model_shows_syncing_feedback() {
        let view = personal_sync_status_view_model(&PersonalSyncRuntimeStatus::Syncing);

        assert_eq!(t!("Settings.Sync.Status.syncing").to_string(), view.label);
        assert_eq!(None, view.detail);
        assert!(view.syncing);
    }

    #[test]
    fn personal_sync_status_view_model_shows_failure_detail() {
        let view = personal_sync_status_view_model(&PersonalSyncRuntimeStatus::Failed {
            health: SyncStoreHealth::DirectoryUnavailable,
            message: "missing directory".to_string(),
        });

        assert_eq!(
            t!("Settings.Sync.Status.directory_unavailable").to_string(),
            view.label
        );
        assert_eq!(Some("missing directory".to_string()), view.detail);
        assert!(!view.syncing);
    }
}

/// GitHub 开源地址
pub(crate) const GITHUB_URL: &str = "https://github.com/feigeCode/navop";

/// 渲染关于页面
fn render_about_section(cx: &App) -> gpui::AnyElement {
    let version = env!("CARGO_PKG_VERSION");
    let muted = cx.theme().muted_foreground;

    let disclaimer_items: Vec<String> = (1..=5)
        .map(|i| {
            let key = format!("Settings.About.disclaimer_item_{}", i);
            let text = t!(&key).to_string();
            format!("{}. {}", i, text)
        })
        .collect();

    let data_safety_items: Vec<String> = (1..=3)
        .map(|i| {
            let key = format!("Settings.About.data_safety_item_{}", i);
            let text = t!(&key).to_string();
            format!("• {}", text)
        })
        .collect();

    // 版本信息：预发布构建挂个标签，用户一眼能看出自己装的是测试版。
    let mut version_row = h_flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .text_sm()
                .child(format!("{}: {}", t!("Settings.About.version"), version)),
        );
    if version.contains('-') {
        version_row = version_row.child(
            tag::Tag::warning()
                .small()
                .rounded_full()
                .child(t!("Settings.About.Update.channel_beta").to_string()),
        );
    }

    v_flex()
        .gap_4()
        .p_4()
        // 版本信息
        .child(version_row)
        // GitHub 开源地址
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_sm()
                        .child(format!("{}: ", t!("Settings.About.opensource_label"))),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().link)
                        .child(GITHUB_URL),
                )
                .child(Clipboard::new("about-copy-github-url").value(GITHUB_URL))
                .child(
                    Button::new("about-open-github")
                        .icon(IconName::ExternalLink)
                        .xsmall()
                        .ghost()
                        .on_click(|_: &ClickEvent, _, cx| {
                            cx.open_url(GITHUB_URL);
                        }),
                ),
        )
        // 免责声明
        .child(
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("Settings.About.disclaimer_title").to_string()),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(t!("Settings.About.disclaimer_status").to_string()),
                )
                .child(
                    v_flex().gap_1().pl_2().children(
                        disclaimer_items
                            .into_iter()
                            .map(|item| div().text_sm().text_color(muted).child(item)),
                    ),
                ),
        )
        // 数据与安全提示
        .child(
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t!("Settings.About.data_safety_title").to_string()),
                )
                .child(
                    v_flex().gap_1().pl_2().children(
                        data_safety_items
                            .into_iter()
                            .map(|item| div().text_sm().text_color(muted).child(item)),
                    ),
                ),
        )
        .into_any_element()
}

/// 「设置 → SFTP → 文件传输」：直连传输、目录合并/文件覆盖偏好与本地默认目录。
fn file_transfer_setting_group(defaults: &AppSettings) -> SettingGroup {
    SettingGroup::new()
        .title(t!("Settings.General.FileTransfer.group_title"))
        .item(
            SettingItem::new(
                t!("Settings.General.FileTransfer.direct_server_transfer"),
                SettingField::switch(
                    |cx: &App| AppSettings::global(cx).direct_server_transfer_enabled,
                    |value: bool, cx: &mut App| {
                        AppSettings::update_and_save(cx, |settings| {
                            settings.direct_server_transfer_enabled = value;
                        });
                    },
                )
                .default_value(defaults.direct_server_transfer_enabled),
            )
            .description(
                t!("Settings.General.FileTransfer.direct_server_transfer_desc").to_string(),
            ),
        )
        .item(
            SettingItem::new(
                t!("Settings.General.FileTransfer.prefer_merge_for_directories"),
                SettingField::switch(
                    |cx: &App| AppSettings::global(cx).transfer_prefer_merge_for_directories,
                    |value: bool, cx: &mut App| {
                        AppSettings::update_and_save(cx, |settings| {
                            settings.transfer_prefer_merge_for_directories = value;
                        });
                    },
                )
                .default_value(defaults.transfer_prefer_merge_for_directories),
            )
            .description(
                t!("Settings.General.FileTransfer.prefer_merge_for_directories_desc").to_string(),
            ),
        )
        .item(
            SettingItem::new(
                t!("Settings.General.FileTransfer.prefer_overwrite_for_files"),
                SettingField::switch(
                    |cx: &App| AppSettings::global(cx).transfer_prefer_overwrite_for_files,
                    |value: bool, cx: &mut App| {
                        AppSettings::update_and_save(cx, |settings| {
                            settings.transfer_prefer_overwrite_for_files = value;
                        });
                    },
                )
                .default_value(defaults.transfer_prefer_overwrite_for_files),
            )
            .description(
                t!("Settings.General.FileTransfer.prefer_overwrite_for_files_desc").to_string(),
            ),
        )
        .item(
            SettingItem::new(
                t!("Settings.General.FileTransfer.default_local_directory"),
                SettingField::input(
                    |cx: &App| {
                        SharedString::from(
                            AppSettings::global(cx)
                                .transfer_default_local_directory
                                .clone(),
                        )
                    },
                    |val: SharedString, cx: &mut App| {
                        let directory = val.trim().to_string();
                        AppSettings::update_and_save(cx, |settings| {
                            settings.transfer_default_local_directory = directory;
                        });
                    },
                )
                .default_value(SharedString::from(
                    defaults.transfer_default_local_directory.clone(),
                )),
            )
            .description(
                t!("Settings.General.FileTransfer.default_local_directory_desc").to_string(),
            ),
        )
}
