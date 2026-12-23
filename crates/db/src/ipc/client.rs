//! v2 wire 客户端——把 `extension-host` 的 JSON-RPC 2.0 primitives 包装成
//! 业务层易用的「请求/响应」接口。
//!
//! 核心职责:
//!
//! - **进程管理**:spawn / kill_on_drop / socket 握手都委托给
//!   `extension_host::process`,本地只剩组合调用。
//! - **生命周期 init 化**:连上之后必须先 `init` 才能调业务方法,本 client 自动
//!   做握手,并把 capability 集合保留在 [`ExtensionSession`] 中供上层查询。
//!
//! 取消、超时、并发路由这些复杂部分全部下沉到 `extension-host::JsonRpcClient`;
//! 本层只需把 `HostError` 转成业务侧的 [`DbError`]。

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::connection::DbError;
use crate::ipc::registry::{IpcDriverManifest, current_host_version};
use extension_host::error::HostError;
use extension_host::negotiation::{ExtensionSession, NegotiationConfig};
use extension_host::process::{SpawnConfig, SpawnTransport, default_socket_name};
use extension_host::{ProcessRpcSession, ProcessRpcSessionConfig, RequestOptions};
use extension_protocol::error::ProtocolError;
use one_core::storage::DbConnectionConfig;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// 单次请求默认超时(毫秒)，用于元数据/浏览类调用。
const REQUEST_TIMEOUT_MS: u64 = 30_000;

/// 用户查询/数据操作类调用的默认超时(毫秒)。
///
/// 慢库上的大查询/大导入可能跑几十分钟，用 30s 会直接把正常操作打断。
/// 连接级参数 [`REQUEST_TIMEOUT_SECS_PARAM`] 可覆盖，0 表示不限制。
const LONG_REQUEST_TIMEOUT_MS: u64 = 30 * 60 * 1_000;

/// 连接级请求超时参数名(单位秒，0 = 不限制)。
///
/// 存在 `DbConnectionConfig::extra_params` 里，由外部驱动连接表单的高级页签收集。
pub const REQUEST_TIMEOUT_SECS_PARAM: &str = "request_timeout_secs";

/// 该驱动方法是否属于「可能长时间执行」的用户操作。
///
/// `query`/`cursor`/`exec`/`tx`/`data`/`stream`/`blob` 都是用户自己触发、耗时取决于
/// 库大小与数据量的操作；其余（`conn`/`schema`/`ddl`/`sql` 等元数据与本地构建）保持
/// 短超时——它们慢了是驱动或字典视图有问题，应该报错而不是让界面一直等。
fn is_long_running_method(method: &str) -> bool {
    matches!(
        method.split('/').next().unwrap_or_default(),
        "query" | "cursor" | "exec" | "tx" | "data" | "stream" | "blob"
    )
}

/// 按调用类别与连接级配置解析单次请求的超时选项。
///
/// - 连接配了 `request_timeout_secs`：所有调用都用它（0 = 不限制）；
/// - 没配：用户操作走 [`LONG_REQUEST_TIMEOUT_MS`]，元数据/浏览类交给会话默认值
///   [`REQUEST_TIMEOUT_MS`]（`RequestOptions::default()`，即 `timeout = None`）。
fn resolve_request_options(method: &str, configured_secs: Option<u64>) -> RequestOptions {
    match configured_secs {
        Some(0) => RequestOptions::default().without_timeout(),
        Some(secs) => RequestOptions::default().with_timeout(Duration::from_secs(secs)),
        None if is_long_running_method(method) => {
            RequestOptions::default().with_timeout(Duration::from_millis(LONG_REQUEST_TIMEOUT_MS))
        }
        None => RequestOptions::default(),
    }
}

/// shutdown 优雅时长(毫秒)。
const SHUTDOWN_GRACE_MS: u32 = 5_000;

