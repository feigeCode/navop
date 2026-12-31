pub mod contributes;
pub mod menus;
mod panels_validation;
pub mod parser;
pub mod schema;
pub mod security;
mod security_rules;
mod shell_validation;
mod tools_validation;
pub mod versioning;

pub use contributes::{
    CommandContrib, DocumentExporterContrib, DocumentRendererContrib, PanelContrib, PanelPlacement,
    RemoteFileEditorLaunchMode, ResolvedTerminalLaunch, ResourceConnectionContrib,
    ResourceConnectionFieldType, ResourceConnectionForm, ResourceConnectionFormField,
    ResourceConnectionFormTab, ResourceConnectionSelectOption, ResourceConnectionSummary,
    ResourceConnectionTerminal, ResourceConnectionVisibilityRule, ShellAppContrib, ShellHostModule,
    TerminalLaunchError, ToolAnnotations, ToolContrib, ToolResultAction, ToolRisk,
};
#[cfg(test)]
pub use contributes::{CommandHandlerContrib, ContributesManifest, HtmlPreviewTransformContrib};
#[cfg(test)]
pub use menus::{MenuCommandRef, MenuContrib};
pub(crate) use panels_validation::validate_panels;
pub(crate) use parser::required_spawn_permission;
pub use parser::{ManifestError, load_and_check, load_from_dir};
#[cfg(test)]
pub use schema::{
    ApiVersions, Engines, IpcEntry, IpcRuntime, IpcTransport, RuntimeSection, WasmRuntime,
};
pub use schema::{Manifest, WasmRuntimeKind};
pub use security::build_permission_review;
pub(crate) use shell_validation::validate_shell_app;
pub(crate) use tools_validation::validate_tools;
pub use versioning::{HostApiVersions, current_host_version, set_current_host_version};

#[cfg(test)]
mod parser_tests;
