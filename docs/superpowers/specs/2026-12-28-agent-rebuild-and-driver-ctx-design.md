# Agent 运行态重建收口与 `SessionDriverCtx` 重构设计

- 日期：2026-12-28
- 范围：`yi-agent-core`、`yi-agent-app-server`、`yi-agent`（CLI 重建点）；不改变外部 JSON-RPC / 线格式协议，不改变用户可感知功能行为
- 前置边界：不包含 `run_tui_agent`（CLI TUI 主循环拆分）与 `yi-agent-core/src/agent.rs` 内部子模块拆分（留作后续独立卡片）；不改变 `Agent` 首次冷启动构造逻辑（`bootstrap_agent_inner`、`spawn_worker_thread`、`SideConversationRunner::start_turn`）。

---

## 1. 背景与目标

当前围绕 `Agent` 生命周期与 `app-server` 会话驱动存在三处耦合痛点：

1. **重建 `Agent` 手工搬运 5–7 个运行态句柄，全仓重复 10+ 处且漏搬无编译告警**：
   - `yi-agent-core::Agent` 有 12 个字段（`agent.rs:374-402`），但 `Agent::new(provider, tools, config)` 只收 3 个。每次因切模型、改 reasoning effort、热重载 MCP、切主题/持久模式/委派工具或改图片上限重建 `Agent` 时，调用方都必须手工把 `session_handle`、`permission_checker` + `decision_rx`、`live_settings_source`、`provider_turn_gate` 逐一搬到新实例上。
   - 生产代码中已有 `assembly.rs`（3 处）、`turn/command.rs`（`carry_live_bindings` + 5 处分支）、`driver/turn_driver.rs`（MCP 刷新 1 处）与 `yi-agent/src/main.rs`（`rebuild_driver_agent_with_live_settings`）共计 10 处手工搬运。任何一处漏搬 `live_settings` 或 `provider_turn_gate` 都不会编译失败，只会让该会话静默冻结在启动快照上。
2. **6 个 `thread_local!` 槽位充当隐式会话上下文**：
   - `app-server/src/server/assembly.rs` 声明了 `SESSION_MODEL_REF`、`SESSION_LIVE_SETTINGS`、`SESSION_REASONING_EFFORT`、`SESSION_EXTRA_ROOTS`（4 组），`app-server/src/server/runtime_binding.rs` 声明了 `SESSION_IS_LEAD`、`SESSION_PRESERVE_THINKING`（2 组）。
   - 调用方（`rpc/thread/lifecycle/mod.rs`、`resume.rs`、`driver/lead_actions.rs`、`driver_resume.rs`、`thread_index.rs`）通过嵌套 4–5 层 `with_session_*` 闭包把会话覆盖值塞入线程局部存储，靠“闭包内不能 `.await`”的人工纪律避免跨任务串会话。
3. **`run_thread_driver` 25 个位置参数 + 1,354 行巨型异步主循环**：
   - `app-server/src/server/driver/turn_driver.rs:36-1390` 带有 `#[allow(clippy::too_many_arguments)]`，接收 25 个入参（3 处生产调用方 + 16 处测试调用方），函数体横跨空闲 `select!`、回合前准备/reattach/委派/MCP+skills 刷新、执行内层 `select!`、落盘与延迟命令排空 5 个阶段。

**目标**：
- 在 `yi-agent-core` 提供单一的 `Agent::rebuild_with(...)` / `AgentRebuild` 构建器，默认原样继承所有运行态句柄，消除全仓手工搬运与漏搬风险；
- 用显式结构体 `SessionAssembleContext` 替换 `app-server` 中全部 6 个会话 `thread_local!` 槽位；
- 引入 `SessionDriverCtx`（含 `SessionDriverChannels`、`SessionDriverServices`、`SessionDriverRuntime`）替换 `run_thread_driver` 的 25 个位置参数，摘除 `#[allow(clippy::too_many_arguments)]`，并将巨型主循环按阶段拆分为清晰的方法。

