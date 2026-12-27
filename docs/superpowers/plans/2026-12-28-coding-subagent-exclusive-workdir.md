# Coding Subagent Exclusive Workdir & Delivery Diagnostics Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prevent concurrent `coding` subagents from sharing a git workdir (fail-fast at spawn admission), document the one-worktree-per-concurrent-coding-child contract in `spawn_agent` and the built-in system prompt, and separate delivery errors (`WorkerError::Delivery`) with dirty file summaries from startup errors.

**Architecture:** Four tightly scoped changes across four Rust workspace crates (`yi-agent-tools`, `yi-agent-core`, `yi-agent-subagent`, `yi-agent-store`): (1) enrich `WorktreeError::DirtyWorkdir` with a bounded porcelain summary; (2) add `WorkerError::Delivery`, switch delivery inspection to use it, and refresh `base_commit`/`branch` on serial `register_workdir` reuse; (3) update `spawn_agent` schema/description and `DEFAULT_SYSTEM_PROMPT`; (4) enforce canonical `workdir` exclusivity across all live supervisors in `RuntimeCoordinator::spawn_child_with_objective` under a dedicated async admission mutex, mapped to `IpcErrorCode::Validation`.

**Tech Stack:** Rust workspace (`yi-agent-rs/`), `thiserror`, `tokio::sync::Mutex`, `cargo nextest` / `just test-crate`, `just ci-fast` / `just ci`.

## Global Constraints

- Spec source of truth: `docs/superpowers/specs/2026-12-28-coding-subagent-exclusive-workdir-design.md`.
- Never modify or commit directly on `main`. Work inside the assigned worktree.
- Commit messages must use conventional commits (subject <= 72 chars) with NO `Co-Authored-By:` line.
- Run `cargo fmt --all` and `just ci-fast` (under `yi-agent-rs/`) before committing; run `just ci` as final verification.
- Keep `ReadOnly` subagents completely exempt from coding workdir exclusivity.
- Keep `"child worktree is dirty: {path}"` verbatim at the start of `WorktreeError::DirtyWorkdir`'s Display output so `is_dirty_delivery_error` and existing substring checks remain compatible.
- Never hold a `std::sync::MutexGuard` across `.await` points in `RuntimeCoordinator`.

---

### Task 1: Add Dirty File Summary to `WorktreeError::DirtyWorkdir`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/worktree.rs:42-105`
- Test: `yi-agent-rs/crates/yi-agent-tools/tests/subagent_worktree.rs:208-241`

**Interfaces:**
- Consumes: `WorktreeService::inspect_workdir(&self, workdir: &Path, base: &str) -> Result<WorkdirDelivery, WorktreeError>`
- Produces: `WorktreeError::DirtyWorkdir { path: PathBuf, dirty_summary: String }` displaying `"child worktree is dirty: {path}{dirty_summary}"`, and pure helper `format_dirty_summary(porcelain: &str) -> String`.

- [ ] **Step 1: Write failing tests in `subagent_worktree.rs`**

Append/update tests in `yi-agent-rs/crates/yi-agent-tools/tests/subagent_worktree.rs`:

```rust
#[test]
fn inspect_workdir_dirty_error_lists_uncommitted_files_and_truncates_after_five() {
    let (repo, before) = repository();
    let service = WorktreeService::new();
    std::fs::write(repo.path().join("delivery.txt"), "ready\n").unwrap();
    git(repo.path(), &["add", "delivery.txt"]);
    git(repo.path(), &["commit", "-m", "delivery"]);

    // 7 untracked files -> first 5 listed + "(+2 more)"
    for idx in 1..=7 {
        std::fs::write(repo.path().join(format!("extra_{idx}.txt")), "dirty\n").unwrap();
    }
    let dirty = service.inspect_workdir(repo.path(), &before).unwrap_err();
    let message = dirty.to_string();
    assert!(
        message.contains("child worktree is dirty"),
        "must keep stable prefix: {message}"
    );
    assert!(
        message.contains("uncommitted:"),
        "must include uncommitted file summary: {message}"
    );
    assert!(
        message.contains("extra_1.txt") && message.contains("extra_5.txt"),
        "must list first 5 dirty entries: {message}"
    );
    assert!(
        message.contains("(+2 more)"),
        "must summarize remaining dirty entries: {message}"
    );
}
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(inspect_workdir_dirty_error_lists_uncommitted_files_and_truncates_after_five)'
```
Expected: FAIL because `message` does not contain `"uncommitted:"`.

