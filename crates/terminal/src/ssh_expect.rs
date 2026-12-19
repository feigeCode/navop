//! SSH 交互终端中的 expect/send 自动应答。
//!
//! 规则来自钥匙串凭据的「自动登录（Expect）」配置，只在引用该凭据的 SSH 会话里生效，
//! 不参与 SSH 协议认证。应答的对象是远端输出里**正在等待输入的提示行**，典型场景：
//!
//! - 通道打开后设备 CLI 的登录提示：`Username:` → `Password:`；
//! - 会话中途命令行工具的凭据提示，例如 `git clone https://…` 的
//!   `Username for 'https://github.com':` → `Password for 'https://alice@github.com':`。
//!
//! 步骤按顺序执行，密码只应答「本次序列里已经应答过用户名提示」之后的下一个密码提示，
//! 所以 `sudo`、`su` 这类单独出现的密码提示不会拿到密码（它们由提权自动填入负责）。
//! 写明了用途的密码提示（`Password for 'https://…':`）可以单独开始一个序列。
//!
//! 每个序列应答完后会重新待命，同一条连接里后面的提示会继续被应答；同一个提示在
//! 刚应答完不久又原样出现时视为凭据被拒，交给用户处理。

mod prompt_line;
#[cfg(test)]
mod security_tests;
mod send;
mod step;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use anyhow::Result;
use one_core::storage::{SshAccountExpect, TerminalExpectSend};

use prompt_line::PromptLine;
use step::{ExpectStep, compile_step};

/// 首段输出到达后，最多等这么久登录提示；到期没有提示就视为这次连接不需要自动登录。
pub(crate) const LOGIN_PROMPT_GRACE: Duration = Duration::from_secs(2);
/// 应答完一步后，最多等这么久下一步的提示；超时就放弃这个序列。
const STEP_GAP: Duration = Duration::from_secs(60);
/// 上一个序列应答完之后，同样的提示在这个时间内再次出现，视为凭据被拒。
const REJECT_WINDOW: Duration = Duration::from_secs(10);
/// 单次会话最多自动应答的次数，防止误判后无限往远端写内容。
const MAX_ANSWERS: u32 = 32;

struct CompletedSequence {
    prompts: Vec<Vec<u8>>,
    answered_at: Instant,
}

pub(crate) struct SshLoginExpect {
    /// 按执行顺序排列的步骤：用户名在前，密码在后。
    steps: Vec<ExpectStep>,
    /// 正在等待的步骤下标；等于 `steps.len()` 表示当前没有进行中的序列。
    next_step: usize,
    /// 进行中的序列里上一次应答的时间。
    answered_at: Option<Instant>,
    /// 没有配置用户名规则时，登录阶段内的密码提示可以单独开始一个序列。
    initial_password_allowed: bool,
    /// 登录阶段的截止时间。
    login_deadline: Option<Instant>,
    /// 登录阶段是否已结束，用来放行 Shell Integration 注入和初始化命令。
    login_phase_done: bool,
    /// 当前序列里已经应答的提示。
    sequence: Vec<Vec<u8>>,
    /// 上一个应答完的序列，用来识别凭据被拒后的重试。
    last_completed: Option<CompletedSequence>,
    answers: u32,
    rejected_logged: bool,
    prompt: PromptLine,
}

impl SshLoginExpect {
    pub(crate) fn new(
        config: &SshAccountExpect,
        username: &str,
        password: Option<&str>,
    ) -> Result<Self> {
        let mut steps = Vec::with_capacity(2);
        compile_into(
            &mut steps,
            "username",
            &config.username,
            (!username.is_empty()).then_some(username),
        )?;
        compile_into(&mut steps, "password", &config.password, password)?;

        Ok(Self {
            initial_password_allowed: steps.len() == 1 && config.username.expect.is_empty(),
            login_phase_done: steps.is_empty(),
            steps,
            next_step: 0,
            answered_at: None,
            login_deadline: None,
            sequence: Vec::new(),
            last_completed: None,
            answers: 0,
            rejected_logged: false,
            prompt: PromptLine::default(),
        })
    }

    /// 观察一段解码后的终端输出，命中提示时返回要写回远端的内容。
    pub(crate) fn advance(&mut self, data: &[u8], now: Instant) -> Vec<Vec<u8>> {
        if data.is_empty() || self.steps.is_empty() {
            return Vec::new();
        }
        self.prompt.push(data);
        self.expire_login_phase(now);
        self.abandon_stalled_sequence(now);
        let line = self.prompt.candidate().to_vec();
        let Some(step) = self.step_for_line(&line, now) else {
            self.note_rejected_repeat(&line, now);
            return Vec::new();
        };
        self.answer(step, &line, now)
    }

