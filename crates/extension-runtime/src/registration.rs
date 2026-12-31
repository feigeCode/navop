#[cfg(feature = "database")]
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[cfg(feature = "database")]
use db_view::extension_menu::DbTreeExtensionMenuItem;
use serde_json::Value;

use crate::extension::is_active_install_dir_name;
use crate::extension::manifest::{
    HostApiVersions, Manifest, ManifestError, current_host_version, load_and_check,
    required_spawn_permission, validate_panels, validate_shell_app, validate_tools,
};

use super::catalog::ExtensionRuntimeCatalog;
use super::types::{
    ExtensionRuntimeError, RegisteredDocumentExporter, RegisteredDocumentRenderer,
    RegisteredHtmlPreviewTransform, RegisteredIpcRuntimeBinding, RegisteredKeybindingContribution,
    RegisteredPanelContribution, RegisteredRemoteFileEditorCommand,
    RegisteredRemoteFileEditorContribution, RegisteredResourceConnectionContribution,
    RegisteredShellAppContribution, RegisteredToolContribution, WasmRuntimeBinding,
    command_descriptor, runtime_key, slot_item_from_menu,
};
use one_core::command_registry::{CommandDescriptor, CommandHandler};

static WASM_REGISTRATION_LOG_KEYS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// 从 `/contributes/tools/<id>/<field>` 风格的错误路径里取出工具 id。
fn tool_id_from_field(field: &str) -> String {
    field
        .strip_prefix("/contributes/tools/")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("unknown")
        .to_string()
}

fn validate_resource_connection(
    manifest: &Manifest,
    connection: &crate::extension::manifest::ResourceConnectionContrib,
    ids: &mut HashSet<String>,
) -> Result<(), ExtensionRuntimeError> {
    let connection_id = connection.id.trim();
    if connection_id.is_empty() {
        return invalid_connection("connection id must not be empty");
    }
    if invalid_connection_identifier(connection_id) {
        return invalid_connection("connection id contains reserved path characters");
    }
    if !ids.insert(connection_id.to_string()) {
        return invalid_connection(format!("duplicate connection id `{connection_id}`"));
    }
    validate_connection_summary(connection)?;
    if let Some(terminal) = &connection.terminal {
        // 终端型连接由宿主直接起本地进程:没有提供者进程,也不经过工作台 / shell 视图。
        validate_terminal_connection(connection, terminal)?;
        validate_connection_icon(connection)?;
        return validate_connection_form(connection);
    }
    if connection.runtime_id.trim().is_empty() || connection.resource_type.trim().is_empty() {
        return invalid_connection("runtimeId and resourceType must not be empty");
    }
    if !manifest
        .runtime
        .ipc
        .iter()
        .any(|runtime| runtime.id == connection.runtime_id)
    {
        return invalid_connection(format!("unknown IPC runtime `{}`", connection.runtime_id));
    }
    if let Some(route) = connection.route.as_deref() {
        if route.trim().is_empty() {
            return invalid_connection("connection route must not be empty");
        }
        let Some(app) = manifest.contributes.shell_app.as_ref() else {
            return invalid_connection("connection route requires a shellApp");
        };
        // 连接型 app 只需要 `resource`：连接上下文（runtimeId / resourceType /
        // 配置表单）由宿主通过 host.params 交给 app，v2 已删除 `context` 模块，
        // 不能再要求清单里出现这个名字。
        if !app
            .modules
            .contains(&crate::extension::manifest::ShellHostModule::Resource)
        {
            return invalid_connection("connection shellApp requires the resource module");
        }
        if !app
            .backends
            .values()
            .any(|runtime_id| runtime_id == &connection.runtime_id)
        {
            return invalid_connection(
                "connection shellApp must expose the connection runtime as a backend",
            );
        }
    }
    validate_connection_icon(connection)?;
    validate_connection_form(connection)?;
    let has_secrets = connection
        .form
        .tabs
        .iter()
        .flat_map(|tab| &tab.fields)
        .any(|field| field.secret);
    if has_secrets
        && !manifest
            .permissions
            .iter()
            .any(|permission| permission == "secrets:read:self.*")
    {
        return invalid_connection("secret fields require secrets:read:self.* permission");
    }
    Ok(())
}

fn invalid_connection_identifier(value: &str) -> bool {
    value.contains([':', '/', '\\'])
}

