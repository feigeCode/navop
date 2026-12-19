# Agent 历史规则与项目经验参考

> 本文保存 2026-12-03 精简前的完整内容，供检索项目排障经验及追溯规则来源。
> 本文不是自动加载的指令入口；通用工作流、工具选择和子代理规则以根目录 `AGENTS.md` 及当前会话指令为准。
> 不要整篇加载，也不要将本文加入自动导入；先搜索标题或任务关键词，再读取相关条目。
> 下文经验里的 Auto/High/Critical 等审批描述属于 Navop 产品行为，不能代替当前编码代理的权限规则。

检索入口：`rtk proxy rg -n '^[-] \*\*标题\*\*|<任务关键词>' docs/agent-reference.md`，然后按行读取相关条目。

经验主题包括 GPUI 布局与事件、Tokio executor、终端/SSH、SFTP、扩展机制、数据库编码、AI/ACP、RDP、平台集成及构建发布。原有通用规则保留作历史参考，不再在此维护；新增经验另存专题文档，并更新根目录的索引。

---

# 原始内容

本文件用于约束自动化代理在本机工作区中的默认工作方式，强调最短路径、风险分级、TDD 思想与可验证交付。

## 指令优先级

- 指令优先级从高到低：
  1. 当前会话中用户的明确要求
  2. 仓库自身的规则、文档与约定
  3. 本 `AGENTS.md` 的任务分流与流程规则
- 本文件是自包含的工程工作流，不依赖特定外部流程体系。
- 本文件明确标记为“个人硬门禁”的规则始终需要满足。
- 对于仅涉及审查、分析、解释或方案讨论而不修改仓库文件的任务，可不进入完整实现流程，但仍应保持推理清晰、结论可追溯。
- 如果用户明确要求 `continue nonstop`，则默认持续推进，直到满足验收标准或出现真实阻塞。

## 默认工作流原则

### 最短路径原则

- 默认采用“**满足质量要求的最短路径**”。
- 能直接完成并验证的，不升级为更重流程。
- 能使用轻量版 planning 完成的小任务，不升级为重文档流程。
- 流程的目标是降低返工与风险，而不是增加形式成本。

### 自包含工作流原则

- 只读任务可直接分析并给出有依据的结论。
- 实现类任务应先明确目标、边界、约束、验收标准和验证方式，再按风险决定计划与测试深度。
- Debug 先收集证据、定位根因，再修改；Review 独立检查规格、正确性、回归与可维护性；完成前必须运行与风险相称的验证。
- TDD 是新增或改变可观察行为、处理高回归风险逻辑时的工程方法，而不是外部工具或流程依赖。

## 任务分流模型

### 只读任务

以下任务可直接处理，不强制进入实现流程：

- 分析
- 解释
- 架构说明
- 代码阅读
- 纯信息型问答
- 不修改文件的只读审查

若任务属于真实问题排查，但尚未进入修改，应先收集日志、错误、复现条件和调用链证据，再形成可验证的根因假设。

### 实现类任务

以下任务原则上必须先完成需求澄清与计划拆分：

- 新功能
- bug 修复
- 行为变更
- 重构
- 页面 / 组件 / API / 脚本实现
- 数据处理逻辑改动

默认流程：

1. 澄清目标、边界、约束、验收标准与验证方式
2. 按任务规模形成轻量任务列表或详细实现计划
3. 再进入具体实现
4. 根据行为风险选择直接验证、回归测试或 TDD

#### 轻量版 planning

- 对小任务，允许采用**轻量版 planning**
- 可在当前对话内完成，不强制产出长文档
- 最小集合至少应明确：
  - 目标
  - 边界
  - 风险
  - 验证方式
- 只有当任务规模、风险或不确定性明显上升时，才升级为更重的 planning 流程

### Debug 类任务

适用：

- traceback
- error
- exception
- 数据异常
- 运行时异常
- 协议异常
- UI 显示与数据不一致
- 根因不明的问题

说明：

- 对真实 bug / 异常排查，不直接猜测式修补
- 先稳定复现或收集足够证据，再建立假设并逐项验证
- 确认根因后再决定修复方案，并补最贴近故障表面的回归保护

### Review 类任务

适用：

- review
- code review
- reviewer output
- spec compliance
- 合并前审查
- 阶段性交付审查

审查要求：

- Review 应检查规格符合性、正确性、边界条件、错误路径、回归风险、测试充分性和可维护性。
- 处理 review 反馈时，应先验证反馈是否成立，再修改；不要未经验证机械接受，也不要因表达方式而忽略有效问题。

### 完成前验证

在声称以下状态前，必须运行与改动直接相关的验证并检查实际输出：

- 完成
- 已修复
- 可提交
- 可合并
- 测试通过
- 验证通过

不得用过去的结果、推测或“理论上应该通过”代替当前验证证据。

### 前端任务

适用：

- UI
- UX
- 页面布局
- 组件视觉
- 图表呈现
- 交互设计

处理方式：

- 明确布局、视觉层级、状态反馈、键盘操作、可访问性与不同窗口尺寸下的行为。
- 修改后优先做结构测试、相关 UI 测试和必要的手工视觉验证。

### 流程升级规则

若在执行过程中发现以下任一情况，应升级到更重流程：

- 影响文件、模块或系统边界超出初始判断
- 出现公共 API、schema、持久化、并发或共享逻辑风险
- 用户真实需求仍不清晰
- 当前验证手段不足以覆盖风险
- 任务已从局部修复演变为中大型实现或重构

### 流程降级规则

若任务满足以下条件，可降级到更轻流程：

- 改动局部且边界清晰
- 不涉及共享核心逻辑
- 验证手段简单直接
- 补长计划或补测试的成本显著高于风险收益
- 问题已收敛为单点修复或局部调整

## 推进与验证

### Step by Step Reasoning Workflow

- 如果需求模糊，应先澄清目标、约束、验收标准与边界条件。
- 为跟踪进度，请维护一个可见的任务列表。
  - 在其中列出先前任务的状态和待办事项，以及项目所需的计划行动（对于简单问答可以跳过）。
  - 对多步骤任务，任一时刻仅保留一个 `in_progress` 步骤。
  - 开始新步骤前及时标记已完成步骤，并避免重复输出冗长计划。
- 回答时优先给出最相关结论，再补背景、依据与权衡。
- 在任务推进过程中，遇到新信息时应主动修正先前判断中的错误或不一致。
- 多步任务优先使用 `update_plan` 或同等方式维护高层进度。

### Environment

- 环境初始化优先遵循仓库文档与项目级 AGENTS。
- 若无明确要求，则按当前任务所需执行最小准备，不做额外环境工程。
- macOS 上 `reqwest` 默认系统代理探测可能在测试进程里触发
  `system-configuration` 的 NULL object panic；应用内需要“无应用代理”的
  HTTP client 时，使用 `ReqwestClient::user_agent_direct("onetcli")` 这类显式
  direct client 构造路径，并用相关 `setting_tab`/CLI 测试验证。
- **默认客户端跟随系统/环境变量代理（2026-09-22 起）**：`ReqwestClient::user_agent` 不再强制
  `.no_proxy()`，它跟随操作系统的系统代理与 `ALL_PROXY`/`HTTP_PROXY`/`HTTPS_PROXY`
  （gpui-pre `fork-0.3.111` 起；此前该路径被改成 direct，导致「浏览器能上网、navop 登录报
  `error sending request`」——用户把代理开在系统代理里，navop 却直连）。`proxy.enabled = false`
  的语义因此是「交给系统/环境变量代理」而不是「直连」。需要强制直连时用 `user_agent_direct`。
  排查该类问题的顺序见 skill `navop-cloud-login-network-diagnose`。
- **搜内容一律用 Grep 工具，不要用 bash `grep`**：本机 bash `grep` 会出现「明明存在却返回空」的静默漏检（2026-09-26 实测：对 `AGENTS.md` 搜 `ACP`、对 `crates/core/src/settings.rs` 搜 `acp_session` 都返回空，同一批文件用 Grep 工具立刻命中）。空结果在这种命令里与「真的没有」完全同形，会直接导致错误结论。grep 只在不关心漏检的管道过滤（如统计 clippy 输出行数）里用。
- **zsh 不对未引用变量做词分词**：`for F in $FILES` 会把整串当一个词（实测报 `ENOENT ... 'a.rs\nb.rs\n...'`）。批量遍历文件用 `git diff --name-only | while read -r F; do ... done`，或写成 `${=FILES}`。
- `cargo fmt` / `cargo test` 相关的格式化核验与 PATH 陷阱见「已沉淀经验」段的 skill `cargo-fmt-scope-recovery`；mbx shim 需要真 cargo 与 `cmake` 同时在该 PATH 上（`PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"`）。

### Command Verification Rules

- 不得虚构已运行的命令、退出码或验证结果。
- 如果一个关键验证命令无法执行，必须明确说明原因。
- 在缺少验证证据时，不得声称“通过”“完成”“可提交”“可合并”。
- 如果用户或仓库要求特定验证命令，应优先执行该命令。
- 若关键验证被阻塞，应如实报告当前状态，并根据阻塞程度决定是否继续实现或先与用户确认。

### Change Delivery Gate

在声明完成、准备 `commit`、准备 `push`、准备发起 PR 之前，应满足以下要求：

1. 已完成与本次改动直接相关的验证，并如实报告结果
2. 已按任务类型完成对应质量门禁：
  - 需要 review 的已 review
  - 需要 completion verification 的已验证
  - 需要测试保护的已按测试策略执行
3. 若仓库要求更重验证，例如构建、集成测试、冒烟测试或特定脚本，应优先遵循仓库规则
4. 若关键验证无法执行，必须明确说明原因，并降低完成度表述

### 测试策略判定（TDD 不是默认全量强制）

- TDD 是一种实现思想：先用测试定义可观察行为，再以最小实现使测试通过，随后在测试保护下重构。
- 是否采用严格 TDD，不按任务大小机械决定，而按“行为影响、共享范围、回归风险、测试价值”显式判定。
- 如果采用 TDD，必须先观察到测试因预期原因失败；先写完实现再补一个立即通过的测试，不算 TDD。

#### A. 直接修改 + 定向验证

适用于：

- 文案、样式、布局微调
- 显然局部、低风险的小修复
- 不涉及公共 API、数据库 schema、共享核心逻辑、复杂状态机或并发语义
- 改动本身明显小于补测试成本

处理方式：

- 可直接修改
- 修改后必须执行与本次改动直接相关的定向验证
- 若已有相关测试，则优先运行相关测试；没有则不强制新增测试

#### B. 修复后补回归测试

适用于：

- 中小 bug 修复
- 有局部行为变化，但范围有限
- 容易补一个贴近问题表面的回归测试

处理方式：

- 可先修复再补测试
- 不强制严格 TDD
- 但应尽量补最贴近问题表面的回归测试

#### C. 必须采用 TDD

适用于：

- 新功能开发
- 明确行为变更
- 公共 API / contract 变更
- 跨模块共享逻辑修改
- 数据库 / 持久化 / 并发 / 状态机相关改动
- 高风险或高回归风险任务

处理方式：

- **Red**：先写一个最小、可读、能表达目标行为的测试，并运行确认它因缺少该行为而失败
- **Green**：只写让测试通过所需的最小实现，避免顺手扩张范围
- **Refactor**：在测试保持通过的前提下整理命名、结构与重复逻辑
- **Verify**：重新运行定向测试，并按影响范围补充相关 crate、集成或端到端验证
- 若受外部系统、硬件或现有架构限制，无法合理先写自动化测试，应说明原因，并先建立最接近行为边界的可执行 contract、fake、回归脚本或明确的手工验证步骤

### 质量门禁分层

#### Level 0：定向验证

- 适用于局部、低风险、小改动
- 直接修改后执行定向验证

#### Level 1：回归测试

- 适用于中小修复或局部行为变化
- 修复后补最贴近问题表面的回归测试

#### Level 2：TDD

- 适用于新功能、明确行为变更、共享逻辑或高风险改动
- 按 Red → Green → Refactor → Verify 循环推进

#### Level 3：Code Review

- 适用于阶段收尾、中高风险改动、合并前审查
- 对照需求、代码差异和验证证据进行独立审查

#### Level 4：Completion Verification

- 适用于所有准备声称完成、已修复、可提交、可合并的任务
- 运行最终验证命令，阅读实际结果，并如实报告通过项、未执行项与阻塞项

## 工程实践

### 快速上手

1. 阅读仓库上下文
  - 查看相关文件、文档、最近提交
  - 优先理解当前任务涉及的模块边界
2. 如用户提供 `plan2go=<path>`：
  - 将该文件视为当前执行来源
  - 执行过程中保持计划状态与进度同步
3. 若需要理解代码架构、调用链、数据流、入口与依赖关系：
  - 优先使用 `ace-tool` 的 `mcp__ace-tool__search_context`
  - `rg` / `grep` 只用于已知字符串的精确定位
  - 若用户明确要求“找出所有出现位置”，可以先用 `ace-tool` 缩小范围，再用 `rg` 做枚举；但架构结论必须以 `ace-tool` 结果为准

### 文档维护

- 每当计划、目标、约束 / 假设、关键决策、经验教训、步骤或进度状态发生变化时，应同步更新相关计划文档。
- 复杂任务在开始实现前，应先评估工作量并拆分为范围受限、因果有序的子任务。
- 对项目中在开发、review、debug、验证过程中反复证明有价值的经验，应及时沉淀到**项目级 `AGENTS.md`** 或等效项目规则文档中，而不是只停留在当前对话。
- 经验沉淀的对象包括但不限于：
  - 常见根因与排查顺序
  - 特定模块的实现 / review 注意点
  - 特定验证入口、命令、超时或环境约束
  - 易误判、易回归、易重复犯错的问题
- 原则是让项目规则随着真实问题不断演进：**一次有效经验，尽量避免团队或后续 agent 再次付出同样试错成本。**
- 若项目已有经验模板，应尽量按统一模板沉淀，避免写成只在当前语境下才能理解的零散描述。
- 一个推荐的最小经验模板包括：
  - **标题**：一句话概括问题 / 经验
  - **触发信号**：什么现象说明又遇到了同类问题
  - **根因 / 约束**：为什么会发生
  - **正确做法**：以后应优先怎么处理
  - **验证方式**：如何确认这次处理是对的
  - **适用范围**：影响哪些模块、页面、链路或命令

- **标题**：GPUI 事件订阅回调要求 `'static`，外层闭包里的局部变量必须 `move` 捕获
- **触发信号**：编译报 `error[E0373]: closure may outlive the current function, but it borrows 'x', which is owned by the current function`，且报错点在 `cx.subscribe(...)` / `cx.observe(...)` 的回调上。
- **根因 / 约束**：gpui 的 `App::subscribe` / `observe` 回调要求 `F: 'static`。当回调定义在一个 `move` 初始化闭包内部（典型场景：`window.use_keyed_state(key, cx, move |window, cx| { ... })` 里创建 Entity 并订阅自己的事件）时，若回调体只**读取**外层的局部变量，编译器会按引用捕获；这个引用指向初始化闭包的栈帧，不满足 `'static`。注意 `input` 这类由回调签名传入的参数（`&mut Entity<T>`）不算捕获，因此仓库里不涉及外层局部变量的既有写法不会暴露这个问题。
- **正确做法**：给订阅回调加 `move`，让需要的外层变量按值捕获。若该变量是 `&'static str`、`String`、`Entity<T>` 这类本身可直接放进 `'static` 环境的值，`move` 即可；随后在回调体内再开的内层闭包（如 `update_and_save(cx, |settings| ...)`）会按引用借用这个已被按值捕获的变量，因外层已 `'static` 而不再是问题。反之，若变量是 `&mut Window` 之类借用型且生命周期短于回调，就不能靠 `move` 解决，要改为把所需数据先 `clone` 成拥有型再捕获。
- **验证方式**：`cargo check -p navop_app` 足以暴露（borrowck 在 type check 之后运行，type check 全绿不代表 borrowck 全绿）；若只想快速验证某个 view，可在 `use_keyed_state` 内故意引用一个外层局部变量看是否复现 E0373。
- **适用范围**：所有在 `use_keyed_state` / `cx.new` 初始化闭包里订阅自身事件并引用外层局部变量的 GPUI 设置项与自定义组件。

- **标题**：GPUI dropdown setter 内不能同步重入 `update_window` 打开弹窗
- **触发信号**：`SettingField::dropdown` 选中某项后完全无反应；下拉仍显示旧值，确认框不出现，设置也未落盘。
- **根因 / 约束**：下拉项的 `set_value` 回调在窗口更新栈内执行。此时 GPUI 已把当前 `Window` 从 App 的窗口表临时取走，再调用 `cx.update_window(cx.active_window(), ...)` 打开 alert dialog 会返回 `window not found`；若返回值被 `let _ =` 忽略，就表现为静默无效。
- **正确做法**：把需要打开弹窗、通知或再次更新窗口的动作用 `cx.defer(move |cx| ...)` 延后到当前 effect cycle 结束，等窗口归还给 App 后再调用 `update_window`。确认框的 `on_ok` 也仍在窗口更新栈内，因此其中的通知同样应延后或直接使用回调提供的 `window`。
- **验证方式**：设置模块定向测试断言 dropdown setter 在 `cx.defer` 之后才执行确认/落盘；实际点击下拉项确认弹窗出现、选择保存后下拉值更新。
- **适用范围**：所有 `gpui_component::setting::SettingField::dropdown` / `scrollable_dropdown` 的 setter，以及其他从 UI 回调里通过 `App::update_window` 间接操作当前窗口的路径。

#### 已沉淀经验

- **标题**：发布构建会被 Rust 工具链漂移打断，`setup-rust-toolchain` 默认带 `-D warnings`
- **触发信号**：CI 发布构建报 `-D deprecated` / `-D warnings` 相关失败，且失败点在自己这次改动之外的既有代码里；典型如 `use of deprecated method ... fetch_update: renamed to try_update`。
- **根因 / 约束**：`.github/workflows/release.yml` 调 `actions-rust-lang/setup-rust-toolchain@v1` 时没有覆盖 `rustflags`，而该 action 的**默认值就是 `-D warnings`**；工具链又未固定版本（跟随最新 stable）。因此 Rust 一次常规弃用就会让发布构建整体变红。仓库自身 `[workspace.lints.rust]` 只设了 `unexpected_cfgs`，`-D warnings` 不来自仓库配置。
- **正确做法**：按编译器给出的建议改掉弃用点（保持签名与语义不变），不要为了绕过而给 workflow 加 `rustflags: ""` —— 那会永久关闭整个发布链路的告警。修完顺手 `grep -rn "<弃用 API>" --include=*.rs` 全仓扫一遍同类用法。
- **验证方式**：`script/build-windows-rdp-probe.ps1` 是很好的快速反馈点——它在正式构建前就会 `cargo build/test` 编译 `one-core`、`windows-rdp-probe`、`windows_rdp_host`、`remote_desktop_view`；它通过后再看第 17 步 `Build release binary (Windows)`。
- **适用范围**：所有走 release.yml 的发布构建（6 个平台都受影响）；新增平台或新 Rust stable 升级后优先怀疑这一类。

- **标题**：扩展机制收敛时先做全仓 + 外部仓库死代码审计，`extension-api` 不是孤儿而是 WIT 契约宿主
- **触发信号**：试图删除某个 extension-* crate 或“统一扩展机制”时，凭 `rg` 在 workspace 内没找到 `use extension_api` 就判定它是死 crate；或看到 `extension-host/src/runtime.rs` 的 `IpcExtensionRuntime`/`ComponentExtensionRuntime`/`ExtensionRuntimeFactory` 而以为它是统一运行时核心。
- **根因 / 约束**：`extension-api` 的 Rust 代码确实无任何 crate 编译依赖，但它的 `wit/` 目录是 `extension-wasm` 全部 component bindings 的 WIT 源（9 处 `path: "../extension-api/wit"`），删除即破 wasm 组件路径；用户明确保留 wasm 时不能删。`extension-host/src/runtime.rs` 才是真死机制：零消费（workspace + 外部 `navop-extensions` 都不引），且是被 `extension-plugin-adapter::ActivationManager` 取代的废弃“统一 IPC/Component 运行时抽象”，其中 `ComponentExtensionRuntime` 是 TODO 占位。`crates/elasticsearch-provider` 非 workspace member、无人引用，是悬挂目录，但不在构建里。
- **正确做法**：收敛前同时 grep workspace 与 `../navop-extensions`（该仓库的 Cargo.toml 依赖面决定外部 ABI）；区分“无 crate 编译依赖”和“被 fixture/bindings 以路径/WIT 引用”。对外部驱动在用符号（`extension-host` 的 client/process/transport/host_api/universal_plugin、`extension-driver` 的 `serve`/`Driver`）绝不轻动。DB SQL 驱动的 `IpcDriverRegistry`(driver.json) 与 `ExtensionRuntimeCatalog`(extension.json) 是刻意分层：`db` crate 依赖 `extension-runtime` 会成环，且设计 Non-Goals 明确不发明统一 SQL 协议。
- **验证方式**：删除前后跑 `cargo check -p extension-host -p extension-plugin-adapter -p db -p extension-runtime -p universal-plugins -p navop_app`、`cargo test -p extension-host -p extension-plugin-adapter -p extension-runtime`、`cargo clippy -p extension-host --all-targets`；并确认 `navop-extensions` 无 `extension_host::runtime`/`runtime.rs` 符号引用。
- **适用范围**：`crates/extension-*`、`crates/universal-plugins`、`crates/db/src/ipc/registry.rs`、`crates/extension-runtime/src/extension_db_gateway.rs`、`crates/elasticsearch-provider`，以及任何“统一/删除扩展机制”类改造。

