# Core & Subagent State and Loop Convergence Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Converge core and subagent internal state, error types, execution loops, and delegation tools without changing external wire protocols, persistence schemas, or `AgentConfig` public fields.

**Architecture:** Refactor in six incremental, independently testable tasks across `yi-agent-core` and `yi-agent-subagent` (with minimal caller adaptations in `yi-agent-store` and `yi-agent-app-server`): consolidate `AgentSupervisor`'s 13 parallel maps into `TaskRecord`, replace 29 `Result<_, String>` signatures with `SupervisorError`, merge `WorkerWorkspaceProvider` + `WorkerWorkspaceRegistry` into `WorkerWorkspaceService`, split `agent.rs::think_phase` using `RunContext`/`TurnState`, extract `yi-agent-subagent`'s `worker_launch.rs`, and unify duplicate delegation tools into `delegation_tools.rs`.

**Tech Stack:** Rust 2024 edition (MSRV 1.89), `tokio`, `thiserror = "2"`, `async-trait`, `serde_json`, `cargo nextest` / `just ci`.

## Global Constraints

- Pure internal refactoring: **zero** wire protocol changes, **zero** SQLite/JSON persistence schema changes, **zero** tool name/description/JSON schema changes.
- **Do not modify `AgentConfig`'s 19 public fields or `Default` implementation** (80+ struct literals across 6 crates).
- Preserve all three `think_phase` invariants: (1) `drop(provider_turn_lease)` before retry backoff sleep; (2) build semantic `ProviderRequest` snapshot once after first admission and reuse on retries; (3) stall retries and provider-error retries share a single `stall_retries` budget.
- Keep `SupervisorError` `Display` messages semantically consistent with prior `String` errors so downstream logs and tests remain intact.
- Run `cargo fmt --all` and `just ci` (in `yi-agent-rs/`) before finalizing.

---

## File Map

| File | Responsibility |
|---|---|
| `yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs` | Replace 13 per-`TaskId` maps with `TaskRecord`; introduce `SupervisorError` |
| `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs` | Merge `WorkerWorkspaceProvider` + `WorkerWorkspaceRegistry` into `WorkerWorkspaceService`; rename `UnavailableWorkspaceProvider` -> `UnavailableWorkspaceService` |
| `yi-agent-rs/crates/yi-agent-core/src/agent.rs` | Add internal `RetryPolicy`/`RequestBudget` views, `RunContext`, `TurnState`; split `think_phase` into 4 helper stages; remove `#[allow(clippy::too_many_arguments)]` from `think_phase` & `act_phase` |
| `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` + `tests/*.rs` | Adapt to `SupervisorError` and merged `WorkerWorkspaceService` |
| `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs` (new) | Extract `WorkerLaunchPlan`, `resolve_worker_plan`, and `spawn_worker_thread` from `lib.rs` |
| `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs` (new) | Unify `DaemonSendMessageTool` + `DaemonSpawnAgentTool` via `DelegationDialect` |
| `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` | Wire `worker_launch` and `delegation_tools`, merge `DaemonWorkspaceService` impl, remove `register_attached_root_tools_in_thread` alias |
| `yi-agent-rs/crates/yi-agent-app-server/src/server/{assembly.rs,thread_index.rs,delegation.rs,driver/turn_driver.rs}` | Replace `register_attached_root_tools_in_thread` calls & comments with `register_application_subagent_tools_in_thread` |

---

### Task 1: Consolidate `AgentSupervisor` 13 Parallel Maps into `TaskRecord`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs`

**Interfaces:**
- Consumes: existing `AgentTask`, `ChildWriteMode`, `InheritedSandbox`, `Mailbox`, `WorkerHandle`, `Message`, `TaskId`.
- Produces: private `struct TaskRecord` inside `supervisor.rs` and `records: HashMap<TaskId, TaskRecord>` on `AgentSupervisor`. All existing public method signatures remain unchanged in this task.

- [x] **Step 1: Add a unit test locking per-task record lifecycle consistency**

