# 看板 daemon 重启后自动结算已受理合并 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable the kanban daemon to adopt an in-flight `Accepted` merge attempt across daemon restarts so it settles automatically once the card reaches a settled state and the host observes the thread `alive && idle`, and complete `LaunchForMerge` attempt settlement.

**Architecture:** Split startup merge recovery into `Clear` / `Adopted(record)` / `Blocked(reason)` in `merge_attempt.rs`; keep `Accepted` intact and re-acquire `merge.lock` (setting `merge_accepted_on_tick = Some(0)`) inside `BoardService::recover_merge_attempt_on_startup`; tighten `release_gate_when_the_merge_is_over` to only treat explicit terminal/settled states as finished and to cover `LaunchForMerge` pending actions; wire `LaunchForMerge` ok/err results to `Accepted` / resource release.

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-kanban-core`), `cargo nextest`, `just ci`.

## Global Constraints

- Work only in `.worktrees/kanban-merge-restart-settle` on branch `fix/kanban-merge-restart-settle` (never commit directly on `main`).
- Do not change IPC / driver protocol, CLI verbs, or `merge.attempt.json` v1 schema.
- Keep `Pending`, `Uncertain`, corrupt files, orphaned `merge.lock.holder` without `merge.attempt.json`, and dead sessions (`alive == false`) strictly blocked.
- Before committing: run `cargo fmt --all` and `just test-crate yi-agent-kanban-runner` (and full `just ci` before merge).
- Commit messages use conventional commits style, <=72 chars first line, no `Co-Authored-By`.

---

### Task 1: Startup recovery distinguishes `Accepted` from `Pending` / `Uncertain` / orphaned holder

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs:280-324`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs` (unit tests)

**Interfaces:**
- Consumes: `MergeAttemptRecord`, `MergePhase`, `read`, `save`, `crate::merge_lock::read_holder_strict`
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum StartupCheck {
      Clear,
      Adopted(MergeAttemptRecord),
      Blocked(String),
  }

  pub fn inspect_on_startup(state_dir: &Path) -> Result<StartupCheck, String>
  ```
  (Keep `block_on_startup` as a thin wrapper or replace its single caller `BoardService::recover_merge_attempt_on_startup`.)

- [ ] **Step 1: Write failing unit tests in `merge_attempt.rs`**

Add tests in `merge_attempt.rs::tests`:
```rust
#[test]
fn startup_inspection_keeps_accepted_record_for_adoption() {
    let dir = tempfile::tempdir().unwrap();
    let accepted = record(MergePhase::Accepted);
    save(dir.path(), &accepted).unwrap();

    let outcome = inspect_on_startup(dir.path()).unwrap();
    assert_eq!(outcome, StartupCheck::Adopted(accepted.clone()));
    assert_eq!(read(dir.path()).unwrap(), Some(accepted));
}

#[test]
fn startup_inspection_marks_pending_as_uncertain_and_blocks() {
    let dir = tempfile::tempdir().unwrap();
    save(dir.path(), &record(MergePhase::Pending)).unwrap();

    let outcome = inspect_on_startup(dir.path()).unwrap();
    assert!(matches!(outcome, StartupCheck::Blocked(_)));
    let on_disk = read(dir.path()).unwrap().unwrap();
    assert_eq!(on_disk.phase, MergePhase::Uncertain);
}

#[test]
fn startup_inspection_blocks_on_uncertain_and_orphaned_holder() {
    let dir = tempfile::tempdir().unwrap();
    save(dir.path(), &record(MergePhase::Uncertain)).unwrap();
    assert!(matches!(
        inspect_on_startup(dir.path()).unwrap(),
        StartupCheck::Blocked(_)
    ));

    let dir2 = tempfile::tempdir().unwrap();
    std::fs::write(
        dir2.path().join("merge.lock.holder"),
        r#"{"card_id":"card-1","pid":0,"since":"2026-10-01T00:00:00+08:00"}"#,
    )
    .unwrap();
    assert!(matches!(
        inspect_on_startup(dir2.path()).unwrap(),
        StartupCheck::Blocked(msg) if msg.contains("holder")
    ));
}
```

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib merge_attempt::tests::startup_inspection`
Expected: FAIL (`inspect_on_startup` / `StartupCheck` not defined).

- [ ] **Step 3: Implement `StartupCheck` and `inspect_on_startup` in `merge_attempt.rs`**

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupCheck {
    Clear,
    Adopted(MergeAttemptRecord),
    Blocked(String),
}

pub fn inspect_on_startup(state_dir: &Path) -> Result<StartupCheck, String> {
    match read(state_dir)? {
        Some(record) if record.phase == MergePhase::Pending => {
            let uncertain = MergeAttemptRecord {
                phase: MergePhase::Uncertain,
                ..record
            };
            save(state_dir, &uncertain)?;
            return Ok(StartupCheck::Blocked(format!(
                "a merge attempt for {} was still pending when the plugin restarted \
                 (action {}); merges are blocked until it is confirmed by hand",
                uncertain.card_id, uncertain.action_id
            )));
        }
        Some(record) if record.phase == MergePhase::Uncertain => {
            return Ok(StartupCheck::Blocked(format!(
                "a merge attempt for {} is uncertain (action {}); merges are blocked until it is \
                 confirmed by hand",
                record.card_id, record.action_id
            )));
        }
        Some(record) => {
            // `read` 已校验 `Accepted` 必带非空 `thread_id`。
            return Ok(StartupCheck::Adopted(record));
        }
        None => {}
    }
    match crate::merge_lock::read_holder_strict(state_dir)? {
        Some(holder) => Ok(StartupCheck::Blocked(format!(
            "a merge holder record for {} was left behind without a merge attempt record; \
             confirm by hand that its tools have stopped",
            holder.card_id
        ))),
        None => Ok(StartupCheck::Clear),
    }
}
```

