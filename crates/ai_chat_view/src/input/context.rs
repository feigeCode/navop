//! 输入框上下文视图模型(纯展示)。
//!
//! 这些类型刻意**只用 `SharedString`、不依赖 `agent_runtime` / 任何业务 crate**,
//! 让 [`AgentInput`](super::AgentInput) 保持"哑组件":它只接收一份
//! [`AgentComposerContext`] 用于渲染顶部 Context Bar 与底部执行参数,具体数据
//! 由上层(集成视图)按连接类型映射并注入。
//!
//! 设计要点:
//! - `scopes` 是**开放 `Vec`**,数量随目标类型动态变化,不写死 Database/Schema;
//! - 模型下拉项用 [`ComposerModelOption`] 表达,避免从展示文案反解析 provider/model;
//! - 工具执行模式的下拉项用 [`ComposerMenuOption`] 表达。

use gpui::SharedString;
use rust_i18n::t;

use super::skill::{ComposerSkillItem, ComposerSkillSummary};
use crate::usage::ContextUsage;

/// 顶部主「目标」chip 的展示数据。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerTarget {
    /// 目标标识(emit 选择事件时回传,通常对应 connection_id)。
    pub id: SharedString,
    /// 主标题(如 `prod-mysql`)。
    pub label: SharedString,
    /// 图标缩写(如 `DB`/`SH`/`RD`),纯展示。
    pub icon: SharedString,
    /// 类型文案(如 `database`),同时进入能力标签。
    pub kind: SharedString,
    /// 副标题(如 `MySQL · 10.0.0.12:3306`),用于选择器列表。
    pub subtitle: SharedString,
}

impl ComposerTarget {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: impl Into<SharedString>,
        kind: impl Into<SharedString>,
        subtitle: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: icon.into(),
            kind: kind.into(),
            subtitle: subtitle.into(),
        }
    }
}

/// 资源池摘要。`default_target_id` 只是默认目标,不是资源池边界。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerResourcePoolSummary {
    pub default_target_id: Option<SharedString>,
    pub default_label: SharedString,
    pub total_resources: usize,
}

impl Default for ComposerResourcePoolSummary {
    fn default() -> Self {
        Self {
            default_target_id: None,
            default_label: SharedString::from(t!("AgentUi.no_default_target").to_string()),
            total_resources: 0,
        }
    }
}

impl ComposerResourcePoolSummary {
    pub fn new(
        default_target_id: Option<SharedString>,
        default_label: impl Into<SharedString>,
        total_resources: usize,
    ) -> Self {
        Self {
            default_target_id,
            default_label: default_label.into(),
            total_resources,
        }
    }
}

/// 资源类型筛选项。`id == "all"` 表示全部资源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerResourceTypeFilter {
    pub id: SharedString,
    pub label: SharedString,
    pub count: usize,
    pub selected: bool,
}

impl ComposerResourceTypeFilter {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        count: usize,
        selected: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            count,
            selected,
        }
    }

    pub fn element_id(&self) -> SharedString {
        SharedString::from(format!("resource-filter-{}", self.id))
    }
}

/// 资源池来源预设。只描述候选来源,不直接持有业务资源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerResourceSourceOption {
    pub id: SharedString,
    pub label: SharedString,
    pub count: usize,
    pub selected: bool,
    pub enabled: bool,
    pub hint: Option<SharedString>,
}

impl ComposerResourceSourceOption {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        count: usize,
        selected: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            count,
            selected,
            enabled: true,
            hint: None,
        }
    }

    pub fn disabled(mut self, hint: impl Into<SharedString>) -> Self {
        self.enabled = false;
        self.hint = Some(hint.into());
        self
    }

    pub fn element_id(&self) -> SharedString {
        SharedString::from(format!("resource-source-{}", self.id))
    }
}

/// 资源池候选行。`in_pool` 表示是否已授权进入本会话资源池。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerResourcePoolItem {
    pub id: SharedString,
    pub label: SharedString,
    pub icon: SharedString,
    pub kind: SharedString,
    pub primary_meta: SharedString,
    pub status: SharedString,
    pub default_reason: Option<SharedString>,
    pub capability_count: usize,
    pub in_pool: bool,
    pub is_default: bool,
}