In `yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs` inside `#[cfg(test)] mod tests`, add a test verifying that spawning a child and setting model/workdir/fork_messages/extra_roots/completion_report keeps all getters consistent and clears `fork_messages` on `take_fork_messages`:

```rust
#[test]
fn task_record_keeps_all_per_task_attributes_in_sync() {
    let mut sup = AgentSupervisor::new_with_objective(
        RootSessionId::new("root-sess"),
        "root objective".into(),
    );
    let root = sup.root_task_id().clone();
    let child = sup
        .spawn_child(
            &root,
            "child objective".into(),
            ChildWriteMode::ReadOnly,
        )
        .expect("spawn child");

    sup.set_model(&child, "test-model".into());
    sup.set_workdir(&child, PathBuf::from("/tmp/child-work")).unwrap();
    sup.set_extra_roots(&child, vec![PathBuf::from("/tmp/extra")]);
    sup.set_fork_messages(&child, vec![Message::user("hi")]);

    assert_eq!(sup.objective(&child), Some("child objective"));
    assert_eq!(sup.model(&child), Some("test-model"));
    assert_eq!(sup.workdir(&child), Some(PathBuf::from("/tmp/child-work")).as_deref());
    assert_eq!(sup.extra_roots(&child).map(|r| r.len()), Some(1));
    assert_eq!(sup.take_fork_messages(&child).map(|m| m.len()), Some(1));
    assert!(sup.fork_messages(&child).is_none());
}
```

- [x] **Step 2: Run the new test to confirm baseline passes before refactor**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core --lib task_record_keeps_all_per_task_attributes_in_sync
```
Expected: PASS (establishes baseline behavior).

- [x] **Step 3: Introduce `TaskRecord` and replace the 13 `HashMap<TaskId, _>` fields**

Define `struct TaskRecord` above `AgentSupervisor`:

```rust
struct TaskRecord {
    task: AgentTask,
    objective: String,
    workspace_mode: Option<ChildWriteMode>,
    inherited_sandbox: Option<InheritedSandbox>,
    extra_roots: Option<Vec<PathBuf>>,
    fork_messages: Option<Vec<Message>>,
    workdir: Option<Option<PathBuf>>,
    model: Option<String>,
    children: Vec<TaskId>,
    mailbox: Mailbox,
    worker: Option<WorkerHandle>,
    completion_report: Option<String>,
    worker_message_capability: Option<String>,
}

impl TaskRecord {
    fn new(task: AgentTask, objective: String) -> Self {
        Self {
            task,
            objective,
            workspace_mode: None,
            inherited_sandbox: None,
            extra_roots: None,
            fork_messages: None,
            workdir: None,
            model: None,
            children: Vec::new(),
            mailbox: Mailbox::default(),
            worker: None,
            completion_report: None,
            worker_message_capability: None,
        }
    }
}
```

Replace the 13 maps in `AgentSupervisor` with `records: HashMap<TaskId, TaskRecord>`. Update all internal accesses:
- For single-task methods, look up via `self.records.get(task_id)` / `self.records.get_mut(task_id)`.
- For two-task methods (`spawn_child`, message delivery, `cancel_task_tree`, `reconcile_worker_events`), use a two-phase borrow: read/clone values from the first record and drop the borrow before mutating the second record.
- Note `workdir` preserves the 3-state semantics: `None` (unset), `Some(None)` (explicitly cleared), `Some(Some(path))` (set).
- Note `set_model` / `set_fork_messages` / `set_extra_roots` / `set_inherited_sandbox` / `set_worker_message_capability`: if `self.records.get_mut(task_id)` is `Some(rec)`, update the field directly (check whether any existing caller sets an attribute before `tasks.insert` — if none, update `rec`; if hydration inserts, ensure `records.entry(...)` creates/updates cleanly).

- [x] **Step 4: Run `yi-agent-core` tests**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core --lib subagent::supervisor
```
Expected: All `subagent::supervisor` unit tests PASS with zero warnings.

