use std::collections::HashMap;

use crate::storage::traits::Repository;
use crate::storage::{
    ConnectionType, CredentialEntry, CredentialReference, CredentialResolutionError, DatabaseType,
    DbConnectionConfig, FtpParams, JumpServerConfig, MongoDBParams, MongoDriverVariant,
    ProxyConfig, ProxyType, RedisMode, RedisParams, RedisSentinelConfig,
    RemoteDesktopBackendPreference, RemoteDesktopParams, RemoteDesktopProtocol, RemoteFileParams,
    RemoteFileProtocol, SshAccountExpect, SshAuthMethod, SshElevationExpect, SshParams,
    StoredConnection, TelnetLoginStep, TelnetParams, TerminalExpectSend,
};

use super::with_master_key;

fn password_reference(id: i64) -> CredentialReference {
    CredentialReference {
        credential_id: id,
        credential_cloud_id: None,
        username: true,
        password: true,
        private_key: false,
        passphrase: false,
    }
}

fn ssh_params(reference: Option<CredentialReference>) -> SshParams {
    SshParams {
        isolate_session: None,
        otp: None,
        remote_file: None,
        sftp_default_directory: None,
        disabled_jump_server: None,
        sftp_account: None,
        host: "ssh.example.com".to_string(),
        port: 22,
        username: "manual-user".to_string(),
        auth_method: SshAuthMethod::Password {
            password: "manual-password".to_string(),
        },
        credential_reference: reference,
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
        x11_forwarding: None,
        allow_legacy_algorithms: None,
        forward_agent: None,
        agent_forward_key: None,
        jump_server: None,
        proxy: None,
        os_id: None,
        icon: None,
        icon_file_path: None,
        account_expect: Default::default(),
        proxy_command: None,
    }
}

fn insert_password_credential(repository: &super::CredentialRepository) -> i64 {
    let mut credential = CredentialEntry::new("Shared login");
    credential.username = Some("vault-user".to_string());
    credential.password = Some("vault-password".to_string());
    repository
        .insert(&mut credential)
        .expect("insert credential")
}

#[test]
fn resolver_applies_shared_login_to_all_primary_connection_types() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let credential_id = insert_password_credential(&repository);
        let reference = Some(password_reference(credential_id));

        let ssh = repository
            .resolve_ssh(ssh_params(reference.clone()))
            .expect("resolve ssh");
        assert_eq!("vault-user", ssh.username);
        assert!(matches!(
            ssh.auth_method,
            SshAuthMethod::Password { ref password } if password == "vault-password"
        ));

        let database = repository
            .resolve_database(DbConnectionConfig {
                id: String::new(),
                database_type: DatabaseType::MySQL,
                name: "Database".to_string(),
                host: "db.example.com".to_string(),
                port: 3306,
                username: "manual-user".to_string(),
                password: "manual-password".to_string(),
                credential_reference: reference.clone(),
                database: None,
                service_name: None,
                sid: None,
                workspace_id: None,
                proxy: None,
                extra_params: HashMap::new(),
            })
            .expect("resolve database");
        assert_eq!("vault-user", database.username);
        assert_eq!("vault-password", database.password);

        let redis = repository
            .resolve_redis(RedisParams {
                host: "redis.example.com".to_string(),
                port: 6379,
                password: Some("manual-password".to_string()),
                username: Some("manual-user".to_string()),
                credential_reference: reference.clone(),
                db_index: 0,
                mode: RedisMode::Standalone,
                use_tls: false,
                connect_timeout: None,
                sentinel: None,
                cluster: None,
                ssh_tunnel: None,
            })
            .expect("resolve redis");
        assert_eq!(Some("vault-user"), redis.username.as_deref());
        assert_eq!(Some("vault-password"), redis.password.as_deref());

        let mongodb = repository
            .resolve_mongodb(MongoDBParams {
                driver_variant: MongoDriverVariant::Modern,
                connection_string: String::new(),
                host: "mongo.example.com".to_string(),
                port: Some(27017),
                database: None,
                username: Some("manual-user".to_string()),
                password: Some("manual-password".to_string()),
                credential_reference: reference.clone(),
                auth_source: None,
                replica_set: None,
                read_preference: None,
                use_srv_record: false,
                direct_connection: false,
                use_tls: false,
                connect_timeout_seconds: None,
                application_name: None,
                ssh_tunnel: None,
            })
            .expect("resolve mongodb");
        assert_eq!(Some("vault-user"), mongodb.username.as_deref());
        assert_eq!(Some("vault-password"), mongodb.password.as_deref());

        let remote = repository
            .resolve_remote_desktop(RemoteDesktopParams {
                protocol: RemoteDesktopProtocol::Rdp,
                host: "rdp.example.com".to_string(),
                port: 3389,
                username: Some("manual-user".to_string()),
                password: Some("manual-password".to_string()),
                credential_reference: reference,
                domain: None,
                read_only: false,
                audio_playback: false,
                proxy: None,
                backend_preference: RemoteDesktopBackendPreference::Canvas,
                rdp: None,
            })
            .expect("resolve remote desktop");
        assert_eq!(Some("vault-user"), remote.username.as_deref());
        assert_eq!(Some("vault-password"), remote.password.as_deref());
    });
}

