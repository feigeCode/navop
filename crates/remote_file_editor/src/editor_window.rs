use crate::diagnostics::{self, EditorTaskDetail, EditorTaskGuard, EditorTaskKind};
use crate::file_policy::{
    EditorMode, FilePolicy, decode_text_content, determine_file_policy_with_limit,
};
use crate::formatting::{FormatOutcome, format_document, validate_document};
use crate::language::load_language_for_path;
use crate::{
    CloseIntercept, RemoteMutationCallback, active_index_after_close, decide_close_intercept,
};
use gpui::{
    AnyWindowHandle, App, AppContext, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement, PromptLevel, Render, Styled, WeakEntity, Window,
    actions, div, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, Size, WindowExt,
    button::Button,
    h_flex,
    input::{Editor, EditorState, InputEvent},
    notification::Notification,
    tab::{Tab, TabBar},
    v_flex,
};
use notes::{NotesView, NotesViewEvent};
use one_core::{
    gpui_tokio::Tokio,
    keybindings::{action_id, rebind_keybindings, shortcuts_for},
    popup_window::{PopupWindowOptions, open_popup_window},
    window_close::set_window_close_handler,
};
use rust_i18n::t;
use sftp::{RemoteFileClient, SharedRemoteFileClient};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, Once, OnceLock};

actions!(
    remote_file_editor,
    [OpenSearch, OpenReplace, FormatDocument]
);

const REMOTE_FILE_EDITOR_CONTEXT: &str = "RemoteFileEditor";
#[cfg(target_os = "macos")]
const REMOTE_EDITOR_SEARCH_SHORTCUT: &str = "cmd-f";
#[cfg(not(target_os = "macos"))]
const REMOTE_EDITOR_SEARCH_SHORTCUT: &str = "ctrl-f";
#[cfg(target_os = "macos")]
const REMOTE_EDITOR_FORMAT_SHORTCUT: &str = "cmd-shift-f";
#[cfg(not(target_os = "macos"))]
const REMOTE_EDITOR_FORMAT_SHORTCUT: &str = "ctrl-shift-f";
#[cfg(target_os = "macos")]
const REMOTE_EDITOR_REPLACE_SHORTCUT: &str = "cmd-r";
#[cfg(not(target_os = "macos"))]
const REMOTE_EDITOR_REPLACE_SHORTCUT: &str = "ctrl-r";

static REMOTE_EDITOR_KEYBINDINGS_INIT: Once = Once::new();
static REMOTE_EDITOR_WINDOW: OnceLock<StdMutex<Option<RemoteEditorWindowRef>>> = OnceLock::new();

#[derive(Clone)]
struct RemoteEditorWindowRef {
    window: AnyWindowHandle,
    view: WeakEntity<RemoteFileEditorWindow>,
}

pub fn open_remote_file_editor<T: 'static>(
    remote_path: String,
    client: SharedRemoteFileClient,
    on_remote_changed: RemoteMutationCallback,
    cx: &mut Context<T>,
) {
    open_or_toggle_remote_file_editor(remote_path, client, on_remote_changed, false, cx);
}

/// 切换独立浮窗中的远程文件：若浮窗已打开且当前激活标签正是该文件则关闭该标签
///（最后一个标签时同步关闭浮窗），否则打开或聚焦该文件。
pub fn toggle_remote_file_editor<T: 'static>(
    remote_path: String,
    client: SharedRemoteFileClient,
    on_remote_changed: RemoteMutationCallback,
    cx: &mut Context<T>,
) {
    open_or_toggle_remote_file_editor(remote_path, client, on_remote_changed, true, cx);
}

fn open_or_toggle_remote_file_editor<T: 'static>(
    remote_path: String,
    client: SharedRemoteFileClient,
    on_remote_changed: RemoteMutationCallback,
    toggle_if_active: bool,
    cx: &mut Context<T>,
) {
    init_keybindings(cx);
    cx.spawn(async move |_this, cx| {
        let remote_path_for_log = remote_path.clone();
        let result = cx.update(|cx| {
            if open_in_existing_window(
                remote_path.clone(),
                client.clone(),
                on_remote_changed.clone(),
                toggle_if_active,
                cx,
            )? {
                return Ok(());
            }

            let title = editor_window_title(&remote_path);
            open_popup_window(
                PopupWindowOptions::new(title)
                    .size(960.0, 720.0)
                    .min_width(640.0)
                    .min_height(480.0)
                    .always_on_top(true),
                move |window, cx| {
                    let view = cx.new(|cx| {
                        RemoteFileEditorWindow::new(
                            remote_path,
                            client,
                            on_remote_changed,
                            window,
                            cx,
                        )
                    });
                    set_editor_window(RemoteEditorWindowRef {
                        window: window.window_handle(),
                        view: view.downgrade(),
                    });
                    register_window_close_handler(window.window_handle(), view.downgrade(), cx);
                    view
                },
                None,
                cx,
            );

            Ok::<_, anyhow::Error>(())
        });

        if let Err(error) = result {
            tracing::error!(path = %remote_path_for_log, ?error, "failed to open remote file editor");
        }
    })
    .detach();
}

fn open_in_existing_window(
    remote_path: String,
    client: SharedRemoteFileClient,
    on_remote_changed: RemoteMutationCallback,
    toggle_if_active: bool,
    cx: &mut App,
) -> anyhow::Result<bool> {
    let Some(editor_window) = current_editor_window() else {
        return Ok(false);
    };

    let result = cx.update_window(editor_window.window, |_, window, cx| {
        editor_window
            .view
            .update(cx, |this, cx| {
                if toggle_if_active {
                    let opened =
                        this.toggle_file(remote_path, client, on_remote_changed, window, cx);
                    if opened {
                        window.activate_window();
                    }
                } else {
                    window.activate_window();
                    this.open_or_focus_tab(remote_path, client, on_remote_changed, window, cx);
                }
            })
            .is_ok()
    });

    match result {
        Ok(true) => Ok(true),
        Ok(false) | Err(_) => {
            clear_editor_window();
            Ok(false)
        }
    }
}

fn editor_window_slot() -> &'static StdMutex<Option<RemoteEditorWindowRef>> {
    REMOTE_EDITOR_WINDOW.get_or_init(|| StdMutex::new(None))
}

fn current_editor_window() -> Option<RemoteEditorWindowRef> {
    editor_window_slot().lock().ok()?.clone()
}

