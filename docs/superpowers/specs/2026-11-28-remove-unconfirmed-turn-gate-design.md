# Remove Client-Side `unconfirmed_turn` Blocking Gate

**Date:** 2026-11-28
**Status:** Draft for review

## Problem

When a turn finishes, `ThreadDelegation::finish_turn` closes the turn locally first and then sends `IpcRequest::EndSessionTurn` to the project runtime daemon. If the daemon does not reply with `IpcResponse::SessionTurnClosed` (for example, because the daemon restarted, timed out, or moved to a new generation), two client-side gates latch:

- `SessionHost::unclosed` blocks `SessionHost::begin_turn` with `AdmissionClosed("turn <id> was never proven closed")`.
- `ThreadDelegation::unconfirmed_turn` blocks `ThreadDelegation::prepare_turn` with `Unavailable("turn <id> was never confirmed closed")`.

This causes two concrete problems in practice:

1. **False-positive UI warnings on the next turn.** `app-server`'s `turn_driver` calls `ThreadDelegation::prepare_turn` directly at turn start without calling `confirm_previous_close()` first. As a result, the desktop / kanban UI immediately receives `thread/delegationStatus/updated { ready: false, failure: { code: "unavailable", reason: "turn <id> was never confirmed closed" } }`, even though a subsequent `TurnSlot::acquire()` would clear it on first tool use.
2. **Daemon restart deadlock on confirmation.** When the daemon restarted between turn start and turn end, `confirm_previous_close()` sends `EndSessionTurn` over the cached container handle and does not repair a dead/restarted daemon binding. Meanwhile `prepare_turn` — which *does* know how to rebuild the host and repair the runtime — is blocked at line 1 by `unconfirmed_turn`.

## Why the Gate Is Unnecessary

The gate was originally introduced under the assumption that opening a new turn before the daemon confirms the previous turn's close could let old in-flight tools race with the new turn. That invariant is already enforced without any client-side blocking gate:

1. **Local close happens first, synchronously.** `turn.close_locally()` immediately flips the turn's atomic closed flag before `EndSessionTurn` is even sent, so tools from the finished turn cannot issue any further writes in-process.
2. **Daemon `begin_session_turn` already supersedes the previous turn atomically.** In `yi-agent-store/src/runtime/session_delegation.rs`, `begin_session_turn` mints a fresh `SecretCapability` and overwrites `state.turns[root_id]` with the new `OpenTurn`. Any in-flight request carrying the superseded turn's capability is rejected by `authorize_session_write` with `SessionFailureCode::StaleTurn` (already covered by `session_delegation_lifecycle_a_superseded_turn_cannot_spawn`).
3. **Daemon `end_session_turn` is idempotent and scoped.** It returns `Ok(())` for unknown/already-closed turns and checks `open.turn.fence == turn.fence && open.turn.turn_id == turn.turn_id`, so a late or missing close from an older turn can never close a newer turn.

Because both local fencing and server-side turn superseding hold unconditionally, refusing to open turn N+1 merely because turn N's `EndSessionTurn` reply was lost provides no additional safety while creating spurious delegation-unavailable banners and restart edge cases.

## Design

### 1. `SessionHost` (`yi-agent-rs/crates/yi-agent-subagent/src/session_delegation.rs`)

- Remove the `unclosed: Mutex<Option<SessionTurn>>` field from `SessionHost`.
- Remove the `unclosed` check at the top of `SessionHost::begin_turn` (no longer emits `AdmissionClosed("turn {unclosed} was never proven closed")`).
- Remove `SessionHost::has_unconfirmed_turn` and `SessionHost::end_turn` (the latter existed solely to retry an unconfirmed close from `ThreadDelegation::confirm_previous_close`).
- Simplify `SessionHost::finish_turn`: keep `turn.close_locally()` first, then send `IpcRequest::EndSessionTurn` to the daemon and map the response/transport error to `Result<(), SessionClientError>` directly (inline `close_turn` since there is only one caller). Failing to get `SessionTurnClosed` still returns `Err(...)` for logging, but stores no blocking state.

### 2. `ThreadDelegation` (`yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`)

