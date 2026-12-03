//! 自动登录里的一个步骤：一条 expect 正则、要发送的内容，以及判断某一行输出
//! 是不是这个步骤在等的提示。

use anyhow::{Context as _, Result, bail};
use one_core::storage::TerminalExpectSend;
use regex::bytes::Regex;

use super::prompt_line::{
    has_description, is_prompt_like, is_resource_password_prompt, leading_word,
};
use super::send::compile_login_send;

/// 从 expect 正则里提取关键词时的最小字母长度，用来跳过 `(?i)`、`\s` 这类语法片段。
const MIN_KEYWORD_LEN: usize = 3;
/// 行首单词与关键词共有的最短前缀，`user` / `username`、`pass` / `password` 视为同一个词。
const MIN_SHARED_PREFIX: usize = 4;
/// 每个步骤最多保留的关键词数量。
const MAX_KEYWORDS: usize = 16;

pub(super) struct ExpectStep {
    regex: Regex,
    keywords: Vec<String>,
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
        keywords: extract_keywords(&step.expect),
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
        if !is_prompt_like(line) {
            // 不以冒号结尾的提示只能靠正则自己锚定到行尾，例如 `login>\s*$`。
            return self
                .regex
                .find(line)
                .is_some_and(|found| found.end() == line.len());
        }
        self.regex.is_match(line) || self.starts_with_keyword(line)
    }

    /// 是否是「以本步骤的关键词开头、后面带说明文字」的专用提示，例如
    /// `Password for 'https://alice@github.com':`。这类提示写明了要的是哪种凭据，
    /// 因此可以不经过前面的步骤单独应答。
    pub(super) fn is_dedicated_prompt(&self, line: &[u8]) -> bool {
        is_resource_password_prompt(line)
            || (is_prompt_like(line) && has_description(line) && self.starts_with_keyword(line))
    }

    pub(super) fn send(&self) -> &[u8] {
        &self.send
    }

    fn starts_with_keyword(&self, line: &[u8]) -> bool {
        let word = leading_word(line);
        !word.is_empty()
            && self
                .keywords
                .iter()
                .any(|keyword| shares_keyword(word, keyword))
    }
}

/// 取出 expect 正则里的字母字面量（不短于 [`MIN_KEYWORD_LEN`]），用来识别在关键词
/// 后面追加了说明文字的提示：`Username for 'https://github.com':` 对应用户名规则。
fn extract_keywords(pattern: &str) -> Vec<String> {
    pattern
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .filter(|word| word.len() >= MIN_KEYWORD_LEN)
        .map(str::to_ascii_lowercase)
        .take(MAX_KEYWORDS)
        .collect()
}

fn shares_keyword(word: &[u8], keyword: &str) -> bool {
    let keyword = keyword.as_bytes();
    let shared = word
        .iter()
        .zip(keyword)
        .take_while(|(left, right)| left.eq_ignore_ascii_case(right))
        .count();
    shared == keyword.len() || shared >= MIN_SHARED_PREFIX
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
    fn extracts_literal_keywords_from_the_pattern() {
        assert_eq!(
            extract_keywords(r"(?i)(?:login|username)\s*:"),
            ["login", "username"]
        );
        assert_eq!(extract_keywords("密码[:：]"), Vec::<String>::new());
        assert_eq!(extract_keywords("Pass|pwd"), ["pass", "pwd"]);
        assert_eq!(extract_keywords(r"(?i)pass\w+:"), ["pass"]);
    }

    #[test]
    fn matches_prompt_lines_by_regex_or_leading_keyword() {
        let username = step(r"(?i)(?:login|username)\s*:");
        assert!(username.matches(b"login:"));
        assert!(username.matches(b"Username for 'https://github.com':"));
        assert!(
            username.matches(b"  User Name :"),
            "user 是 username 的前缀"
        );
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
        assert!(password.is_dedicated_prompt(b"Password for root:"));
        assert!(!password.is_dedicated_prompt(b"Password:"));
        assert!(!password.is_dedicated_prompt(b"Enter password:"));
        assert!(!password.is_dedicated_prompt(b"[sudo] password for alice:"));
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
