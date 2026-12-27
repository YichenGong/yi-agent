# Coding Subagent Exclusive Workdir & Delivery Diagnostics Design

Date: 2026-12-28
Status: Approved for implementation

## Background & Problem

On 2026-12-27, coding subagent `2affb1ff-b978-412e-92cc-525548671035` (Task 12 in a parallel SDD run) completed its work, passed all tests, and committed its scoped files (`3a613208`), yet was marked `failed` by the runtime with:

```text
worker startup failed: Git workspace error: child worktree is dirty: <shared-worktree>
```

Root cause analysis revealed three coupled gaps:

1. **Missing admission guard for shared coding workdirs**: `WorktreeService::inspect_workdir` enforces an exclusive-worktree delivery contract (`git status --porcelain` must be empty on completion). However, `RuntimeCoordinator::spawn_child_with_objective` never checked whether another active `coding` subagent already occupied the same canonical `workdir`. Multiple concurrent `coding` subagents were admitted into one shared worktree, ran for 15+ minutes, and then failed at delivery because sibling agents had in-flight uncommitted files. Beyond false failures, sharing a coding worktree risks `git index.lock` races, build/test artifact clobbering, and cross-task commit contamination.
2. **Incomplete tool & prompt contract**: `spawn_agent`'s tool description/schema (`yi-agent-subagent/src/delegation_tools.rs`) and the built-in system prompt (`yi-agent-core/src/system_prompt.rs`) state that a `coding` child needs a git worktree with a commit, but do not explicitly state that **concurrent `coding` children must each have their own dedicated worktree and must not share a `workdir`**.
3. **Misleading & opaque delivery failure diagnostics**:
   - `DaemonWorkspaceService::inspect_delivery_report` wraps `WorktreeService::inspect_workdir` errors into `WorkerError::Startup(...)`, causing post-execution delivery failures to be reported as `"worker startup failed: ..."`.
   - `WorktreeError::DirtyWorkdir` only prints the worktree path without listing which files were dirty, forcing operators to dig into trace logs to see what blocked delivery.

## Goals

1. **Fail-fast exclusivity for concurrent coding subagents**: Reject a `spawn_agent(mode: "coding", ...)` call at admission time if another non-terminal `coding` subagent anywhere in the daemon already occupies the same canonical `workdir`.
2. **Clear guidance before spawn**: Explicitly document the one-worktree-per-concurrent-coding-child rule in `spawn_agent`'s description/schema and the built-in system prompt.
3. **Accurate, actionable delivery diagnostics**: Separate delivery errors from startup errors via `WorkerError::Delivery`, and include a bounded summary of dirty paths in `WorktreeError::DirtyWorkdir`.

## Non-Goals

- Supporting concurrent `coding` subagents sharing a single worktree (deliberately rejected to preserve git isolation, commit attribution, and clean delivery semantics).
- Automatic worktree creation or merging by the runtime (parents continue to create worktrees via `git worktree add` and merge delivered commits themselves).
- Restricting `read_only` subagents from sharing a directory with their parent or sibling tasks.

## Detailed Design

### 1. Fail-Fast Coding Workdir Exclusivity (`yi-agent-store`)

#### Scope of the Exclusivity Rule

A `coding` child spawn (`workspace_mode == ChildWriteMode::Coding`) resolves its target directory `target` (explicit `workdir` resolved against parent, or inherited parent position when `workdir` is omitted), canonicalized via `canonicalize().unwrap_or_else(|_| target.to_path_buf())`.

Before mutating the supervisor or inserting a task row, the coordinator checks whether any **active coding child** across all live supervisors in the daemon already occupies the same canonical directory:

- **Who counts as an active occupant**:
  - Any task `T` in any live `AgentSupervisor` managed by `RuntimeCoordinator` where:
    - `T` is a child/leaf task (`T.parent_id.is_some()`, i.e. `depth > Root` — root/session-container tasks do not run `inspect_delivery` and are excluded so existing single-child tests that reuse the parent directory remain valid).
    - `supervisor.workspace_mode(&T.id) == ChildWriteMode::Coding`.
    - `classify_terminal(T.state()) == TerminalKind::NonTerminal` (covers `Queued`, `Running`, `WaitingForResource`, `WaitingForPermission`, `WaitingForChildren`, `Paused`).
  - Occupant's effective directory is resolved from `supervisor.spawn_workdir(&T.id)` falling back to `self.remembered_task_position(&T.id).map(|w| w.path)`, then canonicalized.
