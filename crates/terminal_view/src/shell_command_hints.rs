#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShellCommandHint {
    pub command: &'static str,
    pub description: &'static str,
}

const fn hint(command: &'static str, description: &'static str) -> ShellCommandHint {
    ShellCommandHint {
        command,
        description,
    }
}

const SHELL_COMMAND_HINTS: &[ShellCommandHint] = &[
    // Files and directories
    hint("ls", "List directory contents"),
    hint("ls -la", "List all files with details"),
    hint("ls -lh", "List files with human-readable sizes"),
    hint("pwd", "Print the working directory"),
    hint("cd ..", "Go to the parent directory"),
    hint("cd -", "Return to the previous directory"),
    hint("mkdir -p", "Create a directory and missing parents"),
    hint("cp -R", "Copy a directory recursively"),
    hint("mv", "Move or rename a file"),
    hint("rm -i", "Remove a file with confirmation"),
    hint("rm -ri", "Remove a directory with confirmation"),
    hint("touch", "Create an empty file or update its timestamp"),
    hint("file", "Inspect a file type"),
    hint("stat", "Show file metadata"),
    hint("ln -s", "Create a symbolic link"),
    hint("tree -L 2", "Show two directory levels"),
    hint("find . -name", "Find files by name below this directory"),
    hint("find . -type f", "Find files below this directory"),
    hint("find . -type d", "Find directories below this directory"),
    hint("du -sh *", "Summarize disk usage by directory entry"),
    hint("df -h", "Show filesystem disk usage"),
    // Text and search
    hint("cat", "Print a file"),
    hint("less", "View a file page by page"),
    hint("head -n 50", "Show the first 50 lines"),
    hint("tail -n 50", "Show the last 50 lines"),
    hint("tail -f", "Follow appended log output"),
    hint("grep -Rni", "Search recursively, ignoring case"),
    hint(
        "grep -Rni --exclude-dir=.git",
        "Search recursively without Git metadata",
    ),
    hint("wc -l", "Count lines"),
    hint("sort", "Sort input lines"),
    hint("uniq -c", "Count adjacent duplicate lines"),
    hint("diff -u", "Compare two files with unified context"),
    // System and processes
    hint("ps aux", "List running processes"),
    hint("top", "Monitor processes interactively"),
    hint("htop", "Monitor processes with an interactive dashboard"),
    hint("pgrep -af", "Find processes by name"),
    hint("kill -TERM", "Ask a process to terminate"),
    hint("jobs", "List shell jobs"),
    hint("bg", "Resume a job in the background"),
    hint("fg", "Bring a job to the foreground"),
    hint("free -h", "Show memory usage"),
    hint("uptime", "Show uptime and load averages"),
    hint("uname -a", "Show kernel and system information"),
    hint("hostnamectl", "Show host and operating system information"),
    hint("lscpu", "Show CPU information"),
    hint("lsblk", "List block devices"),
    hint("lsusb", "List USB devices"),
    hint("lspci", "List PCI devices"),
    hint("lsof -i -P -n", "List processes using network sockets"),
    hint("env", "Show environment variables"),
    hint("which", "Locate a command"),
    hint("command -v", "Resolve a command path or shell definition"),
    hint("type", "Describe how the shell resolves a command"),
    hint("date -Is", "Print the date in ISO 8601 format"),
    hint("timedatectl", "Show system time settings"),
    hint("history", "Show shell command history"),
    hint("man", "Open a command manual"),
    // Networking
    hint("ip addr", "Show network interface addresses"),
    hint("ip link", "Show network interfaces"),
    hint("ip route", "Show routing table entries"),
    hint("ifconfig", "Show legacy network interface configuration"),
    hint("ss -lntup", "Show listening TCP and UDP sockets"),
    hint("ss -lntp", "Show listening TCP sockets and processes"),
    hint("netstat -lntup", "Show listening sockets with netstat"),
    hint("ping -c 4", "Send four ICMP echo requests"),
    hint("curl -I", "Fetch response headers"),
    hint("curl -fsSL", "Download a URL with useful failure handling"),
    hint("wget", "Download a URL"),
    hint("dig", "Query DNS records"),
    hint("nslookup", "Look up DNS records"),
    hint("traceroute", "Trace the route to a host"),
    hint("ssh", "Connect to a remote shell"),
    hint("ssh -p 2222", "Connect to SSH on port 2222"),
    hint("scp", "Copy a file over SSH"),
    hint("sftp", "Open an interactive SFTP session"),
    hint("rsync -avh", "Synchronize files with progress details"),
    // Users and permissions
    hint("whoami", "Print the current user"),
    hint("id", "Show user and group IDs"),
    hint("who", "Show signed-in users"),
    hint("w", "Show signed-in users and their activity"),
    hint("sudo -l", "List allowed sudo commands"),
    hint("sudo -i", "Open a root login shell"),
    hint("chmod 644", "Set read-write owner and read-only others"),
    hint("chmod 755", "Set executable permissions"),
    hint("chmod -R u+rwX", "Grant owner access recursively"),
    hint("chown", "Change file ownership"),
    hint("passwd", "Change a user password"),
    // Services and logs
    hint("systemctl status", "Show a service status"),
    hint("systemctl restart", "Restart a service"),
    hint("systemctl reload", "Reload a service configuration"),
    hint("systemctl start", "Start a service"),
    hint("systemctl stop", "Stop a service"),
    hint("systemctl enable --now", "Enable and start a service"),
    hint("systemctl disable", "Disable a service at boot"),
    hint("systemctl is-active", "Check whether a service is active"),
    hint(
        "systemctl list-units --type=service",
        "List loaded services",
    ),
    hint("journalctl -f", "Follow system journal entries"),
    hint(
        "journalctl -xe",
        "Show recent journal entries with explanations",
    ),
    hint("journalctl -u", "Show journal entries for a service"),
    hint(
        "journalctl --since today",
        "Show journal entries from today",
    ),
    hint(
        "journalctl -p err",
        "Show error and higher-priority journal entries",
    ),
    hint("dmesg -T", "Show kernel messages with timestamps"),
    // Packages
    hint("sudo apt update", "Refresh APT package indexes"),
    hint("sudo apt upgrade", "Upgrade APT packages"),
    hint("sudo apt install", "Install an APT package"),
    hint("apt list --upgradable", "List upgradable APT packages"),
    hint("sudo dnf update", "Update DNF packages"),
    hint("sudo dnf install", "Install a DNF package"),
    hint("sudo yum update", "Update YUM packages"),
    hint("sudo pacman -Syu", "Update Arch Linux packages"),
    hint("brew update", "Refresh Homebrew package indexes"),
    hint("brew upgrade", "Upgrade Homebrew packages"),
    hint("brew install", "Install a Homebrew package"),
    // Archives
    hint("tar -tzf", "List a gzip-compressed tar archive"),
    hint("tar -xzf", "Extract a gzip-compressed tar archive"),
    hint("tar -czf", "Create a gzip-compressed tar archive"),
    hint("unzip -l", "List a ZIP archive"),
    hint("unzip", "Extract a ZIP archive"),
    hint("zip -r", "Create a ZIP archive recursively"),
    hint("gzip", "Compress a file with gzip"),
    hint("gunzip", "Decompress a gzip file"),
    // Git
    hint("git status", "Show working tree status"),
    hint("git status --short", "Show concise working tree status"),
    hint("git status --branch", "Show branch and working tree status"),
    hint("git switch", "Switch branches"),
    hint("git switch -c", "Create and switch to a branch"),
    hint("git stash", "Stash working tree changes"),
    hint("git stash list", "List stashed changes"),
    hint("git stash pop", "Apply and remove the latest stash"),
    hint(
        "git show --stat",
        "Show a commit with changed-file statistics",
    ),
    hint("git branch", "List local branches"),
    hint("git branch --all", "List local and remote branches"),
    hint("git diff", "Show unstaged changes"),
    hint("git diff --staged", "Show staged changes"),
    hint("git diff --stat", "Summarize changes"),
    hint(
        "git log --oneline --graph --decorate -20",
        "Show recent commit history",
    ),
    hint("git add -p", "Stage changes interactively"),
    hint("git add .", "Stage changes below this directory"),
    hint("git restore --staged", "Unstage changes"),
    hint(
        "git fetch --all --prune",
        "Fetch remotes and prune stale references",
    ),
    hint("git pull --ff-only", "Pull without creating a merge commit"),
    hint(
        "git push -u origin HEAD",
        "Push and track the current branch",
    ),
    hint("git remote -v", "List remote repositories"),
    // Containers and orchestration
    hint("docker ps", "List running containers"),
    hint("docker ps -a", "List all containers"),
    hint("docker images", "List container images"),
    hint("docker logs -f", "Follow container logs"),
    hint(
        "docker logs --tail 100",
        "Show the last 100 container log lines",
    ),
    hint("docker exec -it", "Run a command in a container"),
    hint("docker start", "Start a container"),
    hint("docker stop", "Stop a container"),
    hint("docker restart", "Restart a container"),
    hint("docker inspect", "Inspect a container or image"),
    hint("docker stats", "Show live container resource usage"),
    hint("docker system df", "Show Docker disk usage"),
    hint("docker compose ps", "List Compose services"),
    hint(
        "docker compose up -d",
        "Start Compose services in the background",
    ),
    hint("docker compose logs -f", "Follow Compose service logs"),
    hint("docker compose down", "Stop and remove Compose resources"),
    hint("kubectl get nodes", "List Kubernetes nodes"),
    hint("kubectl get pods", "List Kubernetes pods"),
    hint("kubectl get pods -A", "List pods in all namespaces"),
    hint("kubectl get services", "List Kubernetes services"),
    hint("kubectl describe pod", "Describe a Kubernetes pod"),
    hint("kubectl logs -f", "Follow Kubernetes pod logs"),
    hint("kubectl top pods", "Show Kubernetes pod resource usage"),
    hint("kubectl rollout status", "Check a Kubernetes rollout"),
    hint(
        "kubectl config current-context",
        "Show the current Kubernetes context",
    ),
    hint("kubectl config get-contexts", "List Kubernetes contexts"),
    // Development and session tools
    hint("cargo check", "Check a Rust project"),
    hint("cargo test", "Run Rust tests"),
    hint("cargo clippy", "Lint a Rust project"),
    hint("cargo fmt", "Format Rust code"),
    hint("cargo build --release", "Build optimized Rust binaries"),
    hint("npm install", "Install JavaScript dependencies"),
    hint("npm test", "Run JavaScript tests"),
    hint("npm run dev", "Start the development script"),
    hint("npm run build", "Run the production build script"),
    hint(
        "python3 -m venv .venv",
        "Create a Python virtual environment",
    ),
    hint(
        "python3 -m http.server 8000",
        "Serve this directory over HTTP",
    ),
    hint("tmux new -s", "Create a named tmux session"),
    hint("tmux attach -t", "Attach to a tmux session"),
    hint("tmux ls", "List tmux sessions"),
    hint("crontab -l", "List cron jobs"),
    hint("crontab -e", "Edit cron jobs"),
];

