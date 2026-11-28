# Mid-Turn `StaleGeneration` Auto-Refresh & Single Retry Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable in-flight session delegation tools (`spawn_agent`, `send_message`, `wait_agent`, `inspect_agent`, `cancel_agent`) to transparently refresh a stale turn binding and retry once when the runtime daemon restarts mid-turn and rejects a request with `SessionFailureCode::StaleGeneration`.

**Architecture:** Replace `TurnSlot`'s write-once `OnceLock` with a `Mutex<SlotState>` + `Condvar` single-flight state machine exposing `refresh_if_stale(&self, stale: &Arc<SessionTurnClient>)`. Wire `ThreadDelegation::refresh_turn_for_stale_generation` (plus `ThreadRoot::refresh_managed_root_authorization` for managed sessions) so a stale turn drops cached container/host state, re-brokers managed authority when applicable, and re-establishes a fresh turn under the new daemon generation. In `yi-agent-subagent/src/lib.rs`, wrap the five session-turn tools with a single-retry helper that intercepts only `IpcResponse::SessionDelegationRejected { failure }` with `SessionFailureCode::StaleGeneration` (re-uploading fork context when `spawn_agent` forks), leaving transport/timeout errors and all other refusals unretried.

**Tech Stack:** Rust (`yi-agent-subagent`, `yi-agent-store`, `yi-agent-lifecycle`, `yi-agent-core`), `std::sync::{Mutex, Condvar, Arc, AtomicBool}`, `cargo nextest` / `cargo test`.

## Global Constraints

- Do NOT modify server-side protocol or generation validation in `yi-agent-store` or `yi-agent-lifecycle`; all production changes live in `yi-agent-subagent`.
- Only retry when the daemon explicitly responds with `IpcResponse::SessionDelegationRejected { failure }` and `failure.code == SessionFailureCode::StaleGeneration`. NEVER retry on `Transport`, `Timeout`, `Connect`, `StaleTurn`, `SessionClosed`, `AuthorityDenied`, `StaleBinding`, or `AdmissionClosed`.
- Retry at most **once** per tool invocation (including `spawn_agent` across its `BeginForkUpload` and `SpawnApplicationChild` steps).
- Concurrent calls observing the same stale turn must single-flight: only one thread rebuilds, others reuse the new `Arc<SessionTurnClient>`.
- Once `TurnSlot::close_local()` is called (before or during refresh), `refresh_if_stale` must close any newly created turn locally and return `StaleTurn`.
- Managed mode must NEVER silently fall back to Embedded resume secret if re-brokering fails.
- Before final commit / merge: run `cargo fmt --all` and `just ci` under `yi-agent-rs/`. Update `docs/project-management/subagent-runtime.md` in the same PR/branch when implementation completes.

---

### File Structure

| File | Responsibility |
|---|---|
| `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs` | Replace `OnceLock` with `Mutex<SlotState>` + `Condvar`; add `refresh_if_stale`, panic-safe single-flight guard, and `#[cfg(test)]` refresh test helpers + unit tests. |
| `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs` | Add `ThreadRoot::refresh_managed_root_authorization` to revoke the stale thread entry and re-resolve via `ManagedContext::resolve` (broker). |
| `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs` | Add `ThreadDelegation::refresh_turn_for_stale_generation` to clear stale container/host/unconfirmed state, refresh managed authority if applicable, and delegate to `prepare_turn`. |
| `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` | Add `is_stale_generation_response` and single-retry helpers for all five `SessionTurn*Tool` implementations, including fork re-upload handling for `SessionTurnSpawnAgentTool`. |
| `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs` | End-to-end integration tests with real daemon restart mid-turn (Embedded `fork: false` / `fork: true`, Managed broker refresh & refusal, single-retry cap, non-retry on transport/other rejections). |
| `docs/project-management/subagent-runtime.md` | Record completed mid-turn `StaleGeneration` auto-refresh capability with verifiable code/test pointers. |

---

## Task Ordering

The tasks below are ordered bottom-up so every single task compiles cleanly and passes `cargo test -p yi-agent-subagent` independently:

1. **Task 1**: `ThreadRoot::refresh_managed_root_authorization` + `ThreadDelegation::refresh_turn_for_stale_generation`
2. **Task 2**: `TurnSlot` `Mutex<SlotState>` + `Condvar` single-flight state machine + `refresh_if_stale`
3. **Task 3**: Five `SessionTurn*Tool` single-retry wrappers (including `spawn_agent` fork re-upload)
4. **Task 4**: End-to-end real-daemon restart integration tests + `docs/project-management/subagent-runtime.md` update + `cargo fmt` & `just ci` verification

