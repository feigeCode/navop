//! 无损压缩以及严格 JSON 字符串转义/反转义。

/// 压缩整个 JSON 文档，不改变数组长度、对象字段或任何值。
pub(crate) fn minify_json(input: &str) -> Result<String, serde_json::Error> {
    let value = serde_json::from_str::<serde_json::Value>(input)?;
    serde_json::to_string(&value)
}

/// 把任意原文包装为一个完整 JSON 字符串字面量。
pub(crate) fn escape_json_string(input: &str) -> Result<String, serde_json::Error> {
    serde_json::to_string(input)
}

/// 只解码一个完整 JSON 字符串字面量，不接受普通对象、数字或第二段输入。
///
/// `serde_json` 对单独 UTF-16 surrogate 的容错策略不应泄漏到此功能，因此先严格
/// 校验转义结构，再交给 serde_json 生成真实字符串。
pub(crate) fn unescape_json_string(input: &str) -> Result<String, String> {
    let literal = input.trim();
    validate_json_string_escapes(literal)?;
    serde_json::from_str::<String>(literal).map_err(|error| error.to_string())
}

fn validate_json_string_escapes(literal: &str) -> Result<(), String> {
    let bytes = literal.as_bytes();
    if bytes.len() < 2 || bytes.first() != Some(&b'"') || bytes.last() != Some(&b'"') {
        return Err("expected exactly one quoted JSON string literal".to_string());
    }

    let mut index = 1;
    let end = bytes.len() - 1;
    while index < end {
        match bytes[index] {
            b'"' => return Err("unexpected quote inside JSON string literal".to_string()),
            b'\\' => {
                index += 1;
                if index >= end {
                    return Err("trailing backslash in JSON string literal".to_string());
                }
                match bytes[index] {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => index += 1,
                    b'u' => {
                        let (first, next) = read_hex_quad(bytes, index + 1, end)?;
                        index = next;
                        if (0xD800..=0xDBFF).contains(&first) {
                            if index + 6 > end || bytes[index] != b'\\' || bytes[index + 1] != b'u'
                            {
                                return Err("high surrogate must be followed by a low surrogate"
                                    .to_string());
                            }
                            let (second, next) = read_hex_quad(bytes, index + 2, end)?;
                            if !(0xDC00..=0xDFFF).contains(&second) {
                                return Err("high surrogate must be followed by a low surrogate"
                                    .to_string());
                            }
                            index = next;
                        } else if (0xDC00..=0xDFFF).contains(&first) {
                            return Err("low surrogate without a preceding high surrogate".into());
                        }
                    }
                    _ => return Err("invalid JSON string escape".to_string()),
                }
            }
            byte if byte <= 0x1F => {
                return Err("unescaped control character in JSON string literal".into());
            }
            _ => index += 1,
        }
    }
    Ok(())
}

fn read_hex_quad(bytes: &[u8], start: usize, end: usize) -> Result<(u16, usize), String> {
    if start + 4 > end {
        return Err("incomplete Unicode escape in JSON string literal".into());
    }
    let mut value = 0_u16;
    for byte in &bytes[start..start + 4] {
        value = value * 16
            + match byte {
                b'0'..=b'9' => (byte - b'0') as u16,
                b'a'..=b'f' => (byte - b'a' + 10) as u16,
                b'A'..=b'F' => (byte - b'A' + 10) as u16,
                _ => return Err("invalid Unicode escape in JSON string literal".into()),
            };
    }
    Ok((value, start + 4))
}

#[cfg(test)]
mod tests {
    use super::{escape_json_string, minify_json, unescape_json_string};

    #[test]
    fn minify_is_lossless_and_does_not_simplify_arrays() {
        let input = r#"{
            "empty": [],
            "items": [1, 2, { "ok": true }],
            "message": "hello\nworld",
            "unicode": "你好 😀"
        }"#;
        assert_eq!(
            minify_json(input).unwrap(),
            r#"{"empty":[],"items":[1,2,{"ok":true}],"message":"hello\nworld","unicode":"你好 😀"}"#
        );
    }

    #[test]
    fn minify_rejects_invalid_json_without_silently_changing_it() {
        let input = r#"{"items":[1,2,]"#;
        assert!(minify_json(input).is_err());
    }

    #[test]
    fn escape_produces_one_complete_json_string_literal() {
        let input = "quote:\" slash:\\ line:\n tab:\t return:\r backspace:\u{8} formfeed:\u{c} solidus:/ control:\u{1} unicode:你好 😀";
        assert_eq!(
            escape_json_string(input).unwrap(),
            "\"quote:\\\" slash:\\\\ line:\\n tab:\\t return:\\r backspace:\\b formfeed:\\f solidus:/ control:\\u0001 unicode:你好 😀\""
        );
    }

    #[test]
    fn unescape_decodes_all_supported_escapes_and_surrogate_pairs() {
        let input = r#""quote:\" slash:\\ line:\n tab:\t return:\r backspace:\b formfeed:\f solidus:\/ unicode:\u4F60\u597D pair:\uD83D\uDE00""#;
        assert_eq!(
            unescape_json_string(input).unwrap(),
            "quote:\" slash:\\ line:\n tab:\t return:\r backspace:\u{8} formfeed:\u{c} solidus:/ unicode:你好 pair:😀"
        );
    }

    #[test]
    fn unescape_accepts_json_whitespace_around_one_literal() {
        assert_eq!(unescape_json_string(" \n\t\"ok\"\r ").unwrap(), "ok");
    }

    #[test]
    fn unescape_rejects_non_strings_multiple_values_and_trailing_input() {
        for input in ["plain", "{}", "null", "\"a\" \"b\"", "\"a\" trailing", ""] {
            assert!(unescape_json_string(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn unescape_rejects_invalid_or_incomplete_escapes() {
        for input in [
            r#""abc\"#,
            r#""abc\""#,
            r#""\x20""#,
            r#""\u12""#,
            "\"line\nfeed\"",
        ] {
            assert!(unescape_json_string(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn unescape_rejects_lone_or_malformed_surrogates() {
        for input in [
            r#""\uD800""#,
            r#""\uDC00""#,
            r#""\uD800\u0041""#,
            r#""\uD800x""#,
            r#""\uD800\n""#,
            r#""\uD800\uD800""#,
        ] {
            assert!(unescape_json_string(input).is_err(), "accepted {input:?}");
        }
        assert_eq!(unescape_json_string(r#""\ud83d\ude00""#).unwrap(), "😀");
    }

    #[test]
    fn escape_then_unescape_round_trips_the_actual_string() {
        let input = "原始\n\"text\"\\ 😀 \u{0}";
        let escaped = escape_json_string(input).unwrap();
        assert_eq!(unescape_json_string(&escaped).unwrap(), input);
    }
}
