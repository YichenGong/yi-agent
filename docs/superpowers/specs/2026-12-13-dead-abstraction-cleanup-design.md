# Dead & Over-Engineered Abstraction Cleanup Design

**Date**: 2026-12-13  
**Scope**: Workspace-wide cleanup of zero-consumer / zero-production-impl abstractions (Category A) and safe folding of over-engineered probe traits & TUI test wrapper pyramid (Category B).

---

## 1. Problem Statement

经过全仓 trait 与抽象边界的源码级审计，项目中积累了一批属于以下三类特征的过度抽象：

1. **未接入 / 历史移除后残留的零消费抽象**：定义了 trait、字段与构造包装，但生产路径从未接入或在功能下线后恒传 `None`（`PrefixExtractor` / `LlmPrefixExtractor`、`StdioLauncher` / `LaunchedStdio`、`DriverGate`、`UnavailableWorkspaceService`）。
2. **零调用的死方法 / 零多实现的空壳 trait**：强迫所有实现者写样板，或在热路径引入不必要的 `Arc<dyn Trait>` 堆分配（`Clock::mono_trusted()`、`yi-agent-store::deadline::Clock`、`yi-agent-kanban-runner::migrate::CardsLen`）。
3. **可安全折叠的无状态单方法探针与多层测试转发包装**：`yi-agent-power` 中仅在 `Supervisor::tick` 消费的两个无状态单方法探针 trait（`PowerProbe`、`NetProbe`），以及 `yi-agent/src/tui/app/mod.rs` 中 4 层嵌套的 `#[cfg(test)]` 转发函数金字塔（每层均带 `#[allow(clippy::too_many_arguments)]`）。

这些问题不带来任何运行时弹性或测试保真度收益，反而增加跨 crate 阅读噪音、类型样板、构造参数膨胀以及维护成本。

---

## 2. Explicit Non-Goals (Load-Bearing Boundaries to Preserve)

以下单生产实现 trait 经过源码核验，属于**合法依赖反转边界或高价值承重测试接缝**，本次明确**不删除、不降级**：

| 类别 | 保留对象 | 保留理由 |
|---|---|---|
| 跨 crate 依赖反转 | `ImageDownscaler`、`ProviderTurnGate`、`AgentSettingsSource`、`AdmissionLimitsSource`、`TaskModelRecorder`、`LiveSessionIndex`、`WorkerWorkspaceService` | 打破 crate 循环依赖，或将 `yi-agent-core` 与 DB / git worktree 隔离；`WorkerWorkspaceProvider`/`Registry` 已于 `e8d70257` 收敛为 `WorkerWorkspaceService` |
| OS FFI / 强类型守卫 | `yi-agent-power::assertion::Assertion`、`yi-agent-power::clock::Clock`（及其 `Stamp` newtype） | `Assertion` 是真实 RAII macOS IOKit 资源并支持失败注入；`Clock` + `Stamp` 在编译期禁止策略层误用 `Instant::now()`（见 `2026-11-01-prevent-idle-sleep-design.md`） |
| 高杠杆循环测试接缝 | `yi-agent::tui::app::EventSource` | 1 个方法、3 行定义，支撑 51 个 TUI 完整事件循环测试 |
| 其它承重测试接缝 | `ProbeIo`、`SessionLauncher`、`Dispatch`、`TraceSource` / `TraceRows`、`TitleSink` | 隔离真实网络/进程/终端 I/O，支撑高密度行为回归测试 |

---

## 3. Detailed Design

### 3.1 Category A: Zero-Consumer / Zero-Impl / Dead-Method Cleanup

#### A1. Remove `PrefixExtractor` & `LlmPrefixExtractor`

- **现状**：
  - `yi-agent-rs/crates/yi-agent-core/src/permission.rs:358-363` 定义 `#[async_trait] pub trait PrefixExtractor: Send + Sync`，并为此引入了全文件唯一的 `use async_trait::async_trait;`（第 1 行）。
  - `yi-agent-rs/crates/yi-agent/src/llm_prefix.rs`（205 行）是全仓唯一实现，自身带 `#[allow(dead_code)]`，文档注释明写 `Not yet wired into the agent loop.`。
  - 全仓 0 生产消费；真实前缀建议路径在 `permission.rs:254-260` 直接调用 `fallback_prefix`。
