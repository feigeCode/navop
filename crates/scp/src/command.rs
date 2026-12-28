//! SCP 模式的远程 shell 命令构造与 `ls -l` 输出解析。
//!
//! SCP（rcp 协议）只传文件内容，没有目录枚举与元数据能力，所以浏览、stat、
//! mkdir/rm/mv/chmod 都落在同一条 SSH 连接的 exec 通道上，用 POSIX shell
//! 命令补齐。这里集中构造这些命令，并把 `ls -l` 输出解析成 [`FileEntry`]。
//!
//! 安全约定：所有远端路径一律经 [`shell_quote`] 单引号转义后再拼进命令，
//! 避免路径里的空格、引号、`;`、`$()` 被当成命令执行。

use sftp::FileEntry;
use std::time::{Duration, UNIX_EPOCH};

/// 远端 `ls` 时间格式探测结果的标记行。
///
/// 远端 `ls` 家族差异很大：GNU coreutils / busybox 支持 `--time-style`，
/// BSD/macOS 用 `-D`，两者都不支持时退回 `--full-time` 的 ISO 时间。
/// 命令先打印标记行，再由调用方按标记选择解析方式。
pub(crate) const LS_MARKER_EPOCH: &str = "@@navop-ls=epoch";
pub(crate) const LS_MARKER_ISO: &str = "@@navop-ls=iso";
pub(crate) const LS_MARKER_UNSUPPORTED: &str = "@@navop-ls=unsupported";

/// 远端 `scp` 能力探测结果的标记行。
pub(crate) const SCP_MARKER_MODERN: &str = "@@navop-scp=modern";
pub(crate) const SCP_MARKER_LEGACY: &str = "@@navop-scp=legacy";
pub(crate) const SCP_MARKER_MISSING: &str = "@@navop-scp=missing";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LsFormat {
    /// `ls --time-style=+%s` 或 BSD `ls -D '%s'`：时间列是 Unix 秒。
    Epoch,
    /// `ls --full-time`：`2026-01-01 12:00:00.000000000 +0800`。
    Iso,
}

impl LsFormat {
    fn field_count(self) -> usize {
        match self {
            // perms links uid gid size epoch
            Self::Epoch => 6,
            // perms links uid gid size date time offset
            Self::Iso => 8,
        }
    }
}

/// `ls` 输出解析结果：标记行缺失或不支持时给出明确状态，而不是返回空目录。
#[derive(Debug)]
pub(crate) enum ListResult {
    Entries(Vec<FileEntry>),
    /// 远端 `ls` 既没有 `--time-style`、`-D` 也没有 `--full-time`。
    Unsupported,
    /// 缺少标记行：命令没有按预期执行（远端没有 `ls`、权限拒绝等）。
    NoMarker,
}

/// POSIX shell 单引号转义。
///
/// 安全字符原样输出保持可读性；其余字符整体用单引号包裹，内部单引号
/// 用 `'\''` 拼接。空串也走引号分支，避免生成残缺参数。
pub(crate) fn shell_quote(value: &str) -> String {
    if !value.is_empty() && value.bytes().all(is_safe_shell_byte) {
        return value.to_string();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn is_safe_shell_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'/' | b'.' | b'_' | b'-' | b'+' | b'@' | b'%' | b':' | b',' | b'='
        )
}

/// 拼接远端路径，避免出现 `//` 或丢失根目录。
pub(crate) fn join_remote(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        return name.to_string();
    }
    if dir == "/" {
        return format!("/{name}");
    }
    format!("{}/{}", dir.trim_end_matches('/'), name)
}

/// 远端路径的父目录；根目录的父目录仍是根目录。
pub(crate) fn remote_parent(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/",
        Some(index) => &trimmed[..index],
        None if trimmed.is_empty() => "/",
        None => ".",
    }
}

/// 远端路径的最后一段（SCP 的 C/D 记录只接受单层名称）。
pub(crate) fn remote_file_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

