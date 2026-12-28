# 第二批 Overdesign 清理（子课题 B：后台服务与存储层收敛）实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 完成后台服务与存储层 4 项结构性收敛：7 份同构 `*_gate.rs` 合并为 `feature_gates.rs`；3 份生产启动装配与 `ws`/`scoped` 多层转发收口；`yi-agent-store` 新增 v22 迁移清理 11 张零生产读写表并删 `root_owners` 死方法；`yi-agent-tools` 收敛 WebSearch 多引擎空壳并保持磁盘与 RPC 100% 向后兼容。

**Architecture:** 保留 `yi-agent-power` 为独立 crate；严禁修改或压平 `yi-agent-store` 历史 v1~v21 迁移；严禁让测试接缝（`serve_stdio`/`serve_ws_body`）触发启动期迁移或 `spawn_resident_watch_loop`。按 crate 边界拆分为 5 个独立可验证 Task 逐步推进。

**Tech Stack:** Rust workspace (`yi-agent-rs/`), SQLite (`rusqlite`), `just`, `cargo nextest`, `cargo fmt`, `cargo clippy`.

**Spec:** `docs/superpowers/specs/2026-12-28-batch2-backend-storage-convergence-design.md`

---

### Task 1: `yi-agent-store` 新增 v22 迁移清理 11 张零生产读写表并删除 `root_owners` 死方法

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/helpers.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `docs/project-management/yi-agent-store.md`

- [ ] **Step 1: 升级 `LATEST_SCHEMA_VERSION` 并在 `helpers.rs::migrate()` 末尾新增 v22 分支**
  - 在 `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs:56` 将 `LATEST_SCHEMA_VERSION` 从 `21` 改为 `22`。
  - **完整保留** `helpers.rs` 中 `current_version < 1` 到 `current_version < 21` 的所有分支不做修改。
  - 在 `helpers.rs::migrate()` 末尾新增 `if current_version < 22` 事务块，依次执行 `DROP TABLE IF EXISTS` 清理全部 11 张零生产读写表（先删子表再删父表，兼容 `PRAGMA foreign_keys = ON`）：
    - `foreground_frozen_executions`
    - `foreground_freeze`
    - `foreground_stop_evidence`
    - `foreground_recovery_operations`
    - `foreground_root_state`
    - `session_host_executions`
    - `session_binding_operations`
    - `root_owners`
    - `reviews`
    - `contract_amendments`
    - `contracts`
  - 在同一事务中执行 `INSERT INTO schema_migrations (version) VALUES (22);`。
  - **注意**：不要删除 `session_migration_errors`（v19 回填使用）。

- [ ] **Step 2: 删除 `root_owners` 的 3 个零调用 pub 方法**
  - 在 `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs:1741-1793` 删除 `record_root_owner`、`mark_root_exited`、`root_owner`（先用 `grep` 确认全仓无调用点）。

- [ ] **Step 3: 适配旧表断言测试并新增 v22 迁移回归测试**
  - 检查并更新 `repository/mod.rs`（`:1586-1600`、`:1620-1637` 等）和 `tests/runtime_ipc.rs:628-629` 中断言上述 11 张空表存在于最新版本库的测试。
  - 新增测试：从 v21（及旧版 v1/v6/v10）库升级至 v22 后，断言 `schema_version == 22`，上述 11 张表均已从 `sqlite_master` 移除，且现役生产表（`sessions`、`tasks`、`session_containers` 等）与数据完好无损。
  - 更新 `docs/project-management/yi-agent-store.md` 中关于保留空表与 schema 单调的过时记录。

- [ ] **Step 4: 运行 `yi-agent-store` 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-store`
  - Expected: 全部测试通过（含所有旧库升级测试与新增 v22 测试）。

- [ ] **Step 5: 提交 Task 1**
  - Run: `git add -A && git commit -m "refactor(store): add v22 migration to drop 11 unused tables and prune root_owners APIs"`

---

### Task 2: `yi-agent-tools` & `app-server` 收敛 WebSearch 多引擎空壳（保持磁盘与 RPC 向后兼容）

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/provider.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/bocha.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/unconfigured.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/search.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/web/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/migrate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/websearch.rs`