- **改动**：
  - 删除 `yi-agent-core/src/permission.rs` 中的 `PrefixExtractor` trait 及其顶部 `use async_trait::async_trait;`。
  - 删除 `yi-agent/src/llm_prefix.rs` 及 `yi-agent/src/main.rs:8` 的 `mod llm_prefix;`。
  - **明确保留**：`fallback_prefix`、`PermissionRequest.prefix_suggestion`、`Provider::complete`（被 `yi-agent/src/schedule_intent.rs:48` 生产使用）。
  - 同步更新 `docs/project-management/permission.md`（范围边界第 15 行改为 `fallback_prefix` 静态前缀提取，Features 第 31 行注明 `PrefixExtractor`/`LlmPrefixExtractor` 已清理、保留 `fallback_prefix`）。

#### A2. Remove `StdioLauncher` & `LaunchedStdio`

- **现状**：
  - `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs:63-96` 定义 `StdioLauncher` 与 `LaunchedStdio`，并在 `lib.rs:23` re-export。
  - 原为已删除的 managed runtime 引入的接缝；生产路径全仓恒传 `None`（`yi-agent-runtime/src/bootstrap.rs:375,377,380`、`yi-agent-mcp/src/lib.rs:96`）。
  - 全仓唯一实现是 `yi-agent-mcp/tests/managed_stdio_process.rs` 的测试 fake `RecordingLauncher`。
- **改动**：
  - 删除 `yi-agent-mcp/src/manager.rs` 中的 `StdioLauncher` trait、`LaunchedStdio` 结构体、`McpManager.launcher` 字段、`McpManager::launcher()` 私有方法。
  - 折叠 3 个 `_with` 包装：
    - 删除 `McpManager::empty_with_launcher`，保留 `McpManager::empty()`。
    - 删除 `McpManager::load_and_probe_with`，保留 `McpManager::load_and_probe(cfg, workdir)`。
    - 删除 `yi-agent-mcp/src/lib.rs` 的 `register_mcp_tools_with` 与 `LaunchedStdio`/`StdioLauncher` re-export，保留 `register_mcp_tools(registry, workdir)`。
  - 从 `manager.rs` 的 `connect`、`probe_tools`、`acquire_client` 移除 `launcher` 参数，`Transport::Stdio` 分支直接走 `TokioChildProcess::new(cmd)`。
  - 更新 `yi-agent-runtime/src/bootstrap.rs:375-380` 改调 `register_mcp_tools` 与 `McpManager::empty()`。
  - 删除 `yi-agent-mcp/tests/managed_stdio_process.rs`。
  - 同步更新 `docs/project-management/yi-agent-mcp.md`：第 55 行去掉 `empty_with_launcher` 与受管运行时描述；第 70-77 行状态改为 `[-]`（已放弃，注明已随历史接缝清理），并同步更新 `docs/project-management/README.md` 的 `yi-agent-mcp` 计数（`5 / 6`）。

#### A3. Remove `DriverGate`

- **现状**：
  - `yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs:258-264` 定义 `pub(crate) trait DriverGate: Send + Sync`。
  - 全仓 0 实现（连测试 impl 都没有）；6 处 `ServeLauncher` 构造点全部传 `driver_gate: None`（`transport/mod.rs:1009,1240`、`lead_actions.rs:547`、`tick.rs:310`、`single_project.rs:378`、`session_driver_tests.rs:97`）。
- **改动**：
  - 删除 `session_driver.rs:258-264` 的 `DriverGate` trait 及上方专属于它的 doc 注释。
  - 删除 `server/driver/launcher.rs:148` 的 `driver_gate` 字段及 `:185-188` 的 `if let Some(gate)` 死分支。
  - 删除上述 6 处构造点的 `driver_gate: None` 及 `tick.rs:309` 的过时注释。

#### A4. Remove `UnavailableWorkspaceService`

- **现状**：
  - `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs:841-865` 定义 `pub struct UnavailableWorkspaceService` 及其 `WorkerWorkspaceService` impl。
  - 全仓 0 引用（主仓库与所有 crate、测试均未使用）。
- **改动**：
  - 删除 `UnavailableWorkspaceService` 定义与 impl。**保留** `WorkerWorkspaceService` trait 及其测试/生产实现。

#### A5. Remove `Clock::mono_trusted()` Dead Method

