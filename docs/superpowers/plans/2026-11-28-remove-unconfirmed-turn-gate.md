# Remove Client-Side `unconfirmed_turn` Blocking Gate Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove the redundant client-side `unconfirmed_turn` / `unclosed` turn-blocking gate from `SessionHost` and `ThreadDelegation` while keeping local turn closing, daemon turn superseding, and best-effort `unrecorded_stop` retry intact.

**Architecture:** `SessionHost` stops latching `unclosed` when `EndSessionTurn` fails or times out, and `ThreadDelegation` stops latching `unconfirmed_turn` and blocking `prepare_turn`. `TurnSlot::new` replaces `confirm_previous_close()?` with a non-blocking `flush_unrecorded_stop()` call so pending stop proofs still retry automatically without ever blocking turn establishment.

**Tech Stack:** Rust (`yi-agent-subagent` crate), `cargo nextest`, `just ci`.

## Global Constraints

- Work strictly inside a git worktree on a non-`main` branch; never edit or commit directly on `main`.
- Preserve `turn.close_locally()` before any IPC call in every turn-closing path (`SessionHost::finish_turn`, `ThreadDelegation::finish_turn`, and `ThreadDelegation::establish`'s registration-failure compensating close).
- Preserve all `unrecorded_stop` retry behavior (`record_stopped`, `has_unrecorded_stop`, `retry_unrecorded_stop`, and automatic per-turn retry in `TurnSlot::new`).
- Do not modify `yi-agent-store`, `yi-agent-app-server`, or `desktop` (no daemon or UI changes are needed).
- Run `cargo fmt --all` in `yi-agent-rs/` before committing, and verify `just test-crate yi-agent-subagent` and `just ci` before merging.

---

### Task 1: Remove `unclosed` gate from `SessionHost`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/session_delegation.rs:200-255,349-470`
- Test: `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs:220-235,915-930`

**Interfaces:**
- Consumes: existing `IpcRequest::EndSessionTurn`, `IpcResponse::SessionTurnClosed`, `send_request`, `failure_from_response`.
- Produces:
  - `SessionHost::begin_turn(&mut self, turn_id: &str) -> Result<SessionTurnClient, SessionClientError>` (no `unclosed` check)
  - `SessionHost::finish_turn(&mut self, turn: &SessionTurnClient) -> Result<(), SessionClientError>` (calls `turn.close_locally()` then sends `EndSessionTurn`; does not store blocking state)
  - Removes `SessionHost::unclosed`, `SessionHost::has_unconfirmed_turn`, `SessionHost::end_turn`, and `SessionHost::close_turn`.

- [ ] **Step 1: Update `SessionHost` struct and methods in `session_delegation.rs`**

In `yi-agent-rs/crates/yi-agent-subagent/src/session_delegation.rs`:

1. Remove the `unclosed` field and its doc comment from `SessionHost` (lines ~202-208), and remove `unclosed: Mutex::new(None),` from `SessionHost::new_for_run` (line ~250).
2. Remove the `if let Some(unclosed) = self.unclosed...` block at the top of `SessionHost::begin_turn` (lines ~351-364).
3. Replace `finish_turn`, `end_turn`, `close_turn`, and `has_unconfirmed_turn` (lines ~402-470) with:

```rust
    /// Closes one turn. Always closes locally first so this turn's tools cannot
    /// issue further writes even if the daemon does not answer.
    ///
    /// A transport or rejection error is returned for logging, but does not block
    /// opening a subsequent turn: the next `begin_turn` mints a fresh capability
    /// and atomically supersedes any prior turn on the daemon.
    pub fn finish_turn(&mut self, turn: &SessionTurnClient) -> Result<(), SessionClientError> {
        turn.close_locally();
        let handle = turn.handle();
        match send_request(
            &handle.socket_path,
            IpcRequest::EndSessionTurn {
                turn: turn.context().clone(),
            },
        ) {
            Ok(IpcResponse::SessionTurnClosed) => Ok(()),
            Ok(response) => Err(failure_from_response(response)),
            Err(error) => Err(self.transport_failure(&error)),
        }
    }
```

- [ ] **Step 2: Update `session_delegation_client.rs` to remove obsolete `has_unconfirmed_turn` assertions**

In `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`:
1. Remove `assert!(!host.has_unconfirmed_turn());` (around line 229).
2. Remove `assert!(!first.has_unconfirmed_turn());` (around line 922).
3. Update the comment at lines 656-658 in `session_delegation_lifecycle_a_superseded_turn_cannot_spawn` so it no longer references `begin_turn`'s removed `unclosed` guard:

```rust
    // Both turns are opened on the same host; the daemon's own rule is what the
    // assertion is about, so send the superseded turn straight to the wire.
```

- [ ] **Step 3: Run `session_delegation_client` tests to verify Task 1 compiles and passes**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-subagent --test session_delegation_client
```
Expected: Compile error only in `delegation.rs` (which still calls `host.end_turn`), which is resolved in Task 2. (Or run after Task 2 if editing both together; do not commit broken intermediate state.)

---

### Task 2: Remove `unconfirmed_turn` gate from `ThreadDelegation` and wire `flush_unrecorded_stop` in `TurnSlot`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs:210-275,349-365,482-511,611-687`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs:51-75`

**Interfaces:**
- Consumes: `SessionHost::begin_turn`, `SessionHost::finish_turn` from Task 1.
- Produces:
  - `ThreadDelegation::prepare_turn(&mut self, turn_id: &str) -> PreparedTurn` (no `unconfirmed_turn` check)
  - `ThreadDelegation::finish_turn(&mut self, turn: &SessionTurnClient)` (closes locally, best-effort `host.finish_turn`, logs warn on error, no latch)
  - `ThreadDelegation::flush_unrecorded_stop(&mut self)` (best-effort non-blocking retry of `self.unrecorded_stop`)
  - Removes `ThreadDelegation::unconfirmed_turn`, `ThreadDelegation::has_unconfirmed_turn`, and `ThreadDelegation::confirm_previous_close`.

- [ ] **Step 1: Remove `unconfirmed_turn` and replace `confirm_previous_close` in `delegation.rs`**

In `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`:

1. Remove the `unconfirmed_turn: Option<SessionTurn>,` field and its doc comment (lines ~210-217), and remove `unconfirmed_turn: None,` from `ThreadDelegation::new` (line ~269). Update the `unrecorded_stop` doc comment to reference `flush_unrecorded_stop` instead of `confirm_previous_close`.
2. Remove the `if let Some(unclosed) = self.unconfirmed_turn.as_ref() { ... }` block at the top of `ThreadDelegation::prepare_turn` (lines ~350-361).
3. In `ThreadDelegation::establish`'s `register_execution` error arm (lines ~482-509), keep `turn.close_locally()` and best-effort `host.finish_turn(&turn)` with `tracing::warn!` on error, removing `self.unconfirmed_turn = Some(...)` and the obsolete comment:

```rust
            Err(error) => {
                // 回合已经开了，却无法登记：就地关掉，别让一个“什么都没登记”的
                // 回合留成写入窗口。关闭失败只打日志，不锁死后续回合：下一次
                // `begin_turn` 会用新凭证覆盖旧回合。
                turn.close_locally();
                if let Err(close_error) = host.finish_turn(&turn) {
                    tracing::warn!(
                        thread_id = %self.root.thread_id(),
                        turn_id = %turn.context().turn_id,
                        error = %close_error,
                        "the daemon did not confirm the close of an unregistered turn"
                    );
                }
                Err(error)
            }
```

4. Update `ThreadDelegation::finish_turn` (lines ~611-631) to remove `self.unconfirmed_turn`:

```rust
    /// Closes the turn locally first and best-effort notifies the daemon.
    ///
    /// A failed daemon close is logged but does not block the next turn:
    /// local writes are already fenced off, and the next `begin_turn` mints
    /// a fresh capability that supersedes this turn on the daemon.
    pub fn finish_turn(&mut self, turn: &SessionTurnClient) {
        let Some(host) = self.host.as_mut() else {
            return;
        };
        // Local close first, always, so this turn's tools stop even if the daemon
        // never answers.
        turn.close_locally();
        if let Err(error) = host.finish_turn(turn) {
            tracing::warn!(
                thread_id = %self.root.thread_id(),
                turn_id = %turn.context().turn_id,
                %error,
                "the daemon did not confirm this turn's close"
            );
        }
    }
```

5. Delete `has_unconfirmed_turn` and replace `confirm_previous_close` (lines ~633-686) with `flush_unrecorded_stop`:

```rust
    /// 尽力补报上一回合未上报成功的停止证据（非阻塞）。
    ///
    /// `TurnSlot::new` 在每个新回合准备前都会调用本函数。重发的是 `Stopped`
    /// （`record_session_host_stop` 的条件更新，对已停止的行无副作用），不会铸新权威。
    /// 失败仍留在 `unrecorded_stop` 里供下一回合再试，不阻断当前回合。
    ///
    /// 沿用**已存**的观测而不是重新观测：本函数拿不到进程管理器。对传输类
    /// 失败这已经够了（那些进程本来就不在了）；"当时还没死、现在死了"那一类
    /// 由持有进程管理器的调用方走 `retry_unrecorded_stop(joined, tools_stopped)`。
    pub fn flush_unrecorded_stop(&mut self) {
        if let Some(pending) = self.unrecorded_stop.as_ref() {
            let (joined, tools_stopped) = (pending.joined, pending.tools_stopped);
            let _ = self.retry_unrecorded_stop(joined, tools_stopped);
        }
    }
```

6. Also update the doc comment on `retry_unrecorded_stop` (line ~558) to mention `flush_unrecorded_stop` instead of `confirm_previous_close`.

- [ ] **Step 2: Update `TurnSlot::new` in `turn_slot.rs`**

In `yi-agent-rs/crates/yi-agent-subagent/src/turn_slot.rs` (lines ~62-70), replace `guard.confirm_previous_close()?;` with `guard.flush_unrecorded_stop();`:

```rust
                // 尽力补报上一回合未上报成功的停止证据（幂等、非阻塞）。
                guard.flush_unrecorded_stop();
                match guard.prepare_turn(&owned) {
                    PreparedTurn::Ready { turn, execution } => Ok((turn, execution)),
                    PreparedTurn::NotReady(failure) => Err(failure),
                }
```

- [ ] **Step 3: Check compilation of library and `session_delegation_client` tests**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-subagent --lib --test session_delegation_client
```
Expected: All library unit tests and `session_delegation_client` integration tests PASS.

---

### Task 3: Update integration tests in `attach_delegation.rs` and verify full suite

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs:1813-2228,2695-2739`

**Interfaces:**
- Consumes: `ThreadDelegation::flush_unrecorded_stop`, `ThreadDelegation::prepare_turn`, `ThreadDelegation::finish_turn`, `TurnSlot::new`.
- Produces: Regression tests proving that an unconfirmed close never blocks the next turn (both via `prepare_turn` directly and via `TurnSlot::new` + `acquire()`, and on the `register_execution`-failure path), while local close and `unrecorded_stop` retry remain intact.

- [ ] **Step 1: Update `session_spawn_always_available_refused_authority_stays_blocked`**

In `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs` (around lines 1813-1828):
- Replace `driver.confirm_previous_close().expect(...)` with `driver.flush_unrecorded_stop();`.
- Remove `assert!(!driver.has_unconfirmed_turn(), ...)`.
- Keep the final `driver.prepare_turn("turn-refused-again")` assertion confirming `AuthorityDenied` still stands.

- [ ] **Step 2: Replace the two unconfirmed-close blocking tests with non-blocking recovery tests**

In `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs`:

1. Replace `session_spawn_always_available_unconfirmed_close_is_cleared_by_confirming` (lines ~1831-1960) with `session_spawn_always_available_unconfirmed_close_does_not_block_next_prepare`:
   - Open `turn-1` via `driver.prepare_turn("turn-1")`, record its stop proof (`record_stopped(&execution, true, true)`).
   - Stop the daemon (`IpcRequest::Stop`), wait until `probe_runtime` is no longer `Healthy`.
   - Call `driver.finish_turn(&turn)`. Verify the old turn is closed locally (`turn.is_closed_locally()` or attempting a write returns `StaleTurn` / closed locally).
   - Start a fresh daemon via `attach_project_runtime`.
   - Call `driver.prepare_turn("turn-2")` **directly** (no confirmation helper) and assert it returns `PreparedTurn::Ready { turn, .. }` with `turn.context().turn_id == "turn-2"`.

2. Replace `session_spawn_always_available_slot_establishment_confirms_the_previous_close` (lines ~1961-2053) with `session_spawn_always_available_slot_establishment_recovers_after_unconfirmed_close`:
   - Same setup (open `turn-1`, record stop, stop daemon, call `driver.finish_turn(&turn)`, start fresh daemon).
   - Remove the `assert!(driver.has_unconfirmed_turn(), ...)` line.
   - Build `TurnSlot::new(Arc::new(Mutex::new(driver)), "turn-2".to_string())`, call `slot.acquire().expect(...)`, assert `slot.execution().is_some()` and `established.context().turn_id == "turn-2"`.

3. Replace `session_spawn_always_available_unregistered_turn_close_failure_is_recorded` (lines ~2055-2227) with `session_spawn_always_available_unregistered_turn_close_failure_does_not_lock_out_next_turn`:
   - Keep the fake daemon setup, except let the fake daemon answer `RegisterSessionHostExecution` on the **second** turn (track a counter or flag: fail/drop the first registration and its compensating `EndSessionTurn`, then answer `RegisterSessionHostExecution` with a valid `SessionHostExecutionRegistered` on the second turn).
   - Assert `driver.prepare_turn("turn-1")` returns `PreparedTurn::NotReady(failure)` with `failure.code() == "unavailable"`.
   - Assert `driver.prepare_turn("turn-2")` returns `PreparedTurn::Ready { turn, .. }` with `turn.context().turn_id == "turn-2"` (proving neither `SessionHost` nor `ThreadDelegation` latched a blocking gate).

4. In `session_spawn_always_available_confirming_a_close_also_retries_the_stop` (lines ~2696-2738), update the doc comment and inline comment to reference `flush_unrecorded_stop` instead of `confirm_previous_close` (test logic stays identical).

- [ ] **Step 3: Run `yi-agent-subagent` tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-subagent
```
Expected: All tests in `yi-agent-subagent` PASS.

- [ ] **Step 4: Format, run affected tests, and commit**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all
just test-affected
```
Expected: All affected crate tests PASS with 0 failures.

Then commit:
```bash
git add yi-agent-rs/crates/yi-agent-subagent/
git commit -m "refactor(subagent): remove client-side unconfirmed_turn blocking gate"
```

---

### Task 4: Final verification

- [ ] **Step 1: Verify zero remaining references to the removed gate in `yi-agent-rs/`**

Run:
```bash
rg "unconfirmed_turn|confirm_previous_close|was never confirmed closed|was never proven closed" yi-agent-rs/
```
Expected: 0 matches.

- [ ] **Step 2: Run full CI gate before merging**

Run (from `yi-agent-rs/`):
```bash
just ci
```
Expected: All 23 CI gates PASS.
