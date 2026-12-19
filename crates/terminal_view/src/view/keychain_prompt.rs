//! Match one username rule, then bind the password step to that account and target.
//! Only the active terminal may consume the response. User input cancels pending work.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use one_core::storage::{
    CredentialRepository, GlobalStorageState, LoginCandidate as KeychainPickerEntry,
};
use terminal::normalize_controlled_credential_prompt;

use super::TerminalView;

/// 同一提示行在该时间窗口内不再重复自动填写，防止密码错误时死循环。
const AUTO_FILL_COOLDOWN: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PromptKind {
    Username,
    Password,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DetectedPrompt {
    pub(super) kind: PromptKind,
    pub(super) line: String,
    /// 可选的资源主机/URL（例如 `https://sh-code.mthreads.com`），用于浮窗标题展示与排序。
    pub(super) resource: Option<String>,
}

#[derive(Default)]
pub(super) struct KeychainPromptState {
    pub(super) sensitive: bool,
    selected: Option<usize>,
    scroll: gpui::UniformListScrollHandle,
    pending: Option<gpui::Task<()>>,
    generation: u64,
    awaiting_reply: Option<usize>,
    failed: bool,
    input_row: Option<usize>,
    login: Option<Login>,
    observed_row: Option<usize>,
    pub(super) active_prompt: Option<DetectedPrompt>,
    pub(super) entries: Vec<KeychainPickerEntry>,
    /// 用户刚刚针对同一条提示手动关掉浮窗，避免同一行持续刷新再次弹出。
    dismissed_line: Option<String>,
    /// 上一次自动填写的提示与时间，用于冷却防死循环。
    last_auto_filled: [Option<(String, Instant)>; 2],
    /// 用户上一次在浮窗中选中的钥匙串 ID（选完用户名后，紧接着密码提示优先置顶它）。
    last_picked_id: Option<i64>,
    /// 上一次已经处理过的活跃行，避免 Wakeup 反复查库。
    last_observed_line: Option<String>,
}

impl KeychainPromptState {
    fn recently_sent(&self, prompt: &DetectedPrompt, now: Instant) -> bool {
        self.last_auto_filled[prompt.kind as usize]
            .as_ref()
            .is_some_and(|(line, at)| {
                line == &prompt.line && now.duration_since(*at) < AUTO_FILL_COOLDOWN
            })
    }

    fn observe_line(&mut self, line: &str, row: usize) -> bool {
        let same = self.last_observed_line.as_deref() == Some(line);
        if same && self.observed_row == Some(row) {
            return false;
        }
        if same {
            self.dismissed_line = None;
        }
        self.last_observed_line = Some(line.to_owned());
        self.observed_row = Some(row);
        true
    }

    pub(super) fn dismiss(&mut self) {
        self.pending.take();
        self.entries.clear();
        self.selected = None;
        if let Some(prompt) = self.active_prompt.take() {
            self.dismissed_line = Some(prompt.line);
        }
    }

    pub(super) fn manual_input(&mut self, data: &[u8]) {
        self.login = None;
        self.awaiting_reply = None;
        self.input_row = if self.sensitive && !data.iter().any(|byte| matches!(byte, 3 | 13 | 10)) {
            self.observed_row
        } else {
            None
        };
        if !self.sensitive || data.contains(&3) {
            self.failed = false;
            self.last_auto_filled = Default::default();
        } else {
            self.failed = true;
        }
    }
}

/// 从终端最近输出里提取当前等待输入的最后一行非空文本，并判断是否为凭据提示。
pub(super) fn detect_credential_prompt(recent_text: &str) -> Option<DetectedPrompt> {
    let last_line = recent_text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?
        .trim();

    let normalized = normalize_controlled_credential_prompt(last_line);
    if normalized.is_none() && !(last_line.ends_with(':') || last_line.ends_with('：')) {
        return None;
    }

    // 过滤 shell 提示符（如 `user@host:~$` 或含路径的普通行），只认明确的凭据提示。
    let lower = normalized.unwrap_or(last_line).to_ascii_lowercase();
    let kind = if is_username_prompt(&lower) {
        PromptKind::Username
    } else if is_password_prompt(&lower) {
        PromptKind::Password
    } else {
        return None;
    };

    let resource = extract_resource_hint(last_line);
    Some(DetectedPrompt {
        kind,
        line: last_line.to_string(),
        resource,
    })
}

fn is_username_prompt(lower: &str) -> bool {
    lower.starts_with("username for ")
        || lower == "username:"
        || lower == "login:"
        || lower.ends_with(" login:")
        || lower.ends_with(" username:")
        || lower == "user name:"
        || lower == "account:"
        || lower == "账号："
        || lower == "账号:"
        || lower == "user:"
        || lower.starts_with("enter username")
        || lower.starts_with("用户名")
}

// Broader than autofill recognition. Never use this heuristic to send credentials.
fn sensitive_line(line: &str) -> bool {
    let line = line.trim_end().to_lowercase();
    line.ends_with([':', '：'])
        && [
            "password",
            "passwd",
            "passphrase",
            "passcode",
            "verification code",
            "密码",
            "口令",
            "验证码",
        ]
        .iter()
        .any(|word| line.contains(word))
}

#[test]
fn sensitive_input_blocks_history_without_enabling_autofill() {
    for line in [
        "[sudo] password for alice: ",
        "密码：",
        "Enter passphrase for key 'id':",
    ] {
        assert!(sensitive_line(line));
    }
    assert!(!sensitive_line("$ sudo -i"));
}

fn is_password_prompt(lower: &str) -> bool {
    lower.starts_with("password for ")
        || lower.starts_with("passphrase for ")
        || lower == "password:"
        || lower.starts_with("enter password")
        || lower.starts_with("enter passphrase")
        || lower.ends_with("'s password:")
        || lower.starts_with("[sudo] password")
        || lower.starts_with("密码")
}

fn extract_resource_hint(line: &str) -> Option<String> {
    let start = line.find("for ")? + 4;
    let rest = line[start..]
        .trim()
        .trim_end_matches([':', '：'])
        .trim()
        .trim_matches('\'')
        .trim_matches('"');
    (!rest.is_empty()).then(|| rest.to_string())
}

fn failed(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "authentication failed",
        "authentication failure",
        "login incorrect",
        "permission denied",
        "access denied",
        "invalid username",
        "invalid password",
        "incorrect password",
        "try again",
        "认证失败",
        "登录失败",
        "密码错误",
        "用户名错误",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

fn target(prompt: &DetectedPrompt) -> Option<url::Url> {
    let url = url::Url::parse(prompt.resource.as_deref()?).ok()?;
    (url.has_host() && url.password().is_none()).then_some(url)
}

fn precise(pattern: &str, prompt: &DetectedPrompt) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() || pattern.len() > 512 {
        return false;
    }
    if pattern.eq_ignore_ascii_case(&prompt.line)
        || normalize_controlled_credential_prompt(&prompt.line)
            .is_some_and(|normalized| pattern.eq_ignore_ascii_case(normalized))
    {
        return true;
    }
    if let Some(url) = target(prompt) {
        let host = url.host_str().unwrap_or_default();
        if pattern.replace("\\.", ".").eq_ignore_ascii_case(host) {
            return true;
        }
    }
    let controlled = normalize_controlled_credential_prompt(&prompt.line).is_some();
    if (!controlled && !pattern.contains(':') && !pattern.contains('：'))
        || pattern.contains(".*")
        || pattern.contains(".+")
        || !pattern.chars().any(char::is_alphabetic)
    {
        return false;
    }
    // The form examples omit anchors. Require the entire prompt to match.
    regex::RegexBuilder::new(&format!(r"\A(?:{pattern})\z"))
        .size_limit(128 * 1024)
        .build()
        .is_ok_and(|re| {
            (re.is_match(&prompt.line)
                || normalize_controlled_credential_prompt(&prompt.line)
                    .is_some_and(|normalized| re.is_match(normalized)))
                && !re.is_match(":")
                && !re.is_match("other:")
        })
}

#[derive(Clone)]
struct Login {
    account: KeychainPickerEntry,
    prompt: DetectedPrompt,
    started: Instant,
}

impl Login {
    fn accepts_controlled_sequence(&self, prompt: &DetectedPrompt) -> bool {
        normalize_controlled_credential_prompt(&self.prompt.line) == Some("USERNAME:")
            && normalize_controlled_credential_prompt(&prompt.line) == Some("PASSWORD:")
            && precise(&self.account.username_rule, &self.prompt)
            && (self.account.password_rule.trim().is_empty()
                || precise(&self.account.password_rule, prompt))
    }

    fn accepts(&self, prompt: &DetectedPrompt) -> bool {
        if self.started.elapsed() > Duration::from_secs(60)
            || !self.account.has_password
            || prompt.kind != PromptKind::Password
            || prompt.line.to_ascii_lowercase().contains("passphrase")
            || (!self.account.password_rule.trim().is_empty()
                && !precise(&self.account.password_rule, prompt))
        {
            return false;
        }
        if self.accepts_controlled_sequence(prompt) {
            return true;
        }
        match (target(&self.prompt), target(prompt)) {
            (Some(user), Some(mut pass)) => {
                if !pass.username().is_empty()
                    && Some(pass.username()) != self.account.username.as_deref()
                {
                    return false;
                }
                pass.set_username("").is_ok() && user == pass
            }
            (None, None) => {
                self.prompt.resource.is_none()
                    && prompt.resource.is_none()
                    && matches!(
                        prompt.line.to_ascii_lowercase().as_str(),
                        "password:" | "密码:" | "密码：" | "enter password:"
                    )
            }
            _ => false,
        }
    }
}

fn may_begin_credential_prompt(line: &str, context: usize, sensitive: bool) -> bool {
    sensitive
        || context != 0
        || line.ends_with([':', '：'])
        || normalize_controlled_credential_prompt(line).is_some()
}

fn unique_user(
    prompt: &DetectedPrompt,
    entries: &[KeychainPickerEntry],
) -> Option<KeychainPickerEntry> {
    if prompt.kind != PromptKind::Username {
        return None;
    }
    let mut hits = entries
        .iter()
        .filter(|entry| precise(&entry.username_rule, prompt));
    let first = hits.next()?;
    hits.next().is_none().then(|| first.clone())
}

fn candidates(
    repo: &CredentialRepository,
    prompt: &DetectedPrompt,
    preferred: Option<i64>,
) -> Vec<KeychainPickerEntry> {
    let mut entries = repo.login_candidates().unwrap_or_default();
    entries.retain(|item| match prompt.kind {
        PromptKind::Username => item
            .username
            .as_ref()
            .is_some_and(|name| !name.trim().is_empty()),
        PromptKind::Password => item.has_password,
    });
    entries.sort_by(|a, b| {
        (Some(a.id) != preferred, &a.name).cmp(&(Some(b.id) != preferred, &b.name))
    });
    entries
}

impl TerminalView {
    pub(super) fn sync_keychain_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) || self.credential_capture.is_some() {
            self.keychain_prompt = Default::default();
            return;
        }
        let terminal = self.terminal.read(cx);
        let proxy = terminal.scroll_proxy();
        let state = &mut self.keychain_prompt;
        if state.generation != terminal.connection_generation() {
            *state = KeychainPromptState {
                generation: terminal.connection_generation(),
                ..Default::default()
            };
        }
        let context = if state.awaiting_reply.is_some() { 3 } else { 0 };
        let Some((row, line, previous, offset)) = proxy.try_prompt_lines(context) else {
            return;
        };
        let line = line.trim();
        let rejected = state.awaiting_reply.is_some_and(|start| {
            failed(line)
                || previous
                    .lines()
                    .rev()
                    .take(row.saturating_sub(start).max(1))
                    .any(failed)
        });
        let blocked =
            terminal.owns_login_prompt() || line.to_ascii_lowercase().starts_with("[sudo]");
        if blocked {
            state.dismiss();
            state.login = None;
            state.awaiting_reply = None;
        }
        let changed = state.observe_line(line, row);
        if !changed && !rejected {
            return;
        }
        if changed && !may_begin_credential_prompt(line, context, state.sensitive) {
            return;
        }
        let editing = state.sensitive && state.input_row == Some(row);
        if !editing {
            state.input_row = None;
        }
        state.dismiss();
        state.dismissed_line = None;
        let detected = detect_credential_prompt(line);
        state.sensitive = editing || detected.is_some() || sensitive_line(line);
        if rejected
            || terminal.awaiting_manual_retry()
            || (blocked && detected.is_some())
            || (state.login.is_some()
                && detected
                    .as_ref()
                    .is_some_and(|p| p.kind == PromptKind::Username))
        {
            state.failed = true;
            state.awaiting_reply = None;
            state.login = None;
        }
        let echo = state.login.as_ref().is_some_and(|login| {
            let name = login.account.username.as_deref().unwrap_or_default();
            line.strip_prefix(&login.prompt.line)
                .is_some_and(|tail| name.starts_with(tail.trim()))
                || name == line
        });
        if !line.is_empty()
            && detected.is_none()
            && !rejected
            && !echo
            && !["Password:", "password:", "密码："]
                .iter()
                .any(|prefix| prefix.starts_with(line))
        {
            state.login = None;
            state.awaiting_reply = None;
            if line.ends_with(['$', '#', '>', '%']) {
                state.failed = false;
                state.last_auto_filled = Default::default();
            }
        }
        if state.sensitive {
            self.dismiss_history_prompt();
            self.typed_history_pending = None;
            self.typed_history_awaiting = None;
        }
        if blocked || editing || offset != 0 {
            return;
        }
        if let Some(prompt) = detected {
            self.resolve_login(prompt, None, cx);
        }
    }

    fn resolve_login(
        &mut self,
        prompt: DetectedPrompt,
        choice: Option<KeychainPickerEntry>,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = cx
            .try_global::<GlobalStorageState>()
            .and_then(|s| s.storage.get::<CredentialRepository>())
        else {
            return;
        };
        let state = &mut self.keychain_prompt;
        let row = state.observed_row;
        let generation = state.generation;
        let automatic = !state.failed
            && !state.recently_sent(&prompt, Instant::now())
            && !(prompt.kind == PromptKind::Username && state.last_auto_filled[0].is_some());
        let login = state.login.clone();
        let preferred = state.last_picked_id;
        let manual = choice.is_some();
        state.pending = Some(cx.spawn(async move |this, cx| {
            let request = prompt.clone();
            let (entries, answer) = cx
                .background_executor()
                .spawn(async move {
                    let mut entries = Vec::new();
                    let selected = if choice.is_some() {
                        choice
                    } else if automatic && request.kind == PromptKind::Password {
                        login.filter(|l| l.accepts(&request)).map(|l| l.account)
                    } else if automatic {
                        entries = candidates(&repo, &request, preferred);
                        unique_user(&request, &entries)
                    } else {
                        None
                    };
                    let answer = selected.and_then(|item| {
                        let value = match request.kind {
                            PromptKind::Username => item.username.clone(),
                            PromptKind::Password => repo.login_password(&item).ok().flatten(),
                        }?;
                        (!value.is_empty() && !value.contains(['\r', '\n', '\0']))
                            .then_some((item, value))
                    });
                    if answer.is_none()
                        && entries.is_empty()
                        && !(automatic && !manual && request.kind == PromptKind::Username)
                    {
                        entries = candidates(&repo, &request, preferred);
                    }
                    (entries, answer)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let terminal = this.terminal.read(cx);
                if !this.accepts_live_terminal_input(cx)
                    || this.credential_capture.is_some()
                    || generation != terminal.connection_generation()
                    || terminal.owns_login_prompt()
                {
                    return;
                }
                let Some((current, line, _, offset)) = terminal.scroll_proxy().try_prompt_lines(0)
                else {
                    return;
                };
                if row != Some(current) || offset != 0 || line.trim() != prompt.line {
                    return;
                }
                if !manual && answer.is_some() && terminal.awaiting_manual_retry() {
                    this.keychain_prompt.failed = true;
                    this.resolve_login(prompt, None, cx);
                    return;
                }
                let state = &mut this.keychain_prompt;
                if let Some((item, value)) = answer {
                    state.last_auto_filled[prompt.kind as usize] =
                        Some((prompt.line.clone(), Instant::now()));
                    state.last_picked_id = Some(item.id);
                    state.awaiting_reply = row;
                    state.failed = prompt.kind == PromptKind::Password;
                    state.login = (prompt.kind == PromptKind::Username).then(|| Login {
                        account: item,
                        prompt,
                        started: Instant::now(),
                    });
                    let mut bytes = value.into_bytes();
                    bytes.push(b'\r');
                    terminal.write(&bytes);
                } else if !entries.is_empty() {
                    state.awaiting_reply = None;
                    state.login = None;
                    state.entries = entries;
                    state.scroll = Default::default();
                    state.active_prompt = Some(prompt);
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn dismiss_keychain_prompt(&mut self, cx: &mut Context<Self>) {
        let visible = self.keychain_prompt.active_prompt.is_some();
        self.keychain_prompt.dismiss();
        if visible {
            cx.notify();
        }
    }

    fn apply_keychain_picker_choice(
        &mut self,
        entry_id: i64,
        kind: PromptKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.keychain_prompt;
        let Some(prompt) = state.active_prompt.clone().filter(|p| p.kind == kind) else {
            return;
        };
        let Some(item) = state.entries.iter().find(|e| e.id == entry_id).cloned() else {
            return;
        };
        state.dismiss();
        self.resolve_login(prompt, Some(item), cx);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub(super) fn handle_keychain_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::command_bar_model::{SelectionDirection, bounded_selection};
        if !self.accepts_live_terminal_input(cx) || self.terminal.read(cx).owns_login_prompt() {
            return false;
        }
        let Some(_) = self.picker_layout() else {
            return false;
        };
        let state = &mut self.keychain_prompt;
        let mods = event.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt || mods.shift || self.ime_state.is_some() {
            return false;
        }
        match event.keystroke.key.as_str() {
            key @ ("up" | "down") => {
                let direction = if key == "down" {
                    SelectionDirection::Next
                } else {
                    SelectionDirection::Previous
                };
                state.selected = bounded_selection(state.entries.len(), state.selected, direction);
                if let Some(index) = state.selected {
                    state
                        .scroll
                        .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
                }
            }
            "enter" => {
                let Some(index) = state.selected else {
                    return false;
                };
                let Some(prompt) = &state.active_prompt else {
                    return false;
                };
                let id = state.entries[index].id;
                let kind = prompt.kind;
                self.apply_keychain_picker_choice(id, kind, window, cx);
            }
            "escape" => self.dismiss_keychain_prompt(cx),
            _ => return false,
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn picker_layout(&self) -> Option<PickerLayout> {
        self.keychain_prompt.active_prompt.as_ref()?;
        let frame = &self.terminal_frame_snapshot;
        if frame.display_offset != 0
            || frame.cursor_screen_line < 0
            || self.credential_capture.is_some()
        {
            return None;
        }
        picker_layout(
            self.terminal_bounds.size,
            gpui::point(
                self.line_margin_width() + self.cell_width * frame.cursor_column as f32,
                self.line_height * frame.cursor_screen_line as f32,
            ),
            self.line_height,
            self.keychain_prompt.entries.len(),
        )
    }

    pub(super) fn render_keychain_prompt_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.keychain_prompt.active_prompt.as_ref()?;
        let layout = self.picker_layout()?;

        let theme = cx.theme();
        let kind = prompt.kind;
        let kind_label = match kind {
            PromptKind::Username => "用户名",
            PromptKind::Password => "密码",
        };
        let subtitle = prompt
            .resource
            .as_deref()
            .unwrap_or(prompt.line.as_str())
            .to_string();
        let view = cx.entity();

        let rows = gpui::uniform_list(
            "keychain-picker-list",
            self.keychain_prompt.entries.len(),
            cx.processor(
                move |this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                    let theme = cx.theme();
                    let view = cx.entity();
                    range
                        .filter_map(|index| {
                            let entry = this.keychain_prompt.entries.get(index)?;
                            let entry_id = entry.id;
                            let selected = this.keychain_prompt.selected == Some(index);
                            let view = view.clone();
                            Some(
                                h_flex()
                                    .id(SharedString::from(format!("keychain-pick-{entry_id}")))
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .h(px(PICKER_ROW_HEIGHT))
                                    .flex_shrink_0()
                                    .when(selected, |row| row.bg(theme.primary.opacity(0.18)))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme.muted))
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        cx.stop_propagation();
                                        view.update(cx, |this, cx| {
                                            this.apply_keychain_picker_choice(
                                                entry_id, kind, window, cx,
                                            );
                                        });
                                    })
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .text_xs()
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(entry.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(theme.primary)
                                            .child(format!("填入{kind_label}")),
                                    )
                                    .into_any_element(),
                            )
                        })
                        .collect::<Vec<_>>()
                },
            ),
        )
        .h(layout.list_height)
        .w_full()
        .track_scroll(&self.keychain_prompt.scroll);

        let close_view = view.clone();
        Some(
            div()
                .absolute()
                .left(layout.left)
                .top(layout.top)
                .w(layout.width)
                .occlude()
                .rounded_md()
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .shadow_lg()
                .p_2()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .pb_1()
                                .border_b_1()
                                .border_color(theme.border)
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.foreground)
                                                .child(format!("选择{kind_label}  ↑↓  Enter  Esc")),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("keychain-prompt-dismiss")
                                        .px_1()
                                        .rounded_sm()
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .hover(|style| style.bg(theme.muted))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            cx.stop_propagation();
                                            close_view.update(cx, |this, cx| {
                                                this.dismiss_keychain_prompt(cx);
                                            });
                                        })
                                        .child("×"),
                                ),
                        )
                        .child(rows),
                )
                .into_any_element(),
        )
    }
}