#[test]
fn resolver_uses_only_credential_expect_and_ignores_connection_overrides() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut credential = CredentialEntry::new("Shared login");
        credential.username = Some("vault-user".to_string());
        credential.password = Some("vault-password".to_string());
        credential.ssh_expect = SshAccountExpect {
            elevation: Default::default(),
            username: TerminalExpectSend {
                expect: "Vault username:".to_string(),
                send: String::new(),
            },
            password: TerminalExpectSend {
                expect: "Vault password:".to_string(),
                send: String::new(),
            },
        };
        let credential_id = repository
            .insert(&mut credential)
            .expect("insert credential with expect rules");

        let mut connection = ssh_params(Some(password_reference(credential_id)));
        connection.account_expect.username = TerminalExpectSend {
            expect: "Connection username:".to_string(),
            send: "override-user".to_string(),
        };

        let resolved = repository.resolve_ssh(connection).expect("resolve ssh");

        assert_eq!(resolved.account_expect.username.expect, "Vault username:");
        assert!(resolved.account_expect.username.send.is_empty());
        assert_eq!(resolved.account_expect.password.expect, "Vault password:");
        assert!(resolved.account_expect.password.send.is_empty());
    });
}

#[test]
fn resolver_keeps_connection_elevation_expect() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut connection = ssh_params(None);
        connection.account_expect.elevation = SshElevationExpect {
            auto_fill: Some(true),
            password: "root-pass".to_string(),
        };

        let resolved = repository.resolve_ssh(connection).expect("resolve ssh");

        assert_eq!(resolved.account_expect.elevation.auto_fill, Some(true));
        assert_eq!(resolved.account_expect.elevation.password, "root-pass");
    });
}

#[test]
fn resolver_keeps_connection_elevation_over_the_keychain_default() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let credential_id = insert_password_credential(&repository);
        let mut connection = ssh_params(Some(password_reference(credential_id)));
        connection.account_expect.elevation = SshElevationExpect {
            auto_fill: Some(false),
            password: String::new(),
        };

        let resolved = repository.resolve_ssh(connection).expect("resolve ssh");

        assert_eq!(resolved.account_expect.elevation.auto_fill, Some(false));
        assert!(resolved.account_expect.elevation.password.is_empty());
    });
}

#[test]
fn resolver_applies_keychain_login_to_telnet_expect_steps() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let credential_id = insert_password_credential(&repository);
        let params = TelnetParams {
            host: "switch.example.com".to_string(),
            port: 23,
            credential_reference: Some(password_reference(credential_id)),
            prompt_username: None,
            prompt_password: None,
            backspace_code: Default::default(),
            login_script: vec![
                TelnetLoginStep {
                    expect: r"(?i)(?:login|username)\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: r"(?i)password\s*:".to_string(),
                    send: String::new(),
                },
                TelnetLoginStep {
                    expect: "token:".to_string(),
                    send: "explicit-token".to_string(),
                },
            ],
        };

        let resolved = repository.resolve_telnet(params).expect("resolve telnet");

        assert_eq!(resolved.login_script[0].send, "vault-user");
        assert_eq!(resolved.login_script[1].send, "vault-password");
        assert_eq!(resolved.login_script[2].send, "explicit-token");
    });
}

