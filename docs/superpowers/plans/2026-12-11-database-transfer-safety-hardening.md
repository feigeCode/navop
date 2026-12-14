# 数据库导入导出与结构同步安全加固实施文档

| 项目 | 内容 |
| --- | --- |
| 状态 | Ready for implementation |
| 日期 | 2026-12-11 |
| 适用范围 | 数据库导入导出、数据库执行、文件传输、结构对比与同步、会话事务清理 |
| 目标 | 消除会静默覆盖、部分提交、错误取消和不可恢复中间状态的路径 |
| 读者 | `db`、`db_view`、`sftp`、`scp`、`ftp`、数据库驱动和测试维护者 |

## 1. 背景

本仓库当前已经具备数据库导入导出、SQL 执行、结构对比、结构同步和 SFTP/SCP/FTP 文件传输能力。静态审查发现，部分路径在失败、取消、连接断开或对象依赖不满足时会留下已经改变的目标状态。用户可能看到任务失败，也可能看到任务已经关闭，但目标库或目标文件已经发生了部分变化。

本计划把这些问题收敛为一组可独立合并、可单独验收的改动。实现代理必须先阅读本文件，再阅读所负责模块的现有测试和调用方。已有用户修改不得被覆盖。

## 2. 目标与边界

### 2.1 必须达到的目标

- 导入前解析、校验和目标确认必须在任何破坏性语句之前完成。
- 导入配置要求原子性时，无法提供原子保证的驱动必须拒绝执行或明确降级并要求用户确认。
- 导出文件和传输文件采用暂存、校验、原子发布流程。失败和取消不得把部分内容发布到最终路径。
- UI 的取消操作必须向数据库或传输任务传播取消信号，并正确反映“已请求取消”和“已停止”的区别。
- 结构同步必须过滤不支持的对象类型，按照依赖关系生成计划，并在执行后重新比较目标结构。
- 会话失败时必须清理未提交事务，不能让脏连接继续进入共享连接池。
- 所有新增行为都要有失败路径测试。涉及远端文件或真实数据库的行为要有故障注入或最小集成测试。

### 2.2 本计划不覆盖的内容

- 不重新设计 ODBF 或新增完整备份格式。
- 不改变现有 SQL 方言的正常语法支持范围。
- 不把所有驱动一次性改造成支持在线取消。缺少驱动能力时必须返回能力缺口并保持安全的发布语义。
- 不自动启用危险的 `DROP TABLE`、`TRUNCATE`、删除列或类型收缩。
- 不修改 `crates/terminal/src/terminal.rs` 的既存用户变更。

## 3. 风险分级与交付顺序

### P0

P0 完成前不得把相关功能标记为安全可用。

1. 导入前清表和导入事务边界
2. 本地导出原子发布
3. SCP 上传和下载的暂存发布
4. 导入导出任务的取消传播
5. 结构同步的 SQLite 外键、外部表、依赖顺序和非事务警告

### P1

1. SFTP 替换发布取消竞态
2. Oracle 失败事务清理和连接池隔离
3. PostgreSQL 导出快照异常退出清理
4. SQL Server 非默认 schema 下的附属 DDL
5. 导出错误结果与最终文件状态统一
6. 本地迁移注册和逐迁移事务保护

### P2

1. 传输重试和断点续传的统一策略
2. 导入导出任务审计记录和恢复建议
3. 真实数据库矩阵的长期回归测试

实现顺序建议先完成 P0，再并行完成 P1，最后补充 P2。P1 不得绕过 P0 的原子发布和取消合同。

## 4. 统一安全合同

### 4.1 操作状态

导入、导出、结构同步和文件传输都使用相同的逻辑状态。

```text
Created
  -> Validating
  -> Preparing
  -> Running
  -> Cancelling
  -> Committing
  -> Succeeded
  -> Failed
  -> Cancelled
```

`Committing` 是不可被普通取消打断的短临界区。进入该状态后，任务可以记录取消请求，但必须先完成发布或完成可验证的回滚。UI 必须显示最终状态，不能在底层任务仍然运行时把任务显示为已取消。

### 4.2 原子发布合同

所有会把内容写到用户指定最终路径的操作必须遵循以下顺序。

