# Subagent Workspace Contract & Restart Recovery Hardening

**Date:** 2027-01-01
**Status:** Approved for implementation
**Scope:** `yi-agent-core` (`subagent/worker.rs`), `yi-agent-subagent` (`lib.rs`, `worker_launch.rs`, `delegation_tools.rs`), `yi-agent-store` (`runtime/mod.rs`, `runtime/spawn.rs`, `runtime/worker.rs`, `ipc/error.rs`, `tests/runtime_coordinator.rs`, `tests/restart_recovery.rs`)

---

## 1. Background & Problem Evidence

Production telemetry over a 14-day window (124 non-cancellation technical failures in subagents) revealed two workspace and recovery contract failures accounting for 36% of all technical failures:

1. **Dirty worktree failures discovered only after burning minutes of tokens (39 `dirty worktree` failures, 31% of technical failures):**
   - `RuntimeCoordinator::spawn_child` (`yi-agent-store/src/runtime/spawn.rs`) validates that a `Coding` workdir is a git repository with at least one commit (`coding_git_precondition`) and is not currently occupied by another active coding child (`CodingWorkdirInUse`), but does **not** check whether the worktree already has uncommitted/untracked changes before spawning.
   - As a result, a coding child starts in an already-dirty worktree, spends several minutes executing, and then fails at delivery time when `WorktreeError::DirtyWorkdir` / `DirtyChild` is raised.
   - Furthermore, `yi-agent-subagent` classifies delivery errors (`is_dirty_delivery_error` / `is_empty_delivery_error`) by fragile English substring matching against `WorkerError::Delivery(String)` rather than structured error kinds.

2. **Read-only subagents blocked on daemon restart due to unrelated Git changes (6 `blocked(recovery_conflict)` failures, 5% of technical failures):**
   - When a read-only subagent runs inside a Git repository, `recovery_context_for_workspace` (`yi-agent-subagent/src/lib.rs:613-645`) records a `worktree_lease`, `git_head`, and `git_status` snapshot just like a coding task.
   - If the user or another coding task modifies files or commits in the repo while the daemon restarts, `validate_recovery_context` (`lib.rs:1195-1279`) compares the saved `git_head` / `git_status` against the current repo state and marks the read-only task `Blocked(RecoveryConflict)` even though read-only tasks never mutate the worktree.
   - **Critical existing bug:** `yi-agent-store/src/runtime/worker.rs:190-195` constructs `recovery_request` without calling `.with_workspace_mode(workspace_mode)`. Consequently, `recovery_context_for_workspace` defaults to `ReadOnly` for every task—so skipping Git verification for `ReadOnly` without fixing `worker.rs:190-195` would silently bypass Git verification for `Coding` tasks as well!

### Goals
1. **Fail fast on dirty coding worktrees:** Reject `spawn_agent(mode = "coding")` synchronously at spawn time (before creating DB rows or starting a worker) when `git status --porcelain` is non-empty, returning a structured `CodingWorkdirDirty` validation error with a concise summary of dirty paths.
2. **Structured delivery failure classification:** Replace string-substring heuristics (`is_dirty_delivery_error`, `is_empty_delivery_error`) with a strongly-typed `DeliveryFailureKind` enum on `WorkerError::Delivery`.
3. **Accurate restart recovery for read-only vs coding tasks:** Fix the missing `.with_workspace_mode(workspace_mode)` in `runtime/worker.rs`, emit a `read_only_checkpoint` without `worktree_lease` for `ChildWriteMode::ReadOnly` tasks, and skip Git HEAD/status comparison during recovery validation for read-only checkpoints while preserving directory existence and tool-manifest checks.

### Non-Goals
- Automatic `git stash` or automatic worktree cleanup on behalf of the parent agent (mutating user/worktree state implicitly is unsafe; the parent should explicitly inspect/clean or create a fresh worktree).
- Queue wakeup, retry budgets, or timeout configuration (covered by sibling cards).

---

## 2. Design Details

### 2.1 Synchronous Dirty-Worktree Precheck on Coding Spawn