/// 把路径变成不会被当成选项的操作数。
///
/// 不能依赖 `--` 结束选项：BSD/macOS 与 BusyBox 的 `chmod` 会把 `--` 当成文件名
/// （`chmod 600 -- f` 报 `chmod: --: No such file or directory`）。统一改成
/// 给以 `-` 开头的相对路径加 `./` 前缀，这种写法在所有 POSIX 实现上都成立。
fn path_operand(path: &str) -> String {
    if path.starts_with('-') {
        shell_quote(&format!("./{path}"))
    } else {
        shell_quote(path)
    }
}

/// 远端名字能否直接放进 SCP 的 `C`/`D` 记录。
///
/// 记录以换行结尾，名字里一旦出现换行或 `/` 就会破坏协议或越权写到别处。
pub(crate) fn is_valid_record_name(name: &str) -> bool {
    !(name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\n')
        || name.contains('\r')
        || name.contains('\0'))
}

/// 解析 `ls -l` 风格的时间串，返回 Unix 秒。
fn parse_iso_epoch(date: &str, time: &str, offset: &str) -> Option<i64> {
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }

    let clock = time.split('.').next()?;
    let mut clock_parts = clock.split(':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next()?.parse().ok()?;
    let second: i64 = clock_parts.next()?.parse().ok()?;
    if clock_parts.next().is_some() || !(0..24).contains(&hour) {
        return None;
    }

    // `+0800` / `-0530`：本地时间相对 UTC 的偏移。
    let bytes = offset.as_bytes();
    if bytes.len() != 5 || !matches!(bytes[0], b'+' | b'-') {
        return None;
    }
    let offset_hours: i64 = offset[1..3].parse().ok()?;
    let offset_minutes: i64 = offset[3..5].parse().ok()?;
    let offset_seconds =
        (offset_hours * 3600 + offset_minutes * 60) * if bytes[0] == b'-' { -1 } else { 1 };

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds)
}

/// 公历日期 → 自 1970-01-01 起的天数（Howard Hinnant 的 civil_from_days 反算）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `-rwxr-sr-t` 这样的权限串 → Unix mode 位。
fn parse_mode(perms: &str) -> u32 {
    let chars: Vec<char> = perms.chars().collect();
    if chars.len() < 10 {
        return 0;
    }
    let bits = [
        (0o400, 0o200, 0o100),
        (0o040, 0o020, 0o010),
        (0o004, 0o002, 0o001),
    ];
    let mut mode = 0;
    for (index, (read, write, exec)) in bits.into_iter().enumerate() {
        let base = index * 3 + 1;
        if chars[base] == 'r' {
            mode |= read;
        }
        if chars[base + 1] == 'w' {
            mode |= write;
        }
        // 含 setuid/setgid/sticky 的 `s`/`t` 同时表示可执行位。
        if matches!(chars[base + 2], 'x' | 's' | 't') {
            mode |= exec;
        }
    }
    if matches!(chars[3], 's' | 'S') {
        mode |= 0o4000;
    }
    if matches!(chars[6], 's' | 'S') {
        mode |= 0o2000;
    }
    if matches!(chars[9], 't' | 'T') {
        mode |= 0o1000;
    }
    mode
}

/// 按空白切出前 `count` 个字段，返回字段与剩余内容（名字可能含空格）。
fn split_first_fields(line: &str, count: usize) -> Option<(Vec<&str>, &str)> {
    let mut rest = line;
    let mut fields = Vec::with_capacity(count);
    for _ in 0..count {
        rest = rest.trim_start_matches(' ');
        if rest.is_empty() {
            return None;
        }
        match rest.find(' ') {
            Some(end) => {
                fields.push(&rest[..end]);
                rest = &rest[end..];
            }
            None => {
                fields.push(rest);
                rest = "";
            }
        }
    }
    Some((fields, rest.trim_start_matches(' ')))
}

