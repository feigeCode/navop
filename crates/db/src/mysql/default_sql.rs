use crate::sql_literal::{quote_mysql_string, strict_numeric_literal};

/// 仅原样保留受支持的内置函数默认值；其它未加引号的输入一律按字面数据处理。
/// 不接受任意 SQL 表达式，避免目标会话的 `sql_mode` 改变字符串切分语义。
pub(super) fn mysql_default_sql(value: &str) -> String {
    let value = value.trim();
    if strict_numeric_literal(value).is_some() || is_mysql_keyword_or_binary_literal(value) {
        return value.to_string();
    }
    if let Some(expression) = mysql_builtin_function_default(value) {
        return expression;
    }
    if let Some(literal) = canonical_mysql_string_literal(value) {
        return literal;
    }
    quote_mysql_string(value)
}

fn is_mysql_keyword_or_binary_literal(value: &str) -> bool {
    let upper = value.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "NULL"
            | "TRUE"
            | "FALSE"
            | "CURRENT_TIMESTAMP"
            | "CURRENT_DATE"
            | "CURRENT_TIME"
            | "LOCALTIME"
            | "LOCALTIMESTAMP"
    ) {
        return true;
    }
    if let Some(inner) = upper.strip_prefix("B'").and_then(|v| v.strip_suffix('\'')) {
        return !inner.is_empty() && inner.chars().all(|ch| matches!(ch, '0' | '1'));
    }
    upper
        .strip_prefix("X'")
        .and_then(|value| value.strip_suffix('\''))
        .is_some_and(|inner| !inner.is_empty() && inner.chars().all(|ch| ch.is_ascii_hexdigit()))
}

fn mysql_builtin_function_default(value: &str) -> Option<String> {
    let expression = strip_outer_parentheses(value);
    let (name, arguments) = parse_function_call(expression)?;
    let upper = name.to_ascii_uppercase();
    let temporal = matches!(
        upper.as_str(),
        "NOW"
            | "CURRENT_TIMESTAMP"
            | "LOCALTIME"
            | "LOCALTIMESTAMP"
            | "SYSDATE"
            | "CURRENT_DATE"
            | "CURRENT_TIME"
            | "CURDATE"
            | "CURTIME"
            | "UTC_DATE"
            | "UTC_TIME"
            | "UTC_TIMESTAMP"
    );
    let non_temporal = matches!(
        upper.as_str(),
        "UUID"
            | "UUID_SHORT"
            | "JSON_OBJECT"
            | "JSON_ARRAY"
            | "CURRENT_USER"
            | "SESSION_USER"
            | "SYSTEM_USER"
    );
    if !temporal && !non_temporal {
        return None;
    }
    if !arguments.is_empty()
        && (!temporal
            || !arguments.chars().all(|ch| ch.is_ascii_digit())
            || arguments.parse::<u8>().ok()? > 6)
    {
        return None;
    }
    if non_temporal {
        Some(format!("({name}({arguments}))"))
    } else {
        Some(format!("{name}({arguments})"))
    }
}

fn strip_outer_parentheses(value: &str) -> &str {
    if value.len() >= 2 && value.starts_with('(') && value.ends_with(')') {
        let inner = &value[1..value.len() - 1];
        if !inner.is_empty() && parentheses_balanced(inner) {
            return inner;
        }
    }
    value
}

fn parentheses_balanced(value: &str) -> bool {
    let mut depth = 0usize;
    for ch in value.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                let Some(next) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next;
            }
            _ => {}
        }
    }
    depth == 0
}

fn parse_function_call(value: &str) -> Option<(&str, &str)> {
    let opening = value.find('(')?;
    let name = &value[..opening];
    if name.is_empty()
        || !name.chars().next()?.is_ascii_alphabetic()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        || !value.ends_with(')')
    {
        return None;
    }
    Some((name, &value[opening + 1..value.len() - 1]))
}

fn canonical_mysql_string_literal(value: &str) -> Option<String> {
    if value.len() < 2 || !value.starts_with('\'') || !value.ends_with('\'') {
        return None;
    }
    let mut decoded = String::new();
    let mut chars = value[1..value.len() - 1].chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                if chars.next() != Some('\'') {
                    return None;
                }
                decoded.push('\'');
            }
            '\\' => decoded.push_str(&decode_mysql_escape(chars.next()?)),
            ch => decoded.push(ch),
        }
    }
    Some(quote_mysql_string(&decoded))
}

fn decode_mysql_escape(ch: char) -> String {
    match ch {
        '0' => '\0'.to_string(),
        'b' => '\u{0008}'.to_string(),
        'n' => '\n'.to_string(),
        'r' => '\r'.to_string(),
        't' => '\t'.to_string(),
        'Z' => '\u{001a}'.to_string(),
        '%' | '_' => format!("\\{ch}"),
        ch => ch.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::mysql_default_sql;
    use crate::sql_literal::quote_mysql_string;

    #[test]
    fn default_sql_distinguishes_literals_and_supported_expressions() {
        assert_eq!(
            "DEFAULT 'active'",
            format!("DEFAULT {}", mysql_default_sql("active"))
        );
        assert_eq!("'foo(bar)'", mysql_default_sql("foo(bar)"));
        assert_eq!("'(none)'", mysql_default_sql("(none)"));
        assert_eq!("(uuid())", mysql_default_sql("(uuid())"));
        assert_eq!("(json_object())", mysql_default_sql("json_object()"));
        assert_eq!("now()", mysql_default_sql("now()"));
        assert_eq!(
            "CURRENT_TIMESTAMP(6)",
            mysql_default_sql("CURRENT_TIMESTAMP(6)")
        );
        assert_eq!("'ready'", mysql_default_sql("'ready'"));
    }

    #[test]
    fn default_sql_neutralizes_sql_mode_dependent_expression_input() {
        let attack = r"('a\')); DROP TABLE users; -- ')";
        assert_eq!(quote_mysql_string(attack), mysql_default_sql(attack));
        assert_eq!(
            "'\"not_an_identifier\"'",
            mysql_default_sql("\"not_an_identifier\"")
        );
    }
}
