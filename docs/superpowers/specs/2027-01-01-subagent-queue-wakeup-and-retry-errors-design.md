# Subagent Queue Wakeup & Provider Retry Error Passthrough

**Date:** 2027-01-01
**Status:** Approved for implementation
**Scope:** `yi-agent-core` (`subagent/worker.rs`, `agent.rs`), `yi-agent-subagent` (`lib.rs`, `worker_launch.rs`), `yi-agent-store` (`schedule.rs`, `repository/mod.rs`, `repository/watchdog.rs`, `repository/task/transition.rs`, `runtime/mod.rs`, `runtime/worker.rs`, `runtime/control.rs`, `runtime/maintenance.rs`, `runtime/shutdown.rs`, `ipc/daemon.rs`)

---

## 1. Background & Problem Evidence

Production telemetry over a 14-day window (2,047 subagent runs across main sessions and Kanban workers; 124 non-cancellation technical failures) revealed two systemic reliability bugs in the subagent runtime:

1. **Queued subagents starve and get killed as `stalled` / `timed_out` (11 `stalled` failures, 9% of technical failures, plus inflated wall-time consumption):**
   - `RuntimeCoordinator::release_resident_lease` (`runtime/mod.rs`) frees a resident concurrency slot (`max_resident_tasks`) without triggering `wake_queued_residents()`.
   - `wake_queued_residents()` (`runtime/mod.rs:935`) returns early whenever `self.live_admission.is_none()`, which is always true when no live memory-admission callback is installed—leaving queued tasks stuck even when slots are available.
   - `schedule::evaluate_watchdog` does not distinguish `Queued` / `WaitingForResource` from `Running`. Tasks waiting for a resident slot accrue idle time against `max_idle_time_secs` (180s) and wall time against `max_wall_time_secs` (45m), causing queued subagents to be aborted as `Stalled` before ever executing a single turn.
   - When a queued task finally transitions to `Running`, `attempts.started_at` and `attempt_watchdogs.last_meaningful_at` retain their creation timestamp instead of resetting to dequeue time.

2. **Provider retry budget exhaustion hides root causes and collides across three layers (18 `budget_exhausted(ProviderRetries)` failures, 14% of technical failures):**
   - Three retry layers interact badly: `Agent` inner retry (`yi-agent-core/src/agent.rs`), `yi-agent-subagent` outer retry (`worker_launch.rs` / `lib.rs`), and `WatchdogLimits::max_provider_retries` (`Some(3)` in `schedule.rs`).
   - `yi-agent-subagent` wraps `Agent::run_turn` in an outer loop that retries errors `Agent` has already exhausted (`Server`, `RateLimited`, `Network`) and also counts `worker_recovering` restarts toward `provider_retries`, rapidly burning the `3`-retry watchdog budget.
   - `WorkerWatchdogEvent::ProviderRetry` carries no error payload, so when a subagent fails with `BudgetExhausted(ProviderRetries)`, the persisted `WatchdogEvidence` and user-facing failure reason contain zero information about whether the underlying error was HTTP 429, 502, timeout, or stream reset.
   - Rate-limit (429) backoff uses a flat short delay identical to generic transient errors, amplifying thundering-herd retries under concurrency.

### Goals
1. **Immediate, deadlock-free queue wakeup:** Releasing a resident slot (completion, cancellation, watchdog abort, or minute maintenance) promptly wakes the oldest queued task (FIFO), even when `live_admission` is `None`.
2. **Accurate watchdog accounting for queued tasks:** Tasks in `Queued` or `WaitingForResource` are never killed by `max_idle_time_secs` or `max_wall_time_secs` (only `max_resource_wait_secs` applies). On transition into `Running`, `started_at` and `last_meaningful_at` reset atomically in SQLite.
3. **Decoupled provider retries with structured root-cause passthrough:** Eliminate duplicate outer retries for inner-exhausted errors, stop counting `worker_recovering` against `provider_retries`, raise default `max_provider_retries` to `15`, apply differentiated 429 backoff (`5s` base, `60s` cap), and persist + surface the truncated last provider error string end-to-end.

### Non-Goals
- Configurable per-mode/per-role wall-time limits and pre-timeout wind-down notices (covered in the follow-up card `2027-01-01-subagent-configurable-timeout-and-wind-down-design.md`).
- Workspace dirty-check / delivery error typing / restart recovery changes (covered in `2027-01-01-subagent-workspace-and-recovery-hardening-design.md`).

---

## 2. Design Details

### 2.1 Resident Queue Wakeup & Shutdown Safety