- [x] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs
git commit -m "refactor(core): consolidate AgentSupervisor parallel maps into TaskRecord"
```

---

### Task 2: Replace `supervisor.rs` `Result<_, String>` with Typed `SupervisorError`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (adapt callers of `supervisor.*` methods)

**Interfaces:**
- Produces: `pub enum SupervisorError` exported from `yi_agent_core::subagent::supervisor`.
- Consumes: `thiserror::Error` (already in `yi-agent-core/Cargo.toml`).

- [x] **Step 1: Add unit test asserting structured `SupervisorError` variants**

In `supervisor.rs` tests, add:

```rust
#[test]
fn supervisor_error_distinguishes_unknown_task_and_validation() {
    let mut sup = AgentSupervisor::new(RootSessionId::new("root-err"));
    let missing = TaskId::new("does-not-exist");

    let err = sup.start_task(&missing).unwrap_err();
    assert!(matches!(err, SupervisorError::TaskNotFound(ref id) if id == &missing));

    let root = sup.root_task_id().clone();
    let err = sup.set_objective(&root, "   ".into()).unwrap_err();
    assert!(matches!(err, SupervisorError::Validation(_)));
}
```

- [x] **Step 2: Run test to verify it fails (type does not exist yet)**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core --lib supervisor_error_distinguishes_unknown_task_and_validation
```
Expected: FAIL with `cannot find type SupervisorError`.

- [x] **Step 3: Define `SupervisorError` and migrate all 29 `Result<_, String>` methods**

In `supervisor.rs`, define:

```rust
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SupervisorError {
    #[error("unknown task {0}")]
    TaskNotFound(TaskId),
    #[error("session container {0} is closed")]
    SessionClosed(TaskId),
    #[error("{detail}")]
    InvalidState {
        task_id: Option<TaskId>,
        detail: String,
    },
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Worker(String),
}
```

Update every `Result<_, String>` signature in `supervisor.rs` (29 pub methods + private `reduce_watchdog_event`) to `Result<_, SupervisorError>`. Match existing error text in `Display` so string-based assertions in tests keep passing.

In `yi-agent-store/src/runtime.rs`, update call sites that previously mapped `String` errors into `RuntimeError` (typically `.map_err(|e| RuntimeError::...(e.to_string()))` or `impl From<SupervisorError> for RuntimeError` where appropriate).

- [x] **Step 4: Run tests across `yi-agent-core` and `yi-agent-store`**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core && cargo test -p yi-agent-store --lib
```
Expected: PASS.

- [x] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs yi-agent-rs/crates/yi-agent-store/src/runtime.rs
git commit -m "refactor(core): replace Result<_, String> with typed SupervisorError"
```

---

### Task 3: Merge `WorkerWorkspaceProvider` + `WorkerWorkspaceRegistry` into `WorkerWorkspaceService`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/{subagent_runtime_e2e.rs,runtime_coordinator.rs,subagent_fork_upload.rs,runtime_ipc.rs,subagent_fork_ipc.rs,restart_recovery.rs,live_admission.rs}`

**Interfaces:**
- Produces: `pub trait WorkerWorkspaceService: Send + Sync` and `pub struct UnavailableWorkspaceService` in `yi_agent_core::subagent::worker`.
- Removes: `WorkerWorkspaceProvider`, `WorkerWorkspaceRegistry`, `UnavailableWorkspaceProvider`.

- [x] **Step 1: Define unified `WorkerWorkspaceService` and `UnavailableWorkspaceService` in `worker.rs`**

In `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`:

```rust
pub trait WorkerWorkspaceService: Send + Sync {
    fn in_place_workspace(
        &self,
        root_session_id: &RootSessionId,
        task_id: &TaskId,
        attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError>;

    fn workspace_in(
        &self,
        task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError>;

    fn read_only_workspace(
        &self,
        _parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "workspace service does not support read-only tasks".into(),
        ))
    }

    fn register_prepared(&self, _workspace: &WorkerWorkspace) {}

    fn prepared_workspace_for_workdir(
        &self,
        _workdir: &std::path::Path,
    ) -> Option<WorkerWorkspace> {
        None
    }

    fn observe_workdir(
        &self,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "workspace service cannot observe a workdir".into(),
        ))
    }

    fn inspect_delivery(
        &self,
        _workspace: &WorkerWorkspace,
    ) -> Result<DeliveryReport, WorkerError> {
        Err(WorkerError::Startup(
            "workspace service cannot inspect deliveries".into(),
        ))
    }
}

#[derive(Debug, Default)]
pub struct UnavailableWorkspaceService;

impl WorkerWorkspaceService for UnavailableWorkspaceService {
    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "coding workspace service is unavailable".into(),
        ))
    }

    fn workspace_in(
        &self,
        _task_id: &TaskId,
        _workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        Err(WorkerError::Startup(
            "coding workspace service is unavailable".into(),
        ))
    }
}
```

