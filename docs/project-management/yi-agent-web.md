# yi-agent-web

> **2026-12-13 已并入 `yi-agent/src/web/`，独立 crate `yi-agent-web` 已删除。**
> **2026-12-22 旧的 `settings.json` 配置页实现（`web/api.rs`、`web/index.html`、
> `web/tests.rs`）已整体移除**，改为在单端口同源托管桌面端同一套前端产物的
> 完整浏览器 Web UI。设计见
> [spec](../superpowers/specs/2026-12-22-browser-web-ui-design.md) · [plan](../superpowers/plans/2026-12-22-browser-web-ui.md)。

## 模块说明

`yi-agent web` 在单端口同源托管浏览器 Web UI 静态资源与 `/ws` JSON-RPC 服务：
静态资源来自 `--dist <dir>` 或编译期 `embed-web-ui` 内嵌产物（`crates/yi-agent/src/web/assets.rs`），
后端传输复用 `yi-agent-app-server::ws::serve_ws`（与
`app-server --listen ws://...` 同一套 ws 主循环、会话与配置），启动时按实际监听地址
铸造一次性配对码并打印带 `?pair=` 的首次打开地址。浏览器端复用 `desktop/` 的同一份
React 源码，按 `isTauriRuntime()` / `isRemoteClient()` / `useIsMobile()` 区分宿主与布局。

## 范围边界

**做什么：**
- `yi-agent web [--host 127.0.0.1] [--port 7292] [--dist <dir>] [--open]` 启动服务
- 同端口托管前端静态资源（MIME、`Cache-Control`、SPA fallback、防目录穿越/符号链接逃逸）
- 启动时铸造一次性配对码：回环地址 `Scope::Admin`，非回环地址降级 `Scope::Control` 并打印安全提醒
- `/ws` 握手同源 `Origin` 校验（缺 `Origin` 放行、同源放行、跨站返回 403）
- 浏览器端 `?pair=` 自动兑换、配对页入口、目录选择 / LivePreview / Settings 的宿主适配
- `embed-web-ui` 编译期内嵌前端产物，供 npm / Homebrew 单二进制开箱即用

**不做什么：**
- 不做独立账号体系（仍以设备 token + scope 为权限单位，与手机端共用 `devices.json`）
- 不暴露 `island.html` 与 sourcemap（`build.rs` 与静态清洗均排除）
- 不改 `yi-agent app-server --listen ws://...` 既有独立 WS 入口的默认行为（默认仍不校验 `Origin`）
- 不新建独立前端工程（复用 `desktop/` 单一源码，Vite 开发代理 `/ws` 到本机 `7292`）
- 不终止 HTTPS（TLS 由反向代理负责）
- 不再提供旧的 `/api/config` 配置页（运行参数与模型统一在 Web UI 的「设置」里编辑同一份 `settings.json` / `models.json`）

## Features

- [x] `yi-agent web` CLI 与启动横幅 — `crates/yi-agent/src/config.rs::Command::Web`（`--host` 默认 `127.0.0.1`、`--port` 默认 `7292`、`--dist`、`--open`），`crates/yi-agent/src/web/mod.rs::serve` / `print_banner` / `banner_urls` 打印首次打开 `?pair=` 地址与常规地址
  - 判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(web::tests::cli_parses_web_flags_dist_and_open)'`
- [x] 单端口同源 `/ws` + 静态 fallback + 同源 `Origin` 校验 — `yi-agent-app-server/src/ws.rs::serve_ws`（`WsServerConfig { options: WsFrontendOptions { require_same_origin: true }, fallback, .. }`，2026-12-28 由 `serve_ws_with_fallback` 改名收口） / `is_same_origin`；`yi-agent web` 用 `Some(assets::static_router(source))` 挂 fallback
  - 判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(ws::)'`（21 passed，含 `ws::tests::same_origin_allows_missing_origin_and_matching_host_rejects_cross_origin` 与 `ws::tests::ws_with_require_same_origin_rejects_cross_origin_upgrade_with_403`）
- [x] 静态资源托管（`--dist` 与内嵌同构）— `crates/yi-agent/src/web/assets.rs::resolve_asset_source` / `static_router` / `serve_static`：按扩展名返回 MIME，`index.html`/SPA fallback 为 `no-cache`，`/assets/*` 为 `public, max-age=31536000, immutable`；拒绝 `..`/百分号编码穿越/符号链接逃逸与 `island.html`
  - 判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(web::tests::disk_static_router_serves_index_assets_spa_fallback_and_blocks_traversal)'`
- [x] `embed-web-ui` 编译期内嵌与构建解耦 — `crates/yi-agent/Cargo.toml` 新增默认关闭的 `embed-web-ui` feature；`crates/yi-agent/build.rs::embed_web_ui` 扫描 `desktop/dist`（排除 `island.html` 与 `*.map`）生成 `include_bytes!` 映射表；`desktop/dist` 缺失时生成空桩并只打 `cargo:warning`，不阻塞 `--all-features` 门禁与 `just ci`；运行时 `resolve_asset_source` 给出 `--dist` / 重新构建指引
  - 判据：`cd desktop && npm run build && cd ../yi-agent-rs && cargo check -p yi-agent --features embed-web-ui`（exit 0）；`cargo check -p yi-agent`（默认特性，exit 0）
- [x] 按监听地址决定启动配对码 scope 并告警 — `crates/yi-agent/src/web/mod.rs::scope_for_addr`（回环 → `Scope::Admin`，非回环 → `Scope::Control`），`serve` 调 `PairingState::create_code_with_scope`；非回环地址在横幅打印安全提示
  - 判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(web::tests::startup_scope_is_admin_for_loopback_and_control_for_non_loopback)'`
