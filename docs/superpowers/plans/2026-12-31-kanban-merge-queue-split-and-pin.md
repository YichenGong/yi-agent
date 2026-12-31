# Kanban Merge Queue Split & Pin-to-Front Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sort cards inside the kanban "In Progress" (`doing`) column into "ordinary running -> merging -> merge queue (#1, #2, ...)" without dividers or subheaders, and add a pin-to-front ("置顶") capability for queued merge cards across Rust core/runner, CLI, app-server RPC, and Desktop/Mobile UI.

**Architecture:** Add an optional `merge_priority: Option<i64>` field to `Card` (and `MergeAttemptRecord`/`ResumeLedger` for busy requeue preservation) so `cmp_merge_queue_order` ranks pinned cards ahead of unpinned FIFO cards without mutating real `merge_queued_at` timestamps or `card.order`. Expose `merge_prioritize` through `BoardService`, plugin IPC, CLI (`yi-agent kanban merge-prioritize`), managed contract, and app-server RPC (`kanban/mergePrioritize`), then sort `doing` inside `boardColumns()` and render the "置顶" button on queued non-`#1` merge cards across desktop, drawer, and mobile views.

**Tech Stack:** Rust (`yi-agent-kanban-core`, `yi-agent-kanban-runner`, `yi-agent-app-server`), TypeScript / React / Vitest (`desktop/`), Node contract checker (`check-contracts.mjs`).

## Global Constraints

- Keep 4 kanban columns (`queued`, `doing`, `needDecision`, `done`); do NOT add a 5th column, horizontal divider, or sub-group labels inside `doing`.
- Inside `doing`, order cards strictly as: (1) ordinary running / non-merging non-`merge_queued` cards in original order, (2) `merging === true` cards, (3) `merge_queued` cards sorted by `mergeQueuePosition` ascending (`#1, #2, ...`).
- `merge_priority` MUST use `#[serde(default, skip_serializing_if = "Option::is_none")]` so legacy `board.json` and `merge.attempt.json` deserialize cleanly and unpinned cards keep identical serialized shape.
- Pin-to-front applies ONLY to `CardState::MergeQueued`; pinning `#1` is idempotent and returns `position: 0`; never interrupt an actively `merging` card.
- Update `yi-agent-rs/kanban/contract/managed-v1.json` for both `cli["merge-prioritize"]` and `ipc["merge_prioritize"]` so contract verification passes.
- In `desktop/`, hide the pin button when `card.mergeQueuePosition === 1` or `card.merging === true`.
- Follow conventional commits (first line <= 72 chars, no `Co-Authored-By`), run `cargo fmt --all` and `just ci-fast` before commits in `yi-agent-rs/`, and run `npm test` in `desktop/`.

---

### Task 1: Core `Card::merge_priority` field and queue state helpers

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs` (initialize `merge_priority: None` in `Card` constructors)

**Interfaces:**
- Produces on `yi_agent_kanban_core::card::Card`:
  - `pub merge_priority: Option<i64>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`)
  - `pub fn mark_merge_queued(&mut self, at: DateTime<Local>)` (sets `merge_queued_at = Some(at)` and clears `merge_priority = None`)
  - `pub fn clear_merge_queued(&mut self)` (clears both `merge_queued_at` and `merge_priority`)
  - `pub fn restore_merge_queued(&mut self, at: Option<DateTime<Local>>, priority: Option<i64>)`

- [ ] **Step 1: Write failing unit tests in `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`**

Add test cases in `card.rs` `mod tests`:
```rust
#[test]
fn merge_priority_defaults_to_none_and_omits_when_unset() {
    let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"merge_queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
    let card: Card = serde_json::from_str(json).unwrap();
    assert_eq!(card.merge_priority, None);
    let serialized = serde_json::to_string(&card).unwrap();
    assert!(
        !serialized.contains("merge_priority"),
        "None merge_priority must not be serialized: {serialized}"
    );
}