/// 与一个扩展子进程通讯的 v2 wire 客户端。
///
/// 内部组合:
/// - [`HostClient`](extension_host::JsonRpcClient):reader task 持有者,Drop 时 abort
/// - [`JsonRpcClientHandle`][]:轻量请求句柄(可 clone)
/// - [`ProcessHandle`][]:子进程持有者,kill_on_drop=true
/// - [`ExtensionSession`][]:init 握手后协商出的 capability 集合
///
/// 用法:
/// ```ignore
/// let client = JsonRpcClient::start(&driver).await?;
/// let result: serde_json::Value = client.request("conn/open", params).await?;
/// // ...
/// client.shutdown().await;
/// ```
pub struct JsonRpcClient {
    inner: ProcessRpcSession,
    /// 连接级请求超时(秒)；`None` = 未配置，按调用类别用内置默认值，
    /// `Some(0)` = 不限制。
    request_timeout_secs: Option<u64>,
}

impl JsonRpcClient {
    /// 根据 driver manifest spawn 子进程、握手、返回可用客户端。
    ///
    /// 步骤:
    /// 1. spawn 子进程(用 `extension_host::process::spawn`)。
    /// 2. 把握得到的 stream split 成 reader/writer → 喂给 [`FramedTransport`]。
    /// 3. `JsonRpcClient::start` 启 reader task,得到 handle。
    /// 4. `negotiate` 做 init 握手,得到 ExtensionSession。
    pub async fn start(driver: &IpcDriverManifest) -> Result<Self, DbError> {
        Self::start_with_connection_config(driver, None).await
    }

    pub async fn start_with_connection_config(
        driver: &IpcDriverManifest,
        config: Option<&DbConnectionConfig>,
    ) -> Result<Self, DbError> {
        if driver.entry.command.trim().is_empty() {
            return Err(DbError::connection(format!(
                "external driver '{}' has empty command",
                driver.id
            )));
        }

        let session_config = ProcessRpcSessionConfig::new(
            build_spawn_config(driver, config),
            build_negotiation(driver),
        )
        .with_request_timeout(Duration::from_millis(REQUEST_TIMEOUT_MS))
        .with_shutdown_grace_ms(SHUTDOWN_GRACE_MS)
        .with_label(driver.id.clone());
        let inner = ProcessRpcSession::start(session_config)
            .await
            .map_err(host_error_to_db_error)?;

        Ok(Self {
            inner,
            request_timeout_secs: config
                .and_then(|config| config.get_param_as::<u64>(REQUEST_TIMEOUT_SECS_PARAM)),
        })
    }

    /// 按调用类别与连接配置解析出单次请求的超时选项。见
    /// [`resolve_request_options`]。
    fn request_options_for(&self, method: &str) -> RequestOptions {
        resolve_request_options(method, self.request_timeout_secs)
    }

    /// 调用 wire 方法并把 result 反序列化为 `T`。
    pub async fn request<T>(&self, method: &str, params: Value) -> Result<T, DbError>
    where
        T: DeserializeOwned,
    {
        let raw = self.request_value(method, params).await?;
        serde_json::from_value::<T>(raw)
            .map_err(|error| DbError::query_with_source("invalid external driver response", error))
    }

    /// 调用 wire 方法,返回 raw `serde_json::Value`(协议层场景用)。
    ///
    /// 超时按调用类别与连接级 `request_timeout_secs` 解析，见
    /// [`Self::request_options_for`]。
    pub async fn request_value(&self, method: &str, params: Value) -> Result<Value, DbError> {
        let options = self.request_options_for(method);
        self.inner
            .request_value_with_options(method, params, options)
            .await
            .map_err(host_error_to_db_error)
    }

    /// 当前协商出的 capability 集合(`init` 之后冻结)。
    pub fn session(&self) -> &ExtensionSession {
        self.inner.session()
    }

    /// driver 是否支持某项 capability。
    pub fn supports(&self, capability: &str) -> bool {
        self.inner.supports(capability)
    }