impl ComposerResourcePoolItem {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: impl Into<SharedString>,
        kind: impl Into<SharedString>,
        primary_meta: impl Into<SharedString>,
        status: impl Into<SharedString>,
        default_reason: Option<impl Into<SharedString>>,
        capability_count: usize,
        in_pool: bool,
        is_default: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: icon.into(),
            kind: kind.into(),
            primary_meta: primary_meta.into(),
            status: status.into(),
            default_reason: default_reason.map(Into::into),
            capability_count,
            in_pool,
            is_default,
        }
    }

    pub fn element_id(&self) -> SharedString {
        SharedString::from(format!("resource-pool-item-{}", self.id))
    }
}

/// 派生上下文 chip(数量随目标类型动态变化)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerScope {
    /// emit [`PickScope`](super::AgentInputEvent::PickScope) 时回传的标识。
    pub key: SharedString,
    /// 维度名(如 `Database`/`Schema`/`目录`)。
    pub label: SharedString,
    /// 当前取值(如 `ai_app`/`public`)。
    pub value: SharedString,
}

impl ComposerScope {
    pub fn new(
        key: impl Into<SharedString>,
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            value: value.into(),
        }
    }
}

/// 底部模型选择器的当前值(本轮执行参数)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerModel {
    pub provider: SharedString,
    /// 回传给后端 / 用于反查的模型标识。
    pub model: SharedString,
    /// 展示时优先使用的模型名。ACP 的配置值可能是不适合直接展示的复合 id。
    pub display_model: Option<SharedString>,
    /// true 时标签只显示模型名，隐藏 provider 前缀（ACP 的 provider 是 agent 名，
    /// 工具栏已单独展示 agent，再拼一遍是重复）。
    pub model_only: bool,
}

impl ComposerModel {
    pub fn new(provider: impl Into<SharedString>, model: impl Into<SharedString>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            display_model: None,
            model_only: false,
        }
    }

    pub fn with_display_model(mut self, display_model: impl Into<SharedString>) -> Self {
        self.display_model = Some(display_model.into());
        self
    }

    pub fn with_model_only(mut self) -> Self {
        self.model_only = true;
        self
    }

    pub fn display_label(&self) -> SharedString {
        let model = self.display_model.as_ref().unwrap_or(&self.model);
        if self.model_only {
            model.clone()
        } else {
            SharedString::from(format!("{} / {}", self.provider, model))
        }
    }
}

/// 底部模型选择器的结构化选项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerModelOption {
    /// 选项标识(emit 选择事件时回传)。
    pub id: SharedString,
    /// provider 的稳定标识,用于重建运行时。
    pub provider_id: SharedString,
    /// provider 展示名。
    pub provider_label: SharedString,
    /// 模型名,原样传给模型客户端。
    pub model: SharedString,
    /// 展示时优先使用的模型名；协议值本身不适合展示时使用。
    pub display_model: Option<SharedString>,
    /// 次要说明(可选,显示在标签下方)。
    pub hint: Option<SharedString>,
    /// true 时标签只显示模型名，不拼 provider 前缀（ACP 模型用）。
    pub model_only: bool,
    /// 该模型在 provider 配置里的默认思考级别；`None` 表示跟随上游默认。
    pub reasoning_effort_default: Option<llm_connector::types::ReasoningEffort>,
}

impl ComposerModelOption {
    pub fn new(
        id: impl Into<SharedString>,
        provider_id: impl Into<SharedString>,
        provider_label: impl Into<SharedString>,
        model: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            provider_id: provider_id.into(),
            provider_label: provider_label.into(),
            model: model.into(),
            display_model: None,
            hint: None,
            model_only: false,
            reasoning_effort_default: None,
        }
    }

    /// 记下该模型的默认思考级别（来自 provider 配置）。
    pub fn with_reasoning_effort_default(
        mut self,
        reasoning_effort: Option<llm_connector::types::ReasoningEffort>,
    ) -> Self {
        self.reasoning_effort_default = reasoning_effort;
        self
    }

    pub fn with_display_model(mut self, display_model: impl Into<SharedString>) -> Self {
        self.display_model = Some(display_model.into());
        self
    }

    pub fn with_hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_model_only(mut self) -> Self {
        self.model_only = true;
        self
    }

    pub fn display_label(&self) -> SharedString {
        let model = self.display_model.as_ref().unwrap_or(&self.model);
        if self.model_only {
            model.clone()
        } else {
            SharedString::from(format!("{} / {}", self.provider_label, model))
        }
    }

    pub fn to_composer_model(&self) -> ComposerModel {
        let model = ComposerModel::new(self.provider_label.clone(), self.model.clone());
        let model = match &self.display_model {
            Some(display_model) => model.with_display_model(display_model.clone()),
            None => model,
        };
        if self.model_only {
            model.with_model_only()
        } else {
            model
        }
    }
}

