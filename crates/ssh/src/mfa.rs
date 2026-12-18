//! keyboard-interactive 认证中的一次性验证码（TOTP）自动应答。
//!
//! 不少双因素 SSH 主机在 keyboard-interactive 阶段先要密码、再要验证码
//! （PAM 的 `Verification code:`）。配置了 OTP 密钥的主机应当由客户端本地
//! 生成验证码直接应答，而不是每次都弹输入框让用户手输。

use otp::OtpSecret;

use crate::{KeyboardInteractivePrompt, KeyboardInteractiveRequest};

/// 服务端用于索要一次性验证码的提示标记（小写匹配）。
const OTP_PROMPT_MARKERS: &[&str] = &[
    "one-time password",
    "one time password",
    "otp",
    "verification code",
    "security code",
    "authentication code",
    "passcode",
    "token",
    // 中文 / 日文提示（部分国产设备与本地化 PAM 走这些文案）。
    "验证码",
    "驗證碼",
    "动态码",
    "動態碼",
    "一次性密码",
    "一次性密碼",
    "动态口令",
    "確認コード",
];

/// 判断提示是否为一次性验证码提示。
pub fn is_otp_prompt(prompt: &str) -> bool {
    let prompt = normalize_prompt(prompt);
    OTP_PROMPT_MARKERS
        .iter()
        .any(|marker| prompt.contains(marker))
}

/// 判断提示是否为密码提示。
///
/// 验证码提示里也可能带 `code` 之类的字眼，必须先按 OTP 提示排除，
/// 否则会把一次性验证码当成密码填进去。
pub fn is_password_prompt(prompt: &str) -> bool {
    if is_otp_prompt(prompt) {
        return false;
    }
    let prompt = normalize_prompt(prompt);
    prompt == "password"
        || prompt.ends_with("'s password")
        || prompt.starts_with("password for ")
        || prompt == "enter password"
        // 本地化提示：中文「密码：」/「用户密码：」、日文「パスワード:」。
        || prompt.ends_with("密码")
        || prompt.ends_with("密碼")
        || prompt.ends_with("パスワード")
}

/// 尝试用已保存的密码与 OTP 密钥自动应答整组提示。
///
/// 只有「所有提示都能自动应答」且请求里确实包含 OTP 提示时才返回应答；
/// 否则返回 `None`，交回调用方的交互式流程（弹输入框），避免劫持普通 MFA
/// 提示或漏填密码。
///
/// `step_offset` 用于连续认证时错开时间窗口（例如先跳板机后目标服务器，
/// 或者同一主机重连时前一个验证码尚未过期），每次调用递增即可；
/// `unix_now` 是当前 Unix 时间戳（秒）。
pub fn auto_answer_keyboard_interactive(
    request: &KeyboardInteractiveRequest,
    otp: Option<&OtpSecret>,
    password: Option<&str>,
    step_offset: u32,
    unix_now: u64,
) -> Option<Vec<String>> {
    let otp = otp?;
    if !request
        .prompts
        .iter()
        .any(|prompt| is_otp_prompt(&prompt.prompt))
    {
        return None;
    }

    let mut answers = Vec::with_capacity(request.prompts.len());
    let mut code: Option<String> = None;
    for prompt in &request.prompts {
        if is_otp_prompt(&prompt.prompt) {
            if code.is_none() {
                let offset_seconds = u64::from(step_offset) * otp.period.max(1);
                code = Some(otp.generate(unix_now.saturating_add(offset_seconds)).ok()?);
            }
            answers.push(code.clone()?);
        } else if is_password_prompt(&prompt.prompt) {
            answers.push(password?.to_string());
        } else {
            return None;
        }
    }
    Some(answers)
}

fn normalize_prompt(prompt: &str) -> String {
    prompt
        .trim()
        // 中文输入法下常是全角冒号「：」，也要一起去掉，否则「密码：」识别不出来。
        .trim_end_matches(|c: char| c == ':' || c == '：' || c.is_whitespace())
        .to_ascii_lowercase()
}

/// 提示里是否包含需要用户手动输入的项（即无法自动应答的项）。
pub fn needs_manual_input(prompts: &[KeyboardInteractivePrompt]) -> bool {
    prompts
        .iter()
        .any(|prompt| !is_otp_prompt(&prompt.prompt) && !is_password_prompt(&prompt.prompt))
}

/// 密码类提示是否必须交给用户输入（而不是用保存的凭据静默应答）。
///
/// 密码方法还没通过时（`after_password_accepted == false`），密码提示就是「保存的密码
/// 在这里填」，由客户端静默应答；一旦服务器已经接受了密码（RFC 4252 partial success）
/// 又来问密码，说明它要的是**另一个**口令——例如堡垒机在通过堡垒机口令后要求资产账号
/// 密码、或要求重新输入新口令——此时再提交同一个保存密码只会被拒，必须让用户输入。
pub fn password_prompt_needs_manual_input(
    request: &KeyboardInteractiveRequest,
    prompt: &str,
) -> bool {
    request.after_password_accepted && is_password_prompt(prompt)
}

