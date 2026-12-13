# Superpowers 看板卡片依赖关系 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为同项目 Superpowers 看板新增多对多 DAG 卡片依赖关系（`depends_on`），确保下游卡仅在全部前置卡进入 `Done` 后才被调度，并提供 CLI、IPC/RPC、桌面端卡片/抽屉（含可视化状态与双向编辑）及 TUI 展示的完整闭环。

**Architecture:** 在 `yi-agent-kanban-core` 中持久化 `Card.depends_on: Vec<CardId>`，不新增 `CardState`，由 `Board` 实时派生单条前置状态、阻塞明细与下游列表并在 `next_startable` 中跳过阻塞卡；`yi-agent-kanban-runner` 扩展 inbox 两阶段消费、`list()` 快照、`card.deps` IPC 与 CLI `deps`/`--depends-on`；`yi-agent-app-server` 透传 `kanban/setDeps`；桌面端与 TUI 消费派生字段渲染等待/异常阻塞/下游角标、选中关联高亮及抽屉内就地编辑。

**Tech Stack:** Rust (`yi-agent-kanban-core`, `yi-agent-kanban-runner`, `yi-agent-app-server`, `yi-agent` TUI), TypeScript / React / Tailwind (`desktop`), Vitest, `cargo nextest`, `just ci`.

## Global Constraints

- **不新增 `CardState` 枚举值**：阻塞态一律由 `Board` 从 `depends_on` 与当前卡片状态实时派生。
- **参与范围**：仅 `CardState::Queued` 且 `CardKind::Implementation` 的卡片可声明/修改 `depends_on`；卡片一旦离开 `Queued` 则锁定为只读。可被依赖的前置卡必须是同项目看板中已存在且非 `PreQueued` 的卡片（含已归档的 `Done` 卡）。
- **异常前置不级联**：前置卡处于 `Failed` / `Cancelled` 或被 `purge`（`Missing`）时，下游卡保持 `Queued` 阻塞态并高亮提示，不自动修改下游卡状态。
- **向后兼容**：旧 `board.json` 缺 `depends_on` 反序列化为空数组；旧 daemon 缺新字段时前端与 TUI 默认回落为空数组。
- **受管契约同步**：新增 CLI 动词 `deps` 与 IPC 方法 `card.deps`（对外契约名 `board/setDeps`）必须登记到 `yi-agent-rs/kanban/contract/managed-v1.json`，保证 `just ci` 全绿。
- **进度文档同步**：收尾时同步更新 `docs/project-management/superpowers-kanban.md` 与 `docs/project-management/README.md`。

---

### Task 1: `yi-agent-kanban-core` 卡片依赖模型、校验与调度过滤

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs`

**Interfaces:**
- Consumes: existing `Card`, `CardId`, `CardKind`, `CardState`, `Board`
- Produces:
  - `Card.depends_on: Vec<CardId>` (`#[serde(default, skip_serializing_if = "Vec::is_empty")]`)
  - `DependencyStatus` enum (`Satisfied`, `Waiting`, `Failed`, `Cancelled`, `Missing`) with `#[serde(rename_all = "snake_case")]`
  - `DependencyError` enum (`UnknownCard(CardId)`, `NotEditable { id: CardId, state: CardState, kind: CardKind }`, `UnknownDependency(CardId)`, `PreQueuedDependency(CardId)`, `SelfDependency(CardId)`, `Cycle(Vec<CardId>)`)
  - `DependencyItem { id: CardId, title: String, state: Option<CardState>, archived: bool, status: DependencyStatus }`
  - `BlockedByEntry { id: CardId, title: String, state: Option<CardState>, reason: DependencyStatus }`
  - `DependentEntry { id: CardId, title: String, state: CardState }`
  - `Board::set_depends_on(&mut self, id: &CardId, deps: Vec<CardId>) -> Result<Vec<CardId>, DependencyError>`
  - `Board::validate_depends_on(&self, id: &CardId, deps: &[CardId], pending_valid_ids: &HashSet<String>) -> Result<Vec<CardId>, DependencyError>`
  - `Board::is_ready_to_start(&self, card: &Card) -> bool`
  - `Board::dependency_items(&self, card: &Card) -> Vec<DependencyItem>`
  - `Board::blocked_by(&self, card: &Card) -> Vec<BlockedByEntry>`
  - `Board::dependents(&self, id: &CardId) -> Vec<DependentEntry>`
  - `Board::card_display_title(card: &Card) -> String`
  - Updated `Board::next_startable(&self) -> Option<CardId>` (filters by `is_ready_to_start`)

