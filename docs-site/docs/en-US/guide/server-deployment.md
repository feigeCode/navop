# Navop Server deployment and remote access

`navop-server` is a standalone, single-user, headless MCP host. It does not start the desktop app and does not depend on GPUI, a display server, or the `@navop/mcp` desktop bridge. It provides database, Redis, MongoDB, SFTP, SSH, and saved-connection tools.

It is intended for these scenarios:

- The server has no graphical environment and an AI Agent needs to operate databases or remote hosts through MCP.
- You do not use the Navop desktop app and want to initialize the connection store directly.
- You want to reuse connections, credentials, and database drivers already saved on the desktop.
- You need to deploy MCP as a systemd service or container and provide it to other machines over HTTPS.

## Choose a transport

| Scenario | Command | Applicability |
| --- | --- | --- |
| AI client and MCP on the same machine | `navop-server mcp --stdio` | Preferred; started on demand by the client, with no long-running process |
| Remote client access to MCP | `navop-server mcp-http ...` | Standard Streamable HTTP; production must add HTTPS or a secure tunnel |
| Same-machine `@navop/mcp` bridge that must share background jobs across commands | `navop-server serve` | Explicitly persistent loopback TCP + discovery, not a public HTTP service |

Running the npm launcher with no arguments is equivalent to `mcp --stdio`. Do not expose `serve` to the public network through port forwarding; use `mcp-http` for remote deployments, with `/mcp` as the standard path.

When accessed through the `navop` CLI or `@navop/mcp`, the default `--backend auto` prefers desktop MCP and starts `navop-server mcp --stdio` on demand if the desktop is unavailable; no prior `serve` process is needed. Use `--backend server` to require the standalone server and `NAVOP_MCP_SERVER_BINARY` to override its native binary path. `navop status --json` reports the selected host in `result.backend`. Use `serve` and its discovery file only for an explicitly persistent service that shares tracked background jobs across commands.

## Installation and directories

Install a pinned version through npm. Replace `<version>` in the documentation with the actual version number:

```bash
npm install --global @navop/mcp-server@<version>
command -v navop-server
navop-server --version
```

For production services, use an absolute path rather than relying on `npx` to resolve and cache the package on every start.

The examples in this document use:

```text
profile:       /srv/navop
Master key:    /etc/navop/master-key
MCP Token:     /etc/navop/mcp-token
SFTP staging:  /srv/navop-staging
```

The master key and the MCP Token are two different secrets: the master key decrypts connection credentials, while the MCP Token authenticates remote clients. Do not reuse one for the other, and do not put either in an MCP client command line or commit it to a repository.

## Initialize without the desktop app

First create the master key file through a password manager or secret manager, then restrict its permissions. The example service account is `navop`:

```bash
mkdir -p /srv/navop /srv/navop-staging
chown -R navop:navop /srv/navop /srv/navop-staging
chown navop:navop /etc/navop/master-key
chmod 600 /etc/navop/master-key
```

Initialize the profile and import connections:

```bash
export NAVOP_DATA_DIR=/srv/navop
export NAVOP_MASTER_KEY_FILE=/etc/navop/master-key

navop-server init
navop-server connections import ./connection.json
navop-server connections list
navop-server tools list
```

`init` is only for a new profile; do not run it again on an existing profile. Connection import files use the creation format of `connections.save`, for example SQLite:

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

Import one JSON object at a time; import files are also sensitive material, so dispose of them according to your security process after use.

## Reuse desktop connections

The process can be separate while the connection data is shared. `navop-server` uses the normal Navop profile by default; `NAVOP_DATA_DIR` or `--data-dir` lets you explicitly choose another existing directory.

When migrating a desktop profile to a server:

1. Close the desktop Navop, or take a consistent SQLite backup that supports WAL.
2. Copy `config/one-hub.db`, `state/key_verification`, and any needed connection-related files.
3. Copy `config/server.toml` if needed; desktop MCP settings do not automatically replace the server's standalone security policy.
4. Use `NAVOP_MASTER_KEY_FILE` to provide the original profile's master password, so you do not need to copy the desktop remembered-key store.
5. Use a server version that matches the desktop version that last migrated the profile. If the schema does not match, the service refuses to start and will not automatically migrate the shared database.

Normal MCP startup opens `one-hub.db` read-only; only explicit commands such as `init` and `connections import` write to the profile. Active terminals and desktop sessions are not shared; the server creates its own network sessions using the saved connection configuration.

External database drivers must match the server OS/CPU. Do not copy macOS or Windows drivers directly to Linux; install the corresponding Linux package, then check:

```bash
navop-server driver list
navop-server driver doctor
navop-server driver doctor --probe <driver-id>
```

## Same-machine stdio configuration

stdio does not need a Token, a fixed port, or a systemd service. The MCP client starts and manages the child process:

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

You can also use the pinned npm launcher:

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

The server exits when the client closes stdin or exits. stdout is used only for JSON-RPC, and logs go to stderr.

## Configure server permissions