#[test]
fn merge_priority_round_trips_and_clears_with_queue_helpers() {
    let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"merge_queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0,"merge_priority":-2}"#;
    let mut card: Card = serde_json::from_str(json).unwrap();
    assert_eq!(card.merge_priority, Some(-2));
    let back: Card = serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
    assert_eq!(back.merge_priority, Some(-2));

    let now = chrono::Local::now();
    card.mark_merge_queued(now);
    assert_eq!(card.merge_queued_at, Some(now));
    assert_eq!(card.merge_priority, None);

    card.restore_merge_queued(Some(now), Some(-3));
    assert_eq!(card.merge_queued_at, Some(now));
    assert_eq!(card.merge_priority, Some(-3));

    card.clear_merge_queued();
    assert_eq!(card.merge_queued_at, None);
    assert_eq!(card.merge_priority, None);
}
```

- [ ] **Step 2: Run crate tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-core`
Expected: FAIL because `merge_priority` field and `restore_merge_queued` method do not exist yet.

- [ ] **Step 3: Implement `merge_priority` and helper updates**

In `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`:
1. Add field to `Card`:
```rust
    /// 手动置顶合并队列的优先级：越小越靠前（可为负），`None` 表示未置顶。
    /// 退队或重新入队时清空；旧版 board.json 缺失此字段时默认 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_priority: Option<i64>,
```
2. Update `impl Card`:
```rust
impl Card {
    /// 入队：记下时刻，FIFO 靠它排序；新入队清除任何旧的手动置顶优先级。
    pub fn mark_merge_queued(&mut self, at: DateTime<Local>) {
        self.merge_queued_at = Some(at);
        self.merge_priority = None;
    }

    /// 退队：时刻与置顶优先级一并清掉，免得退队后又被当成高优先候选。
    pub fn clear_merge_queued(&mut self) {
        self.merge_queued_at = None;
        self.merge_priority = None;
    }

    /// 退回队列时原样恢复入队时刻与置顶优先级（例如 busy 退队不掉顺位）。
    pub fn restore_merge_queued(
        &mut self,
        at: Option<DateTime<Local>>,
        priority: Option<i64>,
    ) {
        self.merge_queued_at = at;
        self.merge_priority = priority;
    }
}
```
3. In `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs` (and any struct literal constructing `Card` across the workspace), add `merge_priority: None`.

- [ ] **Step 4: Run crate tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-core`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs
git commit -m "feat(kanban-core): add merge_priority field to Card"
```

---

### Task 2: Runner merge queue ordering, `merge_prioritize`, and busy requeue preservation

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`

**Interfaces:**
- Consumes: `Card::merge_priority`, `Card::restore_merge_queued` from Task 1.
- Produces:
  - `BoardService::merge_prioritize(&self, card_id: &str) -> Result<usize, String>` (returns 0-based position `0` on success)
  - Updated `cmp_merge_queue_order` ranking `(a.merge_priority.is_none(), a.merge_priority, a.merge_queued_at, a.order, &a.id)`
  - `MergeAttemptRecord::merge_priority: Option<i64>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`)

- [ ] **Step 1: Write failing tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`**

Add unit tests covering:
1. `merge_prioritize_moves_card_to_front_and_preserves_merge_queued_at`: enqueue 3 `awaiting_merge` cards A, B, C via `merge_request`; call `service.merge_prioritize("c")` -> returns `Ok(0)`, `list()` reports positions `C=1, A=2, B=3`, and `C`'s `merge_queued_at` is unchanged; then call `service.merge_prioritize("b")` -> returns `Ok(0)`, `list()` reports `B=1, C=2, A=3`; `promote_merge_queue` promotes `B` first.
2. `merge_prioritize_is_idempotent_for_head_and_rejects_non_queued_cards`: calling `merge_prioritize` on `#1` returns `Ok(0)` without changing `merge_priority`; calling on `awaiting_merge`, `running`, or unknown card returns `Err(...)`.
3. `merge_cancel_clears_merge_priority_so_re_request_goes_to_back`: prioritize `C` to `#1`, cancel `C`, then `merge_request("c")` again -> `C` lands at the back (`#3`), not `#1`.
4. `busy_merge_requeue_preserves_merge_priority`: prioritize `B` ahead of `A`, dispatch `B`, settle with busy error -> `B` returns to `MergeQueued` still at `#1` ahead of `A`.

