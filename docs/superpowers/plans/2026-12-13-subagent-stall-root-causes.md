# Subagent Stall Root Causes Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate the three root causes of subagent `stalled` terminations: (1) `ProviderTurnAdmissions` lost wakeup, TOCTOU permit leak, and missing terminal cleanup, (2) missing watchdog progress heartbeats during long-running tool calls and on tool-call start after non-fatal tool errors, and (3) orphan `queued` tasks created when `spawn_child_with_objective` fails `workdir` validation after persisting to SQLite.

**Architecture:** All three fixes are surgical and self-contained within `yi-agent-store` (`runtime.rs`) and `yi-agent-subagent` (`lib.rs`), requiring no SQLite schema changes or public API breaks. `ProviderTurnAdmissions` gains a lock-order-safe `in_flight` map and notifies waiters on cross-task assignment; `RuntimeCoordinator` clears `provider_turn_admissions` on terminal paths; the worker loop emits `MeaningfulProgress` on `ToolCall` and periodically while `trace_tool_results` is non-empty; `spawn_child_with_objective` observes `workdir` before mutating supervisor or SQLite state.

**Tech Stack:** Rust, Tokio (`Notify`, `time::interval`, `select!`), SQLite (`rusqlite`), `cargo nextest`, `just ci`.

---

## Global Constraints

- **Worktree workflow:** Do NOT edit on `main`. Create a worktree first: `git worktree add .worktrees/fix-subagent-stall-root-causes -b fix/subagent-stall-root-causes`.
- **Lock-ordering invariant (`runtime.rs`):** NEVER hold `self.resources`, `self.queued`, `self.in_flight`, or `self.assigned` while locking `self.repository`. Within `ProviderTurnAdmissions`, nested lock order is strictly `resources -> queued -> in_flight`; `assigned` is always locked alone.
- **Anti-spin watchdog invariant (`lib.rs`):** Pure `AgentEvent::AssistantText`, streamed stdout, and `ToolResult { is_error: true }` alone must NEVER emit `WorkerWatchdogEvent::MeaningfulProgress`.
- **Pre-merge gates:** Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before committing/merging.

## File Map

- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
  - `ProviderTurnAdmissions` struct (`~4212`), `impl ProviderTurnAdmissions` (`~4410-4541`)
  - `RuntimeCoordinator::release_resident_lease` (`~537-551`)
  - `RuntimeCoordinator::cancel_task` (`~2968-3040`)
  - `RuntimeCoordinator::spawn_child_with_objective` (`~1940-2084`)
  - `mod provider_turn_admission_tests` (`~4633+`)
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`
  - Add integration tests for invalid `workdir` spawn (zero orphan rows) and terminal cleanup releasing `ProviderTurnAdmissions` permits.
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
  - Worker event loop (`~1195-1444`): `ToolCall` meaningful progress + in-flight tool periodic heartbeat.
  - Unit tests in `yi-agent-subagent/src/lib.rs` (`mod tests`).

---

### Task 1: Fix `ProviderTurnAdmissions` Lost Wakeup and TOCTOU Permit Leak

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs:4212-4219, 4410-4542, 4633-4820`

- [ ] **Step 1: Write failing unit tests for lost wakeup and TOCTOU cancellation in `provider_turn_admission_tests`**

Add two tests inside `mod provider_turn_admission_tests` in `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`:

1. `cross_task_assignment_wakes_the_selected_waiter`:
   - Capacity = 1 on `"llm:test"`.
   - `task_a` acquires the sole permit.
   - `task_b` starts waiting via `RuntimeProviderTurnGate::acquire` (enqueued in `resources`, sleeping on `notified.await`).
   - `task_a` drops its lease, then `task_c` calls `acquire_now` immediately (before `task_b` runs) so `grant_next` selects `task_b` (fairness/FIFO) and `task_c` inserts `task_b` into `assigned` and returns `Ok(None)`.
   - Assert `tokio::time::timeout(Duration::from_secs(2), task_b_fut)` resolves `Ok(Ok(_lease))` promptly (currently hangs and times out due to lost wakeup).

2. `cancelling_an_in_flight_grant_rolls_back_permit_and_db_lease`:
   - Capacity = 1 on `"llm:test"`.
   - Insert `task_a` into `in_flight` (or use a test hook / `cancel_task` while `in_flight` is populated via a dedicated helper `acquire_now_with_before_persist_hook` compiled under `#[cfg(test)]`).
   - Hook calls `admissions.cancel_task(&task_a)` right after `grant_next` drops `resources`/`queued` and before `save_provider_turn_grant` finishes.
   - Assert `acquire_now` returns `Ok(None)`, `repository.has_active_lease_prefix(&task_a, "llm:")` is `false`, `assigned` does not contain `task_a`, and `task_b` can immediately acquire `"llm:test"`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(cross_task_assignment_wakes_the_selected_waiter) | test(cancelling_an_in_flight_grant_rolls_back_permit_and_db_lease)'
