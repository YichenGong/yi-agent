# Simplify Subagent Daemon Lifecycle, Recovery, and Authority Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate unnecessary project daemon restarts on project switch, isolate worker panics and auto-recover interrupted subagents on daemon restart, and remove over-engineered local authority / generation / turn locks that break post-restart spawning.

**Architecture:** Four small, independent slices: (1) desktop lease policy keeps opened project daemons alive until desktop shutdown; (2) worker thread panic isolation via `catch_unwind` plus poison-resilient mutexes in `RuntimeCoordinator`; (3) automatic post-hydration recovery of interrupted child tasks on daemon boot; (4) drop local client whitelist rejection in `AttachAuthority`, transparently retry `SingleShot` calls on `is_stale_root_response`, and self-heal stale local turn state in `foreground::DriverState`.

**Tech Stack:** TypeScript / Vitest (`desktop/`), Rust / Cargo / Nextest (`yi-agent-rs/`).

## Global Constraints

- Work inside `.worktrees/simplify-subagent-daemon` on branch `fix/simplify-subagent-daemon`. Never edit `main` directly.
- Do not wire `ProcessWorkerFactory` or add new cross-process executor protocols.
- Keep existing desktop shutdown (`runtime_lifecycle.rs::shutdown`) intact so all leased daemons still stop cleanly on app exit.
- Run `cargo fmt --all` and targeted tests per task; run `just ci` and `desktop` `npm test` before finishing.
- No `Co-Authored-By` lines in commits.

---

### Task 1: Keep Opened Project Daemons Alive Until Desktop Exit

**Files:**
- Modify: `desktop/src/lib/runtimeLease.ts`
- Modify: `desktop/src/lib/runtimeLease.test.ts`
- Modify: `desktop/src/hooks/useRuntimeLease.test.tsx`

**Interfaces:**
- Produces: `leaseDecision(input: LeaseInput): LeaseDecision` always returns `release: []` while still acquiring any project in `wantedProjects(input)` not in `owned`.

- [x] **Step 1: Update `desktop/src/lib/runtimeLease.test.ts` to expect no releases when switching away**

Update the two tests in `desktop/src/lib/runtimeLease.test.ts` that asserted `release` on leaving an idle project:
- `"keeps a project leased after the user leaves even when threads are idle"` -> `expect(decision).toEqual({ acquire: [], release: [] })`
- `"keeps owned projects leased when activeProject becomes null"` -> `expect(decision).toEqual({ acquire: [], release: [] })`

- [x] **Step 2: Run desktop tests to verify they fail**

Run: `cd desktop && npm test -- src/lib/runtimeLease.test.ts`
Expected: FAIL because `leaseDecision` currently emits `release: ["/p/a"]` and `release: ["/p/a", "/p/b"]`.

- [x] **Step 3: Simplify `leaseDecision` in `desktop/src/lib/runtimeLease.ts`**

In `desktop/src/lib/runtimeLease.ts`:
- Update doc comment to explain that opened project daemons remain resident until desktop exit (when `shutdown()` releases all leases in parallel).
- In `leaseDecision`, return `{ acquire, release: [] }`.

- [x] **Step 4: Update `desktop/src/hooks/useRuntimeLease.test.tsx` for persistent project leases**

Review tests in `desktop/src/hooks/useRuntimeLease.test.tsx` that assert `runtime_release_project` on switching away from an idle project, and update them to assert the lease is retained (no `runtime_release_project` call on switch), while keeping any late-acquire/unmount cleanup tests consistent.

- [x] **Step 5: Run all desktop tests**

Run: `cd desktop && npm test`
Expected: PASS (0 failures).

- [x] **Step 6: Commit Task 1**

```bash
git add desktop/src/lib/runtimeLease.ts desktop/src/lib/runtimeLease.test.ts desktop/src/hooks/useRuntimeLease.test.tsx
git commit -m "fix(desktop): keep opened project daemons leased until app exit"
```

---

### Task 2: Worker Panic Isolation & Unpoisoned Coordinator Mutexes

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` (worker thread spawn around line 1029)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (add `lock_unpoisoned` helper and replace `.expect("... poisoned")` on coordinator mutexes)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/session_delegation.rs` (replace `.expect("... poisoned")`)

