# Subagent Workspace Contract & Restart Recovery Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Synchronously reject dirty git worktrees before spawning `Coding` subagents, replace fragile delivery-error substring matching with strongly-typed `DeliveryFailureKind`, and skip Git HEAD/status recovery conflict checks for `ReadOnly` subagents (while fixing the missing `.with_workspace_mode(workspace_mode)` propagation for `Coding` tasks).

**Architecture:**
1. Add `RuntimeCoordinatorError::CodingWorkdirDirty` + `coding_workdir_dirty_summary` and enforce the precheck in `runtime/spawn.rs` strictly after `CodingWorkdirInUse` and before any DB insert, with `IpcErrorCode::Validation` mapping and schema documentation.
2. Introduce `DeliveryFailureKind` on `WorkerError::Delivery { kind, message }` in `yi-agent-core`, map `WorktreeError` variants in `yi-agent-subagent`, and delete string-matching helpers.
3. Propagate `.with_workspace_mode(workspace_mode)` in `yi-agent-store/src/runtime/worker.rs:190-195`, emit `{"kind": "read_only_checkpoint"}` with `worktree_lease: None` for `ChildWriteMode::ReadOnly`, and bypass Git HEAD/status comparisons in `validate_recovery_context` for read-only checkpoints while keeping directory & tool-manifest checks.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-subagent`, `yi-agent-store`), Git CLI via `configure_git_command`, Serde, `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- **Critical precheck ordering in `spawn.rs`:** `1. coding_git_precondition` -> `2. find_active_coding_workdir_occupant` (`CodingWorkdirInUse`) -> `3. coding_workdir_dirty_summary` (`CodingWorkdirDirty`). Never reorder 2 and 3.
- **Critical mode propagation in `runtime/worker.rs:190-195`:** You MUST add `.with_workspace_mode(workspace_mode)` to `recovery_request` in the same commit as the read-only checkpoint bypass; otherwise `Coding` tasks will default to `ReadOnly` and silently skip Git recovery verification.
- Never auto-stash, auto-commit, or mutate the worktree during precheck.
- Never commit directly to `main`; implement in an isolated worktree. Run `cargo fmt --all` and `just ci-fast` before task commits, and `just ci` before and after merging.
- Commit messages follow conventional commits (`<= 72` chars first line), no `Co-Authored-By` trailer.

---

## File Structure

- **Modify:**
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs` — Add `RuntimeCoordinatorError::CodingWorkdirDirty { workdir, dirty_summary }` and `coding_workdir_dirty_summary(workdir: &Path) -> Option<String>`.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs` — Call `coding_workdir_dirty_summary` for `ChildWriteMode::Coding` after `CodingWorkdirInUse` and before `observe_workdir` / SQLite `INSERT`.
  - `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs` — Map `CodingWorkdirDirty` to `IpcErrorCode::Validation` with full dirty summary message.
  - `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs` — Document clean-worktree requirement for `coding` mode in `spawn_agent` schema.
  - `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs` — Add `DeliveryFailureKind`, change `WorkerError::Delivery` to `{ kind, message }`, add `delivery()`, `is_dirty_delivery()`, `is_empty_delivery()`.
  - `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` — Map `WorktreeError` variants to `DeliveryFailureKind`; delete `is_dirty_delivery_error`/`is_empty_delivery_error`; update `recovery_context_for_workspace` and `validate_recovery_context` for `read_only_checkpoint`.
  - `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs` — Replace substring delivery checks with `err.is_dirty_delivery()` / `err.is_empty_delivery()`.
  - `yi-agent-rs/crates/yi-agent-store/src/runtime/worker.rs` — Add `.with_workspace_mode(workspace_mode)` to `recovery_request` (around line 190-195).
  - `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs` — Add dirty-workdir precheck tests (dirty rejection, 5-line truncation, `CodingWorkdirInUse` precedence, read-only allowed in dirty dir) and audit existing fixtures.
  - `yi-agent-rs/crates/yi-agent-store/tests/restart_recovery.rs` — Add restart recovery tests proving read-only recovers across git changes while coding still blocks on `RecoveryConflict`.

---

### Task 1: Synchronous Dirty-Worktree Precheck on Coding Spawn

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

