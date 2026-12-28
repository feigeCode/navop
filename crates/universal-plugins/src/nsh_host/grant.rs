//! manifest 权限 + 模块声明 → nsh `Capabilities`（宿主的授予上限）。
//!
//! 这是**上限**，不是授予本身：nsh 会把页面的 `capabilities.json`（声明）
//! 与这里的 granted 取交集，页面声明不了超出上限的东西。
//!
//! 为什么必须有这一层：`Bundle::policy.declared` 缺失时，nsh 的
//! `Policy::access()` 会退回 `Capabilities::all()` —— 页面只要不写
//! capabilities.json 就拿到了全部能力。所以宿主必须显式给 granted。
//!
//! 映射与 gpui-shell 版一致（fail-closed）：只认清单里已通过静态校验的
//! `fs:read:` / `fs:write:` / `net:tcp|udp:` / `spawn:`，无法展开的路径与
//! `*` 通配记入 skipped，交给调用方记日志。

use std::path::{Path, PathBuf};

use extension_runtime::RegisteredShellAppContribution;
use extension_runtime::extension::manifest::security::{PermissionKind, validate_permissions};
use nsh_core::access::Capabilities;
use serde_json::json;

const MAX_HTTP_PORT_RANGE_SPAN: u16 = 100;

/// 组装宿主授予上限。
pub(crate) fn granted(
    contribution: &RegisteredShellAppContribution,
) -> (Capabilities, Vec<String>) {
    let (read, write, hosts, sockets, commands, http, picker, mut skipped) =
        grants_from_permissions(
            &contribution.permissions,
            &contribution.extension_root,
            &contribution.extension_id,
        );
    // 页面能调的宿主函数 = 它声明的模块对应的命名空间。裸名字和 `.*` 都要给：
    // `navop.log` 模块唯一的宿主函数就叫裸的 `navop.log`（host.post），而
    // `navop.log.*` 只按前缀 `navop.log.` 匹配，匹配不到它本身。
    // 只认 `is_supported()` 的模块：validate_modules 已经拒绝 v2 删除的旧值，
    // 这里再兜一层，保证旧枚举值永远不会派生任何 host 能力。
    let mut host = contribution
        .modules
        .iter()
        .filter(|module| module.is_supported())
        .flat_map(|module| {
            let name = module.module_specifier();
            [name.to_string(), format!("{name}.*")]
        })
        .collect::<Vec<_>>();
    if cfg!(test) {
        // 自检页用一个假宿主函数回报装载结果；只在测试构建里放开，
        // 生产构建永远不授予 `navop.` 之外的宿主名。
        host.push("spike.mounted".into());
    }
    let mut value = json!({
        "fs": { "read": read, "write": write },
        "network": { "hosts": hosts, "http": http, "sockets": sockets },
        "process": { "execute": commands },
        "host": host,
        // clipboard 上限恒放行：nsh 侧它对应真实可用的 `nsh/clipboard`（读写
        // 剪贴板），spec §7 也明确把 clipboard 计入派生集合；页面仍要自己在
        // nsh.json 里声明并与上限取交集。等 `navop.clipboard.*` 宿主能力落地后
        // 再决定是否按声明收紧。
        "clipboard": true,
        "picker": picker,
    });
    if value["network"]["hosts"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        value["network"]
            .as_object_mut()
            .map(|network| network.remove("hosts"));
    }
    if value["network"]["sockets"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        value["network"]
            .as_object_mut()
            .map(|network| network.remove("sockets"));
    }
    if value["network"]["http"].as_array().is_some_and(Vec::is_empty) {
        value["network"]
            .as_object_mut()
            .map(|network| network.remove("http"));
    }
    match Capabilities::from_json_lenient(&value) {
        Ok((capabilities, dropped)) => {
            skipped.extend(dropped);
            (capabilities, skipped)
        }
        Err(error) => {
            // 组装失败就退回最小集：宁可供不上，也不能悄悄放权。
            tracing::warn!(%error, "扩展能力上限组装失败，退回最小集");
            (Minimum::capabilities(), skipped)
        }
    }
}

/// 组装失败时的兜底：只有空的宿主列表（= 任何 `navop.*` 都调不到）。
struct Minimum;

