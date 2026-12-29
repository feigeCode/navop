use std::path::PathBuf;

use html_preview::resolve_extension_asset_url;

use crate::{
    ExtensionRuntimeCatalog,
    extension::manifest::{
        ApiVersions, CommandContrib, CommandHandlerContrib, ContributesManifest,
        DocumentExporterContrib, Engines, HtmlPreviewTransformContrib, IpcEntry, IpcRuntime,
        IpcTransport, Manifest, MenuCommandRef, MenuContrib, ResourceConnectionContrib,
        ResourceConnectionFieldType, ResourceConnectionForm, ResourceConnectionFormField,
        ResourceConnectionFormTab, ResourceConnectionTerminal, RuntimeSection, ShellAppContrib,
        ShellHostModule, WasmRuntime, WasmRuntimeKind,
        contributes::{
            RemoteFileEditorCommandContrib, RemoteFileEditorContrib, RemoteFileEditorLaunchMode,
        },
    },
};

#[test]
fn runtime_catalog_registers_wasm_command_and_db_tree_menu() {
    let mut manifest = base_manifest();
    manifest.runtime.wasm.push(wasm_runtime("main"));
    manifest
        .contributes
        .commands
        .push(command("main", "example.sync_table"));
    manifest.contributes.menus.insert(
        "db.tree.table".to_string(),
        vec![MenuContrib {
            command: MenuCommandRef {
                id: "example.sync_table".to_string(),
            },
            label: Some("同步表".to_string()),
            group: Some("extension@10".to_string()),
            when: Some("node.type == 'table'".to_string()),
            requires_active: true,
        }],
    );

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let menu_registry = catalog.db_tree_menu_registry();
    let table_items = menu_registry.items_for_node(db::DbNodeType::Table);

    assert!(
        catalog
            .component_permissions_for_command("example.sync_table")
            .is_ok()
    );
    assert_eq!(1, table_items.len());
    assert_eq!("com.example.tools", table_items[0].extension_id);
    assert_eq!("example.sync_table", table_items[0].command_id);
    assert_eq!("同步表", table_items[0].label);
}

#[test]
fn runtime_catalog_rejects_wasm_command_with_missing_runtime() {
    let mut manifest = base_manifest();
    manifest
        .contributes
        .commands
        .push(command("missing", "example.missing"));

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("unknown runtime_id"));
}

#[test]
fn nsh_database_editor_command_honors_selection_and_owner() {
    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(shell_app("ui/editor.js"));
    manifest.contributes.commands.push(
        serde_json::from_value(serde_json::json!({
            "id": "example.format", "title": "Format", "handler": {"kind": "nsh", "route": "format"}
        }))
        .unwrap(),
    );
    manifest.contributes.menus.insert(
        "db.editor.context".into(),
        serde_json::from_value(serde_json::json!([
            {"command": "example.format", "when": "editor.hasSelection"}, {"command": "missing"}
        ]))
        .unwrap(),
    );
    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let registry = catalog.db_tree_menu_registry();
    let items = |selected| {
        registry.commands_at(
            "db.editor.context",
            serde_json::json!({"editor": {"hasSelection": selected}}),
        )
    };
    assert!(items(false).is_empty());
    assert_eq!(items(true).len(), 1);
    assert_eq!(items(true)[0].label, "Format");
}

#[test]
fn runtime_catalog_registers_nsh_command_with_shell_app() {
    // kind == "nsh" 的命令：注册进 CommandRegistry，handler 带 route，
    // `nsh_command` 能查出 (extension_id, route)。
    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(shell_app("ui/explorer.js"));
    manifest.contributes.commands.push(CommandContrib {
        id: "example.open_explorer".to_string(),
        title: "打开资源浏览器".to_string(),
        category: String::new(),
        icon: None,
        enablement_when: None,
        handler: CommandHandlerContrib {
            kind: "nsh".to_string(),
            runtime_id: String::new(),
            function: None,
            route: Some("tables".to_string()),
        },
    });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();

    assert_eq!(
        Some(("com.example.tools".to_string(), Some("tables".to_string()))),
        catalog.nsh_command("example.open_explorer")
    );
    // nsh 命令不能走 wasm 绑定：component_binding 路径应报 UnsupportedCommand。
    assert!(
        catalog
            .component_permissions_for_command("example.open_explorer")
            .is_err()
    );
    // wasm 命令不会被误判为 nsh。
    assert_eq!(None, catalog.nsh_command("example.does_not_exist"));
}

#[test]
fn runtime_catalog_rejects_nsh_command_without_shell_app() {
    // kind == "nsh" 但扩展没有 shellApp：安装期报 InvalidShellApp。
    let mut manifest = base_manifest();
    manifest.contributes.commands.push(CommandContrib {
        id: "example.open_missing".to_string(),
        title: "打开不存在的 app".to_string(),
        category: String::new(),
        icon: None,
        enablement_when: None,
        handler: CommandHandlerContrib {
            kind: "nsh".to_string(),
            runtime_id: String::new(),
            function: None,
            route: None,
        },
    });

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("handler kind `nsh`"));
    assert!(error.to_string().contains("shellApp"));
}

