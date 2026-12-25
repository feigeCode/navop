# Navop Server 部署与远程访问

`navop-server` 是独立、单用户、无界面的 MCP 宿主。它不启动桌面应用，不依赖 GPUI、显示服务器或 `@navop/mcp` 桌面桥接，可以提供数据库、Redis、MongoDB、SFTP、SSH 和已保存连接工具。

它适合以下场景：

- 服务器上没有图形环境，AI Agent 需要通过 MCP 操作数据库或远程主机。
- 不使用 Navop 桌面端，希望直接初始化连接库。
- 希望复用桌面端已经保存的连接、凭据和数据库驱动。
- 需要把 MCP 作为 systemd 服务或容器部署，再通过 HTTPS 提供给其他机器。

## 选择传输方式

| 场景 | 命令 | 适用范围 |
| --- | --- | --- |
| AI 客户端与 MCP 在同一台机器 | `navop-server mcp --stdio` | 首选；由客户端按需启动，无需常驻 |
| 远程客户端访问 MCP | `navop-server mcp-http ...` | 标准 Streamable HTTP，生产环境必须增加 HTTPS 或安全隧道 |
| 需要跨命令共享后台任务的同机 `@navop/mcp` 桥接 | `navop-server serve` | 显式常驻的 loopback TCP + discovery，不是公网 HTTP 服务 |

npm 启动器无参数时等价于 `mcp --stdio`。`serve` 不应通过端口转发暴露到公网；远程部署使用 `mcp-http`，标准路径为 `/mcp`。

通过 `navop` CLI 或 `@navop/mcp` 访问时，默认 `--backend auto` 优先使用桌面 MCP，桌面不可用则按需启动 `navop-server mcp --stdio`，不需要提前运行 `serve`。`--backend server` 可强制使用独立 server，`NAVOP_MCP_SERVER_BINARY` 可指定原生二进制路径；`navop status --json` 的 `result.backend` 会显示实际后端。只有需要显式常驻服务、跨命令共享受跟踪的后台任务时才使用 `serve` 及其 discovery 文件。

## 安装与目录

通过 npm 安装固定版本。文档中的 `<version>` 必须替换为实际版本号：

```bash
npm install --global @navop/mcp-server@<version>
command -v navop-server
navop-server --version
```

生产服务建议使用绝对路径，不依赖 `npx` 在每次启动时解析和缓存包。

本文示例使用：

```text
profile:       /srv/navop
主密钥文件:    /etc/navop/master-key
MCP Token:     /etc/navop/mcp-token
SFTP 暂存目录: /srv/navop-staging
```

主密钥和 MCP Token 是两个不同的秘密：主密钥用于解密连接凭据，MCP Token 用于远程客户端认证。两者不能复用，也不应写入 MCP 客户端命令行或提交到仓库。

## 没有桌面端时初始化

先通过密码管理器或 secret manager 创建主密钥文件，再限制权限。服务账号示例为 `navop`：

```bash
mkdir -p /srv/navop /srv/navop-staging
chown -R navop:navop /srv/navop /srv/navop-staging
chown navop:navop /etc/navop/master-key
chmod 600 /etc/navop/master-key
```

初始化 profile 并导入连接：

```bash
export NAVOP_DATA_DIR=/srv/navop
export NAVOP_MASTER_KEY_FILE=/etc/navop/master-key

navop-server init
navop-server connections import ./connection.json
navop-server connections list
navop-server tools list
```

`init` 只能用于新 profile，已有 profile 不要重复执行。连接导入文件使用 `connections.save` 的创建格式，例如 SQLite：

```json
{
  "kind": "database",
  "database_type": "SQLite",
  "values": {
    "name": "sample",
    "host": "/srv/data/sample.db"
  }
}
```

每次导入一个 JSON 对象；导入文件同样属于敏感材料，使用后按安全流程处理。

## 复用桌面端连接

进程可以独立，连接数据可以共用。`navop-server` 默认使用 Navop 的正常 profile；通过 `NAVOP_DATA_DIR` 或 `--data-dir` 可显式选择其他已有目录。

迁移桌面 profile 到服务器时：

1. 关闭桌面 Navop，或使用支持 WAL 的 SQLite 一致性备份。
2. 复制 `config/one-hub.db`、`state/key_verification` 和需要的连接相关文件。
3. 按需复制 `config/server.toml`；桌面 MCP 设置不会自动替代服务器的独立安全策略。
4. 使用 `NAVOP_MASTER_KEY_FILE` 提供原 profile 的主密码，因此不需要复制桌面端 remembered-key 存储。
5. 使用与最后迁移该 profile 的桌面版本匹配的 server。schema 不匹配时服务会拒绝启动，不会自动迁移共享数据库。

