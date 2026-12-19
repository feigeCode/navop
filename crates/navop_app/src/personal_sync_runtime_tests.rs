use gpui::TestAppContext;
use one_core::cloud_sync::ConflictResolution;
use one_core::cloud_sync::personal::{
    PersonalConflictType, PersonalSyncConflict, PersonalSyncConflictRepository, PersonalSyncEvent,
    PersonalSyncItemSnapshot,
};
use one_core::connection_notifier::ConnectionDataEvent;
use one_core::settings::{AppSettings, PersonalSyncBackendKind, SyncProvider};
use one_core::storage::connection::SqliteConnection;
use one_core::storage::migration::run_migrations;
use one_core::storage::traits::Repository;
use one_core::storage::{DatabaseType, DbConnectionConfig, StoredConnection};
use one_core::storage::{GlobalStorageState, StorageManager};
use std::time::Instant;

use crate::personal_sync_runtime::{
    actions_enabled, build_conflict_sink, changed_scope_types, forget_personal_conflict,
    list_personal_conflicts, missed_startup_pass, personal_conflict_display_info,
    personal_sync_cooldown_elapsed, personal_sync_event_from_connection_event,
    personal_sync_idle_elapsed, resolve_personal_conflict, resolve_personal_conflicts,
    runtime_status, should_start_drain_after_enqueue,
};
use crate::personal_sync_status::PersonalSyncRuntimeStatus;

#[gpui::test]
fn personal_sync_actions_disabled_without_path(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(AppSettings::default());
    });

    cx.update(|cx| {
        assert!(!actions_enabled(cx));
        assert_eq!(PersonalSyncRuntimeStatus::Disabled, runtime_status(cx));
    });
}

#[gpui::test]
fn personal_sync_actions_enabled_with_configured_path(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    cx.update(|cx| {
        let mut settings = AppSettings::default();
        settings.sync_enabled = true;
        settings.sync_provider = SyncProvider::Personal;
        settings.personal_sync.backend = PersonalSyncBackendKind::Folder;
        settings.personal_sync.path = temp.path().to_string_lossy().to_string();
        cx.set_global(settings);
    });

    cx.update(|cx| {
        assert!(actions_enabled(cx));
    });
}

#[gpui::test]
fn personal_sync_actions_disabled_when_global_sync_is_off(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    cx.update(|cx| {
        let mut settings = AppSettings::default();
        settings.sync_enabled = false;
        settings.sync_provider = SyncProvider::Personal;
        settings.personal_sync.backend = PersonalSyncBackendKind::Folder;
        settings.personal_sync.path = temp.path().to_string_lossy().to_string();
        cx.set_global(settings);
    });

    cx.update(|cx| {
        assert!(!actions_enabled(cx));
    });
}

#[gpui::test]
fn personal_sync_actions_disabled_when_navop_cloud_provider_selected(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    cx.update(|cx| {
        let mut settings = AppSettings::default();
        settings.sync_provider = SyncProvider::NavopCloud;
        settings.personal_sync.backend = PersonalSyncBackendKind::Folder;
        settings.personal_sync.path = temp.path().to_string_lossy().to_string();
        cx.set_global(settings);
    });

    cx.update(|cx| {
        assert!(!actions_enabled(cx));
    });
}

#[test]
fn personal_sync_scope_changes_during_grace_remain_detectable() {
    let baseline = std::collections::HashMap::from([(
        one_core::cloud_sync::data_type::NOTE.to_string(),
        "doc-1@1".to_string(),
    )]);
    assert_eq!(
        vec![one_core::cloud_sync::data_type::NOTE.to_string()],
        changed_scope_types(
            &baseline,
            &[(
                one_core::cloud_sync::data_type::NOTE.to_string(),
                "doc-1@2".to_string(),
            )],
        )
    );
    assert!(
        changed_scope_types(&baseline, &baseline.clone().into_iter().collect::<Vec<_>>())
            .is_empty()
    );
}

#[test]
fn personal_sync_maps_connection_update_to_local_change() {
    let event = ConnectionDataEvent::ConnectionUpdated {
        connection: test_connection(82),
    };

    assert_eq!(
        Some(PersonalSyncEvent::LocalChanged {
            data_type: one_core::cloud_sync::data_type::CONNECTION.to_string(),
            local_id: "connection:82".to_string(),
        }),
        personal_sync_event_from_connection_event(&event)
    );
}

