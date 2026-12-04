use super::tests::{answered, config, later, script, signed_in};
use std::time::Instant;

#[test]
fn password_headings_never_bypass_the_configured_pattern() {
    let now = Instant::now();
    for prompt in [
        b"Password policy:".as_slice(),
        b"Passcode:",
        b"Password for root:",
    ] {
        let mut initial = script(config(("", ""), (r"(?i)^password\s*:$", "secret")));
        assert!(initial.advance(prompt, now).is_empty(), "{prompt:?}");
        assert!(initial.advance(b"\r\n", now).is_empty());

        let mut waiting = script(config(
            (r"(?i)^username\s*:$", "alice"),
            (r"(?i)^password\s*:$", "secret"),
        ));
        assert_eq!(answered(&mut waiting, b"Username: ", now), ["alice"]);
        assert!(
            waiting.advance(prompt, later(now, 1)).is_empty(),
            "{prompt:?}"
        );

        let mut idle = script(config(("", ""), (r"(?i)^password\s*:$", "secret")));
        signed_in(&mut idle, now);
        assert!(idle.advance(prompt, later(now, 4)).is_empty(), "{prompt:?}");
    }
}

#[test]
fn username_resource_prompts_never_receive_the_password() {
    let now = Instant::now();
    for username in [("", ""), (r"(?i)^login\s*:$", "alice")] {
        for prompt in [
            b"\r\nUsername for 'https://github.com': ".as_slice(),
            b"\r\nUsername for 'https://password:': ",
        ] {
            let mut script = script(config(username, (r"(?i)password\s*:", "secret")));
            signed_in(&mut script, now);
            assert!(
                script.advance(prompt, later(now, 4)).is_empty(),
                "{prompt:?}"
            );
        }
    }
}

#[test]
fn resource_prompts_still_require_the_configured_pattern() {
    let now = Instant::now();
    let mut script = script(config(("", ""), (r"^PIN:$", "secret")));
    signed_in(&mut script, now);
    assert!(
        script
            .advance(b"\r\nPassword for 'https://github.com': ", later(now, 4))
            .is_empty()
    );
}

#[test]
fn a_password_rule_does_not_answer_a_passphrase_prompt() {
    let now = Instant::now();
    let mut script = script(config(("", ""), (r"(?i)password\s*:", "secret")));
    signed_in(&mut script, now);
    assert!(
        script
            .advance(
                b"\r\nPassphrase for 'ssh://git@example.com/repo': ",
                later(now, 4)
            )
            .is_empty()
    );
}

#[test]
fn anchored_rules_answer_matching_git_prompts() {
    let now = Instant::now();
    let mut script = script(config(
        (r"(?i)^username\s*:$", "alice"),
        (r"(?i)^password\s*:$", "secret"),
    ));
    signed_in(&mut script, now);
    assert!(script.advance(b"\r\nUser", later(now, 4)).is_empty());
    assert_eq!(
        answered(
            &mut script,
            b"name for 'https://github.com': ",
            later(now, 4)
        ),
        ["alice"]
    );
    assert_eq!(
        answered(
            &mut script,
            b"\r\nPassword for 'https://alice@github.com': ",
            later(now, 5)
        ),
        ["secret"]
    );
}