fn validate_connection_summary(
    connection: &crate::extension::manifest::ResourceConnectionContrib,
) -> Result<(), ExtensionRuntimeError> {
    use crate::extension::manifest::{ResourceConnectionFieldType, contributes::summary_fields};
    let Some(summary) = &connection.summary else {
        return Ok(());
    };
    let fields: Vec<_> = connection
        .form
        .tabs
        .iter()
        .flat_map(|tab| &tab.fields)
        .collect();
    for template in [Some(summary.template.as_str()), summary.fallback.as_deref()]
        .into_iter()
        .flatten()
    {
        if template.trim().is_empty() {
            return invalid_connection("connection summary template must not be empty");
        }
        let referenced = match summary_fields(template) {
            Ok(fields) => fields,
            Err(error) => return invalid_connection(error),
        };
        for name in referenced {
            let Some(field) = fields.iter().find(|field| field.id == name) else {
                return invalid_connection(format!(
                    "connection summary references unknown field `{name}`"
                ));
            };
            if field.secret
                || matches!(
                    field.field_type,
                    ResourceConnectionFieldType::Password
                        | ResourceConnectionFieldType::Auth
                        | ResourceConnectionFieldType::Icon
                )
            {
                return invalid_connection(format!(
                    "connection summary must not reference credential field `{name}`"
                ));
            }
        }
    }
    Ok(())
}

/// 终端型连接的注册期校验:
/// - 不能同时声明提供者(runtimeId / resourceType)或 shell 视图;
/// - 模板语法正确,`command` 固定;
/// - 占位符只能引用表单里存在的非敏感文本类字段(没有提供者代为取密钥,
///   凭据也不应被拼进命令行 / 环境变量)。
fn validate_terminal_connection(
    connection: &crate::extension::manifest::ResourceConnectionContrib,
    terminal: &crate::extension::manifest::ResourceConnectionTerminal,
) -> Result<(), ExtensionRuntimeError> {
    use crate::extension::manifest::ResourceConnectionFieldType;
    if !connection.runtime_id.trim().is_empty()
        || !connection.resource_type.trim().is_empty()
        || connection.route.is_some()
    {
        return invalid_connection(
            "terminal connection must not declare runtimeId, resourceType or route",
        );
    }
    let referenced = match terminal.validate() {
        Ok(referenced) => referenced,
        Err(reason) => return invalid_connection(reason),
    };
    let fields: Vec<_> = connection
        .form
        .tabs
        .iter()
        .flat_map(|tab| &tab.fields)
        .collect();
    if fields.iter().any(|field| field.secret) {
        return invalid_connection("terminal connection must not declare secret fields");
    }
    for name in referenced {
        let Some(field) = fields.iter().find(|field| field.id == name) else {
            return invalid_connection(format!(
                "terminal template references unknown field `{name}`"
            ));
        };
        if matches!(
            field.field_type,
            ResourceConnectionFieldType::Password | ResourceConnectionFieldType::Auth
        ) {
            return invalid_connection(format!(
                "terminal template must not reference credential field `{name}`"
            ));
        }
    }
    Ok(())
}

fn validate_connection_icon(
    connection: &crate::extension::manifest::ResourceConnectionContrib,
) -> Result<(), ExtensionRuntimeError> {
    let Some(icon) = connection.icon.as_deref() else {
        return Ok(());
    };
    let path = std::path::Path::new(icon);
    if path.is_absolute()
        || icon.starts_with("\\\\")
        || icon.starts_with("//")
        || icon.as_bytes().get(1) == Some(&b':')
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return invalid_connection("connection icon must stay within the extension root");
    }
    Ok(())
}

fn validate_connection_form(
    connection: &crate::extension::manifest::ResourceConnectionContrib,
) -> Result<(), ExtensionRuntimeError> {
    const RESERVED_FIELDS: &[&str] = &["name", "workspace", "remark", "sync_enabled", "team_id"];
    let mut fields = HashSet::new();
    let mut icon_fields = 0;
    let mut tabs = HashSet::new();
    for tab in &connection.form.tabs {
        if tab.id.trim().is_empty() || tab.label.trim().is_empty() || !tabs.insert(tab.id.clone()) {
            return invalid_connection(format!("duplicate or empty connection tab `{}`", tab.id));
        }
    }
    for field in connection.form.tabs.iter().flat_map(|tab| &tab.fields) {
        if field.id.trim().is_empty()
            || field.label.trim().is_empty()
            || invalid_connection_identifier(&field.id)
            || !fields.insert(field.id.clone())
        {
            return invalid_connection(format!("duplicate connection field `{}`", field.id));
        }
        if RESERVED_FIELDS.contains(&field.id.as_str()) {
            return invalid_connection(format!(
                "connection field `{}` is reserved by the host",
                field.id
            ));
        }
        if field.secret
            && field.field_type != crate::extension::manifest::ResourceConnectionFieldType::Password
        {
            return invalid_connection(format!("secret field `{}` must use Password", field.id));
        }
        validate_field_options(field)?;
        if field.field_type == crate::extension::manifest::ResourceConnectionFieldType::Icon {
            icon_fields += 1;
            if icon_fields > 1 {
                return invalid_connection("a connection can declare at most one icon field");
            }
        }
        if field.field_type == crate::extension::manifest::ResourceConnectionFieldType::Password
            && !field.secret
        {
            return invalid_connection(format!(
                "password field `{}` must declare secret=true",
                field.id
            ));
        }
        if field.secret
            && field
                .default_value
                .as_deref()
                .is_some_and(|value| !value.is_empty())
        {
            return invalid_connection(format!(
                "secret field `{}` cannot declare a default value",
                field.id
            ));
        }
    }
    for field in connection.form.tabs.iter().flat_map(|tab| &tab.fields) {
        for rule in &field.visible_when {
            if !fields.contains(&rule.field) {
                return invalid_connection(format!(
                    "connection field `{}` references unknown visibility field `{}`",
                    field.id, rule.field
                ));
            }
        }
    }
    Ok(())
}