- **现状**：
  - `yi-agent-rs/crates/yi-agent-power/src/clock.rs:105` 在 `pub trait Clock` 上定义了 `fn mono_trusted(&self) -> bool;`。
  - 全仓 0 生产调用点；`SystemClock::sample()` 内部直接访问 `state.guard.trusted()`；单元测试 `three_consecutive_suspects_flip_mono_trusted` 与 `trust_never_returns_after_a_flip` 直接测试 `TrustGuard::trusted()`。
  - 该死方法强迫 5 个 `Clock` impl 全部实现空壳（`clock.rs:199`、`supervisor.rs:153`、`power_guard.rs:246,609`、`power_busy.rs:933`）。
- **改动**：
  - 从 `Clock` trait 移除 `mono_trusted`，并删除上述 5 处实现。`Clock::sample(&self) -> Option<Stamp>` 与 `Stamp` newtype 保持不变。

#### A6. Simplify `yi-agent-store::deadline::Deadline` (Remove `Clock` & `MonotonicClock`)

- **现状**：
  - `yi-agent-rs/crates/yi-agent-store/src/deadline.rs:24-52` 定义 `pub trait Clock` 与 `pub struct MonotonicClock`，`Deadline` 内部持有 `Arc<dyn Clock>`。
  - 全仓 0 个外部 `with_clock` 调用，0 个测试实现，所有调用方只使用 `Deadline::after(budget)`。
- **改动**：
  - 删除 `Clock` trait、`MonotonicClock` 结构体、`Deadline::with_clock`。
  - `Deadline` 简化为：
    ```rust
    #[derive(Clone, Copy)]
    pub struct Deadline {
        expires_at: Instant,
    }
    ```
  - 保留 `Deadline::after(budget: Duration) -> Self`（使用 `Instant::now().checked_add(budget)` 防止极端大 `Duration` 溢出，或保持饱和语义）、`remaining(&self) -> Duration`（`self.expires_at.saturating_duration_since(Instant::now())`）、`clamp(&self, ask: Duration) -> Duration`、`is_expired(&self) -> bool`、`Debug` impl。
  - 补充 3 个纯单测覆盖 `after` / `remaining` / `clamp` / `is_expired` 的零预算与饱和行为。

#### A7. Remove `CardsLen`

- **现状**：
  - `yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs:393-401` 定义私有 `trait CardsLen`，仅 `impl CardsLen for Board`，仅在同文件内部调用。
- **改动**：
  - 删除 `trait CardsLen` 与 `impl CardsLen for Board`，将调用处替换为 `board.cards().len()`。

---

### 3.2 Category B: Over-Engineered Probe Traits & TUI Test Wrapper Pyramid Folding

#### B1. Fold `PowerProbe` & `NetProbe` into `TickInput` Value Parameter

- **问题**：
  - `PowerProbe`（`probe.rs:12`）和 `NetProbe`（`probe.rs:46`）均为无状态单方法 trait，只在 `Supervisor::tick` 调用。
  - 为了它们，`Supervisor` 多出 2 个 `Box<dyn>` 字段，测试侧多出 `FixedPower`、`FixedNet`、`Battery`、`AlwaysOnline`、`BlockingPower` 5 个替身类型。
