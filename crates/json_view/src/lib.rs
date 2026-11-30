//! 可复用的 JSON 格式化与树形展示组件。

rust_i18n::i18n!("locales", fallback = "en");

mod json_view;
#[cfg(feature = "nsh-native")]
mod native_component;
mod search;
mod tab_content;
mod transform;
mod tree;
mod value_view;

pub use value_view::{JsonDisplayMode, JsonValueView};

pub use json_view::JsonFormatterView;
#[cfg(feature = "nsh-native")]
pub use native_component::{NATIVE_COMPONENT, component};
