# Simplify Subagent Protocol: Remove Session Turn Fencing, Foreground Driver, and External Executor

Date: 2026-11-29
Status: Approved

## 1. Problem & Goal

With Phase 1 (`f3ede872`) merged, all entry points (desktop app-server, TUI, headless CLI, kanban runner) now run exclusively on the **Embedded** subagent runtime model. However, the subagent protocol and client stack still carry three heavy cross-process distrust layers originally built for the external managed-daemon architecture:

1. **Per-turn session delegation & turn fencing (~4,500+ lines):** Every conversation turn goes through `ThreadDelegation` + `TurnSlot` + `SessionHost` + `SessionTurnClient` to issue per-turn secrets (`BeginSessionTurn`), close them on exit (`EndSessionTurn`), run compensating closes on failure, refresh mid-turn on daemon generation switches, register/stop executions over `OpenSessionHostControl`, and serialize concurrent tool rebuilds. Because two tool paths coexist (fenced `SessionTurn*Tool` vs. root-capability `DaemonApplication*Tool`), all five delegation tools (`spawn_agent`, `send_message`, `wait_agent`, `inspect_agent`, `cancel_agent`) are implemented twice.
2. **Foreground driver & cross-frontend takeover arbitration (~6,500+ lines):** Frontends register leases, bind foreground drivers (`BindApplicationRootDriver`), push per-turn activity updates (`SetApplicationRootActivity` / `GetApplicationRootActivity`), and implement multi-step recovery/takeover confirmation (`PrepareApplicationRootRecovery`, `RecoverApplicationRoot`, `GetApplicationRootRecovery`) across `yi-agent-subagent`, `yi-agent-store`, `yi-agent-lifecycle`, `yi-agent-supervisors`, `yi-agent-app-server`, and `yi-agent`.
3. **External executor proxy layer (~2,300+ lines):** `yi_agent_subagent::executor::{factory, gate, protocol, proxy, serve}` and `internal-runtime executor` (`yi-agent/src/managed_runtime.rs`) bridge subagent execution across an inherited file descriptor to an external executor process. In Embedded mode, `DaemonAgentWorkerFactory` runs subagent workers directly in-process inside the embedded `Daemon`.

These layers are the main source of protocol complexity, duplicated tool logic, and subtle turn-fencing failures (`StaleTurn`, `StaleGeneration`, `StopUnproven`, `SessionIdentityRequired`).

**Goal:** Keep a **single minimal local Unix socket** per project (so external CLI commands like `yi-agent agent list/show/cancel`, kanban runner, and concurrent local frontends can still inspect and control tasks), while completely removing the three heavy cross-process distrust layers above and unifying the five subagent delegation tools into a single implementation.

## 2. Decisions & Boundaries

### 2.1 Minimal Local Socket Retained
- Each project retains its embedded `Daemon` listening on the canonical project runtime socket (`runtime.sock`).
- Preserved IPC surface:
  - Lifecycle/status: `Status`, `Stop`, `CreateSession`, `CreateAutonomousSession`
  - Root attachment: `AttachApplicationRoot`, `ActivateApplicationRoot`, `DetachApplicationRoot`
  - Delegation & fork: `SpawnChild`, `SpawnApplicationChild`, `BeginForkUpload`, `AppendForkChunk`, `AbortForkUpload`, `StartWorker`, `SendMessage`, `SendApplicationMessage`, `SendUserMessage`, `WaitAgent`, `InspectTask`, `InspectChild`, `CancelTask`, `CancelChild`, `CancelThreadTasks`, `PreviewCancel`, `ConfirmCancel`, `RetryTask`, `PauseTask`, `ResumeTask`, `ResolvePermission`
  - Observability & schedules: `ListTaskSummaries`, `ReadTaskEvents`, `ReadTaskMailbox`, `ReadTaskDiff`, `ReadTaskTrace`, `SubscribeTrace`, `SubscribeEvents`, `CreateSchedule`, `ListSchedules`, `DeleteSchedule`
- The socket authenticates root operations using the existing session-level application root capability (`AttachApplicationRoot` -> `AttachedRoot { root_session_id, root_task_id, root_capability }`). No per-turn secrets, no binding epochs, no host-control streams.

### 2.2 No Cross-Frontend Session Takeover
- Desktop and TUI (or multiple local clients in the same project) each own the conversations they open and do **not** take over each other's active conversations.
- Foreground activity reporting, takeover proofs (`may_replace_driver`), and recovery confirmation flows are deleted completely.
- Idle-sleep prevention (`power_busy.rs`) continues to work unchanged: it checks local `threads` state, `ListTaskSummaries` / `Status` over the local socket, and remote touch recency—none of which depend on foreground driver rows.

