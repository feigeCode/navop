# Navop Server 部署與遠端存取

`navop-server` 是獨立、單一使用者、無介面的 MCP 宿主。它不啟動桌面應用程式，不依賴 GPUI、顯示伺服器或 `@navop/mcp` 桌面橋接，可以提供資料庫、Redis、MongoDB、SFTP、SSH 和已儲存連線工具。

它適合以下情境：

- 伺服器上沒有圖形環境，AI Agent 需要透過 MCP 操作資料庫或遠端主機。
- 不使用 Navop 桌面端，希望直接初始化連線庫。
- 希望重複使用桌面端已經儲存的連線、憑證和資料庫驅動。
- 需要把 MCP 作為 systemd 服務或容器部署，再透過 HTTPS 提供給其他機器。

## 選擇傳輸方式

| 情境 | 命令 | 適用範圍 |
| --- | --- | --- |
| AI 用戶端與 MCP 在同一台機器 | `navop-server mcp --stdio` | 首選；由用戶端按需啟動，無需常駐 |
| 遠端用戶端存取 MCP | `navop-server mcp-http ...` | 標準 Streamable HTTP，生產環境必須增加 HTTPS 或安全隧道 |
| 需要跨命令共享背景工作的同機 `@navop/mcp` 橋接 | `navop-server serve` | 明確常駐的 loopback TCP + discovery，不是公網 HTTP 服務 |

npm 啟動器無參數時等價於 `mcp --stdio`。`serve` 不應透過連接埠轉送暴露到公網；遠端部署使用 `mcp-http`，標準路徑為 `/mcp`。

透過 `navop` CLI 或 `@navop/mcp` 存取時，預設 `--backend auto` 優先使用桌面 MCP，桌面不可用則按需啟動 `navop-server mcp --stdio`，不需要預先執行 `serve`。`--backend server` 可強制使用獨立 server，`NAVOP_MCP_SERVER_BINARY` 可指定原生二進位檔路徑；`navop status --json` 的 `result.backend` 會顯示實際後端。只有需要明確常駐服務、跨命令共享受追蹤的背景工作時，才使用 `serve` 及其 discovery 檔案。

## 安裝與目錄

透過 npm 安裝固定版本。文件中的 `<version>` 必須替換為實際版本號：

```bash
npm install --global @navop/mcp-server@<version>
command -v navop-server
navop-server --version
```

生產服務建議使用絕對路徑，不依賴 `npx` 在每次啟動時解析和快取套件。

本文範例使用：

```text
profile:       /srv/navop
主金鑰檔案:    /etc/navop/master-key
MCP Token:     /etc/navop/mcp-token
SFTP 暫存目錄: /srv/navop-staging
```

主金鑰和 MCP Token 是兩個不同的秘密：主金鑰用於解密連線憑證，MCP Token 用於遠端用戶端認證。兩者不能重複使用，也不應寫入 MCP 用戶端命令列或提交到版本庫。

## 沒有桌面端時初始化

先透過密碼管理員或 secret manager 建立主金鑰檔案，再限制權限。服務帳號範例為 `navop`：

```bash
mkdir -p /srv/navop /srv/navop-staging
chown -R navop:navop /srv/navop /srv/navop-staging
chown navop:navop /etc/navop/master-key
chmod 600 /etc/navop/master-key
```

初始化 profile 並匯入連線：

```bash
export NAVOP_DATA_DIR=/srv/navop
export NAVOP_MASTER_KEY_FILE=/etc/navop/master-key

navop-server init
navop-server connections import ./connection.json
navop-server connections list
navop-server tools list
```

`init` 只能用於新的 profile，已有 profile 不要重複執行。連線匯入檔案使用 `connections.save` 的建立格式，例如 SQLite：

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

每次匯入一個 JSON 物件；匯入檔案同樣屬於敏感材料，使用後按安全流程處理。

## 重複使用桌面端連線

行程可以獨立，連線資料可以共用。`navop-server` 預設使用 Navop 的正常 profile；透過 `NAVOP_DATA_DIR` 或 `--data-dir` 可明確選擇其他既有目錄。

遷移桌面 profile 到伺服器時：

1. 關閉桌面 Navop，或使用支援 WAL 的 SQLite 一致性備份。
2. 複製 `config/one-hub.db`、`state/key_verification` 和需要的連線相關檔案。
3. 按需複製 `config/server.toml`；桌面 MCP 設定不會自動取代伺服器的獨立安全策略。
4. 使用 `NAVOP_MASTER_KEY_FILE` 提供原 profile 的主密碼，因此不需要複製桌面端 remembered-key 儲存。
5. 使用與最後遷移該 profile 的桌面版本相符的 server。schema 不符時服務會拒絕啟動，不會自動遷移共用資料庫。

正常 MCP 啟動以唯讀方式開啟 `one-hub.db`；只有 `init` 和 `connections import` 等明確命令會寫入 profile。活動終端和桌面工作階段不會共用，server 使用儲存的連線設定建立自己的網路工作階段。

外部資料庫驅動必須與伺服器 OS/CPU 相符。不要直接複製 macOS 或 Windows 驅動到 Linux；應安裝對應的 Linux 套件，然後檢查：

```bash
navop-server driver list
navop-server driver doctor
navop-server driver doctor --probe <driver-id>
```

## 同機 stdio 設定

stdio 不需要 Token、固定連接埠或 systemd 服務。MCP 用戶端啟動並管理子行程：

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

也可以使用固定版本的 npm 啟動器：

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

用戶端關閉 stdin 或結束後，server 會隨之結束。stdout 只用於 JSON-RPC，日誌寫入 stderr。

## 設定伺服器權限