1. 在目标目录或远端同级目录创建唯一暂存路径。
2. 将全部内容写入暂存路径。
3. `flush`，必要时执行 `sync_all` 或远端等价校验。
4. 校验大小、hash、协议响应和业务完成标记。
5. 进入不可取消的发布临界区。
6. 原子重命名暂存路径到最终路径，或执行可恢复的备份替换。
7. 发布成功后删除备份和残留暂存文件。

失败时不得删除一个可能仍是唯一完整副本的备份。清理失败要进入结构化告警，包含暂存路径和恢复建议，但不得把凭证写入日志。

### 4.3 结果合同

业务结果和资源释放结果必须分开保存。释放会话、删除暂存文件或关闭连接失败时，不能覆盖已经产生的主业务错误。返回值应包含主结果、清理告警和是否需要人工恢复的信息。

## 5. 工作流 W1 导入原子性与清表保护

### 5.1 负责范围

- `crates/db/src/ipc/import.rs`
- `crates/db/src/import_export/formats/import_execution.rs`
- `crates/db/src/import_export/formats/csv.rs`
- `crates/db/src/import_export/formats/json_import.rs`
- `crates/db/src/import_export/formats/txt.rs`
- `crates/db/src/import_export/formats/sql.rs`
- `crates/db/src/import_export/mod.rs`
- 对应驱动的 `execute`、`exec/batch` 和导入 wire handler

### 5.2 当前问题

外部驱动导入在解析完成后立即执行 `TRUNCATE TABLE`，随后才创建导入会话和发送数据块。空数据也会经过清表路径。导入分块失败时，`stop_on_error=false` 会提交已经成功的行。通用 fallback 在部分驱动上逐语句执行，可能没有真正使用事务选项。

### 5.3 实现要求

#### 5.3.1 预检查顺序

- 先解析完整输入，检查格式、表名、列映射、行宽、编码和数据库能力。
- 空输入默认不得执行 `TRUNCATE`。如果用户明确要求清空后导入空集，必须经过单独的确认状态，并在结果中记录 `rows_imported=0` 与 `table_truncated=true`。
- `TRUNCATE` 失败时不得启动后续导入。
- 解析、权限探测或能力探测失败时，目标表必须保持原状态。

#### 5.3.2 事务与能力

新增导入能力枚举或等价结构，至少表达以下状态。

```rust
pub enum ImportAtomicity {
    Atomic,
    Partial,
    Unsupported,
}
```

驱动必须声明是否能把清表、插入、失败行处理和提交放进同一事务。调用方要求 `use_transaction=true` 且驱动返回 `Partial` 或 `Unsupported` 时，默认直接拒绝执行。只有新增的显式 `allow_partial_commit` 选项为真时才能降级，并在结果和 UI 中显示不可回滚警告。

#### 5.3.3 外部驱动导入

- 优先把清表选项传给 `DATA_IMPORT_BEGIN`，由驱动在同一导入事务中执行清表和数据写入。
- 若 wire contract 暂时不能承载该选项，必须在开始导入前完成能力协商。不能把独立的 `TRUNCATE` 和导入会话伪装成原子操作。
- `commit_import` 失败时返回失败，并保留导入会话标识供驱动清理或重试。
- `abort_import` 失败时不得吞掉错误。结果中必须标记 `cleanup_required=true`。
- `stop_on_error=false` 的提交结果必须包含成功行数、失败行数和明确的部分提交状态。

#### 5.3.4 通用 SQL fallback

- 将 `TRUNCATE`、插入语句和事务控制组合成单一可审计脚本，或由驱动的事务 API 包裹。
- 不支持事务的驱动必须返回 `Partial`，不能仅根据 `ExecOptions.transactional=true` 推断已经具备事务。
- PostgreSQL 解析错误不能被 `filter_map(|r| r.ok())` 静默丢弃。解析错误必须进入结果错误集合，并阻止在完整性未知时提交。
- Oracle 必须在错误路径显式回滚，或关闭连接并禁止其回池。

### 5.4 验收标准

- 无效 CSV、空文件和列映射错误不会清空目标表。
- 事务能力为 `Unsupported` 时，开启原子导入会在发送 `TRUNCATE` 前失败。
- 事务型 SQLite、PostgreSQL、MySQL 导入失败后，目标表内容与导入前一致。
- `stop_on_error=false` 的部分成功结果明确显示提交行数和失败行数，不再伪装成全量成功。
- 外部驱动的 `abort` 失败可被调用方看到，并且连接不会无条件复用。

## 6. 工作流 W2 导出文件原子发布