- [ ] **Step 3: Implement `DirtyWorkdir { path, dirty_summary }` and `format_dirty_summary`**

In `yi-agent-rs/crates/yi-agent-tools/src/worktree.rs`:

Update `WorktreeError::DirtyWorkdir`:
```rust
    #[error("child worktree is dirty: {path}{dirty_summary}")]
    DirtyWorkdir {
        path: PathBuf,
        dirty_summary: String,
    },
```

Update `inspect_workdir`:
```rust
        let head_commit = git(workdir, &["rev-parse", "HEAD"])?.trim().to_owned();
        let porcelain = git(workdir, &["status", "--porcelain"])?;
        if !porcelain.trim().is_empty() {
            return Err(WorktreeError::DirtyWorkdir {
                path: workdir.to_path_buf(),
                dirty_summary: format_dirty_summary(&porcelain),
            });
        }
```

Add `format_dirty_summary` helper in `worktree.rs`:
```rust
const MAX_DIRTY_SUMMARY_ENTRIES: usize = 5;

fn format_dirty_summary(porcelain: &str) -> String {
    let entries: Vec<&str> = porcelain
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .collect();
    if entries.is_empty() {
        return String::new();
    }
    let shown: Vec<&str> = entries
        .iter()
        .take(MAX_DIRTY_SUMMARY_ENTRIES)
        .copied()
        .collect();
    let remaining = entries.len().saturating_sub(MAX_DIRTY_SUMMARY_ENTRIES);
    if remaining > 0 {
        format!("; uncommitted: {} (+{remaining} more)", shown.join(", "))
    } else {
        format!("; uncommitted: {}", shown.join(", "))
    }
}
```

- [ ] **Step 4: Run `yi-agent-tools` tests to verify GREEN**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-tools
```
Expected: All tests in `yi-agent-tools` PASS.

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/worktree.rs yi-agent-rs/crates/yi-agent-tools/tests/subagent_worktree.rs
git commit -m "fix(tools): include dirty file summary in WorktreeError::DirtyWorkdir"
```

---

### Task 2: Separate `WorkerError::Delivery` and Refresh Serial `register_workdir`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs:759-764,828-835`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:672-763`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` (unit tests alongside `register_workdir_*` tests)

**Interfaces:**
- Consumes: `WorktreeError::DirtyWorkdir` from Task 1.
- Produces:
  - `yi_agent_core::subagent::worker::WorkerError::Delivery(String)` with Display `"worker delivery failed: {0}"`.
  - `DaemonWorkspaceService::inspect_delivery` returning `WorkerError::Delivery(...)` on git inspection errors.
  - `DaemonWorkspaceService::register_workdir` always refreshing `base_commit`, `branch`, and `lease_id` against current `HEAD`.

- [ ] **Step 1: Write failing tests in `yi-agent-subagent/src/lib.rs`**

Add two unit tests next to `register_workdir_reports_an_empty_repository_as_missing_a_commit` in `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`:

```rust
    #[test]
    fn inspect_delivery_reports_delivery_error_not_startup_error_when_dirty() {
        let directory = TempDir::new().unwrap();
        let repository = directory.path().join("repo");
        std::fs::create_dir(&repository).unwrap();
        initialize_git_repository(&repository);
        let service = DaemonWorkspaceService::new(repository.clone());
        let workspace = service.register_workdir(&repository).unwrap();

        std::fs::write(repository.join("uncommitted.txt"), "dirty\n").unwrap();
        let error = service.inspect_delivery(&workspace).unwrap_err();
        let rendered = error.to_string();
        assert!(
            matches!(error, WorkerError::Delivery(_)),
            "expected WorkerError::Delivery, got {error:?}"
        );
        assert!(
            rendered.starts_with("worker delivery failed: "),
            "must not say worker startup failed: {rendered}"
        );
        assert!(
            is_dirty_delivery_error(&error),
            "retry matcher must still recognize dirty delivery: {rendered}"
        );
        assert!(
            rendered.contains("uncommitted.txt"),
            "dirty summary must reach the worker error: {rendered}"
        );
    }

    #[test]
    fn register_workdir_refreshes_base_commit_for_serial_reuse() {
        let directory = TempDir::new().unwrap();
        let repository = directory.path().join("repo");
        std::fs::create_dir(&repository).unwrap();
        initialize_git_repository(&repository);
        let service = DaemonWorkspaceService::new(repository.clone());
        let first = service.register_workdir(&repository).unwrap();

        std::fs::write(repository.join("step1.txt"), "done\n").unwrap();
        assert!(std::process::Command::new("git")
            .args(["add", "step1.txt"])
            .current_dir(&repository)
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .args(["commit", "-q", "-m", "first child commit"])
            .current_dir(&repository)
            .status()
            .unwrap()
            .success());

        let second = service.register_workdir(&repository).unwrap();
        assert_ne!(
            second.base_commit, first.base_commit,
            "serial reuse must record the new HEAD as base_commit"
        );
        assert_ne!(
            second.lease_id, first.lease_id,
            "serial reuse must mint a fresh lease id"
        );
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-subagent -E 'test(inspect_delivery_reports_delivery_error_not_startup_error_when_dirty|register_workdir_refreshes_base_commit_for_serial_reuse)'
```
Expected: Compile/test FAIL (`WorkerError::Delivery` does not exist yet; `register_workdir` returns stale cached `base_commit`).

- [ ] **Step 3: Implement `WorkerError::Delivery`, update `inspect_delivery_report`, and refresh `register_workdir`**

In `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`:
```rust
#[derive(Debug, Error)]
pub enum WorkerError {
    #[error("worker startup failed: {0}")]
    Startup(String),
    #[error("worker delivery failed: {0}")]
    Delivery(String),
}
```
And in `WorkerWorkspaceService::inspect_delivery`:
```rust
    fn inspect_delivery(
        &self,
        _workspace: &WorkerWorkspace,
    ) -> Result<DeliveryReport, WorkerError> {
        Err(WorkerError::Delivery(
            "workspace service cannot inspect deliveries".into(),
        ))
    }
```

In `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`:
1. In `DaemonWorkspaceService::register_workdir`: remove the early `if let Some(existing) = self.prepared.lock()...get(&canonical) { return Ok(existing); }` short-circuit so that `workspace` is always freshly constructed with the current `head`, `current_git_branch(&canonical)`, and a fresh `WorkspaceLeaseId::new()`, then stored into `self.prepared.insert(canonical, workspace.clone())`.
2. In `DaemonWorkspaceService::inspect_delivery_report`:
```rust
        let delivery = self
            .service
            .inspect_workdir(&workspace.path, &workspace.base_commit)
            .map_err(|error| WorkerError::Delivery(format!("Git workspace error: {error}")))?;
```

- [ ] **Step 4: Run `yi-agent-core` and `yi-agent-subagent` tests to verify GREEN**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-core && just test-crate yi-agent-subagent
```
Expected: All tests in both crates PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "fix(subagent): separate WorkerError::Delivery and refresh serial workdir base"
```

---

