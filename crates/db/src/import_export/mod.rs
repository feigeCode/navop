use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::connection::DbConnection;

pub mod formats;
mod task;

pub use task::{ExportProgressRequest, ImportProgressRequest};

use crate::DatabasePlugin;

/// 数据格式枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataFormat {
    Sql,
    Json,
    Csv,
    Txt,
    Xml,
}

impl DataFormat {
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_lowercase().as_str() {
            "sql" => Some(Self::Sql),
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            "txt" => Some(Self::Txt),
            "xml" => Some(Self::Xml),
            _ => None,
        }
    }

    pub fn extension(&self) -> &str {
        match self {
            Self::Sql => "sql",
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Txt => "txt",
            Self::Xml => "xml",
        }
    }
}

/// CSV导入配置
#[derive(Debug, Clone)]
pub struct CsvImportConfig {
    pub field_delimiter: char,
    pub text_qualifier: Option<char>,
    pub has_header: bool,
    pub record_terminator: String,
    /// 未加引号时表示 SQL NULL 的字符串。
    pub null_string: String,
}

impl Default for CsvImportConfig {
    fn default() -> Self {
        Self {
            field_delimiter: ',',
            text_qualifier: Some('"'),
            has_header: true,
            record_terminator: "\n".to_string(),
            null_string: "\\N".to_string(),
        }
    }
}

/// CSV/TXT导出配置
#[derive(Debug, Clone)]
pub struct CsvExportConfig {
    pub field_delimiter: char,
    pub text_qualifier: Option<char>,
    pub include_header: bool,
    pub record_terminator: String,
    /// SQL NULL 的导出表示；空字符串仍使用带引号的空字段。
    pub null_string: String,
}

impl Default for CsvExportConfig {
    fn default() -> Self {
        Self {
            field_delimiter: ',',
            text_qualifier: Some('"'),
            include_header: true,
            record_terminator: "\n".to_string(),
            null_string: "\\N".to_string(),
        }
    }
}

/// SQL 导出时每一条 INSERT 语句合并的默认数据行数。
///
/// 取值与 Navicat「每条语句的数据行数」默认值一致；设为 `1` 即回到
/// 「一行一条 INSERT 语句」的形态。
pub const DEFAULT_ROWS_PER_INSERT_STATEMENT: usize = 100;

/// 每一条 INSERT 语句可合并的数据行数上限。
///
/// 批量导出时一页最多取一条语句所需的行数，因此这个上限同时约束了导出期间
/// 单页驻留内存（`max(SQL_EXPORT_PAGE_SIZE, 上限)` 行）。10 万行一条语句已经
/// 是几十 MB 级别的文本，再大对导出文件没有实际收益。
pub const MAX_ROWS_PER_INSERT_STATEMENT: usize = 100_000;

/// 把「每条语句的数据行数」规整到受支持的区间 `1..=MAX_ROWS_PER_INSERT_STATEMENT`。
pub fn normalize_rows_per_statement(rows_per_statement: usize) -> usize {
    rows_per_statement.clamp(1, MAX_ROWS_PER_INSERT_STATEMENT)
}

/// 驱动的「清表 + 导入」能否在同一个事务里原子完成。
///
/// 由各数据库插件实现声明；默认 [`ImportAtomicity::Unsupported`]，表示驱动
/// 无法保证清表失败或导入失败时目标表回到操作前状态。调用方在要求事务
/// 原子性时（`use_transaction == true`）必须显式拒绝或降级。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportAtomicity {
    /// 清表与数据写入处于同一事务，失败可整体回滚。
    Atomic,
    /// 驱动支持事务，但清表等语句会隐式提交，失败可能残留部分结果。
    Partial,
    /// 驱动没有可用的回滚能力（例如外部扩展驱动的导入会话）。
    #[default]
    Unsupported,
}

impl std::fmt::Display for ImportAtomicity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Atomic => write!(f, "atomic"),
            Self::Partial => write!(f, "partial"),
            Self::Unsupported => write!(f, "unsupported"),
        }
    }
}

