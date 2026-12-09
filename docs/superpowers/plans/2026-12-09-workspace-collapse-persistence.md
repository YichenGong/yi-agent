# Workspace Collapse Default & Persistence Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Default all sidebar workspaces to collapsed when no prior state exists, persist each workspace's expanded state in `localStorage` across app restarts, and auto-expand + persist when creating a new thread or revealing a thread from external navigation.

**Architecture:** Extract a pure `localStorage` persistence helper (`desktop/src/lib/workspaceExpansion.ts`) storing expanded workspace paths as a JSON string array under `yi-agent.expandedWorkspaces`, clear it on remote server switch in `cacheScope.ts`, flip `ThreadSidebar.tsx` from a negative `collapsed` set to a persisted positive `expanded` set, and emit `revealRequest` after `refreshThreads()` in `App.tsx`'s `newThread`.

**Tech Stack:** React 19, TypeScript, Vitest + Testing Library (`jsdom`).

## Global Constraints

- Spec source: `docs/superpowers/specs/2026-12-09-workspace-collapse-persistence-design.md`
- No new npm dependencies, no Rust/backend changes, no `preferences.json` schema changes.
- Keep existing DOM hooks (`data-ws-header`, `data-linked-child`, `aria-label` for `sidebar.expand` / `sidebar.collapse`), arrow glyphs (`▸` / `▾`), styles, and i18n keys unchanged.
- Never prune persisted expanded workspaces based on transient `groups` snapshots (cold start may render empty `groups` before `thread/listAll` resolves).
- Never mutate `expanded` or write `localStorage` during sidebar search filtering.
- All frontend gates must pass before finishing: `cd desktop && npx tsc --noEmit` and `cd desktop && npx vitest run` (and `cd yi-agent-rs && just desktop-check` if Node 22 environment is available).
- No emoji in code, comments, or commit messages. No `Co-Authored-By` lines in commits.

---

### Task 1: Add `workspaceExpansion.ts` persistence helper and unit tests

**Files:**
- Create: `desktop/src/lib/workspaceExpansion.ts`
- Create: `desktop/src/lib/workspaceExpansion.test.ts`

**Interfaces:**
- Consumes: `type StorageLike` from `desktop/src/lib/remoteConfig.ts`
- Produces:
  - `export const EXPANDED_WORKSPACES_STORAGE_KEY = "yi-agent.expandedWorkspaces"`
  - `export function loadExpandedWorkspaces(storage?: StorageLike): Set<string>`
  - `export function saveExpandedWorkspaces(expanded: ReadonlySet<string>, storage?: StorageLike): void`
  - `export function removeExpandedWorkspace(workspace: string, storage?: StorageLike): void`

- [ ] **Step 1: Write the failing unit tests**

Create `desktop/src/lib/workspaceExpansion.test.ts`:

```ts
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it } from "vitest";
import type { StorageLike } from "./remoteConfig";
import {
  EXPANDED_WORKSPACES_STORAGE_KEY,
  loadExpandedWorkspaces,
  removeExpandedWorkspace,
  saveExpandedWorkspaces,
} from "./workspaceExpansion";

afterEach(() => {
  localStorage.clear();
});

function throwingStorage(err: Error): StorageLike {
  return {
    getItem: () => {
      throw err;
    },
    setItem: () => {
      throw err;
    },
    removeItem: () => {
      throw err;
    },
  };
}

describe("workspaceExpansion", () => {
  it("returns an empty set when storage has no entry", () => {
    expect(loadExpandedWorkspaces()).toEqual(new Set());
  });

  it("round-trips expanded workspace paths", () => {
    saveExpandedWorkspaces(new Set(["/work/projA", "/work/projB"]));
    expect(loadExpandedWorkspaces()).toEqual(new Set(["/work/projA", "/work/projB"]));
  });

  it("returns an empty set for corrupt JSON or non-array payloads", () => {
    for (const raw of ["{not json", "null", "123", '"abc"', '{"a":1}']) {
      localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, raw);
      expect(loadExpandedWorkspaces()).toEqual(new Set());
    }
  });

  it("filters out invalid entries and deduplicates valid workspace paths", () => {
    localStorage.setItem(
      EXPANDED_WORKSPACES_STORAGE_KEY,
      JSON.stringify(["/work/projA", "", null, 42, "/work/projA", "/work/projB", {}]),
    );
    expect(loadExpandedWorkspaces()).toEqual(new Set(["/work/projA", "/work/projB"]));
  });

  it("degrades silently when storage throws on read or write", () => {
    const blocked = throwingStorage(new Error("blocked"));
    expect(loadExpandedWorkspaces(blocked)).toEqual(new Set());
    expect(() => saveExpandedWorkspaces(new Set(["/work/projA"]), blocked)).not.toThrow();
    expect(() => removeExpandedWorkspace("/work/projA", blocked)).not.toThrow();
  });

  it("removes a single workspace path without touching others", () => {
    saveExpandedWorkspaces(new Set(["/work/projA", "/work/projB"]));
    removeExpandedWorkspace("/work/projA");
    expect(loadExpandedWorkspaces()).toEqual(new Set(["/work/projB"]));
  });

  it("does not write when removing a workspace that is not stored", () => {
    let writes = 0;
    const map = new Map<string, string>();
    const s: StorageLike = {
      getItem: (k) => map.get(k) ?? null,
      setItem: (k, v) => {
        writes += 1;
        map.set(k, v);
      },
      removeItem: (k) => void map.delete(k),
    };
    removeExpandedWorkspace("/work/absent", s);
    expect(writes).toBe(0);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/workspaceExpansion.test.ts`
