# Mobile Kanban UI/UX Redesign Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Redesign the mobile (`isMobile === true`) Kanban board into a full-width single-column grouped layout with a pinned status summary strip, readable wrapped card titles, explicit status badges, and thumb-friendly action buttons while keeping the desktop 4-column layout byte-for-byte unchanged.

**Architecture:** Extract a pure status-label helper `cardStatusLabel` in `desktop/src/lib/kanbanColumns.ts`, build a dedicated `MobileKanbanView` component for mobile rendering and local UI state (collapsible sections + scroll-to-section), wire `isMobile` through `ProjectKanban` and `MergeBlockBanner`, and pass the existing `isMobile` flag from `App.tsx`.

**Tech Stack:** React 19, TypeScript, Tailwind CSS v4, Vitest + Testing Library (jsdom).

## Global Constraints

- Desktop layout (`isMobile` omitted or `false`) MUST remain byte-for-byte unchanged; all existing tests in `ProjectKanban.test.tsx` and `kanbanColumns.test.ts` must keep passing without modification.
- Column order on mobile MUST stay identical to `COLUMN_ORDER`: `排队中 → 进行中 → 待处理 → 已完成` (`queued`, `doing`, `needDecision`, `done`).
- No nested `<button>` elements inside cards (title button and merge/cancel action buttons must be siblings).
- Do not modify any Rust backend or RPC protocol.
- Do not add `Co-Authored-By` lines to commits.

---

### Task 1: Add `cardStatusLabel` pure helper to `kanbanColumns.ts`

**Files:**
- Modify: `desktop/src/lib/kanbanColumns.ts`
- Test: `desktop/src/lib/kanbanColumns.test.ts`

**Interfaces:**
- Consumes: `KanbanCard` from `desktop/src/lib/kanbanColumns.ts`
- Produces: `export function cardStatusLabel(card: KanbanCard): string`

- [ ] **Step 1: Write the failing unit tests in `desktop/src/lib/kanbanColumns.test.ts`**

Append the following test suite to `desktop/src/lib/kanbanColumns.test.ts` (and add `cardStatusLabel` to the import list from `./kanbanColumns`):

```ts
describe("cardStatusLabel", () => {
  const cardOf = (overrides: Partial<KanbanCard>): KanbanCard => ({
    id: "c1",
    title: "测试卡",
    state: "running",
    column: "doing",
    stale: false,
    merging: false,
    ...overrides,
  });

  it("覆盖全部九种状态与 merging / stale / mergeQueuePosition 组合", () => {
    expect(cardStatusLabel(cardOf({ state: "running", merging: true }))).toBe("合并中");
    expect(
      cardStatusLabel(cardOf({ state: "merge_queued", mergeQueuePosition: 2 })),
    ).toBe("合并队列 #2");
    expect(cardStatusLabel(cardOf({ state: "merge_queued" }))).toBe("合并排队中");
    expect(cardStatusLabel(cardOf({ state: "pre_queued", column: "queued" }))).toBe(
      "待入队",
    );
    expect(cardStatusLabel(cardOf({ state: "queued", column: "queued" }))).toBe("排队中");
    expect(cardStatusLabel(cardOf({ state: "running" }))).toBe("执行中");
    expect(cardStatusLabel(cardOf({ state: "running", stale: true }))).toBe(
      "执行中 · 已失联",
    );
    expect(
      cardStatusLabel(cardOf({ state: "needs_you", column: "needDecision" })),
    ).toBe("需要处理");
    expect(
      cardStatusLabel(cardOf({ state: "awaiting_merge", column: "needDecision" })),
    ).toBe("待合并");
    expect(cardStatusLabel(cardOf({ state: "done", column: "done" }))).toBe("已完成");
    expect(cardStatusLabel(cardOf({ state: "failed", column: "done" }))).toBe("失败");
    expect(cardStatusLabel(cardOf({ state: "cancelled", column: "done" }))).toBe(
      "已取消",
    );
    expect(cardStatusLabel(cardOf({ state: "unknown_future_state" }))).toBe("进行中");
    expect(
      cardStatusLabel(cardOf({ state: "unknown_future_state", stale: true })),
    ).toBe("进行中 · 已失联");
  });
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: FAIL because `cardStatusLabel` is not exported from `./kanbanColumns`.

- [ ] **Step 3: Implement `cardStatusLabel` in `desktop/src/lib/kanbanColumns.ts`**

Append to `desktop/src/lib/kanbanColumns.ts`:

```ts
/**
 * 手机端单列卡片的状态副标签：区分同列内的不同子状态。
 */
