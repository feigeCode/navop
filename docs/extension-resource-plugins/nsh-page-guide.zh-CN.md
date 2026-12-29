# Navop 扩展页面开发指南（nsh / TSX）

本文是扩展作者写 **UI 页面**的指南。扩展机制在这一轮重构成了 nsh 宿主：
页面不再是 gpui-shell 的 builder 链脚本，而是一个 nsh 应用（TSX），由宿主用
`AppView` 装载。能力平面（provider / resource / job / event / blob）没有变，
但页面与宿主的四类通道各归其位（ABI v2，契约见 `host-abi-v2.md`）：

| 通道 | 用途 | 典型调用 |
|---|---|---|
| `host.params` | **启动事实**，首帧前写死，同步读 | `host.params.connection` |
| `host.on(name, fn)` | **事实变化**，宿主推送 | `host.on("navop.event", fn)` |
| `host.call(name, data, {timeout})` | **命令**，有应答、可失败、带 `e.code` | `host.call("navop.resource.invoke", …)` |
| `host.post(name, data)` | **通知**，单向、无应答 | `host.post("navop.log", …)` |

v1 的 `navop.context.current` 启动 RPC、`navop.theme.*`、`navop.i18n.*`、
`navop.log.*`（call 形态）、`navop.event.read` 轮询、以及 `__NAVOP_ERROR__`
base64 信封**全部删除**，没有兼容层。

参考实现（照抄它们最快的；每一项都是某个 app 内的一个路由组件）：

```text
navop-extensions/extensions/composite/docker/ui/pages/volumes        # 列表 + 详情 + 写操作
navop-extensions/extensions/composite/docker/ui/pages/log-viewer     # 轮询 + 自动刷新
navop-extensions/extensions/composite/elasticsearch/ui/pages/mapping # 大表 + 过滤 + 复制
navop-extensions/examples/shell-view-example/ui/pages/tool           # 直接调能力平面
```

---

## 1. 一个扩展 app 是什么

宿主装载的单位是**扩展 app**，不是一个页面：一个扩展 = 一个 nsh app = 一个
`dist/` 包。页面是 app 内部的路由组件，不再各自有 `nsh.json` / `dist/`。

```text
ui/
  App.tsx        # 应用入口：外壳（侧栏/导航）+ 路由表，结尾 mount(App)
  App.test.tsx   # 外壳测试（可选，但推荐）
  nsh.json       # nsh app 身份 + capabilities.host（构建输入）
  tsconfig.json  # extends ./.nsh/tsconfig.json，include 要含 lib 与 pages
  .gitignore     # 忽略 .nsh/ 与 target/，**dist/ 要入库**
  dist/          # nsh build 产物：宿主直接装它，运行时不跑构建
  lib/           # 共享库（host 调用封装、组件、格式化）
  pages/<page>/  # 普通 TSX 模块：export default 页面组件，不 mount、没有自己的 nsh.json
```

`extension.json` 里声明这个 app：

```json
{
  "engines": { "onetcli": ">=0.17.0", "nsh": "0.3.0" },
  "contributes": {
    "shellApp": {
      "title": "Docker",
      "entry": "ui/dist/bundle.js",
      "backends": { "docker": "main" },
      "modules": ["resource"],
      "category": "container",
      "keywords": ["docker"]
    },
    "connections": [{
      "id": "docker-local",
      "label": "Docker",
      "runtimeId": "main",
      "resourceType": "docker",
      "route": "containers",
      "form": { "tabs": [] }
    }]
  }
}
```

- `engines.nsh` 是**必需**的：没有它，`shellApp` 在清单校验阶段就被拒
  （`/engines/nsh`）。`engines.gpui_shell` 已经随旧 UI 平面一起删掉。
- `entry` 指向**构建产物**（`dist/bundle.js`），不是 TSX 源文件。
- `backends` / `modules` 语义见第 4 节：`modules` 是**唯一的授权源**。
- `connections[].route` 是这个连接打开 app 时的**初始路由**；工具箱打开时
  `route` 为 `null`，由 app 自己决定默认页。
- 一个扩展只能有一个 `shellApp`、一个 `build` 号；页面增减不再改版本号。

## 2. 从零建一个 app