impl Minimum {
    fn capabilities() -> Capabilities {
        Capabilities::from_json_lenient(&json!({"host": []}))
            .map(|(capabilities, _)| capabilities)
            .expect("empty capabilities must parse")
    }
}

type Grants = (
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<serde_json::Value>,
    bool,
    Vec<String>,
);

fn grants_from_permissions(
    permissions: &[String],
    extension_root: &Path,
    extension_id: &str,
) -> Grants {
    let mut read = Vec::new();
    let mut write = Vec::new();
    let mut hosts = Vec::new();
    let mut sockets = Vec::new();
    let mut commands = Vec::new();
    let mut http = Vec::new();
    let mut picker = false;
    let mut skipped = Vec::new();

    let Ok(validated) = validate_permissions(permissions) else {
        return (read, write, hosts, sockets, commands, http, false, skipped);
    };
    for permission in &validated {
        match permission.kind {
            PermissionKind::FileSystem => {
                // 用户主动选文件只授予 Picker，不把任意路径展开成 fs.read 根。
                // 旧宿主也认识 ${user_pick}，因此插件仍能加载并回退到剪贴板。
                if matches!(
                    permission.raw.as_str(),
                    "fs:read:${user_pick}" | "fs:write:${user_pick}"
                ) {
                    picker = true;
                    continue;
                }
                let (path, is_read) = if let Some(path) = permission.raw.strip_prefix("fs:read:") {
                    (path, true)
                } else if let Some(path) = permission.raw.strip_prefix("fs:write:") {
                    (path, false)
                } else {
                    continue;
                };
                match expand_path(path, extension_root, extension_id) {
                    Some(root) => {
                        // nsh 按**文本**比较根：macOS 的 /etc、/tmp 是指向
                        // /private/... 的符号链接，只给 canonical 文本会让
                        // 页面读 /etc/hosts 永远判成未授权。两条都给。
                        let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
                        let mut texts = vec![root.display().to_string()];
                        let canonical = canonical.display().to_string();
                        if canonical != texts[0] {
                            texts.push(canonical);
                        }
                        if is_read {
                            read.extend(texts);
                        } else {
                            write.extend(texts);
                        }
                    }
                    None => skipped.push(permission.raw.clone()),
                }
                // 扩展自己的临时上传/下载文件也属于插件空间：旧宿主已经接受
                // `${pluginDir}`，新宿主把它同时映射到当前 app 的 nsh 数据目录。
                if path == "${pluginDir}" || path.starts_with("${pluginDir}/") {
                    if let Some(data_root) = one_core::app_dirs::data_dir()
                        .map(|root| root.join("nsh").join(extension_id))
                    {
                        let data_root = data_root.to_string_lossy().into_owned();
                        if is_read {
                            read.push(data_root);
                        } else {
                            write.push(data_root);
                        }
                    }
                }
            }
            PermissionKind::Network => {
                // `net:unix:` 在扩展清单里是合法声明（docker 扩展就声明了两条），
                // 但 nsh 的 Capabilities 没有 Unix socket 字段，也没有对应的宿主
                // 函数入口。这里**显式 warn + 丢弃**，比静默 continue 好：作者能
                // 从日志看出这条权限没生效，而不是等到页面调不通才发现。
                if let Some(path) = permission.raw.strip_prefix("net:unix:") {
                    tracing::warn!(
                        permission = %permission.raw,
                        path = %path,
                        "nsh 能力模型不支持 Unix socket，权限丢弃（fail-closed）"
                    );
                    skipped.push(permission.raw.clone());
                    continue;
                }
                if let Some(endpoint) = permission.raw.strip_prefix("net:http:") {
                    append_http_grants(endpoint, &permission.raw, &mut http, &mut skipped);
                    continue;
                }
                let Some(rest) = permission
                    .raw
                    .strip_prefix("net:tcp:")
                    .or_else(|| permission.raw.strip_prefix("net:udp:"))
                else {
                    continue;
                };
                let Some((host, port)) = split_host_port(rest) else {
                    skipped.push(permission.raw.clone());
                    continue;
                };
                if host == "*" || host.starts_with("*.") {
                    // nsh 的 host 粒度通配要写成 `*.example.com`，但 `*`
                    // 本身表达不了"任意主机"——fail-closed 跳过并上报。
                    skipped.push(permission.raw.clone());
                    continue;
                }
                match port {
                    Some(port) => sockets.push(format!("{host}:{port}")),
                    None => hosts.push(host),
                }
            }
            PermissionKind::Spawn => {
                let Some(path) = permission.raw.strip_prefix("spawn:") else {
                    continue;
                };
                if let Some(name) = command_name(path) {
                    commands.push(name);
                }
            }
            _ => {}
        }
    }
    (read, write, hosts, sockets, commands, http, picker, skipped)
}

