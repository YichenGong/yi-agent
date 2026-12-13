# Subagent Stall Root Causes Fix Design

**Date:** 2026-12-13
**Status:** Draft

## Context

In the `看板 · 2026-12-13-subagent-token-usage-freshness-design` session (and across concurrent subagent runs), a large number of dispatched subagents terminated as `stalled`. Investigation of `runtime.sqlite` and daemon traces isolated three independent root causes:

1. **`ProviderTurnAdmissions` lost wakeup + TOCTOU permit leak + missing terminal cleanup** (`yi-agent-rs/crates/yi-agent-store/src/runtime.rs`):
   - **Lost wakeup**: When `acquire_now` selects a queued task `granted_task != task_id`, it inserts `(granted_task, lease_id)` into `self.assigned` and returns `Ok(None)` without calling `self.notify.notify_waiters()`. If `granted_task` is already awaiting `notified.await`, nobody wakes it; it holds a `llm:<profile>` slot idle until the 300s watchdog kills it as `stalled`.
   - **TOCTOU leak window**: `acquire_now` drops `self.resources` and `self.queued` before writing `save_provider_turn_grant` to SQLite, then inserts `(granted_task, lease_id)` into `self.assigned` afterwards. If `cancel_task(&granted_task)` runs during the SQLite write, it finds nothing in `queued` or `assigned`; when the write returns, `acquire_now` inserts the dead task's `lease_id` into `self.assigned`, permanently leaking a `ResourceCoordinator` permit and an active `resource_leases` row.
   - **Missing terminal cleanup**: `ProviderTurnAdmissions::cancel_task` is only invoked from `ProviderTurnWaitCleanup::drop`. When `RuntimeCoordinator` terminates a task via watchdog (`record_watchdog_terminal`), cancellation (`cancel_task`), cascade (`persist_cascaded_tasks`), or stop confirmation (`release_resident_lease`), it releases `resident:global` but never clears `provider_turn_admissions` in-memory state. Over time, `llm:<profile>` capacity (`DEFAULT_LLM_PER_PROVIDER_KEY = 8`, 7 normal + 1 coordination reserve) drains to 0, deadlocking all subsequent subagents across sessions until daemon restart.

2. **Watchdog idle heartbeat blind to in-flight long tools and post-error tool progress** (`yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`):
   - `reporter.report_meaningful_progress()` is called in only one place: `AgentEvent::ToolResult` when `!result.is_error`.
   - A single healthy long-running tool call (e.g., cold `cargo test` in a fresh worktree taking >300s) emits no `ToolResult` before `max_idle_time_secs` (300s) expires, causing a false `stalled` kill.
   - A non-fatal tool error (`is_error: true`) followed by another tool call does not reset `last_meaningful_at`, so combined elapsed time across consecutive tool steps can falsely trip the 300s idle threshold.

3. **`spawn_child_with_objective` persists task before validating `workdir`** (`yi-agent-rs/crates/yi-agent-store/src/runtime.rs`):
   - For `ChildWriteMode::Coding`, `supervisor.spawn_with_objective` and `repository.create_child_task_with_attempt_and_objective` run before `registry.observe_workdir(workdir)`.
   - When `observe_workdir` returns an error (e.g., non-existent directory or invalid git worktree), `?` returns immediately without rolling back the supervisor entry or SQLite rows. The task remains orphaned in `queued` state with no `task_started` event and is marked `stalled` by the watchdog 330s later.

## Goals

- Eliminate lost wakeups, TOCTOU permit leaks, and terminal-path permit leaks in `ProviderTurnAdmissions`, while strictly preserving the lock-ordering invariant tested by `reconcile_worker_events_does_not_deadlock_with_provider_turn_admissions`.
- Keep healthy workers alive across long-running tool calls and across non-fatal tool-error recovery without relaxing the anti-spin invariant (generated assistant text and streamed stdout must still never count as meaningful progress).
- Prevent invalid `workdir` spawns from creating orphan `queued` tasks in supervisor memory or SQLite.

## Non-Goals

- Changing `DEFAULT_LLM_PER_PROVIDER_KEY` or `WatchdogLimits::default().max_idle_time_secs` (300s).
- Changing `WatchdogTerminal` semantics or SQLite schema migrations.
- Modifying `ResourceCoordinator` fairness policy.

---

## Detailed Design

### Fix 1: `ProviderTurnAdmissions` Wakeup, TOCTOU Guard, and Terminal Cleanup

**File:** `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`

#### 1.1 Notify on Cross-Task Assignment
In `ProviderTurnAdmissions::acquire_now`, when `granted_task != task_id`:
- Insert `(granted_task, lease_id)` into `self.assigned`.
- Immediately call `self.notify.notify_waiters()` before returning `Ok(None)`.

