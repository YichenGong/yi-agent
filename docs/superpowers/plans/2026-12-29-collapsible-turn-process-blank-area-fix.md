# Fix Blank Area When Collapsing `collapsible_turn_process` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate the huge blank `spacerTop`/`spacerBottom` areas and unmounted `userMessage` deadlock when collapsing execution processes under `collapsible_turn_process` by virtualizing over the visible (non-collapsed) item projection and clamping shrinking windows synchronously.

**Architecture:** Introduce a pure `projectVisibleTranscript` projection in `turnProcessGroup.ts` that maps `blocks` + `manualOverrides` to strictly ascending visible raw item indices and an `O(1)` `Int32Array` reverse lookup. Feed this visible coordinate space into `useTranscriptWindow`, `spacerTop`/`spacerBottom`, `anchorIds`, and `GroupedHistoryWindow` when `collapsibleTurnProcess === true`, while translating raw `items` indices at the `hostApi.requestFocus` and anchor-restore entry points; harden `nextWindow` and `useTranscriptWindow` against shrinking `itemCount` so trailing windows stay full and never flash stale spacers.

**Tech Stack:** TypeScript, React 18, Vitest, Testing Library (`desktop/`).

## Global Constraints

- `collapsible_turn_process` remains `default: false` (dev-only); when `collapsibleTurnProcess === false`, `projection` is `null` and flat transcript behavior and DOM are 100% unchanged.
- `TurnProcessFold` shell and toggle buttons MUST NEVER output `data-item-id`, `data-item-index`, or `data-transcript-region`.
- `DEFAULT_LIMITS` (`initialSize: 60`, `pageSize: 100`, `maxMounted: 160`, `buffer: 20`) MUST NOT be modified.
- `windowApiRef.current.requestFocus({ index, before, after })` continues to accept raw `session.items` indices so external callers (`MainLayout`, `useInThreadSearch`, quote jump) require zero changes.
- Commit messages follow conventional commits (first line <= 72 chars), no `Co-Authored-By` trailer.
- Final verification runs `cd desktop && npx tsc --noEmit && npx vitest run` and `cd yi-agent-rs && just ci` all green.

---

## File Map

| File | Responsibility |
|---|---|
| `desktop/src/lib/turnProcessGroup.ts` | Add pure `VisibleTranscriptProjection` type and `projectVisibleTranscript(blocks, manualOverrides, itemCount)` |
| `desktop/src/lib/turnProcessGroup.test.ts` | Unit tests for `projectVisibleTranscript` |
| `desktop/src/lib/transcriptWindow.ts` | In `nextWindow`, when `following === true` and `itemCount` shrinks so `end - start < min(itemCount, initialSize)`, pull `start` back to `Math.max(end - minWindow, 0)` |
| `desktop/src/lib/transcriptWindow.test.ts` | Regression tests for shrinking `itemCount` under `following: true` |
| `desktop/src/hooks/useTranscriptWindow.ts` | Synchronously clamp returned `window` when `itemCount` shrinks (`state.start >= itemCount` or `state.end > itemCount`) so frame-0 spacers never flash stale height |
| `desktop/src/hooks/useTranscriptWindow.test.tsx` | Regression test verifying synchronous frame-0 clamp on `itemCount` shrink |
| `desktop/src/components/ChatView.tsx` | Wire `projectVisibleTranscript` into `useTranscriptWindow`, spacers, `anchorIds`, `GroupedHistoryWindow`, `hostApi.requestFocus`, anchor restore, `windowSignature`, and `structureSig` |
| `desktop/src/components/ChatView.test.tsx` | Regression tests for collapsing long active/settled turns without blank spacers + update 2 tests whose setup assumed raw-index clipping of collapsed turns |

---

### Task 1: Add pure `projectVisibleTranscript` projection in `turnProcessGroup.ts`

**Files:**
- Modify: `desktop/src/lib/turnProcessGroup.ts:1-221`
- Test: `desktop/src/lib/turnProcessGroup.test.ts`

