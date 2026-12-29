# New Thread Draft Preservation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Preserve an unsent new-session draft (text, inline links, pending attachments, pending quotes, workspace, mode, model, and reasoning effort) when the user leaves the New Session page to view existing sessions or the project kanban and returns via "+ 新建会话" or `Cmd/Ctrl + N`.

**Architecture:** Separate leaving the draft view (`leaveDraftThread`, which stashes non-empty drafts in an in-memory ref and preserves `__draft__` attachments/quotes) from discarding the draft (`clearDraftState`, used on send success, slot switching, and empty-draft exit). Restore the stashed draft on generic `enterDraftThread()` calls while keeping explicit `enterDraftThread(preferredCwd)` calls (workspace right-click / add workspace) starting a clean draft for that workspace.

**Tech Stack:** React 19, TypeScript, Vitest, `@testing-library/react`.

## Global Constraints

- Scope is strictly `desktop`: do not modify Rust crates, RPC protocol, CSS, or i18n strings.
- Keep the stashed draft strictly in client memory (no `localStorage` persistence), matching existing threads' unsent drafts in `ThreadStore`.
- Preserve existing behavior for explicit `preferredCwd` entry points (workspace right-click "New thread here" and "+ 添加工作区"), slot switching (`useSlotSwitching`), and post-send cleanup (`useComposerActions`).
- `UseDraftThreadLifecycleDeps.draftAttachments` and `draftQuotes` must be optional (defaulting to `[]`) so existing test harnesses remain backward-compatible.
- Follow TDD: write each failing test first, run it to verify the expected failure, then implement the minimal change and re-run.
- Use conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.

---

### Task 1: Add `hasDraftContent` helper in `desktop/src/lib/draftThread.ts`

**Files:**
- Modify: `desktop/src/lib/draftThread.ts:1-32`
- Create: `desktop/src/lib/draftThread.test.ts`

**Interfaces:**
- Consumes: `PendingAttachment` from `desktop/src/lib/attachmentLimits.ts`, `PendingQuote` from `desktop/src/lib/textQuoteAnchor.ts`, `DraftThread` from `desktop/src/lib/draftThread.ts`
- Produces: `hasDraftContent(draft: DraftThread | null, attachments?: readonly PendingAttachment[], quotes?: readonly PendingQuote[]): boolean` exported from `desktop/src/lib/draftThread.ts`

- [ ] **Step 1: Write the failing test in `desktop/src/lib/draftThread.test.ts`**

Create `desktop/src/lib/draftThread.test.ts`:

```ts
import { describe, expect, it } from "vitest";

import type { PendingAttachment } from "./attachmentLimits";
import { hasDraftContent, type DraftThread } from "./draftThread";
import type { PendingQuote } from "./textQuoteAnchor";

function makeDraft(overrides: Partial<DraftThread> = {}): DraftThread {
  return {
    cwd: "/w",
    mode: "normal",
    modelRef: null,
    reasoningEffort: null,
    text: "",
    links: [],
    ...overrides,
  };
}

describe("hasDraftContent", () => {
  it("returns false for null draft with no attachments or quotes", () => {
    expect(hasDraftContent(null)).toBe(false);
    expect(hasDraftContent(null, [], [])).toBe(false);
  });

  it("returns false for empty or whitespace-only text without links, attachments, or quotes", () => {
    expect(hasDraftContent(makeDraft({ text: "" }))).toBe(false);
    expect(hasDraftContent(makeDraft({ text: "   \n\t  " }))).toBe(false);
  });

  it("returns true when text has non-whitespace characters", () => {
    expect(hasDraftContent(makeDraft({ text: "hello" }))).toBe(true);
    expect(hasDraftContent(makeDraft({ text: "  hi  " }))).toBe(true);
  });

  it("returns true when inline links exist even if text is blank", () => {
    expect(
      hasDraftContent(
        makeDraft({
          text: "",
          links: [{ id: "l1", start: 0, end: 4, label: "@doc", url: "https://example.com" }],
        }),
      ),
    ).toBe(true);
  });

  it("returns true when pending attachments exist even if text is empty", () => {
    const file: PendingAttachment = {
      path: "/tmp/a.pdf",
      name: "a.pdf",
      size: 12,
      kind: "document",
    };
    expect(hasDraftContent(makeDraft(), [file], [])).toBe(true);
  });

  it("returns true when pending quotes exist even if text is empty", () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "i1",
      text: "quoted",
      textOffset: 0,
    };
    expect(hasDraftContent(makeDraft(), [], [quote])).toBe(true);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/lib/draftThread.test.ts
```
Expected: FAIL because `hasDraftContent` is not exported from `desktop/src/lib/draftThread.ts`.