---

### Task 1: `ThreadRoot` & `ThreadDelegation` Stale-Generation Refresh Path

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs:875-890`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs:345-430`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs` (inline `mod tests`) & `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs` (inline `mod tests`)

**Interfaces:**
- Consumes: `ManagedContext::revoke_thread`, `ManagedContext::resolve`, `ThreadRoot::forget_session_container`, `ThreadDelegation::prepare_turn`
- Produces:
  - `pub fn ThreadRoot::refresh_managed_root_authorization(&self) -> Result<Option<yi_agent_lifecycle::types::RootAuthorization>, String>`
  - `pub fn ThreadDelegation::refresh_turn_for_stale_generation(&mut self, turn_id: &str) -> PreparedTurn`

- [ ] **Step 1: Write failing unit tests in `thread_root.rs` for `refresh_managed_root_authorization`**

Add two tests inside `mod tests` in `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs` (reusing the existing `ScriptedBroker` and `authority_entry` helpers near line 1919):

```rust
#[test]
fn refresh_managed_root_authorization_revokes_stale_entry_and_rebrokers() {
    let mut store = crate::managed_binding::RootAuthorityStore::new();
    store.bootstrap("epoch-1").expect("bootstrap");
    let thread_id = "thread-refresh-1";
    let thread_key = application_root_key(thread_id);
    store
        .install_entry(authority_entry(
            SCOPE,
            CLIENT,
            "gen-old",
            &thread_key,
            "root-1",
            "rootcap1:old",
        ))
        .expect("install old entry");
    let broker = Arc::new(ScriptedBroker::new(vec![authority_entry(
        SCOPE,
        CLIENT,
        "gen-new",
        &thread_key,
        "root-1",
        "rootcap1:new",
    )]));
    let context = Arc::new(
        crate::managed_binding::ManagedContext::new(
            Arc::new(Mutex::new(store)),
            SCOPE,
            CLIENT,
        )
        .with_broker(broker.clone()),
    );
    let root = ThreadRoot::new_managed(
        dummy_binding(),
        thread_id.to_string(),
        PathBuf::from("/tmp/project"),
        Vec::new(),
        context,
    );

    let refreshed = root
        .refresh_managed_root_authorization()
        .expect("re-broker must succeed")
        .expect("managed root must return an authorization");
    assert_eq!(refreshed.daemon_instance_id, "gen-new");
    assert_eq!(refreshed.capability, "rootcap1:new");
    assert_eq!(broker.calls(), 1, "broker must be called once");
}

#[test]
fn refresh_managed_root_authorization_returns_err_when_broker_refuses() {
    let mut store = crate::managed_binding::RootAuthorityStore::new();
    store.bootstrap("epoch-1").expect("bootstrap");
    let thread_id = "thread-refresh-refused";
    let thread_key = application_root_key(thread_id);
    store
        .install_entry(authority_entry(
            SCOPE,
            CLIENT,
            "gen-old",
            &thread_key,
            "root-1",
            "rootcap1:old",
        ))
        .expect("install old entry");
    let context = Arc::new(crate::managed_binding::ManagedContext::new(
        Arc::new(Mutex::new(store)),
        SCOPE,
        CLIENT,
    ));
    let root = ThreadRoot::new_managed(
        dummy_binding(),
        thread_id.to_string(),
        PathBuf::from("/tmp/project"),
        Vec::new(),
        context,
    );

    let err = root
        .refresh_managed_root_authorization()
        .expect_err("missing broker must return Err, never Ok(None)");
    assert!(
        err.contains("broker") || err.contains("authority"),
        "error should explain why managed re-broker failed: {err}"
    );
}
```

*(Adjust helper names such as `SCOPE`, `CLIENT`, `dummy_binding()` to match the existing constants/constructors in `thread_root.rs`'s `mod tests`.)*

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --lib refresh_managed_root_authorization
```
Expected: FAIL with compile error (`no method named refresh_managed_root_authorization found for struct ThreadRoot`).

- [ ] **Step 3: Implement `ThreadRoot::refresh_managed_root_authorization`**

In `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`, right after `managed_root_authorization(&self)` (around line 888), add:

```rust
    /// Revokes any cached managed authorization for this conversation and asks
    /// the managed context (broker) for a fresh one targeting the live daemon
    /// generation.
    ///
    /// Returns `Ok(None)` when this root is not managed (embedded/TUI mode).
    /// Returns `Err` when this root *is* managed and re-brokering fails -- a
    /// managed host must never silently degrade to an embedded resume secret.
    pub fn refresh_managed_root_authorization(
        &self,
    ) -> Result<Option<RootAuthorization>, String> {
        let Some(context) = self.managed.as_ref() else {
            return Ok(None);
        };
        let thread_key = application_root_key(&self.thread_id);
        context.revoke_thread(&thread_key);
        let entry = context
            .resolve(&thread_key, &self.bind_intent())
            .map_err(|error| {
                format!(
                    "failed to refresh brokered authority for {}: {error}",
                    self.thread_id
                )
            })?;
        Ok(Some(RootAuthorization {
            scope_key: entry.key.scope_key,
            daemon_instance_id: entry.key.generation,
            client_run_id: entry.key.client_run_id,
            root_id: entry.key.root_id,
            capability: entry.capability.expose().to_string(),
        }))
    }
```

- [ ] **Step 4: Run `thread_root` tests to verify they pass**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --lib refresh_managed_root_authorization
```
Expected: PASS (2 passed, 0 failed).

- [ ] **Step 5: Write failing unit test in `delegation.rs` for `refresh_turn_for_stale_generation` managed fail-closed behavior**

Add a test inside `mod tests` in `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs` verifying that when a `ThreadDelegation` has `ForegroundAuthority::Managed(_)` and `refresh_managed_root_authorization()` fails (no broker), `refresh_turn_for_stale_generation` returns `PreparedTurn::NotReady(DelegationFailure::Refused(SessionFailure { code: AuthorityDenied, .. }))` and does NOT fall back to embedded resume secret, while clearing `host`, `unconfirmed_turn`, and `unrecorded_stop`.

```rust
#[test]
fn refresh_turn_for_stale_generation_does_not_degrade_managed_authority_when_rebroker_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut store = crate::managed_binding::RootAuthorityStore::new();
    store.bootstrap("epoch-1").expect("bootstrap");
    let context = Arc::new(crate::managed_binding::ManagedContext::new(
        Arc::new(std::sync::Mutex::new(store)),
        "/tmp/scope",
        "client-run-1",
    ));
    let binding = Arc::new(crate::binding::RuntimeBinding::fixed(
        crate::binding::RuntimeHandle {
            socket_path: dir.path().join("missing.sock"),
            workspace_root: dir.path().to_path_buf(),
            session_id: "session-1".into(),
            task_id: "root-1".into(),
            capability: "cap".into(),
        },
    ));
    let root = Arc::new(ThreadRoot::new_managed(
        binding,
        "thread-managed-fail-closed".into(),
        dir.path().to_path_buf(),
        Vec::new(),
        context,
    ));
    let mut driver = ThreadDelegation::for_thread(root, dir.path());
    driver.set_authority(ForegroundAuthority::Managed(
        yi_agent_lifecycle::types::RootAuthorization {
            scope_key: "/tmp/scope".into(),
            daemon_instance_id: "gen-old".into(),
            client_run_id: "client-run-1".into(),
            root_id: "root-1".into(),
            capability: "rootcap1:old".into(),
        },
    ));

    let prepared = driver.refresh_turn_for_stale_generation("turn-1");
    let failure = prepared.failure().expect("must fail when broker is absent");
    assert_eq!(failure.code(), "authority_denied");
}
```

- [ ] **Step 6: Run the `delegation.rs` test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --lib refresh_turn_for_stale_generation
```
Expected: FAIL with compile error (`no method named refresh_turn_for_stale_generation`).

- [ ] **Step 7: Implement `ThreadDelegation::refresh_turn_for_stale_generation`**

In `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`, right after `prepare_turn(&mut self, turn_id: &str) -> PreparedTurn`, add:

```rust
    /// Re-establishes this conversation's binding and opens a fresh turn after
    /// the daemon rejected a request with `StaleGeneration`.
    ///
    /// Drops cached container address, old host binding, and any unconfirmed
    /// close/stop from the defunct daemon generation. For managed sessions,
    /// revokes the stale cached authorization and re-brokers against the live
    /// daemon generation without ever degrading to an embedded resume secret.
    pub fn refresh_turn_for_stale_generation(&mut self, turn_id: &str) -> PreparedTurn {
        self.root.forget_session_container();
        self.host = None;
        self.unconfirmed_turn = None;
        self.unrecorded_stop = None;

        if matches!(self.authority, Some(ForegroundAuthority::Managed(_))) {
            match self.root.refresh_managed_root_authorization() {
                Ok(Some(authorization)) => {
                    self.managed_run_id = Some(authorization.client_run_id.clone());
                    self.refused = None;
                    self.authority = Some(ForegroundAuthority::Managed(authorization));
                }
                Ok(None) => {
                    return PreparedTurn::NotReady(DelegationFailure::Refused(
                        SessionFailure::new(
                            yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied,
                            "managed session root has no managed context to refresh authority"
                                .to_string(),
                        ),
                    ));
                }
                Err(reason) => {
                    return PreparedTurn::NotReady(DelegationFailure::Refused(
                        SessionFailure::new(
                            yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied,
                            format!(
                                "failed to refresh managed delegation authority after daemon restart: {reason}"
                            ),
                        ),
                    ));
                }
            }
        }

        self.prepare_turn(turn_id)
    }
```

- [ ] **Step 8: Run tests to verify Task 1 passes**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --lib refresh_
```
Expected: PASS (3 passed, 0 failed).

- [ ] **Step 9: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs
git commit -m "feat(subagent): add stale-generation refresh path on ThreadRoot and ThreadDelegation"
```

---

### Task 2: `TurnSlot` Single-Flight State Machine & `refresh_if_stale`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs:1-658`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs` (inline `mod tests`)

**Interfaces:**
- Consumes: `ThreadDelegation::refresh_turn_for_stale_generation` (from Task 1)
- Produces:
  - `pub fn TurnSlot::refresh_if_stale(&self, stale: &Arc<SessionTurnClient>) -> Result<Arc<SessionTurnClient>, DelegationFailure>`
  - Existing public API unchanged: `TurnSlot::new`, `seed`, `turn_id`, `close_local`, `execution`, `finish`, `acquire`

- [ ] **Step 1: Write failing unit tests in `turn_slot.rs`**

Add four unit tests in `mod tests` of `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`:

1. `refresh_if_stale_replaces_turn_and_execution_and_closes_old_turn`:
   - `acquire()` returns `turn_1` (with `exec_1`).
   - `refresh_if_stale(&turn_1)` invokes refresh closure once, closes `turn_1` locally (`assert!(turn_1.is_closed())`), returns `turn_2` (`!Arc::ptr_eq(&turn_1, &turn_2)`), updates `slot.execution()` to `exec_2`, and a subsequent `acquire()` returns `turn_2` without calling `prepare` or `refresh` again.
2. `refresh_if_stale_is_single_flight_across_threads`:
   - 8 threads holding `Arc::clone(&turn_1)` hit a `Barrier` and call `slot.refresh_if_stale(&turn_1)` concurrently while the refresh closure sleeps 50ms.
   - Assert refresh closure was called exactly once, and all 8 threads receive the same `Arc<SessionTurnClient>` (`Arc::ptr_eq`).
3. `refresh_if_stale_respects_close_local_before_and_during_refresh`:
   - Subcase A: `close_local()` before `refresh_if_stale(&turn_1)` returns `StaleTurn` and refresh call count stays 0.
   - Subcase B: `close_local()` called while refresh closure is in-flight (synchronized via `mpsc` + `Barrier`) closes the newly produced `turn_2` locally and returns `StaleTurn`.
4. `refresh_if_stale_recovers_state_if_refresh_closure_panics`:
   - Refresh closure panics on first call (caught via `std::panic::catch_unwind`), then succeeds on next call without deadlocking or remaining stuck in `Establishing`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --lib turn_slot::tests::refresh_if_stale