---

## 2. 分项设计

### 2.1 `yi-agent-core`: `Agent::rebuild()` 构建器收口运行态搬运

**位置**：`yi-agent-rs/crates/yi-agent-core/src/agent.rs`

新增 `AgentRebuild<'a>`（由 `Agent::rebuild(&self) -> AgentRebuild<'_>` 返回），默认完整继承旧 `Agent` 的全部运行态与配置：

- **默认继承字段**：
  - `provider: Arc<dyn Provider>`（默认 `Arc::clone(&self.provider)`）
  - `tools: Arc<ToolRegistry>`（默认 `Arc::clone(&self.tools)`）
  - `config: AgentConfig`（默认 `self.config.clone()`）
  - `session: Arc<Mutex<Session>>`（始终复用 `Arc::clone(&self.session)`，除非显式 `.with_session_arc(...)`）
  - `permission_checker: Option<Arc<PermissionChecker>>`（默认克隆旧值）
  - `decision_rx: Option<DecisionRx>`（默认克隆旧值）
  - `live_settings: Option<Arc<dyn AgentSettingsSource>>`（默认克隆旧值）
  - `provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>`（默认克隆旧值）
- **明确不继承（每次重建重置）的字段**（与现有 `Agent::new` 行为严格一致）：
  - `cancel_token`: 新 `CancellationToken::new()`
  - `inbox`: `None`（由每次 `start_run_inner` 重新安装）
  - `tool_call_tokens`: 新空 `ToolCallTokens`
  - `effective_config`: `Arc::new(Mutex::new(config.clone()))`
- **链式覆盖方法**：
  - `.provider(provider: Arc<dyn Provider>) -> Self`
  - `.tools(tools: Arc<ToolRegistry>) -> Self`
  - `.config(config: AgentConfig) -> Self`
  - `.permission(checker: Arc<PermissionChecker>, decision_rx: DecisionRx) -> Self`
  - `.permission_checker(checker: Arc<PermissionChecker>) -> Self`（用于 `wrap_for_delegation` 仅替换 `checker`、保留原 `decision_rx`；若原 `decision_rx` 为 `None` 则保持原逻辑仅设置/不设置审批对）
  - `.live_settings(source: Option<Arc<dyn AgentSettingsSource>>) -> Self`
  - `.provider_turn_gate(gate: Option<Arc<dyn ProviderTurnGate>>) -> Self`
  - `.build(self) -> Agent`

**安全契约**：
- 未来如果 `struct Agent` 新增必须跨重建保留的运行态字段，只需在 `AgentRebuild::from_agent` 与 `AgentRebuild::build` 一处维护；全仓所有调用点自动继承，不再可能漏搬。

**迁移范围（10 处生产调用点全部迁至 `old.rebuild()...build()`）**：
1. `app-server/src/server/assembly.rs::rebuild_thread_agent_with_theme`（467-479）
2. `app-server/src/server/assembly.rs::attach_persistent_mode`（526-537）
3. `app-server/src/server/assembly.rs::wrap_for_delegation`（573-584，保留 `tooling.caller.bind(session_handle)`）
4. `app-server/src/server/turn/command.rs::rebuild_agent_for_model`（210-215）——同时删除 `carry_live_bindings`（136-147）
5. `app-server/src/server/turn/command.rs::apply_session_command` 的 4 个重建分支：`SetReasoningEffort`（465-470）、`ReloadMcp`（498-507）、`SetPreserveThinking`（553-558）、`HotApplyImageLimit`（623-628）
6. `app-server/src/server/driver/turn_driver.rs` 每轮 MCP 刷新重建（575-586）
7. `yi-agent/src/main.rs::rebuild_driver_agent_with_live_settings`（2891-2909）：改为接收可选的 `&Agent` 或直接由 `LiveRebuild::rebuild` 使用 `old.rebuild()`（若调用方仍需无旧 `Agent` 的冷建路径，保留清晰命名的构造辅助函数，确保重建路径不再手工搬运）。