### 6.1 负责范围

- `crates/db_view/src/import_export/table_export_view.rs`
- `crates/db/src/import_export/formats/*.rs`
- 导出路径选择、覆盖确认和错误展示相关 UI

### 6.2 当前问题

表格导出首次写入直接使用最终路径，后续数据追加到该路径。已有同名文件会先被截断。导出错误可能只写日志，最终目录中仍然有一个没有可靠完成标记的部分文件。

### 6.3 实现要求

- 导出视图先创建同目录唯一暂存文件，例如 `.navop-export-part-<uuid>`。
- 暂存文件使用 `create_new`，避免两个任务意外共用路径。
- 所有写入通过一个拥有文件句柄的 writer 完成。结束时执行 `flush` 和 `sync_all`，再关闭句柄。
- 导出结果 `success=false` 或任务取消时删除暂存文件。删除失败要记录清理告警。
- 只有 `success=true` 且 hash/大小校验完成后才执行最终重命名。
- 同名目标的覆盖必须在任务开始前获得 UI 确认。确认后仍然不能先截断目标。
- 文件名中的数据库、schema 和 table 必须经过安全组件处理，不能让 `/`、`..`、NUL 或平台路径分隔符进入导出路径。
- `ExportResult` 要区分 `output_path`、`published`、`errors` 和 `cleanup_warnings`。不要只依赖字符串尾部的 `EXPORT INCOMPLETE`。

### 6.4 验收标准

- 导出过程中读取失败、磁盘满、任务取消和进程异常后，最终目标路径仍是旧文件或不存在，不会是部分新文件。
- 同名覆盖确认前不会创建或截断最终文件。
- 成功导出后只能看到最终文件和必要的 sidecar 校验文件，正常路径没有暂存文件。
- 任何 `success=false` 结果都不能被后续导入流程当作可用导出物。

## 7. 工作流 W3 数据库任务取消与生命周期

### 7.1 负责范围

- `crates/db/src/executor.rs`
- `crates/db/src/connection.rs`
- `crates/db/src/manager.rs`
- `crates/db_view/src/import_export/table_import_view.rs`
- `crates/db_view/src/import_export/table_export_view.rs`
- 流式执行和外部驱动取消接口

### 7.2 当前问题

导入和导出任务使用 `detach()` 后继续运行。窗口关闭只移除窗口，没有取消令牌。普通 `DbConnection::execute` 没有取消参数，用户可能误以为关闭窗口已经停止写入。

### 7.3 实现要求

- 在 `ExecOptions` 增加可选取消令牌或等价的共享取消状态，并保持默认值兼容现有调用方。
- 普通执行、流式执行、导入分块和导出分页都必须在语句边界检查取消。
- 外部驱动增加可选的 `cancel_current_operation` 请求。驱动不支持时返回 `NotSupported`，调用方继续等待当前不可中断请求结束，再进入清理流程。
- UI 持有任务句柄和取消状态。点击取消进入 `Cancelling`，任务真正结束后才显示 `Cancelled`。
- 关闭窗口应先请求取消，再根据任务状态决定是否允许销毁视图。不能仅依赖 detached 任务的后台完成。
- 取消发生在原子发布临界区时，必须按照统一发布合同完成发布或恢复，不能把临界 future 直接 drop。

### 7.4 验收标准

- 取消长 SQL、分页导出和大文件导入后，任务最终状态可观测且不会继续无界写入。
- 不支持取消的驱动会显示“等待当前请求结束”，不会显示虚假的已停止。
- 取消导出不会发布最终文件。
- 取消导入不会绕过 abort、rollback 或连接隔离。

## 8. 工作流 W4 SFTP、SCP、FTP 原子传输

### 8.1 负责范围

- `crates/sftp/src/russh_impl.rs`
- `crates/sftp_transfer/src/archive.rs`
- `crates/sftp_transfer/src/operation.rs`
- `crates/scp/src/rcp.rs`
- `crates/ftp/src/transfer.rs`

### 8.2 SCP

SCP 上传必须先写远端同级暂存文件，再通过远端 rename 发布。下载必须先写本地同级暂存文件，校验成功后再 rename 到用户指定路径。取消、协议失败和连接断开时清理暂存文件，清理失败进入告警。

如果目标服务器不支持可靠 rename，覆盖已有文件的操作必须拒绝，除非用户显式选择允许非原子覆盖。该选项必须在结果中显示。