- [ ] **Step 1: Write failing tests for dirty coding workdir rejection and ordering**
  In `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`, add tests:
  - `coding_spawn_rejects_dirty_workdir_synchronously`: create a git repo with an initial commit, add 7 untracked/modified files, call `spawn_child` with `ChildWriteMode::Coding`; assert `Err(RuntimeCoordinatorError::CodingWorkdirDirty { dirty_summary, .. })` containing 5 lines + `(+2 more)`, and assert zero child tasks were inserted into SQLite.
  - `coding_spawn_reports_in_use_before_dirty_when_sibling_active`: spawn Coding child A in a clean workdir, write a dirty file while A is active, attempt to spawn Coding child B in the same workdir; assert `Err(RuntimeCoordinatorError::CodingWorkdirInUse { .. })`.
  - `read_only_spawn_allows_dirty_git_workdir`: spawn a `ReadOnly` child in a dirty git workdir; assert `Ok(_)`.

- [ ] **Step 2: Run targeted tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_coordinator -E 'test(coding_spawn_rejects_dirty) | test(coding_spawn_reports_in_use_before_dirty) | test(read_only_spawn_allows_dirty)'`
  Expected: compile error (`CodingWorkdirDirty` does not exist yet).

- [ ] **Step 3: Implement `CodingWorkdirDirty`, precheck in `spawn.rs`, IPC mapping, and tool schema**
  - In `yi-agent-store/src/runtime/mod.rs`:
    - Add `RuntimeCoordinatorError::CodingWorkdirDirty { workdir: PathBuf, dirty_summary: String }`.
    - Implement `pub(crate) fn coding_workdir_dirty_summary(workdir: &Path) -> Option<String>` using `configure_git_command` to run `git status --porcelain`. Collect non-empty lines; return `None` if empty or command fails; format first 5 lines plus `\n(+<n> more)` when `lines.len() > 5`.
  - In `yi-agent-store/src/runtime/spawn.rs`:
    - For `ChildWriteMode::Coding`, immediately after `find_active_coding_workdir_occupant` (`CodingWorkdirInUse`) and before `observe_workdir` / DB `INSERT`, call `coding_workdir_dirty_summary(&workdir)` and return `Err(RuntimeCoordinatorError::CodingWorkdirDirty { workdir, dirty_summary })` on `Some`.
  - In `yi-agent-store/src/ipc/error.rs`:
    - Map `RuntimeCoordinatorError::CodingWorkdirDirty { .. }` to `IpcErrorCode::Validation` and preserve the error display string.
  - In `yi-agent-subagent/src/delegation_tools.rs`:
    - Update `spawn_agent` `workdir` parameter description to mention that `coding` mode requires a clean git worktree (`git status --porcelain` empty) with at least one commit.

- [ ] **Step 4: Audit existing `runtime_coordinator` tests & verify all pass**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test runtime_coordinator`
  If any legacy test fixture creates files in a coding workdir without committing them first, commit the fixture setup before spawning the coding child. Re-run until all pass.
  Commit: `git add -A && git commit -m "fix(store): reject dirty git worktree synchronously before coding spawn"`

---

### Task 2: Strongly-Typed `DeliveryFailureKind` on `WorkerError::Delivery`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs`

- [ ] **Step 1: Write failing unit tests for `DeliveryFailureKind` mapping and helpers**
  - In `yi-agent-core/src/subagent/worker.rs`: test `WorkerError::delivery(DeliveryFailureKind::DirtyWorktree, "msg").is_dirty_delivery()` is `true`, `is_empty_delivery()` is `false`, and `Display` produces `"delivery error: msg"`.
  - In `yi-agent-subagent/src/lib.rs`: test that `WorktreeError::DirtyWorkdir` / `DirtyChild` map to `DeliveryFailureKind::DirtyWorktree`, and `WorktreeError::NoCommitsBeyond` / `EmptyDelivery` map to `DeliveryFailureKind::NoCommitsBeyondBase`.

- [ ] **Step 2: Run tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -p yi-agent-subagent -E 'test(delivery_failure_kind)'`
  Expected: compile error (`DeliveryFailureKind` not defined).

- [ ] **Step 3: Implement `DeliveryFailureKind` and remove substring matchers**
  - In `yi-agent-core/src/subagent/worker.rs`:
    - Define `pub enum DeliveryFailureKind { DirtyWorktree, NoCommitsBeyondBase, Other }` with `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]` and `#[serde(rename_all = "snake_case")]`.
    - Change `WorkerError::Delivery(String)` to `WorkerError::Delivery { kind: DeliveryFailureKind, message: String }` with `#[error("delivery error: {message}")]`.
    - Add `WorkerError::delivery(kind, message)`, `is_dirty_delivery(&self) -> bool`, `is_empty_delivery(&self) -> bool`.
  - Update all `WorkerError::Delivery(...)` construction and pattern-matching sites across the workspace (use `rg 'WorkerError::Delivery'` to ensure none are missed).
  - In `yi-agent-subagent/src/lib.rs` and `worker_launch.rs`:
    - Map `WorktreeError::{DirtyWorkdir, DirtyChild}` -> `DeliveryFailureKind::DirtyWorktree`, `WorktreeError::{NoCommitsBeyond, EmptyDelivery}` -> `DeliveryFailureKind::NoCommitsBeyondBase`, others -> `DeliveryFailureKind::Other`.
    - Delete `is_dirty_delivery_error` and `is_empty_delivery_error` and switch callers to `err.is_dirty_delivery()` / `err.is_empty_delivery()`.