---

### 2.2 `app-server`: `SessionAssembleContext` 替换 6 个 `thread_local!` 槽位

**位置**：`yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`、`runtime_binding.rs`、`server.rs` 及所有调用方。

**设计**：
- 新增显式结构体 `pub(crate) struct SessionAssembleContext`（实现 `Default`、`Clone`）：
  ```rust
  #[derive(Default, Clone)]
  pub(crate) struct SessionAssembleContext {
      pub model_ref: Option<String>,
      pub reasoning_effort: Option<String>,
      pub preserve_thinking: Option<bool>,
      pub extra_roots: Vec<PathBuf>,
      pub is_lead: bool,
      pub live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
  }
  ```
- 提供链式 builder 方法（`.with_model_ref(...)`、`.with_reasoning_effort(...)`、`.with_preserve_thinking(...)`、`.with_extra_roots(...)`、`.with_is_lead(...)`、`.with_live_settings(...)`）。
- 调整 `AgentFactory` / `RuntimeBinding` 装配入口签名，显式接收 `&SessionAssembleContext`（对不关心上下文的测试工厂提供 `SessionAssembleContext::default()` 或薄包装）。
- **彻底删除**全部 6 个 `thread_local!` 与其 `with_session_*` / `current_session_*` 函数及 `server.rs:185-190` 的 re-export：
  - `SESSION_MODEL_REF` / `with_session_model_ref` / `current_session_model_ref`
  - `SESSION_LIVE_SETTINGS` / `with_session_live_settings`
  - `SESSION_REASONING_EFFORT` / `with_session_reasoning_effort` / `current_session_reasoning_effort`
  - `SESSION_EXTRA_ROOTS` / `with_session_extra_roots` / `current_session_extra_roots`
  - `SESSION_IS_LEAD` / `with_session_is_lead`
  - `SESSION_PRESERVE_THINKING` / `with_session_preserve_thinking`
- 更新全部 5 处生产调用方（`rpc/thread/lifecycle/mod.rs:173-176`、`lifecycle/resume.rs:231-234`、`driver/lead_actions.rs:164-172`、`driver_resume.rs:202-205`、`server/thread_index.rs:361`）与 `tests/model_settings.rs`、`tests/mod.rs` 中的对应测试，改为直接构造 `SessionAssembleContext` 并传参。

**不变量**：
- 完成后，在 `yi-agent-app-server/src/server/` 下搜索 `SESSION_` `thread_local!` 必须为 0 处（不影响 `git_diff.rs:192` 的 `GIT_TIMED_OUT`）。

---

### 2.3 `app-server`: `SessionDriverCtx` 与 `run_thread_driver` 分阶段拆分

**位置**：`yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`（可按需抽出同目录子模块 `turn_driver/` 或保持在 `turn_driver.rs` 内结构化拆分）及 3 处生产调用方 + 16 处测试调用方。

**设计**：
1. 将原 25 个位置参数收敛为 `pub(crate) struct SessionDriverCtx`，按语义分为 3 个子结构（或扁平具名字段，视可读性择优，推荐按“通道 / 协作服务 / 可变运行态”分层或单一 `SessionDriverCtx` 具名结构体）：
   - `thread_id: String`
   - `channels: DriverChannels`：`prompt_rx`, `interrupt_rx`, `interject_rx`, `in_flight_interjections`, `session_rx`, `turn_tx`, `decision_tx`, `subagent_rx`
   - `services: DriverServices`：`hub`, `client`, `pending`, `permission_timeout`, `perm_seq`, `catalog`, `store`, `status`, `mcp`, `mcp_workdir`, `side_source`, `reattacher`, `context_inspector`
   - `runtime: DriverRuntime`：`agent`, `provider`, `config`
2. 入口签名收敛为单参数：
   ```rust
   pub(crate) async fn run_thread_driver(ctx: SessionDriverCtx)
   ```
   **删除** `turn_driver.rs:36` 的 `#[allow(clippy::too_many_arguments)]`。
