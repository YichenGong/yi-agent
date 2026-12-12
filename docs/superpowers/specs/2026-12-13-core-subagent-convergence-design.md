# Core 与 Subagent 核心状态与循环收敛设计

- **日期**：2026-12-13
- **状态**：待评审
- **涉及 crate**：`yi-agent-core`、`yi-agent-subagent`（及 `yi-agent-store`、`yi-agent-app-server` 的最小调用点适配）

## 1. 背景与问题陈述

全仓架构审计显示，`yi-agent-core` 与 `yi-agent-subagent` 的整体分层方向正确（`core` 不反向依赖 `subagent`），但核心状态与执行循环存在四类明显的 under-design 与局部 over-design 债务：

1. **`AgentSupervisor` 以 13 张平行 `HashMap<TaskId, _>` 存储单任务状态**（`yi-agent-core/src/subagent/supervisor.rs:113-146`）：没有 `TaskRecord` 聚合实体，每新增一个 per-task 属性就要补字段、getter/setter 与 hydration 路径；同时在已有 `SpawnError`/`WorkerStartError` 等强类型错误的模块中，仍有 29 个公开方法返回 `Result<_, String>`。
2. **`WorkerWorkspaceProvider` 与 `WorkerWorkspaceRegistry` 无必要地一分为二**（`yi-agent-core/src/subagent/worker.rs:765,798`）：两者在运行时总成对出现，且全仓唯一生产实现是 `DaemonWorkspaceService`（`yi-agent-subagent/src/lib.rs:716,782`）。
3. **`Agent` 的 `think_phase` 是 590 行、15 参数的过程式巨函数**（`yi-agent-core/src/agent.rs:1462-2051`）：在一个函数体内同时耦合了 provider admission、safe-point 热配置与请求快照构建、流消费与取消/超时检测、错误分类与退避、turn-lease 释放顺序控制以及终态事件发射；`act_phase`（258 行）与 `run_loop`（305 行）同属一套散装参数透传。
4. **`yi-agent-subagent/src/lib.rs` 的启动函数过长且委托工具成对重复**：`start_with_provider_turn_gate`（`:957-1466`，510 行）把配置刷新、沙箱/工具装配、worker 线程启动与事件泵混在一起；`DaemonSendMessageTool` / `DaemonApplicationSendMessageTool` 与 `DaemonSpawnAgentTool` / `DaemonApplicationSpawnAgentTool` 两对工具核心逻辑仅差 8~22 行，并存在纯转发别名 `register_attached_root_tools_in_thread`。

## 2. 目标与非目标

### 目标
- **纯内部重构、零行为变化**：对外 wire 协议、SQLite/JSON 持久化 schema、模型可见的 tool name/description/JSON schema、日志与错误文本保持行为等价。
- **收敛单任务状态**：将 `AgentSupervisor` 的 13 张平行 map 收敛为单一 `HashMap<TaskId, TaskRecord>`，并把 29 处 `Result<_, String>` 收敛为结构化 `SupervisorError`。
- **合并成对 workspace trait**：将 `WorkerWorkspaceProvider` 与 `WorkerWorkspaceRegistry` 合并为单一 `WorkerWorkspaceService`。
- **拆解 `agent.rs` 巨型过程**：引入内部 `RunContext` 与 `TurnState`，把 `think_phase` 拆分为职责单一的 4 个子阶段函数，通过只读 policy 视图替代散装 config 访问。
- **拆解 `yi-agent-subagent` 启动路径与重复工具**：将 `start_with_provider_turn_gate` 拆为 `worker_launch.rs` 的准备/运行两阶段，将两对重复委托工具收敛到 `delegation_tools.rs` 的 `DelegationDialect` 单一实现，移除纯转发别名。

### 非目标
- **不改 `AgentConfig` 的 19 个公开字段结构**：全仓 6 个 crate 存在 80+ 处 `AgentConfig { .. }` 字面量构造，分组改造属于独立的大范围 API 升级，不在本 spec 范围内。
- **不改 `yi-agent-store/src/runtime.rs` 的 `RuntimeCoordinator` 内部拆分**（仅适配合并后的 `WorkerWorkspaceService` 与 `SupervisorError`）。
- **不新增或改变任何工具 schema、RPC 方法或持久化表结构**。

## 3. 详细设计

### 3.1 `AgentSupervisor` 状态收敛（`yi-agent-core/src/subagent/supervisor.rs`）