/// 解析单行 `ls -l` 输出；无法识别的行返回 `None` 由调用方跳过。
fn parse_entry_line(
    line: &str,
    format: LsFormat,
    base: &str,
    allow_path: bool,
) -> Option<FileEntry> {
    let line = line.trim_end_matches('\r');
    if line.is_empty() || line.starts_with("total ") {
        return None;
    }
    let (fields, rest) = split_first_fields(line, format.field_count())?;
    let perms = fields[0];
    let first = perms.chars().next()?;
    if !matches!(first, '-' | 'd' | 'l' | 'c' | 'b' | 'p' | 's') || perms.len() < 10 {
        return None;
    }

    let uid = fields[2].parse::<u32>().ok();
    let gid = fields[3].parse::<u32>().ok();
    let size = fields[4].parse::<u64>().ok()?;
    let modified = match format {
        LsFormat::Epoch => fields[5].parse::<i64>().ok()?,
        LsFormat::Iso => parse_iso_epoch(fields[5], fields[6], fields[7])?,
    };
    let modified = if modified <= 0 {
        UNIX_EPOCH
    } else {
        UNIX_EPOCH + Duration::from_secs(modified as u64)
    };

    // 符号链接显示为 `name -> target`，面板上只保留名称本身。
    let name = match rest.find(" -> ") {
        Some(index) => &rest[..index],
        None => rest,
    };
    // 列目录时名字必须是单层名称（防止拼出越权路径）；`ls -d <绝对路径>` 的
    // 输出本身就是带 `/` 的完整路径，由调用方改写回传入的 base。
    if name.is_empty() || name == "." || name == ".." || (name.contains('/') && !allow_path) {
        return None;
    }

    Some(FileEntry {
        name: name.to_string(),
        path: join_remote(base, name),
        size,
        modified,
        is_dir: first == 'd',
        is_symlink: first == 'l',
        is_symlink_to_dir: false,
        permissions: parse_mode(perms),
        uid,
        gid,
        user: None,
        group: None,
    })
}

/// 解析 `ls_command` 的输出。
pub(crate) fn parse_ls_stdout(stdout: &str, base: &str, single: bool) -> ListResult {
    let mut lines = stdout.lines();
    let Some(marker) = lines.next().map(str::trim) else {
        return ListResult::NoMarker;
    };
    let format = match marker {
        LS_MARKER_EPOCH => LsFormat::Epoch,
        LS_MARKER_ISO => LsFormat::Iso,
        LS_MARKER_UNSUPPORTED => return ListResult::Unsupported,
        _ => return ListResult::NoMarker,
    };

    if single {
        let entry = lines
            .find_map(|line| parse_entry_line(line, format, base, true))
            .map(|mut entry| {
                // `ls -d <path>` 的 base 就是 path 本身：名字取最后一段，
                // 路径原样保留（`ls` 输出的是完整路径）。
                entry.name = remote_file_name(base).to_string();
                entry.path = base.to_string();
                entry
            });
        return match entry {
            Some(entry) => ListResult::Entries(vec![entry]),
            None => ListResult::Entries(Vec::new()),
        };
    }

    let entries = lines
        .filter_map(|line| parse_entry_line(line, format, base, false))
        .collect();
    ListResult::Entries(entries)
}

/// 构造列目录命令；`single` 时用 `-d` 只列出路径本身（等价 stat）。
pub(crate) fn ls_command(path: &str, single: bool) -> String {
    let path = path_operand(path);
    let flag = if single { "-d" } else { "" };
    format!(
        "if ls -lan --time-style=+%s / >/dev/null 2>&1; then\n\
         \x20 printf '%s\\n' '{LS_MARKER_EPOCH}'\n\
         \x20 ls -lan {flag} --time-style=+%s {path}\n\
         elif ls -lan -D '%s' / >/dev/null 2>&1; then\n\
         \x20 printf '%s\\n' '{LS_MARKER_EPOCH}'\n\
         \x20 ls -lan {flag} -D '%s' {path}\n\
         elif ls -lan --full-time / >/dev/null 2>&1; then\n\
         \x20 printf '%s\\n' '{LS_MARKER_ISO}'\n\
         \x20 ls -lan {flag} --full-time {path}\n\
         else\n\
         \x20 printf '%s\\n' '{LS_MARKER_UNSUPPORTED}'\n\
         fi"
    )
}

pub(crate) fn stat_command(path: &str) -> String {
    ls_command(path, true)
}

/// 判断路径（跟随符号链接后）是否为目录。
///
/// `ls -l` 对符号链接显示的是链接本身（`l...`），要区分「指向目录的链接」
/// 需要在远端跟随链接探测；`test -d` 是所有 POSIX shell 都支持的最短路径。
pub(crate) fn test_directory_command(path: &str) -> String {
    format!(
        "if [ -d {} ]; then printf '%s\\n' 'dir'; else printf '%s\\n' 'other'; fi",
        path_operand(path)
    )
}