#[test]
fn resolver_reuses_keychain_expect_for_telnet_without_connection_script() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut credential = CredentialEntry::new("Telnet login");
        credential.username = Some("telnet-user".to_string());
        credential.password = Some("telnet-password".to_string());
        credential.ssh_expect = SshAccountExpect {
            elevation: Default::default(),
            username: TerminalExpectSend {
                expect: r"(?i)login\s*:".to_string(),
                send: String::new(),
            },
            password: TerminalExpectSend {
                expect: r"(?i)password\s*:".to_string(),
                send: String::new(),
            },
        };
        let credential_id = repository
            .insert(&mut credential)
            .expect("insert telnet credential");
        let original = StoredConnection::new_telnet(
            "Telnet".to_string(),
            TelnetParams {
                host: "switch.example.com".to_string(),
                port: 23,
                credential_reference: Some(password_reference(credential_id)),
                prompt_username: None,
                prompt_password: None,
                backspace_code: Default::default(),
                login_script: Vec::new(),
            },
            None,
        );
        let original_params = original.params.clone();

        let resolved = repository
            .resolve_connection(&original)
            .expect("resolve telnet connection");
        let resolved_params = resolved.to_telnet_params().expect("parse resolved telnet");

        assert_eq!(original.params, original_params);
        assert_eq!(resolved_params.login_script.len(), 2);
        assert_eq!(resolved_params.login_script[0].send, "telnet-user");
        assert_eq!(resolved_params.login_script[1].send, "telnet-password");
    });
}

#[test]
fn resolver_clears_legacy_connection_expect_without_a_credential_reference() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut connection = ssh_params(None);
        connection.account_expect.username = TerminalExpectSend {
            expect: "Legacy username:".to_string(),
            send: "legacy-user".to_string(),
        };
        connection.account_expect.password = TerminalExpectSend {
            expect: "Legacy password:".to_string(),
            send: "legacy-password".to_string(),
        };

        let resolved = repository.resolve_ssh(connection).expect("resolve ssh");

        assert!(resolved.account_expect.username.is_empty());
        assert!(resolved.account_expect.password.is_empty());
    });
}

#[test]
fn resolver_supports_proxy_jump_server_sentinel_and_private_key_content() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let login_id = insert_password_credential(&repository);
        let login_reference = Some(password_reference(login_id));
        let mut key = CredentialEntry::new("SSH key");
        key.username = Some("key-user".to_string());
        key.private_key_path = Some("/local/key".to_string());
        key.private_key_content = Some("private-key-content".to_string());
        key.passphrase = Some("key-passphrase".to_string());
        let key_id = repository.insert(&mut key).expect("insert key");
        let key_reference = Some(CredentialReference {
            credential_id: key_id,
            credential_cloud_id: None,
            username: true,
            password: false,
            private_key: true,
            passphrase: true,
        });

        let mut ssh = ssh_params(key_reference);
        ssh.proxy = Some(ProxyConfig {
            proxy_type: ProxyType::Socks5,
            host: "proxy.example.com".to_string(),
            port: 1080,
            username: None,
            password: None,
            credential_reference: login_reference.clone(),
        });
        ssh.jump_server = Some(JumpServerConfig {
            host: "jump.example.com".to_string(),
            port: 22,
            username: "manual".to_string(),
            auth_method: SshAuthMethod::Password {
                password: "manual".to_string(),
            },
            credential_reference: login_reference,
            mode: Default::default(),
            bastion: None,
        });
        let ssh = repository
            .resolve_ssh(ssh)
            .expect("resolve nested ssh auth");
        assert!(matches!(
            ssh.auth_method,
            SshAuthMethod::PrivateKeyContent {
                ref private_key,
                ref passphrase
            } if private_key == "private-key-content"
                && passphrase.as_deref() == Some("key-passphrase")
        ));
        assert_eq!(
            Some("vault-password"),
            ssh.proxy.as_ref().unwrap().password.as_deref()
        );
        assert_eq!("vault-user", ssh.jump_server.as_ref().unwrap().username);

        let sentinel = repository
            .resolve_redis(RedisParams {
                host: "redis.example.com".to_string(),
                port: 6379,
                password: None,
                username: None,
                credential_reference: None,
                db_index: 0,
                mode: RedisMode::Sentinel,
                use_tls: false,
                connect_timeout: None,
                sentinel: Some(RedisSentinelConfig {
                    master_name: "mymaster".to_string(),
                    sentinels: vec!["localhost:26379".to_string()],
                    sentinel_password: None,
                    credential_reference: Some(CredentialReference {
                        credential_id: login_id,
                        credential_cloud_id: None,
                        username: false,
                        password: true,
                        private_key: false,
                        passphrase: false,
                    }),
                }),
                cluster: None,
                ssh_tunnel: None,
            })
            .expect("resolve sentinel");
        assert_eq!(
            Some("vault-password"),
            sentinel
                .sentinel
                .as_ref()
                .unwrap()
                .sentinel_password
                .as_deref()
        );
    });
}