Keep `block_on_startup` delegating or remove if unused (check references first; if only `service.rs` calls it, switch `service.rs` in Task 2).

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib merge_attempt::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs
git commit -m "feat(kanban): distinguish accepted merge attempts on startup"
```

---

### Task 2: Adopt `Accepted` attempt in `BoardService` and settle on settled state + `alive && idle`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
  - `is_merge_settled_state` helper near `can_release_merge`
  - `release_gate_when_the_merge_is_over`
  - `recover_merge_attempt_on_startup`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (`mod tests`)

**Interfaces:**
- Consumes: `crate::merge_attempt::{inspect_on_startup, StartupCheck, save, read, MergeAttemptRecord, MergePhase}`, `crate::merge_lock::{acquire_with_holder, MergeAttempt}`
- Produces:
  - `BoardService::recover_merge_attempt_on_startup(&self) -> Result<Option<String>, String>`
  - `fn is_merge_settled_state(state: CardState) -> bool`

- [ ] **Step 1: Write failing tests in `service.rs::tests`**

Add tests covering:
1. `accepted_merge_survives_restart_and_releases_once_done_and_idle`:
   - Save `Accepted` attempt for `card-1` (`thread-1`) with an old dead PID in `merge.lock.holder`; also enqueue a second `MergeQueued` card `card-2` (`thread-2`).
   - Call `recover_merge_attempt_on_startup()`. Assert `merge.attempt.json` is still `Accepted` and `merge.lock.holder` now has `std::process::id()`.
   - While `card-1` is `Running` and `thread-1` is busy (`alive=true, idle=false`): `driver_step` returns `None` and attempt stays `Accepted`.
   - Mark `card-1` `Done`, still busy (`alive=true, idle=false`): `driver_step` returns `None` and attempt stays `Accepted`.
   - Next tick `thread-1` is `alive=true, idle=true`: `merge.attempt.json` and `merge.lock.holder` are cleared, and `card-2` gets dispatched as `ResumeAppend`.
2. `accepted_merge_after_restart_becomes_uncertain_when_session_is_dead`:
   - Save `Accepted` attempt, call `recover_merge_attempt_on_startup()`, mark `card-1` `Done`, tick with `facts("thread-1", false, true)`.
   - Assert `merge.attempt.json` becomes `Uncertain` and gate is NOT released.
3. `accepted_merge_after_restart_blocks_as_uncertain_when_lock_is_busy`:
   - Hold `merge.lock` externally via `crate::merge_lock::acquire(&service.state_dir)`.
   - Save `Accepted` attempt, call `recover_merge_attempt_on_startup()`.
   - Assert `merge.attempt.json` is downgraded to `Uncertain` and returns `Some(reason)`.
4. `accepted_merge_after_restart_does_not_release_while_card_is_merge_queued`:
   - Ensure `card-1` is `MergeQueued`, save `Accepted` attempt, call `recover_merge_attempt_on_startup()`, tick with `facts("thread-1", true, true)`.
   - Assert `driver_step` returns `None` and `merge.attempt.json` remains `Accepted` (never redispatched).

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib accepted_merge_`
Expected: FAIL.