- [ ] **Step 3: Implement `hasDraftContent` in `desktop/src/lib/draftThread.ts`**

Update `desktop/src/lib/draftThread.ts`:

```ts
import type { PendingAttachment } from "./attachmentLimits";
import type { DraftInlineLink } from "./inlineLinks";
import type { PendingQuote } from "./textQuoteAnchor";
import type { ThreadMode } from "./threadPermissionMode";
```

And append at the bottom of `desktop/src/lib/draftThread.ts`:

```ts
/**
 * 判断草稿是否含有值得在切换会话时保留的未发送内容。
 *
 * 与发送闸门同口径：非空白文本、行内链接、待发附件或待发引用任一非空即视为有内容；
 * 仅空白字符且无附件/引用视为空草稿，离开时不暂存，避免抢占下次新建时的默认 cwd。
 */
export function hasDraftContent(
  draft: DraftThread | null,
  attachments: readonly PendingAttachment[] = [],
  quotes: readonly PendingQuote[] = [],
): boolean {
  if (draft !== null && (draft.text.trim().length > 0 || draft.links.length > 0)) {
    return true;
  }
  return attachments.length > 0 || quotes.length > 0;
}
```

- [ ] **Step 4: Run test to verify it passes**

Run:
```bash
cd desktop && npx vitest run src/lib/draftThread.test.ts
```
Expected: PASS (6 tests passed).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/lib/draftThread.ts desktop/src/lib/draftThread.test.ts
git commit -m "feat(desktop): add hasDraftContent helper for new-thread draft preservation"
```

---

### Task 2: Stash and restore non-empty drafts in `useDraftThreadLifecycle`

**Files:**
- Modify: `desktop/src/hooks/useDraftThreadLifecycle.ts:21-262`
- Test: `desktop/src/hooks/useDraftThreadLifecycle.test.tsx`

**Interfaces:**
- Consumes: `hasDraftContent`, `DRAFT_ATTACHMENT_KEY`, `DraftThread` from `desktop/src/lib/draftThread.ts`; `resolveDraftCwd`, `readNewThreadDefaults` from `desktop/src/lib/newThreadDefaults.ts`
- Produces:
  - `UseDraftThreadLifecycleDeps.draftAttachments?: readonly PendingAttachment[]`
  - `UseDraftThreadLifecycleDeps.draftQuotes?: readonly PendingQuote[]`
  - `leaveDraftThread: () => void` returned from `useDraftThreadLifecycle`
  - Updated `enterDraftThread(preferredCwd?: string | null): void`, `clearDraftState(): void`, and `setKanbanProjectSafe(cwd: string | null): void`

- [ ] **Step 1: Write failing tests in `desktop/src/hooks/useDraftThreadLifecycle.test.tsx`**

1. Extend `makeHarness` in `desktop/src/hooks/useDraftThreadLifecycle.test.tsx` so `deps` passes `draftAttachments` / `draftQuotes` backed by `pending.current[DRAFT_ATTACHMENT_KEY]` / `pendingQuotes.current[DRAFT_ATTACHMENT_KEY]` (reading dynamically via getters on `deps` or via updated props on rerender — using getters on `deps` or passing `initialPending` / `initialPendingQuotes` into `deps` so `renderHook(({ deps }) => useDraftThreadLifecycle(deps))` works cleanly). Specifically, in `makeHarness`:
```ts
    get draftAttachments() {
      return pending.current[DRAFT_ATTACHMENT_KEY] ?? [];
    },
    get draftQuotes() {
      return pendingQuotes.current[DRAFT_ATTACHMENT_KEY] ?? [];
    },
