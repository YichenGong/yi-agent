# Files Tab Keep-Alive Design

**Date:** 2026-12-29
**Status:** Approved for implementation
**Scope:** `desktop` (`desktop/src/components/ThreadDetailPanel.tsx`, `desktop/src/components/files/FileExplorerPane.tsx`, `desktop/src/components/ThreadDetailPanel.test.tsx`, `desktop/src/components/files/FileExplorerPane.test.tsx`)

---

## 1. Problem Statement

In the right-hand detail panel (`ThreadDetailPanel`), clicking a file inside the "Files" (`files`) workspace tab opens (or focuses) a `file` tab via `workspaceTabs.openFileTab`, which switches `activeTab.kind` from `"files"` to `"file"`.

Currently, `ThreadDetailPanel.tsx:601-609` renders `<FileExplorerPane>` inside a mutually exclusive ternary chain (`activeKind === "files" ? <FileExplorerPane ... /> : ...`), whereas `file` tabs (`FileTabPane`, lines 580-591) and `preview` (`LivePreviewPanel`, lines 568-575) stay mounted and toggle visibility via CSS `hidden`.

Because all browsing state of `FileExplorerPane` lives in local component `useState` and DOM (`expandedDirs`, `entriesByDir`, `filter`, `includeHidden`, and `treeContainerRef.scrollTop`), switching to a `file` tab immediately unmounts `FileExplorerPane`. When the user clicks back to the "Files" tab, React mounts a fresh `FileExplorerPane`, runs `beginReset()` + `setExpandedDirs(new Set())` + `loadDir("")` (`FileExplorerPane.tsx:375-388`), and loses every expanded directory, filter query, hidden-files toggle, cached directory listing, and scroll position.

---

## 2. Goals & Non-Goals

### Goals
- Keep `FileExplorerPane` mounted when the `"files"` tab exists in `tabs`, toggling visibility with CSS `hidden` when another tab in the same session is active (matching `FileTabPane` and `LivePreviewPanel`).
- Preserve expanded directories (`expandedDirs`), loaded directory entries (`entriesByDir`), filter query (`filter`), hidden-files toggle (`includeHidden`), and DOM scroll position across tab switches within the same session, without issuing redundant `thread/fs/list` RPC calls when returning to the `"files"` tab.
- Prevent a hidden keep-alive `FileExplorerPane` from accepting window-level external drag-and-drop events (`useDragDropTarget`).
- Unmount `FileExplorerPane` when the `"files"` tab itself is closed, and cleanly rebuild it when switching `threadId`.

### Non-Goals
- Do **not** lift `FileExplorerPane` state into `App` / `useWorkspaceTabs` or persist it to `localStorage`. State reset when the entire `ThreadDetailPanel` unmounts (closing the right panel via `panelOpen = false`, switching to `SideChatPanel`, or switching threads) remains unchanged.
- Do **not** change the mount/keep-alive lifecycle of other tab kinds (`new_tab`, `subagents`, `processes`, `inference`, `file`, `preview`).

---

## 3. Target Design

### 3.1 `FileExplorerPane`: `active` Prop for Drag-Drop Gating

In `desktop/src/components/files/FileExplorerPane.tsx`:
- Add optional `active?: boolean` to `FileExplorerPaneProps` (default `true` so standalone callers and existing unit tests remain unaffected).
- Gate `dragDropEnabled` on `active`:
  ```ts
  const dragDropEnabled = active && !noWorkspace && error === null && threadId !== "";
  ```
- When `active` is `false`, `useDragDropTarget` receives `enabled: false` and stops participating in window-level drag-and-drop routing while the pane is hidden.

### 3.2 `ThreadDetailPanel`: Keep-Alive Host for the `"files"` Tab

In `desktop/src/components/ThreadDetailPanel.tsx`:
- Derive whether the `"files"` tab is currently open in the active thread's tab list (matching `previewTabOpen` on line 399):
  ```ts
  const filesTabOpen = tabs.some((tab) => tab.kind === "files");
  ```
- Render the `"files"` host alongside `showPreviewHost` and `fileTabs.map(...)`, outside the mutually exclusive `activeKind` ternary chain:
  ```tsx
  {/*
    文件树保活宿主：只要「文件」标签还开着就保持挂载，切走只加 `hidden`，
    保留展开目录、过滤词、隐藏开关、目录缓存与滚动位置；关闭标签时卸载，
    换会话由 `key={threadId}` 重建。
  */}
  {filesTabOpen ? (
    <div
      key={threadId}
      data-files-pane-host
      className={activeKind === "files" ? "flex min-h-0 flex-1 flex-col" : "hidden"}
    >
      <FileExplorerPane
        threadId={threadId}
        call={call}
        active={activeKind === "files"}
        onOpenFile={openFileTab}
        onEntryMoved={(fromPath, toPath) =>
          workspaceTabs.remapFileTabPaths(threadId, fromPath, toPath)
        }
      />
    </div>
  ) : null}
  ```
- Remove the `activeKind === "files"` branch from the `activeKind` ternary chain (`ThreadDetailPanel.tsx:601-609`).

---

## 4. Edge Cases & Lifecycle Matrix

| Action | `filesTabOpen` | `activeKind === "files"` | `FileExplorerPane` Lifecycle & State |
|---|---|---|---|
| Open `"files"` tab from launcher | `false -> true` | `true` | Mounts, loads root `""` |
| Expand dir, type filter, click a file | `true` | `true -> false` | Stays mounted in `hidden` wrapper; `active={false}` disables drag-drop target; state preserved |
| Click back to `"files"` tab | `true` | `false -> true` | Wrapper becomes visible; `active={true}` re-enables drag-drop; expanded dirs, filter, cache, scroll preserved; no extra `thread/fs/list` |
| Close `"files"` tab | `true -> false` | `false` | Unmounts cleanly; re-opening `"files"` later mounts fresh |
| Switch session (`threadId` changes) | depends on new thread | depends on new thread | `key={threadId}` remounts fresh for the new thread |

---

## 5. Verification Plan

1. **`FileExplorerPane.test.tsx`**:
   - Verify that when `active={false}` is passed, the component does not accept/trigger external drop import via `DragDropProvider`, while `active={true}` (and default omitted) continues to work.
2. **`ThreadDetailPanel.test.tsx`**:
   - Verify that expanding a directory and entering a filter in `"files"`, opening a file (switching to a `file` tab), and switching back to `"files"` preserves the expanded directory, child rows, and filter value, and does **not** issue a duplicate `thread/fs/list` RPC for `""` or the expanded directory.
   - Verify that closing the `"files"` tab unmounts `FileExplorerPane` (host disappears from DOM), and re-opening `"files"` mounts a fresh tree and fetches root `""` again.
   - Update the outdated comment at `ThreadDetailPanel.test.tsx:1198` (which previously described the tree as unmounted on file open).
3. **Checks**:
   - `cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx src/components/ThreadDetailPanel.test.tsx`
   - `cd desktop && npx tsc --noEmit`
   - `cd desktop && npm test`