#### 1.2 In-Flight Grant Tracking (Close TOCTOU Window)
Add an `in_flight` map to `ProviderTurnAdmissions`:

```rust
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

**Lock-order invariant (MUST NOT be violated):**
- Never hold `resources`, `queued`, `in_flight`, or `assigned` while acquiring `repository`.
- Lock acquisition order among in-memory maps when nested: `resources -> queued -> in_flight`. `assigned` is always locked alone.

**`acquire_now` flow:**
1. Check `self.assigned.remove(&task_id)` as today.
2. Lock `resources`, `queued`, `in_flight`:
   - If `in_flight.get(&task_id).is_some_and(|entry| !entry.cancelled)`, another caller is currently persisting a grant for `task_id`; drop locks and return `Ok(None)` without enqueuing a duplicate request.
   - Enqueue `task_id` if not already in `queued` (handling priority change as today).
   - Call `resources.grant_next(resource_key)`. If `None`, return `Ok(None)`.
   - Remove `grant.task_id` from `queued`.
   - Insert `(grant.task_id.clone(), InFlightGrant { lease_id: grant.lease_id.clone(), cancelled: false })` into `in_flight`.
   - Drop `in_flight`, `queued`, `resources`.
3. Persist via `lock_unpoisoned(&self.repository).save_provider_turn_grant(...)`:
   - On `Err(error)`:
     - Remove `grant.task_id` from `in_flight` if its `lease_id == grant.lease_id`.
     - Release `grant.lease_id` in `self.resources`.
     - Call `self.notify.notify_waiters()`.
     - Return `Err(error)`.
4. After `save_provider_turn_grant` succeeds:
   - Lock `in_flight` and check/remove the entry for `granted_task` (only if `entry.lease_id == lease_id`).
   - If `was_cancelled` is `true`:
     - Release `lease_id` in `self.resources`.
     - Release `lease_id` in `self.repository` (`release_provider_turn_lease`).
     - Call `self.notify.notify_waiters()`.
     - Return `Ok(None)` (never hand out or assign a cancelled task's lease).
5. Otherwise:
   - If `granted_task == task_id`: return `Ok(Some(ProviderTurnLeaseHandle { ... }))`.
   - Else: insert `(granted_task, lease_id)` into `self.assigned`, call `self.notify.notify_waiters()`, and return `Ok(None)`.

**`cancel_task(&self, task_id: &TaskId)` flow:**
1. `lock_unpoisoned(&self.resources).cancel_task_requests(task_id);`
2. `lock_unpoisoned(&self.queued).remove(task_id);`
3. Under `lock_unpoisoned(&self.in_flight)`: if `let Some(entry) = in_flight.get_mut(task_id)`, set `entry.cancelled = true;`.
4. Under `lock_unpoisoned(&self.assigned)`: if `let Some(lease_id) = assigned.remove(task_id)`, drop the `assigned` guard, then release `lease_id` in `self.resources` and `self.repository.release_provider_turn_lease(&lease_id.to_string())`.
5. `self.notify.notify_waiters();`

#### 1.3 Clean Up `ProviderTurnAdmissions` on Runtime Terminal Paths
- In `RuntimeCoordinator::release_resident_lease(&self, task: &TaskId)` (which is called on all terminal paths after `self.repository` is dropped: `record_watchdog_terminal`, `persist_cascaded_tasks`, `cancel_task`, `reconcile_worker_events`, `release_confirmed_stops`), call `self.provider_turn_admissions.cancel_task(task)`.
- In `RuntimeCoordinator::cancel_task`, also call `self.provider_turn_admissions.cancel_task(&task)` for tasks placed into `awaiting_stop` right after the `repository` guard is dropped (before `await_confirmed_stops`), so cancelled tasks waiting on an `llm:*` turn release their queued/assigned slot immediately instead of waiting for `STOP_CONFIRMATION_GRACE`.

---

### Fix 2: Watchdog Progress Heartbeat for Active Tool Calls

**File:** `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`

#### 2.1 Report Meaningful Progress on Tool Invocation Start
In the worker event loop (`AgentEvent::ToolCall { id, name, input }`):
- Keep existing `trace_tool_results.insert(id, name.clone())` and trace aggregation.
- Call `reporter.report_meaningful_progress()`.
- Rationale: Starting a tool call is an external state-changing or I/O action, not pure model text output. This handles the case where a previous tool returned `is_error: true` and the model immediately invokes a follow-up tool, while keeping a worker that fails a tool and then hangs (never calling another tool) subject to stall detection.

#### 2.2 Periodic Keepalive Heartbeat While Tools Are In Flight
- Define `const IN_FLIGHT_TOOL_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);` (comfortably below the 300s default `max_idle_time_secs`, low write frequency).
- Create a `tokio::time::interval(heartbeat_interval)` with `MissedTickBehavior::Delay` before entering the inner event loop, skipping the immediate first tick (or resetting it when a tool starts).
- Add a branch to the worker's `tokio::select!` loop:
  ```rust
  _ = tool_heartbeat.tick(), if !trace_tool_results.is_empty() => {
      reporter.report_meaningful_progress();
  }
  ```
- **Invariants preserved:**
  - When `trace_tool_results.is_empty()` (streaming assistant text, waiting on LLM, or idle between turns), the heartbeat branch is disabled — generated text and repeated stdout still NEVER refresh `last_meaningful_at`.
  - Long-running tools (e.g., cold `cargo test` > 300s) stay alive across `max_idle_time_secs`, while remaining bounded by `max_wall_time_secs` (3600s) and the tool's own timeout / stuck-output watchdog.
  - `AgentEvent::ToolResult { is_error: true, .. }` still does NOT itself report progress.
- Extract or parameterize the heartbeat interval for unit testing (e.g., a small helper or `#[cfg(test)]` override / internal worker loop helper) so tests verify keepalive emission deterministically in <1s.