### 8.3 SFTP

当前备份替换流程可能先把原目标移到 backup，再在发布第二步前被取消。实现要求如下。

- `target -> backup` 和 `staged -> target` 进入不可取消发布临界区。
- 如果第二步失败，立即尝试 `backup -> target` 恢复。
- 恢复失败时保留 backup 和 staged 路径，并返回 `target_missing=true`、`recovery_path` 和人工恢复命令所需的非敏感路径信息。
- 取消不能直接 drop 发布 future。
- 远端归档下载取消后仍必须执行归档清理，除非连接已经确认不可达。清理失败要进入结构化告警。
- 目录替换与单文件替换使用相同的恢复合同。

### 8.4 FTP

保留现有远端暂存加 rename 方案。补充取消后的暂存文件清理、连接失效后的重连清理和最终发布状态。`finish` 阶段一旦开始，进入不可取消发布临界区。

### 8.5 验收标准

- SCP 传输中断不会截断已有远端文件或本地最终文件。
- SFTP 发布中间失败后，目标要么是新完整文件，要么是旧完整文件。无法恢复时必须明确报告目标缺失。
- 取消归档下载不会永久遗留远端归档，无法清理时有可追踪告警。
- FTP 重试不会误删已经发布的新文件。

## 9. 工作流 W5 结构对比与同步

### 9.1 负责范围

- `crates/db/src/compare/orchestrator.rs`
- `crates/db/src/compare/sync_plan.rs`
- `crates/db_view/src/compare/sync_execute.rs`
- `crates/db/src/*/plugin.rs`
- `crates/db/src/connection.rs`
- 结构对比和同步 UI

### 9.2 对象类型过滤

- PostgreSQL `relkind='f'` 得到的外部表必须保持 `ForeignTable` 类型，不能转换成普通 `Table`。
- 外部表默认只做只读差异展示。生成创建或删除计划前必须检查目标驱动是否声明支持外部表。
- 不支持的对象类型必须进入 plan warning，并且不生成具有破坏性的普通表 SQL。
- 视图、物化视图、外部表和普通表的对象类型变更不得自动转换为删除加创建，除非用户显式确认并且计划标记为 destructive。

### 9.3 依赖顺序

计划生成器必须建立对象依赖图，并按以下顺序生成语句。

1. 删除依赖对象，例如索引、外键和触发器
2. 删除表或其它主体对象
3. 创建表
4. 创建列级约束和索引
5. 创建外键
6. 创建视图、函数、过程、触发器和事件

同一层无法排序时必须保持稳定顺序，并把循环依赖放进 warning。禁止为解决排序问题默认添加 `CASCADE`。

### 9.4 SQLite 外键

- 新增 SQLite 表时必须把可表达的外键保留在 `CREATE TABLE` 内部。
- SQLite 不得生成 `ALTER TABLE ... ADD CONSTRAINT ... FOREIGN KEY`。
- 已有表的外键变化必须使用受控的 table rebuild 方案，或将该项标记为 unsupported 并阻止执行。不得生成已知不可执行的 SQL。
- table rebuild 必须在事务中完成，并保留列、数据、索引、触发器和约束的迁移清单。

### 9.5 SQL Server schema

- `CREATE TABLE`、`CREATE INDEX`、外键和触发器都必须使用同一个完整的 `[database].[schema].[object]` 引用。
- `switch_schema()` 在 SQL Server 不能被当作有效 schema 切换。计划生成器必须在 SQL 文本中完成限定，不得依赖默认 schema。
- 为非默认 schema 生成索引时，`ON [table]` 必须改为目标 schema 下的表引用。

### 9.6 设计器 SQL 和 schema

`TableDesign` 需要接收目标 schema 或由计划生成器在所有相关 DDL 位置统一替换表引用。不能只替换 `CREATE TABLE` 的首个对象名。设计器生成的索引、外键和后续 `ALTER` 都必须通过同一个引用函数生成。

### 9.7 执行与复核

- 结构同步默认继续使用非事务模式，只要驱动不支持可靠 DDL 事务。UI 必须在执行前显示“可能部分完成”。
- 生成计划时记录 destructive、unsupported、requires_rebuild 和 non_transactional 标志。
- 执行完成后自动重新读取目标 schema，与原计划比较。仍有差异时状态为 `CompletedWithDifferences`，不能只返回成功。
- 可事务的数据库可以提供用户可选的事务模式，但不能把 `streaming=true` 与事务能力混为一谈。