/// 关键场景：keychain 凭据用密码登录跳板机，同时把随身携带的私钥标记为
/// 「转发到 agent」。连接本身认证方式仍是密码，但 resolver 必须把私钥
/// 明文回填到 `agent_forward_key`，否则下游没有身份可加入本地 ssh-agent，
/// ForwardAgent 通道会白白打开却转发一个空 agent。
#[test]
fn resolver_forwards_credential_private_key_even_when_password_auth_is_selected() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut credential = CredentialEntry::new("Bastion with spare key");
        credential.username = Some("vault-user".to_string());
        credential.password = Some("vault-password".to_string());
        credential.private_key_content = Some("spare-private-key".to_string());
        credential.passphrase = Some("spare-passphrase".to_string());
        credential.forward_to_agent = true;
        let credential_id = repository
            .insert(&mut credential)
            .expect("insert credential");

        let reference = Some(password_reference(credential_id));
        let ssh = repository
            .resolve_ssh(ssh_params(reference))
            .expect("resolve ssh");

        assert!(
            matches!(
                ssh.auth_method,
                SshAuthMethod::Chain(ref steps) if matches!(
                    steps.as_slice(),
                    [
                        SshAuthMethod::Password { password },
                        SshAuthMethod::PrivateKeyContent { private_key, .. }
                    ] if password == "vault-password" && private_key == "spare-private-key"
                )
            ),
            "记录里同时有密码与私钥时应得到密码在前的认证链，实际：{:?}",
            ssh.auth_method
        );
        assert_eq!(Some(true), ssh.forward_agent);
        let forwarded = ssh
            .agent_forward_key
            .as_ref()
            .expect("agent_forward_key should be filled in for forward_to_agent credentials");
        assert_eq!(
            Some("spare-private-key"),
            forwarded.private_key_content.as_deref()
        );
        assert_eq!(Some("spare-passphrase"), forwarded.passphrase.as_deref());
    });
}

/// 选了钥匙串后，连接里残留的用户名、认证方式、「连接时输入」标记以及引用里的
/// 布尔标志都不能参与：登录信息只由钥匙串记录决定，保存的配置本身不被改写。
#[test]
fn resolver_ignores_saved_username_auth_method_and_flags_for_ssh_keychain() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut key = CredentialEntry::new("Key only");
        key.username = Some("vault-user".to_string());
        key.private_key_content = Some("vault-private-key".to_string());
        key.passphrase = Some("vault-passphrase".to_string());
        let key_id = repository.insert(&mut key).expect("insert credential");

        // 引用的各个标志全为 false，保存的却是用户名、Agent 认证和「连接时输入」。
        let mut stored = ssh_params(Some(CredentialReference {
            credential_id: key_id,
            credential_cloud_id: None,
            username: false,
            password: false,
            private_key: false,
            passphrase: false,
        }));
        stored.auth_method = SshAuthMethod::Agent { endpoint: None };
        stored.prompt_username = Some(true);
        stored.prompt_password = Some(true);
        let before = serde_json::to_string(&stored).expect("serialize stored params");

        let resolved = repository.resolve_ssh(stored.clone()).expect("resolve ssh");

        assert_eq!("vault-user", resolved.username);
        assert!(matches!(
            resolved.auth_method,
            SshAuthMethod::PrivateKeyContent { ref private_key, ref passphrase }
                if private_key == "vault-private-key"
                    && passphrase.as_deref() == Some("vault-passphrase")
        ));
        assert_eq!(None, resolved.prompt_username);
        assert_eq!(None, resolved.prompt_password);
        assert_eq!(
            before,
            serde_json::to_string(&stored).expect("serialize stored params again"),
            "解析只作用于运行时副本"
        );
    });
}

