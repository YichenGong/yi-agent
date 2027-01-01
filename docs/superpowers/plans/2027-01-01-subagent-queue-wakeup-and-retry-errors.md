# Subagent Queue Wakeup & Provider Retry Error Passthrough Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix resident-slot queue starvation and premature `stalled`/`timed_out` aborts for queued subagents, decouple duplicate provider retry layers with 429-specific backoff, and surface the last underlying provider error when `BudgetExhausted(ProviderRetries)` occurs.

**Architecture:**
1. Add `task_state` to `PersistedWatchdogTask` and `WatchdogObservation` so `evaluate_watchdog` skips idle/wall checks while `Queued`/`WaitingForResource`, and atomically reset `attempts.started_at` + `attempt_watchdogs.last_meaningful_at` when transitioning into `Running`.
2. Replace synchronous lease-release gaps with an `AtomicBool` dirty flag (`resident_wake_needed`) + shutdown guard (`shutting_down`) drained at safe async checkpoints, removing the `live_admission.is_none()` early return and enforcing FIFO ordering in `wake_queued_residents`.
3. Extend `WorkerWatchdogEvent::ProviderRetry` with `last_error: Option<String>`, remove duplicate outer retries in `yi-agent-subagent` for errors already exhausted by `Agent`, exempt `worker_recovering` from `provider_retries`, raise `WatchdogLimits::default().max_provider_retries` to `15`, apply `5s..60s` backoff for 429s, and persist `last_provider_error` into `WatchdogUsage` and `WatchdogEvidence`.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-subagent`, `yi-agent-store`), SQLite (`rusqlite`), Tokio, Serde, `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- Never call `start_worker` synchronously from `release_resident_lease`; always set `resident_wake_needed` and drain via `maybe_wake_queued_residents().await` outside locks.
- Set `shutting_down` in `drain_on_shutdown` before releasing leases so shutdown never wakes queued tasks.
- All new JSON fields on persisted structs (`WatchdogUsage`, `WatchdogEvidence`, `WorkerWatchdogEvent::ProviderRetry`) MUST use `#[serde(default)]` to preserve backward compatibility with existing `runtime.sqlite` rows.
- Truncate `last_error` strings safely on UTF-8 char boundaries (max 512 bytes) and strip newlines before persisting.
- Never commit directly to `main`; work in an isolated worktree. Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` before task commits, and `just ci` before and after merging.
- Commit messages follow conventional commits (`<= 72` chars first line), no `Co-Authored-By` trailer.

---

## File Structure

- **Modify:**
  - `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs` — Add `task_state: TaskState` to `PersistedWatchdogTask`; add `last_error: Option<String>` to `WatchdogEvidence`.
  - `yi-agent-rs/crates/yi-agent-store/src/repository/watchdog.rs` — Select `tasks.state_json` in `active_attempt_watchdogs`; persist `last_provider_error` / `last_error`.
  - `yi-agent-rs/crates/yi-agent-store/src/repository/task/transition.rs` — Atomically reset `attempts.started_at`, `attempt_watchdogs.last_meaningful_at`, and clear `resource_wait_*` on non-`Running` -> `Running`; set `resource_wait_key = "resident:global"` + `resource_wait_started_at` on entering queued wait.
  - `yi-agent-rs/crates/yi-agent-store/src/schedule.rs` — Add `task_state: TaskState` to `WatchdogObservation`; skip idle/wall checks for `Queued | WaitingForResource`; raise default `max_provider_retries` to `Some(15)`; add `last_provider_error: Option<String>` to `WatchdogUsage`; tune `RetryFailure::ProviderRateLimited` backoff to `5_000ms` base / `60_000ms` cap / `0..=1_000ms` jitter.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs` — Add `resident_wake_needed: AtomicBool`, `shutting_down: AtomicBool`, `maybe_wake_queued_residents(&self) -> usize`; mark dirty flag in `release_resident_lease`; remove `live_admission.is_none()` early return and enforce FIFO order in `wake_queued_residents`.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/shutdown.rs` — Set `shutting_down` at start of `drain_on_shutdown`.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/control.rs` — Call `maybe_wake_queued_residents().await` after releasing locks in `cancel_task`.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs` — Call `maybe_wake_queued_residents().await` at end of `evaluate_watchdogs`; propagate `last_provider_error` into `WatchdogEvidence` and failure reason.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/worker.rs` — Handle `WorkerWatchdogEvent::ProviderRetry { last_error }` in `reconcile_worker_events` to update `usage.last_provider_error`.
  - `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs` — Call `maybe_wake_queued_residents().await` after `reconcile_worker_events()` and after `evaluate_watchdogs()` in `run_minute_maintenance()`.
  - `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs` — Add `last_error: Option<String>` to `WorkerWatchdogEvent::ProviderRetry` and `WorkerReporter::report_provider_retry`.
  - `yi-agent-rs/crates/yi-agent-core/src/agent.rs` — Ensure inner 429 backoff without `Retry-After` uses `5_000ms` base capped at `60_000ms`.
  - `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` & `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs` — Remove outer retries for inner-exhausted provider errors, keep bounded outer retry (3x) only for `ProviderError::Stream`, exempt `worker_recovering` from `provider_retries`, and attach truncated `last_error` on `report_provider_retry`.