- [ ] **Step 4: Run tests and commit**
  Run: `cd yi-agent-rs && just test-crate yi-agent-core && just test-crate yi-agent-subagent`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "refactor(subagent): replace delivery error substring matching with DeliveryFailureKind"`

---

### Task 3: Fix `workspace_mode` Propagation & Skip Git Verification for Read-Only Restart Recovery

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/worker.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/restart_recovery.rs`

- [ ] **Step 1: Write failing restart recovery tests for read-only vs coding tasks**
  In `yi-agent-rs/crates/yi-agent-store/tests/restart_recovery.rs` (and unit tests in `yi-agent-subagent/src/lib.rs`):
  - `read_only_task_recovers_after_git_head_and_status_change`: spawn a `ReadOnly` subagent inside a Git repo, persist its recovery context, make a new commit and add a dirty file in that repo, then run restart recovery; assert the read-only task recovers without `Blocked(RecoveryConflict)`.
  - `coding_task_still_blocks_on_recovery_conflict_after_git_change`: spawn a `Coding` subagent inside a clean Git repo, persist its recovery context, mutate the repo (new commit / dirty file), then run restart recovery; assert the coding task still transitions to `Blocked(RecoveryConflict)`.
  - `read_only_checkpoint_still_fails_when_workdir_missing_or_tools_changed`: unit test in `yi-agent-subagent/src/lib.rs` verifying `validate_recovery_context` rejects a `read_only_checkpoint` if the workspace directory was deleted or the tool manifest changed.

- [ ] **Step 2: Run tests to confirm failure**
  Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-store --test restart_recovery -E 'test(read_only_task_recovers_after_git) | test(coding_task_still_blocks_on_recovery_conflict)'`
  Expected: FAIL (`read_only_task_recovers_after_git_head_and_status_change` currently blocks with `RecoveryConflict`).

- [ ] **Step 3: Fix `runtime/worker.rs:190-195` and implement `read_only_checkpoint`**
  - In `yi-agent-store/src/runtime/worker.rs` (around lines 190-195):
    - Chain `.with_workspace_mode(workspace_mode)` onto `recovery_request`.
  - In `yi-agent-subagent/src/lib.rs`:
    - In `recovery_context_for_workspace` (lines ~613-645): when `request.workspace_mode == ChildWriteMode::ReadOnly`, skip Git probing, set `worktree_lease: None`, and write `checkpoint_json = serde_json::json!({ "kind": "read_only_checkpoint" })` while keeping `workspace_lease_id` and `tool_state_json`.
    - In `validate_recovery_context` (lines ~1195-1279): check if `checkpoint_json.get("kind").and_then(|v| v.as_str()) == Some("read_only_checkpoint")`. When true, skip `worktree_lease`, `git_head`, and `git_status` checks, verify directory existence and `tool_state_json` manifest match, and return `Ok(WorkerRecoveryAttestation { ... })`. For all other checkpoints (`Coding` and legacy rows), keep existing Git verification untouched.

- [ ] **Step 4: Run recovery tests and commit**
  Run: `cd yi-agent-rs && just test-crate yi-agent-subagent && cargo nextest run --all-features -p yi-agent-store --test restart_recovery`
  Expected: all tests pass.
  Commit: `git add -A && git commit -m "fix(subagent): skip git conflict check on read-only restart recovery"`

---

### Task 4: Full Verification & CI Gate

- [ ] **Step 1: Format and run `just ci-fast`**
  Run: `cd yi-agent-rs && cargo fmt --all && just ci-fast`
  Expected: exit 0, zero warnings or test failures.

- [ ] **Step 2: Run full `just ci`**
  Run: `cd yi-agent-rs && just ci`
  Expected: exit 0 across all workspace checks.
