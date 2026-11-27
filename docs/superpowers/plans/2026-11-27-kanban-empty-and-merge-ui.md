# Kanban Empty-State Columns & Merge Queue UI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Render all four phase column containers even when the kanban board has zero cards, and allow users to trigger merge / join the merge queue, view 1-based queue positions, and cancel queued merges directly from the desktop kanban board.

**Architecture:** Three cleanly separated layers:
1. `yi-agent-kanban-runner` computes `merge_queue_position` (1-based) in `BoardService::list()` using the exact same `(merge_queued_at, order, id)` comparator as `promote_merge_queue`.
2. `yi-agent-app-server` exposes `kanban/mergeRequest` and `kanban/mergeCancel` (`Scope::Control`) over a shared project query-socket helper in `kanban_rpc.rs`, without interpreting kanban business state.
3. `desktop` extends `KanbanCard` with `state`/`merging`/`mergeQueuePosition`, adds a clean `refresh()` to `useKanbanBoard`, and updates `ProjectKanban` to always render four bordered phase columns plus per-card merge actions and local error feedback.

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `yi-agent-app-server`, `cargo test`), TypeScript / React / Tailwind CSS (`desktop`, `vitest`).

## Global Constraints

- Work strictly inside the isolated worktree `.worktrees/kanban-empty-and-merge-ui` on branch `feat/kanban-empty-and-merge-ui`.
- Run `cargo fmt --all` in `yi-agent-rs/` before committing Rust changes.
- Commit messages use conventional commits without `Co-Authored-By`.
- Never alter existing merge-lock / `merge.attempt.json` / `ResumeAppend` semantics or four-column state mapping (`awaiting_merge` -> `needDecision`, `merge_queued` & `running` -> `doing`).
- Merge queue position `#1` starts from the first waiting `merge_queued` card; a currently `merging` card (`state == running`, `merging == true`) does not occupy a queue position number.
- Local error feedback in `ProjectKanban` must not use `setCurrentError`.

---

### Task 1: Expose `merge_queue_position` in `yi-agent-kanban-runner`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:1154-1168` and `:2458-2549`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (unit tests module)

**Interfaces:**
- Consumes: `Card::merge_queued_at`, `Card::order`, `Card::id`, `CardState::MergeQueued`, `Board::visible()`.
- Produces: JSON field `"merge_queue_position": Option<usize>` (1-based integer for `merge_queued`, `null` otherwise) on every card entry in `BoardService::list()`.

- [ ] **Step 1: Write failing unit tests in `service.rs`**

Add two tests near `list_marks_the_card_that_holds_the_merge_gate` in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:

```rust
#[test]
fn list_reports_one_based_merge_queue_positions_in_fifo_order() {
    let (_dir, service) = service_with_cards(&["card-1", "card-2", "card-3"]);
    service.set_state("card-1", CardState::AwaitingMerge, None).unwrap();
    service.set_state("card-2", CardState::AwaitingMerge, None).unwrap();
    service.set_state("card-3", CardState::AwaitingMerge, None).unwrap();

    service.merge_request("card-2").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    service.merge_request("card-1").unwrap();

    let listed = service.list();
    let cards = listed["cards"].as_array().unwrap();
    let pos = |id: &str| {
        cards
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()["merge_queue_position"]
            .clone()
    };

    assert_eq!(pos("card-2"), json!(1));
    assert_eq!(pos("card-1"), json!(2));
    assert_eq!(pos("card-3"), serde_json::Value::Null);
}

#[test]
fn list_recomputes_merge_queue_positions_after_cancel() {
    let (_dir, service) = service_with_cards(&["card-1", "card-2"]);
    service.set_state("card-1", CardState::AwaitingMerge, None).unwrap();
    service.set_state("card-2", CardState::AwaitingMerge, None).unwrap();

    service.merge_request("card-1").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    service.merge_request("card-2").unwrap();
    service.merge_cancel("card-1").unwrap();

    let listed = service.list();
    let cards = listed["cards"].as_array().unwrap();
    let pos = |id: &str| {
        cards
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()["merge_queue_position"]
            .clone()
    };

    assert_eq!(pos("card-1"), serde_json::Value::Null);
    assert_eq!(pos("card-2"), json!(1));
}
```
(Match the exact helper already used by `list_marks_the_card_that_holds_the_merge_gate` in `service.rs` when constructing the test board/service.)

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib list_reports_one_based_merge_queue_positions_in_fifo_order
```
Expected: FAIL because `merge_queue_position` is `Null` instead of `1`.

- [ ] **Step 3: Implement shared comparator and `merge_queue_position` in `service.rs`**

1. Add a private helper function in `service.rs`:
```rust
fn cmp_merge_queue_order(a: &Card, b: &Card) -> std::cmp::Ordering {
    (a.merge_queued_at, a.order, &a.id).cmp(&(b.merge_queued_at, b.order, &b.id))
}
```
2. Update `promote_merge_queue` to use `candidates.sort_by(cmp_merge_queue_order);`.
3. In `BoardService::list()`:
```rust
let mut queued_for_merge: Vec<&Card> = board
    .visible()
    .filter(|card| card.state == CardState::MergeQueued)
    .collect();