Expected: FAIL because `./workspaceExpansion` does not exist yet.

- [ ] **Step 3: Implement `desktop/src/lib/workspaceExpansion.ts`**

Create `desktop/src/lib/workspaceExpansion.ts`:

```ts
/**
 * 侧栏工作区展开状态的本机持久化。
 *
 * 语义：集合中记录「已展开」的工作区路径。无记录、存储不可用或数据损坏时
 * 统一回落到空集（即所有工作区默认收起），保持侧栏整洁。
 */
import type { StorageLike } from "./remoteConfig";

export const EXPANDED_WORKSPACES_STORAGE_KEY = "yi-agent.expandedWorkspaces";

function defaultStorage(): StorageLike | undefined {
  try {
    return "localStorage" in globalThis
      ? (globalThis.localStorage as StorageLike | undefined)
      : undefined;
  } catch {
    return undefined;
  }
}

export function loadExpandedWorkspaces(
  storage: StorageLike | undefined = defaultStorage(),
): Set<string> {
  if (!storage) return new Set();
  let raw: string | null;
  try {
    raw = storage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY);
  } catch {
    return new Set();
  }
  if (raw === null) return new Set();
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return new Set();
  }
  if (!Array.isArray(parsed)) return new Set();
  const out = new Set<string>();
  for (const item of parsed) {
    if (typeof item === "string" && item.length > 0) {
      out.add(item);
    }
  }
  return out;
}

export function saveExpandedWorkspaces(
  expanded: ReadonlySet<string>,
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (!storage) return;
  try {
    storage.setItem(
      EXPANDED_WORKSPACES_STORAGE_KEY,
      JSON.stringify(Array.from(expanded)),
    );
  } catch {
    // 隐私模式或存储配额满时静默降级：展开状态只是本地视图偏好。
  }
}

export function removeExpandedWorkspace(
  workspace: string,
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (!storage) return;
  const current = loadExpandedWorkspaces(storage);
  if (!current.has(workspace)) return;
  current.delete(workspace);
  saveExpandedWorkspaces(current, storage);
}
```

- [ ] **Step 4: Run unit tests and verify pass**

