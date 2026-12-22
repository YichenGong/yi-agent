# `yi-agent web` 浏览器 Web UI 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用完整主产品 Web UI 替代现有仅编辑 `settings.json` 的 `yi-agent web`，实现单命令启动同端口 HTTP 静态托管 + `/ws` JSON-RPC 服务，并在桌面浏览器中支持一次性 `?pair=` URL 自动登录与完整桌面三栏交互。

**Architecture:** 后端复用 `yi-agent-app-server` 的 WebSocket 主循环与 `PairingState`（扩展配对码支持 `Scope::Admin`/`Scope::Control`），在同一 axum `Router` 上增加同源 `Origin` 校验与静态文件 fallback（支持 `--dist <dir>` 与可选 `embed-web-ui` 内嵌）。前端继续复用 `desktop/src/` 单一源码，将 `isTauriRuntime()`、`isRemoteClient()`、`useIsMobile()` 拆分为三个正交维度，补齐 URL `?pair=` 自动兑换与 `RemoteDirPicker`/LivePreview/Settings 的浏览器适配。

**Tech Stack:** Rust (`axum`, `tokio`, `clap`, `serde`), TypeScript / React 19 / Vite 8 / Vitest.

## Global Constraints

- 参考设计：`docs/superpowers/specs/2026-12-22-browser-web-ui-design.md`
- 严禁在 `main` 分支直接修改或提交；所有实现均在隔离 worktree 内完成，提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci`，在 `desktop/` 下跑 `npm test` 与 `npm run build`。
- Cargo feature `embed-web-ui` 必须默认关闭，不得让纯 Rust 开发或 `just ci` 强依赖 `desktop/dist` 预先存在；不引入重依赖、不抬高 `rust-version`。
- 禁止使用 `emoji`；commit message 使用 conventional commits（首行 <= 72 字符），不写 `Co-Authored-By`。
- 完成后同步更新 `docs/guide.md`、`docs/project-management/yi-agent-web.md` 与 `docs/project-management/README.md`。

---

## File Structure

| 模块 | 新增 / 修改文件 | 职责 |
|---|---|---|
| 后端配对 Scope | `yi-agent-rs/crates/yi-agent-app-server/src/pairing.rs` | `PairCode` 增加 `scope` 字段与 `create_code_with_scope` |
| 后端 WS 路由复用 + Origin 校验 | `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs` | 抽出 `serve_ws_with_router_and_binding` 与 `check_same_origin` |
| 静态资源托管 + 内嵌 | `yi-agent-rs/crates/yi-agent/src/web/mod.rs`、`assets.rs`、`build.rs`、`Cargo.toml` | 替换旧配置页；实现 `--dist` 与 `embed-web-ui` 静态路由、SPA fallback、MIME、Cache-Control、防穿越 |
| CLI 入口 | `yi-agent-rs/crates/yi-agent/src/config.rs`、`main.rs` | `yi-agent web [--host] [--port] [--dist] [--open]` 启动、按 loopback 决定 Scope、打印 URL |
| 前端宿主分层 | `desktop/src/lib/platform.ts`、`useIsMobile.ts`、`transportFactory.ts` | 拆分 `isTauriRuntime()` / `isRemoteClient()` / `useIsMobile()`，写 `data-host` |
| 前端 `?pair=` 自动登录 | `desktop/src/lib/pairingUrl.ts`、`components/PairingScreen.tsx`、`App.tsx` | 启动自动兑换 `?pair=` 并清理地址栏；浏览器配对页预填同源 WS URL |
| 前端浏览器交互适配 | `desktop/src/hooks/useThreadMutations.ts`、`useComposerActions.ts`、`components/SettingsDialog.tsx`、`MainLayout.tsx`、`index.css`、`vite.config.ts` | 目录选择走 `RemoteDirPicker`、放开 LivePreview、隐藏 Tauri 专属项、加 Vite `/ws` 代理 |
| 文档与进度 | `docs/guide.md`、`docs/project-management/yi-agent-web.md`、`docs/project-management/README.md` | 更新用户文档与项目模块进度 |

---

### Task 1: 扩展 `PairingState` 支持指定 `Scope` 铸造配对码

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/pairing.rs`