- [ ] **Step 1: Write failing unit tests in `card.rs` and `board.rs`**

In `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`, add tests:
```rust
#[test]
fn old_card_without_depends_on_deserializes_to_empty() {
    let json = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
    let card: Card = serde_json::from_str(json).unwrap();
    assert!(card.depends_on.is_empty());
    let serialized = serde_json::to_string(&card).unwrap();
    assert!(!serialized.contains("depends_on"));
}

#[test]
fn depends_on_survives_round_trip() {
    let json = r#"{"id":"b","spec_path":"b.spec.md","plan_path":"b.plan.md","state":"queued","enqueued_at":"2026-10-01T00:00:00+08:00","order":1,"depends_on":["a"]}"#;
    let card: Card = serde_json::from_str(json).unwrap();
    assert_eq!(card.depends_on, vec![CardId::new("a")]);
    let back: Card = serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
    assert_eq!(back.depends_on, vec![CardId::new("a")]);
}
```

In `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs`, add tests covering:
- `set_depends_on` deduplicates while preserving order;
- rejects self-dependency, unknown dependency, `PreQueued` dependency, non-`Queued` target card, `Merge` target card, 2-node and 3-node cycles with cycle path;
- `next_startable` skips blocked head card and picks next ready card; unlocks blocked card once all deps reach `Done` (including archived `Done`); returns `None` when all queued cards are blocked;
- `dependency_items`, `blocked_by`, and `dependents` accurately report `Satisfied`, `Waiting`, `Failed`, `Cancelled`, and `Missing` (after `purge`).

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core`
Expected: FAIL because `depends_on`, `DependencyStatus`, `DependencyError`, and methods do not exist yet.

- [ ] **Step 3: Implement `depends_on`, validation, derived queries, and `next_startable` filtering**

1. Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub depends_on: Vec<CardId>` to `Card` in `card.rs`, and initialize `depends_on: Vec::new()` in `Board::enqueue`, `Board::enqueue_merge`, `Board::enqueue_prequeued`.
2. Define `DependencyStatus`, `DependencyError` (with `Display` + `std::error::Error`), `DependencyItem`, `BlockedByEntry`, `DependentEntry` in `board.rs`.
3. Implement `validate_depends_on`:
   - Deduplicate `deps` preserving order.
   - Check `dep != id` (`SelfDependency`).
   - Check `dep` exists in `self.cards` (and its `state != CardState::PreQueued`) OR is in `pending_valid_ids`; otherwise return `UnknownDependency` / `PreQueuedDependency`.
   - DFS from each `dep` along `card.depends_on` (within `self.cards`): if `id` is reached, reconstruct the cycle `[id, ..., id]` and return `DependencyError::Cycle(path)`.
4. Implement `set_depends_on`:
   - Lookup `id` (`UnknownCard`), require `card.state == CardState::Queued && card.kind == CardKind::Implementation` (`NotEditable`).
   - Call `validate_depends_on(id, &deps, &HashSet::new())?`, assign deduplicated `Vec<CardId>`, and return it.
5. Implement `card_display_title(card)` (`card.title` non-empty -> `spec_path` filename -> `card.id.0`), `dependency_items(card)`, `blocked_by(card)` (only for `card.state == CardState::Queued`), `is_ready_to_start(card)` (`blocked_by(card).is_empty()`), and `dependents(id)` (all non-archived cards whose `depends_on` contains `id`, sorted by `order`).
6. Update `Board::next_startable(&self)` to `.filter(|card| card.state == CardState::Queued && self.is_ready_to_start(card))`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs
git commit -m "feat(kanban-core): add card depends_on model, DAG validation, and ready-aware scheduling"
```

---

### Task 2: Inbox 投递与两阶段消费支持 `depends_on`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/inbox.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/inbox.rs`