fn append_http_grants(
    endpoint: &str,
    permission: &str,
    grants: &mut Vec<serde_json::Value>,
    skipped: &mut Vec<String>,
) {
    let Some((host, port_range)) = split_http_endpoint(endpoint) else {
        skipped.push(permission.to_string());
        return;
    };
    if port_range == "*" {
        grants.push(json!({ "host": host }));
        return;
    }
    let Some((start, end)) = parse_port_range(&port_range) else {
        skipped.push(permission.to_string());
        return;
    };
    if end - start >= MAX_HTTP_PORT_RANGE_SPAN {
        skipped.push(permission.to_string());
        return;
    }
    for port in start..=end {
        grants.push(json!({ "host": host, "port": port }));
    }
}

fn split_http_endpoint(endpoint: &str) -> Option<(String, String)> {
    if let Some(stripped) = endpoint.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = stripped[..end].to_ascii_lowercase();
        let port = stripped[end + 1..].strip_prefix(':')?.to_string();
        return Some((host, port));
    }
    let (host, port) = endpoint.rsplit_once(':')?;
    Some((host.to_ascii_lowercase(), port.to_string()))
}

fn parse_port_range(value: &str) -> Option<(u16, u16)> {
    let (start, end) = match value.split_once('-') {
        Some((start, end)) => (start.parse().ok()?, end.parse().ok()?),
        None => {
            let port = value.parse().ok()?;
            (port, port)
        }
    };
    (start > 0 && end >= start).then_some((start, end))
}

/// `host:port` 拆两段；IPv6 走 `[::1]:port`。
fn split_host_port(rest: &str) -> Option<(String, Option<String>)> {
    if let Some(stripped) = rest.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = stripped[..end].to_string();
        let port = stripped[end + 1..].strip_prefix(':').map(str::to_owned);
        return Some((host, port));
    }
    match rest.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|ch| ch.is_ascii_digit()) => {
            Some((host.to_ascii_lowercase(), Some(port.to_owned())))
        }
        _ => Some((rest.to_ascii_lowercase(), None)),
    }
}

/// 展开 `${dataDir}`、`${pluginDir}`、`~`、`%VAR%`；无法展开返回 `None`（该权限作废）。
fn expand_path(path: &str, extension_root: &Path, extension_id: &str) -> Option<PathBuf> {
    if let Some(variable_path) = path.strip_prefix('%') {
        let (variable, suffix) = variable_path.split_once('%')?;
        if variable.is_empty() || !suffix.starts_with(['/', '\\']) {
            return None;
        }
        let root = PathBuf::from(std::env::var_os(variable)?);
        if !root.is_absolute() || suffix.contains("${") || suffix.contains('%') {
            return None;
        }
        let expanded = root.join(suffix.trim_start_matches(['/', '\\']));
        if !expanded.starts_with(&root) {
            return None;
        }
        return Some(expanded);
    }
    if let Some(rest) = path.strip_prefix("${dataDir}") {
        let rest = rest.trim_start_matches('/');
        return one_core::app_dirs::data_dir()
            .map(|root| root.join("nsh").join(extension_id).join(rest));
    }
    if let Some(rest) = path.strip_prefix("${pluginDir}") {
        let rest = rest.trim_start_matches('/');
        return Some(if rest.is_empty() {
            extension_root.to_path_buf()
        } else {
            extension_root.join(rest)
        });
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return dirs::home_dir().map(|home| home.join(rest));
    }
    if path == "~" {
        return dirs::home_dir();
    }
    let path = Path::new(path);
    path.is_absolute().then(|| path.to_path_buf())
}

