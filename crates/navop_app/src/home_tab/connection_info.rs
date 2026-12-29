use super::*;

pub(super) fn card_connection_info(
    conn: &StoredConnection,
    catalog: Option<&extension_runtime::ExtensionRuntimeCatalog>,
) -> Option<String> {
    if cfg!(feature = "screenshot-safe") {
        return crate::screenshot_safe::connection_info(conn.connection_type, conn.id);
    }

    match conn.connection_type {
        ConnectionType::Database => conn.to_db_connection().ok().map(database_connection_info),
        ConnectionType::SshSftp => conn
            .to_ssh_params()
            .ok()
            .map(|params| format!("{}@{}:{}", params.username, params.host, params.port)),
        ConnectionType::Redis => conn.to_redis_params().ok().map(redis_connection_info),
        ConnectionType::MongoDB => conn.to_mongodb_params().ok().map(mongodb_connection_info),
        ConnectionType::Mqtt => conn.to_mqtt_params().ok().map(mqtt_connection_info),
        ConnectionType::Serial => conn.to_serial_params().ok().map(serial_connection_info),
        ConnectionType::Telnet => conn
            .to_telnet_params()
            .ok()
            .map(|params| format!("{}:{}", params.host, params.port)),
        ConnectionType::Rdp | ConnectionType::Vnc => conn
            .to_remote_desktop_params()
            .ok()
            .map(|params| remote_desktop_connection_info(&params)),
        ConnectionType::PortForwarding => conn
            .to_port_forwarding_params()
            .ok()
            .map(|params| port_forwarding_connection_info(&params)),
        ConnectionType::Extension => conn.to_extension_params().ok().and_then(|params| {
            let contribution = catalog.and_then(|catalog| {
                catalog.resource_connection(&params.extension_id, &params.contribution_id)
            });
            contribution
                .and_then(|contribution| contribution.summary.as_ref())
                .and_then(|summary| summary.render(&params.config))
                .or_else(|| {
                    Some(format!(
                        "{} / {}",
                        params.extension_id, params.contribution_id
                    ))
                })
        }),
        _ => None,
    }
}

pub(super) fn connection_display_name(conn: &StoredConnection) -> String {
    if cfg!(feature = "screenshot-safe") {
        return crate::screenshot_safe::connection_name(conn.connection_type, conn.id);
    }

    conn.name.clone()
}

fn database_connection_info(params: one_core::storage::DbConnectionConfig) -> String {
    if matches!(
        params.database_type,
        DatabaseType::SQLite | DatabaseType::DuckDB
    ) {
        return params.host;
    }
    let database = params
        .database
        .map(|database| format!("/{database}"))
        .unwrap_or_default();
    format!(
        "{}@{}:{}{}",
        params.username, params.host, params.port, database
    )
}

fn redis_connection_info(params: one_core::storage::RedisParams) -> String {
    match params.mode {
        RedisMode::Standalone => format!("{}:{}/{}", params.host, params.port, params.db_index),
        RedisMode::Sentinel => {
            let (master_name, sentinel_count) = params
                .sentinel
                .as_ref()
                .map(|sentinel| (sentinel.master_name.as_str(), sentinel.sentinels.len()))
                .unwrap_or(("sentinel", 0));
            format!("{master_name} (sentinel:{sentinel_count})")
        }
        RedisMode::Cluster => {
            let node_count = params
                .cluster
                .as_ref()
                .map(|cluster| cluster.nodes.len())
                .unwrap_or(0);
            format!("cluster ({node_count} nodes)")
        }
    }
}

fn mongodb_connection_info(params: one_core::storage::MongoDBParams) -> String {
    if !params.host.is_empty() {
        return params
            .port
            .map(|port| format!("{}:{port}", params.host))
            .unwrap_or(params.host);
    }
    if !params.connection_string.is_empty() {
        return params.connection_string;
    }
    "MongoDB".to_string()
}

fn mqtt_connection_info(params: one_core::storage::MqttParams) -> String {
    format!("{}:{}", params.host, params.port)
}

fn serial_connection_info(params: one_core::storage::SerialParams) -> String {
    let parity = match params.parity {
        one_core::storage::models::SerialParity::None => 'N',
        one_core::storage::models::SerialParity::Odd => 'O',
        one_core::storage::models::SerialParity::Even => 'E',
    };
    format!(
        "{} ({}, {}{}{})",
        params.port_name, params.baud_rate, params.data_bits, parity, params.stop_bits
    )
}

pub(super) fn remote_desktop_connection_info(params: &RemoteDesktopParams) -> String {
    match params.username.as_deref() {
        Some(username) => format!("{}@{}:{}", username, params.host, params.port),
        None => format!("{}:{}", params.host, params.port),
    }
}

