use gpui::{App, Entity};
use one_core::tab_container::{GlobalTabContainer, TabContainer};
use serde_json::{Value, json};

use super::NshHost;

#[derive(Debug, Default, PartialEq)]
pub(super) enum OpenMode {
    #[default]
    Reuse,
    New,
    Instance(String),
    Singleton,
}

impl OpenMode {
    pub(super) fn parse(opts: &Value) -> Result<Self, String> {
        let mode = match opts.get("mode") {
            None => "reuse",
            Some(value) => value.as_str().ok_or("INVALID_ARGUMENT: mode")?,
        };
        match (mode, opts.get("instanceKey")) {
            ("new", None) => Ok(Self::New),
            ("singleton", None) => Ok(Self::Singleton),
            ("reuse", None) => Ok(Self::Reuse),
            ("reuse", Some(Value::String(key))) if !key.trim().is_empty() && key.len() <= 512 => {
                Ok(Self::Instance(key.clone()))
            }
            _ => Err("INVALID_ARGUMENT: mode 仅支持 new、singleton 或 reuse；仅 reuse 接受 instanceKey（1–512 字节）".into()),
        }
    }

    pub(super) fn tab_id(&self, extension: &str, route: Option<&str>) -> String {
        match self {
            Self::Instance(key) => format!("nsh:instance:{extension}:{}", json!([route, key])),
            Self::Singleton => format!("nsh:singleton:{extension}"),
            _ => match route {
                Some(route) => format!("nsh:app:{extension}#{route}"),
                None => format!("nsh:app:{extension}"),
            },
        }
    }
}

pub(super) struct OpenRequest {
    pub extension_id: String,
    pub route: Option<String>,
    pub context: Option<Value>,
    pub mode: OpenMode,
}

pub(super) fn open(
    request: OpenRequest,
    container: Option<Entity<TabContainer>>,
    cx: &mut App,
) -> Result<Value, String> {
    let host = cx
        .try_global::<NshHost>()
        .cloned()
        .ok_or("RUNTIME_UNAVAILABLE: nsh")?;
    let tabs = container
        .or_else(|| {
            cx.try_global::<GlobalTabContainer>()
                .map(|tabs| tabs.primary_pane())
        })
        .ok_or("RUNTIME_UNAVAILABLE: 找不到页签容器")?;
    let window = cx
        .active_window()
        .or_else(|| cx.window_stack().and_then(|stack| stack.first().copied()))
        .ok_or("RUNTIME_UNAVAILABLE: 找不到窗口")?;
    if host.contribution(&request.extension_id).is_none() {
        return Err("BACKEND_NOT_FOUND: 目标扩展未安装".into());
    }
    cx.defer(move |cx| {
        if host.retiring().contains(&request.extension_id) {
            return;
        }
        let Some(contribution) = host.contribution(&request.extension_id) else {
            return;
        };
        let _ = window.update(cx, move |_, window, cx| {
            super::open_view_in_impl(
                host,
                contribution,
                request.route.as_deref(),
                request.context,
                tabs,
                request.mode,
                window,
                cx,
            );
        });
    });
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nsh_database_tab_identity_keeps_user_keys_distinct_from_routes() {
        let a = OpenMode::parse(&json!({"instanceKey":"a#b"})).unwrap();
        let b = OpenMode::parse(&json!({"instanceKey":"b"})).unwrap();
        assert_ne!(
            a.tab_id("tools", Some("table")),
            b.tab_id("tools", Some("table#a"))
        );
        assert_eq!(
            OpenMode::Reuse.tab_id("tools", Some("table")),
            "nsh:app:tools#table"
        );
        assert_eq!(
            OpenMode::Singleton.tab_id("tools", None),
            OpenMode::Singleton.tab_id("tools", Some("table"))
        );
        assert!(OpenMode::parse(&json!({"mode":"new", "instanceKey":"x"})).is_err());
        assert!(OpenMode::parse(&json!({"mode":"unknown"})).is_err());
    }
}