#[test]
fn runtime_catalog_registers_panels_with_shell_app() {
    // contributes.panels：注册进 catalog，anchor 过滤 + order 排序。
    use crate::extension::manifest::PanelContrib;

    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(shell_app("ui/explorer.js"));
    manifest.contributes.panels = vec![
        PanelContrib {
            id: "example.monitor".to_string(),
            title: Some("监控".to_string()),
            icon: None,
            anchor: "terminal-sidebar".to_string(),
            placement: crate::extension::manifest::PanelPlacement::Bottom,
            order: 10,
            when: None,
        },
        PanelContrib {
            id: "example.quick".to_string(),
            title: Some("快捷".to_string()),
            icon: None,
            anchor: "terminal-sidebar".to_string(),
            placement: Default::default(),
            order: -5,
            when: Some("".to_string()),
        },
    ];

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();

    // anchor 过滤 + order 排序（quick 在前）。
    let panels = catalog.panels_for_anchor("terminal-sidebar");
    assert_eq!(2, panels.len());
    assert_eq!("example.quick", panels[0].id);
    assert_eq!("example.monitor", panels[1].id);
    // 精确查询。
    let monitor = catalog
        .panel("com.example.tools", "example.monitor")
        .expect("面板应能按 (extension, panel) 查到");
    assert_eq!("监控", monitor.title);
    // entry 继承 shellApp.entry。
    assert!(monitor.entry_path.ends_with("ui/explorer.js"));
    // placement 注册进 catalog，缺省为右侧。
    assert_eq!(
        crate::extension::manifest::PanelPlacement::Bottom,
        monitor.placement
    );
    assert_eq!(
        crate::extension::manifest::PanelPlacement::Right,
        panels[0].placement
    );
    // 不存在的 anchor 查不到。
    assert!(catalog.panels_for_anchor("main-sidebar").is_empty());
}

#[test]
fn runtime_catalog_rejects_panels_without_shell_app() {
    // 声明 panels 但没有 shellApp：安装期报 InvalidPanel。
    use crate::extension::manifest::PanelContrib;

    let mut manifest = base_manifest();
    manifest.contributes.panels = vec![PanelContrib {
        id: "example.orphan".to_string(),
        title: Some("孤儿面板".to_string()),
        icon: None,
        anchor: "terminal-sidebar".to_string(),
        placement: Default::default(),
        order: 0,
        when: None,
    }];

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("shellApp"), "错误信息：{error}");
}

#[test]
fn runtime_catalog_exposes_component_permissions_for_command() {
    let mut manifest = base_manifest();
    manifest.runtime.wasm.push(wasm_runtime("main"));
    manifest
        .contributes
        .commands
        .push(command("main", "example.search"));

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let permissions = catalog
        .component_permissions_for_command("example.search")
        .unwrap();

    assert_eq!(vec!["db:schema:*", "ui:notify"], permissions);
}

#[test]
fn runtime_catalog_registers_wasm_html_preview_transform_with_assets() {
    let mut manifest = base_manifest();
    manifest.runtime.wasm.push(wasm_runtime("main"));
    manifest
        .contributes
        .html_preview_transforms
        .push(HtmlPreviewTransformContrib {
            id: "example.decorate_html".to_string(),
            runtime_id: "main".to_string(),
            function: "transform-html".to_string(),
            languages: vec!["html".to_string(), "htm".to_string()],
            assets: "assets".to_string(),
        });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let transforms = catalog.html_preview_transforms_for_language("HTML");

    assert_eq!(1, transforms.len());
    assert_eq!("com.example.tools", transforms[0].extension_id);
    assert_eq!("example.decorate_html", transforms[0].id);
    assert_eq!("com.example.tools::main", transforms[0].runtime_id);
    assert_eq!("transform-html", transforms[0].function);
    assert_eq!(
        PathBuf::from("/tmp/com.example.tools/assets"),
        transforms[0].assets_root
    );
    assert_eq!(
        PathBuf::from("/tmp/com.example.tools/assets/app.css"),
        resolve_extension_asset_url("onet-extension://com.example.tools/app.css").unwrap()
    );
}

#[test]
fn runtime_catalog_resolves_document_exporter_by_format() {
    let mut manifest = base_manifest();
    manifest.runtime.wasm.push(wasm_runtime("exporter"));
    manifest
        .contributes
        .document_exporters
        .push(DocumentExporterContrib {
            id: "notes-documents".to_string(),
            display_name: "HTML, PDF and Word".to_string(),
            runtime_id: "exporter".to_string(),
            function: "export-document".to_string(),
            formats: vec!["html".to_string(), "pdf".to_string(), "docx".to_string()],
            output_media_types: vec!["text/html".to_string(), "application/pdf".to_string()],
            priority: 100,
        });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let exporter = catalog.document_exporter_for_format("PDF").unwrap();

    assert_eq!("notes-documents", exporter.id);
    assert_eq!("com.example.tools::exporter", exporter.runtime_id);
    assert_eq!("export-document", exporter.function);
    assert!(catalog.document_exporter_for_format("odt").is_none());
}

