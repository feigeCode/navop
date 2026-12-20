use crate::notes_notifications::notify_operation_error;
use crate::theme_provider::MarkdownEditorTheme;
use crate::{DocumentDescriptor, DocumentFormat, NodeKind, NotesStorage, TreeRow, TreeState};
use anyhow::{Context as _, bail};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Window,
};
use gpui_component::input::InputState;
use one_core::tab_container::TabContentEvent;
use rust_i18n::t;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(crate) enum NotesLoadState {
    NeedsLocation,
    Ready,
}

#[derive(Clone, Debug)]
pub enum NotesViewEvent {
    FileSaved(PathBuf),
}

pub struct NotesView {
    pub(crate) storage: Option<NotesStorage>,
    pub(crate) load_state: NotesLoadState,
    pub(crate) tree: TreeState,
    pub(crate) rows: Vec<TreeRow>,
    pub(crate) markdown_sessions: HashMap<String, crate::markdown_session::MarkdownSession>,
    pub(crate) active_document_id: Option<String>,
    pub(crate) current_directory: PathBuf,
    pub(crate) selected_sidebar_path: Option<PathBuf>,
    pub(crate) context_menu_path: Option<PathBuf>,
    pub(crate) notebook_name: SharedString,
    pub(crate) setup_path: Entity<InputState>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) standalone_markdown: bool,
    pub(crate) sidebar_collapsed: bool,
    /// 目录是否由应用外壳挂载；切换宿主不会重建笔记视图或文档状态。
    pub external_sidebar: bool,
    /// 外部目录的折叠请求交给应用外壳处理，避免同一条目录出现两个折叠状态。
    pub(crate) on_external_sidebar_toggle:
        Option<std::rc::Rc<dyn Fn(&gpui::Window, &mut gpui::App)>>,
    pub(crate) editor_theme: Option<MarkdownEditorTheme>,
    /// 应用主题（含窗口透明度）变化时刷新文档编辑器的宿主调色板。
    ///
    /// 显式 `editor_theme` 覆盖存在时由宿主自己推送，这里不抢方向盘。
    _theme_subscription: Subscription,
    /// Cached, collapsible document outline for the active Markdown document.
    pub(crate) outline: crate::markdown_outline::MarkdownOutlineState,
}