/// 内置下拉菜单的一个选项(模型 / 工具模式 / 任务模式共用)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerMenuOption {
    /// 选项标识(emit 选择事件时回传)。
    pub id: SharedString,
    /// 展示文案。
    pub label: SharedString,
    /// 次要说明(可选,显示在标签下方)。
    pub hint: Option<SharedString>,
}

impl ComposerMenuOption {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// 顶部「计划」面板中的一步。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerPlanItem {
    pub title: SharedString,
    pub status: SharedString,
    pub description: SharedString,
    pub risk: SharedString,
    pub tool: Option<SharedString>,
}

impl ComposerPlanItem {
    pub fn new(title: impl Into<SharedString>, status: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            status: status.into(),
            description: SharedString::default(),
            risk: SharedString::default(),
            tool: None,
        }
    }

    pub fn with_details(
        mut self,
        description: impl Into<SharedString>,
        risk: impl Into<SharedString>,
        tool: Option<SharedString>,
    ) -> Self {
        self.description = description.into();
        self.risk = risk.into();
        self.tool = tool;
        self
    }

    pub fn has_details(&self) -> bool {
        !self.description.is_empty() || !self.risk.is_empty() || self.tool.is_some()
    }
}

/// 顶部「子代理」面板中的最近子代理。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerSubAgentItem {
    pub id: SharedString,
    pub name: SharedString,
    pub task: SharedString,
    pub summary: SharedString,
    pub status: SharedString,
    /// ACP 子会话地址；本地子代理没有这条地址。
    pub acp_session_id: Option<String>,
}

impl ComposerSubAgentItem {
    pub fn new(
        id: impl Into<SharedString>,
        name: impl Into<SharedString>,
        task: impl Into<SharedString>,
        status: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            task: task.into(),
            summary: SharedString::default(),
            status: status.into(),
            acp_session_id: None,
        }
    }

    pub fn with_summary(mut self, summary: impl Into<SharedString>) -> Self {
        self.summary = summary.into();
        self
    }

    pub fn with_acp_session_id(mut self, session_id: String) -> Self {
        self.acp_session_id = Some(session_id);
        self
    }
}

/// 顶部「Agent」面板中的可选执行后端。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerAgentOption {
    /// `None` 表示内置 Agent;`Some(id)` 表示外部 ACP Agent。
    pub id: Option<SharedString>,
    pub label: SharedString,
    pub subtitle: SharedString,
    pub selected: bool,
    pub connecting: bool,
    pub enabled: bool,
}

impl ComposerAgentOption {
    pub fn local(label: impl Into<SharedString>, selected: bool, connecting: bool) -> Self {
        Self {
            id: None,
            label: label.into(),
            subtitle: SharedString::from(t!("AgentUi.built_in_agent").to_string()),
            selected,
            connecting,
            enabled: true,
        }
    }

    pub fn acp(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        selected: bool,
        connecting: bool,
    ) -> Self {
        Self {
            id: Some(id.into()),
            label: label.into(),
            subtitle: SharedString::from("ACP Agent"),
            selected,
            connecting,
            enabled: true,
        }
    }

    pub fn invalid_acp(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        diagnostic: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: Some(id.into()),
            label: label.into(),
            subtitle: diagnostic.into(),
            selected: false,
            connecting: false,
            enabled: false,
        }
    }

    pub fn element_id(&self) -> SharedString {
        match &self.id {
            Some(id) => SharedString::from(format!("agent-option-acp-{id}")),
            None => SharedString::from("agent-option-local"),
        }
    }
}

/// 底部上下文栏的「工作区」信息。
///
/// 只承载展示所需的文本；真实路径与切换动作由上层持有。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerWorkspaceInfo {
    /// 显示名(通常是目录名)；空串表示尚无工作区。
    pub label: SharedString,
    /// 完整路径，用于下拉项副标题与 tooltip。
    pub path: Option<SharedString>,
    /// 是否为 Git 仓库；决定分支 / Worktree 两个入口是否可用。
    pub is_git_repo: bool,
}