- **Who is exempt**:
  - `ChildWriteMode::ReadOnly` spawns: never checked and never recorded as coding occupants.
  - Settled (`Completed`, `CompletedNoChanges`, `Failed`, `Cancelled`, `Blocked`, `Stalled`, `TimedOut`, `BudgetExhausted`) and `RecoveryRequired` tasks: no longer active, so serial reuse of a worktree after the previous coding child finishes is allowed.
- **Concurrency safety (no TOCTOU race)**:
  - Add a dedicated `tokio::sync::Mutex<()>` (`coding_workdir_admission: TokioMutex<()>`) on `RuntimeCoordinator` (or serialize the check + supervisor spawn + DB insert for `ChildWriteMode::Coding`).
  - Acquire `coding_workdir_admission` around the conflict check through `supervisor.spawn_with_objective(...)` and DB insertion for `ChildWriteMode::Coding` spawns, so two simultaneous `spawn_agent` RPCs targeting the same `workdir` cannot both pass the check before either registers in the supervisor.
  - Note: never hold a `std::sync::MutexGuard` across `.await` points; snapshot the `Arc<AsyncMutex<AgentSupervisor>>` handles from `self.supervisors` before awaiting each supervisor lock.

#### Error Variant & Wire Contract

Add a dedicated variant to `RuntimeCoordinatorError` (`yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`):

```rust
#[error(
    "coding workdir is already in use by active task {occupying_task} at {workdir} — \
     create a separate git worktree (`git worktree add <path> -b <branch>`) for each \
     concurrent coding child, or wait for {occupying_task} to finish before reusing this directory"
)]
CodingWorkdirInUse {
    workdir: PathBuf,
    occupying_task: TaskId,
}
```