#[test]
fn runtime_catalog_registers_remote_file_editors() {
    let mut manifest = base_manifest();
    manifest
        .contributes
        .remote_file_editors
        .push(RemoteFileEditorContrib {
            id: "notepad-plus-plus".to_string(),
            display_name: "Notepad++".to_string(),
            platforms: vec!["windows".to_string()],
            file_masks: vec!["*".to_string()],
            priority: 100,
            command: RemoteFileEditorCommandContrib {
                launch_mode: RemoteFileEditorLaunchMode::MacosOpen,
                program_candidates: vec!["notepad++.exe".to_string()],
                args: vec!["{file}".to_string()],
            },
        });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let editors = catalog.remote_file_editors();

    assert_eq!(1, editors.len());
    assert_eq!("com.example.tools", editors[0].extension_id);
    assert_eq!("notepad-plus-plus", editors[0].id);
    assert_eq!(
        "com.example.tools::notepad-plus-plus",
        editors[0].editor_key
    );
    assert_eq!("Notepad++", editors[0].display_name);
    assert_eq!(vec!["windows"], editors[0].platforms);
    assert_eq!(vec!["*"], editors[0].file_masks);
    assert_eq!(100, editors[0].priority);
    assert_eq!(
        RemoteFileEditorLaunchMode::MacosOpen,
        editors[0].command.launch_mode
    );
    assert_eq!(vec!["notepad++.exe"], editors[0].command.program_candidates);
    assert_eq!(vec!["{file}"], editors[0].command.args);
}

#[test]
fn runtime_catalog_registers_shell_app_with_resolved_backend() {
    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(shell_app("ui/explorer.js"));

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let app = catalog.shell_app("com.example.tools").unwrap();

    assert_eq!("Example Explorer", app.title);
    assert_eq!(
        PathBuf::from("/tmp/com.example.tools/ui/explorer.js"),
        app.entry_path
    );
    assert_eq!(
        Some("com.example.tools::provider"),
        app.backends.get("search").map(String::as_str)
    );
    assert_eq!(
        vec![ShellHostModule::Resource],
        app.modules.iter().copied().collect::<Vec<_>>()
    );
    assert_eq!(
        vec!["shell:exec", "spawn:./bin/provider", "secrets:read:self.*"],
        app.permissions
    );
}

#[test]
fn runtime_catalog_registers_extension_connection_with_optional_route() {
    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(shell_app("ui/explorer.js"));
    manifest.contributes.connections.push(resource_connection());

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let connection = catalog
        .resource_connection("com.example.tools", "search")
        .unwrap();

    assert_eq!("com.example.tools::provider", connection.runtime_id);
    assert_eq!("elasticsearch", connection.resource_type);
    assert_eq!(Some("explorer"), connection.route.as_deref());
    assert_eq!(2, connection.form.tabs[0].fields.len());
}

#[test]
fn runtime_catalog_registers_headless_extension_connection() {
    let mut manifest = shell_manifest();
    let mut connection = resource_connection();
    connection.route = None;
    manifest.contributes.connections.push(connection);

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();

    assert!(
        catalog
            .resource_connection("com.example.tools", "search")
            .unwrap()
            .route
            .is_none()
    );
}

#[test]
fn runtime_catalog_registers_terminal_connection_without_provider_runtime() {
    // 没有任何 ipc runtime 的扩展:终端型连接不需要提供者进程。
    let mut manifest = base_manifest();
    manifest.contributes.connections.push(terminal_connection());

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let connection = catalog
        .resource_connection("com.example.tools", "tsh")
        .unwrap();

    assert_eq!("", connection.runtime_id);
    assert!(connection.route.is_none());
    let terminal = connection.terminal.as_ref().unwrap();
    assert_eq!("tsh", terminal.command);
    assert_eq!(vec!["ssh", "{{target}}"], terminal.args);
}

#[test]
fn runtime_catalog_accepts_single_icon_field() {
    let mut manifest = shell_manifest();
    let mut connection = resource_connection();
    connection.route = None;
    connection.form.tabs[0].fields.push(icon_field());
    manifest.contributes.connections.push(connection);

    ExtensionRuntimeCatalog::from_manifests(vec![manifest]).expect("one icon field is allowed");
}

#[test]
fn runtime_catalog_rejects_second_icon_field_and_icon_options() {
    let mut manifest = shell_manifest();
    let mut connection = resource_connection();
    connection.route = None;
    connection.form.tabs[0].fields.push(icon_field());
    let mut duplicate = icon_field();
    duplicate.id = "icon2".into();
    connection.form.tabs[0].fields.push(duplicate);
    manifest.contributes.connections.push(connection);
    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(
        error.to_string().contains("at most one icon field"),
        "{error}"
    );

    let mut manifest = shell_manifest();
    let mut connection = resource_connection();
    connection.route = None;
    let mut field = icon_field();
    field
        .options
        .push(crate::extension::manifest::ResourceConnectionSelectOption {
            value: "a".into(),
            label: "A".into(),
        });
    connection.form.tabs[0].fields.push(field);
    manifest.contributes.connections.push(connection);
    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot declare a default value or options"),
        "{error}"
    );
}