正常 MCP 启动以只读方式打开 `one-hub.db`；只有 `init` 和 `connections import` 等显式命令会写入 profile。活动终端和桌面会话不会共享，server 使用保存的连接配置建立自己的网络会话。

外部数据库驱动必须与服务器 OS/CPU 匹配。不要直接复制 macOS 或 Windows 驱动到 Linux；应安装对应的 Linux 包，然后检查：

```bash
navop-server driver list
navop-server driver doctor
navop-server driver doctor --probe <driver-id>
```

## 同机 stdio 配置

stdio 不需要 Token、固定端口或 systemd 服务。MCP 客户端启动并管理子进程：

```json
{
  "mcpServers": {
    "navop-server": {
      "command": "/usr/local/bin/navop-server",
      "env": {
        "NAVOP_DATA_DIR": "/srv/navop",
        "NAVOP_MASTER_KEY_FILE": "/etc/navop/master-key"
      }
    }
  }
}
```

也可以使用固定版本的 npm 启动器：

```json
{
  "mcpServers": {
    "navop-server": {
      "command": "npx",
      "args": ["-y", "@navop/mcp-server@<version>"],
      "env": {
        "NAVOP_DATA_DIR": "/srv/navop",
        "NAVOP_MASTER_KEY_FILE": "/etc/navop/master-key"
      }
    }
  }
}
```

客户端关闭 stdin 或退出后，server 会随之退出。stdout 只用于 JSON-RPC，日志写入 stderr。

## 配置服务器权限

编辑 `/srv/navop/config/server.toml`。远程或多客户端环境先使用只读策略：

```toml
transfer_dir = "/srv/navop-staging"

[tools]
database = true
redis = true
mongo = false
sftp = true
ssh = false

[permissions]
mode = "read_only"
allow = []

[limits]
timeout_seconds = 60
max_output_bytes = 1048576
max_concurrent_requests = 8
```

需要写操作时使用精确 allowlist，例如只允许 `db.exec`：

```toml
[permissions]
mode = "allowlist"
allow = ["db.exec"]
```

写工具同时受 server 策略和连接自身的 AI 权限约束。`full` 会开放已注册写工具且没有桌面审批弹窗，只应在目标和权限都严格受控时使用。SQL 分类不替代数据库账号权限，生产环境仍应使用最小权限账号。

`transfer_dir` 只有在使用 SFTP 上传/下载时需要，且必须是已存在的绝对目录。传输仅允许该目录下的普通文件，防止任意读写服务器文件。

## 启动远程 HTTP 服务

生成独立的随机 MCP Token：

```bash
umask 077
openssl rand -hex 32 > /etc/navop/mcp-token
chown navop:navop /etc/navop/mcp-token
```

先在本机验证：

```bash
export NAVOP_DATA_DIR=/srv/navop
export NAVOP_MASTER_KEY_FILE=/etc/navop/master-key

navop-server mcp-http \
  --bind 127.0.0.1 \
  --port 8080 \
  --token-file /etc/navop/mcp-token
```

此时地址为 `http://127.0.0.1:8080/mcp`。不要把没有 TLS 的 HTTP 端口直接暴露到公网。

## 使用 systemd 常驻

创建 `/etc/systemd/system/navop-server.service`。`ExecStart` 使用 `command -v navop-server` 返回的实际路径：

```ini
[Unit]
Description=Navop MCP Server
After=network-online.target

[Service]
Type=simple
User=navop
Group=navop
Environment=NAVOP_DATA_DIR=/srv/navop
Environment=NAVOP_MASTER_KEY_FILE=/etc/navop/master-key
ExecStart=/usr/local/bin/navop-server mcp-http --bind 127.0.0.1 --port 8080 --token-file /etc/navop/mcp-token
Restart=on-failure
RestartSec=3
TimeoutStopSec=30
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=/srv/navop /srv/navop-staging

[Install]
WantedBy=multi-user.target
```

启动并检查：

```bash
systemctl daemon-reload
systemctl enable --now navop-server
systemctl status navop-server
journalctl -u navop-server
```

如果服务账号需要读取其 home 下的 `known_hosts`，`ProtectHome=read-only` 会保留只读访问；也可以改为其他明确的安全挂载方式。