fn set_editor_window(window: RemoteEditorWindowRef) {
    if let Ok(mut slot) = editor_window_slot().lock() {
        *slot = Some(window);
    }
}

fn clear_editor_window() {
    if let Ok(mut slot) = editor_window_slot().lock() {
        *slot = None;
    }
}

fn register_window_close_handler(
    window_handle: AnyWindowHandle,
    view: WeakEntity<RemoteFileEditorWindow>,
    cx: &mut App,
) {
    set_window_close_handler(
        window_handle,
        move |window_handle, cx| request_editor_window_close(window_handle, view.clone(), cx),
        cx,
    );
}

fn request_editor_window_close(
    window_handle: AnyWindowHandle,
    view: WeakEntity<RemoteFileEditorWindow>,
    cx: &mut App,
) {
    cx.defer(move |cx| {
        let result = window_handle.update(cx, |_, window, cx| {
            if view
                .update(cx, |this, cx| this.request_close_window(window, cx))
                .is_err()
            {
                clear_editor_window();
                window.remove_window();
            }
        });
        if result.is_err() {
            clear_editor_window();
        }
    });
}

fn init_keybindings(cx: &mut App) {
    REMOTE_EDITOR_KEYBINDINGS_INIT.call_once(|| {
        cx.bind_keys(init_keybinding_items(cx));
    });
}

pub fn refresh_keybindings(cx: &mut App) {
    cx.bind_keys(refreshable_keybindings(cx));
}

fn init_keybinding_items(cx: &App) -> Vec<KeyBinding> {
    let mut keybindings = Vec::new();
    keybindings.extend(
        shortcuts_for(cx, action_id::REMOTE_EDITOR_SEARCH, &[search_shortcut()])
            .into_iter()
            .map(|key| {
                one_core::keybindings::load_dynamic_keybinding(
                    &key,
                    OpenSearch,
                    Some(REMOTE_FILE_EDITOR_CONTEXT),
                    cx,
                )
            }),
    );
    keybindings.extend(
        shortcuts_for(cx, action_id::REMOTE_EDITOR_REPLACE, &[replace_shortcut()])
            .into_iter()
            .map(|key| {
                one_core::keybindings::load_dynamic_keybinding(
                    &key,
                    OpenReplace,
                    Some(REMOTE_FILE_EDITOR_CONTEXT),
                    cx,
                )
            }),
    );
    keybindings.extend(
        shortcuts_for(cx, action_id::REMOTE_EDITOR_FORMAT, &[format_shortcut()])
            .into_iter()
            .map(|key| {
                one_core::keybindings::load_dynamic_keybinding(
                    &key,
                    FormatDocument,
                    Some(REMOTE_FILE_EDITOR_CONTEXT),
                    cx,
                )
            }),
    );
    keybindings
}

fn refreshable_keybindings(cx: &App) -> Vec<KeyBinding> {
    let mut keybindings = Vec::new();
    keybindings.extend(rebind_keybindings(
        cx,
        action_id::REMOTE_EDITOR_SEARCH,
        &[search_shortcut()],
        Some(REMOTE_FILE_EDITOR_CONTEXT),
        OpenSearch,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        action_id::REMOTE_EDITOR_REPLACE,
        &[replace_shortcut()],
        Some(REMOTE_FILE_EDITOR_CONTEXT),
        OpenReplace,
    ));
    keybindings.extend(rebind_keybindings(
        cx,
        action_id::REMOTE_EDITOR_FORMAT,
        &[format_shortcut()],
        Some(REMOTE_FILE_EDITOR_CONTEXT),
        FormatDocument,
    ));
    keybindings
}

fn search_shortcut() -> &'static str {
    REMOTE_EDITOR_SEARCH_SHORTCUT
}

fn replace_shortcut() -> &'static str {
    REMOTE_EDITOR_REPLACE_SHORTCUT
}

fn format_shortcut() -> &'static str {
    REMOTE_EDITOR_FORMAT_SHORTCUT
}

fn editor_window_title(remote_path: &str) -> String {
    t!(
        "RemoteFileEditor.title",
        name = display_name_from_path(remote_path)
    )
    .to_string()
}

