# `yi-agent web` 浏览器 Web UI 设计

- **日期**：2026-12-22
- **状态**：待审阅
- **范围**：用完整的浏览器版主产品 Web UI 替代现有仅编辑 `settings.json` 的 `yi-agent web` 配置页，支持本机浏览器自用与局域网访问。

---

## 1. 背景与目标

当前项目前端（`desktop/src/`）已是 React + Vite 应用，后端 `yi-agent-app-server` 也已具备多客户端 WebSocket 传输（`ws.rs`）、设备配对（`pairing.rs`）和图片分片上传（`image_upload.rs`）。但目前在普通桌面浏览器中无法直接使用，原因如下：

1. **后端只提供 `/ws`，不托管前端静态产物**；现有的 `yi-agent web` 只是一个编辑 `settings.json` 的独立内嵌页，其配置能力已完全被主 UI 的「设置 → 运行参数」覆盖。
2. **前端将“无 Tauri 壳”与“手机窄屏”强耦合**：`isRemoteClient()` 仅靠 `localStorage["yi-agent.remote"]` 判定，普通桌面浏览器打开时既不进配对页又会回退到 `tauriTransport()` 无限重连；配对后又会被 `useIsMobile()` 强制切进手机精简布局。
3. **本机浏览器的可用交互缺口**：目录选择未接到已有的 `RemoteDirPicker`、WebSocket 缺少同源 `Origin` 校验、且启动时缺少本机 `Scope::Admin` 一次性配对直达体验。

### 目标

- 执行 `yi-agent web` 即可在单端口同时提供主 Web UI 静态资源与 `/ws` JSON-RPC 服务。
- 命令行打印带一次性配对码的直达 URL（`http://127.0.0.1:7292/?pair=<code>`），浏览器点开自动兑换 token、清掉地址栏参数并进入完整桌面布局。
- 桌面 App、iOS 远程客户端、桌面浏览器三端继续共享 `desktop/src/` 单一源码，通过清晰的宿主能力分层隔离 Tauri 原生依赖。

### 非目标（首版不做）

- 不在首版新增非图片文档附件上传 RPC（文档暂通过工作区路径引用，作为后续独立需求）。
- 不做公网多租户账号体系。
- 不做前端目录物理拆包（保留 `desktop/` 现有布局）。
- 不在浏览器中支持灵动岛与 Tauri SSH 多槽位管理。

---

## 2. 架构设计

### 2.1 CLI 入口与生命周期

完全替换现有的 `crates/yi-agent/src/web/` 配置页实现，移除 `api.rs`、`index.html` 与旧的配置 API 路由。

```bash
yi-agent web [--host 127.0.0.1] [--port 7292] [--dist <dir>] [--open]
```

| 参数 | 默认值 | 说明 |
|---|---|---|
| `--host` | `127.0.0.1` | 监听地址；指定非回环地址（如 `0.0.0.0`）时打印安全提醒并将启动配对码降级为 `Scope::Control` |
| `--port` | `7292` | 监听端口；`0` 表示由操作系统分配可用端口 |
| `--dist <dir>` | 无 | 可选，从磁盘目录托管前端静态文件，优先级高于内嵌资源 |
| `--open` | `false` | 可选，启动后尝试调用系统默认浏览器打开带 `?pair=` 的 URL（失败仅 warn，不中止服务） |

启动时绑定 `TcpListener` 后，按实际监听地址与端口输出：

```text
yi-agent Web UI 已启动
  首次打开（一次性自动登录，5 分钟内有效）:
    http://127.0.0.1:7292/?pair=XXXXXX
  已登录浏览器可直接访问:
    http://127.0.0.1:7292/
按 Ctrl+C 停止
```

### 2.2 同端口后端服务架构

在 `yi-agent-app-server` 中将 `ws.rs` 的路由构造抽取为可复用构造器，供 `yi-agent web` 与 `yi-agent app-server --listen ws://...` 共同使用：