    /// 登录阶段是否已结束：规则都应答完了，或者输出到达后没再等到登录提示。
    ///
    /// Shell Integration 注入和初始化命令要等它结束，避免把命令输进还在等账号的登录提示。
    pub(crate) fn is_complete(&self) -> bool {
        self.login_phase_done
    }

    /// 没有新输出时的超时入口，让登录阶段按时间到期，而不是等下一段输出。
    pub(crate) fn on_timeout(&mut self, now: Instant) {
        self.expire_login_phase(now);
    }

    /// 距离登录阶段到期的剩余时间；登录阶段已经结束时返回 `None`。
    pub(crate) fn time_to_login_deadline(&self, now: Instant) -> Option<Duration> {
        self.login_deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    fn expire_login_phase(&mut self, now: Instant) {
        if self.login_phase_done {
            return;
        }
        let deadline = *self.login_deadline.get_or_insert(now + LOGIN_PROMPT_GRACE);
        if now < deadline {
            return;
        }
        // 到期仍没等到登录提示，或者登录序列没走完：结束登录阶段，回到空闲。
        self.login_phase_done = true;
        self.reset_sequence();
    }

    fn abandon_stalled_sequence(&mut self, now: Instant) {
        let stalled = self
            .answered_at
            .is_some_and(|answered_at| now.duration_since(answered_at) > STEP_GAP);
        if stalled {
            self.reset_sequence();
        }
    }

    fn reset_sequence(&mut self) {
        self.next_step = self.steps.len();
        self.answered_at = None;
        self.sequence.clear();
        self.login_deadline = None;
        self.initial_password_allowed = false;
    }

    fn step_for_line(&self, line: &[u8], now: Instant) -> Option<usize> {
        if self.answers >= MAX_ANSWERS || self.is_rejected_repeat(line, now) {
            return None;
        }
        match self.steps.get(self.next_step) {
            Some(waiting) => waiting.matches(line).then_some(self.next_step),
            None => self.sequence_start(line),
        }
    }

    /// 空闲状态下，哪种提示可以开始一个新的序列：用户名提示，或者写明了用途的密码
    /// 提示。没有配置用户名规则时，登录阶段内的任何密码提示都可以开始序列。
    fn sequence_start(&self, line: &[u8]) -> Option<usize> {
        let starts_with_username = self.steps.len() > 1 && self.steps[0].matches(line);
        if starts_with_username {
            return Some(0);
        }
        let password = self.steps.last()?;
        let by_password = password.is_dedicated_prompt(line)
            || (self.initial_password_allowed && password.matches(line));
        by_password.then_some(self.steps.len() - 1)
    }

    pub(crate) fn awaiting_manual_retry(&self, now: Instant) -> bool {
        self.is_rejected_repeat(self.prompt.candidate(), now)
    }

    fn is_rejected_repeat(&self, line: &[u8], now: Instant) -> bool {
        self.last_completed.as_ref().is_some_and(|last| {
            now.duration_since(last.answered_at) < REJECT_WINDOW
                && last.prompts.iter().any(|prompt| prompt == line)
        })
    }

    fn note_rejected_repeat(&mut self, line: &[u8], now: Instant) {
        if self.rejected_logged || !self.is_rejected_repeat(line, now) {
            return;
        }
        self.rejected_logged = true;
        tracing::info!(
            target: "terminal.ssh.expect",
            prompt = %String::from_utf8_lossy(line).escape_debug(),
            "刚应答过的提示紧接着再次出现，判定凭据被拒，本轮交给用户输入"
        );
    }

    fn answer(&mut self, step: usize, line: &[u8], now: Instant) -> Vec<Vec<u8>> {
        let Some(expected) = self.steps.get(step) else {
            return Vec::new();
        };
        let send = expected.send().to_vec();
        self.answers += 1;
        self.answered_at = Some(now);
        self.rejected_logged = false;
        self.prompt.consume();
        self.sequence.push(line.to_vec());
        self.next_step = step + 1;
        if self.next_step < self.steps.len() {
            if !self.login_phase_done {
                self.login_deadline = Some(now + STEP_GAP);
            }
        } else {
            self.complete_sequence(now);
        }
        tracing::debug!(
            target: "terminal.ssh.expect",
            step,
            prompt = %String::from_utf8_lossy(line).escape_debug(),
            "已自动应答 SSH 终端提示"
        );
        vec![send]
    }

    fn complete_sequence(&mut self, now: Instant) {
        self.last_completed = Some(CompletedSequence {
            prompts: std::mem::take(&mut self.sequence),
            answered_at: now,
        });
        self.login_phase_done = true;
        self.reset_sequence();
    }
}

fn compile_into(
    steps: &mut Vec<ExpectStep>,
    name: &str,
    rule: &TerminalExpectSend,
    fallback: Option<&str>,
) -> Result<()> {
    if let Some(compiled) = compile_step(name, rule, fallback)? {
        steps.push(compiled);
    }
    Ok(())
}
