# 第二批 Overdesign 清理（子课题 B：后台服务与存储层收敛）设计规格

## 1. 背景与目标

全仓 overdesign 实证核查显示，后台服务（`yi-agent-app-server`）、存储层（`yi-agent-store`）与工具层（`yi-agent-tools`）存在 4 处结构性冗余与历史遗留：
1. `yi-agent-app-server` 顶层散落 7 个高度同构的 `*_gate.rs` 功能开关文件（共 570 行），其中 3 个几乎逐字复制、仅差一个 flag 常量名，2 个已转正且生产恒 `true`。
2. `yi-agent-app-server` 的 3 条生产启动入口（`scoped::run_with_binding`、`scoped::serve_stdio_with_relay_and_binding`、`ws::serve_ws_with_fallback`）逐字重复了启动期一次性工作与 `RuntimeAttachments` 装配，且 `ws.rs` 存在 6 层仅传 `None`/`Default` 的伸缩透传包装。
3. `yi-agent-store` SQLite schema 中残留 11 张零生产读写的历史空表（5 张 `foreground_*`、`session_host_executions`、`session_binding_operations`、`root_owners`、`reviews`、`contracts`、`contract_amendments`）以及 `root_owners` 的 3 个零调用 pub 方法。
4. `yi-agent-tools` 的 WebSearch 模块只有 Bocha 一个真实引擎实现，却维护着 `active_engine` 伪分派与无生产调用的 `WebSearchProvider::name()` 多引擎空壳。

**本规格目标**：在不破坏任何既有线上契约、磁盘配置格式、老版本 SQLite 升级路径和测试隔离边界的前提下，完成上述 4 项精准收敛。

## 2. 明确的非目标（Non-Goals）

以下对象经实证有明确工程价值或强兼容性约束，**严禁改动或删除**：
- **保留 `yi-agent-power` 为独立 crate**：它虽只有一个消费者（`app-server`），但零异步/重依赖（仅 `libc` + Windows `windows-sys` 6 个 Win32 feature + macOS IOKit FFI）。并入 `app-server` 会让 `app-server/Cargo.toml` 首次引入 `windows-sys` 6 个 feature 并丧失独立增量编译与 `just test-affected` 精准粒度，收益为负。
- **严禁压平或修改 `yi-agent-store` 历史 v1~v21 迁移**：`SUPPORTED_SCHEMA_MIN = 0`，既有用户本地 `.db` 通过 `MAX(version)` 逐版升级，且 v14 / v19 / v20 包含不可替代的数据回填迁移。
- **保留 `session_migration_errors` 表**：v19 迁移回填逻辑 `backfill_session_container_roles`（`helpers.rs:852`）会向其 `INSERT`，不能在 v19 路径中移除。
- **保持 WebSearch 外部磁盘与 RPC 契约 100% 向后兼容**：`~/.yi-agent/websearch.json` 的 `engines.bocha.*` 结构、`websearch/{get,set,test}` 三个 RPC 的方法名与响应字段、`Freshness` 5 档词表（`noLimit`/`oneDay`/`oneWeek`/`oneMonth`/`oneYear`）以及 `yi-agent-runtime/src/migrate.rs` 的 `BOCHA_API_KEY` 迁移路径均保持兼容。
- **保持 `app-server` 测试接缝隔离性**：`serve_stdio` / `serve_scoped` / `serve_ws_body` 绝不可触发启动期迁移或 `spawn_resident_watch_loop`（否则 libtest 进程会递归拉起 `current_exe() daemon serve` 污染真实 `$HOME`）。

---

## 3. 详细设计

### 3.1 `app-server` 7 份功能开关收敛为 1 份 `feature_gates.rs`

#### 现状盘点（`yi-agent-rs/crates/yi-agent-app-server/src/`）
- **完全同构的 `yi-agent-flags` 开关（3 个文件，319 行）**：
  - `lead_gate.rs`（109 行，`LEAD_AGENT_FLAG = "lead_agent"`）
  - `peer_gate.rs`（107 行，`SESSION_MESSAGING_FLAG`）
  - `persistent_gate.rs`（103 行，`PERSISTENT_MODE_FLAG`）
  - 三者均提供：`type *Gate = Arc<dyn Fn() -> bool + Send + Sync>`、`resolve_from_store(flags_path, build_kind)`、`from_process_environment()`、`constant(enabled)`、`is_*_enabled(Option<&*Gate>)`（`None` 失败关闭）。
- **已转正、生产恒 `true` 的历史开关（2 个文件，92 行）**：
  - `kanban_gate.rs`（51 行，`KANBAN_FLAG = "superpowers_kanban"`）
  - `side_gate.rs`（41 行，`SIDE_CONVERSATION_FLAG = "side_conversation"`）
  - 两者均保留闭包形态供集成测试注入 `Arc::new(|| false)` 验证关闭态防御契约，并各有 1 条“已从实验注册表移除”的回归测试。