#[test]
fn resolver_prefers_the_credential_for_ssh_username_and_secret_kinds() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();

        let mut password_only = CredentialEntry::new("Password only");
        password_only.username = Some("pw-user".to_string());
        password_only.password = Some("pw".to_string());
        let password_id = repository
            .insert(&mut password_only)
            .expect("insert credential");
        let resolved = repository
            .resolve_ssh(ssh_params(Some(password_reference(password_id))))
            .expect("resolve ssh");
        assert_eq!("pw-user", resolved.username);
        assert!(matches!(
            resolved.auth_method,
            SshAuthMethod::Password { ref password } if password == "pw"
        ));

        let mut key_path_only = CredentialEntry::new("Key path only");
        key_path_only.username = Some("key-user".to_string());
        key_path_only.private_key_path = Some("/local/key".to_string());
        let key_id = repository
            .insert(&mut key_path_only)
            .expect("insert credential");
        let resolved = repository
            .resolve_ssh(ssh_params(Some(password_reference(key_id))))
            .expect("resolve ssh");
        assert!(matches!(
            resolved.auth_method,
            SshAuthMethod::PrivateKey { ref key_path, .. } if key_path == "/local/key"
        ));
    });
}

/// 钥匙串记录里没有用户名时（表单在这种情况下会把用户名一栏放出来），用连接
/// 自己保存的用户名继续，而不是直接拒绝；两边都空才算错。
#[test]
fn resolver_falls_back_to_the_saved_username_when_the_keychain_has_none() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();

        let mut no_username = CredentialEntry::new("No username");
        no_username.password = Some("pw".to_string());
        let id = repository
            .insert(&mut no_username)
            .expect("insert credential");

        let resolved = repository
            .resolve_ssh(ssh_params(Some(password_reference(id))))
            .expect("resolve ssh");
        assert_eq!("manual-user", resolved.username);
        assert!(matches!(
            resolved.auth_method,
            SshAuthMethod::Password { ref password } if password == "pw"
        ));

        let mut without_username = ssh_params(Some(password_reference(id)));
        without_username.username.clear();
        without_username.username.push_str("   ");
        let error = repository
            .resolve_ssh(without_username)
            .expect_err("an empty username must never be sent");
        assert!(matches!(
            error.downcast_ref::<CredentialResolutionError>(),
            Some(CredentialResolutionError::EmptyField {
                field: "username",
                credential_name,
                ..
            }) if credential_name == "No username"
        ));
    });
}

#[test]
fn resolver_rejects_ssh_keychain_without_secret() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut no_secret = CredentialEntry::new("No secret");
        no_secret.username = Some("user".to_string());
        let id = repository
            .insert(&mut no_secret)
            .expect("insert credential");
        let error = repository
            .resolve_ssh(ssh_params(Some(password_reference(id))))
            .expect_err("nothing to authenticate with");
        assert!(matches!(
            error.downcast_ref::<CredentialResolutionError>(),
            Some(CredentialResolutionError::EmptyField {
                field: "password or private key",
                credential_name,
                ..
            }) if credential_name == "No secret"
        ));
    });
}