/// 一次导入/导出结束时对临时资源与连接的清理结果。
///
/// 清理失败不得覆盖主业务错误；调用方应把这里的告警原样展示或记录。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleanupReport {
    #[serde(default)]
    pub rollback_attempted: bool,
    #[serde(default)]
    pub rollback_succeeded: bool,
    #[serde(default)]
    pub temp_paths: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// 目标表可能停留在未完成状态，需要人工核对。
    #[serde(default)]
    pub target_may_need_recovery: bool,
}

impl CleanupReport {
    pub fn warning(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
}

/// 导入配置
#[derive(Debug, Clone)]
pub struct ImportConfig {
    pub format: DataFormat,
    pub database: String,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub stop_on_error: bool,
    pub use_transaction: bool,
    pub truncate_before_import: bool,
    /// 显式允许「清表 + 导入」无法原子回滚时继续执行。
    ///
    /// 只有调用方（UI 或 API）明确确认「可能留下空表/部分数据」时才设为
    /// `true`；默认 `false`，此时 [`ImportAtomicity::Partial`] 或
    /// [`ImportAtomicity::Unsupported`] 的驱动会在执行任何破坏性语句前失败。
    pub allow_partial_commit: bool,
    /// 空输入时是否仍执行清表；默认 `false`，避免「导入空文件清空表」。
    pub allow_empty_truncate: bool,
    pub csv_config: Option<CsvImportConfig>,
    /// 取消信号；`None` 表示调用方不要求取消。各格式在语句/分块边界检查。
    pub cancellation: Option<CancellationToken>,
}

impl Default for ImportConfig {
    fn default() -> Self {
        Self {
            format: DataFormat::Sql,
            database: String::new(),
            schema: None,
            table: None,
            stop_on_error: true,
            use_transaction: true,
            truncate_before_import: false,
            allow_partial_commit: false,
            allow_empty_truncate: false,
            csv_config: None,
            cancellation: None,
        }
    }
}

/// 导出配置
#[derive(Debug, Clone)]
pub struct ExportConfig {
    pub format: DataFormat,
    pub database: String,
    pub schema: Option<String>,
    pub tables: Vec<String>,
    pub columns: Option<Vec<String>>,
    pub include_schema: bool,
    pub include_data: bool,
    pub where_clause: Option<String>,
    pub limit: Option<usize>,
    /// SQL 导出时每一条 INSERT 语句合并的数据行数，`1` 表示一行一条语句。
    ///
    /// 仅 [`DataFormat::Sql`] 使用；其他格式忽略该值。
    pub rows_per_statement: usize,
    /// 结构导出时先在每张表前写 `DROP TABLE IF EXISTS`，让脚本可以重复导入。
    ///
    /// 仅 [`DataFormat::Sql`] 且导出结构时生效；默认关闭，避免误删目标库已有对象。
    pub drop_tables: bool,
    pub csv_config: Option<CsvExportConfig>,
    /// 取消信号；`None` 表示调用方不要求取消。分页导出在每页边界检查。
    pub cancellation: Option<CancellationToken>,
}

impl Default for ExportConfig {
    fn default() -> Self {
        Self {
            format: DataFormat::Sql,
            database: String::new(),
            schema: None,
            tables: Vec::new(),
            columns: None,
            include_schema: true,
            include_data: true,
            where_clause: None,
            limit: None,
            rows_per_statement: DEFAULT_ROWS_PER_INSERT_STATEMENT,
            drop_tables: false,
            csv_config: None,
            cancellation: None,
        }
    }
}

/// 导入结果
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportResult {
    pub success: bool,
    /// 已提交（事务模式）或已实际执行（非事务模式）的数据行数；失败回滚后为 0。
    pub rows_imported: u64,
    /// 解析或执行失败的数据行数，用于区分「部分提交」的实际规模。
    #[serde(default)]
    pub failed_rows: u64,
    pub errors: Vec<String>,
    pub elapsed_ms: u128,
    /// 本次导入所用驱动的原子性能力快照。
    #[serde(default)]
    pub atomicity: ImportAtomicity,
    /// 是否真的执行了导入前的清表。
    #[serde(default)]
    pub truncated_before_import: bool,
    /// 调用方请求了取消；`rows_imported` 仍是真实已提交行数。
    #[serde(default)]
    pub cancelled: bool,
    /// 事务/回滚/临时资源清理结果。
    #[serde(default)]
    pub cleanup: CleanupReport,
}

/// 导出结果
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ExportResult {
    /// 只有全部表的结构、数据和序列状态都成功时才为 `true`。
    ///
    /// 部分失败时脚本仍然会返回（调用方可能已经流式写入文件），但文件不完整，
    /// 调用方必须依据本字段决定是否把结果当作可用产物。
    pub success: bool,
    /// 导出过程中的失败项，按发生顺序记录；`success == errors.is_empty()`。
    pub errors: Vec<String>,
    pub output: String,
    pub rows_exported: u64,
    pub elapsed_ms: u128,
    /// 最终文件已原子发布到 `output_path`。
    ///
    /// 流式导出把文件写入交给调用方（视图层），因此 handler 本身不会设置它；
    /// 只有调用方完成「暂存 → 校验 → rename」之后才应把它置为 `true`。
    #[serde(default)]
    pub published: bool,
    /// 发布后的最终路径；未发布时为空。
    #[serde(default)]
    pub output_path: String,
    /// 发布前使用的暂存路径；发布成功后被删除，保留下来只为审计。
    #[serde(default)]
    pub temporary_path: String,
    /// 调用方请求了取消；取消的导出不会发布最终文件。
    #[serde(default)]
    pub cancelled: bool,
    /// 暂存文件清理或快照清理产生的告警，不影响主结果。
    #[serde(default)]
    pub cleanup: CleanupReport,
}

/// 导出进度事件
#[derive(Debug, Clone)]
pub enum ExportProgressEvent {
    HeaderExported {
        data: String,
    },
    TableStart {
        table: String,
        table_index: usize,
        total_tables: usize,
    },
    GettingStructure {
        table: String,
    },
    StructureExported {
        table: String,
        data: String,
    },
    FetchingData {
        table: String,
    },
    DataExported {
        table: String,
        rows: u64,
        data: String,
    },
    TableFinished {
        table: String,
    },
    Error {
        table: String,
        message: String,
    },
    Finished {
        total_rows: u64,
        elapsed_ms: u128,
    },
}

/// 导出进度发送器类型
pub type ExportProgressSender = mpsc::UnboundedSender<ExportProgressEvent>;

/// 导入进度事件
#[derive(Debug, Clone)]
pub enum ImportProgressEvent {
    FileStart {
        file: String,
        file_index: usize,
        total_files: usize,
    },
    ReadingFile {
        file: String,
    },
    ParsingFile {
        file: String,
    },
    ExecutingStatement {
        file: String,
        statement_index: usize,
        total_statements: usize,
    },
    StatementExecuted {
        file: String,
        rows_affected: u64,
    },
    FileFinished {
        file: String,
        rows_imported: u64,
    },
    Error {
        file: String,
        message: String,
    },
    Finished {
        total_rows: u64,
        elapsed_ms: u128,
    },
}

/// 导入进度发送器类型
pub type ImportProgressSender = mpsc::UnboundedSender<ImportProgressEvent>;

/// 格式处理器trait
#[async_trait]
pub trait FormatHandler: Send + Sync {
    /// 导入数据
    async fn import(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ImportConfig,
        data: &str,
    ) -> Result<ImportResult>;

    /// 导入数据（带进度回调）
    async fn import_with_progress(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ImportConfig,
        data: &str,
        file_name: &str,
        progress_tx: Option<ImportProgressSender>,
    ) -> Result<ImportResult> {
        let _ = (file_name, progress_tx);
        self.import(plugin, connection, config, data).await
    }

    /// 导出数据
    async fn export(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ExportConfig,
    ) -> Result<ExportResult>;

    /// 导出数据（带进度回调）
    async fn export_with_progress(
        &self,
        plugin: &dyn DatabasePlugin,
        connection: &dyn DbConnection,
        config: &ExportConfig,
        progress_tx: Option<ExportProgressSender>,
    ) -> Result<ExportResult> {
        let _ = progress_tx;
        self.export(plugin, connection, config).await
    }
}