- **进程级 `AtomicBool` 运行期开关（2 个文件，159 行）**：
  - `preview_gate.rs`（124 行，`LIVE_PREVIEW_ENABLED` + `LIVE_PREVIEW_GATE_TEST_LOCK`）
  - `ces_demo_gate.rs`（35 行，重导出 `yi_agent_runtime::ces_demo_gate::*` + `CES_DEMO_GATE_TEST_LOCK` + `CesDemoGateGuard`）

#### 目标设计
1. 新建统一模块 `yi-agent-rs/crates/yi-agent-app-server/src/feature_gates.rs`：
   - 统一通用类型与原语：
     - `pub type FeatureGate = Arc<dyn Fn() -> bool + Send + Sync>;`
     - `pub fn flag_gate(flag: &'static str) -> FeatureGate`（等价原 `from_process_environment()`）
     - `pub fn resolve_flag_from_store(flags_path: &Path, flag: &str, build_kind: &str) -> bool`
     - `pub fn constant(enabled: bool) -> FeatureGate`
     - `pub fn always_on() -> FeatureGate`（用于已转正的 `kanban`/`side`）
     - `pub fn is_enabled(gate: Option<&FeatureGate>) -> bool`（`None` 失败关闭）
   - 在同一文件内按清晰小节收敛：
     - **Flag 常量**：`LEAD_AGENT_FLAG`、`SESSION_MESSAGING_FLAG`、`PERSISTENT_MODE_FLAG`、`KANBAN_FLAG`、`SIDE_CONVERSATION_FLAG`。
     - **进程级运行期设置闸门**：`live_preview`（`set_live_preview_enabled`、`is_process_live_preview_enabled`、`live_preview_gate()`、`LIVE_PREVIEW_GATE_TEST_LOCK`）与 `ces_demo`（重导出 `yi_agent_runtime::ces_demo_gate::*`、`CES_DEMO_GATE_TEST_LOCK`、`CesDemoGateGuard`）。
   - 保留完整测试覆盖：失败关闭 + 常量注入 + 运行期翻转契约、`kanban`/`side` 不在实验注册表中的回归测试、3 个 flag 常量与 `yi-agent-flags` 注册表一致的回归测试、`live_preview` 原子读写测试。
2. 删除 7 个旧顶层文件（`{lead,peer,persistent,kanban,side,preview,ces_demo}_gate.rs`），将 `app-server` 内部及下游测试的引用统一切换到 `crate::feature_gates`（若存在外部 crate `yi-agent` 引用，则一并更新，无须留空壳兼容模块）。

---

### 3.2 `app-server` 3 份启动装配与 `ws`/`scoped` 多层转发收口

#### 现状盘点
- **3 份重复的启动期一次性工作与装配**：
  - `server/transport/scoped.rs::run_with_binding`（`:90-178`）
  - `server/transport/scoped.rs::serve_stdio_with_relay_and_binding`（`:213-320`）
  - `ws.rs::serve_ws_with_fallback`（`:157-186`）+ `serve_ws_body_with_options`（装配 `RuntimeAttachments`、主题、3 个设置闸门、`CatalogWatcher`、`production_factory_with_binding`）
- **`ws.rs` 6 层透传包装**：
  - 生产链路：`serve_ws` -> `serve_ws_with_binding` -> `serve_ws_with_fallback` -> `serve_ws_body_with_options`
  - 测试链路：`serve_ws_body` -> `serve_ws_body_inner` -> `serve_ws_body_with_options`
- **`scoped.rs` 冗余重载**：
  - `run` -> `run_with_binding`
  - `serve_stdio_with_relay` -> `serve_stdio_with_relay_and_binding`

#### 目标设计
1. **统一生产启动与运行期装配 helper**（放在 `server/transport/mod.rs` 或 `server/startup.rs`，`pub(crate)`）：
   - `pub(crate) fn run_production_startup(resident_dir: &Path)`：集中执行 4 项启动期幂等工作（`migrate_legacy_model_keys_on_startup`、`migrate_legacy_resident_requests_on_startup`、`cleanup_legacy_watchman_on_startup`、`spawn_resident_watch_loop`）。
   - `pub(crate) struct ProductionRuntime { pub attachments: RuntimeAttachments, pub factory: AgentFactory }` + `pub(crate) fn build_production_runtime(cfg: &RuntimeConfig, binding: Option<RuntimeSettingsBinding>, resident_dir: PathBuf) -> ProductionRuntime`：集中初始化 `ThemeHandle`、加载 3 个运行期设置开关（`inference_telemetry`、`live_stage`、`ces_demo`）、创建 `CatalogWatcher`、构造 `RuntimeAttachments` 与 `production_factory_with_binding`。
   - **硬不变量**：`run_production_startup` 只由生产入口调用，绝不进入测试接缝（`serve_stdio` / `serve_scoped` / `serve_ws_body`）。