pub(crate) fn mkdir_command(path: &str) -> String {
    format!("mkdir {}", path_operand(path))
}

/// 递归建目录：目录已存在时视为成功。
pub(crate) fn mkdir_parents_command(path: &str) -> String {
    format!("mkdir -p {}", path_operand(path))
}

pub(crate) fn rename_command(old_path: &str, new_path: &str) -> String {
    format!(
        "mv -f {} {}",
        path_operand(old_path),
        path_operand(new_path)
    )
}

pub(crate) fn remove_file_command(path: &str) -> String {
    format!("rm -f {}", path_operand(path))
}

pub(crate) fn remove_dir_command(path: &str) -> String {
    format!("rmdir {}", path_operand(path))
}

pub(crate) fn remove_tree_command(path: &str) -> String {
    format!("rm -rf {}", path_operand(path))
}

pub(crate) fn chmod_command(mode: u32, path: &str) -> String {
    format!("chmod {:o} {}", mode & 0o7777, path_operand(path))
}

/// 取真实绝对路径：`cd` + `pwd -P` 解析符号链接，不依赖远端是否装了 `realpath`。
pub(crate) fn realpath_command(path: &str) -> String {
    let quoted = path_operand(path);
    format!(
        "target={quoted}\n\
         if [ ! -e \"$target\" ] && [ ! -L \"$target\" ]; then\n\
         \x20 printf '%s\\n' '@@navop-missing'\n\
         \x20 exit 1\n\
         fi\n\
         if [ -d \"$target\" ]; then\n\
         \x20 cd \"$target\" && pwd -P\n\
         else\n\
         \x20 base=$(dirname \"$target\") && cd \"$base\" && printf '%s/%s\\n' \"$(pwd -P)\" \"$(basename \"$target\")\"\n\
         fi"
    )
}

/// 读文件：多读 1 字节用于判断是否超过 `max_bytes`，避免把超大文件整个拉回内存。
pub(crate) fn read_file_command(path: &str, max_bytes: usize) -> String {
    format!(
        "head -c {} {}",
        max_bytes.saturating_add(1),
        path_operand(path)
    )
}

/// 写文件：先写同目录临时文件再原子替换，避免中途失败留下半个文件。
pub(crate) fn write_file_command(path: &str, temp_path: &str) -> String {
    format!(
        "tmp={tmp}\n\
         final={final_path}\n\
         if cat > \"$tmp\"; then\n\
         \x20 mv -f \"$tmp\" \"$final\"\n\
         else\n\
         \x20 rm -f \"$tmp\"\n\
         \x20 exit 1\n\
         fi",
        tmp = path_operand(temp_path),
        final_path = path_operand(path),
    )
}

/// 探测远端 `scp` 是否存在、是否支持 OpenSSH 9+ 的 `-O`（强制 rcp 协议）。
///
/// OpenSSH 9.0 起 `scp` 默认走 SFTP 协议；不传 `-O` 时远端进程不会说 rcp，
/// 传输会立刻失步。老版本没有 `-O`，传了会直接报 invalid option，所以必须在
/// 连接时探测一次，之后所有传输都按探测结果构造命令。
pub(crate) fn detect_scp_command() -> String {
    format!(
        "probe=$(LC_ALL=C scp -O 2>&1)\n\
         case \"$probe\" in\n\
         \x20 *'invalid option'*|*'illegal option'*|*'unknown option'*|*'unsupported option'*)\n\
         \x20   if command -v scp >/dev/null 2>&1; then printf '%s\\n' '{SCP_MARKER_LEGACY}'; else printf '%s\\n' '{SCP_MARKER_MISSING}'; fi ;;\n\
         \x20 *)\n\
         \x20   if command -v scp >/dev/null 2>&1; then printf '%s\\n' '{SCP_MARKER_MODERN}'; else printf '%s\\n' '{SCP_MARKER_MISSING}'; fi ;;\n\
         esac"
    )
}