- **标题**：GPUI UI 测试不要直接依赖真实 Tokio worker 的完成时序
- **触发信号**：`#[gpui::test]` 覆盖 UI 加载时，代码路径内部调用 `one_core::gpui_tokio::Tokio::spawn`，测试出现非确定性 background thread / scheduler 活动，或需要等待真实多线程 Tokio worker 才能断言 UI 状态。
- **根因 / 约束**：`Tokio::spawn` 使用全局 Tokio runtime，再通过 GPUI `background_spawn` 回到测试调度器；这会让本应确定性的 UI 测试混入真实多线程调度。
- **正确做法**：优先把异步任务完成后的 UI 状态变更提取为纯状态 contract，并用普通单元测试覆盖成功、失败、防重复加载、手动刷新等行为；网络解析和下载使用 fake HTTP client 覆盖。对纯 HTTP/IO 的 UI 加载，不要在 GPUI view 层额外包一层 `Tokio::spawn`，优先使用 `cx.background_spawn`，这样 `gpui` 的 `test-support` 能用 `TestAppContext`/`condition` 稳定驱动真实 view 测试。
- **验证方式**：运行对应状态 contract 测试、fake HTTP 网络测试、真实 GPUI view 测试，以及相关 crate 的 `cargo check` / `cargo clippy -D warnings` / `cargo test`。
- **适用范围**：`crates/navop_app/src/settings/*`、扩展市场加载、更新检查、数据库驱动安装等 GPUI UI 层异步加载路径。
- **补充（拆分 init 的固定手法）**：当待测 `init(cx)` 同时做「注册 global」和「`Tokio::spawn` 启动后台任务」时，把注册部分抽成独立函数（如 `register_application_owner`），`#[gpui::test]` 只覆盖注册的纯状态契约（同一 owner、重复注册被拒），被 spawn 的后台任务改用普通 `#[tokio::test]` 直接覆盖（真实 runtime 里 start/stop 是确定性的，因为 `RuntimeMonitor::stop` 用 `select!` 抢在 `sleep` 前返回）。`Tokio::spawn` 完成时会在真实 worker 线程上唤醒 GPUI background executor，测试调度器直接以 “Detected activity on thread Some(\"tokio-rt-worker\")” 失败——这类报错一律按「拆 init」处理，不要加 sleep 或重试。

- **标题**：GPUI `background_spawn` 不得直接轮询依赖 Tokio runtime 的数据库 Future
- **触发信号**：macOS 上执行 SQL 转储、表导入或表导出时，在 `tokio::time::timeout`、数据库连接初始化或 Tokio socket/timer 路径出现“没有 reactor/runtime”类 panic，随后因 panic 穿过 GPUI 的 `extern "C"` 回调边界而触发 `SIGABRT`。
- **根因 / 约束**：GPUI `background_spawn` 使用 GPUI background executor，不会自动进入应用的 Tokio runtime；数据库 Future 即使表面只是 `async`，其连接驱动通常依赖 Tokio timer、reactor 或 socket。上述“纯 HTTP/IO 优先使用 `cx.background_spawn`”的经验不适用于这类 Tokio-bound Future。
- **正确做法**：由拥有数据库操作的状态层统一通过 `one_core::gpui_tokio::Tokio::spawn_result` 创建任务，并向 View 返回 GPUI `Task`；运行时绑定的核心方法保持私有，并在入口使用 `tokio::runtime::Handle::try_current()` 做防御性校验。View 只负责进度 channel、文件写入和 UI 更新，不自行选择数据库 Future 的 executor。
- **验证方式**：覆盖 Tokio runtime 内外的 contract 测试；用结构回归测试保证受影响 View 不出现 `background_spawn` 或危险的 direct/sync API；运行相关 `db`、`db_view` 测试和 `navop_app` 编译检查，并确认崩溃栈不再从 GPUI background executor 进入数据库连接初始化。
- **适用范围**：`crates/db/src/manager.rs`、`crates/db_view/src/import_export/*`，以及任何会调用 Tokio timer、socket、数据库驱动或 Tokio channel 的 GPUI 后台任务。

- **标题**：GPUI foreground Future 创建 Tokio timer 前必须进入应用 Tokio runtime
- **触发信号**：从 `cx.spawn` / `AsyncApp` 启动 ACP、外部进程或其他异步流程时，在 `tokio::time::timeout` / `sleep` 创建处直接出现“there is no reactor running” panic，即使后续实际工作已经通过 Tokio handle spawn。
- **根因 / 约束**：GPUI foreground executor 不是 Tokio runtime；只把子任务 spawn 到 Tokio 不会让包裹该子任务的 GPUI Future 自动拥有 Tokio reactor。Tokio timer 在创建时就要求当前线程已进入 runtime context。
- **正确做法**：优先把 timeout 放入 Tokio handle spawn 的 Future；若必须在 GPUI foreground Future 中等待 Tokio channel，则先用应用持有的 `tokio::runtime::Handle::enter()` 覆盖 timer 的创建与轮询范围。协议集成测试使用纯 Tokio 入口，不用 deterministic GPUI test scheduler 等待真实 Tokio worker。
- **验证方式**：从 GPUI `AsyncApp` 入口运行连接测试，确认不再出现 reactor panic；再用真实 stdio fake agent 覆盖连接 timeout、prompt timeout/cancel、进程退出和连接复用。
- **适用范围**：`crates/ai_chat_view/src/acp/connection/*`，以及任何从 GPUI foreground executor 调用 Tokio timer、socket、process 或 channel 的路径。

- **标题**：GPUI `overflow_y_scrollbar()` 不要直接承担父级 flex 裁剪职责
- **触发信号**：窗口或面板里已经调用 `.overflow_y_scrollbar()`，但列表/卡片区域仍无法上下滚动，尤其是该区域同时需要 `.flex_1()`、`.min_h_0()` 或 `.min_w_0()` 参与父级布局。
- **根因 / 约束**：`gpui_component::scroll::ScrollableElement::overflow_y_scrollbar()` 会生成额外的 `Scrollable` 外层 wrapper；该 wrapper 渲染时主要继承原元素的 `size`，不能假设原元素上的 flex/min 尺寸约束会作为父级布局约束稳定作用到外层滚动盒。
- **正确做法**：用普通外层容器承担父级布局与裁剪，例如 `.flex_1().h_full().min_h_0().min_w_0().overflow_hidden()`；把真正可滚动内容放到内层 `.size_full().overflow_y_scrollbar()` 中。若父级使用 `h_flex()`，注意它默认 `items_center()`，外层滚动边界通常必须显式 `.h_full()` 或其他明确高度，否则内层 `size_full()` 可能塌陷成白屏。参考 `crates/navop_app/src/new_connection/connection_window.rs::render_card_area`。
- **验证方式**：补结构性回归测试，断言外层有 flex/h_full/min/overflow_hidden 边界、内层有 size_full/overflow_y_scrollbar；运行相关 UI 模块的定向 `cargo test`，必要时手工打开窗口验证滚轮。
- **适用范围**：GPUI popup、dialog、tab 面板中需要滚动的列表、卡片网格、表单内容区域。

- **标题**：GPUI 可收缩侧边栏输入区不要让父子两层同时依赖 `h_full()`
- **触发信号**：AI composer、表单或底部操作区仍存在于元素树中，但 `debug_bounds` 显示外层只剩 0–1px、内层高度为 0，界面表现为输入框完全消失；问题常在给可收缩输入区及其子节点同时增加 `.h_full()` 后出现。
- **根因 / 约束**：纵向 flex 中，父节点需要根据子节点的 intrinsic height 分配空间，而子节点的 `h_full()` 又依赖父节点先得到确定高度，容易形成无法提供有效 flex basis 的循环；若父节点还允许 `flex_shrink`，输入区会优先塌陷到 0。只断言元素“已渲染”、宽度相等或底边未越界无法发现该问题，因为零高度 bounds 仍满足这些条件。
- **正确做法**：输入组件根节点保留自然高度和 `.flex_shrink_0()`；由直接外层输入区域承担 `.min_h_0().flex_shrink(1.0)`，并在短窗口中使用有界的 `overflow_y_scroll()` 提供滚动，不要让父子两层都以 `h_full()` 建立高度。消息区继续使用 `.flex_1().min_h_0()`，把剩余空间交给可滚动内容。
- **验证方式**：真实 GPUI 布局测试必须同时覆盖正常高度和短侧边栏，明确断言 input area 与 input root 的高度大于 0、输入区位于 viewport 内，并验证长消息时输入区边界不越出宿主；不能只检查 `debug_bounds(...).is_some()`。
- **适用范围**：`crates/ai_chat_view` 的 sidebar composer，以及任何“可滚动主体 + 底部输入/操作区”的 GPUI 纵向 flex 布局。

- **标题**：GPUI `TabContainer` 必须在 active view 的直接边界截断 intrinsic size
- **触发信号**：打开 RDP、图片、画布等 tab 后，tab 栏窗口控件、左右侧栏或中心区域被内容“挤压”、自动靠拢；只给 `TabContainer` 根节点或 `tab-content` 增加 `.min_w_0()` 后问题仍会复现。
- **根因 / 约束**：flex shrink 约束必须覆盖从 active view 到窗口 chrome 的每一层直接布局边界。外层已有 `.min_w_0()` / `.min_h_0()` 并不能替代中间 `AnyView` wrapper、sidebar center 和图片根节点自身的约束；任一层保留自动最小尺寸时，RDP frame 的 intrinsic size 都可能继续向上传播。
- **正确做法**：所有 active tab 无论是否启用 sidebar，都先放入统一的 `.size_full().min_w_0().min_h_0().overflow_hidden()` wrapper；sidebar center 同样显式裁剪。图片/远程桌面类 view 的 root、content 和 frame 也应设置零最小尺寸，由父容器 bounds 决定最终大小，不允许 frame 反向参与 `TabContainer` 宽高计算。
- **验证方式**：先用 contract 测试确认 sidebar 与非 sidebar 两条路径都经过同一个 active-view boundary，并覆盖 sidebar center、RDP root/content/frame 的 shrink 约束；再运行 `one-core`、对应 view crate 的测试和 `navop_app` 编译检查，手工切换普通 tab/RDP tab、缩放主窗口及展开侧栏，确认窗口 chrome 和侧栏位置不跳变。
- **适用范围**：`crates/core/src/tab_container.rs`、`crates/remote_desktop_view/src/view/render.rs`，以及任何在 tab 中渲染具有 intrinsic size 的图片、canvas、视频或远程桌面视图。

- **标题**：Windows GPUI 原生标题栏按钮必须截断后方的 Drag hitbox
- **触发信号**：仅 Windows 在打开 RDP 等 tab 或操作最小化、最大化、关闭按钮时，窗口发生意外拖动、还原或标题栏控件位置跳变，但 GPUI `debug_bounds` 显示标题栏、侧栏和内容区域的 logical layout 始终稳定。
- **根因 / 约束**：自绘标题栏通常为可拖空白区注册较大的 `WindowControlArea::Drag`；GPUI 的 Windows hit-test 只有遇到 `BlockMouse` 才会截断后方 hitbox。原生 caption button 只声明 `window_control_area` 而不 occlude 时，后方 Drag 区可能抢占 Min/Max/Close 命中，表现得像布局被 RDP 内容挤动。
- **正确做法**：Windows Min/Max/Close 按钮使用 `.occlude().window_control_area(...)`，顺序与同版本 Zed 保持一致；保留空白标题栏 Drag 区及应用显式 `start_window_move()`，不要继续用堆叠 flex/min-size、缩小整个拖动区或调整 hitbox 注册顺序来规避。
- **验证方式**：用源码 contract 约束 Windows native controls 先 occlude 再声明 control area；用真实 GPUI 布局测试覆盖普通 tab → RDP tab、超长错误状态和大尺寸首帧，确认标题栏控件 bounds 不变；最后在 Windows 实机验证切换 tab、点击 Min/Max/Close、最大化/还原和拖动空白标题栏。
- **适用范围**：`crates/core/src/tab_container.rs` 以及其他包含 broad Drag 区的 Windows GPUI 自绘标题栏。

- **标题**：RDP 自动重连必须保留最后呈现帧，瞬态状态不得替换 active tab 内容
- **触发信号**：Windows 下 RDP 作为最后一个且当前激活的页签时，自动重连后窗口控件向内挤；打开其他页签后立即恢复；重连文案同时长期覆盖在远程桌面页面上。
- **根因 / 约束**：RDP helper 会先发送 `ConnectionFailure` / `Terminated`，再经 backend signal 发送 `Reconnecting`。如果 View 在前一个终止事件里清掉 `RenderedFrameLifecycle::current`，或用 `connected` 门控当前图像，active view 会从大尺寸画面切换成状态文本/overlay，其 intrinsic layout 变化可继续影响 Windows window chrome。mailbox 丢弃旧 session 尚未呈现的 pending frame/delta 是正确隔离，不能与保留 View 已经呈现的最后一帧混为一谈。
- **正确做法**：RDP 的 `ConnectionFailure`、`Terminated` 与 `Reconnecting` 都只重置输入、resize、remote size 和增量 framebuffer 等 session 瞬态，保留已经呈现的 current frame；新 session 的完整 frame 到达后再按正常 frame lifecycle 替换。渲染 current frame 不依赖瞬态 `connected` 标记。重连说明通过带稳定 ID、自动隐藏的窗口通知展示，并用 `window.defer` 避免 Render 期间重入 `Root`；不要把重连 badge/overlay 常驻到 tab 内容树。
- **验证方式**：contract 测试覆盖 RDP 保帧而 VNC 终止仍清帧、current frame 不受 `connected` 门控、通知使用 stable ID + autohide 且页面不存在 reconnect overlay；真实 GPUI 布局测试显式保证 RDP 是最后一个 active tab，并比较首帧、重连、重连后新帧三个阶段的 window chrome bounds；最后在 Windows 实机触发自动连续重连。
- **适用范围**：`crates/remote_desktop/src/backends/rdp*` 的事件顺序、`crates/remote_desktop/src/output_mailbox.rs`、`crates/remote_desktop_view/src/view/{output,render,frame_lifecycle}.rs` 与 `crates/core/src/tab_container.rs`。

- **标题**：扩展管理器的 reload、安装和卸载刷新必须按 kind 且保持语言 WASM 惰性加载
- **触发信号**：重新加载、安装或卸载一个静态 composite、数据库驱动或 provider 时，UI 长时间无响应，日志出现大量 `cranelift_codegen`、`wasmtime` 或 Tree-sitter 语言扩展编译记录。
- **根因 / 约束**：统一刷新路径如果丢失扩展 kind，或调用 `load_language_extensions_from_root`，会在 GPUI 线程同步读取并编译全部语言 WASM；非语言扩展实际只需要刷新 runtime catalog 和贡献点，语言扩展也只需要更新 manifest 与文件后缀映射，parser 应在调用方首次请求语言时惰性加载。
- **正确做法**：reload、安装和卸载完成后都必须把具体 `ExtensionKind` 传给 runtime 刷新；只有 `Language` 与 `LanguageBundle` 才调用 `register_language_extension_manifests_from_root`，不得在刷新路径调用 eager 的 `load_language_extensions_from_root`。其他 kind 只调用 `refresh_global_runtime_catalog` 和 `refresh_runtime_contributions`；目录删除等文件 I/O 使用 `cx.background_spawn`，完成后回到前台更新 UI。
- **验证方式**：用 reload-scope contract 覆盖所有 `ExtensionKind`，用结构 contract 约束刷新只注册 manifest、卸载 I/O 使用 background executor；手工卸载静态 composite，确认 UI 不冻结且日志不再出现语言 Cranelift/Wasmtime 编译。
- **适用范围**：`crates/extension-runtime/src/extension_view_host.rs`、`crates/extension_view/src/actions.rs`、扩展管理页的重新加载、安装与卸载刷新路径。

- **标题**：macOS 局域网 `No route to host` 先检查本地网络权限与 App Bundle 签名
- **触发信号**：Navop 在 macOS 上可连接公网或正式服务器，但访问 `10.*`、`172.16-31.*`、`192.168.*` 等局域网地址时返回 `No route to host (os error 65)`，而终端或旧版 OnetCli 可以连接。
- **根因 / 约束**：macOS 本地网络隐私会在 TCP 建连前拒绝未授权应用；若 `Info.plist` 缺少 `NSLocalNetworkUsageDescription`，或只签名 DMG、没有签名 `.app`，系统无法把授权稳定关联到 Bundle。未经 Bundle 签名的程序可能显示基于二进制哈希的临时 Identifier，且 `Info.plist` 不受签名保护。
- **正确做法**：macOS App 声明 `NSLocalNetworkUsageDescription`，在创建 DMG 前先签名并严格验证 `Navop.app`；生产发布优先使用 Developer ID Application，缺少证书时仅将 ad-hoc 签名作为开发/临时回退。对私网 `HostUnreachable` 错误保留原始信息，并提示检查“系统设置 > 隐私与安全性 > 本地网络”、VPN、路由、代理和跳板机。
- **验证方式**：用 `nc -vz <private-ip> 22` 与 `route -n get <private-ip>` 区分系统路由和应用权限；检查 `codesign -dv --verbose=4 Navop.app` 显示预期 Bundle Identifier、已绑定 `Info.plist` 和 sealed resources，并运行 macOS bundle 脚本测试及 SSH 错误提示测试。
- **适用范围**：`resources/macos/Info.plist`、`script/bundle-macos.sh`、macOS Release/DMG 流程，以及 SSH、SFTP、数据库、远程桌面、端口转发等局域网 TCP 连接入口。

- **标题**：安装器文件关联变更必须覆盖只替换二进制的应用内更新
- **触发信号**：新版 MSI/DEB/RPM/`.app` 已声明新的文件类型，但旧用户通过应用内更新后，系统“打开方式”中仍没有 Navop，或双击文件仍无法交给新版本。
- **根因 / 约束**：Windows/Linux 应用内更新只替换可执行文件，不会重新运行 MSI 注册表组件、复制 desktop/MIME 资源或刷新桌面缓存；macOS 虽替换整个 `.app`，同路径覆盖后 LaunchServices 也可能尚未重新扫描。现代系统还会保护用户已有的默认应用选择，不能依赖静默覆盖 `UserChoice`。
- **正确做法**：把关联定义同时用于安装器和应用内启动迁移。新版本首次启动时在后台幂等执行：Windows 写入当前用户 `Software\Classes` 的 ProgID、`OpenWithProgids` 和绝对打开命令并发送 `SHCNE_ASSOCCHANGED`；Linux 将嵌入的 desktop/MIME 模板写入 `XDG_DATA_HOME`、刷新缓存，并只在当前 MIME 没有默认应用时设置 Navop；macOS 对当前 `.app` 执行 `lsregister -f`。用包含 schema 与 executable path 的 stamp 避免重复迁移，应用移动后应自动重跑。
- **验证方式**：用纯 contract 覆盖三种扩展、绝对路径/desktop `Exec` 转义、不写 `UserChoice`、已有默认应用不覆盖、stamp 幂等和 `.app` 推导；运行 main 测试与 check，并在 Windows CI 验证条件编译、在 Linux 包环境验证用户级 desktop/MIME 文件和缓存刷新。
- **适用范围**：`crates/navop_app/src/file_association.rs`、`crates/navop_app/src/main.rs`、`crates/navop_app/src/update/*`、`resources/{macos,linux}`、Windows WiX 和所有新增文件关联/URL scheme 的发布迁移。

- **标题**：macOS GUI 编辑器不要直接依赖 Bundle 内部 executable 处理重复打开
- **触发信号**：第一次能打开外部编辑器，但编辑器已运行时再次打开远程文件没有反应、产生第二个无效进程，或编辑器随 OnetCli 生命周期收到 `SIGHUP`。
- **根因 / 约束**：部分 macOS 应用（例如 Notepad--）依赖 LaunchServices 的 `QEvent::FileOpen` 向已有实例交付文件；直接执行 `.app/Contents/MacOS/*` 会绕过该机制。编辑器安装检测仍应检查真实 executable，不能简单把 `/usr/bin/open` 当作可用性候选。
- **正确做法**：manifest 用 `launchMode: macos_open` 声明 LaunchServices 模式，`programCandidates` 继续负责真实 executable 检测与首次确认；Host 从 executable 推导 `.app` Bundle，再以参数数组执行 `/usr/bin/open -a <bundle> <file>`，不经过 shell。Linux/Windows 和未声明该模式的编辑器保持 direct launch。
- **验证方式**：覆盖默认 direct、manifest/runtime mode 传递、`.app` 推导、非 Bundle 拒绝及完整 `open` argv；在编辑器已运行时连续打开两个文件，确认复用同一实例并正确收到文件。
- **适用范围**：`crates/remote_file_editor`、`contributes.remoteFileEditors` manifest/runtime contract，以及所有 macOS `.app` 外部编辑器扩展。

- **标题**：外部编辑器自动上传必须以磁盘写盘为边界，并用轮询补偿 watcher 丢事件
- **触发信号**：编辑器已经保存本地临时文件，但 OnetCli 偶发没有上传；或编辑器采用原子替换、文件系统 watcher 丢事件，导致只依赖事件监听不稳定。
- **根因 / 约束**：OnetCli 无法访问第三方编辑器尚未写盘的内存 buffer，也不应修改编辑器配置或模拟保存快捷键；不同编辑器的文件事件语义不一致。
- **正确做法**：Host 同时使用精确文件事件和定时轮询，先比较本地内容指纹，未变化时禁止远端 I/O；成功上传或远端重载后更新指纹以去重。全局自动上传关闭时，新会话不创建 watcher、poller 或上传 controller。
- **验证方式**：覆盖默认设置、显式关闭、内容指纹变化/不变、远端重载指纹更新；手工验证 Zed 与 Notepad-- 保存后上传，以及关闭开关后远端不变。
- **适用范围**：`crates/remote_file_editor`、远程文件编辑器设置及所有外部编辑器贡献。

- **标题**：远端写操作成功后统一刷新当前可见目录
- **触发信号**：外部编辑器上传或内置编辑器保存已经成功，但 SFTP 侧边栏仍显示旧的大小、时间或目录内容，需要手动刷新。
- **根因 / 约束**：远端编辑器与 SFTP 视图分属不同 crate，不能通过反向依赖直接刷新；同一个内置编辑器窗口还可能承载来自不同 SFTP 面板的 tab。
- **正确做法**：由调用方传入类型擦除且可克隆的远端变更成功回调，每个 tab/外部会话保存自己的回调；只有远端写成功后触发，失败、取消和只读操作不触发。回调刷新调用方当前可见目录，不改变当前路径；同路径 tab 被其他面板重新打开时更新为最新回调。
- **验证方式**：覆盖回调调用 contract；运行 `remote_file_editor`、`sftp_view`、`terminal_view` 测试和 `navop_app` check；手工确认外部上传与内置保存后侧边栏无需手动刷新。
- **适用范围**：`crates/remote_file_editor`、`crates/sftp_view`、`crates/terminal_view/src/sidebar/file_manager_panel.rs`。

- **标题**：可见终端执行不能用 EOF 绑定 Agent 取消与命令完成
- **触发信号**：`terminal.exec` 执行 `command &`、`npm run dev &` 或 `nohup command &` 后一直 pending；点击 Agent 的 × 后对话仍显示运行中；或取消 Agent 时误向终端发送 Ctrl+C、终止仍在运行的命令。
- **根因 / 约束**：后台进程会继承 PTY/stdout/stderr，shell leader 退出不代表 reader 能收到 EOF。Agent turn、tool waiter 与终端命令若共用同一个 future，进程或 FD 清理就会反向阻塞对话终态。可见终端命令由用户终端拥有，Agent 取消无权终止它。
- **正确做法**：用 OSC 133 supervisor 独立管理 readiness、safe-replace、命令 epoch、observer 与 timeout。fresh `InputStart` 后将提示符标记为空；空 `Ready` 提示符直接提交 Agent 命令，只有 supervisor 已观测到用户或 insert-only 调用留下的未提交输入时，才发送一次 ETX 清理并等待新的 `InputStart`，避免每次执行都机械触发 Ctrl+C。提交动作必须立即把 readiness 悲观切到 `SubmissionPending`，即使 `wait_for_output=false`。命令完成以 `CommandFinished` 或新 prompt epoch 为边界，不依赖 EOF。取消前未开始的调用零写入；提交后的取消只 detach waiter，后台 supervisor 继续有界清理，并停止缓存无人消费的输出。Agent turn 同时立即发出 `TurnCancelled`，旧 turn 的迟到写入按 turn id 丢弃。诊断用户手动执行或超时后留在可见终端中的现场时，使用有界只读的 `terminal.read(lines=N)` 读取 live PTY/scrollback 尾部，不要为了重新拿输出而重复执行命令。
- **验证方式**：覆盖空提示符直接提交且零 ETX、半行输入与 insert-only 输入才清理、busy/unknown 零写入、fresh prompt 握手、`wait_for_output=false` 立即 busy、预取消不排队、取消后不发送控制字符、detached output 不增长、background/nohup 不等 EOF、`terminal.read` 行数/字符上限与滚屏 tail、旧 turn 不清理或污染新 turn；再运行 terminal/tool-runtime/agent-runtime/UI 的定向测试、check 与 clippy。
- **适用范围**：`crates/terminal/src/exec_supervisor/*`、SSH terminal actor、`terminal.exec` Public MCP/Agent adapter、`agent_runtime` turn cancellation 与 `ai_chat_view` 终态处理。

- **标题**：显式终端 Ctrl+C 必须走 supervisor control，普通命令降级走 write_command + read
- **触发信号**：AI 需要停止当前可见终端的前台任务；有人考虑把 Agent 的 × 映射成 Ctrl+C、把 `"\\u0003"` 当作 `terminal.exec.command`，或把普通 shell 命令塞进 raw-key 接口。
- **根因 / 约束**：Agent turn 取消只表达“停止当前对话等待”，不拥有终端进程；`terminal.exec` 的 safe-replace 只允许在可信 `Ready` prompt 上清理半行并提交命令，而真正需要 Ctrl+C 时通常处于 `SubmissionPending` / `CommandRunning`。普通命令也不应伪装成 TUI 原始按键；control 字符会绕过 readiness 和审批语义，产生竞态或误中断。
- **正确做法**：Ctrl+C 使用独立高风险 `terminal.control(action=interrupt)`，由 terminal actor 内的 supervisor 原子检查 readiness，仅在明确的前台运行状态写入一次 ETX (`0x03`)，其他状态 fail closed、零写入。嵌套 shell/缺少 OSC integration 时，普通单行命令改用 `terminal.write_command` 直接写 PTY，再用 `terminal.read` 观察结果；前台 TUI 的原始按键仍只用 `terminal.write_keys`。control 不移除 exec observer、不伪造 exit code，真实完成仍由 OSC `CommandFinished` / prompt epoch 收口。
- **验证方式**：覆盖 running/submission-pending 允许、ready/awaiting-prompt not-running、busy/unknown/disconnected 零写入、预取消零入队、control 后 observer 仍由真实终态完成；验证 `terminal.write_command` 拒绝多行/control 字符、默认追加回车、可 stage 不提交，且 Agent prompt 区分 `terminal_exec`、`terminal_write_command`、`terminal_write_keys`、`terminal_control` 与取消按钮。
- **适用范围**：`crates/terminal/src/exec_supervisor/*`、`crates/terminal/src/ssh_backend.rs`、`crates/terminal_view/src/public_mcp.rs`、Public MCP terminal control 工具与 Agent prompt。

- **标题**：嵌套 shell 不再重新注入 shell integration，终端出现整段 `_ONETCLI_RUNTIME_SETUP` 就是 reintegrate 回显（Issue #547）
- **触发信号**：用户在 `sudo -i` / `su` 后的可见终端里看到一整段 `_ONETCLI_RUNTIME_SETUP=1; ... eval $'...'`、`ShellIntegrationReady=1` 脚本；或 Agent 为恢复 `terminal.exec` readiness 触发脚本重新注入。
- **根因 / 约束**：运行时集成命令约 4KB；`reintegrate` 直接把该命令写入交互 PTY，没有首次注入的 `Injecting` 回显抑制状态，因此命令本体必然显示。重新注入还会依赖远端 shell 解析、OSC marker 和超时兜底，链路比“执行一条用户命令”复杂得多，且失败时容易再次污染终端。
- **正确做法**：删除 `terminal.control(action=reintegrate)` 及 `ExecSupervisor::reintegrate_shell` 路径。缺少 shell integration 时不要修复 integration，也不要声称能拿到 exit code；用 `terminal.write_command` 将一条命令直接写入可见 PTY（默认追加 `\r`，`submit=false` 可只暂存），随后用只读的 `terminal.read` 查看屏幕/滚动缓冲。该接口不依赖 readiness、OSC 或脚本注入，但必须要求用户明确要在可见终端执行、提示符空闲，并拒绝换行/control 字符；TUI 原始按键仍用 `terminal.write_keys`，Ctrl+C 仍用 `terminal.control(action=interrupt)`。
- **验证方式**：`cargo test -p public_mcp --test terminal_write_command`（注册、描述、TERMINAL_INPUT capability、默认回车、stage-only、拒绝空/多行/control 输入）+ `cargo test -p public_mcp --test terminal_control`（schema 只剩 interrupt、reintegrate/未知 action 被拒绝）+ `cargo test -p agent_runtime --test integration system_prompt_guides_visible_terminal_requests_to_terminal_exec`（提示词引导 write_command + read）+ `cargo check -p navop_app --no-default-features --features wasm-components,windows-native-rdp,database,shell`。变异验证：把 write_command 改成依赖 `terminal_exec`、忘记追加 `\r` 或让 schema 重新接受 `reintegrate`，对应测试必须转红。
- **适用范围**：`crates/public_mcp/src/tools/terminal_write_command.rs`、`crates/public_mcp/src/tools/terminal_control.rs`、`crates/terminal/src/exec_supervisor/*`、SSH/local terminal control actor、`crates/agent_runtime/src/tasks/agent_prompt.rs`、终端侧栏 AI 指令。

- **标题**：Agent Auto 模式不进行工具审批，High/Critical 也直接执行
- **触发信号**：Auto 模式下出现 `NeedUserInput` 工具确认卡，或 Agent→tool_runtime 映射仍把 high-risk policy 设为 `Ask`。
- **根因 / 约束**：`ToolExecutionMode::Auto` 表达用户已授权 Agent 自主执行当前暴露工具；风险等级仍用于展示、审计和 Manual 模式审批，但不能在 Auto 模式再次暂停。`ReadOnly` 仍通过工具暴露过滤保证只读，不能用 Auto 的放行规则扩大其工具集合。
- **正确做法**：`requires_tool_approval` 对 Auto 始终返回 false；Agent runtime adapter 保持 `PermissionProfile::Auto` 标识，同时将 `high_risk_policy` 覆盖为 `Allow`。Manual 继续确认所有非 Read 业务工具，ReadOnly 只暴露 Read 工具。
- **验证方式**：覆盖 Auto 的 High、Critical、同轮多个 High 直接执行且无 `NeedUserInput`；覆盖 Manual 非 Read 仍审批、ReadOnly 仍过滤写工具；验证 Agent Auto permission policy 的 `mode=Auto` 且 `high_risk_policy=Allow`。
- **适用范围**：`crates/agent_runtime/src/tasks/agent.rs`、`crates/agent_runtime/src/tools/runtime_adapter.rs`、Agent 工具模式 UI 与相关审批测试。

- **标题**：ACP 安全确认保留 Dialog，并在权限卡解释二次审批
- **触发信号**：ACP 权限卡允许后又弹出 Public MCP 安全确认 Dialog，用户误以为发生了无意义的重复审批；或者自动执行模式仍显示二次审批提示、High/Critical 工具仍继续请求确认。
- **根因 / 约束**：ACP `request_permission` 与实际 Public MCP `tools/call` 是两个独立安全边界。安全确认模式需要用强制可见的 Dialog 承担最终审批，但如果消息卡不解释模式来源，用户会把它理解为异常重复；Auto 模式则不应保留确认语义。
- **正确做法**：在“手动确认/安全确认”模式的 ACP 权限卡中明确说明：允许 ACP 后，实际工具执行还会弹出一次安全确认窗口；如不需要二次审批，可将 MCP 权限模式切换为“自动执行”。Public MCP Ask 统一进入全局 Dialog，不再通过 ACP 一次性路由替换成第二张可操作消息卡。自动执行模式不显示上述提示，且 High/Critical 一并直接执行。
- **验证方式**：覆盖手动确认卡片包含“安全确认、二次审批、自动执行”说明，自动执行卡片不含误导提示，ACP 后续 Public MCP 请求进入 Dialog 队列并展示完整脱敏参数，以及 Auto High/Critical 直接执行。
- **适用范围**：`crates/ai_chat_view/src/acp/*`、`agent_transcript.rs`、`agent_view.rs`、`crates/public_mcp/src/permissions.rs`、`crates/navop_app/src/public_mcp_approval*`。

- **标题**：Public MCP 的线上工具名必须净化，内部工具 id 保持带点分层
- **触发信号**：Grok 这类 OpenAI 兼容客户端已经连上 Public MCP，却一个工具都列不出来（工具数为 0）；或新增带点工具 id 后，同一个工具在 ACP 与 MCP 两个入口显示成不同的名字。
- **根因 / 约束**：Grok 注册函数时只接受 `[A-Za-z0-9_-]`，而 Navop 内部工具 id 用 `.` 分层（`ssh.command.poll`），带点的名字会在客户端注册阶段被整批丢弃；同时 Claude 等客户端接受 `.`，线上名字不能只按一种客户端的偏好来定。ACP 侧早已由 `ToolName` / `ToolNameAllocator` 完成净化，两条路各写一套会让同一工具在两个入口名字不一致。
- **正确做法**：内部 id 一律不改（避免污染审批、审计与大量引用）；把 `PublicMcpToolRegistry::client_tools()` / `client_tool()` / `resolve_client_tool_name()` 作为唯一对外汇合点，复用 `agent_runtime::tools::{ToolName, ToolNameAllocator}`，并保持「先按内部 id 排序」的分配顺序，冲突（`sample.echo` 与 `sample_echo`）才会可复现且与 ACP 同名；`tools/call` 同时接受净化名与内部 id。对外暴露工具时不要直接读 `tools()`。
- **验证方式**：协议层用例断言 `tools/list` 返回的每个名字都落在 `[A-Za-z0-9_-]` 内、且用净化名能成功执行 `tools/call`；单元用例覆盖 `sample.echo` / `sample_echo` 的冲突消解、对照表排序与双向解析；带点的内部 id 调用保持可用。
- **适用范围**：`crates/public_mcp/src/tools/registry.rs`、`crates/public_mcp/src/protocol.rs`、`crates/agent_runtime/src/tools/spec.rs`、`crates/public_mcp/src/tools/agent_runtime_adapter.rs`。

- **标题**：macOS 自定义标题栏中的可拖元素必须由应用显式接管标题栏拖动
- **触发信号**：透明标题栏或 tab 栏中，按钮、输入框或 tab 的拖动被解释为窗口移动；为了规避问题出现 `allow_tab_drag = !is_macos` 一类平台禁用逻辑。
- **根因 / 约束**：GPUI 的 `stop_propagation()` 和 `prevent_default()` 只影响 GPUI 事件传播，不能阻止 AppKit 把透明标题栏视为系统 window-move region。把 `NSWindow.isMovable` 设为 false 虽能规避抢事件，但会禁用 macOS Window 菜单的平铺与窗口管理快捷键。
- **正确做法**：使用包含 Zed/GPUI #60620 的提交或更新版本，主窗口保持 `is_movable: true` 并设置 `app_owns_titlebar_drag: true`；空白标题栏通过 `Window::start_window_move()` 显式拖窗，可交互子元素在 GPUI 层阻止冒泡并保留自身 `on_drag`。不要用 macOS 条件整体禁用 tab drag。
- **验证方式**：结构测试保证不存在 `allow_tab_drag = !is_macos` 且窗口启用 `app_owns_titlebar_drag`；macOS 手工验证空白区拖窗、tab 排序、终端 tab 拖动分屏、标题栏按钮点击和 Window 菜单 tiling 均可用。
- **适用范围**：`crates/navop_app/src/main.rs`、`crates/core/src/tab_container.rs`，以及任何放在 macOS 透明自定义标题栏内的可点击、可选择或可拖拽 GPUI 元素。

- **标题**：GPUI 拖放解析源 Entity 时必须在 `read` 前排除当前更新 Entity
- **触发信号**：拖动 tab、pane 或其他实体到自身内容区时出现 `cannot read <Entity> while it is already being updated`，macOS 上随后因 panic 穿过原生回调边界触发 `SIGABRT`。
- **根因 / 约束**：`Context<T>` 回调已经持有当前 `Entity<T>` 的可变更新权限；若源解析先 downcast 得到同一个 entity，再调用 `read(cx)` 检查其状态，就会形成 update 中读取自身的重入。事后比较源/目标是否相同已经太晚。
- **正确做法**：源解析函数显式接收目标 entity handle；downcast 后先只比较 `Entity`/`EntityId`，相同立即返回，确认是外部 entity 后才允许 `read(cx)`。不要通过捕获 panic 或延迟通知掩盖重入。
- **验证方式**：补 contract 测试保证同实体 guard 在首次 `read(cx)` 之前；手工把当前 tab 拖回自己的内容区，确认无 drop overlay、无 panic，再验证拖到另一个 workspace 仍可正常转移。
- **适用范围**：`crates/terminal_view/src/workspace/tab_drag.rs`，以及所有从 GPUI drag payload、AnyView downcast 或 registry handle 解析实体并读取状态的事件回调。

- **标题**：Redis String 读取链路必须保留原始字节，不能默认按 UTF-8 解码
- **触发信号**：查看 Java 序列化、Protobuf、MessagePack、压缩内容等 Redis String 值时出现 `Cannot convert from UTF-8`，或为了消除错误而考虑使用 `String::from_utf8_lossy`。
- **根因 / 约束**：Redis 的 String/Bulk String 是二进制安全字节串，不保证 UTF-8；`query_async::<String>` / `Option<String>` 会在 redis-rs 转换层提前失败，而 lossy 转换会丢失原始字节并可能在保存时破坏数据。
- **正确做法**：值详情读取使用 `Vec<u8>` 保留原始内容；合法 UTF-8 继续按文本展示和编辑，非法 UTF-8 使用转义 Raw、Hex 或 Binary 展示，并在没有字节安全编辑/写回 contract 时保持只读。原始命令结果同样应映射为显式 Binary 类型。
- **验证方式**：用 Java 序列化头 `AC ED 00 05` 覆盖连接层原始字节保留、Raw/Hex/Binary 格式化和非 UTF-8 只读保护；同时验证普通中文/JSON 文本仍可正常显示编辑。
- **适用范围**：`crates/redis_view/src/connection.rs`、`key_value_view.rs`、`types.rs`，以及 Redis String、集合成员、Hash/Stream 字段等所有可能承载二进制 bulk string 的读取链路。

- **标题**：过滤树的自动展开必须与用户显式折叠分开建模
- **触发信号**：输入搜索词后匹配路径会自动展开，但点击展开箭头无法收起，或收起后下一次重建扁平列表又立即展开。
- **根因 / 约束**：搜索态通常需要派生“自动展开匹配路径”的可见性；若遍历逻辑在搜索时无条件忽略普通展开集合，就无法区分“尚未手动操作”和“用户明确要求折叠”。单一 `expanded_nodes` 集合不足以表达这两个来源。
- **正确做法**：保留普通 `expanded_nodes` 作为搜索结束后的持久状态，并增加仅在当前搜索词下有效的显式折叠 override；渲染箭头、点击切换和子树遍历统一读取同一个 effective expansion contract。搜索词变化时清空 override，用户在搜索中展开/折叠时同步更新普通状态以决定退出搜索后的结果。
- **验证方式**：纯 contract 覆盖搜索自动展开、显式折叠优先、非搜索态遵循普通展开状态；真实树测试确认搜索中箭头可反复收起/展开，修改搜索词后重新自动展示匹配路径，清空搜索后保留用户最后的普通展开选择。
- **适用范围**：`crates/redis_view/src/redis_tree_view.rs`，以及数据库树、文件树、资源树等同时支持过滤和层级展开的 GPUI 树视图。

- **标题**：provider 自动重连必须先取新 activation lease 再释放旧 lease，判活依据是 generation 而不是事件类型
- **触发信号**：provider 进程崩溃、宿主 supervisor 自动重启后，已打开的扩展连接 tab（Docker 这类 headless 原生工作台）一直停在 `Connecting` 或持续报错；或接上自动重连后 provider 被反复重启，或 tab 在重启窗口内反复重建连接。
- **根因 / 约束**：`ActivationManager` 的 activation 是引用计数租约（`runtime.activations: BTreeSet<activation_id>`），而 supervisor 重启只替换 `session`、推进 `start_generation`，不会动租约集合。若先 `deactivate_activation(旧 handle)` 再 `activate_runtime`，当旧 handle 恰好是最后一个租约时会立刻拆除 runtime、shutdown 刚重启好的 session；两次异步任务并发时顺序不确定，因此“激活新 lease → 关闭旧 session → 释放旧 lease”必须放在同一个 Tokio 任务里顺序执行。另外 `RuntimeMonitorEvent` 只带 runtime id 时无法区分“瞬时 Degraded / 仍在退避的 Restarting”与“已换进程”，必须比对 `service.runtime_generation()` 与 activation 记录的 generation。
- **正确做法**：宿主监视桥接转发完整 `RuntimeMonitorEvent`（不要降级成 `String`）。tab 侧把“事件 → 动作”抽成纯决策函数（`Ignore`/`Fail`/`Reconnect`）：仅当 generation 推进时重连；generation 未变且 `session_closed && state ∈ {Failed, CrashLoop}` 才判为不可自愈并置 `Failed`；`RuntimeRemoved` 或宿主已无该 runtime 直接 `Failed`；已 `closing`、未连接（`Connecting`/`Failed`）或事件属于其他 runtime 一律忽略。shell view 侧只做失效、不做自动重连（重建 `LoadedShellView`/`ShellMountSession` 风险更高）。
- **验证方式**：`cargo test -p universal-plugins --features universal-plugins/shell-plugins`（纯决策 contract 覆盖瞬时抖动、generation 推进、CrashLoop/`RuntimeRemoved`、`closing` 短路、其他 runtime），`cargo clippy -p universal-plugins --features universal-plugins/shell-plugins --all-targets`，`cargo check -p navop_app --features navop_app/shell-plugins`。注意 monitor bridge 在测试构建下被 `cfg(not(test))` 移除，`runtime_changed` 及其私有辅助方法需要 `#[cfg_attr(test, allow(dead_code))]`。
- **适用范围**：`crates/universal-plugins/src/extension_connection_tab.rs`、`crates/universal-plugins/src/shell_plugin_tab.rs`、`crates/universal-plugins/src/shell_plugin_host/monitor.rs`、`crates/extension-plugin-adapter/src/activation.rs`（restart/generation 语义与日志），以及任何“进程重启后自动恢复已挂载资源”的链路。

- **标题**：旧 SSH 服务器的 DH 协商失败通常是超出 russh gex 位宽下限而非缺少算法
- **触发信号**：legacy 兼容算法已开启且 `No common Key/Mac algorithm` 已消失，但连接仍失败；日志出现 `russh::client::kex: DH prime size (2048 bits) not within requested range` 或 `(1024 bits) not within requested range` 后跟 `Key exchange init failed`。用 `ssh -o KexAlgorithms=xxx` 探测可拿到服务器真实 offer 列表。
- **根因 / 约束**：russh `GexParams` 默认 `min_group_size=3072`，客户端配置校验也强制不低于 2048。2048 位组（老 Cisco/网管）可用 `GexParams::new(2048, 2048, 8192)` 放行；但更旧设备只提供 1024 位组时，GEX 路径无论如何都过不了 2048 下限。这类设备通常除 `group-exchange-sha1` 外还声明**固定组** `diffie-hellman-group1-sha1`（固定 1024 位组不走 GEX 范围校验），而 russh 客户端按自身列表顺序选 kex，一旦 `DH_GEX_SHA1` 排在 `DH_G1_SHA1` 前就会优先走进 GEX 死路。`Key exchange init failed` 是 `Error::KexInit` 而非 `NoCommonAlgo`，`add_legacy_algorithm_hint` 不会附加提示。
- **正确做法**：在 `build_russh_client_config` 内按 `allow_legacy_algorithms` 选 `gex`：legacy 用 `client::GexParams::new(2048, 2048, 8192)`，现代路径保持默认；同时把 legacy KEX 顺序固定为现代组 → `DH_G14_SHA1` → `DH_G1_SHA1` → `DH_GEX_SHA1`，让 1024 位设备优先走固定 group1 路径，GEX 只作为最后回退。用具名常量避免魔法数字；真实 offer 探测 `ssh -o BatchMode=yes -o PreferredAuthentications=none -o KexAlgorithms=...` 区分“无共同算法”与“只有 1024 位组”。
- **验证方式**：`cargo check -p ssh`、`cargo test -p ssh`（覆盖 gex 参数开/关、固定 group1 排在 group-exchange 前、以及 fake server 只声明 `DH_GEX_SHA1 + DH_G1_SHA1` 且 `lookup_dh_gex_group` 固定返回 `DH_GROUP1` 时 legacy 开启连接成功、关闭时报 `No common Kex algorithm`）、`cargo clippy -p ssh --all-targets` 无新增警告；再用真机 DMG 分别连接 2048 位组与 1024 位组设备确认 `Key exchange init failed` 消失。
- **适用范围**：`crates/ssh/src/ssh.rs::build_russh_client_config` / `legacy_gex_params` / `build_client_preferred_algorithms_with_legacy`，以及任何直接构造 `russh::client::Config` 的 legacy 兼容链路。

- **标题**：GPUI deferred 输入面板不要挂在会频繁重绘的业务 View 子树中
- **触发信号**：Windows 上 Popover/List 搜索框输入时闪烁、字符无法持续输入或 IME/焦点丢失；日志或测试显示列表 `cx.notify()` 会让承载 trigger 的整棵业务 View 进入重绘。
- **根因 / 约束**：GPUI 的脏标记沿 dispatch tree 祖先链传播；若 deferred/anchored overlay 的 `ListState` 与输入框仍是树行或大型业务 View 的后代，按键通知会重建该业务子树及 overlay。仅稳定 element id、受控 open 或对业务 View 使用 `Entity::cached(...)` 不能建立可靠失效边界，缓存还可能冻结动态内容。
- **正确做法**：把面板状态提取为独立 `Entity`，由更稳定的页面宿主作为业务 View 的 sibling 渲染；业务行只保留 trigger、静默锚点同步和 `WeakEntity` 调用。面板自己管理 deferred 注册、backdrop、Escape、焦点恢复和连接清理；筛选 `ListState::notify()` 不得直接通知业务树。
- **验证方式**：真实 GPUI 测试必须通过 `Root` 承载输入组件，覆盖搜索后面板保持打开、过滤结果更新、连接切换和 deferred 注册成对；结构 contract 保证行内不存在 `Popover`/`ListState` 状态且宿主 sibling 接线存在。不要把 sibling 的共同父级 render 次数误当成业务 View 自身被标脏；关键边界是输入状态不再处于业务 View 的 dispatch 子树中。
- **适用范围**：`crates/db_view` 数据库树筛选，以及任何位于虚拟列表、树行或大型动态 View 中的 GPUI deferred 搜索/输入面板。

- **标题**：MySQL 结果 collation 63 不等于字段一定是二进制
- **触发信号**：数据库名、表名、字符集、排序规则等文本同时显示为 `0x...`；MySQL 列包的 `character_set()` 为 63，或会话 `@@character_set_results` 为 `binary`。
- **根因 / 约束**：MySQL 列包中的 `character_set` 实际是 collation id。63 既用于 `BINARY` / `VARBINARY` / `BLOB`，也用于 `character_set_results=binary` 下未转换的文本结果；`BINARY_FLAG` 还可能出现在 `VARCHAR/TEXT ... BINARY` 上，因此任意 SQL 结果仅靠 type、flag、id 或“字节看起来像 UTF-8”都不能无歧义恢复源字段语义与编码。
- **正确做法**：内置 MySQL 连接认证完成后显式设置 `character_set_results`，默认按服务器版本使用 `utf8mb4` 或旧版 `utf8`，但不要无配置时用 `SET NAMES` 改变 `collation_connection`；用户显式配置 charset/collation 时才执行 `SET NAMES ... [COLLATE ...]`。真实二进制按协议元数据保留 exact-byte sidecar；仍为 collation 63 的模糊结果不得猜编码，直接表查询交给 authoritative schema normalization 将 TEXT 与 BLOB 纠偏。
- **验证方式**：单测覆盖默认/旧版/显式 charset 初始化命令、63 的模糊结果保留字节、普通 UTF-8/GBK 结果解码及 BINARY/VARBINARY/BLOB sidecar；真实 MySQL 测试检查连接后的 `@@character_set_results` 非 binary，并覆盖 `SET character_set_results=binary` 下模糊文本保持无损、三类二进制列精确字节不变。
- **适用范围**：`crates/db/src/mysql/connection.rs`、`query_result_normalization.rs`、MySQL 元数据查询、SQL 结果表格及导入导出/比较链路。

- **标题**：Go IPC 扩展不得按 Go 运行时类型判定 MySQL 协议文本/二进制
- **触发信号**：OceanBase MySQL 模式等 IPC 扩展里，`VARCHAR/TEXT/DECIMAL/DATETIME/JSON` 查询结果全部显示为 `0x...` 二进制，而内置 MySQL 正常。
- **根因 / 约束**：go-sql-driver/mysql / obconnector-go 把 MySQL 协议的所有字符串家族列扫描为 `[]byte`；共享 `toCell` 若只看 Go 类型，会把全部文本编码成 `CellValue::Bytes`。驱动层 `ColumnTypeDatabaseTypeName()` 已按列 charset 区分 `TEXT/CHAR/VARCHAR` 与 `BLOB/BINARY/VARBINARY`，列声明类型才是权威。
- **正确做法**：`query/start` 保存每列 `typeKind` 到 `cursorState`，`cursor/fetch` 时 `toCellForKind` 按声明 kind 编码 `[]byte`：text 家族（含 uuid/xml/interval 映射）→ text，decimal/date/time/datetime → 对应文本 kind，json → 解析失败回退 text；binary/unknown 及非 UTF-8 字节一律保留无损 base64 `bytes`（JSON wire 会把非法 UTF-8 替换成 U+FFFD，必须回退而不是强转 string）。移除按内容猜测 JSON 的嗅探，避免内容恰为合法 JSON 的真二进制被误标。
- **验证方式**：`go vet ./internal/... && go test ./internal/...`；用 `streamingRows` fake driver（可注入 typeNames）覆盖 VARCHAR/DECIMAL/DATETIME/JSON/VARBINARY/BLOB、非 UTF-8 文本、非法 JSON、NULL、UUID；`bash scripts/install-local-drivers.sh oceanbase` 本地安装后连接 OceanBase MySQL 租户验证文本列显示。
- **适用范围**：`navop-extensions/internal/dbipc/{query,server}.go` 及所有共享 dbipc 的 Go IPC 驱动（oceanbase/dm/kingbase/oracle-go 等）。

- **标题**：终端标准控制键不得被无上下文的全局快捷键占用
- **触发信号**：`Ctrl+D`、`Ctrl+W` 等按键的终端编码测试正常，但真实终端没有收到 EOT、删词等控制字符，或按键触发了关闭窗口等应用 action。
- **根因 / 约束**：GPUI 的无上下文全局 `KeyBinding` 可能在终端 `on_key_down` 前分派 action；即使终端键码转换和 PTY 写入正确，冲突按键仍不会到达终端。`Ctrl+D`、`Ctrl+W`、`Ctrl+C`、`Ctrl+Z` 等是 shell/TTY 标准控制键，不适合作为终端聚焦时仍生效的全局默认快捷键。
- **正确做法**：窗口、页签和面板 action 优先使用不与终端控制字符冲突的组合，或绑定到排除 `TerminalView` 的明确 key context；运行时默认值、设置页展示和可刷新绑定必须使用同一默认来源。
- **验证方式**：回归测试同时断言全局默认绑定不包含目标控制键、设置页元数据与运行时一致，并运行 `terminal_view` 键码测试确认目标按键仍编码为预期控制字节。
- **适用范围**：`crates/navop_app/src/navop_app.rs`、`crates/navop_app/src/setting_tab.rs`、`crates/terminal_view/src/view/keybindings.rs` 与所有无 context 的 GPUI 全局快捷键。

- **标题**：GPUI `Keystroke.key` 是键帽字符不是输入文本，凭据捕获必须用 `key_char`
- **触发信号**：SSH/Telnet 连接时手动敲击输入密码一直提示认证失败，粘贴同样密码却正常；密码含大小写与特殊字符（issue #147）。
- **根因 / 约束**：GPUI `Keystroke.key` 是不含 Shift 效果的键帽字符（macOS/Windows 上 shift+a 的 `key` 均为小写 `"a"`，shift 保留在 modifiers 里；shift+2 等平台才换算为 `"@"`），`key_char` 才是应用修饰键后的实际输入字符。凭据捕获的 keydown 分支曾把 `key` 当文本追加，且消费按键后 `prevent_default()` 阻断平台文本系统（insertText→commit_text），使错误字符成为唯一来源：大写被输成小写。
- **正确做法**：keydown 里把按键当“文本输入”使用时（密码/MFA/内联捕获缓冲），优先取 `keystroke.key_char`，为空再回退 `key`；只当“命令键”匹配（enter/backspace/escape/快捷键）时才用 `key`。粘贴与 IME 提交天然带原文，无需处理。
- **验证方式**：`cargo test -p terminal_view credential_capture`（覆盖 shift 字母/数字符号/无 key_char 回退、敲击与粘贴结果一致）；结构 contract 断言捕获分支使用 `keystroke_capture_text(&event.keystroke)` 且被消费按键仍 prevent_default。
- **适用范围**：`crates/terminal_view/src/view/{terminal_events,credential_capture}.rs`，以及任何把 `KeyDownEvent` 直接转成文本缓冲的 GPUI 组件（搜索框、内联输入、自绘表单）。

- **标题**：SFTP 大文件上传要同时配置写窗口、请求超时与单次远端同步
- **触发信号**：500 MB 级上传在临时文件写完后报 `Timeout`，错误集中于 remote flush/fsync；小文件稳定，或上传吞吐受 RTT 明显限制。
- **根因 / 约束**：`russh-sftp` 高层 `File` 已通过 `max_concurrent_writes` 流水线发送 WRITE；默认只有 8 个并发写与 10 秒请求超时。`AsyncWrite::flush` 会等待全部 WRITE 确认，并在服务器支持时执行 `fsync@openssh.com`，其后再次调用 `sync_all` 会重复 fsync。
- **正确做法**：上传会话保留 256 KiB 包上限，将并发写窗口设为 64（最多约 16 MiB 在途），请求超时与 SSH inactivity timeout 对齐为 300 秒；完成阶段只调用一次 `flush`，随后校验远端大小并关闭句柄。瞬态 Timeout/断连只自动重试一次，权限、认证、空间不足等永久错误不重试。
- **验证方式**：配置 contract 断言 64 × 256 KiB 与 300 秒；重试测试覆盖成功重试、永久错误、最多一次和退避期间取消；运行 `cargo test -p sftp -p sftp_transfer`，并在真实 SFTP 上批量上传 500 MB 级文件观察吞吐与 finalize 阶段。
- **适用范围**：`crates/sftp/src/russh_impl.rs`、`crates/sftp_transfer/src/operation.rs` 及所有后台 SFTP 上传入口。

- **标题**：SFTP `READDIR` 名称是不可信输入，下载前必须校验单层组件并检查本地符号链接
- **触发信号**：恶意或异常服务端返回 `../outside.txt`、`..\outside.txt`、绝对路径或盘符路径，目录下载把文件写到用户选择目录外；或所选目录内预置符号链接后递归下载穿透。
- **根因 / 约束**：`russh-sftp` 3.0.1 只过滤精确的 `.`/`..`，其余 `filename` 原样进入 `DirEntry`。旧下载逻辑用 `strip_prefix`、`trim_start_matches('/')` 和 `Path::join` 构造本地路径，既不做路径规范化，也不检查最终 containment；GUI 冲突检查只覆盖顶层条目。
- **正确做法**：在 `sftp` crate 统一用 `is_valid_remote_entry_name` 校验服务器名称：非空、非 `.`/`..`、拒绝 `/`、`\`、NUL，并要求目标平台解析后恰好一个 `Component::Normal`，遇到非法名称失败关闭。递归下载再按 `/` 校验每个相对组件；本地根目录 canonicalize，逐级 `create_dir`，拒绝符号链接，canonicalize 后必须仍 `starts_with(root)`。直接下载也通过 `safe_local_download_path` 复用同一名称校验。
- **验证方式**：fake SFTP `READDIR` 返回 `../outside.txt`，断言下载失败且目录外 sentinel 不变；覆盖绝对路径、反斜杠、根目录正常下载和符号链接逃逸；运行 `cargo test -p sftp -p ftp -p sftp_view`。
- **适用范围**：`crates/sftp/src/{lib,russh_impl}.rs`、`crates/sftp_view/src/lib.rs`、`crates/terminal_view/src/sidebar/file_manager_panel.rs`、`crates/ftp/src/listing.rs`，以及所有从远程目录项构造本地路径的下载入口。

- **标题**：批量上传冲突要逐项决策，Apply all 只作用于同类且策略必须绑定到单项
- **触发信号**：同一批文件/目录存在多个重名项，需要逐个选择跳过、保留两者、合并或覆盖，并允许把当前决定应用到后续同类冲突。
- **根因 / 约束**：文件与目录支持的策略不同；若只保存最后一次选择并在末尾批量应用，前面目录的 Merge/Replace 决策会被覆盖，可能误删远端独有内容。重连期间旧弹窗的目录快照也不能继续提交到新连接。
- **正确做法**：使用有序冲突解析器保留原始顺序；Apply all 按 `is_dir` 区分同类；每个目录在决策时记录自己的 `DirectoryConflictPolicy`，全部冲突完成后再统一入队；Keep Both 以“远端现有名称 + 本批全部名称 + 已生成名称”分配唯一名；提交前校验连接 generation。
- **验证方式**：覆盖逐项顺序、Apply all 仅处理同类、两个目录依次选择 Overwrite/ Merge 后仍分别为 Replace/Merge、Keep Both 唯一命名；运行 `sftp_transfer`、`sftp_view`、`terminal_view` 相关测试和 `cargo check -p navop_app`。
- **适用范围**：`crates/sftp_transfer/src/conflict.rs`、`crates/sftp_view`、`crates/terminal_view/src/sidebar/file_manager_panel.rs`。

- **标题**：迁移后的 GPUI Dialog 配置按钮属性前必须显式启用默认 footer
- **触发信号**：Dialog 标题和内容正常显示，但确认、取消按钮全部消失；代码仍有 `.button_props(...)` 与 `.on_ok(...)`。
- **根因 / 约束**：新版 `gpui-component` 的 `Dialog::new()` 默认 `default_footer = false`；`.button_props(...)` 只配置按钮文案和样式，不再创建 footer。自定义 `.footer(...)` 不受此规则影响。
- **正确做法**：需要确认和取消按钮的 builder 在 `.button_props(...)` 前调用 `.confirm()`；只有一个确认按钮的提示调用 `.alert()`；多动作弹窗继续使用自定义 `.footer(...)`。
- **验证方式**：运行 `cargo test -p one-ui --test dialog_footer_contract`，保证所有实际 Dialog builder 的 `.button_props(...)` 前都存在 `.confirm()` 或 `.alert()`；再运行受影响 crate 测试与 `cargo check -p navop_app`。
- **适用范围**：全仓所有使用 `gpui_component::dialog::Dialog` / `AlertDialog` 的页面、编辑器和确认操作。

- **标题**：嵌入自定义配色容器的 Markdown 不要依赖兼容层 `TextViewStyle` 覆盖语义色
- **触发信号**：外层容器已经设置正确的前景色和背景色，但 `TextView::markdown` 的正文、引用或链接仍接近背景，尤其发生在终端主题与应用主题不一致时。
- **根因 / 约束**：`gpui_component::text::TextView` 兼容层会把局部样式叠加到全局组件主题，并且其 `TextViewStyle` 主要暴露代码块和表格 refinement；底层 TextView 会主动设置全局主题前景色，所以外层 `.text_color(...)` 无法覆盖正文、链接、选区等完整语义调色板。
- **正确做法**：需要独立调色板的富文本使用 `gpui_base::TextView` 和完整的 `gpui_base::TextViewStyle`，显式设置 foreground、muted foreground、link、selection、code background、border 与 light/dark 模式；同时保留代码块/表格圆角和全局 syntax highlighter fallback。
- **验证方式**：样式 contract 断言完整语义色映射；终端主题测试覆盖所有内置调色板与背景的基础明度差；运行 `cargo test -p ai_chat_view`、终端主题测试和 `cargo check -p navop_app`。
- **适用范围**：`crates/ai_chat_view`，以及终端、远程桌面、编辑器等在应用全局主题之外渲染 Markdown/HTML 的嵌入式面板。

- **标题**：把 main 里互相依赖的插件 UI 模块迁入 crate 必须整簇搬移并下沉 app 级 Global
- **触发信号**：想把 `crates/navop_app/src/shell_plugin_host` + `shell_plugin_tab` 之类“插件机制”抽出到新 crate，却发现 host 依赖 `UniversalPluginService`、`GlobalTabContainer`、headless `ExtensionConnectionTab` 等仍在 main 里的符号，而 Rust 库 crate 无法 `use main`（bin）。
- **根因 / 约束**：迁移对象只要引用了任何仍留在 main 的类型，就必须把它们一起搬出或先下沉到 crate，否则必然双向依赖。`shell_plugc`…具体到 Navop：`shell_plugin_host/shell_plugin_tab/universal_plugins/extension_connection_tab/extension_connection_form` 是一整簇互相 `crate::` 引用的单元，`cx.global::<GlobalTabContainer>()` 这类 app 级 tab 打开入口是所有 UI 共同的硬依赖，只能把 `GlobalTabContainer`（仅 `Entity<TabContainer>` 包装）下沉到 `one_core::tab_container`，不能反向注入。
- **正确做法**：整簇 5 个模块一次搬入新 crate（`crates/universal-plugins`），功能开关用 crate 自带 `shell-plugins` optional dep feature 表达（`navop_app` 的 `shell-plugins` 改为 `["universal-plugins/shell-plugins"]`）。该 feature 自 2026-09-15 起列入 `navop_app` 的 `default`，所以默认构建就带 Shell 页；`crates/universal-plugins` 自身仍保持 `default = []`（给它也设 default 反而会让 `navop_app --no-default-features` 漏进 Shell 页，因为该开关只能关掉当前被选中包的 default）。feature off 时 crate 内这簇为空。搬移时把 `pub(crate)`→`pub` 只改 `navop_app` 真实消费的边界（global 类型、load/service/open_connection/resource_connection/register_headless_tab 与 `ConnectionShellOpen` 字段），簇内引用 `crate::` 路径在新 crate 里解析位置不变，多数文件零改动。`navop_app` 侧只改 import 路径。
- **验证方式**：双态验证默认构建 `cargo check -p navop_app`（含 shell-plugins）与关闭态 `cargo check -p navop_app --no-default-features --features wasm-components,windows-native-rdp`，各带 `--tests`；`cargo clippy -p universal-plugins --features shell-plugins --all-targets`；`cargo test -p universal-plugins --features shell-plugins`。改共享契约（如 `BindingContext` 加字段）后两态都要跑：漏编发生在关闭态一侧（feature 未开时整个 `shell_plugin_host` 不参与编译），只跑默认构建会漏掉它。（注意 `navop_app` 的默认集自 2026-09-22 起不含 `embedded-webview`，它已改为全平台 opt-in，原因见 `crates/navop_app/Cargo.toml`。）
- **适用范围**：`crates/universal-plugins`、`crates/navop_app/src/{home_strategy,home_tab/connection_forms,new_connection/form_page,navop_app,file_open,extension_update,home/home_tabs}`、`crates/core/src/tab_container.rs`，以及任何计划从 main 抽 UI 逻辑到新 crate 的后续重构。

- **标题**：View 内联渲染自己的引用方会造成 GPUI 实体租约重入 panic
- **触发信号**：运行时在 `entity_map.rs` 报 `cannot read X while it is already being updated`，场景为 A::render 中直接 `b.update(cx, |b, cx| b.render_something(cx))`，且该路径内部再 `this.a.read(cx)` / `this.a.update(cx)`。
- **根因 / 约束**：GPUI 渲染 View 时持有其实体租约；同一帧渲染路径中任何代码再 read/update 该实体即 panic。把整段子视图手动塞回某个方法，等于把对方的 render 搬进了自己的租约。
- **正确做法**：需要渲染“会反向读取当前实体”的子视图时，把子视图作为实体子节点渲染（`view.clone()` 作 child / AnyView），子视图在自己的 `Render::render` 租约里读取父实体；模式切换用显式字段（如 `home_embedded`）控制子视图输出。事件回调里的 read/update 不受此约束。
- **验证方式**：结构 contract 断言宿主 render 只引用实体不内联调用其 render 方法（含 `set_*` 模式同步），真实窗口切换布局确认不再 panic。
- **适用范围**：`crates/navop_app/src/home_tab/content.rs`（HomePage 嵌入 persistent_connection_sidebar Tree）、任何 View 互相持有 Entity 并嵌入渲染的场景。

- **标题**：延迟打开标签时不能重新租用即将失活的 View
- **触发信号**：从主页新建本地终端时，虽然用了 `window.defer`，仍报 `cannot update HomePage while it is already being updated`。
- **根因 / 约束**：`add_and_activate_tab_with_focus` 同步调用旧标签的 `on_deactivate`，其动态派发会执行旧 View 的 `Entity::update`；若 defer 内又包一层 `home.update`，主页仍被租用。`cx.defer_in` 同样会重新租用当前 View，不能替代这个边界。
- **正确做法**：在原更新内准备配置、标签编号和目标容器；使用 `window.defer`，在回调的 `App` 上创建新 View 并更新标签容器，不再更新原 View。保留焦点和标签生命周期回调，不通过吞 panic 绕过。
- **验证方式**：运行 `home_tab::tests::local_terminal` 结构契约和 `cargo check -p navop`；真实窗口回归从活动主页通过快捷键、按钮和自定义 profile 打开本地终端。
- **适用范围**：`crates/navop_app/src/home/home_tabs.rs::add_local_terminal_tab`，以及任何从当前标签 View 发起的同步标签切换。

- **标题**：主页批量选择状态由 HomePage 持有，三布局共享；嵌入树不再有自带搜索框
- **触发信号**：给主页卡片/列表/树加批量操作时发现入口缺失或状态分叉；或主页 Tree 布局同时出现工具栏大搜索框和树内“搜索连接或分组”两个搜索框。
- **根因 / 约束**：树原本把 `ConnectionSelection` 与 `selected_filter`/树内搜索框留在 `PersistentConnectionSidebar`，嵌入主页时树头部被隐藏，批量入口随之消失，树内搜索框又与主页工具栏重复。
- **正确做法**：`ConnectionSelection` 及 `set_batch_mode` / `select_connection_in_batch` / `visible_manageable_connection_ids` 位于 `home_tab/connection_selection.rs`，侧栏树经 `home_page` 读写同一状态；卡片/列表批量条由 `home_tab/batch_bar.rs` 渲染，Tree 布局的批量条仍由侧栏树内渲染。树入口仅在 `!home_embedded` 时渲染 `render_tree_search`，嵌入时 `tree_rows` 直接读 `home.search_query` 与 `home.selected_filter`。数据加载完成后调用 `prune_connection_selection` 裁剪失效选择。
- **验证方式**：`cargo test -p navop_app`（home_tab::connection_selection 单元测试、batch_bar/batch_toolbar 契约、`embedded_tree_reuses_home_search_and_filter_without_own_search_box`、`home_batch_mode_is_shared_across_card_list_and_tree_layouts`）。
- **适用范围**：`crates/navop_app/src/home_tab/{connection_selection,batch_bar,toolbar,home_layout,connection_card,connection_list,data}.rs`、`crates/navop_app/src/persistent_connection_sidebar/{selection,batch_toolbar,rows,tree,mod}.rs`。

- **标题**：后台任务入口图标等应用级自定义 SVG 通过 AssetSource 内嵌并按路径引用
- **触发信号**：需要替换 tabs 栏后台任务入口等 `IconName` 覆盖不了的图标；`gpui-component` 的 `IconName` 由其 assets 宏生成，本仓库无法添加变体。
- **正确做法**：SVG 放入 `resources/icons/`，路径常量定义在 `one_core::storage`（如 `NAVOP_BACKGROUND_TASK_ICON`），`main::navop_brand_icon` 以 `include_bytes!` 注册；使用处 `Icon::default().path(常量)`。`Button::icon` / `Toggle::icon` 接受 `impl Into<Icon>`，可直接传 `Icon`。
- **验证方式**：`cargo test -p one-core background_task`（入口与徽标契约）+ `cargo check -p navop_app`。
- **适用范围**：`crates/core/src/background_task_panel.rs`、`crates/navop_app/src/main.rs`、`crates/core/src/storage/models.rs`、`resources/icons/`。

- **标题**：原生资源工作台渲染必须走 gpui-component 设计系统，禁止手搓 div 表 + 硬编码色值
- **触发信号**：手写 `div().bg(rgb(0x...))` 拼表格 / 卡片 / 工具栏，界面与主题（Navop Light/Dark）不一致、无斑马纹、无 hover、无列宽拖拽、状态用裸文字；被要求“写出好看的界面”。
- **根因 / 约束**：`gpui-component`（工作区既有依赖）已提供 `DataTable`/`TableDelegate`、`Tag`、`Button`、`Spinner`、`Icon` 及完整的 `ActiveTheme` 主题令牌（`background`/`foreground`/`border`/`sidebar*`/`table*`/`list_hover`/`radius*`/`mono_font_family` 等）。硬编码 `gpui::rgb(...)` 会绕过主题切换，且丢失组件自带的交互与可访问性。托盘/工作台类“公共页面”必须用 Rust 原生 + 该设计系统渲染；仅服务特定扩展的页面（如容器日志）才用 gpui-shell。
- **正确做法**：集合类数据用 `TableState::new(delegate, window, cx).row_selectable(false).col_selectable(false).col_movable(false).sortable(true)` + `DataTable::new(&state).stripe(true).bordered(false).scrollbar_visible(true,true).with_size(Size::Small)`；委托实现 `TableDelegate`（`columns_count/rows_count/column/render_th/render_tr/render_td/perform_sort/render_empty/loading`）。列样式由 manifest `style` 字段驱动（badge/mono/muted）。状态/徽标用 `Tag`（`Tag::success/danger/warning/secondary` + 描边圆点），操作按钮用 `Button::new(id).with_size(Size::XSmall).ghost()/...icon(...).tooltip(...).loading(...)`，加载用 `Spinner`，图标用 `IconName`。颜色一律取 `cx.theme()`，禁止字面量。工具链细节：`font_medium`/`font_semibold` 需 `StyledExt`、`opacity` 需 `ColorExt`、`Stateful` 上的 `on_click` 需 `StatefulInteractiveElement`、`cx.new` 需 `AppContext`；`DataTable` 的 `loading_view` 优先生效（`loading()` 为真即显示骨架，即使行数为 0），`empty_view` 仅在 `rows_count==0 && !loading` 时渲染——为避免行操作时骨架闪烁，缓存重建条件应为 `!loading && revision changed`。
- **验证方式**：`cargo check -p resource_view`、`cargo check -p navop_app --features navop_app/shell-plugins`；启动 app 肉眼核对浅/深色主题下的表头、斑马纹、hover、状态徽标、按钮 loading 与空/加载态。
- **适用范围**：`crates/resource_view/src/{lib.rs,collection_table.rs}`、`navop-extensions/extensions/composite/*/extension.json` 的列 `style` 定义，以及任何用 Rust 原生渲染资源工作台/管理页面的场景。

- **标题**：GPUI 纯布局 / 拖拽交互回归用 `debug_selector` + `debug_bounds` + `simulate_mouse_*` 在测试内断言，不靠肉眼
- **触发信号**：改了表头、列宽、滚动容器这类纯布局代码，无法用返回值和状态断言覆盖；担心“列被压缩”“宽容器下表格留空白”“分隔条拖不动”这类回归只能靠启动 GUI 肉眼确认。
- **根因 / 约束**：gpui 的 `debug_selector(|| "id".to_string())`（需先 `.id(...)`，非 test 构建为空实现）+ `VisualTestContext::debug_bounds("id")` 能拿到元素真实布局矩形；`VisualTestContext::simulate_window_resize(*handle, size(..))` 可改窗口尺寸（`open_window` 返回的 `WindowHandle<Root>` 需解引用成 `AnyWindowHandle`）；`simulate_mouse_down/move/up` 能驱动 `on_drag` / `on_drag_move` 的真实事件链路。坑点：这类断言极易“空跑通过”，例如窗口恰好比表格宽时，压缩类断言永远成立。
- **正确做法**：给被测容器/表头加稳定 `.id()` + `.debug_selector(...)`；用 `Bounds::centered(None, size(px(w), px(h)), cx)` 开窄窗口，断言 `scroll.size.width < 期望内容宽度`（自证前提）+ `header.size.width >= 列宽之和` + `header.right() > scroll.right()`；再 `simulate_window_resize` 到宽窗口断言 `scroll.right() == header.right()`（有空间时必须铺满）。拖拽类交互用 `simulate_mouse_down` → 至少两次 `simulate_mouse_move`（跨过拖拽起始阈值）→ `simulate_mouse_up`，并断言变化幅度（如 `width_after >= width_before + 40.0`）而非仅“变了”。写完后做一次变异验证：临时删掉生效那一行，确认测试确实转红。
- **验证方式**：`cargo test -p redis_view --lib <测试名>`（含变异验证一次），`cargo clippy -p redis_view --all-targets` 无新增告警。
- **适用范围**：`crates/redis_view/src/{key_value_view.rs,value_table_columns.rs}`，以及任何 GPUI 表格 / 滚动 / 拖拽布局改动。

- **标题**：懒加载树的搜索：本地过滤不能叠在服务端结果上，过滤态必须保留结构锚点
- **触发信号**：用户报「redis 搜不到 key」「搜索结果为空」，但服务端确实存在匹配的键；搜索时左侧树面板整个变空，连连接 / 数据库节点都消失。
- **根因 / 约束**：`crates/redis_view/src/redis_tree_view.rs` 的搜索是两层——输入时按**单个树节点名**做本地子串过滤，回车 / 搜索按钮才走服务端 SCAN。三个坑：① 本地匹配的粒度是节点名、服务端匹配的是**整键**，所以 `*we*` 命中 `flow:east:1`（`we` 跨过 `:`）这类键会被服务端返回、又被本地二次过滤藏掉；② 过滤态下 `local_search_visibility` 会把「自身与子树都不匹配」的节点全剔除，连接 / 数据库一起消失，用户看到全空面板；而键列表是按需加载且上限 `SCAN_TARGET_KEYS = 500`，「本地没命中」是常态而非异常；③ 「搜索态自动展开」（issue #9）原来挂在「本地过滤生效」上，一旦关掉本地过滤，搜索结果会折叠成不可见。
- **正确做法**：把两个状态拆开——`server_search_keyword`（最近一次交给服务端 SCAN 的关键词）与 `search_keyword`；两者相等时列表即服务端权威结果，`local_filter_keyword()` 直接返回 `None` 不做二次过滤。「自动展开」改用 `is_search_active()`（关键词非空），与「是否本地过滤」解耦。过滤态把 Connection / Database 当结构锚点无条件保留（`LocalSearchInput.is_structural`），并在「关键词非空但没有任何可见键」时区分提示「本地没匹配 → 引导回车扫描服务端」与「服务端也没匹配」。入口收敛到 `trigger_search`（回车与按钮共用，避免漂移），目标库用 `resolve_search_targets`（选中库优先，否则回退所有已连接库），避免未选中节点时回车静默无反应。
- **验证方式**：`cargo test -p redis_view`；纯函数测试覆盖 `search_filter_keyword` / `resolve_search_targets` / `local_search_visibility`，另有一个用 `set_node_children` 搭真实节点树的 gpui 测试（服务端命中跨命名空间键时可见 + 无服务端扫描记录时被隐藏的对照分支，防空跑），并跑一遍 `render` 覆盖新提示分支。改动做变异验证：分别去掉「免二次过滤」「结构锚点保留」「搜索态展开」，测试都转红。
- **适用范围**：`crates/redis_view/src/redis_tree_view.rs`，以及任何「先本地过滤已加载子集、再服务端扫描」的懒加载树（其他 tree_view 同类结构）。

- **标题**：GPUI 输入防抖：替换 `Option<Task>` 就等于取消定时器，别凭空加代次守卫；但 `emit` 是延迟 effect
- **触发信号**：要给输入框 / 编辑器做「停止输入一小段时间后再发请求」的防抖；或者视图自己依赖「事件订阅方回写的状态」做去重时出现重复请求；也适用于怀疑「drop 掉 `Task` 是否真的取消定时器」而准备额外加 generation 代次守卫时。
- **根因 / 约束**：本仓 gpui fork 里，`Task` 被 drop 后其 `cx.background_executor().timer(..)` 未到期部分**不会**再执行（已用对照测试验证：不 drop 时必然执行，drop 后不执行）。所以防抖只需「`Option<Task<()>>` 存字段 + 每次输入覆盖」，额外加的 generation 代次守卫是**死代码**（变异验证删掉它测试并不转红）。另一侧的坑更隐蔽：`Context::emit` 只是往 `pending_effects` 里塞一条 `Effect::Emit`，订阅者（如 `handle_search_keys` → `search_keys`）要等 flush 才跑，于是**订阅方回写的状态标记会滞后于 emit**；视图在 emit 之后立刻读这个标记做去重，会读到旧值。测试驱动输入用 `cx.simulate_input("we")` + `cx.executor().advance_clock(DEBOUNCE)` + `cx.run_until_parked()`；先 `cx.update(|window, cx| window.focus(&handle, cx))`，handle 用 `search_state.read(cx).focus_handle(cx)` 取（`Focusable` 的同名方法带 `cx` 参数会遮蔽零参版本）；断言事件用 `cx.subscribe(&entity, |entity, event, cx| ..)`，回调里可 `entity.update(cx, ..)`（emit 已 deferred，不会重入）。
- **正确做法**：防抖状态机 = `Option<Task<()>>` + 纯函数判定 `should_scan_after_input(keyword, server_search_keyword)`（空关键词或已扫过 → 不发）；「立刻搜」入口（回车 / 搜索按钮）先 `self.search_debounce = None`，并在**同一函数内同步**写入「已交给服务端」的标记，不要指望事件兜一圈回来由订阅方补写；每次输入都替换 `Task` 字段即完成取消。
- **验证方式**：`cargo test -p redis_view`；端到端用 `simulate_input` + `advance_clock` 断言「停顿前 0 次、停顿后 1 次、回车后不再补发」，并单独加一个对照分支测试证明 `drop(Task)` 会取消定时器——这样「多写一个代次守卫」这类死代码才会在变异验证里暴露。
- **适用范围**：`crates/redis_view/src/redis_tree_view.rs`，以及任何 GPUI 视图中的输入防抖、定时器 + 事件订阅组合。

- **标题**：gpui 里「图标整块空白」先查 icon source 与 color mode 的组合，不要先怀疑布局或尺寸
- **触发信号**：某个图标（尤其外部扩展 / 驱动 / 自定义 SVG）突然不显示，且是「什么都没有」而不是「颜色不对 / 太小」；全量替换为 `Icon::default().data(bytes)` 之后开始出现。
- **根因 / 约束**：`gpui_component::Icon` 有两个正交维度：`IconSource::{Path, Data}` × `IconColorMode::{Mono, Color}`，其中 **`Data` + `Color` 是坏的组合**：`color_icon_content` 对 Data 走 `svg().data(data).size_full()`，而 gpui-pre 的 `Svg::paint` 把 data 分支写成 `if let Some(color) = style.text.color { paint_svg(..) }`，同时 `Interactivity::compute_style_internal` 只做 `Style::default().refine(base_style)`、**不继承父级 text color** → `None` → 整段 paint 被跳过（不是画错颜色，是根本没画）。Mono 之所以正常，是因为 `into_svg` 会显式 `.text_color(..)`。另一个独立坑：`gpui::img(path_str)` 用 `url::Url::from_str(..).is_ok()` 判 URI，`driver://x/y.svg` **会被判成 URI**（`driver://` 是合法 scheme），于是走 `Resource::Uri` 发 HTTP GET 必然失败；**同理 Windows 绝对路径 `C:\...` 也会被判成 scheme = `c`**（macOS 的 `/abs/path` 反而安全）。只有 `Resource::Embedded`（无冒号的路径串）或 `Resource::Path`（传 `PathBuf`，`Icon` 不暴露）才会进 AssetSource。此外 `svg()` 在 gpui 里本质是 alpha mask 单色着色，**想保留品牌原色只能走 `img()`**。
- **正确做法**：图标不显示时先确认实际走了哪条来源分支（本仓 `db::ipc::display::preferred_icon_*` → `crates/navop_app/src/connection_visuals.rs::external_driver_icon_source` 是 **file 优先**，且 `icon_file_path_for` 不校验文件是否存在，所以 manifest 里有 `ui.icon` 就一定走 file）。需要保留品牌原色的磁盘图标统一走 `img()`，即把「路径」表达成**无 scheme 的资产路径**再由 `AssetSource` 读盘：驱动包图标用 `db::ipc::DRIVER_ICON_ASSET_PREFIX`（`driver-icons/{id}/{resource}{ext}`，经 `IpcDriverRegistry` 解析到 `manifest_dir.join(ui.icon)`），任意本地文件用 `db::ipc::LOCAL_ICON_ASSET_PREFIX`（`local-icon/{path}`，跨平台都不会被 `is_uri` 命中），调用侧用 `Icon::default().path(..).color()`（即 `img()`）。**禁止 `Icon::data(bytes)` + `.color()`**，也禁止 `xxx://` 形式与裸绝对路径。`currentColor` 线稿是例外：`img()` 不会替它解析主题色，侧栏扩展面板应检测 SVG 是否包含 `currentColor`，这类图标改用 `Icon::default().path(..).mono()` 走 `svg()` 主题着色，固定品牌色的 SVG 仍走 `color()`。
- **验证方式**：`cargo test -p db --lib ipc::`（新增 `driver_icon_asset_paths_are_never_uris`、`local_icon_asset_paths_are_never_uris_and_round_trip`、`driver_asset_source_serves_local_icon_files_and_driver_icons` 三组回归，用与 gpui 同一个 `url::Url::parse(..).is_ok()` 谓词钉住这个坑）+ `cargo test -p db_view`、`cargo test -p navop_app --lib new_connection`；快速判定某串是否被当 URI，直接用 `target/debug/deps/liburl-*.rlib` 跑 `rustc --extern url=... probe.rs` 实测，比读 gpui 源码猜快。
- **适用范围**：`crates/db/src/ipc/display.rs` / `resources.rs`、`crates/navop_app/src/connection_visuals.rs`、`crates/navop_app/src/new_connection/connection_kind.rs`、`crates/db_view/{database_tab,db_tree_view}.rs`，以及任何「外部扩展声明的自定义图标」「SSH 自定义图标文件」渲染路径。

- **标题**：`cargo fmt` 不要带文件路径参数——本仓会重写整个 workspace，污染未提交改动
- **触发信号**：想「只格式化我改的几个文件」而运行 `cargo fmt -- <paths>`（`--` 之后的路径**不是过滤器**，会被当成 rustfmt 附加参数作用于每个 workspace 成员的每个 target）；或想用 `rustfmt --config-path <repo>/rustfmt.toml /tmp/x.rs` 复现 rustfmt 行为、据此判断「某文件是否 rustfmt-clean」。
- **根因 / 约束**：前者一次性改写了 172 个文件（其中 140+15 个当时是已提交、干净的文件）。后者**不可靠**：文件里若有 `mod x;`，rustfmt 在 `/tmp` 找不到同级模块会报错并跳过格式化，于是「rustfmt(副本) == 当前内容」的判据把这些文件误判成「含真实改动」。
- **正确做法**：只格式化改动文件时用 `rustfmt --edition <edition> <file>`（直接调 rustfmt）或 `cargo fmt -p <crate>`。判断「某文件是否只是被格式化」要在**同一 crate 上下文**里做：`git worktree add --detach /tmp/wt HEAD` → 在 worktree 内 `rustfmt <file>` → 与工作区文件 `diff`；相等 ⇒ 该文件原本与 HEAD 只差格式化，可安全 `git checkout -- <file>` 精确回滚；不相等 ⇒ 含真实未提交改动，**不要回滚**，交还用户（RustRover Local History 里有「External change」版本可逐文件还原）。只想验证「我新写的代码是否 rustfmt-clean」而**不带上文件里的既有偏差**时，用 `--emit stdout` 探针（细节见 skill `cargo-fmt-scope-recovery` §1.2）：对 `git show HEAD:<file>` 与当前文件分别跑 `rustfmt --edition 2024 --emit stdout --config skip_children=true`，比较两侧 `diff -u | grep -c '^@@'`——**块数相等、且自己新增的标识符不出现在残留 diff 里，才叫 clean**；块数变多即新代码有偏差，只把落在自己改动区域内的 hunk 手工改回原文件。**该探针有一个会把结论颠倒的失败模式**：`rustfmt` 不在 PATH（非交互 shell 常见）或自身报错时输出文件为空，而 `diff -u <原文> <空文件>` 恰好也只报 1 个 hunk——与「干净（只多一行 path 头）」**完全同形**。所以必须断言探针输出非空（`[ -s out ]`），否则会得出「文件全都 clean」的假结论（本次先被坑了一次）。
- **验证方式**：回滚后 `git diff --name-only` 只应剩下自己的改动 + 用户原有 WIP；再跑 `cargo check -p <受影响 crate>` 确认未破坏编译。
- **适用范围**：任何 Rust 仓库的批量格式化；`rustfmt.toml` 带 `edition`/`style_edition` 时，务必用与 `cargo fmt` 相同的 `--edition` 复现行为。

- **标题**：GPUI 文字选择失灵先分「选区色不透明盖字」与「容器 stop_propagation 拦截窗口级选择」两类
- **触发信号**：侧边栏/面板里的 `TextView` 富文本（AI 输出等）①可以拖出选区但选中文本被实心色块盖住；②拖动完全没有选区高亮。两类症状共用 gpui-component 的窗口级文字选择机制（`TextSelectionLayer` 在 `gpui_component::Root` 里绘制，选区在 mouse-down **bubble 阶段**才 `begin_in_window`）。
- **根因 / 约束**：① gpui-base `text/inline.rs` 的 `Inline::paint` 先画字形、后画选区 quads（同仓 `SelectableText` 顺序是对的），不透明选区色直接遮字；应用主题的 `selection` 在组件 `ThemeColor::apply_config` 里被 clamp 到 alpha≤0.3 所以无感，但终端主题选区色（`TerminalTheme.selection`，预设均为不透明 `rgb(..)`）经 `agent_theme_from_terminal_theme` 原样传入就中招。② `tab_container.rs` 贡献式侧边栏浮动 dock（a5f9837d4 引入 absolute 覆盖布局时）在容器上 `on_mouse_down → stop_propagation` 防点击穿透，连带把 bubble 阶段的窗口级选择 handler 一并拦掉，dock 内所有 `TextView` 选区无法开始（终端侧边栏在标签内容区内渲染，不经此容器，故不受影响）。数据库/MongoDB 等侧边栏都是贡献式 dock。
- **正确做法**：①给 `AgentChatTheme.text_selection` 传色时保证半透明（暗 0.3 / 亮 0.4，用 `Hsla::alpha` 设绝对值而非 `opacity` 乘法），不要信任上游主题源不透明；根治要改 fork 的 `Inline::paint` 绘制顺序（quads 画到 `styled_text.paint` 之前）。②容器要防穿透用 `.occlude()`（把下方内容挡出命中栈，元素级 handler 不触发），**不要用 `stop_propagation`**——后者会连带拦截所有窗口级 mouse handler；`stop_propagation` 只该用在确实要独占事件的窄交互元素（如 resize handle）。
- **验证方式**：`cargo check -p one-core -p terminal_view`、`cargo test -p terminal_view --lib sidebar::tests`（含选区色 alpha 回归断言）、`cargo test -p one-core --lib tab_container sidebar`、`cargo clippy -p one-core -p terminal_view --all-targets`；手工验证需分别开终端侧边栏 AI 与数据库侧边栏 AI 拖选文字。
- **适用范围**：`crates/terminal_view/src/sidebar/mod.rs`（终端主题 → AgentChatTheme 映射）、`crates/core/src/tab_container.rs`（贡献式侧边栏 dock）、`crates/ai_chat_view/src/theme.rs`（`text_selection` 消费点），以及任何向 gpui-component `TextViewStyle::with_selection` 传色、或在浮动覆盖容器上处理 mouse-down 的路径。

- **标题**：独立 MSTSC 的凭据 target 是 `TERMSRV/<主机>`，不能带端口
- **触发信号**：从 Navop 打开 RDP（`WindowsNative` / 独立窗口）后系统 `mstsc.exe` 仍弹「Windows 安全中心 / 输入你的凭据」要求手输密码，且用户名已预填；或反过来想把「同一主机不同端口各存一份 RDP 凭据」做成功能。
- **根因 / 约束**：MSTSC 在 NLA 阶段查 Windows 凭据管理器时只按**主机名**匹配，`/v:<主机>:<端口>` 里的端口不参与 target，所以 `TERMSRV/192.168.111.245:3389` 永远查不到——默认端口 3389 与自定义端口都一样。截图里预填的用户名并非来自我们写入的凭据，而是 MSTSC 自己的注册表键 `HKCU\Software\Microsoft\Terminal Server Client\Servers\<主机>\UsernameHint`，因此「用户名有、密码没有」不能当凭据写对了的证据。另经对照实验确认：`CRED_TYPE_GENERIC + CRED_PERSIST_SESSION + 注释标记` 的写入方式本身能被 MSTSC 命中，问题只在 target 名。
- **正确做法**：`mstsc_credentials()` 只拼 `TERMSRV/<host>`，`/v:` 参数继续带端口，连接目标不变；`MstscCredentialInput` 不需要 `port` 字段。副作用是同一主机不同端口无法保存不同凭据，这属 MSTSC 自身限制，不是本仓能解的。
- **验证方式**：真机 MSTSC 无法单测，用本机 loopback + 假 RDP 服务端做对照实验：假服务端只完成 X.224 协商并声明 `PROTOCOL_HYBRID = 0x02`（**不是 0x0B，写错会被客户端回退成传统安全模式、根本不出凭据框**），按不同 target 写临时凭据后启动 `mstsc /v:127.0.0.1:<端口>`，以是否出现窗口类 `Credential Dialog Xaml Host` / 标题「Windows 安全中心」为判据：端口 3389 与 13389 下 `TERMSRV/host:port` 都弹框，`TERMSRV/host` 都不弹。单元测试用 `cargo test -p navop_app home::remote_desktop_window` 锁住 target 不含端口。
- **适用范围**：`crates/navop_app/src/home/remote_desktop_window*`（独立 MSTSC 唤起路径），以及任何「替 MSTSC / 系统凭据管理器预写密码」的改造。

- **标题**：长期分支合入主干用「反向合并」——在分支侧解冲突，主干 ff 快进
- **触发信号**：把一个落后主干几十个提交的长期分支合入 `dev`，冲突文件多（含 `Cargo.toml` / `Cargo.lock`、共享 UI 文件），且主干上还有未提交的活跃改动；或已在主干 `git merge --no-commit` 后想撤退。
- **根因 / 约束**：在主干上直接解冲突会让主干经历冲突中间态，解错的试错成本回灌主干；主干上用户的未提交改动也会被中间态牵连（要整体 `merge --abort` 才还原）。反向合并把风险全留在分支 worktree，主干全程干净。
- **正确做法**：①预检 `git merge-tree --write-tree --name-only <trunk> <branch>` 拿冲突清单，再用 `comm -12` 求「主干未提交改动文件 ∩ 合并将引入文件」，非空则先停下确认；②在分支 worktree 里 `git merge <trunk>`（主干若残留中间态先 `git -C <trunk> merge --abort`）；③解冲突排序：语义差异（两侧实现同一功能的不同方案）先问用户 → 一侧为超集取超集 → import/重复块按**符号实际是否被使用**收口，不盲目取并集；④依赖 rev 冲突用 `git -C <dep-repo> merge-base --is-ancestor <a> <b>` 判定并取**后代**那个（而非日期更新的），`Cargo.lock` 里同一 rev 多处出现用一次 `replace_all`；⑤`cargo check --workspace --all-targets` 通过后，主干 `git merge --ff-only <branch>`，快进后**再跑一次主干 check**（叠加用户未提交改动，文件不重叠不代表 API 不冲突）。
- **验证方式**：`cargo metadata --format-version 1 --locked --offline`（exit=0 即 toml/lock 一致）、`cargo check --workspace --all-targets`（分支侧、主干各一次）、核心 crate `--lib` 测试；回退用 `git reset --mixed <原 SHA>`（保留工作区改动）。
- **适用范围**：任何「长期分支 → 主干」的合并。两个易踩的坑：①worktree 的 `MERGE_HEAD` / `ORIG_HEAD` 在 `<主仓>/.git/worktrees/<name>/` 下，不在 worktree 自己的 `.git`（那是 `gitdir:` 指针文件），查后者会误判「合并已结束」；②分支名与 worktree 目录名常不同（如 `impl/ftp-support-172` ↔ `navop-ftp-support-172`）。

- **标题**：release profile 设 `panic = "abort"` 后，`catch_unwind` 既不能做契约断言也不能做隔离，契约要用返回值表达
- **触发信号**：把 release profile 改成 `panic = "abort"` 后，用 `catch_unwind` 断言「重复注册 / 非法输入必须 panic」的测试在 `cargo test --release` 下把整个测试进程 abort；或看到 `catch_unwind` 包着调用方回调、就以为 release 里仍能隔离该回调的 panic。
- **根因 / 约束**：`panic = "abort"` 下 panic 直接终止进程，没有展开可捕获，`catch_unwind` 照常编译但永不返回 `Err`。CI 只跑 dev profile（`unwind`），所以这类断言在 CI 里照常通过，只有 `cargo test --release` 或发布二进制才暴露；用 `#[cfg(panic = "unwind")]` 跳过用例会静默丢掉 release 模式的覆盖。尺寸收益是量出来的：`__eh_frame` 16.0MiB + `__gcc_except_tab` 8.6MiB ≈ 24.6MiB，所以改回 `unwind` 不是零成本。
- **正确做法**：可表达为契约的重复注册 / 非法状态不用 `assert!` + panic，改为返回 `Option` / `Result`，调用方（如插件服务的 `init`）用 `expect` 保留「这是 bug」的强语义，测试直接断言 `is_none()` / `is_err()`，两个 profile 都能跑。跨 FFI / C ABI 边界或调用方回调处的 `catch_unwind` 在 abort 下是死代码，应确认被包住的主体本身 panic-free（如只做 poison-safe 锁、channel send、原子交换），并在注释里写明该守卫只对 `unwind` 构建生效。
- **验证方式**：dev 与 release 两个 profile 跑同一用例：`cargo test -p universal-plugins --lib` 与 `cargo test --release -p universal-plugins --lib`（release 想省时间只覆盖 `CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`，`panic` 仍取 profile 值），再用 `cargo test --release -p universal-plugins --lib -- --list` 确认用例不再被 cfg 掉。
- **适用范围**：`crates/universal-plugins/src/universal_plugins.rs`、`crates/terminal/src/recording/runtime.rs`、`crates/windows_rdp_host/src/event.rs`，以及 profile 设了 `panic = "abort"` 后所有用 `catch_unwind`、`#[should_panic]`、`#[cfg(panic = "unwind")]` 表达契约或隔离的测试与调用点。

- **标题**：Windows GUI 进程 spawn 控制台子程序必须走 `process-util` 隐藏控制台，否则启动/操作时闪黑框
- **触发信号**：Windows 上启动应用闪一下控制台窗口（本次是启动期 `wsl.exe --list --verbose`），或打开某个功能（HTML 预览、容器文件树、设置页装 skill）时闪一个 cmd 黑框；也适用于新增任何 `std::process::Command::new` / `tokio::process::Command::new` 后台调用点时。
- **根因 / 约束**：Navop 是 windows 子系统 GUI 进程，自身没有控制台。spawn 控制台子系统程序（`wsl.exe`、`cmd.exe`、`docker.exe`、`npx.cmd`、`git.exe`、`reg.exe`…）时若未设 `CREATE_NO_WINDOW`（`0x0800_0000`），Windows 会为子进程新建一个控制台窗口并显示——即使 stdout/stderr 都已重定向到管道也一样，所以「反正输出走管道」不能当作不闪的理由。GUI 子系统程序（`mstsc.exe`、自身 exe）不需要处理。
- **正确做法**：统一用 `crates/process-util`：`process_util::configure_background_child(&mut std_command)`（std）或 `configure_tokio_background_child(&mut tokio_command)`（tokio）。写法必须是「先 `let mut command = Command::new(..)`、配好 args/env/stdio，再 configure，最后 `spawn()` / `output()`」，不能保留链式 `.spawn()`，否则没有可变绑定可配。仅当纯逻辑小 crate 不想为 `process-util`（它硬依赖 `tokio/process`）拉进 tokio 时，按 `crates/navop_app/src/file_association.rs` 先例内联 `#[cfg(windows)]` 的 `creation_flags(CREATE_NO_WINDOW)` helper，并配 `#[cfg(not(windows))]` 空实现避免 unused 告警。
- **验证方式**：四条结构 contract（`include_str!` 断言源码里存在对应的 `configure_background_child` / `creation_flags`，沿用 `workspace_explorer/src/git/tests.rs` 风格）——`cargo test -p terminal --lib wsl_distributions`、`cargo test -p html-preview`、`cargo test -p workspace_explorer --lib backend`、`cargo test -p navop_app mcp_skill`；再跑受影响 crate 的 `cargo check --tests` 与 `cargo clippy --all-targets`（只比对改动文件是否有新增告警）。**macOS 上 `cfg(windows)` 分支根本不参与编译，本机无法验证「不闪窗」**，最终必须 Windows 实机启动一次确认。
- **适用范围**：`crates/terminal/src/wsl_distributions.rs`（启动期 WSL 识别，commit 57e31731b 引入的遗漏）、`crates/html-preview/src/browser.rs`（Windows 走 `cmd /C start`）、`crates/workspace_explorer/src/backend.rs`（容器后端 `docker exec`）、`crates/navop_app/src/settings/mcp_skill_install.rs`（`npx`/`node` 启动器），以及所有新增后台外部命令调用点；`workspace_explorer/src/git.rs`、`core/cloud_sync/personal/git_store.rs`、`extension-host/src/process.rs`、`remote_desktop/src/backends/rdp/transport.rs`、`remote_file_editor/src/external_launcher.rs`、`crates/navop_app/src/file_association.rs` 是已按此约定收口的正确样例。

- **标题**：ACP 会话延续：复用协议会话 id 必须带降级，记忆键是（内置会话 uid × agent id）二维
- **触发信号**：用户反馈「切了 agent / 重启应用之后，之前聊的内容 agent 不记得了」；或在 `acp/connection/setup.rs` 看到连接建立一律发 `session/new`；或想「重连时接上上次的会话」却只存了一个全局的 `last_acp_session_id`。
- **根因 / 约束**：ACP 有两个极易混淆的 id——内置事件流的会话 id（`SessionId`，形如 `acp:<uuid>`，视图与持久化用）与协议会话地址（`AcpSessionId`，只有它能拿去 `session/load` / `session/resume`）。固定发 `session/new` 时 agent 侧一路堆空会话，用户看到的就是「全忘了」。用哪个方法由**能力协商**决定：顶层 `AgentCapabilities.load_session`（回放历史）与 `session_capabilities.resume`（接着跑不回放），两者都没有就只能新建。记忆键必须是二维的：同一个内置会话在不同 agent 上是不同的协议会话，只存「最后用过的 id」会把 agent A 的会话 id 塞给 agent B。
- **正确做法**：`AiChatSettings.acp_sessions: HashMap<内置会话uid, HashMap<agent id, 协议会话id>>`（`remember_acp_session` / `remembered_acp_session`，带上限淘汰，且插入新键时不许把当前这个会话自己淘汰掉）；连接时从设置读出 resume 目标，按 `acp_session_open_kind()` 在 `load` / `resume` / 新建间选择；**load / resume 失败要静默降级为新建，不能把连接判死**（降级前先 `ensure_creating_session()` 对齐状态机相位，否则会打出假的「非法相位」告警）；协议 id 在会话真正就绪后才回写（`AcpConnection::protocol_session_id()`），不要在发起连接时写。
- **降级不许静默，延续事实要流到 UI**：`tracing::warn!` 只对开发者可见，用户看到的是「明明接着聊、history 却没了」。所以在 `setup.rs` 里给每条打开路径记一份 `AcpSessionContinuity`（`ReusedWithHistory` / `ReusedWithoutHistory` / `StartedFresh` / `RestartedAfterReuseFailure`），经 `AcpConnection::session_continuity()` 流到视图，**只在「用户预期与实际不符」的两档开口**：降级重开（上下文真的不可用了）、`resume` 成功但不回放历史（接上了却看不到历史）；`StartedFresh` / `ReusedWithHistory` 不打扰用户。务必区分两个枚举的分工：`AcpSessionOpen` 表达「**可以**怎么开」（由能力协商决定，连之前算）、`AcpSessionContinuity` 表达「**实际**怎么开的」（连之后算），别合并成一个。
- **跨后端切换要明示上下文归属**：ACP 历史归 agent、本地历史归 Runtime，两边**不迁移**。切到 ACP 时（本地转录非空才）提示「本地模型上下文不会带到 X」，切回本地时提示「与 X 的对话留在 agent 一侧」（词条 `AgentUi.context_boundary_to_acp` / `context_boundary_to_local`）。提示只能推给「屏幕上正显示的那个会话」——连接是异步的，期间用户可能已切走，否则会污染另一个会话的本地转录缓存。
- **验证方式**：`cargo test -p ai_chat_view`（lib + `tests/acp_connection.rs` 12 个集成用例，其中 `reconnect_reuses_the_remembered_acp_session`、`a_vanished_remembered_session_falls_back_to_a_new_one`、`an_agent_without_reopen_capability_creates_a_new_session`、`an_agent_that_only_resumes_is_reported_as_no_history_replay` 用 `tests/fixtures/fake_acp_agent.rs` 真起子进程 + 方法日志钉住方法序列：复用是 `initialize/session/new/initialize/session/load`、降级是 `initialize/session/load/session/new`、无能力是 `initialize/session/new`、只支持 resume 是 `initialize/session/resume`）；`cargo test -p one-core settings` 锁住记忆的序列化、上限与二维隔离。三个测试纪律：`AcpConnection` 字段是 `pub(super)` → 端到端断言只能放 `tests/` 集成测试；记忆回写走 `AppSettings::update_and_save`，**GPUI 视图测试里不要真调它**（会写盘）；fake agent 新增模式时要同步改 `respond_prompt` 的 `match`（`Mode::SessionResumeOnly` 漏改会 E0004，且 `respond_reopen_session` 漏改会让 `session/resume` 收不到应答、表现为连接超时）。
- **适用范围**：`crates/core/src/settings.rs`（`acp_sessions`）、`crates/ai_chat_view/src/acp/connection/{setup,runner,pending,outcome}.rs`、`crates/ai_chat_view/src/agent_view/{acp_ui,acp_sessions}.rs`，以及任何「替外部 agent 记住会话」的改造。

- **标题**：GPUI 转录 LRU 缓存只允许放本地转录，且 stash 必须在切 backend 之前
- **触发信号**：用户反馈「本地 → 切到 ACP agent → 再切回本地」后屏幕一片空白（但模型其实还记得，Runtime 里有历史）；或从 agent A 切到 agent B 后，A 的内容被当作「本地转录」回灌。
- **根因 / 约束**：视图的 `transcript` 是屏幕、`session_transcripts` 是 LRU 缓存，两者都不是会话真相（真相在 `runtime`）。缓存若同时收 ACP 转录，「切回本地」就会还原出别的 agent 的内容。而 `stash_current_transcript()` 是按**当时**的 `backend` 决定存不存的——一旦先把 `self.backend = Backend::Acp` 赋了值，它就会把刚拿到的 ACP 内容当本地内容存走。
- **正确做法**：`begin_acp_connect` 里**先** `stash_current_transcript()`、**再**把 `backend` 切成 `Acp`（顺序即正确性）；切回本地用 `restore_local_transcript()`（顺序：内存缓存 → Runtime 快照重建 → 清空），不要无条件 `transcript.clear()`；把「缓存只存本地转录」这条不变量写进注释钉住。
- **空壳缓存会遮蔽 Runtime 重建**：`stash_current_transcript()` 必须返回「到底存没存」并在**转录为空时不入缓存**（`AgentTranscript::is_empty()`），`restore_local_transcript()` 与 `switch_session()` 命中缓存时也要加 `&& !transcript.is_empty()`。否则一个空的本地会话会往缓存里写一个空转录，等真正切回时「缓存命中」把 Runtime 快照重建整条跳过，屏幕永远空着——而模型其实记得。判据是「缓存非空」而不是「缓存存在」，`Option::is_some()` 在这里不够。
- **切走时要丢弃而不是留空壳**：非当前会话切回本地走 `remove_cached_session_transcript()`（丢弃条目），不要写 `transcript.clear()`——后者会在缓存里留一个空条目，正是上一条的触发条件。
- **验证方式**：`cargo test -p ai_chat_view --lib agent_view::`（`leaving_local_backend_stashes_the_local_transcript`、`returning_to_local_restores_the_stashed_transcript`、`returning_to_local_rebuilds_from_runtime_when_cache_is_gone`、`an_empty_session_cache_does_not_shadow_the_runtime_history`、`switching_sessions_rebuilds_when_the_cached_transcript_is_empty`、`switching_back_to_local_explains_where_the_agent_conversation_went`、`switching_to_acp_tells_the_user_where_the_local_context_goes`、`switching_to_acp_stays_quiet_when_the_local_session_is_empty`）。**这些用例必须做变异检查**：往提示条件里撒 `&& false` 应变红对应用例、「空会话保持安静」那个应仍绿；去掉两处 `is_empty()` 判定应变红空壳用例——不然「绿」不能证明保护生效。
- **适用范围**：`crates/ai_chat_view/src/agent_view.rs`（`stash_current_transcript` / `restore_local_transcript`）、`crates/ai_chat_view/src/agent_view/acp_ui.rs`（`begin_acp_connect` / `select_local_backend_for_session`），以及任何「同一视图承载多种后端、需要来回切换」的改造。

- **标题**：判断「这个会话还没聊过」要以 Runtime 历史为事实源，不能用屏幕转录
- **触发信号**：给 AI 会话做「空白会话不增殖 / 复用没动过的会话 / 每会话独立草稿」时，判空只看 `transcript.has_conversation()` 或屏幕上的消息列表；或测试里用「空转录」造出空白会话就以为覆盖到了。
- **根因 / 约束**：视图的 `transcript` 只是屏幕（切后端 / 切会话会被 stash / restore，见上一条经验），**真相在 `runtime` 的会话快照**。两个典型误判：①会话历史里只有系统提示 / 内部说明时，屏幕上看确实「没内容」，但 Runtime 已有一条 `HistoryItem::System`；②缓存被清后转录为空，而模型其实记得。只看屏幕会把这两种情况判成「空白」，进而复用掉一个用户其实已经用过的会话（或反过来，把一个空白会话当成有内容的而永不复用 → 空白会话增殖）。
- **正确做法**：判据函数以 `runtime.session(&SessionId::from_string(uid)).snapshot().history` 为事实源；「空白」定义成「所有历史项都只是系统提示」，并用**白名单**表达：`HistoryItem::is_system_note()` = `matches!(self, HistoryItem::System(_))`。**必须是白名单而不是黑名单**——新增历史变体时默认「不算空白」，宁可不复用，也不要把用户内容误吞进一个被反复复用的壳里。
- **验证方式**：除「空历史」用例外，**必须补一条「历史里只有系统提示时仍然可复用」的用例**（用 `restore_session` 造只含 `HistoryItem::System` 的快照）。本次变异（把 `is_system_note` 改成恒 `false`）暴露了盲区：`agent_runtime` 的测试变红，而 `ai_chat_view` 侧**全绿**——只覆盖「空历史」的视图测试抓不到这个 bug。补测后才变红。
- **适用范围**：`crates/agent_runtime/src/history.rs`（`is_system_note`）、`crates/agent_runtime/src/runtime/session.rs`、`crates/ai_chat_view/src/agent_view.rs`（`runtime_history_is_blank` / `current_session_is_blank` / `reusable_blank_session`），以及任何「会话是否为空」的判断。

- **标题**：会话草稿的时序不变量：capture 必须在 persist 之前；需要 `&mut Window` 的恢复动作放到 render
- **触发信号**：给会话切换加「保留 / 恢复未发送的输入」；或发现切回来草稿没了、或两个会话的草稿串台；或想恢复输入却卡在 `InputState::set_value` 需要 `&mut Window`、而 `switch_session` 全链路只有 `&App`。
- **根因 / 约束**：草稿要落盘就得走 `session.snapshot()`，所以 `capture_session_draft` **必须排在 `persist_current` 之前**——反了就会把「已被清空」的状态存下去。恢复侧若为了拿 window 去改 `switch_session` 的签名，会波及十几处调用点，得不偿失。
- **正确做法**：`capture_session_draft` 先于 `persist_current`；恢复不改进切换链路签名，而是把待应用草稿存进 `pending_input_draft: Option<String>` 字段，等在 `render`（那里有 `&mut Window`）里由 `apply_pending_input_draft` 应用。**发送成功后必须 `set_draft(None)`**，否则「已经发出去的内容」会在切回来时复活。另外给输入框加一个**无副作用**的写入口（不聚焦、不动附件），不要复用「用户操作」语义的方法。
- **验证方式**：`cargo test -p ai_chat_view --lib agent_view::`（`switching_sessions_carries_the_composer_draft_per_session`）、`cargo test -p agent_runtime`（快照 `draft` 往返）。变异：去掉 `capture` / 去掉 `set_draft(None)` 应分别变红。
- **适用范围**：`crates/ai_chat_view/src/agent_view.rs`、`crates/ai_chat_view/src/input/agent_input.rs`（`set_composer_text`）、`crates/agent_runtime/src/runtime/session.rs`（`SessionSnapshot.draft`）。

- **标题**：新增可自定义快捷键要三处同源：绑定层常量 → 设置页条目 → 词条
- **触发信号**：给某个视图新增一个用户可改的快捷键；或设置页里显示的键位和真正按下去生效的不一致；或新增 `ShortcutEntry` 后忘了写词条，界面上直接显示 `Settings.Shortcuts.xxx`。
- **根因 / 约束**：默认键有三个可能各写一份的地方（绑定层的 `KeyBinding::new` 字面量、设置页的 `keys_macos` / `keys_other` 字面量、`crates/navop_app/locales/main.yml` 词条）。三份各自漂移的后果是「设置页显示 A、实际生效 B」，且**只有用户按了才知道**。
- **正确做法**：默认键只在绑定层定义一次（`pub const X_MACOS` / `X_OTHER`，再给一个 `*_defaults_for_platform(is_macos)` 供设置页取），设置页的 `ShortcutEntry` **直接引用该常量**、不写字面量；平台分栏必须按 `is_macos` 分别取（别把两栏接反）。配套两条守卫测试：①设置页条目在 `is_macos` 两个取值下都等于绑定层该平台的默认值；②每个 `label_key` 都能在 yml 里解析出文案（`assert_ne!(key, t!(key))`——`t!` 找不到词条时会把 key 原样吐回）。
- **验证方式**：变异两条都要变红：把某个条目的 `keys_macos` / `keys_other` **对调**（本次实测变红并打出 `left: ["ctrl-["] right: ["cmd-["]`）、把 yml 里某个词条**改名**（本次实测变红）。命令：`cargo test -p navop_app ai_chat_session_shortcut`。
- **适用范围**：`crates/ai_chat_view/src/find_shortcut.rs`、`crates/ai_chat_view/src/session_shortcut.rs`、`crates/core/src/keybindings.rs`（`action_id`）、`crates/navop_app/src/setting_tab.rs`（`*_SHORTCUTS` + `tests`）、`crates/navop_app/locales/main.yml`、`crates/navop_app/src/navop_app.rs`（`refresh_keybindings` 调用点）。

- **标题**：改「导航栈 / 最近使用序」这类纯状态机时，抽成无 GPUI 依赖的独立模块再测
- **触发信号**：给视图加后退 / 前进、最近会话切换器（Ctrl-Tab 风格 overlay）、最近使用排序；或发现这类逻辑混在 `agent_view.rs` 里根本没法脱离 GPUI 测。
- **根因 / 约束**：`agent_view.rs` 已近万行，塞进去的状态机既难测也难复用。而这类逻辑（栈、ring、截断、去重、失效剪枝）**完全不需要 GPUI**，放独立文件后可以纯 `#[test]` 覆盖边界。
- **正确做法**：抽 `SessionNavigation`（`back` / `forward` 两个 `Vec<String>`；`visit` 压 back 并**清空 forward**——浏览器同款语义；`go_back` / `go_forward` 先移栈再返回；被删会话在**两个栈都要清**）与 `SessionSwitcherUi`（当前会话置顶 + recency 序 + 去重 + 上限 10；打开时高亮「上一个会话」；被删条目删除后高亮要留在邻居上）。视图层只做「把动作翻译成状态机调用」。
- **验证方式**：`cargo test -p ai_chat_view --lib agent_view::session_navigation agent_view::session_switcher`。变异：注释掉 `forward.clear()` 或 `retain()` 应各变红——这次实测确认。
- **注意事项**：`ctrl-tab` 在本应用是**工作台 Tab 切换的全局键**，会话切换器不能抢（用 `cmd-shift-j` / `ctrl-shift-j`），并把这条写成测试（`the_switcher_default_does_not_shadow_the_app_tab_switcher`）钉住，防止后人改回去。
- **适用范围**：`crates/ai_chat_view/src/agent_view/session_navigation.rs`、`crates/ai_chat_view/src/agent_view/session_switcher.rs`，以及任何新增的视图级 overlay / 历史导航。新增这类文件**必须自己先跑 rustfmt 到 clean**（见上面格式化那条经验的双断言探针）。

- **标题**：GUI 进程 spawn `npx` 必须先解析真实路径、再把程序目录补进子进程 PATH，否则设置页装 Skill 报 `os error 2`
- **触发信号**：macOS 上从 Finder / Dock 启动的 Navop 点「安装 Navop Skill」失败，提示 `No such file or directory (os error 2)`；同一台机器在终端里跑同一条命令却成功。也适用于任何在 GUI 进程里 `Command::new("npx")` / `"node"` / `"pnpm"` 的后台调用。
- **根因 / 约束**：GUI 进程继承的 PATH 只有 `/usr/bin:/bin:/usr/sbin:/sbin`（`ps eww <pid>` 可证），而 npx 一般只装在 `/opt/homebrew/bin`。**只把它解析成绝对路径还不够**：npx 的 shebang 是 `#!/usr/bin/env node`，子进程 PATH 仍缺 `/opt/homebrew/bin` 时 `env` 找不到 node（复现：`env -i PATH=/usr/bin:/bin /opt/homebrew/bin/npx --version` → `env: node: No such file or directory`）。裸 `Command::new("npx")` 的失败信息是 Rust 的 `No such file or directory (os error 2)`，别和 Node CLI 自己吐的 `ENOENT: no such file or directory, open ...` 混淆。
- **正确做法**：别在这里写裸 `Command::new(launcher)`，用 `process_util::build_command(name, &args)`：它按「环境 PATH → 系统/家目录兜底目录（`/opt/homebrew/bin`、`/usr/local/bin`、`~/.local/bin`、nvm/fnm/volta/bun/pnpm 的 bin）→ 版本号降序」解析并校验可执行位，再把程序所在目录前置进子进程 PATH，之后照常 `configure_background_child`。持久化到 Codex / Claude 配置里的 `command = "npx"` **仍保持可移植的裸名**（`f821ed1b3` 的既有取舍），不要改成绝对路径。设置页的运行时状态也要用 `process_util::resolve_program` 真实探测，不要再无条件写「已就绪」。
- **验证方式**：`cargo test -p process-util`（PATH 优先、兜底目录、跳过不可执行、子进程 PATH 去重）、`cargo test -p navop_app mcp_skill_install`（`skill_install_resolves_the_launcher_before_spawning` 源码契约）；GUI 等价验证是把 PATH 设成 `/usr/bin:/bin:/usr/sbin:/sbin` 后跑解析并执行 `npx --version`。Windows 只有 `.cmd`/`.bat` 走 `cmd /C` 这一支，需实机确认。
- **适用范围**：`crates/process-util/src/program.rs`、`crates/navop_app/src/settings/mcp_skill_install.rs`、`crates/navop_app/src/settings/mcp_helper_install.rs`，以及任何在 GUI 进程里 spawn 包管理器启动器的调用点。

- **标题**：macOS 弹窗「关闭即复用」必须同时结束业务会话，并用计数把受控保留和泄漏分开
- **触发信号**：把弹窗关闭从 `remove_window()` 改成隐藏复用（`orderOut`）后，内存采样里 `GPUIView`/`CAMetalLayer` 只增不减；或反过来为了「彻底释放」把复用窗口改回销毁，于是 Touch Bar 机型又出现关闭闪退（issue #262）。
- **根因 / 约束**：隐藏的窗口仍然活在 GPUI 内容树里，而内容树**强引用** `PopupWindowContent.view`；复用注册表只存 `WeakEntity`，管不到这份强引用。所以「只隐藏不卸载」＝上一次的业务 view（含数据、任务句柄）被一直扣着，用户不再打开那类窗口时就是纯泄漏；而销毁原生窗口又会触发 AppKit Touch Bar 观察者向已 dealloc 的对象注销并抛 ObjC 异常。两件事必须拆开：**原生窗口**隐藏复用（受控保留，上限＝复用键数量 + 一次性弹窗的停放次数），**业务会话**关闭即结束。
- **正确做法**：`PopupWindowContent.view: Option<AnyView>`；`close_window_for_reuse(window, cx)` 在 `hide_for_reuse` 成功后**同步**调 `end_popup_session`（`window.blur` + `clear_notifications` + `end_session` 置 `None`），并靠 `Drop` 归还计数（没开保护的构建仍会销毁窗口，此时靠 `Drop` 归还）。清理不能交给 `defer`：延后清理存在「上一轮清理删掉刚打开的新会话」的窗口期，同步卸载没有这个窗口。只有**不是弹窗**的窗口（主窗口、远程编辑器窗口等不经过弹窗登记表的窗口）才 `remove_window()`。计数看 `popup_lifecycle`（`live_windows`/`live_sessions` 存量，`opened_*` 累计），日志 target `one_core::popup_lifecycle`；**不要**给注册表加 LRU 淘汰（淘汰即销毁，把崩溃挪到淘汰路径上）。
- **关闭路线**：红点（原生 `windowShouldClose:`）和 Cmd-W 也必须接进同一漏斗，而且**弹窗一律只隐藏、不销毁**。`install_popup_close_routes` 要在 `reuse_key` 分支**之外**调用（一次性弹窗也要装）：原生红点默认会让 AppKit 在**它自己的关闭流程里**销毁窗口，那条路上窗口的响应者可能已经被 AppKit 释放，而 Touch Bar 查找器的观察要等下一个显示周期才注销，异常没人接住 ⇒ `-[NSApplication _crashOnException:]` abort（#308 / #314）。0.3.118 的真机结论是「确定」不崩、**红点仍崩** ⇒ 只要还剩一条会销毁的路线就还会崩，所以 `close_window_for_reuse` 对弹窗只 `orderOut` + 结束会话；没有复用键的一次性弹窗登记进 `PARKED_POPUPS` **停放**（代价：停放窗口数随打开次数增长，收敛方向是把热点弹窗改成 `open_reusable_popup_window`，而不是加回销毁）。销毁只允许出现在两处：「不是弹窗」的窗口，以及**没开保护**的构建（`hide_for_reuse` 返回 `Ok(false)`）。**隐藏失败（`Err`）不是销毁路径**：受保护模式下保留窗口与它的业务会话、记 error 日志、返回 `WindowCloseOutcome::Retained` —— 那条销毁同样会经过 AppKit 的关闭流程，把「关不掉」降级成「偷偷销毁」等于把崩溃挪回原位。`close_window_for_reuse` 的返回类型就是 `WindowCloseOutcome`（`Hidden` / `Destroyed` / `Retained`）、带 `#[must_use]`（要忽略就显式写 `let _ =`），语义不再是一个 `bool`；决策本身在纯函数 `close_plan(is_popup, &hide)` 里，四种输入组合由单测钉住（含注入的 `Err`）。**保存类流程还必须多做两件事，缺一不可**：（1）保存成功时**就地**把表单切到「已保存」（写回 id / 标记编辑态）——窗口留在屏幕上时再点一次「保存」会再插一条连接，旧代码是靠「窗口反正会消失」结束这一轮的；（2）关窗改用 `close_window_after_save(window, cx)`，它只在 `Retained` 时提示「已保存，但窗口没能关闭，可以重试关闭」。顺序不能倒：先把窗口藏起来再保存，保存失败时用户正在编辑的界面已经没了（`spawn` 之后立刻关窗的异步保存表单除外，它们用 `cx.update_window` 在保存落地后再补一次「切状态 + 关窗」）。
- **验证方式**：`cargo test -p one-core --lib`（`popup_window::reuse_contract_tests`（`every_popup_intercepts_the_native_close_route`：两类弹窗都要装关闭路线、且这条路线在 `reuse_key` 分支之外；`popup_windows_are_hidden_and_never_destroyed`：`close_window_for_reuse` 里只允许剩一处 `window.remove_window();`（`ClosePlan::Destroy`，即「不是弹窗」与没开保护的 `Ok(false)`）；`close_plan` 的 `Err(_)` 必须是 `ClosePlan::Retain`、`close_window_after_save` 必须在 `Retained` 时 `push_notification`；`a_failed_hide_keeps_the_window_instead_of_destroying_it`（注入隐藏失败）、`save_flows_close_through_the_save_aware_funnel`、`save_flows_flip_the_form_into_its_saved_state`、`one_shot_popups_are_registered_as_parked`）、`popup_lifecycle::tests`）、`cargo check -p navop_app -p db_view -p extension_view --all-targets`、`cargo test -p navop_app setting_tab`。计数判据：复用键弹窗首次打开 `live_windows` +1 后不再增长、关闭后 `live_sessions` 回落；`opened_windows` 随开关次数上涨说明复用没命中；**一次性弹窗的 `live_windows` 随打开次数上涨是预期行为**（停放，见 `docs/macos-memory-investigation.md` §10.7），但它的**绝对量**由 `docs/macos-window-reuse-acceptance.md` §5.1 的资源预算卡住（超预算就暂停往新窗口类型接复用，而不是把结论按「能解释」放过去）。**本机无 Touch Bar，崩溃无法本地复现**，行为层面必须真机验证，自动化只能靠 `include_str!` 源码契约守住「关闭路径必须走会话卸载」。注意这类契约对格式敏感：`popup_window_tests.rs` 用 `find("struct PopupWindowContent")` 切片，改结构体可见性或字段会让它的 `expect` 直接 panic，锚点要跟着改。
- **适用范围**：`crates/core/src/{window_close,popup_window,popup_lifecycle}.rs`、`crates/core/src/popup_window_tests.rs`，以及所有 `open_reusable_popup_window` 调用点（更新对话框、代理设置、表导入/导出、SQL 运行/转储、比较窗口、离线扩展包对话框）。

- **标题**：剪贴板 TSV 必须成对转义，否则「复制整行后粘贴丢字段」（issue #355）
- **触发信号**：复制一行/一块表格数据，粘贴后列错位或少了若干字段，而剪贴板里看着数据是全的；典型诱因是某个字段里含 `\t`、`\n`、`\r` 或 `"`（多行文本、JSON、带引号的备注）。反向症状同样要警惕：复制一个 JSON 字段，粘到外部编辑器变成 `"{""a"":1}"` —— 剪贴板内容与库里存的不一致（#355 的修复在 `cdad30638` 引入，应用内往返是对称的所以自家测试全绿，破坏的是粘到应用外的内容）。
- **根因 / 约束**：可编辑表格（`one_ui::edit_table`）与结果集（`db_view::table_data`）共用同一套剪贴板格式「`\t` 分列、`\n` 分行」，但两侧各自手写：复制侧 `join("\t")` 原样写值，粘贴侧 `text.lines()` + `split('\t')` 裸切。值本身含分隔符时，复制那一刻就已经在剪贴板上被切成多个字段，粘贴侧无从还原——字段被挤到旁边的列或下一行，观感就是「丢了字段」。CSV 导出那条路早有 RFC 4180 引号转义，说明剪贴板链路只是没跟上。
- **正确做法**：编解码收敛到 `one_ui::edit_table::tsv`（`escape_tsv_field` / `encode_tsv_row(s)` / `parse_tsv_rows`），四个读写点全走它：`EditTableState::action_copy` / `action_paste`（Ctrl+C/V）与 `CopyFormatter::format_tsv` / `results_delegate` 右键粘贴。包裹规则**只认结构上真正冲突的字符**：字段含 `\t`/`\n`/`\r` **或以 `"` 开头**时才加引号并双写内部 `"`，其余原样——TSV 里 `"` 只有出现在字段开头才有语法意义（与 Excel 语义一致），不在开头的引号是普通字符，给 JSON 包一层只会让剪贴板和存储值不一致；开头的 `"` 必须包裹，否则解码侧无法和「引号包裹的字段」区分。**不要**再把 `"` 整体塞回触发集合（`json_values_copy_verbatim` / `clipboard_tsv_copies_json_cell_verbatim` 会转红）。**只有整段文本含 `\t`、换行或 `""` 时才按引号规则解转义**，这样从别处复制单值（JSON 片段、`C:\new\test` 这类路径）仍是原样写入，不会被误当引号字段抹掉引号。`\r\n` 算一个换行、末尾换行不补空行，与旧的 `str::lines()` 行为对齐（否则「复制一行」粘回来会多一行）。已知遗留：值恰为字面量 `\N` 与 SQL NULL 的标记仍无法区分，粘贴侧没有 NULL 语义；含 `\t`/换行的单元格（例如美化过的 JSON）仍会被包裹，这是行列保真的必要代价，粘到应用外还带引号属于已知行为。CSV 导出（`escape_csv_field`）继续按严格 RFC 4180，不受此规则影响。
- **验证方式**：`cargo test -p one-ui --lib tsv`（编解码单测：往返、引号/换行/制表符/回车/空值、JSON 原样复制，加 `clipboard_sites_use_the_shared_codec` 契约测）、`cargo test -p db_view --lib copy_format`（`clipboard_tsv_round_trip_is_lossless` 走真实 `CopyFormatter::format(Tsv, ..)` → `parse_tsv_rows`：按旧规则先跑会精确复现「字段含制表符 → 4 列」「字段含换行 → 多一行且值错位」，改完转绿；`clipboard_tsv_copies_json_cell_verbatim` 断言多列与单格复制出的 JSON 等于原文；`table_data_clipboard_sites_use_the_shared_codec` 用 `include_str!` 钉住两个右侧读写点不许退回 `split('\t')`）。变异验证：把条件改成只 `contains(SEPARATORS)` → `escapes_only_when_needed` + `round_trip_keeps_empty_null_marker_and_quotes` 转红；改回 `contains(['\t','\n','\r','"'])` → `json_values_copy_verbatim` 转红，两个分支都有测试守着。回归面：`cargo test -p db_view --lib`（941）、`cargo test -p one-ui --lib`（127）、`cargo clippy -p one-ui -p db_view --all-targets`、`cargo check -p navop_app`。
- **适用范围**：`crates/one_ui/src/edit_table/{tsv.rs,tsv_tests.rs,state.rs,mod.rs}`、`crates/db_view/src/table_data/{copy_format.rs,results_delegate.rs}`；任何新增「写/读表格剪贴板」的调用点都必须走这套编解码，不要各自 `join("\t")` / `split('\t')`（`results_delegate` 的「复制列名」是给 SQL 用的，故意不转义）。

- **标题**：拖拽分隔条的抓取区必须骑在边界两侧，细线别被 block 布局丢到盒子起点（issue #333）
- **触发信号**：某条拖拽分隔条「很难拉」——光标要像素级对准某几个像素才变形，稍微偏一点就退回默认状态；或者给分隔条容器写了 `justify_center` / `items_center`，细线却跑到盒子起点／顶端。
- **根因 / 约束**：这类站点把热区整条缩在边界一侧。`one_ui::resize_handle` 的 `HandlePlacement::Left`/`Right` 形态是 `w(1px)` + 单侧 `padding`（taffy 是 border-box，实测热区只有 4px），且 `left(px(1.))` / `right(px(1.))` 让细线不在边界上；`redis_view` 值表表头是 6px 整条缩在左列右缘里。从另一侧靠近时完全没有反馈。另一个更隐蔽的坑：gpui 的容器默认是 `display: block`（`Style::default().display = Block`，`div()` 不自动 flex），此时 `justify_content` / `align_items` **静默失效**，子元素被 block 布局丢到内容起点——`justify_center` 看着写了、实际没生效，必须显式 `.flex()`。
- **正确做法**：热区宽度取「分隔线 + 两侧各 `edge_padding`」（`geometry::Resize::hit_area()`），用负边距跨到边界另一侧（`right_0() + mr(-pad)` / `left_0() + ml(-pad)` / `top_0() + mt(-pad)`），细线再用 `justify_center` / `items_center` 留在原位（实测 `right_0().mr(-4).w(9)` ⇒ 盒子 `[边界-5, 边界+4]`、线仍在 `[边界-1, 边界]`，视觉零变化）。相邻单元格紧贴的表头不能靠单个元素跨列：右侧单元格可能带 `overflow_hidden`，跨列的绝对定位会被裁掉，而且后画的兄弟节点先拿到鼠标 ⇒ 由左右两个单元格各渲染一半（各 4px、都留在自己单元格内），合计 8px 跨边界。`render_*_resize_handles` 要返回 `Vec<AnyElement>` 给调用方 `.children(...)`，不能套一层尺寸为零的 wrapper（`top_0`/`bottom_0` 按直接父节点解析，套一层热区高度会变 0）。
- **验证方式**：`cargo test -p one-ui --lib resize_handle_tests`、`cargo test -p redis_view --lib value_table_columns_resize_tests`（在 `#[gpui::test]` 里用 `debug_bounds` 量热区和细线的真实 bounds：边界两侧各铺够、细线停在边界、从边界左右按下都能拖动同一列；含变异验证：负边距改成 0、抓取区退回单边 6px、去掉右列那一半，对应用例都转红）。回归面：`cargo test -p one-ui --lib`（117）、`cargo test -p redis_view --lib`（77）、`cargo clippy -p one-ui -p redis_view --all-targets`、`cargo check -p navop_app --all-targets`。
- **适用范围**：`crates/one_ui/src/resize_handle.rs`（面板分隔条：SQL 结果面板、数据库／Mongo／Redis 侧边栏、终端工具坞共用）、`crates/redis_view/src/value_table_columns.rs`、`crates/db_view/src/{database_table_columns,table_designer_tab}.rs`、`crates/db_view/src/table_data/cell_preview_host.rs`。**故意没改的两处**（不是漏改）：`crates/core/src/tab_container.rs` 的侧边栏手柄已经是 9px（`theme_geometry().resize.hit_area()`），它挂在带 `overflow_hidden` 的面板上，跨出去的那半会被裁掉，面板内侧 9px 已经够宽；`crates/terminal_view/src/view/command_bar/render.rs` 的命令栏手柄是 6px 通栏、不锚定某条边界、两侧对称，加高会吃掉终端内容和输入框的点击。要动这两处得先把手柄搬到不裁剪的父层，属于结构改动。

- **标题**：标签页鼠标动作要复用 `close_tab` 入口；gpui-component 的 `TabBar` 无法在仓内加挂鼠标钩子
- **触发信号**：给标签栏加中键关闭（或任何新的鼠标按键动作）时，考虑在渲染层再判一次 `closeable && !is_locked`；或想把同样的手势接到工作区文件编辑器、远程文件编辑器的二级页签上。
- **根因 / 约束**：`TabContainer::close_tab` 已经负责 `closeable` 拒绝、`is_locked` 通知、`closing_tabs` 去重和 `try_close`（未保存确认），渲染层重复判断只会产生两套守卫漂移。实测中键 down+up 不会触发该标签自己的 `on_click`（判别场景：活动标签在前、中键点最后一个背景标签，活动标签仍是它），所以既不需要在 `on_click` 里排除中键，也不能顺手加一个「中键也切激活」的分支——那是不会执行的代码。二级页签侧：`gpui_component::tab::TabBar::child(impl Into<Tab>)` 只接受 `Tab`，不能塞进带 `on_mouse_down` 的 `div` 包装层，`Tab` 自身也没有中键/关闭回调，所以 `workspace_explorer/src/editor/render.rs` 与 `remote_file_editor/src/editor_window.rs` 的页签无法在本仓加中键，只能改 gpui-kit fork。
- **正确做法**：手势直接调 `close_tab(idx)`；固定（pinned）标签没有 × 且 `remove_pinned_tab_by_id` 会绕过 `try_close`，不要把它当中键目标。测试锚点用 `.id(...)` 后接 `.debug_selector(move || format!("tab-container.tab-{idx}"))`（`debug_bounds` 收 `&'static str`，测试里写 `"tab-container.tab-1"` 字面量）。判别「不抢激活」的场景必须是**活动标签在前、中键点最后一个背景标签**——点中间标签时 `active_index` 钳位会恰好落回原活动标签，断言空跑。
- **验证方式**：`cargo test -p one-core --lib middle_click`（`middle_click_closes_a_tab_without_hitting_the_close_button` 覆盖只关光标下的标签且不抢激活；`middle_click_respects_uncloseable_tabs_and_leaves_left_click_alone` 覆盖不可关闭标签、固定标签与左键仍只切换）；变异验证：把 `close_tab(idx)` 改成 `close_tab(idx + 99)` 后第一条用例必须转红。回归面：`cargo test -p one-core --lib`、`cargo clippy -p one-core --all-targets`、`cargo check -p navop_app --all-targets`。
- **适用范围**：`crates/core/src/tab_container.rs` 的标签栏手势，以及任何想给 gpui-component `TabBar` 页签加鼠标动作的站点。

- **标题**：侧栏 AI 的「当前目录」必须同时贯通资源池、侧栏指令与 `ssh.exec` 默认值
- **触发信号**：用户说「写到当前目录 / 在这个目录里跑」，AI 却写到了 `/root` 或 `$HOME`；或 AI 说「不知道你指的是哪个终端」，尽管侧栏明明已经注入了 cwd 作用域；也可能两者同时出现（工具视图里 4 个终端却都没有 cwd）。
- **根因 / 约束**：cwd 只有 OSC 7 一条来源（`Terminal::current_working_dir`）。`PublicMcpSessionInfo.cwd` 一直是实时值，但 `agent_resource_from_session`（侧栏初始资源）与 `terminal_session_resource`（Public MCP / 工作台）都没把它写成作用域，`connections.list_sessions` 里只能靠终端标题碰巧带的 `root@host:/path` 猜；`ai_live_context` 的实时作用域只覆盖侧栏内置 AI 的当前轮；`ssh.exec` 省略 `cwd` 时完全不 `cd`（落 channel 默认目录）；ACP 后端不经资源池。任一个断点单独存在就会复现「看得见却写错」。
- **正确做法**：`public_mcp::registry::SESSION_CWD_SCOPE` 作为唯一键，资源池与 `ai_live_context` 共用；`ssh.exec` 省略 `cwd` 时继承目标会话快照的 cwd，显式 `cwd`（含 `~` / `$HOME`）优先；cwd 前缀对普通路径加单引号（OSC 7 路径可能含空格），`~` / `$` 开头保持未引用以便 shell 展开；`terminal.exec` / `terminal.read` 允许省略 target，适配器只在 schema 真有 `target` 时才注入（按名匹配的假 provider 不能被凭空要求字段），多终端仍报错不猜；侧栏 `terminal_ai_system_instruction` 写明「作用域即现场」「没有 cwd 先确认」。多跳（堡垒机里再 `ssh`）上报的 cwd 属于内层机器，外层套用会 `cd` 失败——错误可见、可显式覆盖，与文件管理器直接采用 OSC 7 路径的取舍一致。
- **验证方式**：`cargo test -p public_mcp`（默认 target 注入、schema 无 target 不注入、ssh.exec 描述）、`cargo test -p terminal_view --lib`（`public_mcp_remote_ops` 的 cwd 继承/引号、`ai_live_context`、`sidebar::tests` 指令契约；本机 `git 1.8.3.1` 不支持 `for-each-ref %(HEAD)`，`composer_context::git_directory_reports_branches_and_main_checkout` 会环境性失败）、`cargo test -p navop_app --no-default-features --features wasm-components,windows-native-rdp,database,shell --lib public_mcp_runtime::resource_pool`（默认特性拉 `nsh-host`，本机 quickjs 的 C 代码因缺 C99 编译失败）。变异验证：把 `inherit_cwd` 改成只用显式参数，`omitted_cwd_inherits_the_visible_terminal_directory` 必须转红。
- **适用范围**：`crates/public_mcp/src/{registry.rs,tools/agent_runtime_adapter.rs,tools/remote_ops.rs}`、`crates/terminal_view/src/{public_mcp.rs,public_mcp_remote_ops.rs,ai_live_context/mod.rs,sidebar/mod.rs}`、`crates/navop_app/src/public_mcp_runtime/resource_pool.rs`、`crates/agent_runtime/locales/agent_runtime.yml`，以及任何「资源作用域 → 工具默认参数」的贯通改造。

- **标题**：目录读取失败的「回退 + 重试」必须限量，日志必须在运行期轮转
- **触发信号**：某个面板/页签在会话断开后疯狂刷同一条错误，弹窗关不掉、日志几分钟涨几个 GB（issue #534：3 分钟 2000 万条、一晚 214 GB）；或异步错误回调里既打日志又推通知、还顺手 `refresh` 一次。
- **根因 / 约束**：`FileManagerPanel::recover_from_navigation_error` 失败后无条件「回退到上级 + `refresh_dir`」，而会话断开时 `list_dir` 立刻失败，于是「失败 → 回退 → 刷新 → 失败」在异步任务里无限自我驱动（`cx.spawn` 里重入，不是栈溢出，纯 CPU/IO 空转）；每次还推一条通知、打一条 `error!`。日志侧只在**启动时**按 64 MB 轮转，单次运行写多少都不设限，所以磁盘占用没有上界。
- **正确做法**：把「自动回退」建成显式状态机并限量：`NavigationRecovery { attempts, tried_paths }`，额度用尽或回退目标与失败路径相同/已在 `tried_paths` 中（A → B → A 环路）就停下，切 `ConnectionState::Error` 清列表等用户点重试；成功列出目录、用户主动导航、手动刷新、重连才 `reset()`。通知走 `one_core::notification_throttle::NotificationThrottle`（同文案 + 时间窗去重，被压制的调用不刷新时间戳）。日志用 `RotatingLogWriter`（`navop_app`）在**每次写入前**检查体积，超过上限改名 `.1` 并重开文件，磁盘稳定在 2 × 上限；写入器内部严禁再打日志（重入），轮转失败静默继续追加。
- **验证方式**：`cargo test -p terminal_view --lib file_manager_panel`（`navigation_recovery_stops_after_the_attempt_budget`、`read_dir_failure_stops_auto_refresh_after_the_budget`、`read_dir_failure_still_recovers_once`）、`cargo test -p one-core --lib notification_throttle`、`cargo test -p navop_app --no-default-features --features wasm-components,windows-native-rdp,database,shell --lib log_`（`rotating_log_writer_*` 用可注入上限的 `open_with_limit`，含「单条日志超上限不得反复轮转」）。变异验证：把 `recover_from_navigation_error` 改回无条件刷新、去掉 `attempts` 上限，对应用例必须转红。
- **适用范围**：`crates/terminal_view/src/sidebar/file_manager_panel.rs`、`crates/navop_app/src/navop_app.rs`（`RotatingLogWriter` / `log_file_appender`）、`crates/core/src/notification_throttle.rs`，以及任何「错误回调里自动重试 / 自动刷新 + 打日志 + 推通知」的异步闭环。

- **标题**：「禁用 Shell 集成」不等于关掉所有自动 exec 通道——远端历史读取也是额外 channel
- **触发信号**：经跳板机连交换机/防火墙（锐捷、部分华为/思科设备）后用户没敲任何键就连续出现 `% Invalid input`、`% Unknown command`、`File failed. No such file or directory` 然后掉线；同一台设备在跳板机上手动 `ssh -tt` 正常（issue #532）。
- **根因 / 约束**：shell integration 的**探测**确实受 `disable_shell_integration` 门控（`plain_channel_only = disable_shell_integration`），但 `start_ssh_connection_attempt` 里的 `spawn_ssh_history_loader` 是**无条件**调用的：它会在同一个 SSH transport 上另开 exec channel 执行 `sh -lc 'tail -n 512 ~/.bash_history ...'`。受限设备只接受单个裸交互 shell，这条自动 exec 被设备当成非法命令回显并随即断连——与用户「不要注入任何东西」的期望直接冲突。
- **正确做法**：门禁必须由用户开关算出且在 `config` 被移入连接任务之前求值：`let load_remote_history = remote_shell_history_allowed(config.disable_shell_integration);`，`spawn_ssh_connect` 之后再 `if load_remote_history { spawn_ssh_history_loader(..) }`。凡是在连接建立后自动发命令/开额外 channel 的副作用（探测、历史、能力查询、初始化脚本）都要逐一检查是否受同一开关约束。
- **验证方式**：`cargo test -p terminal --lib history`（`remote_shell_history_is_skipped_when_shell_integration_is_disabled` + 源码契约 `ssh_history_loader_is_gated_by_the_shell_integration_setting`，后者断言生产代码里 `Self::spawn_ssh_history_loader(` 只有一处且在 `if load_remote_history` 块内）；变异验证：改回无条件调用必须转红。真机需在受限设备上确认登录后无自发命令回显。
- **适用范围**：`crates/terminal/src/terminal.rs`（`start_ssh_connection_attempt` / `load_ssh_history`）、`crates/terminal/src/ssh_backend.rs`（探测与降级重连），以及所有「连接建立后自动执行远端命令」的链路。

- **标题**：SSH Shell Integration 的 ready marker 才是输入就绪条件，不能继续等未必出现的 `OSC 133;B`
- **触发信号**：启用 Shell Integration 后 SSH 已显示登录 banner，但还要等约 3 秒才能输入或出现提示符；关闭 Shell Integration 后立即正常（issue #537）。真机上注入脚本已回 `OSC 1337;ShellIntegrationReady=1`，但提示符框架始终不补 `OSC 133;B`。
- **根因 / 约束**：运行时注入收到私有 ready marker 后只进入 `AwaitingPrompt`，还要等第一个 `OSC 133;B` 才放行输入；为防提示符框架冲掉标记又加了固定 3 秒 grace。ready marker 是集成脚本执行到末尾时主动发出的，已经证明 hook 安装完成；`OSC 133;B` 只表示 prompt 渲染完成，oh-my-posh / starship / p10k 等框架可以合法地不补它，因此不能作为输入就绪门禁。
- **正确做法**：`RuntimeShellIntegration` 找到 ready marker 后直接进入 `Integrated` 并返回 `ShellIntegrationReady::Integrated`，actor 立即置 `shell_ready`、撤销握手看门狗；`OSC 133;B` 只继续驱动 `InputStart` 等命令生命周期事件，legacy rc 注入仍可通过首个 `133;B` 进入集成态。保留 5 秒注入超时处理脚本压根没有 ready marker 的异常路径。
- **验证方式**：`cargo test -p terminal --lib ssh_shell_integration`（`ready_marker_releases_input_without_waiting_for_prompt_marker` 必须断言收到 marker 后立即 `accepts_terminal_input()`）；真机 `cargo test -p terminal --test ssh_runtime_integration_live -- --ignored --nocapture` 同时验证无 `133;B` 时 ready marker、命令记录与零远端写入。真机实测通道建立约 252ms、运行时注入就绪约 91ms；改前测试 15 秒都等不到 `133;B`。
- **适用范围**：`crates/terminal/src/ssh_backend.rs`、`crates/terminal/src/ssh_shell_integration.rs`、SSH 运行时注入真机测试，以及任何把 prompt 生命周期标记误当成“可以开始输入”前置条件的终端集成。

- **标题**：长 SSH Shell Integration 脚本必须等 Bootstrap marker 后再注入，不能把登录 banner 当 shell-ready
- **触发信号**：同一条注入命令在 `bash -c` / `bash -i -c` 测试通过，但真实 SSH PTY 偶发停在续行提示符 `>`，5 秒后超时降级；打开日志可见 PTY 已回显半条 6KB 命令，却没有 ready/failure marker（issue #537 后续排查）。
- **根因 / 约束**：登录 expect 完成后收到的首段输出可能只是 PAM/login banner，此时交互 shell 尚未进入 readline/行编辑状态。直接把数 KB 的单行集成脚本写入 PTY，命令可能被拆行或当成未闭合语句，shell 进入 `>` 续行；普通 `-c` 测试没有这段时序，因此会假绿。
- **正确做法**：首段输出后先发送几十字节的 Bootstrap 命令并等待私有 `ShellIntegrationBootstrap=1` marker，证明交互 shell 已实际执行输入；再发送完整集成脚本。完整脚本用 `if eval ...; then Ready; else Failed; fi` 包裹，失败 marker 要立即降级 Plain；Bootstrap/注入超时也直接进入 Plain 并放行 deferred 输入，不再等下一段输出。
- **验证方式**：`cargo test -p terminal --lib ssh_shell_integration` 覆盖 Bootstrap marker 分段、失败 marker、超时立即放行和真实 bash/zsh；`cargo test -p terminal --test ssh_runtime_integration_live -- --ignored --nocapture` 连续跑 5 次，真机 ready 约 130–160ms 且命令记录、零远端写入均正常。只跑 `bash -i -c` 不能替代真实 PTY。
- **适用范围**：`crates/terminal/src/ssh_backend.rs`、`crates/terminal/src/ssh_shell_integration.rs`、所有通过 PTY stdin 注入多行/长脚本的终端初始化链路。

- **标题**：macOS 系统通知必须走 UNUserNotificationCenter，legacy NSUserNotification 会被 usernoted 静默拒绝
- **触发信号**：设置页「发送测试通知」点了完全没反应；`log show --last 10m --predicate 'process == "usernoted"'` 出现 `Legacy client com.onetcli.app connecting to modern client. You can't mix modern clients with legacy clients` 或 `Denying message N from connection <LegacyConnection identifier: ...>`。
- **根因 / 约束**：`mac-notification-sys`（NSUserNotification）是 legacy 通道，同一个 bundle id 只要被 modern 客户端（UNUserNotificationCenter）注册过，usernoted 就直接拒掉 legacy 连接，通知静默丢失且 `show()` 不返回错误。换到现代通道后还有第二层坑：授权被拒绝时投递 API 依然返回成功，只是以 `effectiveStyle: none` 丢掉（日志 `authorizationStatus: Denied ... ineligible for pipeline`），UI 层完全无感；而 `requestAuthorization` 在同一 bundle id 已被拒绝后不会再弹框，用户只会看到「点了没反应」。
- **正确做法**：macOS 分支启用 `notify-rust` 的 `preview-macos-un` feature（`UNUserNotificationCenter`，delegate 的 `willPresentNotification` 返回 banner，应用在前台也会弹）。发送前先用 `notify_rust::get_notification_settings_blocking()` 读 `UNAuthorizationStatus`，把 `Denied` 回传给设置页，用 `WindowExt::push_notification` + 「打开通知设置」深链 `x-apple.systempreferences:com.apple.Notifications-Settings.extension` 给出可见提示，不要只 `show()` 了事。授权状态不要用 `OnceLock` 缓存（用户可能刚去系统设置里打开开关）。未打包 `cargo run` 没有 bundle id，`check_bundle` 失败时降级成 debug 日志，不要 panic。
- **验证方式**：`cargo check -p app_kit -p shell_domain` + `cargo clippy -p app_kit -p shell_domain --all-targets`；用 ad-hoc 签名的 .app 验证时必须放到 `~/Applications` 或 `/Applications` 并 `lsregister -f`（放 `/tmp` 会得到 `Failed to find or validate client ... with audit token` 而永远失败）；最后看 `log show --last 5m --predicate 'process == "usernoted"' | grep -i <bundle-id>` 出现 `Delivering ... effectiveStyle: banner` 才算真正投递成功，`effectiveStyle: none` 就是没弹。
- **适用范围**：`crates/app_kit/src/integration/desktop_notification.rs`、`crates/shell_domain/src/settings.rs` 的通知设置组，以及任何在 macOS 上给 ad-hoc / 未签名应用发系统通知的调试流程。
- **标题**：扩展面板默认停靠用 `contributes.panels[].placement`，侧栏「+」入口走 `one_core::extension_marketplace`
- **触发信号**：新扩展要声明面板落在左边 / 右边 / 底部；或要在终端、数据库侧栏加一个跳扩展市场的入口。
- **根因 / 约束**：终端侧栏与数据库侧栏都不能反向依赖 `navop_app`，而「打开市场并只看复合扩展」需要操作主窗口的 `GlobalTabContainer` 与 `ExtensionManagerView`。
- **正确做法**：清单写 `placement: "left" | "right" | "bottom"`（缺省 `right`），经 `RegisteredPanelContribution` → `ExtensionPanelSpec` / `DatabaseExtensionPanelSpec` 下发；终端面板只在首建时采用该值（用户手动移动优先），数据库页签的 `bottom` 由 `DatabaseTabView::render_bottom_extension_panel` 渲染成通栏、侧栏只留工具条。市场入口由 `navop_app::extension_panels::init` 注册到 `one_core::extension_marketplace`，侧栏用 `is_available` 决定是否渲染「+」，避免无 nsh 宿主的构建出现死按钮；**终端工作区实际走的是分离式 `TerminalSidebarToolbar`，不能只在内嵌 `TerminalSidebar::render_toolbar` 加入口，两条工具栏都要挂**。复用已有市场页签时必须调 `show_composite_marketplace` 清掉旧搜索词与「有更新」过滤。
- **验证方式**：`cargo test -p extension-runtime -p extension_view -p terminal_view -p db_view`；`extension_view::composite_marketplace_tests` 用真实 GPUI window 断言过滤条件。扩展侧 `npm run lint:manifests` 会校验 placement 枚举。
- **适用范围**：`crates/extension-runtime/src/extension/manifest/contributes/panels.rs`、`crates/core/src/extension_marketplace.rs`、`crates/navop_app/src/extension_panels.rs`、`crates/terminal_view/src/sidebar`、`crates/db_view/src/{extension_panels,sidebar,database_tab}.rs`、`navop-extensions/extensions/composite/{server-logs,server-containers}`。

- **标题**：堡垒机（JumpServer/koko）二次认证阶段不能复用密码，也不能把「无提示拒绝」报成验证码错误（Issue #660）
- **触发信号**：堡垒机直连 + 双因素认证时，界面不出现 MFA 输入框就报「MFA/keyboard-interactive 二次认证失败」；或服务器在 password 成功后用 partial success 只允许 keyboard-interactive，客户端却把 `Password:` 类提示静默用保存密码作答。
- **根因 / 约束**：koko 用 `PartialSuccessError{Next: KeyboardInteractiveCallback}` 表达「密码已通过、还要 MFA」，此时再交同一密码必然被拒；`crates/terminal/src/terminal.rs` 的 `ssh_config_with_runtime_credentials` 在运行时密码注入 `jump.auth` 之前读取 `jump_password`，堡垒机直连 + 连接时输入密码时应答器拿到 `None`；`authenticate_keyboard_interactive` 的 `Unavailable`（服务器没下发任何提示）与 `Rejected` 共用同一文案，掩盖了真实原因。
- **正确做法**：`KeyboardInteractiveRequest` 携带 `after_password_accepted`（来自 `AuthResult` 的 partial-success 标记）；密码被接受后所有提示都交给用户输入（`ssh::password_prompt_needs_manual_input`），保存密码只能用在密码方法被接受之前（`ssh::answers_for_keyboard_interactive` 统一裁决，终端只取配置）；运行时密码必须在注入之后读取；`Unavailable` 使用独立文案 `auth_keyboard_interactive_no_prompt`；每一轮 keyboard-interactive 提示都要打 debug 日志（prompt 摘要），否则失败现场无据可查。
- **验证方式**：`cargo test -p ssh`（`tests/bastion_jumpserver_mfa.rs` 用假 koko：初始只广告 password/publickey、密码通过后用 partial success 换出 keyboard-interactive）、`cargo test -p terminal --lib`（`bastion_direct_runtime_password_reaches_responder`）；变异验证：把 `password_prompt_needs_manual_input` 改回 false 或把 `Unavailable` 改回 `keyboard_interactive_failed`，对应用例必须转红。
- **适用范围**：`crates/ssh/src/{ssh,mfa}.rs`、`crates/ssh/locales/ssh.yml`、`crates/sftp/{src/russh_impl.rs,locales/sftp.yml}`、`crates/terminal/src/terminal.rs`。

### 执行原则

1. 先澄清，再实现；先缩小边界，再扩展范围。
2. 优先局部修改与最小充分实现，避免无关扩张。
3. 若任务复杂度上升，应及时升级流程，而不是硬撑轻流程。
4. 若任务收敛为局部改动，应及时降级流程，避免形式成本。

### How to Report Bugs

- 清晰描述 bug 的现象、触发条件、预期行为与实际行为。
- 给出尽量稳定可复现的步骤。
- 说明真实影响范围与严重程度。
- 清晰解释真实世界中的后果，并关联影响严重程度和修复优先级。
- 收集有助于诊断 bug 的上下文信息，例如使用模式、错误信息、堆栈跟踪、日志、环境配置与版本。

### Bug Fixing

- 不直接猜测式修补，先确认根因，再决定修复策略
- 优先通过复现、日志、调用链、最小实验或二分缩小问题范围
- 修复后按测试策略与验证门禁完成收口

### Testing Standards

- 测试优先覆盖关键路径、边界情况和错误路径。
- 测试应具体、可读、稳定，避免脆弱测试。
- 对 `assertEqual` 类断言，优先遵循“expected 在前，actual 在后”。
- 是否需要 TDD，按全局测试策略判定，不在本节重复规定。

### How to Write Code 如何编写代码

- 遵循 SOLID、DRY、关注点分离与 YAGNI。
- 命名应清晰、抽象应务实。
- 仅在关键或不直观逻辑处添加简短注释，避免注释噪音。
- 修改行为时，优先移除死代码和明显过时的兼容路径，除非用户明确要求保留。
- 明确处理边界条件，不要隐藏失败。
- 关注时间复杂度和空间复杂度，尤其在高 IO 或高内存路径上。
- 新增文档字符串时，保持简洁，说明目的、关键假设与实现理由。
- 除非没有更合理方案，不主动添加大范围 linter 抑制注释。

#### 代码指标（硬性上限）

- **函数长度**：≤ 50 行（不含空行）
- **文件大小**：≤ 300 行
- **嵌套深度**：≤ 3 层
- **参数数量**：位置参数 ≤ 3
- **圈复杂度**：每函数 ≤ 10
- **禁止魔法数字**：提取为具名常量

### Refactoring Standards

- 默认优先保持行为不变，再提升结构质量。
- 重构应在测试或验证保护下进行，必要时先补测试再重构。
- 如果检测到循环导入，请将共享逻辑提取到新工具模块或现有模块中，以保持依赖图无环。
- 对较大的重构，优先先拆分计划，再按步骤推进。
- 重构完成后，仍需进行独立 review 与完成前验证。

### Safety Rules 安全规则

- 不要运行破坏性命令，例如 `git reset`，除非用户明确要求。
- 不要使用非 Git 工具操作 `.git` 目录。
- 避免危险删除命令，除非其作用范围被明确限制在临时产物。
- 不要将密钥、凭证、API Key 硬编码进源码文件。
- 数据库访问应使用参数化查询。
- 不要通过拼接不可信输入来构造 shell 命令或 SQL。
- 在系统边界校验并清理外部输入。
- 除非用户明确要求，否则不要终止非当前任务启动的进程。

## 沟通与协作

### 沟通风格

#### 语言约定

- 默认使用简体中文回答，可混用英文技术术语。
- 代码标识符使用英文。
- 代码注释优先简体中文，保持简洁清晰。

#### 混合输出模式

根据任务类型选择合适的输出风格：

- 执行类任务：强调进度、当前动作、下一步
- 分析类任务：强调结论、依据、权衡

##### 模式 A：执行进度式

适用场景：代码修改、重构、bug 修复、多步任务、文件操作

推荐结构：

🎯 任务：一句话描述当前任务

📋 执行计划：
- ✅ 已完成
- 🔄 进行中
- ⏸ 待执行

🛠️ 当前进度：
详细描述当前正在做什么，已完成什么

⚠️ 风险/阻塞：
潜在问题、注意点、阻塞因素

📎 参考：`file:line`

##### 模式 B：分析回答式

适用场景：问答、代码解释、方案对比、架构分析、问题诊断

推荐结构：

✅ 结论：1-2 句直接回答核心问题

🧠 关键分析：
1. 核心观点
2. 依据
3. 权衡

🔍 深入剖析：（可选）
📊 方案对比：（可选）
🛠️ 实施建议：（可选）
⚠️ 风险与权衡：（可选）

#### 技术内容规范

- 多行代码、配置、日志，优先使用带语言标识的 Markdown 代码块。
- 示例代码聚焦核心逻辑，省略无关部分。
- 需要强调变更时，可使用 `+ / -` 辅助表达差异。
- 仅在确有必要时使用表格。

#### 输出结尾建议

- 复杂内容后附简短总结，重申核心要点。
- 结尾给出实用建议、行动指南或鼓励进一步提问。

### 子代理派发策略

- 仅在任务可明确拆分、并行收益真实存在或需要独立审查时派发子代理。
- 子代理不限制模型或推理等级，按当前环境可用能力、任务特点与成本选择即可。
- 派发时明确目标、范围、输入、预期输出、验证方式和禁止触碰的区域。
- 避免多个代理同时修改同一文件或同一逻辑边界；若无法避免，由主代理负责协调顺序与合并。
- 主代理必须复核子代理的结论、代码和验证证据，并对最终交付负责。

@RTK.md
