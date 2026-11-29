# Simplify Subagent Protocol (Stages A, B, C) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove the three cross-process distrust layers from the subagent stack—Stage A (session turn fencing & duplicate `SessionTurn*Tool` implementations), Stage B (foreground driver & cross-frontend takeover arbitration), and Stage C (external executor proxy layer)—while preserving the minimal local Unix socket (`runtime.sock`) and unified `ThreadRoot`-backed subagent delegation tools.

**Architecture:** All frontends (desktop app-server, TUI, headless CLI) already run exclusively on the embedded subagent runtime (Phase 1 merged at `f3ede872`). We delete per-turn secret negotiation, foreground lease/activity/recovery protocols, and FD-proxied external executors in three clean stages, keeping every crate compiling and tested after each stage and running full `just ci` at completion.

**Tech Stack:** Rust workspace (`yi-agent-rs/crates/{yi-agent-lifecycle,yi-agent-store,yi-agent-supervisors,yi-agent-subagent,yi-agent-app-server,yi-agent}`), TypeScript/Vitest (`desktop/`).

**Spec:** `docs/superpowers/specs/2026-11-29-simplify-subagent-protocol-design.md`

---

## Stage A: Remove Session Turn Fencing & Unify Delegation Tools

### Task 1: Remove `SessionTurn*Tool` and Turn-Fencing Client Modules in `yi-agent-subagent`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/session_delegation.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/session_identity.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`

- [ ] **Step 1: Audit `attach_delegation.rs` for non-turn-fencing assertions**

Before deleting `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`, scan for any test that asserts core `ThreadRoot` / `CallerContext` fork behavior not already covered by `yi-agent-subagent/src/lib.rs` or `yi-agent-store/tests/subagent_fork_ipc.rs`. Preserve any unique non-fencing test in `yi-agent-subagent/src/thread_root.rs` unit tests.

- [ ] **Step 2: Delete turn-fencing modules and update `yi-agent-subagent/src/lib.rs`**

1. Delete `turn_slot.rs`, `delegation.rs`, `session_delegation.rs`, `session_identity.rs`, and the two integration test files.
2. In `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`:
   - Remove `pub mod delegation;`, `pub mod session_delegation;`, `pub mod session_identity;`, `pub mod turn_slot;`.
   - Remove `register_session_turn_tools`, `SessionTurnSpawnAgentTool`, `SessionTurnSendMessageTool`, `SessionTurnWaitAgentTool`, `SessionTurnInspectAgentTool`, `SessionTurnCancelAgentTool`, and all helper functions/tests that only exist for `SessionTurnClient`.
   - Ensure `register_attached_root_tools` / `register_attached_root_tools_in_thread` (delegating to `DaemonApplicationSpawnAgentTool`, `DaemonApplicationSendMessageTool`, `DaemonWaitAgentTool`, `DaemonInspectAgentTool`, `DaemonCancelAgentTool`) is the single public tool registration path.

- [ ] **Step 3: Clean `ThreadRoot` in `yi-agent-subagent/src/thread_root.rs`**

Remove `SessionContainerAttachment`, `attach_session_container`, `forget_session_container`, and any `session_container` state fields from `ThreadRoot`. Keep `attach()`, `attach_typed()`, `activate()`, `detach()`, `handle()`, `root_task_id()`, and `AttachedRoot` caching intact.

- [ ] **Step 4: Verify `yi-agent-subagent` compiles and passes unit tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-subagent
```
Expected: Compiles cleanly and all remaining `yi-agent-subagent` tests pass.

---

### Task 2: Switch `yi-agent-app-server` and `yi-agent` (CLI/TUI) to Unified `ThreadRoot` Tools

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/delegation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_lifecycle.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

- [ ] **Step 1: Simplify `turn_driver.rs` and `delegation.rs` in `yi-agent-app-server`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`:
   - Remove `ThreadDelegation`, `TurnSlot`, `delegation_turn`, `finish_delegation!` macro, and per-turn `SessionTurn*Tool` swapping.
   - Keep `ThreadRoot` attach/activate at turn start: if `foreground_root` is `Some(root)`, call `root.attach()` / `root.activate(...)`.
   - Emit `Notification::DelegationStatusUpdated { thread_id, turn_id, ready, failure }`:
     - `ready: true, failure: None` when `root` is attached & active.
     - `ready: false, failure: Some(DelegationFailurePayload { code: "unavailable".into(), reason })` when no root exists or attach/activate returned an error.
   - Ensure the five delegation tools registered at assembly time (`register_attached_root_tools_in_thread`) stay bound to the live `CallerContext` and are stripped only if delegation is explicitly disabled (no root).
