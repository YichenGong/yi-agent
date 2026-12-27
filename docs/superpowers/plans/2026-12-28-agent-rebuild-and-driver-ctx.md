# Agent 运行态重建收口与 `SessionDriverCtx` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在 `yi-agent-core` 收口 `Agent` 运行态重建构造器消除全仓 10 处手工句柄搬运，在 `yi-agent-app-server` 用显式 `SessionAssembleContext` 替换 6 个会话 `thread_local!` 槽位，并用 `SessionDriverCtx` + 阶段方法拆分收口 25 参数的 `run_thread_driver`。

**Architecture:** 先在底层 `yi-agent-core` 落地无破坏的 `Agent::rebuild()` 构建器并逐处迁移调用点；再在 `yi-agent-app-server` 用显式上下文结构体替换线程局部槽位（由编译器兜底零遗漏）；最后重构 `turn_driver.rs` 的入参结构与主循环阶段方法，全程保持外部 JSON-RPC 行为与既有测试语义零变化。

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-app-server`, `yi-agent`), `tokio`, `cargo nextest`, `just ci-fast` / `just ci`.

**Global Constraints:**
- 严禁在 `main` 分支直接修改，所有改动必须在独立 git worktree 中执行。
- 严格不改变任何对外 JSON-RPC 线格式、事件顺序或审批/取消语义。
- 每个 Task 完成后均须通过对应单测并独立 commit（conventional commits，无 Co-Authored-By）。

**Spec:** `docs/superpowers/specs/2026-12-28-agent-rebuild-and-driver-ctx-design.md`

---

### Task 1: 在 `yi-agent-core` 新增 `Agent::rebuild()` / `AgentRebuild` 构建器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`（`#[cfg(test)] mod tests`）

**Interfaces:**
- Produces: `Agent::rebuild(&self) -> AgentRebuild<'_>` 与 `pub struct AgentRebuild<'a>`（提供 `.provider()`, `.tools()`, `.config()`, `.permission()`, `.permission_checker()`, `.live_settings()`, `.provider_turn_gate()`, `.build()`）。

- [ ] **Step 1: Write failing unit tests for `Agent::rebuild()`**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 的 `mod tests` 中（邻近 `session_handle_stays_the_same_across_with_session_arc`，约 L10625）新增 3 条测试：
1. `rebuild_inherits_all_runtime_handles_by_default`：构造带 `session`、`permission_checker` + `decision_rx`、`live_settings`、`provider_turn_gate` 的 `Agent`，调用 `old.rebuild().build()`，断言新实例复用同一 `Arc` 的 `session_handle`、`permission_checker`、`decision_rx`、`live_settings_source`、`provider_turn_gate`、`tools` 与 `config`，且获得新的 `cancel_token`（`!Arc::ptr_eq` 或取消旧 token 不影响新 token）。
2. `rebuild_overrides_provider_tools_and_config_without_dropping_bindings`：仅覆盖 `.provider(...)`、`.tools(...)`、`.config(...)`，断言新配置/新工具生效且其余运行态句柄全部保留。
3. `rebuild_permission_checker_keeps_existing_decision_rx`：验证 `.permission_checker(new_checker)` 在旧实例已有 `decision_rx` 时保留原 `decision_rx` 并替换 checker；旧实例无 `decision_rx` 时不误挂半套审批对。

- [ ] **Step 2: Run test to verify it fails**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(rebuild_)'
```
Expected: 编译失败（`Agent::rebuild` 尚未定义）。

- [ ] **Step 3: Implement `AgentRebuild` and `Agent::rebuild(&self)` in `agent.rs`**

在 `yi-agent-rs/crates/yi-agent-core/src/agent.rs` 中（邻近 `impl Agent` L753-920）实现：
```rust
pub struct AgentRebuild<'a> {
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    config: AgentConfig,
    session: Arc<Mutex<Session>>,
    permission_checker: Option<Arc<crate::permission::PermissionChecker>>,
    decision_rx: Option<DecisionRx>,
    provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
    live_settings: Option<Arc<dyn AgentSettingsSource>>,
    _marker: std::marker::PhantomData<&'a Agent>,
}