1. **Remove `live_admission` early return & enforce FIFO order (`runtime/mod.rs`):**
   - In `wake_queued_residents(&self)`, remove `if self.live_admission.is_none() { return 0; }`. When `live_admission` is `None`, admission defaults to allowed (bounded only by `max_resident_tasks` and available slots).
   - Ensure queued resident candidates (`resident_waiting`) are selected in strict FIFO order (oldest `created_at` / queue insertion order first) instead of arbitrary map iteration order.

2. **Dirty-flag deferred wakeup (`runtime/mod.rs`, `runtime/shutdown.rs`, `runtime/control.rs`, `runtime/maintenance.rs`, `ipc/daemon.rs`):**
   - Add two atomics to `RuntimeCoordinator`:
     - `resident_wake_needed: AtomicBool` (initialized `false`)
     - `shutting_down: AtomicBool` (initialized `false`)
   - In `release_resident_lease`: **never** synchronously recurse into `start_worker` (since `release_resident_lease` may be called while holding internal state locks or inside `start_worker` error paths). Instead, set `self.resident_wake_needed.store(true, Ordering::Release)`.
   - Add `pub async fn maybe_wake_queued_residents(&self) -> usize`:
     - If `self.shutting_down.load(Ordering::Acquire)` is `true`, return `0`.
     - Use `self.resident_wake_needed.swap(false, Ordering::AcqRel)`: if `false`, return `0`; otherwise call `self.wake_queued_residents().await`.
   - Call `maybe_wake_queued_residents().await` at safe async boundaries (outside locks):
     - `ipc/daemon.rs`: after `reconcile_worker_events()` and after `evaluate_watchdogs()` in `run_minute_maintenance()`.
     - `runtime/control.rs`: at the end of `cancel_task` after releasing state locks.
     - `runtime/maintenance.rs`: at the end of `evaluate_watchdogs`.
   - In `runtime/shutdown.rs` (`drain_on_shutdown`): set `self.shutting_down.store(true, Ordering::Release)` before cancelling/draining workers so releasing leases during shutdown never spawns new workers.

### 2.2 Watchdog State-Awareness & Dequeue Clock Reset

1. **Propagate `TaskState` into watchdog evaluation (`repository/mod.rs`, `repository/watchdog.rs`, `schedule.rs`):**
   - Add `pub task_state: TaskState` to `PersistedWatchdogTask` (`repository/mod.rs`) and `WatchdogObservation` (`schedule.rs`).
   - Update `active_attempt_watchdogs` SQL query (`repository/watchdog.rs`) to select `tasks.state_json` and deserialize `task_state`.
   - In `schedule::evaluate_watchdog(obs: &WatchdogObservation)`:
     - When `matches!(obs.task_state, TaskState::Queued | TaskState::WaitingForResource)`:
       - Skip `max_idle_time_secs` (`Stalled`) check.
       - Skip `max_wall_time_secs` (`TimedOut`) check.
       - Continue evaluating `max_resource_wait_secs` (`ResourceWaitTimeout`) using `resource_wait_started_at`.
     - When `obs.task_state == TaskState::Running`: preserve all existing checks (`max_wall_time_secs`, `max_idle_time_secs`, `max_provider_retries`, etc.).

2. **Atomic clock reset on dequeue & resource-wait tracking (`repository/task/transition.rs`):**
   - In `transition_task_and_attempt_with_recovery_context_and_resident_lease`:
     - When transitioning **into** `TaskState::Queued` or `TaskState::WaitingForResource` for a resident slot, write `resource_wait_key = Some("resident:global")` and `resource_wait_started_at = Some(now)` on `attempt_watchdogs` (if not already set).
     - When transitioning **from a non-`Running` state into `TaskState::Running`**, inside the **same SQLite transaction**:
       - Update `attempts.started_at = now`.
       - Update `attempt_watchdogs.last_meaningful_at = now`.
       - Clear `attempt_watchdogs.resource_wait_key = NULL` and `attempt_watchdogs.resource_wait_started_at = NULL`.

### 2.3 Provider Retry Decoupling, 429 Backoff & Error Passthrough

1. **Carry `last_error` on `WorkerWatchdogEvent::ProviderRetry` (`yi-agent-core/src/subagent/worker.rs`):**
   - Change `WorkerWatchdogEvent::ProviderRetry` from unit variant to:
     ```rust
     ProviderRetry {
         #[serde(default, skip_serializing_if = "Option::is_none")]
         last_error: Option<String>,
     }
     ```
   - Ensure backward-compatible deserialization if an older worker emits `"ProviderRetry"` or `{"ProviderRetry": {}}` (via serde or custom helper if needed; keep unit-to-struct compatibility tested).
   - Update `WorkerReporter::report_provider_retry(&self, last_error: Option<String>)` and all call sites.