- [ ] **Step 2: Run targeted tests to verify failure**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(merge_prioritize) | test(busy_merge_requeue_preserves_merge_priority)'`
Expected: FAIL because `merge_prioritize` does not exist.

- [ ] **Step 3: Implement `merge_priority` propagation and `BoardService::merge_prioritize`**

1. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge_attempt.rs`:
   Add field to `MergeAttemptRecord`:
   ```rust
   /// 卡片置顶优先级。退回队列时与 `merge_queued_at` 一并保留原顺位。
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub merge_priority: Option<i64>,
   ```
   Update all `MergeAttemptRecord { ... }` struct literals in `merge_attempt.rs`, `merge_journal.rs`, and tests to initialize `merge_priority: None` (or `merge.merge_priority`).

2. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`:
   Add `merge_priority: Option<i64>` to `ResumeLedger` and `pub merge_priority: Option<i64>` to `PendingMergeAction`.

3. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`:
   - Update `cmp_merge_queue_order`:
     ```rust
     pub(super) fn cmp_merge_queue_order(a: &Card, b: &Card) -> std::cmp::Ordering {
         (
             a.merge_priority.is_none(),
             a.merge_priority,
             a.merge_queued_at,
             a.order,
             &a.id,
         )
             .cmp(&(
                 b.merge_priority.is_none(),
                 b.merge_priority,
                 b.merge_queued_at,
                 b.order,
                 &b.id,
             ))
     }
     ```
   - In `merge_binding`, populate `merge_priority: card.merge_priority` on `ResumeLedger`.
   - In `commit_merge_dispatch`, populate `merge_priority` on `PendingMergeAction` and `MergeAttemptRecord`.
   - In `requeue_after_busy_merge`:
     ```rust
     if let Some(live) = board.get_mut(&id) {
         live.restore_merge_queued(ledger.merge_queued_at, ledger.merge_priority);
     }
     ```
   - Add `BoardService::merge_prioritize`:
     ```rust
     /// 将一张处于 `MergeQueued` 的卡片置顶到合并队列首位（成为下一个合并的卡片）。
     ///
     /// 只修改 `merge_priority`，不篡改真实入队时间 `merge_queued_at`。
     /// 已是队首时幂等返回 `Ok(0)`。
     pub fn merge_prioritize(&self, card_id: &str) -> Result<usize, String> {
         let id = CardId::new(card_id);
         persist::with_board(&self.state_dir, |board| {
             let Some(card) = board.get(&id).cloned() else {
                 return Err(format!("unknown card: {card_id}"));
             };
             if card.state != CardState::MergeQueued {
                 return Err(format!(
                     "card {card_id} is {:?}, not merge_queued; only queued merges can be prioritized",
                     card.state
                 ));
             }
             if merge_queue_ahead(board, &card) == 0 {
                 return Ok(0);
             }
             let min_priority = board
                 .cards()
                 .iter()
                 .filter(|other| other.state == CardState::MergeQueued)
                 .filter_map(|other| other.merge_priority)
                 .min()
                 .unwrap_or(0);
             if let Some(target) = board.get_mut(&id) {
                 target.merge_priority = Some(min_priority.saturating_sub(1));
             }
             Ok(0)
         })
     }
     ```

- [ ] **Step 4: Run runner tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-runner`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-kanban-runner/
git commit -m "feat(kanban-runner): add merge_prioritize and priority-aware merge queue ordering"
```

---

### Task 3: IPC dispatch, CLI `merge-prioritize` verb, and managed contract

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`
- Modify: `yi-agent-rs/kanban/contract/managed-v1.json`

