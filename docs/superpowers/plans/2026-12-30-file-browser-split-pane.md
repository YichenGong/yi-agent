# File Browser Split-Pane Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Upgrade the desktop right sidebar (`ThreadDetailPanel`) so viewing workspace files displays a left-right split pane (file content on the left, persistent collapsible/resizable file tree on the right) with single-click preview tabs and double-click/edit pinning.

**Architecture:** `useWorkspaceTabs` gains a `preview?: boolean` flag on `file` tabs, a `pinFileTab` transition, dirty-triggered auto-pinning, and in-place `files` → `file` replacement. `ThreadDetailPanel` mounts a single keep-alive `FileExplorerPane` instance shared across `files` and all `file` tabs, auto-widens to `640px` when split on desktop (clamped by `viewportSafeWidth` without overwriting persisted `panelWidth`), and falls back to an overlay drawer on mobile or narrow widths (`< 480px`).

**Tech Stack:** TypeScript, React 19, Tailwind CSS, Vitest, Testing Library (`desktop/`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-30-file-browser-split-pane-design.md`
- All UI strings must go through `desktop/src/lib/i18n/` (`messages/en/shell.ts` and `messages/zh/shell.ts`) with matching keys.
- `FileExplorerPane` must remain a single keep-alive instance per `threadId` (`key={`files-${threadId}`}`), and its `active` prop must be `true` only when visibly rendered (`activeKind === "files" || (activeKind === "file" && treeOpen)`).
- Auto-widening to `SPLIT_FILE_PANEL_WIDTH = 640` must never write to `savePanelWidth` unless the user explicitly drags the left resize handle.
- Desktop split threshold: `!isMobile && effectiveWidth >= 480`; mobile or `< 480px` renders the file tree as a right overlay drawer that closes after selecting a file.
- Run desktop verification (`cd desktop && npm test && npm run typecheck && npm run build`) before claiming done; commit using conventional commits without `Co-Authored-By`.

---

### Task 1: File Tree Width Persistence & i18n Keys

**Files:**
- Create: `desktop/src/lib/fileTreeWidth.ts`
- Create: `desktop/src/lib/fileTreeWidth.test.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`

**Interfaces:**
- Consumes: `createPersistedWidth` from `desktop/src/lib/persistedWidth.ts`
- Produces:
  - `DEFAULT_FILE_TREE_WIDTH = 220`, `MIN_FILE_TREE_WIDTH = 160`, `MAX_FILE_TREE_WIDTH = 360`, `FILE_TREE_WIDTH_STORAGE_KEY = "yi-agent.fileTreeWidth"`
  - `clampFileTreeWidth(px: number): number`, `loadFileTreeWidth(): number`, `saveFileTreeWidth(px: number): void`
  - i18n keys: `"app.files.toggleTree.show"`, `"app.files.toggleTree.hide"`, `"app.files.resizeTreeAria"`

- [ ] **Step 1: Write failing unit tests for `fileTreeWidth`**

Create `desktop/src/lib/fileTreeWidth.test.ts`:

```ts
import { beforeEach, describe, expect, it } from "vitest";
import {
  DEFAULT_FILE_TREE_WIDTH,
  FILE_TREE_WIDTH_STORAGE_KEY,
  MAX_FILE_TREE_WIDTH,
  MIN_FILE_TREE_WIDTH,
  clampFileTreeWidth,
  loadFileTreeWidth,
  saveFileTreeWidth,
} from "./fileTreeWidth";

describe("fileTreeWidth", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("clamps values into [MIN, MAX] and falls back to default for non-finite input", () => {
    expect(clampFileTreeWidth(Number.NaN)).toBe(DEFAULT_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(Number.POSITIVE_INFINITY)).toBe(DEFAULT_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(MIN_FILE_TREE_WIDTH - 40)).toBe(MIN_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(MAX_FILE_TREE_WIDTH + 80)).toBe(MAX_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(250)).toBe(250);
  });

  it("returns default when storage is empty or corrupt", () => {
    expect(loadFileTreeWidth()).toBe(DEFAULT_FILE_TREE_WIDTH);
    localStorage.setItem(FILE_TREE_WIDTH_STORAGE_KEY, "not-a-number");
    expect(loadFileTreeWidth()).toBe(DEFAULT_FILE_TREE_WIDTH);
  });

  it("persists and loads clamped width", () => {
    saveFileTreeWidth(280);
    expect(loadFileTreeWidth()).toBe(280);
    saveFileTreeWidth(999);
    expect(loadFileTreeWidth()).toBe(MAX_FILE_TREE_WIDTH);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/fileTreeWidth.test.ts`
Expected: FAIL because `./fileTreeWidth` does not exist yet.

- [ ] **Step 3: Implement `fileTreeWidth.ts` and add i18n keys**

Create `desktop/src/lib/fileTreeWidth.ts`:

```ts
import { createPersistedWidth } from "./persistedWidth";

/** Split file-browser right tree width persisted to localStorage, in CSS pixels. */
export const DEFAULT_FILE_TREE_WIDTH = 220;
export const MIN_FILE_TREE_WIDTH = 160;
export const MAX_FILE_TREE_WIDTH = 360;
export const FILE_TREE_WIDTH_STORAGE_KEY = "yi-agent.fileTreeWidth";

const width = createPersistedWidth({
  storageKey: FILE_TREE_WIDTH_STORAGE_KEY,
  defaultPx: DEFAULT_FILE_TREE_WIDTH,
  minPx: MIN_FILE_TREE_WIDTH,
  maxPx: MAX_FILE_TREE_WIDTH,
});

export const clampFileTreeWidth = width.clamp;
export const loadFileTreeWidth = width.load;
export const saveFileTreeWidth = width.save;
```

Add to `desktop/src/lib/i18n/messages/en/shell.ts` right after `"app.files.dnd.errorDismiss"`:

```ts
  "app.files.toggleTree.show": "Show file tree",
  "app.files.toggleTree.hide": "Hide file tree",
  "app.files.resizeTreeAria": "Resize file tree",
```

Add to `desktop/src/lib/i18n/messages/zh/shell.ts` right after `"app.files.dnd.errorDismiss"`:

```ts
  "app.files.toggleTree.show": "显示文件目录",
  "app.files.toggleTree.hide": "隐藏文件目录",
  "app.files.resizeTreeAria": "调整文件目录宽度",
```

- [ ] **Step 4: Run tests and i18n parity check**

Run: `cd desktop && npx vitest run src/lib/fileTreeWidth.test.ts src/lib/i18n/i18n.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/fileTreeWidth.ts desktop/src/lib/fileTreeWidth.test.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/lib/i18n/messages/zh/shell.ts
git commit -m "feat(desktop): add file tree width persistence and split-pane i18n keys"
```

---

### Task 2: Preview & Pin Tab State Machine in `useWorkspaceTabs`

**Files:**
- Modify: `desktop/src/hooks/useWorkspaceTabs.ts`
- Modify: `desktop/src/hooks/useWorkspaceTabs.test.ts`

**Interfaces:**
- Produces:
  - `WorkspaceTab` `file` variant adds `preview?: boolean`
  - `OpenFileTabOptions = { preview?: boolean }`
  - `openFileTab(state: ThreadWorkspaceState, path: string, options?: OpenFileTabOptions): ThreadWorkspaceState`
  - `pinFileTab(state: ThreadWorkspaceState, tabId: string): ThreadWorkspaceState`
  - `UseWorkspaceTabsResult.openFileTab: (path: string, options?: OpenFileTabOptions) => void`
  - `UseWorkspaceTabsResult.pinFileTab: (tabId: string) => void`

- [ ] **Step 1: Write failing tests in `useWorkspaceTabs.test.ts`**

Append a new `describe("preview and pin file tabs", ...)` block to `desktop/src/hooks/useWorkspaceTabs.test.ts` covering:
1. `openFileTab(filesState, "a.ts", { preview: true })` replaces the active `files` tab in place with a `preview: true` file tab.
2. Opening `"b.ts"` with `{ preview: true }` replaces the unpinned clean preview tab `"a.ts"` in place (same array index, new `id`, `preview: true`).
3. Opening `"b.ts"` with `{ preview: false }` when `"b.ts"` is already open as preview upgrades it to `preview: false` without duplicating or changing its `id`.
4. Opening an already-pinned file with `{ preview: true }` focuses it and does NOT downgrade it to `preview: true`.
5. `pinFileTab(state, tabId)` sets `preview: false` and is a no-op (same reference) when already pinned or non-file.
6. `setFileTabDirty(state, tabId, true)` automatically sets `preview: false` so subsequent preview clicks open a new tab instead of overwriting the dirty tab.
7. `openSingletonTab(state, "files")` when at least one `file` tab exists focuses the active/last `file` tab (and removes redundant active `new_tab`) instead of creating a new `files` tab.
8. `remapFileTabPathsInState` preserves `preview: true`.

```ts
describe("preview and pin file tabs", () => {
  it("replaces active files tab in place on first file open", () => {
    const withFiles = openSingletonTab(createInitialWorkspaceState(), "files");
    const opened = openFileTab(withFiles, "src/a.ts", { preview: true });
    expect(opened.tabs).toHaveLength(1);
    expect(opened.tabs[0]).toMatchObject({
      kind: "file",
      path: "src/a.ts",
      title: "a.ts",
      preview: true,
    });
    expect(opened.activeTabId).toBe(opened.tabs[0].id);
  });

  it("reuses a clean preview tab in place with a fresh id", () => {
    let state = openSingletonTab(createInitialWorkspaceState(), "subagents");
    state = openFileTab(state, "src/a.ts", { preview: true });
    const firstPreviewId = state.activeTabId;
    state = openFileTab(state, "src/b.ts", { preview: false });
    state = openFileTab(state, "src/c.ts", { preview: true });

    expect(state.tabs.map((t) => (t.kind === "file" ? t.path : t.kind))).toEqual([
      "subagents",
      "src/c.ts",
      "src/b.ts",
    ]);
    const replaced = state.tabs[1];
    expect(replaced.kind === "file" && replaced.preview).toBe(true);
    expect(replaced.id).not.toBe(firstPreviewId);
    expect(state.activeTabId).toBe(replaced.id);
  });

  it("upgrades preview tab on double-click open and does not downgrade pinned tab", () => {
    let state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: true });
    const tabId = state.activeTabId;
    state = openFileTab(state, "src/a.ts", { preview: false });
    expect(state.activeTabId).toBe(tabId);
    expect(state.tabs.find((t) => t.id === tabId)).toMatchObject({ preview: false });

    const afterSingleClick = openFileTab(state, "src/a.ts", { preview: true });
    expect(afterSingleClick).toBe(state);
  });

  it("pins a preview tab via pinFileTab and automatically on dirty", () => {
    let state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: true });
    const previewId = state.activeTabId;
    const pinned = pinFileTab(state, previewId);
    expect(pinned.tabs.find((t) => t.id === previewId)).toMatchObject({ preview: false });
    expect(pinFileTab(pinned, previewId)).toBe(pinned);

    const dirtyState = setFileTabDirty(state, previewId, true);
    expect(dirtyState.tabs.find((t) => t.id === previewId)).toMatchObject({
      dirty: true,
      preview: false,
    });
    const nextPreview = openFileTab(dirtyState, "src/b.ts", { preview: true });
    expect(nextPreview.tabs.filter((t) => t.kind === "file")).toHaveLength(2);
  });

  it("focuses existing file tab when opening files singleton from launcher", () => {
    let state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: false });
    const fileId = state.activeTabId;
    state = openNewTab(state);
    const next = openSingletonTab(state, "files");
    expect(next.tabs.some((t) => t.kind === "files")).toBe(false);
    expect(next.tabs.some((t) => t.kind === "new_tab")).toBe(false);
    expect(next.activeTabId).toBe(fileId);
  });

  it("preserves preview flag during remapFileTabPathsInState", () => {
    const state = openFileTab(createInitialWorkspaceState(), "src/a.ts", { preview: true });
    const remapped = remapFileTabPathsInState(state, "src/a.ts", "lib/a.ts");
    const fileTab = remapped.tabs.find((t) => t.kind === "file");
    expect(fileTab).toMatchObject({ path: "lib/a.ts", title: "a.ts", preview: true });
  });
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts`
Expected: FAIL because `pinFileTab` and `preview` options are not implemented.

- [ ] **Step 3: Implement `preview`, `pinFileTab`, `files` → `file` replacement, and `openSingletonTab("files")` behavior**

Update `desktop/src/hooks/useWorkspaceTabs.ts`:
- Add `preview?: boolean` to `WorkspaceTab`'s `file` branch.
- Export `export interface OpenFileTabOptions { preview?: boolean }`.
- Update `openSingletonTab(state, kind)`:
  - When `kind === "files"`, check if any `tab.kind === "file"` exists. If so, pick `active?.kind === "file" ? active : lastFileTab`, remove active `new_tab` if applicable, and activate that file tab.
- Update `openFileTab(state, path, options?: OpenFileTabOptions)`:
  - `const preview = Boolean(options?.preview);`
  - If `existing` (`tab.kind === "file" && tab.path === path`):
    - If `!preview && existing.preview`: map `tabs` to set `{ ...existing, preview: false }` and set `activeTabId: existing.id`.
    - Otherwise activate `existing.id` (or return `state` if already active).
  - Create `opened: WorkspaceTab = { id: nextTabId(), kind: "file", path, title: basename(path), preview }`.
  - If `active?.kind === "files"`: replace `active` in place with `opened` and set `activeTabId: opened.id`.
  - If `preview`: find `reusable = state.tabs.find((tab) => tab.kind === "file" && tab.preview && !tab.dirty)`. If found, replace `reusable` in place with `opened` and set `activeTabId: opened.id`.
  - Otherwise append `opened` and set `activeTabId: opened.id`.
- Export `pinFileTab(state, tabId)`:
  - Find target `file` tab; if missing or `!target.preview`, return `state`.
  - Otherwise return updated `tabs` with `{ ...target, preview: false }`.
- Update `setFileTabDirty(state, tabId, dirty)`:
  - When `dirty === true && target.preview`, also set `preview: false` in the replaced tab object (check both `Boolean(target.dirty) === dirty && !(dirty && target.preview)` for no-op fast path).
- Expose `pinFileTab` and updated `openFileTab` from `useWorkspaceTabs`.

- [ ] **Step 4: Run tests to verify all existing and new tests pass**

Run: `cd desktop && npx vitest run src/hooks/useWorkspaceTabs.test.ts`
Expected: PASS (note: if any existing test asserted that `openFileTab` keeps the `files` tab alongside the new `file` tab, update that test to reflect the new spec where `files` converts in place to `file`).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useWorkspaceTabs.ts desktop/src/hooks/useWorkspaceTabs.test.ts
git commit -m "feat(desktop): add preview/pin file tab state transitions to useWorkspaceTabs"
```