- **目标架构**：
  1. **`yi-agent-power/src/probe.rs`**：
     - 删除 `PowerProbe` 和 `NetProbe` trait。
     - 将 `on_ac(&self) -> bool` 改为 `SystemPowerProbe` 的固有公开方法（保留 `#[cfg(target_os = "macos")]` / `#[cfg(not(target_os = "macos"))]` 平台分支）。
     - 将 `state(&self) -> NetworkState` 改为 `SystemNetProbe` 的固有公开方法。
     - 保留 `NetworkState`、`InterfaceSnapshot`、`is_on_ac`、`is_virtual_interface`、`network_state` 及全部现有单元测试。
  2. **`yi-agent-power/src/supervisor.rs`**：
     - 新增公开值对象：
       ```rust
       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub struct TickInput {
           pub busy: bool,
           pub enabled: bool,
           pub on_ac: bool,
           pub network: NetworkState,
       }
       ```
     - `Supervisor::new(clock: Arc<dyn Clock>, assertion: Box<dyn Assertion>, enabled: bool) -> Self`（去掉 `power`、`net` 字段与参数）。
     - `Supervisor::tick(&mut self, input: TickInput)`：
       - `!input.enabled` 时立即 `self.policy.on_disabled(); self.release_if_held(); return;`（与原逻辑完全一致）。
       - `self.clock.sample()` 为 `None` 时同样早退。
       - 使用 `input.network` 做 `entered_unknown` 边沿日志判断与 `self.last_network_state` 更新。
       - 组装 `Snapshot { on_ac: input.on_ac, online: input.network.eligible(), busy: input.busy }` 交给 `self.policy.decide`。
     - 更新 `supervisor.rs` 内所有单元测试：删除 `FixedPower` / `FixedNet`，直接传 `TickInput`。
  3. **`yi-agent-app-server/src/power_guard.rs`**：
     - `PowerGuard::spawn(enabled, grace_secs)` 仍在 worker 线程内构造 `SystemClock`、`SystemPowerProbe`、`SystemNetProbe`、`platform_assertion`。
     - `PowerGuard::spawn_with_factory` 增加采样闭包参数 `sample_env: S`（`S: FnMut() -> (bool, NetworkState) + Send + 'static`），或由 `factory` 返回 `(Supervisor, S)`：
       - **选用签名**（更贴合"所有平台对象在 worker 线程内构造"的不变量）：
         ```rust
         pub(crate) fn spawn_with_factory<F, S, A>(
             initial: GuardInputs,
             factory: F,
             after_tick: A,
         ) -> Self
         where
             F: FnOnce() -> (Supervisor, S) + Send + 'static,
             S: FnMut() -> (bool, NetworkState) + 'static,
             A: FnMut(GuardInputs) + Send + 'static,
         ```
       - 在 `run_worker` 中：
         - 当 `snapshot.enabled` 为 `true` 时调用 `(on_ac, network) = sample_env()`，再调用 `supervisor.tick(TickInput { busy: snapshot.busy, enabled: true, on_ac, network })`。
         - 当 `snapshot.enabled` 为 `false` 时**不调用 `sample_env()`**（保持与原 `Supervisor::tick` 早退时不触发 OS FFI 探针完全一致），直接传 `TickInput { busy: snapshot.busy, enabled: false, on_ac: true, network: NetworkState::Unknown }`。
       - 原 `BlockingPower` 并发测试（`sleep_hardening_drop_during_blocked_tick_waits_and_releases_once`）改为在 `sample_env` 闭包中发送 `entered_tx` 并等待 `barrier.wait()`，**100% 保留 Drop-during-tick 竞态验证**。
       - 删除测试替身 `Battery`、`AlwaysOnline`、`BlockingPower`。
  4. **`yi-agent-app-server/src/power_busy.rs`**：
     - 同步移除 `mono_trusted` 实现（A5）；若涉及 `Supervisor::new` 或 `PowerGuard`，同步适配新签名。

#### B2. Collapse TUI 4-Layer Test Wrapper Pyramid into `TuiTestHarness`

- **问题**：
  - `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs` 存在 4 层 `#[cfg(test)]` 转发函数，全部带有 `#[allow(clippy::too_many_arguments)]`：
    1. `run_tui_with_backend_and_events`（252 行）
    2. `run_tui_with_backend_and_events_themed`（285 行）
    3. `run_loop`（970 行）
    4. `run_loop_with_side`（1015 行）
  - 这些函数共约 140 行机械转发，且 `run_loop_with_side` 为了把 `&mut HistoryState` / `&mut InputLine` / `&mut TitleHandle` 塞进 `TuiApp` 再拿出来，来回做了 6 次 `std::mem::take` / `std::mem::replace`。
  - `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` 对这 4 个函数共有 51 处调用（grep 命中 75 行含定义与注释）。