```
2. Add tests inside `desktop/src/hooks/useDraftThreadLifecycle.test.tsx`:

```ts
  describe("leaveDraftThread and draft restoration", () => {
    it("stashes a non-empty draft on leaveDraftThread and restores it on enterDraftThread()", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }, { path: "/other", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "yolo",
          modelRef: "claude",
          reasoningEffort: "high",
          text: "unfinished prompt",
          links: [{ id: "l1", start: 0, end: 4, label: "@doc", url: "https://example.com" }],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/draft.pdf" })],
        },
        initialPendingQuotes: {
          [DRAFT_ATTACHMENT_KEY]: [
            { id: "q1", itemId: "i1", text: "quoted", textOffset: 0 },
          ],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());

      expect(h.draftThreadRef.current).toBeNull();
      expect(h.setDraftThread).toHaveBeenLastCalledWith(null);
      expect(h.setDraftError).toHaveBeenLastCalledWith(null);
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/draft.pdf" }),
      ]);
      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toHaveLength(1);

      // Subsequent thread switches call leaveDraftThread while draftThread is null:
      // must NOT discard the stashed draft.
      act(() => result.current.leaveDraftThread());

      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current).toEqual({
        cwd: "/w",
        mode: "yolo",
        modelRef: "claude",
        reasoningEffort: "high",
        text: "unfinished prompt",
        links: [{ id: "l1", start: 0, end: 4, label: "@doc", url: "https://example.com" }],
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/draft.pdf" }),
      ]);
      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toHaveLength(1);
    });

    it("stashes a draft that has only attachments or quotes when leaving", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/only-file.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.cwd).toBe("/w");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/only-file.pdf" }),
      ]);
    });

    it("does not stash an empty draft on leaveDraftThread so next entry resolves fresh defaults", () => {
      const store = new ThreadStore();
      const currentView = writeDraftThread(store, "t2", "/new-cur");
      const h = makeHarness({
        current: currentView,
        workspaces: [{ path: "/old", exists: true }, { path: "/new-cur", exists: true }],
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "   ",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.cwd).toBe("/new-cur");
      expect(h.draftThreadRef.current?.text).toBe("");
    });

    it("keeps active draft intact when enterDraftThread() is called again without preferredCwd", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "keep typing",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/keep.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.text).toBe("keep typing");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/keep.pdf" }),
      ]);
    });

    it("discards stashed draft and attachments when enterDraftThread(preferredCwd) specifies a workspace", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }, { path: "/other", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "old draft",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/old.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread("/other"));

      expect(h.draftThreadRef.current?.cwd).toBe("/other");
      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    });

    it("falls back to an existing workspace if the stashed cwd no longer exists", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/gone", exists: false },
          { path: "/alive", exists: true },
        ],
        initialDraft: {
          cwd: "/gone",
          mode: "yolo",
          modelRef: "m1",
          reasoningEffort: "low",
          text: "preserve me",
          links: [],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current).toEqual({
        cwd: "/alive",
        mode: "yolo",
        modelRef: "m1",
        reasoningEffort: "low",
        text: "preserve me",
        links: [],
      });
    });

    it("clearDraftState also clears any stashed draft so next enterDraftThread starts empty", () => {
      const h = makeHarness({
        workspaces: [{ path: "/w", exists: true }],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "to be cleared",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/a.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.clearDraftState());
      act(() => result.current.enterDraftThread());

      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
    });
  });
```

3. Update the existing `setKanbanProjectSafe` test in `desktop/src/hooks/useDraftThreadLifecycle.test.tsx:578-598` (`"clears the draft and opens the kanban project for a non-null cwd"` — note its original fixture had `text: ""` *with* `initialPending: { [DRAFT_ATTACHMENT_KEY]: [attachment()] }`, which under `hasDraftContent` is now a **non-empty** draft):
   - Split it into two explicit cases:
     - **Empty draft** (`text: ""`, no links/attachments/quotes): opening kanban with a non-null `cwd` clears the draft (`draftThreadRef.current === null`), does not stash it, and sets kanban project to `cwd`.
     - **Non-empty draft** (with text or `initialPending: { [DRAFT_ATTACHMENT_KEY]: [attachment()] }`): opening kanban with a non-null `cwd` stashes the draft and preserves `pending[DRAFT_ATTACHMENT_KEY]`, sets kanban project to `cwd`, and a subsequent `enterDraftThread()` restores the draft and its attachments intact.

- [ ] **Step 2: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx
```
Expected: FAIL because `leaveDraftThread` is not implemented yet.

- [ ] **Step 3: Implement stashing and restoration in `desktop/src/hooks/useDraftThreadLifecycle.ts`**

