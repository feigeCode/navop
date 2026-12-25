-- 快捷命令：区分「未改动的内置默认」与「用户数据」
--
-- 背景：`20260720000001_default_quick_commands.sql` 把 30 条内置命令直接 INSERT 进
-- `quick_commands` 业务表，表上没有可区分来源的列。云同步若按整表同步，每台设备都会
-- 把自己那份默认副本推上云端、再拉回其他设备，造成「同步一次多 30 条」的指数级重复。
--
-- 本迁移补齐 `is_builtin` 列并回填，同步侧只处理 `is_builtin = 0` 的行。
--
-- 内置命令是可编辑的：改名、改命令文本、置顶、改作用域到连接、改描述/分组/颜色/
-- 快捷键/排序都算用户修改。改过的内置命令属于用户数据，必须保持 `is_builtin = 0`
-- 参与云同步；只有与默认元组逐字段完全一致的未改动种子行才标记为内置。
-- 因此按「name/command/description/group/color/sort_order 配套元组 + 未置顶 + 全局 +
-- 无快捷键」整体匹配，而不是分别对 name / command 做集合匹配。
--
-- 注意：迁移执行器逐条执行 SQL。ALTER 若因列已存在报错，只有确认该列确实存在于
-- quick_commands 后才跳过这一条并继续后续回填；其他语句的重复列错误仍会使整项迁移回滚。
-- 回填语句本身用 WHERE 条件限定，因此从「ALTER 成功、版本未登记」的状态重入是安全的。

ALTER TABLE quick_commands ADD COLUMN is_builtin INTEGER NOT NULL DEFAULT 0;

WITH defaults(name, command, description, group_name, group_color, sort_order) AS (
    VALUES
        ('Disk Usage', 'df -h', 'Show mounted filesystem usage.', 'System', 'blue', 10),
        ('Memory Usage', 'free -h', 'Show memory usage.', 'System', 'blue', 20),
        ('Uptime', 'uptime', 'Show uptime and load average.', 'System', 'blue', 30),
        ('Current User', 'whoami', 'Show the current user.', 'System', 'blue', 40),
        ('System Information', 'uname -a', 'Show kernel and system information.', 'System', 'blue', 50),
        ('Running Processes', 'ps aux', 'List running processes.', 'System', 'blue', 60),
        ('Environment Variables', 'env | sort', 'List environment variables in name order.', 'System', 'blue', 70),
        ('Recent Journal Errors', 'journalctl -xe --no-pager', 'Show recent system journal errors.', 'System', 'blue', 80),

        ('IP Addresses', 'ip addr', 'Show network interface addresses.', 'Network', 'cyan', 110),
        ('Interface Config', 'ifconfig', 'Show network interfaces on systems without iproute2.', 'Network', 'cyan', 120),
        ('Listening Ports', 'ss -lntup', 'Show listening TCP and UDP sockets.', 'Network', 'cyan', 130),
        ('Network Connections', 'netstat -an', 'Show active network connections and listeners.', 'Network', 'cyan', 140),
        ('Ping Public DNS', 'ping -c 4 8.8.8.8', 'Check basic network reachability.', 'Network', 'cyan', 150),
        ('HTTP Response Headers', 'curl -I https://example.com', 'Fetch HTTP response headers.', 'Network', 'cyan', 160),
        ('DNS Lookup', 'nslookup example.com', 'Resolve a domain name through DNS.', 'Network', 'cyan', 170),

        ('Print Working Directory', 'pwd', 'Show the current directory.', 'Files', 'green', 210),
        ('List Files', 'ls -la', 'List files with details.', 'Files', 'green', 220),
        ('Directory Size', 'du -sh .', 'Show the total size of the current directory.', 'Files', 'green', 230),
        ('Child Sizes', 'du -sh * | sort -h', 'Show child sizes ordered from small to large.', 'Files', 'green', 240),
        ('Find Files', 'find . -maxdepth 2 -type f', 'List files up to two levels below the current directory.', 'Files', 'green', 250),

        ('Git Status', 'git status', 'Show repository status.', 'Git', 'purple', 310),
        ('Recent Git History', 'git log --oneline --graph --decorate -20', 'Show a compact graph of recent commits.', 'Git', 'purple', 320),
        ('Git Branches', 'git branch -vv', 'Show local branches and upstream tracking.', 'Git', 'purple', 330),
        ('Git Diff Summary', 'git diff --stat', 'Show a summary of unstaged changes.', 'Git', 'purple', 340),
        ('Git Remotes', 'git remote -v', 'Show configured repository remotes.', 'Git', 'purple', 350),

        ('Docker Containers', 'docker ps', 'List running containers.', 'Docker', 'orange', 410),
        ('Docker Images', 'docker images', 'List local container images.', 'Docker', 'orange', 420),
        ('Compose Services', 'docker compose ps', 'Show Docker Compose service status.', 'Docker', 'orange', 430),
        ('Docker Stats', 'docker stats --no-stream', 'Show a one-time container resource snapshot.', 'Docker', 'orange', 440),
        ('Docker Disk Usage', 'docker system df', 'Show Docker disk usage.', 'Docker', 'orange', 450)
)
UPDATE quick_commands
SET is_builtin = 1
WHERE connection_id IS NULL
  AND pinned = 0
  AND shortcut IS NULL
  AND EXISTS (
      SELECT 1
      FROM defaults
      WHERE quick_commands.name = defaults.name
        AND quick_commands.command = defaults.command
        AND quick_commands.description = defaults.description
        AND quick_commands.group_name = defaults.group_name
        AND quick_commands.group_color = defaults.group_color
        AND quick_commands.sort_order = defaults.sort_order
  );

CREATE INDEX IF NOT EXISTS idx_quick_commands_is_builtin ON quick_commands (is_builtin);