### Task 3: Document Exclusive Worktree Rule in `spawn_agent` Schema & System Prompt

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs:623-665`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs:30-32`
- Test: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs:1635-1675`

**Interfaces:**
- Consumes: none.
- Produces: updated `spawn_agent_description()`, `spawn_agent_schema()`, and `DEFAULT_SYSTEM_PROMPT`.

- [ ] **Step 1: Update `spawn_agent_schema_pins_the_wire_contract` with assertions for the exclusivity rule**

In `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs` inside `spawn_agent_schema_pins_the_wire_contract`:
```rust
        assert!(
            workdir.contains("own") && workdir.contains("concurrent"),
            "workdir description must tell the model each concurrent coding child needs its own worktree: {workdir}"
        );
```

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-subagent -E 'test(spawn_agent_schema_pins_the_wire_contract)'
```
Expected: FAIL because `workdir` description does not yet mention concurrent exclusivity.

- [ ] **Step 3: Update `delegation_tools.rs` and `system_prompt.rs`**

In `yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs`:
- Update `spawn_agent_description()` to state:
  `"Create an asynchronously scheduled direct child agent. A 'coding' child needs its own dedicated git worktree with at least one commit (never share one workdir across concurrent coding children); when the spawn is refused with 'coding_requires_git', ask the user whether to create one there, and do not retry a coding spawn in this session once they decline. The task tree is only two levels deep (root -> child -> leaf): an agent that is already a leaf cannot spawn, so do that work yourself instead. Pass an optional `role` ('explore', 'plan', 'coding', 'review', 'chore') to run the child on that role's configured model; omit it for a general child."`
- Update `properties.workdir.description` in `spawn_agent_schema()` to:
  `"Directory the child works in. Required for 'coding': it must be inside a git worktree that already has a commit, and each concurrent 'coding' child must have its own dedicated worktree (spawning two concurrent 'coding' children in the same workdir is rejected; create separate worktrees with `git worktree add <path> -b <branch>` or wait for the active coding child to finish before reusing a workdir). Create it yourself with `git worktree add <path> -b <branch>` first, or after the user agrees to initialize the project with `git init` plus an initial commit. Omit it for 'read_only': a read-only child runs in your own position and works in non-git directories."`

In `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` under `Subagent integration:`:
```text
Subagent integration:
- A delegated child inherits this conversation by default (fork: false for a clean slate) and runs in workdir. For isolated changes create a separate git worktree per concurrent coding child (`git worktree add <path> -b <branch>`), then integrate delivered commits yourself (`git merge --no-ff <commit>`, re-verify); never point two concurrent coding children at the same workdir, and remember the runtime never merges worktrees.
- A coding child needs a git worktree with at least one commit. On a coding_requires_git refusal, ask the user before initializing git (run remedy.commands with bash, then retry once); if they decline, use a read_only child or do the work yourself.
```

- [ ] **Step 4: Run tests across `yi-agent-core`, `yi-agent-subagent`, and `yi-agent`**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-core && just test-crate yi-agent-subagent
```
Expected: PASS (check if any prompt snapshot test in `yi-agent` or `yi-agent-core` asserts exact text; update if needed).

- [ ] **Step 5: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs yi-agent-rs/crates/yi-agent-subagent/src/delegation_tools.rs yi-agent-rs/crates/yi-agent-subagent/src/lib.rs
git commit -m "docs(subagent): require dedicated worktree per concurrent coding child"
```

---

### Task 4: Fail-Fast Coding Workdir Exclusivity in `RuntimeCoordinator`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs:100-140,250-300` (and `RuntimeCoordinator::open` / constructor initialization)
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs:135-360`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs:191-296,326-445`
- Test: `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`

**Interfaces:**
- Consumes: `AgentSupervisor::task_ids()`, `AgentSupervisor::task(&TaskId)`, `AgentSupervisor::workspace_mode(&TaskId)`, `AgentSupervisor::spawn_workdir(&TaskId)`, `classify_terminal(&TaskState)`.
- Produces:
  - `RuntimeCoordinatorError::CodingWorkdirInUse { workdir: PathBuf, occupying_task: TaskId }`
  - `RuntimeCoordinator::coding_workdir_admission: AsyncMutex<()>` serializing coding spawn conflict-check + supervisor/DB registration.
  - `RuntimeCoordinator::find_active_coding_workdir_occupant(&self, canonical_target: &Path) -> Option<TaskId>`
  - `ipc_error_code` -> `IpcErrorCode::Validation` and `ipc_error_message` -> `Some(error.to_string())` for `CodingWorkdirInUse`.