Run: `cd desktop && npx vitest run src/lib/workspaceExpansion.test.ts`
Expected: PASS (7 tests).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/workspaceExpansion.ts desktop/src/lib/workspaceExpansion.test.ts
git commit -m "feat(desktop): add workspace expansion localStorage helper"
```

---

### Task 2: Clear `yi-agent.expandedWorkspaces` on remote cache scope reset

**Files:**
- Modify: `desktop/src/lib/cacheScope.ts:13-16,108-115` (and `resetCacheScope` where cached keys are removed)
- Modify: `desktop/src/lib/cacheScope.test.ts`

**Interfaces:**
- Consumes: `EXPANDED_WORKSPACES_STORAGE_KEY` from `desktop/src/lib/workspaceExpansion.ts`
- Produces: `syncCacheScope` and `resetCacheScope` remove `EXPANDED_WORKSPACES_STORAGE_KEY` alongside `THREAD_LIST_CACHE_KEY`, `SELECTED_THREAD_KEY`, and `CONTENT_META_INDEX_KEY`.

- [ ] **Step 1: Read the rest of `desktop/src/lib/cacheScope.ts` (`resetCacheScope`) and add failing tests in `desktop/src/lib/cacheScope.test.ts`**

Inspect lines 120-208 of `desktop/src/lib/cacheScope.ts` to confirm where `resetCacheScope` clears keys.
In `desktop/src/lib/cacheScope.test.ts`:
- Import `EXPANDED_WORKSPACES_STORAGE_KEY` from `./workspaceExpansion`.
- In `"does nothing on the desktop build (no relay binding)"`, set `s.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, JSON.stringify(["/a"]))` and assert it remains untouched after `syncCacheScope(s)`.
- In `"clears all cached localStorage keys and marks IDB dirty when the url changes"`, set `s.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, JSON.stringify(["/a"]))` before switching url and assert `expect(s.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)).toBeNull()` after `syncCacheScope(s)`.
- In the `resetCacheScope` test(s), set `s.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, JSON.stringify(["/a"]))` and assert it is cleared.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/cacheScope.test.ts`
Expected: FAIL because `EXPANDED_WORKSPACES_STORAGE_KEY` is not cleared yet.

- [ ] **Step 3: Update `desktop/src/lib/cacheScope.ts`**

Import `EXPANDED_WORKSPACES_STORAGE_KEY` from `./workspaceExpansion` and add `storage.removeItem(EXPANDED_WORKSPACES_STORAGE_KEY);` in both `syncCacheScope` (alongside `CONTENT_META_INDEX_KEY`) and `resetCacheScope` (alongside the other `removeItem` calls).

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/cacheScope.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/cacheScope.ts desktop/src/lib/cacheScope.test.ts
git commit -m "feat(desktop): clear persisted workspace expansion on remote scope change"
```

---

### Task 3: Flip `ThreadSidebar.tsx` to persisted `expanded` state (default collapsed)

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:461,739-746,1886-1931,1995-2020,2130` (and the group context-menu remove handler)
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `loadExpandedWorkspaces`, `saveExpandedWorkspaces`, `EXPANDED_WORKSPACES_STORAGE_KEY` from `desktop/src/lib/workspaceExpansion.ts`
- Produces: `ThreadSidebar` initializes workspace expansion from `loadExpandedWorkspaces()`, defaults all unknown workspaces to collapsed, persists toggles/reveals/removals to `localStorage`, and does not mutate persisted state during search.

- [ ] **Step 1: Add failing tests for default-collapsed and persistence in `desktop/src/components/ThreadSidebar.test.tsx`**

Update `renderSidebar` in `desktop/src/components/ThreadSidebar.test.tsx` to accept an optional second parameter `{ seedExpanded?: boolean }`:
- When `seedExpanded` is `true` (default for existing unrelated tests so 3000+ lines of existing tests keep testing their own concerns without noise) AND `localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY) === null`, seed `saveExpandedWorkspaces(new Set((props.groups).map((g) => g.workspace)))` before rendering.
- When `seedExpanded` is `false`, do NOT touch `localStorage` so tests observe the real cold-start default.

Add a new `describe("ThreadSidebar workspace collapse default and persistence", ...)` block with tests using `renderSidebar(overrides, { seedExpanded: false })`:

```tsx
describe("ThreadSidebar workspace collapse default and persistence", () => {
  it("collapses all workspaces by default when localStorage is empty", () => {
    const { container } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).toContain("projA");
    expect(container.textContent).toContain("projB");
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
    expect(container.querySelectorAll('[aria-label="Expand"]').length).toBe(2);
  });

  it("persists expanded workspaces across remounts", () => {
    const first = renderSidebar({}, { seedExpanded: false });
    fireEvent.click(first.container.querySelectorAll('[aria-label="Expand"]')[0]!);
    expect(first.container.textContent).toContain("alpha-thread");
    expect(first.container.textContent).not.toContain("beta-thread");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([
      "/work/projA",
    ]);

    first.unmount();

    const second = renderSidebar({}, { seedExpanded: false });
    expect(second.container.textContent).toContain("alpha-thread");
    expect(second.container.textContent).not.toContain("beta-thread");
  });

  it("persists collapsing an expanded workspace", () => {
    localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, JSON.stringify(["/work/projA"]));
    const { container } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).toContain("alpha-thread");

    fireEvent.click(container.querySelector('[aria-label="Collapse"]')!);
    expect(container.textContent).not.toContain("alpha-thread");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([]);
  });

  it("falls back to all collapsed when stored data is corrupt", () => {
    localStorage.setItem(EXPANDED_WORKSPACES_STORAGE_KEY, "{bad json");
    const { container } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
  });

  it("keeps new workspaces collapsed when groups arrive asynchronously after mount", () => {
    const { container, rerender } = renderSidebar({ groups: [] }, { seedExpanded: false });
    rerender(<ThreadSidebar {...sidebarProps({ groups })} />);
    expect(container.textContent).not.toContain("alpha-thread");
    expect(container.textContent).not.toContain("beta-thread");
  });

  it("does not overwrite persisted state while searching", () => {
    const { container } = renderSidebar({}, { seedExpanded: false });
    const input = openSearchBox();
    fireEvent.change(input, { target: { value: "alpha" } });
    expect(container.textContent).toContain("alpha-thread");
    expect(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)).toBeNull();

    fireEvent.change(input, { target: { value: "" } });
    expect(container.textContent).not.toContain("alpha-thread");
  });

  it("auto-expands and persists the target workspace on revealRequest", () => {
    const { container, rerender } = renderSidebar({}, { seedExpanded: false });
    expect(container.textContent).not.toContain("beta-thread");

    rerender(
      <ThreadSidebar
        {...sidebarProps({ revealRequest: { threadId: "2", nonce: 1 } })}
      />,
    );
    expect(container.textContent).toContain("beta-thread");
    expect(container.textContent).not.toContain("alpha-thread");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([
      "/work/projB",
    ]);
  });

  it("removes a workspace from persisted expanded set when removed via context menu", () => {
    localStorage.setItem(
      EXPANDED_WORKSPACES_STORAGE_KEY,
      JSON.stringify(["/work/projA", "/work/projB"]),
    );
    const onRemoveWorkspace = vi.fn();
    const { container } = renderSidebar({ onRemoveWorkspace }, { seedExpanded: false });
    const header = container.querySelector('[data-ws-header="/work/projA"]')!;
    fireEvent.contextMenu(header);
    const removeBtn = Array.from(container.querySelectorAll('[role="menuitem"]')).find((el) =>
      el.textContent?.includes("Remove"),
    )!;
    fireEvent.click(removeBtn);
    expect(onRemoveWorkspace).toHaveBeenCalledWith("/work/projA");
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual([
      "/work/projB",
    ]);
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "workspace collapse default and persistence"`
Expected: FAIL because `ThreadSidebar` still defaults to expanded and does not persist.

- [ ] **Step 3: Update `desktop/src/components/ThreadSidebar.tsx`**

1. Import `loadExpandedWorkspaces`, `saveExpandedWorkspaces` from `../lib/workspaceExpansion`.
2. Replace `const [collapsed, setCollapsed] = useState<Set<string>>(new Set());` (line 461) with:
   ```ts
   // 已展开的工作区路径集合（正极性）：不在集合中即默认收起。
   const [expanded, setExpanded] = useState<Set<string>>(() => loadExpandedWorkspaces());
   ```
3. Add helpers near `toggleCollapse` (lines 739-746):
   ```ts
   const toggleCollapse = (ws: string) => {
     setExpanded((prev) => {
       const next = new Set(prev);
       if (next.has(ws)) next.delete(ws);
       else next.add(ws);
       saveExpandedWorkspaces(next);
       return next;
     });
   };

   const expandWorkspace = (ws: string) => {
     setExpanded((prev) => {
       if (prev.has(ws)) return prev;
       const next = new Set(prev);
       next.add(ws);
       saveExpandedWorkspaces(next);
       return next;
     });
   };

   const forgetWorkspaceExpansion = (ws: string) => {
     setExpanded((prev) => {
       if (!prev.has(ws)) return prev;
       const next = new Set(prev);
       next.delete(ws);
       saveExpandedWorkspaces(next);
       return next;
     });
   };
   ```