- [x] **Step 2: Merge `DaemonWorkspaceService` impls in `yi-agent-subagent/src/lib.rs`**

Combine `impl WorkerWorkspaceProvider for DaemonWorkspaceService` and `impl WorkerWorkspaceRegistry for DaemonWorkspaceService` into a single `impl WorkerWorkspaceService for DaemonWorkspaceService`.

- [x] **Step 3: Update `yi-agent-store/src/runtime.rs` and its 7 integration tests**

In `runtime.rs`, replace `Arc<dyn WorkerWorkspaceProvider>` and `Arc<dyn WorkerWorkspaceRegistry>` fields/accessors with `Arc<dyn WorkerWorkspaceService>` (removing the redundant `workspace_registry_for` / `workspace_provider_for` split). Update all 7 test files in `yi-agent-store/tests/`.

- [x] **Step 4: Verify no old trait references remain and run tests**

Run:
```bash
cd yi-agent-rs && ! rg "WorkerWorkspace(Provider|Registry)|UnavailableWorkspaceProvider" crates/ && cargo test -p yi-agent-core -p yi-agent-store -p yi-agent-subagent
```
Expected: `rg` returns no matches; all tests PASS.

- [x] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs \
        yi-agent-rs/crates/yi-agent-subagent/src/lib.rs \
        yi-agent-rs/crates/yi-agent-store/
git commit -m "refactor(core): merge WorkerWorkspaceProvider and WorkerWorkspaceRegistry into WorkerWorkspaceService"
```

---

### Task 4: Introduce `RunContext`/`TurnState` and Split `think_phase` in `agent.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`

**Interfaces:**
- Consumes: `AgentConfig` (unchanged public fields).
- Produces: private `struct RetryPolicy`, `struct RequestBudget`, `struct RunContext<'a>`, `struct TurnState`, and 4 private helper functions (`acquire_provider_turn`, `prepare_think_request`, `consume_think_stream`, `handle_think_retry`).

- [x] **Step 1: Run existing invariant regression tests before touching `agent.rs`**

Run the existing unit & integration tests that pin all three `think_phase` invariants (lease release before retry backoff, single request snapshot after first admission, shared stall/provider-error retry budget):

```bash
cd yi-agent-rs && cargo test -p yi-agent-core --test live_agent_settings && cargo test -p yi-agent-core --lib retry
```
Expected: All tests PASS (establishes green baseline for all three invariants).

- [x] **Step 2: Add `RetryPolicy`/`RequestBudget` views, `RunContext`/`TurnState`, and decompose `think_phase`**

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
1. Add private read-only policy views on `AgentConfig`:
   ```rust
   struct RetryPolicy {
       idle_timeout: Option<std::time::Duration>,
       stall_retry_limit: u16,
       backoff_base: std::time::Duration,
       provider_error_retry_limit: u16,
   }

   impl AgentConfig {
       fn retry_policy(&self) -> RetryPolicy {
           RetryPolicy {
               idle_timeout: self.think_idle_timeout,
               stall_retry_limit: self.think_stall_retry_limit,
               backoff_base: self.think_stall_backoff_base,
               provider_error_retry_limit: self.provider_error_retry_limit,
           }
       }
   }
   ```