queued_for_merge.sort_by(|a, b| cmp_merge_queue_order(a, b));
let merge_positions: std::collections::HashMap<&str, usize> = queued_for_merge
    .into_iter()
    .enumerate()
    .map(|(index, card)| (card.id.0.as_str(), index + 1))
    .collect();
```
And inside the `"cards"` JSON object:
```rust
"merge_queue_position": merge_positions.get(card.id.0.as_str()).copied(),
```

- [ ] **Step 4: Run tests and format**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-kanban-runner --lib
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/kanban-empty-and-merge-ui add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git -C .worktrees/kanban-empty-and-merge-ui commit -m "feat(kanban-runner): expose 1-based merge_queue_position in list"
```

---

### Task 2: Add `kanban/mergeRequest` and `kanban/mergeCancel` RPCs in `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs` and `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`

**Interfaces:**
- Consumes: `yi_agent_supervisors::query_client::query`, `yi_agent_supervisors::supervisor::Layout`, `crate::kanban_install::is_added`.
- Produces:
  - `kanban_rpc::query_project_command(project: &Path, switch_on: bool, method: &str, params: &Value, timeout: Duration) -> Result<Value, String>`
  - RPC `kanban/mergeRequest` (`Scope::Control`, params `{ project: string, cardId: string }`, returns `{ status: "queued", position }` or `{ status: "denied", reason }`)
  - RPC `kanban/mergeCancel` (`Scope::Control`, params `{ project: string, cardId: string }`, returns `{ status: "cancelled" }`)

- [ ] **Step 1: Write failing unit tests in `kanban_rpc.rs` and `rpc/kanban.rs`**

In `kanban_rpc.rs` tests:
- `query_project_command_relays_merge_request_over_socket`: binds a fake Unix socket matching the deployed manifest, asserts incoming request contains `"method":"merge_request"` and `"card_id":"c1"`, replies `{"type":"plugin.result","value":{"status":"queued","position":1}}`, and verifies `Ok(json!({"status":"queued","position":1}))`.
- `query_project_command_rejects_when_switch_off`: returns `Err` mentioning switch off without touching socket.
- `query_project_command_rejects_when_manifest_missing`: returns `Err` when project has no manifest.

In `rpc/kanban.rs` tests:
- `parse_card_command_params_requires_project_and_card_id`: verifies helper rejects missing/blank `project` or `cardId` and accepts trimmed valid values.