**Interfaces:**
- Consumes: `Board::set_depends_on`, `CardId`, `CardState` from Task 1
- Produces:
  - `inbox::deliver_card_with_deps(state_dir, id, spec, plan, depends_on: &[String]) -> io::Result<()>` (keep `deliver_card` calling it with `&[]`)
  - `inbox::deliver_promote_card_with_deps(state_dir, id, spec, plan, title, depends_on: &[String]) -> io::Result<()>` (keep `deliver_promote_card` calling it with `&[]`)
  - `inbox::pending_non_prequeued_ids(state_dir: &Path) -> HashSet<String>` (used by CLI/IPC pre-delivery validation for same-tick dependencies)
  - Updated `yi_agent_kanban_runner::inbox::consume` with third pass validating & applying `depends_on`, rolling back failed card additions/promotions and rejecting their delivery files into `inbox/rejected/`

- [ ] **Step 1: Write failing tests for inbox delivery & two-phase consume**

In `yi-agent-rs/crates/yi-agent-kanban-core/src/inbox.rs`:
- Test `deliver_card_with_deps` writes `"depends_on"` when non-empty and omits it when empty.
- Test `deliver_promote_card_with_deps` writes `"depends_on"` when non-empty.
- Test `pending_non_prequeued_ids` includes pending implementation/merge/promote deliveries and excludes `prequeued` deliveries.

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/inbox.rs`:
- Test same-tick dependency where delivery `a.json` and `b.json` (with `depends_on: ["a"]`, even when `b` sorts before `a` e.g. `0-child.json` depending on `9-parent.json`) both succeed and `0-child` has `depends_on == ["9-parent"]`.
- Test same-tick dependency where `a.json` is rejected (missing spec file) causes `b.json` (depending on `a`) to be rolled back from `board` and rejected to `inbox/rejected/b.json`.
- Test promote delivery with invalid `depends_on` (e.g. `PreQueued` dep or cycle) restores card to `PreQueued` and rejects `<id>.promote.json`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core inbox && cargo test -p yi-agent-kanban-runner inbox`
Expected: FAIL

- [ ] **Step 3: Implement inbox delivery helpers and `consume` dependency pass**

1. Add `deliver_card_with_deps`, `deliver_promote_card_with_deps`, and `pending_non_prequeued_ids` in `yi-agent-kanban-core/src/inbox.rs`.
2. In `yi-agent-kanban-runner/src/inbox.rs`:
   - Add `#[serde(default)] depends_on: Vec<String>` to `RawDelivery`.
   - When pass 1 (create) or pass 2 (promote) succeeds for a delivery that has non-empty `depends_on`, defer deleting its inbox file until pass 3, and record rollback info (for create: remove newly added card; for promote: snapshot original `Card` before promote so it can be restored verbatim).
   - In pass 3, for each deferred item, call `board.set_depends_on(&id, deps)`:
     - On `Ok(_)`: delete inbox file and record `InboxOutcome { id, result: Ok(()) }`.
     - On `Err(err)`: rollback card mutation on `board`, call `reject_path(&inbox, path)`, and record `InboxOutcome { id, result: Err(err.to_string()) }`.
   - Ensure `Board` has a helper `remove_card(&mut self, id: &CardId)` or `restore_card(&mut self, card: Card)` in `yi-agent-kanban-core/src/board.rs` if needed for clean rollback.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-core && cargo test -p yi-agent-kanban-runner inbox`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs yi-agent-rs/crates/yi-agent-kanban-core/src/inbox.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/inbox.rs
git commit -m "feat(kanban-inbox): support depends_on delivery and same-tick dependency validation"
```

---