impl Agent {
    /// Start rebuilding an agent from `self`, preserving session, permission,
    /// live settings, and provider turn gate by default while resetting
    /// per-run cancellation and inbox state.
    pub fn rebuild(&self) -> AgentRebuild<'_> {
        AgentRebuild {
            provider: Arc::clone(&self.provider),
            tools: Arc::clone(&self.tools),
            config: self.config.clone(),
            session: Arc::clone(&self.session),
            permission_checker: self.permission_checker.clone(),
            decision_rx: self.decision_rx.clone(),
            provider_turn_gate: self.provider_turn_gate.clone(),
            live_settings: self.live_settings.clone(),
            _marker: std::marker::PhantomData,
        }
    }
}
```
实现 `.provider(...)`、`.tools(...)`、`.config(...)`、`.permission(checker, rx)`、`.permission_checker(checker)`（仅当 `self.decision_rx.is_some()` 时替换 `self.permission_checker = Some(checker)`，否则置 `None` 或保持既有 `wrap_for_delegation` 语义——实现前先核对 `assembly.rs:576-578`）、`.live_settings(Option<...>)`、`.provider_turn_gate(Option<...>)` 与 `.build(self) -> Agent`（通过 `Agent::new(provider, tools, config)` + 挂载所有非空运行态字段构造，确保 `cancel_token`/`inbox`/`tool_call_tokens`/`effective_config` 与 `Agent::new` 完全一致）。

并在 `yi-agent-core/src/lib.rs` 视需要导出 `AgentRebuild`。

- [ ] **Step 4: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
just test-crate yi-agent-core
```
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "refactor(core): add Agent::rebuild builder to preserve runtime handles"
```

---

### Task 2: 迁移全仓 10 处生产 `Agent` 重建点至 `Agent::rebuild()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`（L432-603）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs`（L136-637）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`（L551-597）
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`（L2865-2909, L3080-3099）

**Interfaces:**
- Consumes: `yi_agent_core::Agent::rebuild()`。

- [ ] **Step 1: Migrate `assembly.rs` (3 sites)**

将以下 3 处的手工搬运替换为 `old.rebuild()...build()`：
- `rebuild_thread_agent_with_theme`（L467-479）：保留 `config`、`tools` 与 `apply_session` 逻辑，删除手工搬运 `session_handle`/`permission_checker`/`decision_rx`/`live_settings`/`provider_turn_gate`。
- `attach_persistent_mode`（L526-537）：替换为 `agent.rebuild().provider(provider).config(config).build()`（核对原代码替换了哪些字段）。
- `wrap_for_delegation`（L573-584）：替换为 `agent.rebuild().tools(new_tools).permission_checker(tooling.permission).build()`，保留 `tooling.caller.bind(session_handle)`（L588）。

- [ ] **Step 2: Migrate `turn/command.rs` (5 sites + remove `carry_live_bindings`) and `turn_driver.rs` (1 site)**

- 在 `app-server/src/server/turn/command.rs` 中：
  - 将 `rebuild_agent_for_model`（L210-215）、`SetReasoningEffort`（L465-470）、`ReloadMcp`（L498-507）、`SetPreserveThinking`（L553-558）、`HotApplyImageLimit`（L623-628）全部改为 `old.rebuild()...build()`；
  - 删除已无调用者的 `carry_live_bindings`（L136-147）。
- 在 `app-server/src/server/driver/turn_driver.rs` 中：
  - 将每轮 MCP 刷新重建（L575-586）改为 `agent.rebuild().tools(new_tools).config(config.clone()).build()`，保留 `config` 回写与 `side_source.refresh`。

- [ ] **Step 3: Migrate `yi-agent/src/main.rs` rebuild path**

核对 `main.rs:2865-2909`（`rebuild_driver_agent` / `rebuild_driver_agent_with_live_settings`）与 `LiveRebuild::rebuild`（L3080-3099）：
- 若调用点已有旧 `&Agent`，直接走 `old.rebuild()...build()`；若函数签名本身只拿散装句柄（无旧 `&Agent`），则让 `LiveRebuild::rebuild` 及带旧 `Agent` 的重建路径改为 `old.rebuild()...build()`，消除重复搬运。