**Interfaces:**
- Produces:
  - `PairCode.scope: crate::protocol::Scope`（serde 默认 `Scope::Control`）
  - `pub fn PairingState::create_code_with_scope(&self, scope: Scope) -> PairCode`
  - `PairingState::create_code(&self) -> PairCode`（保持委托给 `create_code_with_scope(Scope::Control)`）

- [ ] **Step 1: 在 `pairing.rs` 现有测试模块中新增失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/pairing.rs` 的 `#[cfg(test)] mod tests` 末尾新增 3 个测试：
1. `create_code_with_scope_admin_mints_admin_device`：调用 `state.create_code_with_scope(Scope::Admin)` 后 `redeem(&pc.code, "Web Browser")`，断言返回的 `device.scope == Scope::Admin` 且 `authenticate(&token)` 返回 `Scope::Admin`。
2. `create_code_defaults_to_control_scope`：调用 `state.create_code()` 后兑换，断言 `device.scope == Scope::Control`。
3. `legacy_pairing_json_without_scope_defaults_to_control`：往 `pairing.json` 写入不含 `"scope"` 字段的旧 JSON，加载后兑换断言 `device.scope == Scope::Control`。

```rust
#[test]
fn create_code_with_scope_admin_mints_admin_device() {
    let dir = tempfile::tempdir().unwrap();
    let state = PairingState::load(dir.path().join("devices.json")).unwrap();
    let pc = state.create_code_with_scope(Scope::Admin);
    assert_eq!(pc.scope, Scope::Admin);
    let (device, token) = state.redeem(&pc.code, "Web Browser").unwrap();
    assert_eq!(device.scope, Scope::Admin);
    assert_eq!(state.authenticate(&token).unwrap().scope, Scope::Admin);
}

#[test]
fn legacy_pairing_json_without_scope_defaults_to_control() {
    let dir = tempfile::tempdir().unwrap();
    let devices_path = dir.path().join("devices.json");
    let pairing_path = dir.path().join("pairing.json");
    let future_ms = now_ms() + 60_000;
    std::fs::write(
        &pairing_path,
        format!(r#"[{{"code":"LEGACY01","expires_at":{future_ms}}}]"#),
    )
    .unwrap();
    let state = PairingState::load(devices_path).unwrap();
    let (device, _) = state.redeem("LEGACY01", "Legacy").unwrap();
    assert_eq!(device.scope, Scope::Control);
}
```

- [ ] **Step 2: 运行测试确认编译/断言失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(create_code_with_scope_admin_mints_admin_device|legacy_pairing_json_without_scope_defaults_to_control)'`
Expected: FAIL（`create_code_with_scope` 尚不存在）

- [ ] **Step 3: 实现 `PairCode.scope` 与 `create_code_with_scope`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/pairing.rs` 中：
- 新增辅助函数 `fn default_control_scope() -> Scope { Scope::Control }`。
- 为 `PairCode` 增加字段：
  ```rust
  #[serde(default = "default_control_scope")]
  pub scope: Scope,
  ```
- 将 `create_code(&self)` 改为调用 `self.create_code_with_scope(Scope::Control)`。
- 在 `create_code_with_scope(&self, scope: Scope)` 中构造 `PairCode { code, expires_at, scope }`。
- 在 `redeem` 中使用 `entry.scope` 替代写死的 `Scope::Control` 传给 `mint`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(pairing::)'`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/pairing.rs
git commit -m "feat(app-server): support scoped pairing codes for admin/control minting"
```

---

### Task 2: 抽取 `yi-agent-app-server::ws` 可组合路由与同源 `Origin` 校验

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`

**Interfaces:**
- Consumes: Task 1 的 `PairingState`
- Produces:
  - `pub struct WsFrontendOptions { pub require_same_origin: bool }`（默认 `false`）
  - `pub fn is_same_origin(headers: &axum::http::HeaderMap) -> bool`
  - `pub async fn serve_ws_with_fallback(listener: tokio::net::TcpListener, cfg: RuntimeConfig, workspaces: Arc<WorkspaceIndex>, pairing: Arc<PairingState>, binding: Option<RuntimeSettingsBinding>, options: WsFrontendOptions, fallback: Option<axum::Router>) -> anyhow::Result<()>`