---

### Fix 3: Validate `workdir` Before Mutating State in `spawn_child_with_objective`

**File:** `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`

In `RuntimeCoordinator::spawn_child_with_objective`:
1. Move the `workspace_mode == ChildWriteMode::Coding && let Some(workdir) = workdir.as_deref()` check and `registry.observe_workdir(workdir)` call **before** `supervisor.spawn_with_objective(...)` and **before** `repository.create_child_task_with_attempt_and_objective(...)`.
2. Hold `observed_workspace: Option<(Arc<dyn WorkerWorkspaceRegistry>, WorkerWorkspace)>` across the supervisor + repository writes.
3. Call `registry.register_prepared(&observed)` only **after** both supervisor spawn and repository persistence (including `set_task_extra_roots`) succeed.
4. Result:
   - Invalid `workdir` (missing directory, non-git repo, missing registry) returns `Err` immediately with zero supervisor mutations and zero SQLite rows created.
   - A repository write failure leaves `register_prepared` uncalled.

---

## Testing & Verification Strategy

1. **`yi-agent-store` unit & integration tests**:
   - **Lost wakeup regression**: Task A holds the single `llm:test` permit; Task B waits on `RuntimeProviderTurnGate::acquire`; Task C also calls `acquire_now` when A releases (or A releases and C triggers `grant_next` which selects B). Assert B wakes up promptly without timing out and receives the lease.
   - **TOCTOU cancellation regression**: Simulate/interleave `cancel_task(granted_task)` during `in_flight` state (after `grant_next` removes from `queued` and before post-persist assignment); verify `acquire_now` rolls back both `ResourceCoordinator` capacity and the SQLite `resource_leases` row, and a subsequent task can immediately acquire the slot.
   - **Terminal cleanup regression**: Place a task in `ProviderTurnAdmissions` (`queued` and `assigned`), then invoke `RuntimeCoordinator::record_watchdog_terminal` / `cancel_task`; verify the task's `llm:*` permit is freed and a new task can acquire immediately.
   - **Lock-order safety**: Existing `reconcile_worker_events_does_not_deadlock_with_provider_turn_admissions` must continue to pass.
   - **Invalid `workdir` spawn regression**: Call `spawn_child_with_objective` with `ChildWriteMode::Coding` and a non-existent `workdir`; assert it returns `Err`, the supervisor has no child task, and SQLite `tasks` / `attempts` contain zero rows for the failed spawn.

2. **`yi-agent-subagent` unit tests**:
   - **ToolCall progress**: Verify `AgentEvent::ToolCall` emits `WorkerWatchdogEvent::MeaningfulProgress`, and `AgentEvent::ToolResult { is_error: true }` alone does not emit an extra `MeaningfulProgress`.
   - **In-flight tool heartbeat**: Run a mock tool that sleeps longer than a short test heartbeat interval; verify `WorkerWatchdogEvent::MeaningfulProgress` is emitted periodically while the tool is in flight, and stops once `ToolResult` arrives.
   - **Anti-spin preservation**: Verify pure `AssistantText` streaming without any in-flight tool emits zero `MeaningfulProgress` events even across multiple heartbeat intervals.

3. **Full verification**:
   - `cargo fmt --all`
   - `just test-crate yi-agent-store` and `just test-crate yi-agent-subagent`
   - `just ci` green before merge.