pub(super) fn port_forwarding_connection_info(
    params: &one_core::storage::PortForwardingParams,
) -> String {
    match params.kind {
        one_core::storage::PortForwardingKind::Local => format!(
            "{}:{} -> {}:{}",
            params.bind_host, params.bind_port, params.target_host, params.target_port
        ),
        one_core::storage::PortForwardingKind::Remote => format!(
            "{}:{} <- {}:{}",
            params.bind_host, params.bind_port, params.target_host, params.target_port
        ),
        one_core::storage::PortForwardingKind::Dynamic => {
            format!("SOCKS {}:{}", params.bind_host, params.bind_port)
        }
    }
}

/// 生成复制连接的唯一名称
pub(super) fn generate_duplicate_name(
    original_name: &str,
    existing_names: &HashSet<String>,
) -> String {
    let base_name = t!("Home.duplicate_name", name = original_name).to_string();

    if !existing_names.contains(&base_name) {
        return base_name;
    }

    // 如果基础名称已存在，添加数字序号
    for i in 2..100 {
        let name = t!(
            "Home.duplicate_name_numbered",
            name = original_name,
            index = i
        )
        .to_string();
        if !existing_names.contains(&name) {
            return name;
        }
    }

    base_name
}

#[cfg(test)]
mod tests {
    use super::*;
    use one_core::storage::{SshAuthMethod, SshParams};

    fn extension_catalog() -> extension_runtime::ExtensionRuntimeCatalog {
        let manifest = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "id": "com.navop.jumpserver",
            "name": "JumpServer",
            "version": "0.1.0",
            "engines": {"onetcli": ">=0.1.0"},
            "permissions": ["shell:exec", "spawn:./bin/provider"],
            "runtime": {"ipc": [{"id": "main", "entry": {"command": "./bin/provider"}}]},
            "contributes": {"connections": [{
                "id": "jumpserver",
                "label": "JumpServer",
                "runtimeId": "main",
                "resourceType": "jumpserver",
                "form": {"tabs": [{
                    "id": "general",
                    "label": "General",
                    "fields": [
                        {"id": "ssh_host", "label": "Koko", "fieldType": "Text"},
                        {"id": "ssh_port", "label": "Port", "fieldType": "Number"},
                        {"id": "url", "label": "URL", "fieldType": "Text"}
                    ]
                }]},
                "summary": {"template": "{{ssh_host}}:{{ssh_port}}", "fallback": "{{url}}"}
            }]}
        }))
        .expect("extension manifest");
        extension_runtime::ExtensionRuntimeCatalog::from_manifests(vec![manifest])
            .expect("extension catalog")
    }

    fn extension_connection(config: serde_json::Value) -> StoredConnection {
        let params = one_core::storage::ExtensionConnectionParams::new(
            "com.navop.jumpserver",
            "jumpserver",
            config.as_object().cloned().expect("config object"),
            Default::default(),
        )
        .expect("extension params");
        StoredConnection::new_extension("jms".to_string(), params, None)
    }

    fn ssh_connection() -> StoredConnection {
        let params = SshParams {
            host: "10.2.0.8".to_string(),
            port: 22,
            username: "root".to_string(),
            auth_method: SshAuthMethod::Agent { endpoint: None },
            otp: None,
            remote_file: None,
            sftp_account: None,
            sftp_default_directory: None,
            disabled_jump_server: None,
            credential_reference: None,
            prompt_username: None,
            prompt_password: None,
            keyboard_interactive: None,
            terminal_encoding: Default::default(),
            terminal_type: Default::default(),
            connect_timeout: None,
            keepalive_interval: None,
            keepalive_max: None,
            default_directory: None,
            init_script: None,
            disable_shell_integration: None,
            isolate_session: None,
            jump_server: None,
            proxy: None,
            os_id: None,
            icon: None,
            icon_file_path: None,
            x11_forwarding: None,
            allow_legacy_algorithms: None,
            forward_agent: None,
            agent_forward_key: None,
            account_expect: Default::default(),
            proxy_command: None,
        };
        StoredConnection::new_ssh("production".to_string(), params, None)
    }

    #[test]
    fn extension_card_summary_uses_manifest_template() {
        let catalog = extension_catalog();
        let connection = extension_connection(serde_json::json!({
            "ssh_host": "koko.example.com",
            "ssh_port": 2222
        }));
        assert_eq!(
            card_connection_info(&connection, Some(&catalog)).as_deref(),
            Some("koko.example.com:2222")
        );

        let fallback = extension_connection(serde_json::json!({
            "url": "https://jms.example.com",
            "ssh_port": 2222
        }));
        assert_eq!(
            card_connection_info(&fallback, Some(&catalog)).as_deref(),
            Some("https://jms.example.com")
        );
    }

    #[test]
    fn ssh_card_summary_keeps_direct_target_without_active_jump_server() {
        assert_eq!(
            card_connection_info(&ssh_connection(), None).as_deref(),
            Some("root@10.2.0.8:22")
        );
    }
}