- **运行时初始化**：复用 `serve_ws_with_binding` 的初始化链路（`WorkspaceIndex`、共享 `~/.yi-agent/devices.json` 的 `PairingState`、`LiveSettings` 绑定、历史迁移与 `resident_watch_loop`），确保浏览器端与桌面端/TUI 共享同一份会话、配置与设备表。
- **路由布局**（单端口同源，无需 CORS）：
  - `GET /ws`：带 `Origin` 校验的 WebSocket 升级入口，复用既有 JSON-RPC 主循环、`Broadcaster`、gzip 帧压缩与热窗口订阅。
  - `GET /{*path}`（fallback）：静态资源服务。
    - 命中文件则按扩展名返回正确 `Content-Type`（`.html` / `.js` / `.css` / `.svg` / `.png` / `.jpg` / `.webp` / `.woff2` / `.json` / `.ico` / `.wasm` 等）。
    - `Cache-Control`：`index.html` 返回 `no-cache`；`/assets/*`（Vite 带内容哈希产物）返回 `public, max-age=31536000, immutable`。
    - SPA fallback：路径不含文件扩展名且未命中静态文件时回退返回 `index.html`；含静态扩展名（如 `/assets/missing.js`）未命中时返回 `404 Not Found`。
    - 仅托管主应用产物（不暴露 `island.html`）。
    - 当 `--dist <dir>` 指定目录时，做路径规范化防目录穿越（拒绝 `..` 与逃出根目录的符号链接）。

### 2.3 静态资源内嵌与构建解耦

- 在 `crates/yi-agent/Cargo.toml` 新增可选 Cargo feature：`embed-web-ui`（默认关闭，避免纯 Rust 开发与 `just ci` 强依赖 `desktop/dist` 存在）。
- 启用 `embed-web-ui` 时，通过轻量 `build.rs` 扫描 `../../../desktop/dist`（排除 `island.html` 与 `*.map`）生成内嵌静态文件映射表（使用 `include_bytes!`，不引入重依赖、不抬高 MSRV）。
- 未启用 `embed-web-ui` 且用户未传 `--dist` 时，`yi-agent web` 在启动前报错并给出清晰指引（提示传 `--dist desktop/dist` 或使用带 `embed-web-ui` 的发布版二进制）。
- 发布流水线在构建 `yi-agent` 二进制前先执行 `cd desktop && npm run build`，再以 `--features embed-web-ui` 编译，使 npm / Homebrew 分发的单二进制开箱即用。

---

## 3. 认证、权限与安全边界

### 3.1 配对码支持 Scope

扩展 `yi-agent-app-server/src/pairing.rs`：

- 在 `PairCode` 结构中增加 `#[serde(default = "default_control_scope")] pub scope: Scope`，兼容磁盘上已有 `pairing.json`。
- 保留 `PairingState::create_code(&self)` 语义不变（默认铸造 `Scope::Control`，供 `yi-agent pair code` 和远程手机配对使用）。
- 新增 `PairingState::create_code_with_scope(&self, scope: Scope) -> PairCode`，兑换时将该 `scope` 写入新铸造的设备记录。
- `yi-agent web` 启动策略：
  - 监听地址为回环地址（`ip.is_loopback()`）时，自动调用 `create_code_with_scope(Scope::Admin)`。本机浏览器获得与桌面 App 一致的完整权限（包括 `fs/list` 目录浏览、`process/kill`、`pair/create`、`device/revoke`）。
  - 监听地址为非回环地址时，自动调用 `create_code_with_scope(Scope::Control)`，并打印安全告警。

### 3.2 URL `?pair=` 自动兑换流程

前端在非 Tauri 环境下启动时执行一次引导检查：

1. 解析 `window.location.search` 中的 `pair` 参数。
2. 若存在非空 `pair`：
   - 构造同源 WebSocket URL：`${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/ws`。
   - 调用既有 `redeemPairCode(wsUrl, code, inferWebDeviceName())`（桌面浏览器默认设备名如 `"Web Browser"`，iOS 保持原推断逻辑）。
   - 兑换成功：调用 `saveRemoteConfig({ url: wsUrl, token })`，立即执行 `history.replaceState(null, "", location.pathname + location.hash)` 清除地址栏中的一次性码，随后正常进入主界面并建立连接。
   - 兑换失败（4401 过期/已用或网络错误）：清除地址栏中的 `?pair=`；若 `localStorage` 中已有已保存配置则继续尝试常规连接，否则进入 `PairingScreen` 并显示失效提示。