    /// 是否已关闭(reader task 退出 / 用户调 `shutdown`)。
    pub fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    /// 优雅关闭:先发 `shutdown` RPC 给扩展,再 abort reader,最后 kill child。
    pub async fn shutdown(&self) {
        self.inner.shutdown().await;
    }
}

/// 把 driver manifest 翻译成 `SpawnConfig`。
fn build_spawn_config(
    driver: &IpcDriverManifest,
    connection_config: Option<&DbConnectionConfig>,
) -> SpawnConfig {
    let cwd = command_working_dir(driver);
    let program = resolve_command_program(driver.current_platform_command(), &cwd);
    let socket_name = default_socket_name();

    let mut config = SpawnConfig::new(program)
        .with_args(driver.entry.args.clone())
        .with_cwd(cwd)
        .with_transport(SpawnTransport::LocalSocket { name: socket_name });
    config = config.with_ready_timeout(Duration::from_millis(
        driver.transport.connect_timeout_ms().max(1_000),
    ));
    if let Some(connection_config) = connection_config {
        for (env_key, config_path) in &driver.entry.env_from_config {
            if let Some(value) = config_value(connection_config, config_path) {
                if !value.trim().is_empty() {
                    config = config.with_env(env_key.clone(), value);
                }
            }
        }
    }
    config
}

fn resolve_command_program(command: &str, cwd: &Path) -> PathBuf {
    let program = PathBuf::from(command);
    if program.is_absolute() || !has_explicit_path_component(command) {
        program
    } else {
        cwd.join(program)
    }
}

fn has_explicit_path_component(command: &str) -> bool {
    command.contains('/') || command.contains('\\')
}

impl IpcDriverManifest {
    /// Resolve the same entry point for packaging diagnostics and process launch.
    pub fn current_platform_command(&self) -> &str {
        command_for_platform(self, if cfg!(windows) { "windows" } else { "default" })
    }
}

fn command_for_platform<'a>(driver: &'a IpcDriverManifest, platform: &str) -> &'a str {
    driver
        .entry
        .commands
        .get(platform)
        .or_else(|| driver.entry.commands.get("default"))
        .map(String::as_str)
        .unwrap_or(driver.entry.command.as_str())
}

fn config_value(config: &DbConnectionConfig, path: &str) -> Option<String> {
    match path {
        "id" => Some(config.id.clone()),
        "name" => Some(config.name.clone()),
        "host" => Some(config.host.clone()),
        "port" => Some(config.port.to_string()),
        "username" => Some(config.username.clone()),
        "password" => Some(config.password.clone()),
        "database" => config.database.clone(),
        "service_name" => config.service_name.clone(),
        "sid" => config.sid.clone(),
        "database_type" => Some(config.database_type.as_str().to_string()),
        path => path
            .strip_prefix("extra_params.")
            .and_then(|key| config.extra_params.get(key).cloned()),
    }
}

/// 解析 driver 的 working_dir;空 / 不存在则用 manifest 目录。
fn command_working_dir(driver: &IpcDriverManifest) -> PathBuf {
    match driver.entry.working_dir.as_deref() {
        Some(wd) if !wd.is_empty() => {
            let candidate = Path::new(wd);
            if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                driver.manifest_dir.join(candidate)
            }
        }
        _ => {
            if driver.manifest_dir.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                driver.manifest_dir.clone()
            }
        }
    }
}

/// 构造 init 握手参数。
fn build_negotiation(driver: &IpcDriverManifest) -> NegotiationConfig {
    let host_version = current_host_version().to_string();
    let instance_id = uuid::Uuid::new_v4().to_string();
    let config = NegotiationConfig::new(host_version, instance_id)
        .offer_api("database", "1.0")
        // 宿主默认接受丰富错误,但不强制要求;driver 若没声明就只会给文本 message。
        .with_handshake_timeout(Duration::from_millis(
            driver.transport.connect_timeout_ms().max(5_000),
        ));
    // 暂不 require_capability;由 plugin 层在调用具体方法时 fallback。
    config
}