- [ ] **Step 1: 在 `ws.rs` 测试模块新增 `Origin` 校验与 fallback 路由测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs` 的 `#[cfg(test)] mod tests` 新增：
1. `same_origin_allows_missing_origin_and_matching_host_rejects_cross_origin`：验证无 `Origin` 返回 `true`、`Origin: http://127.0.0.1:7292` + `Host: 127.0.0.1:7292` 返回 `true`、`Origin: https://evil.example` + `Host: 127.0.0.1:7292` 返回 `false`、`Origin: http://127.0.0.1:9999` + `Host: 127.0.0.1:7292` 返回 `false`。
2. `ws_with_require_same_origin_rejects_cross_origin_upgrade_with_403`：起一个带 `WsFrontendOptions { require_same_origin: true }` 和简单 `GET /health -> 200` fallback 路由的测试服务，验证：
   - `GET /health` 返回 200；
   - 带跨站 `Origin: https://evil.example` 请求 `GET /ws` 返回 `403 Forbidden`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(same_origin_allows_missing_origin|ws_with_require_same_origin_rejects)'`
Expected: FAIL

- [ ] **Step 3: 实现 `is_same_origin`、`WsFrontendOptions` 与 `serve_ws_with_fallback`**

在 `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`：
- 实现 `pub fn is_same_origin(headers: &HeaderMap) -> bool`：
  - 若 `headers.get(axum::http::header::ORIGIN)` 为 `None`，返回 `true`（原生非浏览器客户端）。
  - 解析 `Origin` URL（用 `url::Url::parse`），仅允许 `scheme` 为 `"http"` 或 `"https"`。
  - 取 `headers.get(axum::http::header::HOST)` 并比较 `host[:port]`（注意省略默认端口 80/443 的等价处理，使用大小写不敏感比较）。
- 在 `attach_ws_frontend` 内部抽取 `attach_ws_frontend_with_options(..., options: WsFrontendOptions, fallback: Option<Router>)`：
  - 当 `options.require_same_origin && !is_same_origin(&headers)` 时，在升级前直接返回 `(axum::http::StatusCode::FORBIDDEN, "cross-origin websocket rejected").into_response()`。
  - 若 `fallback` 为 `Some(static_router)`，调用 `app.merge(static_router)`（或 `fallback_service`），保证 `/ws` 优先匹配，其余 HTTP 请求进入静态路由。
- 公开 `serve_ws_with_fallback`，内部复用 `serve_ws_with_binding` 的启动迁移与 `resident_watch_loop`；原 `serve_ws_with_binding` 委托给 `serve_ws_with_fallback(..., WsFrontendOptions::default(), None)`。

- [ ] **Step 4: 运行 `ws` 测试集验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ws::)'`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/ws.rs
git commit -m "feat(app-server): add same-origin check and fallback router support to ws"
```

---

### Task 3: 重写 `crates/yi-agent/src/web/` 为静态托管 + `embed-web-ui` + `yi-agent web` CLI

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent/src/web/api.rs`, `yi-agent-rs/crates/yi-agent/src/web/index.html`, `yi-agent-rs/crates/yi-agent/src/web/tests.rs`
- Create: `yi-agent-rs/crates/yi-agent/build.rs`, `yi-agent-rs/crates/yi-agent/src/web/assets.rs`
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml`, `yi-agent-rs/crates/yi-agent/src/web/mod.rs`, `yi-agent-rs/crates/yi-agent/src/config.rs`, `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes:
  - Task 1 `PairingState::create_code_with_scope`
  - Task 2 `yi_agent_app_server::ws::{WsFrontendOptions, serve_ws_with_fallback}`
- Produces:
  - CLI `yi-agent web [--host 127.0.0.1] [--port 7292] [--dist <dir>] [--open]`
  - `web::assets::AssetSource`（`Disk(PathBuf)` / `Embedded`）与 `web::assets::static_router(source: AssetSource) -> axum::Router`
  - Cargo feature `embed-web-ui`（默认关闭）

