# Navop Server

`navop-server` is a standalone, single-user MCP host for saved Navop connections. It runs without a desktop session, GPUI, a display server or an npm bridge. Build **only this package** to keep Cargo from unifying desktop features with the GUI apps:

```sh
cargo build --locked --release -p navop-server
./target/release/navop-server --help
```

Prebuilt binaries for all supported platforms are distributed through the npm package below. For a locally built binary, put it on `PATH` or use its absolute path.

## npm package

`@navop/mcp-server` distributes the same standalone binary through platform-specific npm packages. It requires Node.js 20 or later and does not install or require the desktop app. Replace `<version>` with the exact release to install:

```sh
npm install --global @navop/mcp-server@<version>
navop-server init
navop-server connections import sample.json
navop-server
```

With no arguments the npm launcher runs `navop-server mcp --stdio`; all other arguments are forwarded unchanged. An MCP client can also use `npx -y @navop/mcp-server@<exact-version>` directly. The package uses the normal shared Navop profile unless `--data-dir` or `NAVOP_DATA_DIR` explicitly selects another profile. `@navop/mcp` remains the separate desktop-runtime bridge.

## Start with a new profile

Use a private directory owned by the service account. Supply the password in a UTF-8 file provisioned separately (for example by a secret manager); a single trailing newline is removed. Keep this file outside the profile and any SFTP staging directory.

```sh
umask 077
export NAVOP_DATA_DIR="$HOME/.navop-server"
export NAVOP_MASTER_KEY_FILE=/run/secrets/navop-master-key
navop-server init
```

Import one JSON object per invocation, using the creation form of `connections.save`. For instance, `sample.json` for an existing SQLite database:

```json
{
  "kind": "database",
  "database_type": "SQLite",
  "values": { "name": "sample", "host": "/srv/data/sample.db" }
}
```

```sh
navop-server connections import sample.json
navop-server connections list
navop-server mcp --stdio
```

Import creates a new record, never updates by ID. Treat import files as sensitive. For Redis use `kind: redis` and `values.name`, `host`, `port`; for SSH/SFTP use `kind: ssh_sftp` with `name`, `host`, `port`, `username`. The CLI uses the existing connection builder; use an existing profile for advanced authentication, proxy and jump configurations.

## Reuse a desktop profile

Skip `init`. Use a consistent backup of a matching Navop version, including the credentials and verifier. With `NAVOP_DATA_DIR` or `--data-dir DIR` the layout is:

```text
DIR/config/one-hub.db
DIR/config/server.toml                         optional
DIR/config/extensions/database_drivers/<id>/driver.json
DIR/config/extensions/composite/<id>/extension.json
DIR/state/key_verification
DIR/state/public-mcp.json                     serve mode only
```

Without an override, Navop's normal installed/development path resolution applies. Set `NAVOP_MASTER_KEY_FILE` to the existing profile password. If it is unset, the server reads only the key-storage fields from the shared `settings.json` and attempts to restore the remembered desktop key from the configured system credential store or local-file backend. A profile that requires interactive startup unlock disables this fallback; use the explicit key file instead. Missing or incorrect keys fail closed. Startup never changes the remembered key's value, although loading a legacy key file may migrate it into the configured credential store. It opens the profile SQLite database read-only, checks the migration set and fails on a mismatch. Only `init` and `connections import` explicitly write profile records.

## External database drivers

Use a trusted `.tar.gz` package for the server OS and architecture. When available, pass the publisher's SHA-256 digest separately:

```sh
navop-server driver install ./dm-driver-x86_64-unknown-linux-gnu.tar.gz --sha256 "$EXPECTED_SHA256"
navop-server driver list
navop-server driver doctor
navop-server driver doctor --probe dm
```

`install` stages the archive outside the registry, validates the single `driver.json` and its executable, and publishes by rename. It never runs the driver or replaces an installed ID. The manifest belongs at the archive root or inside one wrapper directory; use a packaged relative executable such as `./driver`. Links and special files are rejected. Limits: 512 MiB compressed, 1 GiB expanded, 8192 entries. `--sha256` is optional and does not establish publisher identity. Restart after installation.

`doctor` checks installed database manifests, duplicate IDs, version requirements and executable paths without running drivers. **`--probe ID` executes the selected driver** to verify IPC initialization and shutdown without opening a database. To test an actual database, import a connection with `database_type: "External:dm"` and run `connections test --target NAME` with the appropriate permission. Driver management does not require the master key.

## Composite extension AI tools

The server loads `contributes.tools` from composite extensions under `config/extensions/composite`, starts their native IPC providers lazily on the first tool call, and applies the same connection permissions, concurrency limits, timeouts and output limits as built-in tools. Desktop UI actions such as opening a connection draft are unavailable; tools returning ordinary JSON results work headlessly.

The extension catalog is watched after startup. Installing, changing or removing an extension stops affected running providers, rebuilds the tool registry without restarting the server and sends `notifications/tools/list_changed` on active stdio and Streamable HTTP sessions. The next call starts the updated provider. Streamable HTTP clients receive these notifications on the standard standalone SSE stream. Set `[tools] extensions = false` to disable extension loading and the watcher.

## Docker (Linux)

Build a release binary in a **Linux build environment** and create a context containing only that binary, the Dockerfile and this README, not the workspace or data directory. Use a binary matching your Docker engine's OS and architecture; a macOS or Windows host binary cannot run in the Linux image. This image does not include optional database drivers or vendor libraries.

