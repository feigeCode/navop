use super::*;

#[test]
fn wrapped_addon_line_text_joins_visual_continuation_lines() {
    let lines = vec![
        WrappedLineSegment::new("见 /Users/demo/project/crates/extension-protoco", true),
        WrappedLineSegment::new("l/src/row.rs:22 和其他文本", false),
    ];

    let joined = wrapped_addon_line_text(&lines, 1, 4, 0);

    assert_eq!(
        "见 /Users/demo/project/crates/extension-protocol/src/row.rs:22 和其他文本",
        joined.text
    );
    assert_eq!(0, joined.screen_line);
    assert_eq!(
        "见 /Users/demo/project/crates/extension-protoco"
            .chars()
            .count()
            + 4,
        joined.column
    );
}
#[test]
fn local_terminal_close_confirms_while_command_is_running() {
    assert!(should_confirm_local_terminal_close(
        Some(TerminalConnectionKind::Local),
        true,
        TermMode::empty(),
        None,
    ));
}

#[test]
fn local_terminal_close_confirms_while_tui_is_running() {
    assert!(should_confirm_local_terminal_close(
        Some(TerminalConnectionKind::Local),
        false,
        TermMode::ALT_SCREEN,
        None,
    ));
}

#[test]
fn local_terminal_close_does_not_confirm_when_shell_is_idle() {
    assert!(!should_confirm_local_terminal_close(
        Some(TerminalConnectionKind::Local),
        false,
        TermMode::empty(),
        None,
    ));
}

#[test]
fn tab_duplicate_requires_a_live_local_ssh_or_serial_terminal() {
    let ssh = StoredConnection::new_ssh(
        "ssh".to_string(),
        SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            sftp_default_directory: None,
            disabled_jump_server: None,
            sftp_account: None,
            host: "localhost".to_string(),
            port: 22,
            username: "user".to_string(),
            auth_method: SshAuthMethod::Agent { endpoint: None },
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
        },
        None,
    );
    let serial = StoredConnection::new_serial(
        "serial".to_string(),
        SerialParams {
            port_name: "/dev/ttyS0".to_string(),
            ..Default::default()
        },
        None,
    );
    let local_source = TerminalDuplicateSource::Local(LocalConfig::default());
    let ssh_source = TerminalDuplicateSource::Ssh {
        connection: ssh,
        working_dir: None,
        sync_path_with_terminal: true,
    };
    let serial_source = TerminalDuplicateSource::Serial(serial);

    assert!(terminal_tab_duplicate_supported(
        Some(&local_source),
        Some(TerminalConnectionKind::Local),
    ));
    let launched_source = TerminalDuplicateSource::Launched {
        config: LocalConfig::default(),
        title: "root@db-1".to_string(),
        icon: None,
    };
    assert!(terminal_tab_duplicate_supported(
        Some(&launched_source),
        Some(TerminalConnectionKind::Local),
    ));
    assert!(!terminal_tab_duplicate_supported(
        Some(&launched_source),
        Some(TerminalConnectionKind::Ssh),
    ));
    assert!(terminal_tab_duplicate_supported(
        Some(&ssh_source),
        Some(TerminalConnectionKind::Ssh),
    ));
    assert!(terminal_tab_duplicate_supported(
        Some(&serial_source),
        Some(TerminalConnectionKind::Serial),
    ));
    assert!(!terminal_tab_duplicate_supported(None, None));
    assert!(!terminal_tab_duplicate_supported(Some(&local_source), None,));
    assert!(!terminal_tab_duplicate_supported(
        Some(&local_source),
        Some(TerminalConnectionKind::Ssh),
    ));
    assert!(!terminal_tab_duplicate_supported(
        Some(&ssh_source),
        Some(TerminalConnectionKind::Serial),
    ));
    assert!(!terminal_tab_duplicate_supported(
        Some(&serial_source),
        Some(TerminalConnectionKind::Local),
    ));
}

