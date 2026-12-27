# Collapsible Turn Process Bottom Toggle Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为实验功能 `collapsible_turn_process` 的展开态执行过程底部新增一个轻量的「收起执行过程」按钮，并通过 `TranscriptScrollCoordinator` 单一滚动写入路径在点击底部收起时保持视口稳定不跳飞。

**Architecture:**
1. 在 `desktop/src/components/TurnProcessFold.tsx` 中将 `onToggle` 扩展为 `(source?: "top" | "bottom") => void`，展开态时在 `data-turn-process-body` 内部底部渲染 `[data-turn-process-bottom-toggle]` 按钮，折叠态不渲染；
2. 在 `desktop/src/components/ChatView.tsx` 中将 `toggleFold` 扩展接收 `source`，点击底部按钮收起时：贴底态走 `followIfAtBottom() + planLayout()`，非贴底态锚定该回合的 `userMessage`（已挂载直接 `requestRestore({ itemId, offset: 12 }) + planLayout()`，跨窗口裁出则走 `hostApi.requestFocus` 拉回）；
3. 在 `zh/shell.ts` 与 `en/shell.ts` 同步新增 `chat.turnProcess.collapseBottom` 文案键。

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest + @testing-library/react (jsdom).

## Global Constraints

- 继续严格受 `collapsible_turn_process` 实验开关门控（`default: false`，dev-only），开关关闭时零 DOM、零行为变更。
- `TurnProcessFold` 外壳、顶部按钮与底部按钮**绝不**输出 `data-item-id`、`data-item-index`、`data-transcript-region`。
- 底部按钮必须复用 `ChatView` 的 `manualOverrides` 单一状态源，禁止在 `TurnProcessFold` 内部维护第二份折叠状态。
- 折叠后视口保位必须 100% 走 `TranscriptScrollCoordinator`（`followIfAtBottom` / `requestRestore` / `planLayout` / `hostApi.requestFocus`），禁止直接写 `scroller.scrollTop`。
- 新增文案必须同步更新 `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `en/shell.ts`。
- 严禁在 `main` 分支直接修改，需在隔离 worktree 内开发验证。

---

## File Structure

- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts` — 新增 `chat.turnProcess.collapseBottom`。
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts` — 新增 `chat.turnProcess.collapseBottom`。
- Modify: `desktop/src/components/TurnProcessFold.tsx` — 扩展 `TurnProcessToggleSource` 与展开态底部收起按钮。
- Modify: `desktop/src/components/TurnProcessFold.test.tsx` — 新增底部按钮渲染、点击回调与 DOM 契约测试。
- Modify: `desktop/src/components/ChatView.tsx` — `toggleFold` 接入 `source` 与底部收起视口保位 `useLayoutEffect`。
- Modify: `desktop/src/components/ChatView.test.tsx` — 新增底部收起交互与视口保位回归测试。

---

### Task 1: 新增中英文 i18n 文案键（`chat.turnProcess.collapseBottom`）

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:360-367`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:343-350`
- Test: `desktop/src/lib/i18n/i18nCoverage.test.ts`

**Interfaces:**
- Produces i18n key `chat.turnProcess.collapseBottom` (`收起执行过程` / `Collapse process`).

- [ ] **Step 1: Add the key to both zh and en shell message catalogs**

In `desktop/src/lib/i18n/messages/zh/shell.ts`, right after `"chat.turnProcess.toggleAria": "展开或收起执行过程",`:

```ts
  "chat.turnProcess.collapseBottom": "收起执行过程",
```

In `desktop/src/lib/i18n/messages/en/shell.ts`, right after `"chat.turnProcess.toggleAria": "Expand or collapse the execution process",`:

```ts
  "chat.turnProcess.collapseBottom": "Collapse process",