/// 把一轮提示组装成应答：密码类提示用保存的凭据，其余按用户输入顺序消费。
///
/// `responses` 只包含需要用户输入的提示的回答（顺序与提示顺序一致）。
pub fn answers_for_keyboard_interactive(
    request: &KeyboardInteractiveRequest,
    responses: &[String],
    saved_jump_password: Option<&str>,
    saved_target_password: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let mut response_index = 0;
    let mut answers = Vec::with_capacity(request.prompts.len());

    for prompt in &request.prompts {
        if is_password_prompt(&prompt.prompt) && !request.after_password_accepted {
            let password = match request.target {
                crate::KeyboardInteractiveTarget::JumpServer => saved_jump_password,
                crate::KeyboardInteractiveTarget::TargetServer => saved_target_password,
            };
            answers.push(
                password
                    .ok_or_else(|| {
                        anyhow::anyhow!("SSH password prompt has no configured password")
                    })?
                    .to_string(),
            );
        } else {
            let response = responses
                .get(response_index)
                .ok_or_else(|| anyhow::anyhow!("SSH MFA response is missing"))?;
            if response.trim().is_empty() {
                return Err(anyhow::anyhow!("SSH MFA response is empty"));
            }
            answers.push(response.clone());
            response_index += 1;
        }
    }

    if response_index == responses.len() {
        Ok(answers)
    } else {
        Err(anyhow::anyhow!(
            "SSH MFA response count does not match prompts"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyboardInteractiveTarget;

    fn request(prompts: &[&str]) -> KeyboardInteractiveRequest {
        KeyboardInteractiveRequest {
            target: KeyboardInteractiveTarget::TargetServer,
            name: "Keyboard-interactive authentication".to_string(),
            instructions: String::new(),
            prompts: prompts
                .iter()
                .map(|prompt| KeyboardInteractivePrompt {
                    prompt: (*prompt).to_string(),
                    echo: false,
                })
                .collect(),
            after_password_accepted: false,
        }
    }

    fn request_after_password_accepted(prompts: &[&str]) -> KeyboardInteractiveRequest {
        KeyboardInteractiveRequest {
            after_password_accepted: true,
            ..request(prompts)
        }
    }

    #[test]
    fn password_prompt_after_partial_success_needs_manual_input() {
        // 正常情况：密码还没提交过，保存的密码静默应答。
        assert!(!password_prompt_needs_manual_input(
            &request(&["Password: "]),
            "Password: "
        ));
        // 密码已被接受（例如 JumpServer 密码通过后要资产账号密码），必须让用户输入。
        assert!(password_prompt_needs_manual_input(
            &request_after_password_accepted(&["Password: "]),
            "Password: "
        ));
        // 验证码提示与这个开关无关，永远走输入。
        assert!(!password_prompt_needs_manual_input(
            &request(&["Verification code: "]),
            "Verification code: "
        ));
    }

    #[test]
    fn answers_use_saved_password_before_password_is_accepted() {
        let request = request(&["Password: "]);
        // 测试用的请求目标是 TargetServer，因此取的是「目标服务器保存密码」。
        let answers = answers_for_keyboard_interactive(
            &request,
            &[],
            Some("jump-secret"),
            Some("asset-secret"),
        )
        .expect("password prompt should be answered with the saved password");
        assert_eq!(answers, vec!["asset-secret"]);
    }

    #[test]
    fn answers_consume_user_input_for_password_prompt_after_partial_success() {
        // JumpServer 直连：堡垒机口令已通过，接着要求资产账号密码。此时不能拿保存的
        // 堡垒机口令冒充资产密码，必须交用户输入。
        let request = request_after_password_accepted(&["Password: "]);
        let answers = answers_for_keyboard_interactive(
            &request,
            &["asset-secret".to_string()],
            Some("jump-secret"),
            None,
        )
        .expect("user input should answer the asset password prompt");
        assert_eq!(answers, vec!["asset-secret"]);
    }

    #[test]
    fn answers_fail_loudly_when_post_partial_password_has_no_user_input() {
        let request = request_after_password_accepted(&["Password: "]);
        let error = answers_for_keyboard_interactive(&request, &[], Some("jump-secret"), None)
            .expect_err("saved password must not be reused after it was accepted");
        assert!(error.to_string().contains("SSH MFA response is missing"));
    }

    #[test]
    fn answers_mix_user_input_and_saved_password_in_prompt_order() {
        let request = request(&["Password: ", "Verification code: "]);
        let answers = answers_for_keyboard_interactive(
            &request,
            &["123456".to_string()],
            None,
            Some("asset-secret"),
        )
        .expect("mixed prompts should answer in order");
        assert_eq!(answers, vec!["asset-secret", "123456"]);
    }

    fn otp() -> OtpSecret {
        // RFC 6238 SHA1 种子：ASCII "12345678901234567890"
        OtpSecret::parse("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").expect("valid base32")
    }

    #[test]
    fn recognizes_otp_prompts() {
        assert!(is_otp_prompt("Verification code: "));
        assert!(is_otp_prompt("One-time password:"));
        assert!(is_otp_prompt("OTP:"));
        assert!(is_otp_prompt("Enter passcode:"));
        assert!(!is_otp_prompt("Password:"));
        assert!(!is_otp_prompt("Password for alice@example.com:"));
    }

    #[test]
    fn password_prompt_detection_keeps_otp_apart() {
        assert!(is_password_prompt("Password: "));
        assert!(is_password_prompt("alice@example.com's password:"));
        assert!(is_password_prompt("Password for alice:"));
        assert!(!is_password_prompt("Verification code:"));
        assert!(!is_password_prompt("Passcode:"));
    }

    #[test]
    fn recognizes_localized_prompts() {
        // 中文本地化 PAM 会把密码提示写成「密码：」，验证码写成「验证码：」。
        assert!(is_password_prompt("密码："));
        assert!(is_password_prompt("alice 的密码："));
        assert!(is_password_prompt("密碼:"));
        assert!(is_password_prompt("パスワード:"));
        assert!(!is_password_prompt("验证码："));
        assert!(!is_password_prompt("動態碼："));
        assert!(is_otp_prompt("验证码："));
        assert!(is_otp_prompt("动态口令："));
        assert!(is_otp_prompt("確認コード:"));
        assert!(!is_otp_prompt("密码："));
        // 一次性密码里含「密码」两个字，必须先按 OTP 提示识别。
        assert!(is_otp_prompt("一次性密码："));
        assert!(!is_password_prompt("一次性密码："));
    }

    #[test]
    fn auto_answers_localized_password_then_code() {
        let request = request(&["密码：", "验证码："]);
        let answers =
            auto_answer_keyboard_interactive(&request, Some(&otp()), Some("secret"), 0, 59)
                .expect("should auto answer");
        assert_eq!(answers, vec!["secret".to_string(), "287082".to_string()]);
    }

    #[test]
    fn auto_answers_code_only_prompt() {
        let request = request(&["Verification code: "]);
        let answers = auto_answer_keyboard_interactive(&request, Some(&otp()), None, 0, 59)
            .expect("should auto answer");
        assert_eq!(answers, vec!["287082".to_string()]);
    }

    #[test]
    fn auto_answers_password_then_code() {
        let request = request(&["Password: ", "Verification code: "]);
        let answers =
            auto_answer_keyboard_interactive(&request, Some(&otp()), Some("secret"), 0, 59)
                .expect("should auto answer");
        assert_eq!(answers, vec!["secret".to_string(), "287082".to_string()]);
    }

    #[test]
    fn step_offset_shifts_the_time_window() {
        let request = request(&["Verification code: "]);
        let answers = auto_answer_keyboard_interactive(&request, Some(&otp()), None, 1, 59)
            .expect("should auto answer");
        // 59 + 30 = 89s → 窗口 60..90，与时间 1111111109 的 081804 不同，
        // 这里只断言与 offset 0 的结果不同，避免把测试绑死在具体窗口。
        assert_ne!(answers, vec!["287082".to_string()]);
        assert_eq!(answers, vec!["359152".to_string()]); // 时间 89 的 RFC 6238 SHA1 值
    }

    #[test]
    fn falls_back_without_otp_secret() {
        let request = request(&["Verification code: "]);
        assert_eq!(
            auto_answer_keyboard_interactive(&request, None, None, 0, 59),
            None
        );
    }

    #[test]
    fn falls_back_when_password_is_missing() {
        let request = request(&["Password: ", "Verification code: "]);
        assert_eq!(
            auto_answer_keyboard_interactive(&request, Some(&otp()), None, 0, 59),
            None
        );
    }

    #[test]
    fn does_not_hijack_prompts_without_otp() {
        let request = request(&["Password: ", "Second factor: "]);
        assert_eq!(
            auto_answer_keyboard_interactive(&request, Some(&otp()), Some("secret"), 0, 59),
            None
        );
    }

    #[test]
    fn detects_manual_prompts() {
        assert!(!needs_manual_input(
            &request(&["Password: ", "Verification code: "]).prompts
        ));
        assert!(needs_manual_input(
            &request(&["Answer my question: "]).prompts
        ));
    }
}