impl ComposerWorkspaceInfo {
    pub fn new(label: impl Into<SharedString>, path: Option<impl Into<SharedString>>) -> Self {
        Self {
            label: label.into(),
            path: path.map(Into::into),
            is_git_repo: false,
        }
    }

    pub fn with_git_repo(mut self, is_git_repo: bool) -> Self {
        self.is_git_repo = is_git_repo;
        self
    }
}

/// 底部上下文栏「工作区」下拉的一项。
///
/// 候选来自宿主已经打开过的工作区集合；与左侧会话导航里的那个下拉同源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerWorkspaceOption {
    pub label: SharedString,
    /// 工作区根目录(绝对路径)，选中后回传给宿主。
    pub path: SharedString,
    pub current: bool,
}

impl ComposerWorkspaceOption {
    pub fn new(
        label: impl Into<SharedString>,
        path: impl Into<SharedString>,
        current: bool,
    ) -> Self {
        Self {
            label: label.into(),
            path: path.into(),
            current,
        }
    }

    /// 下拉菜单项的稳定标识。
    pub fn element_id(&self) -> SharedString {
        SharedString::from(format!("composer-workspace-{}", self.path))
    }
}

/// 底部上下文栏「分支」下拉的一项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerBranchOption {
    pub name: SharedString,
    pub current: bool,
    /// 远程分支(`origin/xxx`)。选中远程分支由上层决定是否切成本地跟踪分支。
    pub remote: bool,
}

impl ComposerBranchOption {
    pub fn new(name: impl Into<SharedString>, current: bool, remote: bool) -> Self {
        Self {
            name: name.into(),
            current,
            remote,
        }
    }

    /// 下拉菜单项的稳定标识。
    pub fn element_id(&self) -> SharedString {
        SharedString::from(format!(
            "composer-branch-{}{}",
            if self.remote { "remote-" } else { "" },
            self.name
        ))
    }
}

/// 底部上下文栏的「Worktree」状态。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerWorktreeState {
    /// 当前会话是否跑在独立 worktree 上(复选框勾选态)。
    pub enabled: bool,
    /// 当前 worktree 名；`enabled` 时用于 chip 文案。
    pub label: Option<SharedString>,
    /// 已勾选但**尚未创建** —— 真正的创建推迟到本会话第一次发送
    /// (见 [`AgentChatView::submit_with_window`](super::AgentChatView))，
    /// 免得只是勾一下就在磁盘上留下 worktree、还把工作区根切走。
    ///
    /// `pending` 时没有 `label`(名字要等创建时才知道)，chip 显示通用文案。
    pub pending: bool,
}

impl ComposerWorktreeState {
    pub fn new(enabled: bool, label: Option<impl Into<SharedString>>) -> Self {
        Self {
            enabled,
            label: label.map(Into::into),
            pending: false,
        }
    }

    /// 已勾选、等首次对话时创建。
    pub fn pending() -> Self {
        Self {
            enabled: true,
            label: None,
            pending: true,
        }
    }
}

/// 输入框里还没有任何模型可选时，宿主注入的一条引导项。
///
/// 典型用法：还没配置任何供应商时，把「接入 Infistar，新用户领 5 元额度」这类
/// 合作方入口摆在原本的「选择模型」位置，点击直接打开对外链接，省掉
/// 「先点设置、再找供应商、再回来看」的来回。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerModelGuide {
    /// 稳定的调试/测试标识。
    pub id: SharedString,
    /// chip 上的文案。
    pub label: SharedString,
    /// 悬停提示；`None` 时不给 tooltip。
    pub tooltip: Option<SharedString>,
    /// 点击后打开的外部链接。
    pub url: SharedString,
}

impl ComposerModelGuide {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        url: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tooltip: None,
            url: url.into(),
        }
    }

    pub fn with_tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }
}