1. **Error variant & dirty summary helper (`yi-agent-store/src/runtime/mod.rs`):**
   - Add variant to `RuntimeCoordinatorError`:
     ```rust
     #[error("coding workdir '{workdir}' has uncommitted changes:\n{dirty_summary}\nCommit, stash, or clean the worktree (or create a fresh git worktree) before spawning a coding child.")]
     CodingWorkdirDirty {
         workdir: PathBuf,
         dirty_summary: String,
     }
     ```
   - Add helper `coding_workdir_dirty_summary(workdir: &Path) -> Option<String>`:
     - Invoke `git status --porcelain` using `configure_git_command` in `workdir`.
     - If the command fails or returns empty stdout, return `None` (git repo / commit preconditions are already checked beforehand).
     - Otherwise collect non-empty lines, take the first 5 lines joined by `\n`, and if there are more than 5 lines append `\n(+<remaining> more)`.

2. **Strict precheck order in `runtime/spawn.rs` (`spawn_child`, lines ~158-225):**
   For `ChildWriteMode::Coding`, enforce this exact check sequence **before** `observe_workdir` and **before** any SQLite `INSERT`:
   1. `coding_git_precondition` (must be a git repo with at least one commit).
   2. `find_active_coding_workdir_occupant` -> `CodingWorkdirInUse` (must run **before** dirty check so an active sibling coding child's in-progress edits are reported as `CodingWorkdirInUse`, not falsely blamed as leftover dirt).
   3. `coding_workdir_dirty_summary(&workdir)` -> if `Some(dirty_summary)`, return `Err(RuntimeCoordinatorError::CodingWorkdirDirty { workdir, dirty_summary })`.
   - `ChildWriteMode::ReadOnly` skips all three checks (read-only tasks are allowed in dirty or non-git directories).

3. **IPC mapping & tool schema (`yi-agent-store/src/ipc/error.rs`, `yi-agent-subagent/src/delegation_tools.rs`):**
   - Map `RuntimeCoordinatorError::CodingWorkdirDirty { .. }` to `IpcErrorCode::Validation` and preserve its full message including `dirty_summary`.
   - Update `spawn_agent` tool description / `workdir` parameter schema in `delegation_tools.rs` to state that a `coding` workdir must be a clean git worktree (`git status --porcelain` empty) with at least one commit.

### 2.2 Strongly-Typed `DeliveryFailureKind`

1. **Core error type (`yi-agent-core/src/subagent/worker.rs`):**
   - Add:
     ```rust
     #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
     #[serde(rename_all = "snake_case")]
     pub enum DeliveryFailureKind {
         DirtyWorktree,
         NoCommitsBeyondBase,
         Other,
     }
     ```
   - Update `WorkerError::Delivery` from tuple variant `Delivery(String)` to struct variant:
     ```rust
     #[error("delivery error: {message}")]
     Delivery {
         kind: DeliveryFailureKind,
         message: String,
     }
     ```
   - Add convenience constructors and accessors on `WorkerError`:
     - `pub fn delivery(kind: DeliveryFailureKind, message: impl Into<String>) -> Self`
     - `pub fn is_dirty_delivery(&self) -> bool`
     - `pub fn is_empty_delivery(&self) -> bool`

2. **Eliminate substring matching (`yi-agent-subagent/src/lib.rs`, `worker_launch.rs`):**
   - When mapping `WorktreeError` into `WorkerError`:
     - `WorktreeError::DirtyWorkdir { .. } | WorktreeError::DirtyChild { .. }` -> `WorkerError::delivery(DeliveryFailureKind::DirtyWorktree, err.to_string())`
     - `WorktreeError::NoCommitsBeyond { .. } | WorktreeError::EmptyDelivery { .. }` -> `WorkerError::delivery(DeliveryFailureKind::NoCommitsBeyondBase, err.to_string())`
     - Other delivery errors -> `WorkerError::delivery(DeliveryFailureKind::Other, err.to_string())`
   - Delete `is_dirty_delivery_error(&str)` and `is_empty_delivery_error(&str)` and replace all call sites with `err.is_dirty_delivery()` / `err.is_empty_delivery()`.

### 2.3 Restart Recovery: Fix Workspace Mode Propagation & Skip Git Checks for Read-Only Tasks

1. **Fix missing `.with_workspace_mode(workspace_mode)` (`yi-agent-store/src/runtime/worker.rs:190-195`):**
   - Pass `.with_workspace_mode(workspace_mode)` when constructing `recovery_request` in `runtime/worker.rs`.
   - This ensures `Coding` tasks always build full Git recovery contexts (`worktree_lease`, `git_head`, `git_status`), while `ReadOnly` tasks are explicitly tagged as `ChildWriteMode::ReadOnly`.

2. **Read-only checkpoint generation (`yi-agent-subagent/src/lib.rs:613-645`, `recovery_context_for_workspace`):**
   - When `request.workspace_mode == ChildWriteMode::ReadOnly` (regardless of whether `workdir` is inside a Git repository):
     - Do **not** probe `git rev-parse HEAD` or `git status`.
     - Produce `worktree_lease: None`.
     - Set `checkpoint_json` to `json!({ "kind": "read_only_checkpoint" })` (retaining `workspace_lease_id` and `tool_state_json` as before).
   - When `request.workspace_mode == ChildWriteMode::Coding`: preserve existing full Git lease + HEAD + status snapshot behavior unchanged.

3. **Read-only checkpoint validation (`yi-agent-subagent/src/lib.rs:1195-1279`, `validate_recovery_context`):**
   - Inspect `checkpoint_json["kind"]`:
     - If `kind == "read_only_checkpoint"`:
       - Skip `worktree_lease`, `git_head`, and `git_status` comparison.
       - Still validate that the `workspace_lease_id` directory exists on disk and that `tool_state_json` matches the available tool manifest.
       - On success, return `Ok(WorkerRecoveryAttestation { ... })`.
     - Otherwise (all `Coding` tasks and any legacy persisted rows): execute the full Git lease, HEAD, and status verification unchanged.

---

## 3. Compatibility & Risk Analysis

- **Existing tests that spawn `Coding` children in dirty dirs:** Integration tests in `yi-agent-store/tests/runtime_coordinator.rs` and `restart_recovery.rs` must be audited; any test intentionally testing dirty-directory behavior should be updated to assert `CodingWorkdirDirty` (or commit its fixture files before spawning a coding child).
- **Zero security/integrity regression for `Coding` tasks:** Because `runtime/worker.rs:190-195` is fixed in the same change, `Coding` tasks continue to enforce strict Git HEAD & status verification across restarts.
- **Backward compatibility for in-flight legacy checkpoints:** Existing rows in `runtime.sqlite` without `checkpoint_json.kind == "read_only_checkpoint"` fall through to the existing validation branch without breaking deserialization.

---

## 4. Verification Criteria

1. Unit & integration tests in `yi-agent-store`:
   - Spawning a `Coding` child in a workdir with uncommitted/untracked files fails synchronously with `RuntimeCoordinatorError::CodingWorkdirDirty` (mapped to `IpcErrorCode::Validation`), creating zero DB task rows, and includes up to 5 paths + `(+N more)` in `dirty_summary`.
   - When an active `Coding` child occupies a workdir and has modified files, spawning a second `Coding` child returns `CodingWorkdirInUse` (not `CodingWorkdirDirty`).
   - Spawning a `ReadOnly` child in a dirty git workdir succeeds.
   - Restart recovery test (`tests/restart_recovery.rs`): a `ReadOnly` subagent inside a Git repo recovers cleanly (`Running`) after new commits and dirty files are introduced during restart; a `Coding` subagent under the same repo mutation still transitions to `Blocked(RecoveryConflict)`.
2. Unit tests in `yi-agent-core` & `yi-agent-subagent`:
   - `WorktreeError::{DirtyWorkdir, DirtyChild}` map to `DeliveryFailureKind::DirtyWorktree`; `WorktreeError::{NoCommitsBeyond, EmptyDelivery}` map to `DeliveryFailureKind::NoCommitsBeyondBase`.
   - `is_dirty_delivery_error` / `is_empty_delivery_error` string matchers are completely removed.
3. Full local CI gate: `cd yi-agent-rs && cargo fmt --all && just ci-fast` and `just ci` pass green.
