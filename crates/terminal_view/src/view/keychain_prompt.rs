//! 终端凭据提示自动填写与钥匙串选择浮窗（WindTerm 风格）。
//!
//! 当本地或 SSH 终端出现 `Username for 'https://...':`、`Password for 'https://...':`
//! 等交互式凭据提示时：
//! 1. 先按全部钥匙串里的 Expect 规则（`ssh_expect.username` / `ssh_expect.password`）
//!    自动匹配；命中即自动回填（同一提示 10 秒内不再重复自动填入，避免密码错误死循环）。
//! 2. 若未能自动匹配，则在终端右下角弹出浮窗，列出全部钥匙串供用户一键选择发送
//!    用户名或密码；如果用户选择了某条钥匙串发送用户名，会记住该条目作为下一次密码提示的优先推荐。

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use one_core::storage::{
    CredentialEntry, CredentialRepository, GlobalStorageState, traits::Repository,
};
use regex::Regex;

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

#[derive(Clone, Debug)]
pub(super) struct KeychainPickerEntry {
    pub(super) id: i64,
    pub(super) name: String,
    pub(super) username: Option<String>,
    pub(super) password: Option<String>,
    pub(super) expect_username_send: Option<String>,
    pub(super) expect_password_send: Option<String>,
}

impl KeychainPickerEntry {
    fn from_credential(entry: CredentialEntry) -> Option<Self> {
        let id = entry.id?;
        let expect_username_send = (!entry.ssh_expect.username.send.trim().is_empty())
            .then(|| entry.ssh_expect.username.send);
        let expect_password_send = (!entry.ssh_expect.password.send.trim().is_empty())
            .then(|| entry.ssh_expect.password.send);
        Some(Self {
            id,
            name: entry.name,
            username: entry.username.filter(|value| !value.is_empty()),
            password: entry.password.filter(|value| !value.is_empty()),
            expect_username_send,
            expect_password_send,
        })
    }

    pub(super) fn value_for(&self, kind: PromptKind) -> Option<&str> {
        match kind {
            PromptKind::Username => self
                .expect_username_send
                .as_deref()
                .or(self.username.as_deref()),
            PromptKind::Password => self
                .expect_password_send
                .as_deref()
                .or(self.password.as_deref()),
        }
    }
}

#[derive(Default)]
pub(super) struct KeychainPromptState {
    pub(super) active_prompt: Option<DetectedPrompt>,
    pub(super) entries: Vec<KeychainPickerEntry>,
    /// 用户刚刚针对同一条提示手动关掉浮窗，避免同一行持续刷新再次弹出。
    dismissed_line: Option<String>,
    /// 上一次自动填写的提示与时间，用于冷却防死循环。
    last_auto_filled: Option<(String, Instant)>,
    /// 用户上一次在浮窗中选中的钥匙串 ID（选完用户名后，紧接着密码提示优先置顶它）。
    last_picked_id: Option<i64>,
    /// 上一次已经处理过的活跃行，避免 Wakeup 反复查库。
    last_observed_line: Option<String>,
}

impl KeychainPromptState {
    pub(super) fn dismiss(&mut self) {
        if let Some(prompt) = self.active_prompt.take() {
            self.dismissed_line = Some(prompt.line);
        }
    }