2. Define `RunContext<'a>` and `TurnState`:
   ```rust
   struct RunContext<'a> {
       tx: &'a EventTx,
       inbox: &'a Option<InboxHandle>,
       session: &'a Arc<Mutex<Session>>,
       provider: &'a Arc<dyn Provider>,
       tools: &'a Arc<ToolRegistry>,
       config: &'a AgentConfig,
       cancel_token: &'a CancellationToken,
       provider_turn_gate: &'a Option<Arc<dyn ProviderTurnGate>>,
       live_settings: &'a Option<Arc<dyn AgentSettingsSource>>,
       effective_config: &'a Arc<Mutex<AgentConfig>>,
       permission_checker: &'a Option<Arc<crate::permission::PermissionChecker>>,
       decision_rx: &'a Option<DecisionRx>,
       tool_call_tokens: &'a ToolCallTokens,
       children: &'a crate::managed_run::ChildTasks,
   }

   struct TurnState {
       messages: Vec<Message>,
       turn: u32,
       payload_leases: Vec<crate::run_budget::BudgetLease>,
       call_seq: u32,
   }
   ```
3. Refactor `think_phase(ctx: &RunContext<'_>, state: &mut TurnState, pre_iteration: Option<&LiveAgentSnapshot>) -> ThinkOutcome` and `act_phase(ctx: &RunContext<'_>, state: &TurnState, tool_uses: Vec<(String, String, Value)>) -> Option<ActOutcome>`, removing `#[allow(clippy::too_many_arguments)]` from both.
4. Extract the 4 cohesive helpers from `think_phase`:
   - `acquire_provider_turn(ctx)`
   - `prepare_think_request(ctx, state, pre_iteration)`
   - `consume_think_stream(ctx, stream, idle_timeout)`
   - `handle_think_retry(ctx, failure, &mut stall_retries)`
5. Keep `think_phase` body under 150 lines, with explicit `drop(provider_turn_lease);` immediately before any backoff sleep.

- [x] **Step 3: Run all `yi-agent-core` tests (unit + integration)**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-core
```
Expected: All unit tests and integration tests (`live_agent_settings`, `live_compact_settings`, `agent_tool_stream`, etc.) PASS.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "refactor(core): introduce RunContext/TurnState and decompose think_phase"
```

---

### Task 5: Extract `worker_launch.rs` from `yi-agent-subagent/src/lib.rs`

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`

**Interfaces:**
- Produces: `pub(crate) struct WorkerLaunchPlan`, `pub(crate) fn resolve_worker_plan(...) -> Result<WorkerLaunchPlan, WorkerError>`, `pub(crate) fn spawn_worker_thread(plan: WorkerLaunchPlan, provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>) -> Result<WorkerHandle, WorkerError>`.
- Consumes: `DaemonAgentWorkerFactory`, `WorkerStart`, `WorkerHandle`, `WorkerError`, `ProviderTurnGate`.

- [x] **Step 1: Create `worker_launch.rs` with `resolve_worker_plan` and unit test**

Create `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs`:
- Move the pure preparation slice of `start_with_provider_turn_gate` (`lib.rs:957-1080`) into `resolve_worker_plan(factory: &DaemonAgentWorkerFactory, request: WorkerStart) -> Result<WorkerLaunchPlan, WorkerError>`.
- Move the thread-spawning and worker event-loop slice (`lib.rs:1081-1466`) into `spawn_worker_thread(plan: WorkerLaunchPlan, provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>) -> Result<WorkerHandle, WorkerError>`.
- Add a unit test in `worker_launch.rs` verifying `resolve_worker_plan`:
  - Returns `Err(WorkerError::Startup("worker workspace assignment is required"))` when `request.workspace` is `None`.
  - Forces `SandboxMode::ReadOnly` when `request.workspace_mode == ChildWriteMode::ReadOnly` even if factory sandbox is permissive.

- [x] **Step 2: Wire `mod worker_launch;` into `yi-agent-subagent/src/lib.rs`**

In `lib.rs`, replace the 510-line body of `start_with_provider_turn_gate` with:

```rust
fn start_with_provider_turn_gate(
    &self,
    request: WorkerStart,
    provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
    match worker_launch::resolve_worker_plan(self, request) {
        Ok(plan) => Box::pin(async move {
            worker_launch::spawn_worker_thread(plan, provider_turn_gate)
        }),
        Err(error) => Box::pin(async move { Err(error) }),
    }
}
```

- [x] **Step 3: Run `yi-agent-subagent` tests**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent
```
Expected: All existing and new `worker_launch` tests PASS.

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs \
        yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "refactor(subagent): extract worker_launch module from start_with_provider_turn_gate"