export function cardStatusLabel(card: KanbanCard): string {
  if (card.merging) return "合并中";
  if (card.state === "merge_queued") {
    return card.mergeQueuePosition != null
      ? `合并队列 #${card.mergeQueuePosition}`
      : "合并排队中";
  }
  switch (card.state) {
    case "pre_queued":
      return "待入队";
    case "queued":
      return "排队中";
    case "running":
      return card.stale ? "执行中 · 已失联" : "执行中";
    case "needs_you":
      return "需要处理";
    case "awaiting_merge":
      return "待合并";
    case "done":
      return "已完成";
    case "failed":
      return "失败";
    case "cancelled":
      return "已取消";
    default:
      return card.stale ? "进行中 · 已失联" : "进行中";
  }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: PASS (all existing + new `cardStatusLabel` tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts
git commit -m "feat(desktop): add cardStatusLabel helper for mobile kanban cards"
```

---

### Task 2: Create `MobileKanbanView` component

**Files:**
- Create: `desktop/src/components/MobileKanbanView.tsx`
- Test: `desktop/src/components/MobileKanbanView.test.tsx`

**Interfaces:**
- Consumes:
  - `COLUMN_ORDER`, `COLUMN_TITLES`, `DONE_COLLAPSED_LIMIT`, `KanbanCard`, `KanbanColumn`, `cardStatusLabel`, `visibleDoneCards` from `../lib/kanbanColumns`
- Produces:
  ```ts
  export interface MobileKanbanViewProps {
    project: string;
    columns: Record<KanbanColumn, KanbanCard[]>;
    pendingCards: Record<string, "request" | "cancel">;
    mergeBusy: boolean;
    doneExpanded: boolean;
    onToggleDoneExpanded: () => void;
    onOpenThread?: (threadId: string) => void;
    onMergeRequest: (cardId: string) => void;
    onMergeCancel: (cardId: string) => void;
    /** 顶部区域（错误提示条、合并异常条），由 ProjectKanban 传入并放在滚动区最上方。 */
    topNotices?: React.ReactNode;
  }
  export function MobileKanbanView(props: MobileKanbanViewProps): JSX.Element
  ```

- [ ] **Step 1: Write the failing unit tests in `desktop/src/components/MobileKanbanView.test.tsx`**

Create `desktop/src/components/MobileKanbanView.test.tsx`:

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { boardColumns, toCards } from "../lib/kanbanColumns";
import { MobileKanbanView } from "./MobileKanbanView";

afterEach(() => {
  cleanup();
});

function renderView(
  rawCards: Array<Record<string, unknown>>,
  overrides: Partial<React.ComponentProps<typeof MobileKanbanView>> = {},
) {
  const columns = boardColumns(toCards({ cards: rawCards }));
  return render(
    <MobileKanbanView
      project="/proj/a"
      columns={columns}
      pendingCards={{}}
      mergeBusy={false}
      doneExpanded={false}
      onToggleDoneExpanded={vi.fn()}
      onMergeRequest={vi.fn()}
      onMergeCancel={vi.fn()}
      {...overrides}
    />,
  );
}

describe("MobileKanbanView", () => {
  it("顶部状态概览条按 COLUMN_ORDER 展示四组计数，待处理非零时高亮", () => {
    renderView([
      { id: "c1", title: "排队卡", state: "queued" },
      { id: "c2", title: "进行卡", state: "running" },
      { id: "c3", title: "待合并卡", state: "awaiting_merge" },
      { id: "c4", title: "完成卡", state: "done" },
    ]);

    const summary = screen.getByRole("navigation", { name: "看板状态概览" });
    const buttons = summary.querySelectorAll("button");
    expect(buttons).toHaveLength(4);
    expect(buttons[0].textContent).toContain("排队中");
    expect(buttons[0].textContent).toContain("1");
    expect(buttons[1].textContent).toContain("进行中");
    expect(buttons[2].textContent).toContain("待处理");
    expect(buttons[2].getAttribute("data-highlight")).toBe("true");
    expect(buttons[3].textContent).toContain("已完成");
  });

  it("空分组收成紧凑单行，已完成默认折叠，点击概览条可展开并滚动定位", () => {
    const scrollIntoView = vi.fn();
    Element.prototype.scrollIntoView = scrollIntoView;

    renderView([
      { id: "c1", title: "待合并卡", state: "awaiting_merge", thread_id: "t-1" },
      { id: "c2", title: "历史完成卡", state: "done", thread_id: "t-2" },
    ]);

    // 排队中与进行中为空：单行空态，不渲染空的大块占位
    expect(screen.getAllByText("暂无任务")).toHaveLength(2);
    // 已完成默认折叠，卡片标题不可见
    expect(screen.queryByText("历史完成卡")).toBeNull();

    // 点击顶部「已完成」概览胶囊：自动展开并调用 scrollIntoView
    const summary = screen.getByRole("navigation", { name: "看板状态概览" });
    const doneJump = Array.from(summary.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("已完成"),
    )!;
    fireEvent.click(doneJump);

    expect(screen.getByText("历史完成卡")).toBeTruthy();
    expect(scrollIntoView).toHaveBeenCalledWith({
      behavior: "smooth",
      block: "start",
    });
  });

  it("全宽卡片标题允许换行不截断，显示状态副标签与独立操作按钮", () => {
    const onOpenThread = vi.fn();
    const onMergeRequest = vi.fn();
    const onMergeCancel = vi.fn();

    renderView(
      [
        {
          id: "c1",
          title: "这是一个非常非常长的移动端看板卡片标题用于验证不会单行截断",
          state: "awaiting_merge",
          thread_id: "t-1",
        },
        {
          id: "c2",
          title: "排队合并中的卡",
          state: "merge_queued",
          merge_queue_position: 1,
          thread_id: "t-2",
        },
      ],
      { onOpenThread, onMergeRequest, onMergeCancel, mergeBusy: true },
    );

    const titleBtn = screen.getByRole("button", {
      name: /这是一个非常非常长的移动端看板卡片标题/,
    });
    expect(titleBtn.className).not.toContain("truncate");
    expect(titleBtn.className).toContain("break-words");
    expect(screen.getByText("待合并")).toBeTruthy();
    expect(screen.getByText("合并队列 #1")).toBeTruthy();

    fireEvent.click(titleBtn);
    expect(onOpenThread).toHaveBeenCalledWith("t-1");

    fireEvent.click(screen.getByRole("button", { name: "加入合并队列" }));
    expect(onMergeRequest).toHaveBeenCalledWith("c1");

    fireEvent.click(screen.getByRole("button", { name: "取消排队" }));
    expect(onMergeCancel).toHaveBeenCalledWith("c2");
  });

  it("切换 project 时重置分组折叠状态", () => {
    const columnsA = boardColumns(
      toCards({ cards: [{ id: "d1", title: "A 完成卡", state: "done" }] }),
    );
    const columnsB = boardColumns(
      toCards({ cards: [{ id: "d2", title: "B 完成卡", state: "done" }] }),
    );
    const { rerender } = render(
      <MobileKanbanView
        project="/proj/a"
        columns={columnsA}
        pendingCards={{}}
        mergeBusy={false}
        doneExpanded={false}
        onToggleDoneExpanded={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: /已完成 \(1\)/ }));
    expect(screen.getByText("A 完成卡")).toBeTruthy();

    rerender(
      <MobileKanbanView
        project="/proj/b"
        columns={columnsB}
        pendingCards={{}}
        mergeBusy={false}
        doneExpanded={false}
        onToggleDoneExpanded={vi.fn()}
        onMergeRequest={vi.fn()}
        onMergeCancel={vi.fn()}
      />,
    );
    // 切换项目后「已完成」应回到默认折叠态
    expect(screen.queryByText("B 完成卡")).toBeNull();
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/MobileKanbanView.test.tsx`
Expected: FAIL because `./MobileKanbanView` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/components/MobileKanbanView.tsx`**

Create `desktop/src/components/MobileKanbanView.tsx`:

```tsx
import { type ReactNode, useEffect, useRef, useState } from "react";

import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  DONE_COLLAPSED_LIMIT,
  type KanbanCard,
  type KanbanColumn,
  cardStatusLabel,
  visibleDoneCards,
} from "../lib/kanbanColumns";

export interface MobileKanbanViewProps {
  project: string;
  columns: Record<KanbanColumn, KanbanCard[]>;
  pendingCards: Record<string, "request" | "cancel">;
  mergeBusy: boolean;
  doneExpanded: boolean;
  onToggleDoneExpanded: () => void;
  onOpenThread?: (threadId: string) => void;
  onMergeRequest: (cardId: string) => void;
  onMergeCancel: (cardId: string) => void;
  topNotices?: ReactNode;
}

function defaultOpenSections(): Record<KanbanColumn, boolean> {
  return {
    queued: true,
    doing: true,
    needDecision: true,
    done: false,
  };
}

/**
 * 手机端看板视图：顶部状态概览条 + 纵向单列全宽分组 + 紧凑折叠。
 *
 * 与桌面端四列布局完全隔离，保持 `COLUMN_ORDER`（排队中 → 进行中 → 待处理 → 已完成）
 * 顺序一致，同时让每张卡片拿满屏幕宽度、标题自动换行并带明确状态副标签。
 */
export function MobileKanbanView({
  project,
  columns,
  pendingCards,
  mergeBusy,
  doneExpanded,
  onToggleDoneExpanded,
  onOpenThread,
  onMergeRequest,
  onMergeCancel,
  topNotices,
}: MobileKanbanViewProps) {
  const [openSections, setOpenSections] =
    useState<Record<KanbanColumn, boolean>>(defaultOpenSections);
  const sectionRefs = useRef<Partial<Record<KanbanColumn, HTMLElement | null>>>(
    {},
  );

  // 切换项目时重置分组折叠态，避免继承上一个项目的展开状态。
  useEffect(() => {
    setOpenSections(defaultOpenSections());
  }, [project]);

  const jumpToColumn = (column: KanbanColumn) => {
    setOpenSections((prev) => (prev[column] ? prev : { ...prev, [column]: true }));
    const el = sectionRefs.current[column];
    if (el && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  };

  const toggleSection = (column: KanbanColumn) => {
    setOpenSections((prev) => ({ ...prev, [column]: !prev[column] }));
  };

  const renderMobileCardActions = (card: KanbanCard) => {
    const pending = pendingCards[card.id];

    if (card.state === "merge_queued") {
      return (
        <div className="mt-2 flex items-center justify-end border-t border-line/60 pt-2">
          <button
            type="button"
            disabled={pending === "cancel"}
            onClick={() => onMergeCancel(card.id)}
            className="min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pending === "cancel" ? "取消中…" : "取消排队"}
          </button>
        </div>
      );
    }

    if (card.state === "awaiting_merge") {
      const pendingRequest = pending === "request";
      return (
        <div className="mt-2 flex items-center justify-end border-t border-line/60 pt-2">
          <button
            type="button"
            disabled={pendingRequest}
            onClick={() => onMergeRequest(card.id)}
            className="min-h-9 rounded border border-line px-3 py-1.5 text-xs font-medium text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"
          >
            {pendingRequest
              ? "提交中…"
              : mergeBusy
                ? "加入合并队列"
                : "合并"}
          </button>
        </div>
      );
    }

    return null;
  };

  return (
    <div data-mobile-kanban="" className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <nav
        aria-label="看板状态概览"
        className="grid shrink-0 grid-cols-4 gap-1.5 border-b border-line bg-surface px-3 py-2"
      >
        {COLUMN_ORDER.map((column) => {
          const count = columns[column].length;
          const highlight = column === "needDecision" && count > 0;
          return (
            <button
              key={column}
              type="button"
              data-highlight={highlight ? "true" : undefined}
              onClick={() => jumpToColumn(column)}
              className={`flex min-h-11 flex-col items-center justify-center rounded-md border px-1 py-1 text-center transition-colors ${
                highlight
                  ? "border-fg/40 bg-raised text-fg"
                  : "border-line bg-raised/40 text-fg-muted hover:bg-raised hover:text-fg"
              }`}
            >
              <span className="text-[11px] leading-tight">
                {COLUMN_TITLES[column]}
              </span>
              <span
                className={`mt-0.5 text-sm leading-tight ${
                  highlight ? "font-semibold text-fg" : "font-medium text-fg"
                }`}
              >
                {count}
              </span>
            </button>
          );
        })}
      </nav>

      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-3">
        {topNotices}

        {COLUMN_ORDER.map((column) => {
          const allCards = columns[column];
          const isDone = column === "done";
          const isOpen = openSections[column];
          const shownCards = isDone
            ? visibleDoneCards(allCards, doneExpanded)
            : allCards;
          const hiddenCount = isDone
            ? Math.max(0, allCards.length - DONE_COLLAPSED_LIMIT)
            : 0;

          if (allCards.length === 0) {
            return (
              <section
                key={column}
                ref={(el) => {
                  sectionRefs.current[column] = el;
                }}
                aria-label={COLUMN_TITLES[column]}
                className="flex items-center justify-between rounded-md border border-line/70 bg-raised/20 px-3 py-2 text-xs text-fg-muted"
              >
                <span className="font-medium">
                  {COLUMN_TITLES[column]} (0)
                </span>
                <span>暂无任务</span>
              </section>
            );
          }

          return (
            <section
              key={column}
              ref={(el) => {
                sectionRefs.current[column] = el;
              }}
              aria-label={COLUMN_TITLES[column]}
              className="rounded-md border border-line bg-raised/30"
            >
              <button
                type="button"
                aria-expanded={isOpen}
                onClick={() => toggleSection(column)}
                className="flex min-h-10 w-full items-center justify-between px-3 py-2 text-left text-xs font-medium text-fg-muted hover:text-fg"
              >
                <span>
                  {COLUMN_TITLES[column]} ({allCards.length})
                </span>
                <span aria-hidden="true" className="text-[11px]">
                  {isOpen ? "收起 ▾" : "展开 ▸"}
                </span>
              </button>

              {isOpen && (
                <div className="border-t border-line/60 px-2.5 py-2">
                  <ul className="space-y-2">
                    {shownCards.map((card) => {
                      const canOpen = Boolean(card.threadId && onOpenThread);
                      return (
                        <li
                          key={card.id}
                          className="rounded-md border border-line bg-surface p-2.5"
                        >
                          <button
                            type="button"
                            disabled={!canOpen}
                            onClick={() =>
                              card.threadId && onOpenThread?.(card.threadId)
                            }
                            className="flex min-h-10 w-full items-start justify-between gap-2 break-words whitespace-normal text-left text-sm leading-snug text-fg hover:underline disabled:cursor-default disabled:no-underline"
                            title={card.title}
                          >
                            <span className="min-w-0 flex-1 break-words">
                              {card.title}
                            </span>
                            {canOpen && (
                              <span
                                aria-hidden="true"
                                className="shrink-0 text-base leading-snug text-fg-muted"
                              >
                                ›
                              </span>
                            )}
                          </button>

                          <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                            <span className="inline-block rounded bg-raised px-2 py-0.5 text-[11px] text-fg-muted">
                              {cardStatusLabel(card)}
                            </span>
                          </div>

                          {renderMobileCardActions(card)}
                        </li>
                      );
                    })}
                  </ul>

                  {hiddenCount > 0 && (
                    <button
                      type="button"
                      onClick={onToggleDoneExpanded}
                      className="mt-2 min-h-9 w-full rounded border border-line px-2 py-1.5 text-center text-xs text-fg-muted hover:bg-raised hover:text-fg"
                    >
                      {doneExpanded ? "收起" : `展开其余 ${hiddenCount} 张`}
                    </button>
                  )}
                </div>
              )}
            </section>
          );
        })}
      </div>
    </div>
  );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/components/MobileKanbanView.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/MobileKanbanView.tsx desktop/src/components/MobileKanbanView.test.tsx
git commit -m "feat(desktop): add MobileKanbanView for single-column mobile kanban layout"
```

---

### Task 3: Integrate `isMobile` into `ProjectKanban` and `MergeBlockBanner`

**Files:**
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

**Interfaces:**
- Consumes: `MobileKanbanView` from `./MobileKanbanView`
- Produces: `ProjectKanban` prop `isMobile?: boolean` (defaults to `false`)

- [ ] **Step 1: Write the failing mobile tests in `desktop/src/components/ProjectKanban.test.tsx`**

Append a new `describe("ProjectKanban (mobile)", ...)` block at the end of `desktop/src/components/ProjectKanban.test.tsx`:

```tsx
describe("ProjectKanban (mobile)", () => {
  it("isMobile=true 时渲染手机单列视图而非四列网格，标题完整换行且状态可见", async () => {
    const call = callWith({
      state: "ok",
      board: {
        cards: [
          {
            id: "c1",
            title: "手机端长标题卡片确认不会被截断成两三个字",
            state: "awaiting_merge",
            thread_id: "t-1",
          },
          { id: "c2", title: "已完成的历史卡", state: "done", thread_id: "t-2" },
        ],
      },
    });
    const onOpenThread = vi.fn();
    const { container } = render(
      <ProjectKanban
        enabled
        isMobile
        project="/proj/a"
        call={call}
        onOpenThread={onOpenThread}
      />,
    );

    const cardBtn = await screen.findByRole("button", {
      name: /手机端长标题卡片确认不会被截断成两三个字/,
    });
    expect(container.querySelector("[data-mobile-kanban]")).not.toBeNull();
    expect(cardBtn.className).not.toContain("truncate");
    expect(screen.getByText("待合并")).toBeTruthy();
    // 已完成默认折叠
    expect(screen.queryByText("已完成的历史卡")).toBeNull();

    fireEvent.click(cardBtn);
    expect(onOpenThread).toHaveBeenCalledWith("t-1");
  });

  it("isMobile=true 时合并操作与 MergeBlockBanner 均正常工作且标题不截断", async () => {
    const call = vi.fn().mockImplementation((method: string) => {
      if (method === "kanban/board") {
        return Promise.resolve({
          state: "ok",
          board: {
            cards: [
              {
                id: "c1",
                title: "一张需要解锁的长名称卡片",
                state: "running",
                thread_id: "t-1",
              },
            ],
            merge_attempt: {
              phase: "uncertain",
              card_id: "c1",
              action_id: "act-1",
              thread_id: "t-1",
              reason: "restart interrupted merge",
            },
          },
        });
      }
      return Promise.resolve({ status: "ok" });
    });

    render(<ProjectKanban enabled isMobile project="/proj/a" call={call} />);

    const bannerTitle = await screen.findByText(/一张需要解锁的长名称卡片/);
    expect(bannerTitle.closest("p")?.className).not.toContain("truncate");

    fireEvent.click(screen.getByRole("button", { name: "标为已完成并解锁" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("kanban/mergeRecover", {
        project: "/proj/a",
        cardId: "c1",
        actionId: "act-1",
        targetState: "done",
      }),
    );
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ProjectKanban.test.tsx`
Expected: FAIL (TypeScript/runtime error because `isMobile` prop does not exist on `ProjectKanban` yet and `[data-mobile-kanban]` is null).

- [ ] **Step 3: Update `desktop/src/components/ProjectKanban.tsx`**

1. Import `MobileKanbanView` at the top of `desktop/src/components/ProjectKanban.tsx`:
   ```tsx
   import { MobileKanbanView } from "./MobileKanbanView";
   ```

2. Add `isMobile = false` to `MergeBlockBanner` props:
   - When `isMobile` is true:
     - `buttonClass`: `"shrink-0 min-h-9 rounded border border-line px-3 py-1.5 text-xs text-fg hover:bg-raised disabled:cursor-default disabled:opacity-60"`
     - `secondaryClass`: `"shrink-0 min-h-9 rounded px-2.5 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"`
     - Title `<p>` uses `break-words text-xs font-medium text-fg` instead of `truncate text-xs font-medium text-fg`.
   - When `isMobile` is false: keep exact existing classes.

3. Add `isMobile = false` to `ProjectKanban` props:
   ```tsx
   isMobile?: boolean;
   ```

4. In the ready-board branch (lines 556–653):
   - Extract `notices` (the `actionError` alert + `mergeBlock` `<MergeBlockBanner isMobile={isMobile} ... />`).
   - When `isMobile` is `true` AND we are in the ready-board branch (not paused / loading / unavailable): render `<MobileKanbanView ... topNotices={notices} />` directly as the flex-1 body of `<section>` (so the summary bar stays pinned above the scrollable grouped list, instead of scrolling inside the outer `overflow-y-auto p-4` div).
   - When `isMobile` is `false` (or when showing paused / loading / unavailable states): keep the exact existing DOM structure unchanged.

- [ ] **Step 4: Run test to verify all desktop and mobile tests pass**

Run: `cd desktop && npx vitest run src/components/ProjectKanban.test.tsx`
Expected: PASS (every existing desktop test + both new mobile tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): wire mobile layout and MergeBlockBanner adaptation in ProjectKanban"
```

---

### Task 4: Pass `isMobile` from `App.tsx` to `ProjectKanban`

**Files:**
- Modify: `desktop/src/App.tsx:4945-4958`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `ProjectKanban` prop `isMobile?: boolean` and `useIsMobile()` result `isMobile` in `App.tsx`.

- [ ] **Step 1: Write the failing test in `desktop/src/App.test.tsx`**

In `desktop/src/App.test.tsx`, next to the existing `"打开项目看板时 kanban/board 点名该项目"` test (around line 9978), add a test verifying that when `window.matchMedia` reports mobile (`max-width: 767.98px` matches), opening the project kanban renders the mobile kanban layout (`[data-mobile-kanban]`):

```tsx
  it("手机端打开项目看板时渲染移动端单列看板视图", async () => {
    const origMatchMedia = window.matchMedia;
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: query.includes("767.98px"),
      media: query,
      onchange: null,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    try {
      state.kanbanFlagEnabled = true;
      state.groupWorkspaces = ["/proj"];
      state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
      state.dataSources["kanban/board"] = () => ({
        state: "ok",
        board: { cards: [{ id: "p1", title: "手机端项目卡", state: "queued" }] },
      });
      render(<App />);
      await waitFor(() =>
        expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
      );
      fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
      expect(await screen.findByText("手机端项目卡")).toBeTruthy();
      expect(document.querySelector("[data-mobile-kanban]")).not.toBeNull();
    } finally {
      window.matchMedia = origMatchMedia;
    }
  });
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "手机端打开项目看板时渲染移动端单列看板视图"`
Expected: FAIL because `App.tsx` does not pass `isMobile={isMobile}` to `<ProjectKanban />`.

- [ ] **Step 3: Pass `isMobile={isMobile}` in `desktop/src/App.tsx`**

In `desktop/src/App.tsx` around line 4945:

```tsx
                <ProjectKanban
                  enabled
                  isMobile={isMobile}
                  paused={kanbanEnabled !== true}
                  project={kanbanProject}
                  call={kanbanCall}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "手机端打开项目看板时渲染移动端单列看板视图"`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): pass isMobile to ProjectKanban in App"
```

---

### Task 5: Full verification and project-management update

**Files:**
- Modify: `docs/project-management/desktop.md` (record mobile kanban UI redesign under completed items if appropriate)

- [ ] **Step 1: Run full frontend test suite and production build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest suites pass with 0 failures; `tsc && vite build` succeeds with 0 errors.

- [ ] **Step 2: Visual check at mobile viewport (390×844) if fixture or dev preview is available, or verify CSS/layout rules**

Confirm:
- Single-column cards occupy full width (~366px inside 12px horizontal padding).
- Long titles wrap cleanly across multiple lines without horizontal overflow.
- Empty sections collapse to a single compact row; `done` section starts collapsed.
- Pinned 4-cell status summary bar stays fixed above the scrollable list.

- [ ] **Step 3: Update `docs/project-management/desktop.md` and commit if updated**

Record the feature entry with verifiable file references (`desktop/src/components/MobileKanbanView.tsx`, `desktop/src/components/ProjectKanban.tsx`), update the summary count in `docs/project-management/README.md` if a new line is added, and commit.
