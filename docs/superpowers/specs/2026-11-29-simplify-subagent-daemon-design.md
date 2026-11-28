# Simplify Subagent Daemon Lifecycle, Recovery, and Authority

Date: 2026-11-29
Branch: `fix/simplify-subagent-daemon`

## Problem

Subagent execution is frequently disrupted by three interacting issues observed in production logs (`.yi-agent/runtime/processes.json`, `runtime.sqlite`, `~/.yi-agent/trace/session-*.jsonl`):

1. **Frequent unnecessary daemon restarts (up to 84/day)**:
   - `desktop/src/lib/runtimeLease.ts` releases a project's lease whenever the user switches to another project and no thread in the old project is in `running` / `awaiting_approval` state.
   - Because `spawn_agent` is asynchronous (a parent turn can return to `idle` while children still run) and kanban runner does not hold a guardian lease, switching projects drops `business_active_count()` to `0`, immediately triggering an irreversible `begin_global_drain()` (`reclaim.rs:412-417`) and killing the daemon.
2. **Running subagents are permanently parked when a daemon restarts**:
   - Subagent workers run as in-process threads (`yi-agent-subagent-worker`) inside the daemon. When the daemon exits, all running worker threads disappear.
   - On restart, `recover_inflight_tasks_with_activation` marks them `recovery_required` (a terminal state) and `RuntimeCoordinator::open_with_activation_and_generation` hydrates them without ever restarting workers. The desktop UI has no resume action, so interrupted subagents silently die.
   - Additionally, an unhandled panic in one worker thread can poison shared mutexes in `RuntimeCoordinator` (`.expect("... mutex poisoned")`), crashing the entire daemon and taking down all sibling subagents.
3. **Over-engineered authority and generation gates break post-restart spawning**:
   - `AttachAuthority::Managed` rejects local clients that do not hold a guardian-issued root authorization (`client ... holds no root authorization on this daemon`), causing repeated `AuthorityDenied` failures after restarts or race windows.
   - `ThreadRoot::send_as_root` refuses to resend `SingleShot` calls (such as `spawn_agent`) even when the daemon explicitly rejected the request as belonging to an older generation/stale root (`is_stale_root_response`), meaning the request was guaranteed not to have executed on the new daemon.
   - `foreground::DriverState` rejects `open_turn` with `turn ... is still open; a driver opens one turn at a time` and rejects `finish` with `turn ... is not the open turn` whenever a restart or interrupted turn leaves local driver state stale.

## Design Principles

1. **Simplify, do not over-design**: Remove unnecessary local permission gates instead of adding more layers of brokering or cross-process worker orchestration.
2. **Minimize restarts**: Keep opened project daemons alive while the desktop app is open; shut them down cleanly when the app exits.
3. **Never block progress across restarts**: If a daemon does restart, recover or clearly report interrupted subagents, isolate single-worker panics, and let existing sessions spawn new subagents transparently.

## Architecture & Changes

### 1. Keep Opened Project Daemons Alive Until Desktop Exit

**Files**:
- `desktop/src/lib/runtimeLease.ts`
- `desktop/src/lib/runtimeLease.test.ts`
- `desktop/src/hooks/useRuntimeLease.ts`
- `desktop/src/hooks/useRuntimeLease.test.tsx`

**Behavior**:
- `leaseDecision(input)` continues to acquire a lease for every project in `wantedProjects(input)` that is not yet in `owned`.
- `leaseDecision(input)` **never emits `release`** during normal navigation or thread state transitions (`release: []`). Once a project's daemon is started during a desktop session, it remains leased and alive across project switches, idle turns, background subagents, and kanban runs.
- Desktop shutdown (`runtime_lifecycle.rs::shutdown`) is unchanged: on app exit, it releases all held project leases in parallel within `QUIT_GRACE`, allowing each guardian to drain and stop its daemon cleanly.

**Trade-off (accepted)**: Opening N projects in a single desktop session keeps N lightweight project daemons resident until the desktop app exits.

### 2. Panic Isolation & Automatic Post-Restart Subagent Recovery

**Files**:
- `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` (worker thread entry)
- `yi-agent-rs/crates/yi-agent-store/src/runtime.rs` (unpoisoned mutex helper + post-hydration recovery)
- `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs` (trigger auto-recovery after coordinator init & authority adoption)

**Behavior**:
- **Worker panic isolation**:
  - Wrap the body of the `yi-agent-subagent-worker` thread (`lib.rs:1029`) in `std::panic::catch_unwind(AssertUnwindSafe(...))`.
  - On panic, extract a readable message and call `reporter.report_failure("subagent worker panicked: ...")` so the task settles cleanly as `failed` and wakes its parent, without poisoning or tearing down the daemon.
- **Mutex poison resilience**:
  - Add a small helper `lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T>` using `m.lock().unwrap_or_else(|e| e.into_inner())` in `yi-agent-store/src/runtime.rs` (and `session_delegation.rs`), replacing `.expect("... poisoned")` on coordinator state locks so a single thread panic cannot cascade into daemon death.