```bash
mkdir -p ui/pages/my-page && cd ui
nsh init .                 # 生成 tsconfig.json / .gitignore / 示例入口 + nsh.json
# 写 App.tsx（外壳 + 路由）、pages/my-page/App.tsx（页面组件）
nsh check .                # 类型检查（TypeScript 7，不需要 node）
nsh build . --out dist     # 产出 dist/{bundle.js,bundle.js.map,bundle.nshc,app.json,capabilities.json}
nsh test .                 # headless 测试（mock host.call）
```

`ui/nsh.json` 最小形态：

```json
{
  "name": "Docker",
  "id": "com.navop.docker",
  "version": "0.6.3",
  "build": 1,
  "capabilities": { "host": true }
}
```

`"capabilities": { "host": true }` 的意思是「这个 app 的 host 调用交给宿主裁决」，
不是「什么都能调」：宿主安装时把 declared 覆盖成 `extension.json` 的
`modules` + `permissions` 派生出来的那一份，app 能调到什么由 `modules` 决定。

这么写有两个实际原因：一是 nsh build 会因为「导入了 `host` 却没声明
`capabilities.host`」报一条 warn（它假设页面自己声明能调什么），对 navop
app 是误报；二是没有宿主的地方（`nsh test`、`nsh preview`）会按「没声明」
把调用全部拒掉，app 就没法独立跑。

**不要在这里列具体名字**（比如 `["navop.resource.*"]`）：那会和 `extension.json`
的 `modules` 形成第二份需要人工同步的清单，v2 就是要消掉它。
`id` 是 nsh app id，建议**直接等于扩展 id**（一插件一包）；它和
`extension.json` 的 `id` 此时相同，`build` 每次发布递增即可。

### 路由

`App.tsx` 读 `host.params.route` 选根页面（一般用侧栏 + 内容区），未知或
`null` 回落默认路由；页面之间的切换只改 app 内状态，不再经过宿主。需要深链
时把 route 设计成 `"containers/<id>"` 这类可解析的字符串即可——宿主只负责把
它原样透传。

### nsh 只读入口目录的 `nsh.json`

`nsh check/build/test` 只会读**入口所在目录**的 `nsh.json`，不向上找。所以
不要为了测试把入口放到别的目录再补一份 `nsh.json`；直接 `open("../../App.tsx")`
打开 app 入口（见第 8 节）。

## 3. 页面能用什么宿主能力

| 通道 | 名字 | 说明 |
|---|---|---|
| `host.params` | （对象） | 启动事实：`apiVersion` / `extension{id,viewId,viewKey,title}` / `backends` / `connection` / `context` / `surface` / `panel` |
| `host.call` | `navop.resource.{open,invoke,ping,close}` | 资源句柄。`invoke` 是页面读写数据的主要方式 |
| `host.call` | `navop.job.{start,status,cancel,result,close}` | 长任务 |
| `host.call` | `navop.blob.read` / `navop.blob.close` | 大块数据分片读 |
| `host.call` | `navop.event.{subscribe,unsubscribe}` | 订阅事件流（`handle: "host"` + `kind: "db.treeChanged"` 订宿主事件）；随后由 `host.on("navop.event")` 推送 |
| `host.call` | `navop.runtime.info` | provider 运行时信息 |
| `nativeModule("navop")` | `App.open` | 打开本扩展或其他扩展的 app tab（`modules: ["app"]`） |
| `nativeModule("navop")` | `Ui.notify` | 宿主 toast 通知 `{ title, message?, level? }`（`modules: ["ui"]`） |
| `nativeModule("navop")` | `Connections.{openConnection,openConnectionEditor}` | 按 ID 或内存草稿打开连接；预填新建/编辑/复制表单（`modules: ["connections"]` + `connections:open/editor`） |
| `nativeModule("navop")` | `Terminal.{list,read,write,wait}` | 终端会话：列会话/读屏幕文本/写输入/等输出变化（`modules: ["terminal"]`，写入高权限） |
| `nativeModule("navop")` | `Terminal.{exec,sshExec}` | 执行命令：`exec` 打进活动终端（走用户 shell，本地/SSH 均可）并等输出；`sshExec` 在 SSH 会话上独立执行（stdout/stderr 分开、可后台） |
| `nativeModule("navop")` | `Db.{listConnections,openSession,execute,closeSession,refreshTree}` | 数据库会话与查询（`modules: ["db"]` + 清单 `db:*` 权限） |
| `nativeModule("navop")` | `Db.{listDatabases,listSchemas,listTables,describeTable,listFunctions}` | 只读元数据：库 → schema → 表/视图 → 列/索引/外键/函数，`describeTable` 一次取全一张表（要 `db:schema:<conn\|*>`） |
| `host.call` | `navop.dev.*` | 只有 navop 内置的 dev-tools 扩展能用，第三方扩展调不到 |
| `host.on` | `navop.event` | 事件批次 `{ handle, cursor, events, done?, error? }`，单批最多 64 条，溢出时带 `EVENT_OVERFLOW` 并可用 `since` 续订 |
| `host.post` | `navop.log` | `{ level, message, fields }`，写进宿主日志，无应答 |