fn icon_field() -> ResourceConnectionFormField {
    ResourceConnectionFormField {
        id: "icon".into(),
        label: "Icon".into(),
        field_type: ResourceConnectionFieldType::Icon,
        required: false,
        default_value: None,
        placeholder: None,
        secret: false,
        options: Vec::new(),
        visible_when: Vec::new(),
        rows: None,
    }
}

#[test]
fn runtime_catalog_rejects_terminal_connection_with_provider_fields() {
    for mutate in [
        (|c: &mut ResourceConnectionContrib| c.runtime_id = "provider".into()) as fn(&mut _),
        |c| c.resource_type = "tsh".into(),
        |c| c.route = Some("explorer".into()),
    ] {
        let mut manifest = base_manifest();
        let mut connection = terminal_connection();
        mutate(&mut connection);
        manifest.contributes.connections.push(connection);

        let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("must not declare runtimeId, resourceType or route"),
            "{error}"
        );
    }
}

#[test]
fn runtime_catalog_rejects_terminal_template_with_unknown_or_credential_field() {
    let mut manifest = base_manifest();
    let mut connection = terminal_connection();
    connection.terminal.as_mut().unwrap().args = vec!["ssh".into(), "{{missing}}".into()];
    manifest.contributes.connections.push(connection);
    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(
        error.to_string().contains("unknown field `missing`"),
        "{error}"
    );

    let mut manifest = base_manifest();
    let mut connection = terminal_connection();
    connection.form.tabs[0].fields[0].field_type = ResourceConnectionFieldType::Auth;
    manifest.contributes.connections.push(connection);
    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(
        error.to_string().contains("credential field `target`"),
        "{error}"
    );
}

#[test]
fn runtime_catalog_rejects_terminal_connection_with_secret_field_or_placeholder_command() {
    let mut manifest = base_manifest();
    let mut connection = terminal_connection();
    connection.form.tabs[0]
        .fields
        .push(ResourceConnectionFormField {
            id: "token".into(),
            label: "Token".into(),
            field_type: ResourceConnectionFieldType::Password,
            required: false,
            default_value: None,
            placeholder: None,
            secret: true,
            options: Vec::new(),
            visible_when: Vec::new(),
            rows: None,
        });
    manifest.contributes.connections.push(connection);
    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(
        error.to_string().contains("must not declare secret fields"),
        "{error}"
    );

    let mut manifest = base_manifest();
    let mut connection = terminal_connection();
    connection.terminal.as_mut().unwrap().command = "{{target}}".into();
    manifest.contributes.connections.push(connection);
    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(
        error.to_string().contains("must not contain placeholders"),
        "{error}"
    );
}

#[test]
fn runtime_catalog_rejects_connection_secret_without_self_permission() {
    let mut manifest = shell_manifest();
    manifest
        .permissions
        .retain(|permission| permission != "secrets:read:self.*");
    let mut connection = resource_connection();
    connection.route = None;
    manifest.contributes.connections.push(connection);

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("secrets:read:self.*"), "{error}");
}

#[test]
fn runtime_catalog_rejects_connection_route_without_resource_module() {
    let mut app = shell_app("ui/explorer.js");
    app.modules = vec![ShellHostModule::Log];
    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(app);
    manifest.contributes.connections.push(resource_connection());

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(
        error.to_string().contains("requires the resource module"),
        "{error}"
    );
}

#[test]
fn runtime_catalog_rejects_connection_app_without_connection_runtime() {
    let mut app = shell_app("ui/explorer.js");
    app.backends.insert("search".into(), "other".into());
    let mut manifest = shell_manifest();
    manifest.runtime.ipc.push(IpcRuntime {
        id: "other".into(),
        entry: IpcEntry {
            command: "./bin/provider".into(),
            args: Vec::new(),
            working_dir: None,
            env: Default::default(),
        },
        transport: IpcTransport::default(),
        auto_restart: true,
        max_restart_attempts: 3,
        shutdown_grace_ms: 1_000,
    });
    manifest.contributes.shell_app = Some(app);
    manifest.contributes.connections.push(resource_connection());

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
    assert!(error.to_string().contains("connection runtime"), "{error}");
}

#[test]
fn runtime_catalog_rejects_unknown_visibility_field() {
    let mut manifest = shell_manifest();
    let mut connection = resource_connection();
    connection.route = None;
    connection.form.tabs[0].fields[0].visible_when.push(
        crate::extension::manifest::ResourceConnectionVisibilityRule {
            field: "missing".into(),
            equals: "true".into(),
        },
    );
    manifest.contributes.connections.push(connection);

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(
        error.to_string().contains("unknown visibility field"),
        "{error}"
    );
}