---

### Task 1: Watchdog State-Awareness & Dequeue Clock Reset

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/watchdog.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/task/transition.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/schedule.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs`

- [ ] **Step 1: Write failing unit tests for queued/waiting watchdog evaluation**
  In `yi-agent-rs/crates/yi-agent-store/src/schedule.rs` (`#[cfg(test)] mod tests`), add tests verifying:
  - `evaluate_watchdog` returns `None` (no `Stalled`, no `TimedOut`) when `task_state` is `TaskState::Queued` or `TaskState::WaitingForResource`, even when `elapsed > max_wall_time_secs` and `idle > max_idle_time_secs`.
  - `evaluate_watchdog` still returns `ResourceWaitTimeout` when `task_state` is `Queued` / `WaitingForResource` and `resource_wait_started_at` exceeds `max_resource_wait_secs`.
  - `evaluate_watchdog` still returns `Stalled` and `TimedOut` when `task_state == TaskState::Running`.

- [ ] **Step 2: Run targeted test to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(watchdog)'`
  Expected: compile error (missing `task_state` field on `WatchdogObservation`) or assertion failure.

- [ ] **Step 3: Propagate `task_state` through repository and `WatchdogObservation`**
  - Add `pub task_state: TaskState` to `PersistedWatchdogTask` in `repository/mod.rs` and `WatchdogObservation` in `schedule.rs`.
  - In `repository/watchdog.rs` (`active_attempt_watchdogs`), join/select `t.state_json` and deserialize `task_state`.
  - In `runtime/maintenance.rs` (`evaluate_watchdogs`), pass `task_state: row.task_state` into `WatchdogObservation`.
  - In `schedule.rs` (`evaluate_watchdog`), gate `max_wall_time_secs` and `max_idle_time_secs` behind `!matches!(obs.task_state, TaskState::Queued | TaskState::WaitingForResource)` while keeping `max_resource_wait_secs` active for queued/waiting tasks.

- [ ] **Step 4: Reset clocks atomically on dequeue & track `resident:global` wait**
  In `yi-agent-rs/crates/yi-agent-store/src/repository/task/transition.rs` (`transition_task_and_attempt_with_recovery_context_and_resident_lease`):
  - Inspect the previous task state inside the transaction.
  - When transitioning into `TaskState::Queued` or `TaskState::WaitingForResource` without an active resident lease, set `resource_wait_key = COALESCE(resource_wait_key, 'resident:global')` and `resource_wait_started_at = COALESCE(resource_wait_started_at, ?now)` on `attempt_watchdogs`.
  - When transitioning from a non-`Running` state into `TaskState::Running`, execute within the same transaction:
    - `UPDATE attempts SET started_at = ?now WHERE attempt_id = ?attempt_id`
    - `UPDATE attempt_watchdogs SET last_meaningful_at = ?now, resource_wait_key = NULL, resource_wait_started_at = NULL WHERE attempt_id = ?attempt_id`

- [ ] **Step 5: Verify unit tests pass and commit**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(watchdog) | test(transition)'`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "fix(store): exempt queued tasks from idle/wall watchdog and reset dequeue clocks"`

---