### 3.3 同源 `Origin` 校验（防跨站 WebSocket 劫持）

在 `yi-agent web` 的 `/ws` 升级路由前增加 `Origin` 校验：

- **放行**：
  - 请求未携带 `Origin` 头（非浏览器原生客户端）。
  - 携带 `Origin` 头且其 `host`（含端口）与请求头 `Host` 一致（忽略大小写，且 scheme 为 `http` 或 `https`）。
- **拒绝**：其他所有跨站 `Origin` 直接返回 `403 Forbidden`，不执行 WebSocket 升级。
- `yi-agent app-server --listen ws://...` 既有独立 WS 入口保持原行为不变，以免破坏外部/测试客户端。

---

## 4. 前端宿主分层与交互适配

### 4.1 三个正交运行时维度

在 `desktop/src/lib/platform.ts` 与 `desktop/src/lib/useIsMobile.ts` 中拆分当前混在一起的判定：

| 函数 | 判定来源 | 负责的决策 |
|---|---|---|
| `isTauriRuntime()` | `typeof window !== "undefined" && "__TAURI_INTERNALS__" in window`（支持测试注入） | 是否有 Tauri IPC：决定能否使用 `tauriTransport`、原生 dialog、灵动岛、SSH 槽位、自绘窗口拖拽条 |
| `isRemoteClient()` | `!isTauriRuntime() \|\| storedRemoteConfig() !== null` | 是否走 WS 传输协议：决定外链走 `window.open`、图片走 `image/upload/*`、跳过 Tauri 拖放事件与侧车重启 |
| `useIsMobile()` | `isIos() \|\| isNarrowViewport`（`< 768px`，监听 `matchMedia("(max-width: 767px)")`） | 仅控制 UI 布局形态（抽屉侧栏 vs 桌面三栏、详情面板开关），与传输层彻底解耦 |

影响说明：
- **Tauri 桌面端**：`isTauriRuntime() === true`，`storedRemoteConfig() === null`，`isRemoteClient() === false`，桌面窗口宽度 >= 768px 时 `isMobile === false`——行为与现状完全一致。
- **iOS 远程客户端**：`isIos() === true`，`isMobile === true`——保持现有手机端布局。
- **桌面浏览器（`yi-agent web`）**：`isTauriRuntime() === false`，`isRemoteClient() === true`，宽屏下 `isMobile === false`——走 WebSocket 传输，同时渲染完整的桌面三栏界面。

### 4.2 入口与传输工厂修正

- `desktop/src/components/PairingScreen.tsx`：`needsPairing` 条件改为 `(!isTauriRuntime() || isIos()) && storedRemoteConfig() === null`（在 URL `?pair=` 自动兑换完成后求值）。非 Tauri 浏览器无配置时直接进入配对页，不再落入 `tauriTransport()` 无限重连。
- `PairingScreen` 在普通浏览器模式下自动预填当前同源 WS URL（`ws(s)://<location.host>/ws`），用户只需输入配对码即可。
- `desktop/src/transportFactory.ts`：当无持久化配置且 `!isTauriRuntime()` 时显式抛出清晰错误而非静默调用 Tauri IPC（正常路径已被 `needsPairing` 拦截）。

### 4.3 浏览器端具体交互适配

1. **目录选择（`desktop/src/hooks/useThreadMutations.ts`）**：
   - 修复 `onBrowse` 与 `linkFolder`：当 `!isTauriRuntime()` 时不再调用会返回 `null` 的 `pickDirectory`，而是直接打开已有的 `RemoteDirPicker`（走服务端 `fs/list` RPC）。
2. **图片上传与附件（`desktop/src/hooks/useComposerActions.ts`）**：
   - 非 Tauri 下 `pickAttachments` 走 `pickImagesOnRemote`（`<input type="file" accept="image/*">` + `image/upload/*`），消除普通浏览器中 `plugin-dialog.open` 未捕获 reject。
3. **LivePreview（`desktop/src/App.tsx`）**：
   - `effectiveLivePreviewEnabled` 放宽为 `livePreviewEnabled && !isMobile && activeSlot === LOCAL_SLOT`（不再因 `isRemoteClient()` 一律关闭），桌面浏览器下正常使用右侧实时预览面板。
