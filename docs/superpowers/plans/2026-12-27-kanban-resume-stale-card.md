# Kanban Stale Card Manual Resume Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a manual "Resume and continue" button in the kanban card drawer for stale running implementation cards, backed by a `resume_stale` kanban command and `kanban/resumeStale` RPC that reuses the host's `resume_append` cold/hot session restore path.

**Architecture:** The desktop drawer triggers `kanban/resumeStale` (`Scope::Control`) through `yi-agent-app-server`, which forwards `resume_stale` to the project's `yi-agent-kanban-runner` daemon. The runner validates the card is a stale, non-merging running implementation card with a valid `thread_id` and existing `workdir`, enqueues it in an in-memory `pending_stale_resumes` queue (exposed as `resume_pending` in `list()`), dispatches a `DriverAction::ResumeAppend` on the next `driver_step` with a self-contained continuation objective, and settles failures into `needs_you` with a clear `detail` (except `busy`, which leaves the live session untouched).

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-app-server`), TypeScript/React (`desktop`, Vitest).

## Global Constraints

- Never auto-resume stale cards; resume is strictly manual and triggered only via `resume_stale` / `kanban/resumeStale`.
- Never launch a replacement session; always use `DriverAction::ResumeAppend` against the card's original `thread_id` and `workdir`.
- Do not modify `board.json` schema (`pending_stale_resumes` is in-memory only; `resume_pending` is a derived field in `list()`).
- Follow existing `kanban/mergeRequest` conventions for RPC auth (`Scope::Control`), workspace validation, error formatting, and i18n keys (`zhKanban` and `enKanban` must stay key-aligned).
- Keep all code changes in a dedicated feature worktree; verify with `cd yi-agent-rs && just ci-fast` (and `just ci` before merge) plus `cd desktop && npm test && npm run build`.

---

### Task 1: Add `stale_resume_objective` in `yi-agent-kanban-runner/src/tick.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`

**Interfaces:**
- Consumes: `shell_quote` in `tick.rs`.
- Produces: `pub fn stale_resume_objective(card_id: &str, plan_path: &str, spec_path: &str, state_dir: &Path) -> String`.

- [ ] **Step 1: Write the failing test in `tick.rs`**

Add a unit test in `mod tests` of `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`:

```rust
#[test]
fn stale_resume_objective_includes_continuation_and_explicit_state_commands() {
    let objective = stale_resume_objective(
        "card-1",
        "docs/superpowers/plans/p.md",
        "docs/superpowers/specs/s.md",
        Path::new("/repo/.yi-agent/superpowers-kanban"),
    );
    assert!(objective.contains("docs/superpowers/plans/p.md"), "{objective}");
    assert!(objective.contains("docs/superpowers/specs/s.md"), "{objective}");
    assert!(objective.contains("Never merge yourself"), "{objective}");
    assert!(
        objective.contains(
            "yi-agent kanban state 'card-1' awaiting_merge --state-dir '/repo/.yi-agent/superpowers-kanban'"
        ),
        "{objective}"
    );
    assert!(
        objective.contains(
            "yi-agent kanban state 'card-1' needs_you --detail '<reason>' --state-dir '/repo/.yi-agent/superpowers-kanban'"
        ),
        "{objective}"
    );
    assert!(
        objective.contains(
            "yi-agent kanban state 'card-1' failed --detail '<reason>' --state-dir '/repo/.yi-agent/superpowers-kanban'"
        ),
        "{objective}"
    );
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(stale_resume_objective_includes_continuation_and_explicit_state_commands)'`
Expected: FAIL with `cannot find function stale_resume_objective`.

- [ ] **Step 3: Implement `stale_resume_objective` in `tick.rs`**

Add `stale_resume_objective` right after `queued_merge_objective` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`:

```rust
/// 失联实现卡手动「恢复并继续」回合的 objective。
///
/// 明确说明这是用户手动触发的续跑：先检查当前 worktree 实际进度，不重复已完成并
/// 验证通过的工作，继续完成剩余计划并显式用 `--state-dir` 回写卡片状态。
pub fn stale_resume_objective(
    card_id: &str,
    plan_path: &str,
    spec_path: &str,
    state_dir: &Path,
) -> String {
    let card = shell_quote(card_id);
    let state = shell_quote(&state_dir.display().to_string());
    format!(
        "The user manually requested resuming this stale kanban implementation session \
         for card {card} (plan: {plan_path}, spec: {spec_path}). The previous host session \
         was unloaded or interrupted before the card finished.\n\n\
         First inspect the current worktree state (`git status`, `git log`, and existing \
         changes) to see what has already been completed and verified. Do not redo work \
         that is already committed and verified; continue executing the remaining tasks \
         in {plan_path} following {spec_path}, and run the required verification. Work \
         only in this worktree. Never merge yourself.\n\n\
         Before ending your turn, you MUST update the card state via CLI using explicit \
         card id and state directory (do not rely solely on `--self` after a cold restore):\n\
         - When implementation and verification are complete and ready for review/merge:\n  \
           `yi-agent kanban state {card} awaiting_merge --state-dir {state}`\n\
         - When you need a user decision or intervention:\n  \
           `yi-agent kanban state {card} needs_you --detail '<reason>' --state-dir {state}`\n\
         - When an environment blocker prevents progress:\n  \
           `yi-agent kanban state {card} failed --detail '<reason>' --state-dir {state}`\n\
         Do not write `done` in this implementation turn. Only this main session updates \
         card state; spawned subagents must NEVER call `yi-agent kanban state`."
    )
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(stale_resume_objective_includes_continuation_and_explicit_state_commands)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs
git commit -m "feat(kanban-runner): add stale_resume_objective prompt"
```

---

### Task 2: Add `resume_stale` queueing, scheduling, settlement, and `list()` flag in `yi-agent-kanban-runner/src/service.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`

**Interfaces:**
- Consumes: `crate::tick::stale_resume_objective`, `crate::observation::stale`, `DriverAction::ResumeAppend`, `DriverCapabilities`.
- Produces:
  - `pub enum ResumeStaleRequest { Queued, Denied(String) }`
  - `pub fn resume_stale(&self, card_id: &str) -> Result<ResumeStaleRequest, String>`
  - `list()` card field `"resume_pending": bool`

- [ ] **Step 1: Write failing tests in `service.rs`**

Add tests in `mod tests` of `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` covering:
1. `resume_stale_denies_invalid_states_and_missing_bindings` (unknown card, queued card, non-stale running card, merge card, running card without workdir on disk).
2. `resume_stale_queues_idempotently_and_exposes_resume_pending_in_list` (stale running implementation card -> `Queued`, second call -> `Queued`, `list()["cards"][0]["resume_pending"] == true`).
3. `driver_step_dispatches_resume_append_for_stale_card_and_settles_outcomes`:
   - `driver_step` with `caps(&["resume_append"])` and `budget > 0` returns `DriverAction::ResumeAppend` with the card's `thread_id`, `workdir`, `env`, and `stale_resume_objective`.
   - `ok: true` with matching `thread_id` keeps card `Running` and clears `resume_pending`.
   - `ok: false` with `error_code: "busy"` keeps card `Running`.
   - `ok: false` with `error_code: "restore_failed"` transitions card to `NeedsYou` and sets `detail`.
   - Missing `resume_append` capability transitions card to `NeedsYou` with a detail mentioning `resume_append`.

```rust
#[test]
fn resume_stale_denies_invalid_states_and_missing_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let service = service_in(dir.path());

    // Unknown card
    assert!(matches!(
        service.resume_stale("missing").unwrap(),
        ResumeStaleRequest::Denied(_)
    ));

    // Queued card
    enqueue_card(&service, "card-1");
    assert!(matches!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied(_)
    ));

    // Running but not stale (loaded)
    let workdir = dir.path().join("wt-1");
    std::fs::create_dir_all(&workdir).unwrap();
    mark_running_with_binding(&service, "card-1", "thread-1", &workdir);
    save_observation(&service, "thread-1", true);
    assert!(matches!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied(_)
    ));

    // Stale but workdir missing on disk
    save_observation(&service, "thread-1", false);
    std::fs::remove_dir_all(&workdir).unwrap();
    assert!(matches!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Denied(_)
    ));
}