#[test]
fn runtime_catalog_accepts_connection_summary_template() {
    let mut manifest = shell_manifest();
    let mut connection = resource_connection();
    connection.route = None;
    connection.summary = Some(
        serde_json::from_value(serde_json::json!({"template": "{{url}}"}))
            .expect("summary declaration"),
    );
    manifest.contributes.connections.push(connection);

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).expect("summary");
    let connection = catalog
        .resource_connection("com.example.tools", "search")
        .unwrap();
    let summary = connection.summary.as_ref().expect("registered summary");
    assert_eq!(
        summary
            .render(&serde_json::Map::from_iter([(
                "url".into(),
                serde_json::Value::String("https://search.example.com".into()),
            )]))
            .as_deref(),
        Some("https://search.example.com")
    );
}

#[test]
fn runtime_catalog_rejects_connection_summary_with_unknown_or_credential_field() {
    for (template, expected) in [
        ("{{missing}}", "unknown field `missing`"),
        ("{{api_key}}", "credential field `api_key`"),
    ] {
        let mut manifest = shell_manifest();
        let mut connection = resource_connection();
        connection.route = None;
        connection.summary = Some(
            serde_json::from_value(serde_json::json!({"template": template}))
                .expect("summary declaration"),
        );
        manifest.contributes.connections.push(connection);

        let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

fn terminal_connection() -> ResourceConnectionContrib {
    ResourceConnectionContrib {
        id: "tsh".into(),
        label: "Teleport SSH".into(),
        description: None,
        icon: None,
        runtime_id: String::new(),
        resource_type: String::new(),
        route: None,
        terminal: Some(ResourceConnectionTerminal {
            command: "tsh".into(),
            args: vec!["ssh".into(), "{{target}}".into()],
            env: std::collections::BTreeMap::from([(
                "TELEPORT_PROXY".to_string(),
                "{{proxy}}".to_string(),
            )]),
            title: Some("{{target}}".into()),
        }),
        form: ResourceConnectionForm {
            tabs: vec![ResourceConnectionFormTab {
                id: "general".into(),
                label: "General".into(),
                fields: ["target", "proxy"]
                    .into_iter()
                    .map(|id| ResourceConnectionFormField {
                        id: id.into(),
                        label: id.into(),
                        field_type: ResourceConnectionFieldType::Text,
                        required: id == "target",
                        default_value: None,
                        placeholder: None,
                        secret: false,
                        options: Vec::new(),
                        visible_when: Vec::new(),
                        rows: None,
                    })
                    .collect(),
            }],
        },
        summary: None,
    }
}

fn resource_connection() -> ResourceConnectionContrib {
    ResourceConnectionContrib {
        id: "search".into(),
        label: "Search Cluster".into(),
        description: None,
        icon: None,
        runtime_id: "provider".into(),
        resource_type: "elasticsearch".into(),
        route: Some("explorer".into()),
        terminal: None,
        form: ResourceConnectionForm {
            tabs: vec![ResourceConnectionFormTab {
                id: "general".into(),
                label: "General".into(),
                fields: vec![
                    ResourceConnectionFormField {
                        id: "url".into(),
                        label: "URL".into(),
                        field_type: ResourceConnectionFieldType::Text,
                        required: true,
                        default_value: None,
                        placeholder: None,
                        secret: false,
                        options: Vec::new(),
                        visible_when: Vec::new(),
                        rows: None,
                    },
                    ResourceConnectionFormField {
                        id: "api_key".into(),
                        label: "API key".into(),
                        field_type: ResourceConnectionFieldType::Password,
                        required: false,
                        default_value: None,
                        placeholder: None,
                        secret: true,
                        options: Vec::new(),
                        visible_when: Vec::new(),
                        rows: None,
                    },
                ],
            }],
        },
        summary: None,
    }
}

#[test]
fn runtime_catalog_rejects_shell_app_with_unknown_backend() {
    let mut manifest = shell_manifest();
    let mut app = shell_app("ui/explorer.js");
    app.backends
        .insert("search".to_string(), "missing".to_string());
    manifest.contributes.shell_app = Some(app);

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("unknown IPC runtime"), "{error}");
}

#[test]
fn runtime_catalog_rejects_shell_app_without_shell_exec_permission() {
    let mut manifest = shell_manifest();
    manifest
        .permissions
        .retain(|permission| permission != "shell:exec");
    manifest.contributes.shell_app = Some(shell_app("ui/explorer.js"));

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("shell:exec"), "{error}");
}

#[test]
fn runtime_catalog_rejects_shell_app_with_reserved_backend_alias() {
    let mut manifest = shell_manifest();
    let mut app = shell_app("ui/explorer.js");
    app.backends.clear();
    app.backends
        .insert("navop".to_string(), "provider".to_string());
    manifest.contributes.shell_app = Some(app);

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("reserved"), "{error}");
}

#[test]
fn runtime_catalog_rejects_shell_app_entry_escape() {
    let mut manifest = shell_manifest();
    manifest.contributes.shell_app = Some(shell_app("../escape.js"));

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("entry"), "{error}");
}