- [ ] **Step 3: Implement `recover_merge_attempt_on_startup` and `is_merge_settled_state` in `service.rs`**

In `recover_merge_attempt_on_startup`:
```rust
pub fn recover_merge_attempt_on_startup(&self) -> Result<Option<String>, String> {
    match crate::merge_attempt::inspect_on_startup(&self.state_dir)? {
        crate::merge_attempt::StartupCheck::Clear => Ok(None),
        crate::merge_attempt::StartupCheck::Blocked(reason) => Ok(Some(reason)),
        crate::merge_attempt::StartupCheck::Adopted(record) => {
            match crate::merge_lock::acquire_with_holder(&self.state_dir, &record.card_id) {
                Ok(crate::merge_lock::MergeAttempt::Granted(lock))
                | Ok(crate::merge_lock::MergeAttempt::Reclaimed(lock)) => {
                    let mut inner = self.lock();
                    inner.merge_gate = Some(lock);
                    inner.merge_accepted_on_tick = Some(0);
                    Ok(Some(format!(
                        "adopted in-flight accepted merge attempt for {} (action {}); \
                         waiting for the session to finish and become idle",
                        record.card_id, record.action_id
                    )))
                }
                Ok(crate::merge_lock::MergeAttempt::Busy { card_id, pid }) => {
                    let uncertain = crate::merge_attempt::MergeAttemptRecord {
                        phase: crate::merge_attempt::MergePhase::Uncertain,
                        ..record
                    };
                    crate::merge_attempt::save(&self.state_dir, &uncertain)?;
                    Ok(Some(format!(
                        "a merge attempt for {} was accepted before restart (action {}), \
                         but the merge gate is held by pid {pid} ({card_id}); marked uncertain",
                        uncertain.card_id, uncertain.action_id
                    )))
                }
                Err(error) => {
                    let uncertain = crate::merge_attempt::MergeAttemptRecord {
                        phase: crate::merge_attempt::MergePhase::Uncertain,
                        ..record
                    };
                    crate::merge_attempt::save(&self.state_dir, &uncertain)?;
                    Ok(Some(format!(
                        "could not adopt merge gate for {} (action {}): {error}; marked uncertain",
                        uncertain.card_id, uncertain.action_id
                    )))
                }
            }
        }
    }
}
```

In `service.rs` near `can_release_merge`:
```rust
fn is_merge_settled_state(state: CardState) -> bool {
    matches!(
        state,
        CardState::Done
            | CardState::Failed
            | CardState::Cancelled
            | CardState::NeedsYou
            | CardState::AwaitingMerge
    )
}
```

In `release_gate_when_the_merge_is_over`:
- Change `let finished = binding_holds && card.state != CardState::Running;` to `let finished = binding_holds && is_merge_settled_state(card.state);`.
- Change `pending.kind == PendingKind::ResumeForMerge` to `matches!(pending.kind, PendingKind::ResumeForMerge | PendingKind::LaunchForMerge)`.