#[test]
fn recording_playback_has_no_live_input_or_ssh_capability() {
    assert!(!live_terminal_input_supported(None));
    assert!(!live_ssh_feature_supported(None));

    for kind in [
        TerminalConnectionKind::Local,
        TerminalConnectionKind::Ssh,
        TerminalConnectionKind::Serial,
    ] {
        assert!(live_terminal_input_supported(Some(kind)));
    }
    assert!(live_ssh_feature_supported(Some(
        TerminalConnectionKind::Ssh
    )));
    assert!(!live_ssh_feature_supported(Some(
        TerminalConnectionKind::Local
    )));
    assert!(!live_ssh_feature_supported(Some(
        TerminalConnectionKind::Serial
    )));
}

#[test]
fn duplicate_source_for_local_terminal_prefers_current_working_dir() {
    let mut config = LocalConfig::default();
    config.working_dir = Some("/tmp/original".to_string());

    let source = terminal_duplicate_source_with_cwd(
        TerminalDuplicateSource::Local(config),
        Some("/tmp/current"),
    );

    let TerminalDuplicateSource::Local(config) = source else {
        panic!("expected local duplicate source");
    };
    assert_eq!(Some("/tmp/current"), config.working_dir.as_deref());
}

#[test]
fn duplicate_source_for_launched_terminal_keeps_declared_launch_parameters() {
    let mut config = LocalConfig::default();
    config.working_dir = Some("/tmp/original".to_string());

    let source = terminal_duplicate_source_with_cwd(
        TerminalDuplicateSource::Launched {
            config,
            title: "root@db-1".to_string(),
            icon: None,
        },
        Some("/tmp/current"),
    );

    let TerminalDuplicateSource::Launched {
        config,
        title,
        icon: _,
    } = source
    else {
        panic!("expected launched duplicate source");
    };
    assert_eq!("root@db-1", title);
    assert_eq!(Some("/tmp/original"), config.working_dir.as_deref());
}

#[test]
fn duplicate_source_keeps_original_local_dir_when_current_dir_is_blank() {
    let mut config = LocalConfig::default();
    config.working_dir = Some("/tmp/original".to_string());

    let source =
        terminal_duplicate_source_with_cwd(TerminalDuplicateSource::Local(config), Some("  "));

    let TerminalDuplicateSource::Local(config) = source else {
        panic!("expected local duplicate source");
    };
    assert_eq!(Some("/tmp/original"), config.working_dir.as_deref());
}

#[test]
fn duplicate_source_for_ssh_terminal_prefers_current_working_dir() {
    let ssh = StoredConnection::new_ssh(
        "ssh".to_string(),
        SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            sftp_default_directory: None,
            disabled_jump_server: None,
            sftp_account: None,
            host: "localhost".to_string(),
            port: 22,
            username: "user".to_string(),
            auth_method: SshAuthMethod::Agent { endpoint: None },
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
        },
        None,
    );

    let source = terminal_duplicate_source_with_cwd(
        TerminalDuplicateSource::Ssh {
            connection: ssh,
            working_dir: Some("/srv/original".to_string()),
            sync_path_with_terminal: true,
        },
        Some("/srv/current"),
    );

    let TerminalDuplicateSource::Ssh {
        working_dir,
        sync_path_with_terminal,
        ..
    } = source
    else {
        panic!("expected ssh duplicate source");
    };
    assert_eq!(Some("/srv/current"), working_dir.as_deref());
    assert!(sync_path_with_terminal);
}