#[test]
fn resume_stale_queues_idempotently_and_dispatches_resume_append() {
    let dir = tempfile::tempdir().unwrap();
    let service = service_in(dir.path());
    let workdir = dir.path().join("wt-1");
    std::fs::create_dir_all(&workdir).unwrap();
    enqueue_card(&service, "card-1");
    mark_running_with_binding(&service, "card-1", "thread-1", &workdir);
    save_observation(&service, "thread-1", false);

    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    assert_eq!(
        service.resume_stale("card-1").unwrap(),
        ResumeStaleRequest::Queued
    );
    assert_eq!(service.list()["cards"][0]["resume_pending"], true);

    let action = service
        .driver_step(&[], &[], Some(0), &caps(&["resume_append"]))
        .unwrap()
        .expect("must dispatch ResumeAppend for queued stale resume");
    let DriverAction::ResumeAppend {
        action_id,
        card_id,
        thread_id,
        workdir: dispatched_workdir,
        objective,
        env,
        ..
    } = action
    else {
        panic!("expected ResumeAppend, got {action:?}");
    };
    assert_eq!(card_id, "card-1");
    assert_eq!(thread_id, "thread-1");
    assert_eq!(dispatched_workdir, workdir);
    assert!(objective.contains("Never merge yourself"));
    assert!(env.iter().any(|(k, v)| k == "SUPERPOWERS_KANBAN_CARD" && v == "card-1"));

    // Settling ok keeps card Running and clears resume_pending
    let ok = DriverResult {
        action_id,
        ok: true,
        thread_id: Some("thread-1".to_string()),
        error_code: None,
        detail: None,
    };
    service
        .driver_step(&[facts("thread-1", true, false)], &[ok], Some(1), &caps(&["resume_append"]))
        .unwrap();
    assert_eq!(service.list()["cards"][0]["state"], "running");
    assert_eq!(service.list()["cards"][0]["resume_pending"], false);
}