In `desktop/src/hooks/useDraftThreadLifecycle.ts`:
1. Import `useRef` from `"react"` and `hasDraftContent` from `"../lib/draftThread"`.
2. Add optional `draftAttachments?: readonly PendingAttachment[]` and `draftQuotes?: readonly PendingQuote[]` to `UseDraftThreadLifecycleDeps` (defaulting to `[]` in destructuring).
3. Add `const stashedDraftRef = useRef<DraftThread | null>(null);` inside `useDraftThreadLifecycle`.
4. Add `clearDraftBuckets()` helper to clear `pending[DRAFT_ATTACHMENT_KEY]` and `pendingQuotes[DRAFT_ATTACHMENT_KEY]` cleanly, and `focusDraftNavigation()` helper for the shared navigation reset (`setDraftError(null)`, `store.clearSelection()`, `sess.setCurrentId(null)`, `sideSessionRef.current.closeSide("new-draft")`, `sess.setPanelOpen(false)`, `trace.controller.close()`, `setKanbanProject(null)`).
5. Update `clearDraftState`:
```ts
  const clearDraftState = (): void => {
    stashedDraftRef.current = null;
    draftThreadRef.current = null;
    setDraftThread(null);
    setDraftError(null);
    clearDraftBuckets();
  };
```
6. Add `leaveDraftThread`:
```ts
  /**
   * 离开新建草稿视图（切到已有会话或打开看板）：
   * - 当前不在草稿态时直接早退，绝不覆盖此前已暂存的草稿；
   * - 草稿有未发送内容（非空白文本、链接、附件或引用）时暂存并保留 `__draft__` 桶；
   * - 草稿为空时彻底清空，避免空草稿抢占下次进入时的默认 cwd。
   */
  const leaveDraftThread = (): void => {
    const active = draftThreadRef.current;
    if (active === null) return;
    if (hasDraftContent(active, draftAttachments, draftQuotes)) {
      stashedDraftRef.current = active;
      draftThreadRef.current = null;
      setDraftThread(null);
      setDraftError(null);
      return;
    }
    clearDraftState();
  };
```
7. Update `enterDraftThread`:
```ts
  const enterDraftThread = (preferredCwd?: string | null): void => {
    const explicitWorkspace = preferredCwd != null;
    const currentThreadCwd = current?.info?.cwd ?? null;
    const defaults = readNewThreadDefaults(activeSlotRef.current);

    if (!explicitWorkspace) {
      if (draftThreadRef.current !== null) {
        focusDraftNavigation();
        return;
      }
      const stashed = stashedDraftRef.current;
      if (stashed !== null) {
        stashedDraftRef.current = null;
        const cwd = resolveDraftCwd({
          preferredCwd: stashed.cwd ?? undefined,
          currentThreadCwd,
          rememberedCwd: defaults.cwd ?? undefined,
          workspaces: sess.workspaces,
        });
        const restored: DraftThread = { ...stashed, cwd };
        draftThreadRef.current = restored;
        setDraftThread(restored);
        focusDraftNavigation();
        return;
      }
    }

    stashedDraftRef.current = null;
    const cwd = resolveDraftCwd({
      preferredCwd: preferredCwd ?? undefined,
      currentThreadCwd,
      rememberedCwd: defaults.cwd ?? undefined,
      workspaces: sess.workspaces,
    });
    const draft: DraftThread = {
      cwd,
      mode: defaults.mode ?? "normal",
      modelRef: defaults.modelRef ?? null,
      reasoningEffort: defaults.reasoningEffort ?? null,
      text: "",
      links: [],
    };
    draftThreadRef.current = draft;
    setDraftThread(draft);
    clearDraftBuckets();
    focusDraftNavigation();
  };
```
8. Update `setKanbanProjectSafe`:
```ts
  const setKanbanProjectSafe = (cwd: string | null): void => {
    if (cwd !== null) leaveDraftThread();
    setKanbanProject(cwd);
  };
```
9. Return `leaveDraftThread` alongside existing returned functions.

- [ ] **Step 4: Run `useDraftThreadLifecycle.test.tsx` to verify it passes**