**Interfaces:**
- Consumes: `TranscriptBlock` from `desktop/src/lib/turnProcessGroup.ts`
- Produces:
  ```ts
  export interface VisibleTranscriptProjection {
    visibleRawIndices: number[];
    rawToVisible: Int32Array;
  }

  export function projectVisibleTranscript(
    blocks: readonly TranscriptBlock[],
    manualOverrides: ReadonlyMap<string, boolean>,
    itemCount: number,
  ): VisibleTranscriptProjection
  ```

- [ ] **Step 1: Write failing tests for `projectVisibleTranscript`**

Add a new `describe("projectVisibleTranscript", ...)` block at the bottom of `desktop/src/lib/turnProcessGroup.test.ts` (and update the import at line 4 to import `projectVisibleTranscript`):

```ts
import {
  groupTranscriptByTurn,
  projectVisibleTranscript,
  type TranscriptBlock,
} from "./turnProcessGroup";
```

```ts
describe("projectVisibleTranscript", () => {
  it("returns empty projection for empty transcript", () => {
    const proj = projectVisibleTranscript([], new Map(), 0);
    expect(proj.visibleRawIndices).toEqual([]);
    expect(proj.rawToVisible.length).toBe(0);
  });

  it("includes standalone items and excludes collapsed settled process items", () => {
    const items = [
      { type: "notice" as const, id: "n0", text: "banner" },
      { type: "userMessage" as const, id: "user-t1", text: "q1" },
      { type: "thinking" as const, id: "th1", text: "hmm", redacted: false },
      { type: "toolCall" as const, id: "tc1", call_id: "c1", name: "bash", input: {}, status: "completed" as const },
      { type: "agentMessage" as const, id: "a1", text: "done" },
      { type: "notice" as const, id: "n1", text: "after" },
    ];
    const blocks = groupTranscriptByTurn(items, { turnActive: false, activeTurnId: null });
    const proj = projectVisibleTranscript(blocks, new Map(), items.length);

    expect(proj.visibleRawIndices).toEqual([0, 1, 4, 5]);
    expect(Array.from(proj.rawToVisible)).toEqual([0, 1, -1, -1, 2, 3]);
  });

  it("includes active turn process items by default and hides them when manually collapsed", () => {
    const items = [
      { type: "userMessage" as const, id: "user-t1", text: "run kanban" },
      { type: "thinking" as const, id: "th1", text: "step 1", redacted: false },
      { type: "toolCall" as const, id: "tc1", call_id: "c1", name: "read", input: {}, status: "completed" as const },
      { type: "agentMessage" as const, id: "a1", text: "working..." },
    ];
    const blocks = groupTranscriptByTurn(items, { turnActive: true, activeTurnId: "t1" });

    const expandedProj = projectVisibleTranscript(blocks, new Map(), items.length);
    expect(expandedProj.visibleRawIndices).toEqual([0, 1, 2, 3]);
    expect(Array.from(expandedProj.rawToVisible)).toEqual([0, 1, 2, 3]);

    const collapsedProj = projectVisibleTranscript(
      blocks,
      new Map([["user-t1", false]]),
      items.length,
    );
    expect(collapsedProj.visibleRawIndices).toEqual([0]);
    expect(Array.from(collapsedProj.rawToVisible)).toEqual([0, -1, -1, -1]);
  });

  it("includes manually expanded settled turn process items in ascending order", () => {
    const items = [
      { type: "userMessage" as const, id: "user-t1", text: "q1" },
      { type: "thinking" as const, id: "th1", text: "t1", redacted: false },
      { type: "agentMessage" as const, id: "a1", text: "r1" },
      { type: "userMessage" as const, id: "user-t2", text: "q2" },
      { type: "thinking" as const, id: "th2", text: "t2", redacted: false },
      { type: "agentMessage" as const, id: "a2", text: "r2" },
    ];
    const blocks = groupTranscriptByTurn(items, { turnActive: false, activeTurnId: null });
    const proj = projectVisibleTranscript(blocks, new Map([["user-t1", true]]), items.length);

    expect(proj.visibleRawIndices).toEqual([0, 1, 2, 3, 5]);
    expect(Array.from(proj.rawToVisible)).toEqual([0, 1, 2, 3, -1, 4]);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/turnProcessGroup.test.ts`
Expected: FAIL (`projectVisibleTranscript` is not exported from `./turnProcessGroup`).