/// 把 `realpath_command` 的输出清洗成绝对路径。
pub(crate) fn parse_realpath(stdout: &str) -> Option<String> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if line.contains('\0') {
        return None;
    }
    if line.starts_with("@@navop-missing") {
        return None;
    }
    if line.starts_with('/') {
        Some(line.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_keeps_simple_paths_readable() {
        assert_eq!(shell_quote("/var/log/app.log"), "/var/log/app.log");
        assert_eq!(shell_quote("relative/dir-1_2.txt"), "relative/dir-1_2.txt");
    }

    #[test]
    fn shell_quote_wraps_special_characters() {
        assert_eq!(shell_quote("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(shell_quote("/tmp/a;rm -rf /"), "'/tmp/a;rm -rf /'");
        assert_eq!(shell_quote("/tmp/it's"), "'/tmp/it'\\''s'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("$(whoami)"), "'$(whoami)'");
        assert_eq!(shell_quote("~"), "'~'");
    }

    #[test]
    fn join_remote_handles_root_and_trailing_slash() {
        assert_eq!(join_remote("/", "a"), "/a");
        assert_eq!(join_remote("/srv/", "a"), "/srv/a");
        assert_eq!(join_remote("", "a"), "a");
    }

    #[test]
    fn remote_parent_and_name_split_last_component() {
        assert_eq!(remote_parent("/srv/a/b.txt"), "/srv/a");
        assert_eq!(remote_parent("/b.txt"), "/");
        assert_eq!(remote_parent("/srv/dir/"), "/srv");
        assert_eq!(remote_file_name("/srv/a/b.txt"), "b.txt");
        assert_eq!(remote_file_name("/srv/dir/"), "dir");
        assert_eq!(remote_file_name("b.txt"), "b.txt");
    }

    #[test]
    fn record_name_rejects_path_separators_and_newlines() {
        assert!(is_valid_record_name("ok.txt"));
        assert!(is_valid_record_name("a b"));
        assert!(!is_valid_record_name(""));
        assert!(!is_valid_record_name("."));
        assert!(!is_valid_record_name(".."));
        assert!(!is_valid_record_name("a/b"));
        assert!(!is_valid_record_name("a\nb"));
    }

    #[test]
    fn parse_mode_reads_permission_bits() {
        assert_eq!(parse_mode("-rw-r--r--"), 0o644);
        assert_eq!(parse_mode("drwxr-xr-x"), 0o755);
        assert_eq!(parse_mode("-rwsr-sr-t"), 0o7755);
        // 大写 S/T 仍然置 setuid/setgid/sticky，只是清掉可执行位。
        assert_eq!(parse_mode("-rwSr-Sr-T"), 0o7644);
        assert_eq!(parse_mode("too-short"), 0);
    }

    #[test]
    fn parse_epoch_line_builds_entry() {
        let stdout = format!(
            "{LS_MARKER_EPOCH}\n\
             total 8\n\
             drwxr-xr-x 2 1000 1000 4096 1700000000 docs\n\
             -rw-r--r-- 1 1000 1000 12 1700000100 notes.txt\n"
        );
        let ListResult::Entries(entries) = parse_ls_stdout(&stdout, "/srv", false) else {
            panic!("expected entries");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "docs");
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].path, "/srv/docs");
        assert_eq!(entries[0].permissions, 0o755);
        assert_eq!(entries[1].size, 12);
        assert_eq!(
            entries[1].modified,
            UNIX_EPOCH + Duration::from_secs(1_700_000_100)
        );
    }

    #[test]
    fn parse_line_keeps_names_with_spaces_and_strips_symlink_target() {
        let stdout = format!(
            "{LS_MARKER_EPOCH}\n\
             -rw-r--r-- 1 0 0 3 1700000000 a b c.txt\n\
             lrwxrwxrwx 1 0 0 7 1700000000 link -> target\n"
        );
        let ListResult::Entries(entries) = parse_ls_stdout(&stdout, "/srv", false) else {
            panic!("expected entries");
        };
        assert_eq!(entries[0].name, "a b c.txt");
        assert_eq!(entries[0].path, "/srv/a b c.txt");
        assert_eq!(entries[1].name, "link");
        assert!(!entries[1].is_dir);
        assert!(entries[1].is_symlink);
        assert!(!entries[1].is_symlink_to_dir);
    }

    #[test]
    fn parse_iso_line_uses_timezone_offset() {
        // 本地时间 2026-01-02 03:04:05 +0800 == 2026-01-01 19:04:05 UTC
        let stdout = format!(
            "{LS_MARKER_ISO}\n\
             -rw-r--r-- 1 0 0 7 2026-01-02 03:04:05.000000000 +0800 file.txt\n"
        );
        let ListResult::Entries(entries) = parse_ls_stdout(&stdout, "/srv", false) else {
            panic!("expected entries");
        };
        let expected = UNIX_EPOCH + Duration::from_secs(1_767_294_245);
        assert_eq!(entries[0].modified, expected);
    }

    #[test]
    fn parse_reports_unsupported_and_missing_marker() {
        assert!(matches!(
            parse_ls_stdout(&format!("{LS_MARKER_UNSUPPORTED}\n"), "/srv", false),
            ListResult::Unsupported
        ));
        assert!(matches!(
            parse_ls_stdout("ls: cannot access '/srv'\n", "/srv", false),
            ListResult::NoMarker
        ));
    }

    #[test]
    fn parse_single_keeps_full_path() {
        let stdout = format!("{LS_MARKER_EPOCH}\n-rw-r--r-- 1 0 0 5 1700000000 report.pdf\n");
        let ListResult::Entries(entries) = parse_ls_stdout(&stdout, "/srv/report.pdf", true) else {
            panic!("expected entry");
        };
        assert_eq!(entries[0].path, "/srv/report.pdf");
        assert_eq!(entries[0].name, "report.pdf");
        assert_eq!(entries[0].size, 5);
    }

    #[test]
    fn commands_quote_paths() {
        assert_eq!(mkdir_command("/srv/a b"), "mkdir '/srv/a b'");
        assert_eq!(rename_command("/srv/a", "/srv/b"), "mv -f /srv/a /srv/b");
        assert_eq!(chmod_command(0o755, "/srv/a"), "chmod 755 /srv/a");
        assert_eq!(remove_tree_command("/srv/a;b"), "rm -rf '/srv/a;b'");
        assert_eq!(
            test_directory_command("/srv/link"),
            "if [ -d /srv/link ]; then printf '%s\\n' 'dir'; else printf '%s\\n' 'other'; fi"
        );
        assert!(test_directory_command("/srv/a b").contains("[ -d '/srv/a b' ]"));
    }

    /// BSD/macOS 与 BusyBox 的 `chmod` 把 `--` 当文件名，所以任何命令都不能带 `--`。
    #[test]
    fn commands_never_end_options_with_double_dash() {
        let commands = [
            ls_command("/srv", false),
            ls_command("/srv/a.txt", true),
            mkdir_command("/srv/a"),
            mkdir_parents_command("/srv/a"),
            rename_command("/srv/a", "/srv/b"),
            remove_file_command("/srv/a"),
            remove_dir_command("/srv/a"),
            remove_tree_command("/srv/a"),
            chmod_command(0o644, "/srv/a"),
            realpath_command("/srv/a"),
            read_file_command("/srv/a", 4096),
            write_file_command("/srv/a", "/srv/.a.tmp"),
        ];
        for command in commands {
            assert!(
                !command.contains(" -- "),
                "命令不能依赖 `--` 结束选项：{command}"
            );
        }
    }

    /// 以 `-` 开头的相对路径要加 `./` 前缀，避免被执行文件当成选项。
    #[test]
    fn leading_dash_paths_are_prefixed() {
        assert_eq!(mkdir_command("-rf"), "mkdir ./-rf");
        assert_eq!(chmod_command(0o600, "-x"), "chmod 600 ./-x");
        assert_eq!(read_file_command("-f", 8), "head -c 9 ./-f");
        // 绝对路径不需要前缀
        assert_eq!(remove_file_command("/-f"), "rm -f /-f");
    }

    #[test]
    fn realpath_output_is_cleaned() {
        assert_eq!(parse_realpath("/srv/real\n"), Some("/srv/real".to_string()));
        assert_eq!(parse_realpath("@@navop-missing\n"), None);
        assert_eq!(parse_realpath("relative/path\n"), None);
    }
}
