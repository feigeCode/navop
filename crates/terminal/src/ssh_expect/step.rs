//! 自动登录里的一个步骤：一条 expect 正则、要发送的内容，以及判断某一行输出
//! 是不是这个步骤在等的提示。

use anyhow::{Context as _, Result, bail};
use one_core::storage::TerminalExpectSend;
use regex::bytes::Regex;

use crate::normalize_controlled_credential_prompt;

use super::prompt_line::{is_prompt_like, resource_prompt_parts};
use super::send::compile_login_send;

pub(super) struct ExpectStep {
    regex: Regex,
    send: Vec<u8>,
}

/// 把钥匙串里的一条 expect/send 配置编译成步骤。
///
/// 返回 `None` 表示这一步不需要执行：expect 和 send 都为空，或者 send 为空且当前
/// 连接没有可以回退使用的运行时账号/密码。
pub(super) fn compile_step(
    name: &str,
    step: &TerminalExpectSend,
    fallback: Option<&str>,
) -> Result<Option<ExpectStep>> {
    if step.expect.is_empty() {
        if step.send.is_empty() {
            return Ok(None);
        }
        bail!("SSH {name} expect is required when send is configured");
    }

    let regex = Regex::new(&step.expect)
        .with_context(|| format!("invalid SSH {name} expect regular expression"))?;
    if regex.is_match(b"") {
        bail!("SSH {name} expect regular expression cannot match empty input");
    }

    let Some(value) = resolve_send(&step.send, fallback) else {
        // 可复用的凭据可能给密码认证定义了密码提示，而当前连接用的是密钥或 agent。
        // 没有明确的发送内容时没有可以安全应答的值，跳过这一步，而不是让连接失败。
        return Ok(None);
    };
    Ok(Some(ExpectStep {
        regex,
        send: compile_login_send(value),
    }))
}

fn resolve_send<'a>(send: &'a str, fallback: Option<&'a str>) -> Option<&'a str> {
    if !send.is_empty() {
        return Some(send);
    }
    fallback.filter(|value| !value.is_empty())
}

impl ExpectStep {
    /// 这一行是否是本步骤在等的提示。
    pub(super) fn matches(&self, line: &[u8]) -> bool {
        if std::str::from_utf8(line)
            .ok()
            .and_then(normalize_controlled_credential_prompt)
            .is_some_and(|prompt| self.regex.is_match(prompt.as_bytes()))
        {
            return true;
        }
        if let Some((credential, colon)) = resource_prompt_parts(line) {
            // Git 资源提示只能按明确的凭据名称匹配简写规则，不能从 URL 中匹配凭据词。
            let prompt = [credential, colon].concat();
            return self.regex.is_match(&prompt)
                || self
                    .regex
                    .find(line)
                    .is_some_and(|found| found.start() == 0 && found.end() == line.len());
        }
        if !is_prompt_like(line) {
            // 不以冒号结尾的提示只能靠正则自己锚定到行尾，例如 `login>\s*$`。
            return self
                .regex
                .find(line)
                .is_some_and(|found| found.end() == line.len());
        }
        self.regex.is_match(line)
    }

    /// 只有明确向网络资源索取密码或口令、且符合配置正则的提示才可单独应答。
    pub(super) fn is_dedicated_prompt(&self, line: &[u8]) -> bool {
        let Some((credential, _)) = resource_prompt_parts(line) else {
            return false;
        };
        (credential.eq_ignore_ascii_case(b"password")
            || credential.eq_ignore_ascii_case(b"passphrase"))
            && self.matches(line)
    }

    pub(super) fn send(&self) -> &[u8] {
        &self.send
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(expect: &str) -> ExpectStep {
        compile_step(
            "test",
            &TerminalExpectSend {
                expect: expect.to_string(),
                send: "value".to_string(),
            },
            None,
        )
        .unwrap()
        .expect("configured step")
    }

    #[test]
    fn matches_prompt_lines_by_regex() {
        let username = step(r"(?i)(?:login|username)\s*:");
        assert!(username.matches(b"login:"));
        assert!(username.matches(b"Username for 'https://github.com':"));
        assert!(!username.matches(b"  User Name :"));
        assert!(!username.matches(b"Last login: today"));
        assert!(!username.matches(b"user@host:~$ username: see /etc/passwd"));

        let anchored = step(r"(?i)login>\s*$");
        assert!(anchored.matches(b"login>"));
        assert!(!anchored.matches(b"please login> now"));
    }

    #[test]
    fn recognizes_dedicated_prompts() {
        let password = step(r"(?i)password\s*:");
        assert!(password.is_dedicated_prompt(b"Password for 'https://alice@github.com':"));
        assert!(!password.is_dedicated_prompt(b"Password for root:"));
        assert!(!password.is_dedicated_prompt(b"Password:"));
        assert!(!password.is_dedicated_prompt(b"Enter password:"));
        assert!(!password.is_dedicated_prompt(b"[sudo] password for alice:"));
    }

    #[test]
    fn matches_explicit_resource_rules_without_dropping_their_constraints() {
        let password = step(r"^Password for 'https://example\.com':$");
        assert!(password.is_dedicated_prompt(b"Password for 'https://example.com':"));
        assert!(!password.is_dedicated_prompt(b"Password for 'https://other.example.com':"));
        assert!(!password.matches(b"Username for 'https://example.com':"));
    }

    #[test]
    fn passphrase_prompts_require_a_matching_rule() {
        let prompt = b"Passphrase for 'ssh://git@example.com/repo':";
        assert!(!step(r"(?i)^password:$").is_dedicated_prompt(prompt));
        assert!(step(r"(?i)^passphrase:$").is_dedicated_prompt(prompt));
    }

    #[test]
    fn skips_step_without_a_value_to_send() {
        let empty = TerminalExpectSend::default();
        assert!(
            compile_step("test", &empty, Some("fallback"))
                .unwrap()
                .is_none()
        );
        let prompt_only = TerminalExpectSend {
            expect: "Password:".to_string(),
            send: String::new(),
        };
        assert!(
            compile_step("test", &prompt_only, Some("secret"))
                .unwrap()
                .is_some()
        );
        assert!(compile_step("test", &prompt_only, None).unwrap().is_none());
    }
}
