# Reduce Uncertain Merge States & Desktop Online Recovery Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate routine restart-induced `uncertain` merge states via objective target-repo git cleanliness checks, and provide end-to-end online recovery from daemon, CLI, app-server RPC, and Desktop UI.

**Architecture:** Add a read-only `is_target_git_clean` check in `yi-agent-kanban-runner::merge` and wire it into `Accepted` (`!fact.alive`) and startup `Pending` settlement paths so settled cards with clean main repos auto-release instead of turning `Uncertain`. Extend `MergeAttemptRecord` with a backward-compatible `reason` field, add `BoardService::merge_recover` + `dispatch` + `kanban/mergeRecover` RPC + CLI online-first recovery, and render a top-of-board recovery banner in `ProjectKanban.tsx` while hiding the misleading `合并中` badge on `uncertain` attempts.

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-kanban-ipc`, `yi-agent-app-server`), TypeScript/React/Vitest (`desktop/`), `cargo nextest` / `just ci`, `npm test` / `npm run build`.

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-11-28-kanban-merge-uncertain-ux-design.md`.
- Keep `merge.attempt.json` at `ATTEMPT_VERSION = 1`; new `reason` field MUST use `#[serde(default, skip_serializing_if = "Option::is_none")]`.
- Never auto-release when the card is still `Running` or when the main repo has any in-progress git marker (`index.lock`, `MERGE_HEAD`, `REBASE_HEAD`, `rebase-merge`, `rebase-apply`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`) or git probe fails.
- Online recovery (`merge_recover`) MUST reject `Pending` / `Accepted` records, mismatched `card_id` / `action_id`, dirty git markers, and `Running` cards without `target_state` (`done` | `needs_you`).
- Corrupt `merge.attempt.json` or orphan `merge.lock.holder` remain strictly blocked; never auto-delete them.
- All code changes happen inside a dedicated worktree branch; run `cargo fmt --all` and `just ci` (plus `desktop` `npm test` + `npm run build`) before merging.
- Sync `docs/project-management/` progress file(s) and `docs/project-management/README.md` in the same branch before finishing.

---

### Task 1: Target Repo Git Cleanliness Check & `MergeAttemptRecord` Reason / Startup Pending Variant

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`

**Interfaces:**
- Produces in `crate::merge`:
  - `pub enum TargetGitState { Clean, InProgress(Vec<&'static str>) }`
  - `pub fn check_target_git_clean(project_root: &Path) -> Result<TargetGitState, String>`
- Produces in `crate::merge_attempt`:
  - `MergeAttemptRecord.reason: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`)
  - `StartupCheck::Pending(MergeAttemptRecord)` (alongside `Clear`, `Adopted(MergeAttemptRecord)`, `Blocked(String)`)

- [ ] **Step 1: Write failing unit tests for `check_target_git_clean` in `merge.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge.rs` inside `#[cfg(test)] mod tests`:

```rust
#[test]
fn target_git_clean_reports_clean_in_progress_markers_and_non_git_error() {
    let dir = tempfile::tempdir().unwrap();
    // Non-git directory must return Err (conservatively unsafe).
    assert!(check_target_git_clean(dir.path()).is_err());

    // Initialize a real git repo.
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        check_target_git_clean(dir.path()).unwrap(),
        TargetGitState::Clean
    );

    let git_dir = dir.path().join(".git");
    for marker in [
        "index.lock",
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ] {
        let path = git_dir.join(marker);
        std::fs::write(&path, b"marker").unwrap();
        assert_eq!(
            check_target_git_clean(dir.path()).unwrap(),
            TargetGitState::InProgress(vec![marker]),
            "marker {marker} must be detected"
        );
        std::fs::remove_file(&path).unwrap();
    }
    for dir_marker in ["rebase-merge", "rebase-apply"] {
        let path = git_dir.join(dir_marker);
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            check_target_git_clean(dir.path()).unwrap(),
            TargetGitState::InProgress(vec![dir_marker]),
            "dir marker {dir_marker} must be detected"
        );
        std::fs::remove_dir(&path).unwrap();
    }
    assert_eq!(
        check_target_git_clean(dir.path()).unwrap(),
        TargetGitState::Clean
    );
}
```