- [ ] **Step 1: 编写静态资源路由与 CLI 参数的失败测试**

在 `yi-agent-rs/crates/yi-agent/src/web/mod.rs` 的 `#[cfg(test)] mod tests` 中编写测试：
1. `disk_static_router_serves_index_assets_spa_fallback_and_blocks_traversal`：
   - 用 `tempfile::tempdir()` 创建 `index.html`、`assets/main-abc.js`。
   - 用 `tower::ServiceExt::oneshot` 请求：
     - `GET /` → 200、`text/html; charset=utf-8`、`Cache-Control: no-cache`；
     - `GET /assets/main-abc.js` → 200、`text/javascript; charset=utf-8`、`Cache-Control: public, max-age=31536000, immutable`；
     - `GET /threads/123`（无扩展名 SPA 路径）→ 200、返回 `index.html`；
     - `GET /assets/missing.js`（有扩展名缺失）→ 404；
     - `GET /../secret.txt` 与 `/%2e%2e/secret.txt` → 404 或 400，绝不返回目录外文件；
     - `GET /island.html` → 404（不暴露灵动岛页面）。
2. `startup_scope_is_admin_for_loopback_and_control_for_non_loopback`：验证 `scope_for_addr(127.0.0.1:7292) == Scope::Admin`、`scope_for_addr([::1]:7292) == Scope::Admin`、`scope_for_addr(0.0.0.0:7292) == Scope::Control`。
3. `cli_parses_web_flags_dist_and_open`：验证 `Cli::try_parse_from(["yi-agent", "web", "--host", "127.0.0.1", "--port", "8080", "--dist", "/tmp/dist", "--open"])` 解析正确。

- [ ] **Step 2: 配置 `Cargo.toml` feature 与 `build.rs`**

在 `yi-agent-rs/crates/yi-agent/Cargo.toml` 中新增：
```toml
[features]
default = []
embed-web-ui = []
```

新建 `yi-agent-rs/crates/yi-agent/build.rs`：
- 仅当 `std::env::var_os("CARGO_FEATURE_EMBED_WEB_UI").is_some()` 时扫描 `../../../desktop/dist`（相对于 `CARGO_MANIFEST_DIR`）。
- 递归收集文件，跳过 `island.html` 与 `*.map`，在 `OUT_DIR/embedded_web_ui.rs` 生成 `pub fn get(path: &str) -> Option<&'static [u8]>`（匹配相对路径，使用 `include_bytes!`）；若目录或 `index.html` 不存在，给出清晰 panic 提示“请先运行 `cd desktop && npm run build`”。
- 输出 `cargo:rerun-if-changed=../../../desktop/dist`。

- [ ] **Step 3: 实现 `web/assets.rs` 与新的 `web/mod.rs`**

删除旧的 `api.rs`、`index.html`、`tests.rs`。

新建 `yi-agent-rs/crates/yi-agent/src/web/assets.rs`：
- 定义 `AssetSource { Disk(PathBuf), Embedded }`。
- `pub fn resolve_asset_source(dist: Option<PathBuf>) -> anyhow::Result<AssetSource>`：
  - 若 `Some(dir)`：校验 `dir.join("index.html").is_file()`，否则报明确错误。
  - 若 `None`：启用 `embed-web-ui` 时返回 `AssetSource::Embedded`；未启用时返回带指引的错误（提示使用 `--dist desktop/dist` 或 `--features embed-web-ui` 编译）。
- 实现 `static_router(source: AssetSource) -> axum::Router`：
  - 清洗请求路径（去前导 `/`、拒绝空段 `..` / 反斜杠 / `island.html`）；
  - `Disk` 模式对目标路径做 `canonicalize()` 并校验 `starts_with(&canonical_root)` 防符号链接穿越；
  - MIME 映射函数 `content_type_for(path: &str) -> &'static str`；
  - `Cache-Control` 策略：`assets/*` 返回 `public, max-age=31536000, immutable`，其余（含 `index.html`）返回 `no-cache`；
  - SPA fallback：未命中且最后一段不含 `.` 时返回 `index.html`，否则 404。