```sh
cargo build --locked --release -p navop-server
context=$(mktemp -d)
cp target/release/navop-server apps/navop-server/Dockerfile "$context/"
cp apps/navop-server/README.md "$context/"
docker build -t navop-server:local "$context"
export NAVOP_DATA_DIR="$HOME/.navop-server"
export NAVOP_MASTER_KEY_FILE=/run/secrets/navop-master-key
mkdir -p "$NAVOP_DATA_DIR"
navop_container() {
  docker run --rm -i --user "$(id -u):$(id -g)" \
    -v "$NAVOP_DATA_DIR:/data" \
    -v "$NAVOP_MASTER_KEY_FILE:/run/secrets/navop-master-key:ro" \
    navop-server:local "$@"
}
navop_container init  # new profiles only
navop_container mcp --stdio
```

Use `-i` without a TTY. Mount extra files (databases, known_hosts or staging directories) at the paths used **inside** the container. The default image user is 10001:10001; the example uses your UID and GID for bind mount access. Loopback TCP discovery is local to the container namespace; use stdio for an external client.

## MCP transports

An MCP client can launch the server directly:

```json
{
  "mcpServers": {
    "navop": {
      "command": "/opt/navop/navop-server",
      "args": ["mcp", "--stdio"],
      "env": {
        "NAVOP_DATA_DIR": "/srv/navop",
        "NAVOP_MASTER_KEY_FILE": "/run/secrets/navop-master-key"
      }
    }
  }
}
```

`mcp --stdio` reserves stdout for JSON-RPC and exits on EOF. `serve` instead binds an ephemeral port on 127.0.0.1 and writes a private discovery document with a random token. Use a Navop bridge configured for the same discovery path. There is no public listener or HTTP endpoint. Only one TCP host can own a discovery path. SIGINT/SIGTERM removes its discovery file.

Tools use `target` (a saved connection ID or unambiguous name), not a desktop terminal ID. Use `connections_list_sessions` for available targets. For example, call `db_query` with `{"target":"sample","sql":"SELECT 1"}`. Names in the configuration are the original **dotted** tool IDs.

## Policy

`config/server.toml` is optional. Defaults:

```toml
# transfer_dir = "/srv/navop-staging"

[tools]
database = true
redis = true
sftp = true
ssh = false
extensions = true

[permissions]
mode = "read_only"
allow = []

[limits]
timeout_seconds = 60
max_output_bytes = 1048576
max_concurrent_requests = 8
```

`read_only` uses the existing safe tool policy. `allowlist` adds only the specified write-capable tools, e.g. `allow = ["connections.test", "redis.set"]`. `full` permits all registered operations subject to connection-level AI permissions and file restrictions. No interactive approval is attempted. Restart to reload `server.toml`; composite extension changes are hot-reloaded instead. Use least-privileged database accounts: SQL classification is not a database authorization boundary.

- `connections.list`, `connections.show`, `connections.test`, `connections.list_sessions`. Connection tests open a network session and need write-capable permission, including for `navop-server connections test --target sample`. SSH/SFTP tests open the SFTP subsystem. Desktop session and connection editing tools are not registered.
- `db.schema`, `db.tables`, `db.describe_table`, `db.sample_rows`, `db.query`, `db.exec`. Supply SQL inline; server-side SQL file arguments are disabled.
- `redis.keys`, `redis.get`, `redis.set`, `redis.command`. Generic commands are classified as mutating. The current Redis provider supports standalone connections without SSH tunnels.
- `sftp.list`, `sftp.stat`, `sftp.read`, `sftp.write`, `sftp.upload`, `sftp.download`. Both transfers require write permission and an existing absolute `transfer_dir`. Use absolute local file paths directly under the canonical staging directory; no directories or symlinks. Keep this directory isolated from other writers and secrets.
- `ssh.exec` requires both `tools.ssh = true` and explicit write permission. It uses a foreground channel without PTY, closes stdin and returns stdout, stderr and exit status. Use a verified host key in the service account's known_hosts. Interactive prompts, local ProxyCommand, agent forwarding, terminal state and background jobs are not supported.
- Composite extension tools use their manifest annotations and `resultAction`. Read-only tools work in `read_only` mode; write-capable tools require `allowlist` or `full` permission, and connection-level AI access is enforced again by the extension handler.

Timeouts and cancellation stop waiting; they do not guarantee rollback or termination of a remote operation. The response limit applies to serialized MCP tool results, not to the size of a staged file.

## Verification

```sh
cargo build --locked -p navop-server
python3 -B apps/navop-server/tests/smoke.py target/debug/navop-server
python3 -B apps/navop-server/tests/drivers.py target/debug/navop-server
python3 -B apps/navop-server/tests/extensions.py target/debug/navop-server
# Requires redis-server on PATH and Python with asyncssh installed:
uv run --no-project --python 3.12 --with asyncssh==2.24.2 python -B apps/navop-server/tests/services.py target/debug/navop-server
# On Linux, with a built image:
python3 -B apps/navop-server/tests/container.py navop-server:local
cargo test --locked -p navop-server -p runtime_ssh -p public_mcp
```

The tests use disposable profiles. `drivers.py` starts a synthetic Unix socket driver and verifies connection checks and cursor queries. `services.py` starts Redis and a local SSH/SFTP test server with ephemeral keys, a virtual file root and a fixed command response. No existing saved connections are used.

## npm releases

The JS launcher, platform-specific packages and npm publishing for `@navop/mcp-server` are maintained in the separate [feigeCode/navop-mcp](https://github.com/feigeCode/navop-mcp) repository. This repository only contains the Rust `navop-server` binary and its deployment documentation.