- [ ] **Step 1: Write failing tests in `runtime_coordinator.rs` and `ipc/error.rs`**

In `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs` inside `mod tests`:
```rust
    #[test]
    fn coding_workdir_in_use_maps_to_validation_with_actionable_message() {
        let task = yi_agent_core::subagent::task::TaskId::new();
        let error = IpcError::Runtime(RuntimeCoordinatorError::CodingWorkdirInUse {
            workdir: PathBuf::from("/tmp/shared-wt"),
            occupying_task: task.clone(),
        });
        assert_eq!(ipc_error_code(&error), IpcErrorCode::Validation);
        let message = ipc_error_message(&error)
            .expect("CodingWorkdirInUse must include a message on the wire");
        assert!(message.contains(&task.to_string()), "{message}");
        assert!(message.contains("/tmp/shared-wt"), "{message}");
        assert!(message.contains("git worktree add"), "{message}");
    }
```

In `yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs`, add tests covering:
1. `concurrent_coding_spawns_in_same_workdir_reject_the_second_without_ghost_row`:
   - Initialize a git repo with one commit in `wt_a` and another in `wt_b`.
   - Spawn `child1` (`ChildWriteMode::Coding`, `Some(wt_a.clone())`).
   - Attempt to spawn `child2` (`ChildWriteMode::Coding`, `Some(wt_a.clone())`).
   - Assert `Err(RuntimeCoordinatorError::CodingWorkdirInUse { occupying_task, .. })` with `occupying_task == child1`.
   - Assert `tasks` table contains only `root` and `child1` (no ghost row for `child2`).
   - Spawn `child_other` (`ChildWriteMode::Coding`, `Some(wt_b.clone())`) -> assert `Ok(_)`.
   - Spawn `child_ro` (`ChildWriteMode::ReadOnly`, `Some(wt_a.clone())`) -> assert `Ok(_)`.
2. `coding_workdir_can_be_reused_serially_after_first_child_settles`:
   - Spawn `child1` (`ChildWriteMode::Coding`, `Some(wt_a.clone())`), start and cancel/complete it so its state becomes settled (`TerminalKind::Settled`).
   - Spawn `child2` (`ChildWriteMode::Coding`, `Some(wt_a.clone())`) -> assert `Ok(_)`.