```
Expected: FAIL (lost wakeup times out; TOCTOU hook/state does not exist yet).

- [ ] **Step 3: Implement `in_flight` tracking and `notify_waiters()` on cross-task assignment**

In `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`:

1. Add `InFlightGrant` and `in_flight: Mutex<HashMap<TaskId, InFlightGrant>>` to `ProviderTurnAdmissions`:
```rust
#[derive(Debug, Clone)]
struct InFlightGrant {
    lease_id: LeaseId,
    cancelled: bool,
}

struct ProviderTurnAdmissions {
    resources: Arc<Mutex<ResourceCoordinator>>,
    repository: Arc<Mutex<RuntimeRepository>>,
    queued: Mutex<HashMap<TaskId, QueuedProviderTurn>>,
    in_flight: Mutex<HashMap<TaskId, InFlightGrant>>,
    assigned: Mutex<HashMap<TaskId, LeaseId>>,
    notify: Arc<Notify>,
}
```

2. Update `ProviderTurnAdmissions::new` to initialize `in_flight: Mutex::new(HashMap::new())`.

3. Refactor `acquire_now` to delegate to `acquire_now_inner` (so `#[cfg(test)]` can inject a `before_persist: impl FnOnce(&TaskId)` hook without changing production callers):
   - Under `resources -> queued -> in_flight`:
     - If `in_flight.get(&task_id).is_some_and(|entry| !entry.cancelled)`, return `Ok(None)`.
     - Enqueue if not in `queued` (preserving priority-change handling).
     - `let Some(grant) = resources.grant_next(resource_key) else { return Ok(None); };`
     - `let cursor = resources.admission_cursor(resource_key);`
     - `queued.remove(&grant.task_id);`
     - `in_flight.insert(grant.task_id.clone(), InFlightGrant { lease_id: grant.lease_id.clone(), cancelled: false });`
     - Drop all three locks.
   - Persist via `save_provider_turn_grant`:
     - On `Err(error)`: remove matching `lease_id` from `in_flight`, release `grant.lease_id` in `resources`, `self.notify.notify_waiters()`, return `Err(error)`.
   - After persist succeeds:
     - Lock `in_flight`: remove `granted_task` if `entry.lease_id == lease_id` and capture `was_cancelled = entry.cancelled`.
     - If `was_cancelled`:
       - `lock_unpoisoned(&self.resources).release(lease_id.clone()).expect("provider turn lease release is idempotent");`
       - `let _ = lock_unpoisoned(&self.repository).release_provider_turn_lease(&lease_id.to_string());`
       - `self.notify.notify_waiters();`
       - `return Ok(None);`
   - If `granted_task == task_id`, return `Ok(Some(ProviderTurnLeaseHandle { ... }))`.
   - Else:
     - `lock_unpoisoned(&self.assigned).insert(granted_task, lease_id);`
     - `self.notify.notify_waiters();`
     - `Ok(None)`

4. Update `ProviderTurnAdmissions::cancel_task`:
```rust
fn cancel_task(&self, task_id: &TaskId) {
    lock_unpoisoned(&self.resources).cancel_task_requests(task_id);
    lock_unpoisoned(&self.queued).remove(task_id);
    if let Some(entry) = lock_unpoisoned(&self.in_flight).get_mut(task_id) {
        entry.cancelled = true;
    }
    if let Some(lease_id) = lock_unpoisoned(&self.assigned).remove(task_id) {
        lock_unpoisoned(&self.resources)
            .release(lease_id.clone())
            .expect("provider turn lease release is idempotent");
        let _ = lock_unpoisoned(&self.repository)
            .release_provider_turn_lease(&lease_id.to_string());
    }
    self.notify.notify_waiters();
}
```

- [ ] **Step 4: Run `provider_turn_admission_tests` including deadlock test**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(provider_turn_admission_tests) | test(reconcile_worker_events_does_not_deadlock_with_provider_turn_admissions)'
```
Expected: PASS.

---

### Task 2: Clean Up `ProviderTurnAdmissions` on All Runtime Terminal Paths

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs:537-551, 2993-3038`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