引入私有实体 `TaskRecord`，聚合所有按 `TaskId` 索引的字段：

```rust
struct TaskRecord {
    task: AgentTask,
    objective: String,
    workspace_mode: Option<ChildWriteMode>,
    inherited_sandbox: Option<InheritedSandbox>,
    extra_roots: Option<Vec<PathBuf>>,
    fork_messages: Option<Vec<Message>>,
    /// `None` 表示未设置 workdir；`Some(None)` 表示显式清空（与旧 `HashMap<TaskId, Option<PathBuf>>` 等价）。
    workdir: Option<Option<PathBuf>>,
    model: Option<String>,
    children: Vec<TaskId>,
    mailbox: Mailbox,
    worker: Option<WorkerHandle>,
    completion_report: Option<String>,
    worker_message_capability: Option<String>,
}
```

`AgentSupervisor` 结构体收敛为图级状态 + 单一记录表：

```rust
pub struct AgentSupervisor {
    root_task_id: TaskId,
    max_direct_children: usize,
    records: HashMap<TaskId, TaskRecord>,
    pending_user_override_acks: Vec<(TaskId, super::task::MessageId)>,
    events: Vec<SupervisorEvent>,
    updates: watch::Sender<u64>,
    closed_containers: HashSet<TaskId>,
}
```

**关键约束与借用处理**：
- `TaskRecord::new(task, objective)` 统一初始化 `children: Vec::new()` 与 `mailbox: Mailbox::default()`，确保任何进入 `records` 的任务天生拥有完整记录，消除旧代码中 `tasks` 与 `mailboxes`/`objectives` 可能失步的隐患。
- 涉及同时读写两个 `TaskId`（如 `spawn_child` 同时写 parent 的 `children` 并插入 child，或消息投递校验 sender 后写 recipient 的 `mailbox`）的方法，采用**两阶段短借用**：先只读校验并提取所需值（如继承的 `extra_roots`/`inherited_sandbox`），释放引用后再执行单 key `get_mut` 或 `insert`。
- 所有现有公开查询/修改方法签名保持不变（除错误返回类型按 3.2 升级外）。

### 3.2 结构化 `SupervisorError`（`yi-agent-core/src/subagent/supervisor.rs`）

定义公开错误枚举：

```rust
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SupervisorError {
    #[error("unknown task {0}")]
    TaskNotFound(TaskId),
    #[error("session container {0} is closed")]
    SessionClosed(TaskId),
    #[error("{detail}")]
    InvalidState { task_id: Option<TaskId>, detail: String },
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Worker(String),
}
```

规则：
- `supervisor.rs` 中全部 29 个 `Result<_, String>` 方法（以及私有辅助 `reduce_watchdog_event`）统一返回 `Result<_, SupervisorError>`。
- 各分支构造的 `Display` 文本与现有错误字符串保持语义一致，避免破坏现有日志断言和 IPC 错误文案。
- `yi-agent-store/src/runtime.rs` 中调用点通过 `.map_err(|e| ...)` 或 `From<SupervisorError>` 适配到 `RuntimeError`，不改变 `RuntimeError` 的对外错误码。

### 3.3 合并 Workspace Trait（`yi-agent-core/src/subagent/worker.rs`）

将 `WorkerWorkspaceProvider`（3 方法）与 `WorkerWorkspaceRegistry`（4 方法）合并为单一 trait `WorkerWorkspaceService: Send + Sync`，包含 7 个方法：
- `in_place_workspace`
- `workspace_in`
- `read_only_workspace`（保留默认返回 `Err(WorkerError::Startup(...))`）
- `register_prepared`（默认空操作 `{ let _ = workspace; }`）
- `prepared_workspace_for_workdir`（默认返回 `None`）
- `observe_workdir`（保留默认返回 `Err(WorkerError::Startup(...))`）
- `inspect_delivery`（保留默认返回 `Err(WorkerError::Startup(...))`）

配套调整：
- `UnavailableWorkspaceProvider` 重命名为 `UnavailableWorkspaceService` 并实现 `WorkerWorkspaceService`（在 `worker.rs` 中可移除双 trait 分别实现的样板）。
- `yi-agent-subagent/src/lib.rs` 中 `DaemonWorkspaceService` 由两个 `impl` 块合并为一个 `impl WorkerWorkspaceService for DaemonWorkspaceService`。
- `yi-agent-store/src/runtime.rs` 中 `workspace_service`、`session_workspace_services`、`workspace_registry_for` 等字段与访问器统一收口为 `Option<Arc<dyn WorkerWorkspaceService>>`（消除 `workspace_provider_for` / `workspace_registry_for` 重复访问器）。
- 同步更新 `yi-agent-store/tests/*.rs` 中引用旧 trait 名的 7 个集成测试文件。