没在 `modules` 里声明的命名空间，宿主**也注册了** handler，只是在调用时回
`PERMISSION_DENIED`，`details.module` 指出缺的是哪个模块（`resource` / `job` …）。
调用名本身写错才会拿到 nsh 的 `ERR_NSH_HOST_ERROR`（「宿主没有这个 handler」）。
两者因此可区分：`PERMISSION_DENIED` → 去 `extension.json` 补 `modules`；
`ERR_NSH_HOST_ERROR` → 名字拼错了。

**错误**：reject 的对象是 nsh 的 `JsError`，直接读字段：

```ts
try {
  await invoke("docker/volume/list", {});
} catch (e) {
  e.code;       // "INVALID_HANDLE" / "STALE_HANDLE" / "REQUEST_TIMEOUT" / …
  e.retryable;  // boolean
  e.details;    // 可选，结构化补充（如 { limitBytes })
  e.message;    // 人类可读，不要用来分支
}
```

稳定码：`INVALID_ARGUMENT` / `PERMISSION_DENIED` / `BACKEND_NOT_FOUND` /
`BACKEND_START_FAILED` / `RUNTIME_UNAVAILABLE` / `INVALID_HANDLE` /
`STALE_HANDLE` / `REQUEST_CANCELLED` / `REQUEST_TIMEOUT` / `RESULT_TOO_LARGE` /
`PROTOCOL_ERROR` / `EXTENSION_UNLOADED`。连接编辑器还会使用 `EPHEMERAL_UNSUPPORTED` /
`KIND_UNAVAILABLE` / `SECRET_FIELD_DENIED` / `SECRET_RESOLUTION_FAILED`。页面关闭时在途调用一律
`REQUEST_CANCELLED`。

**超时**：`host.call` 第三参数 `{ timeout }`（毫秒），不传时 nsh 默认 30 秒，
`0` 表示不限。跑得久的 `invoke`（建连、跑查询）自己给一个明确的超时，别让
页面在 30 秒被 `ETIMEDOUT` 打断而宿主还在跑。

**语言与明暗**：都走 nsh 原生，不需要宿主推送。
- 语言：`import { locale } from "nsh"`（`locale()` 是 accessor，随 nsh 的 surface
  环境变化）。宿主在首帧之前就 `set_locale` 成 navop 的语言设置，所以
  `locale()` 就是用户在设置里选的那个，冷启动也一样。
- 明暗：`import { colorScheme } from "nsh"`，以及 `theme.ts` 的 `c.*()` /
  `token()` 返回的主题 token —— 它们自动跟随系统/宿主的 appearance，页面不
  需要订阅任何 `theme.changed` 事件，也不要自己存一份颜色常量。

**取消**：仍然没有单独的 cancel API。页面被关闭（tab 关掉 / 扩展停用）时，
宿主会取消所有在途调用并在有必要时补一次 close（open 了一半的资源会被回收）。

**本地存储**：页面自己的键值数据走 nsh 的 `nsh/storage`，落盘在
`<Navop 数据目录>/nsh/<nsh.json 的 id>/storage.json`（macOS 上是
`~/Library/Application Support/navop/nsh/<id>/storage.json`）。宿主把
`AppOptions.data_dir` 指到了自己的数据目录，所以页面数据跟着 Navop 的备份、
迁移和卸载走；写是整份 `storage.json` 重写，别把大块数据塞进去（单 app 配额
5 MB），也别让两个面板同时当同一个 key 的唯一写者。

## 4. 页面怎么拿数据

宿主只给页面两条通道：