- **Automatic post-restart recovery**:
  - Add `RuntimeCoordinator::auto_recover_interrupted_children(&self)` called once during daemon startup (`daemon.rs`), right after `open_with_activation_and_generation` and `adopt_managed_authority` complete (so admission and managed authority are ready, and the socket is about to serve).
  - For each hydrated child task in `recovery_contexts` (excluding session containers / roots):
    - If its parent supervisor is hydrated and `factory.is_available()`, call the existing `self.resume_task(...)` to re-schedule and start a fresh worker attempt automatically.
    - If `resume_task` cannot resume it (e.g., missing context, factory unavailable, or unrecoverable state), transition it to a clear terminal failure state (`"interrupted by daemon restart and could not be automatically resumed"`) and deliver the terminal outcome to the parent's mailbox/event stream so `wait_agent` / `inspect_agent` immediately sees the failure rather than hanging on a parked `recovery_required` task.
- **Explicit non-goal**: Do not wire `ProcessWorkerFactory` or build cross-process executor re-attachment.

### 3. Remove Local Client Whitelist Gate & Make Generation Recovery Transparent

**Files**:
- `yi-agent-rs/crates/yi-agent-lifecycle/src/authorization.rs`
- `yi-agent-rs/crates/yi-agent-store/src/runtime.rs`
- `yi-agent-rs/crates/yi-agent-subagent/src/thread_root.rs`
- `yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs`

**Behavior**:
- **Drop local client whitelist rejection in `AttachAuthority::admits`**:
  - The daemon Unix socket is already protected by user-only filesystem permissions (`0o700` dir, `0o600` socket). Requiring every local client to pre-register a guardian-issued root authorization before attaching causes widespread false `AuthorityDenied` rejections across restarts and startup races.
  - Simplify `AttachAuthority::admits(&self, _client: &str)` to always return `Ok(())` (or remove the blocking check at `runtime.rs:4536`), while keeping the `AttachAuthority` type and guardian bridge intact for compatibility with existing wire protocols and tests that construct `AttachAuthority::Managed(...)`.
  - Note: Existing tests that explicitly assert `AttachAuthority::Managed` rejects unknown clients will be updated to reflect the simplified local-trust model.
- **Transparent retry on `is_stale_root_response` for `SingleShot` calls**:
  - In `ThreadRoot::send_as_root` (`thread_root.rs:800-817`), when the daemon responds with `is_stale_root_response(&response)` (e.g., `NotFound` / `AuthorityDenied` / `StaleGeneration` because the daemon restarted with a new generation), the request was explicitly rejected by the new daemon before any side effect occurred.
  - Therefore, after clearing the cached root and calling `self.binding.repair()`, **always re-attach and resend once**, regardless of whether `policy` is `Idempotent` or `SingleShot`.
  - Keep `ambiguous_delivery_hint()` only for transport errors where bytes may already have been written to the old daemon (`!never_left_the_client(&error)`), where duplicate execution is genuinely possible.
- **Self-healing local turn state in `foreground::DriverState`**:
  - In `DriverState::open_turn` (`foreground.rs:112-128`): if `self.committed.phase != ActivityPhase::Idle || self.committed.turn_id.is_some()` (a previous turn was left open in local state due to restart or error), clear `self.pending` and reset local committed state to `Idle` (`turn_id = None`) before opening the new turn, instead of failing with `turn ... is still open; a driver opens one turn at a time`.
  - In `DriverState::finish` (`foreground.rs:224-240`): if no turn is open (`committed.turn_id.is_none()`) or `current != turn_id`, treat `finish` as an idempotent `Ok(())` no-op instead of returning `ForegroundClientError::Protocol`.

## Testing & Verification Plan

1. **Desktop unit tests** (`cd desktop && npm test`):
   - Update `runtimeLease.test.ts` and `useRuntimeLease.test.tsx`: verify switching projects acquires the new project without releasing previously acquired projects, and verify no `runtime_release_project` is invoked on switch.
2. **Rust unit & integration tests**:
   - `yi-agent-subagent`:
     - Test worker panic is caught, reported as task failure, and does not poison or crash the daemon or sibling workers.
     - Test `send_as_root(RetryPolicy::SingleShot, ...)` transparently re-attaches and succeeds once on `is_stale_root_response`.
     - Test `DriverState::open_turn` recovers when a prior turn was left open, and `finish` is idempotent on mismatched/closed turns.
   - `yi-agent-store` / `yi-agent-lifecycle`:
     - Test `auto_recover_interrupted_children` automatically resumes recoverable children after daemon restart and marks unrecoverable ones as failed with parent notification.
     - Test local attach succeeds under `AttachAuthority::Managed` without pre-issued guardian client whitelist entry.
3. **Full CI gate**:
   - Run `cargo fmt --all` and `just ci` inside `.worktrees/simplify-subagent-daemon/yi-agent-rs`.
   - Run desktop frontend tests (`npm test`) inside `.worktrees/simplify-subagent-daemon/desktop`.