更新 `yi-agent-rs/crates/yi-agent/src/web/mod.rs`：
- `pub fn scope_for_addr(addr: std::net::SocketAddr) -> Scope`：回环返回 `Scope::Admin`，非回环返回 `Scope::Control`。
- `pub async fn serve(opts: WebServeOptions) -> anyhow::Result<()>`：
  1. 解析 `AssetSource`（失败立即返回，不绑端口）。
  2. 绑定 `TcpListener::bind((host, port))`，读取实际 `local_addr`。
  3. 组装 `WorkspaceIndex`、共享 `~/.yi-agent/devices.json` 的 `PairingState`、`RuntimeConfig` 与 `RuntimeSettingsBinding`（与 `main.rs::run_app_server` 复用同一套初始化）。
  4. 调用 `pairing.create_code_with_scope(scope_for_addr(local_addr))` 铸造一次性配对码。
  5. 打印启动横幅、首次登录 URL（`http://<display_host>:<port>/?pair=<code>`）和常规 URL（若非回环加印安全提示；`0.0.0.0` 时打印本机访问提示 `http://127.0.0.1:<port>/?pair=<code>`）。
  6. 若 `opts.open` 为 true，异步尝试拉起系统浏览器（macOS `open`、Linux `xdg-open`、Windows `cmd /C start`），失败仅 `tracing::warn!`。
  7. 调用 `serve_ws_with_fallback(listener, cfg, workspaces, pairing, binding, WsFrontendOptions { require_same_origin: true }, Some(static_router(source))).await`。

- [ ] **Step 4: 更新 `config.rs` 与 `main.rs`**

- `yi-agent-rs/crates/yi-agent/src/config.rs`：为 `Command::Web` 增加 `#[arg(long)] dist: Option<PathBuf>` 与 `#[arg(long, default_value_t = false)] open: bool`，更新文档注释为 `Start browser Web UI`。
- `yi-agent-rs/crates/yi-agent/src/main.rs`：将 `Command::Web` 分支改为调用新的 `web::serve`。

- [ ] **Step 5: 运行 `yi-agent` 测试验证通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(web::)'`
Expected: PASS

- [ ] **Step 6: 提交**

```bash
git add yi-agent-rs/crates/yi-agent/
git commit -m "feat(cli): replace yi-agent web with full browser Web UI server"
```

---

### Task 4: 前端拆分 `isTauriRuntime()` / `isRemoteClient()` / `useIsMobile()` 与 `data-host`

**Files:**
- Modify: `desktop/src/lib/platform.ts`, `desktop/src/lib/useIsMobile.ts`, `desktop/src/transportFactory.ts`, `desktop/src/index.css`, `desktop/src/main.tsx`
- Test: `desktop/src/lib/platform.test.ts`, `desktop/src/lib/useIsMobile.test.ts`, `desktop/src/transportFactory.test.ts`

**Interfaces:**
- Produces:
  - `export function isTauriRuntime(win?: { __TAURI_INTERNALS__?: unknown }): boolean`
  - `export function isRemoteClient(storage?: StorageLike, tauri?: boolean): boolean`
  - `export function applyHostDataset(doc?: Document, tauri?: boolean): "tauri" | "web"`
  - `export function detectMobile(onIos: boolean, narrowViewport: boolean): boolean`

- [ ] **Step 1: 为新的平台与移动端判定编写失败单测**

- 在 `desktop/src/lib/platform.test.ts` 新增：
  - `isTauriRuntime`：有 `__TAURI_INTERNALS__` 返回 `true`，无则返回 `false`。
  - `isRemoteClient`：非 Tauri 且无 `localStorage` 配置时仍返回 `true`；Tauri 且无配置返回 `false`；Tauri 且有配置返回 `true`。
  - `applyHostDataset`：非 Tauri 写入 `data-host="web"`，Tauri 写入 `data-host="tauri"`。