1. `host.params`（同步，首帧就有）：
   ```ts
   {
     apiVersion: 2,
     extension: { id, viewId, viewKey, title },
     backends: ["main"],
     connection: null | {
       connectionId, name, contributionId, resourceType,
       resourceHandle,        // 借来的资源句柄
       alias,                 // 这个句柄在页面 backends 里的别名
       config,                // 连接的非敏感配置（secrets 不会出现）
     },
     surface: "tab",          // "tab"（默认）或 "panel"
     panel: null,             // surface == "panel" 时为声明的面板 id
     anchor: null,            // surface == "panel" 时为宿主锚点：
                              //   "terminal-sidebar"（终端侧栏）| "db-sidebar"（数据库侧栏）
   }
   ```
   不是从连接打开的页面（例如工具箱里直接打开的页面）`connection` 为 null。
   读不到 `host.params` 属于宿主 bug，不是页面要去兜底的情况。

   同一扩展可以有两种 surface：**tab**（工具箱 / DB 菜单打开的整页）和
   **panel**（`extension.json` 里 `contributes.panels` 声明的宿主侧栏面板，
   锚点取 `terminal-sidebar` 或 `db-sidebar`）。两种 surface 跑同一份
   bundle、各起一个 AppView 实例——页面在 `App()` 顶层用 `params.surface`
   分流（同页面适配两个锚点时再看 `params.anchor`）：
   ```tsx
   import { params } from "./lib/navop";
   import Panel from "./pages/panel/App";

   export default function App() {
     if (params.surface === "panel") return <Panel />;
     // …tab 形态的侧栏 + 内容区
   }
   ```
   面板空间有限，适合放轻量工具；完整功能用 `App.open` 跳回 tab。
   数据库侧栏面板可以用 `when` 按连接形态过滤，例如
   `when: "connection.type == 'database'"`。

   另有一个可选键 `context`：宿主 UI 触发的打开动作（目前是 DB 树右键菜单，
   命令 handler 声明 `kind: "nsh"`）会把触发场景作为启动事实注入：
   ```ts
   {
     context: null | {
       commandId: string,       // 触发菜单命令 id
       connectionId: string,    // 右键所在连接
       databaseType: string,    // "mysql" / "postgresql" / ... / "external"
       driverId: string | null, // external 驱动的 driver id
       node: { id, name, type } // type: "table" / "view" / "schema" / ...
     },
   }
   ```
   页面用它定位首屏（比如直接打开 `node.name` 的详情），不用它也行。
2. `navop.resource.invoke` —— 按 provider 的方法名调一次：
   ```ts
   await host.call("navop.resource.invoke", {
     handle: connection?.resourceHandle,
     method: "docker/volume/list",
     params: {},
   }, { timeout: 60_000 });
   ```

共享库 `ui/lib/navop.ts` 把这两步包成一行：

```ts
import { invoke } from "../../lib/navop";

const volumes = await invoke<{ volumes: Volume[] }>("docker/volume/list", {});
```

`modules` 的合法值只有 `resource` / `job` / `event` / `blob` / `runtime` /
`log` / `dev` / `app` / `ui` / `connections` / `terminal` / `db`；声明 `resource` / `job` /
`event` / `blob` 的页面必须有 `backends`。**声明了就代表你授权了这个模块**，
页面没用到的不声明。`app`/`ui`/`connections`/`terminal`/`db` 是 nativeModule 能力面，
`resource`/`job`/`event`/`blob` 是 `host.call` 字符串通道，
`ai` 授予 `navop.ai.*`（页面用 `nativeComponent("navop.ai")` 自己嵌 AI 聊天面板，`host.post("navop.ai.context")` 上报上下文）。

`app` 模块给页面一个跨 surface 导航能力：

```ts
import { nativeModule } from "nsh";

const api = nativeModule<{ App: { open: (o: object) => Promise<{ ok: boolean }> } }>("navop");
// 打开别的扩展的 app（也可省略 extensionId 打开自己）
await api.App.open({
  extensionId: "com.navop.docker",
  route: "containers",          // 可选，进目标页面的 host.params.route
  context: { from: "explorer" } // 可选，进目标页面的 host.params.context
});
```

目标 tab 按 `(extensionId, route)` 复用：已有同 key tab 时只激活，`context`
不会重新注入（同一 key 视为同一页面场景）。

`connections` 模块提供统一连接入口。清单同时声明：

