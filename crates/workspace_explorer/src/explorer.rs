mod branches;
mod clipboard;
mod file_actions;
mod frame;
mod header;
mod load;
mod render;
mod review;

use crate::WorkspaceEditor;
use crate::backend::{WorkspaceBackend, local_backend};
use crate::editor::{GitDiffRequest, WorkspaceEditorEvent};
use crate::git::{
    GitChange, GitRepository, WorktreeEntry, anchor_session_baseline, anchor_turn_checkpoint,
    capture_worktree_snapshot, create_worktree, delete_turn_checkpoints, diff_snapshots,
    load_changes, restore_checkpoint, session_baseline,
};
use crate::model::ExplorerEntry;
use crate::theme::WorkspaceTheme;
use gpui::{
    AppContext as _, AsyncApp, Context, Entity, FocusHandle, PathPromptOptions, ScrollHandle,
    Subscription, WeakEntity, Window,
};
use gpui_component::{WindowExt as _, input::InputState, notification::Notification};
use ignore::gitignore::Gitignore;
use rust_i18n::t;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use self::load::{WorkspaceSnapshot, load_workspace};
use branches::BranchManager;
use clipboard::FileClipboard;
use file_actions::{
    ExplorerConfirmation, ExplorerConfirmationOperation, FileActionEditor, FileActionEditorMode,
};
use review::{patch_section_for_path, same_path};

pub(crate) use clipboard::keybindings;
pub use frame::{ExplorerFramePlacement, WorkspaceExplorerEvent};

pub struct WorkspaceExplorer {
    root: PathBuf,
    /// 文件系统后端(本机或容器);与 `WorkspaceEditor` 共用同一个实例。
    backend: Arc<dyn WorkspaceBackend>,
    listings: HashMap<PathBuf, Vec<ExplorerEntry>>,
    expanded: HashSet<PathBuf>,
    loading_directories: HashSet<PathBuf>,
    selected_path: Option<PathBuf>,
    selected_change_path: Option<PathBuf>,
    file_clipboard: Option<FileClipboard>,
    repository: Option<GitRepository>,
    branch_manager: Option<Entity<BranchManager>>,
    changes: Vec<GitChange>,
    /// 仓库已注册的 worktree，来自 `git worktree list`。
    worktrees: Vec<WorktreeEntry>,
    /// 每个会话的 diff 基线：该会话上一轮结束时的快照（key = session id）。
    ///
    /// **按会话**存，不能全仓库共用一份。工作区虽然只有一个，但「本轮之前」是相对
    /// 会话而言的：新会话没有上一轮，拿别的会话（乃至上次启动前）的现场当基线，
    /// 只会把它们的改动算成「本轮改动」，于是什么都没改也会弹出审阅。
    last_checkpoints: HashMap<String, String>,
    /// 逐轮审阅快照，按捕获先后排列（跨会话）。
    ///
    /// 与 `turn_checkpoints` **分开存**：那份是「能回到这一轮」的依据，锚定失败
    /// 就不入列；这份只要 diff 算出来了就留 —— 审阅入口不该因为 ref 没锚上就
    /// 点不开。两者一起在「回到某一轮」时截断。
    turn_reviews: Vec<WorktreeReviewSnapshot>,
    /// 每个会话已捕获的逐轮快照，按轮次先后排列（key = session id）。
    turn_checkpoints: HashMap<String, Vec<TurnCheckpoint>>,
    /// 提交信息生成中（按钮防重复触发）。
    commit_message_generating: bool,
    /// 宿主注入的最近工作区根目录，最近在前。
    recent_roots: Vec<PathBuf>,
    changes_expanded: bool,
    files_expanded: bool,
    loading: bool,
    git_loading: bool,
    git_refresh_pending: bool,
    error: Option<String>,
    git_error: Option<String>,
    refresh_generation: u64,
    editor: Entity<WorkspaceEditor>,
    theme: WorkspaceTheme,
    scroll_handle: ScrollHandle,
    focus_handle: FocusHandle,
    show_hidden: bool,
    show_ignored: bool,
    follow_terminal_cwd: bool,
    ignore_matcher: Option<Arc<Gitignore>>,
    show_frame_controls: bool,
    frame_placement: ExplorerFramePlacement,
    file_action_editor: Option<FileActionEditor>,
    file_confirmation: Option<ExplorerConfirmation>,
    file_operation_running: bool,
    file_action_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeReviewSnapshot {
    pub session_id: String,
    pub turn_id: String,
    pub diff: String,
    pub success: bool,
}

/// 一轮结束时的快照。按会话累积成链，是「回到某一轮」的依据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnCheckpoint {
    pub session_id: String,
    pub turn_id: String,
    /// 该轮结束时的整棵工作区快照（悬空 commit，已锚成 ref）。
    pub commit: String,
    /// 该轮是否正常结束；失败的轮次同样可以回滚（它一样改变了磁盘）。
    pub success: bool,
}

pub struct WorkspaceExplorerConfig {
    pub root: PathBuf,
    pub editor: Entity<WorkspaceEditor>,
    pub theme: WorkspaceTheme,
    pub show_frame_controls: bool,
    /// 文件系统后端;`None` 时使用本机后端。
    pub backend: Option<Arc<dyn WorkspaceBackend>>,
}