2. **Eliminate duplicate outer retries & separate `worker_recovering` (`yi-agent-subagent/src/lib.rs`, `worker_launch.rs`):**
   - In `yi-agent-subagent`, do **not** outer-retry errors that `Agent::run_turn` has already retried to exhaustion (`ProviderError::Server`, `ProviderError::RateLimited`, `ProviderError::Network`).
   - Keep a bounded outer retry (max 3 attempts) **only** for stream/mid-response errors that the inner `Agent` loop does not retry (specifically `ProviderError::Stream`).
   - When handling `worker_recovering`, emit a progress heartbeat (`report_progress`) instead of `report_provider_retry` so transient worker recovery does not consume `provider_retries` budget.
   - Whenever `report_provider_retry` is called, pass a truncated single-line summary of the underlying error (max 512 UTF-8 bytes, safe char-boundary truncation).

3. **Watchdog retry budget & 429 backoff (`yi-agent-store/src/schedule.rs`, `yi-agent-core/src/agent.rs`):**
   - Raise `WatchdogLimits::default().max_provider_retries` from `Some(3)` to `Some(15)`.
   - In `schedule::evaluate_retry`: for `RetryFailure::ProviderRateLimited`, use differentiated exponential backoff: `base_ms = 5_000`, `cap_ms = 60_000`, deterministic/bounded jitter `0..=1_000ms` (leaving non-429 transient errors unchanged).
   - Audit `yi-agent-core/src/agent.rs` inner 429 backoff when `Retry-After` header is absent: ensure it also uses at least a `5_000ms` base capped at `60_000ms` rather than sub-second retries.

4. **Persist and surface `last_provider_error` (`yi-agent-store/src/schedule.rs`, `repository/mod.rs`, `repository/watchdog.rs`, `runtime/worker.rs`):**
   - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub last_provider_error: Option<String>` to `WatchdogUsage`.
   - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub last_error: Option<String>` to `WatchdogEvidence`.
   - In `runtime/worker.rs` (`reconcile_worker_events`), when processing `WorkerWatchdogEvent::ProviderRetry { last_error }`, increment `usage.provider_retries` and, if `last_error.is_some()`, update `usage.last_provider_error`.
   - When `evaluate_watchdog` triggers `BudgetExhausted(ProviderRetries)`, populate `WatchdogEvidence.last_error = usage.last_provider_error.clone()` and include it in the persisted failure reason / display summary (e.g., `provider retry budget exhausted (15/15): <last_error>`).

---

## 3. Compatibility & Risk Analysis

- **SQLite / JSON schema backward compatibility:** All new JSON fields (`WatchdogUsage.last_provider_error`, `WatchdogEvidence.last_error`, `ProviderRetry.last_error`) use `#[serde(default)]`, so existing rows in `runtime.sqlite` deserialize cleanly with zero migration needed.
- **Deadlock / re-entrancy prevention:** Using `resident_wake_needed: AtomicBool` guarantees `release_resident_lease` never synchronously invokes `start_worker`. All wakeups happen at top-level async checkpoints with locks released.
- **Shutdown race:** `shutting_down: AtomicBool` prevents lease releases during `drain_on_shutdown` from waking new tasks.
- **No behavioral regression for running tasks:** Tasks already in `Running` retain identical `max_idle_time_secs` (180s) and `max_wall_time_secs` (2700s) enforcement; only `Queued` / `WaitingForResource` tasks are exempted from idle/wall clocks.

---

## 4. Verification Criteria

1. Unit tests in `yi-agent-store`:
   - `evaluate_watchdog` skips idle & wall-time checks for `TaskState::Queued` and `TaskState::WaitingForResource`, while still enforcing `max_resource_wait_secs`.
   - `evaluate_retry` for `ProviderRateLimited` produces `5_000ms..=60_000ms` (+ jitter `0..=1_000ms`) backoff.
   - `WatchdogUsage` and `WatchdogEvidence` deserialize legacy JSON without `last_provider_error` / `last_error`, and populate `last_error` when `ProviderRetries` budget is exhausted.
2. Integration tests in `yi-agent-store`:
   - With `max_resident_tasks = 1` and `live_admission = None`, spawning 2 tasks queues the 2nd; when the 1st finishes or is cancelled, the 2nd wakes in FIFO order without waiting for a minute tick, and its `started_at` / `last_meaningful_at` reset on entering `Running`.
   - During `drain_on_shutdown`, releasing a resident lease does **not** wake queued tasks.
3. Unit tests in `yi-agent-core` & `yi-agent-subagent`:
   - `WorkerWatchdogEvent::ProviderRetry { last_error }` round-trips and truncates long error strings at valid UTF-8 boundaries.
   - Outer loop does not re-retry inner-exhausted `Server`/`RateLimited`/`Network` errors, and `worker_recovering` does not increment `provider_retries`.
4. Full local CI gate: `cd yi-agent-rs && cargo fmt --all && just ci-fast` and `just ci` pass green.