```jsonc
{
  "permissions": ["shell:exec", "connections:open", "connections:editor"],
  "contributes": { "shellApp": { "modules": ["connections"] } }
}
```

```ts
import { nativeModule } from "nsh";

type ConnectionKind = "database" | "ssh_sftp" | "ftp" | "redis" | "mongodb" |
  "serial" | "telnet" | "port_forwarding" | "rdp" | "vnc" | "extension";
type ConnectionDraft = { kind: ConnectionKind; values: Record<string, unknown> };
type OpenConnectionOptions =
  | { connectionId: string; connection?: never; mode?: "activate" | "background"; source?: "mcp" | "manual" }
  | { connectionId?: never; connection: ConnectionDraft; mode?: "activate" | "background"; source?: "mcp" | "manual" };
type OpenEditorOptions =
  | { connectionId: string; connection?: never; editorMode?: "edit" | "duplicate"; workspaceId?: number }
  | { connectionId?: never; connection: ConnectionDraft; editorMode?: "new"; workspaceId?: number };
type ConnectionResult = {
  accepted: boolean;
  connection: { id: string | null; name: string; kind: ConnectionKind };
  editorMode?: "new" | "edit" | "duplicate";
};

const { Connections } = nativeModule<{
  Connections: {
    openConnection(options: OpenConnectionOptions): Promise<ConnectionResult>;
    openConnectionEditor(options: OpenEditorOptions): Promise<ConnectionResult>;
  };
}>("navop");

await Connections.openConnection({ connectionId: "42", mode: "activate" });
await Connections.openConnection({ connectionId: "42", source: "manual" });
await Connections.openConnectionEditor({
  connection: {
    kind: "ssh_sftp",
    values: {
      name: "JumpServer / web-01", host: "10.0.0.10", port: 22, username: "root",
      jump_server: {
        host: "jms.example.com", port: 2222, username: "alice", mode: "BastionDirect",
        bastion: { asset: "asset-uuid", account: "root", user_format: "JumpServer" },
      },
    },
  },
  workspaceId: 7,
});
```

- `connectionId` 与 `connection` 必须且只能提供一个；草稿不保存、不参与云同步。
- `openConnection` 的 `accepted: true` 只表示宿主已受理，不代表远端已连接成功。
- `source` 控制新页签的来源：`mcp` 为默认值并保持现有 MCP 分组与标记；`manual` 按手动打开处理，不显示 MCP 来源。来源身份由宿主生成，不接受自定义客户端名。
- `openConnectionEditor` 只打开表单；新建/复制保存后始终产生新连接。
- 未保存的 `extension` 草稿不能直接打开，会返回 `EPHEMERAL_UNSUPPORTED`；先走编辑器保存。
- 敏感字段可传本次调用的明文，或写成 `{ "secretRef": "secret://self/<connectionId>:<field>" }`。
  Auth 字段选择共享密码簿时，使用 `secret://self/<connectionId>:<field>.password`；宿主只解析该连接已保存的引用，并校验扩展归属与密码字段开关，插件不能传入任意密码簿 ID。
  后者还需要 `secrets:read:self.*`，只能用于该 kind/contribution 声明为 secret 的字段，
  不能读取其他扩展或任意全局凭据。扩展字段既可写在声明的 `config` 输入位置，也可写在
  `values.secrets.<field>`；宿主最终都会把它们放入专用 `secrets` 区域（保存时加密），
  不会留在公开 `config`。`secrets` 使用扁平键，嵌套 Auth 密码写成 `"auth.password"`，
  不使用嵌套对象。结果和错误都不会回显明文、Token 或参数。
- 终端型扩展连接若要启动本地进程，仍要求 `shell:exec`。

**没有第二套"声明式 UI"机制了**：没有工作台描述、没有 operation 派发、
没有宿主注入的 route/selection。页面要选容器/选索引/选主题，就自己拉列表、
自己放选择器——宿主不再替页面决定"当前对象是什么"。

方法名去哪找：provider 的 `src/main.rs`（或扩展的 README）里有
`match method { "docker/volume/list" => ... }` 这样的大表；旧清单里
`resourceWorkbenches[].operations` 也写着 operationId → method 的对应关系，
但那份声明已经不再参与运行。

## 5. 原生组件（`nativeComponent`）

TSX 画不了、但必须是 Rust 实体的东西（终端、编辑器、图表面板）走原生组件：
宿主注册一个名字，页面用 `nativeComponent` 声明，然后像普通元素一样摆位置。