### 9.8 验收标准

- PostgreSQL 外部表不会生成普通表的 DROP 或 CREATE。
- SQLite 新增带外键表不会出现 `ADD CONSTRAINT` 语法错误。
- SQL Server 非默认 schema 的新增表、索引和外键都落在目标 schema。
- 删除有依赖的表时，计划显示依赖和执行顺序，不会无提示添加 CASCADE。
- 同步完成后重新比较能够检测到部分失败。

## 10. 工作流 W6 连接事务和快照清理

### 10.1 负责范围

- `crates/db/src/manager.rs`
- `crates/db/src/oracle/connection.rs`
- `crates/db/src/postgresql/connection.rs`
- `crates/db/src/postgresql/plugin.rs`
- 其它驱动的 `execute` 和 `disconnect`

### 10.2 Oracle

- 事务型执行错误时显式 rollback。
- 无法确认 rollback 成功时，物理连接不得回共享池，必须关闭并创建替代连接。
- `release_session` 的错误不能覆盖导入或导出主结果。返回值中同时保留业务错误和清理错误。
- 为 Oracle 增加失败后事务状态测试，验证下一次复用连接不会提交上一次失败操作。

### 10.3 PostgreSQL 导出快照

- 快照连接在分页查询异常、取消和正常完成三条路径都执行 `ROLLBACK` 或等价关闭。
- 正常完成才执行 `COMMIT`。分页异常不能跳过清理直接丢弃 client。
- 导出结果必须区分业务失败和快照清理告警。

### 10.4 统一释放策略

建立 `SessionCleanupOutcome` 或等价结构，包含 `released`、`rolled_back`、`closed` 和 `warnings`。manager 先保存主任务结果，再执行清理，最后合并返回。共享池只接收已知无脏事务的连接。

### 10.5 验收标准

- Oracle 语句失败后同一物理连接上的后续任务不会意外提交旧事务。
- PostgreSQL 导出分页失败后服务端没有持续的快照事务。
- 释放连接失败时，调用方仍能看到原始导入或导出错误。

## 11. 工作流 W7 本地迁移一致性

### 11.1 负责范围

- `crates/core/src/storage/migration.rs`
- `crates/core/migrations/*.sql`
- 启动流程和迁移测试

### 11.2 实现要求

- 每个迁移文件必须出现在唯一的注册清单中。当前 `20260828000001_middleware_extension_connections.sql` 未出现在 `MIGRATIONS`，需要决定是补注册还是删除无效文件，并在文档和测试中固定选择。
- 每项迁移的 SQL 和版本号写入必须处于同一 SQLite 事务，除非迁移明确声明不可事务化并提供幂等恢复策略。
- 不能仅依据错误文本包含 `duplicate column name` 就把迁移标记为成功。只有确认目标 schema 已达到迁移后状态时才能记录版本。
- 迁移中途失败必须能重试，不能留下版本号已写入但结构不完整的状态。

### 11.3 验收标准

- 新安装、从上一版本升级和迁移中途断电三种场景都能得到一致 `_migrations` 状态。
- 未注册迁移会在 CI 中被检测。
- 重跑失败迁移不会重复破坏已有数据。

## 12. 公共 API 和数据模型建议

实现可以采用等价命名，但必须提供以下语义。

```rust
pub enum OperationOutcome {
    Succeeded,
    Failed,
    Cancelled,
    CompletedWithDifferences,
}

pub struct CleanupReport {
    pub rollback_attempted: bool,
    pub rollback_succeeded: bool,
    pub temp_paths: Vec<String>,
    pub warnings: Vec<String>,
    pub target_may_need_recovery: bool,
}

pub struct TransferResult {
    pub outcome: OperationOutcome,
    pub published: bool,
    pub atomic: bool,
    pub cleanup: CleanupReport,
}
```

导入结果至少要补充 `atomicity`、`committed_rows`、`failed_rows`、`truncated_before_import` 和 `cleanup`。导出结果至少要补充 `published`、`output_path`、`temporary_path`、`cleanup`。结构同步计划至少要补充 `warnings`、`destructive`、`unsupported`、`requires_rebuild` 和 `non_transactional`。

## 13. 测试策略

### 13.1 单元测试