#[test]
fn runtime_catalog_registers_resolved_ipc_runtime_binding() {
    let mut manifest = base_manifest();
    manifest.permissions = vec![
        "net:tcp:127.0.0.1:9092".to_string(),
        "secrets:read:kafka.*".to_string(),
        "spawn:./runtime/bin/provider".to_string(),
    ];
    manifest.runtime.ipc.push(IpcRuntime {
        id: "main".to_string(),
        entry: IpcEntry {
            command: "./bin/provider".to_string(),
            args: vec!["--mode".to_string(), "kafka".to_string()],
            working_dir: Some("runtime".to_string()),
            env: std::collections::BTreeMap::from([("RUST_LOG".to_string(), "info".to_string())]),
        },
        transport: IpcTransport {
            kind: "local_socket".to_string(),
            connect_timeout_ms: Some(7_500),
        },
        auto_restart: true,
        max_restart_attempts: 5,
        shutdown_grace_ms: 2_500,
    });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let binding = catalog.ipc_runtime_bindings().next().unwrap();

    assert_eq!("com.example.tools::main", binding.runtime_key);
    assert_eq!(
        PathBuf::from("/tmp/com.example.tools/runtime/bin/provider"),
        binding.command
    );
    assert_eq!(
        Some(PathBuf::from("/tmp/com.example.tools/runtime")),
        binding.working_dir
    );
    assert_eq!(vec!["--mode", "kafka"], binding.args);
    assert_eq!(
        Some("info"),
        binding.env.get("RUST_LOG").map(String::as_str)
    );
    assert_eq!("local_socket", binding.transport_kind);
    assert_eq!(Some(7_500), binding.connect_timeout_ms);
    assert!(binding.auto_restart);
    assert_eq!(5, binding.max_restart_attempts);
    assert_eq!(2_500, binding.shutdown_grace_ms);
    assert_eq!(
        vec![
            "net:tcp:127.0.0.1:9092",
            "secrets:read:kafka.*",
            "spawn:./runtime/bin/provider"
        ],
        binding.permissions
    );
}

#[test]
fn runtime_catalog_preserves_allowlisted_absolute_ipc_command() {
    let mut manifest = base_manifest();
    manifest.permissions.push("spawn:/usr/bin/env".to_string());
    manifest.runtime.ipc.push(IpcRuntime {
        id: "main".to_string(),
        entry: IpcEntry {
            command: "/usr/bin/env".to_string(),
            args: vec!["python3".to_string(), "./provider.py".to_string()],
            working_dir: None,
            env: std::collections::BTreeMap::new(),
        },
        transport: IpcTransport::default(),
        auto_restart: false,
        max_restart_attempts: 0,
        shutdown_grace_ms: 1_000,
    });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let binding = catalog.ipc_runtime_bindings().next().unwrap();

    assert_eq!(PathBuf::from("/usr/bin/env"), binding.command);
    assert_eq!(
        Some(PathBuf::from("/tmp/com.example.tools")),
        binding.working_dir
    );
}

#[test]
fn runtime_catalog_rejects_remote_editor_without_program_candidates() {
    let mut manifest = base_manifest();
    manifest
        .contributes
        .remote_file_editors
        .push(RemoteFileEditorContrib {
            id: "broken".to_string(),
            display_name: "Broken Editor".to_string(),
            platforms: Vec::new(),
            file_masks: Vec::new(),
            priority: 0,
            command: RemoteFileEditorCommandContrib::default(),
        });

    let error = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap_err();

    assert!(error.to_string().contains("programCandidates"));
}

#[test]
fn runtime_catalog_loads_compatible_extensions_from_composite_root() {
    let root = tempfile::TempDir::new().unwrap();
    write_composite_manifest(
        root.path(),
        "com.example.echo",
        r#"{
            "schema_version": 1,
            "id": "com.example.echo",
            "name": "Echo",
            "version": "0.1.0",
            "engines": { "onetcli": ">=0.1.0" },
            "runtime": {
                "wasm": [{
                    "id": "main",
                    "module": "./wasm/plugin.wasm",
                    "kind": "component"
                }]
            },
            "contributes": {
                "commands": [{
                    "id": "example.echo",
                    "title": "Echo",
                    "handler": {
                        "kind": "wasm",
                        "runtime_id": "main"
                    }
                }]
            }
        }"#,
    );
    write_composite_manifest(
        root.path(),
        "com.example.echo.backup-0.0.9",
        r#"{
            "schema_version": 1,
            "id": "com.example.echo",
            "name": "Echo Backup",
            "version": "0.0.9",
            "engines": { "onetcli": ">=0.1.0" },
            "runtime": {
                "wasm": [{
                    "id": "main",
                    "module": "./wasm/plugin.wasm",
                    "kind": "component"
                }]
            }
        }"#,
    );
    write_composite_manifest(
        root.path(),
        ".com.example.echo.install-backup-1-0",
        r#"{
            "schema_version": 1,
            "id": "com.example.echo",
            "name": "Echo Transaction Backup",
            "version": "0.0.8",
            "engines": { "onetcli": ">=0.1.0" },
            "runtime": {
                "wasm": [{
                    "id": "main",
                    "module": "./wasm/plugin.wasm",
                    "kind": "component"
                }]
            }
        }"#,
    );
    std::fs::create_dir_all(root.path().join("_staging")).unwrap();
    std::fs::create_dir_all(root.path().join("noise")).unwrap();

    let report =
        ExtensionRuntimeCatalog::from_installed_composite_root_with_report(root.path()).unwrap();
    let catalog = report.catalog;

    assert!(
        catalog
            .component_permissions_for_command("example.echo")
            .is_ok()
    );
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(report.loaded[0].id, "com.example.echo");
    assert_eq!(
        report.loaded[0].wasm_runtimes,
        vec!["com.example.echo::main".to_string()]
    );
}