**Interfaces:**
- Consumes: `BoardService::merge_prioritize(&self, card_id: &str) -> Result<usize, String>` from Task 2.
- Produces:
  - IPC method `"merge_prioritize"` taking `{ "card_id": "<id>" }`, returning `{ "status": "prioritized", "position": 0 }`
  - CLI subcommand `yi-agent kanban merge-prioritize <card-id>`

- [ ] **Step 1: Write failing tests in `dispatch.rs` and `cli.rs`**

In `dispatch.rs` `mod tests`:
```rust
#[test]
fn merge_prioritize_is_reachable_over_ipc() {
    // Set up board with two awaiting_merge cards a, b; request merge for a then b;
    // dispatch("merge_prioritize", json!({ "card_id": "b" })) -> returns status="prioritized", position=0;
    // dispatch("list", json!({})) -> b has merge_queue_position == 1, a has merge_queue_position == 2.
}
```
In `cli.rs` `mod tests`:
```rust
#[test]
fn merge_prioritize_parses_one_card_id() {
    assert!(matches!(
        parse(["merge-prioritize", "card-b"]),
        Ok(Subcommand::MergePrioritize { card_id, .. }) if card_id == "card-b"
    ));
}
```

- [ ] **Step 2: Run targeted tests to verify failure**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(merge_prioritize_is_reachable_over_ipc) | test(merge_prioritize_parses_one_card_id)'`
Expected: FAIL

- [ ] **Step 3: Implement IPC route, CLI verb, and update `managed-v1.json`**

1. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`:
   - Add `"merge_prioritize"` to `is_write`.
   - Add arm to `dispatch_in`:
     ```rust
     "merge_prioritize" => {
         let card_id = params
             .get("card_id")
             .and_then(Value::as_str)
             .map(str::trim)
             .filter(|id| !id.is_empty())
             .ok_or_else(|| "merge_prioritize needs a card_id".to_string())?;
         let position = service.merge_prioritize(card_id)?;
         Ok(json!({ "status": "prioritized", "position": position }))
     }
     ```
2. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`:
   - Add `merge-prioritize <card-id>` to `USAGE`.
   - Add `MergePrioritize { state_dir: PathBuf, card_id: String }` to `Subcommand`.
   - Add `MergePrioritize { card_id: String }` to `KanbanVerb` and map it in `parse`.
   - Add `command_merge_prioritize`:
     ```rust
     fn command_merge_prioritize(state_dir: &std::path::Path, card_id: &str) -> Result<String, String> {
         let value = crate::dispatch::dispatch(
             state_dir,
             "merge_prioritize",
             &serde_json::json!({ "card_id": card_id }),
         )
         .map_err(|error| error.to_string())?;
         match value.get("status").and_then(serde_json::Value::as_str) {
             Some("prioritized") => Ok(format!(
                 "prioritized\n{card_id} is now #1 in the merge queue"
             )),
             other => Err(format!("unexpected merge_prioritize result: {other:?}")),
         }
     }
     ```
   - Wire `Subcommand::MergePrioritize { state_dir, card_id } => command_merge_prioritize(&state_dir, &card_id)` in `run`.
3. In `yi-agent-rs/kanban/contract/managed-v1.json`:
   - Under `"cli"`, add:
     ```json
     "merge-prioritize": {
       "effect": "Write",
       "why": "将合并队列中的指定卡片置顶到队首（下一个合并）；仅在 merge_queued 上成立",
       "requiresProject": true,
       "idempotent": true
     }
     ```
   - Under `"ipc"`, add:
     ```json
     "merge_prioritize": {
       "effect": "Write",
       "idempotent": true
     }
     ```