```
Expected: FAIL with compile error (`no method named refresh_if_stale`).

- [ ] **Step 3: Refactor `TurnSlot` internals from `OnceLock` to `Mutex<SlotState>` + `Condvar` and implement `refresh_if_stale`**

In `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`:

1. Replace `OnceLock` import with `Condvar`:
   ```rust
   use std::sync::{Arc, Condvar, Mutex};
   ```
2. Define `SlotState` and a drop guard for panic safety:
   ```rust
   enum SlotState {
       Empty,
       Establishing,
       Ready(Attempt),
   }

   struct EstablishingGuard<'a> {
       state: &'a Mutex<SlotState>,
       ready: &'a Condvar,
       committed: bool,
   }

   impl Drop for EstablishingGuard<'_> {
       fn drop(&mut self) {
           if !self.committed {
               let mut guard = self
                   .state
                   .lock()
                   .unwrap_or_else(|poisoned| poisoned.into_inner());
               if matches!(*guard, SlotState::Establishing) {
                   *guard = SlotState::Empty;
               }
               self.ready.notify_all();
           }
       }
   }
   ```
3. Update `TurnSlot` fields:
   ```rust
   pub struct TurnSlot {
       turn_id: String,
       state: Mutex<SlotState>,
       ready: Condvar,
       prepare: Prepare,
       refresh: Prepare,
       closed: AtomicBool,
       #[cfg(test)]
       seed_window: Option<Arc<dyn Fn() + Send + Sync>>,
   }
   ```
4. In `TurnSlot::new`, wire both `prepare` (unchanged) and `refresh`:
   ```rust
   let refresh_driver = Arc::clone(&driver);
   let refresh_turn_id = turn_id.clone();
   // ...
   refresh: Box::new(move || {
       let mut guard = refresh_driver
           .lock()
           .unwrap_or_else(|poisoned| poisoned.into_inner());
       match guard.refresh_turn_for_stale_generation(&refresh_turn_id) {
           PreparedTurn::Ready { turn, execution } => Ok((turn, execution)),
           PreparedTurn::NotReady(failure) => Err(failure),
       }
   }),
   ```
5. Update `seed`, `close_local`, `execution`, `finish`, `acquire` to read/write `self.state` + `self.ready` while preserving all existing invariants (C1, I1, S5, S6, single-flight):
   - `seed`: checks `closed`, runs optional `#[cfg(test)] seed_window`, locks `self.state`: only installs `SlotState::Ready(Ok((Arc::clone(&turn), execution)))` when `*guard` is `SlotState::Empty`; notifies `self.ready.notify_all()`; if already non-empty, closes stranded turn (using `Arc::ptr_eq` against stored turn if `Ready(Ok(..))`); re-checks `closed` after install and closes `turn` if closed raced in.
   - `close_local`: sets `self.closed.store(true, Ordering::Release)`; locks `self.state` briefly and if `SlotState::Ready(Ok((turn, _)))`, calls `turn.close_locally()`. (Never blocks on IPC because `self.state` lock is never held while `prepare`/`refresh` runs.)
   - `execution` / `finish`: lock `self.state` briefly, clone `ExecutionIdentity` or `Arc<SessionTurnClient>` out of `SlotState::Ready(Ok(..))`, drop lock, then act.
   - `acquire`:
     - If `self.closed.load(Ordering::Acquire)` → `return Err(self.stale_turn())`.
     - Loop under `self.state.lock()`:
       - `SlotState::Ready(attempt)` → clone result and break.
       - `SlotState::Establishing` → `guard = self.ready.wait(guard)...; continue`.
       - `SlotState::Empty` → set `*guard = SlotState::Establishing`, drop `guard`, run `(self.prepare)()` under `EstablishingGuard`, re-lock, store `SlotState::Ready(attempt)`, mark `guard.committed = true`, `self.ready.notify_all()`, clone result and break.
     - Re-check `self.closed.load(Ordering::Acquire)`: if closed, close `turn` locally if `!turn.is_closed()` and return `Err(self.stale_turn())`.
6. Implement `refresh_if_stale(&self, stale: &Arc<SessionTurnClient>) -> Result<Arc<SessionTurnClient>, DelegationFailure>`:
   - If `self.closed.load(Ordering::Acquire)` → `return Err(self.stale_turn())`.
   - Loop under `self.state.lock()`:
     - `SlotState::Ready(Ok((current, _)))` if `!Arc::ptr_eq(current, stale)` → return `Ok(Arc::clone(current))` (after re-checking `closed`).
     - `SlotState::Establishing` → wait on `self.ready`, continue loop.
     - `SlotState::Ready(Ok((current, _)))` (with `Arc::ptr_eq(current, stale)`) | `SlotState::Empty` | `SlotState::Ready(Err(_))` →
       - `stale.close_locally();`
       - `*guard = SlotState::Establishing;`
       - Drop `guard`, run `(self.refresh)()` under `EstablishingGuard`, re-lock, write `SlotState::Ready(attempt)`, mark `committed = true`, `self.ready.notify_all()`, clone result and break.
   - Re-check `self.closed.load(Ordering::Acquire)`: if closed, close `turn` locally if `Ok((turn, _))` and return `Err(self.stale_turn())`.
7. Add `#[cfg(test)] pub(crate) fn for_test_with_refresh(...)` alongside `for_test` and `for_test_with` (existing `for_test_with` sets `refresh` to a closure returning `Unavailable("refresh not configured")` so all existing tests stay untouched).