#[test]
fn resolver_applies_the_same_rules_to_the_jump_server() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut key = CredentialEntry::new("Jump key");
        key.username = Some("jump-user".to_string());
        key.password = Some("jump-password".to_string());
        key.private_key_content = Some("jump-key".to_string());
        let key_id = repository.insert(&mut key).expect("insert credential");

        let mut ssh = ssh_params(None);
        ssh.jump_server = Some(JumpServerConfig {
            host: "jump.example.com".to_string(),
            port: 22,
            username: "stale-user".to_string(),
            auth_method: SshAuthMethod::Agent { endpoint: None },
            credential_reference: Some(CredentialReference {
                credential_id: key_id,
                credential_cloud_id: None,
                username: false,
                password: false,
                private_key: false,
                passphrase: false,
            }),
            mode: Default::default(),
            bastion: None,
        });
        let resolved = repository.resolve_ssh(ssh).expect("resolve ssh");
        let jump = resolved.jump_server.expect("jump server");
        assert_eq!("jump-user", jump.username);
        assert!(matches!(
            jump.auth_method,
            SshAuthMethod::Chain(ref steps) if matches!(
                steps.as_slice(),
                [
                    SshAuthMethod::Password { password },
                    SshAuthMethod::PrivateKeyContent { private_key, .. }
                ] if password == "jump-password" && private_key == "jump-key"
            )
        ));
    });
}

#[test]
fn resolver_uses_stable_cloud_id_without_falling_back_to_foreign_local_id() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut login = CredentialEntry::new("Cloud login");
        login.username = Some("cloud-user".to_string());
        login.password = Some("cloud-password".to_string());
        login.cloud_id = Some("credential-cloud-login".to_string());
        let local_id = repository.insert(&mut login).expect("insert cloud login");

        let cloud_reference = Some(CredentialReference {
            credential_id: local_id + 999,
            credential_cloud_id: Some("credential-cloud-login".to_string()),
            username: true,
            password: true,
            private_key: false,
            passphrase: false,
        });
        let database = repository
            .resolve_database(DbConnectionConfig {
                id: String::new(),
                database_type: DatabaseType::PostgreSQL,
                name: "Database".to_string(),
                host: "db.example.com".to_string(),
                port: 5432,
                username: "manual-user".to_string(),
                password: "manual-password".to_string(),
                credential_reference: cloud_reference,
                database: None,
                service_name: None,
                sid: None,
                workspace_id: None,
                proxy: None,
                extra_params: HashMap::new(),
            })
            .expect("resolve by cloud id");
        assert_eq!("cloud-user", database.username);
        assert_eq!("cloud-password", database.password);

        let missing_cloud_reference = Some(CredentialReference {
            credential_id: local_id,
            credential_cloud_id: Some("credential-cloud-missing".to_string()),
            username: true,
            password: true,
            private_key: false,
            passphrase: false,
        });
        let error = repository
            .resolve_ssh(ssh_params(missing_cloud_reference))
            .expect_err("cloud id must not fall back to a possibly foreign local id");
        assert!(matches!(
            error.downcast_ref::<CredentialResolutionError>(),
            Some(CredentialResolutionError::MissingCredential(_))
        ));
    });
}

#[test]
fn resolve_connection_returns_a_temporary_clone_and_supports_password_with_private_key() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let credential_id = insert_password_credential(&repository);
        let connection = StoredConnection::new_ssh(
            "SSH".to_string(),
            ssh_params(Some(password_reference(credential_id))),
            None,
        );
        let original_params = connection.params.clone();

        let resolved = repository
            .resolve_connection(&connection)
            .expect("resolve temporary connection");

        assert_eq!(original_params, connection.params);
        assert_ne!(original_params, resolved.params);
        assert_eq!(ConnectionType::SshSftp, resolved.connection_type);
        assert!(resolved.params.contains("vault-password"));

        // 同时勾选密码与私钥的钥匙串条目应解析成「密码 + 密钥」认证链。
        let mut combined_credential = CredentialEntry::new("Combined login");
        combined_credential.username = Some("combined-user".to_string());
        combined_credential.password = Some("combined-password".to_string());
        combined_credential.private_key_path = Some("/local/combined-key".to_string());
        let combined_id = repository
            .insert(&mut combined_credential)
            .expect("insert combined credential");

        let mut combined = ssh_params(Some(CredentialReference {
            credential_id: combined_id,
            credential_cloud_id: None,
            username: true,
            password: true,
            private_key: true,
            passphrase: false,
        }));
        combined.auth_method = SshAuthMethod::Agent { endpoint: None };
        let resolved = repository
            .resolve_ssh(combined)
            .expect("password and private key references should resolve together");
        assert_eq!("combined-user", resolved.username);
        match resolved.auth_method {
            SshAuthMethod::Chain(steps) => assert!(
                matches!(
                    steps.as_slice(),
                    [
                        SshAuthMethod::Password { password },
                        SshAuthMethod::PrivateKey { key_path, .. }
                    ] if password == "combined-password" && key_path == "/local/combined-key"
                ),
                "记录里的密码与私钥都应保留，实际：{steps:?}"
            ),
            other => panic!("期望认证链，实际：{other:?}"),
        }
    });
}