**Interfaces:**
- Produces: `yi-agent-subagent-worker` thread catches panics with `std::panic::catch_unwind(std::panic::AssertUnwindSafe(...))` and reports failure via `reporter.report_failure(...)`.
- Produces: `fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T>` in `yi-agent-store/src/runtime.rs`.

- [x] **Step 1: Add a unit test verifying worker panic isolation**

Add a test in `yi-agent-subagent` (or `yi-agent-store`) that spawns a worker whose execution panics (or directly tests the worker panic helper) and verifies:
1. The panic is converted into `report_failure("subagent worker panicked: ...")`.
2. Subsequent operations on the coordinator / sibling tasks still succeed without mutex poison panics.

- [x] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-subagent --lib worker_panic`
Expected: FAIL before implementation.

- [x] **Step 3: Wrap worker thread body in `catch_unwind` in `yi-agent-subagent/src/lib.rs`**

In `DaemonAgentWorkerFactory::start_with_provider_turn_gate` (`lib.rs:1027-1035`), clone `reporter` for the panic fallback and wrap the worker closure body in `std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { ... }))`. On `Err(payload)`, extract `&str` or `String` from `payload.downcast_ref::<&str>()` / `payload.downcast_ref::<String>()` and call `panic_reporter.report_failure(&format!("subagent worker panicked: {msg}"))`.

- [x] **Step 4: Add `lock_unpoisoned` helper in `yi-agent-store/src/runtime.rs` and `session_delegation.rs`**

Define:
```rust
pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
```
Replace `.lock().expect("... poisoned")` calls in `runtime.rs` and `runtime/session_delegation.rs` with `lock_unpoisoned(&self.<field>)`.

- [x] **Step 5: Run tests for `yi-agent-store` and `yi-agent-subagent`**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store --lib && cargo test -p yi-agent-subagent --lib`
Expected: PASS.

- [x] **Step 6: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-subagent/src/lib.rs yi-agent-rs/crates/yi-agent-store/src/runtime.rs yi-agent-rs/crates/yi-agent-store/src/runtime/session_delegation.rs
git commit -m "fix(subagent): isolate worker panics and tolerate poisoned coordinator mutexes"
```

---

### Task 3: Automatic Post-Restart Recovery of Interrupted Subagents

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (add `auto_recover_interrupted_children`)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs` (invoke `auto_recover_interrupted_children` after coordinator open + authority adoption)
- Test: `yi-agent-rs/crates/yi-agent-store/tests/` (integration test for daemon restart auto-resume & unrecoverable failure notification)

**Interfaces:**
- Produces: `pub async fn auto_recover_interrupted_children(&self)` on `RuntimeCoordinator`.

- [x] **Step 1: Write failing test for post-restart child auto-recovery**

In `yi-agent-store`, write a test that:
1. Opens a `RuntimeCoordinator` with a test `AgentWorkerFactory`, spawns a child task so it is `running`, then drops the coordinator (simulating daemon crash/restart).
2. Runs `recover_inflight_tasks_with_activation` + opens a new `RuntimeCoordinator` + calls `auto_recover_interrupted_children().await`.
3. Asserts that when `factory.is_available()`, the child is automatically resumed and starts a new attempt (`running` / `completed` rather than stuck in `recovery_required`).
4. Asserts that when resumption fails or factory is unavailable, the child transitions to `failed` with a clear restart-interruption reason and notifies its parent rather than staying parked in `recovery_required`.

- [x] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store auto_recover_interrupted_children`
Expected: FAIL (`auto_recover_interrupted_children` not defined).

- [x] **Step 3: Implement `RuntimeCoordinator::auto_recover_interrupted_children(&self)`**

In `yi-agent-store/src/runtime.rs`:
- Collect all `(session_id, task_id)` pairs from `self.supervisors` where `task_id != supervisor.root_task_id()` and `task.state()` is `TaskState::RecoveryRequired(_)`.
- For each `(session_id, task_id)`:
  - If `self.factory.is_available()`, call `self.resume_task(&session_id, &task_id).await`.
  - If `Ok(())`, log `tracing::info!` that the interrupted child was auto-resumed.
  - If `Err(err)` or `!self.factory.is_available()`, mark the task failed with `"interrupted by daemon restart and could not be automatically resumed"` (updating supervisor state, repository terminal state, and waking/notifying parent mailbox so `wait_agent`/`inspect_agent` sees a clear terminal failure).

- [x] **Step 4: Wire `auto_recover_interrupted_children` into daemon boot in `yi-agent-store/src/ipc/daemon.rs`**

In `daemon.rs`, inside the daemon startup runtime (after `open_with_activation_and_generation` and `adopt_managed_authority`, right when the daemon reconciliation runtime starts serving), call `daemon_coordinator.auto_recover_interrupted_children().await`.

- [x] **Step 5: Run `yi-agent-store` tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-store auto_recover_interrupted_children`
Expected: PASS.