- [ ] **Step 4: Run all `turn_slot` unit tests (old + new)**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --lib turn_slot::tests
```
Expected: PASS (all existing `session_spawn_always_available_*` tests + 4 new `refresh_if_stale_*` tests pass).

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs
git commit -m "feat(subagent): add single-flight refresh_if_stale to TurnSlot"
```

---

### Task 3: Single-Retry Wrapper Across All Five `SessionTurn*Tool` Implementations

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:1865-2368`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` (inline unit tests for `is_stale_generation_response`) + Task 4 integration tests

**Interfaces:**
- Consumes: `TurnSlot::acquire`, `TurnSlot::refresh_if_stale`, `SessionTurnClient::send`, `SessionTurnClient::send_read`, `SessionFailureCode::StaleGeneration`
- Produces: Transparent single-retry behavior on `SessionTurnSpawnAgentTool`, `SessionTurnSendMessageTool`, `SessionTurnWaitAgentTool`, `SessionTurnInspectAgentTool`, and `SessionTurnCancelAgentTool`.

- [ ] **Step 1: Add helper functions in `yi-agent-subagent/src/lib.rs`**

Right above `SessionTurnSpawnAgentTool` (around line 1867), add:

```rust
fn is_stale_generation_response(response: &yi_agent_store::ipc::IpcResponse) -> bool {
    matches!(
        response,
        yi_agent_store::ipc::IpcResponse::SessionDelegationRejected { failure }
            if failure.code
                == yi_agent_lifecycle::session_delegation::SessionFailureCode::StaleGeneration
    )
}

fn delegation_acquire_error(
    action: &str,
    failure: crate::delegation::DelegationFailure,
) -> ToolResult {
    ToolResult::error(format!(
        "delegation rejected {action}: {} ({})",
        failure.reason(),
        failure.code()
    ))
}

/// Sends a write IPC request on the turn slot and, if the daemon explicitly
/// rejects it with `StaleGeneration`, refreshes the slot once and resends.
///
/// Transport/timeout errors and all other rejection codes are returned verbatim
/// without retrying.
fn send_write_with_stale_refresh(
    slot: &crate::turn_slot::TurnSlot,
    action: &str,
    build: impl Fn(
        &crate::binding::RuntimeHandle,
        &yi_agent_lifecycle::session_delegation::SessionTurn,
    ) -> yi_agent_store::ipc::IpcRequest,
) -> Result<yi_agent_store::ipc::IpcResponse, ToolResult> {
    let turn = slot
        .acquire()
        .map_err(|failure| delegation_acquire_error(action, failure))?;
    let response = turn
        .send(&build)
        .map_err(|error| session_tool_error(action, error))?;
    if !is_stale_generation_response(&response) {
        return Ok(response);
    }
    tracing::info!(
        action,
        "daemon rejected request with StaleGeneration; refreshing turn and retrying once"
    );
    let fresh_turn = slot
        .refresh_if_stale(&turn)
        .map_err(|failure| delegation_acquire_error(action, failure))?;
    fresh_turn
        .send(&build)
        .map_err(|error| session_tool_error(action, error))
}

/// Same single-retry policy for read-only IPC requests (`wait_agent`,
/// `inspect_agent`). Returns both the response and the turn that succeeded so
/// callers with follow-up reads (such as `inspect_agent` with `include_diff`)
/// stay on the refreshed turn.
fn send_read_with_stale_refresh(
    slot: &crate::turn_slot::TurnSlot,
    action: &str,
    build: impl Fn(
        &crate::binding::RuntimeHandle,
        &yi_agent_lifecycle::session_delegation::SessionTurn,
    ) -> yi_agent_store::ipc::IpcRequest,
) -> Result<
    (
        std::sync::Arc<crate::session_delegation::SessionTurnClient>,
        yi_agent_store::ipc::IpcResponse,
    ),
    ToolResult,
> {
    let turn = slot
        .acquire()
        .map_err(|failure| delegation_acquire_error(action, failure))?;
    let response = turn
        .send_read(&build)
        .map_err(|error| session_tool_error(action, error))?;
    if !is_stale_generation_response(&response) {
        return Ok((turn, response));
    }
    tracing::info!(
        action,
        "daemon rejected read request with StaleGeneration; refreshing turn and retrying once"
    );
    let fresh_turn = slot
        .refresh_if_stale(&turn)
        .map_err(|failure| delegation_acquire_error(action, failure))?;
    let response = fresh_turn
        .send_read(&build)
        .map_err(|error| session_tool_error(action, error))?;
    Ok((fresh_turn, response))
}
```