### Task 2: Immediate Resident Queue Wakeup & Shutdown Guard

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/shutdown.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/control.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

- [ ] **Step 1: Write failing integration tests for immediate FIFO wakeup and shutdown suppression**
  In `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`, add tests:
  - `queued_resident_wakes_immediately_in_fifo_order_without_live_admission`: configure `max_resident_tasks = 1`, `live_admission = None`; spawn Task A (runs), Task B (queued), Task C (queued). When Task A finishes (or is cancelled via `cancel_task`), call `maybe_wake_queued_residents().await` (or let `cancel_task` trigger it) and assert Task B transitions to `Running` before Task C, with `Task B.started_at >= Task A finish time`.
  - `shutdown_suppresses_queued_resident_wakeup`: with Task A running and Task B queued, invoke `drain_on_shutdown()` and assert Task B is never transitioned to `Running`.

- [ ] **Step 2: Run integration tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_coordinator -E 'test(queued_resident_wakes) | test(shutdown_suppresses)'`
  Expected: FAIL (currently `wake_queued_residents` returns 0 when `live_admission.is_none()` and `release_resident_lease` does not trigger wakeup).

- [ ] **Step 3: Implement dirty-flag wakeup, FIFO ordering, and shutdown guard**
  - In `runtime/mod.rs`:
    - Add `resident_wake_needed: AtomicBool` (`false`) and `shutting_down: AtomicBool` (`false`) to `RuntimeCoordinator`.
    - In `release_resident_lease`, set `self.resident_wake_needed.store(true, Ordering::Release)` (do NOT call `start_worker` synchronously).
    - In `wake_queued_residents`, remove `if self.live_admission.is_none() { return 0; }` and sort/select `resident_waiting` candidates in FIFO order by `(created_at, task_id)`.
    - Implement `pub async fn maybe_wake_queued_residents(&self) -> usize` checking `shutting_down` first, then `resident_wake_needed.swap(false, Ordering::AcqRel)`.
  - In `runtime/shutdown.rs` (`drain_on_shutdown`): set `self.shutting_down.store(true, Ordering::Release)` before cancelling/draining tasks.
  - Wire `self.maybe_wake_queued_residents().await` at safe async points:
    - `runtime/control.rs` (`cancel_task`, after lock release)
    - `runtime/maintenance.rs` (end of `evaluate_watchdogs`)
    - `ipc/daemon.rs` (after `reconcile_worker_events()` and after `evaluate_watchdogs()` in `run_minute_maintenance()`).

- [ ] **Step 4: Re-run tests and commit**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_coordinator`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "fix(store): wake queued resident tasks in FIFO order on slot release"`

---

### Task 3: `WorkerWatchdogEvent::ProviderRetry` Payload & Subagent Retry Decoupling

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs`

- [ ] **Step 1: Write failing unit tests for `ProviderRetry` payload, truncation, and retry boundaries**
  - In `yi-agent-core/src/subagent/worker.rs`: test `WorkerWatchdogEvent::ProviderRetry { last_error: Some("429 too many requests".into()) }` serialization/deserialization AND legacy unit-variant deserialization (`"ProviderRetry"` -> `ProviderRetry { last_error: None }`).
  - In `yi-agent-subagent/src/worker_launch.rs` (or `lib.rs` tests): test that:
    - `truncate_provider_error` truncates multi-byte UTF-8 safely to `<= 512` bytes and collapses newlines.
    - Outer retry helper returns `false` for `ProviderError::Server`, `ProviderError::RateLimited`, and `ProviderError::Network`, and returns `true` (up to 3 times) for `ProviderError::Stream`.