編輯 `/srv/navop/config/server.toml`。遠端或多用戶端環境先使用唯讀策略：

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

需要寫入操作時使用精確 allowlist，例如只允許 `db.exec`：

```toml
[permissions]
mode = "allowlist"
allow = ["db.exec"]
```

寫入工具同時受 server 策略和連線自身的 AI 權限約束。`full` 會開放已註冊寫入工具且沒有桌面審批視窗，只應在目標和權限都嚴格受控時使用。SQL 分類不取代資料庫帳號權限，生產環境仍應使用最小權限帳號。

`transfer_dir` 只有在使用 SFTP 上傳/下載時需要，且必須是已存在的絕對目錄。傳輸僅允許該目錄下的普通檔案，防止任意讀寫伺服器檔案。

## 啟動遠端 HTTP 服務

產生獨立的隨機 MCP Token：

```bash
umask 077
openssl rand -hex 32 > /etc/navop/mcp-token
chown navop:navop /etc/navop/mcp-token
```

先在本機驗證：

```bash
export NAVOP_DATA_DIR=/srv/navop
export NAVOP_MASTER_KEY_FILE=/etc/navop/master-key

navop-server mcp-http \
  --bind 127.0.0.1 \
  --port 8080 \
  --token-file /etc/navop/mcp-token
```

此時位址為 `http://127.0.0.1:8080/mcp`。不要把沒有 TLS 的 HTTP 連接埠直接暴露到公網。

## 使用 systemd 常駐

建立 `/etc/systemd/system/navop-server.service`。`ExecStart` 使用 `command -v navop-server` 回傳的實際路徑：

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

啟動並檢查：

```bash
systemctl daemon-reload
systemctl enable --now navop-server
systemctl status navop-server
journalctl -u navop-server
```

如果服務帳號需要讀取其 home 下的 `known_hosts`，`ProtectHome=read-only` 會保留唯讀存取；也可以改為其他明確的安全掛載方式。

## 設定 HTTPS 或安全隧道

`mcp-http` 提供 Bearer Token 認證，但不自帶 TLS。生產環境選擇一種邊界：

- 繼續監聽 `127.0.0.1`，由 Caddy/Nginx 在同一台機器終止 HTTPS。
- 透過 Tailscale、WireGuard 或 SSH 隧道存取 loopback 位址。
- 在容器或內部服務網格中，只暴露給受信任的反向代理，不發布公共連接埠。

Caddy 的基本轉送形式如下，憑證和網域存取策略應按實際環境設定：

```txt
mcp.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

反向代理應原樣傳遞 `Authorization` 請求標頭，並把讀取逾時設定為大於 `server.toml` 中的工具逾時。只有 `/mcp` 是有效 MCP 路徑。

遠端用戶端需要設定 URL 和 Bearer Token。不同用戶端的遠端 MCP 欄位可能不同，核心設定為：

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

優先使用用戶端的 secret 參照或環境變數插值，不要把真實 Token 直接儲存到共用設定。

## 使用 Docker 部署

先在 **Linux 建構環境**中準備符合 Docker 架構的 release 二進位檔並建置映像。macOS 或其他非 Linux 本機建構產物不能直接用於 Linux 容器：

```bash
cargo build --locked --release -p navop-server
context=$(mktemp -d)
cp target/release/navop-server apps/navop-server/Dockerfile "$context/"
cp apps/navop-server/README.md "$context/"
docker build -t navop-server:local "$context"
```

啟動 HTTP 服務：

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

容器內必須監聽 `0.0.0.0`，宿主機的 `127.0.0.1:8080:8080` 發布則限制只有宿主機可以存取。若反向代理與容器在同一 Docker 網路，可以不發布宿主機連接埠，只允許該內部網路存取。

SQLite 檔案、SFTP 暫存目錄和其他本機路徑必須按容器內實際使用的路徑掛載。容器中的 loopback discovery 只在該容器命名空間有效；跨容器存取使用 `mcp-http`。

## 升級與疑難排解

升級前備份 profile，並確認桌面端與 server 的版本/schema 相容。server 不會在正常啟動時自動遷移共用資料庫。

| 現象 | 檢查方向 |
| --- | --- |
| `cannot unlock profile` | 主金鑰檔案內容、權限、`NAVOP_DATA_DIR` 和 `key_verification` 是否屬於同一 profile |
| schema mismatch | 使用與最後遷移 profile 的 Navop 版本相符的 server，不要強行初始化 |
| 工具缺失 | `server.toml` 的 `[tools]`、連線 AI 權限、即時 `tools list` |
| 寫入操作被拒絕 | `read_only`/`allowlist` 與連線層級權限必須同時允許 |
| SSH 無法連線 | 服務帳號的網路、憑證和受信任的 `known_hosts`；互動式提示不受支援 |
| 外部驅動失敗 | 驅動 OS/架構、manifest、`driver doctor --probe` 和執行時期相依套件 |
| HTTP 傳回 401 | `/mcp` 路徑、`Authorization: Bearer` 和 Token 檔案內容 |
| 用戶端連線逾時 | 監聽位址、連接埠、HTTPS 代理、防火牆和代理讀取逾時 |
| 容器內檔案不存在 | SQLite、暫存目錄和金鑰的掛載路徑是否按容器內路徑設定 |

目前服務是單一使用者權限模型：持有同一 Token 的用戶端共用連線和權限。它不是多租戶服務；如果需要按人員隔離，應使用不同服務執行個體、profile、Token 和網路策略。

涉及生產資料庫、遠端命令和檔案寫入時，先使用唯讀模式完成連線與 Schema 驗證，再逐項開放必要能力。