#[test]
fn ssh_reconnect_resolves_latest_saved_connection_by_id() {
    let mut original = StoredConnection::new_ssh(
        "ssh".to_string(),
        SshParams {
            isolate_session: None,
            otp: None,
            remote_file: None,
            sftp_default_directory: None,
            disabled_jump_server: None,
            sftp_account: None,
            host: "bad.example".to_string(),
            port: 22,
            username: "wrong-user".to_string(),
            auth_method: SshAuthMethod::Password {
                password: "wrong-password".to_string(),
            },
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
        },
        None,
    );
    original.id = Some(42);
    let mut latest = original.clone();
    latest.params = serde_json::to_string(&SshParams {
        isolate_session: None,
        otp: None,
        remote_file: None,
        sftp_default_directory: None,
        disabled_jump_server: None,
        sftp_account: None,
        host: "good.example".to_string(),
        port: 2222,
        username: "correct-user".to_string(),
        auth_method: SshAuthMethod::Password {
            password: "correct-password".to_string(),
        },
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
    })
    .expect("SSH params should serialize");
    let source = TerminalDuplicateSource::Ssh {
        connection: original,
        working_dir: Some("/srv/app".to_string()),
        sync_path_with_terminal: true,
    };

    let resolved = resolve_ssh_reconnect_source(&source, |id| {
        assert_eq!(42, id);
        Ok(Some(latest.clone()))
    })
    .expect("latest connection lookup should succeed")
    .expect("SSH source should resolve");
    let params = resolved
        .connection
        .to_ssh_params()
        .expect("resolved connection should contain SSH params");

    assert_eq!("good.example", params.host);
    assert_eq!(2222, params.port);
    assert_eq!("correct-user", params.username);
    assert_eq!(Some("/srv/app"), resolved.working_dir.as_deref());
    assert!(resolved.sync_path_with_terminal);
}

#[test]
fn terminal_history_scope_matches_supported_connection_kinds() {
    let local = terminal_history_scope(Some(TerminalConnectionKind::Local), None)
        .expect("local terminal should have history scope");
    let ssh = terminal_history_scope(Some(TerminalConnectionKind::Ssh), Some(42))
        .expect("ssh terminal with id should have history scope");

    assert_eq!("local", local.scope_key);
    assert_eq!("ssh:42", ssh.scope_key);
    assert!(terminal_history_scope(Some(TerminalConnectionKind::Ssh), None).is_none());
    assert!(terminal_history_scope(Some(TerminalConnectionKind::Serial), Some(7)).is_none());
    assert!(terminal_history_scope(None, None).is_none());
}

#[test]
fn recording_playback_title_uses_only_a_sanitized_basename() {
    assert_eq!(
        "session.cast",
        recording_playback_display_name("/tmp/private/session.cast").as_ref()
    );
    assert_eq!(
        "session.cast",
        recording_playback_display_name(r"C:\private\session.cast").as_ref()
    );
    assert_eq!(
        "session.cast",
        recording_playback_display_name("session\n.cast").as_ref()
    );
    assert_eq!(
        "recording.cast",
        recording_playback_display_name(" \n\t ").as_ref()
    );
    assert!(!recording_playback_display_name("/tmp/private/session.cast").contains("/tmp/private"));
}

#[test]
fn recording_playback_tab_title_is_visibly_read_only_playback() {
    assert_eq!(
        "Playback · session.cast",
        recording_playback_tab_title("session.cast").as_ref()
    );
}