4. In `revealRequest` phase-1 effect (lines 1886-1929):
   - Replace the 3 `setCollapsed((prev) => { ... next.delete(...); ... })` blocks with `expandWorkspace(workspace)` / `expandWorkspace(owner)`.
5. In phase-2 `useLayoutEffect` dependency array (around line 2015), replace `collapsed` with `expanded`.
6. In `renderGroupNode` (line 2130), change:
   ```ts
   const isCollapsed = searching ? false : !expanded.has(g.workspace);
   ```
7. In the workspace context-menu remove action (where `onRemoveWorkspace(g.workspace)` is called), also call `forgetWorkspaceExpansion(g.workspace)`.

- [ ] **Step 4: Run the full `ThreadSidebar.test.tsx` suite**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: PASS. (If any existing test builds `<ThreadSidebar>` directly without `renderSidebar`, inspect it: if it tests collapse behavior, update it for default-collapsed; if it tests an unrelated feature on a direct `<ThreadSidebar>` render, either seed `localStorage` or click Expand first.)

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): default sidebar workspaces to collapsed and persist expansion"
```

---

### Task 4: Auto-expand and persist workspace on `newThread` in `App.tsx`

**Files:**
- Modify: `desktop/src/App.tsx:2840-2846`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `revealNonce`, `setRevealRequest` in `desktop/src/App.tsx`; `EXPANDED_WORKSPACES_STORAGE_KEY` from `desktop/src/lib/workspaceExpansion.ts`
- Produces: Creating a new thread emits a `revealRequest` after `sess.refreshThreads()` resolves so `ThreadSidebar` expands and persists the thread's workspace.

- [ ] **Step 1: Inspect `desktop/src/App.test.tsx` for existing `newThread` tests and add a failing test**

In `desktop/src/App.test.tsx`:
- Add a test verifying that when a workspace is initially collapsed (empty `localStorage`), triggering "New thread" in that workspace calls `thread/start`, refreshes `thread/listAll` with the new thread, expands the workspace in the sidebar so the new thread row is visible, and persists the workspace path into `localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)`.
- Check if any existing `App.test.tsx` test assumes sidebar workspaces are expanded on initial render without clicking Expand; if so, check whether it should click Expand or seed `EXPANDED_WORKSPACES_STORAGE_KEY`.

- [ ] **Step 2: Run the new `App.test.tsx` test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx`
Expected: New test FAILS because `newThread` does not emit `revealRequest`.

- [ ] **Step 3: Emit `revealRequest` in `App.tsx`'s `newThread`**

In `desktop/src/App.tsx` right after `const gs = await sess.refreshThreads();` (lines 2840-2845):

```ts
      const gs = await sess.refreshThreads();
      if (gs !== null) {
        const v = store.view(t.thread_id);
        v.mode = modeForThread(gs, sess.pinned, t.thread_id) ?? v.mode;
        force((n) => n + 1);
      }
      // 新建会话后揭示该行：若所属工作区处于收起态，自动展开并计入持久化状态，
      // 避免用户新建后在侧栏看不到刚创建的会话。必须在 refreshThreads 之后发出，
      // 这样侧栏才能在最新 groups 里定位到新会话的所属工作区。
      revealNonce.current += 1;
      setRevealRequest({ threadId: t.thread_id, nonce: revealNonce.current });
      return t.thread_id;
```

- [ ] **Step 4: Run `App.test.tsx` and full frontend verification**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run
```
Expected: 0 TypeScript errors, all Vitest test files PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): auto-expand and persist workspace on new thread"
```

---

### Task 5: Update project progress docs and run final verification

**Files:**
- Modify: `docs/project-management/` (if desktop sidebar progress item exists; check before editing)

- [ ] **Step 1: Check `docs/project-management/` for desktop sidebar tracking**

Search `docs/project-management/` for `ThreadSidebar` or `sidebarWidth` to see whether a module doc tracks desktop sidebar persistence; if applicable, add a `[x]` item with file:line evidence and update `docs/project-management/README.md` counts.

- [ ] **Step 2: Run final desktop gate**

Run:
```bash
cd desktop && npx tsc --noEmit && npx vitest run
```
Expected: PASS with 0 errors and 0 failed tests.

- [ ] **Step 3: Commit docs update (if modified)**

```bash
git add docs/project-management/
git commit -m "docs: record workspace collapse persistence completion"
```