struct LoadedFile {
    text: String,
    policy: FilePolicy,
    file_size: usize,
    language: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingCloseAction {
    Window,
    Tab(u64),
}

struct RemoteEditorTab {
    id: u64,
    client: SharedRemoteFileClient,
    remote_path: String,
    display_name: String,
    editor: Option<Entity<EditorState>>,
    /// 远程 `.md` 文件复用本地同款 `NotesView` 渲染编辑，内容落到 `markdown_temp_path`，
    /// 保存时自动通过 SFTP 写回远端。
    markdown: Option<Entity<NotesView>>,
    markdown_temp_path: Option<PathBuf>,
    close_after_markdown_save: bool,
    subscriptions: Vec<gpui::Subscription>,
    saved_text: String,
    file_size: usize,
    policy: FilePolicy,
    loading: bool,
    saving: bool,
    save_parse_warning: Option<String>,
    soft_wrap: bool,
    status_message: String,
    load_error: Option<String>,
    on_remote_changed: RemoteMutationCallback,
}

impl Drop for RemoteEditorTab {
    fn drop(&mut self) {
        if let Some(path) = self.markdown_temp_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl RemoteEditorTab {
    fn new(
        id: u64,
        remote_path: String,
        client: SharedRemoteFileClient,
        on_remote_changed: RemoteMutationCallback,
    ) -> Self {
        Self {
            id,
            client,
            display_name: display_name_from_path(&remote_path),
            remote_path,
            editor: None,
            markdown: None,
            markdown_temp_path: None,
            close_after_markdown_save: false,
            subscriptions: Vec::new(),
            saved_text: String::new(),
            file_size: 0,
            policy: FilePolicy {
                mode: EditorMode::Code,
                is_large_file: false,
            },
            loading: true,
            saving: false,
            save_parse_warning: None,
            soft_wrap: false,
            status_message: t!("RemoteFileEditor.status.loading").to_string(),
            load_error: None,
            on_remote_changed,
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        if let Some(markdown) = self.markdown.as_ref() {
            return markdown.read(cx).has_unsaved_changes(cx);
        }
        self.editor
            .as_ref()
            .map(|editor| editor.read(cx).text() != self.saved_text.as_str())
            .unwrap_or(false)
    }

    fn policy_label(&self) -> String {
        if self.markdown.is_some() {
            return "Markdown".to_string();
        }
        match self.policy.mode {
            EditorMode::Code => t!("RemoteFileEditor.policy.code").to_string(),
            EditorMode::PlainText => t!("RemoteFileEditor.policy.plain_text").to_string(),
        }
    }
}

fn is_markdown_remote_path(remote_path: &str) -> bool {
    std::path::Path::new(remote_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

fn write_markdown_temp_file(tab_id: u64, remote_path: &str, text: &str) -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir().join("navop-remote-markdown");
    std::fs::create_dir_all(&dir)?;
    let safe_name = display_name_from_path(remote_path)
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    let file_name = if safe_name.to_ascii_lowercase().ends_with(".md") {
        format!("{}-{tab_id}-{safe_name}", std::process::id())
    } else {
        format!("{}-{tab_id}-{safe_name}.md", std::process::id())
    };
    let path = dir.join(file_name);
    std::fs::write(&path, text)?;
    Ok(path)
}

#[derive(Clone, Debug)]
pub enum RemoteFileEditorEvent {
    /// 文件编辑内容是否可见；嵌入式终端页签激活时为 `false`，文件仍可保持打开。
    VisibilityChanged(bool),
}

pub struct RemoteFileEditorWindow {
    tabs: Vec<RemoteEditorTab>,
    active_tab: usize,
    /// 仅嵌入式实例使用：显示终端页签，但保留 `active_tab` 指向的文件及全部编辑状态。
    terminal_active: bool,
    close_prompt_open: bool,
    pending_close_action: Option<PendingCloseAction>,
    close_window_after_saves: bool,
    next_tab_id: u64,
    prompt_generation: u64,
    /// `true` 表示以嵌入视图挂载在终端标签页中心区域；`false` 表示独立浮窗。
    embedded: bool,
}

impl EventEmitter<RemoteFileEditorEvent> for RemoteFileEditorWindow {}

/// Releases the per-view and per-tab gauges at the true end of the view's
/// lifetime — including every tab still open when the window is removed
/// without ever going through [`RemoteFileEditorWindow::close_clean_tab`].
impl Drop for RemoteFileEditorWindow {
    fn drop(&mut self) {
        let _ = diagnostics::record_editor_view_released_with_tabs(self.tabs.len());
    }
}

impl RemoteFileEditorWindow {
    /// 创建一个可嵌入终端标签页中心区域的远程文件编辑器实例。
    pub fn new_embedded(cx: &mut Context<Self>) -> Self {
        init_keybindings(cx);
        diagnostics::record_editor_view_created();
        Self {
            tabs: Vec::new(),
            active_tab: 0,
            terminal_active: false,
            close_prompt_open: false,
            pending_close_action: None,
            close_window_after_saves: false,
            next_tab_id: 1,
            prompt_generation: 0,
            embedded: true,
        }
    }

    pub fn has_open_tabs(&self) -> bool {
        !self.tabs.is_empty()
    }

    pub fn is_terminal_active(&self) -> bool {
        self.embedded && self.terminal_active
    }

    fn selected_tab_index(&self) -> usize {
        if !self.embedded {
            return self.active_tab;
        }
        if self.terminal_active {
            0
        } else {
            self.active_tab + 1
        }
    }

    /// 嵌入式切换文件：若当前激活标签正是该文件则关闭它（脏文件弹出未保存提示），
    /// 否则打开或聚焦该文件。返回 `true` 表示打开/聚焦，`false` 表示发起了关闭。
    pub fn toggle_file(
        &mut self,
        remote_path: String,
        client: SharedRemoteFileClient,
        on_remote_changed: RemoteMutationCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_terminal_active()
            && self.active_tab().is_some_and(|tab| {
                tab.remote_path == remote_path && Arc::ptr_eq(&tab.client, &client)
            })
        {
            self.request_close_tab(self.active_tab, window, cx);
            return false;
        }
        let was_empty = self.tabs.is_empty();
        let was_terminal_active = self.is_terminal_active();
        self.open_or_focus_tab(remote_path, client, on_remote_changed, window, cx);
        if (was_empty || was_terminal_active) && !self.tabs.is_empty() {
            cx.emit(RemoteFileEditorEvent::VisibilityChanged(true));
        }
        true
    }

    fn new(
        remote_path: String,
        client: SharedRemoteFileClient,
        on_remote_changed: RemoteMutationCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            tabs: Vec::new(),
            active_tab: 0,
            terminal_active: false,
            close_prompt_open: false,
            pending_close_action: None,
            close_window_after_saves: false,
            next_tab_id: 1,
            prompt_generation: 0,
            embedded: false,
        };
        diagnostics::record_editor_view_created();
        this.register_close_guard(window, cx);
        this.open_or_focus_tab(remote_path, client, on_remote_changed, window, cx);
        this
    }

    fn register_close_guard(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            view.update(cx, |this, cx| this.handle_window_should_close(window, cx))
                .unwrap_or(true)
        });
    }

    fn open_or_focus_tab(
        &mut self,
        remote_path: String,
        client: SharedRemoteFileClient,
        on_remote_changed: RemoteMutationCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_index = self
            .tabs
            .iter()
            .position(|tab| tab.remote_path == remote_path && Arc::ptr_eq(&tab.client, &client))
            .unwrap_or(self.tabs.len());
        self.terminal_active = false;
        if active_index == self.tabs.len() {
            let tab_id = self.next_tab_id;
            self.next_tab_id += 1;
            self.tabs.push(RemoteEditorTab::new(
                tab_id,
                remote_path,
                client,
                on_remote_changed,
            ));
            diagnostics::record_editor_tab_created();
            self.active_tab = active_index;
            self.reload_tab(active_index, window, cx);
        } else {
            self.active_tab = active_index;
            self.tabs[active_index].on_remote_changed = on_remote_changed;
            self.focus_editor(window, cx);
            cx.notify();
        }
        self.update_window_title(window);
    }

    fn tab_index_by_identity(&self, tab_id: u64, remote_path: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.id == tab_id && tab.remote_path == remote_path)
    }

    fn active_tab(&self) -> Option<&RemoteEditorTab> {
        self.tabs.get(self.active_tab)
    }