### Task 3: Runner Service、`list()` 快照、IPC `card.deps` 与受管契约

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`
- Modify: `yi-agent-rs/kanban/contract/managed-v1.json`

**Interfaces:**
- Consumes: `Board::set_depends_on`, `Board::validate_depends_on`, `Board::dependency_items`, `Board::blocked_by`, `Board::dependents`, `inbox::deliver_card_with_deps`, `inbox::deliver_promote_card_with_deps`, `inbox::pending_non_prequeued_ids`
- Produces:
  - `BoardService::set_deps(&self, card_id: &str, depends_on: Vec<String>) -> Result<Vec<String>, String>`
  - `BoardService::list(&self)` per-card JSON fields: `depends_on`, `dependency_items`, `blocked_by`, `dependents`
  - IPC method `card.deps` (manifest alias `board/setDeps`, `is_write = true`), params `{ "id": String, "depends_on": Vec<String> }`, result `{ "id": String, "depends_on": Vec<String> }`
  - Extended IPC `enqueue` (`board/enqueue`) and `promote` (`board/promote`) optional param `depends_on?: Vec<String>`

- [ ] **Step 1: Write failing tests in `service.rs` and `dispatch.rs`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs`:
- Test `list()` includes `depends_on`, `dependency_items` (including an archived `Done` dependency with `archived: true, status: "satisfied"`), `blocked_by`, and `dependents`.
- Test `set_deps` updates a `Queued` card atomically under `persist::with_board`, rejects non-`Queued` card, and rejects cycles.

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs`:
- Test `card.deps` and `board/setDeps` succeed on `Queued` card, support `request_id` replay via ledger, reject missing params, reject cycles, and reject `Running` cards.
- Test `enqueue` and `promote` with `depends_on` validate before writing inbox and deliver `depends_on` on success.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib service::tests && cargo test -p yi-agent-kanban-runner --lib dispatch::tests`
Expected: FAIL

- [ ] **Step 3: Implement `BoardService::set_deps`, `list()` fields, `dispatch.rs` handlers, and `managed-v1.json`**

1. In `service.rs`:
   - Add `pub fn set_deps(&self, card_id: &str, depends_on: Vec<String>) -> Result<Vec<String>, String>` using `persist::with_board(&self.state_dir, ...)`.
   - In `BoardService::list(&self)`, add `"depends_on"`, `"dependency_items"`, `"blocked_by"`, `"dependents"` to each card JSON object using `board.dependency_items(card)`, `board.blocked_by(card)`, `board.dependents(&card.id)`.
2. In `dispatch.rs`:
   - Add `"board/setDeps" => "card.deps"` to `bare_method`.
   - Add `"card.deps"` to `is_write`.
   - Implement `"card.deps"` arm in `dispatch_in`: parse `id` (or `card_id` fallback if needed, canonical key `"id"` per spec) and `depends_on` array of strings, call `service.set_deps(id, deps)`, return `json!({ "id": id, "depends_on": saved })`.
   - Parse optional `depends_on` array in `"enqueue"` and `"promote"` arms; validate with `board.validate_depends_on(&CardId::new(id), &deps, &pending_non_prequeued_ids(state_dir))` before calling `deliver_card_with_deps` / `deliver_promote_card_with_deps`.
3. In `yi-agent-rs/kanban/contract/managed-v1.json`:
   - Register `cli.deps` (`effect: "Write"`, `requiresProject: true`, `idempotent: false`).
   - Register `ipc["card.deps"]` (`effect: "Write"`, `idempotent: true`).

- [ ] **Step 4: Run tests and contract check**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs yi-agent-rs/kanban/contract/managed-v1.json
git commit -m "feat(kanban-runner): expose card dependencies in list snapshot and card.deps IPC"
```

---

### Task 4: CLI `--depends-on`、`deps` 动词、`list` 阻塞摘要与 Skill 更新

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md`
- Test: `yi-agent-rs/crates/yi-agent/tests/kanban_cli.rs`

**Interfaces:**
- Consumes: `deliver_card_with_deps`, `deliver_promote_card_with_deps`, `pending_non_prequeued_ids`, `Board::validate_depends_on`, `Board::set_depends_on`, `Board::dependency_items`, `Board::blocked_by`, `Board::dependents`, IPC `card.deps`
- Produces:
  - `yi-agent kanban add <spec> <plan> [--depends-on <id>]... [--state-dir <d>]`
  - `yi-agent kanban promote <id> <spec> <plan> [--title <t>] [--depends-on <id>]... [--state-dir <d>]`
  - `yi-agent kanban deps <id> [--add <id>... | --remove <id>... | --set <id>... | --clear] [--state-dir <d>]`
  - `yi-agent kanban list` prints `[waiting: ...]` / `[blocked: ...]` summary on blocked queued cards