    pub(super) fn clear_if_line_changed(&mut self, current_line: &str) {
        if let Some(prompt) = self.active_prompt.as_ref() {
            if prompt.line != current_line {
                self.active_prompt = None;
            }
        }
        if self
            .dismissed_line
            .as_deref()
            .is_some_and(|line| line != current_line)
        {
            self.dismissed_line = None;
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

    if !(last_line.ends_with(':') || last_line.ends_with('：')) {
        return None;
    }

    // 过滤 shell 提示符（如 `user@host:~$` 或含路径的普通行），只认明确的凭据提示。
    let lower = last_line.to_ascii_lowercase();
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
        || lower == "user:"
        || lower.starts_with("enter username")
        || lower.starts_with("用户名")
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

/// 尝试在全部钥匙串的 Expect 规则里自动匹配当前提示行。
pub(super) fn find_auto_fill_value(
    prompt: &DetectedPrompt,
    credentials: &[CredentialEntry],
) -> Option<(i64, String)> {
    for entry in credentials {
        let Some(id) = entry.id else {
            continue;
        };
        let step = match prompt.kind {
            PromptKind::Username => &entry.ssh_expect.username,
            PromptKind::Password => &entry.ssh_expect.password,
        };
        let pattern = step.expect.trim();
        let send = if !step.send.is_empty() {
            step.send.as_str()
        } else {
            match prompt.kind {
                PromptKind::Username => entry.username.as_deref().unwrap_or(""),
                PromptKind::Password => entry.password.as_deref().unwrap_or(""),
            }
        };
        if pattern.is_empty() || send.is_empty() {
            continue;
        }
        if expect_matches_prompt(pattern, &prompt.line) {
            return Some((id, send.to_string()));
        }
    }
    None
}

fn expect_matches_prompt(pattern: &str, line: &str) -> bool {
    if let Ok(regex) = Regex::new(pattern) {
        if regex.is_match(line) {
            return true;
        }
    }
    line.to_ascii_lowercase()
        .contains(&pattern.to_ascii_lowercase())
}

fn sort_picker_entries(
    entries: &mut [KeychainPickerEntry],
    prompt: &DetectedPrompt,
    last_picked_id: Option<i64>,
) {
    let resource_lower = prompt
        .resource
        .as_deref()
        .map(|value| value.to_ascii_lowercase());
    entries.sort_by_key(|entry| {
        let is_last = last_picked_id == Some(entry.id);
        let has_value = entry.value_for(prompt.kind).is_some();
        let name_matches_resource = resource_lower.as_deref().is_some_and(|res| {
            let name = entry.name.to_ascii_lowercase();
            !name.is_empty() && (res.contains(&name) || name.contains(res))
        });
        (
            std::cmp::Reverse(is_last),
            std::cmp::Reverse(name_matches_resource),
            std::cmp::Reverse(has_value),
            entry.name.clone(),
        )
    });
}

impl TerminalView {
    /// 在终端输出变化时检测凭据提示：先用全部钥匙串的 Expect 规则自动填写，
    /// 若未匹配到则弹出钥匙串选择浮窗。
    pub(super) fn sync_keychain_prompt(&mut self, cx: &mut Context<Self>) {
        if !self.accepts_live_terminal_input(cx) || self.credential_capture.is_some() {
            self.keychain_prompt.active_prompt = None;
            return;
        }

        // 解析线程持锁时不能阻塞 UI；保留检测状态，等待下一次 Wakeup。
        let Some(recent) = self.terminal.read(cx).scroll_proxy().try_recent_text(4) else {
            return;
        };
        let current_line = recent
            .text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::trim)
            .unwrap_or("");

        self.keychain_prompt.clear_if_line_changed(current_line);

        if self.keychain_prompt.last_observed_line.as_deref() == Some(current_line) {
            return;
        }
        self.keychain_prompt.last_observed_line = Some(current_line.to_string());

        let Some(prompt) = detect_credential_prompt(&recent.text) else {
            self.keychain_prompt.active_prompt = None;
            return;
        };

        if self.keychain_prompt.dismissed_line.as_deref() == Some(prompt.line.as_str()) {
            return;
        }

        let credentials = load_all_credentials(cx);
        let now = Instant::now();
        let in_cooldown =
            self.keychain_prompt
                .last_auto_filled
                .as_ref()
                .is_some_and(|(line, at)| {
                    line == &prompt.line && now.duration_since(*at) < AUTO_FILL_COOLDOWN
                });

        if !in_cooldown {
            if let Some((cred_id, value)) = find_auto_fill_value(&prompt, &credentials) {
                self.keychain_prompt.last_auto_filled = Some((prompt.line.clone(), now));
                self.keychain_prompt.last_picked_id = Some(cred_id);
                self.keychain_prompt.active_prompt = None;
                let mut payload = value.into_bytes();
                payload.push(b'\r');
                self.write_to_pty(payload, cx);
                return;
            }
        }

        let mut picker_entries: Vec<KeychainPickerEntry> = credentials
            .into_iter()
            .filter_map(KeychainPickerEntry::from_credential)
            .collect();
        if picker_entries.is_empty() {
            self.keychain_prompt.active_prompt = None;
            return;
        }
        sort_picker_entries(
            &mut picker_entries,
            &prompt,
            self.keychain_prompt.last_picked_id,
        );
        self.keychain_prompt.entries = picker_entries;
        self.keychain_prompt.active_prompt = Some(prompt);
    }

    pub(super) fn dismiss_keychain_prompt(&mut self, cx: &mut Context<Self>) {
        if self.keychain_prompt.active_prompt.is_some() {
            self.keychain_prompt.dismiss();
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
        let Some(value) = self
            .keychain_prompt
            .entries
            .iter()
            .find(|entry| entry.id == entry_id)
            .and_then(|entry| entry.value_for(kind))
            .map(str::to_string)
        else {
            return;
        };
        self.keychain_prompt.last_picked_id = Some(entry_id);
        self.keychain_prompt.dismiss();
        let mut payload = value.into_bytes();
        payload.push(b'\r');
        self.write_to_pty(payload, cx);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub(super) fn render_keychain_prompt_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prompt = self.keychain_prompt.active_prompt.as_ref()?;
        if self.keychain_prompt.entries.is_empty() {
            return None;
        }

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

        let rows = self
            .keychain_prompt
            .entries
            .iter()
            .take(8)
            .map(|entry| {
                let entry_id = entry.id;
                let has_value = entry.value_for(kind).is_some();
                let username_hint = entry.username.clone().unwrap_or_default();
                let view = view.clone();
                h_flex()
                    .id(SharedString::from(format!("keychain-pick-{entry_id}")))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .when(has_value, |this| {
                        this.cursor_pointer()
                            .hover(|style| style.bg(theme.muted))
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                view.update(cx, |this, cx| {
                                    this.apply_keychain_picker_choice(entry_id, kind, window, cx);
                                });
                            })
                    })
                    .when(!has_value, |this| this.opacity(0.45))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(entry.name.clone()),
                            )
                            .when(!username_hint.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(username_hint),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(if has_value {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            })
                            .child(if has_value {
                                format!("填入{kind_label}")
                            } else {
                                format!("无{kind_label}")
                            }),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();

        let close_view = view.clone();
        Some(
            div()
                .absolute()
                .right(px(14.0))
                .bottom(px(14.0))
                .w(px(300.0))
                .max_h(px(280.0))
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
                                                .child(format!("从钥匙串选择{kind_label}")),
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
                        .child(v_flex().gap_1().children(rows)),
                )
                .into_any_element(),
        )
    }
}

fn load_all_credentials(cx: &gpui::App) -> Vec<CredentialEntry> {
    let Some(storage) = cx.try_global::<GlobalStorageState>() else {
        return Vec::new();
    };
    let Some(repo) = storage.storage.get::<CredentialRepository>() else {
        return Vec::new();
    };
    repo.list().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::storage::{SshAccountExpect, TerminalExpectSend};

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
    fn ignores_regular_shell_output() {
        assert!(detect_credential_prompt("user@host:~$ ls -la").is_none());
        assert!(detect_credential_prompt("Cloning into 'MTJPEGSDK'...").is_none());
    }

    #[test]
    fn auto_fills_from_any_keychain_entry_matching_expect_rule() {
        let mut entry = CredentialEntry::new("mthreads git");
        entry.id = Some(42);
        entry.username = Some("alice".into());
        entry.password = Some("secret".into());
        entry.ssh_expect = SshAccountExpect {
            username: TerminalExpectSend {
                expect: "sh-code\\.mthreads\\.com".into(),
                send: "alice".into(),
            },
            password: TerminalExpectSend {
                expect: "sh-code\\.mthreads\\.com".into(),
                send: "secret".into(),
            },
            ..Default::default()
        };
        let prompt = detect_credential_prompt("Username for 'https://sh-code.mthreads.com': ")
            .expect("prompt");
        assert_eq!(
            find_auto_fill_value(&prompt, &[entry]),
            Some((42, "alice".to_string()))
        );
    }
}
