# Public MCP 與外部自動化

Public MCP 讓 Codex、Claude Desktop、Claude Code 與相容用戶端透過目前正在執行的桌面應用程式或獨立 server 操作 Navop。桌面探索使用動態 loopback 連接埠與僅目前使用者可讀的 discovery token；兩種模式都不是固定雲端 API，真實工具和 Schema 來自所選宿主。

如果不需要桌面應用程式，或需要把獨立 MCP 服務部署到 Linux 伺服器/容器，請參閱 [Navop Server 部署與遠端存取](./server-deployment)。手冊涵蓋獨立初始化、共享連線資料庫、stdio、Streamable HTTP、systemd、Docker 與 HTTPS 安全邊界。

## 自動選擇桌面端或獨立 server

`navop` CLI 和 `@navop/mcp` 預設使用 `--backend auto`：

- 目前桌面 MCP 可用時優先連接桌面端。
- 桌面探索或 runtime 不可用時，自動按需啟動 `navop-server mcp --stdio`，不需要預先執行 `serve`。
- `--backend desktop` 強制使用桌面端，可配合 `--discovery <path>` 指定 discovery 檔案。
- `--backend server` 強制使用獨立 server；可用 `NAVOP_MCP_SERVER_BINARY` 指定原生二進位檔路徑。

僅使用 server 時，安裝與目前 Navop profile 相容的已發布版本。請把 `<version>` 替換為實際版本，不要假設 `latest` 一定適用：

```bash
npm install -g @navop/mcp-server@<version>
navop-server --version
```

`navop status --json` 的 `result.backend` 會標明實際使用 `desktop` 或 `server`。server 模式下 `discovery: null` 是正常結果。用戶端關閉 stdin 或結束後，按需 server 子行程會清理，不會預設留下常駐行程。

auto 只在連接啟動階段回退。桌面連接成功後的工具錯誤、權限拒絕、審批失敗或協定錯誤不會觸發另一套宿主重試；不得把後端切換當成繞過權限的方式。

## 服務模式與探索

Temporary 適合短期桌面工作，任務或應用程式結束後不應依賴它持續存在；Persistent 適合需要長期本機探索的桌面用戶端。兩者都應只監聽 loopback，並使用受保護的使用者級探索資料。

不要把 discovery 檔、Token 或連接埠公開到網際網路。切換模式、重新啟動目前應用程式或變更 Tool Exposure 可能重啟 endpoint，MCP/ACP 用戶端需重新連線。

## 權限檔位與 Tool Exposure

Safe、Confirm 和 Auto 控制審批強度。首次使用選 Safe 或 Confirm；只有任務、目標與工具高度可控時才使用 Auto。這些設定不會取代資料庫或伺服器權限。

Tool Exposure 可分別開放 Terminal、SSH Exec、可見終端、Connections、SFTP、Redis、MongoDB、Database 和內部函式。只啟用當前用戶端需要的群組，任務結束後關閉。

## 安裝用戶端依賴

橋接需要 Node.js 20+ 和可用的 `npx`。使用桌面模式時，先確認版本，再從目前應用程式的設定複製 Codex、Claude Desktop、Claude Code 或通用 MCP JSON，並依各用戶端的路徑和重啟方式完成設定。僅使用 server 時，改用前述與 profile 相容的 `@navop/mcp-server` 安裝方式。

Navop 也可安裝或更新供 Codex 與 Agents 使用的 Navop Skill。使用 Skill 前必須全域安裝 `@navop/cli`；AI Agent 透過 `navop ... --json` 按需探索並操作 Navop 中的資料庫、SSH、終端、檔案、連線和工作區資源。Skill 不會把全部工具靜態寫進提示詞，而是指導 Agent 在需要時讀取狀態、命令與即時 Schema。

## 為什麼使用 Navop Skill

直接把 Navop 設定為原生 MCP Server 時，用戶端可能在每輪對話向模型攜帶大量已開放工具的名稱、描述和 JSON Schema。工具越多，重複定義就越占用上下文與 Token。Navop Skill 讓 AI Agent 平時只保留精簡工作流程，真正執行任務時才從終端按需執行 `navop` 的狀態、領域命令或 `tool schema/call`。

```bash
npm install -g @navop/cli@latest
navop skill install --target codex --scope user
navop status --json
navop db query --help
navop tool schema <tool-name> --json
navop tool call <tool-name> --arguments '<json-object>' --json
```

以下是常見的唯讀操作範例。占位符必須替換為 Navop 即時回傳的連線或工作階段 ID，執行前應先查看 `--help` 或即時 Schema：

```bash
navop connections list --json
navop connections sessions --json
navop ssh exec --target <ssh-session-id> --command 'uname -a' --json
navop sftp list --connection <ssh-connection-id-or-name> --path /var/log --json
navop redis get --connection-id <redis-connection-id-or-name> --key app:status --json
navop mongo find --connection-id <mongo-session-id> --database app --collection users --filter '{"active":true}' --limit 20 --json
navop db query --connection <database-connection-id-or-name> --sql 'SELECT 1' --json
navop terminal read --target <terminal-session-id> --lines 80 --json
```

這種方式適合 Codex 等可以執行終端命令的 Agent：不必把完整 Navop 工具目錄預先註冊到每一輪模型上下文，也能按任務探索目前資源與操作，通常可以減少重複上下文和 Token 開銷。實際節省量取決於用戶端如何注入 MCP 工具定義及開放的工具數量。

Skill 不代表底層完全繞過 MCP。`navop` CLI 內部連接所選宿主的 MCP runtime：桌面模式使用本機認證 Public MCP endpoint，server 模式使用按需啟動的 stdio 服務。所選宿主繼續負責工具政策、資源 ID、權限、審批、工作階段、結果和稽核；桌面端與 server 的可用工具和政策可能不同。Skill 改變的是 Agent 端的使用方式：從「每輪攜帶整套工具」改為「透過終端按需探索與呼叫」。

## 使用 @navop/cli

`@navop/cli` 提供 `status`、`tools`、`schema`、`call` 與各資源領域命令。獨立的 `@navop/mcp` 只負責為相容 MCP 用戶端執行 stdio 橋接。

執行 `navop ...` 前確認套件來源。資源 ID 與參數必須來自當前 tools/schema，不得猜測、重用其他裝置 ID 或試圖繞過審批。

需要確認或更新 CLI 時執行：

```bash
npm view @navop/cli version
navop --version
```

使用 Skill 前執行 `npm install -g @navop/cli@latest`，更新已安裝的 CLI 可執行 `npm update -g @navop/cli`。原生 MCP 用戶端使用 `npx -y @navop/mcp@latest` 作為 stdio 橋接。

## 審批與排查

審批視窗會顯示用戶端、操作、資源和參數。非預期請求應拒絕並修正用戶端，不要全面放寬權限。ACP 授權不代表 Public MCP 自動允許。

失敗時先執行 `navop status --json` 並檢查 `result.backend`。桌面模式檢查應用程式是否執行、服務模式、Node.js、用戶端設定、discovery 權限、Tool Exposure 和即時 Schema；server 模式檢查 `navop-server --version`、自訂二進位檔路徑、共享 profile 解鎖、`server.toml` 和連線 AI 權限。endpoint 變更後重新連線，分享日誌前遮蔽 Token、路徑和業務參數。