2. **收口 `ws.rs` 多层转发**：
   - 定义 `#[derive(Default)] pub struct WsServerConfig { pub binding: Option<RuntimeSettingsBinding>, pub options: WsFrontendOptions, pub fallback: Option<axum::Router> }`。
   - 公开生产入口收敛为单一 `pub async fn serve_ws(listener, cfg, workspaces, pairing, config: WsServerConfig) -> anyhow::Result<()>`（内部调用 `run_production_startup` 后直接进入 `serve_ws_body`）。
   - 测试接缝收敛为单一 `pub(crate) async fn serve_ws_body(listener, cfg, workspaces, pairing, config: WsServerConfig) -> anyhow::Result<()>`。
   - 删除 `serve_ws_with_binding`、`serve_ws_with_fallback`、`serve_ws_body_inner`、`serve_ws_body_with_options` 4 个中间透传层，并同步更新 `yi-agent` CLI 与全部测试调用点（传 `WsServerConfig::default()` 或按需填字段）。
3. **收口 `scoped.rs` 冗余重载**：
   - `pub async fn run<R, W>(reader, writer, cfg, binding: Option<RuntimeSettingsBinding>)` 替代 `run` + `run_with_binding`（或保留 `run_with_binding` 删掉无用包装，统一更新 `yi-agent` 与测试调用点，使每条模式只有 1 个清晰入口）。
   - `pub async fn serve_stdio_with_relay<R, W>(reader, writer, cfg, relay_url, binding: Option<RuntimeSettingsBinding>)` 替代 `serve_stdio_with_relay` + `serve_stdio_with_relay_and_binding`。

---

### 3.3 `yi-agent-store` 新增 v22 迁移清理 11 张零生产读写表

#### 现状核实（经 `git grep` 全仓确认）
以下 **11 张表**在全仓零生产读写：
1. `foreground_root_state`（v17 创建，`helpers.rs:595`）
2. `foreground_recovery_operations`（v17 创建，`helpers.rs:605`）
3. `foreground_stop_evidence`（v17 创建，`helpers.rs:617`）
4. `foreground_freeze`（v18 创建，`helpers.rs:642`）
5. `foreground_frozen_executions`（v18 创建，`helpers.rs:647`）
6. `session_host_executions`（v19 创建，`helpers.rs:717`）
7. `session_binding_operations`（v19 创建，`helpers.rs:704`）
8. `root_owners`（v16 创建，`helpers.rs:565`；连带 `repository/mod.rs:1741-1793` 的 3 个零调用 pub 方法：`record_root_owner`、`mark_root_exited`、`root_owner`）
9. `reviews`（v1 创建，`helpers.rs:226`）
10. `contracts`（v1 创建，`helpers.rs:203`）
11. `contract_amendments`（v1 创建，`helpers.rs:207`）

#### 目标设计
1. **升级 `LATEST_SCHEMA_VERSION` 从 `21` 到 `22`**（`yi-agent-store/src/repository/mod.rs:56`）。
2. **完整保留 v1~v21 所有历史迁移分支不做任何删改**，确保从任意旧版本（v0..v21）打开存量 `.db` 都能安全、幂等地升级。
3. **在 `helpers.rs::migrate()` 末尾新增 `if current_version < 22` 事务分支**：
   - 依次执行 `DROP TABLE IF EXISTS <table_name>;` 清理上述全部 11 张表（注意先删可能带外键依赖的子表如 `contract_amendments`、`foreground_frozen_executions`，再删父表，确保 `PRAGMA foreign_keys = ON` 下零报错）。
   - 执行 `INSERT INTO schema_migrations (version) VALUES (22);`。
4. **删除死方法**：移除 `repository/mod.rs:1741-1793` 中零调用的 `record_root_owner`、`mark_root_exited`、`root_owner`（以及仅围绕它们的无效引用）。
5. **更新测试与文档**：
   - 为 v22 新增迁移回归测试：构造 v21（及旧版）数据库含这 11 张表，打开升级后断言 `schema_version == 22` 且这 11 张表已不存在，所有现役生产表（`sessions`、`tasks`、`session_containers` 等）与数据完好无损。
   - 调整原有断言这些空表仍存在的测试（如 `mod.rs:1586-1600`、`1620-1637`、`tests/runtime_ipc.rs:628-629`），使其反映 v22 最终态（或明确断言升级到 v18/v19 阶段后在 v22 被清理）。
   - 更新 `docs/project-management/yi-agent-store.md` 中关于“保留空表以维持 schema 单调”的历史说明，记录 v22 清理决策。