/// 把 [`HostError`] 翻译成 [`DbError`],尽量保留 protocol error 的语义。
pub(crate) fn host_error_to_db_error(error: HostError) -> DbError {
    match error {
        HostError::Io(io) => DbError::connection_with_source("external driver io error", io),
        HostError::Serde(serde) => {
            DbError::query_with_source("invalid external driver json", serde)
        }
        HostError::Protocol(pe) => {
            use extension_protocol::error::error_codes;
            if pe.code == error_codes::METHOD_NOT_FOUND {
                DbError::NotSupported(pe.message.clone())
            } else if pe.is_connection_error() {
                DbError::Connection {
                    message: format!("external driver error: {}", protocol_error_message(&pe)),
                    source: Some(pe),
                }
            } else if pe.is_sql_error() {
                DbError::Query {
                    message: format!("external driver sql error: {}", protocol_error_message(&pe)),
                    source: Some(pe),
                }
            } else {
                DbError::Query {
                    message: format!("external driver error: {}", protocol_error_message(&pe)),
                    source: Some(pe),
                }
            }
        }
        HostError::Timeout { method, timeout_ms } => {
            let hint = if is_long_running_method(&method) {
                "; raise \"request timeout\" in the connection's advanced settings (0 = no limit)"
            } else {
                ""
            };
            DbError::query(format!(
                "external driver request `{method}` timed out after {timeout_ms}ms{hint}"
            ))
        }
        HostError::Cancelled { method } => {
            DbError::query(format!("external driver request `{method}` was cancelled"))
        }
        HostError::Closed | HostError::NotInitialized => DbError::NotConnected,
        HostError::ProcessExited(reason) => {
            DbError::connection(format!("external driver process exited: {reason}"))
        }
        HostError::Config(reason) => {
            DbError::connection(format!("external driver spawn config invalid: {reason}"))
        }
        HostError::ProcessNotReady {
            deadline_ms,
            stderr_tail,
        } => {
            let mut message =
                format!("external driver did not become ready within {deadline_ms}ms");
            if let Some(stderr_tail) = stderr_tail.filter(|tail| !tail.trim().is_empty()) {
                message.push_str("\nrecent stderr:\n");
                message.push_str(&stderr_tail);
            }
            DbError::connection(message)
        }
        HostError::Incompatible(reason) => {
            DbError::connection(format!("external driver compatibility error: {reason}"))
        }
        HostError::InvalidParams { method, message } => DbError::query(format!(
            "external driver request `{method}` invalid: {message}"
        )),
        HostError::FrameTooLarge { limit_bytes } => DbError::query(format!(
            "external driver request exceeds the {limit_bytes} byte protocol frame limit"
        )),
        HostError::NotImplemented(msg) => DbError::NotSupported(msg),
    }
}

fn protocol_error_message(error: &ProtocolError) -> String {
    let mut message = format!("{} (protocol code {})", error.message, error.code);
    let Some(data) = &error.data else {
        return message;
    };

    let mut details = Vec::new();
    push_detail(&mut details, "SQLSTATE", data.sqlstate.as_deref());
    if let Some(code) = data.vendor_code {
        details.push(format!("vendor code: {code}"));
    }
    push_detail(&mut details, "database", data.database.as_deref());
    push_detail(&mut details, "schema", data.schema.as_deref());
    push_detail(&mut details, "table", data.table.as_deref());
    push_detail(&mut details, "column", data.column.as_deref());
    push_detail(&mut details, "constraint", data.constraint.as_deref());
    if let Some(start) = data.start_offset {
        match data.end_offset {
            Some(end) => details.push(format!("offset: {start}..{end}")),
            None => details.push(format!("offset: {start}")),
        }
    } else if let Some(end) = data.end_offset {
        details.push(format!("end offset: {end}"));
    }
    if let Some(retryable) = data.retryable {
        details.push(format!("retryable: {retryable}"));
    }
    if let Some(extra) = &data.extra {
        details.push(format!("extra: {extra}"));
    }

    if !details.is_empty() {
        message.push_str("; ");
        message.push_str(&details.join(", "));
    }
    message
}

