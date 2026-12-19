rust_i18n::i18n!("locales", fallback = "en");

mod connection_error;
mod connection_key;
mod dynamic_socks;
mod host_key;
mod interactive;
mod mfa;
mod ppk;
mod remote_forwarding;
mod session_manager;
mod session_registry;
mod socks5;
mod ssh;

pub use connection_error::{
    JumpChannelRejected, LegacyAlgorithmRequired, add_jump_channel_rejected_hint,
    add_legacy_algorithm_hint,
};
pub use connection_key::{
    ConnectionCredentialRevisions, ConnectionKey, ConnectionKeyError, CredentialRevision,
    CredentialScope,
};
pub use dynamic_socks::{DynamicSocksConfig, DynamicSocksTunnel, start_dynamic_socks_forward};
pub use host_key::{
    HostKeyAcceptance, HostKeyDetails, HostKeyIdentity, HostKeyPolicy, HostKeyProxyType,
    HostKeyRejection, HostKeyRoute, HostKeyVerifier, KnownHost,
};
pub use interactive::{note_user_input, user_input_idle, yield_to_user_input};
pub use mfa::{
    answers_for_keyboard_interactive, auto_answer_keyboard_interactive, is_otp_prompt,
    is_password_prompt, needs_manual_input, password_prompt_needs_manual_input,
};
pub use remote_forwarding::{
    RemotePortForwardConfig, RemotePortForwardTunnel, start_remote_port_forward_with_config,
};
pub use session_manager::SshSessionManager;
pub use session_registry::{
    SshSessionLease, SshSessionRegistry, SshSessionService, SshSessionServiceSnapshot,
    SshSessionServiceState, SshSessionShutdownReport,
};
pub use ssh::{
    AgentIdentity, AuthFailureMessages, BastionUserFormat, ChannelEvent, JumpMode,
    JumpServerConnectConfig, KeyboardInteractivePrompt, KeyboardInteractiveRequest,
    KeyboardInteractiveResponder, KeyboardInteractiveTarget, LocalPortForwardActivity,
    LocalPortForwardConfig, LocalPortForwardTunnel, ProxyConnectConfig, ProxyType, PtyConfig,
    RusshChannel, RusshClient, SshAuth, SshChannel, SshClient, SshConnectConfig,
    X11RequestRejected, authenticate_session, authenticate_session_with_fallbacks,
    authenticate_with_strategy, authenticate_with_strategy_for_target,
    build_client_preferred_algorithms, build_client_preferred_algorithms_with_legacy,
    connect_via_proxy, defaults, expand_auto_publickey_auth, public_key_line_for_file,
    start_local_port_forward, start_local_port_forward_with_config,
};
pub use x11_forwarding::{
    ForwardRequest, MagicCookie, ServerEndpoint, X11ForwardingStatus, X11Proxy, X11Resolution,
    resolution_generation, resolve_external,
};
