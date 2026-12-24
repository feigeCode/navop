use crate::tab_source::TabSource;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const TAB_GROUP_METADATA_KEY: &str = "tab_group_id";
pub const TAB_SOURCE_TITLE_METADATA_KEY: &str = "tab_source_title";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabGroupColor {
    #[default]
    Blue,
    Green,
    Yellow,
    Purple,
    Red,
    Gray,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabGroupKind {
    #[default]
    Manual,
    Agent,
    PublicMcp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabGroupPersistence {
    #[default]
    Persistent,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub color: TabGroupColor,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub kind: TabGroupKind,
    #[serde(default)]
    pub persistence: TabGroupPersistence,
    #[serde(default)]
    pub name_customized: bool,
}

impl TabGroup {
    pub fn new_manual(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            color: TabGroupColor::default(),
            collapsed: false,
            kind: TabGroupKind::Manual,
            persistence: TabGroupPersistence::Persistent,
            name_customized: false,
        }
    }

    pub fn from_source(source: &TabSource) -> Option<Self> {
        Self::from_source_with_title(source, None)
    }

    pub fn from_source_with_title(source: &TabSource, title: Option<&str>) -> Option<Self> {
        let (kind, fallback, color) = match source {
            TabSource::Agent { .. } => (TabGroupKind::Agent, "AI", TabGroupColor::Blue),
            TabSource::PublicMcp { .. } => (TabGroupKind::PublicMcp, "MCP", TabGroupColor::Green),
            TabSource::Manual | TabSource::SftpOrphan => return None,
        };
        Some(Self {
            id: source.default_group_id()?,
            name: normalize_title(title).unwrap_or_else(|| fallback.to_string()),
            color,
            collapsed: true,
            kind,
            persistence: TabGroupPersistence::Session,
            name_customized: false,
        })
    }

    pub fn with_color(mut self, color: TabGroupColor) -> Self {
        self.color = color;
        self
    }
}

const MAX_GROUP_TITLE_CHARS: usize = 40;

fn normalize_title(title: Option<&str>) -> Option<String> {
    let title = title?.trim();
    if title.is_empty() {
        return None;
    }
    let mut characters = title.chars().map(|character| {
        if character.is_control() {
            ' '
        } else {
            character
        }
    });
    let normalized: String = characters.by_ref().take(MAX_GROUP_TITLE_CHARS).collect();
    if characters.next().is_some() {
        Some(format!("{normalized}…"))
    } else {
        Some(normalized)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TabLayoutInfo {
    pub source: String,
    pub group_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TabBarEntry {
    Group(String),
    Tab(usize),
}

pub(crate) fn project_tab_bar(
    tabs: &[TabLayoutInfo],
    groups: &[TabGroup],
    source_filter: Option<&str>,
) -> Vec<TabBarEntry> {
    let mut entries = Vec::new();
    let mut emitted_groups = HashSet::new();
    for (index, tab) in tabs.iter().enumerate() {
        if source_filter.is_some_and(|source| tab.source != source) {
            continue;
        }
        let Some(group_id) = tab.group_id.as_deref().filter(|id| !id.is_empty()) else {
            entries.push(TabBarEntry::Tab(index));
            continue;
        };
        let collapsed = groups
            .iter()
            .find(|group| group.id == group_id)
            .is_some_and(|group| group.collapsed);
        if emitted_groups.insert(group_id.to_string()) {
            entries.push(TabBarEntry::Group(group_id.to_string()));
        }
        if !collapsed {
            entries.push(TabBarEntry::Tab(index));
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::{
        TabBarEntry, TabGroup, TabGroupColor, TabGroupKind, TabGroupPersistence, TabLayoutInfo,
        project_tab_bar,
    };
    use crate::tab_source::TabSource;

    fn tab(source: TabSource, group_id: Option<&str>) -> TabLayoutInfo {
        TabLayoutInfo {
            source: source.metadata_value(),
            group_id: group_id.map(str::to_owned),
        }
    }

    #[test]
    fn automatic_group_title_uses_session_title_without_changing_identity() {
        let source = TabSource::agent("session-123");
        let group = TabGroup::from_source_with_title(&source, Some("排查 Docker 镜像"))
            .expect("titled agent group");

        assert_eq!(group.id, "agent:session-123");
        assert_eq!(group.name, "排查 Docker 镜像");
        assert!(!group.name_customized);
        assert!(group.collapsed);
    }

    #[test]
    fn automatic_groups_hide_ids_and_default_to_collapsed() {
        let group = TabGroup::from_source(&TabSource::agent("session-123")).expect("agent group");

        assert_eq!(group.id, "agent:session-123");
        assert_eq!(group.name, "AI");
        assert_eq!(group.kind, TabGroupKind::Agent);
        assert_eq!(group.persistence, TabGroupPersistence::Session);
        assert!(group.collapsed);
    }

    #[test]
    fn manual_groups_are_persistent_and_use_selected_color() {
        let group = TabGroup::new_manual("group-1", "Production").with_color(TabGroupColor::Green);

        assert_eq!(group.kind, TabGroupKind::Manual);
        assert_eq!(group.persistence, TabGroupPersistence::Persistent);
        assert_eq!(group.color, TabGroupColor::Green);
        assert!(!group.collapsed);
    }

    #[test]
    fn projection_keeps_model_indices_and_emits_collapsed_group_header() {
        let agent = TabSource::agent("session-1");
        let items = vec![
            tab(TabSource::Manual, None),
            tab(agent.clone(), Some("agent:session-1")),
            tab(agent.clone(), Some("agent:session-1")),
        ];
        let mut group = TabGroup::from_source(&agent).expect("agent group");
        group.collapsed = true;

        let entries = project_tab_bar(&items, &[group], None);

        assert_eq!(
            entries,
            vec![
                TabBarEntry::Tab(0),
                TabBarEntry::Group("agent:session-1".to_string()),
            ]
        );
    }

    #[test]
    fn projection_filters_exact_source_without_changing_model_indices() {
        let first = TabSource::agent("session-1");
        let second = TabSource::agent("session-2");
        let items = vec![
            tab(first.clone(), Some("agent:session-1")),
            tab(second.clone(), Some("agent:session-2")),
            tab(first.clone(), Some("agent:session-1")),
        ];
        let mut first_group = TabGroup::from_source(&first).expect("first group");
        first_group.collapsed = false;
        let groups = vec![
            first_group,
            TabGroup::from_source(&second).expect("second group"),
        ];

        let entries = project_tab_bar(&items, &groups, Some(&first.metadata_value()));

        assert_eq!(
            entries,
            vec![
                TabBarEntry::Group("agent:session-1".to_string()),
                TabBarEntry::Tab(0),
                TabBarEntry::Tab(2),
            ]
        );
    }

    #[test]
    fn legacy_group_json_uses_manual_persistent_defaults() {
        let group: TabGroup = serde_json::from_str(
            r#"{"id":"group-1","name":"Production","color":"blue","collapsed":false}"#,
        )
        .expect("legacy group");

        assert_eq!(group.kind, TabGroupKind::Manual);
        assert_eq!(group.persistence, TabGroupPersistence::Persistent);
    }
}