2. In `yi-agent-rs/crates/yi-agent-app-server/src/server/delegation.rs`:
   - Remove `ThreadDelegation` / `PreparedTurn` / `AuthoritySource` / `resolve_authority`. Keep only the minimal helper for building `DelegationFailurePayload` (or inline it and delete `delegation.rs`).
3. Update `server/tests/assembly.rs`, `server/tests/thread_lifecycle.rs`, and `turn_driver.rs` unit tests to remove `SessionTurnClient` / `TurnSlot` / `stop_unrecorded` expectations while keeping `thread/delegationStatus/updated` coverage.

- [ ] **Step 2: Simplify `yi-agent/src/main.rs` (headless `run` and TUI)**

In `yi-agent-rs/crates/yi-agent/src/main.rs`:
- Remove all `ThreadDelegation`, `TurnSlot`, `prepare_turn`, `install_turn_tools`, and `finish` / `record_stopped` blocks in headless `run` and TUI.
- Rely directly on `register_attached_root_tools` registered during agent setup (already present in both `run` and TUI paths).

- [ ] **Step 3: Verify `yi-agent-app-server` and `yi-agent` compile and pass tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-app-server && cargo test --all-features -p yi-agent --lib
```
Expected: Both crates compile and pass tests.

---

### Task 3: Remove Session Turn Fencing Protocol & Store Implementation (`yi-agent-store` & `yi-agent-lifecycle`)

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-store/src/runtime/session_delegation.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/repository/session_container.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/repository/session_container_tests.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/tests/session_delegation_lifecycle.rs`
- Delete: `yi-agent-rs/crates/yi-agent-lifecycle/src/session_delegation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/subagent_runtime_e2e.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/subagent_fork_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/subagent_ipc_protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/managed_attach_authority.rs`

- [ ] **Step 1: Remove `session_delegation` from `yi-agent-lifecycle`**

Delete `yi-agent-rs/crates/yi-agent-lifecycle/src/session_delegation.rs` and remove `pub mod session_delegation;` from `yi-agent-lifecycle/src/lib.rs`.

- [ ] **Step 2: Remove session turn fencing from `yi-agent-store` IPC, runtime, and repository**

1. Delete `src/runtime/session_delegation.rs`, `src/repository/session_container.rs`, `src/repository/session_container_tests.rs`, and `tests/session_delegation_lifecycle.rs`.
2. In `src/ipc/protocol.rs`:
   - Remove `AttachSessionContainer`, `PrepareSessionDelegation`, `BeginSessionTurn`, `EndSessionTurn`, `OpenSessionHostControl`, `SessionHostControlCommand`.
   - Remove `SessionContainerAttached`, `SessionPrepared`, `SessionTurnOpened`, `SessionTurnClosed`, `SessionHostControlReady`, `SessionHostExecutionRegistered`, `SessionHostStopRecorded`, `SessionDelegationRejected`.
   - Remove `session_turn` field from `SpawnChild`, `SpawnApplicationChild`, `BeginForkUpload`, `SendApplicationMessage`, `CancelChild`.
   - Bump `PROTOCOL_VERSION` to `4` (update protocol version assertions in `subagent_ipc_protocol.rs` / `runtime_ipc.rs` / `yi-agent-kanban-ipc` if any assert the literal number).
3. In `src/ipc/daemon.rs` and `src/ipc/error.rs`:
   - Remove request handlers for the deleted `IpcRequest` variants, the `OpenSessionHostControl` stream loop, and `SessionDelegation` error mapping.
4. In `src/runtime.rs`:
   - Remove `session_delegation_state`, `authorize_container_write`, `authorize_session_write`, and `session_turn` parameters from `spawn_application_child`, `begin_fork_upload`, `send_application_message`, `cancel_child`, `spawn_child`.
   - Keep `authorize_application_root` (the session-level root capability check) intact.
   - Note on SQLite schema: do NOT add destructive `DROP TABLE` statements for existing `session_containers` tables so existing DBs open cleanly.