#[test]
fn stale_resume_failure_transitions_to_needs_you_but_busy_keeps_running() {
    let dir = tempfile::tempdir().unwrap();
    let service = service_in(dir.path());
    let workdir = dir.path().join("wt-1");
    std::fs::create_dir_all(&workdir).unwrap();
    enqueue_card(&service, "card-1");
    mark_running_with_binding(&service, "card-1", "thread-1", &workdir);
    save_observation(&service, "thread-1", false);

    // 1) busy -> keeps Running
    assert_eq!(service.resume_stale("card-1").unwrap(), ResumeStaleRequest::Queued);
    let DriverAction::ResumeAppend { action_id, .. } = service
        .driver_step(&[], &[], Some(0), &caps(&["resume_append"]))
        .unwrap()
        .unwrap()
    else {
        panic!("expected ResumeAppend");
    };
    let busy = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error_code: Some("busy".to_string()),
        detail: Some("turn in flight".to_string()),
    };
    service
        .driver_step(&[], &[busy], Some(0), &caps(&["resume_append"]))
        .unwrap();
    assert_eq!(service.list()["cards"][0]["state"], "running");

    // 2) restore_failed -> transitions to NeedsYou with detail
    assert_eq!(service.resume_stale("card-1").unwrap(), ResumeStaleRequest::Queued);
    let DriverAction::ResumeAppend { action_id, .. } = service
        .driver_step(&[], &[], Some(0), &caps(&["resume_append"]))
        .unwrap()
        .unwrap()
    else {
        panic!("expected ResumeAppend");
    };
    let failed = DriverResult {
        action_id,
        ok: false,
        thread_id: None,
        error_code: Some("restore_failed".to_string()),
        detail: Some("corrupt transcript".to_string()),
    };
    service
        .driver_step(&[], &[failed], Some(0), &caps(&["resume_append"]))
        .unwrap();
    let card = &service.list()["cards"][0];
    assert_eq!(card["state"], "needs_you");
    assert!(card["detail"].as_str().unwrap_or("").contains("restore_failed"));
}
```

Note: Adapt helper calls (`service_in`, `enqueue_card`, `mark_running_with_binding`, `save_observation`) to the existing test helper conventions in `service.rs`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(resume_stale_)'`
Expected: FAIL because `ResumeStaleRequest` and `resume_stale` do not exist.