3. 引入内部驱动器状态结构体 `struct ThreadDriver`（持有 `SessionDriverCtx` + 原先在 105-149 行的局部变量：`foreground_root`, `translator`, `pending_session_command`, `pending_image_limit`, `pending_model_refresh`, `last_persist`, `pending_persistence`），将原 1,288 行函数体拆分为 5 个阶段方法：
   - `async fn run(mut self)`：主循环骨架（不足 80 行），依次调度各阶段；
   - `async fn wait_for_next_prompt(&mut self) -> Option<TurnPrompt>`：原 156-248 行空闲 `select!`；
   - `async fn prepare_turn(&mut self, prompt: &mut TurnPrompt) -> Result<PreparedTurn, TurnAbort>`：原 249-615 行（未落盘拦截、reattacher、激活、委派工具同步、blocks 准备、checkpoint、标题、MCP 刷新、skills 刷新）；
   - `async fn drive_turn_stream(&mut self, ...)`：原 616-1228 行（启动流、preview 状态、内层 `select!` 含审批/delta/checkpoint/subagent/interrupt/interject/session_rx）；
   - `async fn finish_and_drain_deferred(&mut self, ...)`：原 1229-1388 行（`persist_and_finish_turn`、延迟标题、preview 清空、in-flight 计数归还、排空 `pending_model_refresh` / `pending_image_limit` / `pending_session_command`、`side_source.refresh`）。
4. 更新 3 处生产调用方（`server/turn/start.rs:373-412`、`rpc/thread/lifecycle/resume.rs:518-556`、`server/driver_resume.rs:431-470`）与 16 处测试调用方（`tests/{lead,model_settings,transport,turn}.rs`）。测试侧可提供一个共享 `test_driver_ctx(...)` 辅助构造器以消除重复样板。

---

## 3. 风险与回退策略

- **风险 1：`wrap_for_delegation` 替换 `permission_checker` 但保留 `decision_rx`**：必须通过单元测试明确覆盖“只换 checker 时 `decision_rx` 不丢失、且原无 `decision_rx` 时不误挂半套权限”。
- **风险 2：`SessionAssembleContext` 传递链遗漏某条激活路径**：通过删除旧 `thread_local!` 与 `with_session_*`，编译器会静态捕获任何未迁移的调用方；同时保留并扩充 `tests/model_settings.rs` 对 model_ref / reasoning_effort / extra_roots / preserve_thinking / is_lead 的回归测试。
- **风险 3：`run_thread_driver` 拆分改变 `select!` 分支取消安全性或延迟命令排空顺序**：严格保持每个 `select!` 分支条件、事件发射顺序与 `CountedInFlight` RAII 守卫生命周期不变，并以 `tests/turn.rs` 全部用例作为行为回归护栏。

---

## 4. 验收标准

1. `yi-agent-core` 新增 `Agent::rebuild()` / `AgentRebuild`，包含覆盖全部继承字段与单字段覆盖的单元测试。
2. 全仓 10 处生产 `Agent` 重建点全部迁移到 `Agent::rebuild()`，`carry_live_bindings` 已删除。
3. `yi-agent-app-server` 内 6 个会话 `thread_local!` 槽位（`SESSION_MODEL_REF`、`SESSION_LIVE_SETTINGS`、`SESSION_REASONING_EFFORT`、`SESSION_EXTRA_ROOTS`、`SESSION_IS_LEAD`、`SESSION_PRESERVE_THINKING`）全部移除并由 `SessionAssembleContext` 显式传参替代。
4. `run_thread_driver` 签名收敛为 `run_thread_driver(ctx: SessionDriverCtx)`，`#[allow(clippy::too_many_arguments)]` 已移除，内部按 5 个阶段方法拆清。
5. 在 `yi-agent-rs/` 下 `cargo fmt --all`、`just ci-fast` 与 `just ci` 全部通过。