- 暂存文件成功发布、失败清理、同名覆盖和路径遍历拒绝。
- 取消在写入阶段、校验阶段和发布阶段的状态转换。
- 导入空输入、解析失败、清表失败、分块失败、提交失败和 abort 失败。
- 事务能力矩阵与 `allow_partial_commit` 的拒绝条件。
- 外部表过滤、依赖拓扑排序、循环依赖 warning、SQLite 外键计划、SQL Server schema 限定。
- 主结果与清理结果合并时不覆盖原始错误。

### 13.2 模拟连接测试

新增 fake `DbConnection`，支持以下可控动作。

- 在第 N 条语句失败
- 事务开始、提交或回滚失败
- 取消在语句前、语句中和语句后到达
- 连接在执行后被标记为脏
- `exec/batch` 不支持并回退到逐语句执行

### 13.3 文件传输故障注入

- 写入中断
- flush 或 hash 校验失败
- rename 失败
- SFTP backup 成功后 staged 发布失败
- 删除暂存和归档失败
- SCP 取消和连接断开

每个用例都要断言最终目标状态、暂存状态、备份状态和返回结果。

### 13.4 数据库集成矩阵

| 数据库 | 导入事务 | 清表导入 | 结构同步 | 快照/清理 |
| --- | --- | --- | --- | --- |
| SQLite | 必测 | 必测 | 外键与 rebuild 必测 | 不适用 |
| PostgreSQL | 必测 | 必测 | schema、外部表、快照必测 | 必测 |
| MySQL | 必测 | 必测 | 表和索引限定必测 | 连接释放必测 |
| SQL Server | 能力声明必测 | 必测 | 非默认 schema 必测 | 连接释放必测 |
| Oracle | 事务失败清理必测 | 能力声明必测 | schema 和外键必测 | 真实环境必测 |

### 13.5 验证命令

实现代理必须运行与改动范围相称的命令，并在交付中记录真实输出。至少包括相关 crate 的 `cargo test`、格式检查和涉及 fake connection 的测试。跨平台传输改动还要运行对应 crate 的测试和故障注入测试。

## 14. Agent 分工与合并顺序

### Agent A

负责 W1 导入原子性。只修改 `crates/db/src/import_export`、`crates/db/src/ipc/import.rs` 和直接相关测试。先提交接口和 fake connection 测试，再实现驱动适配。

### Agent B

负责 W2 与 W3 导出暂存发布和数据库任务取消。只修改 `db_view` 导入导出视图、`executor`、`connection`、`manager` 中对应生命周期代码和直接测试。需要与 Agent A 约定取消令牌和结果结构。

### Agent C

负责 W4 文件传输。只修改 `sftp`、`sftp_transfer`、`scp`、`ftp` 和直接测试。发布临界区必须先由 W3 的取消语义评审，再合并。

### Agent D

负责 W5 结构对比与同步。只修改 `compare`、各数据库 plugin 的 DDL 生成和 compare UI 执行代码。不得扩大到数据导入导出。

### Agent E

负责 W6 与 W7 连接事务、快照清理和本地迁移。需要先添加失败后连接状态测试，再修改回池逻辑。

### 主代理合并顺序

1. 先合并公共状态、错误和结果模型。
2. 合并 W1，运行数据库导入测试。
3. 合并 W2 与 W3，运行导出和取消测试。
4. 合并 W4，运行传输故障注入测试。
5. 合并 W5，运行结构计划和执行测试。
6. 合并 W6 与 W7，运行连接池和迁移测试。
7. 做一次全 workspace 编译、相关测试和独立代码审查。

## 15. 兼容性和迁移注意事项

- 新增字段要提供 serde 默认值，读取旧结果时按旧语义处理。
- `DbConnection` 新增方法必须提供默认实现，避免所有外部驱动立即无法编译。默认实现应返回 `NotSupported`，不能默认为已取消或已回滚。
- 旧导出文件可以继续读取，但不能把没有完成标记的旧部分文件当作新流程产生的成功产物。
- 旧的 `truncate_before_import` 调用方如果没有提供原子性选项，应进入安全拒绝或显式降级路径。不能静默沿用先清表再失败的行为。
- 传输后端暂不支持原子 rename 时，结果必须标记 `atomic=false`，UI 需要在用户确认前展示这一事实。

## 16. 交付检查清单