- [ ] **Step 3: Implement `ResumeStaleRequest`, `PendingKind::ResumeForStale`, `resume_stale`, `promote_stale_resume_queue`, `settle_resume_stale`, and `list()` field**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:
1. Add `pub enum ResumeStaleRequest { Queued, Denied(String) }`.
2. Add `pending_stale_resumes: std::collections::VecDeque<CardId>` to `Inner` and initialize it in `BoardService::new_with_leases_dir`.
3. Add `ResumeForStale` to `PendingKind`.
4. Update `related_thread_ids` so `PendingKind::ResumeForStale` is treated like `PendingKind::ResumeForMerge` for both `pending` and `results`.
5. Update `apply_result` to route `(PendingKind::ResumeForStale, ok) => self.settle_resume_stale(pending, result, ok)`.
6. Implement `settle_resume_stale`:
   - Verify `pending.resume` (`ledger`).
   - If `ok`: check `result.thread_id.as_deref() == Some(ledger.thread_id.as_str())`; on mismatch call `self.hand_stale_resume_to_human(&pending.card_id, "the stale resume reported a different thread id than the card's own session")`.
   - If `!ok`: if `result.error_code.as_deref() == Some("busy")`, log and return `Ok(())`; otherwise call `self.hand_stale_resume_to_human(&pending.card_id, &reason)` with `error_code` and `result.detail`.
7. Implement `hand_stale_resume_to_human(&self, card_id: &CardId, reason: &str)`:
   - Inside `persist::with_board`, if the card is still `CardState::Running`, transition it to `CardState::NeedsYou` and set `detail = Some(reason.to_string())`.