---

### Task 3: Active Highlight, Double-Click Pin & Compact Header in `FileExplorerPane`

**Files:**
- Modify: `desktop/src/components/files/FileExplorerPane.tsx`
- Modify: `desktop/src/components/files/FileExplorerPane.test.tsx`

**Interfaces:**
- Produces on `FileExplorerPaneProps`:
  - `activeFilePath?: string | null`
  - `onPinFile?: (path: string) => void`
  - `compact?: boolean`

- [ ] **Step 1: Write failing tests in `FileExplorerPane.test.tsx`**

Add tests covering:
1. Passing `activeFilePath="README.md"` marks the matching file row with `data-fs-active="true"` and `aria-current="true"`, while other rows do not have it.
2. Double-clicking a file row invokes `onPinFile("README.md")` (and double-clicking a directory does not invoke `onPinFile`).
3. Passing `compact={true}` hides the root directory basename `<span>` in the top bar while keeping the filter input, `.*`, and `⟳` buttons.

```tsx
it("highlights activeFilePath row and pins on double click", async () => {
  const onOpenFile = vi.fn();
  const onPinFile = vi.fn();
  renderPane({ activeFilePath: "README.md", onOpenFile, onPinFile });
  const row = await screen.findByRole("button", { name: /README\.md/ });
  expect(row).toHaveAttribute("data-fs-active", "true");
  expect(row).toHaveAttribute("aria-current", "true");

  fireEvent.doubleClick(row);
  expect(onPinFile).toHaveBeenCalledWith("README.md");
});

it("hides root basename label in compact mode", async () => {
  renderPane({ compact: true });
  await screen.findByRole("button", { name: /README\.md/ });
  expect(screen.queryByText("project")).not.toBeInTheDocument();
  expect(screen.getByRole("searchbox")).toBeInTheDocument();
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `activeFilePath`, `onPinFile`, and `compact` in `FileExplorerPane.tsx`**

In `desktop/src/components/files/FileExplorerPane.tsx`:
- Extend `FileExplorerPaneProps` with `activeFilePath?: string | null`, `onPinFile?: (path: string) => void`, `compact?: boolean`.
- Add `handleRowDoubleClick(entry: ThreadFsEntry)`:
  - If `suppressClickPathRef.current === entry.path`: call `clearSuppress()` and return.
  - If `!entry.isDir`: call `onPinFile?.(entry.path)`.
- In the top bar, render the root basename `<span>` only when `!compact`.
- On each row `<button>`:
  - `const isActiveFile = !entry.isDir && activeFilePath === entry.path;`
  - Add `aria-current={isActiveFile ? "true" : undefined}`, `data-fs-active={isActiveFile ? "true" : undefined}`, `onDoubleClick={() => handleRowDoubleClick(entry)}`.
  - Apply active class when `isActiveFile && !isDropTarget`: `"bg-accent-soft font-medium text-accent-fg"`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/files/FileExplorerPane.tsx desktop/src/components/files/FileExplorerPane.test.tsx
git commit -m "feat(desktop): add active file highlight, double-click pin, and compact header to FileExplorerPane"
```