- [ ] **Step 4: Run runner tests and contract checker**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-runner && node ../scripts/check-contracts.mjs` (or the exact contract check target from `yi-agent-rs/justfile`).
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs yi-agent-rs/kanban/contract/managed-v1.json
git commit -m "feat(kanban): expose merge-prioritize CLI verb and IPC method"
```

---

### Task 4: app-server `kanban/mergePrioritize` JSON-RPC forwarding

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`

**Interfaces:**
- Consumes: plugin IPC method `"merge_prioritize"` from Task 3.
- Produces: JSON-RPC method `"kanban/mergePrioritize"` accepting `{ project: string, cardId: string }` (requires `Scope::Control`), returning `{ status: "prioritized", position: 0 }`.

- [ ] **Step 1: Write failing test in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`**

Add test `merge_prioritize_forwards_merge_prioritize_and_relays_the_answer` mirroring `merge_cancel_forwards_merge_cancel_and_relays_the_answer`:
- Stub query socket expects method `"merge_prioritize"` and `params["card_id"] == "<id>"`, replies `json!({ "status": "prioritized", "position": 0 })`.
- Send JSON-RPC `kanban/mergePrioritize` with `{ "project": ..., "cardId": ... }` and assert the relayed response matches `{ "status": "prioritized", "position": 0 }`.

- [ ] **Step 2: Run targeted test to verify failure**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(merge_prioritize_forwards)'`
Expected: FAIL with unknown method.

- [ ] **Step 3: Wire `"kanban/mergePrioritize"` in `rpc/kanban/mod.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`:
Update the match arm around line 217:
```rust
        "kanban/mergeRequest"
        | "kanban/mergeCancel"
        | "kanban/mergePrioritize"
        | "kanban/resumeStale" => {
```
And map the plugin method around line 249:
```rust
            let kanban_method = match req.method.as_str() {
                "kanban/mergeRequest" => "merge_request",
                "kanban/mergePrioritize" => "merge_prioritize",
                "kanban/resumeStale" => "resume_stale",
                _ => "merge_cancel",
            };
```

- [ ] **Step 4: Run targeted test and `just ci-fast`**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(merge_prioritize_forwards)' && just ci-fast`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs
git commit -m "feat(app-server): forward kanban/mergePrioritize RPC to kanban plugin"
```

---

### Task 5: Desktop & Mobile "In Progress" (`doing`) column sorting

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/kanbanColumns.test.ts`

