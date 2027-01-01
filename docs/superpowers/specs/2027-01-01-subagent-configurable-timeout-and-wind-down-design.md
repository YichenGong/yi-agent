# Configurable Subagent Wall-Time Timeout & Graceful Wind-Down

**Date:** 2027-01-01
**Status:** Approved for implementation
**Depends On:** `docs/superpowers/specs/2027-01-01-subagent-queue-wakeup-and-retry-errors-design.md` (Card 1: `WatchdogObservation.task_state` and dequeue `started_at` reset)
**Scope:** `yi-agent-core` (`live_settings.rs`, `subagent/mailbox.rs`, `subagent/worker.rs`, `subagent/supervisor.rs`), `yi-agent-runtime` (`settings.rs`, `config.rs`), `yi-agent-store` (`schedule.rs`, `repository/helpers.rs`, `runtime/mod.rs`, `runtime/spawn.rs`, `runtime/maintenance.rs`), `yi-agent-subagent` (`worker_launch.rs`)

---

## 1. Background & Problem Evidence

Production telemetry over a 14-day window showed that hard wall-time timeouts (`timed_out` at 45 minutes / 2,700s) were the **#1 technical failure mode** for subagents: **52 failures (42% of all non-cancellation technical failures)**, predominantly affecting large `coding` subagents running full builds/CI gates inside Kanban tasks.

Two architectural limitations cause these failures to waste work:
1. **Hard-coded 45-minute wall clock (`WatchdogLimits::default().max_wall_time_secs = Some(2700)`):** There is no way to tune the wall-time budget via `settings.json`, environment variables, `ChildWriteMode` (`coding` vs `read_only`), or `SubagentRole` (`coding`, `explore`, `plan`, `review`, `chore`).
2. **Sudden hard abort with zero warning:** When `elapsed >= max_wall_time_secs`, the watchdog abruptly kills the worker mid-turn or mid-commit. Even if the subagent was 2 minutes away from finishing or committing its checkpoint, all in-flight reasoning and uncommitted edits are lost.

### Goals
1. **Hierarchical wall-time & wind-down configuration:** Support configuring `max_wall_time_secs` and `wind_down_secs` via `settings.json` and environment variables, with per-role and per-mode overrides (`role > mode > default > 2700s`), where `0` disables the limit or wind-down.
2. **Lossless pre-timeout wind-down notice:** When a running subagent enters its wind-down window (default 5 minutes before `max_wall_time_secs`), inject a one-shot structured wind-down reminder via `Agent::inbox_handle().interject(...)` **without cancelling** any active tool call or turn, giving the subagent time to commit, summarize progress, and exit cleanly.

### Non-Goals
- Desktop Settings UI controls for these new fields (can be exposed later via the existing Runtime settings pipeline; this card delivers backend config/env/runtime support).
- Queue wakeup or provider retry error passthrough (delivered in Card 1).

---

## 2. Design Details

### 2.1 `SubagentTimeoutPolicy` & Settings/Env Resolution

1. **Core policy struct (`yi-agent-core/src/live_settings.rs`):**
   - Add `SubagentTimeoutPolicy`:
     ```rust
     #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
     pub struct SubagentTimeoutPolicy {
         #[serde(default = "default_subagent_max_wall_time_secs")]
         pub default_max_wall_time_secs: u64, // 2700; 0 = unlimited
         #[serde(default = "default_subagent_wind_down_secs")]
         pub wind_down_secs: u64,             // 300; 0 = disabled
         #[serde(default)]
         pub by_mode: BTreeMap<ChildWriteMode, u64>,
         #[serde(default)]
         pub by_role: BTreeMap<SubagentRole, u64>,
     }
     ```
   - Resolution method `pub fn resolve(&self, mode: ChildWriteMode, role: Option<SubagentRole>) -> (Option<u64>, Option<u64>)`:
     - Resolve raw `max_wall`: `role.and_then(|r| self.by_role.get(&r).copied()).or_else(|| self.by_mode.get(&mode).copied()).unwrap_or(self.default_max_wall_time_secs)`.
     - If `max_wall == 0` -> `max_wall_opt = None` (unlimited) and `wind_down_opt = None` (no wind-down without a finite wall limit).
     - Otherwise `max_wall_opt = Some(max_wall)`, and `wind_down_opt = (self.wind_down_secs > 0).then_some(self.wind_down_secs)`.