fn command_name(path: &str) -> Option<String> {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use extension_runtime::extension::manifest::ShellHostModule;

    use super::*;

    fn view(permissions: &[&str], modules: &[ShellHostModule]) -> RegisteredShellAppContribution {
        RegisteredShellAppContribution {
            extension_id: "dev.navop.grant-test".into(),
            extension_version: "0.1.0".into(),
            title: "页".into(),
            description: None,
            icon_path: None,
            entry_path: PathBuf::from("ui/bundle.js"),
            extension_root: PathBuf::from("."),
            category: None,
            keywords: Vec::new(),
            backends: BTreeMap::new(),
            modules: modules.iter().copied().collect::<BTreeSet<_>>(),
            permissions: permissions.iter().map(|p| (*p).to_string()).collect(),
            shell_api_version: "1.0".into(),
            required_nsh_version: Some("0.3.0".into()),
        }
    }

    #[test]
    fn windows_environment_paths_expand_without_granting_unresolved_paths() {
        let temp = tempfile::TempDir::new().unwrap();
        let variable = "NAVOP_HOSTS_GRANT_TEST";
        unsafe { std::env::set_var(variable, temp.path()) };
        let permission = format!("fs:read:%{variable}%\\System32\\drivers\\etc\\hosts");
        let (capability, skipped) = granted(&view(&[permission.as_str()], &[]));
        assert_eq!(capability.fs.read.len(), 1);
        assert_eq!(capability.fs.write.len(), 0);
        assert!(skipped.is_empty());
        unsafe { std::env::remove_var(variable) };
        let unresolved = format!("fs:read:%{variable}%\\System32\\drivers\\etc\\hosts");
        let (capability, skipped) = granted(&view(&[unresolved.as_str()], &[]));
        assert!(capability.fs.read.is_empty());
        assert_eq!(skipped, vec![unresolved]);
    }

    #[test]
    fn host_capability_follows_declared_modules() {
        let (capabilities, _) = granted(&view(
            &["shell:exec"],
            &[
                ShellHostModule::Resource,
                ShellHostModule::Log,
                ShellHostModule::Connections,
            ],
        ));
        // 裸名字和 `.*` 都在：`navop.log` 是 log 模块唯一宿主函数的真名，
        // `navop.resource.*` 才是它命名空间下函数的前缀匹配。
        for expected in [
            "navop.resource",
            "navop.resource.*",
            "navop.log",
            "navop.log.*",
            "navop.connections",
            "navop.connections.*",
        ] {
            assert!(
                capabilities.host.iter().any(|host| host == expected),
                "缺少 `{expected}`: {:?}",
                capabilities.host
            );
        }
        // 模块只放出命名空间，不预先放出具体函数名。
        assert!(
            !capabilities
                .host
                .iter()
                .any(|host| host == "navop.resource.read")
        );
    }

    /// v2 删除的旧模块即使残留在清单里（安装期会被 shell_validation 拒掉），
    /// 也不能靠这里派生能力——fail-closed 的第二道闸。
    #[test]
    fn legacy_modules_never_grant_host_capabilities() {
        let (capabilities, _) = granted(&view(
            &["shell:exec"],
            &[
                ShellHostModule::Context,
                ShellHostModule::I18n,
                ShellHostModule::Theme,
            ],
        ));
        for legacy in ["navop.context", "navop.i18n", "navop.theme"] {
            let wildcard = format!("{legacy}.*");
            assert!(
                !capabilities
                    .host
                    .iter()
                    .any(|host| host == legacy || host == &wildcard),
                "旧模块 `{legacy}` 不应派生宿主能力: {:?}",
                capabilities.host
            );
        }
    }

    /// nsh 的 Capabilities 没有 Unix socket 字段：这类权限必须显式丢弃并计入
    /// skipped（调用方据此告警），绝不静默变成"看起来授予了"。
    #[test]
    fn unix_socket_permission_is_dropped_with_explicit_skip() {
        let raw = "net:unix:/var/run/docker.sock";
        let (capabilities, skipped) = granted(&view(&["shell:exec", raw], &[]));
        assert!(
            capabilities.network.sockets.is_empty(),
            "{:?}",
            capabilities.network.sockets
        );
        assert!(
            capabilities.network.hosts.is_empty(),
            "{:?}",
            capabilities.network.hosts
        );
        assert_eq!(skipped, vec![raw.to_string()]);
    }

    /// macOS 上 /etc 与 /private/etc 是同一处：nsh 按文本比较根，只给
    /// canonical 文本会让页面读 /etc/hosts 判成未授权，所以清单里写的
    /// 原样路径必须保留。
    ///
    /// 只在 Unix 上跑：Windows 没有 `/etc/hosts` 这层符号链接语义，且
    /// `/etc/hosts` 不是绝对路径，`expand_path` 会按 fail-closed 跳过；
    /// Windows 的路径展开由 `windows_environment_paths_expand_without_
    /// granting_unresolved_paths` 覆盖。
    #[cfg(unix)]
    #[test]
    fn fs_root_keeps_authored_text_next_to_canonical() {
        let (capabilities, _) = granted(&view(&["fs:read:/etc/hosts"], &[]));
        assert!(
            capabilities.fs.read.iter().any(|path| path == "/etc/hosts"),
            "authored text must be granted: {:?}",
            capabilities.fs.read
        );

        let (capabilities, _) = granted(&view(&["fs:write:/etc/hosts"], &[]));
        assert!(
            capabilities
                .fs
                .write
                .iter()
                .any(|path| path == "/etc/hosts"),
            "authored text must be granted: {:?}",
            capabilities.fs.write
        );
    }

    #[test]
    fn spawn_permission_grants_execute_by_basename() {
        let (capabilities, skipped) =
            granted(&view(&["shell:exec", "spawn:./bin/docker-provider"], &[]));
        assert!(
            capabilities
                .process
                .execute
                .iter()
                .any(|name| name == "docker-provider")
        );
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn http_permission_grants_http_without_raw_sockets() {
        let (capabilities, skipped) = granted(&view(
            &["shell:exec", "net:http:api.example.com:8080"],
            &[],
        ));
        assert_eq!(capabilities.network.http.len(), 1);
        assert_eq!(capabilities.network.http[0].host.as_str(), "api.example.com");
        assert_eq!(capabilities.network.http[0].port, Some(8080));
        assert!(capabilities.network.sockets.is_empty());
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn http_port_range_expands_to_bounded_http_grants() {
        let (capabilities, skipped) = granted(&view(
            &["shell:exec", "net:http:localhost:8000-8002"],
            &[],
        ));
        assert_eq!(capabilities.network.http.len(), 3);
        assert_eq!(
            capabilities
                .network
                .http
                .iter()
                .map(|grant| grant.port)
                .collect::<Vec<_>>(),
            vec![Some(8000), Some(8001), Some(8002)]
        );
        assert!(capabilities.network.sockets.is_empty());
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn wildcard_http_permission_grants_any_host_and_port_without_sockets() {
        let (capabilities, skipped) = granted(&view(&["shell:exec", "net:http:*:*"], &[]));
        assert_eq!(capabilities.network.http.len(), 1);
        assert_eq!(capabilities.network.http[0].host.as_str(), "*");
        assert_eq!(capabilities.network.http[0].port, None);
        assert!(capabilities.network.sockets.is_empty());
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn user_pick_permission_grants_picker_only() {
        let (without_picker, _) = granted(&view(&["shell:exec"], &[]));
        assert!(!without_picker.picker);
        let (capabilities, skipped) = granted(&view(&["shell:exec", "fs:read:${user_pick}"], &[]));
        assert!(capabilities.picker);
        assert!(capabilities.fs.read.is_empty());
        assert!(capabilities.fs.write.is_empty());
        assert!(capabilities.process.execute.is_empty());
        assert!(capabilities.network.sockets.is_empty());
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn data_dir_permission_scopes_to_the_current_app_data_directory() {
        let (capabilities, skipped) = granted(&view(&["shell:exec", "fs:write:${dataDir}"], &[]));
        assert!(capabilities.fs.write.iter().any(|path| std::path::Path::new(path).ends_with("nsh/dev.navop.grant-test")), "{:?}", capabilities.fs.write);
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn plugin_dir_permission_also_grants_app_data_directory() {
        let (capabilities, skipped) = granted(&view(&["shell:exec", "fs:write:${pluginDir}"], &[]));
        assert!(capabilities.fs.write.iter().any(|path| std::path::Path::new(path).ends_with("nsh/dev.navop.grant-test")), "{:?}", capabilities.fs.write);
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn wildcard_network_permission_is_skipped_not_granted() {
        let (capabilities, skipped) = granted(&view(&["shell:exec", "net:tcp:*:1"], &[]));
        assert!(capabilities.network.sockets.is_empty());
        assert_eq!(skipped, vec!["net:tcp:*:1".to_string()]);
    }
}
