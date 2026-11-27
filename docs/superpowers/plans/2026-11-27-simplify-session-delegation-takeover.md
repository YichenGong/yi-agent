# Simplified Silent Takeover for Session Delegation — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate cross-driver and cross-restart `StopUnproven` lockouts in session delegation by silently retiring unsettled `session_host_executions` rows when a new driver takes over, while keeping in-process turn exclusivity, CAS binding races, and identity checks intact.

**Architecture:** When `RuntimeCoordinator::prepare_session` replaces a driver, it skips `settle_replaced_driver` and lets `Repository::commit_session_binding` atomically `DELETE` unsettled rows (`phase IN ('starting','running','unknown')`) for that `root_task_id` inside the same CAS transaction that advances `binding_epoch`/`driver_epoch`. On the host/client side, stop reporting remains best-effort (warn-only on failure, no `stop_unrecorded` warning banner), and the `StopUnproven` Chinese permanence suffix and desktop `delegationStatus.ts` hardcoded messages are removed.

**Tech Stack:** Rust (`yi-agent-store`, `yi-agent-subagent`, `yi-agent-app-server`), SQLite (`rusqlite`), TypeScript / Vitest (`desktop`).

## Global Constraints

- Work exclusively inside worktree `.worktrees/simplify-session-delegation-takeover` on branch `fix/simplify-session-delegation-takeover`.
- Do NOT touch the foreground-root lifecycle (`foreground_freeze`, `foreground_stop_evidence`, `ForegroundRootRecovery.tsx`, TUI `/recover-root`, `ForegroundError::StopUnproven`).
- Do NOT alter the SQLite DDL for `session_host_executions` (keep full backward compatibility with existing local `runtime.sqlite` databases).
- Do NOT remove the `SessionFailureCode::StopUnproven` enum variant (preserve wire/serde compatibility).
- Run `cargo fmt --all` in `yi-agent-rs/` before committing Rust changes, and verify `just ci` passes before merging.
- Update `docs/project-management/subagent-runtime.md` in the final task per project rules.

---

### Task 1: Store — Silent Takeover in `prepare_session` and `commit_session_binding`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/session_container.rs:42-50,240-285`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/session_delegation.rs:210-238,660-747`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/session_container_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/session_delegation_lifecycle.rs:1025-1077,1320-1340`
- Modify: `yi-agent-rs/crates/yi-agent-store/tests/managed_attach_authority.rs:790-825,970-1031`