- **目标架构**：
  - **保留 `EventSource` trait 不动**。
  - 在 `yi-agent/src/tui/app/mod.rs` 的 `#[cfg(test)]` 模块中新增 `TuiTestHarness` 和 `TuiTestRun`：
    ```rust
    #[cfg(test)]
    pub(crate) struct TuiTestRun {
        pub(crate) dropped: usize,
        pub(crate) history: HistoryState,
        pub(crate) input: InputLine,
        pub(crate) title: crate::tui::title::TitleHandle,
    }

    #[cfg(test)]
    pub(crate) struct TuiTestHarness<'a> {
        agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
        channels: TuiChannels,
        is_running: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
        config: &'a TuiConfigSnapshot,
        catalog: &'a yi_agent_runtime::models::ModelCatalog,
        theme: TuiTheme,
        model: String,
        history: Option<HistoryState>,
        input: Option<InputLine>,
        title: crate::tui::title::TitleHandle,
        process_manager: Option<std::sync::Arc<yi_agent_tools::ProcessManager>>,
        workdir: Option<std::path::PathBuf>,
        mcp: Option<std::sync::Arc<yi_agent_mcp::McpManager>>,
        side_runtime: SideRuntime,
        context_inspector: Option<&'a std::sync::Arc<yi_agent_core::ContextInspector>>,
        session_seed: TuiSessionSeed,
    }
    ```
  - 构造器与链式配置方法：
    - `TuiTestHarness::new(agent_rx, channels, is_running, config, catalog) -> Self`（5 个参数，无需 `#[allow(clippy::too_many_arguments)]`；默认值：`theme = TuiTheme::DARK`、`model = "test-model"`、`title = TitleHandle::disabled()`、`side_runtime = SideRuntime::disabled()`、`session_seed = TuiSessionSeed::default()`、`process_manager = ProcessManager::new(temp_dir)`、`workdir = temp_dir`、`mcp = McpManager::empty()`）。
    - 链式覆写：`.theme(...)`、`.model(...)`、`.history(...)`、`.input(...)`、`.title(...)`、`.process_manager(...)`、`.workdir(...)`、`.mcp(...)`、`.side_runtime(...)`、`.context_inspector(...)`、`.session_seed(...)`。
    - 执行方法：`.run<B: Backend, E: EventSource>(self, terminal: &mut Terminal<B>, events: &E) -> std::io::Result<TuiTestRun>`：直接构造 `TuiApp`（替换掉 11 参数的 `TuiApp::for_test`），跑 `app.run(terminal, events)`，并把 `app.main_history`、`app.main_input`、`app.io.title` 与 `dropped` 打包在 `TuiTestRun` 中返回。
    - 可选便捷方法：`.run_ok(...)` 不引入，保持 `run(...) -> std::io::Result<TuiTestRun>` 单一出口，清晰明了。
  - 在 `tests.rs` 中将 51 处调用分批迁移到 `TuiTestHarness`：
    - 批次 1：迁移 33 处 `run_tui_with_backend_and_events` / `run_tui_with_backend_and_events_themed` 调用。
    - 批次 2：迁移 18 处 `run_loop` / `run_loop_with_side` 调用。
  - 迁移完成后删除 4 个包装函数及 11 参数的 `TuiApp::for_test`，消除 5 处 `#[allow(clippy::too_many_arguments)]`。

---

## 4. Global Constraints

- 所有代码修改不得改变任何生产运行时行为（纯清理与结构等价重构）。
- 遵循 `CLAUDE.md` 分支规范：严禁在 `main` 上直接改代码；实现阶段在独立 worktree 中执行。
- 保留所有 §2 所列承重边界与测试保真度，不得为了凑精简而删除有效行为测试（唯一允许删除的测试文件是被删除死抽象自身的 `yi-agent-mcp/tests/managed_stdio_process.rs` 与 `yi-agent/src/llm_prefix.rs` 内嵌单测）。
- 每个 commit 必须遵循 conventional commits 风格，首行 <= 72 字符，不含 `Co-Authored-By` 行。
- 提交前执行 `cargo fmt --all`；全部任务完成后在 `yi-agent-rs/` 下执行 `just ci` 全绿（24 项门禁）。

---

## 5. Verification Strategy

- **分 crate 增量验证**：每个 Task 完成后执行对应 crate 的 `just test-crate <crate>`。
- **符号清零验证**：用 `rg` 确认被删除的符号（`PrefixExtractor`、`LlmPrefixExtractor`、`StdioLauncher`、`LaunchedStdio`、`DriverGate`、`UnavailableWorkspaceService`、`mono_trusted`、`MonotonicClock`、`CardsLen`、`PowerProbe`、`NetProbe`、`run_tui_with_backend_and_events`、`run_loop_with_side`）在 `yi-agent-rs/crates/` 下匹配数为 0。
- **全量门禁**：`cd yi-agent-rs && cargo fmt --all && just ci` 全部通过。