- [ ] **Step 2: Write failing tests in `merge_attempt.rs` for backward-compatible `reason` and `StartupCheck::Pending`**

Update/add tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`:

```rust
#[test]
fn v1_record_without_reason_deserializes_with_none() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_v1 = serde_json::json!({
        "version": ATTEMPT_VERSION,
        "action_id": "action-1",
        "card_id": "card-1",
        "thread_id": "thread-1",
        "expected_workdir": "/tmp/project/card-1",
        "phase": "uncertain",
        "merge_queued_at": null
    });
    std::fs::write(
        dir.path().join(ATTEMPT_FILE),
        serde_json::to_vec(&legacy_v1).unwrap(),
    )
    .unwrap();
    let loaded = read(dir.path()).unwrap().unwrap();
    assert_eq!(loaded.reason, None);
}

#[test]
fn startup_inspection_returns_pending_record_for_service_decision() {
    let dir = tempfile::tempdir().unwrap();
    let saved = record(MergePhase::Pending);
    save(dir.path(), &saved).unwrap();
    let outcome = inspect_on_startup(dir.path()).unwrap();
    assert_eq!(outcome, StartupCheck::Pending(saved));
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(target_git_clean_reports_clean|v1_record_without_reason|startup_inspection_returns_pending)'
```
Expected: FAIL (missing `check_target_git_clean`, `reason`, `StartupCheck::Pending`).

- [ ] **Step 4: Implement `check_target_git_clean` in `merge.rs` and update `merge_attempt.rs`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge.rs`:

```rust
/// 主仓库是否正在执行 git 写入或停在未完成事务（merge/rebase/cherry-pick/revert）里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetGitState {
    Clean,
    InProgress(Vec<&'static str>),
}

const IN_PROGRESS_GIT_MARKERS: [&str; 7] = [
    "index.lock",
    "MERGE_HEAD",
    "REBASE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// 只读检查主仓库 `.git` 目录是否存在进行中的事务标记。
/// 探测失败一律返回 `Err`，调用方必须保守视为不安全。
pub fn check_target_git_clean(project_root: &Path) -> Result<TargetGitState, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--git-dir"])
        .output()
        .map_err(|error| format!("failed to probe git dir in {}: {error}", project_root.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "git rev-parse --git-dir failed in {}: {stderr}",
            project_root.display()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Err(format!(
            "git rev-parse --git-dir returned empty output in {}",
            project_root.display()
        ));
    }
    let git_dir = {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            project_root.join(path)
        }
    };
    let found: Vec<&'static str> = IN_PROGRESS_GIT_MARKERS
        .into_iter()
        .filter(|marker| git_dir.join(marker).exists())
        .collect();
    if found.is_empty() {
        Ok(TargetGitState::Clean)
    } else {
        Ok(TargetGitState::InProgress(found))
    }
}
```

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`:
- Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub reason: Option<String>` to `MergeAttemptRecord`.
- Add `Pending(MergeAttemptRecord)` to `StartupCheck` (derive `PartialEq, Eq` if not already).
- In `inspect_on_startup`: when `record.phase == MergePhase::Pending`, return `Ok(StartupCheck::Pending(record))` without rewriting disk yet (so `BoardService::recover_merge_attempt_on_startup` can check `board.json` + `check_target_git_clean`).
- Update all `MergeAttemptRecord { .. }` literals in `merge_attempt.rs` and `service.rs` to initialize `reason: None` (or `..record`).

- [ ] **Step 5: Run crate tests and commit**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(target_git_clean_reports_clean|v1_record_without_reason|startup_inspection_returns_pending)'
```
Expected: PASS.

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/merge.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs
git commit -m "feat(kanban): add target git cleanliness probe and attempt reason field"
```

---

### Task 2: Auto-Settle Restarted `Accepted` (`!alive`) and Startup `Pending` + Populate `reason`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`

**Interfaces:**
- Consumes: `crate::merge::check_target_git_clean`, `crate::merge::TargetGitState`, `crate::merge_attempt::StartupCheck::Pending`, `MergeAttemptRecord.reason`
- Produces:
  - `BoardService::release_gate_when_the_merge_is_over` auto-releases `Accepted + !pending + tick_seq > accepted + finished + !fact.alive` when `check_target_git_clean(&self.project_root) == Ok(TargetGitState::Clean)`; otherwise saves `Uncertain` with descriptive `reason`.
  - `BoardService::recover_merge_attempt_on_startup` auto-clears `StartupCheck::Pending` when card is in `is_merge_settled_state` and `check_target_git_clean(&self.project_root) == Ok(TargetGitState::Clean)`; otherwise saves `Uncertain` with descriptive `reason`.
  - `BoardService::list()` sets `merging: true` only when `merge_attempt` is `Pending | Accepted` (or legacy orphan holder with no attempt record), NOT `Uncertain`; includes `"reason": record.reason` in `merge_attempt`.

- [ ] **Step 1: Write failing tests in `service.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:
1. `accepted_merge_with_unloaded_session_and_clean_repo_auto_releases_and_promotes_next`:
   - Real git repo (`project_with_worktree`), card-1 `Done` with matching `thread_id` & `workdir`, `Accepted` attempt + holder, card-2 `MergeQueued`.
   - Call `recover_merge_attempt_on_startup()` then `driver_step` with `ThreadFacts { alive: false, idle: false }`.
   - Assert `merge.attempt.json` is gone, holder is cleared, and next tick / same tick promotes card-2.
2. `accepted_merge_with_unloaded_session_and_merge_head_turns_uncertain_with_reason`:
   - Same setup, but write `.git/MERGE_HEAD` in `project_root`.
   - Call `driver_step` with `alive: false, idle: false`.
   - Assert `merge.attempt.json` becomes `MergePhase::Uncertain` with `reason.as_deref()` mentioning `MERGE_HEAD`, and `list()` shows `merging == false` for card-1 while top-level `merge_attempt.phase == "uncertain"` and `merge_attempt.reason` is populated.
3. `startup_pending_with_settled_card_and_clean_repo_auto_clears`:
   - Real git repo, card-1 `Done`, `Pending` attempt + holder on disk.
   - Call `recover_merge_attempt_on_startup()` → `Ok(None)`, attempt & holder cleared.
4. `startup_pending_with_running_card_or_index_lock_turns_uncertain_with_reason`:
   - Case A: card-1 still `Running` → `Uncertain` with `reason`.
   - Case B: card-1 `Done` + `.git/index.lock` → `Uncertain` with `reason` mentioning `index.lock`.

- [ ] **Step 2: Run new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(accepted_merge_with_unloaded_session|startup_pending_with_)'
```
Expected: FAIL.

- [ ] **Step 3: Implement auto-settlement, `reason` persistence, and `list()` `merging` fix in `service.rs`**

Key changes in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:
- Update `mark_merge_uncertain` to write `reason: Some(reason.to_string())`.
- In `release_gate_when_the_merge_is_over`:
  - Extract helper `release_settled_merge_gate(&self, record: &MergeAttemptRecord)` for the CAS delete + memory/holder/detail cleanup so both `can_release_merge` (`alive && idle`) and the `!fact.alive && clean_git` branch share one exact release sequence.
  - When `record.phase == MergePhase::Accepted && !pending && accepted_on_tick.is_some_and(|a| tick_seq > a) && finished && fact.is_some_and(|f| !f.alive)`:
    - Match `crate::merge::check_target_git_clean(&self.project_root)`:
      - `Ok(crate::merge::TargetGitState::Clean)` → call `self.release_settled_merge_gate(&record)`.
      - `Ok(crate::merge::TargetGitState::InProgress(markers))` → save `Uncertain` with `reason: Some(format!("merge session unloaded while main repo still has in-progress git state: {}", markers.join(", ")))`.
      - `Err(error)` → save `Uncertain` with `reason: Some(format!("merge session unloaded and git state check failed: {error}"))`.
- In `recover_merge_attempt_on_startup`:
  - Handle `StartupCheck::Pending(record)`:
    - Check `persist::load_board_strict(&self.state_dir.join("board.json"))`: if card exists and `Self::is_merge_settled_state(card.state)` and `check_target_git_clean(&self.project_root) == Ok(TargetGitState::Clean)`:
      - `clear_if_matches(&self.state_dir, &record.card_id, &record.action_id)?`; `merge_lock::clear_holder(&self.state_dir)`; return `Ok(None)`.
    - Otherwise save `Uncertain` with a clear `reason` explaining why (`card still running` / `card missing` / `git markers` / `git check failed`) and return `Ok(Some(reason))`.
  - In `Busy` / `Err` branches of `Adopted(record)`, also populate `uncertain.reason = Some(reason.clone())`.
- In `list()`:
  - Keep parsed `attempt_record: Option<MergeAttemptRecord>` before serializing `merge_attempt` JSON (include `"reason": record.reason`).
  - Compute card's `"merging"` as:
    ```rust
    let merging = match &attempt_record {
        Some(record) => {
            matches!(
                record.phase,
                crate::merge_attempt::MergePhase::Pending
                    | crate::merge_attempt::MergePhase::Accepted
            ) && record.card_id == card.id.0
        }
        None => holder
            .as_ref()
            .is_some_and(|holder| holder.card_id == card.id.0),
    };
    ```
- Update any existing unit test in `service.rs` that asserted `Accepted + Done + alive=false` turns `Uncertain` on a non-git tempdir (note: non-git tempdir fails `check_target_git_clean` with `Err`, so it STILL turns `Uncertain`! Verify existing tests pass without weakening them).

- [ ] **Step 4: Run full `yi-agent-kanban-runner` tests and commit**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner
```
Expected: PASS.

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban): auto-settle restarted merges on clean repo and fix uncertain merging badge"
```

---

### Task 3: Online Recovery (`BoardService::merge_recover`, `dispatch`, CLI Online-First)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs`

**Interfaces:**
- Produces in `BoardService`:
  - `pub struct MergeRecoverOutcome { pub card_id: String, pub action_id: String, pub card_state: Option<CardState> }`
  - `pub fn merge_recover(&self, card_id: &str, action_id: &str, target_state: Option<CardState>) -> Result<MergeRecoverOutcome, String>`
- Produces in `dispatch`:
  - Method `"merge_recover"` (and `"board/mergeRecover"` alias if declared, plus listed in `is_write`), params `{ "card_id": String, "action_id": String, "target_state"?: "done" | "needs_you" }`, returns `{ "status": "recovered", "card_id": ..., "action_id": ..., "card_state": ... }`.
- Produces in `main.rs` CLI:
  - `superpowers-kanban merge-finish <card-id> --recover --attempt <action-id> --ack-stopped [--state done|needs_you] [--state-dir <d>]`
  - Tries live daemon query socket (`yi_agent_kanban_ipc::server::socket_path(state_dir)`) first; falls back to `merge_attempt::recover_offline` only when socket connect fails (`NotFound` / `ConnectionRefused`).

- [ ] **Step 1: Write failing tests for `merge_recover` in `service.rs`, `dispatch.rs`, and `main.rs`**

In `service.rs`:
- `merge_recover_clears_uncertain_for_settled_card_and_releases_gate`
- `merge_recover_rejects_running_card_without_target_state_and_updates_when_provided`
- `merge_recover_rejects_accepted_pending_mismatched_action_and_dirty_git`

In `dispatch.rs`:
- `dispatch_merge_recover_validates_params_and_recovers_uncertain_attempt`

In `main.rs`:
- Test CLI parsing of `--state done` / `--state needs_you` alongside `--recover --attempt <id> --ack-stopped`, and test online recovery via a live `UnixListener` mock query server + fallback to offline when no socket is listening.

- [ ] **Step 2: Run new tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(merge_recover|recover_cli)'
```
Expected: FAIL.

- [ ] **Step 3: Implement `BoardService::merge_recover`, `dispatch` arm, and CLI online-first recovery**

In `service.rs`:
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRecoverOutcome {
    pub card_id: String,
    pub action_id: String,
    pub card_state: Option<CardState>,
}

pub fn merge_recover(
    &self,
    card_id: &str,
    action_id: &str,
    target_state: Option<CardState>,
) -> Result<MergeRecoverOutcome, String> {
    if let Some(state) = target_state
        && !matches!(state, CardState::Done | CardState::NeedsYou)
    {
        return Err(format!(
            "merge_recover only allows target_state `done` or `needs_you`, got {state:?}"
        ));
    }
    match crate::merge::check_target_git_clean(&self.project_root)? {
        crate::merge::TargetGitState::Clean => {}
        crate::merge::TargetGitState::InProgress(markers) => {
            return Err(format!(
                "main repository still has in-progress git state ({}); finish or abort git first",
                markers.join(", ")
            ));
        }
    }
    let id = CardId::new(card_id);
    let final_state = persist::with_board(&self.state_dir, |board| {
        let Some(current) = crate::merge_attempt::read(&self.state_dir)? else {
            return Err("there is no merge attempt record to recover".to_string());
        };
        if current.phase != crate::merge_attempt::MergePhase::Uncertain {
            return Err(format!(
                "merge attempt {} is {:?}, not uncertain; cannot force-recover an active merge",
                current.action_id, current.phase
            ));
        }
        if current.card_id != card_id {
            return Err(format!(
                "the merge attempt on record belongs to {}, not {card_id}",
                current.card_id
            ));
        }
        if current.action_id != action_id {
            return Err(format!(
                "the merge attempt on record is {}, not {action_id}",
                current.action_id
            ));
        }
        let next_state = match board.get(&id).map(|card| card.state) {
            Some(CardState::Running) => {
                let target = target_state.ok_or_else(|| {
                    format!(
                        "{card_id} is still running; choose `done` or `needs_you` to recover"
                    )
                })?;
                board
                    .transition(&id, target)
                    .map_err(|error| error.to_string())?;
                if target.is_terminal() {
                    board
                        .set_detail(&id, None)
                        .map_err(|error| error.to_string())?;
                }
                Some(target)
            }
            Some(existing) => {
                if let Some(target) = target_state
                    && existing.is_terminal()
                    && existing != target
                {
                    return Err(format!(
                        "card {card_id} is already terminal ({existing:?}) and cannot change to {target:?}"
                    ));
                }
                Some(existing)
            }
            None => None,
        };
        crate::merge_attempt::clear_if_matches(&self.state_dir, card_id, action_id)?;
        Ok(next_state)
    })?;
    {
        let mut inner = self.lock();
        inner.merge_gate = None;
        inner.merge_accepted_on_tick = None;
        inner.leases.retain(|lease_id, _| lease_id != &id);
    }
    crate::merge_lock::clear_holder(&self.state_dir);
    Ok(MergeRecoverOutcome {
        card_id: card_id.to_string(),
        action_id: action_id.to_string(),
        card_state: final_state,
    })
}
```

In `dispatch.rs`:
- Add `"merge_recover"` to `is_write`.
- Add `"merge_recover"` arm in `dispatch_in`: parse `card_id` (non-empty), `action_id` (non-empty), optional `target_state` (`"done"` → `CardState::Done`, `"needs_you"` → `CardState::NeedsYou`, anything else → error), call `service.merge_recover(...)`, return `json!({ "status": "recovered", "card_id": outcome.card_id, "action_id": outcome.action_id, "card_state": outcome.card_state })`.

In `main.rs`:
- Allow optional `--state <done|needs_you>` with `merge-finish --recover`.
- Add small helper `query_live_daemon(state_dir, method, params) -> Option<Result<Value, String>>` that connects to `yi_agent_kanban_ipc::server::socket_path(state_dir)` (returning `None` only on `NotFound` / `ConnectionRefused`), sends one `{"type":"plugin.query","method":...,"params":...}\n` line, reads one reply line, and parses `plugin.result` / `plugin.error`.
- In `Subcommand::MergeFinish { recover: Some(...), .. }`: require `ack_stopped == true` first; try `query_live_daemon(state_dir, "merge_recover", ...)` → if `Some(res)` format and return; if `None` (daemon not running) fall back to `merge_attempt::recover_offline` (if `--state` was given while offline, either reject with guidance or transition inside offline recovery — keep it simple: if `target_state.is_some()` offline, instruct to run `state` first or handle cleanly).

- [ ] **Step 4: Run tests and commit**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner
```
Expected: PASS.

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/main.rs
git commit -m "feat(kanban): add online merge_recover service, dispatch, and CLI online-first recovery"
```

---

### Task 4: App-Server RPC `kanban/mergeRecover`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Consumes: plugin query method `"merge_recover"` with `{ card_id, action_id, target_state? }`
- Produces: JSON-RPC method `"kanban/mergeRecover"` (Control scope), params `{ project: string, cardId: string, actionId: string, targetState?: "done" | "needs_you" }`.

- [ ] **Step 1: Write failing RPC tests in `server/tests/kanban.rs` and `server/tests/thread_index.rs`**

- Add `("kanban/mergeRecover", Domain::Kanban)` in `server/tests/thread_index.rs`.
- In `server/tests/kanban.rs`, add tests verifying:
  - Missing `project` / `cardId` / `actionId` or invalid `targetState` returns invalid params.
  - Unknown project returns invalid params.
  - Valid `kanban/mergeRecover` (with and without `targetState`) forwards `merge_recover` with `{ card_id, action_id, target_state? }` to the project's `FakeBoard` Unix socket and returns the plugin's JSON reply.

- [ ] **Step 2: Run tests to verify they fail**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(merge_recover|thread_index)'
```
Expected: FAIL.

- [ ] **Step 3: Implement `"kanban/mergeRecover"` in `rpc/kanban.rs`**

Add `parse_merge_recover_params(params: &Value) -> Result<(String, String, String, Option<String>), String>` validating non-empty trimmed `project`, `cardId`, `actionId`, and optional `targetState` (`"done"` | `"needs_you"`).
Add `"kanban/mergeRecover"` match arm in `rpc/kanban.rs` following the exact `Scope::Control` + known workspace + `spawn_blocking` `query_project_command(..., "merge_recover", &forwarded, BOARD_TIMEOUT)` pattern used by `"kanban/mergeRequest"`.

- [ ] **Step 4: Run `yi-agent-app-server` kanban tests and commit**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(kanban)'
```
Expected: PASS.

Commit:
```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs
git commit -m "feat(app-server): expose kanban/mergeRecover RPC"
```

---

### Task 5: Desktop UI Recovery Banner & `kanbanColumns` Parsing

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/kanbanColumns.test.ts`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `kanban/board` top-level `merge_attempt` (`{ action_id, card_id, thread_id?, phase, reason? }`) & `merge_blocked_reason`, plus RPC `"kanban/mergeRecover"` with `{ project, cardId, actionId, targetState? }`.
- Produces:
  - `KanbanMergeBlock` discriminated union (`kind: "uncertain"` | `kind: "corrupt"`) and `parseMergeBlock(board: unknown): KanbanMergeBlock | null` in `kanbanColumns.ts`.
  - Top-of-board 「合并待确认」 banner in `ProjectKanban.tsx` with one-click recovery buttons and error surfacing.

- [ ] **Step 1: Write failing tests in `kanbanColumns.test.ts` and `ProjectKanban.test.tsx`**

In `desktop/src/lib/kanbanColumns.test.ts`:
- `parseMergeBlock` returns `null` when `merge_attempt` is `null` or `phase` is `"accepted"`/`"pending"`.
- Returns `{ kind: "uncertain", cardId, actionId, threadId, reason }` when `merge_attempt.phase === "uncertain"`.
- Returns `{ kind: "corrupt", reason }` when `merge_blocked_reason` is a non-empty string.

In `desktop/src/components/ProjectKanban.test.tsx`:
1. When `merge_attempt.phase === "uncertain"` and the card is `done` (`merging: false`):
   - Card does NOT render `合并中`.
   - Top banner renders `合并待确认`, card title, `reason`, `打开会话` (when `thread_id` & `onOpenThread` present), and `确认并解锁`.
   - Other `awaiting_merge` cards show `加入合并队列` (because `mergeBusy` is true).
   - Clicking `确认并解锁` calls `call("kanban/mergeRecover", { project: "/proj/a", cardId: "c1", actionId: "act-1" })` and triggers a board refresh.
2. When `merge_attempt.phase === "uncertain"` and the card is `running`:
   - Banner renders `标为已完成并解锁` and `转为待处理并解锁`.
   - Clicking `标为已完成并解锁` calls `kanban/mergeRecover` with `targetState: "done"`.
   - Clicking `转为待处理并解锁` calls `kanban/mergeRecover` with `targetState: "needs_you"`.
3. When `kanban/mergeRecover` rejects (e.g. `MERGE_HEAD` present):
   - Error message is displayed in the alert strip (`role="alert"`).
4. When `merge_blocked_reason` is present (`corrupt`):
   - Banner renders `合并状态异常` and the reason, without any unlock button.

- [ ] **Step 2: Run Vitest to verify tests fail**

Run:
```bash
cd desktop && npx vitest run src/lib/kanbanColumns.test.ts src/components/ProjectKanban.test.tsx
```
Expected: FAIL.

- [ ] **Step 3: Implement `parseMergeBlock` in `kanbanColumns.ts` and banner/handler in `ProjectKanban.tsx`**

- In `desktop/src/lib/kanbanColumns.ts`, define `KanbanMergeBlock` and `parseMergeBlock(board: unknown)`.
- In `desktop/src/components/ProjectKanban.tsx`:
  - Compute `const mergeBlock = useMemo(() => parseMergeBlock(displayBoard), [displayBoard]);`.
  - Include `mergeBlock !== null` in `mergeBusy`.
  - Add `recovering` boolean state (cleared on `project` / `enabled` change) and `handleMergeRecover(targetState?: "done" | "needs_you")` calling `call("kanban/mergeRecover", ...)` with `projectRef` staleness guard, setting `actionError` on failure and calling `refresh()` on both success and failure.
  - Render the 「合并待确认」 / 「合并状态异常」 banner above the 4-column grid when `mergeBlock !== null`.

- [ ] **Step 4: Run Vitest + frontend build and commit**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: PASS.

Commit:
```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): show uncertain merge recovery banner and one-click unlock"
```

---

### Task 6: Project Progress Docs & Full Verification Gate

**Files:**
- Modify: `docs/project-management/` (corresponding kanban / desktop module doc(s) and `docs/project-management/README.md`)

- [ ] **Step 1: Update `docs/project-management/` with verifiable completion entries**

Record the new capabilities (git-clean restart auto-settlement, `merge_recover` / `kanban/mergeRecover` online recovery, and Desktop UI recovery banner) with exact `file:line` references and keep `[x]` / `[ ]` / `[-]` counts in `docs/project-management/README.md` in sync.

- [ ] **Step 2: Format and run full verification gates**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
And:
```bash
cd desktop && npm test && npm run build
```
Expected: All 23 `just ci` checks PASS and desktop tests + build PASS.

- [ ] **Step 3: Commit docs and verify clean git status**

```bash
git add docs/project-management/
git commit -m "docs(kanban): record uncertain merge reduction and UI recovery"
git status
```