- [ ] **Step 1: Write failing CLI unit & integration tests**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs` tests:
- Parse `add a.spec.md a.plan.md --depends-on x --depends-on y` and `promote p a.spec.md a.plan.md --depends-on x`.
- Parse `deps <id>`, `deps <id> --add a --add b`, `deps <id> --remove a`, `deps <id> --set a b`, `deps <id> --clear`, and reject conflicting flags (e.g. `--add` + `--clear`).
- Execute `cmd_add` / `cmd_promote` with invalid dep (missing / `PreQueued`) -> non-zero exit & no inbox file written; valid dep -> inbox file contains `depends_on`.
- Execute `cmd_deps` read/add/remove/set/clear against offline `board.json` and verify output & persisted `depends_on`.
- Execute `cmd_list` with blocked queued cards (waiting & failed dep) and verify output contains `[waiting: ...]` / `[blocked: ...]`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib cli::tests`
Expected: FAIL

- [ ] **Step 3: Implement CLI parsing, execution, `list` formatting, and skill docs**

1. Update `USAGE` and `Command` enum in `cli.rs` (`Add { ..., depends_on: Vec<String> }`, `Promote { ..., depends_on: Vec<String> }`, `Deps { card_id: String, op: DepsOp, state_dir: PathBuf }`).
2. Implement `cmd_deps`:
   - Read-only mode: read `board.json`, print `depends_on` (with status & state) and `dependents`.
   - Write mode (`Add` / `Remove` / `Set` / `Clear`): compute target `depends_on` list from current card, then try online IPC `card.deps` first (mirroring `cmd_state`), falling back to `persist::with_board` offline lock when daemon is not running.
3. Update `cmd_add` and `cmd_promote` to pre-validate `depends_on` against `board.json` + `pending_non_prequeued_ids(state_dir)` and call `deliver_card_with_deps` / `deliver_promote_card_with_deps`.
4. Update `cmd_list` to append `[waiting: <id> (<state>), ...]` or `[blocked: <id> (<reason>), ...]` for queued cards with non-empty `blocked_by`.
5. Update `yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md` command table and usage section with `--depends-on` and `deps`.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-kanban-runner --lib cli::tests && cargo test -p yi-agent --test kanban_cli`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/cli.rs yi-agent-rs/crates/yi-agent-skills/src/assets/superpowers-kanban/SKILL.md yi-agent-rs/crates/yi-agent/tests/kanban_cli.rs
git commit -m "feat(kanban-cli): add --depends-on, deps subcommand, and blocked summary in list"
```

---

### Task 5: `yi-agent-app-server` 透传 `kanban/setDeps` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs`

**Interfaces:**
- Consumes: runner IPC `card.deps`, `crate::kanban_rpc::query_project_command`
- Produces: RPC method `kanban/setDeps` requiring `Scope::Control`, params `{ project: string, card_id: string, depends_on: string[] }`, forwarding `{ id: card_id, depends_on }` to daemon `card.deps`

- [ ] **Step 1: Write failing RPC tests**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs` (or unit tests in `rpc/kanban.rs`):
- Test `kanban/setDeps` rejects `Observe` scope with `insufficient_scope`.
- Test `kanban/setDeps` rejects missing/invalid `project`, `card_id`, or non-array `depends_on`.
- Test `kanban/setDeps` rejects unregistered workspace project.
- Test `kanban/setDeps` forwards `{ "id": card_id, "depends_on": [...] }` to the project daemon socket method `card.deps` and returns daemon response.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server kanban`
Expected: FAIL

- [ ] **Step 3: Implement `kanban/setDeps` arm in `rpc/kanban.rs`**

Follow the exact structure of `"kanban/mergeRequest" | "kanban/mergeCancel"` in `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`:
- Enforce `state.client_scope < Scope::Control`.
- Validate `project` (non-empty string, registered in `state.workspaces`), `card_id` (non-empty string), and `depends_on` (JSON array of non-empty strings).
- Call `query_project_command(Path::new(&project), switch_on, "card.deps", &json!({ "id": card_id, "depends_on": depends_on }), BOARD_TIMEOUT)` inside `tokio::task::spawn_blocking`.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server kanban`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs yi-agent-rs/crates/yi-agent-app-server/src/server/tests/kanban.rs
git commit -m "feat(app-server): add kanban/setDeps RPC forwarding to project kanban daemon"
```

---