5. Update `tests/subagent_runtime_e2e.rs`, `tests/subagent_fork_ipc.rs`, `tests/runtime_coordinator.rs`, `tests/runtime_ipc.rs`, `tests/subagent_ipc_protocol.rs`, and `tests/managed_attach_authority.rs` to use `AttachApplicationRoot` / `SpawnApplicationChild` directly without `BeginSessionTurn`.

- [ ] **Step 3: Stage A Verification & Commit**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-lifecycle -p yi-agent-store -p yi-agent-subagent -p yi-agent-app-server && cargo test --all-features -p yi-agent --lib
```
Expected: All Stage A crates compile and pass. Commit Stage A checkpoint:
```bash
git add -A && git commit -m "refactor(subagent): remove session turn fencing and unify delegation tools (stage A)"
```

---

## Stage B: Remove Foreground Driver & Takeover Arbitration

### Task 4: Remove Foreground Client/Dispatch in `yi-agent-subagent`, `yi-agent-app-server`, and `yi-agent`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/foreground_driver.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/foreground.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/managed_startup.rs`

- [ ] **Step 1: Remove `foreground` module from `yi-agent-subagent` and clean `ThreadRoot`**

1. Delete `yi-agent-subagent/src/foreground.rs` and `yi-agent-subagent/tests/foreground_driver.rs`.
2. Remove `pub mod foreground;` from `yi-agent-subagent/src/lib.rs`.
3. In `yi-agent-subagent/src/thread_root.rs`, remove `ForegroundAuthority`, `root_bind_intent`, `managed_bind_operation_id`, `authorize_foreground_root`, `foreground_authority`, and `bind_foreground_driver`.

- [ ] **Step 2: Remove `ForegroundDispatch` / `ForegroundTurn` from `yi-agent-app-server` and `yi-agent`**

1. Delete `yi-agent-app-server/src/server/foreground.rs` and remove `mod foreground;` from `server.rs`.
2. In `turn_driver.rs` and `driver/mod.rs`, remove `foreground_host`, `foreground_turn`, `foreground_turn.begin/waiting/finish` calls. Keep `foreground_root: Option<Arc<ThreadRoot>>` (can be renamed to `thread_root` for clarity) because it still owns `ThreadRoot` attachment/activation.
3. In `yi-agent/src/main.rs` and `yi-agent/src/managed_startup.rs`, remove `ForegroundHost` and `ForegroundTurn` usage.

- [ ] **Step 3: Verify `yi-agent-subagent`, `yi-agent-app-server`, and `yi-agent` compile**

Run:
```bash
cd yi-agent-rs && cargo check --all-targets --all-features -p yi-agent-subagent -p yi-agent-app-server -p yi-agent
```
Expected: Zero errors.

---

### Task 5: Remove Foreground Protocol, Repository, and Supervisor Arbitration (`yi-agent-store`, `yi-agent-supervisors`, `yi-agent-lifecycle`)

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-store/src/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/runtime/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/ipc/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/repository/foreground.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/src/repository/foreground_tests.rs`
- Delete: `yi-agent-rs/crates/yi-agent-store/tests/foreground_support/`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/foreground_executions.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/root_authority.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/foreground_stop_proof.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/foreground_root_lifecycle.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/restart_recovery.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/guardian.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/foreground.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/tests/control_codec.rs`

- [ ] **Step 1: Remove foreground IPC, runtime, and repository from `yi-agent-store`**

1. Delete `src/foreground.rs`, `src/runtime/foreground.rs`, `src/ipc/foreground.rs`, `src/repository/foreground.rs`, `src/repository/foreground_tests.rs`, and `tests/foreground_support/`.
2. In `src/ipc/protocol.rs` and `src/ipc/daemon.rs`:
   - Remove `BindApplicationRootDriver`, `SetApplicationRootActivity`, `GetApplicationRootActivity`, `PrepareApplicationRootRecovery`, `RecoverApplicationRoot`, `GetApplicationRootRecovery`.
   - Remove `ForegroundDriverBound`, `ForegroundActivity`, `ForegroundActivityAbsent`, `ForegroundRecovery`, `ForegroundRecoveryAbsent`.
3. In `src/runtime.rs` and `src/repository/mod.rs`, remove foreground state/methods and module declarations. Do not drop legacy SQLite tables on open.
4. Remove foreground-only tests from `tests/runtime_ipc.rs` and `tests/restart_recovery.rs`.