- [ ] **Step 3: Implement `projectVisibleTranscript` in `desktop/src/lib/turnProcessGroup.ts`**

Append to the end of `desktop/src/lib/turnProcessGroup.ts`:

```ts
/**
 * 折叠模式下「当前实际可见（未被折叠隐藏）的条目」投影。
 *
 * 窗口化、spacer 高度估算、几何测量与位置索引都工作在这套可见坐标系上：
 * - 被折叠的 `processIndices` 不进入 `visibleRawIndices`（对应 `rawToVisible[i] === -1`），
 *   因此不占 spacer 高度，也不消耗 `maxMounted` DOM 预算；
 * - 所有外部入口（搜索跳转 / 里程碑跳转 / 锚点恢复 / 底部收起）传入的原始 `items`
 *   下标通过 `rawToVisible` O(1) 映射到可见下标。
 */
export interface VisibleTranscriptProjection {
  /** 当前可见条目的原始 `items` 下标，严格升序、无重复。 */
  visibleRawIndices: number[];
  /** 长度等于 `itemCount`；原始下标对应的可见位置，被折叠隐藏则为 `-1`。 */
  rawToVisible: Int32Array;
}

export function projectVisibleTranscript(
  blocks: readonly TranscriptBlock[],
  manualOverrides: ReadonlyMap<string, boolean>,
  itemCount: number,
): VisibleTranscriptProjection {
  const safeCount = Math.max(0, itemCount);
  const visibleRawIndices: number[] = [];
  const rawToVisible = new Int32Array(safeCount).fill(-1);

  const pushVisible = (rawIndex: number) => {
    if (rawIndex < 0 || rawIndex >= safeCount) return;
    rawToVisible[rawIndex] = visibleRawIndices.length;
    visibleRawIndices.push(rawIndex);
  };

  for (const block of blocks) {
    if (block.kind === "standalone") {
      pushVisible(block.index);
      continue;
    }
    pushVisible(block.userIndex);
    const expanded = manualOverrides.get(block.groupKey) ?? block.isActive;
    if (expanded) {
      for (const index of block.processIndices) {
        pushVisible(index);
      }
    }
    if (block.finalReportIndex !== null) {
      pushVisible(block.finalReportIndex);
    }
    for (const index of block.trailingIndices) {
      pushVisible(index);
    }
  }

  return { visibleRawIndices, rawToVisible };
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/turnProcessGroup.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/turnProcessGroup.ts desktop/src/lib/turnProcessGroup.test.ts
git commit -m "feat(desktop): add projectVisibleTranscript for collapsed turn windowing"
```

---

### Task 2: Keep trailing window full on `itemCount` shrink in `nextWindow` and clamp synchronously in `useTranscriptWindow`

**Files:**
- Modify: `desktop/src/lib/transcriptWindow.ts:195-205`
- Modify: `desktop/src/hooks/useTranscriptWindow.ts:375-392`
- Test: `desktop/src/lib/transcriptWindow.test.ts`
- Test: `desktop/src/hooks/useTranscriptWindow.test.tsx`

**Interfaces:**
- Consumes: `WindowState`, `WindowLimits`, `NextWindowInput` in `desktop/src/lib/transcriptWindow.ts`
- Produces: Same `nextWindow` and `useTranscriptWindow` signatures, with two stronger invariants:
  1. When `following === true` and `itemCount` shrinks so `end - start < min(itemCount, limits.initialSize)`, `nextWindow` pulls `start` back to `Math.max(end - minWindow, 0)`.
  2. When `itemCount` shrinks, `useTranscriptWindow` returns a synchronously clamped `window` on the very same render frame (before `rAF`).

- [ ] **Step 1: Write failing tests in `transcriptWindow.test.ts` and `useTranscriptWindow.test.tsx`**

In `desktop/src/lib/transcriptWindow.test.ts`, add a test inside the `nextWindow` suite:

```ts
  it("refills trailing window to initialSize when itemCount shrinks while following", () => {
    // 197 条缩到 97 条（如收起尾部活跃回合），原 start=95 < 97：
    // 若不回拉 start，窗口会被锁在 [95, 97) 仅 2 条并留下 95*medianH 的空白 spacerTop。
    const next = nextWindow({
      current: { start: 95, end: 197, following: true },
      itemCount: 97,
      limits: DEFAULT_LIMITS,
      visible: { first: 95, last: 96, gapTopPx: 0, gapBottomPx: 0 },
      following: true,
    });
    expect(next).toEqual({
      start: 97 - DEFAULT_LIMITS.initialSize,
      end: 97,
      following: true,
    });

    // 再推一帧依然稳定，不乒乓、不裁尾。
    const settled = nextWindow({
      current: next,
      itemCount: 97,
      limits: DEFAULT_LIMITS,
      visible: { first: 37, last: 96, gapTopPx: 0, gapBottomPx: 0 },
      following: true,
    });
    expect(settled).toEqual(next);
  });
```

In `desktop/src/hooks/useTranscriptWindow.test.tsx`, add a test verifying synchronous render-time clamp when `itemCount` shrinks from 200 to 1 (and from 197 to 97 while following):

```tsx
  it("synchronously clamps window on render when itemCount shrinks before rAF runs", () => {
    const book = createHeightBook(40);
    const seen: WindowState[] = [];
    function Probe({ count }: { count: number }) {
      const api = useTranscriptWindow({
        itemCount: count,
        threadId: "t-shrink",
        measure: () => null,
        book,
        following: () => true,
      });
      seen.push(api.window);
      return null;
    }

    const { rerender } = render(<Probe count={200} />);
    expect(seen[seen.length - 1]).toEqual({ start: 140, end: 200, following: true });

    // 收起活跃回合：itemCount 瞬间从 200 降到 1，在 rAF 之前首帧就必须钳制到 [0, 1)。
    rerender(<Probe count={1} />);
    expect(seen[seen.length - 1]).toEqual({ start: 0, end: 1, following: true });

    // 回到 197 条后再降到 97 条（start=137 >= 97 -> [37, 97)）。
    rerender(<Probe count={197} />);
    rerender(<Probe count={97} />);
    expect(seen[seen.length - 1]).toEqual({ start: 37, end: 97, following: true });
  });
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.tsx`
Expected: FAIL (`next` is `{ start: 95, end: 97, following: true }` instead of `{ start: 37, end: 97, following: true }`, and `useTranscriptWindow` returns `{ start: 140, end: 200 }` on shrink frame before rAF).

- [ ] **Step 3: Implement the fixes in `transcriptWindow.ts` and `useTranscriptWindow.ts`**

In `desktop/src/lib/transcriptWindow.ts` (around line 200):

```ts
      // 跟随尾部：itemCount 增长时 end 跟上，start 不动；
      // itemCount 收缩（如收起折叠回合）导致窗口短于 initialSize 时回拉 start，
      // 否则在 `input.following === true` 禁止 `up` 的保护下，窗口会永久停在几条残片上、
      // 上方留下大片 spacerTop 空白。
      if (following) {
        end = itemCount;
        const minWindow = Math.min(itemCount, limits.initialSize);
        if (end - start < minWindow) {
          start = Math.max(end - minWindow, 0);
        }
      }
```

In `desktop/src/hooks/useTranscriptWindow.ts` (around line 377, replacing the `window: state ?? ...` return field):

```ts
  // 首帧与条数收缩（如收起折叠回合 / `/clear` / `/compact`）同步给一个合法窗口，
  // 避免在下一帧 rAF 到达前用过期的 `state.start >= itemCount` 算出上万像素的空白 spacer。
  let effectiveWindow: WindowState;
  if (state === null) {
    effectiveWindow = {
      start: Math.max(itemCount - initialSize, 0),
      end: itemCount,
      following: true,
    };
  } else if (state.start >= itemCount) {
    effectiveWindow = {
      start: Math.max(itemCount - initialSize, 0),
      end: itemCount,
      following: state.following,
    };
  } else if (state.end > itemCount) {
    const clampedEnd = itemCount;
    const minWindow = Math.min(itemCount, initialSize);
    const clampedStart = state.following
      ? Math.min(state.start, Math.max(clampedEnd - minWindow, 0))
      : Math.min(state.start, clampedEnd);
    effectiveWindow = {
      start: clampedStart,
      end: clampedEnd,
      following: state.following,
    };
  } else {
    effectiveWindow = state;
  }

  return {
    window: effectiveWindow,
    requestFocus,
    clearFocus,
    nudge,
    displayError,
    retry,
  };
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/transcriptWindow.test.ts src/hooks/useTranscriptWindow.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/transcriptWindow.ts desktop/src/lib/transcriptWindow.test.ts desktop/src/hooks/useTranscriptWindow.ts desktop/src/hooks/useTranscriptWindow.test.tsx
git commit -m "fix(desktop): refill and clamp transcript window on itemCount shrink"
```