- [ ] **Step 1: Write failing test verifying terminal watchdog / cancellation clears `provider_turn_admissions`**

Add a test in `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (`provider_turn_admission_tests` or a coordinator test with access to `provider_turn_admissions`):
- Open a `RuntimeCoordinator` with a session and two child tasks (`child_a`, `child_b`), configure `"llm:test"` capacity = 1.
- Assign a `"llm:test"` lease to `child_a` in `coordinator.provider_turn_admissions` (via `acquire_now` from `child_b` after queueing `child_a`, so `child_a` sits in `assigned` holding the permit).
- Call `coordinator.record_watchdog_terminal(&session, &child_a, WatchdogTerminal::Stalled, evidence).await.unwrap()`.
- Assert `coordinator.provider_turn_admissions.acquire_now(..., child_b, ..., "llm:test", Normal)` immediately returns `Ok(Some(_))` (currently returns `Ok(None)` because `child_a`'s assigned lease was never released).

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(watchdog_terminal_releases_provider_turn_admission)'
```
Expected: FAIL.

- [ ] **Step 3: Wire `self.provider_turn_admissions.cancel_task(task)` into terminal cleanup**

In `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`:

1. In `release_resident_lease(&self, task: &TaskId)` (around line 550):
   - After releasing the resident lease and removing from `self.resident_tasks`, call:
     ```rust
     self.provider_turn_admissions.cancel_task(task);
     ```
   - Verify no caller holds `self.repository` when invoking `release_resident_lease` (already required by existing lock-order invariant at lines 540-543, 2906-2907, 3027-3029, 3697, 3722-3730, 4070).

2. In `cancel_task` (around lines 3028-3032):
   - After `repository` is dropped, for tasks in `awaiting_stop`, also call `self.provider_turn_admissions.cancel_task(task)` immediately so cancelled tasks waiting for stop confirmation do not hold queued/assigned `llm:*` slots during `STOP_CONFIRMATION_GRACE`:
     ```rust
     for task in &awaiting_stop {
         self.provider_turn_admissions.cancel_task(task);
     }
     ```

- [ ] **Step 4: Run tests to verify pass and no deadlock regressions**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(watchdog_terminal_releases_provider_turn_admission) | test(reconcile_worker_events_does_not_deadlock_with_provider_turn_admissions)'
```
Expected: PASS.

---

### Task 3: Add Watchdog Progress on `ToolCall` Start and Periodic In-Flight Tool Heartbeat

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:1195-1444` (and `mod tests`)

- [ ] **Step 1: Write failing unit tests in `yi-agent-subagent/src/lib.rs`**

Add unit tests covering the three behaviors:
1. `tool_call_reports_meaningful_progress_and_failed_tool_result_does_not`:
   - Drive a worker with a mock provider that emits a `ToolCall` whose tool returns `ToolResult::error("boom")` and then finishes with text.
   - Drain `reporter.take_watchdog_events()`.
   - Assert `MeaningfulProgress` count is exactly `1` (from `ToolCall`, not from `ToolResult::error` and not from `AssistantText`).
2. `in_flight_long_tool_emits_periodic_meaningful_progress_heartbeat`:
   - Configure a short test heartbeat interval (e.g., `Duration::from_millis(30)`).
   - Run a mock tool that sleeps `110ms` before returning `ToolResult::text("ok")`.
   - Assert `MeaningfulProgress` count is `>= 3` (1 from `ToolCall` + at least 2 periodic ticks + 1 from successful `ToolResult`).
3. `assistant_text_without_in_flight_tool_emits_no_heartbeat`:
   - With the same short test heartbeat interval (`30ms`), stream slow `AssistantText` chunks over `100ms` with zero tool calls.
   - Assert `MeaningfulProgress` count is `0`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(tool_call_reports_meaningful_progress) | test(in_flight_long_tool_emits_periodic_meaningful_progress_heartbeat) | test(assistant_text_without_in_flight_tool_emits_no_heartbeat)'
```
Expected: FAIL.

- [ ] **Step 3: Implement `ToolCall` progress reporting and in-flight tool heartbeat**

In `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`:

1. Define the production heartbeat interval constant and a clean test-overridable accessor (or field on `AgentWorkerFactory` / worker config with default `Duration::from_secs(60)`):
   ```rust
   const DEFAULT_IN_FLIGHT_TOOL_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
   ```
   (Using a field on `AgentWorkerFactory` with `#[cfg(test)] fn with_tool_heartbeat_interval(...)` or similar avoids any global state race between parallel tests.)