**Interfaces:**
- Produces: `RuntimeCoordinator::prepare_session` succeeds even when `session_host_executions` has unsettled `starting`/`running`/`unknown` rows for the container; `Repository::commit_session_binding` deletes all unsettled rows for `commit.root.root_id` inside the same CAS transaction (so a losing CAS never deletes the active driver's rows). `SessionBindingCommit` no longer needs `retired_executions` (or if kept, remove unused field cleanly).

- [ ] **Step 1: Update failing tests in `yi-agent-store` to assert silent takeover**

In `yi-agent-rs/crates/yi-agent-store/tests/session_delegation_lifecycle.rs:1069-1075`:
Replace the `StopUnproven` expectation with asserting that `fixture.prepare(...)` succeeds, returns a higher epoch binding, clears `unsettled_session_host_executions(&root_id)`, and that the old `binding` is now rejected (`StaleBinding`):

```rust
    let replacement = fixture
        .prepare(&root, &secret, "second-host", "op-second", 1)
        .expect("a new driver must silently take over even when an old execution is unsettled");
    assert!(replacement.fence.binding_epoch > binding.fence.binding_epoch);
    assert!(
        fixture
            .repository()
            .unsettled_session_host_executions(&root_id)
            .unwrap()
            .is_empty(),
        "takeover must clear unsettled executions from the replaced driver"
    );
```

In `yi-agent-rs/crates/yi-agent-store/tests/managed_attach_authority.rs:802-823`:
Update the assertion so `coordinator.prepare_session(...)` returns `Ok(replacement)` with `replacement.fence.binding_epoch > upgraded.fence.binding_epoch`.

In `yi-agent-rs/crates/yi-agent-store/tests/managed_attach_authority.rs:1007-1030`:
Keep the `record_host_control_stop(..., joined: false, ...)` check returning `StopUnproven` (that validates the `record_host_execution_stop` input contract), and update the subsequent `prepare_session` assertion so the next driver takes over cleanly (`Ok(replacement)`) instead of being permanently blocked.

- [ ] **Step 2: Run the targeted tests to verify they fail before implementation**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo test -p yi-agent-store --test session_delegation_lifecycle session_delegation_lifecycle_unknown_execution_blocks_until_proven -- --exact && cargo test -p yi-agent-store --test managed_attach_authority -- --nocapture
```
Expected: FAIL because `prepare_session` still returns `SessionFailureCode::StopUnproven`.

- [ ] **Step 3: Implement silent takeover in `session_container.rs` and `session_delegation.rs`**

In `yi-agent-rs/crates/yi-agent-store/src/repository/session_container.rs`:
1. Remove `pub retired_executions: Vec<RetiredHostExecution>` from `SessionBindingCommit` (and remove `RetiredHostExecution` if unused anywhere else; check with grep first).
2. In `commit_session_binding` (around line 258), replace the `for retired in &commit.retired_executions { ... }` loop with:

```rust
        transaction.execute(
            "DELETE FROM session_host_executions
             WHERE root_task_id = ?1
               AND phase IN ('starting','running','unknown')",
            params![commit.root.root_id],
        )?;
```

In `yi-agent-rs/crates/yi-agent-store/src/runtime/session_delegation.rs`:
1. In `prepare_session` (lines 210-235), remove the `settle_replaced_driver` call and its `StopUnproven` early return, and remove `retired_executions: retired` from `SessionBindingCommit`. Add a concise comment explaining that driver replacement silently clears unsettled rows inside `commit_session_binding`'s CAS transaction, while the old binding/turn capabilities are invalidated by the new epoch.
2. Delete the now-unused `settle_replaced_driver` private helper (lines 660-746).
3. Update any struct literal constructing `SessionBindingCommit` in `session_container_tests.rs` and `session_delegation_lifecycle.rs:1332` to drop `retired_executions`.

- [ ] **Step 4: Run `yi-agent-store` tests to verify they pass**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo test --all-features -p yi-agent-store --test session_delegation_lifecycle && cargo test --all-features -p yi-agent-store --test managed_attach_authority && cargo test --all-features -p yi-agent-store --lib session_container
```
Expected: PASS (all tests green, no unused-code warnings).

- [ ] **Step 5: Commit Task 1**

```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo fmt --all && cd .. && git add yi-agent-rs/crates/yi-agent-store && git commit -m "fix(store): silently clear unsettled host executions on driver takeover"
```

---

### Task 2: Subagent Client — Remove `StopUnproven` Suffix & Update Takeover Tests

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs:99-127,405-425`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs:432-505,940-980`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs:2736-2836`

**Interfaces:**
- Consumes: Task 1's `prepare_session` silent takeover behavior.
- Produces: `ThreadDelegation::prepare_turn` reports raw daemon refusal reasons via `DelegationFailure::from_client` without appending the obsolete "重启应用也无法清除" Chinese suffix. `record_stopped` / `retry_unrecorded_stop` remain non-blocking best-effort helpers (already non-blocking in `confirm_previous_close`).

- [ ] **Step 1: Update tests in `yi-agent-subagent` for silent takeover and clean refusal reasons**

In `yi-agent-rs/crates/yi-agent-subagent/tests/session_delegation_client.rs`:
1. Around lines 432-448 (`session_delegation_lifecycle_...` stop proof test): update the test so that `second.prepare("op-prepare-second")` **succeeds** and takes over cleanly, while `first`'s stale binding is now rejected (`StaleBinding`) on `first.record_stopped(...)` / `first.begin_turn(...)`.
2. Around lines 940-980 (`session_delegation_lifecycle_an_unproven_restart_is_refused_not_guessed`): rename or update to assert that after `first` drops without reporting stop, `second.prepare("op-prepare-2")` **succeeds** (`Ok`), opens a turn, and can delegate normally.

In `yi-agent-rs/crates/yi-agent-subagent/tests/attach_delegation.rs:2736-2810`:
Replace `session_spawn_always_available_stop_unproven_names_the_permanent_block` and `session_spawn_always_available_stop_unproven_is_explained_after_a_repair` with a test asserting that `prepare_turn` preserves the daemon's raw `reason` verbatim without injecting `"重启"` / permanence text.

- [ ] **Step 2: Run the targeted tests to verify they fail before implementation**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo test --all-features -p yi-agent-subagent --test session_delegation_client && cargo test --all-features -p yi-agent-subagent --test attach_delegation stop_unproven
```
Expected: FAIL on `attach_delegation` tests because `failure_from_client` still appends `"；该会话有一个旧执行没有被证明停止..."`.

- [ ] **Step 3: Remove `failure_from_client` suffix in `delegation.rs`**

In `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`:
1. Delete `fn failure_from_client(error: SessionClientError) -> DelegationFailure` (lines 99-126).
2. Replace the three calls to `failure_from_client(error)` in `prepare_turn` (lines 415, 419, 422) with `DelegationFailure::from_client(error)`.

- [ ] **Step 4: Run `yi-agent-subagent` tests to verify they pass**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo test --all-features -p yi-agent-subagent --test session_delegation_client && cargo test --all-features -p yi-agent-subagent --test attach_delegation
```
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo fmt --all && cd .. && git add yi-agent-rs/crates/yi-agent-subagent && git commit -m "fix(subagent): remove obsolete StopUnproven permanence message"
```

---

### Task 3: App-Server — Make Turn-End Stop Recording Warn-Only (No `stop_unrecorded` Banner)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:549-572`

**Interfaces:**
- Consumes: `ThreadDelegation::record_stopped` (Task 2).
- Produces: Turn-end stop reporting failure logs a `tracing::warn!` and does NOT emit `Notification::DelegationStatusUpdated { ready: false, failure: { code: "stop_unrecorded", ... } }`.

- [ ] **Step 1: Add a structural unit test in `turn_driver.rs` asserting `finish_delegation!` does not emit `stop_unrecorded`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` (inside the existing `#[cfg(test)] mod tests` near line 1407):

```rust
    #[test]
    fn finish_delegation_does_not_emit_stop_unrecorded_warning() {
        let source = include_str!("turn_driver.rs");
        let body = macro_body(source, "finish_delegation");
        assert!(
            !body.contains("stop_unrecorded"),
            "stop recording is best-effort and must not emit a stop_unrecorded warning banner"
        );
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo test -p yi-agent-app-server --lib finish_delegation_does_not_emit_stop_unrecorded_warning
```
Expected: FAIL because `finish_delegation!` still contains `code: "stop_unrecorded"`.

- [ ] **Step 3: Remove the `DelegationStatusUpdated` emission on stop-record failure in `turn_driver.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs:549-572`, simplify the `if let Some(error) = stopped` block to warn-only:

```rust
                        if let Some(error) = stopped {
                            tracing::warn!(
                                thread_id = %thread_id,
                                turn_id = %slot.turn_id(),
                                %error,
                                "the turn closed but its execution stop was not recorded (best-effort)"
                            );
                        }
```

- [ ] **Step 4: Run `yi-agent-app-server` tests**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo test -p yi-agent-app-server --lib turn_driver
```
Expected: PASS.

- [ ] **Step 5: Commit Task 3**

```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && cargo fmt --all && cd .. && git add yi-agent-rs/crates/yi-agent-app-server && git commit -m "fix(app-server): make turn-end stop reporting warn-only"
```

---

### Task 4: Desktop UI & Project Management Docs

**Files:**
- Modify: `desktop/src/lib/delegationStatus.ts:1-31`
- Modify: `desktop/src/lib/delegationStatus.test.ts:1-37`
- Modify: `desktop/src/lib/threadStore.test.ts:434-466`
- Modify: `docs/project-management/subagent-runtime.md`

**Interfaces:**
- Consumes: `thread/delegationStatus/updated` payload `{ ready, failure: { code, reason } }`.
- Produces: `describeDelegationFailure(failure)` returns `failure.reason` directly with no hardcoded `stop_unproven` / `stop_unrecorded` overrides.

- [ ] **Step 1: Update `delegationStatus.test.ts` and `threadStore.test.ts` to assert direct reason passthrough**

In `desktop/src/lib/delegationStatus.test.ts`:
```ts
import { describe, expect, it } from "vitest";
import { delegationWarningFor, describeDelegationFailure } from "./delegationStatus";

describe("describeDelegationFailure", () => {
  it("returns the daemon reason directly", () => {
    expect(describeDelegationFailure({ code: "session_closed", reason: "session closed" })).toBe(
      "session closed",
    );
    expect(describeDelegationFailure({ code: "unavailable", reason: "daemon offline" })).toBe(
      "daemon offline",
    );
  });
});

describe("delegationWarningFor", () => {
  it("says nothing when the turn is ready", () => {
    expect(delegationWarningFor(true, undefined)).toBeNull();
  });

  it("says nothing when a refusal carries no failure payload", () => {
    expect(delegationWarningFor(false, null)).toBeNull();
  });

  it("shows the failure reason when not ready with a failure", () => {
    expect(
      delegationWarningFor(false, { code: "session_closed", reason: "session is closed" }),
    ).toBe("session is closed");
  });
});
```

In `desktop/src/lib/threadStore.test.ts:434-466`:
Update the two delegation warning tests to use realistic codes (e.g. `session_closed` / `unavailable`) and assert `delegationWarning` equals `failure.reason`.

- [ ] **Step 2: Run desktop Vitest tests to verify failure before implementation**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/desktop && npx vitest run src/lib/delegationStatus.test.ts src/lib/threadStore.test.ts
```
Expected: FAIL or needs updated implementation check.

- [ ] **Step 3: Simplify `desktop/src/lib/delegationStatus.ts`**

```ts
/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 * 直接展示后端返回的诊断 reason。
 */

export interface DelegationFailurePayload {
  code: string;
  reason: string;
}

export function describeDelegationFailure(failure: DelegationFailurePayload): string {
  return failure.reason;
}

export function delegationWarningFor(
  ready: boolean,
  failure: DelegationFailurePayload | null | undefined,
): string | null {
  if (ready || !failure) return null;
  return describeDelegationFailure(failure);
}
```

- [ ] **Step 4: Run desktop Vitest tests**

Run:
```bash
cd .worktrees/simplify-session-delegation-takeover/desktop && npx vitest run src/lib/delegationStatus.test.ts src/lib/threadStore.test.ts
```
Expected: PASS.

- [ ] **Step 5: Update `docs/project-management/subagent-runtime.md`**

Read `docs/project-management/subagent-runtime.md` around line 25 and update the entry to record that session delegation now silently clears unsettled `session_host_executions` on driver takeover (citing `session_delegation.rs` and `session_container.rs`), superseding the deferred phase 2/3 stop-proof reconciliation and manual unblock plan.

- [ ] **Step 6: Commit Task 4**

```bash
cd .worktrees/simplify-session-delegation-takeover && git add desktop/src/lib/delegationStatus.ts desktop/src/lib/delegationStatus.test.ts desktop/src/lib/threadStore.test.ts docs/project-management/subagent-runtime.md && git commit -m "fix(desktop): remove obsolete stop_unproven warning copy and update docs"
```

---

### Task 5: Full Verification (`just ci` + Desktop Tests)

- [ ] **Step 1: Run `just ci` in the worktree**

```bash
cd .worktrees/simplify-session-delegation-takeover/yi-agent-rs && just ci
```
Expected: All 23 gates pass with exit 0.

- [ ] **Step 2: Run desktop test suite and typecheck**

```bash
cd .worktrees/simplify-session-delegation-takeover/desktop && npm test -- --run
```
Expected: All tests pass with exit 0.