**Interfaces:**
- Produces: `boardColumns(cards)` returns `columns.doing` stably ordered as:
  1. ordinary running (`!card.merging && card.state !== "merge_queued"`) in original order
  2. merging (`card.merging === true`) in original order
  3. merge queue (`!card.merging && card.state === "merge_queued"`) sorted by `mergeQueuePosition` ascending (null/missing positions placed after positive integers in original order).

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/kanbanColumns.test.ts`**

Add tests for `boardColumns()`:
1. Mixed `doing` input `[merge_queued #3, running-a, merge_queued #1, merging-x, running-b, merge_queued #2]` produces `columns.doing` ids in exact order: `["running-a", "running-b", "merging-x", "mq-1", "mq-2", "mq-3"]`.
2. `merge_queued` cards without `mergeQueuePosition` appear after numbered `merge_queued` cards in their original relative order.
3. Other columns (`queued`, `needDecision`, `done`) retain their existing ordering behavior.

- [ ] **Step 2: Run vitest to verify failure**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: FAIL because `doing` currently preserves raw input order.

- [ ] **Step 3: Implement `doing` bucket sorting in `desktop/src/lib/kanbanColumns.ts`**

Add helper and apply it inside `boardColumns()`:
```ts
function doingSortBucket(card: KanbanCard): 0 | 1 | 2 {
  if (card.merging) return 1;
  if (card.state === "merge_queued") return 2;
  return 0;
}
```
Inside `boardColumns(cards)`:
```ts
  const doingIndexed = columns.doing.map((card, index) => ({
    card,
    index,
    bucket: doingSortBucket(card),
  }));
  doingIndexed.sort((left, right) => {
    if (left.bucket !== right.bucket) return left.bucket - right.bucket;
    if (left.bucket === 2) {
      const lp = left.card.mergeQueuePosition;
      const rp = right.card.mergeQueuePosition;
      if (lp !== null && rp !== null && lp !== rp) return lp - rp;
      if (lp !== null && rp === null) return -1;
      if (lp === null && rp !== null) return 1;
    }
    return left.index - right.index;
  });
  columns.doing = doingIndexed.map((item) => item.card);
```

- [ ] **Step 4: Run vitest to verify pass**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts
git commit -m "feat(desktop): sort doing column into running, merging, and ordered merge queue"
```

---

### Task 6: Desktop, Drawer, and Mobile "置顶" button, RPC wiring, i18n, and shot fixture

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/kanban.ts`
- Modify: `desktop/src/lib/i18n/messages/en/kanban.ts`
- Modify: `desktop/src/components/KanbanCardItem.tsx`
- Modify: `desktop/src/components/KanbanCardDrawer.tsx`
- Modify: `desktop/src/components/MobileKanbanView.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/scripts/browser/kanban.tsx`
- Modify: `desktop/src/components/KanbanCardItem.test.tsx`
- Modify: `desktop/src/components/KanbanCardDrawer.test.tsx`
- Modify: `desktop/src/components/MobileKanbanView.test.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `kanban/mergePrioritize` JSON-RPC method from Task 4, sorted `columns.doing` from Task 5.
- Produces:
  - `PendingAction` / `MergePendingAction` includes `"prioritize"`
  - `onMergePrioritize?: (cardId: string) => void` prop on `KanbanCardItem`, `KanbanCardDrawer`, and `MobileKanbanView`
  - i18n keys: `kanban.merge.prioritize`, `kanban.merge.prioritizing`, `kanban.merge.prioritizeFailed`

- [ ] **Step 1: Add i18n messages in `zh/kanban.ts` and `en/kanban.ts`**

In `desktop/src/lib/i18n/messages/zh/kanban.ts`:
```ts
  "kanban.merge.prioritize": "置顶",
  "kanban.merge.prioritizing": "置顶中…",
  "kanban.merge.prioritizeFailed": "置顶合并队列失败",
```
In `desktop/src/lib/i18n/messages/en/kanban.ts`:
```ts
  "kanban.merge.prioritize": "Move to front",
  "kanban.merge.prioritizing": "Moving…",
  "kanban.merge.prioritizeFailed": "Failed to move card to front of merge queue",
```

- [ ] **Step 2: Write failing component tests**

Add tests in:
- `KanbanCardItem.test.tsx`:
  - `merge_queued` with `mergeQueuePosition: 2` renders both「置顶」and「取消排队」; clicking「置顶」calls `onMergePrioritize(card.id)`.
  - `merge_queued` with `mergeQueuePosition: 1` does NOT render「置顶」, only「取消排队」.
  - `pendingAction === "prioritize"` shows「置顶中…」and disables both buttons.
- `KanbanCardDrawer.test.tsx`:
  - `merge_queued` with `mergeQueuePosition: 2` shows「置顶」and invokes `onMergePrioritize`; `mergeQueuePosition: 1` hides it.
- `MobileKanbanView.test.tsx`:
  - `merge_queued` with `mergeQueuePosition: 2` shows「置顶」and invokes `onMergePrioritize`; `mergeQueuePosition: 1` hides it.
- `ProjectKanban.test.tsx`:
  - Clicking「置顶」on a queued `#2` card calls `call("kanban/mergePrioritize", { project, cardId })` and triggers `refresh()`.

- [ ] **Step 3: Run targeted vitest suite to verify failure**

Run: `cd desktop && npx vitest run src/components/KanbanCardItem.test.tsx src/components/KanbanCardDrawer.test.tsx src/components/MobileKanbanView.test.tsx src/components/ProjectKanban.test.tsx`
Expected: FAIL

- [ ] **Step 4: Implement UI buttons, `ProjectKanban` handler, and update shot fixture**

1. In `KanbanCardItem.tsx`:
   - Extend `MergePendingAction` / `pendingAction` type to include `"prioritize"` and add `onMergePrioritize?: (cardId: string) => void`.
   - In `card.state === "merge_queued"` branch:
     ```tsx
     const canPrioritize = card.mergeQueuePosition !== 1 && Boolean(onMergePrioritize);
     const busy = pendingAction === "cancel" || pendingAction === "prioritize";
     return (
       <div className="mt-1.5 flex items-center justify-end gap-1.5">
         {canPrioritize && (
           <button
             type="button"
             disabled={busy}
             onClick={() => onMergePrioritize?.(card.id)}
             className="shrink-0 rounded border border-line-strong bg-raised px-1.5 py-0.5 text-[11px] font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-60"
           >
             {pendingAction === "prioritize"
               ? t("kanban.merge.prioritizing")
               : t("kanban.merge.prioritize")}
           </button>
         )}
         <button
           type="button"
           disabled={busy}
           onClick={() => onMergeCancel(card.id)}
           className="shrink-0 rounded border border-line px-1.5 py-0.5 text-[11px] text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
         >
           {pendingAction === "cancel" ? t("kanban.merge.cancelling") : t("kanban.merge.cancel")}
         </button>
       </div>
     );
     ```
2. In `KanbanCardDrawer.tsx`:
   - Add `"prioritize"` to pending action union and `onMergePrioritize?: (cardId: string) => void` prop.
   - Compute `const canMergePrioritize = canMergeCancel && card.mergeQueuePosition !== 1 && Boolean(onMergePrioritize);` and `const pendingPrioritize = pendingAction === "prioritize";`.
   - Render「置顶」button right before「取消排队」using `primaryButton`, disabled when `anyPendingAction`.
3. In `MobileKanbanView.tsx`:
   - Add `"prioritize"` to pending action union and `onMergePrioritize?: (cardId: string) => void` prop.
   - In `card.state === "merge_queued"` branch, render「置顶」(when `card.mergeQueuePosition !== 1 && onMergePrioritize`) alongside「取消排队」with `gap-2`.
4. In `ProjectKanban.tsx`:
   - Add `"prioritize"` to `PendingAction` and `mergePendingCards` filter.
   - Add `"kanban/mergePrioritize"` to `runAction`'s `method` union.
   - Add `handleMergePrioritize`:
     ```ts
     const handleMergePrioritize = useCallback(
       (cardId: string) => {
         void runAction(
           cardId,
           "prioritize",
           "kanban/mergePrioritize",
           t("kanban.merge.prioritizeFailed"),
         );
       },
       [runAction, t],
     );
     ```
   - Pass `onMergePrioritize={handleMergePrioritize}` to `KanbanCardItem`, `KanbanCardDrawer`, and `MobileKanbanView`.
5. In `desktop/scripts/browser/kanban.tsx`:
   - Ensure the `board` scenario includes ordinary `running`, `merging: true`, and at least two `merge_queued` cards (`#1`, `#2`) in `doing` (in intentionally mixed raw order to verify sorting), and stub `"kanban/mergePrioritize"` returning `{ status: "prioritized", position: 0 }`.

- [ ] **Step 5: Run full desktop tests and visual shot verification**

Run: `cd desktop && npm test && npm run shot -- --page kanban`
Expected: All Vitest tests PASS, and screenshot at `desktop/.artifacts/shots/` shows ordinary running -> merging -> merge queue `#1`, `#2` with「置顶」only on `#2`.

- [ ] **Step 6: Commit**

```bash
git add desktop/
git commit -m "feat(desktop): add merge queue pin-to-front button and wire kanban/mergePrioritize"
```