- [ ] **Step 2: Wire `send_write_with_stale_refresh` / `send_read_with_stale_refresh` into `SendMessage`, `WaitAgent`, `InspectAgent`, and `CancelAgent`**

- `SessionTurnSendMessageTool::call`: validate `recipient` and `message`, then call `send_write_with_stale_refresh(&self.slot, "message", |handle, session_turn| IpcRequest::SendApplicationMessage { ... })`.
- `SessionTurnWaitAgentTool::call`: validate `mode`, then call `send_read_with_stale_refresh(&self.slot, "wait request", |handle, _| IpcRequest::WaitAgent { ... })`.
- `SessionTurnInspectAgentTool::call`: validate `task_id`, call `send_read_with_stale_refresh(&self.slot, "inspect request", |handle, _| IpcRequest::InspectChild { ... })`, and use the returned `turn` for the optional `ReadTaskDiff` call.
- `SessionTurnCancelAgentTool::call`: validate `task_id`, then call `send_write_with_stale_refresh(&self.slot, "cancel request", |handle, session_turn| IpcRequest::CancelChild { ... })`.

- [ ] **Step 3: Update `upload_forked_context_via_turn`, `session_fork_token`, and `SessionTurnSpawnAgentTool::call` for single-retry with fork re-upload**

Introduce a small enum so `upload_forked_context_via_turn` distinguishes `StaleGeneration` from normal errors:

```rust
enum ForkUploadFailure {
    StaleGeneration,
    Error(ToolResult),
}
```

- In `upload_forked_context_via_turn`: when `BeginForkUpload` returns a response matching `is_stale_generation_response(&other)`, return `Err(ForkUploadFailure::StaleGeneration)`.
- In `session_fork_token`: propagate `ForkUploadFailure::StaleGeneration` for **both** `ForkChoice::Yes` and `ForkChoice::Default` (so default-fork does not silently degrade to unforked when the daemon merely restarted — it refreshes and forks cleanly!). Other errors keep exact existing behavior (`Yes` fails, `Default` logs warn and degrades to `Ok(None)`).
- In `SessionTurnSpawnAgentTool::call`:
  - Validate `task`, `mode`, `model`, `workdir`, `sandbox`, `fork_choice` up front.
  - Loop with `let mut retried = false;` and `let mut turn = self.slot.acquire()...;`:
    1. `turn.ensure_open()` → error immediately if closed.
    2. `let fork_token = match session_fork_token(fork_choice, &turn, &self.caller)`:
       - `Ok(token)` → continue
       - `Err(ForkUploadFailure::StaleGeneration)` if `!retried` → `retried = true; turn = self.slot.refresh_if_stale(&turn)...; continue;`
       - `Err(ForkUploadFailure::StaleGeneration)` if `retried` → return `ToolResult::error(...)`
       - `Err(ForkUploadFailure::Error(err))` → return `err`
    3. Send `SpawnApplicationChild` via `turn.send(...)`:
       - `Ok(TaskSpawned { task_id })` → return `ToolResult::text(...)`.
       - `Ok(other)` if `is_stale_generation_response(&other) && !retried`:
         - If `let Some(token) = fork_token.as_ref()` → best-effort `AbortForkUpload` on old `turn`.
         - `retried = true;`
         - `turn = self.slot.refresh_if_stale(&turn)...;`
         - `continue;` (re-runs step 2 so fork context is re-uploaded to the new daemon, then re-sends `SpawnApplicationChild`!).
       - `Ok(other)` → abort fork token if present, return `format_ipc_rejection` (with `coding_requires_git_payload`).
       - `Err(error)` → return `session_tool_error("spawn request", error)` (never retried).

- [ ] **Step 4: Run existing `yi-agent-subagent` tests to verify no regressions**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent
```
Expected: PASS (all existing unit & integration tests pass).

- [ ] **Step 5: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "feat(subagent): transparently refresh and retry once on StaleGeneration across delegation tools"
```

---