#[test]
fn personal_sync_maps_connection_delete_with_cloud_id_to_local_delete() {
    assert_eq!(
        Some(PersonalSyncEvent::LocalDeleted {
            data_type: one_core::cloud_sync::data_type::CONNECTION.to_string(),
            cloud_id: "cloud-82".to_string(),
            // 删除前那一行的同步基线必须原样带给 worker：它是判断「远端是否在本地
            // 删除之后又被别的设备改过」的唯一依据。
            last_synced_at: Some(1_700),
        }),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::ConnectionDeleted {
            connection_id: 82,
            cloud_id: Some("cloud-82".to_string()),
            last_synced_at: Some(1_700),
        })
    );
}

#[test]
fn personal_sync_maps_workspace_delete_with_cloud_id_to_local_delete() {
    assert_eq!(
        Some(PersonalSyncEvent::LocalDeleted {
            data_type: one_core::cloud_sync::data_type::WORKSPACE.to_string(),
            cloud_id: "workspace-cloud-3".to_string(),
            last_synced_at: None,
        }),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::WorkspaceDeleted {
            workspace_id: 3,
            cloud_id: Some("workspace-cloud-3".to_string()),
            last_synced_at: None,
        })
    );
}

#[test]
fn personal_sync_maps_credential_delete_with_cloud_id_to_local_delete() {
    assert_eq!(
        Some(PersonalSyncEvent::LocalDeleted {
            data_type: one_core::cloud_sync::data_type::CREDENTIAL.to_string(),
            cloud_id: "credential-cloud-5".to_string(),
            last_synced_at: Some(900),
        }),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::CredentialDeleted {
            credential_id: 5,
            cloud_id: Some("credential-cloud-5".to_string()),
            last_synced_at: Some(900),
        })
    );
}

#[test]
fn personal_sync_maps_deletes_without_cloud_id_and_workspace_changes_to_full_scan() {
    assert_eq!(
        Some(PersonalSyncEvent::FullScan),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::ConnectionDeleted {
            connection_id: 82,
            cloud_id: None,
            last_synced_at: Some(1_700),
        })
    );
    assert_eq!(
        Some(PersonalSyncEvent::FullScan),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::WorkspaceCreated {
            workspace_id: 3,
        })
    );
    assert_eq!(
        Some(PersonalSyncEvent::FullScan),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::WorkspaceUpdated {
            workspace_id: 3,
        })
    );
    assert_eq!(
        Some(PersonalSyncEvent::FullScan),
        personal_sync_event_from_connection_event(&ConnectionDataEvent::WorkspaceDeleted {
            workspace_id: 3,
            cloud_id: None,
            last_synced_at: None,
        })
    );
}

#[test]
fn personal_sync_ignores_non_data_change_events() {
    assert_eq!(
        None,
        personal_sync_event_from_connection_event(&ConnectionDataEvent::SchemaChanged {
            connection_id: "82".to_string(),
            database: "demo".to_string(),
            schema: None,
        })
    );
    assert_eq!(
        None,
        personal_sync_event_from_connection_event(&ConnectionDataEvent::CloudSyncRequested)
    );
    assert_eq!(
        None,
        personal_sync_event_from_connection_event(&ConnectionDataEvent::TeamCacheUpdated)
    );
}

#[test]
fn personal_sync_drain_gate_skips_while_syncing() {
    assert!(!should_start_drain_after_enqueue(
        &PersonalSyncRuntimeStatus::Syncing
    ));
    assert!(should_start_drain_after_enqueue(
        &PersonalSyncRuntimeStatus::Ready {
            health: one_core::cloud_sync::personal::SyncStoreHealth::Ready,
            message: None,
        }
    ));
}