```

---

### Task 6: Unify Duplicate Delegation Tools into `delegation_tools.rs` & Remove Alias

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs:258,277`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs:227`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/delegation.rs:4`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:104,380`

**Interfaces:**
- Produces: `pub(crate) enum DelegationDialect`, `pub(crate) struct DaemonSendMessageTool`, `pub(crate) struct DaemonSpawnAgentTool` (plus `DaemonInspectAgentTool`, `DaemonCancelAgentTool`, `DaemonWaitAgentTool`) in `delegation_tools.rs`.
- Removes: `DaemonApplicationSendMessageTool`, `DaemonApplicationSpawnAgentTool`, and the forwarding alias `pub fn register_attached_root_tools_in_thread`.

- [x] **Step 1: Create `delegation_tools.rs` with `DelegationDialect` and unit tests**

Create `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs`:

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

impl DelegationDialect {
    pub(crate) fn effective_sandbox(&self) -> yi_agent_tools::SandboxMode {
        match self {
            Self::Worker { sandbox } => *sandbox,
            Self::Application { controller, .. } => controller.effective(),
        }
    }

    pub(crate) fn build_send_message_request(
        &self,
        handle: &crate::binding::RuntimeHandle,
        recipient: String,
        message: String,
    ) -> yi_agent_store::ipc::IpcRequest {
        match self {
            Self::Worker { .. } => yi_agent_store::ipc::IpcRequest::SendMessage {
                session_id: handle.session_id.clone(),
                sender_task_id: handle.task_id.clone(),
                recipient_task_id: recipient,
                message,
            },
            Self::Application { .. } => yi_agent_store::ipc::IpcRequest::SendApplicationMessage {
                session_id: handle.session_id.clone(),
                sender_task_id: handle.task_id.clone(),
                capability: handle.capability.clone(),
                recipient_task_id: recipient,
                message,
            },
        }
    }
}
```

Similarly implement `build_spawn_request` on `DelegationDialect` returning `IpcRequest::SpawnChild` for `Worker` and `IpcRequest::SpawnApplicationChild` (including `capability` and `thread_id`) for `Application`. Keep `DaemonSendMessageTool::description()` and `schema()` matched on `self.dialect` so model-facing strings remain byte-identical.

Add unit tests in `delegation_tools.rs` verifying both `Worker` and `Application` dialects produce the exact expected `IpcRequest` variants with `capability` and `thread_id` populated only for `Application`.

- [x] **Step 2: Wire `delegation_tools` in `lib.rs` and remove `register_attached_root_tools_in_thread`**

- Move `DaemonInspectAgentTool`, `DaemonCancelAgentTool`, `DaemonWaitAgentTool`, `DaemonSendMessageTool`, `DaemonSpawnAgentTool`, and their shared parsers (`spawn_mode`, `spawn_workdir`, `spawn_model`, `spawn_role`, `spawn_sandbox`, `spawn_fork_token`, `spawn_outcome`) into `delegation_tools.rs`.
- Update `register_application_subagent_tools_in_thread` and worker tool registration to instantiate `DaemonSendMessageTool` / `DaemonSpawnAgentTool` with `DelegationDialect::Application { .. }` or `DelegationDialect::Worker { .. }`.
- Delete `register_attached_root_tools_in_thread` from `lib.rs`.
- Replace the 2 calls and 4 comments in `yi-agent-app-server/src/server/` with `register_application_subagent_tools_in_thread`.

- [x] **Step 3: Run full verification (`fmt`, `test-affected`, `ci`)**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-subagent -p yi-agent-app-server --lib && just ci
```
Expected: `just ci` exits 0 (all 24 gates green).

- [x] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/ \
        yi-agent-rs/crates/yi-agent-app-server/src/server/
git commit -m "refactor(subagent): unify delegation tools via DelegationDialect and drop alias"
```