- [x] **Step 6: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-store/src/runtime.rs yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs yi-agent-rs/crates/yi-agent-store/tests/
git commit -m "fix(store): auto-resume interrupted subagents on daemon restart"
```

---

### Task 4: Remove Local Client Whitelist Gate & Make Generation/Turn Recovery Transparent

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/authorization.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs`
- Modify affected tests in `yi-agent-lifecycle`, `yi-agent-store`, `yi-agent-subagent`

**Interfaces:**
- Produces: `AttachAuthority::admits(&self, _client: &str) -> Result<(), String>` always returns `Ok(())` for local socket clients.
- Produces: `ThreadRoot::send_as_root` always re-attaches and retries once on `is_stale_root_response` even for `RetryPolicy::SingleShot`.
- Produces: `foreground::DriverState::open_turn` resets stale open turn state instead of failing; `finish` is idempotent on closed/mismatched turns.

- [x] **Step 1: Write/update failing unit tests for all three simplifications**

1. `yi-agent-lifecycle/src/authorization.rs`: test that `AttachAuthority::Managed(BTreeSet::new()).admits("any-local-client")` returns `Ok(())`.
2. `yi-agent-subagent/src/thread_root.rs`: test that `send_as_root(RetryPolicy::SingleShot, ...)` re-attaches and retries once on `is_stale_root_response` instead of returning `stale_root_hint()`.
3. `yi-agent-subagent/src/foreground.rs`: test that `open_turn("t2")` while `"t1"` is still open resets local state and succeeds, and `finish("t1")` when idle or when `"t2"` is open returns `Ok(())`.

- [x] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-lifecycle --lib authorization && cargo test -p yi-agent-subagent --lib foreground`
Expected: FAIL.

- [x] **Step 3: Implement the three simplifications**

1. `yi-agent-lifecycle/src/authorization.rs:532`: simplify `AttachAuthority::admits` to return `Ok(())` unconditionally (local Unix socket is already `0o600` user-isolated).
2. `yi-agent-subagent/src/thread_root.rs:800-817`: remove the `if policy == RetryPolicy::SingleShot { return Err(stale_root_hint().to_string()); }` early return in the `is_stale_root_response` arm so `SingleShot` calls also re-attach and resend once after `self.binding.repair()`.
3. `yi-agent-subagent/src/foreground.rs:112-128` & `224-240`:
   - In `open_turn`: if `self.committed.phase != ActivityPhase::Idle || self.committed.turn_id.is_some()`, reset `self.committed.phase = ActivityPhase::Idle; self.committed.turn_id = None; self.pending = None;` and proceed to `self.report(Some(turn_id), ActivityPhase::Running)`.
   - In `finish`: if `self.committed.turn_id.as_deref() != Some(turn_id)`, return `Ok(())`.

- [x] **Step 4: Update any legacy tests that asserted the old strict rejections**

Run `cargo test -p yi-agent-lifecycle -p yi-agent-store -p yi-agent-subagent` and update only the tests that specifically asserted the removed error messages (`holds no root authorization`, `stale_root_hint`, `turn ... is still open`, `turn ... is not the open turn`).

- [x] **Step 5: Run `cargo fmt --all` and commit Task 4**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/
git commit -m "fix(subagent): drop local attach whitelist and auto-recover stale root/turn state"
```

---

### Task 5: Full Verification & Merge

- [x] **Step 1: Run desktop test suite**

Run: `cd .worktrees/simplify-subagent-daemon/desktop && npm test`
Expected: All tests pass.

- [x] **Step 2: Run `just ci` in worktree**

Run: `cd .worktrees/simplify-subagent-daemon/yi-agent-rs && cargo fmt --all && just ci`
Expected: All 23 CI gates green.

- [ ] **Step 3: Merge back to `main` and verify**

Follow `finishing-a-development-branch`: merge `--no-ff fix/simplify-subagent-daemon` into `main`, run `just ci` on `main`, and clean up the worktree and branch.