#[gpui::test]
fn personal_sync_cooldown_and_idle_defaults_without_runtime(cx: &mut TestAppContext) {
    // 运行时尚未建立（没跑过任何一轮）：冷却视为已过（让首轮立刻跑），
    // 空闲兜底视为未到（首轮由 reconcile 入队；万一那一轮丢了，调度器的
    // 「从未跑过轮次」兜底会在一秒内补跑，见 missed_startup_pass 单测）。
    cx.update(|cx| {
        assert!(personal_sync_cooldown_elapsed(cx));
        assert!(!personal_sync_idle_elapsed(cx));
    });
}

#[test]
fn personal_sync_missed_startup_pass_only_when_no_pass_ever_ran() {
    let ready = PersonalSyncRuntimeStatus::Ready {
        health: one_core::cloud_sync::personal::SyncStoreHealth::Ready,
        message: None,
    };

    // 运行时在跑、从未跑过轮次、没在同步 → 补跑（启动轮可能因主线程冻结丢失）
    assert!(missed_startup_pass(true, None, &ready));
    // 已经跑过轮次 → 不补，交给正常调度
    assert!(!missed_startup_pass(true, Some(Instant::now()), &ready));
    // 正在同步 → 不补，等这一轮跑完（last_pass_at 在开跑时就会置上）
    assert!(!missed_startup_pass(
        true,
        None,
        &PersonalSyncRuntimeStatus::Syncing
    ));
    // 运行时没建起来 → 不补
    assert!(!missed_startup_pass(false, None, &ready));
}

#[gpui::test]
fn personal_sync_builds_sqlite_conflict_sink_when_repository_registered(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    let conn = SqliteConnection::open(temp.path().join("test.db")).expect("sqlite");
    conn.with_connection(|conn| run_migrations(conn))
        .expect("migrations run");
    let storage = StorageManager::new_with_connection(conn);

    cx.update(|cx| {
        cx.set_global(GlobalStorageState { storage });
        one_core::storage::repository::init(cx);
        assert!(build_conflict_sink(cx).is_some());
    });
}

#[gpui::test]
fn personal_sync_lists_registered_conflicts(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    let conn = SqliteConnection::open(temp.path().join("test.db")).expect("sqlite");
    conn.with_connection(|conn| run_migrations(conn))
        .expect("migrations run");
    let storage = StorageManager::new_with_connection(conn);

    cx.update(|cx| {
        cx.set_global(GlobalStorageState { storage });
        one_core::storage::repository::init(cx);
        let repo = cx
            .global::<GlobalStorageState>()
            .storage
            .get::<PersonalSyncConflictRepository>()
            .expect("conflict repository registered");
        repo.upsert(&PersonalSyncConflict {
            backend_profile_id: "personal".to_string(),
            record_id: "cloud-1".to_string(),
            data_type: one_core::cloud_sync::data_type::CONNECTION.to_string(),
            conflict_type: PersonalConflictType::BothModified,
            local_snapshot: Some("local".to_string()),
            remote_snapshot: Some("remote".to_string()),
            detected_at: 100,
        })
        .expect("conflict stored");

        let conflicts = list_personal_conflicts(cx).expect("conflicts list");

        assert_eq!(1, conflicts.len());
        assert_eq!("cloud-1", conflicts[0].record_id);
    });
}

#[gpui::test]
fn personal_sync_forgets_conflict_of_deleted_local_entity(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    let conn = SqliteConnection::open(temp.path().join("test.db")).expect("sqlite");
    conn.with_connection(|conn| run_migrations(conn))
        .expect("migrations run");
    let storage = StorageManager::new_with_connection(conn);

    cx.update(|cx| {
        cx.set_global(GlobalStorageState { storage });
        one_core::storage::repository::init(cx);
        let storage = cx.global::<GlobalStorageState>().storage.clone();
        let repo = storage
            .get::<PersonalSyncConflictRepository>()
            .expect("conflict repository registered");
        // 同一个云端 id 下的连接冲突与凭据冲突各一条，外加一条别的云端 id。
        for data_type in [
            one_core::cloud_sync::data_type::CONNECTION,
            one_core::cloud_sync::data_type::CREDENTIAL,
        ] {
            repo.upsert(&stored_conflict(data_type, "shared-cloud-id"))
                .expect("conflict stored");
        }
        repo.upsert(&stored_conflict(
            one_core::cloud_sync::data_type::CONNECTION,
            "other-cloud-id",
        ))
        .expect("conflict stored");

        forget_personal_conflict(
            &storage,
            one_core::cloud_sync::data_type::CONNECTION,
            "shared-cloud-id",
        );

        let remaining = list_personal_conflicts(cx).expect("conflicts list");
        assert_eq!(2, remaining.len());
        assert!(remaining.iter().any(|conflict| conflict.data_type
            == one_core::cloud_sync::data_type::CREDENTIAL
            && conflict.record_id == "shared-cloud-id"));
        assert!(remaining.iter().any(|conflict| conflict.data_type
            == one_core::cloud_sync::data_type::CONNECTION
            && conflict.record_id == "other-cloud-id"));
    });
}

