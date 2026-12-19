mod credential_prompt;
pub mod encoding;
pub(crate) mod exec_capture;
pub(crate) mod exec_supervisor;
pub mod history;
pub mod ingress_queue;
pub mod line_timeline;
mod local_shell;
pub mod osc;
pub mod performance_metrics;
pub mod pty_backend;
pub mod recording;
mod selection_text;
pub mod serial_backend;
mod serial_ingress;
mod session_logging;
mod session_password;
pub mod shell_integration;
pub mod ssh_backend;
mod ssh_expect;
mod ssh_ingress;
mod ssh_session_identity;
mod ssh_shell_integration;
pub mod telnet_backend;
mod telnet_expect;
mod telnet_ingress;
pub mod terminal;
pub mod tmux;
pub mod types;
#[cfg(target_os = "windows")]
mod windows_conpty;
#[cfg(any(test, target_os = "windows"))]
mod windows_environment;
#[cfg(any(test, target_os = "windows"))]
mod windows_shell_integration;
mod workspace_source;
mod wsl_distributions;
pub mod zmodem;

pub use credential_prompt::normalize_controlled_credential_prompt;
pub use exec_supervisor::TerminalExecError;
pub use line_timeline::{LineTimelineSample, SharedLineTimeline};
pub use local_shell::{
    local_config_from_custom_profile, local_config_from_settings,
    local_config_from_settings_with_profile,
};
pub use osc::{ReportedWorkingDir, TerminalNotification};
pub use performance_metrics::{
    TERMINAL_PERFORMANCE_METRICS_ENV, TerminalActivity, TerminalInputMetricSource,
    TerminalPerformanceMetrics, TerminalPerformanceSnapshot, TerminalPerformanceWindow,
    terminal_performance_metrics_enabled,
};
pub use pty_backend::{GpuiEventProxy, TerminalEvent};
pub use selection_text::selection_text_from_term;
pub use serial_backend::SerialBackend;
pub use ssh_backend::SshBackend;
pub use ssh_session_identity::{
    PersistedSshSessionIdentity, PersistedSshSessionIdentityError, SshSessionIdentityTransition,
};
pub use ssh_shell_integration::test_support;
pub use telnet_backend::TelnetBackend;
pub use terminal::{TerminalScrollProxy, TerminalSessionMode, TerminalTextSnapshot};
pub use types::{
    LocalConfig, TerminalBackend, TerminalControlAction, TerminalControlError,
    TerminalControlHandle, TerminalControlOutput, TerminalControlReadiness, TerminalControlRequest,
    TerminalExecCompletion, TerminalExecHandle, TerminalExecObserver, TerminalExecOutput,
    TerminalExecProgress, TerminalExecRequest, TerminalInputHandle, TerminalSize,
    TerminalTransferCancelHandle,
};
pub use workspace_source::{
    DockerExecResolver, DockerInvocation, HostResolver, LocalWorkspaceSource,
    WorkspaceSourceResolver, WslResolver, default_workspace_resolvers, docker_exec_invocation,
    resolve_local_workspace_source,
};
pub use wsl_distributions::{
    WslDistribution, list_wsl_distributions, local_config_for_wsl_distro,
    resolve_reported_working_dir, wsl_unc_root,
};

#[cfg(test)]
mod encoding_tests;
#[cfg(test)]
mod ingress_queue_tests;
#[cfg(test)]
mod performance_metrics_tests;
#[cfg(test)]
mod serial_ingress_tests;
#[cfg(test)]
mod ssh_ingress_tests;