    fn active_tab_mut(&mut self) -> Option<&mut RemoteEditorTab> {
        self.tabs.get_mut(self.active_tab)
    }

    fn update_window_title(&self, window: &mut Window) {
        if self.embedded {
            return;
        }
        if let Some(tab) = self.active_tab() {
            window.set_window_title(&editor_window_title(&tab.remote_path));
        }
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_tab(self.active_tab, window, cx);
    }

    fn reload_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };

        tab.loading = true;
        tab.load_error = None;
        tab.status_message = t!("RemoteFileEditor.status.loading").to_string();
        cx.notify();

        let tab_id = tab.id;
        let remote_path = tab.remote_path.clone();
        let task_remote_path = remote_path.clone();
        let client = tab.client.clone();
        let max_bytes = one_core::settings::AppSettings::current(cx)
            .remote_file_editor
            .max_file_size_bytes();
        let task = Tokio::spawn(cx, async move {
            let bytes = {
                let mut client = client.lock().await;
                client.read_file(&task_remote_path, max_bytes).await?
            };
            let file_size = bytes.len();
            let policy = determine_file_policy_with_limit(file_size, max_bytes)?;
            let text = decode_text_content(&bytes)?;
            let language = {
                let _parse_guard = EditorTaskGuard::begin(
                    EditorTaskKind::Parse,
                    tab_id,
                    EditorTaskDetail {
                        size_bytes: Some(file_size),
                        language: None,
                    },
                );
                load_language_for_path(&task_remote_path, policy.is_large_file)?
            };
            Ok::<_, anyhow::Error>(LoadedFile {
                text,
                policy,
                file_size,
                language,
            })
        });