- [ ] **Step 2: Run tests to verify they fail**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/yi-agent-rs && cargo test -p yi-agent-app-server --lib query_project_command
```
Expected: FAIL with unresolved function `query_project_command`.

- [ ] **Step 3: Implement `query_project_command` in `kanban_rpc.rs` and RPC arms in `rpc/kanban.rs`**

In `kanban_rpc.rs`:
```rust
pub(crate) fn query_project_command(
    project: &Path,
    switch_on: bool,
    method: &str,
    params: &Value,
    timeout: std::time::Duration,
) -> Result<Value, String> {
    if !switch_on {
        return Err("全局看板开关已关闭，无法执行合并操作".to_string());
    }
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(project);
    let manifests = yi_agent_supervisors::manifest::load_manifests(&layout.manifests_dir());
    let Some(manifest) = manifests.into_iter().find(|m| m.name == MANIFEST_NAME) else {
        return Err("该项目尚未启用看板".to_string());
    };
    let state_dir = layout.state_dir(&manifest.name);
    let socket = match manifest.query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
    {
        Some(Ok(path)) => path,
        Some(Err(error)) => return Err(format!("看板查询通道路径无效：{error}")),
        None => return Err("看板清单未声明查询通道".to_string()),
    };
    yi_agent_supervisors::query_client::query(&socket, method, params, timeout).map_err(|error| {
        match error {
            yi_agent_supervisors::query_client::QueryError::Connect { .. } => {
                "看板服务未运行，请稍后重试".to_string()
            }
            yi_agent_supervisors::query_client::QueryError::Io(ref msg)
                if io_message_is_timeout(msg) =>
            {
                "看板服务响应超时，请稍后重试".to_string()
            }
            other => format!("看板操作失败：{other}"),
        }
    })
}
```

In `rpc/kanban.rs`:
- Add helper `parse_card_command_params(params: &serde_json::Value) -> Result<(String, String), String>` extracting trimmed non-empty `project` and `cardId`.
- Add `"kanban/mergeRequest" | "kanban/mergeCancel"` arm:
  1. Check `state.client_scope < Scope::Control` -> `insufficient_scope(Scope::Control)`.
  2. Parse `(project, card_id)` -> `invalid_params` on error.
  3. Verify `state.workspaces.list().iter().any(|known| known == &project)` -> `invalid_params("未知项目：...")` on mismatch.
  4. Map RPC method to kanban query method: `"kanban/mergeRequest" => "merge_request"`, `"kanban/mergeCancel" => "merge_cancel"`.
  5. Run `crate::kanban_rpc::query_project_command(Path::new(&project), kanban_switch_on(), kanban_method, &serde_json::json!({ "card_id": card_id }), BOARD_TIMEOUT)` inside `tokio::task::spawn_blocking`.
  6. Reply `ok_response(id, value)` on `Ok(value)`, or `err_response(id, RpcError::internal(error))` on `Err(error)`.

- [ ] **Step 4: Run tests and format**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server --lib kanban
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/kanban-empty-and-merge-ui add yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs
git -C .worktrees/kanban-empty-and-merge-ui commit -m "feat(app-server): add kanban/mergeRequest and kanban/mergeCancel RPCs"
```

---

### Task 3: Extend `KanbanCard` and `useKanbanBoard` in `desktop`

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/kanbanColumns.test.ts`
- Modify: `desktop/src/hooks/useKanbanBoard.ts`
- Modify: `desktop/src/hooks/useKanbanBoard.test.tsx`

**Interfaces:**
- Consumes: `kanban/board` payload card fields `state`, `merging`, `merge_queue_position`.
- Produces:
  - `KanbanCard`: `{ id: string; title: string; state: string; column: KanbanColumn; threadId?: string; stale: boolean; merging: boolean; mergeQueuePosition?: number }`
  - `useKanbanBoard` returns `{ payload, displayBoard, syncNotice, retrying, retryNow, refresh }` where `refresh: () => void` triggers an immediate `kanban/board` read without `retry: true`.

- [ ] **Step 1: Write failing tests in `kanbanColumns.test.ts` and `useKanbanBoard.test.tsx`**

In `desktop/src/lib/kanbanColumns.test.ts`:
- Assert `toCards` preserves `state`, `merging`, and positive integer `merge_queue_position` (as `mergeQueuePosition`), and ignores `null` / `0` / negative / non-integer / string values for `merge_queue_position`.

In `desktop/src/hooks/useKanbanBoard.test.tsx`:
- Assert `result.current.refresh()` immediately calls `kanban/board` with `{ project }` (no `retry: true`), does not set `retrying` to `true`, and updates `displayBoard` with the fresh response.

- [ ] **Step 2: Run frontend tests to verify they fail**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/desktop && npx vitest run src/lib/kanbanColumns.test.ts src/hooks/useKanbanBoard.test.tsx
```
Expected: FAIL.

