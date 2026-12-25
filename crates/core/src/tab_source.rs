pub const TAB_SOURCE_METADATA_KEY: &str = "tab_source";
const MAX_SOURCE_OWNER_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TabSourceKind {
    #[default]
    Manual,
    Agent,
    PublicMcp,
    SftpOrphan,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum TabSource {
    #[default]
    Manual,
    Agent {
        session_id: String,
    },
    PublicMcp {
        client: String,
    },
    SftpOrphan,
}

impl TabSource {
    pub fn agent(session_id: impl Into<String>) -> Self {
        Self::Agent {
            session_id: normalize_owner(session_id.into(), "unknown"),
        }
    }

    pub fn public_mcp(client: impl Into<String>) -> Self {
        Self::PublicMcp {
            client: normalize_owner(client.into(), "unknown"),
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "" | "manual" => Self::Manual,
            "sftp_orphan" => Self::SftpOrphan,
            value => {
                if let Some(session_id) = value.strip_prefix("agent:") {
                    Self::agent(session_id)
                } else if let Some(client) = value.strip_prefix("public_mcp:") {
                    Self::public_mcp(client)
                } else {
                    Self::Manual
                }
            }
        }
    }

    pub fn metadata_value(&self) -> String {
        match self {
            Self::Manual => "manual".to_string(),
            Self::Agent { session_id } => format!("agent:{session_id}"),
            Self::PublicMcp { client } => format!("public_mcp:{client}"),
            Self::SftpOrphan => "sftp_orphan".to_string(),
        }
    }

    pub fn kind(&self) -> TabSourceKind {
        match self {
            Self::Manual => TabSourceKind::Manual,
            Self::Agent { .. } => TabSourceKind::Agent,
            Self::PublicMcp { .. } => TabSourceKind::PublicMcp,
            Self::SftpOrphan => TabSourceKind::SftpOrphan,
        }
    }

    pub fn is_automated(&self) -> bool {
        matches!(self, Self::Agent { .. } | Self::PublicMcp { .. })
    }

    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Agent { session_id } => Some(session_id),
            Self::PublicMcp { client } => Some(client),
            Self::Manual | Self::SftpOrphan => None,
        }
    }

    pub fn default_group_id(&self) -> Option<String> {
        self.owner().map(|_| self.metadata_value())
    }
}

fn normalize_owner(value: String, fallback: &str) -> String {
    let normalized: String = value
        .trim()
        .chars()
        .map(|character| {
            if character.is_control() {
                '_'
            } else {
                character
            }
        })
        .take(MAX_SOURCE_OWNER_CHARS)
        .collect();
    if normalized.is_empty() {
        fallback.to_string()
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::{TabSource, TabSourceKind};

    #[test]
    fn source_values_round_trip_through_metadata_representation() {
        let sources = [
            TabSource::Manual,
            TabSource::agent("session-123"),
            TabSource::public_mcp("Visual Studio Code"),
            TabSource::SftpOrphan,
        ];

        for source in sources {
            assert_eq!(TabSource::parse(&source.metadata_value()), source);
        }
    }

    #[test]
    fn missing_and_unknown_sources_fall_back_to_manual() {
        assert_eq!(TabSource::parse(""), TabSource::Manual);
        assert_eq!(TabSource::parse("future-source"), TabSource::Manual);
    }

    #[test]
    fn source_identifiers_are_trimmed_bounded_and_stripped_of_controls() {
        let source = TabSource::agent(format!("  session\n{}", "x".repeat(200)));
        let value = source.metadata_value();

        assert!(value.starts_with("agent:session_"));
        assert!(!value.contains('\n'));
        assert!(value.len() <= "agent:".len() + 80);
    }

    #[test]
    fn agent_and_mcp_sources_have_automatic_groups_but_manual_does_not() {
        assert_eq!(
            TabSource::agent("session-1").default_group_id().as_deref(),
            Some("agent:session-1")
        );
        assert_eq!(
            TabSource::public_mcp("client")
                .default_group_id()
                .as_deref(),
            Some("public_mcp:client")
        );
        assert_eq!(TabSource::Manual.default_group_id(), None);
        assert_eq!(TabSource::SftpOrphan.default_group_id(), None);
    }

    #[test]
    fn source_kind_does_not_expose_owner_identity() {
        assert_eq!(
            TabSource::agent("secret-session").kind(),
            TabSourceKind::Agent
        );
        assert_eq!(
            TabSource::public_mcp("client").kind(),
            TabSourceKind::PublicMcp
        );
        assert_eq!(TabSource::Manual.kind(), TabSourceKind::Manual);
        assert_eq!(TabSource::SftpOrphan.kind(), TabSourceKind::SftpOrphan);
    }
}
