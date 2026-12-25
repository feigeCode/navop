use one_core::tab_container::TabOpenMode;
use one_core::tab_source::TabSource;

/// 打开 Tab 的完整上下文：打开模式与调用来源。
///
/// 旧接口保持可用并默认视为 `Manual`；Agent / Public MCP 路径通过它显式传递来源。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabOpenOptions {
    pub mode: TabOpenMode,
    pub source: TabSource,
    pub source_title: Option<String>,
}

impl TabOpenOptions {
    pub fn new(mode: TabOpenMode, source: TabSource) -> Self {
        Self {
            mode,
            source,
            source_title: None,
        }
    }

    pub fn manual(mode: TabOpenMode) -> Self {
        Self {
            mode,
            source: TabSource::Manual,
            source_title: None,
        }
    }

    pub fn with_source_title(mut self, title: Option<String>) -> Self {
        self.source_title = title;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::TabOpenOptions;
    use one_core::tab_container::TabOpenMode;
    use one_core::tab_source::TabSource;

    #[test]
    fn manual_options_default_to_activate_and_manual_source() {
        let options = TabOpenOptions::manual(TabOpenMode::Background);

        assert_eq!(TabOpenMode::Background, options.mode);
        assert_eq!(TabSource::Manual, options.source);
        assert_eq!(
            TabOpenOptions::default(),
            TabOpenOptions::manual(TabOpenMode::Activate)
        );
    }

    #[test]
    fn options_keep_explicit_source_and_mode() {
        let options = TabOpenOptions::new(TabOpenMode::Background, TabSource::agent("session-1"))
            .with_source_title(Some("排查 Docker 镜像".to_string()));

        assert_eq!(TabOpenMode::Background, options.mode);
        assert_eq!(TabSource::agent("session-1"), options.source);
        assert_eq!(Some("排查 Docker 镜像".to_string()), options.source_title);
    }
}