fn ftp_remote_file(reference: Option<CredentialReference>) -> RemoteFileParams {
    RemoteFileParams {
        protocol: RemoteFileProtocol::Ftp,
        ftp: Some(FtpParams {
            host: "ftp.example.com".to_string(),
            port: 21,
            username: "manual-ftp-user".to_string(),
            password: "manual-ftp-password".to_string(),
            credential_reference: reference,
            prompt_username: None,
            prompt_password: None,
            passive_mode: true,
            use_tls: false,
            connect_timeout: None,
        }),
    }
}

#[test]
fn ftp_credential_reference_resolves_username_and_password() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let credential_id = insert_password_credential(&repository);

        // SSH 主凭据无引用，仅 FTP 侧持有引用。
        let mut params = ssh_params(None);
        params.remote_file = Some(ftp_remote_file(Some(password_reference(credential_id))));

        let resolved = repository.resolve_ssh(params).expect("resolve ssh");

        assert_eq!(resolved.username, "manual-user");
        let ftp = resolved.ftp_params().expect("ftp params present");
        assert_eq!(ftp.username, "vault-user");
        assert_eq!(ftp.password, "vault-password");
        // 凭据引用保留在运行时副本中，供上层判断，但明文不应回写持久化。
        assert!(ftp.credential_reference.is_some());
    });
}

#[test]
fn old_ssh_json_defaults_to_sftp() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let params = ssh_params(None);
        let json = serde_json::to_string(&params).expect("serialize legacy ssh params");
        assert!(!json.contains("remote_file"));

        let parsed: SshParams = serde_json::from_str(&json).expect("deserialize legacy params");
        assert_eq!(parsed.remote_file_protocol(), RemoteFileProtocol::Sftp);
        assert!(parsed.ftp_params().is_none());

        // resolve_connection 对旧配置保持 SFTP 语义且不报错。
        let connection = StoredConnection::new_ssh("legacy".to_string(), parsed, None);
        let resolved = repository
            .resolve_connection(&connection)
            .expect("resolve legacy connection");
        assert_eq!(
            resolved
                .remote_file_protocol()
                .expect("remote file protocol"),
            RemoteFileProtocol::Sftp
        );
    });
}

#[test]
fn ftp_remote_file_params_roundtrip() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let credential_id = insert_password_credential(&repository);
        let mut params = ssh_params(None);
        params.remote_file = Some(ftp_remote_file(Some(password_reference(credential_id))));

        let connection = StoredConnection::new_ssh("ftp-file".to_string(), params, None);
        let original_params = connection.params.clone();

        let resolved = repository
            .resolve_connection(&connection)
            .expect("resolve ftp file connection");

        // 原始连接参数不被改动（明文密码不回写）。
        assert_eq!(original_params, connection.params);
        assert_ne!(original_params, resolved.params);

        let resolved_ftp = resolved
            .to_ssh_params()
            .expect("parse resolved ssh params")
            .ftp_params()
            .expect("ftp params present")
            .clone();
        assert_eq!(resolved_ftp.username, "vault-user");
        assert_eq!(resolved_ftp.password, "vault-password");
        assert_eq!(resolved_ftp.host, "ftp.example.com");
    });
}

#[test]
fn ftp_protocol_without_ftp_params_is_rejected() {
    with_master_key(|| {
        let (_temp, _connection, repository) = super::test_repository();
        let mut params = ssh_params(None);
        params.remote_file = Some(RemoteFileParams {
            protocol: RemoteFileProtocol::Ftp,
            ftp: None,
        });

        let error = repository
            .resolve_ssh(params)
            .expect_err("ftp protocol requires ftp params");
        assert!(error.to_string().contains("ftp params are missing"));
    });
}