2. Inside the worker's `'run` loop (before the inner `loop` around line 1202):
   ```rust
   let mut tool_heartbeat = tokio::time::interval(tool_heartbeat_interval);
   tool_heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
   tool_heartbeat.tick().await; // consume immediate zero-delay tick
   ```

3. Inside `tokio::select!` (around line 1208), add:
   ```rust
   _ = tool_heartbeat.tick(), if !trace_tool_results.is_empty() => {
       reporter.report_meaningful_progress();
   },
   ```

4. Inside `Some(AgentEvent::ToolCall { id, name, input }) =>` (around line 1428):
   - If `trace_tool_results.is_empty()`, call `tool_heartbeat.reset()` so the first periodic heartbeat fires one full interval after the tool starts.
   - Insert into `trace_tool_results`, emit trace facts as today, and call:
     ```rust
     reporter.report_meaningful_progress();
     ```

5. Keep `Some(AgentEvent::ToolResult { id, result })` unchanged (`!result.is_error` still calls `reporter.report_meaningful_progress()`; `is_error: true` does not).

- [ ] **Step 4: Run `yi-agent-subagent` tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-subagent -E 'test(tool_call_reports_meaningful_progress) | test(in_flight_long_tool_emits_periodic_meaningful_progress_heartbeat) | test(assistant_text_without_in_flight_tool_emits_no_heartbeat)'
```
Expected: PASS.

---

### Task 4: Validate `workdir` Before Mutating State in `spawn_child_with_objective`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime.rs:1952-2084`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

- [ ] **Step 1: Write failing integration test in `runtime_coordinator.rs`**

Add `invalid_coding_workdir_leaves_no_orphan_task_in_supervisor_or_store`:
- Open a `RuntimeCoordinator` with a `WorkerWorkspaceRegistry` whose `observe_workdir` returns `Err(WorkerError::Workspace("workdir does not exist".into()))` for a missing path.
- Call `coordinator.spawn_child_with_objective(&session, &root, "implement".into(), ChildWriteMode::Coding, None, Some(missing_path), None, None, None, None).await`.
- Assert it returns `Err(...)`.
- Assert `coordinator.list_tasks(&session)` (or repository `tasks` count for the session) still has only the root task (`len == 1`) and zero `queued` child rows in SQLite.

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_coordinator -E 'test(invalid_coding_workdir_leaves_no_orphan_task_in_supervisor_or_store)'
```
Expected: FAIL (currently creates an orphan `queued` task in supervisor and SQLite).

- [ ] **Step 3: Move `observe_workdir` validation before supervisor spawn and DB insert**

In `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (`spawn_child_with_objective`):

1. Right after resolving `workdir` (before `let parent_extra = ...` and `supervisor.spawn_with_objective`):
   ```rust
   let observed_workspace = if workspace_mode == ChildWriteMode::Coding
       && let Some(workdir) = workdir.as_deref()
   {
       let registry = self.factory.worker_workspace_registry().ok_or_else(|| {
           RuntimeCoordinatorError::Supervisor(
               "coding child requires a prepared-workspace registry".into(),
           )
       })?;
       let observed = registry
           .observe_workdir(workdir)
           .map_err(|error| RuntimeCoordinatorError::Supervisor(error.to_string()))?;
       Some((registry, observed))
   } else {
       None
   };
   ```

2. At the original site (lines 2067-2079, after `create_child_task_with_attempt_and_objective` and `set_task_extra_roots` succeed):
   ```rust
   if let Some((registry, observed)) = observed_workspace {
       registry.register_prepared(&observed);
   }
   ```

- [ ] **Step 4: Run the test and existing `runtime_coordinator` workdir tests**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_coordinator -E 'test(invalid_coding_workdir_leaves_no_orphan_task_in_supervisor_or_store) | test(a_coding_child_runs_in_the_workdir_its_parent_prepared)'
```
Expected: PASS.

---

### Task 5: Formatting, Full Crate Tests, and `just ci` Verification

**Files:**
- Check all modified files in the worktree.

- [ ] **Step 1: Format and run affected crate suites**

```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-store && just test-crate yi-agent-subagent
```
Expected: All tests pass.

- [ ] **Step 2: Run full `just ci`**

```bash
cd yi-agent-rs && just ci
```
Expected: All 24 CI gates pass.

- [ ] **Step 3: Commit in worktree and hand off for merge**

Commit with conventional commit message (no `Co-Authored-By` trailer):
```
fix(subagent): fix provider turn permit leaks, tool watchdog stalls, and orphan workdir spawns
```