Run:
```bash
cd desktop && npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx
```
Expected: PASS (all tests in `useDraftThreadLifecycle.test.tsx` pass).

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/hooks/useDraftThreadLifecycle.ts desktop/src/hooks/useDraftThreadLifecycle.test.tsx
git commit -m "feat(desktop): stash and restore non-empty new-thread drafts on view switch"
```

---

### Task 3: Wire `leaveDraftThread` through `useThreadSelection` and `App`, and add integration tests

**Files:**
- Modify: `desktop/src/hooks/useThreadSelection.ts:169-191,873-876`
- Modify: `desktop/src/App.tsx:1573-1600,1908-1911`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `leaveDraftThread` and `draftAttachments`/`draftQuotes` deps from `useDraftThreadLifecycle` (Task 2)
- Produces: `ThreadSelectionDeps.onLeaveDraft?: () => void` on `useThreadSelection`, wired to `leaveDraftThread` in `App.tsx`

- [ ] **Step 1: Write the failing integration test in `desktop/src/App.test.tsx`**

Inside `describe("App 新建会话草稿态", ...)` in `desktop/src/App.test.tsx` (near line 14050), add:

```ts
  it("preserves draft text and attachments across switching to existing threads and kanban, then clears after send", async () => {
    seedThread();
    defaultWorkspaces();
    state.dataSources["kanban/installed"] = () => ({ installed: ["/w"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 1. 进入新建会话草稿页，输入多句话并拖入附件。
    await clickNewThread();
    fireEvent.change(draftTextBox(), { target: { value: "第一句\n第二句" } });
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({
        payload: { type: "drop", paths: ["/tmp/spec.pdf"], position: { x: 10, y: 10 } },
      });
    });
    expect(draftTextBox().value).toBe("第一句\n第二句");
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 2. 切到已有会话查阅信息。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(screen.queryByTestId("workspace-bubble")).toBeNull());

    // 3. 再切去项目看板（连续跳转不得冲掉暂存草稿）。
    fireEvent.click(document.querySelector('[data-kanban-row="/w"]')!);
    expect(await screen.findByText("项目卡")).toBeTruthy();

    // 4. 点回「+ 新建会话」：此前输入与附件原样恢复。
    await clickNewThread();
    expect(screen.getByTestId("workspace-bubble")).toBeTruthy();
    expect(draftTextBox().value).toBe("第一句\n第二句");
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 5. 真正发送首条消息后，再点「+ 新建会话」应为空白。
    await submitDraft("第一句\n第二句");
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
    await clickNewThread();
    expect(draftTextBox().value).toBe("");
    expect(screen.queryByTestId("attachment-chips")).toBeNull();
  });
```

- [ ] **Step 2: Run the new integration test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/App.test.tsx -t "preserves draft text and attachments across switching"
```
Expected: FAIL because `App.tsx` still passes `onClearDraft: clearDraftState` to `useThreadSelection` and `draftTextBox().value` is `""`.

- [ ] **Step 3: Update `useThreadSelection.ts` and `App.tsx`**

1. In `desktop/src/hooks/useThreadSelection.ts`:
   - Rename `onClearDraft?: () => void;` to `onLeaveDraft?: () => void;` in `ThreadSelectionDeps` (update doc comment to note leaving draft view stashes non-empty drafts).
   - Destructure `onLeaveDraft` instead of `onClearDraft`.
   - Call `onLeaveDraft?.();` at line 875.

2. In `desktop/src/App.tsx`:
   - In the `useDraftThreadLifecycle(...)` call (~line 1573):
     - Destructure `leaveDraftThread` alongside `clearDraftState`, `enterDraftThread`, etc.
     - Pass `draftAttachments: pending[DRAFT_ATTACHMENT_KEY]` and `draftQuotes: pendingQuotes[DRAFT_ATTACHMENT_KEY]`.
   - In the `useThreadSelection(...)` call (~line 1909):
     - Replace `onClearDraft: clearDraftState,` with `onLeaveDraft: leaveDraftThread,`.
   - Confirm `useSlotSwitching` (~line 3088) still passes `onClearDraft: clearDraftState` and `useComposerActions` (~line 2037) still passes `clearDraft: clearDraftState`.

- [ ] **Step 4: Run targeted tests, typecheck, and full desktop test suite**

Run:
```bash
cd desktop && npx vitest run src/lib/draftThread.test.ts src/hooks/useDraftThreadLifecycle.test.tsx src/App.test.tsx -t "App 新建会话草稿态|hasDraftContent|useDraftThreadLifecycle" && npx tsc --noEmit && npm test
```
Expected: PASS (0 type errors, all desktop tests pass, including `re-entering draft (workspace right-click New thread here) clears previous draft attachments` and the new preservation test).

- [ ] **Step 5: Commit Task 3**

```bash
git add desktop/src/hooks/useThreadSelection.ts desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): preserve new-thread draft when switching sessions or kanban"
```
