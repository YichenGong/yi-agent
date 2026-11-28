# Kanban Done Column Collapse (Default 10 + Expand) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sort the desktop kanban "已完成" (`done`) column newest-first by completion time, default to showing at most 10 cards, and provide an expand/collapse toggle when more than 10 completed cards exist.

**Architecture:** Expose `enqueued_at` and `terminal_at` (RFC3339 strings) on each card in `BoardService::list()` (`yi-agent-kanban-runner`), parse and sort `done` cards descending by `terminalAt ?? enqueuedAt` (with reverse-input fallback for older daemons) in `desktop/src/lib/kanbanColumns.ts`, and add a per-project collapsible toggle in `desktop/src/components/ProjectKanban.tsx`.

**Tech Stack:** Rust (`yi-agent-kanban-runner`, `chrono`, `serde_json`), TypeScript / React / Vitest / Testing Library (`desktop`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-11-29-kanban-done-collapse-design.md`
- Constant value: `DONE_COLLAPSED_LIMIT = 10`
- Exact UI copy:
  - Collapsed button: `展开其余 ${hiddenCount} 张`
  - Expanded button: `收起`
  - Column header count stays total: `已完成 (${columns.done.length})`
- Only the `done` column is sorted and collapsible; `queued`, `doing`, and `needDecision` keep input order and never collapse.
- Do not modify `yi-agent-rs/kanban/ui/`.
- Do not add `Co-Authored-By:` lines to commit messages.
- Before final completion, run `cd desktop && npm test && npm run build` and `cd yi-agent-rs && cargo fmt --all && just ci`.

---

### Task 1: Expose `enqueued_at` and `terminal_at` in `BoardService::list()`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs:2813-2834`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` (unit test module)

**Interfaces:**
- Produces: JSON card fields in `BoardService::list()["cards"][i]`:
  - `"enqueued_at": string` (RFC3339, always present)
  - `"terminal_at": string | null` (RFC3339 when `card.terminal_at` is `Some`, `null` otherwise)

- [ ] **Step 1: Write the failing test in `service.rs`**

Locate the existing `list_*` tests around line 4265 of `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` and add:

```rust
    /// `list` 透出 `enqueued_at` 与 `terminal_at`：桌面端靠它们把「已完成」列按最新完成在前排序。
    #[test]
    fn list_exposes_enqueued_at_and_terminal_at_as_rfc3339() {
        let dir = tempfile::tempdir().unwrap();
        let project = project_with_worktree(dir.path());
        let service = service_with_card(&project);
        service.enqueue_card_for_test("card-2");
        service
            .set_state("card-1", CardState::Done, None)
            .unwrap();

        let cards = service.list()["cards"].as_array().unwrap().clone();
        let card = |id: &str| {
            cards
                .iter()
                .find(|entry| entry["id"] == id)
                .unwrap_or_else(|| panic!("card {id} missing from list"))
        };

        let done = card("card-1");
        let queued = card("card-2");

        for entry in [done, queued] {
            let enqueued = entry["enqueued_at"]
                .as_str()
                .expect("enqueued_at must be an RFC3339 string");
            chrono::DateTime::parse_from_rfc3339(enqueued)
                .expect("enqueued_at must parse as RFC3339");
        }

        let terminal = done["terminal_at"]
            .as_str()
            .expect("terminal card must expose terminal_at");
        chrono::DateTime::parse_from_rfc3339(terminal)
            .expect("terminal_at must parse as RFC3339");
        assert!(
            queued["terminal_at"].is_null(),
            "non-terminal card must report null terminal_at"
        );
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner list_exposes_enqueued_at_and_terminal_at_as_rfc3339
```
Expected: FAIL (`enqueued_at must be an RFC3339 string`).

- [ ] **Step 3: Add `enqueued_at` and `terminal_at` to `BoardService::list()`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs` inside `BoardService::list()`'s `cards` mapping (right next to `"merge_queued_at"`):

```rust
                "enqueued_at": card.enqueued_at.to_rfc3339(),
                "terminal_at": card.terminal_at.map(|at| at.to_rfc3339()),
```

- [ ] **Step 4: Run the test and crate suite to verify it passes**

Run:
```bash
cd yi-agent-rs && cargo test -p yi-agent-kanban-runner list_exposes_enqueued_at_and_terminal_at_as_rfc3339
```
Expected: PASS.

- [ ] **Step 5: Format and commit**

```bash
cd yi-agent-rs && cargo fmt --all && cd ..
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/service.rs
git commit -m "feat(kanban): expose enqueued_at and terminal_at in board list"
```

---

### Task 2: Sort `done` column newest-first and add `visibleDoneCards` in `kanbanColumns.ts`

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Test: `desktop/src/lib/kanbanColumns.test.ts`

**Interfaces:**
- Consumes: `enqueued_at` and `terminal_at` from `kanban/board` card JSON (both optional for backward compatibility with older daemons).
- Produces:
  - `export const DONE_COLLAPSED_LIMIT = 10;`
  - `KanbanCard.enqueuedAt?: string`
  - `KanbanCard.terminalAt?: string`
  - `export function boardColumns(cards: KanbanCard[]): Record<KanbanColumn, KanbanCard[]>` (sorts `done` newest-first)
  - `export function visibleDoneCards(done: KanbanCard[], expanded: boolean): KanbanCard[]`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/kanbanColumns.test.ts`**

Update the import block in `desktop/src/lib/kanbanColumns.test.ts` to also import `DONE_COLLAPSED_LIMIT` and `visibleDoneCards`, and add tests covering timestamp parsing, `done` sorting, fallback ordering, and `visibleDoneCards`:

```ts
  it("解析 enqueued_at 与 terminal_at，空白或非字符串归为 undefined", () => {
    const cards = toCards({
      cards: [
        {
          id: "a",
          state: "done",
          enqueued_at: "2026-11-29T09:00:00+08:00",
          terminal_at: "2026-11-29T10:00:00+08:00",
        },
        {
          id: "b",
          state: "done",
          enqueued_at: "   ",
          terminal_at: null,
        },
        {
          id: "c",
          state: "done",
          enqueued_at: 123,
          terminal_at: false,
        },
      ],
    });
    expect(cards.map((c) => [c.enqueuedAt, c.terminalAt])).toEqual([
      ["2026-11-29T09:00:00+08:00", "2026-11-29T10:00:00+08:00"],
      [undefined, undefined],
      [undefined, undefined],
    ]);
  });
```

Inside `describe("boardColumns", ...)`:

```ts
  it("done 列按 terminal_at 倒序（最新完成在前），跨时区按绝对时刻比较", () => {
    const cards = toCards({
      cards: [
        { id: "old", state: "done", terminal_at: "2026-11-29T10:00:00+08:00" }, // 02:00 UTC
        { id: "newest", state: "failed", terminal_at: "2026-11-29T03:00:00Z" }, // 03:00 UTC
        { id: "mid", state: "cancelled", terminal_at: "2026-11-29T10:30:00+08:00" }, // 02:30 UTC
      ],
    });
    expect(boardColumns(cards).done.map((c) => c.id)).toEqual([
      "newest",
      "mid",
      "old",
    ]);
  });

  it("done 列缺少 terminal_at 时回退到 enqueued_at，且有时间的排在无时间之前", () => {
    const cards = toCards({
      cards: [
        { id: "no-time-1", state: "done" },
        { id: "enqueued-only", state: "done", enqueued_at: "2026-11-29T11:00:00+08:00" },
        { id: "with-terminal", state: "done", enqueued_at: "2026-11-29T09:00:00+08:00", terminal_at: "2026-11-29T12:00:00+08:00" },
        { id: "no-time-2", state: "done" },
      ],
    });
    expect(boardColumns(cards).done.map((c) => c.id)).toEqual([
      "with-terminal",
      "enqueued-only",
      "no-time-2",
      "no-time-1",
    ]);
  });

  it("旧 daemon 无时间字段时，done 列按原顺序倒序兜底（后入队在前）", () => {
    const cards = toCards({
      cards: [
        { id: "first", state: "done" },
        { id: "second", state: "done" },
        { id: "third", state: "done" },
      ],
    });
    expect(boardColumns(cards).done.map((c) => c.id)).toEqual([
      "third",
      "second",
      "first",
    ]);
  });
```

And a new `describe("visibleDoneCards", ...)`:

```ts
describe("visibleDoneCards", () => {
  const makeDone = (count: number) =>
    toCards({
      cards: Array.from({ length: count }, (_, i) => ({
        id: `d-${i + 1}`,
        state: "done",
      })),
    });

  it("默认上限为 10", () => {
    expect(DONE_COLLAPSED_LIMIT).toBe(10);
  });

  it("未超过 10 张时折叠与展开返回全部", () => {
    const empty = makeDone(0);
    expect(visibleDoneCards(empty, false)).toEqual([]);
    const ten = makeDone(10);
    expect(visibleDoneCards(ten, false)).toHaveLength(10);
    expect(visibleDoneCards(ten, true)).toHaveLength(10);
  });

  it("超过 10 张时折叠返回前 10 张，展开返回全部", () => {
    const eleven = makeDone(11);
    expect(visibleDoneCards(eleven, false).map((c) => c.id)).toEqual(
      eleven.slice(0, 10).map((c) => c.id),
    );
    expect(visibleDoneCards(eleven, true)).toHaveLength(11);
  });
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/lib/kanbanColumns.test.ts
```
Expected: FAIL (`DONE_COLLAPSED_LIMIT` / `visibleDoneCards` not exported, `done` column not sorted).

- [ ] **Step 3: Implement parsing, `done` sorting, and `visibleDoneCards` in `desktop/src/lib/kanbanColumns.ts`**

1. Add `DONE_COLLAPSED_LIMIT = 10` near the top exports.
2. Add optional `enqueuedAt?: string` and `terminalAt?: string` to `KanbanCard`.
3. In `toCards`, populate:
   ```ts
   enqueuedAt: nonEmptyString(record.enqueued_at),
   terminalAt: nonEmptyString(record.terminal_at),
   ```
4. Add timestamp parsing helper and update `boardColumns`:
   ```ts
   function parseTimestampMs(raw: string | undefined): number | null {
     if (raw === undefined) return null;
     const ms = Date.parse(raw);
     return Number.isFinite(ms) ? ms : null;
   }

   function doneTimestampMs(card: KanbanCard): number | null {
     return parseTimestampMs(card.terminalAt) ?? parseTimestampMs(card.enqueuedAt);
   }
   ```
   In `boardColumns(cards)`:
   ```ts
   const doneIndexed: Array<{ card: KanbanCard; index: number; ms: number | null }> = [];
   for (let index = 0; index < cards.length; index += 1) {
     const card = cards[index];
     if (card.column === "done") {
       doneIndexed.push({ card, index, ms: doneTimestampMs(card) });
     } else {
       columns[card.column].push(card);
     }
   }
   doneIndexed.sort((left, right) => {
     if (left.ms !== null && right.ms !== null && left.ms !== right.ms) {
       return right.ms - left.ms;
     }
     if (left.ms !== null && right.ms === null) return -1;
     if (left.ms === null && right.ms !== null) return 1;
     return right.index - left.index;
   });
   columns.done = doneIndexed.map((item) => item.card);
   ```
5. Export `visibleDoneCards`:
   ```ts
   export function visibleDoneCards(
     done: KanbanCard[],
     expanded: boolean,
   ): KanbanCard[] {
     return expanded ? done : done.slice(0, DONE_COLLAPSED_LIMIT);
   }
   ```
6. Update the file header comment in `desktop/src/lib/kanbanColumns.ts` so it accurately reflects that `queued` / `doing` / `needDecision` keep input order while `done` is sorted newest-first.

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cd desktop && npx vitest run src/lib/kanbanColumns.test.ts
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts
git commit -m "feat(desktop): sort kanban done column newest-first and add collapse helper"
```

---

### Task 3: Collapse "已完成" column to 10 cards by default with expand/collapse button in `ProjectKanban.tsx`

**Files:**
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Test: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `DONE_COLLAPSED_LIMIT` and `visibleDoneCards` from `../lib/kanbanColumns`.
- Produces: Collapsible "已完成" column in `ProjectKanban` with toggle button (`展开其余 N 张` / `收起`) and project/enabled reset behavior.

- [ ] **Step 1: Write failing component tests in `desktop/src/components/ProjectKanban.test.tsx`**

Add tests inside `describe("ProjectKanban", ...)`:

```tsx
  it("已完成列超过 10 张时默认只展示最新 10 张，可展开全部并收起", async () => {
    // 故意按旧到新顺序传入，验证界面展示的是最新完成的 10 张（#12..#3）。
    const doneCards = Array.from({ length: 12 }, (_, i) => {
      const n = i + 1;
      const minute = String(n).padStart(2, "0");
      return {
        id: `d-${n}`,
        title: `已完成卡 #${n}`,
        state: "done",
        terminal_at: `2026-11-29T10:${minute}:00+08:00`,
      };
    });
    const call = boardWith(doneCards);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    // 列头与顶部计数始终反映总数 12。
    expect(await screen.findByText("已完成 (12)")).toBeTruthy();
    expect(screen.getByText("12 张卡")).toBeTruthy();

    // 默认展示最新 10 张（#12 到 #3），最早的 #1、#2 被折叠。
    expect(screen.getByText("已完成卡 #12")).toBeTruthy();
    expect(screen.getByText("已完成卡 #3")).toBeTruthy();
    expect(screen.queryByText("已完成卡 #2")).toBeNull();
    expect(screen.queryByText("已完成卡 #1")).toBeNull();

    // 点击展开其余 2 张 → 全部 12 张可见，按钮变为「收起」。
    fireEvent.click(screen.getByRole("button", { name: "展开其余 2 张" }));
    expect(screen.getByText("已完成卡 #2")).toBeTruthy();
    expect(screen.getByText("已完成卡 #1")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /展开其余/ })).toBeNull();

    // 再次点击「收起」→ 回到最新 10 张。
    fireEvent.click(screen.getByRole("button", { name: "收起" }));
    expect(screen.getByText("已完成卡 #12")).toBeTruthy();
    expect(screen.queryByText("已完成卡 #1")).toBeNull();
    expect(screen.getByRole("button", { name: "展开其余 2 张" })).toBeTruthy();
  });

  it("已完成列不超过 10 张时不显示展开/收起按钮", async () => {
    const doneCards = Array.from({ length: 10 }, (_, i) => ({
      id: `d-${i + 1}`,
      title: `已完成卡 #${i + 1}`,
      state: "done",
    }));
    const call = boardWith(doneCards);
    render(<ProjectKanban enabled project="/proj/a" call={call} />);

    expect(await screen.findByText("已完成 (10)")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /展开其余/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "收起" })).toBeNull();
  });

  it("切换项目后已完成列重置为折叠态", async () => {
    const makeDone = (prefix: string) =>
      Array.from({ length: 11 }, (_, i) => ({
        id: `${prefix}-${i + 1}`,
        title: `${prefix} 卡 #${i + 1}`,
        state: "done",
        terminal_at: `2026-11-29T10:${String(i + 1).padStart(2, "0")}:00+08:00`,
      }));
    const call = vi
      .fn()
      .mockImplementation(async (_method: string, params: unknown) => {
        const project = (params as { project?: string })?.project;
        return {
          state: "ok",
          board: { cards: makeDone(project === "/proj/b" ? "B" : "A") },
        };
      });

    const { rerender } = render(
      <ProjectKanban enabled project="/proj/a" call={call} />,
    );
    fireEvent.click(await screen.findByRole("button", { name: "展开其余 1 张" }));
    expect(screen.getByText("A 卡 #1")).toBeTruthy();

    rerender(<ProjectKanban enabled project="/proj/b" call={call} />);
    expect(await screen.findByText("B 卡 #11")).toBeTruthy();
    expect(screen.queryByText("B 卡 #1")).toBeNull();
    expect(screen.getByRole("button", { name: "展开其余 1 张" })).toBeTruthy();
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/ProjectKanban.test.tsx
```
Expected: FAIL (`已完成卡 #2` is present when collapsed, button `展开其余 2 张` not found).

- [ ] **Step 3: Implement the collapsible "已完成" column in `desktop/src/components/ProjectKanban.tsx`**

1. Import `DONE_COLLAPSED_LIMIT` and `visibleDoneCards` from `../lib/kanbanColumns`.
2. Add state:
   ```ts
   const [doneExpanded, setDoneExpanded] = useState(false);
   ```
3. Reset `setDoneExpanded(false)` in both existing reset `useEffect` hooks (`[project]` and `[enabled]` when `!enabled`).
4. In the column rendering loop:
   ```tsx
   {COLUMN_ORDER.map((column) => {
     const allCards = columns[column];
     const isDone = column === "done";
     const shownCards = isDone
       ? visibleDoneCards(allCards, doneExpanded)
       : allCards;
     const hiddenCount = isDone
       ? Math.max(0, allCards.length - DONE_COLLAPSED_LIMIT)
       : 0;
     return (
       <div
         key={column}
         className="flex min-h-36 min-w-0 flex-col rounded-md border border-line bg-raised/30 p-2.5"
       >
         <div className="mb-2 flex items-baseline justify-between text-xs font-medium text-fg-muted">
           <span>
             {COLUMN_TITLES[column]} ({allCards.length})
           </span>
         </div>
         {allCards.length === 0 ? (
           <p className="py-4 text-center text-xs text-fg-muted">暂无任务</p>
         ) : (
           <>
             <ul className="space-y-1.5">
               {shownCards.map((card) => (
                 <li
                   key={card.id}
                   className="rounded border border-line bg-surface px-2 py-1.5 text-xs"
                 >
                   {/*
                     标题单独一个按钮：整张卡外面不能是按钮，否则合并 /
                     取消排队这些按钮会嵌在里面（非法的 <button> 嵌套）。
                   */}
                   <button
                     type="button"
                     disabled={!card.threadId || !onOpenThread}
                     onClick={() =>
                       card.threadId && onOpenThread?.(card.threadId)
                     }
                     className="w-full truncate text-left text-xs hover:underline disabled:cursor-default disabled:no-underline"
                     title={card.title}
                   >
                     {card.title}
                     {card.stale ? " · 已失联" : ""}
                   </button>
                   {renderCardActions(card)}
                 </li>
               ))}
             </ul>
             {hiddenCount > 0 && (
               <button
                 type="button"
                 onClick={() => setDoneExpanded((prev) => !prev)}
                 className="mt-2 w-full rounded border border-line px-2 py-1 text-center text-[11px] text-fg-muted hover:bg-raised hover:text-fg"
               >
                 {doneExpanded ? "收起" : `展开其余 ${hiddenCount} 张`}
               </button>
             )}
           </>
         )}
       </div>
     );
   })}
   ```

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cd desktop && npx vitest run src/components/ProjectKanban.test.tsx
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): collapse kanban done column to 10 newest cards with toggle"
```

---

### Task 4: Full verification

**Files:**
- Verify only (no code edits expected unless a check fails).

- [ ] **Step 1: Run desktop unit tests and production build**

```bash
cd desktop && npm test && npm run build
```
Expected: All tests pass, `dist/` builds cleanly with zero TypeScript errors.

- [ ] **Step 2: Run Rust formatting and full CI gate**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `just ci` passes completely.