- [ ] **Step 1: 移除 `WebSearchProvider::name()`**
  - 在 `yi-agent-tools/src/web/provider.rs` 删除 `fn name(&self) -> &str;`（保留 `async fn search`）。
  - 删除 `bocha.rs`、`unconfigured.rs`、`search.rs`（测试 mock）中对应的 `fn name` 实现与仅测 `.name()` 的断言。

- [ ] **Step 2: 简化 `web/config.rs` 内部结构并保持磁盘 JSON 100% 兼容**
  - 将 `WebSearchConfig` 内部结构收敛为 `{ pub enabled: bool, pub bocha: EngineConfig }`（移除 `active_engine: String` 与 `engines: BTreeMap<String, EngineConfig>` 的伪多引擎表示）。
  - 通过内部 serde 线格式结构体保留与既有 `~/.yi-agent/websearch.json` 的完全兼容：
    - 读取时接受 `{ enabled, active_engine?, engines: { bocha: { ... } } }`（缺失字段走默认，忽略未知引擎名与多余字段）；
    - 写回时仍输出 `{ enabled, active_engine: "bocha", engines: { bocha: { api_key, base_url, count, freshness } } }`。
  - 保留 `Freshness` 五档枚举及 `as_bocha_str()` 不变。
  - 更新 `yi-agent-tools/src/lib.rs` 的 `register_web_search_from` 直接读 `cfg.bocha`；更新 `yi-agent-runtime/src/migrate.rs` 中读写 `cfg.bocha` 的迁移路径。

- [ ] **Step 3: 简化 `app-server/src/rpc/websearch.rs`**
  - `websearch/get` 继续返回完全一致的 JSON 形状（含 `active_engine: "bocha"` 与 `engines: { bocha: { ... } }`），零破坏桌面端 `desktop/src/lib/websearch.ts`。
  - `websearch/set` 移除无发送方的 `active_engine` 切换分支与多引擎 map 合并循环，直接从 `params.engines.bocha` 更新 `cfg.bocha`。
  - 确保 `websearch/test` 保持原行为不变。