```tsx
import { nativeComponent } from "nsh";

const Terminal = nativeComponent<{ command: string; args: string[] }>("navop.terminal", {
  props: ["command", "args", "env", "title"],
});

<Terminal command="docker" args={["exec", "-it", container.name, "/bin/sh"]} />
```

第二个参数是**声明面**：`props` 里列出的名字才会被转发给 Rust；
`events` 里列出的名字才会回调页面（`onXxx`）。不列 = 不传。

### 目前可用的原生组件

| 名字 | props | 说明 |
|---|---|---|
| `navop.terminal` | `command`（必填）、`args`、`env`、`cwd`、`title` | 宿主本地终端（PTY）。改 `command`/`args`/`env`/`cwd` 会**重开**一个 pty；只改 `title` 不会 |

### 权限与边界

- `navop.terminal` 会起**宿主本地进程**，因此扩展清单（`extension.json` 的
  `permissions`）必须声明 `shell:exec`；没声明时组件渲染一行错误，不会静默失败。
- 终端进程不受 provider 沙箱约束：**命令与参数必须由页面显式给出**，不要做成
  "用户随手输入一条命令"的形态（那就等于给了扩展一个任意命令执行入口）。
- 组件的键盘焦点由宿主接管，Tab 会走进终端；页面不需要也不想管焦点。
- 页面关掉时宿主动手回收 pty（组件 drop 后主线程补 `shutdown_embedded`）。

### 什么时候**不**该用

- 需要"发请求拿数据"的：那是能力平面（`host.call("navop.resource.*")`）。
- 需要 provider 侧执行的：扩展协议只有请求-响应与 job 两种形态，没有流式 pty，
  所以 `navop.terminal` 的 `operation` 参数目前直接报错，别用。

## 6. 设计系统（别自己重造）

共享库抽在 `@navop/extension-kit`（仓库内 `packages/extension-kit`），扩展的
`ui/lib/*` 只做一行转发，页面路径不变：

```ts
// ui/lib/theme.ts
export * from "@navop/extension-kit/theme";
```

新扩展用模板生成（一个插件一个 nsh app）：

```bash
npx @navop/create-extension new --id com.example.demo --name "演示扩展"   # 公共 npm
node scripts/create-extension.mjs --id com.example.demo --name "演示扩展"  # 仓库内（workspace）
```

离线 / 内网不装 npm：`bash scripts/create-extension-offline.sh --id … --name …`
（把 kit 源码复制进 `ui/lib`，`nsh build` 不读 `node_modules`）；需要把整套东西
拷进内网机器就 `bash scripts/pack-offline.sh` 打离线包。

- `theme.ts`：`c.*()`（bg/panel/text/muted/line/accent/danger/hover/chart(i)，
  返回主题 token）、`r`（圆角）、`t.*`（h1/h2/body/label/meta/mono 排版）、
  `panel()`、`hairline()`。
- `format.ts`：`humanBytes` / `percent` / `ratio` / `shortTime` /
  `splitImageRef` / `errorMessage` / `str` / `arr`。
- `ui.tsx`：`Stack` / `Row` / `Card` / `Badge` / `Button` / `SearchField` /
  `List` / `ListRow` / `Empty` / `Loading` / `LoadError` / `Stat` / `Meter` /
  `KeyValue` / `SectionTitle` / `SplitPane` / `ConfirmBar` / `Notice`。

规矩：颜色只走 `c.*()`（明暗主题自动跟随），数字用 `t.mono`
（tabular-nums，滚动不抖），文案简体中文，三态齐备（加载 / 失败可重试 /
正常；有数据后失败用 `Notice` 保留内容，不要清空）。

## 7. nsh/TSX 的坑（都是实测踩出来的）

1. **组件体只在挂载时执行一次**。所以三态判断不能写成顶层
   `if (loading()) return <Loading/>;` —— 会永久停在加载态。写成
   `const body = () => {...}`，根节点 `<View>{body()}</View>`。
2. **`onChange={sig.set}` 会抛 `not a live signal`**，必须
   `onChange={(text) => sig.set(text)}`。
3. `numberOfLines` / `ellipsizeMode` / `selectable` 是 `<Text>` 的 **prop**，
   写进 style 会报 TS2353。