---

### 3.4 `yi-agent-tools` WebSearch 多引擎空壳收敛

#### 现状核实
- 全仓只有 1 个真实搜索引擎：`BochaSearchProvider`（`web/bocha.rs:109`）；另仅 `UnconfiguredProvider`（无 key 占位）和测试用 `MockProvider`。
- `WebSearchProvider::name(&self) -> &str` 在全仓生产代码零调用。
- `WebSearchConfig` 维护着 `active_engine: String` + `engines: BTreeMap<String, EngineConfig>`，但在加载时把任何未知 `active_engine` 静默重置为 `"bocha"`，且 `register_web_search_from` 直接硬编码新建 `BochaSearchProvider`，从未真正按引擎名分派。
- `rpc/websearch.rs` 的 `websearch/set` 写了 `active_engine` 修改分支，但前端 `desktop/src/components/SettingsWebSearchTab.tsx` 从不发送 `active_engine`，也不渲染 `activeEngine`。

#### 目标设计
1. **精简 `web/provider.rs`**：
   - 移除零生产调用的 `fn name(&self) -> &str` 方法（以及 `bocha.rs` / `unconfigured.rs` / 测试 mock 中对应的空实现与单测）。
   - 保留 `WebSearchProvider` trait 的 `async fn search(...)`（作为 `WebSearchTool` 与 `UnconfiguredProvider` / 测试 `MockProvider` 的最小注入接缝，避免强耦合 HTTP 客户端）。
2. **精简 `web/config.rs` 内部表示，同时 100% 兼容磁盘 JSON 契约**：
   - 去掉无意义的 `active_engine` 动态分派与多引擎 `BTreeMap` 遍历，直接将 `WebSearchConfig` 收敛为 `{ enabled: bool, bocha: EngineConfig }`（或保留清晰的 `pub fn bocha(&self) -> &EngineConfig`）。
   - **磁盘序列化/反序列化兼容层**：自定义（或借助私有 wire struct `WebSearchConfigFile`）反序列化 `~/.yi-agent/websearch.json` 时，**无损兼容**既有形态 `{ "enabled": ..., "active_engine": "bocha", "engines": { "bocha": { "api_key", "base_url", "count", "freshness" } } }`（忽略未知 `active_engine` 和额外字段，缺省字段走默认值），写回磁盘时仍保持同一 JSON 形态，确保老版本客户端/手工编辑文件/`yi-agent-runtime/src/migrate.rs`（`BOCHA_API_KEY` 迁移）完全兼容。
   - 保持 `Freshness` 五档枚举及 `as_bocha_str()` 不变。
3. **精简 `yi-agent-app-server/src/rpc/websearch.rs`**：
   - 保持 `websearch/get`、`websearch/set`、`websearch/test` 三个 RPC 的方法名与响应 JSON 形状不变（`engines.bocha` 包装与 `active_engine: "bocha"` 常量输出，前端零破坏）。
   - 删除 `websearch/set` 中无人使用的 `active_engine` 切换分支与多引擎 map 合并循环，直接更新 `cfg.bocha` 字段。
   - 更新 `yi-agent-tools/src/lib.rs` 中 `register_web_search_from` 直接读取 `cfg.bocha`，去除伪分派注释。

---

## 4. 验收标准

1. **文件与模块收敛**：
   - `yi-agent-app-server/src/{lead,peer,persistent,kanban,side,preview,ces_demo}_gate.rs` 已删除，收敛为单个 `src/feature_gates.rs`。
   - `ws.rs` 仅保留 1 个生产入口 `serve_ws` 与 1 个 `pub(crate)` 测试接缝 `serve_ws_body`；3 条生产启动入口共用 `run_production_startup` 与 `build_production_runtime`。
   - `yi-agent-store` 升级至 `LATEST_SCHEMA_VERSION = 22`，v1~v21 未改，v22 清理全部 11 张零读写表，且删除 `root_owners` 3 个死方法。
   - `yi-agent-tools/src/web/` 移除 `WebSearchProvider::name()` 与多引擎 `BTreeMap` 伪分派，同时保留 `~/.yi-agent/websearch.json` 与 `websearch/*` RPC 100% 向后兼容。
   - `yi-agent-power` 保持独立 crate 未改动。
2. **测试与门禁全绿**：
   - `cd yi-agent-rs && cargo fmt --all` 无 diff。
   - `cd yi-agent-rs && just ci` 全绿（含所有旧库迁移升级回归测试、`websearch` RPC 与迁移测试、`app-server` stdio/ws/relay 测试）。
   - 同步更新 `docs/project-management/yi-agent-store.md` 等对应模块文档。