/// Returns curated command-line completions without inspecting or executing a shell.
pub(crate) fn suggest_shell_commands(query: &str, limit: usize) -> Vec<ShellCommandHint> {
    matching_shell_commands(query).take(limit).collect()
}

/// Appends built-in completions after history, preserving history order and avoiding duplicates.
pub(crate) fn extend_with_shell_commands(matches: &mut Vec<String>, query: &str, limit: usize) {
    if matches.len() >= limit {
        return;
    }
    for hint in matching_shell_commands(query) {
        if !matches.iter().any(|command| command == hint.command) {
            matches.push(hint.command.to_string());
        }
        if matches.len() == limit {
            break;
        }
    }
}

fn matching_shell_commands(query: &str) -> impl Iterator<Item = ShellCommandHint> + '_ {
    let supported = is_supported_query(query);
    SHELL_COMMAND_HINTS
        .iter()
        .filter(move |hint| {
            supported
                && hint
                    .command
                    .strip_prefix(query)
                    .is_some_and(|suffix| !suffix.is_empty())
        })
        .copied()
}

fn is_supported_query(query: &str) -> bool {
    !query.trim().is_empty()
        && !query.contains([
            '\r', '\n', '\'', '"', '\\', '`', '$', ';', '|', '&', '<', '>',
        ])
}

#[cfg(test)]
#[path = "shell_command_hints_tests.rs"]
mod tests;
