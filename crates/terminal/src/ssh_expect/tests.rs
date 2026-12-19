use std::time::{Duration, Instant};

use one_core::storage::{SshAccountExpect, TerminalExpectSend};

use super::*;

const GIT_USERNAME: &[u8] = b"\r\nUsername for 'https://github.com': ";
const GIT_PASSWORD: &[u8] = b"alice\r\nPassword for 'https://alice@github.com': ";

pub(super) fn config(username: (&str, &str), password: (&str, &str)) -> SshAccountExpect {
    let rule = |(expect, send): (&str, &str)| TerminalExpectSend {
        expect: expect.to_string(),
        send: send.to_string(),
    };
    SshAccountExpect {
        elevation: Default::default(),
        username: rule(username),
        password: rule(password),
    }
}

pub(super) fn script(config: SshAccountExpect) -> SshLoginExpect {
    SshLoginExpect::new(&config, "runtime-user", Some("runtime-password")).unwrap()
}

pub(super) fn later(base: Instant, seconds: u64) -> Instant {
    base + Duration::from_secs(seconds)
}

pub(super) fn answered(script: &mut SshLoginExpect, chunk: &[u8], now: Instant) -> Vec<String> {
    script
        .advance(chunk, now)
        .iter()
        .map(|send| {
            String::from_utf8_lossy(send)
                .trim_end_matches('\r')
                .to_string()
        })
        .collect()
}

fn git_script() -> SshLoginExpect {
    script(config(
        (r"(?i)(?:login|username)\s*:", "alice"),
        (r"(?i)password\s*:", "token"),
    ))
}

/// 普通的协议认证会话：首段输出没有登录提示，登录阶段随后到期。
pub(super) fn signed_in(script: &mut SshLoginExpect, now: Instant) {
    assert!(
        script
            .advance(b"Last login: today\r\nuser@host:~$ ", now)
            .is_empty()
    );
    script.on_timeout(later(now, 3));
    assert!(script.is_complete());
}

#[test]
fn answers_login_prompts_in_order() {
    let mut script = script(config(
        (r"(?i)(?:login|username)\s*:", "admin"),
        (r"(?i)password\s*:", "secret"),
    ));
    let now = Instant::now();
    assert_eq!(
        answered(&mut script, b"Welcome\r\nUsername: ", now),
        ["admin"]
    );
    assert_eq!(
        answered(&mut script, b"Password: ", later(now, 1)),
        ["secret"]
    );
    assert!(script.is_complete());
    assert!(
        script.advance(b"Password: ", later(now, 2)).is_empty(),
        "同一个提示不会重复应答"
    );
}

#[test]
fn answers_controlled_fields_from_split_csi_and_bracketed_paste_output() {
    let mut script = git_script();
    let now = Instant::now();

    assert!(script.advance(b"\x1b[?20", now).is_empty());
    assert!(script.advance(b"04h\x1b[36m<< USER", now).is_empty());
    assert_eq!(
        answered(&mut script, b"NAME >>\x1b[0m\x1b[?2004l ", now),
        ["alice"]
    );
    assert!(
        script
            .advance(b"alice\r\n\x1b[?2004h\x1b[36m<< PASS", later(now, 1))
            .is_empty()
    );
    assert_eq!(
        answered(&mut script, b"WORD >>\x1b[0m ", later(now, 1)),
        ["token"]
    );
}

#[test]
fn controlled_fields_support_colon_and_explicit_no_colon_rules() {
    let now = Instant::now();
    for (username, password) in [
        (r"(?i)(?:login|username)\s*:", r"(?i)password\s*:"),
        (r"(?i)^<< USERNAME >>$", r"(?i)^<< PASSWORD >>$"),
    ] {
        let mut script = script(config((username, "alice"), (password, "secret")));
        assert_eq!(answered(&mut script, b"<< USERNAME >>", now), ["alice"]);
        assert_eq!(
            answered(&mut script, b"alice\r\n<< PASSWORD >>", later(now, 1)),
            ["secret"]
        );
    }
}

#[test]
fn controlled_field_normalization_rejects_embedded_or_malformed_lines() {
    let now = Instant::now();
    for prompt in [
        "note << USERNAME >> suffix",
        "prefix << USERNAME >>",
        "<< USERNAME >> suffix",
        "<< USERNAME >>:",
        "<< USERNAME >",
        "<< USER >>",
        "<<  USERNAME  >>",
        "note << PASSWORD >> suffix",
        "<< PASSWORD >> suffix",
    ] {
        let mut script = git_script();
        assert!(
            script.advance(prompt.as_bytes(), now).is_empty(),
            "{prompt}"
        );
    }
}