- [ ] **Step 2: Remove foreground authority & stop-proof machinery from `yi-agent-supervisors` and `yi-agent-lifecycle`**

1. Delete `yi-agent-supervisors/src/lifecycle/foreground_executions.rs`, `root_authority.rs`, `tests/foreground_stop_proof.rs`, and `tests/foreground_root_lifecycle.rs`.
2. In `yi-agent-supervisors/src/lifecycle/guardian.rs`, remove `ForegroundExecutions`, `RootAuthorityLedger`, `FOREGROUND_ROOT_CAPABILITY` advertising, and foreground recovery/authority bridge forwarding.
3. In `yi-agent-lifecycle/src/foreground.rs`:
   - Check remaining callers of `SecretCapability` (e.g., `authorization.rs` / `types.rs` / `production.rs`). If `SecretCapability` is still referenced by remaining managed-lifecycle DTOs until Phase 4, keep only `SecretCapability` (or move it to `types.rs`) and delete all `ActivityPhase`, `ActivityUpdate`, `ForegroundFence`, `DriverBinding`, `Recovery*`, `AuthorityMessage`, `BridgeFrame`, `ExecutionIdentity`, `StopEvidence`, and `FOREGROUND_ROOT_CAPABILITY` types.
   - Update `yi-agent-lifecycle/tests/control_codec.rs` to drop removed foreground frame round-trip tests.

- [ ] **Step 3: Stage B Verification & Commit**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent-lifecycle -p yi-agent-store -p yi-agent-supervisors -p yi-agent-subagent -p yi-agent-app-server && cargo test --all-features -p yi-agent --lib
```
Expected: All crates compile and pass tests. Commit Stage B checkpoint:
```bash
git add -A && git commit -m "refactor(subagent): remove foreground driver and takeover arbitration (stage B)"
```

---

## Stage C: Remove External Executor Proxy Layer

### Task 6: Delete `yi-agent-subagent::executor` and `InternalRuntimeAction::Executor`

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-subagent/src/executor/` (`mod.rs`, `factory.rs`, `gate.rs`, `protocol.rs`, `proxy.rs`, `serve.rs`)
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/executor_bridge.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/executor_gate.rs`
- Delete: `yi-agent-rs/crates/yi-agent-subagent/tests/executor_isolation.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/managed_runtime.rs`
- Modify: `yi-agent-rs/crates/yi-agent/tests/managed_roles.rs` (remove executor-only tests)
- Modify: `yi-agent-rs/crates/yi-agent/tests/managed_runtime_lifecycle.rs` (remove executor-only tests if any)

- [ ] **Step 1: Delete `yi-agent-subagent/src/executor/` and its tests**

1. Remove the entire `yi-agent-rs/crates/yi-agent-subagent/src/executor/` directory and the three `executor_*.rs` integration tests.
2. Remove `pub mod executor;` from `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`.

- [ ] **Step 2: Remove `InternalRuntimeAction::Executor` and executor entry points in `yi-agent`**

1. In `yi-agent-rs/crates/yi-agent/src/main.rs`, remove `InternalRuntimeAction::Executor { .. }` and its dispatch handler.
2. In `yi-agent-rs/crates/yi-agent/src/managed_runtime.rs`, remove `take_executor_control`, `run_executor_with_control`, and `inherited_descriptor` (if unused by guardian/daemon).
3. Update `yi-agent/tests/managed_roles.rs` (and any other test invoking `internal-runtime executor`) to remove executor-role test cases.

- [ ] **Step 3: Check for dead `foreground-test-support` feature & unused dependencies**

Check `yi-agent-rs/crates/yi-agent-store/Cargo.toml` and `yi-agent-subagent/Cargo.toml` for unused dependencies or empty features left behind by Stages A–C. (If `foreground-test-support` is kept as a no-op or removed, verify `just ci` and `affected-check` pass.)

- [ ] **Step 4: Stage C Verification, Docs Sync, & Final Commit**

1. Update `docs/project-management/` (the relevant subagent/store module doc and `docs/project-management/README.md` if counts changed) to record the completed protocol simplification.
2. Format and run the full CI gate in `yi-agent-rs/`:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
3. Run desktop unit tests to confirm `DelegationStatusUpdated` handling is unaffected:
```bash
cd desktop && npm test
```
4. Commit Stage C and docs:
```bash
git add -A && git commit -m "refactor(subagent): remove external executor proxy layer (stage C)"
```