/// 注入给输入框的整体上下文(只读展示)。
///
/// 由上层构造并通过 [`AgentInput::set_context`](super::AgentInput::set_context) 注入。
#[derive(Clone, Debug, Default)]
pub struct AgentComposerContext {
    /// 当前目标;`None` 时顶部显示「选择目标」占位 chip。
    pub target: Option<ComposerTarget>,
    /// 资源池摘要。当前迁移期由 `ResourceContext.current` 派生默认目标。
    pub resource_pool: ComposerResourcePoolSummary,
    /// 资源池类型筛选项。
    pub resource_type_filters: Vec<ComposerResourceTypeFilter>,
    /// 资源池来源预设。
    pub resource_source_options: Vec<ComposerResourceSourceOption>,
    /// 资源池成员与池外候选资源列表。
    pub resource_pool_items: Vec<ComposerResourcePoolItem>,
    /// Skill 面板摘要。
    pub skill_summary: ComposerSkillSummary,
    /// 可管理/选择的 Skill 列表。
    pub skill_items: Vec<ComposerSkillItem>,
    /// 派生上下文 chip(动态数量)。
    pub scopes: Vec<ComposerScope>,
    /// 右侧能力标签。
    pub capabilities: Vec<SharedString>,
    /// 当前计划的 todo 列表,显示在顶部「计划」面板。
    pub plan_items: Vec<ComposerPlanItem>,
    /// 当前会话最近的子代理列表,显示在顶部「子代理」面板。
    pub subagent_items: Vec<ComposerSubAgentItem>,
    /// 宿主是否支持从并行列表打开右侧子代理详情。
    pub subagent_panel_enabled: bool,
    /// 内置 Agent 与 ACP Agent 切换项,显示在顶部「Agent」面板。
    pub agent_options: Vec<ComposerAgentOption>,
    /// 当前模型(底部高亮 chip);`None` 时显示「选择模型」。
    pub model: Option<ComposerModel>,
    /// 还没有任何模型可选时，宿主注入的引导项(如合作方领额度入口)。
    pub model_guide: Option<ComposerModelGuide>,
    /// 工具执行模式当前文案(如 `自动`)。
    pub execution_mode_label: SharedString,
    /// 当前模型的思考级别文案；`None` 时输入框不显示该 chip（如 ACP 后端）。
    pub reasoning_effort_label: Option<SharedString>,
    /// 底部上下文栏：当前工作区。
    pub workspace: ComposerWorkspaceInfo,
    /// 底部上下文栏：工作区下拉的候选(空表示宿主尚未注入)。
    pub workspace_options: Vec<ComposerWorkspaceOption>,
    /// 底部上下文栏：可切换的分支列表(空表示非 Git 仓库或数据未就绪)。
    pub branch_options: Vec<ComposerBranchOption>,
    /// 底部上下文栏：Worktree 状态。
    pub worktree: ComposerWorktreeState,
    /// 上下文用量读数(本地/ACP 同源);`None` 时不画圆环。
    pub context_usage: Option<ContextUsage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_option_hint_is_optional() {
        let plain = ComposerMenuOption::new("a", "Alpha");
        assert!(plain.hint.is_none());
        let hinted = ComposerMenuOption::new("b", "Beta").with_hint("快");
        assert_eq!(hinted.hint, Some(SharedString::from("快")));
    }

    #[test]
    fn plan_item_details_are_optional() {
        let plain = ComposerPlanItem::new("检查连接", "pending");
        assert!(!plain.has_details());

        let detailed = ComposerPlanItem::new("执行测试", "running").with_details(
            "运行相关验证",
            "只读",
            Some(SharedString::from("cargo test")),
        );

        assert!(detailed.has_details());
        assert_eq!(detailed.description.as_ref(), "运行相关验证");
        assert_eq!(detailed.risk.as_ref(), "只读");
        assert_eq!(
            detailed.tool.as_ref().map(|s| s.as_ref()),
            Some("cargo test")
        );
    }

    #[test]
    fn default_context_is_empty() {
        let ctx = AgentComposerContext::default();
        assert!(ctx.target.is_none());
        assert!(ctx.scopes.is_empty());
        assert!(ctx.model.is_none());
    }

    #[test]
    fn resource_pool_summary_defaults_to_empty_pool() {
        let summary = ComposerResourcePoolSummary::default();

        assert_eq!(
            summary.default_label.as_ref(),
            t!("AgentUi.no_default_target").as_ref()
        );
        assert_eq!(summary.total_resources, 0);
        assert_eq!(summary.default_target_id, None);
    }

    #[test]
    fn resource_type_filter_keeps_stable_element_ids() {
        let filter = ComposerResourceTypeFilter::new("ssh", "SSH", 3, true);

        assert_eq!(filter.element_id().as_ref(), "resource-filter-ssh");
        assert_eq!(filter.label.as_ref(), "SSH");
        assert_eq!(filter.count, 3);
        assert!(filter.selected);
    }

