//! 自动登录要发送的内容：解析 send 文本里的转义，并补上回车。

/// 解析 send 文本中的转义：`\r`、`\n`、`\t`、`\0`、`\\`、`\xNN`。
pub(super) fn parse_send_escapes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            let start = index;
            while index < bytes.len() && bytes[index] != b'\\' {
                index += 1;
            }
            output.extend_from_slice(&bytes[start..index]);
            continue;
        }
        parse_escape(bytes, &mut index, &mut output);
    }
    output
}

fn parse_escape(bytes: &[u8], index: &mut usize, output: &mut Vec<u8>) {
    let Some(escaped) = bytes.get(*index + 1).copied() else {
        output.push(b'\\');
        *index += 1;
        return;
    };
    let (value, width) = match escaped {
        b'r' => (b'\r', 2),
        b'n' => (b'\n', 2),
        b't' => (b'\t', 2),
        b'0' => (0, 2),
        b'\\' => (b'\\', 2),
        b'x' => match parse_hex_byte(&bytes[*index + 2..]) {
            Some(value) => (value, 4),
            None => (b'\\', 1),
        },
        _ => (b'\\', 1),
    };
    output.push(value);
    *index += width;
}

fn parse_hex_byte(bytes: &[u8]) -> Option<u8> {
    let high = hex_value(*bytes.first()?)?;
    let low = hex_value(*bytes.get(1)?)?;
    Some((high << 4) | low)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 把 send 文本变成实际写入终端的字节；没有以回车或换行结尾时补一个回车。
pub(super) fn compile_login_send(send: &str) -> Vec<u8> {
    let mut bytes = parse_send_escapes(send);
    if !bytes.ends_with(b"\r") && !bytes.ends_with(b"\n") {
        bytes.push(b'\r');
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_escapes() {
        assert_eq!(
            parse_send_escapes(r"a\rb\nc\td\0e\\f\x21"),
            b"a\rb\nc\td\0e\\f!"
        );
    }

    #[test]
    fn keeps_unknown_or_incomplete_escapes() {
        assert_eq!(parse_send_escapes(r"a\q\z"), b"a\\q\\z");
        assert_eq!(parse_send_escapes(r"tail\"), b"tail\\");
        assert_eq!(parse_send_escapes(r"\xzz"), b"\\xzz");
    }

    #[test]
    fn appends_carriage_return_only_when_needed() {
        assert_eq!(compile_login_send("secret"), b"secret\r");
        assert_eq!(compile_login_send("secret\n"), b"secret\n");
        assert_eq!(compile_login_send(""), b"\r");
    }
}
