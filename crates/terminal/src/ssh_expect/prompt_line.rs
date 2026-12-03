//! 提示行缓冲：从 SSH 通道输出里增量剥离控制序列，只保留「最后一行还没换行的
//! 可见文本」。自动登录只应答这样的提示行，banner 里的 `Last login: …`、文件内容
//! 里带 Password 字样的整行都不会被当成提示。

use std::sync::OnceLock;

use regex::bytes::Regex;

const ESCAPE: u8 = 0x1b;
const BELL: u8 = 0x07;
/// CSI 序列的最终字节范围（0x40–0x7E）。
const CSI_FINAL_RANGE: std::ops::RangeInclusive<u8> = 0x40..=0x7e;
/// 中文冒号 `：` 的 UTF-8 编码。
const FULLWIDTH_COLON: &[u8] = "\u{ff1a}".as_bytes();
/// 单行提示缓冲的上限：防止无换行的超长输出（如进度条或二进制流）无限占用内存。
const MAX_LINE_BYTES: usize = 16 * 1024;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum StripState {
    #[default]
    Text,
    /// 刚收到 ESC，转义序列的类型还没确定。
    Escape,
    /// CSI：`ESC [` 之后，遇到最终字节结束。
    Csi,
    /// OSC / DCS / PM / APC：以 BEL 或 ST（`ESC \`）结束。
    String,
    /// 在字符串控制序列里刚收到 ESC，等待 `\` 完成 ST 终止。
    StringEscape,
}

#[derive(Default)]
pub(super) struct PromptLine {
    text: Vec<u8>,
    /// 上一段输出结束时的转义序列状态，转义跨段到达时不会漏出残留字符。
    state: StripState,
    /// 上一次应答所在的位置；只有其后新出现的文本才算新的提示。
    scanned: usize,
}

impl PromptLine {
    pub(super) fn push(&mut self, data: &[u8]) {
        for &byte in data {
            match self.state {
                StripState::Text => self.push_text(byte),
                StripState::Escape => self.push_escape(byte),
                StripState::Csi => {
                    if CSI_FINAL_RANGE.contains(&byte) {
                        self.state = StripState::Text;
                    }
                }
                StripState::String => match byte {
                    BELL => self.state = StripState::Text,
                    ESCAPE => self.state = StripState::StringEscape,
                    _ => {}
                },
                StripState::StringEscape => match byte {
                    // ST（`ESC \`）正常结束字符串控制序列，不把 `\` 漏进提示文本。
                    b'\\' => self.state = StripState::Text,
                    ESCAPE => {}
                    _ => self.state = StripState::String,
                },
            }
        }
    }

    fn push_text(&mut self, byte: u8) {
        match byte {
            ESCAPE => self.state = StripState::Escape,
            b'\n' | b'\r' => {
                // 回车或换行意味着这一行已经输出完，不再可能是等待输入的提示。
                self.text.clear();
                self.scanned = 0;
            }
            byte if byte.is_ascii_control() && byte != b'\t' => {}
            byte => {
                self.text.push(byte);
                if self.text.len() > MAX_LINE_BYTES {
                    let drop = self.text.len() - MAX_LINE_BYTES;
                    self.text.drain(..drop);
                    self.scanned = self.scanned.saturating_sub(drop);
                }
            }
        }
    }

    fn push_escape(&mut self, byte: u8) {
        self.state = match byte {
            b'[' => StripState::Csi,
            b']' | b'P' | b'^' | b'_' => StripState::String,
            ESCAPE => return,
            // 其余 2 字节 ESC 序列（如 `ESC =`、`ESC >`、`ESC \`）直接吞掉第二字节。
            _ => StripState::Text,
        };
    }

    /// 上一次应答之后、最后一行还没换行的可见文本（去掉首尾空白）。
    pub(super) fn candidate(&self) -> &[u8] {
        let start = self.scanned.min(self.text.len());
        trim_whitespace(&self.text[start..])
    }

    /// 标记当前提示行已经被应答，同一行上后来的文本不再触发同一个步骤。
    pub(super) fn consume(&mut self) {
        self.scanned = self.text.len();
    }
}

fn trim_whitespace(line: &[u8]) -> &[u8] {
    let is_space = |byte: &u8| byte.is_ascii_whitespace();
    let start = line.iter().position(|byte| !is_space(byte));
    let end = line.iter().rposition(|byte| !is_space(byte));
    match (start, end) {
        (Some(start), Some(end)) => &line[start..=end],
        _ => &[],
    }
}

/// 是否像一条等待输入的提示：非空，且以 `:` 或 `：` 结尾。
pub(super) fn is_prompt_like(line: &[u8]) -> bool {
    line.ends_with(b":") || line.ends_with(FULLWIDTH_COLON)
}