- [ ] **Step 3: Implement changes in `kanbanColumns.ts` and `useKanbanBoard.ts`**

In `desktop/src/lib/kanbanColumns.ts`:
- Extend `KanbanCard` with `state: string`, `merging: boolean`, `mergeQueuePosition?: number`.
- In `toCards`:
```ts
const state = typeof record.state === "string" ? record.state : "";
const rawPosition = record.merge_queue_position;
const mergeQueuePosition =
  typeof rawPosition === "number" &&
  Number.isInteger(rawPosition) &&
  rawPosition >= 1
    ? rawPosition
    : undefined;
cards.push({
  id,
  title: titleOf(record, id),
  state,
  column: columnForState(state),
  threadId: typeof record.thread_id === "string" ? record.thread_id : undefined,
  stale: record.stale === true,
  merging: record.merging === true,
  mergeQueuePosition,
});
```

In `desktop/src/hooks/useKanbanBoard.ts`:
- Add `refresh`:
```ts
const refresh = useCallback(() => {
  if (!enabledRef.current) return;
  const run = activeRunRef.current;
  if (!run) return;
  void run(false);
}, []);
```
- Return `{ payload, displayBoard, syncNotice, retrying, retryNow, refresh }`.

- [ ] **Step 4: Run tests**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/desktop && npx vitest run src/lib/kanbanColumns.test.ts src/hooks/useKanbanBoard.test.tsx
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/kanban-empty-and-merge-ui add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts desktop/src/hooks/useKanbanBoard.ts desktop/src/hooks/useKanbanBoard.test.tsx
git -C .worktrees/kanban-empty-and-merge-ui commit -m "feat(desktop): expose merge queue fields and clean board refresh"
```

---

### Task 4: Render Four Empty-State Phase Columns & Merge Queue UI in `ProjectKanban`

**Files:**
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `useKanbanBoard` (`refresh`), `KanbanCard` (`state`, `merging`, `mergeQueuePosition`), RPCs `kanban/mergeRequest` and `kanban/mergeCancel`.
- Produces: Always-visible 4-column phase layout with bordered column boxes when ready, per-card merge / join-merge-queue / queue-position `#N` / cancel-queue / merging UI, and local dismissible error banner.

- [ ] **Step 1: Write failing tests in `ProjectKanban.test.tsx`**

Update existing empty-state test and add merge-workflow tests:
1. Empty board (`cards: []`) renders all four column titles (`排队中`, `进行中`, `待处理`, `已完成`) with `暂无任务` placeholders and `0 张卡`.
2. When no card is merging or merge-queued, an `awaiting_merge` card shows a `合并` button; clicking calls `kanban/mergeRequest` with `{ project, cardId }` and triggers an immediate `kanban/board` refresh (without `retry: true`).
3. When another card is already `merging: true` or `state: "merge_queued"`, an `awaiting_merge` card shows a `加入合并队列` button.
4. `merge_queued` cards display `合并队列 #1`, `合并队列 #2` (and fallback `合并排队中` when `merge_queue_position` is omitted) plus a `取消排队` button that calls `kanban/mergeCancel` with `{ project, cardId }` and refreshes.
5. A card with `state: "running"` and `merging: true` displays `合并中` and has no `取消排队` button.
6. When `kanban/mergeRequest` returns `{ status: "denied", reason: "card is already running" }` or rejects with an error, a dismissible error banner is shown inside the board and can be closed.