#[test]
fn ignores_completed_lines_that_merely_contain_the_keyword() {
    let mut script = script(config((r"(?i)login", "admin"), (r"(?i)password", "secret")));
    let now = Instant::now();
    assert!(
        script
            .advance(
                b"Last login: Thu Dec  3 08:00:00 2026 from 10.0.0.1\r\nuser@host:~$ ",
                now
            )
            .is_empty()
    );
    assert!(
        script
            .advance(
                b"cat motd\r\nPassword policy: change every 90 days.\r\nuser@host:~$ ",
                now
            )
            .is_empty()
    );
    assert!(!script.is_complete());
}

#[test]
fn answers_git_credential_prompts_mid_session() {
    let mut script = git_script();
    let now = Instant::now();
    signed_in(&mut script, now);

    assert!(
        script
            .advance(
                b"git clone https://github.com/org/repo.git\r\nCloning into 'repo'...\r\n",
                now
            )
            .is_empty()
    );
    assert_eq!(
        answered(&mut script, GIT_USERNAME, later(now, 1)),
        ["alice"]
    );
    assert_eq!(
        answered(&mut script, GIT_PASSWORD, later(now, 2)),
        ["token"]
    );
}

#[test]
fn answers_a_later_command_again_but_not_a_rejected_retry() {
    let mut script = git_script();
    let now = Instant::now();
    signed_in(&mut script, now);
    answered(&mut script, GIT_USERNAME, now);
    answered(&mut script, GIT_PASSWORD, later(now, 1));

    // 凭据被拒：git 紧接着原样再问一次，交给用户处理。
    assert!(script.advance(GIT_USERNAME, later(now, 3)).is_empty());
    assert!(script.awaiting_manual_retry(later(now, 3)));
    assert!(script.advance(GIT_PASSWORD, later(now, 4)).is_empty());
    assert!(script.awaiting_manual_retry(later(now, 4)));
    assert!(!script.awaiting_manual_retry(later(now, 20)));
    // 超过判定窗口后，后面的命令再提示时恢复自动应答。
    assert_eq!(
        answered(&mut script, GIT_USERNAME, later(now, 20)),
        ["alice"]
    );
    assert_eq!(
        answered(&mut script, GIT_PASSWORD, later(now, 21)),
        ["token"]
    );
}

#[test]
fn leaves_generic_password_prompts_to_the_user_after_login() {
    let mut script = git_script();
    let now = Instant::now();
    signed_in(&mut script, now);
    for prompt in [
        "sudo -i\r\n[sudo] password for alice: ",
        "\r\nPassword: ",
        "\r\nEnter password: ",
        "\r\nroot's password: ",
    ] {
        assert!(
            script.advance(prompt.as_bytes(), later(now, 5)).is_empty(),
            "{prompt}"
        );
    }
}

#[test]
fn shell_prompt_before_the_prompt_line_is_not_a_keyword() {
    let mut script = git_script();
    let now = Instant::now();
    signed_in(&mut script, now);
    // 提示前面没有换行时，整行以 shell 提示符开头；不能因为 `user@host` 像 `username`
    // 就把它当成关键词开头的提示。
    assert!(
        script
            .advance(b"[sudo] password for alice: ", later(now, 5))
            .is_empty()
    );
}

#[test]
fn answers_a_resource_password_prompt_without_a_username_prompt() {
    let mut script = git_script();
    let now = Instant::now();
    signed_in(&mut script, now);
    assert_eq!(
        answered(&mut script, GIT_PASSWORD, later(now, 1)),
        ["token"]
    );
}

#[test]
fn password_only_expect_answers_the_login_prompt_once() {
    let mut script = script(config(("", ""), (r"(?i)password\s*:", "")));
    let now = Instant::now();
    assert_eq!(
        answered(&mut script, b"Password: ", now),
        ["runtime-password"]
    );
    assert!(script.is_complete());
    // 登录提示应答过之后，会话里单独出现的密码提示不再自动填入。
    assert!(script.advance(b"\r\nPassword: ", later(now, 30)).is_empty());
    assert!(
        script
            .advance(b"\r\nEnter password: ", later(now, 31))
            .is_empty()
    );
}

#[test]
fn password_only_expect_expires_when_no_login_prompt_appears() {
    let mut script = script(config(("", ""), ("Password:", "secret")));
    let now = Instant::now();
    assert!(script.advance(b"user@host:~$ ", now).is_empty());
    script.on_timeout(later(now, 3));
    assert!(script.is_complete());
    assert!(
        script
            .advance(b"sudo -i\r\nPassword: ", later(now, 4))
            .is_empty()
    );
}