    #[test]
    fn resource_source_option_has_stable_element_id_and_selection_state() {
        let selected = ComposerResourceSourceOption::new("all", "全部资源", 3, true);
        let disabled = ComposerResourceSourceOption::new("workspace", "工作区", 0, false)
            .disabled("暂无工作区资源来源");

        assert_eq!(selected.element_id().as_ref(), "resource-source-all");
        assert_eq!(selected.count, 3);
        assert!(selected.selected);
        assert!(selected.enabled);
        assert!(!disabled.enabled);
        assert_eq!(
            disabled.hint.as_ref().map(|s| s.as_ref()),
            Some("暂无工作区资源来源")
        );
    }

    #[test]
    fn resource_pool_item_exposes_add_and_remove_state() {
        let in_pool = ComposerResourcePoolItem::new(
            "ssh-a",
            "prod-a",
            "SH",
            "ssh",
            "10.2.4.54",
            "active",
            Some("Current connection"),
            3,
            true,
            true,
        );
        let out_pool = ComposerResourcePoolItem::new(
            "ssh-b",
            "prod-b",
            "SH",
            "ssh",
            "10.2.4.55",
            "saved",
            None::<&str>,
            2,
            false,
            false,
        );

        assert_eq!(in_pool.element_id().as_ref(), "resource-pool-item-ssh-a");
        assert_eq!(in_pool.primary_meta.as_ref(), "10.2.4.54");
        assert_eq!(in_pool.status.as_ref(), "active");
        assert_eq!(
            in_pool.default_reason.as_ref().map(|s| s.as_ref()),
            Some("Current connection")
        );
        assert_eq!(3, in_pool.capability_count);
        assert!(in_pool.in_pool);
        assert!(in_pool.is_default);
        assert!(!out_pool.in_pool);
        assert!(!out_pool.is_default);
    }

    #[test]
    fn model_option_keeps_provider_and_model_structured() {
        let option = ComposerModelOption::new("openai:gpt-4.1", "openai", "OpenAI", "gpt-4.1")
            .with_hint("默认");

        assert_eq!(option.id.as_ref(), "openai:gpt-4.1");
        assert_eq!(option.provider_id.as_ref(), "openai");
        assert_eq!(option.provider_label.as_ref(), "OpenAI");
        assert_eq!(option.model.as_ref(), "gpt-4.1");
        assert_eq!(option.display_label().as_ref(), "OpenAI / gpt-4.1");
        assert_eq!(
            option.to_composer_model(),
            ComposerModel::new("OpenAI", "gpt-4.1")
        );
    }

    #[test]
    fn model_only_option_hides_the_provider_prefix() {
        // ACP：provider 是 agent 名，标签只用模型名。
        let option = ComposerModelOption::new(
            "acp:opencode-acp:model:9router/deepseek-v4-flash",
            "opencode-acp",
            "opencode-acp.opencode-acp",
            "9router/deepseek-v4-flash",
        )
        .with_model_only();

        assert_eq!(option.display_label().as_ref(), "9router/deepseek-v4-flash");
        let model = option.to_composer_model();
        assert!(model.model_only);
        assert_eq!(model.provider.as_ref(), "opencode-acp.opencode-acp");
        assert_eq!(model.model.as_ref(), "9router/deepseek-v4-flash");
    }

    #[test]
    fn model_only_option_can_show_a_display_model_without_changing_the_protocol_value() {
        let option = ComposerModelOption::new(
            "acp:dsh-acp:model:[\"deepseek-official\",\"deepseek-v4-pro\"]",
            "dsh-acp",
            "deepseek-official",
            "[\"deepseek-official\",\"deepseek-v4-pro\"]",
        )
        .with_display_model("DeepSeek-V4-Pro")
        .with_model_only();

        assert_eq!("DeepSeek-V4-Pro", option.display_label().as_ref());
        assert_eq!(
            "[\"deepseek-official\",\"deepseek-v4-pro\"]",
            option.model.as_ref()
        );

        let model = option.to_composer_model();
        assert_eq!("DeepSeek-V4-Pro", model.display_label().as_ref());
        assert_eq!(
            "[\"deepseek-official\",\"deepseek-v4-pro\"]",
            model.model.as_ref()
        );
    }
}