- 在 `desktop/src/lib/useIsMobile.test.ts` 更新/新增：
  - `detectMobile(false, false)` → `false`（桌面浏览器宽屏不进手机布局）；
  - `detectMobile(false, true)` → `true`（窄屏进入抽屉布局）；
  - `detectMobile(true, false)` → `true`（iOS 始终手机布局）。
- 在 `desktop/src/transportFactory.test.ts` 新增：
  - 非 Tauri 且无 `RemoteConfig` 时抛出明确错误，不调用 `tauriTransport`。

- [ ] **Step 2: 运行 Vitest 确认失败**

Run: `cd desktop && npx vitest run src/lib/platform.test.ts src/lib/useIsMobile.test.ts src/transportFactory.test.ts`
Expected: FAIL

- [ ] **Step 3: 实现平台分层、响应式 `useIsMobile` 与 CSS 适配**

- `desktop/src/lib/platform.ts`：
  - 新增 `isTauriRuntime(win = globalThis.window)`：检查 `Boolean(win && "__TAURI_INTERNALS__" in win && win.__TAURI_INTERNALS__ !== undefined)`。
  - 更新 `isRemoteClient(storage = defaultStorage(), tauri = isTauriRuntime())`：`return !tauri || storedRemoteConfig(storage) !== null;`。
  - 新增 `applyHostDataset(doc = document, tauri = isTauriRuntime())`：写入 `doc.documentElement.dataset.host = tauri ? "tauri" : "web"`。
- `desktop/src/main.tsx`：挂载前调用 `applyHostDataset()`。
- `desktop/src/lib/useIsMobile.ts`：
  - 将 `detectMobile(onIos: boolean, narrowViewport: boolean)` 改为 `return onIos || narrowViewport;`。
  - 在 `useIsMobile()` 中用 `window.matchMedia?.("(max-width: 767px)")` 初始化并监听 `change` 事件，同步更新 `document.documentElement.dataset.mobile`；仅当 `isIos()` 时调用 `lockZoom(document)`（不锁桌面浏览器缩放）。
- `desktop/src/transportFactory.ts`：
  - 当 `!config && !isTauriRuntime()` 时抛出 `new Error("no remote configuration in browser runtime; pair first")`。
- `desktop/src/index.css`：
  - 新增 `[data-host="web"]` 样式规则，移除 macOS 交通灯留白与自绘拖拽标题栏占位。

- [ ] **Step 4: 运行 Vitest 验证通过**

Run: `cd desktop && npx vitest run src/lib/platform.test.ts src/lib/useIsMobile.test.ts src/transportFactory.test.ts`
Expected: PASS

- [ ] **Step 5: 检查现有受影响测试是否全部通过**

Run: `cd desktop && npm test`
Expected: 若有旧测试断言“Tauri 下未注入 `__TAURI_INTERNALS__` 默认不是 remote”，按新契约在对应测试里显式模拟桌面宿主或补齐测试夹具，直到 `npm test` 全绿。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/
git commit -m "feat(desktop): separate isTauriRuntime from isMobile layout detection"
```

---

### Task 5: 前端实现 URL `?pair=` 自动兑换与浏览器配对页入口

**Files:**
- Create: `desktop/src/lib/pairingUrl.ts`, `desktop/src/lib/pairingUrl.test.ts`
- Modify: `desktop/src/components/PairingScreen.tsx`, `desktop/src/App.tsx`
- Test: `desktop/src/components/PairingScreen.test.tsx`

**Interfaces:**
- Consumes: Task 4 `isTauriRuntime()`、既有 `redeemPairCode` / `saveRemoteConfig` / `storedRemoteConfig`
- Produces:
  - `export function sameOriginWsUrl(loc?: Pick<Location, "protocol" | "host">): string`
  - `export function consumePairCodeFromUrl(deps?: ConsumePairDeps): Promise<ConsumePairResult>`
  - `needsPairing(onIos: boolean, storage?: StorageLike, tauri?: boolean): boolean`

- [ ] **Step 1: 编写 `pairingUrl.test.ts` 与 `PairingScreen.test.tsx` 失败测试**

创建 `desktop/src/lib/pairingUrl.test.ts`：
1. `sameOriginWsUrl`：`http:` → `ws://host/ws`，`https:` → `wss://host/ws`。
2. `consumePairCodeFromUrl` 无 `?pair=` 时直接返回 `{ status: "none" }`，不触发兑换。
3. `consumePairCodeFromUrl` 有 `?pair=ABC123` 时：
   - 调用注入的 `redeem("ws://127.0.0.1:7292/ws", "ABC123", ...)`；
   - 成功后写入 `saveRemoteConfig`，调用 `replaceState` 仅移除 `pair` 参数并保留其余 query 与 hash，返回 `{ status: "paired" }`；
   - 失败（如 4401）时依然移除地址栏中的 `pair` 参数，返回 `{ status: "failed", message }`。