#[test]
fn concise_local_terminal_title_strips_windows_executable_paths() {
    use super::super::tab_content::{concise_local_terminal_title, local_terminal_tooltip};

    assert_eq!(
        "PowerShell",
        concise_local_terminal_title(
            None,
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            None
        )
    );
    assert_eq!(
        "PowerShell",
        concise_local_terminal_title(None, r"C:\Program Files\PowerShell\7\pwsh.exe", None)
    );
    assert_eq!(
        "CMD",
        concise_local_terminal_title(None, r"C:\Windows\System32\cmd.exe", None)
    );
    assert_eq!(
        "Git Bash",
        concise_local_terminal_title(None, r"C:\Program Files\Git\bin\bash.exe", None)
    );
    assert_eq!(
        "Ubuntu-24.04",
        concise_local_terminal_title(Some("Ubuntu-24.04"), r"C:\Windows\System32\wsl.exe", None)
    );
    assert_eq!(
        "OpenCode",
        concise_local_terminal_title(Some("OpenCode"), r"C:\Tools\opencode.exe", None)
    );
    assert_eq!(
        "vim main.rs",
        concise_local_terminal_title(None, "vim main.rs", Some("/bin/zsh"))
    );
    assert_eq!(
        "Zsh",
        concise_local_terminal_title(None, "", Some("/bin/zsh"))
    );

    let tooltip = local_terminal_tooltip(
        "PowerShell",
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        Some(r"C:\Users\demo\workspace\navop"),
    )
    .expect("tooltip should include full title and cwd");
    assert_eq!(
        "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\nC:\\Users\\demo\\workspace\\navop",
        tooltip.as_ref()
    );
    assert!(local_terminal_tooltip("PowerShell", "PowerShell", None).is_none());
}

#[test]
fn remote_clipboard_image_path_uses_tmp_prefix_and_format_extension() {
    let path = remote_clipboard_image_path(ImageFormat::Png, 1_720_000_000_123);

    assert_eq!("/tmp/navop-paste-1720000000123.png", path);
}

#[test]
fn remote_clipboard_image_path_uses_jpg_for_jpeg_images() {
    let path = remote_clipboard_image_path(ImageFormat::Jpeg, 42);

    assert_eq!("/tmp/navop-paste-42.jpg", path);
}

#[test]
fn clipboard_image_from_item_extracts_image_entry() {
    let image = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
    let item = ClipboardItem::new_image(&image);
    let extracted = clipboard_image_from_item(&item).expect("image should be extracted");

    assert_eq!(ImageFormat::Png, extracted.format);
    assert_eq!(vec![1, 2, 3], extracted.bytes);
}

#[test]
fn clipboard_image_from_item_ignores_text_clipboard() {
    let item = ClipboardItem::new_string("/tmp/image.png".to_string());

    assert!(clipboard_image_from_item(&item).is_none());
}

#[test]
fn clipboard_image_from_item_prefers_image_over_path_text() {
    let image = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
    let item = ClipboardItem {
        entries: vec![
            ClipboardEntry::String("/tmp/pasted-image.tiff".to_string().into()),
            ClipboardEntry::Image(image),
        ],
    };

    let extracted = clipboard_image_from_item(&item).expect("image should take precedence");

    assert_eq!(ImageFormat::Png, extracted.format);
    assert_eq!(vec![1, 2, 3], extracted.bytes);
}

#[test]
fn clipboard_image_upload_is_only_for_ssh_shell_paste() {
    assert!(should_upload_clipboard_image_to_remote_cli(
        true,
        TerminalConnectionKind::Ssh,
        TermMode::empty()
    ));
    assert!(should_upload_clipboard_image_to_remote_cli(
        true,
        TerminalConnectionKind::Ssh,
        TermMode::BRACKETED_PASTE
    ));

    assert!(!should_upload_clipboard_image_to_remote_cli(
        true,
        TerminalConnectionKind::Local,
        TermMode::empty()
    ));
    assert!(!should_upload_clipboard_image_to_remote_cli(
        true,
        TerminalConnectionKind::Serial,
        TermMode::empty()
    ));
    assert!(!should_upload_clipboard_image_to_remote_cli(
        false,
        TerminalConnectionKind::Ssh,
        TermMode::empty()
    ));
}

#[test]
fn disabled_ssh_image_upload_reports_instead_of_dropping_the_image() {
    // #529：SSH 终端关掉「图片上传到远端」时，以前会把图片静默丢掉。
    assert!(clipboard_image_upload_is_disabled(
        false,
        TerminalConnectionKind::Ssh,
        true
    ));
    // 没图、或不是 SSH、或上传本来就是开着的，都不该提示。
    assert!(!clipboard_image_upload_is_disabled(
        false,
        TerminalConnectionKind::Ssh,
        false
    ));
    assert!(!clipboard_image_upload_is_disabled(
        false,
        TerminalConnectionKind::Local,
        true
    ));
    assert!(!clipboard_image_upload_is_disabled(
        true,
        TerminalConnectionKind::Ssh,
        true
    ));
}