### 2.3 Single Unified Subagent Tool Set
- Delete `SessionTurnSpawnAgentTool`, `SessionTurnSendMessageTool`, `SessionTurnWaitAgentTool`, `SessionTurnInspectAgentTool`, `SessionTurnCancelAgentTool`, and `register_session_turn_tools`.
- All hosts (desktop app-server, TUI, headless `yi-agent run`) register the single `ThreadRoot`-backed tool set via `register_attached_root_tools` / `register_attached_root_tools_in_thread`.
- On each turn start, `app-server` still emits `Notification::DelegationStatusUpdated`:
  - `ready: true` when `ThreadRoot::attach()` / `activate()` succeeds (or was already attached).
  - `ready: false` with a concise `DelegationFailurePayload { code: "unavailable", reason }` if local runtime bring-up or root attach fails (tools remain registered so the model sees a clear error if it attempts delegation, or stripped when `--naked` / delegation is explicitly disabled).
- No per-turn `TurnSlot`, no `BeginSessionTurn` / `EndSessionTurn`, no `record_stopped` stop-proof choreography at turn end.

### 2.4 Direct In-Process Subagent Execution Only
- All subagent workers execute in-process via `DaemonAgentWorkerFactory` inside the embedded `Daemon`.
- Delete `yi_agent_subagent::executor` (`mod.rs`, `factory.rs`, `gate.rs`, `protocol.rs`, `proxy.rs`, `serve.rs`), its integration tests (`executor_bridge.rs`, `executor_gate.rs`, `executor_isolation.rs`), and the `InternalRuntimeAction::Executor` entry point in `yi-agent`.

## 3. Architecture After Simplification

### 3.1 Stage A: Remove Session Turn Fencing & Unify Delegation Tools
- **Deleted modules & files:**
  - `yi-agent-subagent/src/turn_slot.rs`
  - `yi-agent-subagent/src/delegation.rs`
  - `yi-agent-subagent/src/session_delegation.rs`
  - `yi-agent-subagent/src/session_identity.rs`
  - `yi-agent-store/src/runtime/session_delegation.rs`
  - `yi-agent-store/src/repository/session_container.rs` and `session_container_tests.rs`
  - `yi-agent-lifecycle/src/session_delegation.rs`
  - Associated tests: `yi-agent-subagent/tests/session_delegation_client.rs`, `yi-agent-subagent/tests/attach_delegation.rs` (migrate any core `ThreadRoot` / `CallerContext` fork assertions that are not turn-fencing tests to a lean `thread_root` test), `yi-agent-store/tests/session_delegation_lifecycle.rs`.
- **Protocol & coordinator cleanup (`yi-agent-store`):**
  - Remove IPC requests: `AttachSessionContainer`, `PrepareSessionDelegation`, `BeginSessionTurn`, `EndSessionTurn`, `OpenSessionHostControl`, and `SessionHostControlCommand`.
  - Remove IPC responses: `SessionContainerAttached`, `SessionPrepared`, `SessionTurnOpened`, `SessionTurnClosed`, `SessionHostControlReady`, `SessionHostExecutionRegistered`, `SessionHostStopRecorded`, `SessionDelegationRejected`.
  - Remove `session_turn: Option<SessionTurn>` from `SpawnChild`, `SpawnApplicationChild`, `BeginForkUpload`, `SendApplicationMessage`, `CancelChild`, and `RuntimeCoordinator::authorize_container_write` / `authorize_session_write`.
  - Bump `PROTOCOL_VERSION` from `3` to `4` (or keep clean v4 contract with `deny_unknown_fields`, updating any protocol version tests across workspace).
- **Subagent crate cleanup (`yi-agent-subagent`):**
  - Remove `SessionTurn*Tool` and `register_session_turn_tools` from `src/lib.rs`.
  - Remove `attach_session_container` / `forget_session_container` / `SessionContainerAttachment` from `src/thread_root.rs`.
- **Host cleanup (`yi-agent-app-server`, `yi-agent`):**
  - `yi-agent-app-server/src/server/driver/turn_driver.rs`: remove `ThreadDelegation`, `TurnSlot`, `finish_delegation!` macro, and per-turn registry swapping for turn secrets; keep `ThreadRoot` attach/activate on turn start and emit `DelegationStatusUpdated`.
  - `yi-agent-app-server/src/server/delegation.rs`: shrink to the minimal `DelegationStatusUpdated` failure payload helper (or inline into `turn_driver.rs`).
  - `yi-agent/src/main.rs`: remove `ThreadDelegation` and `TurnSlot` from headless `run` and interactive TUI; use the already-registered `register_attached_root_tools` directly.