#[test]
fn runtime_catalog_rebuild_after_uninstall_drops_db_tree_menu() {
    let root = tempfile::TempDir::new().unwrap();
    write_composite_manifest(
        root.path(),
        "com.example.cleanup",
        r#"{
            "schema_version": 1,
            "id": "com.example.cleanup",
            "name": "Cleanup",
            "version": "0.1.0",
            "engines": { "onetcli": ">=0.1.0" },
            "runtime": {
                "wasm": [{
                    "id": "main",
                    "module": "./wasm/plugin.wasm",
                    "kind": "component"
                }]
            },
            "contributes": {
                "commands": [{
                    "id": "cleanup.run",
                    "title": "Cleanup",
                    "handler": {
                        "kind": "wasm",
                        "runtime_id": "main"
                    }
                }],
                "menus": {
                    "db.tree.table": [{
                        "command": "cleanup.run",
                        "label": "Cleanup",
                        "group": "extension@10"
                    }]
                }
            }
        }"#,
    );

    let before = ExtensionRuntimeCatalog::from_installed_composite_root(root.path()).unwrap();
    assert_eq!(
        1,
        before
            .db_tree_menu_registry()
            .items_for_node(db::DbNodeType::Table)
            .len()
    );

    std::fs::remove_dir_all(root.path().join("com.example.cleanup")).unwrap();
    let after = ExtensionRuntimeCatalog::from_installed_composite_root(root.path()).unwrap();

    assert!(
        after
            .db_tree_menu_registry()
            .items_for_node(db::DbNodeType::Table)
            .is_empty()
    );
}

#[test]
fn runtime_catalog_panel_inherits_app_icon_when_panel_has_none() {
    use crate::extension::manifest::PanelContrib;

    let root = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(root.path().join("icons")).unwrap();
    std::fs::write(root.path().join("icons/app.svg"), "<svg/>").unwrap();
    std::fs::create_dir_all(root.path().join("ui")).unwrap();
    std::fs::write(root.path().join("ui/explorer.js"), "mount();").unwrap();

    let mut manifest = shell_manifest();
    manifest.manifest_dir = root.path().to_path_buf();
    let mut app = shell_app("ui/explorer.js");
    app.icon = Some("icons/app.svg".to_string());
    manifest.contributes.shell_app = Some(app);
    manifest.contributes.panels.push(PanelContrib {
        id: "inspector".to_string(),
        title: Some("检查器".to_string()),
        icon: None,
        anchor: "db-sidebar".to_string(),
        placement: Default::default(),
        order: 0,
        when: None,
    });

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let panels = catalog.panels_for_anchor("db-sidebar");

    assert_eq!(1, panels.len());
    assert_eq!(
        Some(root.path().join("icons/app.svg")),
        panels[0].icon_path,
        "面板没声明 icon 时应回落到 shellApp.icon"
    );
}

#[test]
fn runtime_catalog_db_tree_menu_items_carry_command_icons() {
    let mut manifest = base_manifest();
    manifest.runtime.wasm.push(wasm_runtime("main"));
    let mut cmd = command("main", "example.export_table");
    cmd.icon = Some("icons/export.svg".to_string());
    manifest.contributes.commands.push(cmd);
    manifest.contributes.menus.insert(
        "db.tree.table".to_string(),
        vec![MenuContrib {
            command: MenuCommandRef {
                id: "example.export_table".to_string(),
            },
            label: Some("导出表".to_string()),
            group: None,
            when: None,
            requires_active: true,
        }],
    );

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![manifest]).unwrap();
    let items = catalog
        .db_tree_menu_registry()
        .items_for_node(db::DbNodeType::Table);

    assert_eq!(1, items.len());
    assert_eq!(
        Some(PathBuf::from("/tmp/com.example.tools/icons/export.svg")),
        items[0].icon,
        "菜单项应复用命令声明的图标"
    );
}

fn shell_manifest() -> Manifest {
    let mut manifest = base_manifest();
    manifest.permissions = vec![
        "shell:exec".to_string(),
        "spawn:./bin/provider".to_string(),
        "secrets:read:self.*".to_string(),
    ];
    manifest.runtime.ipc.push(IpcRuntime {
        id: "provider".to_string(),
        entry: IpcEntry {
            command: "./bin/provider".to_string(),
            args: Vec::new(),
            working_dir: None,
            env: std::collections::BTreeMap::new(),
        },
        transport: IpcTransport::default(),
        auto_restart: true,
        max_restart_attempts: 3,
        shutdown_grace_ms: 1_000,
    });
    manifest
}