In `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs`:
- `ipc_error_code`: map `RuntimeCoordinatorError::CodingWorkdirInUse { .. }` to `IpcErrorCode::Validation` (caller's scheduling mistake, not a daemon fault).
- `ipc_error_message`: return `Some(error.to_string())` so the model immediately sees the conflicting `task_id`, canonical path, and concrete remedy.

#### Serial Reuse Correctness (`DaemonWorkspaceService::register_workdir`)

When a coding child finishes and commits in a worktree, and a subsequent **serial** coding child reuses that same worktree, `DaemonWorkspaceService::register_workdir` (`yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`) previously returned the cached `WorkerWorkspace` from `self.prepared` with the stale `base_commit` from the first child.

Update `register_workdir` so that even if `self.prepared` already has an entry for `canonical`, it refreshes `base_commit` to the newly probed `head`, refreshes `branch` to `current_git_branch(&canonical).unwrap_or_default()`, mints a fresh `WorkspaceLeaseId`, updates `self.prepared`, and returns the updated `WorkerWorkspace`. This guarantees serial reuse always compares against the worktree's current `HEAD`.

### 2. Tool Schema & System Prompt Updates

1. **`yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs`**:
   - In `spawn_agent_description()`: add that each concurrent `coding` child must have its own dedicated git worktree (do not spawn multiple concurrent `coding` children in the same `workdir`).
   - In `spawn_agent_schema()` under `properties.workdir.description`: explicitly state that each concurrent `coding` child requires its own isolated git worktree (`git worktree add <path> -b <branch>`); concurrent `coding` children sharing one `workdir` are rejected at spawn time (wait for an existing coding child to finish before reusing a workdir, or use `read_only` for concurrent inspection).
2. **`yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`**:
   - In `DEFAULT_SYSTEM_PROMPT` under `Subagent integration:`: clarify that concurrent `coding` children must each run in their own separate git worktree (one worktree per active coding child; never share a workdir between concurrent coding children).

### 3. Delivery Error Separation & Dirty File Summary

1. **`WorkerError::Delivery` (`yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`)**:
   ```rust
   #[derive(Debug, Error)]
   pub enum WorkerError {
       #[error("worker startup failed: {0}")]
       Startup(String),
       #[error("worker delivery failed: {0}")]
       Delivery(String),
   }
   ```
   - Update `WorkerWorkspaceService::inspect_delivery` default implementation (`worker.rs:832`) to return `WorkerError::Delivery(...)`.
   - Update `DaemonWorkspaceService::inspect_delivery_report` (`yi-agent-subagent/src/lib.rs:738`) to map `inspect_workdir` errors into `WorkerError::Delivery(format!("Git workspace error: {error}"))`.
   - Verify `is_dirty_delivery_error` and `is_empty_delivery_error` (`yi-agent-subagent/src/lib.rs:1074-1082`) continue to match on `error.to_string()` (`"child worktree is dirty"` and `"child delivery has no commits beyond"`).

2. **Dirty File Summary in `WorktreeError::DirtyWorkdir` (`yi-agent-rs/crates/yi-agent-tools/src/worktree.rs`)**:
   - Change `DirtyWorkdir` to carry `dirty_summary: String`:
     ```rust
     #[error("child worktree is dirty: {path}{dirty_summary}")]
     DirtyWorkdir {
         path: PathBuf,
         dirty_summary: String,
     },
     ```
   - Add a pure helper `format_dirty_summary(porcelain: &str) -> String`:
     - Split non-empty lines from `git status --porcelain`.
     - Take up to 5 lines (trimmed of trailing `\r`/`\n`, preserving the 2-char status code and path).
     - Format as `"; uncommitted: <line1>, <line2>, ..."` and if total > 5, append `" (+<remaining> more)"`.
     - If empty (defensive), return `String::new()`.
   - Because the prefix `"child worktree is dirty: {path}"` is preserved verbatim, all existing substring checks (`is_dirty_delivery_error`, tests) remain compatible while operators immediately see which files caused the failure.

## Testing Strategy

1. **`yi-agent-tools` unit/integration tests (`subagent_worktree.rs`)**:
   - `inspect_workdir` dirty error includes `"child worktree is dirty"` and lists the uncommitted file name(s).
   - `format_dirty_summary` truncates cleanly when more than 5 files are dirty (`"(+N more)"`).
2. **`yi-agent-core` & `yi-agent-subagent` tests**:
   - `WorkerError::Delivery` formats with `"worker delivery failed: "` (never `"worker startup failed: "`).
   - `DaemonWorkspaceService::inspect_delivery` on a dirty workdir returns `WorkerError::Delivery` containing `"child worktree is dirty"` and the dirty file name, and `is_dirty_delivery_error` returns `true`.
   - `DaemonWorkspaceService::register_workdir` refreshes `base_commit` when called again after a new commit lands in the same worktree.
   - `spawn_agent_schema_pins_the_wire_contract` and prompt tests verify the updated copy.
3. **`yi-agent-store` tests (`runtime_coordinator.rs` & `ipc/error.rs`)**:
   - Spawning two concurrent `Coding` children targeting the same `workdir` (including via different path spellings like relative vs canonical) rejects the second spawn with `RuntimeCoordinatorError::CodingWorkdirInUse` naming the first task ID and canonical path, without leaving a ghost task in the database.
   - Spawning a `Coding` child in one workdir and a second `Coding` child in a different workdir succeeds.
   - Spawning a `ReadOnly` child in the same workdir as an active `Coding` child succeeds.
   - After the first `Coding` child settles (completes/fails/cancels), spawning a second `Coding` child in the same workdir succeeds.
   - `ipc_error_code` maps `CodingWorkdirInUse` to `IpcErrorCode::Validation` and `ipc_error_message` returns the actionable message.

## Verification

- Run targeted crate tests (`just test-crate yi-agent-tools`, `just test-crate yi-agent-core`, `just test-crate yi-agent-subagent`, `just test-crate yi-agent-store`).
- Run `cargo fmt --all` and `just ci` in `yi-agent-rs/` before merging.
