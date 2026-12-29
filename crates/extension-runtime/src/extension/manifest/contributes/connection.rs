use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionContrib {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    /// 提供者运行时 ID。声明了 `terminal` 的连接不需要(也不允许)提供者进程。
    #[serde(default, rename = "runtimeId")]
    pub runtime_id: String,
    /// 传给提供者 `resource/open` 的资源类型。声明了 `terminal` 时不适用。
    #[serde(default, rename = "resourceType")]
    pub resource_type: String,
    /// 打开这条连接时 app 的初始路由（如 `containers`）。
    #[serde(default)]
    pub route: Option<String>,
    /// 终端型连接:打开时由宿主直接以本地进程启动一个终端标签,不需要提供者进程。
    #[serde(default)]
    pub terminal: Option<ResourceConnectionTerminal>,
    #[serde(default)]
    pub form: ResourceConnectionForm,
    /// 首页连接卡片与预览的摘要；内容由扩展声明，宿主只负责展开公开表单字段。
    #[serde(default)]
    pub summary: Option<ResourceConnectionSummary>,
}

/// 连接摘要模板。`{{fieldId}}` 只能引用表单中的公开标量字段。
/// 主模板任一引用值为空时尝试 `fallback`，避免可选字段造成半截摘要。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionSummary {
    pub template: String,
    #[serde(default)]
    pub fallback: Option<String>,
}

impl ResourceConnectionSummary {
    pub fn render(&self, values: &Map<String, Value>) -> Option<String> {
        expand_summary_template(&self.template, values).or_else(|| {
            self.fallback
                .as_deref()
                .and_then(|template| expand_summary_template(template, values))
        })
    }
}

pub(crate) fn summary_fields(template: &str) -> Result<Vec<String>, String> {
    super::terminal_launch::template_fields(template).map_err(|error| error.to_string())
}

fn expand_summary_template(template: &str, values: &Map<String, Value>) -> Option<String> {
    let fields = super::terminal_launch::template_fields(template).ok()?;
    let mut rendered = template.to_string();
    for field in fields {
        let value = summary_value(values.get(&field))?;
        if value.is_empty() {
            return None;
        }
        rendered = rendered.replace(&format!("{{{{{field}}}}}"), &value);
    }
    let rendered = rendered.trim().to_string();
    (!rendered.is_empty()).then_some(rendered)
}

fn summary_value(value: Option<&Value>) -> Option<String> {
    let text = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.trim().to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(_) => return None,
    };
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(text)
}

/// 终端型连接的启动声明。
///
/// `args` / `env` / `title` 中的 `{{字段ID}}` 由宿主按连接表单里保存的值替换。
/// `command` 固定写死、不允许占位符:要执行什么程序只由扩展作者决定,
/// 连接数据(可能来自云同步 / 团队共享)无法改变它。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionTerminal {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// 标签标题模板;缺省使用连接名称。
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionForm {
    #[serde(default)]
    pub tabs: Vec<ResourceConnectionFormTab>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionFormTab {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub fields: Vec<ResourceConnectionFormField>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionFormField {
    pub id: String,
    pub label: String,
    #[serde(rename = "fieldType")]
    pub field_type: ResourceConnectionFieldType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, rename = "defaultValue")]
    pub default_value: Option<String>,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub options: Vec<ResourceConnectionSelectOption>,
    #[serde(default, rename = "visibleWhen")]
    pub visible_when: Vec<ResourceConnectionVisibilityRule>,
    /// TextArea 行数;缺省 5。
    #[serde(default)]
    pub rows: Option<usize>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub enum ResourceConnectionFieldType {
    Text,
    Number,
    Password,
    TextArea,
    Select,
    Checkbox,
    /// 本地文件路径(文本输入 + 浏览按钮)。
    FilePath,
    /// 认证复合组件:用户名 + 密码 + 钥匙串引用。
    /// 选中钥匙串引用后隐藏手动用户名/密码。
    /// 收集产物:`config[id] = {"credential_reference": {...}}` 或 `{"username": "..."}`,
    /// 手动密码进入 secrets,键为 `{id}.password`。无需 `secret: true`。
    Auth,
    /// 连接图标选择器(自动 / 内置图标 / 本地图片),与 SSH 连接一致。
    /// 收集产物:`config[id] = {"icon": "<内置图标 ID>"}` 或 `{"file": "<本地图片路径>"}`,
    /// 保持「自动」时不写入。每个连接至多声明一个;不能 `secret`、不能有 `defaultValue` / `options`。
    /// 宿主在首页 / 列表中据此渲染该连接的图标(未选择时回退到 `icon` 声明的扩展图标)。
    Icon,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionSelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResourceConnectionVisibilityRule {
    pub field: String,
    pub equals: String,
}

#[cfg(test)]
mod tests {
    use super::ResourceConnectionSummary;
    use serde_json::{Map, Value, json};

    #[test]
    fn summary_template_renders_public_values_and_uses_fallback() {
        let summary = ResourceConnectionSummary {
            template: "{{ssh_host}}:{{ssh_port}}".into(),
            fallback: Some("{{url}}".into()),
        };
        let values = Map::from_iter([
            ("ssh_host".into(), Value::String("koko.example.com".into())),
            ("ssh_port".into(), json!(2222)),
        ]);
        assert_eq!(
            summary.render(&values).as_deref(),
            Some("koko.example.com:2222")
        );

        let fallback = Map::from_iter([
            (
                "url".into(),
                Value::String("https://jms.example.com".into()),
            ),
            ("ssh_port".into(), json!(2222)),
        ]);
        assert_eq!(
            summary.render(&fallback).as_deref(),
            Some("https://jms.example.com")
        );
    }

    #[test]
    fn summary_template_rejects_control_characters_and_empty_results() {
        let summary = ResourceConnectionSummary {
            template: "{{name}}".into(),
            fallback: None,
        };
        assert_eq!(summary.render(&Map::new()), None);
        let values = Map::from_iter([("name".into(), Value::String("a\nb".into()))]);
        assert_eq!(summary.render(&values), None);
    }
}