2. **Settings & environment variables (`yi-agent-runtime/src/settings.rs`, `config.rs`):**
   - Add optional `#[serde(default)]` fields to `settings.json` schema:
     - `subagent_max_wall_time_secs: Option<u64>`
     - `subagent_wind_down_secs: Option<u64>`
     - `subagent_max_wall_time_by_mode: BTreeMap<ChildWriteMode, u64>`
     - `subagent_max_wall_time_by_role: BTreeMap<SubagentRole, u64>`
   - Support environment overrides (higher precedence than `settings.json`):
     - `YI_SUBAGENT_MAX_WALL_TIME_SECS` (parsed as `u64`)
     - `YI_SUBAGENT_WIND_DOWN_SECS` (parsed as `u64`)
   - Wire the resolved `SubagentTimeoutPolicy` into `RuntimeCoordinator` so each spawned attempt computes its `WatchdogLimits` at spawn time.

### 2.2 Watchdog Limits, Usage & `evaluate_wind_down`

1. **Extend `WatchdogLimits` & `WatchdogUsage` (`yi-agent-store/src/schedule.rs`):**
   - `WatchdogLimits`:
     - Add `#[serde(default = "default_wind_down_secs")] pub wind_down_secs: Option<u64>` (default `Some(300)`).
   - `WatchdogUsage`:
     - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub wind_down_sent_at: Option<DateTime<Utc>>`.
   - Persist resolved `WatchdogLimits` into `attempt_watchdogs.limits_json` when creating each attempt (`repository/helpers.rs:67`, `runtime/spawn.rs`, `runtime/mod.rs`).

2. **Pure evaluation function (`yi-agent-store/src/schedule.rs`):**
   - Add `pub fn evaluate_wind_down(obs: &WatchdogObservation) -> Option<u64>` (returns `Some(remaining_secs)` when a wind-down notice should be delivered):
     - Require `obs.task_state == TaskState::Running` (never wind down queued/waiting tasks; relies on Card 1's `WatchdogObservation.task_state` and dequeue `started_at` reset).
     - Require `obs.usage.wind_down_sent_at.is_none()` (strictly one-shot per attempt).
     - Require both `max_wall = obs.limits.max_wall_time_secs?` (> 0) and `wd = obs.limits.wind_down_secs?` (> 0).
     - Clamp effective lead time: `effective_wd = wd.min(max_wall / 2)` (ensures short custom wall-time limits like 60s don't trigger immediately at `t = 0`).
     - Compute `elapsed = (obs.now - obs.started_at).num_seconds().max(0) as u64`.
     - If `elapsed < max_wall` and `max_wall - elapsed <= effective_wd`, return `Some(max_wall - elapsed)`; otherwise return `None`.

### 2.3 Lossless Wind-Down Delivery Channel (No Cancellation!)

**Critical constraint:** The existing `DirectMessage` delivery path in `worker_launch.rs` calls `agent_cancellation.cancel()` to interrupt the current turn. **Wind-down MUST NOT use that path**, because cancelling an in-progress `cargo test`, `git commit`, or tool call would destroy the very work we are trying to let the subagent wrap up.

1. **Mailbox & Supervisor extension (`yi-agent-core/src/subagent/mailbox.rs`, `worker.rs`, `supervisor.rs`):**
   - Introduce:
     ```rust
     #[derive(Debug, Clone)]
     pub enum WorkerMailboxItem {
         DirectMessage(WorkerMessage),
         WindDown {
             remaining_secs: u64,
             message: String,
         },
     }
     ```
   - Update `WorkerHandle` to accept `WorkerMailboxItem`, keeping `deliver_message(WorkerMessage)` backward-compatible and adding `pub fn deliver_wind_down(&self, remaining_secs: u64, message: String) -> Result<(), WorkerError>`.
   - Add `Supervisor::send_wind_down(&self, task_id: &TaskId, remaining_secs: u64, message: String) -> Result<(), SupervisorError>`:
     - Bypasses parent-child adjacency checks (this is a system watchdog signal, not an agent-to-agent direct message).
     - Delivers `WorkerMailboxItem::WindDown { remaining_secs, message }` to the target worker handle.

2. **Lossless interjection in `worker_launch.rs` (`yi-agent-subagent/src/worker_launch.rs:330-400`):**
   - Clone `let inbox = agent.inbox_handle();` before spawning the mailbox pump.
   - When the mailbox receiver gets `WorkerMailboxItem::DirectMessage(msg)`: keep existing behavior unchanged.
   - When it gets `WorkerMailboxItem::WindDown { remaining_secs, message }`:
     - Do **NOT** call `agent_cancellation.cancel()`.
     - Call `inbox.interject(message.clone(), Some("watchdog_wind_down".to_string()))`.
     - If `interject` returns `NotRunning` (worker is between turns), store `message` in `pending_mailbox_message` so it is injected at the start of the next turn.

3. **Watchdog loop integration (`yi-agent-store/src/runtime/maintenance.rs:81-133`):**
   - In `evaluate_watchdogs`, evaluate hard `evaluate_watchdog(&obs)` **first** (hard timeout always takes precedence over wind-down).
   - Only when `evaluate_watchdog(&obs)` returns `None`, call `evaluate_wind_down(&obs)`.
   - On `Some(remaining_secs)`:
     1. Build a clear, actionable system notice stating the remaining wall time (in minutes/seconds) and instructing the subagent to wrap up, commit any verified work (for coding tasks), and return a concise status summary.
     2. Persist `usage.wind_down_sent_at = Some(now)` to `attempt_watchdogs` and emit a `RuntimeEvent` **before** sending (ensures at-most-once delivery even if the daemon restarts or the next tick races).
     3. Call `self.supervisor.send_wind_down(&task_id, remaining_secs, notice)`. Log and ignore if the worker already exited concurrently.

---

## 3. Compatibility & Risk Analysis

- **Dependency on Card 1:** `evaluate_wind_down` relies on `WatchdogObservation.task_state` and dequeue `started_at` reset introduced in Card 1 so queued tasks never receive spurious wind-down notices.
- **SQLite / JSON backward compatibility:** Both `WatchdogLimits.wind_down_secs` and `WatchdogUsage.wind_down_sent_at` use `#[serde(default)]`, so existing persisted rows deserialize cleanly.
- **Zero disruption to active tool calls:** Because `WindDown` uses `InboxHandle::interject` and never triggers `agent_cancellation.cancel()`, running shell commands (`just ci`, `git commit`, etc.) complete safely and the model sees the wind-down instruction on its very next step.