        // A weak reference keeps a slow remote read from pinning the whole
        // editor window (and every tab it owns) after the user closed it, and
        // the load guard keeps the draining work visible in diagnostics.
        let view = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let _load_guard = EditorTaskGuard::begin(
                    EditorTaskKind::Load,
                    tab_id,
                    EditorTaskDetail::default(),
                );
                match task.await {
                    Ok(Ok(loaded)) => {
                        if view
                            .update_in(cx, |this, window, cx| {
                                this.apply_loaded_file(tab_id, &remote_path, loaded, window, cx);
                            })
                            .is_err()
                        {
                            diagnostics::log_task_result_discarded(EditorTaskKind::Load, tab_id);
                        }
                    }
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        if view
                            .update_in(cx, |this, window, cx| {
                                if this.apply_load_error(tab_id, &remote_path, message.clone(), cx)
                                {
                                    window.push_notification(Notification::error(message), cx);
                                }
                            })
                            .is_err()
                        {
                            diagnostics::log_task_result_discarded(EditorTaskKind::Load, tab_id);
                        }
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if view
                            .update_in(cx, |this, window, cx| {
                                if this.apply_load_error(tab_id, &remote_path, message.clone(), cx)
                                {
                                    window.push_notification(Notification::error(message), cx);
                                }
                            })
                            .is_err()
                        {
                            diagnostics::log_task_result_discarded(EditorTaskKind::Load, tab_id);
                        }
                    }
                }
            })
            .detach();
    }

    fn apply_loaded_file(
        &mut self,
        tab_id: u64,
        remote_path: &str,
        loaded: LoadedFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tab_index_by_identity(tab_id, remote_path) else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let LoadedFile {
            text,
            policy,
            file_size,
            language,
        } = loaded;

        tab.subscriptions.clear();
        if let Some(old_temp) = tab.markdown_temp_path.take() {
            let _ = std::fs::remove_file(old_temp);
        }

        if is_markdown_remote_path(remote_path) {
            match write_markdown_temp_file(tab_id, remote_path, &text) {
                Ok(temp_path) => {
                    let temp_for_view = temp_path.clone();
                    let markdown =
                        cx.new(|cx| NotesView::new_for_markdown_file(temp_for_view, window, cx));
                    let observe = cx.observe(&markdown, |_, _, cx| cx.notify());
                    let remote_path_owned = remote_path.to_string();
                    let saved_sub = cx.subscribe_in(
                        &markdown,
                        window,
                        move |this, _, event: &NotesViewEvent, window, cx| {
                            let NotesViewEvent::FileSaved(saved_path) = event;
                            let close_after = this
                                .tab_index_by_identity(tab_id, &remote_path_owned)
                                .and_then(|idx| this.tabs.get_mut(idx))
                                .map(|tab| std::mem::take(&mut tab.close_after_markdown_save))
                                .unwrap_or(false);
                            this.upload_markdown_temp_file(
                                tab_id,
                                &remote_path_owned,
                                saved_path.clone(),
                                close_after,
                                window,
                                cx,
                            );
                        },
                    );
                    tab.subscriptions.push(observe);
                    tab.subscriptions.push(saved_sub);
                    if index == self.active_tab && !self.terminal_active {
                        markdown.update(cx, |view, cx| view.focus_active_editor(window, cx));
                    }
                    tab.editor = None;
                    tab.markdown = Some(markdown);
                    tab.markdown_temp_path = Some(temp_path);
                    tab.saved_text = text;
                    tab.file_size = file_size;
                    tab.policy = policy;
                    tab.loading = false;
                    tab.saving = false;
                    tab.load_error = None;
                    tab.status_message = t!("RemoteFileEditor.status.loaded").to_string();
                    cx.notify();
                    return;
                }
                Err(error) => {
                    tracing::warn!(path = %remote_path, ?error, "failed to stage remote markdown temp file; falling back to code editor");
                }
            }
        }

        let initial_text = text.clone();
        let soft_wrap = tab.soft_wrap;
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .searchable(true)
                .soft_wrap(soft_wrap);
            state.set_value(initial_text, window, cx);
            state
        });

        tab.subscriptions.push(
            cx.subscribe(&editor, |_this, _input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        if index == self.active_tab && !self.terminal_active {
            editor.update(cx, |state: &mut EditorState, cx| {
                state.focus(window, cx);
            });
        }

        tab.markdown = None;
        tab.editor = Some(editor);
        tab.saved_text = text;
        tab.file_size = file_size;
        tab.policy = policy;
        tab.loading = false;
        tab.saving = false;
        tab.load_error = None;
        tab.status_message = if policy.is_large_file {
            t!("RemoteFileEditor.status.loaded_plain_text").to_string()
        } else {
            t!("RemoteFileEditor.status.loaded").to_string()
        };
        cx.notify();
    }

    fn apply_load_error(
        &mut self,
        tab_id: u64,
        remote_path: &str,
        message: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.tab_index_by_identity(tab_id, remote_path) else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        tab.loading = false;
        tab.load_error = Some(message);
        tab.status_message = t!("RemoteFileEditor.status.load_failed").to_string();
        cx.notify();
        true
    }

    fn save(&mut self, close_after_save: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.save_tab(self.active_tab, close_after_save, window, cx);
    }

    fn save_tab(
        &mut self,
        index: usize,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if let Some(markdown) = tab.markdown.clone() {
            if tab.saving {
                return;
            }
            if markdown.read(cx).has_unsaved_changes(cx) {
                tab.close_after_markdown_save = close_after_save;
                markdown.update(cx, |view, cx| view.save_active_markdown(window, cx));
            } else if close_after_save {
                self.close_clean_tab(index, window, cx);
            }
            return;
        }
        let Some(editor) = tab.editor.clone() else {
            if close_after_save {
                self.close_clean_tab(index, window, cx);
            }
            return;
        };

        if tab.saving {
            return;
        }

        let text = editor.read(cx).text().to_string();
        // 保存前对 JSON/YAML 做一次校验：语法错误只提示、不阻断保存，
        // 避免用户因为没注意到的缩进问题丢改动（issue #621）。
        let parse_warning = match validate_document(&tab.remote_path, &text) {
            Some(Err(error)) => Some(
                match (error.line, error.column) {
                    (Some(line), Some(column)) => t!(
                        "RemoteFileEditor.notification.saved_with_parse_error_at",
                        line = line,
                        column = column,
                        message = error.message
                    ),
                    _ => t!(
                        "RemoteFileEditor.notification.saved_with_parse_error",
                        message = error.message
                    ),
                }
                .to_string(),
            ),
            _ => None,
        };
        tab.saving = true;
        tab.save_parse_warning = parse_warning;
        tab.status_message = t!("RemoteFileEditor.status.saving").to_string();
        cx.notify();

        let tab_id = tab.id;
        let remote_path = tab.remote_path.clone();
        let task_remote_path = remote_path.clone();
        let client = tab.client.clone();
        let save_bytes = text.len();
        let task = Tokio::spawn(cx, async move {
            let mut client = client.lock().await;
            client
                .write_file(&task_remote_path, text.as_bytes())
                .await?;
            Ok::<_, anyhow::Error>(text)
        });

        // The write itself still runs to completion after the window is gone;
        // only the UI update turns into a no-op. The weak reference stops the
        // detached task from pinning the closed window while it drains, and the
        // save guard keeps the in-flight write observable in diagnostics.
        let view = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let _save_guard = EditorTaskGuard::begin(
                    EditorTaskKind::Save,
                    tab_id,
                    EditorTaskDetail {
                        size_bytes: Some(save_bytes),
                        language: None,
                    },
                );
                match task.await {
                    Ok(Ok(saved_text)) => {
                        if view
                            .update_in(cx, |this, window, cx| {
                                this.apply_saved_file(
                                    tab_id,
                                    &remote_path,
                                    saved_text,
                                    close_after_save,
                                    window,
                                    cx,
                                );
                            })
                            .is_err()
                        {
                            diagnostics::log_task_result_discarded(EditorTaskKind::Save, tab_id);
                        }
                    }
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        if view
                            .update_in(cx, |this, window, cx| {
                                if this.apply_save_error(tab_id, &remote_path, message.clone(), cx)
                                {
                                    window.push_notification(Notification::error(message), cx);
                                }
                            })
                            .is_err()
                        {
                            diagnostics::log_task_result_discarded(EditorTaskKind::Save, tab_id);
                        }
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if view
                            .update_in(cx, |this, window, cx| {
                                if this.apply_save_error(tab_id, &remote_path, message.clone(), cx)
                                {
                                    window.push_notification(Notification::error(message), cx);
                                }
                            })
                            .is_err()
                        {
                            diagnostics::log_task_result_discarded(EditorTaskKind::Save, tab_id);
                        }
                    }
                }
            })
            .detach();
    }

    fn upload_markdown_temp_file(
        &mut self,
        tab_id: u64,
        remote_path: &str,
        temp_path: PathBuf,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tab_index_by_identity(tab_id, remote_path) else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.saving {
            return;
        }
        let text = match std::fs::read_to_string(&temp_path) {
            Ok(text) => text,
            Err(error) => {
                let message = error.to_string();
                self.apply_save_error(tab_id, remote_path, message.clone(), cx);
                window.push_notification(Notification::error(message), cx);
                return;
            }
        };
        tab.saving = true;
        tab.save_parse_warning = None;
        tab.status_message = t!("RemoteFileEditor.status.saving").to_string();
        cx.notify();

        let remote_path = remote_path.to_string();
        let task_remote_path = remote_path.clone();
        let client = tab.client.clone();
        let save_bytes = text.len();
        let task = Tokio::spawn(cx, async move {
            let mut client = client.lock().await;
            client
                .write_file(&task_remote_path, text.as_bytes())
                .await?;
            Ok::<_, anyhow::Error>(text)
        });

        let view = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let _save_guard = EditorTaskGuard::begin(
                    EditorTaskKind::Save,
                    tab_id,
                    EditorTaskDetail {
                        size_bytes: Some(save_bytes),
                        language: None,
                    },
                );
                match task.await {
                    Ok(Ok(saved_text)) => {
                        let _ = view.update_in(cx, |this, window, cx| {
                            this.apply_saved_file(
                                tab_id,
                                &remote_path,
                                saved_text,
                                close_after_save,
                                window,
                                cx,
                            );
                        });
                    }
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        let _ = view.update_in(cx, |this, window, cx| {
                            if this.apply_save_error(tab_id, &remote_path, message.clone(), cx) {
                                window.push_notification(Notification::error(message), cx);
                            }
                        });
                    }
                    Err(error) => {
                        let message = error.to_string();
                        let _ = view.update_in(cx, |this, window, cx| {
                            if this.apply_save_error(tab_id, &remote_path, message.clone(), cx) {
                                window.push_notification(Notification::error(message), cx);
                            }
                        });
                    }
                }
            })
            .detach();
    }

    fn apply_saved_file(
        &mut self,
        tab_id: u64,
        remote_path: &str,
        saved_text: String,
        close_after_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tab_index_by_identity(tab_id, remote_path) else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        tab.saved_text = saved_text;
        tab.file_size = tab.saved_text.len();
        tab.saving = false;
        let parse_warning = tab.save_parse_warning.take();
        tab.status_message = t!("RemoteFileEditor.status.saved").to_string();
        let on_remote_changed = tab.on_remote_changed.clone();
        let closes_window = self.close_window_after_saves && !self.has_dirty_tabs(cx);

        if let Some(message) = parse_warning {
            window.push_notification(Notification::warning(message), cx);
        } else if !close_after_save && !closes_window {
            window.push_notification(
                Notification::success(t!("RemoteFileEditor.notification.saved").to_string()),
                cx,
            );
        }

        if closes_window {
            self.close_window_after_saves = false;
            self.finish_window_close(window, cx);
        } else if close_after_save {
            self.close_clean_tab(index, window, cx);
        } else {
            cx.notify();
        }
        on_remote_changed.notify(cx);
    }

    fn apply_save_error(
        &mut self,
        tab_id: u64,
        remote_path: &str,
        _message: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.tab_index_by_identity(tab_id, remote_path) else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        tab.saving = false;
        tab.save_parse_warning = None;
        tab.status_message = t!("RemoteFileEditor.status.save_failed").to_string();
        self.close_window_after_saves = false;
        cx.notify();
        true
    }

    /// Return whether the native/GPUI close may proceed. Keeping the registry
    /// and the GPUI window alive also keeps AppKit's NSWindow out of dealloc.
    fn prepare_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match crate::editor_window_visibility::hide_for_reuse(window) {
            Ok(true) => {
                window.blur(cx);
                window.clear_notifications(cx);
                self.reset_for_reuse();
                diagnostics::log_snapshot("editor_window_hidden");
                cx.notify();
                false
            }
            Ok(false) => {
                clear_editor_window();
                true
            }
            Err(error) => {
                // 受保护模式下**不把「隐藏失败」当成「销毁」**：这条销毁同样会经过 AppKit
                // 的关闭流程，正是要规避的那条路径。窗口与它的会话保持原样，返回 `false`
                // 让调用方不要 `remove_window()`；也不清编辑器窗口登记 —— 窗口还活着，
                // 下一次打开仍然复用它。
                tracing::error!(
                    ?error,
                    "failed to hide the remote editor; keeping it alive instead of destroying it"
                );
                false
            }
        }
    }

    fn finish_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.embedded {
            self.active_tab = 0;
            self.terminal_active = false;
            cx.emit(RemoteFileEditorEvent::VisibilityChanged(false));
            cx.notify();
            return;
        }
        if self.prepare_window_close(window, cx) {
            window.remove_window();
        }
    }

    fn reset_for_reuse(&mut self) {
        for _ in &self.tabs {
            diagnostics::record_editor_tab_dropped();
        }
        self.tabs.clear();
        self.active_tab = 0;
        self.terminal_active = false;
        self.close_prompt_open = false;
        self.pending_close_action = None;
        self.close_window_after_saves = false;
        self.prompt_generation += 1;
        // Do NOT reset next_tab_id: late I/O from a discarded tab must never
        // match a newly opened tab, even when its remote path is identical.
    }

    fn handle_window_should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.close_prompt_open {
            return false;
        }
        match decide_close_intercept(self.has_dirty_tabs(cx), self.close_prompt_open) {
            CloseIntercept::Allow => self.prepare_window_close(window, cx),
            CloseIntercept::Ignore => false,
            CloseIntercept::Prompt => {
                if let Some(index) = self.first_dirty_tab(cx) {
                    self.active_tab = index;
                    self.update_window_title(window);
                    self.focus_editor(window, cx);
                }
                self.show_unsaved_changes_prompt(PendingCloseAction::Window, window, cx);
                false
            }
        }
    }

    fn request_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.handle_window_should_close(window, cx) {
            window.remove_window();
        }
    }

    fn request_close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_close_tab(self.active_tab, window, cx);
    }

    fn request_close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }

        match decide_close_intercept(self.is_tab_dirty(index, cx), self.close_prompt_open) {
            CloseIntercept::Allow => self.close_clean_tab(index, window, cx),
            CloseIntercept::Ignore => {}
            CloseIntercept::Prompt => {
                self.show_unsaved_changes_prompt(
                    PendingCloseAction::Tab(self.tabs[index].id),
                    window,
                    cx,
                );
            }
        }
    }

    fn close_clean_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }

        let next_active = active_index_after_close(self.active_tab, index, self.tabs.len());
        self.tabs.remove(index);
        diagnostics::record_editor_tab_dropped();
        if let Some(next_active) = next_active {
            self.active_tab = next_active;
            self.update_window_title(window);
            self.focus_editor(window, cx);
            cx.notify();
        } else {
            self.finish_window_close(window, cx);
        }
    }

    fn discard_close_action(
        &mut self,
        action: PendingCloseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PendingCloseAction::Window => self.finish_window_close(window, cx),
            PendingCloseAction::Tab(id) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.close_clean_tab(index, window, cx);
                }
            }
        }
    }

    fn save_close_action(
        &mut self,
        action: PendingCloseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PendingCloseAction::Window => self.save_dirty_tabs_and_close_window(window, cx),
            PendingCloseAction::Tab(id) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.save_tab(index, true, window, cx);
                }
            }
        }
    }

    fn save_dirty_tabs_and_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dirty_indexes = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(index, tab)| tab.is_dirty(cx).then_some(index))
            .collect::<Vec<_>>();

        if dirty_indexes.is_empty() {
            self.finish_window_close(window, cx);
            return;
        }

        self.close_window_after_saves = true;
        for index in dirty_indexes {
            self.save_tab(index, false, window, cx);
        }
    }

    fn show_unsaved_changes_prompt(
        &mut self,
        action: PendingCloseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_prompt_open = true;
        self.pending_close_action = Some(action);
        self.prompt_generation += 1;
        let prompt_generation = self.prompt_generation;
        let prompt_title = t!("RemoteFileEditor.prompt.unsaved_title").to_string();
        let prompt_message = t!("RemoteFileEditor.prompt.unsaved_message").to_string();
        let save_label = t!("RemoteFileEditor.action.save").to_string();
        let discard_label = t!("RemoteFileEditor.action.discard").to_string();
        let cancel_label = t!("RemoteFileEditor.action.cancel").to_string();
        let buttons = [
            save_label.as_str(),
            discard_label.as_str(),
            cancel_label.as_str(),
        ];
        let answer = window.prompt(
            PromptLevel::Warning,
            &prompt_title,
            Some(&prompt_message),
            &buttons,
            cx,
        );
        let window_handle = window.window_handle();

        cx.spawn(async move |this, cx| {
            let selection = answer.await.ok();
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.prompt_generation != prompt_generation {
                        return;
                    }
                    let action = this.pending_close_action.take();
                    this.close_prompt_open = false;
                    match (selection, action) {
                        (Some(0), Some(action)) => this.save_close_action(action, window, cx),
                        (Some(1), Some(action)) => this.discard_close_action(action, window, cx),
                        _ => {}
                    }
                });
            });
        })
        .detach();
    }

    fn trigger_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_tab().and_then(|tab| tab.editor.as_ref()) else {
            return;
        };

        editor.update(cx, |state, cx| {
            state.focus(window, cx);
            state.open_search(false, cx);
        });
    }

    fn on_action_open_search(
        &mut self,
        _: &OpenSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_search(window, cx);
    }

    fn on_action_open_replace(
        &mut self,
        _: &OpenReplace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trigger_replace(window, cx);
    }

    fn on_action_format_document(
        &mut self,
        _: &FormatDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format_active_document(window, cx);
    }

    /// 按扩展名格式化当前页签的 JSON/YAML 文档（issue #621）。
    fn format_active_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.loading || tab.saving {
            return;
        }
        let Some(editor) = tab.editor.clone() else {
            return;
        };
        let file_name = tab.remote_path.clone();
        let text = editor.read(cx).text().to_string();
        let Some(result) = format_document(&file_name, &text) else {
            self.set_active_status(
                t!("RemoteFileEditor.status.format_unsupported").to_string(),
                cx,
            );
            return;
        };

        match result {
            Ok(FormatOutcome::Formatted(formatted)) => {
                editor.update(cx, |state, cx| {
                    state.set_value(formatted, window, cx);
                });
                self.set_active_status(t!("RemoteFileEditor.status.formatted").to_string(), cx);
            }
            Ok(FormatOutcome::Unchanged) => {
                self.set_active_status(
                    t!("RemoteFileEditor.status.format_unchanged").to_string(),
                    cx,
                );
            }
            Err(error) => {
                let message = match (error.line, error.column) {
                    (Some(line), Some(column)) => t!(
                        "RemoteFileEditor.status.format_failed_at",
                        line = line,
                        column = column,
                        message = error.message
                    )
                    .to_string(),
                    _ => t!(
                        "RemoteFileEditor.status.format_failed",
                        message = error.message
                    )
                    .to_string(),
                };
                self.set_active_status(message, cx);
            }
        }
    }

    fn set_active_status(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut() {
            tab.status_message = message;
            cx.notify();
        }
    }

    fn trigger_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_tab().and_then(|tab| tab.editor.as_ref()) else {
            return;
        };

        editor.update(cx, |state, cx| {
            state.focus(window, cx);
            state.open_search(true, cx);
        });
    }

    fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_terminal_active() {
            return;
        }
        if let Some(markdown) = self.active_tab().and_then(|tab| tab.markdown.as_ref()) {
            markdown.update(cx, |view, cx| view.focus_active_editor(window, cx));
            return;
        }
        let Some(editor) = self.active_tab().and_then(|tab| tab.editor.as_ref()) else {
            return;
        };

        editor.update(cx, |state, cx| {
            state.focus(window, cx);
        });
    }

    fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        tab.soft_wrap = !tab.soft_wrap;
        if let Some(editor) = tab.editor.as_ref() {
            editor.update(cx, |state, cx| {
                state.set_soft_wrap(tab.soft_wrap, window, cx);
            });
        }
        cx.notify();
    }

    fn switch_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab_count = self.tabs.len() + usize::from(self.embedded);
        if index >= tab_count || index == self.selected_tab_index() {
            return;
        }
        if self.embedded && index == 0 {
            self.terminal_active = true;
            cx.emit(RemoteFileEditorEvent::VisibilityChanged(false));
            cx.notify();
            return;
        }

        let was_terminal_active = self.is_terminal_active();
        self.active_tab = if self.embedded { index - 1 } else { index };
        self.terminal_active = false;
        self.update_window_title(window);
        self.focus_editor(window, cx);
        if was_terminal_active {
            cx.emit(RemoteFileEditorEvent::VisibilityChanged(true));
        }
        cx.notify();
    }

    fn is_tab_dirty(&self, index: usize, cx: &App) -> bool {
        self.tabs
            .get(index)
            .map(|tab| tab.is_dirty(cx))
            .unwrap_or(false)
    }

    fn has_dirty_tabs(&self, cx: &App) -> bool {
        self.tabs.iter().any(|tab| tab.is_dirty(cx))
    }

    fn first_dirty_tab(&self, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.is_dirty(cx))
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tab_bar = TabBar::new("remote-file-editor-tabs")
            .menu(true)
            .with_size(Size::Small)
            .underline()
            .selected_index(self.selected_tab_index())
            .on_click({
                let view = cx.entity().clone();
                move |index, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.switch_tab(*index, window, cx);
                    });
                }
            });

        if self.embedded {
            tab_bar = tab_bar.child(Tab::new().label(t!("RemoteFileEditor.tab.terminal")));
        }
        for (index, tab) in self.tabs.iter().enumerate() {
            let label = if tab.is_dirty(cx) {
                format!("* {}", tab.display_name)
            } else {
                tab.display_name.clone()
            };
            tab_bar = tab_bar.child(
                Tab::new().label(label).suffix(
                    Button::new(format!("remote-file-close-tab-{index}"))
                        .label("×")
                        .with_size(Size::XSmall)
                        .disabled(tab.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.request_close_tab(index, window, cx);
                        })),
                ),
            );
        }

        h_flex()
            .px_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(tab_bar)
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.active_tab();
        let dirty = tab.map(|tab| tab.is_dirty(cx)).unwrap_or(false);
        let has_content = tab
            .map(|tab| tab.editor.is_some() || tab.markdown.is_some())
            .unwrap_or(false);
        let is_markdown = tab.map(|tab| tab.markdown.is_some()).unwrap_or(false);
        let save_disabled = tab
            .map(|tab| tab.loading || tab.saving || !has_content)
            .unwrap_or(true);
        let code_only_disabled = tab
            .map(|tab| tab.loading || tab.saving || tab.editor.is_none() || is_markdown)
            .unwrap_or(true);
        let loading_or_saving = tab.map(|tab| tab.loading || tab.saving).unwrap_or(true);
        let soft_wrap = tab.map(|tab| tab.soft_wrap).unwrap_or(false);

        h_flex()
            .gap_2()
            .items_center()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().title_bar)
            .child(
                Button::new("remote-file-save")
                    .label(t!("RemoteFileEditor.action.save"))
                    .with_size(Size::Small)
                    .disabled(save_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save(false, window, cx);
                    })),
            )
            .child(
                Button::new("remote-file-format")
                    .label(t!("RemoteFileEditor.action.format"))
                    .with_size(Size::Small)
                    .disabled(code_only_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.format_active_document(window, cx);
                    })),
            )
            .child(
                Button::new("remote-file-search")
                    .label(t!("RemoteFileEditor.action.search"))
                    .with_size(Size::Small)
                    .disabled(code_only_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.trigger_search(window, cx);
                    })),
            )
            .child(
                Button::new("remote-file-replace")
                    .label(t!("RemoteFileEditor.action.replace"))
                    .with_size(Size::Small)
                    .disabled(code_only_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.trigger_replace(window, cx);
                    })),
            )
            .child(
                Button::new("remote-file-reload")
                    .label(t!("RemoteFileEditor.action.reload"))
                    .with_size(Size::Small)
                    .disabled(loading_or_saving)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.reload(window, cx);
                    })),
            )
            .child(
                Button::new("remote-file-soft-wrap")
                    .label(t!("RemoteFileEditor.action.soft_wrap"))
                    .selected(soft_wrap)
                    .with_size(Size::Small)
                    .disabled(code_only_disabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_soft_wrap(window, cx);
                    })),
            )
            .child(
                Button::new("remote-file-close-active-tab")
                    .label(t!("RemoteFileEditor.action.close_tab"))
                    .with_size(Size::Small)
                    .disabled(loading_or_saving || self.tabs.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.request_close_active_tab(window, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tab.map(RemoteEditorTab::policy_label).unwrap_or_default()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(if dirty {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(if dirty {
                        t!("RemoteFileEditor.state.modified")
                    } else {
                        t!("RemoteFileEditor.state.saved")
                    }),
            )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let remote_path = self
            .active_tab()
            .map(|tab| tab.remote_path.clone())
            .unwrap_or_default();
        let file_size = self
            .active_tab()
            .map(|tab| tab.file_size)
            .unwrap_or_default();
        let status_message = self
            .active_tab()
            .map(|tab| tab.status_message.clone())
            .unwrap_or_default();

        h_flex()
            .gap_2()
            .items_center()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(remote_path),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format_size(file_size)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(status_message),
            )
    }

    fn render_body(&self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tab) = self.active_tab() else {
            return v_flex().size_full().into_any_element();
        };

        if tab.loading {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(div().text_sm().child(t!("RemoteFileEditor.body.loading")))
                .into_any_element();
        }

        if let Some(error) = tab.load_error.as_ref() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .text_base()
                        .child(t!("RemoteFileEditor.body.unable_to_open")),
                )
                .child(
                    div()
                        .max_w(px(560.0))
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(error.clone()),
                )
                .into_any_element();
        }

        if let Some(markdown) = tab.markdown.as_ref() {
            return div()
                .size_full()
                .min_h_0()
                .min_w_0()
                .child(markdown.clone())
                .into_any_element();
        }

        match tab.editor.as_ref() {
            Some(editor) => v_flex()
                .size_full()
                .child(Editor::new(editor).size_full())
                .into_any_element(),
            None => v_flex().size_full().into_any_element(),
        }
    }
}

