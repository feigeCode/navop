use super::security::{
    PermissionError, PermissionKind, PermissionRisk, ValidatedPermission, invalid, is_identifier,
    path_has_escape, permission_error, valid,
};

const MAX_NET_PORT_RANGE_SPAN: u16 = 100;

pub(super) fn validate_permission(
    permission: &str,
) -> Result<ValidatedPermission, PermissionError> {
    if permission == "shell:exec" {
        // shellApp 的强制样板声明：单独存在时不授予任何能力（真正能执行什么
        // 由 `spawn:` 白名单决定，原生组件另需本权限作为 allow_process 开关），
        // 因此不再计入「敏感权限」确认清单，避免纯前端扩展被无谓弹窗。
        return Ok(valid(
            permission,
            PermissionKind::Shell,
            PermissionRisk::Normal,
        ));
    }
    if permission.starts_with("fs:") {
        return validate_fs_permission(permission);
    }
    if permission.starts_with("net:") {
        return validate_net_permission(permission);
    }
    if permission.starts_with("spawn:") {
        return validate_spawn_permission(permission);
    }
    if permission.starts_with("secrets:") {
        return validate_secret_permission(permission);
    }
    if permission.starts_with("db:") {
        return validate_db_permission(permission);
    }
    if matches!(permission, "connections:open" | "connections:editor") {
        return Ok(valid(
            permission,
            PermissionKind::Host,
            PermissionRisk::Normal,
        ));
    }
    if permission.starts_with("connections:") {
        return invalid(
            permission,
            "连接权限必须是 connections:open 或 connections:editor",
        );
    }
    if permission.starts_with("ui:") {
        return validate_ui_permission(permission);
    }
    validate_host_permission(permission)
}

fn validate_fs_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    let Some(path) = permission
        .strip_prefix("fs:read:")
        .or_else(|| permission.strip_prefix("fs:write:"))
    else {
        return invalid(
            permission,
            "文件权限必须是 fs:read:<path> 或 fs:write:<path>",
        );
    };
    if path == "*" || path == "/" {
        return invalid(permission, "文件权限不能使用通配符或整盘根目录");
    }
    if path_has_escape(path) {
        return invalid(permission, "文件路径不能包含相对逃逸");
    }
    let allowed = path == "~"
        || path.starts_with("~/")
        || windows_env_path_prefix(path).is_some()
        || path.starts_with('/')
        || path == "${task.workspace}"
        || path == "${dataDir}"
        || path == "${user_pick}"
        || path == "${pluginDir}"
        || path.starts_with("${pluginDir}/");
    if !allowed {
        return invalid(permission, "文件路径必须是绝对路径、~/ 或允许的变量");
    }
    // shell 工具扩展会声明 ${pluginDir} 内读写自身数据；绝对路径写入
    //（如 /etc/hosts）本身就该在安装审批里以 High 呈现。
    let in_plugin_dir =
        path == "${pluginDir}" || path == "${dataDir}" || path.starts_with("${pluginDir}/");
    let risk = if permission.starts_with("fs:write:") && !in_plugin_dir {
        PermissionRisk::High
    } else if path == "~" {
        PermissionRisk::High
    } else {
        PermissionRisk::Normal
    };
    Ok(valid(permission, PermissionKind::FileSystem, risk))
}

fn windows_env_path_prefix(path: &str) -> Option<&str> {
    let rest = path.strip_prefix('%')?;
    let end = rest.find('%')?;
    let name = &rest[..end];
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
    {
        return None;
    }
    let tail = &rest[end + 1..];
    if tail.starts_with('/') || tail.starts_with('\\') {
        Some(name)
    } else {
        None
    }
}