#[test]
fn abandons_a_sequence_when_the_next_prompt_never_arrives() {
    let mut script = git_script();
    let now = Instant::now();
    assert_eq!(answered(&mut script, b"Username: ", now), ["alice"]);
    assert!(script.advance(b"Password: ", later(now, 61)).is_empty());
    assert!(script.is_complete());

    // 登录之后的序列同样有时限，很久以前应答的用户名不会让后面的密码提示被填入。
    signed_in(&mut script, now);
    answered(&mut script, GIT_USERNAME, now);
    assert!(script.advance(b"\r\nPassword: ", later(now, 61)).is_empty());
}

#[test]
fn login_phase_ends_after_grace_without_any_prompt() {
    let mut script = git_script();
    let now = Instant::now();
    assert!(!script.is_complete());
    assert!(script.advance(b"Last login: today\r\n", now).is_empty());
    assert!(!script.is_complete(), "首段输出后先留给登录提示一点时间");
    script.on_timeout(now + LOGIN_PROMPT_GRACE / 2);
    assert!(!script.is_complete());
    script.on_timeout(now + LOGIN_PROMPT_GRACE);
    assert!(script.is_complete());
}

#[test]
fn no_expect_rules_means_login_is_already_complete() {
    assert!(script(config(("", ""), ("", ""))).is_complete());
}

#[test]
fn matches_a_prompt_split_across_reads() {
    let mut script = script(config(("", ""), (r"(?i)password\s*:", "secret")));
    let now = Instant::now();
    assert!(script.advance(b"Pass", now).is_empty());
    assert_eq!(answered(&mut script, b"word: ", now), ["secret"]);
}

#[test]
fn strips_control_sequences_around_the_prompt() {
    let mut script = git_script();
    let now = Instant::now();
    assert!(script.advance(b"\x1b]0;window ti", now).is_empty());
    assert!(script.advance(b"tle\x07\x1b[32mUser", now).is_empty());
    assert_eq!(
        answered(&mut script, b"name\x1b[0m for 'https://x':\x1b[K ", now),
        ["alice"]
    );
}

#[test]
fn empty_send_uses_runtime_credentials() {
    let mut script = script(config(("Username:", ""), ("Password:", "")));
    let now = Instant::now();
    assert_eq!(answered(&mut script, b"Username: ", now), ["runtime-user"]);
    assert_eq!(
        answered(&mut script, b"Password: ", now),
        ["runtime-password"]
    );
}

#[test]
fn explicit_send_overrides_runtime_credentials_and_supports_escapes() {
    let mut script = script(config(
        ("Username:", r"operator\r"),
        ("Password:", r"secret\x21"),
    ));
    let now = Instant::now();
    assert_eq!(answered(&mut script, b"Username: ", now), ["operator"]);
    assert_eq!(answered(&mut script, b"Password: ", now), ["secret!"]);
}

#[test]
fn skips_step_without_runtime_fallback() {
    // 当前连接没有可用的运行时密码，单独的密码规则无从应答，只能忽略。
    let mut bare = SshLoginExpect::new(&config(("", ""), ("Password:", "")), "admin", None)
        .expect("password expect without a runtime password should be ignored");
    assert!(bare.is_complete());
    assert!(bare.advance(b"Password: ", Instant::now()).is_empty());
}

#[test]
fn rejects_send_without_expect_and_invalid_or_empty_regex() {
    let error = |username: (&str, &str), password: (&str, &str)| {
        SshLoginExpect::new(&config(username, password), "admin", None)
            .err()
            .map(|error| error.to_string())
    };
    assert!(
        error(("", "admin"), ("", ""))
            .unwrap()
            .contains("expect is required")
    );
    assert!(error(("(", "admin"), ("", "")).is_some());
    assert!(
        error((".*", "admin"), ("", ""))
            .unwrap()
            .contains("cannot match empty input")
    );
}

#[test]
fn stops_answering_after_the_session_limit() {
    let mut script = git_script();
    let now = Instant::now();
    signed_in(&mut script, now);
    let round = |script: &mut SshLoginExpect, index: u32| {
        let prompt = format!("\r\nPassword for 'https://host{index}': ");
        answered(script, prompt.as_bytes(), later(now, u64::from(index) * 60))
    };
    for index in 0..MAX_ANSWERS {
        assert_eq!(round(&mut script, index), ["token"], "第 {index} 次应答");
    }
    assert!(round(&mut script, MAX_ANSWERS).is_empty());
}