fn shell_app(entry: &str) -> ShellAppContrib {
    ShellAppContrib {
        title: Some("Example Explorer".to_string()),
        description: None,
        icon: None,
        entry: entry.to_string(),
        category: None,
        keywords: None,
        backends: std::collections::BTreeMap::from([(
            "search".to_string(),
            "provider".to_string(),
        )]),
        modules: vec![ShellHostModule::Resource],
    }
}

fn wasm_runtime(id: &str) -> WasmRuntime {
    WasmRuntime {
        id: id.to_string(),
        module: "./wasm/plugin.wasm".to_string(),
        kind: WasmRuntimeKind::Component,
        timeout_ms: 5_000,
        max_memory_mb: 64,
        fuel_per_call: 100_000_000,
    }
}

fn command(runtime_id: &str, command_id: &str) -> CommandContrib {
    CommandContrib {
        id: command_id.to_string(),
        title: "Sync Table".to_string(),
        category: String::new(),
        icon: None,
        enablement_when: Some("node.type == 'table'".to_string()),
        handler: CommandHandlerContrib {
            kind: "wasm".to_string(),
            runtime_id: runtime_id.to_string(),
            function: Some("run".to_string()),
            route: None,
        },
    }
}

fn base_manifest() -> Manifest {
    Manifest {
        schema_version: 1,
        id: "com.example.tools".to_string(),
        name: "Example Tools".to_string(),
        version: "0.1.0".to_string(),
        publisher: String::new(),
        license: String::new(),
        homepage: String::new(),
        repository: String::new(),
        icon: String::new(),
        description_i18n: String::new(),
        description: String::new(),
        categories: vec![],
        keywords: vec![],
        engines: Engines {
            onetcli: ">=0.1.0".to_string(),
            nsh: "0.3.0".to_string(),
        },
        api: ApiVersions::default(),
        activation: vec![],
        permissions: vec!["db:schema:*".to_string(), "ui:notify".to_string()],
        runtime: RuntimeSection::default(),
        contributes: ContributesManifest::default(),
        manifest_dir: PathBuf::from("/tmp/com.example.tools"),
    }
}

fn write_composite_manifest(root: &std::path::Path, id: &str, content: &str) {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extension.json"), content).unwrap();
}

#[test]
fn catalog_toolbox_lists_apps_without_connections() {
    // 工具箱按 app 列：没有连接型连接的扩展进工具箱；有连接的可通过连接打开，
    // 不再重复出现在工具箱里。
    let mut connected = shell_manifest();
    connected.contributes.shell_app = Some(shell_app("ui/explorer.js"));
    connected
        .contributes
        .connections
        .push(resource_connection());

    let mut standalone = shell_manifest();
    standalone.id = "com.example.standalone".to_string();
    standalone.contributes.shell_app = Some(shell_app("ui/standalone.js"));

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![connected, standalone]).unwrap();
    let ids: Vec<&str> = catalog
        .toolbox_apps()
        .iter()
        .map(|app| app.extension_id.as_str())
        .collect();
    assert!(
        ids.contains(&"com.example.standalone"),
        "无连接的 app 应进工具箱: {ids:?}"
    );
    assert!(
        !ids.contains(&"com.example.tools"),
        "有连接的 app 不应重复进工具箱: {ids:?}"
    );
}

#[test]
fn catalog_toolbox_excludes_apps_with_sidebar_panels() {
    // 侧栏面板只存在于终端 / 数据库连接里，页面依赖当前连接上下文（活动终端
    // 会话、选中的库表）。工具箱是无连接入口，打开只会停在空态，因此带面板的
    // app 不进工具箱；没有面板的独立 app 照旧列出。
    use crate::extension::manifest::PanelContrib;

    let mut panel_app = shell_manifest();
    panel_app.contributes.shell_app = Some(shell_app("ui/panel.js"));
    panel_app.contributes.panels.push(PanelContrib {
        id: "desk".to_string(),
        title: None,
        icon: None,
        anchor: "terminal-sidebar".to_string(),
        placement: Default::default(),
        order: 0,
        when: None,
    });

    let mut standalone = shell_manifest();
    standalone.id = "com.example.standalone".to_string();
    standalone.contributes.shell_app = Some(shell_app("ui/standalone.js"));

    let catalog = ExtensionRuntimeCatalog::from_manifests(vec![panel_app, standalone]).unwrap();
    let ids: Vec<&str> = catalog
        .toolbox_apps()
        .iter()
        .map(|app| app.extension_id.as_str())
        .collect();
    assert!(
        !ids.contains(&"com.example.tools"),
        "带侧栏面板的 app 依赖终端 / 数据库连接，不应进工具箱: {ids:?}"
    );
    assert!(
        ids.contains(&"com.example.standalone"),
        "无面板的独立 app 仍应进工具箱: {ids:?}"
    );
}