fn validate_net_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    if permission.starts_with("net:http:") {
        return validate_http_permission(permission);
    }
    if let Some(path) = permission.strip_prefix("net:unix:") {
        if path == "/" || path == "*" || path_has_escape(path) {
            return invalid(permission, "Unix socket 路径不能是根目录、通配符或相对逃逸");
        }
        if !path.starts_with('/') && !path.starts_with("~/") {
            return invalid(permission, "Unix socket 必须使用绝对路径或 ~/ 路径");
        }
        return Ok(valid(
            permission,
            PermissionKind::Network,
            PermissionRisk::High,
        ));
    }
    let parts = permission.split(':').collect::<Vec<_>>();
    if parts.len() != 4 || !matches!(parts[1], "tcp" | "udp") {
        return invalid(permission, "网络权限必须是 net:tcp:<host>:<port-range>");
    }
    let host = parts[2];
    let port_range = parts[3];
    if host.is_empty() || port_range == "*" {
        return invalid(permission, "网络 host 不能为空且端口不能使用通配符");
    }
    let span = parse_port_range(port_range)
        .ok_or_else(|| permission_error(permission, "端口范围不合法"))?;
    if span > MAX_NET_PORT_RANGE_SPAN {
        return invalid(permission, "端口范围跨度不能超过 100");
    }
    let risk = if host == "*" {
        PermissionRisk::High
    } else {
        PermissionRisk::Normal
    };
    Ok(valid(permission, PermissionKind::Network, risk))
}

fn validate_http_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    let Some(endpoint) = permission.strip_prefix("net:http:") else {
        return invalid(permission, "HTTP 权限必须是 net:http:<host>:<port-range|*>");
    };
    let Some((host, port_range)) = endpoint.rsplit_once(':') else {
        return invalid(permission, "HTTP 权限必须同时声明 host 和端口");
    };
    if host.is_empty()
        || host
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '\\' | '?' | '#' | '@'))
    {
        return invalid(permission, "HTTP host 不能为空或包含 URL 分隔符");
    }
    if port_range != "*" {
        let span = parse_port_range(port_range)
            .ok_or_else(|| permission_error(permission, "HTTP 端口范围不合法"))?;
        if span > MAX_NET_PORT_RANGE_SPAN {
            return invalid(permission, "HTTP 端口范围跨度不能超过 100");
        }
    }
    let risk = if host == "*" || port_range == "*" {
        PermissionRisk::High
    } else {
        PermissionRisk::Normal
    };
    Ok(valid(permission, PermissionKind::Network, risk))
}

fn validate_spawn_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    let Some(path) = permission.strip_prefix("spawn:") else {
        return invalid(permission, "进程权限必须是 spawn:<path>");
    };
    if path == "/" || path == "*" || path_has_escape(path) {
        return invalid(permission, "spawn 路径不能是根目录、通配符或相对逃逸");
    }
    let allowed = path.starts_with("./") || path.starts_with("/usr/bin/");
    if !allowed {
        return invalid(
            permission,
            "spawn 路径必须在扩展目录内或 /usr/bin allowlist 内",
        );
    }
    Ok(valid(
        permission,
        PermissionKind::Spawn,
        PermissionRisk::Normal,
    ))
}

fn validate_secret_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    let Some(glob) = permission
        .strip_prefix("secrets:read:")
        .or_else(|| permission.strip_prefix("secrets:write:"))
    else {
        return invalid(
            permission,
            "凭证权限必须是 secrets:read:<glob> 或 secrets:write:<glob>",
        );
    };
    if !is_valid_secret_glob(glob) {
        return invalid(permission, "凭证 namespace 必须形如 ext.key 或 ext.*");
    }
    Ok(valid(
        permission,
        PermissionKind::Secrets,
        PermissionRisk::Normal,
    ))
}

fn validate_db_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    if permission == "db:connections:list" {
        return Ok(valid(
            permission,
            PermissionKind::Database,
            PermissionRisk::Normal,
        ));
    }
    let parts = permission.split(':').collect::<Vec<_>>();
    if matches!(
        permission,
        "db:editor:read" | "db:editor:write" | "db:results:read"
    ) {
        return Ok(valid(
            permission,
            PermissionKind::Database,
            PermissionRisk::High,
        ));
    }
    if parts.len() != 3 || !matches!(parts[1], "metadata" | "read" | "write" | "schema" | "admin") {
        return invalid(
            permission,
            "未知数据库权限；请使用 db:connections:list、db:<metadata|read|write|schema|admin>:<连接|*>、db:editor:read/write 或 db:results:read",
        );
    }
    let scope = parts[2];
    if !is_valid_db_scope(scope) {
        return invalid(permission, "数据库权限 scope 不能为空、路径或相对逃逸");
    }
    let risk = if matches!(parts[1], "write" | "schema" | "admin") {
        PermissionRisk::High
    } else {
        PermissionRisk::Normal
    };
    Ok(valid(permission, PermissionKind::Database, risk))
}