- [x] `PairingState` 配对码支持指定 scope 且兼容旧盘 — `yi-agent-app-server/src/pairing.rs` 的 `PairCode.scope`（`#[serde(default = "default_control_scope")]`）、`create_code_with_scope`；`create_code()` 仍默认 `Control`
  - 判据：`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(pairing::)'`（15 passed，含 `pairing::tests::create_code_with_scope_admin_mints_admin_device`、`pairing::tests::create_code_defaults_to_control_scope`、`pairing::tests::legacy_pairing_json_without_scope_defaults_to_control`）
- [x] 前端宿主分层与窄屏布局解耦 — `desktop/src/lib/platform.ts` 的 `isTauriRuntime` / `isRemoteClient` / `applyHostDataset`（写 `data-host="web"|"tauri"`），`desktop/src/lib/useIsMobile.ts` 的 `detectMobile` / `useIsMobile`（仅按 iOS 或 `<768px` 视口判定）
  - 判据：`cd desktop && npx vitest run src/lib/platform.test.ts src/lib/useIsMobile.test.ts`
- [x] URL `?pair=` 自动兑换与浏览器配对页 — `desktop/src/lib/pairingUrl.ts`（`consumePairCodeFromUrl` / `sameOriginWsUrl` / `inferWebDeviceName`）、`desktop/src/App.tsx` 启动引导（成功保存 token 并 `history.replaceState` 清掉 `?pair=`；失败清地址栏并保留已存配置或落到 `PairingScreen`）、`desktop/src/components/PairingScreen.tsx` 在非 Tauri 浏览器下 `needsPairing` 为真且预填同源 WS 地址
  - 判据：`cd desktop && npx vitest run src/lib/pairingUrl.test.ts src/components/PairingScreen.test.tsx src/App.browserPairing.test.tsx src/lib/platform.test.ts src/lib/useIsMobile.test.ts`（5 文件共 94 passed）
- [x] 浏览器交互适配 — 目录选择在非 Tauri 宿主改走 `RemoteDirPicker`（`desktop/src/hooks/useThreadMutations.ts`），LivePreview 按 `isMobile` 而非 `isRemoteClient` 开关，`SettingsDialog` 的「远程访问」Tab 仅在 Tauri 宿主显示，灵动岛 `island_report` 在纯浏览器宿主不上报，`desktop/vite.config.ts` 将开发期 `/ws` 代理到 `127.0.0.1:7292`
  - 判据：`cd desktop && npx vitest run src/hooks/useThreadMutations.test.tsx src/components/SettingsDialog.test.tsx src/hooks/useDynamicIsland.test.tsx`
- [x] 发布流水线构建前端并启用内嵌 — `yi-agent-rs/justfile` 新增 `web-ui-dist`，`build-target` 依赖它并带 `--features yi-agent/embed-web-ui`；`.github/workflows/release.yml` 提前 `setup-node` 并在 Windows 构建前执行 `npm ci && npm run build` 后带 `--features embed-web-ui` 编译；`yi-agent-rs/scripts/check-release-targets.sh` 对齐同一编译命令
  - 判据：`grep -n 'embed-web-ui' yi-agent-rs/justfile yi-agent-rs/scripts/check-release-targets.sh .github/workflows/release.yml`
- [x] 端到端验证（`yi-agent web --port 0 --dist desktop/dist`，隔离 `YI_AGENT_HOME`）— `GET /` 200（`text/html; charset=utf-8`、`Cache-Control: no-cache`、含 `<div id="root"`），`GET /assets/<hash>.js` 200 且 `public, max-age=31536000, immutable`；`?pair=` 兑换收到 `pair/redeemed` 且 `scope: "admin"`；带 token 同源 `Origin` 握手后 `initialize` 与 `fs/listDir` 成功返回目录；跨站 `Origin`（`http://evil.example`）升级返回 403；缺 `Origin` 升级不被 403（无 token 以 4401 关闭）
  - 判据：记录与命令见 `.superpowers/sdd/2026-12-22-browser-web-ui/task-7-report.md`；复现入口 `YI_AGENT_HOME=$(mktemp -d) yi-agent-rs/target/debug/yi-agent web --port 0 --dist desktop/dist`

**验证命令：** `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(/web::/)'`（3 passed）、`cargo nextest run --all-features -p yi-agent-app-server -E 'test(ws::)'`（21 passed）、`cargo nextest run --all-features -p yi-agent-app-server -E 'test(pairing::)'`（15 passed）；`cd desktop && npx vitest run src/lib/pairingUrl.test.ts src/components/PairingScreen.test.tsx src/App.browserPairing.test.tsx src/lib/platform.test.ts src/lib/useIsMobile.test.ts`（94 passed）

## Windows 全仓审计缺陷修复：显式 workdir 不再泄露 verbatim 前缀（spec 2026-12-27-windows-audit-bugfixes-design M7 Task 10）

设计见 [Windows 全仓审计缺陷修复设计](../superpowers/specs/2026-12-27-windows-audit-bugfixes-design.md) M7，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-audit-bugfixes.md) Task 10。

- [x] **显式 workdir 不再泄露 `\\?\` 前缀** — `yi-agent/src/web/mod.rs:98` 的 `register_explicit_workdir` 改用 `yi_agent_paths::canonicalize_clean(dir)`（`:108`；测试内 `:504`/`:516` 同样），避免 verbatim 路径写进 `workspaces.json` 与浏览器 UI。判据：`cargo test -p yi-agent --bin yi-agent web::`（`register_explicit_workdir_adds_and_promotes_canonical_path_only_when_specified` `:495`）