### 3.2 Stage B: Remove Foreground Driver & Takeover Arbitration
- **Deleted modules & files:**
  - `yi-agent-subagent/src/foreground.rs` and `yi-agent-subagent/tests/foreground_driver.rs`
  - `yi-agent-app-server/src/server/foreground.rs`
  - `yi-agent-store/src/foreground.rs`, `yi-agent-store/src/runtime/foreground.rs`, `yi-agent-store/src/ipc/foreground.rs`, `yi-agent-store/src/repository/foreground.rs`, `yi-agent-store/src/repository/foreground_tests.rs`, `yi-agent-store/tests/foreground_support/`
  - `yi-agent-supervisors/src/lifecycle/foreground_executions.rs`, `yi-agent-supervisors/src/lifecycle/root_authority.rs`, `yi-agent-supervisors/tests/foreground_stop_proof.rs`, `yi-agent-supervisors/tests/foreground_root_lifecycle.rs`
  - `yi-agent-lifecycle/src/foreground.rs` (retain `SecretCapability` only if still needed elsewhere, otherwise move/remove; remove all `ActivityPhase`, `ActivityUpdate`, `ForegroundFence`, `DriverBinding`, `Recovery*`, `AuthorityMessage`, `BridgeFrame`, `ExecutionIdentity` types).
- **Protocol & coordinator cleanup (`yi-agent-store`):**
  - Remove IPC requests: `BindApplicationRootDriver`, `SetApplicationRootActivity`, `GetApplicationRootActivity`, `PrepareApplicationRootRecovery`, `RecoverApplicationRoot`, `GetApplicationRootRecovery`.
  - Remove IPC responses: `ForegroundDriverBound`, `ForegroundActivity`, `ForegroundActivityAbsent`, `ForegroundRecovery`, `ForegroundRecoveryAbsent`.
  - Remove `foreground-test-support` feature from `yi-agent-store/Cargo.toml` if it becomes empty (update `CLAUDE.md` only if the feature is removed).
- **Host & supervisor cleanup:**
  - Remove `ForegroundDispatch` / `ForegroundTurn` / `ForegroundHost` / `ForegroundAuthority` from `yi-agent-app-server`, `yi-agent-subagent/src/thread_root.rs`, `yi-agent/src/main.rs`, and `yi-agent/src/managed_startup.rs`.
  - Strip foreground authority bridge and recovery forwarding from `yi-agent-supervisors/src/lifecycle/guardian.rs` and `yi-agent-store/src/ipc/daemon.rs` (so `yi-agent-supervisors` continues to compile cleanly until the separate Phase 4 guardian deletion lands).

### 3.3 Stage C: Remove External Executor Proxy Layer
- **Deleted modules & files:**
  - `yi-agent-subagent/src/executor/` (`mod.rs`, `factory.rs`, `gate.rs`, `protocol.rs`, `proxy.rs`, `serve.rs`)
  - `yi-agent-subagent/tests/executor_bridge.rs`, `executor_gate.rs`, `executor_isolation.rs`
- **CLI & managed runtime cleanup (`yi-agent`):**
  - Remove `InternalRuntimeAction::Executor` from `yi-agent/src/main.rs` and `take_executor_control` / `run_executor_with_control` / `inherited_descriptor` from `yi-agent/src/managed_runtime.rs` (and any executor-only tests in `yi-agent/tests/managed_roles.rs` / `managed_runtime_lifecycle.rs`).
  - Clean up any dead `ProcessWorkerFactory` or executor-fd references in `yi-agent-supervisors` / `yi-agent-lifecycle` if present.

## 4. Database & Schema Compatibility

- Existing SQLite databases in `<project>/.yi-agent/runtime/` may still contain legacy `foreground_*` or `session_containers` tables created by older builds.
- Do **not** run destructive `DROP TABLE` migrations on startup; simply stop reading and writing those tables in Rust repository code. Old databases open cleanly without migration failures, and fresh databases omit creating unused tables (or keep schema version monotonic without breaking existing DBs).

## 5. Verification Strategy

Each stage (A, B, C) must leave the workspace compiling and passing tests before moving to the next:
1. After Stage A: `cargo test --all-features -p yi-agent-store -p yi-agent-subagent -p yi-agent-app-server -p yi-agent`
2. After Stage B: `cargo test --all-features -p yi-agent-lifecycle -p yi-agent-store -p yi-agent-supervisors -p yi-agent-subagent -p yi-agent-app-server -p yi-agent`
3. After Stage C: `cargo fmt --all` and full `just ci` in `yi-agent-rs/` (all 24 gates green), plus `cd desktop && npm test` to confirm `DelegationStatusUpdated` contract remains intact.
4. Update `docs/project-management/` to record the completed protocol simplification.
