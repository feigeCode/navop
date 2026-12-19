//! 终端输出的受控凭据字段规范化。

/// 将完整的受控字段转换成现有冒号规则可识别的提示，不改变其他终端输出。
pub fn normalize_controlled_credential_prompt(line: &str) -> Option<&'static str> {
    match line.trim() {
        "<< USERNAME >>" => Some("USERNAME:"),
        "<< PASSWORD >>" => Some("PASSWORD:"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_only_complete_controlled_fields() {
        assert_eq!(
            normalize_controlled_credential_prompt("  << USERNAME >>\r"),
            Some("USERNAME:")
        );
        assert_eq!(
            normalize_controlled_credential_prompt("<< PASSWORD >>"),
            Some("PASSWORD:")
        );
        assert_eq!(
            normalize_controlled_credential_prompt("note << USERNAME >> suffix"),
            None
        );
        assert_eq!(
            normalize_controlled_credential_prompt("<< USERNAME >"),
            None
        );
    }
}