### Task 6: 桌面端数据层、i18n 与卡片列表可视化（状态徽章、依赖摘要、下游角标、关联高亮）

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Modify: `desktop/src/lib/kanbanColumns.test.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/common.ts`
- Modify: `desktop/src/lib/i18n/messages/en/common.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/kanban.ts`
- Modify: `desktop/src/lib/i18n/messages/en/kanban.ts`
- Modify: `desktop/src/components/KanbanCardItem.tsx`
- Modify: `desktop/src/components/KanbanCardItem.test.tsx`
- Modify: `desktop/src/components/MobileKanbanView.tsx`
- Modify: `desktop/src/components/MobileKanbanView.test.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `list` snapshot fields `depends_on`, `dependency_items`, `blocked_by`, `dependents`
- Produces:
  - `KanbanDependencyStatus = "satisfied" | "waiting" | "failed" | "cancelled" | "missing"`
  - `KanbanDependencyItem`, `KanbanBlockedByEntry`, `KanbanDependentEntry` types on `KanbanCard`
  - `cardStatusMeta(card)` distinguishing ready `queued`, waiting `queued` (`needsAttention: false`), and abnormal blocked `queued` (`tone: "danger"`, `needsAttention: true`)
  - `cardDependencySummary(card)` helper returning `{ text: string; tooltip: string; abnormal: boolean } | null`
  - `eligibleDependencyCandidates(card: KanbanCard, allCards: KanbanCard[]): KanbanCard[]` (filters self, `pre_queued`, existing deps, and any candidate that would introduce a cycle)
  - Visual rendering in `KanbanCardItem` & `MobileKanbanView`: status badge, compact dependency summary line, `blocking N` badge for unfinished cards with dependents, and soft relation highlight when selected card is a direct upstream/downstream neighbor

- [ ] **Step 1: Write failing tests in `kanbanColumns.test.ts`, `KanbanCardItem.test.tsx`, `MobileKanbanView.test.tsx`**

- Test `toCards` parses `depends_on`, `dependency_items`, `blocked_by`, `dependents` and defaults safely to `[]` when omitted.
- Test `cardStatusMeta` for:
  - ready `queued` -> neutral, `needsAttention: false`;
  - waiting `queued` -> waiting label, neutral, `needsAttention: false`;
  - failed/cancelled/missing blocked `queued` -> danger, `needsAttention: true`.
- Test `eligibleDependencyCandidates` excludes self, `pre_queued`, already-added deps, and transitive cycles (`A -> B -> C`, editing `A` excludes `B` and `C`).
- Test `KanbanCardItem` & `MobileKanbanView` render dependency summary line, abnormal danger highlight, downstream blocking count badge, and relation highlight styling.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts src/components/KanbanCardItem.test.tsx src/components/MobileKanbanView.test.tsx`
Expected: FAIL

- [ ] **Step 3: Implement data model, i18n keys, and list card visualizations**

1. Add new zh/en i18n keys in `common.ts` (status labels for waiting/failed/cancelled/missing/blocked) and `kanban.ts` (summary copy, blocking count badge, drawer dependency section copy).
2. Update `desktop/src/lib/kanbanColumns.ts` with new types, `toCards` parsing, `cardStatusMeta` queued sub-states, `cardDependencySummary`, and `eligibleDependencyCandidates`.
3. Update `KanbanCardItem.tsx` and `MobileKanbanView.tsx` to accept optional `related?: "upstream" | "downstream" | null`, render the waiting icon/badge, compact dependency summary line, unfinished downstream count badge, and subtle border highlight when `related` is set.
4. Update `ProjectKanban.tsx` to compute direct upstream/downstream relation of `selectedCard` and pass `related` down to `KanbanCardItem` and `MobileKanbanView`.