- [ ] **Step 4: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-runtime && just test-crate yi-agent-app-server`
  - Expected: 全部测试通过（含 `web/config.rs` 兼容读取测试、`migrate.rs` 迁移测试与 `rpc/websearch.rs` 测试）。

- [ ] **Step 5: 提交 Task 2**
  - Run: `git add -A && git commit -m "refactor(tools): simplify single-engine bocha websearch config while preserving wire compat"`

---

### Task 3: `app-server` 7 份功能开关收敛为 1 份 `feature_gates.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/lead_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/peer_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/persistent_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/side_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/preview_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/ces_demo_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs` 及所有调用 `*_gate` 的文件（用 `grep` 列出全量）

- [ ] **Step 1: 创建统一的 `feature_gates.rs`**
  - 定义共享原语：`pub type FeatureGate = Arc<dyn Fn() -> bool + Send + Sync>;`、`flag_gate(flag: &'static str)`、`resolve_flag_from_store(flags_path, flag, build_kind)`、`constant(enabled)`、`always_on()`、`is_enabled(gate: Option<&FeatureGate>)`。
  - 定义 flag 常量：`LEAD_AGENT_FLAG`、`SESSION_MESSAGING_FLAG`、`PERSISTENT_MODE_FLAG`、`KANBAN_FLAG`、`SIDE_CONVERSATION_FLAG`。
  - 收口进程级运行期开关：`live_preview`（`set_live_preview_enabled`、`is_process_live_preview_enabled`、`live_preview_gate()`、`LIVE_PREVIEW_GATE_TEST_LOCK`）与 `ces_demo`（重导出 `yi_agent_runtime::ces_demo_gate::*`、`CES_DEMO_GATE_TEST_LOCK`、`CesDemoGateGuard`）。
  - 迁移并合并 7 个文件中的全部回归测试（失败关闭、运行时翻转、flag 名与注册表对齐、`kanban`/`side` 不在实验注册表内、`live_preview` 读写与复位）。

- [ ] **Step 2: 替换全仓调用点并删除 7 个旧文件**
  - 在 `yi-agent-app-server/src/lib.rs` 替换 7 个 `pub mod *_gate;` 为 `pub mod feature_gates;`。
  - 全仓 `grep` 搜索 `(lead|peer|persistent|kanban|side|preview|ces_demo)_gate` 与 `(Lead|PeerMessaging|Persistent|Kanban|Side|Preview)Gate`，全部切换为 `feature_gates::*` 与 `FeatureGate`。
  - 删除 7 个旧 `*_gate.rs` 文件。

- [ ] **Step 3: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent`
  - Expected: 全部测试通过，无编译警告。

- [ ] **Step 4: 提交 Task 3**
  - Run: `git add -A && git commit -m "refactor(app-server): consolidate 7 feature gate modules into feature_gates"`

---

### Task 4: `app-server` 3 份启动装配与 `ws`/`scoped` 多层转发收口

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/**` 及引用旧 `serve_ws_*` / `run_with_binding` / `serve_stdio_with_relay_and_binding` 的测试文件

- [ ] **Step 1: 抽出统一的 `run_production_startup` 与 `build_production_runtime`**
  - 在 `server/transport/mod.rs`（或新建 `server/startup.rs`）中抽出：
    - `pub(crate) fn run_production_startup(resident_dir: &Path)`：统一执行 4 项启动期幂等工作（`migrate_legacy_model_keys_on_startup`、`migrate_legacy_resident_requests_on_startup`、`cleanup_legacy_watchman_on_startup`、`spawn_resident_watch_loop`）。
    - `pub(crate) fn build_production_runtime(cfg: &RuntimeConfig, binding: Option<RuntimeSettingsBinding>, resident_dir: PathBuf) -> ProductionRuntime`：统一初始化 `ThemeHandle`、加载 3 个设置闸门、创建 `CatalogWatcher`、构造 `RuntimeAttachments` 与 `production_factory_with_binding`。
  - 确认测试接缝（`serve_stdio` / `serve_scoped` / `serve_ws_body`）绝不调用 `run_production_startup`。

- [ ] **Step 2: 压平 `ws.rs` 6 层转发与 `scoped.rs` 冗余重载**
  - 在 `ws.rs` 新增 `#[derive(Default)] pub struct WsServerConfig { pub binding: Option<RuntimeSettingsBinding>, pub options: WsFrontendOptions, pub fallback: Option<axum::Router> }`。
  - 将 `ws.rs` 生产入口收敛为单一 `pub async fn serve_ws(listener, cfg, workspaces, pairing, config: WsServerConfig)`，测试接缝收敛为单一 `pub(crate) async fn serve_ws_body(listener, cfg, workspaces, pairing, config: WsServerConfig)`；删除 `serve_ws_with_binding`、`serve_ws_with_fallback`、`serve_ws_body_inner`、`serve_ws_body_with_options`。
  - 在 `scoped.rs` 将 `run` + `run_with_binding` 收口为单一 `pub async fn run(..., binding: Option<RuntimeSettingsBinding>)`，将 `serve_stdio_with_relay` + `serve_stdio_with_relay_and_binding` 收口为单一 `pub async fn serve_stdio_with_relay(..., binding: Option<RuntimeSettingsBinding>)`，两者内部均调用 `run_production_startup` 与 `build_production_runtime`。
  - 全仓 `grep` 并更新 `yi-agent` CLI 与全部测试中的调用点。

- [ ] **Step 3: 测试验证**
  - Run: `cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent`
  - Expected: 全部测试通过，特别确认 ws/stdio/relay 测试无递归拉起 daemon 现象。

- [ ] **Step 4: 提交 Task 4**
  - Run: `git add -A && git commit -m "refactor(app-server): deduplicate production startup assembly and flatten ws/scoped wrappers"`

---

### Task 5: 核对非目标约束与完整 CI 验收

**Files:**
- Check only（如有格式或文档遗漏再补充）

- [ ] **Step 1: 核对非目标保护项**
  - 确认 `yi-agent-rs/crates/yi-agent-power/` 未被修改或删除。
  - 确认 `yi-agent-store/src/repository/helpers.rs` 中 v1~v21 分支保持原样。
  - 确认 `desktop/src/lib/websearch.ts` 无需修改即可与收敛后的后端 RPC 互通。

- [ ] **Step 2: 格式化与完整 CI 验收**
  - Run: `cd yi-agent-rs && cargo fmt --all && just ci`
  - Expected: `fmt-check`、`lint`、`test`、`build`、`bindings-diff-check`、`fast-checks`、`dep-gates` 全部绿灯。

- [ ] **Step 3: 如有收尾调整，提交最终 commit**
  - Run: `git status -sb`（若有未提交改动则提交）。