4. **窗口外观与 CSS（`desktop/src/lib/platform.ts`、`desktop/src/index.css`）**：
   - 在 `<html>` 写入 `data-host="tauri" | "web"`。
   - `[data-host="web"]` 下移除 macOS 交通灯留白（`padding-left`）与自绘拖拽标题栏占位。
5. **Settings 与功能开关**：
   - 仅依赖 Tauri 原生壳的功能（灵动岛、SSH 远程环境槽位、Tauri 侧 `set_relay_url`）按 `isTauriRuntime()` 隐藏或置空；模型、MCP、运行参数、看板设置页在桌面浏览器中全部正常显示与保存。
   - `SettingsDialog` 中 `remote` tab 仅在 `isTauriRuntime()` 时显示（避免浏览器里点进调用 Tauri `remote_*` 命令的页面）。

### 4.4 本地开发代理

在 `desktop/vite.config.ts` 的 `server.proxy` 增加：

```ts
proxy: {
  "/ws": {
    target: "http://127.0.0.1:7292",
    ws: true,
  },
}
```

开发时同时运行 `yi-agent web` 与 `cd desktop && npm run dev`，在浏览器访问 Vite 地址即可享受 HMR 热重载并同源代理到后端 `/ws`。

---

## 5. 测试与验收策略

### 5.1 后端单元测试与集成测试

- `yi-agent-app-server::pairing`：
  - `create_code_with_scope(Scope::Admin)` 兑换出的设备为 `Scope::Admin`；
  - `create_code()` 默认仍为 `Scope::Control`；
  - 不含 `scope` 字段的旧 `pairing.json` 反序列化回退为 `Scope::Control`。
- `yi-agent::web`（使用 `tower::ServiceExt::oneshot` 与真实 loopback `TcpListener`）：
  - `--dist` 静态文件服务返回正确 MIME、Cache-Control、SPA fallback、缺失静态资源 404、拒绝 `..` 路径穿越；
  - `/ws` `Origin` 校验：无 `Origin` 放行、同源 `Origin` 放行、跨站 `Origin` 返回 403；
  - 启动自动铸造的 `?pair=` 码在 loopback 下兑换后返回 `Scope::Admin` 并能调用 `fs/list`；非回环模式下铸造的码兑换后为 `Scope::Control` 且调用 `fs/list` 返回权限不足。

### 5.2 前端测试（Vitest）

- `platform.test.ts`：`isTauriRuntime()`、`isRemoteClient()`、`applyHostDataset()`。
- `useIsMobile.test.ts`：桌面浏览器（`isRemote=true, isIos=false, width=1280`）返回 `false`；窄屏或 iOS 返回 `true`。
- `pairingUrl.test.ts`（新增自动兑换 helper 测试）：解析 `?pair=`、调用 `redeemPairCode`、保存配置、调用 `history.replaceState` 清空参数、处理 4401 失效场景。
- `PairingScreen.test.tsx`：`needsPairing` 在非 Tauri 浏览器下为 `true`，且预填同源 WS URL。
- `useThreadMutations` 测试：非 Tauri 浏览器点击浏览目录时触发 `RemoteDirPicker`。

### 5.3 端到端手工验收

1. 执行 `cd desktop && npm run build`。
2. 执行 `cargo run -p yi-agent -- web --dist ../desktop/dist`。
3. 在桌面浏览器打开终端输出的 `http://127.0.0.1:7292/?pair=...`：
   - 自动跳转进入完整桌面三栏界面，地址栏不再残留 `?pair=`；
   - 刷新页面直接重连不需重新登录；
   - 浏览本机目录新建会话、发起对话、查看右侧 Diff / LivePreview、读写「设置 → 运行参数 / 模型 / MCP」均正常工作。

---

## 6. 文档与项目进度同步

- 更新 `docs/guide.md`：补充 `yi-agent web` 启动浏览器 Web UI 的说明。
- 更新 `docs/project-management/yi-agent-web.md` 与 `docs/project-management/README.md`：记录由配置页升级为完整浏览器 Web UI 的新特性与验证判据。