- [ ] **Step 2: Run tests to verify they fail**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/desktop && npx vitest run src/components/ProjectKanban.test.tsx
```
Expected: FAIL.

- [ ] **Step 3: Implement `ProjectKanban.tsx`**

Key implementation details:
1. Destructure `refresh` from `useKanbanBoard`.
2. Track `pendingCards: Record<string, "request" | "cancel">` and `actionError: string | null`, resetting both when `project` changes.
3. Compute `mergeBusy = cards.some((card) => card.merging || card.state === "merge_queued")`.
4. Implement `handleMergeRequest(cardId: string)` and `handleMergeCancel(cardId: string)`:
   - Guard against duplicate clicks via `pendingCards[cardId]`.
   - Call `call("kanban/mergeRequest", { project, cardId })` / `call("kanban/mergeCancel", { project, cardId })`.
   - On `{ status: "denied", reason }`, set `actionError` to `reason || "无法加入合并队列"` and call `refresh()`.
   - On caught error, set `actionError` to `error instanceof Error ? error.message : String(error)`.
   - On success, clear `actionError` and call `refresh()`.
   - Always clear `pendingCards[cardId]` in `finally` (guarding against stale project via a project ref).
5. Remove the `cards.length === 0` early return. Render optional local error banner above the 4-column grid:
   ```tsx
   <div className="grid grid-cols-4 gap-3">
     {COLUMN_ORDER.map((column) => (
       <div
         key={column}
         className="flex min-h-36 min-w-0 flex-col rounded-md border border-line bg-raised/30 p-2.5"
       >
         <div className="mb-2 flex items-baseline justify-between text-xs font-medium text-fg-muted">
           <span>
             {COLUMN_TITLES[column]} ({columns[column].length})
           </span>
         </div>
         {columns[column].length === 0 ? (
           <p className="py-4 text-center text-xs text-fg-muted">暂无任务</p>
         ) : (
           <ul className="space-y-1.5">
             {columns[column].map((card) => ( ... ))}
           </ul>
         )}
       </div>
     ))}
   </div>
   ```
6. Each card renders as a bordered container `<div>` with:
   - Title `<button>` for opening the thread (`onOpenThread`).
   - Optional footer row for `awaiting_merge` (`合并` / `加入合并队列`), `merge_queued` (`合并队列 #N` + `取消排队`), or `merging` (`合并中`).

- [ ] **Step 4: Run full desktop tests and build check**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/desktop && npx vitest run src/lib/kanbanColumns.test.ts src/hooks/useKanbanBoard.test.tsx src/components/ProjectKanban.test.tsx && npm run build
```
Expected: All tests PASS and Vite/TS build succeeds with 0 errors.

- [ ] **Step 5: Commit**

```bash
git -C .worktrees/kanban-empty-and-merge-ui add desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git -C .worktrees/kanban-empty-and-merge-ui commit -m "feat(desktop): show empty-state kanban columns and merge queue controls"
```

---

### Task 5: End-to-End Verification & Project Docs Sync

**Files:**
- Modify: `docs/project-management/superpowers-kanban.md` (if tracking table needs updating)
- Verify: `yi-agent-rs` (`just ci`) and `desktop` (`npm test && npm run build`)

- [ ] **Step 1: Run Rust formatting and affected/CI checks**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/yi-agent-rs && cargo fmt --all && just ci
```
Expected: All gates green.

- [ ] **Step 2: Run full desktop test suite and build**

Run:
```bash
cd .worktrees/kanban-empty-and-merge-ui/desktop && npm test && npm run build
```
Expected: All tests PASS, build PASS.

- [ ] **Step 3: Merge back to `main` following repo worktree rules**

After verification passes, merge `feat/kanban-empty-and-merge-ui` into `main` with `git merge --no-ff`, re-run `just ci` on `main`, and clean up the worktree and branch.
