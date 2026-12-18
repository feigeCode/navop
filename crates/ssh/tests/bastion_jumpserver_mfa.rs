//! 堡垒机（JumpServer / koko）直连的二次认证回归。
//!
//! koko 的 SSH 认证流程是「先密码、partial success 之后再要 MFA」：password 方法通过后
//! 服务器返回 `PartialSuccessError`，把剩下的因素交给 keyboard-interactive，提示文案形如
//! `[OTP Code]: `（见 koko `pkg/auth/user_auth.go` / `pkg/auth/mfa_option.go`）。
//!
//! 这里复刻三种直连形态，防止两类回归：
//! - 密码已经被接受之后，客户端还拿同一个保存密码去回答「密码类」提示
//!   （例如堡垒机随后索要资产账号密码），只能被服务器拒签；
//! - 服务器没下发任何提示就拒了 keyboard-interactive，界面却报「二次认证失败」，
//!   让用户误以为验证码输错。

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::MethodSet;
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, Response, Server as _};
use ssh::{
    HostKeyVerifier, KeyboardInteractiveRequest, KeyboardInteractiveResponder, RusshClient,
    SshAuth, SshClient, SshConnectConfig,
};
use tokio::net::TcpListener;

const JUMP_PASSWORD: &str = "jump-password";
const ASSET_PASSWORD: &str = "asset-password";
const VERIFICATION_CODE: &str = "123456";
const USERNAME: &str = "admin#root#10.0.0.8";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JumpServerMode {
    /// 密码通过后要 MFA 验证码（koko 默认双因素）。
    OtpCodeAfterPassword,
    /// 密码通过后要**另一份**密码（JumpServer 资产账号密码），提示同时是密码类提示。
    AssetPasswordAfterPassword,
    /// 密码通过后 keyboard-interactive 被直接拒绝，不下发任何提示。
    KeyboardInteractiveRejectedWithoutPrompt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AuthEvent {
    NoneProbe,
    Password(String),
    KeyboardInteractiveStart,
    KeyboardInteractiveAnswers(Vec<String>),
}

#[derive(Clone)]
struct FakeJumpServer {
    mode: JumpServerMode,
    events: Arc<Mutex<Vec<AuthEvent>>>,
}

impl FakeJumpServer {
    fn new(mode: JumpServerMode) -> Self {
        Self {
            mode,
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn events(&self) -> Vec<AuthEvent> {
        self.events.lock().expect("events lock").clone()
    }

    /// 复刻 koko：初始只广告 password / publickey，keyboard-interactive 只会在密码
    /// 通过（partial success）之后由 `PartialSuccessError.Next` 动态提供。
    /// 见 jumpserver-dev/ssh v0.3.11 `server.go`（仅在 `KeyboardInteractiveHandler`
    /// 非空时才注册 KI 回调）与 koko `pkg/auth/ssh.go`。
    fn advertised_methods(&self) -> MethodSet {
        MethodSet::from(&[russh::MethodKind::Password, russh::MethodKind::PublicKey][..])
    }
}

struct FakeJumpServerHandler {
    mode: JumpServerMode,
    events: Arc<Mutex<Vec<AuthEvent>>>,
    /// 密码方法已经通过（RFC 4252 partial success）。
    password_accepted: bool,
}

impl FakeJumpServerHandler {
    fn record(&self, event: AuthEvent) {
        self.events.lock().expect("events lock").push(event);
    }

    fn partial(methods: &[russh::MethodKind], partial_success: bool) -> Auth {
        Auth::Reject {
            proceed_with_methods: Some(MethodSet::from(methods)),
            partial_success,
        }
    }

    fn prompt(prompt: &'static str, echo: bool) -> Auth {
        Auth::Partial {
            name: "MFA".into(),
            instructions: "Please Enter MFA Code.".into(),
            prompts: Cow::Owned(vec![(Cow::Borrowed(prompt), echo)]),
        }
    }

    fn answer_password(&mut self, password: &str) -> Auth {
        self.record(AuthEvent::Password(password.to_string()));
        if password != JUMP_PASSWORD {
            return Self::partial(&[russh::MethodKind::Password], false);
        }
        // 堡垒机口令通过，但还差第二因素（koko 用 PartialSuccessError 表达）。
        self.password_accepted = true;
        Self::partial(&[russh::MethodKind::KeyboardInteractive], true)
    }

    fn answer_keyboard_interactive(&mut self, response: Option<Response<'_>>) -> Auth {
        let Some(response) = response else {
            self.record(AuthEvent::KeyboardInteractiveStart);
            if !self.password_accepted {
                return Self::partial(&[russh::MethodKind::Password], false);
            }
            return match self.mode {
                JumpServerMode::OtpCodeAfterPassword => Self::prompt("[OTP Code]: ", true),
                JumpServerMode::AssetPasswordAfterPassword => Self::prompt("Password: ", false),
                JumpServerMode::KeyboardInteractiveRejectedWithoutPrompt => {
                    Self::partial(&[russh::MethodKind::Password], false)
                }
            };
        };

        let answers: Vec<String> = response
            .map(|answer| String::from_utf8_lossy(&answer).to_string())
            .collect();
        self.record(AuthEvent::KeyboardInteractiveAnswers(answers.clone()));

        let expected = match self.mode {
            JumpServerMode::OtpCodeAfterPassword => VERIFICATION_CODE,
            JumpServerMode::AssetPasswordAfterPassword => ASSET_PASSWORD,
            JumpServerMode::KeyboardInteractiveRejectedWithoutPrompt => {
                return Self::partial(&[russh::MethodKind::Password], false);
            }
        };
        if answers == [expected] {
            Auth::Accept
        } else {
            // koko 在验证码/口令不对时返回 authErr，本次会话作废。
            Self::partial(&[russh::MethodKind::KeyboardInteractive], false)
        }
    }
}

impl russh::server::Handler for FakeJumpServerHandler {
    type Error = anyhow::Error;

    async fn auth_none(&mut self, _: &str) -> Result<Auth, Self::Error> {
        self.record(AuthEvent::NoneProbe);
        Ok(Auth::reject())
    }

    async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(self.answer_password(password))
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        Ok(self.answer_keyboard_interactive(response))
    }
}

impl russh::server::Server for FakeJumpServer {
    type Handler = FakeJumpServerHandler;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self::Handler {
        FakeJumpServerHandler {
            mode: self.mode,
            events: self.events.clone(),
            password_accepted: false,
        }
    }
}

/// 与 `TerminalMfaResponder` 相同的策略：验证码由用户输入，密码提示只在密码方法
/// **还没通过**时用保存的凭据静默应答。
#[derive(Default)]
struct TerminalLikeResponder {
    saved_jump_password: String,
    /// 交给用户输入的提示。
    manual_prompts: Mutex<Vec<String>>,
    /// 用保存密码静默应答的提示。
    silent_prompts: Mutex<Vec<String>>,
}

impl TerminalLikeResponder {
    fn new(saved_jump_password: &str) -> Arc<Self> {
        Arc::new(Self {
            saved_jump_password: saved_jump_password.to_string(),
            ..Default::default()
        })
    }

    fn manual_prompts(&self) -> Vec<String> {
        self.manual_prompts.lock().expect("prompts lock").clone()
    }

    fn silent_prompts(&self) -> Vec<String> {
        self.silent_prompts.lock().expect("prompts lock").clone()
    }
}

#[async_trait::async_trait]
impl KeyboardInteractiveResponder for TerminalLikeResponder {
    async fn respond(&self, request: KeyboardInteractiveRequest) -> anyhow::Result<Vec<String>> {
        let mut manual_answers = Vec::new();
        {
            let mut manual = self.manual_prompts.lock().expect("prompts lock");
            let mut silent = self.silent_prompts.lock().expect("prompts lock");
            for prompt in &request.prompts {
                if ssh::password_prompt_needs_manual_input(&request, &prompt.prompt) {
                    manual.push(prompt.prompt.clone());
                    // 用户在这里输入的是「资产密码」，不是保存的堡垒机口令。
                    manual_answers.push(ASSET_PASSWORD.to_string());
                } else if ssh::is_password_prompt(&prompt.prompt) {
                    silent.push(prompt.prompt.clone());
                } else {
                    manual.push(prompt.prompt.clone());
                    manual_answers.push(VERIFICATION_CODE.to_string());
                }
            }
        }

        ssh::answers_for_keyboard_interactive(
            &request,
            &manual_answers,
            Some(&self.saved_jump_password),
            None,
        )
    }
}

async fn spawn_server(
    server: FakeJumpServer,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let socket = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("fake jump server should bind");
    let address = socket
        .local_addr()
        .expect("fake jump server should have an address");
    let methods = server.advertised_methods();
    let server_config = Arc::new(russh::server::Config {
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        methods,
        keys: vec![
            PrivateKey::random(&mut rand_010::rng(), Algorithm::Ed25519)
                .expect("test host key should be generated"),
        ],
        ..Default::default()
    });

    let task = tokio::spawn(async move {
        let mut server = server;
        let _ = server.run_on_socket(server_config, &socket).await;
    });

    (address, task)
}

fn connect_config(
    address: std::net::SocketAddr,
    responder: Arc<TerminalLikeResponder>,
) -> SshConnectConfig {
    SshConnectConfig {
        host: address.ip().to_string(),
        port: address.port(),
        username: USERNAME.to_string(),
        auth: SshAuth::Password(JUMP_PASSWORD.to_string()),
        timeout: Some(Duration::from_secs(30)),
        keepalive_interval: None,
        keepalive_max: None,
        jump_server: None,
        proxy: None,
        keyboard_interactive_responder: Some(responder as Arc<dyn KeyboardInteractiveResponder>),
        host_key_verifier: HostKeyVerifier::insecure(),
        x11_forwarding: false,
        allow_legacy_algorithms: false,
        forward_agent: false,
        agent_identities: Vec::new(),
        proxy_command: None,
    }
}

/// koko 默认双因素：密码通过后问 `[OTP Code]: `，验证码必须由用户输入。
#[tokio::test]
async fn jump_server_otp_prompt_after_password_is_answered_by_user() {
    let server = FakeJumpServer::new(JumpServerMode::OtpCodeAfterPassword);
    let (address, task) = spawn_server(server.clone()).await;
    let responder = TerminalLikeResponder::new(JUMP_PASSWORD);

    let result = RusshClient::connect(connect_config(address, responder.clone())).await;
    task.abort();

    assert!(
        result.is_ok(),
        "密码 + [OTP Code] 的堡垒机应能连通，实际错误：{:?}，服务器动作：{:?}",
        result.err(),
        server.events()
    );
    assert_eq!(
        responder.manual_prompts(),
        vec!["[OTP Code]: ".to_string()],
        "验证码提示必须交给用户输入"
    );
    assert!(
        responder.silent_prompts().is_empty(),
        "验证码提示不能被当成密码静默应答"
    );
    assert_eq!(
        server.events(),
        vec![
            AuthEvent::NoneProbe,
            AuthEvent::Password(JUMP_PASSWORD.to_string()),
            AuthEvent::KeyboardInteractiveStart,
            AuthEvent::KeyboardInteractiveAnswers(vec![VERIFICATION_CODE.to_string()]),
        ],
        "正确顺序是：探测 → 密码（partial success）→ keyboard-interactive 提交验证码"
    );
}

/// 堡垒机在密码通过后再问一次密码（资产账号密码）：不能用保存的堡垒机口令冒充。
#[tokio::test]
async fn jump_server_asset_password_after_password_is_asked_instead_of_reused() {
    let server = FakeJumpServer::new(JumpServerMode::AssetPasswordAfterPassword);
    let (address, task) = spawn_server(server.clone()).await;
    let responder = TerminalLikeResponder::new(JUMP_PASSWORD);

    let result = RusshClient::connect(connect_config(address, responder.clone())).await;
    task.abort();

    assert!(
        result.is_ok(),
        "资产密码提示交给用户输入后应能连通，实际错误：{:?}，服务器动作：{:?}",
        result.err(),
        server.events()
    );
    assert_eq!(
        responder.manual_prompts(),
        vec!["Password: ".to_string()],
        "密码方法已经通过后，密码类提示必须改由用户输入"
    );
    assert!(
        responder.silent_prompts().is_empty(),
        "同一个保存密码不能在密码已通过后再次静默提交"
    );
    assert_eq!(
        server.events(),
        vec![
            AuthEvent::NoneProbe,
            AuthEvent::Password(JUMP_PASSWORD.to_string()),
            AuthEvent::KeyboardInteractiveStart,
            AuthEvent::KeyboardInteractiveAnswers(vec![ASSET_PASSWORD.to_string()]),
        ],
        "客户端应提交用户输入的资产密码，而不是保存的堡垒机口令"
    );
}

/// 服务器没下发提示就拒了 keyboard-interactive：不能报「验证码错」误导用户。
#[tokio::test]
async fn jump_server_promptless_rejection_reports_missing_prompt() {
    let server = FakeJumpServer::new(JumpServerMode::KeyboardInteractiveRejectedWithoutPrompt);
    let (address, task) = spawn_server(server.clone()).await;
    let responder = TerminalLikeResponder::new(JUMP_PASSWORD);

    let result = RusshClient::connect(connect_config(address, responder.clone())).await;
    task.abort();

    let error = match result {
        Ok(_) => panic!("没有提示的 keyboard-interactive 不应认证成功"),
        Err(error) => error,
    };
    let message = format!("{error:#}");
    assert!(
        message.contains("without sending any prompt"),
        "失败信息应点明「服务器没下发提示就拒绝 keyboard-interactive」，而不是让用户以为验证码输错，实际：{message}"
    );
    assert!(
        responder.manual_prompts().is_empty() && responder.silent_prompts().is_empty(),
        "服务器没有下发提示时不应产生任何本地提示，实际手动 {:?} / 静默 {:?}",
        responder.manual_prompts(),
        responder.silent_prompts()
    );
}