impl NotesView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self::base(
            "Notes".into(),
            NotesLoadState::NeedsLocation,
            false,
            None,
            window,
            cx,
        );
        let should_prompt = match view.initialize_configured_notes(window, cx) {
            Ok(configured) => !configured,
            Err(error) => {
                notify_operation_error(window, cx, error);
                true
            }
        };
        if should_prompt {
            crate::notes_setup::defer_location_dialog(view.setup_path.clone(), window, cx);
        }
        view
    }

    /// Opens an arbitrary Markdown file in-place without copying it into the Notes notebook.
    /// Both source-mode and WYSIWYG saves continue to target the supplied file path.
    pub fn new_for_markdown_file(
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = markdown_title(&path);
        let mut view = Self::base(title.into(), NotesLoadState::Ready, true, None, window, cx);
        view.open_standalone_markdown(path, true, window, cx);
        view
    }

    pub fn new_for_markdown_file_with_theme(
        path: PathBuf,
        theme: MarkdownEditorTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = markdown_title(&path);
        let mut view = Self::base(
            title.into(),
            NotesLoadState::Ready,
            true,
            Some(theme),
            window,
            cx,
        );
        view.open_standalone_markdown(path, true, window, cx);
        view
    }

    /// 嵌入式文件编辑器统一在文档挂到活动页签后聚焦，构造阶段不抢焦点。
    pub fn new_for_markdown_file_with_theme_without_focus(
        path: PathBuf,
        theme: MarkdownEditorTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = markdown_title(&path);
        let mut view = Self::base(
            title.into(),
            NotesLoadState::Ready,
            true,
            Some(theme),
            window,
            cx,
        );
        view.open_standalone_markdown(path, false, window, cx);
        view
    }

    fn open_standalone_markdown(
        &mut self,
        path: PathBuf,
        autofocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match standalone_markdown_descriptor(&path)
            .and_then(|descriptor| self.open_markdown_document(descriptor, autofocus, window, cx))
        {
            Ok(()) => {}
            Err(error) => notify_operation_error(window, cx, error),
        }
    }

    pub fn focus_active_editor(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document_id) = self.active_document_id.as_ref()
            && let Some(session) = self.markdown_sessions.get(document_id)
        {
            session.editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
            });
            return;
        }
    }

    fn base(
        notebook_name: SharedString,
        load_state: NotesLoadState,
        standalone_markdown: bool,
        editor_theme: Option<MarkdownEditorTheme>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_root = NotesStorage::default_root().unwrap_or_default();
        let initial_root = NotesStorage::configured_root().unwrap_or(default_root);
        let setup_path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("Notes.notebook_path_placeholder").to_string())
                .default_value(initial_root.to_string_lossy())
        });
        Self {
            storage: None,
            load_state,
            tree: TreeState::default(),
            rows: Vec::new(),
            markdown_sessions: HashMap::new(),
            active_document_id: None,
            current_directory: PathBuf::new(),
            selected_sidebar_path: None,
            context_menu_path: None,
            notebook_name,
            setup_path: setup_path.clone(),
            focus_handle: cx.focus_handle(),
            standalone_markdown,
            sidebar_collapsed: false,
            external_sidebar: false,
            on_external_sidebar_toggle: None,
            editor_theme,
            _theme_subscription: cx.observe_global::<gpui_component::Theme>(|this, cx| {
                if this.editor_theme.is_none() {
                    this.apply_editor_theme(cx);
                }
            }),
            outline: crate::markdown_outline::MarkdownOutlineState::default(),
        }
    }

    /// 只切换目录宿主，保留当前选中路径、Markdown 会话和折叠状态。
    pub fn set_external_sidebar(&mut self, external: bool) {
        self.external_sidebar = external;
    }

    /// 页面自己画目录（外壳不接管）时，收起状态仍由顶部开关统一存放。
    ///
    /// 收起后只留编辑区，目录树不会销毁，重新展开还是原来那棵树和选中项。
    pub fn set_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.sidebar_collapsed != collapsed {
            self.sidebar_collapsed = collapsed;
            cx.notify();
        }
    }

    pub fn set_external_sidebar_toggle_handler(
        &mut self,
        handler: Option<std::rc::Rc<dyn Fn(&gpui::Window, &mut gpui::App)>>,
    ) {
        self.on_external_sidebar_toggle = handler;
    }

    pub fn set_editor_theme(&mut self, theme: MarkdownEditorTheme, cx: &mut Context<Self>) {
        self.editor_theme = Some(theme);
        self.apply_editor_theme(cx);
    }

    /// 把当前生效的宿主调色板推给所有已打开的 Markdown 编辑器。
    ///
    /// 只替换 host services，不动文档内容、选区、历史和脏状态。
    fn apply_editor_theme(&mut self, cx: &mut Context<Self>) {
        let theme = self.resolved_editor_theme(cx);
        let host_services = markdown_editor::markdown_editor_host_services(
            crate::markdown_renderer::markdown_editor_theme(theme),
            crate::markdown_renderer::block_render_provider(cx),
        );
        let editors = self
            .markdown_sessions
            .values()
            .map(|session| session.editor.clone())
            .collect::<Vec<_>>();
        for editor in editors {
            let host_services = host_services.clone();
            editor.update(cx, |editor, cx| {
                editor.set_host_services(host_services, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn resolved_editor_theme(&self, cx: &App) -> MarkdownEditorTheme {
        self.editor_theme
            .clone()
            .unwrap_or_else(|| MarkdownEditorTheme::from_app(cx))
    }

    pub(crate) fn refresh_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let nodes = self.storage()?.scan_tree()?;
        self.rows = self.tree.project(&nodes);
        self.tree.select_fallback(&self.rows);
        if self.selected_sidebar_path.is_none() {
            self.selected_sidebar_path = self.tree.selected_document.clone();
        }
        self.storage()?.save_state(&self.tree.to_ui_state())?;
        if let Some(path) = self.tree.selected_document.clone() {
            self.open_document(&path, window, cx)?;
        } else {
            self.active_document_id = None;
        }
        Ok(())
    }

    pub(crate) fn open_document(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let descriptor = self.storage()?.descriptor(path)?;
        self.open_markdown_document(descriptor, true, window, cx)
    }

    pub(crate) fn select_row(
        &mut self,
        path: PathBuf,
        kind: NodeKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_sidebar_path = Some(path.clone());
        self.context_menu_path = None;
        let result = if kind == NodeKind::Directory {
            self.current_directory = path.clone();
            self.tree.toggle_directory(&path);
            self.refresh_tree(window, cx)
        } else {
            self.current_directory = path.parent().unwrap_or(Path::new("")).to_path_buf();
            self.tree.selected_document = Some(path.clone());
            self.open_document(&path, window, cx)
                .and_then(|_| self.storage()?.save_state(&self.tree.to_ui_state()))
        };
        if let Err(error) = result {
            notify_operation_error(window, cx, error);
        }
        cx.notify();
    }

    pub(crate) fn storage(&self) -> anyhow::Result<&NotesStorage> {
        self.storage
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("notes storage is unavailable"))
    }
}

fn markdown_title(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn standalone_markdown_descriptor(path: &Path) -> anyhow::Result<DocumentDescriptor> {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        bail!("unsupported Markdown file extension: {}", path.display());
    }
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("read Markdown metadata: {}", path.display()))?;
    if !metadata.is_file() {
        bail!("Markdown path is not a file: {}", path.display());
    }
    std::fs::read_to_string(path)
        .with_context(|| format!("read Markdown file as UTF-8: {}", path.display()))?;
    let file_name = path.file_name().context("Markdown file has no file name")?;
    Ok(DocumentDescriptor {
        document_id: uuid::Uuid::new_v4().to_string(),
        format: DocumentFormat::Markdown,
        relative_path: PathBuf::from(file_name),
        absolute_path: path.to_path_buf(),
    })
}

impl EventEmitter<TabContentEvent> for NotesView {}
impl EventEmitter<NotesViewEvent> for NotesView {}

impl Focusable for NotesView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod external_markdown_tests {
    use super::*;
    use crate::markdown_session::MarkdownSyncState;
    use gpui::{
        Bounds, InteractiveElement, IntoElement, ParentElement, Render, Styled, TestAppContext,
        VisualTestContext, WindowBounds, WindowOptions, div, px, size,
    };
    use gpui_component::{Root, h_flex};
    use one_core::tab_container::{TabContainer, TabItem};
    use std::time::Duration;

    struct NotesTabTestWindow {
        tabs: Entity<TabContainer>,
    }

    impl Render for NotesTabTestWindow {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            h_flex()
                .size_full()
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .debug_selector(|| "notes-test-sidebar".to_owned())
                        .w(px(64.0))
                        .h_full()
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .debug_selector(|| "notes-test-main-slot".to_owned())
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.tabs.clone()),
                )
        }
    }

    struct NotesExternalSidebarTestWindow {
        notes: Entity<NotesView>,
    }

    impl Render for NotesExternalSidebarTestWindow {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.notes.update(cx, |notes, cx| {
                div()
                    .size_full()
                    .child(notes.render_external_sidebar(px(260.), cx))
            })
        }
    }

    #[gpui::test]
    fn external_notes_sidebar_has_no_second_collapse_handle(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sidebar-toggle.md");
        std::fs::write(&path, "# Notes").unwrap();
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let notes = cx.new(|cx| NotesView::new_for_markdown_file(path, window, cx));
                    notes.update(cx, |notes, _| {
                        notes.external_sidebar = true;
                        notes.standalone_markdown = false;
                    });
                    let test = cx.new(|_| NotesExternalSidebarTestWindow { notes });
                    cx.new(|cx| Root::new(test, window, cx))
                },
            )
            .expect("test window opens")
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("notes-sidebar-toggle-boundary").is_none(),
            "笔记目录不再画第二个折叠把手，统一由顶部按钮控制"
        );
    }

    struct NotesPageTestWindow {
        notes: Entity<NotesView>,
    }

    impl Render for NotesPageTestWindow {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.notes.clone()
        }
    }

    #[gpui::test]
    fn shell_toggle_collapses_and_restores_the_page_sidebar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("shell-toggle.md");
        std::fs::write(&path, "# Notes").unwrap();
        let opened: std::rc::Rc<std::cell::RefCell<Option<Entity<NotesView>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let handle = opened.clone();
        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let notes = cx.new(|cx| NotesView::new_for_markdown_file(path, window, cx));
                    notes.update(cx, |notes, _| {
                        notes.standalone_markdown = false;
                        notes.external_sidebar = false;
                    });
                    *handle.borrow_mut() = Some(notes.clone());
                    let test = cx.new(|_| NotesPageTestWindow { notes });
                    cx.new(|cx| Root::new(test, window, cx))
                },
            )
            .expect("test window opens")
        });
        let notes = opened.borrow().clone().expect("notes view opened");
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("notes-sidebar").is_some(),
            "页面自己画目录时，目录面板必须真的挂在树上"
        );

        notes.update(&mut cx, |notes, cx| notes.set_sidebar_collapsed(true, cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("notes-sidebar").is_none(),
            "顶部开关收起后目录面板要让位，只留编辑区"
        );

        notes.update(&mut cx, |notes, cx| notes.set_sidebar_collapsed(false, cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("notes-sidebar").is_some(),
            "再次展开要恢复同一棵目录树，而不是重新建一个"
        );
    }

    #[gpui::test]
    fn standalone_markdown_tab_keeps_the_tab_switcher_at_the_window_edge(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("wide-content.md");
        std::fs::write(
            &path,
            concat!(
                "# Wide content\n\n",
                "| Column | Endpoint | Description |\n",
                "| --- | --- | --- |\n",
                "| N1 | POST /ai-manager/space/bootstrap | ",
                "A deliberately long table cell that must not affect the window tab bar. |\n",
            ),
        )
        .unwrap();

        let window = cx.update(|cx| {
            let window_bounds = Bounds::centered(None, size(px(1000.0), px(600.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(window_bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    let notes =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    let tabs = cx.new(|cx| {
                        TabContainer::new(window, cx).with_navigation_sidebar_toggle(true)
                    });
                    tabs.update(cx, |tabs, cx| {
                        tabs.add_and_activate_tab_with_focus(
                            TabItem::new("notes", "notes-test", notes),
                            window,
                            cx,
                        );
                    });
                    let root = cx.new(|_| NotesTabTestWindow { tabs });
                    cx.new(|cx| Root::new(root, window, cx))
                },
            )
            .expect("test window opens")
        });

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let main_slot = cx.debug_bounds("notes-test-main-slot").expect("main slot");
        let tab_bar = cx.debug_bounds("tab-bar").expect("tab bar");
        let tab_container = cx.debug_bounds("tab-container").expect("tab container");
        let tab_content = cx.debug_bounds("tab-content").expect("tab content");
        let markdown_editor = cx.debug_bounds("markdown-editor").expect("markdown editor");
        let dropdown = cx.debug_bounds("tab-dropdown-btn").expect("tab dropdown");
        let background_task = cx
            .debug_bounds("background-task-entry")
            .expect("background task entry");

        assert_eq!(
            main_slot.right(),
            tab_bar.right(),
            "main={main_slot:?}, container={tab_container:?}, bar={tab_bar:?}, content={tab_content:?}, editor={markdown_editor:?}"
        );
        assert_eq!(
            dropdown.right(),
            background_task.left(),
            "Markdown content must not move the tab switcher away from the trailing tab-bar chrome"
        );
        assert_eq!(
            tab_bar.right(),
            background_task.right(),
            "the trailing tab-bar chrome must keep consuming the right edge regardless of content"
        );
    }

    #[test]
    fn standalone_markdown_descriptor_preserves_the_external_file() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("Release Notes.md");
        std::fs::write(&path, "# Release Notes")?;

        let descriptor = standalone_markdown_descriptor(&path)?;

        assert_eq!(DocumentFormat::Markdown, descriptor.format);
        assert_eq!(PathBuf::from("Release Notes.md"), descriptor.relative_path);
        assert_eq!(path, descriptor.absolute_path);
        assert!(!descriptor.document_id.is_empty());
        Ok(())
    }

    #[test]
    fn standalone_markdown_descriptor_rejects_other_files() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("notes.txt");
        std::fs::write(&path, "notes")?;

        assert!(standalone_markdown_descriptor(&path).is_err());
        Ok(())
    }

    #[test]
    fn standalone_markdown_store_saves_back_to_the_opened_path() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("direct.md");
        std::fs::write(&path, "before")?;
        let descriptor = standalone_markdown_descriptor(&path)?;
        let store = crate::markdown_file_store::MarkdownFileStore::new(descriptor.absolute_path);

        assert_eq!("before", store.load()?.source);
        let outcome = store.save("after")?;

        assert!(matches!(
            outcome,
            crate::markdown_file_store::MarkdownSaveOutcome::Saved(_)
        ));
        assert_eq!("after", std::fs::read_to_string(path)?);
        Ok(())
    }

    #[gpui::test]
    fn standalone_preview_canonicalizes_without_saving_original_file_bytes(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("round-trip.md");
        let source = concat!(
            "> <https://example.com/path_(item)>\n\n",
            "[README](README_CN.md) and `snake_case(value)`\n\n",
            "2. second\n\n_italic_\n",
        );
        let canonical = concat!(
            "> <https://example.com/path\\_(item)>\n\n",
            "[README](README_CN.md) and `snake_case(value)`\n\n",
            "1. second\n\n*italic*",
        );
        std::fs::write(&path, source).unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let document_id = view.read_with(&cx, |view, cx| {
            let id = view.active_document_id.clone().unwrap();
            let session = view.markdown_sessions.get(&id).unwrap();
            let editor = session.editor.read(cx);
            assert_eq!(canonical, editor.markdown(cx));
            assert_eq!(markdown_editor::ViewMode::Rendered, editor.view_mode());
            assert!(!editor.is_dirty());
            id
        });
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.set_markdown_mode(&document_id, crate::MarkdownViewMode::Source, window, cx);
            });
        });
        cx.run_until_parked();

        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            let editor = session.editor.read(cx);
            assert_eq!(canonical, editor.markdown(cx));
            assert_eq!(markdown_editor::ViewMode::Source, editor.view_mode());
            assert!(!editor.is_dirty());
        });
        assert_eq!(source, std::fs::read_to_string(path).unwrap());
    }

    #[gpui::test]
    fn standalone_markdown_binds_editor_to_the_opened_file(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("notes-root");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("with-image.md");
        std::fs::write(&path, "# Notes\n\n![logo](./assets/logo.png)\n").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        view.read_with(&cx, |view, cx| {
            let session = view
                .markdown_sessions
                .values()
                .next()
                .expect("markdown session must exist");
            let editor = session.editor.read(cx);
            // 编辑器必须绑定被打开文件的绝对路径，否则相对路径图片
            // （如 ![logo](./assets/logo.png)）会退化为按进程 CWD 解析而无法渲染。
            assert_eq!(Some(path.as_path()), editor.file_path());
        });
    }

    #[gpui::test]
    fn source_toggle_is_visible_in_preview_and_returns_to_preview(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source-toggle.md");
        std::fs::write(&path, "# Title\n\nBody\n").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let toolbar_height = cx
            .debug_bounds("markdown-mode-toolbar")
            .expect("mode toolbar must be visible in preview")
            .size
            .height;
        let source_toggle = cx
            .debug_bounds("markdown-mode-toggle")
            .expect("source toggle must be visible in preview");
        cx.simulate_click(source_toggle.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        assert_eq!(
            crate::MarkdownViewMode::Source,
            view.read_with(&cx, |view, _| view
                .markdown_sessions
                .values()
                .next()
                .unwrap()
                .state
                .mode)
        );
        assert_eq!(
            toolbar_height,
            cx.debug_bounds("markdown-mode-toolbar")
                .expect("mode toolbar must remain visible in source mode")
                .size
                .height
        );
        let preview_toggle = cx
            .debug_bounds("markdown-mode-toggle")
            .expect("preview toggle must be visible in source mode");
        cx.simulate_click(preview_toggle.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        assert_eq!(
            crate::MarkdownViewMode::Wysiwyg,
            view.read_with(&cx, |view, _| view
                .markdown_sessions
                .values()
                .next()
                .unwrap()
                .state
                .mode)
        );
    }

    #[gpui::test]
    fn internal_editor_mode_change_syncs_toolbar_toggle(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("internal-mode-change.md");
        std::fs::write(&path, "# Title\n\nBody\n").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get_mut(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.set_view_mode(markdown_editor::ViewMode::Source, cx));
            });
        });
        cx.run_until_parked();

        assert_eq!(
            crate::MarkdownViewMode::Source,
            view.read_with(&cx, |view, _| view
                .markdown_sessions
                .get(&document_id)
                .unwrap()
                .state
                .mode)
        );
        assert_eq!(
            crate::MarkdownViewMode::Source,
            view.read_with(&cx, |view, _| view
                .tree
                .markdown_view_modes
                .get(&document_id)
                .copied()
                .unwrap())
        );
    }

    #[gpui::test]
    fn markdown_save_controls_switch_modes_and_save_immediately(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("save-controls.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let toolbar_height = cx
            .debug_bounds("markdown-mode-toolbar")
            .expect("the Markdown toolbar must be rendered")
            .size
            .height;
        assert_eq!(
            crate::MarkdownSaveMode::Automatic,
            view.read_with(&cx, |view, _| view.tree.markdown_save_mode)
        );
        let auto_save = cx
            .debug_bounds("markdown-auto-save")
            .expect("the toolbar must expose an auto-save switch");
        cx.debug_bounds("markdown-save-now")
            .expect("the toolbar must expose an immediate-save button");

        cx.simulate_click(auto_save.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            crate::MarkdownSaveMode::Manual,
            view.read_with(&cx, |view, _| view.tree.markdown_save_mode)
        );
        assert_eq!(
            toolbar_height,
            cx.debug_bounds("markdown-mode-toolbar")
                .expect("switching save mode must keep the toolbar mounted")
                .size
                .height
        );

        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("manual edit".to_owned(), cx));
            });
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        assert_eq!(
            "before",
            std::fs::read_to_string(&path).unwrap(),
            "manual mode must not write after the automatic-save interval"
        );

        let save_now = cx
            .debug_bounds("markdown-save-now")
            .expect("the immediate-save button must remain visible while dirty");
        cx.simulate_click(save_now.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!("manual edit", std::fs::read_to_string(&path).unwrap());
        view.read_with(&cx, |view, _| {
            assert_eq!(
                MarkdownSyncState::Clean,
                view.markdown_sessions
                    .get(&document_id)
                    .unwrap()
                    .state
                    .sync_state
            );
        });
    }

    #[gpui::test]
    fn changing_save_mode_cancels_and_restarts_the_throttle_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("save-mode-throttle.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());

        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("dirty".to_owned(), cx));
            });
        });
        cx.run_until_parked();
        let automatic = cx
            .debug_bounds("markdown-auto-save")
            .expect("the auto-save switch must be rendered");
        cx.simulate_click(automatic.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        assert_eq!(
            "before",
            std::fs::read_to_string(&path).unwrap(),
            "switching to manual mode must invalidate the pending timer"
        );

        let manual = cx
            .debug_bounds("markdown-auto-save")
            .expect("the save-mode switch must remain rendered");
        cx.simulate_click(manual.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            crate::MarkdownSaveMode::Automatic,
            view.read_with(&cx, |view, _| view.tree.markdown_save_mode)
        );
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            "before",
            std::fs::read_to_string(&path).unwrap(),
            "switching back to automatic mode must start a fresh interval"
        );
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!("dirty", std::fs::read_to_string(&path).unwrap());
    }

    #[gpui::test]
    fn markdown_save_shortcut_saves_wysiwyg_and_source_modes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("save-shortcut.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let save_mode = cx
            .debug_bounds("markdown-auto-save")
            .expect("the auto-save switch must be rendered");
        cx.simulate_click(save_mode.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut cx, |view, window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("wysiwyg edit".to_owned(), cx));
                editor.focus(window, cx);
            });
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("secondary-s");
        cx.run_until_parked();
        assert_eq!("wysiwyg edit", std::fs::read_to_string(&path).unwrap());

        let source_toggle = cx
            .debug_bounds("markdown-mode-toggle")
            .expect("the clean document must be able to switch to source mode");
        cx.simulate_click(source_toggle.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            crate::MarkdownViewMode::Source,
            view.read_with(&cx, |view, _| view
                .markdown_sessions
                .get(&document_id)
                .unwrap()
                .state
                .mode)
        );
        view.update_in(&mut cx, |view, window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert_eq!(markdown_editor::ViewMode::Source, editor.view_mode());
                assert!(editor.replace_markdown("source edit".to_owned(), cx));
                editor.focus(window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(&cx, |view, _| {
            assert_eq!(
                MarkdownSyncState::Dirty,
                view.markdown_sessions
                    .get(&document_id)
                    .unwrap()
                    .state
                    .sync_state
            );
        });
        cx.simulate_keystrokes("secondary-s");
        cx.run_until_parked();
        assert_eq!("source edit", std::fs::read_to_string(&path).unwrap());
    }

    #[gpui::test]
    fn standalone_markdown_uses_one_editable_velotype_editor_across_modes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("editable.md");
        let source = "# Title\n\nBody\n";
        let canonical = "# Title\n\nBody";
        std::fs::write(&path, source).unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("markdown-readonly-preview").is_none(),
            "the legacy read-only preview must not remain mounted"
        );
        cx.debug_bounds("markdown-editor")
            .expect("the embedded Velotype editor must be rendered");
        let (document_id, editor) = view.read_with(&cx, |view, _| {
            let id = view.active_document_id.as_ref().unwrap();
            (
                id.clone(),
                view.markdown_sessions.get(id).unwrap().editor.clone(),
            )
        });
        editor.update_in(&mut cx, |editor, window, cx| {
            assert_eq!(canonical, editor.markdown(cx));
            assert_eq!(markdown_editor::ViewMode::Rendered, editor.view_mode());
            assert!(editor.focus(window, cx));
            assert!(editor.replace_markdown("# Title\n\nBodyX\n".to_owned(), cx));
        });
        cx.run_until_parked();

        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            assert_eq!("# Title\n\nBodyX", session.editor.read(cx).markdown(cx));
            assert!(session.editor.read(cx).is_dirty());
            assert_eq!(MarkdownSyncState::Dirty, session.state.sync_state);
        });

        view.update_in(&mut cx, |view, window, cx| {
            view.save_markdown_document(&document_id, window, cx);
        });
        cx.run_until_parked();
        assert_eq!("# Title\n\nBodyX", std::fs::read_to_string(&path).unwrap());
        view.update_in(&mut cx, |view, window, cx| {
            view.set_markdown_mode(&document_id, crate::MarkdownViewMode::Source, window, cx);
        });
        cx.run_until_parked();
        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            assert_eq!(crate::MarkdownViewMode::Source, session.state.mode);
            assert_eq!(
                markdown_editor::ViewMode::Source,
                editor.read(cx).view_mode()
            );
            assert_eq!("# Title\n\nBodyX", editor.read(cx).markdown(cx));
            assert!(!editor.read(cx).is_dirty());
        });
    }

    #[gpui::test]
    fn markdown_theme_refresh_preserves_the_existing_editor_and_document(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("host-services.md");
        std::fs::write(&path, "alpha").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let editor = view.read_with(&cx, |view, _| {
            let document_id = view.active_document_id.as_ref().unwrap();
            view.markdown_sessions
                .get(document_id)
                .unwrap()
                .editor
                .clone()
        });
        editor.update_in(&mut cx, |editor, _window, cx| {
            assert!(editor.has_code_highlight_provider());
            assert!(editor.replace_markdown("beta".to_owned(), cx));
        });
        cx.run_until_parked();
        let editor_id = editor.entity_id();
        let before = editor.read_with(&cx, |editor, cx| {
            (
                editor.markdown(cx),
                editor.revision(),
                editor.is_dirty(),
                editor.host_services_revision(),
            )
        });

        view.update_in(&mut cx, |view, _window, cx| {
            view.set_editor_theme(MarkdownEditorTheme::from_app(cx), cx);
        });
        cx.run_until_parked();

        let active_editor_id = view.read_with(&cx, |view, _| {
            let document_id = view.active_document_id.as_ref().unwrap();
            view.markdown_sessions
                .get(document_id)
                .unwrap()
                .editor
                .entity_id()
        });
        assert_eq!(editor_id, active_editor_id);
        editor.read_with(&cx, |editor, cx| {
            assert_eq!(before.0, editor.markdown(cx));
            assert_eq!(before.1, editor.revision());
            assert_eq!(before.2, editor.is_dirty());
            assert_eq!(before.3 + 1, editor.host_services_revision());
            assert!(editor.has_code_highlight_provider());
        });
    }

    #[gpui::test]
    fn window_opacity_refresh_reaches_open_markdown_editors(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
            one_core::themes::load_bundled(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opacity-refresh.md");
        std::fs::write(&path, "alpha").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let editor = view.read_with(&cx, |view, _| {
            let document_id = view.active_document_id.as_ref().unwrap();
            view.markdown_sessions
                .get(document_id)
                .unwrap()
                .editor
                .clone()
        });
        let before = editor.read_with(&cx, |editor, _| editor.host_services_revision());

        cx.update(|_window, cx| {
            let settings = one_core::settings::AppSettings {
                window_opacity: 0.6,
                ..Default::default()
            };
            one_core::themes::apply_appearance(&settings, cx);
        });
        cx.run_until_parked();

        editor.read_with(&cx, |editor, _| {
            assert!(
                editor.host_services_revision() > before,
                "window opacity changes must refresh the markdown host palette"
            );
        });
    }

    #[gpui::test]
    fn automatic_markdown_save_uses_one_trailing_throttle_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("throttled-save.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());

        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("first edit".to_owned(), cx));
            });
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            "before",
            std::fs::read_to_string(&path).unwrap(),
            "the first half of the throttle window must not write to disk"
        );

        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("latest edit".to_owned(), cx));
            });
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();

        assert_eq!(
            "latest edit",
            std::fs::read_to_string(&path).unwrap(),
            "typing again must not restart the throttle window, and the timer must save the latest source"
        );
        view.read_with(&cx, |view, _| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            assert_eq!(MarkdownSyncState::Clean, session.state.sync_state);
        });
    }

    #[gpui::test]
    fn manual_markdown_save_never_runs_automatically_and_can_save_immediately(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("manual-save.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());

        view.update_in(&mut cx, |view, _window, cx| {
            view.tree.markdown_save_mode = crate::MarkdownSaveMode::Manual;
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("manual edit".to_owned(), cx));
            });
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(Duration::from_secs(3));
        cx.run_until_parked();

        assert_eq!("before", std::fs::read_to_string(&path).unwrap());
        view.read_with(&cx, |view, _| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            assert_eq!(MarkdownSyncState::Dirty, session.state.sync_state);
        });

        view.update_in(&mut cx, |view, window, cx| {
            view.save_markdown_document(&document_id, window, cx);
        });
        cx.run_until_parked();

        assert_eq!("manual edit", std::fs::read_to_string(&path).unwrap());
        view.read_with(&cx, |view, _| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            assert_eq!(MarkdownSyncState::Clean, session.state.sync_state);
        });
    }

    #[gpui::test]
    fn local_save_event_does_not_conflict_with_a_newer_dirty_revision(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("local-save-event.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let document_id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());

        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("newer local revision".to_owned(), cx));
            });
        });
        cx.run_until_parked();
        view.update_in(&mut cx, |view, window, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            session
                .store
                .save("older revision written by this session")
                .unwrap();
            view.markdown_file_changed_on_disk(&document_id, window, cx);
        });

        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&document_id).unwrap();
            assert_eq!("newer local revision", session.editor.read(cx).markdown(cx));
            assert_eq!(MarkdownSyncState::Dirty, session.state.sync_state);
        });
    }

    #[gpui::test]
    fn standalone_open_and_mode_switch_preserve_file_byte_boundaries(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let cases = [
            ("empty.md", ""),
            ("bom-crlf.md", "\u{feff}# 标题\r\n\r\nBody  \r\nnext\r\n"),
            ("no-trailing-newline.md", "_italic_\n\n\nend"),
        ];
        for (name, source) in cases {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join(name);
            std::fs::write(&path, source.as_bytes()).unwrap();
            let (window, view) = cx.update(|cx| {
                let mut view = None;
                let window = cx
                    .open_window(WindowOptions::default(), |window, cx| {
                        let entity =
                            cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                        view = Some(entity.clone());
                        cx.new(|cx| Root::new(entity, window, cx))
                    })
                    .unwrap();
                (window, view.unwrap())
            });
            let mut visual = VisualTestContext::from_window(window.into(), cx);
            visual.run_until_parked();
            let id = view.read_with(&visual, |view, _| view.active_document_id.clone().unwrap());
            view.update_in(&mut visual, |view, window, cx| {
                view.set_markdown_mode(&id, crate::MarkdownViewMode::Source, window, cx);
                view.set_markdown_mode(&id, crate::MarkdownViewMode::Wysiwyg, window, cx);
            });
            visual.run_until_parked();
            assert_eq!(source.as_bytes(), std::fs::read(&path).unwrap());
        }
    }

    #[gpui::test]
    fn source_mode_undo_uses_the_shared_markdown_history(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source-undo.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut cx, |view, window, cx| {
            view.set_markdown_mode(&id, crate::MarkdownViewMode::Source, window, cx);
        });
        cx.run_until_parked();
        let editor = view.read_with(&cx, |view, _| {
            view.markdown_sessions.get(&id).unwrap().editor.clone()
        });
        editor.update_in(&mut cx, |editor, window, cx| {
            assert_eq!(markdown_editor::ViewMode::Source, editor.view_mode());
            assert!(editor.replace_markdown("after".to_owned(), cx));
            assert!(editor.focus(window, cx));
        });
        cx.run_until_parked();
        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&id).unwrap();
            assert_eq!("after", session.editor.read(cx).markdown(cx));
        });
        editor.update(&mut cx, |editor, cx| {
            assert!(editor.undo(cx));
        });
        cx.run_until_parked();
        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&id).unwrap();
            assert_eq!("before", session.editor.read(cx).markdown(cx));
            assert_eq!(
                markdown_editor::ViewMode::Source,
                editor.read(cx).view_mode()
            );
        });
    }

    #[gpui::test]
    fn clean_external_reload_updates_both_markdown_modes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("reload.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        let id = view.read_with(&visual, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut visual, |view, window, cx| {
            view.set_markdown_mode(&id, crate::MarkdownViewMode::Source, window, cx);
        });
        visual.run_until_parked();
        std::fs::write(&path, "external _change_").unwrap();
        view.update_in(&mut visual, |view, window, cx| {
            view.reload_active_markdown_from_disk(window, cx);
        });
        view.read_with(&visual, |view, cx| {
            let session = view
                .markdown_sessions
                .get(view.active_document_id.as_ref().unwrap())
                .unwrap();
            assert_eq!("external _change_", session.editor.read(cx).markdown(cx));
            assert_eq!(
                markdown_editor::ViewMode::Source,
                session.editor.read(cx).view_mode()
            );
            assert_eq!(
                crate::markdown_session::MarkdownSyncState::Clean,
                session.state.sync_state
            );
        });
        view.update_in(&mut visual, |view, window, cx| {
            view.set_markdown_mode(&id, crate::MarkdownViewMode::Wysiwyg, window, cx);
        });
        visual.run_until_parked();
        view.read_with(&visual, |view, cx| {
            let session = view.markdown_sessions.get(&id).unwrap();
            assert_eq!(
                markdown_editor::ViewMode::Rendered,
                session.editor.read(cx).view_mode()
            );
            assert_eq!("external *change*", session.editor.read(cx).markdown(cx));
        });
    }

    #[gpui::test]
    fn clean_external_reload_discards_pre_reload_undo_history(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("reload-history.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        let editor = view.read_with(&cx, |view, _| {
            view.markdown_sessions.get(&id).unwrap().editor.clone()
        });

        editor.update(&mut cx, |editor, cx| {
            assert!(editor.replace_markdown("locally saved".to_owned(), cx));
        });
        cx.run_until_parked();
        view.update_in(&mut cx, |view, window, cx| {
            view.save_markdown_document(&id, window, cx);
        });
        cx.run_until_parked();
        assert_eq!("locally saved", std::fs::read_to_string(&path).unwrap());

        std::fs::write(&path, "external").unwrap();
        view.update_in(&mut cx, |view, window, cx| {
            view.reload_active_markdown_from_disk(window, cx);
        });
        cx.run_until_parked();

        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&id).unwrap();
            assert_eq!("external", session.editor.read(cx).markdown(cx));
            assert_eq!(MarkdownSyncState::Clean, session.state.sync_state);
            assert!(!session.editor.read(cx).is_dirty());
        });
        editor.update(&mut cx, |editor, cx| {
            assert!(
                !editor.undo(cx),
                "Undo must not restore locally saved content from before the reload"
            );
        });
    }

    #[gpui::test]
    fn external_change_event_reloads_clean_session(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("watched.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        std::fs::write(&path, "external").unwrap();
        let id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut cx, |view, window, cx| {
            view.markdown_file_changed_on_disk(&id, window, cx);
        });
        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.values().next().unwrap();
            assert_eq!("external", session.editor.read(cx).markdown(cx));
            assert!(matches!(session.state.sync_state, MarkdownSyncState::Clean));
        });
    }

    #[gpui::test]
    fn external_change_event_marks_dirty_session_as_conflicted(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::init(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("dirty-watched.md");
        std::fs::write(&path, "before").unwrap();
        let (window, view) = cx.update(|cx| {
            let mut view = None;
            let window = cx
                .open_window(WindowOptions::default(), |window, cx| {
                    let entity =
                        cx.new(|cx| NotesView::new_for_markdown_file(path.clone(), window, cx));
                    view = Some(entity.clone());
                    cx.new(|cx| Root::new(entity, window, cx))
                })
                .unwrap();
            (window, view.unwrap())
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let id = view.read_with(&cx, |view, _| view.active_document_id.clone().unwrap());
        view.update_in(&mut cx, |view, _window, cx| {
            let session = view.markdown_sessions.get(&id).unwrap();
            session.editor.update(cx, |editor, cx| {
                assert!(editor.replace_markdown("local".to_owned(), cx));
            });
        });
        std::fs::write(&path, "external").unwrap();
        view.update_in(&mut cx, |view, window, cx| {
            view.markdown_file_changed_on_disk(&id, window, cx);
        });
        view.read_with(&cx, |view, cx| {
            let session = view.markdown_sessions.get(&id).unwrap();
            assert_eq!("local", session.editor.read(cx).markdown(cx));
            assert!(matches!(
                session.state.sync_state,
                MarkdownSyncState::Conflict
            ));
        });
    }
}