---

### Task 3: Wire `projectVisibleTranscript` into `ChatView.tsx` and add end-to-end regression tests

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:17-22, 542-672, 965-1665, 2290-2310`
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `projectVisibleTranscript`, `VisibleTranscriptProjection` from `desktop/src/lib/turnProcessGroup.ts`
- Produces: `ChatView` component with unchanged public props; `windowApiRef.current.requestFocus` continues accepting raw `items` indices.

- [ ] **Step 1: Write failing regression tests in `desktop/src/components/ChatView.test.tsx`**

Inside `describe("collapsibleTurnProcess experimental mode", ...)` in `desktop/src/components/ChatView.test.tsx`, add two regression tests covering the exact kanban repro (`看板 · 2026-12-29-sidebar-file-drag-drop-design`):

```tsx
  it("collapsing a long active turn leaves zero blank spacerTop/spacerBottom and mounts userMessage", () => {
    // 复现看板运行中长会话：1 条 userMessage + 200 条过程项（共 201 条 > initialSize 60）。
    const items: TranscriptItem[] = [
      { type: "userMessage", id: "user-t1", text: "implement sidebar file drag drop" },
      ...Array.from({ length: 200 }, (_, i) => ({
        type: "toolCall" as const,
        id: `tc-${i}`,
        call_id: `call-${i}`,
        name: "bash",
        input: { cmd: `step ${i}` },
        status: "completed" as const,
      })),
    ];

    const { container, rerender } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-kanban-running"
        collapsibleTurnProcess={true}
        turnActive={true}
        activeTurnId="t1"
      />,
    );

    const topSpacer = () => container.querySelector<HTMLElement>('[data-spacer="top"]')!;
    const bottomSpacer = () => container.querySelector<HTMLElement>('[data-spacer="bottom"]')!;
    const fold = () => foldOf(container, "user-t1")!;

    // 展开态：末尾窗口挂 60 条，上方 spacerTop 非零（代表前面 141 条可见过程项）。
    expect(fold().getAttribute("data-collapsed")).toBe("false");
    expect(parseFloat(topSpacer().style.height)).toBeGreaterThan(0);

    // 点击底部收起按钮：所有 200 条过程项隐藏，可见条目只剩 user-t1（1 条）。
    fireEvent.click(fold().querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!);
    expect(fold().getAttribute("data-collapsed")).toBe("true");
    expect(parseFloat(topSpacer().style.height)).toBe(0);
    expect(parseFloat(bottomSpacer().style.height)).toBe(0);
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();

    // 收起期间服务端继续追加过程项：spacer 仍保持 0px，不重新长出空白。
    items.push({
      type: "toolCall",
      id: "tc-200",
      call_id: "call-200",
      name: "bash",
      input: { cmd: "step 200" },
      status: "running",
    });
    rerender(
      <ChatView
        items={items}
        error={null}
        threadId="t-kanban-running"
        structuralVersion={1}
        collapsibleTurnProcess={true}
        turnActive={true}
        activeTurnId="t1"
      />,
    );
    expect(fold().getAttribute("data-collapsed")).toBe("true");
    expect(parseFloat(topSpacer().style.height)).toBe(0);
    expect(parseFloat(bottomSpacer().style.height)).toBe(0);
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();

    // 再次点击顶部展开：重新挂载末尾窗口，spacerTop 恢复为非零。
    fireEvent.click(fold().querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold().getAttribute("data-collapsed")).toBe("false");
    expect(parseFloat(topSpacer().style.height)).toBeGreaterThan(0);
  });

  it("collapsing the active turn in a multi-turn session with long collapsed history leaves zero blank spacerTop", () => {
    const items: TranscriptItem[] = [
      { type: "userMessage", id: "user-t1", text: "turn 1" },
      ...Array.from({ length: 100 }, (_, i) => ({
        type: "reasoning" as const,
        id: `r1-${i}`,
        text: `r1 ${i}`,
      })),
      { type: "agentMessage", id: "a1", text: "report 1" },
      { type: "userMessage", id: "user-t2", text: "turn 2" },
      ...Array.from({ length: 100 }, (_, i) => ({
        type: "reasoning" as const,
        id: `r2-${i}`,
        text: `r2 ${i}`,
      })),
      { type: "agentMessage", id: "a2", text: "report 2" },
      { type: "userMessage", id: "user-t3", text: "turn 3" },
      ...Array.from({ length: 80 }, (_, i) => ({
        type: "reasoning" as const,
        id: `r3-${i}`,
        text: `r3 ${i}`,
      })),
    ];

    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-multi-turn"
        collapsibleTurnProcess={true}
        turnActive={true}
        activeTurnId="t3"
      />,
    );

    const fold3 = foldOf(container, "user-t3")!;
    fireEvent.click(fold3.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold3.getAttribute("data-collapsed")).toBe("true");

    const topSpacer = container.querySelector<HTMLElement>('[data-spacer="top"]')!;
    const bottomSpacer = container.querySelector<HTMLElement>('[data-spacer="bottom"]')!;
    expect(parseFloat(topSpacer.style.height)).toBe(0);
    expect(parseFloat(bottomSpacer.style.height)).toBe(0);
    // 全部 3 个回合的用户消息与已完结报告均已挂载，无空白占位。
    expect(container.querySelector('[data-item-id="user-t1"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="a1"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="user-t2"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="a2"]')).not.toBeNull();
    expect(container.querySelector('[data-item-id="user-t3"]')).not.toBeNull();
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "leaves zero blank spacerTop"`
Expected: FAIL (`spacerTop.style.height` is `> 0`, e.g. `5640px` / `8840px`, and `user-t1` is `null`).

- [ ] **Step 3: Implement visible-index projection wiring in `desktop/src/components/ChatView.tsx`**

Make the following targeted changes in `desktop/src/components/ChatView.tsx`:

1. Import `projectVisibleTranscript` and `type VisibleTranscriptProjection` from `../lib/turnProcessGroup`.
2. Update `GroupedHistoryWindow` props and body to accept `projection: VisibleTranscriptProjection` and slice by visible position `pos = projection.rawToVisible[rawIndex]`:
   ```tsx
   const visibleTotal = projection.visibleRawIndices.length;
   const stop = Math.min(end, Math.max(visibleTotal - 1, 0));
   const from = Math.min(start, stop);
   const visible = (rawIndex: number) => {
     const pos = projection.rawToVisible[rawIndex] ?? -1;
     if (pos < 0) return false;
     return (pos >= from && pos < stop) || pos === visibleTotal - 1;
   };

   const renderRow = (rawIndex: number): ReactNode => {
     const it = items[rawIndex];
     const pos = projection.rawToVisible[rawIndex] ?? -1;
     if (!it || pos < 0) return null;
     if (pos === visibleTotal - 1) {
       return (
         <LiveTail
           key={it.id ?? "tail"}
           item={it}
           index={pos}
           threadId={threadId}
           call={call}
           onLoadFullItem={onLoadFullItem}
           onOpenThread={onOpenThread}
           query={query}
           onRetryCompact={onRetryCompact}
           compactRetryDisabled={compactRetryDisabled}
           activeReasoningId={activeReasoningId}
           onQuoteSelect={onQuoteSelect}
         />
       );
     }
     return (
       <ChatItem
         key={it.id ?? rawIndex}
         item={it}
         text={itemText(it)}
         threadId={threadId}
         call={call}
         onLoadFullItem={onLoadFullItem}
         onOpenThread={onOpenThread}
         query={query}
         index={pos}
         region="history"
         onRetryCompact={onRetryCompact}
         compactRetryDisabled={compactRetryDisabled}
         onQuoteSelect={onQuoteSelect}
       />
     );
   };
   ```
   And in the `processIndices.length > 0` branch:
   ```tsx
   if (processIndices.length > 0) {
     const expanded = manualOverrides.get(groupKey) ?? block.isActive;
     const visibleProcess = expanded ? processIndices.filter(visible) : [];
     const showFold = visible(userIndex) || visibleProcess.length > 0;
     if (showFold) {
       out.push(
         <TurnProcessFold
           key={`__fold__:${groupKey}`}
           groupKey={groupKey}
           isActive={block.isActive}
           expanded={expanded}
           onToggle={(source) => onToggleFold(groupKey, !expanded, source)}
           timing={block.turnId !== null ? (turnTimings?.get(block.turnId) ?? null) : null}
           stepCount={processIndices.length}
           toolCallCount={block.toolCallCount}
         >
           {expanded ? visibleProcess.map(renderRow) : null}
         </TurnProcessFold>,
       );
     }
   }
   ```
3. In `ChatView`, hoist `overrideState`, `manualOverrides`, `setFoldExpanded`, `blocks`, `blocksRef`, and compute `projection` + `projectionRef` **before** `anchorIds` and `useTranscriptWindow`:
   ```ts
   const projection = useMemo(
     () =>
       blocks ? projectVisibleTranscript(blocks, manualOverrides, items.length) : null,
     [blocks, manualOverrides, items.length],
   );
   const projectionRef = useRef<VisibleTranscriptProjection | null>(null);
   projectionRef.current = projection;
   const windowItemCount = projection ? projection.visibleRawIndices.length : items.length;
   ```
4. Update `anchorIds` and `useTranscriptWindow`:
   ```ts
   const anchorIds = useMemo(
     () =>
       projection
         ? projection.visibleRawIndices.map((idx) => items[idx]?.id ?? "")
         : items.map((it) => it.id ?? ""),
     // eslint-disable-next-line react-hooks/exhaustive-deps
     [projection, items.length, structuralVersion, threadId],
   );

   const windowApi = useTranscriptWindow({
     itemCount: windowItemCount,
     threadId,
     measure: measureVisible,
     book: windowBook,
     following: () => followingIntentRef.current(),
     anchorIds,
   });
   ```
5. Add `manualOverrides` to `useTranscriptScroll`'s `windowSignature` (`ChatView.tsx:1005-1012`).
6. Update `spacerTop` / `spacerBottom` calculation (`ChatView.tsx:1546-1552`) to use `windowItemCount` instead of `items.length`:
   ```ts
   const medianH = spacerMedian;
   const spacerTop = win.start * medianH;
   const windowStop = Math.min(win.end, Math.max(windowItemCount - 1, 0));
   const bottomSpacerCount = Math.max(0, windowItemCount - 1 - windowStop);
   const spacerBottom = bottomSpacerCount * medianH;
   ```
7. Track `lastManualOverridesRef` in the layout `useLayoutEffect` (`ChatView.tsx:1564-1594`) so fold toggles set `structureChanged = true` and trigger `measureMountedHeights()`:
   ```ts
   const lastManualOverridesRef = useRef(manualOverrides);
   // inside useLayoutEffect:
   const overridesChanged = lastManualOverridesRef.current !== manualOverrides;
   lastManualOverridesRef.current = manualOverrides;
   const structureChanged = lastLayoutStructureSigRef.current !== structureSig || overridesChanged;
   ```
8. Update `pendingJumpRef` and `hostApi.requestFocus` (`ChatView.tsx:1311-1375`) to translate raw `items` index via `projectionRef.current`:
   - Store `pendingJumpRef = useRef<{ rawIndex: number; before: number; after: number } | null>(null)`.
   - In `hostApi.requestFocus(f)`:
     ```ts
     releaseFollow();
     const curWin = winRef.current;
     const target = itemsRef.current[f.index];
     const proj = projectionRef.current;
     const visIndex = proj ? (proj.rawToVisible[f.index] ?? -1) : f.index;
     if (visIndex < 0) {
       pendingJumpRef.current = { rawIndex: f.index, before: f.before, after: f.after };
       expandGroupForItem(target?.id);
       return;
     }
     const inWindow = visIndex >= curWin.start && visIndex < curWin.end;
     if (inWindow && target?.id && findMountedItem(elRef.current, target.id) !== null) {
       pendingJumpRef.current = null;
       requestRestore({ itemId: target.id, offset: FOCUS_JUMP_OFFSET_PX });
       planLayout();
       return;
     }
     pendingJumpRef.current = { rawIndex: f.index, before: f.before, after: f.after };
     windowApi.requestFocus({ ...f, index: visIndex });
     ```
   - In the `pendingJumpRef` `useLayoutEffect`:
     ```ts
     const pending = pendingJumpRef.current;
     if (pending === null) return;
     const visIndex = projection ? (projection.rawToVisible[pending.rawIndex] ?? -1) : pending.rawIndex;
     if (visIndex < 0) return;
     if (visIndex < win.start || visIndex >= win.end) {
       windowApi.requestFocus({ index: visIndex, before: pending.before, after: pending.after });
       return;
     }
     const target = items[pending.rawIndex];
     if (!target?.id || elRef.current === null) return;
     if (findMountedItem(elRef.current, target.id) === null) return;
     pendingJumpRef.current = null;
     requestRestore({ itemId: target.id, offset: FOCUS_JUMP_OFFSET_PX });
     planLayout();
     ```
     (Include `projection` and `windowApi` in the dependency array.)
9. Update Anchor Restore `useLayoutEffect` (`ChatView.tsx:1630-1662`):
   ```ts
   const rawIndex = items.findIndex((it) => it.id === anchor.itemId);
   if (rawIndex === -1) {
     if (syncing || items.length === 0) return;
     restoredFor.current = threadId;
     scrollToBottom();
     return;
   }
   const visIndex = projection ? (projection.rawToVisible[rawIndex] ?? -1) : rawIndex;
   if (visIndex < 0) return;
   requestFocus({ index: visIndex, before: DEFAULT_LIMITS.buffer, after: 3 * DEFAULT_LIMITS.buffer });
   releaseFollow();
   pendingAnchorRef.current = anchor;
   ```
   (Include `projection` in the dependency array.)
10. Pass `projection={projection}` to `<GroupedHistoryWindow ... />` at line 2291 (guarding `{collapsibleTurnProcess && blocks && projection ? ... : ...}`).

- [ ] **Step 4: Update the 2 existing tests in `ChatView.test.tsx` whose fixtures assumed raw-index clipping of collapsed turns**

1. In `desktop/src/components/ChatView.test.tsx:3062` (`requestFocus-remounts the turn user message when bottom collapse finds it clipped out of the window`):
   - Make the turn genuinely clipped out of the window **while expanded** by adding 100 trailing visible turns after `final-t0` (or rendering `turnActive={true}` with 70 expanded process items + 100 trailing visible turns so `visibleCount > 160`), so `user-t0` is genuinely clipped out of `[win.start, win.end)` both before and immediately after collapse, and `hostApi.requestFocus` remounts `user-t0` and aligns `scrollTop` to `288`.
2. In `desktop/src/components/ChatView.test.tsx:3319` (`stays anchored at tail without ping-pong when collapsibleTurnProcess collapses older turns`):
   - Increase Turn 2's active reasoning steps from 54 to 70 (so visible count = `2 + 2 + 72 = 76 > initialSize = 60`), keeping `turn 0` genuinely outside the trailing 60-item visible window while verifying `latest tail message` stays mounted and no ping-pong occurs.

- [ ] **Step 5: Run full `ChatView.test.tsx` and TypeScript typecheck**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/components/ChatView.test.tsx`
Expected: PASS (0 type errors, all tests green).

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "fix(desktop): virtualize collapsible turn process over visible items"
```

---

### Task 4: Full Verification Gate

**Files:**
- None (verification only)

- [ ] **Step 1: Run full desktop test suite and typecheck**

Run: `cd desktop && npx tsc --noEmit && npx vitest run`
Expected: PASS.

- [ ] **Step 2: Run full project CI gate**

Run: `cd yi-agent-rs && just ci`
Expected: PASS (exit 0).