### Task 4: End-to-End Integration Tests, Project Progress Doc & CI Verification

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`
- Modify: `docs/project-management/subagent-runtime.md`

**Interfaces:**
- Consumes: `TurnSlot`, `ThreadDelegation`, `install_turn_tools`, `Daemon`, `ManagedContext`, `ScriptedBroker` (or local test broker implementing `ManagedRootAuthority`)
- Produces: Automated regression coverage for all spec §5.2 acceptance criteria and updated project-management doc.

- [ ] **Step 1: Write end-to-end integration test — Embedded mid-turn daemon restart (`fork: false` and `fork: true`)**

In `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`, add:

1. `mid_turn_daemon_restart_refreshes_and_retries_spawn_seamlessly`:
   - Start real `Daemon` A (enforcing session turns) on a workspace + socket path.
   - Build `ThreadRoot` + `ThreadDelegation` + `TurnSlot` + `ToolRegistry` via `install_turn_tools` (with a `CallerContext` containing sample messages for fork testing).
   - Call `spawn_agent` (`fork: false`) → assert `status == "queued"`.
   - Stop `Daemon` A (`daemon_a.stop()`), start `Daemon` B on the **same** workspace & socket path (which generates a brand new `daemon generation`).
   - **Without closing or restarting the turn**, call `spawn_agent` (`fork: false`) → assert success (`status == "queued"`), no `StaleGeneration` error.
   - Call `spawn_agent` (`fork: true`) on a second restart (`Daemon` B → `Daemon` C) → assert success (`status == "queued"`, `"forked": true`), proving fork context re-upload after `StaleGeneration` works.
   - In the same turn, call `wait_agent` / `cancel_agent` → assert they reuse the refreshed turn cleanly without errors.
   - Finish turn (`slot.finish(&mut driver)`) and verify clean close on the live daemon.

- [ ] **Step 2: Write integration test — Managed mode mid-turn restart re-brokers authority (and fails closed if broker refuses)**

In `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`, add:

2. `mid_turn_managed_stale_generation_rebrokers_authority_or_fails_closed`:
   - Using a scripted Unix socket mock daemon + `ManagedContext` with a counting test broker:
     - First `AttachSessionContainer` / `PrepareSessionDelegation` / `BeginSessionTurn` / `RegisterHostExecution` succeed under `gen-1`.
     - First `SpawnApplicationChild` returns `IpcResponse::SessionDelegationRejected { failure: SessionFailure::new(SessionFailureCode::StaleGeneration, "the turn belongs to an older daemon generation") }`.
     - Broker supplies fresh `gen-2` authorization on re-broker; second `AttachSessionContainer` / `PrepareSessionDelegation` / `BeginSessionTurn` / `RegisterHostExecution` / `SpawnApplicationChild` succeed under `gen-2`.
     - Assert `spawn_agent` returns `queued` and broker was invoked once for refresh.
   - Second sub-assertion: when broker refuses on refresh, `spawn_agent` returns an `authority_denied` error and never falls back to `SessionIdentity::Embedded`.

- [ ] **Step 3: Write integration test — Single-retry cap and non-retry on non-`StaleGeneration` errors**

In `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`, add:

3. `mid_turn_stale_generation_retries_at_most_once`:
   - Scripted mock daemon returns `StaleGeneration` on both the initial `SpawnApplicationChild` and the post-refresh `SpawnApplicationChild`.
   - Assert `spawn_agent` returns an error mentioning `StaleGeneration`, and `BeginSessionTurn` was called exactly twice total (1 initial + 1 refresh, never a 3rd).

4. `mid_turn_transport_and_other_rejections_do_not_retry`:
   - Scripted mock daemon drops the connection (EOF / transport error) or returns `SessionClosed` / `AuthorityDenied` on `SpawnApplicationChild`.
   - Assert `spawn_agent` returns error immediately and `BeginSessionTurn` was called only once (no refresh triggered).

- [ ] **Step 4: Run the new integration tests**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-subagent --test session_delegation_client mid_turn_
```
Expected: PASS (4 passed, 0 failed).

- [ ] **Step 5: Update `docs/project-management/subagent-runtime.md`**

Add a completed `[x]` entry under the session delegation section documenting the mid-turn `StaleGeneration` auto-refresh and single retry with code paths (`turn_slot.rs`, `delegation.rs`, `thread_root.rs`, `lib.rs`) and verification command (`cargo test -p yi-agent-subagent --test session_delegation_client mid_turn_`), and update the module count in `docs/project-management/README.md` if the total count changes.

- [ ] **Step 6: Format and run full CI verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-subagent && just ci
```
Expected: `just ci` exits 0 with all 23 gates green.

- [ ] **Step 7: Commit Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs docs/project-management/subagent-runtime.md docs/project-management/README.md
git commit -m "test(subagent): add mid-turn StaleGeneration auto-refresh e2e tests and update docs"
```