### 3.4 `Agent` 运行上下文与 `think_phase` 拆解（`yi-agent-core/src/agent.rs`）

1. **只读 Policy 视图（不改 `AgentConfig` 字段）**：
   - 在 `agent.rs` 内部为 `AgentConfig` 提供 `retry_policy(&self) -> RetryPolicy`（聚合 `think_idle_timeout`、`think_stall_retry_limit`、`think_stall_backoff_base`、`provider_error_retry_limit`）与 `request_budget(&self) -> RequestBudget`（聚合字节软硬上限、图片上限与 `image_downscaler`）。
   - `AgentConfig` 全部 19 个公开字段与 `Default` 实现保持原样，零破坏性变更。

2. **内部 `RunContext<'a>` 与 `TurnState`**：
   - `RunContext<'a>` 持有单次 `run_loop` 期间不变的共享引用：`tx`、`inbox`、`session`、`provider`、`tools`、`config`、`cancel_token`、`provider_turn_gate`、`live_settings`、`effective_config`。
   - `TurnState` 持有跨轮可变状态：`messages: Vec<Message>`、`turn: u32`、`payload_leases: Vec<BudgetLease>`、`call_seq: u32`。
   - `think_phase(&ctx, &mut state, pre_iteration)` 与 `act_phase(&ctx, &mut state, ...)` 参数降至 3~4 个，彻底移除 `#[allow(clippy::too_many_arguments)]`。

3. **`think_phase` 拆分为 4 个阶段子函数**：
   - `acquire_provider_turn(ctx: &RunContext<'_>) -> Result<Option<ProviderTurnLease>, ThinkOutcome>`：执行 `provider_turn_gate.acquire()` 与 `cancel_token.cancelled()` 的 `select!`，取消时 flush 未消费消息并发射 `AgentEvent::Cancelled`。
   - `prepare_think_request(ctx: &RunContext<'_>, state: &mut TurnState, pre_iteration: Option<&LiveAgentSnapshot>) -> Result<(ProviderRequest, Vec<BudgetLease>, Option<Duration>), ThinkOutcome>`：在首次 admission 后的 safe-point 读取热配置、执行 `preserve_thinking` 历史轮剥离与请求体/图片投影，返回唯一一次构建的 `ProviderRequest`。
   - `consume_think_stream(ctx: &RunContext<'_>, stream: ProviderStream, idle_timeout: Option<Duration>) -> StreamAttemptOutcome`：处理流式事件累积、`cancel_token` 取消与 `idle_timeout` 超时检测。
   - `handle_think_retry(ctx: &RunContext<'_>, failure: RetryableFailure, stall_retries: &mut u16) -> RetryDecision`：判断重试预算、发射 `AgentEvent::ProviderRetry`、计算指数退避时长（`base * 2^(n-1)`，上限 30s）。

**必须保持的 3 条硬不变式**：
1. **Lease 释放先于退避等待**：`think_phase` 主循环在进入 `tokio::select! { _ = sleep(delay) => .., _ = cancel_token.cancelled() => .. }` 之前，必须显式 `drop(provider_turn_lease)`，绝不占用并发槽位休眠。
2. **语义请求只构一次**：`operation: Option<ProviderRequest>` 在首次 admission 成功后的 safe-point 构建一次，后续 transport/stall 重试必须复用同一 `operation` 快照，不重新拉取配置或重建 prompt。
3. **单一重试预算**：stall 重试与 provider rejection（429/5xx/network）共享同一个 `stall_retries` 计数与上限，保证单轮最坏重试次数有界。

### 3.5 `yi-agent-subagent` 启动拆解与委托工具收敛

新增两个内部子模块，缩小 `yi-agent-subagent/src/lib.rs` 的生产代码密度：