4. `Input.onChange` 是 `(text: string) => void`；`onSubmit` 才是 `{ text }`。
5. 不要给组件或 `View` 传 `key=`；列表用 `.map()`；`Each` 不从 `"nsh"` 导出。
6. `fontVariant: ["tabular-nums"]` 只能出现在 `satisfies TextStyle` 的对象里
   （`as const` 会变成 readonly 而不兼容）。
7. 百分比宽度写 `` `${Math.round(p*100)}%` ``，`.toFixed()` 出来的是
   `${string}%`，不满足 `DimensionValue`。
8. 主题对象字面量里的颜色**不能**在模块加载时求值（会冻住），要用 getter；
   `theme.ts` 里已经这么做了，页面自己别写 `color: c.text()` 的常量。
9. 相对导入层级要对：`ui/pages/<page>/App.tsx` → `../../lib/ui`；
   `tsconfig.json` 的 include 要含 `../../lib/*.ts`、`../../lib/*.tsx`。
10. **不要在组件体里把 props 算成常量**。组件体只跑一次，算出来的就是挂载
    值；只有 JSX 属性表达式与子节点绑定按帧求值。反例（会让按钮永久点不动、
    进度条不动、空态不消失）：
    ```tsx
    const disabled = props.disabled === true;
    return <View onPress={disabled ? undefined : props.onPress} style={{ opacity: disabled ? 0.5 : 1 }} />;
    ```
    正解是全部内联：`onPress={props.disabled === true ? undefined : props.onPress}`、
    `style={{ opacity: props.disabled ? 0.5 : 1 }}`。需要动态能力时让 prop 接受
    取值函数（`disabled?: boolean | (() => boolean)`）。空态这类**结构**分支也别
    用体级 `if (...) return ...`，写成 `<If when={...}>` 或渲染函数。

## 8. 测试

`nsh test .` 跑 `*.test.tsx`，启动事实用 `params` 给，宿主能力用 mock 给：

```tsx
import { expect, open, test } from "nsh/test";
import { TEST_PARAMS, hostHandlers } from "../../../lib/test-host";

// 从 ui/pages/<page>/App.test.tsx 出发：打开 app 入口，用 route 选中本页。
const PARAMS = { ...TEST_PARAMS, route: "volumes" };

test("列表与详情", async () => {
  const app = await open("../../App.tsx", {
    width: 1200,
    height: 800,                       // nsh 默认视口 390，带侧栏的 app 要显式给宽高
    host: { params: PARAMS, handlers: hostHandlers({ "docker/volume/list": () => /* 真数据形状 */ ({}) }) },
  });
  await app.waitFor("text:存储卷");
  await app.press("text:app-data");
});
```

`TEST_PARAMS` / `TEST_PARAMS.route` 与真实宿主写入的 `host.params` 同形（含
`apiVersion: 2`、`extension`、`route`、`backends`、`connection`），测试里不要
另造一套字段名：打开 app 入口、传 route，是唯一一条同时覆盖「路由 → 页面」的路径。

建议每条页面至少覆盖：列表渲染、选中后详情、写操作（是否带 `id`）、失败重试。

## 9. 交付清单

- `nsh check .` 零错误（故意插一个类型错误确认它真会报，别信静默成功）；
- `nsh build . --out dist` 退出 0，`dist/` 一并入库；
- `nsh test .` 全绿（页面测试从页面目录 `open("../../App.tsx")` 并传 `route`）；
- `extension.json`：`engines.nsh`、`shellApp.entry` 指到 `dist/bundle.js`、
  `modules` 与 app 真实用到的命名空间一致（`resource`/`job`/`event`/`blob`/
  `runtime`/`log`/`dev`/`app`/`ui`/`terminal`/`db`，没有 `context`/`theme`/
  `i18n` 了）、连接用 `route` 而不是旧 `shellViewId`；
- 声明了 `contributes.panels` 的扩展：`shellApp` 必须同时存在（安装期校验），
  面板页按 `params.surface === "panel"` 分流，需要区分挂载点时看
  `params.anchor`（`terminal-sidebar` / `db-sidebar`）；
- 页面目录里没有 `nsh.json` / `tsconfig.json` / `dist/`（它们只属于 app 根）；
- `ui/nsh.json` 的 `capabilities.host` 是 `true`（交给宿主裁决，不要列具体名字）。
