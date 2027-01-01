# Configurable Subagent Wall-Time Timeout & Graceful Wind-Down Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make subagent wall-time timeouts configurable by settings/env/mode/role and inject a one-shot, non-cancelling wind-down reminder before the hard timeout so long-running subagents can commit and summarize cleanly.

**Architecture:**
1. Define `SubagentTimeoutPolicy` in `yi-agent-core` (`live_settings.rs`) and wire `settings.json` + `YI_SUBAGENT_MAX_WALL_TIME_SECS` / `YI_SUBAGENT_WIND_DOWN_SECS` env resolution in `yi-agent-runtime`, passing resolved `WatchdogLimits` into `RuntimeCoordinator` attempt creation.
2. Extend `WatchdogLimits` (`wind_down_secs`) and `WatchdogUsage` (`wind_down_sent_at`) in `yi-agent-store/src/schedule.rs` and implement pure `evaluate_wind_down(&WatchdogObservation) -> Option<u64>` (relying on Card 1's `task_state` and dequeue `started_at` reset).
3. Add a dedicated `WorkerMailboxItem::WindDown` variant + `Supervisor::send_wind_down` bypass, handle it in `yi-agent-subagent/src/worker_launch.rs` via `Agent::inbox_handle().interject(...)` without cancelling active turns, and persist `wind_down_sent_at` before dispatch in `runtime/maintenance.rs`.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-subagent`, `yi-agent-store`), Tokio, Serde, SQLite, `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- **Prerequisite:** This card depends on Card 1 (`2027-01-01-subagent-queue-wakeup-and-retry-errors`). Verify `WatchdogObservation.task_state` exists before starting.
- **No cancellation on wind-down:** `WorkerMailboxItem::WindDown` MUST NOT invoke `agent_cancellation.cancel()`. It MUST use `InboxHandle::interject` (with `pending_mailbox_message` fallback on `NotRunning`).
- **At-most-once persistence:** Persist `usage.wind_down_sent_at` and emit the `RuntimeEvent` BEFORE calling `supervisor.send_wind_down` in `evaluate_watchdogs`.
- All new JSON fields (`WatchdogLimits.wind_down_secs`, `WatchdogUsage.wind_down_sent_at`, settings fields) MUST use `#[serde(default)]` for backward compatibility.
- Never commit directly to `main`; implement in an isolated worktree. Run `cargo fmt --all` and `just ci-fast` before task commits, and `just ci` before and after merging.
- Commit messages follow conventional commits (`<= 72` chars first line), no `Co-Authored-By` trailer.

---

## File Structure

- **Modify:**
  - `yi-agent-rs/crates/yi-agent-core/src/live_settings.rs` — Add `SubagentTimeoutPolicy` and `resolve(mode, role)`.
  - `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs` & `config.rs` — Parse `subagent_max_wall_time_secs`, `subagent_wind_down_secs`, `subagent_max_wall_time_by_mode`, `subagent_max_wall_time_by_role`, plus `YI_SUBAGENT_MAX_WALL_TIME_SECS` / `YI_SUBAGENT_WIND_DOWN_SECS` env vars.
  - `yi-agent-rs/crates/yi-agent-store/src/schedule.rs` — Add `WatchdogLimits.wind_down_secs`, `WatchdogUsage.wind_down_sent_at`, and `evaluate_wind_down(&WatchdogObservation) -> Option<u64>`.
  - `yi-agent-rs/crates/yi-agent-store/src/repository/helpers.rs`, `runtime/mod.rs`, `runtime/spawn.rs` — Pass `SubagentTimeoutPolicy` into `RuntimeCoordinator` and persist resolved `WatchdogLimits` per spawned attempt.
  - `yi-agent-rs/crates/yi-agent-core/src/subagent/mailbox.rs`, `worker.rs`, `supervisor.rs` — Add `WorkerMailboxItem::{DirectMessage, WindDown}`, `WorkerHandle::deliver_wind_down`, and `Supervisor::send_wind_down`.
  - `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs` — Clone `agent.inbox_handle()` and handle `WorkerMailboxItem::WindDown` via `interject` (fallback to `pending_mailbox_message` on `NotRunning`) without cancellation.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs` — In `evaluate_watchdogs`, run hard `evaluate_watchdog` first, then `evaluate_wind_down`; persist `wind_down_sent_at` + event before calling `supervisor.send_wind_down`.

---

### Task 1: `SubagentTimeoutPolicy` & Settings/Env Configuration

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/live_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`

- [ ] **Step 1: Write failing unit tests for `SubagentTimeoutPolicy::resolve` and settings/env precedence**
  - In `yi-agent-core/src/live_settings.rs`: test `resolve(mode, role)` priority (`by_role` > `by_mode` > `default_max_wall_time_secs` > `2700`), `0` meaning unlimited (and disabling wind-down), and `wind_down_secs == 0` disabling wind-down.
  - In `yi-agent-runtime/src/settings.rs` (or `config.rs`): test deserializing `settings.json` with and without the new fields, and verify `YI_SUBAGENT_MAX_WALL_TIME_SECS` / `YI_SUBAGENT_WIND_DOWN_SECS` override `settings.json`.

- [ ] **Step 2: Run tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -p yi-agent-runtime -E 'test(subagent_timeout_policy)'`
  Expected: compile error (`SubagentTimeoutPolicy` not yet defined).

- [ ] **Step 3: Implement `SubagentTimeoutPolicy` and wire settings + env vars**
  - In `yi-agent-core/src/live_settings.rs`: define `SubagentTimeoutPolicy` with defaults (`2700`, `300`, empty maps) and `resolve(&self, mode: ChildWriteMode, role: Option<SubagentRole>) -> (Option<u64>, Option<u64>)`.
  - In `yi-agent-runtime/src/settings.rs` and `config.rs`: add the 4 `#[serde(default)]` settings fields, parse `YI_SUBAGENT_MAX_WALL_TIME_SECS` / `YI_SUBAGENT_WIND_DOWN_SECS` with env > settings > default precedence, and expose the resolved `SubagentTimeoutPolicy` on runtime config.

- [ ] **Step 4: Verify tests pass and commit**
  Run: `cd yi-agent-rs && just test-crate yi-agent-core && just test-crate yi-agent-runtime`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "feat(runtime): add configurable SubagentTimeoutPolicy via settings and env"`

---

### Task 2: `WatchdogLimits`/`WatchdogUsage` Extensions & `evaluate_wind_down`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/schedule.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/helpers.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs`

- [ ] **Step 1: Write failing unit tests for `evaluate_wind_down` and per-attempt limit persistence**
  In `yi-agent-store/src/schedule.rs`:
  - `evaluate_wind_down` returns `None` when `task_state` is `Queued` or `WaitingForResource`.
  - `evaluate_wind_down` returns `None` when `elapsed < max_wall - effective_wd`.
  - `evaluate_wind_down` returns `Some(remaining_secs)` when `elapsed < max_wall && max_wall - elapsed <= effective_wd`, with `effective_wd = wd.min(max_wall / 2)` (test `max_wall = 60, wd = 300` -> `effective_wd = 30`).
  - `evaluate_wind_down` returns `None` when `elapsed >= max_wall` or `usage.wind_down_sent_at.is_some()` or `max_wall_time_secs.is_none()`.
  - Legacy JSON for `WatchdogLimits` (missing `wind_down_secs`) deserializes with `Some(300)` and legacy `WatchdogUsage` (missing `wind_down_sent_at`) deserializes with `None`.

- [ ] **Step 2: Run targeted tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(evaluate_wind_down)'`
  Expected: compile error (`evaluate_wind_down` not defined).

- [ ] **Step 3: Implement `evaluate_wind_down` and wire `SubagentTimeoutPolicy` into attempt creation**
  - In `yi-agent-store/src/schedule.rs`:
    - Add `#[serde(default = "default_wind_down_secs")] pub wind_down_secs: Option<u64>` to `WatchdogLimits` (default `Some(300)`).
    - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub wind_down_sent_at: Option<DateTime<Utc>>` to `WatchdogUsage`.
    - Implement `pub fn evaluate_wind_down(obs: &WatchdogObservation) -> Option<u64>`.
  - In `yi-agent-store/src/runtime/mod.rs`, `runtime/spawn.rs`, and `repository/helpers.rs`:
    - Store `SubagentTimeoutPolicy` on `RuntimeCoordinator` (defaulting to `SubagentTimeoutPolicy::default()`, with a builder/setter used by `yi-agent-runtime` / app-server).
    - Resolve `(max_wall_time_secs, wind_down_secs)` from `(mode, role)` when creating an attempt and persist them in `attempt_watchdogs.limits_json`.

- [ ] **Step 4: Run store unit tests and commit**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store -E 'test(wind_down) | test(watchdog)'`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "feat(store): add evaluate_wind_down and per-mode/role watchdog limits"`

---

### Task 3: Lossless `WorkerMailboxItem::WindDown` Delivery & Watchdog Integration

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/mailbox.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/maintenance.rs`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

- [ ] **Step 1: Write failing tests for non-cancelling wind-down delivery and at-most-once dispatch**
  - In `yi-agent-core/src/subagent/supervisor.rs`: test `Supervisor::send_wind_down` delivers `WorkerMailboxItem::WindDown` to a child without parent-child adjacency checks.
  - In `yi-agent-subagent/src/worker_launch.rs`: test that receiving `WorkerMailboxItem::WindDown` calls `InboxHandle::interject` (or queues into `pending_mailbox_message` if `NotRunning`) and leaves `agent_cancellation.is_cancelled() == false`.
  - In `yi-agent-store/tests/runtime_coordinator.rs`: test that `evaluate_watchdogs` sends wind-down once when inside the window, persists `wind_down_sent_at`, does not resend on a second tick, and prefers hard `TimedOut` when `elapsed >= max_wall_time_secs`.

- [ ] **Step 2: Run tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -p yi-agent-subagent -p yi-agent-store -E 'test(wind_down)'`
  Expected: compile error (`WorkerMailboxItem` / `send_wind_down` not yet defined).

- [ ] **Step 3: Implement `WorkerMailboxItem::WindDown`, lossless `interject`, and maintenance dispatch**
  - In `yi-agent-core/src/subagent/mailbox.rs` & `worker.rs`:
    - Introduce `WorkerMailboxItem::{DirectMessage(WorkerMessage), WindDown { remaining_secs: u64, message: String }}`.
    - Update `WorkerHandle` channel to carry `WorkerMailboxItem`; keep `deliver_message` wrapping `DirectMessage` and add `deliver_wind_down(&self, remaining_secs: u64, message: String)`.
  - In `yi-agent-core/src/subagent/supervisor.rs`:
    - Add `pub fn send_wind_down(&self, task_id: &TaskId, remaining_secs: u64, message: String) -> Result<(), SupervisorError>` that looks up the active worker handle directly (no adjacency check) and calls `deliver_wind_down`.
  - In `yi-agent-subagent/src/worker_launch.rs`:
    - Clone `let inbox = agent.inbox_handle();` before the mailbox loop.
    - Match `WorkerMailboxItem::DirectMessage(msg)` -> existing logic; match `WorkerMailboxItem::WindDown { message, .. }` -> call `inbox.interject(message.clone(), Some("watchdog_wind_down".into()))` (without calling `agent_cancellation.cancel()`), falling back to `pending_mailbox_message` on `NotRunning`.
  - In `yi-agent-store/src/runtime/maintenance.rs` (`evaluate_watchdogs`):
    - Keep hard `evaluate_watchdog(&obs)` first.
    - When `evaluate_watchdog(&obs)` is `None`, check `evaluate_wind_down(&obs)`.
    - On `Some(remaining_secs)`: format an actionable wind-down message, persist `usage.wind_down_sent_at = Some(now)` + emit `RuntimeEvent`, then call `self.supervisor.send_wind_down(&task_id, remaining_secs, notice)` (ignoring `WorkerNotFound` / closed-channel races).

- [ ] **Step 4: Run crate tests and commit**
  Run: `cd yi-agent-rs && just test-crate yi-agent-core && just test-crate yi-agent-subagent && just test-crate yi-agent-store`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "feat(subagent): deliver lossless pre-timeout wind-down via InboxHandle::interject"`

---

### Task 4: Full Verification & CI Gate

- [ ] **Step 1: Format and run `just ci-fast`**
  Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast`
  Expected: exit 0, zero warnings or test failures.

- [ ] **Step 2: Run full `just ci`**
  Run: `cd yi-agent-rs && just ci`
  Expected: exit 0 across all workspace checks.