```

- [ ] **Step 2: Run i18n coverage test**

Run: `cd desktop && npx vitest run src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add i18n strings for bottom turn process collapse button"
```

---

### Task 2: 在 `TurnProcessFold` 中增加展开态底部收起按钮

**Files:**
- Modify: `desktop/src/components/TurnProcessFold.tsx:19-28,100-147`
- Test: `desktop/src/components/TurnProcessFold.test.tsx`

**Interfaces:**
- Produces:
  - `export type TurnProcessToggleSource = "top" | "bottom";`
  - `TurnProcessFoldProps.onToggle: (source?: TurnProcessToggleSource) => void`
  - DOM markers: `[data-turn-process-top-toggle]` (always mounted), `[data-turn-process-bottom-toggle]` (mounted inside `[data-turn-process-body]` only when `expanded === true`).

- [ ] **Step 1: Write the failing tests in `desktop/src/components/TurnProcessFold.test.tsx`**

Append to `describe("TurnProcessFold", ...)` in `desktop/src/components/TurnProcessFold.test.tsx`:

```tsx
  it("renders bottom collapse button only when expanded and reports toggle source", () => {
    const { container, onToggle, rerender, props } = renderFold({
      isActive: false,
      expanded: false,
      timing: { turnId: "t1", startedAt: 1000, completedAt: 6000, durationMs: 5000 },
    });

    // Collapsed: no bottom button
    expect(container.querySelector("[data-turn-process-bottom-toggle]")).toBeNull();
    const topBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!;
    fireEvent.click(topBtn);
    expect(onToggle).toHaveBeenLastCalledWith("top");

    // Expanded: bottom button appears inside body and does not carry item row attributes
    rerender(<TurnProcessFold {...props} expanded={true} />);
    const body = container.querySelector<HTMLElement>("[data-turn-process-body]")!;
    const bottomBtn = body.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn).toBeTruthy();
    expect(bottomBtn.textContent).toContain("收起执行过程");
    expect(bottomBtn.getAttribute("aria-expanded")).toBe("true");
    expect(bottomBtn.hasAttribute("data-item-id")).toBe(false);
    expect(bottomBtn.hasAttribute("data-item-index")).toBe(false);
    expect(bottomBtn.hasAttribute("data-transcript-region")).toBe(false);

    fireEvent.click(bottomBtn);
    expect(onToggle).toHaveBeenLastCalledWith("bottom");
  });

  it("renders English label for bottom collapse button", () => {
    setActiveLocale("en-US");
    const { container } = renderFold({
      isActive: false,
      expanded: true,
    });
    const bottomBtn = container.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn.textContent).toContain("Collapse process");
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx`
Expected: FAIL because `[data-turn-process-top-toggle]` and `[data-turn-process-bottom-toggle]` do not exist yet.

- [ ] **Step 3: Implement bottom collapse button in `desktop/src/components/TurnProcessFold.tsx`**

Update `TurnProcessFoldProps` and render in `desktop/src/components/TurnProcessFold.tsx`:

```tsx
export type TurnProcessToggleSource = "top" | "bottom";

export interface TurnProcessFoldProps {
  groupKey: string;
  isActive: boolean;
  expanded: boolean;
  onToggle: (source?: TurnProcessToggleSource) => void;
  timing: TurnTiming | null;
  stepCount: number;
  toolCallCount: number;
  children: ReactNode;
}
```

In the JSX return:
- Add `data-turn-process-top-toggle=""` and `onClick={() => onToggle("top")}` to the top `<button>`.
- Inside `{expanded && (<div data-turn-process-body="" ...>)}`, right after `{children}`, render:

```tsx
          <div className="mt-1.5 flex items-center">
            <button
              type="button"
              data-turn-process-bottom-toggle=""
              aria-expanded={true}
              onClick={() => onToggle("bottom")}
              className="inline-flex items-center gap-1 rounded-md border border-line bg-raised/40 px-2 py-0.5 text-xs text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg"
            >
              <span aria-hidden="true" className="shrink-0">
                ▴
              </span>
              <span>{t("chat.turnProcess.collapseBottom")}</span>
            </button>
          </div>
```

- [ ] **Step 4: Run `TurnProcessFold.test.tsx` to verify all tests pass**

Run: `cd desktop && npx vitest run src/components/TurnProcessFold.test.tsx`
Expected: PASS (all existing + new tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/TurnProcessFold.tsx desktop/src/components/TurnProcessFold.test.tsx
git commit -m "feat(desktop): add bottom collapse button to expanded TurnProcessFold"
```

---

### Task 3: 在 `ChatView` 中接入底部收起视口保位并补充回归测试

**Files:**
- Modify: `desktop/src/components/ChatView.tsx` (`GroupedHistoryWindowProps`, `GroupedHistoryWindow`, `toggleFold`, `pendingBottomCollapseRef` + `useLayoutEffect`)
- Test: `desktop/src/components/ChatView.test.tsx`

**Interfaces:**
- Consumes: `TurnProcessToggleSource` (`desktop/src/components/TurnProcessFold.tsx`), `isFollowing`, `followIfAtBottom`, `requestRestore`, `planLayout`, `hostApi` in `ChatView.tsx`.
- Produces:
  - `GroupedHistoryWindowProps.onToggleFold: (groupKey: string, expanded: boolean, source?: TurnProcessToggleSource) => void`
  - Scroll anchoring guarantee when collapsing from `"bottom"`.

- [ ] **Step 1: Write the failing tests in `desktop/src/components/ChatView.test.tsx`**

Inside `describe("collapsibleTurnProcess experimental mode", ...)` in `desktop/src/components/ChatView.test.tsx`, add two tests:

```tsx
  it("collapses an expanded turn from the bottom button and restores scroll to the turn user message when not following", () => {
    const items: Item[] = [
      { type: "userMessage", id: "user-t1", text: "first turn" },
      { type: "agentMessage", id: "a1", text: "first reply" },
      { type: "userMessage", id: "user-t2", text: "second long turn" },
      { type: "thinking", id: "th2", text: "deep thinking", redacted: false },
      { type: "toolCall", id: "tc2", call_id: "c2", name: "bash", input: {}, status: "completed" },
      { type: "agentMessage", id: "a2", text: "second final report" },
      { type: "userMessage", id: "user-t3", text: "third turn" },
      { type: "agentMessage", id: "a3", text: "third reply" },
    ];
    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-bottom-collapse"
        collapsibleTurnProcess={true}
        turnActive={false}
      />,
    );

    const scroller = container.querySelector<HTMLDivElement>("[data-transcript-scroller]")!;
    // Expand turn 2 first
    const fold2 = container.querySelector<HTMLElement>('[data-turn-process-fold="user-t2"]')!;
    fireEvent.click(fold2.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold2.getAttribute("data-collapsed")).toBe("false");

    // Simulate user scrolled to the middle (not following bottom)
    Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 400 });
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, value: 2400 });
    scroller.scrollTop = 1200;
    fireEvent.scroll(scroller);

    // Mock geometry for remaining rows so user-t2 sits at content top 300
    const user2Row = scroller.querySelector<HTMLElement>('[data-item-id="user-t2"]')!;
    scroller.getBoundingClientRect = () =>
      ({
        top: 0,
        bottom: 400,
        height: 400,
        left: 0,
        right: 600,
        width: 600,
        x: 0,
        y: 0,
        toJSON: () => {},
      }) as DOMRect;
    user2Row.getBoundingClientRect = () =>
      ({
        top: 300 - scroller.scrollTop,
        bottom: 340 - scroller.scrollTop,
        height: 40,
        left: 0,
        right: 600,
        width: 600,
        x: 0,
        y: 300 - scroller.scrollTop,
        toJSON: () => {},
      }) as DOMRect;

    // Click bottom collapse button
    const bottomBtn = fold2.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!;
    expect(bottomBtn).toBeTruthy();
    fireEvent.click(bottomBtn);

    expect(fold2.getAttribute("data-collapsed")).toBe("true");
    expect(fold2.querySelector("[data-turn-process-bottom-toggle]")).toBeNull();
    // Viewport anchored to user-t2 top (300) minus 12px breathing offset = 288
    expect(scroller.scrollTop).toBe(288);
  });

  it("can re-expand from top button after collapsing from bottom button", () => {
    const items: Item[] = [
      { type: "userMessage", id: "user-t1", text: "question" },
      { type: "thinking", id: "th1", text: "thinking", redacted: false },
      { type: "agentMessage", id: "a1", text: "answer" },
    ];
    const { container } = render(
      <ChatView
        items={items}
        error={null}
        threadId="t-reexpand"
        collapsibleTurnProcess={true}
        turnActive={false}
      />,
    );

    const fold = container.querySelector<HTMLElement>('[data-turn-process-fold="user-t1"]')!;
    fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold.getAttribute("data-collapsed")).toBe("false");

    fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-bottom-toggle]")!);
    expect(fold.getAttribute("data-collapsed")).toBe("true");

    fireEvent.click(fold.querySelector<HTMLButtonElement>("[data-turn-process-top-toggle]")!);
    expect(fold.getAttribute("data-collapsed")).toBe("false");
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx -t "collapses an expanded turn from the bottom button"`
Expected: FAIL because `scroller.scrollTop` is not restored to `288`.

- [ ] **Step 3: Wire `source` and scroll preservation in `desktop/src/components/ChatView.tsx`**

1. Import `type TurnProcessToggleSource` from `./TurnProcessFold`.
2. Update `GroupedHistoryWindowProps.onToggleFold` to `(groupKey: string, expanded: boolean, source?: TurnProcessToggleSource) => void`, and pass `onToggle={(source) => onToggleFold(groupKey, !expanded, source)}` to `<TurnProcessFold>` (line 614).
3. In `ChatView`:
   - Add `const BOTTOM_COLLAPSE_OFFSET_PX = 12;` and:
   ```tsx
   const pendingBottomCollapseRef = useRef<{
     itemId: string;
     index: number;
     keepBottom: boolean;
   } | null>(null);
   ```
   - Update `toggleFold` (note: read `isFollowing`, `blocks`, `items` via refs or stable deps so `toggleFold` stays clean):
   ```tsx
   const blocksRef = useRef(blocks);
   blocksRef.current = blocks;

   const toggleFold = useCallback(
     (groupKey: string, expanded: boolean, source: TurnProcessToggleSource = "top") => {
       if (!expanded && source === "bottom") {
         if (isFollowing()) {
           pendingBottomCollapseRef.current = { itemId: "", index: -1, keepBottom: true };
         } else {
           const block = blocksRef.current?.find(
             (b) => b.kind === "turn" && b.groupKey === groupKey,
           );
           if (block && block.kind === "turn") {
             const userItem = itemsRef.current[block.userIndex];
             const reportItem =
               block.finalReportIndex !== null
                 ? itemsRef.current[block.finalReportIndex]
                 : undefined;
             const anchorItem = userItem?.id ? userItem : reportItem;
             const anchorIndex = userItem?.id
               ? block.userIndex
               : (block.finalReportIndex ?? block.userIndex);
             if (anchorItem?.id) {
               pendingBottomCollapseRef.current = {
                 itemId: anchorItem.id,
                 index: anchorIndex,
                 keepBottom: false,
               };
             }
           }
         }
       }
       setFoldExpanded(groupKey, expanded);
     },
     [isFollowing, setFoldExpanded],
   );
   ```
   - Add a `useLayoutEffect` right after `hostApi` / `pendingJumpRef` effect (so `hostApi` is already declared):
   ```tsx
   useLayoutEffect(() => {
     const pending = pendingBottomCollapseRef.current;
     if (!pending) return;
     pendingBottomCollapseRef.current = null;

     if (pending.keepBottom) {
       followIfAtBottom();
       planLayout();
       return;
     }

     const el = elRef.current;
     if (el && el.querySelector(`[data-item-id="${CSS.escape(pending.itemId)}"]`)) {
       requestRestore({ itemId: pending.itemId, offset: BOTTOM_COLLAPSE_OFFSET_PX });
       planLayout();
       return;
     }

     hostApi.requestFocus({
       index: pending.index,
       before: DEFAULT_LIMITS.buffer,
       after: 3 * DEFAULT_LIMITS.buffer,
     });
   }, [manualOverrides, followIfAtBottom, requestRestore, planLayout, hostApi]);
   ```
   *(Ensure `itemsRef` is defined above `toggleFold` if not already defined in `ChatView`.)*

- [ ] **Step 4: Run TypeScript check and Vitest suite**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx src/lib/i18n/i18nCoverage.test.ts
```
Expected: PASS (all tests green, zero TypeScript errors).

- [ ] **Step 5: Commit and run project CI**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx
git commit -m "feat(desktop): preserve scroll position when collapsing turn process from bottom"
```
Then run `cd yi-agent-rs && just ci-fast` (and `just ci` before merging to `main`).