fn push_detail(details: &mut Vec<String>, label: &str, value: Option<&str>) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        details.push(format!("{label}: {value}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::registry::{IpcDriverEntry, IpcDriverTransport};
    use extension_protocol::error::{ErrorData, ProtocolError, error_codes};

    fn dummy_manifest(command: &str, working_dir: Option<&str>) -> IpcDriverManifest {
        IpcDriverManifest {
            id: "dummy".into(),
            name: "Dummy".into(),
            api: "database".into(),
            category: None,
            description: String::new(),
            version: String::new(),
            engines: Default::default(),
            compatibility: Value::Null,
            entry: IpcDriverEntry {
                command: command.into(),
                commands: Default::default(),
                args: Vec::new(),
                working_dir: working_dir.map(str::to_string),
                env_from_config: Default::default(),
            },
            transport: IpcDriverTransport::local_socket("dummy.sock"),
            dialect: Default::default(),
            capabilities: Default::default(),
            connection: Default::default(),
            methods: Vec::new(),
            ui: Default::default(),
            manifest_dir: PathBuf::from("/tmp/onetcli-test"),
        }
    }

    #[test]
    fn spawn_config_uses_manifest_dir_as_cwd() {
        let manifest = dummy_manifest("/usr/bin/true", None);
        let cfg = build_spawn_config(&manifest, None);
        assert!(cfg.env.is_empty());
        assert_eq!(cfg.cwd.as_deref(), Some(Path::new("/tmp/onetcli-test")));
    }

    #[test]
    fn build_negotiation_strips_prerelease_host_version() {
        let original = current_host_version();
        crate::ipc::set_host_version("0.29.0-beta.2").expect("valid host version");
        let cfg = build_negotiation(&dummy_manifest("/usr/bin/true", None));
        crate::ipc::set_host_version(&original.to_string()).expect("valid host version");

        assert_eq!(cfg.host_version, "0.29.0");
        assert_eq!(cfg.config.extra["host_version_full"], "0.29.0-beta.2");
    }

    #[test]
    fn spawn_config_maps_manifest_env_from_connection_config() {
        let mut manifest = dummy_manifest("/usr/bin/true", None);
        manifest
            .entry
            .env_from_config
            .insert("GBASE8S_JDK_HOME".into(), "extra_params.jdk_home".into());
        manifest
            .entry
            .env_from_config
            .insert("DB_HOST".into(), "host".into());
        let mut config = DbConnectionConfig {
            id: "conn-1".into(),
            database_type: one_core::storage::DatabaseType::external("gbase8s"),
            name: "GBase".into(),
            host: "127.0.0.1".into(),
            port: 11811,
            username: "gbasedbt".into(),
            password: "secret".into(),
            database: Some("stores".into()),
            service_name: None,
            sid: None,
            workspace_id: None,
            proxy: None,
            credential_reference: None,
            extra_params: Default::default(),
        };
        config
            .extra_params
            .insert("jdk_home".into(), "/opt/jdk-8".into());

        let cfg = build_spawn_config(&manifest, Some(&config));

        assert_eq!(
            cfg.env.get("GBASE8S_JDK_HOME"),
            Some(&"/opt/jdk-8".to_string())
        );
        assert_eq!(cfg.env.get("DB_HOST"), Some(&"127.0.0.1".to_string()));
    }

    #[test]
    fn command_for_platform_uses_platform_specific_entry_command() {
        let mut manifest = dummy_manifest("./driver", None);
        manifest
            .entry
            .commands
            .insert("default".into(), "./driver".into());
        manifest
            .entry
            .commands
            .insert("windows".into(), "./driver.cmd".into());

        assert_eq!(command_for_platform(&manifest, "windows"), "./driver.cmd");
        assert_eq!(command_for_platform(&manifest, "linux"), "./driver");
    }

    #[test]
    fn working_dir_falls_back_to_manifest_dir() {
        let manifest = dummy_manifest("/usr/bin/true", None);
        let wd = command_working_dir(&manifest);
        assert_eq!(wd, PathBuf::from("/tmp/onetcli-test"));
    }

    #[test]
    fn working_dir_resolves_relative_against_manifest_dir() {
        let manifest = dummy_manifest("/usr/bin/true", Some("bin"));
        let wd = command_working_dir(&manifest);
        assert_eq!(wd, PathBuf::from("/tmp/onetcli-test/bin"));
    }

    #[test]
    fn working_dir_uses_absolute_path_as_is() {
        let manifest = dummy_manifest("/usr/bin/true", Some("/opt/driver"));
        let wd = command_working_dir(&manifest);
        assert_eq!(wd, PathBuf::from("/opt/driver"));
    }

    #[test]
    fn spawn_config_resolves_relative_path_command_against_manifest_dir() {
        let manifest = dummy_manifest("./driver.exe", None);
        let cfg = build_spawn_config(&manifest, None);
        assert_eq!(
            cfg.program,
            PathBuf::from("/tmp/onetcli-test").join("./driver.exe")
        );
    }

    #[test]
    fn spawn_config_keeps_path_lookup_command_unresolved() {
        let manifest = dummy_manifest("python3", None);
        let cfg = build_spawn_config(&manifest, None);
        assert_eq!(cfg.program, PathBuf::from("python3"));
    }

    #[test]
    fn method_not_found_maps_to_not_supported() {
        let err = host_error_to_db_error(HostError::Protocol(Box::new(ProtocolError::new(
            error_codes::METHOD_NOT_FOUND,
            "missing",
        ))));
        assert!(matches!(err, DbError::NotSupported(message) if message == "missing"));
    }

    #[test]
    fn closed_maps_to_not_connected() {
        let err = host_error_to_db_error(HostError::Closed);
        assert!(matches!(err, DbError::NotConnected));
    }

    #[test]
    fn timeout_maps_to_query_error() {
        let err = host_error_to_db_error(HostError::Timeout {
            method: "query/start".into(),
            timeout_ms: 1_000,
        });
        match err {
            DbError::Query { message, .. } => {
                assert!(message.contains("query/start"));
                assert!(message.contains("1000"));
            }
            other => panic!("expected Query, got {other:?}"),
        }
    }

    #[test]
    fn process_not_ready_maps_stderr_tail_to_connection_error() {
        let err = host_error_to_db_error(HostError::ProcessNotReady {
            deadline_ms: 500,
            stderr_tail: Some("driver boot failed".into()),
        });

        match err {
            DbError::Connection { message, .. } => {
                assert!(message.contains("500"));
                assert!(message.contains("driver boot failed"));
            }
            other => panic!("expected Connection, got {other:?}"),
        }
    }

    #[test]
    fn sql_error_maps_to_query_error() {
        let pe = ProtocolError::new(error_codes::SQL_SYNTAX_ERROR, "bad sql").with_data(
            ErrorData::new()
                .at_offset(7, 12)
                .at_object(
                    Some("app".into()),
                    Some("public".into()),
                    Some("users".into()),
                    Some("id".into()),
                )
                .with_sqlstate("23505")
                .with_vendor_code(1062)
                .retryable(false)
                .with_extra(serde_json::json!({"detail": "duplicate key"})),
        );
        let err = host_error_to_db_error(HostError::Protocol(Box::new(pe)));
        match err {
            DbError::Query { message, source } => {
                assert!(message.contains("bad sql"));
                assert!(message.contains("protocol code -34001"));
                assert!(message.contains("SQLSTATE: 23505"));
                assert!(message.contains("vendor code: 1062"));
                assert!(message.contains("database: app"));
                assert!(message.contains("schema: public"));
                assert!(message.contains("table: users"));
                assert!(message.contains("column: id"));
                assert!(message.contains("offset: 7..12"));
                assert!(message.contains("retryable: false"));
                assert!(message.contains(r#"extra: {"detail":"duplicate key"}"#));
                assert!(source.is_some());
            }
            other => panic!("expected Query, got {other:?}"),
        }
    }

    #[test]
    fn connection_refused_maps_to_connection_error() {
        let pe = ProtocolError::new(error_codes::IO_CONNECTION_REFUSED, "refused");
        let err = host_error_to_db_error(HostError::Protocol(Box::new(pe)));
        assert!(matches!(err, DbError::Connection { .. }));
    }

    #[tokio::test]
    async fn start_rejects_empty_command() {
        let manifest = dummy_manifest("", None);
        let result = JsonRpcClient::start(&manifest).await;
        assert!(matches!(result, Err(DbError::Connection { .. })));
    }

    /// 用户 SQL / 数据操作默认给大超时，元数据/浏览保持会话默认（不覆盖）。
    #[test]
    fn long_running_methods_get_extended_timeout() {
        for method in [
            "query/start",
            "cursor/fetch",
            "exec/run",
            "exec/batch",
            "tx/commit",
            "data/import",
            "stream/open",
            "blob/read",
        ] {
            let options = resolve_request_options(method, None);
            assert_eq!(
                options.timeout,
                Some(Duration::from_millis(LONG_REQUEST_TIMEOUT_MS)),
                "{method} 应该用扩展超时"
            );
            assert!(!options.no_timeout, "{method} 不应该无限制");
        }
    }

    /// 元数据类调用不覆盖超时，留给会话默认值 30s。
    #[test]
    fn metadata_methods_keep_session_default_timeout() {
        for method in [
            "conn/test",
            "conn/open",
            "schema/children",
            "ddl/build",
            "sql/parse",
        ] {
            let options = resolve_request_options(method, None);
            assert_eq!(options.timeout, None, "{method} 应该走会话默认值");
            assert!(!options.no_timeout);
        }
    }

    /// 连接级 `request_timeout_secs` 覆盖所有调用类别；0 表示不限制。
    #[test]
    fn connection_setting_overrides_every_method() {
        let configured = resolve_request_options("schema/children", Some(120));
        assert_eq!(configured.timeout, Some(Duration::from_secs(120)));
        assert!(!configured.no_timeout);

        let unlimited = resolve_request_options("schema/children", Some(0));
        assert!(unlimited.no_timeout, "0 表示不限制");

        let unlimited_query = resolve_request_options("query/start", Some(0));
        assert!(unlimited_query.no_timeout);
        assert!(unlimited_query.timeout.is_none(), "不限制时不应该再带期限");
    }

    /// 方法名检查只认前缀，避免像 `query_builder` 这样的自定义方法被误伤。
    #[test]
    fn method_classification_matches_prefix_only() {
        assert!(is_long_running_method("exec/run"));
        assert!(is_long_running_method("exec"));
        assert!(!is_long_running_method("query_builder/plan"));
        assert!(!is_long_running_method(""));
    }

    /// 用户操作超时报错要提示可以在连接高级设置里改，元数据报错不加这句。
    #[test]
    fn timeout_errors_hint_at_connection_setting() {
        let query = host_error_to_db_error(HostError::Timeout {
            method: "query/start".into(),
            timeout_ms: LONG_REQUEST_TIMEOUT_MS,
        });
        assert!(
            query.to_string().contains("request timeout"),
            "用户操作超时要给配置提示: {query}"
        );

        let metadata = host_error_to_db_error(HostError::Timeout {
            method: "schema/children".into(),
            timeout_ms: REQUEST_TIMEOUT_MS,
        });
        let message = metadata.to_string();
        assert!(message.contains("timed out after 30000ms"));
        assert!(!message.contains("request timeout"), "元数据报错不加提示");
    }
}