impl Render for RemoteFileEditorWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.is_terminal_active() {
            return v_flex()
                .debug_selector(|| "remote-file-editor-terminal-tabs".to_string())
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .child(self.render_tabs(cx))
                .into_any_element();
        }

        v_flex()
            .debug_selector(|| "remote-file-editor-content".to_string())
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .key_context(REMOTE_FILE_EDITOR_CONTEXT)
            .on_action(cx.listener(Self::on_action_open_search))
            .on_action(cx.listener(Self::on_action_open_replace))
            .on_action(cx.listener(Self::on_action_format_document))
            .child(self.render_tabs(cx))
            .child(self.render_toolbar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.render_body(window, cx)),
            )
            .child(self.render_status_bar(cx))
            .into_any_element()
    }
}

fn display_name_from_path(path: &str) -> String {
    path.rsplit('/')
        .find(|segment| !segment.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn format_size(size: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;

    if size >= MIB {
        format!("{:.1} MiB", size as f64 / MIB as f64)
    } else if size >= KIB {
        format!("{:.1} KiB", size as f64 / KIB as f64)
    } else {
        format!("{} B", size)
    }
}

#[cfg(test)]
#[path = "editor_window_reuse_tests.rs"]
mod reuse_tests;

#[cfg(test)]
#[path = "editor_window_embedded_tests.rs"]
mod embedded_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    const EXPECTED_SEARCH_SHORTCUT: &str = "cmd-f";
    #[cfg(not(target_os = "macos"))]
    const EXPECTED_SEARCH_SHORTCUT: &str = "ctrl-f";

    #[cfg(target_os = "macos")]
    const EXPECTED_REPLACE_SHORTCUT: &str = "cmd-r";
    #[cfg(not(target_os = "macos"))]
    const EXPECTED_REPLACE_SHORTCUT: &str = "ctrl-r";

    #[test]
    fn test_platform_shortcuts_match_editor_expectations() {
        assert_eq!(search_shortcut(), EXPECTED_SEARCH_SHORTCUT);
        assert_eq!(replace_shortcut(), EXPECTED_REPLACE_SHORTCUT);
    }

    #[test]
    fn display_name_ignores_trailing_slash() {
        assert_eq!(display_name_from_path("/tmp/example/"), "example");
    }

    #[test]
    fn format_size_uses_binary_units() {
        assert_eq!(format_size(42), "42 B");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1024 * 1024), "1.0 MiB");
    }
}