#[gpui::test]
fn personal_sync_conflict_display_reads_local_connection_summary(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("tempdir");
    let conn = SqliteConnection::open(temp.path().join("test.db")).expect("sqlite");
    conn.with_connection(|conn| run_migrations(conn))
        .expect("migrations run");
    let storage = StorageManager::new_with_connection(conn);

    cx.update(|cx| {
        cx.set_global(GlobalStorageState { storage });
        one_core::storage::repository::init(cx);
        let repo = cx
            .global::<GlobalStorageState>()
            .storage
            .get::<one_core::storage::ConnectionRepository>()
            .expect("connection repository registered");
        let mut connection = test_connection(0);
        connection.name = "Local MySQL".to_string();
        connection.cloud_id = Some("cloud-1".to_string());
        let local_id = repo.insert(&mut connection).expect("connection insert");
        let conflict = personal_conflict_with_local_snapshot(local_id);

        let display = personal_conflict_display_info(&conflict, cx);

        let local = display.local.expect("local display");
        assert_eq!("Local MySQL", local.name);
        assert_eq!(Some("Database localhost:3306".to_string()), local.info);
    });
}

#[test]
fn personal_sync_resolve_entrypoint_uses_conflict_resolution_strategy() {
    let _entrypoint: fn(String, ConflictResolution, &mut gpui::App) = resolve_personal_conflict;
}

#[test]
fn personal_sync_batch_resolve_entrypoint_uses_conflict_resolution_strategies() {
    let _entrypoint: fn(Vec<(String, ConflictResolution)>, &mut gpui::App) =
        resolve_personal_conflicts;
}

fn test_connection(id: i64) -> StoredConnection {
    let mut connection = StoredConnection::new_database(
        "demo".to_string(),
        DbConnectionConfig {
            id: String::new(),
            database_type: DatabaseType::MySQL,
            name: "demo".to_string(),
            host: "localhost".to_string(),
            port: 3306,
            username: String::new(),
            password: String::new(),
            credential_reference: None,
            database: None,
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            extra_params: std::collections::HashMap::new(),
        },
        None,
    );
    connection.id = Some(id);
    connection
}

fn stored_conflict(data_type: &str, record_id: &str) -> PersonalSyncConflict {
    PersonalSyncConflict {
        backend_profile_id: "personal".to_string(),
        record_id: record_id.to_string(),
        data_type: data_type.to_string(),
        conflict_type: PersonalConflictType::BothModified,
        local_snapshot: Some("local".to_string()),
        remote_snapshot: Some("remote".to_string()),
        detected_at: 100,
    }
}

fn personal_conflict_with_local_snapshot(local_id: i64) -> PersonalSyncConflict {
    let snapshot = PersonalSyncItemSnapshot {
        local_id: format!("connection:{local_id}"),
        cloud_id: Some("cloud-1".to_string()),
        data_type: one_core::cloud_sync::data_type::CONNECTION.to_string(),
        updated_at: 100,
        last_synced_at: Some(90),
        checksum: "local-checksum".to_string(),
        team_id: None,
    };
    PersonalSyncConflict {
        backend_profile_id: "personal".to_string(),
        record_id: "cloud-1".to_string(),
        data_type: one_core::cloud_sync::data_type::CONNECTION.to_string(),
        conflict_type: PersonalConflictType::BothModified,
        local_snapshot: Some(serde_json::to_string(&snapshot).expect("snapshot json")),
        remote_snapshot: None,
        detected_at: 100,
    }
}