- Remove the `unconfirmed_turn: Option<SessionTurn>` field from `ThreadDelegation`.
- Remove the `unconfirmed_turn` check at the top of `ThreadDelegation::prepare_turn` (no longer emits `Unavailable("turn {} was never confirmed closed")`).
- Remove `ThreadDelegation::has_unconfirmed_turn`.
- In `ThreadDelegation::finish_turn`: keep `turn.close_locally()` first, then call `host.finish_turn(turn)`. On `Err(error)`, log `tracing::warn!` as before; do not latch any blocking state.
- In `ThreadDelegation::establish`'s `register_execution` error arm: keep `turn.close_locally()` and best-effort `host.finish_turn(&turn)`. On close error, log `tracing::warn!` as before and return the original registration error; do not latch any blocking state.
- Replace `ThreadDelegation::confirm_previous_close(&mut self) -> Result<(), DelegationFailure>` with a non-blocking helper `pub fn flush_unrecorded_stop(&mut self)` that preserves the existing best-effort retry of `self.unrecorded_stop` (using its stored `joined` / `tools_stopped` observation). Because `unrecorded_stop` retry is already intentionally non-blocking (failures leave `self.unrecorded_stop` intact for the next turn without aborting turn preparation), `flush_unrecorded_stop` returns `()`.

### 3. `TurnSlot` (`yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs`)

- In `TurnSlot::new`'s `prepare` closure, replace `guard.confirm_previous_close()?;` with `guard.flush_unrecorded_stop();`, then call `guard.prepare_turn(&owned)`.
- `TurnSlot` continues to retry any pending `unrecorded_stop` automatically before establishing the turn, and never aborts turn establishment due to a previous turn's unconfirmed close.

### 4. Unchanged Components

- **`yi-agent-store` (daemon):** No changes. `begin_session_turn` and `end_session_turn` already enforce turn isolation and idempotency.
- **`yi-agent-app-server` / `desktop`:** No changes needed. `turn_driver` continues calling `driver.prepare_turn(&turn_id)` at turn start; because `unconfirmed_turn` is gone, turn start proceeds directly (including automatic daemon repair on `Connect` failure) and no false `"was never confirmed closed"` banner is emitted.
- **`unrecorded_stop` retry behavior:** Fully preserved, including `record_stopped`, `has_unrecorded_stop`, `retry_unrecorded_stop`, and the automatic retry during `TurnSlot::acquire`.

## Testing Strategy

1. **Remove obsolete assertions/tests that specifically assert the removed blocking gate:**
   - `session_delegation_client.rs`: remove `assert!(!host.has_unconfirmed_turn())` calls (keep all behavioral assertions, including `session_delegation_lifecycle_a_superseded_turn_cannot_spawn`).
   - `attach_delegation.rs`: update `session_spawn_always_available_refused_authority_stays_blocked` to call `flush_unrecorded_stop()` instead of `confirm_previous_close()` and remove the `has_unconfirmed_turn` assertion.
2. **Replace the unconfirmed-close gate tests with non-blocking recovery tests in `attach_delegation.rs`:**
   - Replace `session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming` and `session_spawn_always_available_slot_establishment_confirms_the_previous_close` with tests verifying that:
     - When the daemon stops before `finish_turn`, the old turn is still closed locally (cannot write), and once a fresh daemon is up, `prepare_turn("turn-2")` directly succeeds (and `TurnSlot::new` + `acquire()` succeeds) with no prior confirmation step required.
   - Replace `session_spawn_always_available_unregistered_turn_close_failure_is_recorded` with a test verifying that when `register_execution` fails *and* the compensating `EndSessionTurn` receives no reply, `prepare_turn("turn-1")` still returns the registration `Unavailable` error, and the host/driver is **not** locked out on a subsequent `prepare_turn("turn-2")` once the daemon answers normally.
3. **Preserve `unrecorded_stop` tests:**
   - Keep `session_spawn_always_available_confirming_a_close_also_retries_the_stop` (update its doc comment to reference `flush_unrecorded_stop`) and all other `unrecorded_stop` tests passing unchanged.

## Verification

- `just test-crate yi-agent-subagent`
- `just test-affected`
- `just ci` before merging to `main`