- [ ] **Step 4: Run targeted tests and commit**

Run (in `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(rebuilt_agent_keeps_live_settings_binding) | test(rebuilding_the_thread_agent_keeps_the_approval_path) | test(rebuilding_a_thread_agent_keeps_one_session_handle) | test(set_model_command_rebuilds) | test(set_reasoning_effort_command_rebuilds) | test(a_hot_image_limit_command_rebuilds) | test(reload_mcp_syncs_tool_buckets)'
cargo nextest run --all-features -p yi-agent -E 'test(effort_rebuild_applies_gen_params) | test(every_driver_rebuild_keeps_the_callers_session_handle)'
```
Expected: ALL PASS.

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "refactor(server,cli): migrate all agent rebuild sites to Agent::rebuild"
```

---

### Task 3: 用 `SessionAssembleContext` 替换 `app-server` 全部 6 个会话 `thread_local!` 槽位

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/runtime_binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs`

**Interfaces:**
- Produces: `pub(crate) struct SessionAssembleContext`（含 `model_ref`, `reasoning_effort`, `preserve_thinking`, `extra_roots`, `is_lead`, `live_settings` 及链式 builder 方法）。
- Removes: `SESSION_MODEL_REF`, `SESSION_LIVE_SETTINGS`, `SESSION_REASONING_EFFORT`, `SESSION_EXTRA_ROOTS`, `SESSION_IS_LEAD`, `SESSION_PRESERVE_THINKING` 及全部 `with_session_*` / `current_session_*` 函数。

- [ ] **Step 1: Define `SessionAssembleContext` and update factory/assembly signatures**

在 `assembly.rs` 定义 `SessionAssembleContext`（`#[derive(Default, Clone)]`），为所有 6 个字段提供链式 setter。
更新 `AgentFactory` / `RuntimeBinding` 的构建入口（核对 `runtime_binding.rs:170-205` 与 `assembly.rs:240-260, 450-465`），显式接收 `&SessionAssembleContext` 并直接读取字段，不再访问任何 `thread_local!`。

- [ ] **Step 2: Update all 5 production call sites and remove all 6 `thread_local!` declarations**

逐一将以下 5 处嵌套的 `with_session_*` 闭包替换为构造 `SessionAssembleContext` 并显式传入：
- `server/thread_index.rs:361`
- `rpc/thread/lifecycle/mod.rs:173-176`
- `rpc/thread/lifecycle/resume.rs:231-234`
- `server/driver/lead_actions.rs:164-172`
- `server/driver_resume.rs:202-205`

删除 `assembly.rs` 中 4 个 `thread_local!`、`runtime_binding.rs` 中 2 个 `thread_local!` 及 `server.rs:185-190` 的 re-export。

- [ ] **Step 3: Update tests in `tests/model_settings.rs` and `tests/mod.rs`**

将 `tests/model_settings.rs`（L2709-2860）与 `tests/mod.rs`（L3159）中调用 `with_session_*` 的测试迁移为传递 `SessionAssembleContext`，确保 model_ref / reasoning_effort / extra_roots / preserve_thinking / is_lead 的全部断言语义不变。

- [ ] **Step 4: Verify zero `SESSION_*` thread-locals remain, run tests and commit**

Run (in `yi-agent-rs/`):
```bash
! git grep -n 'SESSION_MODEL_REF\|SESSION_LIVE_SETTINGS\|SESSION_REASONING_EFFORT\|SESSION_EXTRA_ROOTS\|SESSION_IS_LEAD\|SESSION_PRESERVE_THINKING' crates/yi-agent-app-server/
just test-crate yi-agent-app-server
```
Expected: grep 返回 0 匹配，`yi-agent-app-server` 测试全绿。

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "refactor(app-server): replace session thread_local slots with explicit SessionAssembleContext"
```

---

### Task 4: 引入 `SessionDriverCtx` 收敛 `run_thread_driver` 25 个入参

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`（L373-412）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`（L518-556）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`（L431-470）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/{lead,model_settings,transport,turn}.rs`

**Interfaces:**
- Produces: `pub(crate) struct SessionDriverCtx`（内含 `thread_id`, `channels: DriverChannels`, `services: DriverServices`, `runtime: DriverRuntime`）及单参数入口 `pub(crate) async fn run_thread_driver(ctx: SessionDriverCtx)`。

- [ ] **Step 1: Define `SessionDriverCtx` (`DriverChannels`, `DriverServices`, `DriverRuntime`) and remove `#[allow(clippy::too_many_arguments)]`**

在 `turn_driver.rs` 顶部定义 `SessionDriverCtx`、`DriverChannels`、`DriverServices`、`DriverRuntime`（字段类型 1:1 对齐原 25 个入参），删除 L36 的 `#[allow(clippy::too_many_arguments)]`，将 `run_thread_driver` 签名改为 `pub(crate) async fn run_thread_driver(ctx: SessionDriverCtx)`。

- [ ] **Step 2: Update all 3 production call sites and 16 test call sites**

- 更新生产调用方：`server/turn/start.rs:373-412`、`rpc/thread/lifecycle/resume.rs:518-556`、`server/driver_resume.rs:431-470`。
- 更新测试调用方：`tests/lead.rs:3409`、`tests/model_settings.rs:625/2980/3204`、`tests/transport.rs:218/302`、`tests/turn.rs`（10 处）。

- [ ] **Step 3: Run tests and commit**

Run (in `yi-agent-rs/`):
```bash
just check-fast
just test-crate yi-agent-app-server
```
Expected: PASS（无 `too_many_arguments` clippy 告警）。

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "refactor(app-server): bundle 25 run_thread_driver parameters into SessionDriverCtx"
```

---

### Task 5: 将 `run_thread_driver` 1,354 行巨型主循环按 5 个阶段拆分为 `ThreadDriver` 方法

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`

**Interfaces:**
- Keeps: `pub(crate) async fn run_thread_driver(ctx: SessionDriverCtx)` 对外签名不变。

- [ ] **Step 1: Introduce `struct ThreadDriver` owning `SessionDriverCtx` + loop state**

将 `run_thread_driver` 中 L105-149 初始化的局部变量（`foreground_root`, `translator`, `pending_session_command`, `pending_image_limit`, `pending_model_refresh`, `last_persist`, `pending_persistence`）收进内部 `struct ThreadDriver`，令 `run_thread_driver(ctx)` 成为 `ThreadDriver::new(ctx).run().await`。

- [ ] **Step 2: Extract the 5 phase methods without altering control flow or select! semantics**

按原函数体自然边界提取为 5 个清晰方法：
1. `async fn wait_for_next_prompt(&mut self) -> Option<TurnPrompt>`（原 L156-248 空闲 `select!`）
2. `async fn prepare_turn(&mut self, prompt: &mut TurnPrompt) -> Option<PreparedTurn>`（原 L249-615：未落盘拦截、reattacher、激活、委派工具同步、blocks、checkpoint、标题、MCP 重载、skills 刷新）
3. `async fn drive_turn_stream(&mut self, ...)`（原 L616-1228：启动流、preview 状态、内层 `select!` 含审批/delta/checkpoint/subagent/interrupt/interject/session_rx）
4. `async fn finish_and_drain_deferred(&mut self, ...)`（原 L1229-1388：`persist_and_finish_turn`、延迟标题、preview 清空、in-flight 归还、延迟命令排空、`side_source.refresh`）
5. `async fn run(mut self)`：保持在 ~80 行以内，清晰串起上述阶段。

确保 `CountedInFlight` RAII 守卫与 `turn_driver.rs::tests` 中 5 个纯函数测试全部保留并编译通过。

- [ ] **Step 3: Run full verification (`cargo fmt`, `just ci-fast`, `just ci`) and commit**

Run (in `yi-agent-rs/`):
```bash
cargo fmt --all
just ci-fast
```
Expected: ALL PASS.

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs
git commit -m "refactor(app-server): split run_thread_driver into phased ThreadDriver methods"
```

合并回 `main` 前在 worktree 内运行最终完整门禁：
```bash
cd yi-agent-rs && just ci
```
Expected: ALL PASS.