#[test]
fn clipboard_image_upload_intercepts_ssh_tui_modes() {
    for mode in [
        TermMode::ALT_SCREEN,
        TermMode::MOUSE_MODE,
        TermMode::DISAMBIGUATE_ESC_CODES,
        TermMode::FOCUS_IN_OUT,
        TermMode::VI,
    ] {
        assert!(should_upload_clipboard_image_to_remote_cli(
            true,
            TerminalConnectionKind::Ssh,
            mode
        ));
        assert!(!should_upload_clipboard_image_to_remote_cli(
            false,
            TerminalConnectionKind::Ssh,
            mode
        ));
    }
}

#[test]
fn local_clipboard_image_path_uses_extension_of_the_format() {
    use crate::view::helpers::local_clipboard_image_path;
    use gpui::ImageFormat;

    let directory = std::path::Path::new("/tmp/navop-pasted-images");
    assert_eq!(
        local_clipboard_image_path(directory, ImageFormat::Png, 42),
        std::path::PathBuf::from("/tmp/navop-pasted-images/image-42.png")
    );
    assert_eq!(
        local_clipboard_image_path(directory, ImageFormat::Jpeg, 7),
        std::path::PathBuf::from("/tmp/navop-pasted-images/image-7.jpg")
    );
}

#[test]
fn terminal_focus_report_emits_csi_i_and_o_only_when_focus_in_out_enabled() {
    use super::super::initialization::terminal_focus_report_sequence;

    assert_eq!(
        terminal_focus_report_sequence(TermMode::empty(), None, true),
        None
    );
    assert_eq!(
        terminal_focus_report_sequence(TermMode::empty(), None, false),
        None
    );
    assert_eq!(
        terminal_focus_report_sequence(TermMode::FOCUS_IN_OUT, None, true),
        Some(b"\x1b[I".as_slice())
    );
    assert_eq!(
        terminal_focus_report_sequence(TermMode::FOCUS_IN_OUT, Some(true), true),
        None
    );
    assert_eq!(
        terminal_focus_report_sequence(TermMode::FOCUS_IN_OUT, Some(true), false),
        Some(b"\x1b[O".as_slice())
    );
    assert_eq!(
        terminal_focus_report_sequence(TermMode::FOCUS_IN_OUT, Some(false), false),
        None
    );
    assert_eq!(
        terminal_focus_report_sequence(TermMode::FOCUS_IN_OUT, Some(false), true),
        Some(b"\x1b[I".as_slice())
    );
}

#[test]
fn typed_history_line_captures_printable_input_until_enter() {
    use crate::view::text_input::typed_history_line_after_input;

    let (buffer, submitted) = typed_history_line_after_input("", b"ls -l");
    assert_eq!(buffer, "ls -l");
    assert!(submitted.is_none());

    let (buffer, submitted) = typed_history_line_after_input(&buffer, b"\r");
    assert_eq!(buffer, "");
    assert_eq!(submitted.as_deref(), Some("ls -l"));
}

#[test]
fn typed_history_line_ignores_escape_sequences_and_handles_backspace() {
    use crate::view::text_input::typed_history_line_after_input;

    // 退格删除一个字符；方向键的转义序列不进入缓冲。
    let (buffer, _) = typed_history_line_after_input("lss", b"\x7f\x1b[A");
    assert_eq!(buffer, "ls");

    // 空白行按回车不提交。
    let (_, submitted) = typed_history_line_after_input("   ", b"\r");
    assert!(submitted.is_none());
}