---

## 4. Verification Criteria

1. Unit tests in `yi-agent-core` & `yi-agent-runtime`:
   - `SubagentTimeoutPolicy::resolve` follows `role > mode > default > 2700`, handles `0` as unlimited/disabled, and clamps/disables wind-down when `max_wall == 0`.
   - `settings.json` deserialization and `YI_SUBAGENT_MAX_WALL_TIME_SECS` / `YI_SUBAGENT_WIND_DOWN_SECS` env override precedence work as specified.
2. Unit tests in `yi-agent-store`:
   - `evaluate_wind_down` returns `None` for `Queued`/`WaitingForResource`, `None` before the window, `Some(remaining_secs)` inside the window, `None` once `wind_down_sent_at` is set, and clamps `effective_wd = wd.min(max_wall / 2)`.
   - `evaluate_watchdogs` prefers hard `TimedOut` over wind-down when `elapsed >= max_wall_time_secs`, and persists `wind_down_sent_at` at most once.
3. Unit / integration tests in `yi-agent-subagent` & `yi-agent-store`:
   - `Supervisor::send_wind_down` delivers `WorkerMailboxItem::WindDown` without adjacency checks.
   - `worker_launch` handles `WindDown` via `InboxHandle::interject` without cancelling `agent_cancellation` (and falls back to `pending_mailbox_message` when `NotRunning`).
4. Full local CI gate: `cd yi-agent-rs && cargo fmt --all && just ci-fast` and `just ci` pass green.