1. **`yi-agent-subagent/src/worker_launch.rs`**：
   - 定义 `WorkerLaunchPlan` 结构体，封装 `resolve_worker_plan` 的全部准备产物（`provider`、`config`、`workspace`、`worker_tools`、`runtime_socket`、`cancellation`、`objective`、`initial_user_messages`、`fork_messages`、`task_id`、`session_id` 等）。
   - `resolve_worker_plan(factory: &DaemonAgentWorkerFactory, request: WorkerStart) -> Result<WorkerLaunchPlan, WorkerError>`：纯同步准备阶段，负责 `WorkerRefresh` 角色路由解析、`task_model_recorder` 回写、计算 `effective_sandbox`、组装 `worker_tools` 与覆盖 `config.model` / `config.system_prompt`。不启动任何线程，可直接单元测试。
   - `spawn_worker_thread(plan: WorkerLaunchPlan, provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>) -> Result<WorkerHandle, WorkerError>`：创建 `WorkerHandle`、起独立 worker 线程、构造 `Agent` 并驱动事件循环。
   - `DaemonAgentWorkerFactory::start_with_provider_turn_gate` 缩减为清晰的 2 步编排。

2. **`yi-agent-subagent/src/delegation_tools.rs`**：
   - 定义协议方言枚举：
     ```rust
     pub(crate) enum DelegationDialect {
         Worker {
             sandbox: yi_agent_tools::SandboxMode,
         },
         Application {
             controller: yi_agent_tools::SandboxController,
             thread_id: Option<String>,
         },
     }
     ```
   - 合并 `DaemonSendMessageTool` + `DaemonApplicationSendMessageTool` → 单一 `DaemonSendMessageTool { root: Arc<ThreadRoot>, dialect: DelegationDialect }`：
     - 保持 `Worker` 与 `Application` 各自的 description/schema 与 IPC 变体（`IpcRequest::SendMessage` vs `IpcRequest::SendApplicationMessage`）完全一致。
   - 合并 `DaemonSpawnAgentTool` + `DaemonApplicationSpawnAgentTool` → 单一 `DaemonSpawnAgentTool { root: Arc<ThreadRoot>, dialect: DelegationDialect, caller: CallerContext }`：
     - 沙箱来源由 `dialect.effective_sandbox()` 统一提供（`Worker` 取静态 `sandbox`，`Application` 取 `controller.effective()`）；
     - 请求构造由 `dialect.build_spawn_request(...)` 统一分发（`IpcRequest::SpawnChild` vs `IpcRequest::SpawnApplicationChild`）。
   - 移除 `lib.rs` 中纯转发别名 `register_attached_root_tools_in_thread`，并将 `yi-agent-app-server` 中的 2 处调用（`server/assembly.rs:258`、`server/thread_index.rs:227`）及 4 处注释统一改为 `register_application_subagent_tools_in_thread`。

## 4. 风险与缓解

| 风险 | 缓解措施 |
|---|---|
| `TaskRecord` 合并后，多任务操作触发 Rust 可变借用冲突 | 严格采用"先只读提取/校验 → 释放借用 → 单 key 写入"的两阶段模式；编译期即验证 |
| `SupervisorError` 的 `Display` 文案变化导致下游测试或日志断言失败 | 每个错误变体与原字符串逐条核对后再切换，先跑 `yi-agent-core` 与 `yi-agent-store` 全部单测 |
| `think_phase` 拆解时破坏 `provider_turn_lease` 释放顺序或请求快照语义 | 明确以函数边界与作用域强制 `drop(provider_turn_lease)` 在 backoff 之前，并用现有及新增单测锁定该顺序 |
| `DelegationDialect` 合并后漏传 `capability` 或 `thread_id` | 为 `Worker` / `Application` 两种方言分别编写请求构造单元测试，断言每个字段 |

## 5. 验收标准

1. `AgentSupervisor` 不再包含 13 张平行 `HashMap<TaskId, _>`，仅保留 `records: HashMap<TaskId, TaskRecord>`；公开方法不再返回 `Result<_, String>`。
2. `WorkerWorkspaceProvider` 与 `WorkerWorkspaceRegistry` 合并为单一 `WorkerWorkspaceService`，全仓无残留旧 trait 名。
3. `agent.rs` 的 `think_phase` 与 `act_phase` 不再携带 `#[allow(clippy::too_many_arguments)]`，`think_phase` 主函数行数控制在 150 行以内，3 条硬不变式有对应测试覆盖。
4. `yi-agent-subagent` 拆出 `worker_launch.rs` 与 `delegation_tools.rs`，消除 `Daemon*Tool` / `DaemonApplication*Tool` 两对重复实现及 `register_attached_root_tools_in_thread` 别名。
5. `yi-agent-rs/` 下 `cargo fmt --all -- --check`、`just test-affected` 与 `just ci` 全绿。