8. Implement `pub fn resume_stale(&self, card_id: &str) -> Result<ResumeStaleRequest, String>`:
   - Load board strictly, load observations, check `is_card_merging` (matching `list()`'s `merging` check using `merge_attempt::read` and `merge_lock::read_holder_strict`).
   - Validate all 7 preconditions from spec §4.2.
   - Lock `self.inner`: if `pending_stale_resumes` already contains `card.id` or `pending_actions.values()` contains `(card_id, PendingKind::ResumeForStale)`, return `Ok(ResumeStaleRequest::Queued)`. Otherwise push to `pending_stale_resumes` and return `Ok(ResumeStaleRequest::Queued)`.
9. Implement `promote_stale_resume_queue(&self, capabilities: &DriverCapabilities) -> Option<DriverAction>`:
   - Loop popping from `pending_stale_resumes`.
   - Re-verify the card from strict `board.json` + `observations.json` + `merging` check + `workdir.is_dir()`. If no longer eligible, continue.
   - If `!capabilities.supports("resume_append")`, call `self.hand_stale_resume_to_human(&card.id, "the host does not declare the `resume_append` action; open the session manually to continue")` and continue.
   - Mint `action_id`, insert `PendingAction { card_id, kind: PendingKind::ResumeForStale, resume: Some(ledger), dispatched_at_tick, dispatched_at }`, and return `Some(DriverAction::ResumeAppend { ... objective: crate::tick::stale_resume_objective(...), env: self.session_env(&card.id.0) })`.
10. Call `promote_stale_resume_queue` in `driver_step_with_loaded` right after `promote_merge_queue` and before `next_launch` (when `budget > 0`).
11. In `list()`, collect the set of `CardId`s currently in `pending_stale_resumes` or `pending_actions` with `PendingKind::ResumeForStale`, and emit `"resume_pending": resume_pending_ids.contains(&card.id)`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(resume_stale)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban-runner): queue and dispatch manual resume_stale actions"
```

---

### Task 3: Wire `resume_stale` in `yi-agent-kanban-runner/src/dispatch.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`

**Interfaces:**
- Consumes: `BoardService::resume_stale`, `ResumeStaleRequest`.
- Produces: query socket method `"resume_stale"` accepting `{ "card_id": "<id>" }`, returning `{ "status": "queued" }` or `{ "status": "denied", "reason": "<reason>" }`.

- [ ] **Step 1: Write failing tests in `dispatch.rs`**

Add tests in `mod tests` of `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`:

```rust
#[test]
fn resume_stale_is_marked_as_write_and_reports_denied_for_unknown_card() {
    assert!(is_write("resume_stale"));
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let resp = dispatch_with_global(&state, None, "resume_stale", &json!({ "card_id": "nope" }))
        .unwrap();
    assert_eq!(resp["status"], "denied");
    assert!(resp["reason"].as_str().unwrap_or("").contains("nope"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(resume_stale_is_marked_as_write)'`
Expected: FAIL (`is_write("resume_stale")` is false / unknown method).

- [ ] **Step 3: Add `"resume_stale"` to `is_write` and `dispatch_in`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`:
- Add `| "resume_stale"` to `is_write`.
- Add match arm in `dispatch_in`:

```rust
        "resume_stale" => {
            let card_id = params
                .get("card_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "resume_stale needs a non-empty `card_id`".to_string())?;
            match service.resume_stale(card_id)? {
                crate::service::ResumeStaleRequest::Queued => Ok(json!({ "status": "queued" })),
                crate::service::ResumeStaleRequest::Denied(reason) => {
                    Ok(json!({ "status": "denied", "reason": reason }))
                }
            }
        }
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs
git commit -m "feat(kanban-runner): expose resume_stale query method"
```

---

### Task 4: Expose `kanban/resumeStale` RPC in `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`

**Interfaces:**
- Consumes: `ops::query_project_command`, `parse_card_command_params`.
- Produces: JSON-RPC method `"kanban/resumeStale"` (`Scope::Control`, params `{ project, cardId }`, forwards `"resume_stale"` with `{ "card_id": card_id }`).

- [ ] **Step 1: Write failing tests in `server/tests/kanban.rs` and `server/tests/thread_index.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`, add `("kanban/resumeStale", Domain::Kanban)` next to `("kanban/mergeRequest", Domain::Kanban)`.

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`, add:
- Include `"kanban/resumeStale"` in the `Scope::Observe` rejection test and unknown-project rejection test.
- Add an end-to-end forwarding test `kanban_resume_stale_relays_resume_stale_over_socket` mirroring `kanban/mergeRequest` forwarding, asserting the socket receives `"method":"resume_stale"` and returns `{"status":"queued"}`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(kanban_resume_stale)'`
Expected: FAIL with method not found.

- [ ] **Step 3: Add `"kanban/resumeStale"` arm in `rpc/kanban/mod.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`, extend the `"kanban/mergeRequest" | "kanban/mergeCancel"` match arm:

```rust
        "kanban/mergeRequest" | "kanban/mergeCancel" | "kanban/resumeStale" => {
            ...
            let kanban_method = match req.method.as_str() {
                "kanban/mergeRequest" => "merge_request",
                "kanban/resumeStale" => "resume_stale",
                _ => "merge_cancel",
            };
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(kanban)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs
git commit -m "feat(app-server): add kanban/resumeStale RPC"
```

---

### Task 5: Desktop data model, i18n, `KanbanCardDrawer` button, and `ProjectKanban` wiring

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/kanbanColumns.test.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/kanban.ts`
- Modify: `desktop/src/lib/i18n/messages/en/kanban.ts`
- Modify: `desktop/src/components/KanbanCardDrawer.tsx`
- Modify: `desktop/src/components/KanbanCardDrawer.test.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: RPC `kanban/resumeStale` (`{ project, cardId }` -> `{ status: "queued" } | { status: "denied", reason }`), `list()` field `resume_pending`.
- Produces:
  - `KanbanCard.resumePending?: boolean`
  - `KanbanCardDrawerProps.pendingAction?: "request" | "cancel" | "resume"`
  - `KanbanCardDrawerProps.onResumeStale?: (cardId: string) => void`

- [ ] **Step 1: Write failing tests across `kanbanColumns.test.ts`, `KanbanCardDrawer.test.tsx`, and `ProjectKanban.test.tsx`**

1. In `desktop/src/lib/kanbanColumns.test.ts`: assert `toCards` maps `resume_pending: true` to `resumePending: true` and omits/sets `false` otherwise.
2. In `desktop/src/components/KanbanCardDrawer.test.tsx`:
   - Stale running implementation card with `threadId` renders a `恢复并继续` button; clicking calls `onResumeStale(card.id)`.
   - Non-stale running card, non-running card, merging card, merge-kind card, and stale card without `threadId` do not render `恢复并继续`.
   - When `pendingAction="resume"` or `card.resumePending === true`, the button is disabled and shows `恢复中…`.
3. In `desktop/src/components/ProjectKanban.test.tsx`:
   - Opening a stale running implementation card drawer and clicking `恢复并继续` calls `kanban/resumeStale` with `{ project, cardId }` and triggers a board refresh.
   - When `kanban/resumeStale` returns `{ status: "denied", reason: "card session is not stale" }` or rejects, the board displays a dismissible `role="alert"` error banner.

- [ ] **Step 2: Run Vitest on the three test files to verify they fail**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts src/components/KanbanCardDrawer.test.tsx src/components/ProjectKanban.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement desktop changes**

1. `desktop/src/lib/kanbanColumns.ts`:
   - Add `resumePending?: boolean;` to `KanbanCard`.
   - In `toCards`, set `resumePending: record.resume_pending === true`.
2. `desktop/src/lib/i18n/messages/zh/kanban.ts` & `en/kanban.ts`:
   - Add `"kanban.drawer.resumeStale"`, `"kanban.drawer.resumingStale"`, `"kanban.resume.failed"`.
3. `desktop/src/components/KanbanCardDrawer.tsx`:
   - Extend `pendingAction?: "request" | "cancel" | "resume"` and add `onResumeStale?: (cardId: string) => void`.
   - Compute `canResumeStale` and `pendingResume`, include `canResumeStale` in the action bar guard, and render the button next to `openExec`:

```tsx
{canResumeStale && (
  <button
    type="button"
    disabled={pendingResume}
    onClick={() => onResumeStale?.(card.id)}
    className={primaryButton}
  >
    {pendingResume
      ? t("kanban.drawer.resumingStale")
      : t("kanban.drawer.resumeStale")}
  </button>
)}
```

4. `desktop/src/components/ProjectKanban.tsx`:
   - Extend `PendingAction = "request" | "cancel" | "resume"`.
   - Extend `runAction` method union to include `"kanban/resumeStale"`.
   - Add `handleResumeStale`:

```tsx
const handleResumeStale = useCallback(
  (cardId: string) => {
    void runAction(
      cardId,
      "resume",
      "kanban/resumeStale",
      t("kanban.resume.failed"),
    );
  },
  [runAction, t],
);
```

   - Pass `onResumeStale={handleResumeStale}` to `<KanbanCardDrawer />`.

- [ ] **Step 4: Run desktop tests and build**

Run: `cd desktop && npm test && npm run build`
Expected: PASS (all unit tests and TypeScript/Vite build green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanColumns.ts \
        desktop/src/lib/kanbanColumns.test.ts \
        desktop/src/lib/i18n/messages/zh/kanban.ts \
        desktop/src/lib/i18n/messages/en/kanban.ts \
        desktop/src/components/KanbanCardDrawer.tsx \
        desktop/src/components/KanbanCardDrawer.test.tsx \
        desktop/src/components/ProjectKanban.tsx \
        desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): add manual resume button for stale kanban cards"
```

---

### Task 6: Update project-management docs and run final CI gates

**Files:**
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md` (if counts change)

- [ ] **Step 1: Record completed feature items with verifiable evidence in project-management docs**
- [ ] **Step 2: Run Rust and desktop verification gates**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
cd ../desktop && npm test && npm run build
```
Expected: exit 0 across all checks.

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/
git commit -m "docs: record kanban stale card manual resume progress"
```