在 `desktop/src/components/PairingScreen.test.tsx` 新增：
- `needsPairing(false, emptyStorage, false)` 返回 `true`（桌面浏览器无配置时进配对页）；
- `needsPairing(false, emptyStorage, true)` 返回 `false`（Tauri 桌面不进配对页）；
- 非 Tauri 浏览器打开 `PairingScreen` 未传 `initialUrl` 时，输入框默认预填 `sameOriginWsUrl()`。

- [ ] **Step 2: 运行 Vitest 确认失败**

Run: `cd desktop && npx vitest run src/lib/pairingUrl.test.ts src/components/PairingScreen.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实现 `pairingUrl.ts` 并接入 `PairingScreen.tsx` 与 `App.tsx`**

- 新建 `desktop/src/lib/pairingUrl.ts`：
  - 实现 `sameOriginWsUrl`、`inferWebDeviceName(ua)`（iPad/iPhone 沿用既有，普通桌面浏览器返回 `"Web Browser"`）、`consumePairCodeFromUrl`。
- 修改 `desktop/src/components/PairingScreen.tsx`：
  - `needsPairing(onIos: boolean, storage = defaultStorage(), tauri = isTauriRuntime())` 改为 `(!tauri || onIos) && storedRemoteConfig(storage) === null`。
  - 当 `!isTauriRuntime()` 且未传 `initialUrl` 时，默认 `url` 状态取 `sameOriginWsUrl()`。
- 修改 `desktop/src/App.tsx`：
  - 在非 Tauri 环境首启时（先于连接 effect 与 `needsPairing` 渲染）执行 `consumePairCodeFromUrl()`：
    - 兑换进行中显示简洁的“正在连接本地服务…”加载态（避免闪现配对表单）；
    - 成功后 bump `pairingVersion` 触发常规 WS 连接；
    - 失败时若已有 `storedRemoteConfig()` 则继续连接，否则进入 `PairingScreen` 并通过 `notice` 提示配对码已失效。

- [ ] **Step 4: 运行 Vitest 验证通过**

Run: `cd desktop && npx vitest run src/lib/pairingUrl.test.ts src/components/PairingScreen.test.tsx src/App.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/pairingUrl.ts desktop/src/lib/pairingUrl.test.ts desktop/src/components/PairingScreen.tsx desktop/src/components/PairingScreen.test.tsx desktop/src/App.tsx
git commit -m "feat(desktop): auto-redeem ?pair= URL token and support browser pairing"
```

---

### Task 6: 适配浏览器交互（目录选择、LivePreview、Settings、Vite `/ws` 代理）

**Files:**
- Modify: `desktop/src/hooks/useThreadMutations.ts`, `desktop/src/hooks/useComposerActions.ts`, `desktop/src/App.tsx`, `desktop/src/components/SettingsDialog.tsx`, `desktop/src/components/MainLayout.tsx`, `desktop/vite.config.ts`
- Test: `desktop/src/hooks/useThreadMutations.test.ts`（或现有对应测试文件）

**Interfaces:**
- Consumes: Task 4 `isTauriRuntime()`、`useIsMobile()`

- [ ] **Step 1: 为目录选择与设置页可见性编写失败测试**

- 在 `useThreadMutations` 测试中新增用例：当 `!isTauriRuntime()`（且 `activeSlot === LOCAL_SLOT`）调用 `onBrowse()` 时，调用 `setRemotePickerOpen(true)`，不调用 `@tauri-apps/plugin-dialog`。
- 在 `SettingsDialog` 测试中新增用例：当 `isTauriRuntime() === false` 且 `isMobile === false` 时，`remote` tab 不显示，但 `models`、`mcp`、`runtime`、`kanban` tab 全部可见。

- [ ] **Step 2: 运行 Vitest 确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx`
Expected: FAIL