---

### Task 4: File Tree Toggle Button in `FileTabView` Toolbar

**Files:**
- Modify: `desktop/src/components/files/FileTabView.tsx`
- Modify: `desktop/src/components/files/FileTabView.test.tsx`

**Interfaces:**
- Consumes: i18n keys `"app.files.toggleTree.show"` and `"app.files.toggleTree.hide"` from Task 1
- Produces on `FileTabViewProps`:
  - `fileTreeOpen?: boolean`
  - `onToggleFileTree?: () => void`

- [ ] **Step 1: Write failing tests in `FileTabView.test.tsx`**

Add tests verifying:
1. When `onToggleFileTree` is omitted, no `[data-toggle-file-tree]` button is rendered.
2. When `onToggleFileTree` is provided with `fileTreeOpen={true}`, the toggle button is rendered with `aria-pressed="true"` and label matching `"app.files.toggleTree.hide"`, and clicking it invokes `onToggleFileTree`.
3. When `fileTreeOpen={false}`, `aria-pressed="false"` and label matches `"app.files.toggleTree.show"`.

```tsx
it("renders file tree toggle button when onToggleFileTree is provided", async () => {
  const onToggleFileTree = vi.fn();
  const { rerender } = renderFileTab({
    path: "README.md",
    fileTreeOpen: true,
    onToggleFileTree,
  });
  const btn = screen.getByRole("button", { name: "Hide file tree" });
  expect(btn).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(btn);
  expect(onToggleFileTree).toHaveBeenCalledTimes(1);

  rerender(
    <I18nProvider locale="en">
      <FileTabView
        threadId="t-1"
        path="README.md"
        call={mockCall}
        fileTreeOpen={false}
        onToggleFileTree={onToggleFileTree}
      />
    </I18nProvider>,
  );
  expect(screen.getByRole("button", { name: "Show file tree" })).toHaveAttribute(
    "aria-pressed",
    "false",
  );
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/files/FileTabView.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement toggle button in `FileTabView.tsx`**

In `desktop/src/components/files/FileTabView.tsx`:
- Add `fileTreeOpen?: boolean` and `onToggleFileTree?: () => void` to `FileTabViewProps`.
- In `FileToolbar` children (at the very end after `{toolbarControls}`), when `onToggleFileTree` is defined, render:

```tsx
{onToggleFileTree && (
  <button
    type="button"
    data-toggle-file-tree=""
    aria-pressed={Boolean(fileTreeOpen)}
    aria-label={t(
      fileTreeOpen ? "app.files.toggleTree.hide" : "app.files.toggleTree.show",
    )}
    title={t(
      fileTreeOpen ? "app.files.toggleTree.hide" : "app.files.toggleTree.show",
    )}
    className={
      fileTreeOpen
        ? "rounded px-1.5 py-0.5 bg-accent-soft text-accent-fg transition-colors hover:bg-raised disabled:cursor-not-allowed disabled:opacity-40 motion-reduce:transition-none"
        : TOOLBAR_BUTTON
    }
    onClick={onToggleFileTree}
  >
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      className="h-3.5 w-3.5"
    >
      <rect x="2" y="2.5" width="12" height="11" rx="1.5" />
      <line x1="10" y1="2.5" x2="10" y2="13.5" />
    </svg>
  </button>
)}
```

- [ ] **Step 4: Run tests to verify pass**

Run: `cd desktop && npx vitest run src/components/files/FileTabView.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/files/FileTabView.tsx desktop/src/components/files/FileTabView.test.tsx
git commit -m "feat(desktop): add file tree toggle button to FileTabView toolbar"
```

---

### Task 5: Split-Pane File Workspace, Auto-Widening & Drawer Fallback in `ThreadDetailPanel`

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes:
  - `loadFileTreeWidth`, `saveFileTreeWidth`, `clampFileTreeWidth` from `desktop/src/lib/fileTreeWidth.ts`
  - `openFileTab(path, { preview })`, `pinFileTab(tabId)` from `desktop/src/hooks/useWorkspaceTabs.ts`
  - `activeFilePath`, `onPinFile`, `compact`, `active` on `FileExplorerPane`
  - `fileTreeOpen`, `onToggleFileTree` on `FileTabView`

- [ ] **Step 1: Write failing tests in `ThreadDetailPanel.test.tsx`**

Add tests covering:
1. Clicking a file in `files` tab replaces `files` with a `preview: true` italic file tab and shows both `FileTabView` (left) and `FileExplorerPane` (right, `compact` mode) with `data-fs-active="true"` on the clicked file.
2. Clicking a second file replaces the preview tab in place while keeping the same `FileExplorerPane` mounted (no extra root directory reload).
3. Double-clicking a file in the tree (or double-clicking the top preview tab) pins it (removes `italic` / `data-tab-preview`).
4. Clicking the toolbar toggle button hides/shows the right file tree and updates `FileExplorerPane`'s visibility; clicking "文件" in `WorkspaceNewTab` when a file tab is open focuses that file tab and re-opens the tree.
5. Desktop auto-widening: when viewing a `file` tab with tree open at default 360px width on a 1280px viewport, `<aside>` width expands to `640px` without writing `640` to `localStorage`, and restores to `360px` when hiding the tree or switching to `subagents`.
6. Narrow/mobile fallback: when `isMobile={true}`, tree defaults to closed, opening it renders `[data-file-tree-drawer]`, and clicking a file closes the drawer.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement split-pane layout in `ThreadDetailPanel.tsx`**

Key changes in `desktop/src/components/ThreadDetailPanel.tsx`:
1. Constants:
   - `const SPLIT_FILE_PANEL_WIDTH = 640;`
   - `const SPLIT_MIN_PANEL_WIDTH = 480;`
   - `const MIN_FILE_CONTENT_WIDTH = 240;`
2. State:
   - `const [treeOpen, setTreeOpen] = useState(() => !isMobile);`
   - `const [treeWidth, setTreeWidth] = useState(loadFileTreeWidth);`
   - `const treeWidthRef = useRef(treeWidth);`
   - `const cleanupTreeDrag = useRef<(() => void) | null>(null);`
   - `const [splitManualWidth, setSplitManualWidth] = useState(false);`
   - Reset `splitManualWidth` to `false` via `useEffect` whenever `!(activeKind === "file" && treeOpen)`.
3. Panel effective width calculation:
   - `const fileSplitWideActive = !isMobile && activeKind === "file" && treeOpen && !splitManualWidth;`
   - `const autoWideWidth = previewDemoActive ? viewportSafeWidth(Math.max(width, DEMO_PREVIEW_WIDTH), viewportWidth) : fileSplitWideActive ? viewportSafeWidth(Math.max(width, SPLIT_FILE_PANEL_WIDTH), viewportWidth) : null;`
   - `const effectiveWidth = autoWideWidth ?? viewportSafeWidth(width, viewportWidth);`
   - In `onHandleDown` (`onMove`): if `fileSplitWideActive`, set `splitManualWidth(true)` on first drag move (same pattern as `exitedDemo`).
4. Split mode vs drawer mode:
   - `const isDrawerMode = isMobile || effectiveWidth < SPLIT_MIN_PANEL_WIDTH;`
   - `const clampedTreeWidth = Math.min(treeWidth, Math.max(160, effectiveWidth - MIN_FILE_CONTENT_WIDTH));`
   - Add `onTreeHandleDown` pointer/mouse drag handler for the vertical divider between `FileTabPane` and `FileExplorerPane` (dragging left widens the right tree, so `delta = startX - ev.clientX`; clamps via `clampFileTreeWidth` and persists with `saveFileTreeWidth` on mouseup/blur; sets `dragging` shield so iframes/PDFs don't steal mousemove).
5. Top tab bar:
   - On `file` tab `<button>`:
     - `data-tab-preview={tab.kind === "file" && tab.preview ? "true" : undefined}`
     - `onDoubleClick={tab.kind === "file" && tab.preview ? () => workspaceTabs.pinFileTab(tab.id) : undefined}`
     - Title `<span>` adds `italic` when `tab.kind === "file" && tab.preview`.
6. Launcher `onSelect`:
   - When `kind === "files"`: call `openSingletonTab("files")` and `setTreeOpen(true)`.
7. Unified file workspace host:
   - `const hasFileWorkspace = filesTabOpen || fileTabs.length > 0;`
   - `const activeFileTab = activeTab.kind === "file" ? activeTab : null;`
   - `const fileWorkspaceActive = activeKind === "files" || activeKind === "file";`
   - `const treeVisible = activeKind === "files" || (activeKind === "file" && treeOpen);`
   - Handlers for `FileExplorerPane`:
     - `handleOpenFile = (path: string) => { openFileTab(path, { preview: true }); if (isDrawerMode) setTreeOpen(false); };`
     - `handlePinFile = (path: string) => { openFileTab(path, { preview: false }); if (isDrawerMode) setTreeOpen(false); };`
   - Render when `hasFileWorkspace`:
     - Outer wrapper: `className={fileWorkspaceActive ? "relative flex min-h-0 flex-1 flex-row" : "hidden"}`
     - Left content column (shown when `activeKind === "file"`, `hidden` when `activeKind === "files"`):
       - Renders all `fileTabs` via `FileTabPane`, passing `fileTreeOpen={treeOpen}` and `onToggleFileTree={() => setTreeOpen((v) => !v)}`.
     - Desktop vertical resize separator (shown only when `activeKind === "file" && treeOpen && !isDrawerMode`):
       - `role="separator"`, `aria-orientation="vertical"`, `aria-label={t("app.files.resizeTreeAria")}`, `onMouseDown={onTreeHandleDown}`.
     - Drawer backdrop (shown only when `activeKind === "file" && treeOpen && isDrawerMode`):
       - `<div data-file-tree-backdrop="" className="absolute inset-0 z-10 bg-black/25" onClick={() => setTreeOpen(false)} />`
     - Single keep-alive `FileExplorerPane` container (`key={`files-${threadId}`}`):
       - `activeKind === "files"`: `"flex min-h-0 flex-1 flex-col"`
       - `activeKind === "file" && !treeOpen`: `"hidden"`
       - `activeKind === "file" && treeOpen && !isDrawerMode`: `"flex min-h-0 shrink-0 flex-col border-l border-line"` with `style={{ width: clampedTreeWidth }}`
       - `activeKind === "file" && treeOpen && isDrawerMode`: `"absolute inset-y-0 right-0 z-20 flex w-[min(260px,85%)] flex-col border-l border-line bg-surface shadow-xl"` with `data-file-tree-drawer="true"`
       - Props: `threadId`, `call`, `active={treeVisible}`, `activeFilePath={activeFileTab?.path ?? null}`, `compact={activeKind === "file"}`, `onOpenFile={handleOpenFile}`, `onPinFile={handlePinFile}`, `onEntryMoved={(fromPath, toPath) => workspaceTabs.remapFileTabPaths(threadId, fromPath, toPath)}`.

- [ ] **Step 4: Run full desktop test suite, typecheck, and build**

Run: `cd desktop && npm test && npm run typecheck && npm run build`
Expected: All tests PASS, zero type errors, clean Vite production build.

- [ ] **Step 5: Visual check (if desktop screenshot fixture supports it)**

If applicable, inspect light/dark theme layout and text truncation using `ui-screenshot` skill (`cd desktop && npm run shot -- --page ...`).

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx
git commit -m "feat(desktop): render split-pane file viewer with persistent right file tree"
```