## 配置 HTTPS 或安全隧道

`mcp-http` 提供 Bearer Token 认证，但不自带 TLS。生产环境选择一种边界：

- 继续监听 `127.0.0.1`，由 Caddy/Nginx 在同一台机器终止 HTTPS。
- 通过 Tailscale、WireGuard 或 SSH 隧道访问 loopback 地址。
- 在容器或内部服务网格中，只暴露给受信反向代理，不发布公共端口。

Caddy 的基本转发形式如下，证书和域名访问策略应按实际环境配置：

```txt
mcp.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

反向代理应原样传递 `Authorization` 请求头，并把读取超时设置为大于 `server.toml` 中的工具超时。只有 `/mcp` 是有效 MCP 路径。

远程客户端需要配置 URL 和 Bearer Token。不同客户端的远程 MCP 字段可能不同，核心配置为：

```json
{
  "mcpServers": {
    "navop-server": {
      "url": "https://mcp.example.com/mcp",
      "headers": {
        "Authorization": "Bearer <mcp-token>"
      }
    }
  }
}
```

优先使用客户端的 secret 引用或环境变量插值，不要把真实 Token 直接保存到共享配置。

## 使用 Docker 部署

先在 **Linux 构建环境**中准备匹配 Docker 架构的 release 二进制并构建镜像。macOS 或其他非 Linux 本机构建产物不能直接用于 Linux 容器：

```bash
cargo build --locked --release -p navop-server
context=$(mktemp -d)
cp target/release/navop-server apps/navop-server/Dockerfile "$context/"
cp apps/navop-server/README.md "$context/"
docker build -t navop-server:local "$context"
```

启动 HTTP 服务：

```bash
docker run -d \
  --name navop-server \
  --restart unless-stopped \
  -v /srv/navop:/data \
  -v /srv/navop-staging:/srv/navop-staging \
  -v /etc/navop/master-key:/run/secrets/navop-master-key:ro \
  -v /etc/navop/mcp-token:/run/secrets/navop-mcp-token:ro \
  -p 127.0.0.1:8080:8080 \
  --env NAVOP_DATA_DIR=/data \
  --env NAVOP_MASTER_KEY_FILE=/run/secrets/navop-master-key \
  navop-server:local \
  mcp-http --bind 0.0.0.0 --port 8080 --token-file /run/secrets/navop-mcp-token
```

容器内必须监听 `0.0.0.0`，宿主机的 `127.0.0.1:8080:8080` 发布则限制只有宿主机可以访问。若反向代理与容器在同一 Docker 网络，可以不发布宿主机端口，只允许该内部网络访问。

SQLite 文件、SFTP 暂存目录和其他本地路径必须按容器内实际使用的路径挂载。容器中的 loopback discovery 只在该容器命名空间有效；跨容器访问使用 `mcp-http`。

## 升级与故障排查

升级前备份 profile，并确认桌面端与 server 的版本/schema 兼容。server 不会在正常启动时自动迁移共享数据库。

| 现象 | 检查方向 |
| --- | --- |
| `cannot unlock profile` | 主密钥文件内容、权限、`NAVOP_DATA_DIR` 和 `key_verification` 是否属于同一 profile |
| schema mismatch | 使用与最后迁移 profile 的 Navop 版本匹配的 server，不要强行初始化 |
| 工具缺失 | `server.toml` 的 `[tools]`、连接 AI 权限、实时 `tools list` |
| 写操作被拒绝 | `read_only`/`allowlist` 与连接级权限必须同时允许 |
| SSH 无法连接 | 服务账号的网络、凭据和可信 `known_hosts`；交互式提示不受支持 |
| 外部驱动失败 | 驱动 OS/架构、manifest、`driver doctor --probe` 和运行时依赖 |
| HTTP 返回 401 | `/mcp` 路径、`Authorization: Bearer` 和 Token 文件内容 |
| 客户端连接超时 | 监听地址、端口、HTTPS 代理、防火墙和代理读取超时 |
| 容器内文件不存在 | SQLite、暂存目录和密钥的挂载路径是否按容器内路径配置 |

当前服务是单用户权限模型：持有同一 Token 的客户端共享连接和权限。它不是多租户服务；如果需要按人员隔离，应使用不同服务实例、profile、Token 和网络策略。

涉及生产数据库、远程命令和文件写入时，先使用只读模式完成连接与 Schema 验证，再逐项开放必要能力。