- [ ] **Step 3: 实施浏览器交互适配**

- `desktop/src/hooks/useThreadMutations.ts`：
  - `onBrowse`：将判断条件改为 `if (!isTauriRuntime() || !usesLocalPaths(activeSlotRef.current)) { setRemotePickerOpen(true); return; }`。
  - `linkFolder`：非 Tauri 下同样改由 `RemoteDirPicker` 回调完成关联（或复用同一 picker 模式），避免调用 `plugin-dialog.open`。
- `desktop/src/hooks/useComposerActions.ts`：
  - `pickAttachments`：`!isTauriRuntime() || isRemoteClient()` 一律走 `pickImagesOnRemote`，杜绝未捕获的 `plugin-dialog` reject。
- `desktop/src/App.tsx`：
  - `effectiveLivePreviewEnabled` 改为 `livePreviewEnabled && !isMobile && activeSlot === LOCAL_SLOT`（桌面浏览器开放 LivePreview）。
- `desktop/src/components/SettingsDialog.tsx` 与 `MainLayout.tsx`：
  - `remote` tab 与 `dynamicIslandEnabled`、`saveRelayUrl` 按 `isTauriRuntime()` 门控，而不是按 `isMobile` 门控。
- `desktop/vite.config.ts`：
  - 在 `server` 中添加 `proxy: { "/ws": { target: "http://127.0.0.1:7292", ws: true } }`。

- [ ] **Step 4: 运行全量前端测试与构建**

Run: `cd desktop && npm test && npm run build`
Expected: 全部测试 PASS，且 `desktop/dist/index.html` 与 `assets/` 构建成功。

- [ ] **Step 5: 提交**

```bash
git add desktop/
git commit -m "feat(desktop): enable RemoteDirPicker, LivePreview, and Vite proxy in browser mode"
```

---

### Task 7: 端到端集成验证、文档与项目进度同步

**Files:**
- Modify: `docs/guide.md`, `docs/project-management/yi-agent-web.md`, `docs/project-management/README.md`

- [ ] **Step 1: 验证 `embed-web-ui` 特性编译**

Run: `cd desktop && npm run build && cd ../yi-agent-rs && cargo check -p yi-agent --features embed-web-ui`
Expected: 编译通过，零 warning/error。

- [ ] **Step 2: 端到端联调测试（`yi-agent web --dist`）**

编写或运行端到端验证：启动 `yi-agent web --port 0 --dist ../desktop/dist`，校验：
1. `GET /` 返回 200 且包含 React 根节点；
2. 用打印的 `?pair=` 兑换获得 `Scope::Admin` token；
3. 用该 token 带同源 `Origin` 连接 `/ws` 并成功调用 `initialize` 与 `fs/listDir`；
4. 用跨站 `Origin` 连接 `/ws` 返回 403。

- [ ] **Step 3: 更新文档与项目进度**

- `docs/guide.md`：更新 `yi-agent web` 使用说明（含 `--host`、`--port`、`--dist`、`--open`、首次打开 `?pair=` URL 自动登录说明）。
- `docs/project-management/yi-agent-web.md`：更新模块说明、范围边界与新完成项（附可验证命令判据）。
- `docs/project-management/README.md`：同步更新计数。

- [ ] **Step 4: 跑全量 CI 与格式检查**

Run:
```bash
cd desktop && npm test && npm run build
cd ../yi-agent-rs && cargo fmt --all && just ci
```
Expected: 全部全绿通过。

- [ ] **Step 5: 提交**

```bash
git add docs/
git commit -m "docs: update guide and progress for browser Web UI"
```