use gpui::{Pixels, Point, Size};

const PICKER_ROW_HEIGHT: f32 = 32.0;

struct PickerLayout {
    left: Pixels,
    top: Pixels,
    width: Pixels,
    list_height: Pixels,
}

fn picker_layout(
    size: Size<Pixels>,
    caret: Point<Pixels>,
    line: Pixels,
    count: usize,
) -> Option<PickerLayout> {
    let gap = px(5.0);
    let header = px(68.0);
    let width = size.width.min(px(320.0));
    let left = caret.x.min(size.width - width).max(px(0.0));
    let above = caret.y - gap;
    let below = size.height - caret.y - line - gap;
    let desired = px(PICKER_ROW_HEIGHT) * count.min(6) as f32;
    let list_height = desired.min(above.max(below) - header);
    if count == 0 || width <= px(0.0) || list_height < px(24.0) || caret.y >= size.height {
        return None;
    }
    let top = if below >= header + list_height {
        caret.y + line + gap
    } else {
        above - header - list_height
    };
    Some(PickerLayout {
        left,
        top,
        width,
        list_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_near_input_flips_and_clamps_in_split_panes() {
        let size = gpui::size(px(420.0), px(400.0));
        let below = picker_layout(size, gpui::point(px(60.0), px(20.0)), px(20.0), 2).unwrap();
        assert_eq!(below.left, px(60.0));
        assert_eq!(below.top, px(45.0));
        let above = picker_layout(size, gpui::point(px(390.0), px(375.0)), px(20.0), 14).unwrap();
        assert_eq!(above.left + above.width, size.width);
        assert_eq!(above.top + above.list_height + px(68.0), px(370.0));
        assert!(picker_layout(size, gpui::point(px(0.0), px(0.0)), px(20.0), 0).is_none());
    }

    #[test]
    fn password_step_does_not_reset_username_retry_protection() {
        let mut state = KeychainPromptState::default();
        let now = Instant::now();
        let login = detect_credential_prompt("login:").unwrap();
        let password = detect_credential_prompt("Password:").unwrap();
        state.last_auto_filled[login.kind as usize] = Some((login.line.clone(), now));
        assert!(!state.recently_sent(&password, now));
        state.last_auto_filled[password.kind as usize] = Some((password.line, now));
        assert!(state.recently_sent(&login, now));
        assert!(!state.recently_sent(&login, now + AUTO_FILL_COOLDOWN));
    }

    #[test]
    fn repeated_login_prompt_is_distinct_from_repainting_the_same_row() {
        let mut state = KeychainPromptState::default();
        assert!(state.observe_line("Username:", 4));
        state.active_prompt = detect_credential_prompt("Username:");
        state.dismiss();
        assert!(!state.observe_line("Username:", 4));
        assert!(state.dismissed_line.is_some());
        assert!(state.observe_line("Username:", 6));
        assert!(state.dismissed_line.is_none());
    }

    #[test]
    fn detects_git_https_username_and_password_prompts() {
        let user = detect_credential_prompt(
            "Cloning into 'MTJPEGSDK'...\nUsername for 'https://sh-code.mthreads.com': ",
        )
        .expect("should detect git username prompt");
        assert_eq!(user.kind, PromptKind::Username);
        assert_eq!(
            user.resource.as_deref(),
            Some("https://sh-code.mthreads.com")
        );

        let pass = detect_credential_prompt("Password for 'https://alice@sh-code.mthreads.com': ")
            .expect("should detect git password prompt");
        assert_eq!(pass.kind, PromptKind::Password);
        assert_eq!(
            pass.resource.as_deref(),
            Some("https://alice@sh-code.mthreads.com")
        );
    }

    #[test]
    fn controlled_fields_support_colon_and_explicit_no_colon_rules() {
        for rule in [
            r"(?i)(?:login|username)\s*:",
            r"(?i)^<< USERNAME >>$",
            "USERNAME:",
        ] {
            let prompt = detect_credential_prompt("  << USERNAME >>  ").unwrap();
            assert_eq!(prompt.kind, PromptKind::Username);
            assert_eq!(prompt.line, "<< USERNAME >>");
            assert!(precise(rule, &prompt), "{rule}");
        }
        let prompt = detect_credential_prompt("<< PASSWORD >>").unwrap();
        assert_eq!(prompt.kind, PromptKind::Password);
        assert!(precise(r"(?i)password\s*:", &prompt));
        assert!(precise(r"(?i)^<< PASSWORD >>$", &prompt));
    }

    #[test]
    fn controlled_fields_must_be_complete_standalone_lines() {
        for line in [
            "note << USERNAME >> suffix",
            "prefix << USERNAME >>",
            "<< USERNAME >> suffix",
            "<< USERNAME >>:",
            "<< USERNAME >",
            "<< USER >>",
            "<<  USERNAME  >>",
            "note << PASSWORD >> suffix",
            "<< PASSWORD >> suffix",
        ] {
            assert!(detect_credential_prompt(line).is_none(), "{line}");
        }
    }

    #[test]
    fn controlled_fields_pass_the_sync_prompt_gate() {
        assert!(may_begin_credential_prompt("<< USERNAME >>", 0, false));
        assert!(may_begin_credential_prompt("<< PASSWORD >>", 0, false));
        assert!(!may_begin_credential_prompt(
            "note << USERNAME >>",
            0,
            false
        ));
        assert!(!may_begin_credential_prompt("plain output", 0, false));
    }

    #[test]
    fn controlled_username_can_continue_to_the_matching_password() {
        let entry = KeychainPickerEntry {
            id: 42,
            username: Some("alice".into()),
            username_rule: r"(?i)(?:login|username)\s*:".into(),
            password_rule: r"(?i)password\s*:".into(),
            has_password: true,
            ..Default::default()
        };
        let login = Login {
            account: entry,
            prompt: detect_credential_prompt("<< USERNAME >>").unwrap(),
            started: Instant::now(),
        };
        assert!(login.accepts(&detect_credential_prompt("<< PASSWORD >>").unwrap()));
        assert!(login.accepts(&detect_credential_prompt("Password:").unwrap()));

        let mut wrong_account = login.clone();
        wrong_account.account.username_rule = "Other:".into();
        assert!(!wrong_account.accepts(&detect_credential_prompt("<< PASSWORD >>").unwrap()));
    }

    #[test]
    fn manual_input_retires_pending_login_and_keeps_password_private() {
        let mut state = KeychainPromptState::default();
        state.observe_line("Username:", 7);
        state.sensitive = true;
        state.awaiting_reply = Some(7);
        state.login = Some(Login {
            account: Default::default(),
            prompt: detect_credential_prompt("Username:").unwrap(),
            started: Instant::now(),
        });
        state.manual_input(b"a");
        assert!(state.login.is_none() && state.awaiting_reply.is_none());
        assert_eq!(state.input_row, Some(7));
        assert!(state.failed && state.sensitive);
        state.manual_input(b"\r");
        assert_eq!(state.input_row, None);
        assert!(state.failed);
    }

    #[test]
    fn form_examples_match_complete_prompts() {
        let username = detect_credential_prompt("Username:").unwrap();
        let password = detect_credential_prompt("Password:").unwrap();
        assert!(precise(r"(?i)(?:login|username)\s*:", &username));
        assert!(precise(r"(?i)password\s*:", &password));
        assert!(!precise(r"(?i)name\s*:", &username));
        assert!(!precise(r"\w+:", &username));
    }

    #[test]
    fn retry_markers_and_password_rules_are_checked() {
        for marker in [
            "Login incorrect",
            "Authentication failed",
            "Permission denied",
            "密码错误",
        ] {
            assert!(failed(marker));
        }
        let mut login = Login {
            account: KeychainPickerEntry {
                has_password: true,
                ..Default::default()
            },
            prompt: detect_credential_prompt("login:").unwrap(),
            started: Instant::now(),
        };
        let password = detect_credential_prompt("Password:").unwrap();
        assert!(login.accepts(&password));
        assert!(!login.accepts(&detect_credential_prompt("[sudo] password for root:").unwrap()));
        login.account.password_rule = "Other:".to_owned();
        assert!(!login.accepts(&password));
    }

    #[test]
    fn ignores_regular_shell_output() {
        assert!(detect_credential_prompt("user@host:~$ ls -la").is_none());
        assert!(detect_credential_prompt("Cloning into 'MTJPEGSDK'...").is_none());
    }

    #[test]
    fn auto_fills_from_any_keychain_entry_matching_expect_rule() {
        let entry = KeychainPickerEntry {
            id: 42,
            username: Some("alice".into()),
            username_rule: r"sh-code\.mthreads\.com".into(),
            has_password: true,
            ..Default::default()
        };
        let prompt =
            detect_credential_prompt("Username for 'https://sh-code.mthreads.com':").unwrap();
        assert_eq!(unique_user(&prompt, &[entry.clone()]).unwrap().id, 42);
        assert!(unique_user(&prompt, &[entry.clone(), entry.clone()]).is_none());
        for rule in ["Username", ".*", "^.*:$", "[", "mthreads.com"] {
            assert!(!precise(rule, &prompt));
        }
        let login = Login {
            account: entry,
            prompt,
            started: Instant::now(),
        };
        for (line, expected) in [
            ("Password for 'https://alice@sh-code.mthreads.com':", true),
            ("Password for 'https://bob@sh-code.mthreads.com':", false),
            (
                "Password for 'https://alice@sh-code.mthreads.com.evil':",
                false,
            ),
            ("Password:", false),
        ] {
            assert_eq!(
                login.accepts(&detect_credential_prompt(line).unwrap()),
                expected
            );
        }
    }
}
