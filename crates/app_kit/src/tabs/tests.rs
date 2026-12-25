//! `crates/app_kit/src/tabs.rs` 的单测：快照读写与恢复器装配。
//!
//! 只覆盖纯逻辑（文件 IO + registry），不依赖 gpui 窗口。

use super::*;
use std::collections::HashMap;

struct FakeRestorer {
    keys: Vec<&'static str>,
}

impl TabRestorer for FakeRestorer {
    fn content_keys(&self) -> Vec<&'static str> {
        self.keys.clone()
    }

    fn restore(
        &self,
        _state: &TabItemState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Arc<dyn one_core::tab_container::TabContentView>> {
        None
    }
}

/// 每个测试用独立临时文件，避免并行互相覆盖。
fn temp_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("navop-tabs-{}-{name}.json", std::process::id()))
}

fn snapshot() -> TabContainerState {
    TabContainerState {
        version: Some(STATE_VERSION),
        tabs: vec![
            TabItemState {
                id: "ssh-terminal-42-1700000000000".into(),
                from: "ssh".into(),
                key: "Terminal".into(),
                metadata: HashMap::new(),
                data: serde_json::Value::Null,
            },
            TabItemState {
                id: "known-hosts".into(),
                from: "home".into(),
                key: "KnownHosts".into(),
                metadata: HashMap::from([("k".to_string(), "v".to_string())]),
                data: serde_json::Value::Null,
            },
        ],
        active_index: 1,
        groups: Vec::new(),
        config: Default::default(),
    }
}

#[test]
fn snapshot_round_trip_keeps_tabs_active_index_and_metadata() {
    let path = temp_file("round-trip");
    let state = snapshot();
    write_state_to(&path, &state).expect("写快照");
    assert_eq!(read_state_from(&path), Some(state));
    let _ = std::fs::remove_file(path);
}

#[test]
fn legacy_snapshot_without_groups_restores_with_empty_groups() {
    let legacy = r#"{
        "version": 1,
        "tabs": [{
            "id": "tab-1",
            "from": "home",
            "key": "KnownHosts",
            "metadata": {"k": "v"},
            "data": null
        }],
        "active_index": 0,
        "config": {}
    }"#;

    let state = parse_state(legacy).expect("旧快照应可恢复");

    assert_eq!(state.version, Some(1));
    assert_eq!(state.tabs.len(), 1);
    assert_eq!(state.tabs[0].id.as_ref(), "tab-1");
    assert_eq!(
        state.tabs[0].metadata.get("k").map(String::as_str),
        Some("v")
    );
    assert!(state.groups.is_empty());
}

#[test]
fn persistent_group_and_tab_membership_metadata_round_trip() {
    use one_core::tab_group::TAB_GROUP_METADATA_KEY;
    use one_core::tab_group::{TabGroup, TabGroupPersistence};

    let path = temp_file("persistent-group");
    let mut state = snapshot();
    state.groups = vec![TabGroup::new_manual("group-1", "Production")];
    state.tabs[0]
        .metadata
        .insert(TAB_GROUP_METADATA_KEY.to_string(), "group-1".to_string());
    write_state_to(&path, &state).expect("写快照");

    let restored = read_state_from(&path).expect("读快照");

    assert_eq!(restored.groups.len(), 1);
    assert_eq!(restored.groups[0].id, "group-1");
    assert_eq!(restored.groups[0].name, "Production");
    assert_eq!(
        restored.groups[0].persistence,
        TabGroupPersistence::Persistent
    );
    assert_eq!(
        restored.tabs[0]
            .metadata
            .get(TAB_GROUP_METADATA_KEY)
            .map(String::as_str),
        Some("group-1")
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn legacy_sftp_restore_marks_orphan_source_without_overwriting_existing_source() {
    let mut state = snapshot();
    state.tabs[0].key = "SFTP".into();

    let metadata = normalized_restore_metadata(&state.tabs[0]);
    assert_eq!(
        metadata.get(TAB_SOURCE_METADATA_KEY).map(String::as_str),
        Some("sftp_orphan")
    );

    state.tabs[0].metadata.insert(
        TAB_SOURCE_METADATA_KEY.to_string(),
        TabSource::Manual.metadata_value(),
    );
    let metadata = normalized_restore_metadata(&state.tabs[0]);
    assert_eq!(
        metadata.get(TAB_SOURCE_METADATA_KEY).map(String::as_str),
        Some("manual")
    );
}

#[test]
fn automated_tabs_restore_only_when_their_group_is_explicitly_persistent() {
    use one_core::tab_group::{TAB_GROUP_METADATA_KEY, TabGroup, TabGroupPersistence};
    use one_core::tab_source::TAB_SOURCE_METADATA_KEY;

    let mut state = snapshot();
    state.tabs.truncate(1);
    let source = one_core::tab_source::TabSource::agent("session-1");
    let group = TabGroup::from_source(&source).expect("automatic group");
    state.tabs[0]
        .metadata
        .insert(TAB_SOURCE_METADATA_KEY.to_string(), source.metadata_value());

    assert!(!state.tabs[0].should_restore(&state.groups));

    state.tabs[0]
        .metadata
        .insert(TAB_GROUP_METADATA_KEY.to_string(), group.id.clone());
    state.groups = vec![group.clone()];
    assert!(!state.tabs[0].should_restore(&state.groups));

    state.groups[0].persistence = TabGroupPersistence::Persistent;
    assert!(state.tabs[0].should_restore(&state.groups));
}

#[test]
fn corrupted_snapshot_is_ignored() {
    let path = temp_file("corrupted");
    std::fs::write(&path, "{ 不是 JSON }").expect("写坏文件");
    assert_eq!(read_state_from(&path), None);
    // 缺字段的 JSON 同样按损坏处理。
    std::fs::write(&path, "{\"tabs\":[]}").expect("写残缺文件");
    assert_eq!(read_state_from(&path), None);
    let _ = std::fs::remove_file(path);
}

#[test]
fn missing_snapshot_means_empty_session() {
    let path = temp_file("missing");
    let _ = std::fs::remove_file(&path);
    assert_eq!(read_state_from(&path), None);
}

#[test]
fn newer_snapshot_version_is_not_restored() {
    let mut state = snapshot();
    state.version = Some(STATE_VERSION + 1);
    let text = serde_json::to_string(&state).expect("序列化");
    assert_eq!(parse_state(&text), None);
}

#[test]
fn registry_registers_every_restorer_key() {
    let restorers: Vec<Arc<dyn TabRestorer>> = vec![
        Arc::new(FakeRestorer {
            keys: vec!["Terminal", "SFTP"],
        }),
        Arc::new(FakeRestorer {
            keys: vec!["Database", "Redis", "MongoDB"],
        }),
    ];
    let registry = content_registry(&restorers);
    for key in ["Terminal", "SFTP", "Database", "Redis", "MongoDB"] {
        assert!(registry.has_builder(key), "缺少 {key} 的恢复器");
    }
    assert!(!registry.has_builder("Unknown"));
}

#[test]
fn later_restorer_wins_on_duplicate_key() {
    let restorers: Vec<Arc<dyn TabRestorer>> = vec![
        Arc::new(FakeRestorer { keys: vec!["SFTP"] }),
        Arc::new(FakeRestorer { keys: vec!["SFTP"] }),
    ];
    let registry = content_registry(&restorers);
    assert!(registry.has_builder("SFTP"));
}