Also check existing test `merge_recovery_does_not_redispatch_after_a_restart`: it puts `card-1` into `MergeQueued` with `Accepted` attempt and asserts `action.is_none()`. With `is_merge_settled_state`, `MergeQueued` is NOT settled so that existing test continues to pass!

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban): adopt accepted merge attempts across daemon restarts"
```

---

### Task 3: Complete `LaunchForMerge` attempt settlement (`Accepted` on ok, resource release on failure)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (`apply_result`, helper `settle_standalone_merge`)
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (`mod tests`)

**Interfaces:**
- Consumes: `crate::merge_attempt::{read, save, MergeAttemptRecord, MergePhase}`, `Self::mark_merge_uncertain`, `Self::release_dispatch_resources`
- Produces: `Self::settle_standalone_merge(&self, pending: &PendingAction, result: &DriverResult, ok: bool) -> Result<(), String>`

- [ ] **Step 1: Write failing tests in `service.rs::tests`**

Add two tests:
1. `standalone_merge_launch_ok_promotes_attempt_to_accepted_and_releases_on_idle`:
   - Enqueue a standalone merge card (`add_merge`), transition to `MergeQueued` (or enqueue via `merge_request`), dispatch `Launch` via `driver_step`.
   - Deliver `DriverResult { action_id, ok: true, thread_id: Some("thread-m1"), .. }`.
   - Assert `merge.attempt.json` is `Accepted` with `thread_id: Some("thread-m1")`.
   - Mark card `Done`, tick with `facts("thread-m1", true, true)` → assert `merge.attempt.json` and `merge.lock.holder` are cleared.
2. `standalone_merge_launch_failure_clears_attempt_and_releases_gate`:
   - Dispatch standalone merge card, deliver `DriverResult { action_id, ok: false, .. }`.
   - Assert `merge.attempt.json` and `merge.lock.holder` are cleared and `merge_gate` is free.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib standalone_merge_launch_`
Expected: FAIL.

- [ ] **Step 3: Implement `settle_standalone_merge` in `service.rs`**

In `consume_results`:
```rust
if matches!(
    pending.kind,
    PendingKind::ResumeForMerge | PendingKind::LaunchForMerge
) {
    settled_merge = true;
}
```

In `apply_result`:
```rust
(PendingKind::LaunchForMerge, ok) => self.settle_standalone_merge(pending, result, ok),
```

Implement `settle_standalone_merge`:
```rust
fn settle_standalone_merge(
    &self,
    pending: &PendingAction,
    result: &DriverResult,
    ok: bool,
) -> Result<(), String> {
    let current = crate::merge_attempt::read(&self.state_dir)?;
    let matching = current
        .as_ref()
        .filter(|rec| rec.action_id == result.action_id && rec.card_id == pending.card_id.0);
    if ok {
        let Some(thread_id) = result.thread_id.as_deref().filter(|id| !id.trim().is_empty()) else {
            eprintln!(
                "superpowers-kanban: merge launch of {} reported ok without a thread_id",
                pending.card_id
            );
            if let Some(current) = matching {
                return self.mark_merge_uncertain(
                    current,
                    "standalone merge launch reported ok without a thread_id",
                );
            }
            return Ok(());
        };
        persist::with_board(&self.state_dir, |board| {
            board
                .set_thread_id(&pending.card_id, thread_id.to_string())
                .map_err(|error| error.to_string())
        })?;
        if let Some(current) = matching {
            let accepted = crate::merge_attempt::MergeAttemptRecord {
                thread_id: Some(thread_id.to_string()),
                phase: crate::merge_attempt::MergePhase::Accepted,
                ..current.clone()
            };
            crate::merge_attempt::save(&self.state_dir, &accepted)?;
            let mut inner = self.lock();
            let tick = inner.driver_tick_seq;
            inner.merge_accepted_on_tick = Some(tick);
        }
        return Ok(());
    }
    if let Some(current) = matching {
        self.release_dispatch_resources(&current.card_id, &current.action_id);
    } else {
        let _ = self.merge_finish(&pending.card_id.0);
    }
    Ok(())
}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "fix(kanban): settle merge attempt on standalone merge launch results"
```

---

### Task 4: Format, run full verification (`just ci`), and prepare for merge

**Files:**
- Check: `git status`, `git diff main`

- [ ] **Step 1: Format code**

Run: `cd yi-agent-rs && cargo fmt --all`

- [ ] **Step 2: Run full CI gate in worktree**

Run: `cd yi-agent-rs && just ci`
Expected: exit 0, all 23 gates green.

- [ ] **Step 3: Report verification results and merge readiness**