impl WorkspaceExplorer {
    pub fn new(config: WorkspaceExplorerConfig, cx: &mut Context<Self>) -> Self {
        let WorkspaceExplorerConfig {
            root,
            editor,
            theme,
            show_frame_controls,
            backend,
        } = config;
        let backend = backend.unwrap_or_else(local_backend);
        let editor_subscription =
            cx.subscribe(&editor, |this, _, event: &WorkspaceEditorEvent, cx| {
                if matches!(event, WorkspaceEditorEvent::FileSaved(_)) {
                    this.refresh_git(cx);
                }
            });
        let mut this = Self {
            root,
            backend,
            listings: HashMap::new(),
            expanded: HashSet::new(),
            loading_directories: HashSet::new(),
            selected_path: None,
            selected_change_path: None,
            file_clipboard: None,
            repository: None,
            branch_manager: None,
            changes: Vec::new(),
            worktrees: Vec::new(),
            last_checkpoints: HashMap::new(),
            turn_reviews: Vec::new(),
            turn_checkpoints: HashMap::new(),
            commit_message_generating: false,
            recent_roots: Vec::new(),
            changes_expanded: true,
            files_expanded: true,
            loading: false,
            git_loading: false,
            git_refresh_pending: false,
            error: None,
            git_error: None,
            refresh_generation: 0,
            editor,
            theme,
            scroll_handle: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            show_hidden: false,
            show_ignored: false,
            follow_terminal_cwd: true,
            ignore_matcher: None,
            show_frame_controls,
            frame_placement: ExplorerFramePlacement::Right,
            file_action_editor: None,
            file_confirmation: None,
            file_operation_running: false,
            file_action_subscription: None,
            _subscriptions: vec![editor_subscription],
        };
        this.refresh(cx);
        this
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 当前已加载的 Git 变更列表。
    pub fn changes(&self) -> &[GitChange] {
        &self.changes
    }

    /// 当前工作区根对应的 Git 仓库；非 Git 目录时为 `None`。
    pub fn repository(&self) -> Option<&GitRepository> {
        self.repository.as_ref()
    }

    /// 重新加载 Git 变更（外部容器在切换工作台后调用）。
    pub fn refresh_git_changes(&mut self, cx: &mut Context<Self>) {
        self.refresh_git(cx);
    }

    /// 仓库已注册的 worktree；非 Git 目录时为空。
    pub fn worktrees(&self) -> &[WorktreeEntry] {
        &self.worktrees
    }

    /// 宿主注入的最近工作区列表（最近在前）。不落盘，持久化由宿主负责。
    pub fn set_recent_roots(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.recent_roots = roots;
        cx.notify();
    }

    pub fn recent_roots(&self) -> &[PathBuf] {
        &self.recent_roots
    }

    /// 在 turn 结束时捕获工作区快照，并与**同一会话**上一轮结束快照比较。
    ///
    /// 捕获使用临时 index，不会修改用户暂存区。会话首轮没有基线时只保存快照，
    /// 后续轮次即可得到该会话上一轮到当前轮的 diff；别的会话的改动不进来。
    pub fn capture_turn_finished(
        &mut self,
        session_id: String,
        turn_id: String,
        success: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let before = turn_baseline(&self.last_checkpoints, &session_id);
        let turn_to_anchor = turn_id.clone();
        let baseline_session = session_id.clone();
        let task = cx.background_spawn(async move {
            // 内存里没有这个会话的基线（刚重启、或本轮是它的第一轮）时，读同会话上次
            // 锚下的那份；读不到就是真正的首轮，只拍快照，不拿任何东西当基线。
            let before = match before {
                Some(baseline) => Some(baseline),
                None => baseline_from_ref(&repository, &baseline_session),
            };
            let after = capture_worktree_snapshot(&repository)?;
            // 锚定成持久 ref：防 gc，重启后同会话的首轮仍能接着算 diff。锚定失败只影响
            // 重启恢复，不该拖垮这一轮的审阅，所以吞掉错误。
            if let Err(error) = anchor_session_baseline(&repository, &baseline_session, &after) {
                tracing::warn!(session_id = %baseline_session, "锚定会话基线失败: {error}");
            }
            // 同一份快照另挂到该轮的 ref 下，供「回到这一轮」取用。锚定失败（例如 turn id
            // 不合规）不该拖垮基线记录，所以单独吞掉错误，只让这一轮不进可回滚列表。
            let anchored_turn =
                anchor_turn_checkpoint(&repository, &turn_to_anchor, &after).is_ok();
            let diff = before
                .as_deref()
                .map(|before| diff_snapshots(&repository, before, &after))
                .transpose()?
                .unwrap_or_default();
            anyhow::Ok((after, diff, anchored_turn))
        });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                if let Ok((after, diff, anchored_turn)) = result {
                    this.last_checkpoints
                        .insert(session_id.clone(), after.clone());
                    if anchored_turn {
                        this.turn_checkpoints
                            .entry(session_id.clone())
                            .or_default()
                            .push(TurnCheckpoint {
                                session_id: session_id.clone(),
                                turn_id: turn_id.clone(),
                                commit: after,
                                success,
                            });
                        this.emit_restorable_turns(&session_id, cx);
                    }
                    this.turn_reviews.push(WorktreeReviewSnapshot {
                        session_id: session_id.clone(),
                        turn_id: turn_id.clone(),
                        diff: diff.clone(),
                        success,
                    });
                    // 两件事分开通知：① 那些轮的「查看改动」入口变了；② 刚刚这一轮
                    // 的 diff 要摆到审阅面板（打开它需要窗口，Explorer 手里没有）。
                    this.emit_reviews_changed(&session_id, cx);
                    if !diff.trim().is_empty() {
                        cx.emit(WorkspaceExplorerEvent::TurnReviewCaptured {
                            session_id,
                            turn_id,
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 某个会话里已捕获快照、可以回滚到的轮次（按轮次先后）。
    pub fn turn_checkpoints(&self, session_id: &str) -> &[TurnCheckpoint] {
        self.turn_checkpoints
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// 把某个会话当前可回滚的轮次**全量**通知宿主。
    ///
    /// 宿主（Agent 面板）据此决定轮次页脚要不要显示「回到这一轮」——它拿不到 git ref，
    /// 所以不通知就等于入口不出现。
    fn emit_restorable_turns(&self, session_id: &str, cx: &mut Context<Self>) {
        let turn_ids = self
            .turn_checkpoints(session_id)
            .iter()
            .map(|turn| turn.turn_id.clone())
            .collect();
        cx.emit(WorkspaceExplorerEvent::RestorableTurnsChanged {
            session_id: session_id.to_string(),
            turn_ids,
        });
    }

    /// 某个会话里留下了整轮审阅 diff 的轮次（按轮次先后）。
    ///
    /// 只算**有实质 diff** 的轮次：首轮没有基线（快照算出来是空的）、或这一轮
    /// 压根没改文件时，轮次页脚就不该出现「查看改动」——点开只有一份空 diff，
    /// 那和没有入口一样，还多欠用户一次失望。
    pub fn reviewed_turn_ids(&self, session_id: &str) -> Vec<String> {
        reviewed_turn_ids_of(&self.turn_reviews, session_id)
    }

    /// 把某个会话当前有审阅 diff 的轮次**全量**通知宿主。
    ///
    /// 与 [`Self::emit_restorable_turns`] 同一套约定：入口只在宿主手里有依据时出现。
    fn emit_reviews_changed(&self, session_id: &str, cx: &mut Context<Self>) {
        cx.emit(WorkspaceExplorerEvent::ReviewsChanged {
            session_id: session_id.to_string(),
            turn_ids: self.reviewed_turn_ids(session_id),
        });
    }

    /// 把某一轮的整轮 diff 摆到审阅面板。
    ///
    /// 只认**用户点的那一轮**：那一轮没有快照（非 Git 目录、捕获失败、首轮没基线）
    /// 或 diff 为空时返回 `false`，**不**退到最近一轮——页脚上写的是「本轮改动」，
    /// 拿别的轮次冒充就是答非所问。宿主据此决定要不要把面板带到前台。
    ///
    /// 打开文档需要窗口，所以调用方只能是宿主（见
    /// [`WorkspaceExplorerEvent::TurnReviewCaptured`] 与聊天面板的「查看改动」）。
    pub fn open_turn_review(
        &mut self,
        session_id: &str,
        turn_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(review) = openable_review(&self.turn_reviews, session_id, turn_id) else {
            return false;
        };
        let display_name = t!(
            "WorkspaceExplorer.editor.review_turn_tab",
            turn = review.turn_id.as_str()
        )
        .to_string();
        let diff = review.diff.clone();
        self.editor.update(cx, |editor, cx| {
            editor.open_snapshot_diff(display_name, diff, window, cx);
        });
        cx.emit(WorkspaceExplorerEvent::DocumentRequested);
        cx.notify();
        true
    }

    /// 把工作区恢复到某一轮结束时的状态。
    ///
    /// 恢复到第 N 轮后，第 N 轮之后的快照不再指向这条时间线，一并丢弃；但**先恢复、
    /// 成功了才丢**——恢复失败时保留记录，用户可以重试或换一轮。
    pub fn restore_turn(&mut self, session_id: String, turn_id: String, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let Some(commit) = self
            .turn_checkpoints
            .get(&session_id)
            .and_then(|turns| turns.iter().find(|turn| turn.turn_id == turn_id))
            .map(|turn| turn.commit.clone())
        else {
            return;
        };
        let task = cx.background_spawn(async move { restore_checkpoint(&repository, &commit) });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                match result {
                    Ok(restore) => {
                        // 恢复后的现场就是目标快照，**这个会话**的基线随之对齐；
                        // 别的会话的基线不动，它们下一轮会把这次恢复当成外部改动。
                        this.last_checkpoints
                            .insert(session_id.clone(), restore.target);
                        this.drop_reviews_after(&session_id, &turn_id);
                        this.emit_reviews_changed(&session_id, cx);
                        this.git_error = None;
                        let dropped = this.truncate_turns_after(&session_id, &turn_id);
                        if !dropped.is_empty() {
                            if let Some(repository) = this.repository.clone() {
                                cx.background_spawn(async move {
                                    let _ = delete_turn_checkpoints(&repository, &dropped);
                                })
                                .detach();
                            }
                        }
                        this.refresh_git(cx);
                        // 截断后宿主手里的列表就过期了，重发一份全量。
                        this.emit_restorable_turns(&session_id, cx);
                    }
                    Err(error) => {
                        this.git_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 丢掉第 `turn_id` 轮之后的快照记录，返回被丢掉的 turn id（调用方据此删 ref）。
    fn truncate_turns_after(&mut self, session_id: &str, turn_id: &str) -> Vec<String> {
        truncate_checkpoints_after(&mut self.turn_checkpoints, session_id, turn_id)
    }

    /// 丢掉第 `turn_id` 轮之后的审阅快照。
    ///
    /// 与检查点同步截断：回到第 N 轮之后，第 N 轮之后的 diff 不再对应磁盘上的
    /// 任何状态，留着只会让审阅入口裁出一份从未存在过的改动。第 N 轮自己留着
    /// ——它正是这次恢复出来的那份改动。
    fn drop_reviews_after(&mut self, session_id: &str, turn_id: &str) {
        drop_reviews_after(&mut self.turn_reviews, session_id, turn_id);
    }

    /// 弹出提交信息输入框，提交当前全部变更。
    pub fn prompt_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.repository.is_none() || self.file_operation_running {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("WorkspaceExplorer.commit.placeholder").to_string())
        });
        self.file_action_editor = Some(FileActionEditor {
            mode: FileActionEditorMode::CommitAll,
            input: input.clone(),
        });
        self.file_confirmation = None;
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// 请求宿主生成提交信息；Explorer 只发事件，LLM 调用由宿主完成。
    pub fn request_commit_message(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.file_action_editor.as_ref() else {
            return;
        };
        if !matches!(editor.mode, FileActionEditorMode::CommitAll) || self.commit_message_generating
        {
            return;
        }
        self.commit_message_generating = true;
        cx.emit(WorkspaceExplorerEvent::CommitMessageRequested);
        cx.notify();
    }

    /// 宿主生成完成后回填输入框（覆盖已有草稿，用户仍可编辑再提交）。
    pub fn set_commit_message(
        &mut self,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_message_generating = false;
        if let Some(editor) = self.file_action_editor.as_ref() {
            if matches!(editor.mode, FileActionEditorMode::CommitAll) {
                editor
                    .input
                    .update(cx, |input, cx| input.set_value(message, window, cx));
            }
        }
        cx.notify();
    }

    /// 生成失败时仅复位按钮状态，不打断用户手写。
    pub fn commit_message_generation_failed(&mut self, cx: &mut Context<Self>) {
        self.commit_message_generating = false;
        cx.notify();
    }

    /// 推送当前分支；无上游时按默认 remote 建立跟踪。
    pub fn push_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        if self.file_operation_running {
            return;
        }
        self.file_operation_running = true;
        let task = cx.background_spawn(async move { crate::git::push_current_branch(&repository) });
        let entity = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let Some(entity) = entity.upgrade() else {
                    return;
                };
                entity.update(cx, |this, cx| {
                    this.file_operation_running = false;
                    match result {
                        Ok(()) => {
                            window.push_notification(
                                Notification::success(
                                    t!("WorkspaceExplorer.push.pushed").to_string(),
                                )
                                .autohide(true),
                                cx,
                            );
                        }
                        Err(error) => {
                            let message = error.to_string();
                            this.error = Some(message.clone());
                            window.push_notification(
                                Notification::error(message).autohide(false),
                                cx,
                            );
                        }
                    }
                    this.refresh_after_branch_operation(cx);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn commit_all(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        if self.file_operation_running {
            return;
        }
        self.file_operation_running = true;
        let task =
            cx.background_spawn(async move { crate::git::commit_all(&repository, &message) });
        let entity = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let Some(entity) = entity.upgrade() else {
                    return;
                };
                entity.update(cx, |this, cx| {
                    this.file_operation_running = false;
                    match result {
                        Ok(()) => {
                            window.push_notification(
                                Notification::success(
                                    t!("WorkspaceExplorer.commit.committed").to_string(),
                                )
                                .autohide(true),
                                cx,
                            );
                        }
                        Err(error) => {
                            let message = error.to_string();
                            this.error = Some(message.clone());
                            window.push_notification(
                                Notification::error(message).autohide(false),
                                cx,
                            );
                        }
                    }
                    this.refresh_after_branch_operation(cx);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub fn create_worktree(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let project_root = self.root.clone();
        let task =
            cx.background_spawn(async move { create_worktree(&repository, &project_root, None) });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| match result {
                Ok(created) => this.apply_root_change(created.path, cx),
                Err(error) => {
                    this.error = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 切换到某个已注册 worktree 的工作目录。
    pub fn switch_worktree(&mut self, worktree_root: PathBuf, cx: &mut Context<Self>) {
        // 主工作区的 `path` 即根；链接 worktree 的 `path` 就是其目录。
        if worktree_root == self.root {
            cx.notify();
            return;
        }
        self.apply_root_change(worktree_root, cx);
    }

    /// 切换到最近列表里的任意工作区根目录。
    pub fn switch_workspace(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if root == self.root {
            cx.notify();
            return;
        }
        self.apply_root_change(root, cx);
    }

    /// 删除 worktree 前的确认（会丢弃该工作区未提交的改动）。
    pub(super) fn confirm_remove_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.file_confirmation = Some(ExplorerConfirmation {
            operation: ExplorerConfirmationOperation::RemoveWorktree(path),
            message: t!("WorkspaceExplorer.worktree.remove_confirm", name = name).to_string(),
        });
        cx.notify();
    }

    /// 删除一个受管理的 worktree，并刷新列表。
    pub fn remove_worktree(&mut self, worktree_root: PathBuf, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        let entity = cx.entity().downgrade();
        let task =
            cx.background_spawn(
                async move { crate::git::remove_worktree(&repository, &worktree_root) },
            );
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.error = None,
                    Err(error) => this.error = Some(error.to_string()),
                }
                this.refresh_workspace(cx);
            });
        })
        .detach();
    }

    pub fn follows_terminal_cwd(&self) -> bool {
        self.follow_terminal_cwd
    }

    pub fn set_root_from_terminal(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if !should_sync_terminal_root(
            self.follow_terminal_cwd,
            &self.root,
            &root,
            self.repository.is_some(),
        ) {
            return;
        }
        self.apply_root_change(root, cx);
    }

    pub fn set_root_manually(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.follow_terminal_cwd = false;
        if self.root != root {
            self.apply_root_change(root, cx);
        } else {
            cx.notify();
        }
    }

    pub fn set_follow_terminal_cwd(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.follow_terminal_cwd == enabled {
            return;
        }
        self.follow_terminal_cwd = enabled;
        if enabled {
            cx.emit(WorkspaceExplorerEvent::SyncTerminalCwd);
        }
        cx.notify();
    }

    pub fn choose_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().clone();
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            multiple: false,
            directories: true,
            prompt: Some(t!("WorkspaceExplorer.frame.choose_root").to_string().into()),
        });
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = prompt.await else {
                    return;
                };
                let Some(path) = paths.first().cloned() else {
                    return;
                };
                let _ = view.update_in(cx, |this, _window, cx| {
                    this.set_root_manually(path, cx);
                });
            })
            .detach();
    }

    fn apply_root_change(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.root = root;
        // 旧根下锚定的快照 ref 与新根无关，随记录一起作废；逐会话发一条空列表，
        // 免得宿主视图里留着点了没反应的「回到这一轮」入口。
        // 审阅与回滚两份记录一起清掉了：两者都要把「哪些轮还有入口」的全量列表
        // 重发一遍，否则页脚上会留着指向已经不存在快照的按钮。会话 id 取两份的并集。
        let mut dropped_sessions: Vec<String> = self.turn_checkpoints.keys().cloned().collect();
        for review in &self.turn_reviews {
            if !dropped_sessions.contains(&review.session_id) {
                dropped_sessions.push(review.session_id.clone());
            }
        }
        self.reset_workspace_state();
        for session_id in dropped_sessions {
            cx.emit(WorkspaceExplorerEvent::RestorableTurnsChanged {
                session_id: session_id.clone(),
                turn_ids: Vec::new(),
            });
            cx.emit(WorkspaceExplorerEvent::ReviewsChanged {
                session_id,
                turn_ids: Vec::new(),
            });
        }
        self.refresh(cx);
        cx.emit(WorkspaceExplorerEvent::RootChanged(self.root.clone()));
    }

    fn reset_workspace_state(&mut self) {
        self.listings.clear();
        self.expanded.clear();
        self.loading_directories.clear();
        self.selected_path = None;
        self.selected_change_path = None;
        self.file_clipboard = None;
        self.repository = None;
        self.branch_manager = None;
        self.changes.clear();
        self.worktrees.clear();
        self.last_checkpoints.clear();
        self.turn_reviews.clear();
        self.turn_checkpoints.clear();
        self.ignore_matcher = None;
        self.git_loading = false;
        self.git_refresh_pending = false;
        self.file_action_editor = None;
        self.file_confirmation = None;
        self.file_operation_running = false;
        self.file_action_subscription = None;
    }

    pub fn set_theme(&mut self, theme: WorkspaceTheme, cx: &mut Context<Self>) {
        self.theme = theme;
        if let Some(manager) = self.branch_manager.as_ref() {
            manager.update(cx, |manager, cx| manager.set_theme(theme, cx));
        }
        self.editor
            .update(cx, |editor, cx| editor.set_theme(theme, cx));
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(manager) = self.branch_manager.as_ref() {
            manager.update(cx, |manager, cx| manager.reload(cx));
        }
        self.refresh_workspace(cx);
    }

    /// Refreshes repository and file state after an operation initiated by the
    /// branch manager. The manager refreshes itself before calling this method,
    /// so updating it again here would recursively lease the same GPUI entity.
    pub(super) fn refresh_after_branch_operation(&mut self, cx: &mut Context<Self>) {
        self.refresh_workspace(cx);
    }

    fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        let generation = self.refresh_generation;
        self.loading = true;
        self.git_loading = false;
        self.git_refresh_pending = false;
        self.error = None;
        self.git_error = None;
        let root = self.root.clone();
        let show_hidden = self.show_hidden;
        let show_ignored = self.show_ignored;
        let backend = self.backend.clone();
        let task =
            cx.background_spawn(
                async move { load_workspace(root, show_hidden, show_ignored, backend) },
            );
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                if this.refresh_generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(snapshot) => {
                        let previous = this.repository.as_ref().map(|repo| repo.root.clone());
                        this.apply_snapshot(snapshot);
                        let current = this.repository.as_ref().map(|repo| repo.root.clone());
                        // 仓库是异步发现的：装机那一帧 `repository()` 还是 None，
                        // 宿主若只看一次就会把「不是 Git 仓库」永久缓存下来。
                        // 这里在句柄真正变化时补一条事件，宿主据此重读分支 / worktree。
                        if previous != current {
                            cx.emit(WorkspaceExplorerEvent::RepositoryChanged);
                        }
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_snapshot(&mut self, snapshot: WorkspaceSnapshot) {
        if self.repository.as_ref().map(|repository| &repository.root) != Some(&snapshot.root) {
            self.branch_manager = None;
        }
        self.root = snapshot.root.clone();
        self.listings.clear();
        self.listings.insert(snapshot.root, snapshot.entries);
        self.expanded.clear();
        self.loading_directories.clear();
        self.selected_path = None;
        self.repository = snapshot.repository;
        self.changes = snapshot.changes;
        self.worktrees = snapshot.worktrees;
        // 基线不在这里恢复：它只属于某个会话，而快照加载时没有会话上下文。
        // 各会话的基线在 [`Self::capture_turn_finished`] 里按需从 ref 取回。
        if self
            .selected_change_path
            .as_ref()
            .is_some_and(|selected| !self.changes.iter().any(|change| &change.path == selected))
        {
            self.selected_change_path = None;
        }
        self.ignore_matcher = snapshot.ignore_matcher;
        self.git_loading = false;
        self.git_refresh_pending = false;
    }

    fn refresh_git(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        if self.git_loading {
            self.git_refresh_pending = true;
            return;
        }
        self.git_loading = true;
        self.git_refresh_pending = false;
        self.git_error = None;
        let generation = self.refresh_generation;
        let repository_root = repository.root.clone();
        let task = cx.background_spawn(async move { load_changes(&repository) });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                let current = GitResultIdentity {
                    generation: this.refresh_generation,
                    repository: this.repository.as_ref().map(|repo| repo.root.as_path()),
                };
                let result_identity = GitResultIdentity {
                    generation,
                    repository: Some(&repository_root),
                };
                if !accepts_git_result(current, result_identity) {
                    return;
                }
                this.git_loading = false;
                match result {
                    Ok(changes) => {
                        if this.selected_change_path.as_ref().is_some_and(|selected| {
                            !changes.iter().any(|change| &change.path == selected)
                        }) {
                            this.selected_change_path = None;
                        }
                        this.changes = changes;
                    }
                    Err(error) => this.git_error = Some(error.to_string()),
                }
                let refresh_again = this.git_refresh_pending;
                this.git_refresh_pending = false;
                cx.notify();
                if refresh_again {
                    this.refresh_git(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_directory(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.expanded.remove(&path) {
            cx.notify();
            return;
        }
        self.expanded.insert(path.clone());
        if self.listings.contains_key(&path) || self.loading_directories.contains(&path) {
            cx.notify();
            return;
        }
        self.loading_directories.insert(path.clone());
        let generation = self.refresh_generation;
        let task_path = path.clone();
        let show_hidden = self.show_hidden;
        let show_ignored = self.show_ignored;
        let matcher = self.ignore_matcher.clone();
        let backend = self.backend.clone();
        let task = cx.background_spawn(async move {
            backend.read_directory(&task_path, matcher.as_deref(), show_hidden, show_ignored)
        });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = entity.update(cx, |this, cx| {
                if this.refresh_generation != generation {
                    return;
                }
                this.loading_directories.remove(&path);
                match result {
                    Ok(entries) => {
                        this.listings.insert(path.clone(), entries);
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// 打开（或聚焦已打开的）某个文件编辑器标签页。
    pub fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_path = Some(path.clone());
        self.editor
            .update(cx, |editor, cx| editor.open_file(path, window, cx));
        cx.emit(WorkspaceExplorerEvent::DocumentRequested);
        cx.notify();
    }

    /// 供资源管理器文件行点击使用：当开启 `show_frame_controls`（终端侧栏）时，
    /// 先发出 `FileRowClicked` 让宿主按配置决定走独立浮窗还是嵌入式切换；
    /// 非终端侧栏（如 AI 工作台）直接走嵌入式切换。
    pub(super) fn toggle_file_row(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_path = Some(path.clone());
        self.selected_change_path = None;
        if self.show_frame_controls {
            cx.emit(WorkspaceExplorerEvent::FileRowClicked(path));
            cx.notify();
            return;
        }
        let opened = self
            .editor
            .update(cx, |editor, cx| editor.toggle_file(path, window, cx));
        if opened {
            cx.emit(WorkspaceExplorerEvent::DocumentRequested);
        }
        cx.notify();
    }

    /// 打开（或聚焦已打开的）某条 Git 变更的 diff 标签页。
    pub fn open_change(&mut self, change: GitChange, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        self.selected_change_path = Some(change.path.clone());
        self.editor.update(cx, |editor, cx| {
            editor.open_diff(GitDiffRequest { repository, change }, window, cx);
        });
        cx.emit(WorkspaceExplorerEvent::DocumentRequested);
        cx.notify();
    }

    /// 供资源管理器 Git 变更行点击使用：若该变更的 diff 正是当前激活标签页，再次点击则关闭它；
    /// 否则打开或切换到该 diff。
    pub(super) fn toggle_change_row(
        &mut self,
        change: GitChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.repository.clone() else {
            return;
        };
        self.selected_path = None;
        self.selected_change_path = Some(change.path.clone());
        let opened = self.editor.update(cx, |editor, cx| {
            editor.toggle_diff(GitDiffRequest { repository, change }, window, cx)
        });
        if opened {
            cx.emit(WorkspaceExplorerEvent::DocumentRequested);
        }
        cx.notify();
    }

    /// 打开某个「改动文件」的审阅视图。
    ///
    /// `turn_id` 是用户点的那一处属于哪一轮（轮次页脚、工具卡都会给）。给了就裁
    /// **那一轮**的快照 —— 同一个文件在不同轮次改出来的不是同一份 diff；给不出来
    /// （历史恢复的轮次没有 turn id）才退到最近一轮，聊胜于无。
    ///
    /// 三个来源按可信度排序：
    ///
    /// 1. 该轮审阅快照里该文件那一段——Review 面板展示的就是这份 diff；
    /// 2. 本轮还没结束、或该轮没留下快照（未纳入版本控制、快照捕获失败）时，
    ///    退到 Git 变更里同名文件相对 HEAD 的 diff；
    /// 3. 两条都落空（路径对不上、非 Git 目录）才退回打开文件本身。
    ///
    /// 第 3 档不是顺手加的：审阅入口必须点了有事发生，但也**不能**用空 diff 冒充
    /// 「这个文件没改」——那恰恰是这个入口之前的样子（点了只打开源文件，看不出
    /// 哪里变了，再点一次连源文件都已经在前台，于是「点了没反应」）。
    pub fn open_review_file(
        &mut self,
        session_id: &str,
        path: String,
        turn_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let requested = PathBuf::from(path.as_str());
        if let Some(patch) = self.review_patch_for(session_id, &requested, turn_id) {
            self.editor.update(cx, |editor, cx| {
                editor.open_review_diff(requested, patch, window, cx);
            });
            cx.emit(WorkspaceExplorerEvent::DocumentRequested);
            cx.notify();
            return;
        }
        if let Some(change) = self.change_for_path(&path) {
            self.open_change(change, window, cx);
            return;
        }
        self.open_file(PathBuf::from(path), window, cx);
    }

    /// 某一轮快照 patch 里该文件那一段。
    ///
    /// 用哪一份快照由 [`review_for_open`] 决定：优先用户点的那一轮，该轮没有快照
    /// 或调用方给不出轮次时退到最近一轮。
    fn review_patch_for(
        &self,
        session_id: &str,
        path: &Path,
        turn_id: Option<&str>,
    ) -> Option<String> {
        let review = review_for_open(&self.turn_reviews, session_id, turn_id)?;
        let section = self
            .relative_candidates(path)
            .into_iter()
            .find_map(|relative| patch_section_for_path(&review.diff, &relative))?;
        Some(section.to_owned())
    }

    /// Git 变更列表里与该路径对应的那条；仓库不存在或路径不在变更里时为 `None`。
    ///
    /// 仓库不存在要返回 `None` 而不是「随便挑一条」：`open_change` 在没有仓库时
    /// 会静默返回，那正好又造出一个「点了没反应」。
    fn change_for_path(&self, path: &str) -> Option<GitChange> {
        self.repository.as_ref()?;
        let candidates = self.relative_candidates(Path::new(path));
        self.changes
            .iter()
            .find(|change| {
                let change_path = change.path.to_string_lossy();
                candidates
                    .iter()
                    .any(|wanted| same_path(&change_path, wanted))
            })
            .cloned()
    }

    /// 请求路径相对「工作区根」「仓库根」的两种候选写法（按此优先级）。
    fn relative_candidates(&self, path: &Path) -> Vec<String> {
        let mut roots = vec![self.root.as_path()];
        if let Some(repository) = self.repository.as_ref() {
            roots.push(repository.root.as_path());
        }
        review::relative_candidates(path, &roots)
    }
}

#[derive(Clone, Copy)]
struct GitResultIdentity<'a> {
    generation: u64,
    repository: Option<&'a Path>,
}

fn accepts_git_result(current: GitResultIdentity<'_>, result: GitResultIdentity<'_>) -> bool {
    current.generation == result.generation && current.repository == result.repository
}

fn should_update_root(current: &Path, requested: &Path, in_repository: bool) -> bool {
    current != requested && !(in_repository && requested.starts_with(current))
}

fn should_sync_terminal_root(
    follow_terminal_cwd: bool,
    current: &Path,
    requested: &Path,
    in_repository: bool,
) -> bool {
    follow_terminal_cwd && should_update_root(current, requested, in_repository)
}

/// 审阅入口该裁哪一份快照。
///
/// 用户点了哪一轮就取哪一轮 —— 同一个文件在第 2 轮和第 5 轮改出来的不是同一份
/// diff，拿最近一轮冒充会答错。只有**给不出轮次**（历史恢复的轮次没有 turn id），
/// 或那一轮压根没留下快照（非 Git 目录、捕获失败）时，才退到最近一轮：
/// 聊胜于无，而且这两条路上本来也没有更准的答案。
fn review_for_open<'a>(
    reviews: &'a [WorktreeReviewSnapshot],
    session_id: &str,
    turn_id: Option<&str>,
) -> Option<&'a WorktreeReviewSnapshot> {
    turn_id
        .and_then(|turn_id| review_for_turn(reviews, session_id, turn_id))
        .or_else(|| reviews.last())
}

/// 指定会话某一轮的审阅快照。
///
/// 一轮的 diff 得从**该轮**的快照里裁：同一个文件在第 2 轮和第 5 轮改出来的不是
/// 同一份 diff；拿最近一轮冒充会答错，而那正是「点历史轮的文件看不到那一刻改动」
/// 的根子。
fn review_for_turn<'a>(
    reviews: &'a [WorktreeReviewSnapshot],
    session_id: &str,
    turn_id: &str,
) -> Option<&'a WorktreeReviewSnapshot> {
    reviews
        .iter()
        .rev()
        .find(|review| review.session_id == session_id && review.turn_id == turn_id)
}

/// 本轮 diff 的基线：只认**同一个会话**自己的上一轮。
///
/// 别的会话的基线不是「本轮之前」。抽成自由函数是为了能不开窗口就测掉这条约束。
fn turn_baseline(checkpoints: &HashMap<String, String>, session_id: &str) -> Option<String> {
    checkpoints.get(session_id).cloned()
}

/// 从持久 ref 读回某个会话的基线；读不到或读失败都当作「没有基线」。
///
/// 读不出来只会让这一轮算不出 diff（相当于首轮），比让整次捕获失败强。
fn baseline_from_ref(repository: &GitRepository, session_id: &str) -> Option<String> {
    match session_baseline(repository, session_id) {
        Ok(baseline) => baseline,
        Err(error) => {
            tracing::warn!(session_id = %session_id, "读取会话基线失败: {error}");
            None
        }
    }
}

/// 某一轮能不能摆出「查看改动」：既要真的属于这一轮，也要有非空 diff。
///
/// 两个条件分属两层：`review_for_turn` 保证「不拿别的轮冒充」，这里再筛掉
/// **空 diff**——首轮没有基线、或这一轮压根没改文件时快照算出来是空的，
/// 入口摆出来点开只有一片空白，不如不摆。抽成自由函数是为了能不开窗口就测掉。
fn openable_review<'a>(
    reviews: &'a [WorktreeReviewSnapshot],
    session_id: &str,
    turn_id: &str,
) -> Option<&'a WorktreeReviewSnapshot> {
    review_for_turn(reviews, session_id, turn_id).filter(|review| !review.diff.trim().is_empty())
}

/// 某个会话里可以摆出「查看改动」入口的轮次（按捕获先后）。
///
/// 审阅入口与回滚入口依据不同：回滚要有锚得住的 git ref，审阅只要 diff 真算出来
/// （见 [`openable_review`]）。两者共用一份过滤的话，某一轮锚定失败就会连带把
/// 「查看改动」一起吞掉。
fn reviewed_turn_ids_of(reviews: &[WorktreeReviewSnapshot], session_id: &str) -> Vec<String> {
    reviews
        .iter()
        .filter(|review| review.session_id == session_id)
        .filter(|review| !review.diff.trim().is_empty())
        .map(|review| review.turn_id.clone())
        .collect()
}

/// 丢掉第 `turn_id` 轮**之后**的审阅快照，第 `turn_id` 轮自己留着。
///
/// 与 [`truncate_checkpoints_after`] 同步：回到第 N 轮之后，第 N 轮之后的 diff
/// 不再对应磁盘上的任何状态，留着只会让审阅入口裁出一份从未存在过的改动。
/// 别的会话的快照与这条时间线无关，原地保留。
fn drop_reviews_after(reviews: &mut Vec<WorktreeReviewSnapshot>, session_id: &str, turn_id: &str) {
    let Some(index) = reviews
        .iter()
        .position(|review| review.session_id == session_id && review.turn_id == turn_id)
    else {
        return;
    };
    let stale = reviews.split_off(index + 1);
    reviews.extend(
        stale
            .into_iter()
            .filter(|review| review.session_id != session_id),
    );
}

fn truncate_checkpoints_after(
    checkpoints: &mut HashMap<String, Vec<TurnCheckpoint>>,
    session_id: &str,
    turn_id: &str,
) -> Vec<String> {
    let Some(turns) = checkpoints.get_mut(session_id) else {
        return Vec::new();
    };
    let Some(index) = turns.iter().position(|turn| turn.turn_id == turn_id) else {
        return Vec::new();
    };
    // 保留到该轮（含）为止；被截掉的那些不再属于这条时间线。
    turns
        .split_off(index + 1)
        .into_iter()
        .map(|turn| turn.turn_id)
        .collect()
}

#[cfg(test)]
mod tests;