fn validate_field_options(
    field: &crate::extension::manifest::ResourceConnectionFormField,
) -> Result<(), ExtensionRuntimeError> {
    use crate::extension::manifest::ResourceConnectionFieldType;
    match field.field_type {
        ResourceConnectionFieldType::Select => {
            let values = field
                .options
                .iter()
                .map(|option| option.value.as_str())
                .collect::<HashSet<_>>();
            if values.is_empty() || values.len() != field.options.len() {
                return invalid_connection(format!(
                    "select field `{}` requires unique options",
                    field.id
                ));
            }
            if field
                .default_value
                .as_deref()
                .is_some_and(|value| !values.contains(value))
            {
                return invalid_connection(format!(
                    "select field `{}` has an unknown default value",
                    field.id
                ));
            }
        }
        ResourceConnectionFieldType::Number => {
            if field
                .default_value
                .as_deref()
                .is_some_and(|value| value.parse::<i64>().is_err())
            {
                return invalid_connection(format!(
                    "number field `{}` has an invalid default value",
                    field.id
                ));
            }
        }
        ResourceConnectionFieldType::Checkbox => {
            if field
                .default_value
                .as_deref()
                .is_some_and(|value| value.parse::<bool>().is_err())
            {
                return invalid_connection(format!(
                    "checkbox field `{}` has an invalid default value",
                    field.id
                ));
            }
        }
        ResourceConnectionFieldType::Icon => {
            if field.default_value.is_some() || !field.options.is_empty() {
                return invalid_connection(format!(
                    "icon field `{}` cannot declare a default value or options",
                    field.id
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

fn invalid_connection<T>(reason: impl Into<String>) -> Result<T, ExtensionRuntimeError> {
    Err(ExtensionRuntimeError::InvalidResourceConnection(
        reason.into(),
    ))
}

impl ExtensionRuntimeCatalog {
    pub(super) fn register_manifest(
        &mut self,
        manifest: Manifest,
    ) -> Result<(), ExtensionRuntimeError> {
        self.register_wasm_runtimes(&manifest)?;
        self.register_ipc_runtimes(&manifest)?;
        self.register_shell_app(&manifest)?;
        self.register_panels(&manifest)?;
        self.register_tools(&manifest)?;
        self.register_resource_connections(&manifest)?;
        self.register_html_preview_transforms(&manifest)?;
        self.register_document_renderers(&manifest)?;
        self.register_document_exporters(&manifest)?;
        self.register_commands(&manifest)?;
        self.register_menu_slots(&manifest);
        self.register_toolbar_slots(&manifest);
        self.register_keybindings(&manifest);
        self.register_remote_file_editors(&manifest)?;
        #[cfg(feature = "database")]
        self.register_db_tree_menus(&manifest);
        Ok(())
    }

    fn register_ipc_runtimes(&mut self, manifest: &Manifest) -> Result<(), ExtensionRuntimeError> {
        for runtime in &manifest.runtime.ipc {
            let key = runtime_key(&manifest.id, &runtime.id);
            if self.ipc_runtimes.contains_key(&key) || self.wasm_runtimes.contains_key(&key) {
                return Err(ExtensionRuntimeError::DuplicateRuntime { id: key });
            }
            let working_dir = resolve_ipc_working_dir(
                &manifest.manifest_dir,
                runtime.entry.working_dir.as_deref(),
            );
            let command = resolve_ipc_command(&runtime.entry.command, &working_dir);
            self.ipc_runtimes.insert(
                key.clone(),
                RegisteredIpcRuntimeBinding {
                    extension_id: manifest.id.clone(),
                    runtime_key: key,
                    extension_root: manifest.manifest_dir.clone(),
                    command,
                    required_spawn_permission: required_spawn_permission(
                        &runtime.entry.command,
                        runtime.entry.working_dir.as_deref(),
                    ),
                    args: runtime.entry.args.clone(),
                    working_dir: Some(working_dir),
                    env: runtime.entry.env.clone(),
                    transport_kind: runtime.transport.kind.clone(),
                    connect_timeout_ms: runtime.transport.connect_timeout_ms,
                    auto_restart: runtime.auto_restart,
                    max_restart_attempts: runtime.max_restart_attempts,
                    shutdown_grace_ms: runtime.shutdown_grace_ms,
                    permissions: manifest.permissions.clone(),
                },
            );
        }
        Ok(())
    }

    fn register_shell_app(&mut self, manifest: &Manifest) -> Result<(), ExtensionRuntimeError> {
        validate_shell_app(manifest).map_err(|error| ExtensionRuntimeError::InvalidShellApp {
            field: error.field,
            reason: error.reason,
        })?;
        let Some(app) = manifest.contributes.shell_app.as_ref() else {
            return Ok(());
        };
        if self.shell_apps.contains_key(&manifest.id) {
            return Err(ExtensionRuntimeError::DuplicateShellApp {
                extension_id: manifest.id.clone(),
            });
        }
        let backends = app
            .backends
            .iter()
            .map(|(alias, runtime_id)| (alias.clone(), runtime_key(&manifest.id, runtime_id)))
            .collect();
        self.shell_apps.insert(
            manifest.id.clone(),
            RegisteredShellAppContribution {
                extension_id: manifest.id.clone(),
                extension_version: manifest.version.clone(),
                title: app.title.clone().unwrap_or_else(|| manifest.name.clone()),
                description: app.description.clone(),
                icon_path: app
                    .icon
                    .as_deref()
                    .map(|icon| resolve_extension_path(&manifest.manifest_dir, icon)),
                extension_root: manifest.manifest_dir.clone(),
                entry_path: resolve_extension_path(&manifest.manifest_dir, &app.entry),
                category: app.category.clone(),
                keywords: app.keywords.clone().unwrap_or_default(),
                backends,
                modules: app.modules.iter().copied().collect(),
                permissions: manifest.permissions.clone(),
                shell_api_version: manifest.api.shell.clone(),
                required_nsh_version: (!manifest.engines.nsh.trim().is_empty())
                    .then(|| manifest.engines.nsh.clone()),
            },
        );
        Ok(())
    }

    fn register_panels(&mut self, manifest: &Manifest) -> Result<(), ExtensionRuntimeError> {
        validate_panels(manifest).map_err(|error| ExtensionRuntimeError::InvalidPanel {
            field: error.field,
            reason: error.reason,
        })?;
        // 面板是 shellApp 的附加 surface：入口、能力模块都取自 app；
        // 校验已保证有 panels 就有 shellApp。
        let Some(app) = manifest.contributes.shell_app.as_ref() else {
            return Ok(());
        };
        for panel in &manifest.contributes.panels {
            self.panels.push(RegisteredPanelContribution {
                extension_id: manifest.id.clone(),
                extension_version: manifest.version.clone(),
                id: panel.id.clone(),
                title: panel
                    .title
                    .clone()
                    .unwrap_or_else(|| app.title.clone().unwrap_or_else(|| manifest.name.clone())),
                // 面板没写 icon 就回落到 app 图标：一个扩展通常只有一张
                // 品牌图标，没必要时每个面板都重复声明。
                icon_path: panel
                    .icon
                    .as_deref()
                    .or(app.icon.as_deref())
                    .map(|icon| resolve_extension_path(&manifest.manifest_dir, icon)),
                anchor: panel.anchor.clone(),
                placement: panel.placement,
                order: panel.order,
                when_clause: panel.when.clone().filter(|w| !w.trim().is_empty()),
                entry_path: resolve_extension_path(&manifest.manifest_dir, &app.entry),
                modules: app.modules.iter().copied().collect(),
            });
        }
        Ok(())
    }

    fn register_tools(&mut self, manifest: &Manifest) -> Result<(), ExtensionRuntimeError> {
        validate_tools(manifest).map_err(|error| ExtensionRuntimeError::InvalidTool {
            tool_id: tool_id_from_field(&error.field),
            reason: error.reason,
        })?;
        let Some(app) = manifest.contributes.shell_app.as_ref() else {
            return Ok(());
        };
        for tool in &manifest.contributes.tools {
            let Some(runtime_id) = app.backends.get(&tool.backend) else {
                return Err(ExtensionRuntimeError::InvalidTool {
                    tool_id: tool.id.clone(),
                    reason: format!("backend `{}` 不在 shellApp.backends 里", tool.backend),
                });
            };
            let key = runtime_key(&manifest.id, &tool.id);
            if self.tools.contains_key(&key) {
                return Err(ExtensionRuntimeError::InvalidTool {
                    tool_id: tool.id.clone(),
                    reason: "同一扩展内的工具 id 不能重复".to_string(),
                });
            }
            self.tools.insert(
                key,
                RegisteredToolContribution {
                    extension_id: manifest.id.clone(),
                    id: tool.id.clone(),
                    title: tool.title.clone(),
                    description: tool.description.clone(),
                    runtime_key: runtime_key(&manifest.id, runtime_id),
                    method: tool.method.clone(),
                    input_schema: tool.input_schema.clone(),
                    risk: tool.risk,
                    annotations: tool.annotations.clone(),
                    connection: tool.connection,
                    result_action: tool.result_action,
                    timeout_ms: tool.timeout_ms,
                    max_result_bytes: tool.max_result_bytes,
                },
            );
        }
        Ok(())
    }

    fn register_resource_connections(
        &mut self,
        manifest: &Manifest,
    ) -> Result<(), ExtensionRuntimeError> {
        let mut ids = HashSet::new();
        for connection in &manifest.contributes.connections {
            validate_resource_connection(manifest, connection, &mut ids)?;
            let id = connection.id.trim().to_string();
            let key = runtime_key(&manifest.id, &id);
            self.resource_connections.insert(
                key,
                RegisteredResourceConnectionContribution {
                    extension_id: manifest.id.clone(),
                    extension_root: manifest.manifest_dir.clone(),
                    id,
                    label: connection.label.clone(),
                    description: connection.description.clone(),
                    icon_path: connection
                        .icon
                        .as_deref()
                        .map(|icon| resolve_extension_path(&manifest.manifest_dir, icon)),
                    runtime_id: if connection.terminal.is_some() {
                        String::new()
                    } else {
                        runtime_key(&manifest.id, &connection.runtime_id)
                    },
                    resource_type: connection.resource_type.clone(),
                    route: connection.route.clone(),
                    terminal: connection.terminal.clone(),
                    form: connection.form.clone(),
                    summary: connection.summary.clone(),
                },
            );
        }
        Ok(())
    }

    fn register_wasm_runtimes(&mut self, manifest: &Manifest) -> Result<(), ExtensionRuntimeError> {
        for runtime in &manifest.runtime.wasm {
            let key = runtime_key(&manifest.id, &runtime.id);
            if self.wasm_runtimes.contains_key(&key) {
                return Err(ExtensionRuntimeError::DuplicateRuntime { id: key });
            }
            #[cfg(feature = "wasm-components")]
            let module_path = resolve_module_path(&manifest.manifest_dir, &runtime.module);
            #[cfg(feature = "wasm-components")]
            let module_path_for_log = module_path.display().to_string();
            #[cfg(not(feature = "wasm-components"))]
            let module_path_for_log = runtime.module.clone();
            #[cfg(feature = "wasm-components")]
            let config = extension_wasm::WasmRuntimeConfig {
                max_memory_mb: runtime.max_memory_mb,
                fuel_per_call: runtime.fuel_per_call,
                timeout_ms: runtime.timeout_ms,
            };
            tracing::debug!(
                target: "extension_loader",
                kind = "wasm",
                extension_id = %manifest.id,
                runtime_id = %runtime.id,
                runtime_key = %key,
                runtime_kind = ?runtime.kind,
                module = %runtime.module,
                module_path = %module_path_for_log,
                "registered wasm runtime"
            );
            self.wasm_runtimes.insert(
                key.clone(),
                WasmRuntimeBinding {
                    #[cfg(feature = "wasm-components")]
                    extension_id: manifest.id.clone(),
                    #[cfg(feature = "wasm-components")]
                    runtime_key: key,
                    kind: runtime.kind,
                    #[cfg(feature = "wasm-components")]
                    module_path,
                    #[cfg(feature = "wasm-components")]
                    config,
                    permissions: manifest.permissions.clone(),
                },
            );
        }
        Ok(())
    }

    fn register_commands(&mut self, manifest: &Manifest) -> Result<(), ExtensionRuntimeError> {
        for command in &manifest.contributes.commands {
            // 三态 handler：
            // - "wasm"：headless component 动作，走原有 run_action 链路；
            // - "nsh"：打开扩展的 shell app tab（可带 route），要求扩展声明 shellApp；
            // - 其他（含默认 "builtin"）：暂不支持，静默跳过。
            if command.handler.kind == "nsh" {
                if self.shell_app(&manifest.id).is_none() {
                    return Err(ExtensionRuntimeError::InvalidShellApp {
                        field: "commands.handler".to_string(),
                        reason: format!(
                            "command `{}` uses handler kind `nsh` but the extension does not declare `contributes.shellApp`",
                            command.id
                        ),
                    });
                }
                let mut descriptor = CommandDescriptor::wasm(
                    command.id.clone(),
                    command.title.clone(),
                    CommandHandler::Nsh {
                        route: command.handler.route.clone(),
                    },
                )
                .with_extension(manifest.id.clone());
                if !command.category.is_empty() {
                    descriptor = descriptor.with_category(command.category.clone());
                }
                if let Some(icon) = &command.icon {
                    descriptor = descriptor.with_icon(icon.clone());
                }
                if let Some(when) = &command.enablement_when {
                    descriptor = descriptor.with_enablement(when.clone());
                }
                self.commands.register(descriptor)?;
                continue;
            }
            if command.handler.kind != "wasm" {
                continue;
            }
            let runtime_id = runtime_key(&manifest.id, &command.handler.runtime_id);
            if !self.wasm_runtimes.contains_key(&runtime_id) {
                return Err(ExtensionRuntimeError::UnknownRuntime {
                    command_id: command.id.clone(),
                    runtime_id: command.handler.runtime_id.clone(),
                });
            }
            let function = command
                .handler
                .function
                .clone()
                .unwrap_or_else(|| "invoke".to_string());
            self.commands.register(command_descriptor(
                &manifest.id,
                command,
                runtime_id,
                function,
            ))?;
        }
        Ok(())
    }

    fn register_html_preview_transforms(
        &mut self,
        manifest: &Manifest,
    ) -> Result<(), ExtensionRuntimeError> {
        for transform in &manifest.contributes.html_preview_transforms {
            let runtime_id = runtime_key(&manifest.id, &transform.runtime_id);
            if !self.wasm_runtimes.contains_key(&runtime_id) {
                return Err(ExtensionRuntimeError::UnknownRuntime {
                    command_id: transform.id.clone(),
                    runtime_id: transform.runtime_id.clone(),
                });
            }
            let assets_root = resolve_asset_root(&manifest.manifest_dir, &transform.assets);
            html_preview::register_extension_asset_root(&manifest.id, assets_root.clone());
            self.html_preview_transforms
                .push(RegisteredHtmlPreviewTransform {
                    extension_id: manifest.id.clone(),
                    id: transform.id.clone(),
                    runtime_id,
                    function: transform.function.clone(),
                    languages: transform.languages.clone(),
                    assets_root,
                });
        }
        Ok(())
    }

    fn register_document_renderers(
        &mut self,
        manifest: &Manifest,
    ) -> Result<(), ExtensionRuntimeError> {
        for renderer in &manifest.contributes.document_renderers {
            let runtime_id = runtime_key(&manifest.id, &renderer.runtime_id);
            if !self.wasm_runtimes.contains_key(&runtime_id) {
                return Err(ExtensionRuntimeError::UnknownRuntime {
                    command_id: renderer.id.clone(),
                    runtime_id: renderer.runtime_id.clone(),
                });
            }
            self.document_renderers.push(RegisteredDocumentRenderer {
                extension_id: manifest.id.clone(),
                id: renderer.id.clone(),
                display_name: renderer.display_name.clone(),
                runtime_id,
                function: renderer.function.clone(),
                block_kinds: renderer.block_kinds.clone(),
                output_media_types: renderer.output_media_types.clone(),
                priority: renderer.priority,
            });
        }
        Ok(())
    }

    fn register_document_exporters(
        &mut self,
        manifest: &Manifest,
    ) -> Result<(), ExtensionRuntimeError> {
        for exporter in &manifest.contributes.document_exporters {
            let runtime_id = runtime_key(&manifest.id, &exporter.runtime_id);
            if !self.wasm_runtimes.contains_key(&runtime_id) {
                return Err(ExtensionRuntimeError::UnknownRuntime {
                    command_id: exporter.id.clone(),
                    runtime_id: exporter.runtime_id.clone(),
                });
            }
            self.document_exporters.push(RegisteredDocumentExporter {
                extension_id: manifest.id.clone(),
                id: exporter.id.clone(),
                display_name: exporter.display_name.clone(),
                runtime_id,
                function: exporter.function.clone(),
                formats: exporter.formats.clone(),
                output_media_types: exporter.output_media_types.clone(),
                priority: exporter.priority,
            });
        }
        Ok(())
    }

    fn register_menu_slots(&mut self, manifest: &Manifest) {
        for (position, menus) in &manifest.contributes.menus {
            for menu in menus {
                self.menu_slots.add(
                    position.clone(),
                    slot_item_from_menu(
                        &manifest.id,
                        menu.command.id.clone(),
                        menu.label.clone(),
                        menu.group.clone(),
                        menu.when.clone(),
                        Value::Null,
                    ),
                );
            }
        }
    }

    fn register_toolbar_slots(&mut self, manifest: &Manifest) {
        for (position, toolbars) in &manifest.contributes.toolbars {
            for toolbar in toolbars {
                self.toolbar_slots.add(
                    position.clone(),
                    slot_item_from_menu(
                        &manifest.id,
                        toolbar.command.id.clone(),
                        toolbar.label.clone(),
                        toolbar.group.clone(),
                        toolbar.when.clone(),
                        Value::Null,
                    ),
                );
            }
        }
    }

    fn register_keybindings(&mut self, manifest: &Manifest) {
        self.keybindings
            .extend(manifest.contributes.keybindings.iter().map(|binding| {
                RegisteredKeybindingContribution {
                    extension_id: manifest.id.clone(),
                    command: binding.command.clone(),
                    key: binding.key.clone(),
                    mac: binding.mac.clone(),
                    linux: binding.linux.clone(),
                    windows: binding.windows.clone(),
                    when_clause: binding.when.clone(),
                }
            }));
    }

    fn register_remote_file_editors(
        &mut self,
        manifest: &Manifest,
    ) -> Result<(), ExtensionRuntimeError> {
        for editor in &manifest.contributes.remote_file_editors {
            validate_remote_file_editor(editor)?;
            self.remote_file_editors
                .push(RegisteredRemoteFileEditorContribution {
                    extension_id: manifest.id.clone(),
                    id: editor.id.clone(),
                    editor_key: runtime_key(&manifest.id, &editor.id),
                    display_name: editor.display_name.clone(),
                    platforms: editor.platforms.clone(),
                    file_masks: editor.file_masks.clone(),
                    priority: editor.priority,
                    command: RegisteredRemoteFileEditorCommand {
                        launch_mode: editor.command.launch_mode,
                        program_candidates: editor.command.program_candidates.clone(),
                        args: editor.command.args.clone(),
                    },
                });
        }
        Ok(())
    }

    #[cfg(feature = "database")]
    fn register_db_tree_menus(&mut self, manifest: &Manifest) {
        let command_titles = command_titles(manifest);
        // 菜单项直接复用命令声明的图标：右键菜单里同一命令在命令面板
        // 里长什么样，在这里就长什么样。
        let command_icons: std::collections::HashMap<&str, std::path::PathBuf> = manifest
            .contributes
            .commands
            .iter()
            .filter_map(|command| {
                command.icon.as_deref().map(|icon| {
                    (
                        command.id.as_str(),
                        resolve_extension_path(&manifest.manifest_dir, icon),
                    )
                })
            })
            .collect();
        for (position, toolbars) in &manifest.contributes.toolbars {
            if !matches!(position.as_str(), "db.editor.toolbar" | "db.result.toolbar") {
                continue;
            }
            for entry in toolbars {
                let id = &entry.command.id;
                if !self
                    .nsh_command(id)
                    .is_some_and(|(owner, _)| owner == manifest.id)
                {
                    continue;
                }
                self.db_tree_menus
                    .push(crate::types::RegisteredDbTreeMenuContribution {
                        position: position.clone(),
                        item: DbTreeExtensionMenuItem {
                            extension_id: manifest.id.clone(),
                            command_id: id.clone(),
                            label: entry
                                .label
                                .clone()
                                .or_else(|| command_titles.get(id.as_str()).cloned())
                                .unwrap_or_else(|| id.clone()),
                            icon: command_icons.get(id.as_str()).cloned(),
                            group: entry.group.clone(),
                            when_clause: entry.when.clone(),
                            requires_active: false,
                        },
                    });
            }
        }
        for (position, menus) in &manifest.contributes.menus {
            let workspace = matches!(position.as_str(), "db.editor.context" | "db.result.context");
            if !position.starts_with("db.tree.") && !workspace {
                continue;
            }
            for menu in menus {
                let command_id = menu.command.id.clone();
                if workspace
                    && !self
                        .nsh_command(&command_id)
                        .is_some_and(|(owner, _)| owner == manifest.id)
                {
                    continue;
                }
                let label = menu
                    .label
                    .clone()
                    .or_else(|| command_titles.get(command_id.as_str()).cloned())
                    .unwrap_or_else(|| command_id.clone());
                self.db_tree_menus
                    .push(crate::types::RegisteredDbTreeMenuContribution {
                        position: position.clone(),
                        item: DbTreeExtensionMenuItem {
                            extension_id: manifest.id.clone(),
                            icon: command_icons.get(command_id.as_str()).cloned(),
                            command_id,
                            label,
                            group: menu.group.clone(),
                            when_clause: menu.when.clone(),
                            requires_active: menu.requires_active,
                        },
                    });
            }
        }
    }
}

fn validate_remote_file_editor(
    editor: &crate::extension::manifest::contributes::RemoteFileEditorContrib,
) -> Result<(), ExtensionRuntimeError> {
    let invalid = |reason: &str| ExtensionRuntimeError::InvalidRemoteFileEditor {
        editor_id: editor.id.clone(),
        reason: reason.to_string(),
    };
    if editor.id.trim().is_empty() {
        return Err(invalid("id must not be empty"));
    }
    if editor.display_name.trim().is_empty() {
        return Err(invalid("displayName must not be empty"));
    }
    if editor.command.program_candidates.is_empty()
        || editor
            .command
            .program_candidates
            .iter()
            .any(|candidate| candidate.trim().is_empty())
    {
        return Err(invalid("command.programCandidates must not be empty"));
    }
    if editor.platforms.iter().any(|platform| {
        !matches!(
            platform.to_ascii_lowercase().as_str(),
            "windows" | "macos" | "linux"
        )
    }) {
        return Err(invalid("platforms contains an unsupported value"));
    }
    Ok(())
}

#[cfg(feature = "wasm-components")]
fn resolve_module_path(manifest_dir: &Path, module: &str) -> PathBuf {
    let path = Path::new(module);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    manifest_dir.join(path).components().collect()
}

fn resolve_extension_path(manifest_dir: &Path, path: &str) -> PathBuf {
    manifest_dir.join(path).components().collect()
}

fn resolve_asset_root(manifest_dir: &Path, assets: &str) -> PathBuf {
    if assets.trim().is_empty() {
        return manifest_dir.to_path_buf();
    }
    manifest_dir.join(assets).components().collect()
}

fn resolve_ipc_working_dir(manifest_dir: &Path, working_dir: Option<&str>) -> PathBuf {
    working_dir
        .filter(|path| !path.trim().is_empty())
        .map(|path| manifest_dir.join(path).components().collect())
        .unwrap_or_else(|| manifest_dir.to_path_buf())
}

fn resolve_ipc_command(command: &str, working_dir: &Path) -> PathBuf {
    let path = Path::new(command);
    if path.is_absolute() || (!command.contains('/') && !command.contains('\\')) {
        path.to_path_buf()
    } else {
        working_dir.join(path).components().collect()
    }
}

pub(crate) fn load_installed_composite_manifests(
    root: &Path,
) -> Result<Vec<Manifest>, ExtensionRuntimeError> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let host_version = current_host_version();
    let host_apis = HostApiVersions::current();
    let mut manifests = Vec::new();
    for entry in std::fs::read_dir(root).map_err(ExtensionRuntimeError::ReadCompositeRoot)? {
        let Ok(entry) = entry else {
            continue;
        };
        if !is_candidate_composite_dir(&entry) {
            continue;
        }
        match load_and_check(&entry.path(), &host_version, &host_apis) {
            Ok(manifest) => {
                let wasm_runtimes: Vec<_> = manifest
                    .runtime
                    .wasm
                    .iter()
                    .map(|runtime| runtime_key(&manifest.id, &runtime.id))
                    .collect();
                tracing::debug!(
                    target: "extension_loader",
                    kind = "wasm",
                    extension_id = %manifest.id,
                    name = %manifest.name,
                    version = %manifest.version,
                    path = %manifest.manifest_dir.display(),
                    wasm_runtimes = ?wasm_runtimes,
                    "loaded composite extension manifest"
                );
                manifests.push(manifest);
            }
            Err(ManifestError::NotFound(_)) => {}
            Err(err) => {
                let key = format!("skip:{}:{err:?}", entry.path().display());
                if should_log_wasm_registration_once(&key) {
                    tracing::warn!(
                        target: "extension_loader",
                        kind = "wasm",
                        "skip composite extension {} while building catalog: {err:?}",
                        entry.path().display()
                    );
                }
            }
        }
    }
    Ok(manifests)
}

fn should_log_wasm_registration_once(key: &str) -> bool {
    let seen = WASM_REGISTRATION_LOG_KEYS.get_or_init(|| Mutex::new(HashSet::new()));
    seen.lock()
        .map(|mut seen| seen.insert(key.to_string()))
        .unwrap_or(true)
}

fn is_candidate_composite_dir(entry: &std::fs::DirEntry) -> bool {
    let Ok(file_type) = entry.file_type() else {
        return false;
    };
    file_type.is_dir() && is_active_install_dir_name(&entry.file_name())
}

#[cfg(feature = "database")]
fn command_titles(manifest: &Manifest) -> BTreeMap<&str, String> {
    manifest
        .contributes
        .commands
        .iter()
        .map(|command| (command.id.as_str(), command.title.clone()))
        .collect()
}