/// 行首（跳过缩进后）的第一个英文单词。行首不是字母，或者字母串后面紧跟别的字符
/// （例如 shell 提示符 `user@host:~$` 里的 `user`）时为空，避免被当成关键词。
pub(super) fn leading_word(line: &[u8]) -> &[u8] {
    let start = line
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(line.len());
    let word_len = line[start..]
        .iter()
        .take_while(|byte| byte.is_ascii_alphabetic())
        .count();
    let end = start + word_len;
    let rest = &line[end..];
    let closed = word_len > 0
        && (rest.is_empty()
            || matches!(rest[0], b' ' | b'\t' | b':')
            || rest.starts_with(FULLWIDTH_COLON));
    if closed { &line[start..end] } else { &[] }
}

/// git 等命令行工具为某个网络资源要密码时的提示，例如
/// `Password for 'https://alice@github.com':`。它一定是「密码 + 说明文字」的专用提示，
/// 不会是 `sudo` / `su` / 数据库客户端那种通用密码提示。
pub(super) fn is_resource_password_prompt(line: &[u8]) -> bool {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX
        .get_or_init(|| {
            Regex::new(concat!(
                r"(?i)^\s*[a-z]{3,}\s+for\s+'?[a-z][a-z0-9+.-]*://",
                r".+?'?\s*[:\x{ff1a}]\s*$"
            ))
            .expect("valid resource password prompt regex")
        })
        .is_match(line)
}

/// 行首单词之后、冒号之前是否还有说明文字。
pub(super) fn has_description(line: &[u8]) -> bool {
    let word = leading_word(line);
    line.len() > word.len() + FULLWIDTH_COLON.len()
        && line[word.len()..]
            .iter()
            .any(|byte| byte.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate_after(chunks: &[&[u8]]) -> String {
        let mut line = PromptLine::default();
        for chunk in chunks {
            line.push(chunk);
        }
        String::from_utf8_lossy(line.candidate()).into_owned()
    }

    #[test]
    fn keeps_only_the_unterminated_line() {
        assert_eq!(
            candidate_after(&[b"Welcome\r\nLast login: today\r\nuser@host:~$ ls\r\nfile"]),
            "file"
        );
    }

    #[test]
    fn strips_control_sequences_split_across_reads() {
        assert_eq!(
            candidate_after(&[
                b"\x1b]0;window ti",
                b"tle\x07\x1b[",
                b"32mUsername\x1b[0m for 'https://github.com':\x1b[K "
            ]),
            "Username for 'https://github.com':"
        );
    }

    #[test]
    fn recognizes_prompt_lines_and_leading_words() {
        assert!(is_prompt_like(b"Password:"));
        assert!(is_prompt_like("密码：".as_bytes()));
        assert!(!is_prompt_like(b"Last login: today"));
        assert!(!is_prompt_like(b""));
        assert_eq!(leading_word(b"  Username for 'x':"), b"Username");
        assert_eq!(leading_word(b"login:"), b"login");
        assert_eq!(leading_word(b"[sudo] password for alice:"), b"");
        assert_eq!(leading_word(b"user@host:~$ Password: "), b"");
        assert_eq!(leading_word("密码：".as_bytes()), b"");
    }

    #[test]
    fn consumed_line_needs_new_text_before_matching_again() {
        let mut line = PromptLine::default();
        line.push(b"Password: ");
        assert_eq!(line.candidate(), b"Password:");
        line.consume();
        assert!(line.candidate().is_empty());
        line.push(b" for 'https://x': ");
        assert_eq!(line.candidate(), b"for 'https://x':");
        line.push(b"\r\nPassword: ");
        assert_eq!(line.candidate(), b"Password:");
    }

    #[test]
    fn resource_password_prompt_is_recognized() {
        for line in [
            "Password for 'https://alice@github.com': ",
            "Password for https://git.example.com:8443: ",
            "  Passphrase for 'ssh://git@example.com/repo': ",
        ] {
            assert!(is_resource_password_prompt(line.as_bytes()), "{line}");
        }
        for line in [
            "Password: ",
            "Enter password: ",
            "[sudo] password for alice: ",
            "root's password: ",
            "Password for alice: ",
        ] {
            assert!(!is_resource_password_prompt(line.as_bytes()), "{line}");
        }
    }

    #[test]
    fn description_follows_the_leading_word() {
        assert!(has_description(b"Password for 'https://x':"));
        assert!(has_description(b"Password for root:"));
        assert!(!has_description(b"Password:"));
        assert!(!has_description(b"Password: "));
    }

    #[test]
    fn strips_st_terminated_osc_and_bounds_line_buffer() {
        assert_eq!(
            candidate_after(&[b"\x1b]0;title\x1b\\Password for 'https://example.com': "]),
            "Password for 'https://example.com':"
        );
        let mut line = PromptLine::default();
        let padding = vec![b'x'; MAX_LINE_BYTES + 1024];
        line.push(&padding);
        assert_eq!(line.text.len(), MAX_LINE_BYTES);
    }
}