fn validate_ui_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    const UI_PERMISSIONS: &[&str] = &["ui:progress", "ui:notify", "ui:refresh_tree"];
    if UI_PERMISSIONS.contains(&permission) {
        return Ok(valid(
            permission,
            PermissionKind::Ui,
            PermissionRisk::Normal,
        ));
    }
    invalid(permission, "未知 UI 权限")
}

fn validate_host_permission(permission: &str) -> Result<ValidatedPermission, PermissionError> {
    const HOST_PERMISSIONS: &[&str] = &[
        "notifications:show",
        "host:ssh_tunnel",
        "host:open_browser",
        "host:clipboard:read",
        "host:clipboard:write",
    ];
    if HOST_PERMISSIONS.contains(&permission) {
        return Ok(valid(
            permission,
            PermissionKind::Host,
            PermissionRisk::Normal,
        ));
    }
    invalid(permission, "未知权限")
}

fn parse_port_range(port_range: &str) -> Option<u16> {
    let (start, end) = match port_range.split_once('-') {
        Some((start, end)) => (start.parse::<u16>().ok()?, end.parse::<u16>().ok()?),
        None => {
            let port = port_range.parse::<u16>().ok()?;
            (port, port)
        }
    };
    if start == 0 || end == 0 || end < start {
        return None;
    }
    Some(end - start + 1)
}

fn is_valid_secret_glob(glob: &str) -> bool {
    let Some((namespace, key)) = glob.split_once('.') else {
        return false;
    };
    is_identifier(namespace) && (key == "*" || is_identifier(key))
}

fn is_valid_db_scope(scope: &str) -> bool {
    !(scope.is_empty()
        || scope == "."
        || scope == ".."
        || scope.contains('/')
        || scope.contains('\\')
        || path_has_escape(scope))
}

#[cfg(test)]
mod tests {
    use super::{PermissionKind, PermissionRisk, validate_permission};

    #[test]
    fn connection_permissions_are_explicit_and_scoped() {
        for permission in ["connections:open", "connections:editor"] {
            let validated = validate_permission(permission).unwrap();
            assert_eq!(PermissionKind::Host, validated.kind);
            assert_eq!(PermissionRisk::Normal, validated.risk);
        }
        assert!(validate_permission("connections:*").is_err());
        assert!(validate_permission("connections:delete").is_err());
    }

    #[test]
    fn secret_permission_allows_termius_localkey_scope() {
        let permission = validate_permission("secrets:read:termius.localkey").unwrap();

        assert_eq!(permission.raw, "secrets:read:termius.localkey");
    }

    #[test]
    fn fs_write_outside_plugin_dir_is_high_risk() {
        let permission = validate_permission("fs:write:/etc/hosts").unwrap();
        assert_eq!(permission.risk, PermissionRisk::High);
    }

    #[test]
    fn fs_write_inside_plugin_dir_is_normal_risk() {
        let permission = validate_permission("fs:write:${pluginDir}/data").unwrap();
        assert_eq!(permission.risk, PermissionRisk::Normal);
    }

    #[test]
    fn fs_read_plugin_dir_is_allowed() {
        let permission = validate_permission("fs:read:${pluginDir}/assets").unwrap();
        assert_eq!(permission.risk, PermissionRisk::Normal);
    }

    #[test]
    fn fs_write_app_data_dir_is_allowed_as_plugin_owned_space() {
        let permission = validate_permission("fs:write:${dataDir}").unwrap();
        assert_eq!(permission.risk, PermissionRisk::Normal);
    }

    #[test]
    fn http_permission_supports_wildcard_host_and_port_as_high_risk() {
        let permission = validate_permission("net:http:*:*").unwrap();
        assert_eq!(permission.risk, PermissionRisk::High);
    }

    #[test]
    fn http_permission_keeps_bounded_port_ranges() {
        let permission = validate_permission("net:http:localhost:8000-8002").unwrap();
        assert_eq!(permission.risk, PermissionRisk::Normal);
        assert!(validate_permission("net:http:localhost:8000-8101").is_err());
    }
}