- [ ] **Step 2: Run new tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-store -E 'test(coding_workdir_in_use_maps_to_validation_with_actionable_message|concurrent_coding_spawns_in_same_workdir_reject_the_second_without_ghost_row|coding_workdir_can_be_reused_serially_after_first_child_settles)'
```
Expected: Compile FAIL (`CodingWorkdirInUse` does not exist yet).

- [ ] **Step 3: Implement `CodingWorkdirInUse`, admission guard, and IPC error mapping**

1. In `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`:
   - Add `CodingWorkdirInUse { workdir: PathBuf, occupying_task: TaskId }` to `RuntimeCoordinatorError`:
     ```rust
     #[error(
         "coding workdir is already in use by active task {occupying_task} at {workdir} — \
          create a separate git worktree (`git worktree add <path> -b <branch>`) for each \
          concurrent coding child, or wait for {occupying_task} to finish before reusing this directory",
         workdir = workdir.display()
     )]
     CodingWorkdirInUse {
         workdir: PathBuf,
         occupying_task: TaskId,
     },
     ```
   - Add `coding_workdir_admission: AsyncMutex<()>` field to `RuntimeCoordinator` and initialize it with `AsyncMutex::new(())` in all constructors (`open*`).

2. In `yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs`:
   - Add helper on `RuntimeCoordinator`:
     ```rust
     async fn find_active_coding_workdir_occupant(
         &self,
         canonical_target: &Path,
     ) -> Option<TaskId> {
         let supervisors: Vec<Arc<AsyncMutex<AgentSupervisor>>> = lock_unpoisoned(&self.supervisors)
             .values()
             .cloned()
             .collect();
         for supervisor_arc in supervisors {
             let supervisor = supervisor_arc.lock().await;
             for task_id in supervisor.task_ids() {
                 let Some(task) = supervisor.task(&task_id) else {
                     continue;
                 };
                 if task.parent_id.is_none() {
                     continue;
                 }
                 if supervisor.workspace_mode(&task_id) != ChildWriteMode::Coding {
                     continue;
                 }
                 if classify_terminal(task.state()) != TerminalKind::NonTerminal {
                     continue;
                 }
                 let occupant_dir = supervisor.spawn_workdir(&task_id).or_else(|| {
                     self.remembered_task_position(&task_id)
                         .map(|workspace| workspace.path)
                 });
                 let Some(occupant_dir) = occupant_dir else {
                     continue;
                 };
                 let canonical_occupant = occupant_dir
                     .canonicalize()
                     .unwrap_or(occupant_dir);
                 if canonical_occupant == canonical_target {
                     return Some(task_id);
                 }
             }
         }
         None
     }
     ```
   - In `spawn_child_with_objective`:
     - When `workspace_mode == ChildWriteMode::Coding`, acquire `let _coding_workdir_guard = if workspace_mode == ChildWriteMode::Coding { Some(self.coding_workdir_admission.lock().await) } else { None };` right before the conflict check (after `coding_git_precondition` / `observe_workdir` or before `observe_workdir` so a conflicting spawn returns `CodingWorkdirInUse` cleanly) and hold `_coding_workdir_guard` until after `create_child_task_with_attempt_and_objective` commits.
     - Specifically, when `workspace_mode == ChildWriteMode::Coding` and `let Some(target) = target.as_deref()`:
       ```rust
       let canonical_target = target
           .canonicalize()
           .unwrap_or_else(|_| target.to_path_buf());
       if let Some(occupying_task) = self
           .find_active_coding_workdir_occupant(&canonical_target)
           .await
       {
           return Err(RuntimeCoordinatorError::CodingWorkdirInUse {
               workdir: canonical_target,
               occupying_task,
           });
       }
       ```
     - Note: acquire `_coding_workdir_guard` BEFORE calling `find_active_coding_workdir_occupant`, and DO NOT hold `supervisor` lock while calling `find_active_coding_workdir_occupant` (avoid deadlock).

3. In `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs`:
   - In `ipc_error_message`:
     ```rust
     IpcError::Runtime(error @ RuntimeCoordinatorError::CodingWorkdirInUse { .. }) => {
         Some(error.to_string())
     }
     ```
   - In `ipc_error_code`:
     Add `| IpcError::Runtime(RuntimeCoordinatorError::CodingWorkdirInUse { .. })` to the `IpcErrorCode::Validation` arm alongside `CodingRequiresGit`.

- [ ] **Step 4: Run `yi-agent-store` tests to verify GREEN**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-store
```
Expected: All tests in `yi-agent-store` PASS.

- [ ] **Step 5: Format, run full CI gate, and commit Task 4**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Then commit:
```bash
git add yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs yi-agent-rs/crates/yi-agent-store/src/runtime/spawn.rs yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs yi-agent-rs/crates/yi-agent-store/tests/runtime_coordinator.rs
git commit -m "fix(store): reject concurrent coding subagents sharing one workdir"
```

---

### Final Verification

- [ ] Run `cargo fmt --all` and `just ci` under `yi-agent-rs/` and confirm all checks pass green.
- [ ] Update `docs/project-management/` if any tracked checklist item corresponds to this fix.