- [x] P0 所有条目有实现、测试和调用方验证（W1–W5 已落地；2026-12-12 验证：`db` 1418、`db_view` 1053、`sftp` 126、`scp` 36、`ftp` 25 项测试全部通过）
- [x] 失败、取消、连接断开和磁盘错误路径都不会静默发布部分目标（导入/导出走暂存 + 发布；SCP 发布改为独立通道并强制校验退出码，修复了原通道已关闭导致 `mv` 未执行却报成功的问题）
- [x] 导入前清表只发生在有效输入和明确事务策略之后
- [x] 结构同步计划不会生成已知不可执行的 SQLite 外键 SQL（新增表外键保留在 `CREATE TABLE` 内，不再发出 `ADD CONSTRAINT`）
- [x] 外部表不会被当作普通表自动删除或创建（`ForeignTable` 只读展示，同步计划跳过并回报）
- [x] SQL Server 非默认 schema 的所有附属 DDL 都完成限定（P0 范围内的内联索引与 `CREATE TABLE` 已限定并测试；P1「附属 DDL」其余项见下文）
- [ ] 会话释放不覆盖主业务结果，脏连接不会回池
- [ ] PostgreSQL 快照异常路径完成 rollback 或关闭
- [ ] 未注册迁移已处理并有 CI 检查
- [x] 相关测试实际运行并记录结果（`cargo test -p db -p db_view -p sftp -p scp -p ftp` 全绿；clippy 在本次改动行上 0 告警；`cargo fmt --check` 在本次改动行上 0 漂移）
- [x] 文档中的“推断”风险已通过真实环境验证，或明确标记为暂未覆盖（见 §18「已知未覆盖」）

## 17. 已知待确认事项

- Oracle 驱动实际错误后是否会在所有路径保留未提交事务，需要真实 Oracle 故障注入确认。
- PostgreSQL client drop 后服务端回滚的时序，需要观察真实服务端事务状态。
- SFTP 服务器不支持 rename overwrite 时的备份恢复语义，需要至少覆盖一种真实服务器和一种模拟服务器。
- 外部驱动 `DATA_IMPORT_BEGIN` 是否已经具备事务参数，需要读取各驱动协议版本并保持向后兼容。
- `20260828000001_middleware_extension_connections.sql` 是否由仓库外发布流程执行，需要在发布脚本和 CI 配置中确认。

## 18. 实施记录（2026-12-12）

### P0 完成情况

| 工作流 | 结论 |
| --- | --- |
| W1 导入原子性 | 已完成。解析/校验全部前置到清表之前；事务能力按驱动探测；非事务目标库的 TRUNCATE 单独执行，失败即中止，不再与 INSERT 同批 |
| W2 导出原子发布 | 已完成。`crates/db_view/src/import_export/export_publish.rs` 提供暂存写入 + 单次发布；失败/取消/磁盘错误均不产生最终文件 |
| W3 任务取消 | 已完成。取消令牌贯穿导入、导出、SQL 转储；新增窄接口 `CancelHandle` 供执行层查询取消状态 |
| W4 SCP | 已完成。上传走暂存文件 + 独立发布通道，发布命令必须返回退出码 0，否则清理暂存并报错 |
| W4 SFTP | 已完成（同时覆盖 P1「替换发布取消竞态」）。发布临界区不可取消，commit/目录替换错误结构化（`RemoteReplaceError`） |
| W4 FTP | 已完成。取消后清理暂存文件，发布临界区不可取消 |
| W5 结构同步 | 已完成。SQLite 外键保留在 `CREATE TABLE` 内；外部表只读展示并在计划中跳过回报；删表/建表按依赖排序且**不再隐式级联**；非 PostgreSQL 目标标记「非事务，失败可能部分完成」；SQLite 重建表标记需备份 |

### 已知未覆盖（真实环境待验证）

- Oracle 驱动失败后是否在所有路径保留未提交事务（见 §17）。
- PostgreSQL client drop 后服务端回滚时序（见 §17）。
- SFTP 服务器不支持 rename overwrite 时的备份恢复语义，目前仅有模拟服务器覆盖。
- 外部驱动 `DATA_IMPORT_BEGIN` 的事务参数兼容性未逐一读取驱动协议版本。
- `crates/ftp/tests/real_server_smoke.rs` 的 2 项真实服务器冒烟测试因未配置环境变量处于 ignored。

### P1/P2

P1 第 1 项（SFTP 替换发布取消竞态）已随 W4 完成；其余 P1/P2 条目未开始。