- [ ] **Step 2: Run tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -p yi-agent-subagent -E 'test(provider_retry) | test(truncate_provider_error)'`
  Expected: compile/test failure.

- [ ] **Step 3: Update `WorkerWatchdogEvent::ProviderRetry`, `WorkerReporter`, and inner 429 backoff**
  - In `yi-agent-core/src/subagent/worker.rs`:
    - Update `WorkerWatchdogEvent::ProviderRetry { #[serde(default, skip_serializing_if = "Option::is_none")] last_error: Option<String> }` (support legacy `"ProviderRetry"` string deserialization if serialized as externally tagged enum).
    - Update `WorkerReporter::report_provider_retry(&self, last_error: Option<String>)` and update all callers across the workspace.
  - In `yi-agent-core/src/agent.rs`:
    - Check the inner retry delay calculation for `ProviderError::RateLimited` when `Retry-After` is absent; set minimum base to `5_000ms` with `60_000ms` cap.

- [ ] **Step 4: Decouple outer retries in `yi-agent-subagent`**
  - In `yi-agent-subagent/src/lib.rs` and `worker_launch.rs`:
    - Add helper `truncate_provider_error(err: &str, max_bytes: usize) -> String` (collapse `\r`/`\n` to spaces, char-boundary truncate to `512` bytes with `"..."` suffix when truncated).
    - In the outer execution loop, stop retrying `ProviderError::Server`, `ProviderError::RateLimited`, and `ProviderError::Network` (inner `Agent` already retried them to exhaustion). Retain max 3 outer retries only for `ProviderError::Stream`.
    - On `worker_recovering`, call `reporter.report_progress(...)` instead of `report_provider_retry(...)`.
    - Pass `Some(truncate_provider_error(&err.to_string(), 512))` whenever `report_provider_retry` is invoked.

- [ ] **Step 5: Verify core & subagent tests pass and commit**
  Run: `cd yi-agent-rs && just test-crate yi-agent-core && just test-crate yi-agent-subagent`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "fix(subagent): decouple duplicate provider retries and attach error summary"`

---

### Task 4: Watchdog Retry Budget, 429 Backoff & End-to-End Error Persistence

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/schedule.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/watchdog.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs`

- [ ] **Step 1: Write failing unit tests for 429 backoff, `max_provider_retries = 15`, and `last_error` persistence**
  In `yi-agent-rs/crates/yi-agent-store/src/schedule.rs`:
  - Assert `WatchdogLimits::default().max_provider_retries == Some(15)`.
  - Assert `evaluate_retry` for `RetryFailure::ProviderRateLimited` produces backoff starting at `5_000ms` (attempt 1), growing exponentially, capped at `60_000ms` (+ jitter `0..=1_000ms`).
  - Assert `WatchdogUsage` and `WatchdogEvidence` deserialize legacy JSON without `last_provider_error` / `last_error`.
  - Assert `evaluate_watchdog` attaches `usage.last_provider_error` when returning `BudgetExhausted(ProviderRetries)`.

- [ ] **Step 2: Run tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(rate_limited) | test(provider_retries) | test(last_provider_error)'`
  Expected: FAIL.

- [ ] **Step 3: Implement retry budget, 429 backoff, and error persistence**
  - In `schedule.rs`:
    - Change `WatchdogLimits::default().max_provider_retries` from `Some(3)` to `Some(15)`.
    - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub last_provider_error: Option<String>` to `WatchdogUsage`.
    - In `evaluate_retry`, branch on `RetryFailure::ProviderRateLimited` to use `base_ms = 5_000`, `cap_ms = 60_000`, jitter `0..=1_000ms`.
  - In `repository/mod.rs`:
    - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub last_error: Option<String>` to `WatchdogEvidence`.
  - In `runtime/worker.rs` (`reconcile_worker_events`):
    - Match `WorkerWatchdogEvent::ProviderRetry { last_error }`: increment `usage.provider_retries` and update `usage.last_provider_error = last_error.or(usage.last_provider_error)` before persisting to `attempt_watchdogs`.
  - In `runtime/maintenance.rs` (where `WatchdogEvidence` and terminal failure message are built for `BudgetExhausted(ProviderRetries)`):
    - Populate `evidence.last_error = row.usage.last_provider_error.clone()`.
    - Append `: <last_error>` to the failure summary when `last_error` is `Some`.

- [ ] **Step 4: Run store tests and commit**
  Run: `cd yi-agent-rs && just test-crate yi-agent-store`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "fix(store): raise retry budget to 15, tune 429 backoff, and persist last_error"`

---

### Task 5: Full Verification & CI Gate

- [ ] **Step 1: Format and run `just ci-fast`**
  Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast`
  Expected: exit 0, zero warnings or test failures.

- [ ] **Step 2: Run full `just ci`**
  Run: `cd yi-agent-rs && just ci`
  Expected: exit 0 across all workspace checks.