- [ ] **Step 4: Run tests**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts src/components/KanbanCardItem.test.tsx src/components/MobileKanbanView.test.tsx src/components/ProjectKanban.test.tsx src/lib/i18n/i18n.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts desktop/src/lib/i18n/ desktop/src/components/KanbanCardItem.tsx desktop/src/components/KanbanCardItem.test.tsx desktop/src/components/MobileKanbanView.tsx desktop/src/components/MobileKanbanView.test.tsx desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop-kanban): visualize card dependency status, blocking badges, and neighbor highlight"
```

---

### Task 7: 桌面端详情抽屉依赖编辑、TUI 依赖展示、视觉截图验收与进度更新

**Files:**
- Modify: `desktop/src/components/KanbanCardDrawer.tsx`
- Modify: `desktop/src/components/KanbanCardDrawer.test.tsx`
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/kanban_popup.rs`
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: `kanban/setDeps` RPC (Task 5), `eligibleDependencyCandidates` (Task 6), `list` snapshot dependency fields (Task 3)
- Produces:
  - `KanbanCardDrawerProps`: `allCards: KanbanCard[]`, `onSelectCard?: (cardId: string) => void`, `onSetDeps?: (cardId: string, dependsOn: string[]) => Promise<void>`
  - Drawer "Dependencies" section with upstream list (click-to-jump, archived/missing badges, add/remove controls when `queued && implementation`, read-only otherwise) and downstream list (click-to-jump)
  - TUI `KanbanCardView` dependency fields + `[等前置]` / `[前置异常]` badges in board list + upstream/downstream sections in detail view

- [ ] **Step 1: Write failing tests for Drawer and TUI**

In `desktop/src/components/KanbanCardDrawer.test.tsx`:
- Renders upstream `dependencyItems` (including archived satisfied and missing/failed items) and downstream `dependents`.
- Clicking a visible upstream or downstream item invokes `onSelectCard(targetId)`.
- When `card.state === "queued" && card.kind === "implementation"`, shows remove buttons and searchable "+ Add dependency" selector (excluding self, `pre_queued`, existing, and cyclic candidates); adding/removing invokes `onSetDeps(card.id, nextIds)` and displays inline error on rejection.
- When `card.state !== "queued"` or `card.kind === "merge"`, hides add/remove controls (read-only).

In `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs` and `kanban_popup.rs`:
- Online & offline snapshot parsing populates `depends_on`, `dependency_items`, `blocked_by`, `dependents`.
- Board list renders `[等前置]` / `[前置异常]` markers; detail view renders upstream and downstream dependency lines.

- [ ] **Step 2: Run tests to verify failure**

Run:
- `cd desktop && npx vitest run src/components/KanbanCardDrawer.test.tsx src/components/ProjectKanban.test.tsx`
- `cd yi-agent-rs && cargo test -p yi-agent tui::kanban`
Expected: FAIL

- [ ] **Step 3: Implement Drawer dependency editor, `ProjectKanban` RPC wiring, and TUI rendering**

1. In `KanbanCardDrawer.tsx`:
   - Add Dependencies section after detail/status section and before paths section.
   - Render upstream items with status badge + jump button (when target exists in `allCards`) or static archived/missing badge.
   - For editable cards (`state === "queued" && kind === "implementation"`), render per-item remove button and searchable candidate picker powered by `eligibleDependencyCandidates(card, allCards)`.
   - Track `depsBusy` and `depsError` locally, reset on `card?.id` change.
   - Render downstream `dependents` list with click-to-jump.
2. In `ProjectKanban.tsx`:
   - Wire `handleSetDeps(cardId, dependsOn)` calling `call("kanban/setDeps", { project, card_id: cardId, depends_on: dependsOn })` and then `refresh()`.
   - Pass `allCards`, `onSelectCard={setSelectedCardId}`, `onSetDeps={handleSetDeps}` to `KanbanCardDrawer`.
3. In `kanban_client.rs` & `kanban_popup.rs`:
   - Parse `depends_on`, `dependency_items`, `blocked_by`, `dependents` on both online JSON and offline `Board` paths.
   - Render `[等前置]` / `[前置异常]` in list items and dependency sections in `KanbanView::Detail`.

- [ ] **Step 4: Run all tests, UI screenshot check, and full CI**

1. Run desktop tests: `cd desktop && npm test`
2. Run UI screenshot verification (`ui-screenshot` skill) on the kanban fixture with waiting, abnormal-blocked, and downstream-blocking cards to inspect layout and contrast.
3. Update `docs/project-management/superpowers-kanban.md` and `docs/project-management/README.md` with verifiable completion criteria.
4. Run formatting & full CI gate:
   - `cd yi-agent-rs && cargo fmt --all && just ci`
   Expected: ALL PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/ yi-agent-rs/crates/yi-agent/src/tui/ docs/project-management/
git commit -m "feat(kanban): add drawer dependency editor, TUI dependency display, and project docs"
```