Edit `/srv/navop/config/server.toml`. For remote or multi-client environments, start with a read-only policy:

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

When write operations are needed, use an exact allowlist, for example only `db.exec`:

```toml
[permissions]
mode = "allowlist"
allow = ["db.exec"]
```

Write tools are constrained by both the server policy and the connection's own AI permissions. `full` exposes all registered write tools without a desktop approval prompt and should be used only when both targets and permissions are tightly controlled. SQL classification does not replace database account permissions; production should still use least-privilege accounts.

`transfer_dir` is only needed for SFTP upload/download and must be an existing absolute directory. Transfers are limited to regular files under that directory to prevent arbitrary reads and writes of server files.

## Start the remote HTTP service

Generate a separate random MCP Token:

```bash
umask 077
openssl rand -hex 32 > /etc/navop/mcp-token
chown navop:navop /etc/navop/mcp-token
```

Verify locally first:

```bash
export NAVOP_DATA_DIR=/srv/navop
export NAVOP_MASTER_KEY_FILE=/etc/navop/master-key

navop-server mcp-http \
  --bind 127.0.0.1 \
  --port 8080 \
  --token-file /etc/navop/mcp-token
```

The address is then `http://127.0.0.1:8080/mcp`. Do not expose an HTTP port without TLS directly to the public network.

## Run persistently with systemd

Create `/etc/systemd/system/navop-server.service`. `ExecStart` uses the actual path returned by `command -v navop-server`:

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

Start and check the service:

```bash
systemctl daemon-reload
systemctl enable --now navop-server
systemctl status navop-server
journalctl -u navop-server
```

If the service account needs to read `known_hosts` under its home directory, `ProtectHome=read-only` preserves read-only access; you can also use another explicit secure mount approach.

## Configure HTTPS or a secure tunnel

`mcp-http` provides Bearer Token authentication but does not include TLS. For production, choose one boundary:

- Keep listening on `127.0.0.1` and terminate HTTPS with Caddy/Nginx on the same machine.
- Access the loopback address through Tailscale, WireGuard, or an SSH tunnel.
- In a container or internal service mesh, expose it only to a trusted reverse proxy and do not publish a public port.

A basic Caddy forwarding configuration follows; configure certificates and domain access policy according to your actual environment:

```txt
mcp.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

The reverse proxy should pass the `Authorization` request header unchanged and set its read timeout greater than the tool timeout in `server.toml`. Only `/mcp` is a valid MCP path.

Remote clients need a URL and a Bearer Token. The remote MCP fields may differ between clients; the core configuration is:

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

Prefer the client's secret references or environment variable interpolation, and do not store real Tokens directly in shared configuration.

## Deploy with Docker

First prepare a release binary matching the Docker architecture in a **Linux build environment**, then build the image. Binaries built on macOS or other non-Linux hosts cannot run directly in the Linux container:

```bash
cargo build --locked --release -p navop-server
context=$(mktemp -d)
cp target/release/navop-server apps/navop-server/Dockerfile "$context/"
cp apps/navop-server/README.md "$context/"
docker build -t navop-server:local "$context"
```

Start the HTTP service:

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

Inside the container it must listen on `0.0.0.0`, while publishing `127.0.0.1:8080:8080` on the host restricts access to the host only. If the reverse proxy and container are on the same Docker network, you can skip publishing a host port and allow access only on that internal network.

SQLite files, the SFTP staging directory, and other local paths must be mounted according to the paths actually used inside the container. loopback discovery inside the container is valid only in that container namespace; use `mcp-http` for cross-container access.

## Upgrade and troubleshooting

Before upgrading, back up the profile and confirm that the desktop and server versions/schemas are compatible. The server does not automatically migrate the shared database during normal startup.

| Symptom | What to check |
| --- | --- |
| `cannot unlock profile` | Master key file contents and permissions, `NAVOP_DATA_DIR`, and whether `key_verification` belongs to the same profile |
| schema mismatch | Use a server matching the Navop version that last migrated the profile; do not force initialization |
| Missing tools | `[tools]` in `server.toml`, connection AI permissions, and live `tools list` |
| Write operations rejected | Both `read_only`/`allowlist` and connection-level permissions must allow the operation |
| SSH cannot connect | Service account network settings, credentials, and trusted `known_hosts`; interactive prompts are not supported |
| External driver failure | Driver OS/architecture, manifest, `driver doctor --probe`, and runtime dependencies |
| HTTP returns 401 | `/mcp` path, `Authorization: Bearer`, and Token file contents |
| Client connection times out | Listen address, port, HTTPS proxy, firewall, and proxy read timeout |
| Files missing inside the container | Whether SQLite, the staging directory, and secrets are mounted and configured using container paths |

The current service uses a single-user permission model: clients holding the same Token share connections and permissions. It is not a multi-tenant service; if you need per-person isolation, use separate service instances, profiles, Tokens, and network policies.

When production databases, remote commands, and file writes are involved, first verify connectivity and schema in read-only mode, then enable the required capabilities one by one.
